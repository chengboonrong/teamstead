# Production operations

**Fill in before use** · Service owner [name/channel] · IT on-call [phone] · HR Operations [private inbox] · Payroll [secure channel] · Security and DPO [incident hotline] · Workspace owners [contacts].

## Before using employee data

Use synthetic accounts and files on an isolated host for these checks. Record the
results privately. Resolve any failures before creating real employee accounts.

- [ ] Review the fields each chat client receives with your privacy lead. Document
  notices, consent, vendor data processing agreements, transfers, workspace retention
  or zero data retention settings, and disposal of records, audit logs and backups.
- [ ] Verify host encryption, restricted Docker access, TLS renewal, ingress rules
  and key rotation. Run the [smoke test](README.md#build-and-rehearse) and
  `PUBLIC_HOST=hr.example.com deploy/readiness.sh` with your hostname. Check that
  audit records the real client address even with a forged forwarding header.
- [ ] Register only approved OAuth clients and exact callbacks. Test sign-in,
  consent, renewal and denial with synthetic accounts in each managed workspace.
- [ ] Limit domain-wide delegation to read-only Directory access. Verify coverage,
  hourly suspension and alerts. Test SMTP delivery to a controlled inbox.
- [ ] Complete the [acceptance walkthrough](WALKTHROUGH.md) with HR and payroll.
  Reconcile balances, decisions, files and audit events. Check revocation and access
  denials. Prepare incident contacts and the [onboarding guide](ONBOARDING.md).
- [ ] Set recovery targets, schedule encrypted backups and [time a paired restore](RECOVERY.md).
  Confirm the restored data is complete and old credentials fail.

## First admin

On a new migrated database, have a second person review the change. Use your change record ID as `CHANGE_TICKET`. Verify the immutable employee ID and corporate email against HR and Google. Have the operator set `ADMIN_ID`, `ADMIN_EMAIL`, `ADMIN_NAME` and `CHANGE_TICKET` in the [deployment shell](README.md#deployment-shell). With public ingress closed, run this once.

```sh
teamstead_compose exec -T postgres psql -X -U hr_admin -d teamstead -v ON_ERROR_STOP=1 \
  -v id="${ADMIN_ID:?}" -v email="${ADMIN_EMAIL:?}" -v name="${ADMIN_NAME:?}" -v ticket="${CHANGE_TICKET:?}" <<'SQL'
BEGIN;
LOCK TABLE employees IN EXCLUSIVE MODE;
WITH first_admin AS (
  INSERT INTO employees (id, work_email, full_name, department, status, is_hr_admin)
  SELECT :'id', lower(:'email'), :'name', 'HR', 'ACTIVE', true
  WHERE NOT EXISTS (SELECT 1 FROM employees)
  RETURNING id
)
INSERT INTO audit_log (source, action_name, target_record_id, outcome)
SELECT 'SYSTEM', 'bootstrap_hr_admin', id || ' ' || :'ticket', 'OK' FROM first_admin;
COMMIT;
SQL
```

Require `INSERT 0 1`. Zero means the database already has employees. Stop and investigate. [Enrol](#enrol-google-identities) the admin's Google identity, restrict edge access to testers, verify Google login, admin access and non-admin denial, record operator and reviewer in the change record, then provision a backup admin through HR and enrol them too. Set each real reporting line before use.

## Enrol Google identities

Production sign-in refuses every employee without an enrolled Google identity, the first admin included. After HR creates an employee, IT verifies the account against the change record and takes its unique ID from the Directory API `users.get`. Google issues the same ID as the ID token's [`sub`](https://docs.cloud.google.com/docs/authentication/token-types). Set `EMPLOYEE_ID`, `GOOGLE_SUBJECT` and `CHANGE_TICKET` in the [deployment shell](README.md#deployment-shell).

```sh
teamstead_compose exec -T postgres psql -X -U hr_admin -d teamstead -v ON_ERROR_STOP=1 \
  -v id="${EMPLOYEE_ID:?}" -v subject="${GOOGLE_SUBJECT:?}" -v ticket="${CHANGE_TICKET:?}" <<'SQL'
WITH enrolled AS (
  INSERT INTO employee_google_identities (employee_id, issuer, subject)
  SELECT id, 'https://accounts.google.com', :'subject' FROM employees
  WHERE id = :'id' AND status = 'ACTIVE'
  RETURNING employee_id
)
INSERT INTO audit_log (source, action_name, target_record_id, outcome)
SELECT 'SYSTEM', 'enrol_google_identity', employee_id || ' ' || :'ticket', 'OK' FROM enrolled;
SQL
```

Require `INSERT 0 1`. Zero means no active employee has that ID. An error means the employee or the subject is already enrolled. Never change a subject to move an account. Sign-in also needs the Google email to match, so a wrong subject only refuses sign-in and each employee's first sign-in proves the mapping. Email changes need IT's approval on the existing row first, as in [enrollment and email changes](../rust/DECISIONS.md#enrollment-and-email-changes).

## Load a payroll roster

A trusted operator receives payroll's complete, independently generated UTF-8 CSV
for one period through the approved secure channel. Set `ROSTER_CSV` to the local
file. Require the header `employee_id,period_id,sha256`, one row per employee,
a `YYYY-MM` period and the 64 hex digits of the intended PDF's SHA-256 digest.
Verify the period and employee count with payroll before loading. Use the
[deployment shell](README.md#deployment-shell) to load the export in one non-interactive transaction.

```sh
teamstead_compose exec -T postgres psql -X -qAt -1 -U hr_admin -d teamstead -v ON_ERROR_STOP=1 \
  -c "CREATE TEMP TABLE incoming (
        employee_id text PRIMARY KEY,
        period_id text NOT NULL CHECK (period_id ~ '^[0-9]{4}-(0[1-9]|1[0-2])$'),
        sha256 text NOT NULL CHECK (sha256 ~ '^[0-9A-Fa-f]{64}$'))" \
  -c '\copy incoming FROM pstdin WITH (FORMAT csv, HEADER MATCH)' \
  -c "CREATE TEMP TABLE batch (id uuid DEFAULT gen_random_uuid(), period text NOT NULL);
      INSERT INTO batch (period) VALUES ((SELECT DISTINCT period_id FROM incoming));
      INSERT INTO payroll_roster (roster_id, employee_id, period_id, sha256)
        SELECT id, employee_id, period_id, decode(sha256, 'hex') FROM batch CROSS JOIN incoming;
      INSERT INTO audit_log (source, action_name, target_record_id, outcome)
        SELECT 'SYSTEM', 'load_payroll_roster', id || ' ' || period, 'OK' FROM batch;
      SELECT id FROM batch" < "${ROSTER_CSV:?}"
```

Only after exit status 0, give the printed UUID to payroll to send separately to
HR. Each successful load replaces the previous roster for that period. Keep old
rows as evidence. For corrections load a complete new export with this command
and have HR review the ZIP again with the new ID.

## Upgrade and rollback

1. Record the running image digests, migration revision and Compose revision. Preserve
   the running release in an independent checkout with its `deploy/` files. Drain
   traffic, stop the gateway, reconcile and app, and take a
   [paired backup](RECOVERY.md) before migration. Keep the project and volumes.
2. Set `TEAMSTEAD_IMAGE` to the reviewed Rust digest. Run `teamstead_compose up -d app` and
   check `teamstead_compose ps -a`. Require `migrate` exit 0. It grants the app role
   read-only access to the Alembic version stamp on existing installations too.
   Investigate a missing or incompatible stamp before proceeding. Never give
   `serve` an admin DSN. Start the gateway and hourly worker with
   `teamstead_compose up -d --wait gateway reconcile`. Verify readiness and a controlled
   sign-in before reopening ingress. Inspect the login response for Secure, HttpOnly
   and SameSite=Lax without recording the cookie value.
3. To roll back, freeze traffic and stop the gateway, app and reconcile worker. Confirm the
   database and storage remain compatible with the previous release or restore
   the paired backup under the recovery plan. From the saved checkout, set
   `TEAMSTEAD_IMAGE` to the previous digest and use the same project, secrets and
   volumes with that revision's Compose commands. Run its migration job, check the
   app, restart the gateway and reconcile worker and repeat readiness before
   reopening. Never use `down -v` in production.

Postgres and nginx are pinned by digest, so `pull` never brings in their security fixes. They
change only when a release updates the pins in `compose.yaml` and `recovery.py`. Check for
new Postgres 16 and stable nginx releases monthly.

### Migration failures

Keep ingress closed if `migrate` fails. Read `teamstead_compose logs migrate`.
The production profile emits fixed messages to keep credentials and database values out of logs.

| Message | What to check |
|---|---|
| `production migration: database unreachable` | Check database readiness, DNS, admin credentials and, for a remote database, the TLS settings and CA mount. |
| `production migration: unknown version stamp` | Compare the installed revision with the selected release. Check for a newer database or the wrong image. |
| `production migration: multiple version stamps` | Have the database owner investigate conflicting migration histories before retrying. |
| `production migration: grant failed` | Verify that `hr_app` exists and the migration role can grant it SELECT on `public.alembic_version`. |
| `production migration: revision failed` | Check restricted database logs for DDL, version table or transaction failures. Verify the backup and schema before retrying. |

Never change a version stamp by hand to bypass the startup check.

## Monitor and respond

| When | Check and action |
|---|---|
| Every 5 min from outside | Run `PUBLIC_HOST=hr.example.com deploy/readiness.sh` with Bash, curl and jq. Alert IT on two failures. It checks TLS, health, discovery, a 401 that adds an expected auth failure to audit, and an invalid Origin. Track 5xx, 429, certificate expiry and p95 latency. Investigate discovery/exchange nearing 10 s or refresh nearing 30 s. |
| Hourly | A restricted monitoring role checks `SELECT max(timestamp_utc) FROM audit_log WHERE action_name='google_directory_reconcile' AND outcome='OK' AND target_record_id ~ '^checked=[0-9]+:suspended=[0-9]+$'`. Alert IT if null or older than 75 min, or on a sudden suspension spike. It also checks `SELECT target_record_id FROM audit_log WHERE source='SYSTEM' AND action_name='set_employee_status' AND outcome='VALIDATION_ERROR' AND timestamp_utc > now() - interval '75 minutes'`: a row means the Directory disabled the last active HR admin, who stays active but signed out, and the HR alert may reach only that mailbox. Tell IT to restore the account so the admin can grant HR access to a second employee. Check disk, DB connections, backup age versus RPO and SMTP errors or bounces. |
| Before launch and after changes | Confirm OAuth renewal, consent and denials in each configured client. Check a controlled inbox, browser PDF and owner MC round trip in staging. Limit log access, redact query strings, tokens, mail subjects and personal details before forwarding. |

**Incident.** For suspected exposure or wrong pay files, close affected access, call Security, DPO and Payroll, preserve restricted evidence and follow incident policy. For outages notify HR, keep one controlled register and reconcile each entry once before reopening. For stuck approvals check the active manager and delivery logs. Never resend leave blindly.

## Check the rollout

Before expanding access, verify consistent denials, immediate revocation on
termination and Google suspension within one reconciliation cycle. Have HR
independently check every leave day, holiday, balance, email and PDF. Investigate
any discrepancy before expanding.

### Optional site checks

Choose the groups, observation period and success criteria that fit your site.
For example, check how often each client prompts for a new login. To measure
adoption, compare median submission-to-decision times before and after rollout.
Count unique chat submissions and decisions as shares of all submissions
and decisions, including outages. Match IDs to the first successful event and
the HR channel register. Exclude retries, record denominators and treat zero
as inconclusive.
