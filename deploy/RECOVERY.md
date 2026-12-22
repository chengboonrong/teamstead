# Paired backup and restore drill

**Owner** [name] · **Maximum data loss (RPO)** [hours] · **Recovery time (RTO)** [hours] · **Frequency** [interval ≤ RPO] · **Retention** [duration] · **Drill schedule** [date / interval]

Use Python 3.12+, Docker with Postgres 16 Alpine, [GnuPG](https://www.gnupg.org/documentation/manuals/gnupg/Operational-GPG-Commands.html) and the [deployment shell](README.md#deployment-shell). Set `TMPDIR` to private encrypted scratch outside Git, sized for the dump, files and unencrypted tar. Use encrypted Docker storage and swap. Escrow secrets, deployment version and decryption key separately. Keep only the trusted encryption public key on the backup host.

## Capture

1. Schedule downtime, drain traffic, freeze direct DB/file edits and confirm the intended Compose project. Set `ARCHIVE` to a fresh absolute `.gpg` path outside Git and `RECIPIENT` to the full encryption-key fingerprint verified with the key custodian over a separate channel. The script uses [GPG’s always trust model](https://www.gnupg.org/documentation/manuals/gnupg/GPG-Configuration-Options.html) for this encryption only, so locally imported public keys need no trust assignment.
2. Run the following from the repository root. Keep the stopped app container for its storage mount. On failure alert on-call, preserve the last good pair and review the outage before resuming service.

```sh
teamstead_compose stop gateway app reconcile &&
python3 deploy/recovery.py backup "$ARCHIVE" "$RECIPIENT" &&
teamstead_compose start app reconcile gateway
```

If backup reports payslip crash leftovers, keep writers stopped. In the app's storage
volume, remove only the listed `payslips/<period>/<employee>/.<uuid>.staged` entries.
A crash can leave a partial file or a second name for a published PDF. Unlink the staging
name without editing its contents or removing the PDF. Retry the backup before restarting
writers. Investigate a hash mismatch separately.

3. Check readiness. Copy the encrypted archive to restricted immutable off-host storage. Record its SHA-256 in an independent protected register with date, image versions, row count, operator and ticket. Never accept a partial archive. [Postgres dumps](https://www.postgresql.org/docs/16/backup-dump.html) omit cluster roles. Preserve the role setup separately.

## Prove recovery

On an isolated trusted drill host verify the archive digest against the register, unlock the escrow key through GPG agent and run `time python3 deploy/recovery.py drill "$ARCHIVE"`. No production DSN is required. Use only trusted archives. The script decrypts to temporary storage, starts a fresh network-disabled Postgres with temporary memory-backed data, recreates the app role without login and restores the dump with grants. No app, SMTP or Directory job runs.

Require exit zero and the expected reference count. The manifest binds payslips to employee,
period and uploader, and medical certificates to request, owner, uploader and length. It
covers every stored file, including superseded versions. The drill rejects links, keys
outside their expected paths, changed bytes and immutable PDFs whose filenames disagree
with their SHA-256. It compares ordered digests of the audit log, protected batch membership
and leave request history. The app role must be able to append to all three and read only
the audit log and leave request history. Even a single readable batch membership column
fails verification. The drill then invalidates restored credentials in the disposable
database. A wrong document already present at capture can still match. Reconcile with
HR and payroll independently.

Use the tool and schema version that created the archive. Earlier manifests lack the
batch membership digest. Keep their original verifier and take a new pair after upgrading.
Check scratch and container cleanup after interruptions.

## Timed synthetic acceptance

Follow the [disposable project instructions](../rust/recording/README.md#disposable-postgres-and-replay)
through `sh rust/test-db.sh`, including the exported Compose project name. The test creates
its own short-lived GPG key and two fresh marked databases. It stops the source server,
encrypts the dump and storage together, drops the source database and restores into the
second database on the same isolated Postgres server. It runs the Rust migrations and
compares every public table before revocation. Deliberate damage is confined to the clone.
The test starts the restored server on loopback with a fresh signing key and checks both
denied and successful requests.

On 2026-12-20 the revision 0010 synthetic run took **2.15 seconds** from decryption through
the restored access and audit checks, **5.50 seconds** including storage, corruption,
ownership and permission probes before revocation. All 23 rows and three files matched
the stopped source. Data loss was zero at that recovery point. The measurement excludes
capture, host provisioning, off-host retrieval and human approval. It cannot predict
recovery time or lost transactions for a live deployment. Set your own RPO and RTO.
Before launch, time a paired restore with IT and payroll. Record whether it meets
both targets and verify that old credentials fail.

## Before reopening a recovered service

1. Keep ingress, app and jobs stopped. Before decrypting the archive, compare its SHA-256 with
   the protected register and stop if they differ. Anyone with the public encryption key can
   make an archive that decrypts and passes `verify`. Confirm the clean, encrypted destination,
   role setup and deployment version. Restore the verified dump and its matching storage tree together.
   Keep the stopped app container for its volume and run only Postgres. With the restored
   project's environment loaded and space in `TMPDIR` for a second copy of storage, run
   the following on the recovery host before changing any rows.

   ```sh
   python3 deploy/recovery.py verify "$ARCHIVE" --project teamstead
   ```

   Use the restored project's exact name for this command and every subsequent Compose
   command. Verification decrypts the archive and compares its manifest with the project's
   database and storage without changing either. Stop on any error. After verification,
   reapply terminations and other access changes since capture.
2. On the **restored project only**, run the same transaction used by the drill. It clears
   pending login states, revokes browser sessions and refresh grants, marks codes used and
   appends a recovery audit event. Stop on any error.

   ```sh
   teamstead_compose exec -T postgres psql -X -v ON_ERROR_STOP=1 -U hr_admin -d teamstead \
     < deploy/invalidate-restored.sql
   ```

3. Replace `TOKEN_SECRET` in the secret manager with a fresh independent 32-byte random
   value encoded as 64 lowercase hex characters. Inject it into the recovery shell and
   recreate the app with `teamstead_compose up -d --force-recreate app`. Restarting an existing
   container would retain the old key. The isolated archive drill has no signing secret
   and cannot rotate a deployed secret for you.
4. With ingress still closed, verify old cookies, unused codes, refresh tokens and access
   tokens fail. Check a fresh sign-in, owner-only PDF access, audit continuity, grants
   and readiness. Reconcile outage entries, balances and files with HR. Record elapsed
   outage time and the gap between the last recovered and last committed writes. Reopen
   only after the recovery lead has verified these checks.
