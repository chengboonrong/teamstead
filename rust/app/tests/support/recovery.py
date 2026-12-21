"""Stopped synthetic pair only. The Rust test controls both loopback server lifetimes."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import runpy
import secrets
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
from urllib.parse import urlsplit

APP = Path(__file__).resolve().parents[2]
ROOT = APP.parents[1]
foundation = runpy.run_path(str(APP / "tests/foundation.py"))
recovery = runpy.run_path(str(ROOT / "deploy/recovery.py"))
database, sql = foundation["database"], foundation["sql"]
run = foundation["run"]
binary = sys.argv[1]
request = "00000000-0000-4000-8000-000000000001"
document = f"leave-documents/owner/{request}.pdf"


def psql(env):
    return ["psql", env["ADMIN_DATABASE_URL"], "-XAtq", "-v", "ON_ERROR_STOP=1",
            "-f", APP / "src/disposable.sql"]


def populate(env, storage):
    def version(data):
        key = f"payslips/2026-11/owner/{hashlib.sha256(data).hexdigest()}.pdf"
        (storage / key).parent.mkdir(parents=True, exist_ok=True)
        (storage / key).write_bytes(data)
        return key

    old = version(b"%PDF-superseded")
    current = version(b"%PDF-current")
    (storage / document).parent.mkdir(parents=True)
    (storage / document).write_bytes(b"%PDF-synthetic")
    sql(env, "-c", f"""
        INSERT INTO employees(id,work_email,full_name,department,status) VALUES
          ('owner','owner@example.test','Owner','Test','ACTIVE'),
          ('other','other@example.test','Other','Test','ACTIVE');
        INSERT INTO employee_google_identities(employee_id,issuer,subject)
          VALUES ('other','https://accounts.google.com','synthetic-subject');
        INSERT INTO employee_credential_versions(employee_id,generation,consent_epoch)
          VALUES ('other',2,1);
        INSERT INTO leave_types VALUES ('SICK','Sick','Leave',true);
        INSERT INTO leave_previews(employee_id,leave_type,start_date,end_date,working_days,
          requires_document,expires_at,remaining_before) VALUES
          ('owner','SICK',current_date,current_date,1,true,now()+interval '1 hour',7);
        INSERT INTO leave_requests(id,employee_id,leave_type,start_date,end_date,working_days,
          status,document_status,preview_id) VALUES
          ('{request}','owner','SICK',current_date,current_date,1,'APPROVED','RECEIVED',gen_random_uuid());
        INSERT INTO leave_request_history(request_id,action,actor_id,reason,before,after)
          VALUES ('{request}','CORRECTED','other','Full day',
                  '{{"status":"APPROVED","working_days":"0.5","half_day":true}}',
                  '{{"status":"APPROVED","working_days":"1.0","half_day":false}}');
        INSERT INTO leave_documents VALUES ('{request}','{document}','application/pdf',14,'owner');
        INSERT INTO payslips VALUES ('owner','2026-11',current_date,'{current}','owner');
        INSERT INTO payroll_roster(roster_id,employee_id,period_id,sha256)
          VALUES (gen_random_uuid(),'owner','2026-11',sha256('%PDF-current'));
        INSERT INTO import_reviews(actor_id,binding) VALUES ('other',sha256('synthetic-review'));
        WITH event AS (
          INSERT INTO audit_log(source,action_name,actor_employee_id,outcome)
          VALUES ('HR_ADMIN','admin_bulk_upload_payslips','other','OK') RETURNING event_id
        )
        INSERT INTO audit_batch_members(event_id,employee_id,record_key)
          SELECT event_id,'owner','2026-11' FROM event;
        INSERT INTO oauth_clients(client_id,redirect_uris,registration_type)
          VALUES ('drill',ARRAY['https://example.test/callback'],'STATIC');
        INSERT INTO oauth_login_states(state_hash,nonce,flow_type,expires_at)
          VALUES ('pending','nonce','BROWSER_SSO',now()+interval '1 hour');
    """)
    return old


def credentials(env, stage):
    # A second, unused PKCE grant must still be present at capture.
    codes = "('source'),('unused')" if stage == "source" else "('restored')"
    sql(env, "-c", f"""
        INSERT INTO browser_sessions(session_hash,employee_id,expires_at)
          VALUES (encode(sha256('{stage}'),'hex'),'owner',now()+interval '1 hour');
        INSERT INTO oauth_authorization_codes(code_hash,client_id,employee_id,redirect_uri,
          code_challenge,code_challenge_method,scope,expires_at)
          SELECT encode(sha256(raw::bytea),'hex'),'drill','owner','https://example.test/callback',
             translate(rtrim(encode(sha256(repeat('a',43)::bytea),'base64'),'='),'+/','-_'),
             'S256','mcp:employee',now()+interval '1 hour' FROM (VALUES {codes}) codes(raw)
    """)
    if stage == "restored":
        sql(env, "-c", """
            INSERT INTO browser_sessions(session_hash,employee_id,expires_at)
              VALUES (encode(sha256('other.2'),'hex'),'other',now()+interval '1 hour');
        """)


def serve(env, stage, batch_digest):
    credentials(env, stage)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    # Keep issuer and audience constant. Only the signing key changes.
    env = dict(env, TOKEN_SECRET=secrets.token_hex(32), APP_BASE_URL="https://drill.example.test",
               HOST="127.0.0.1", PORT=str(port))
    with subprocess.Popen([binary, "serve"], env=env, stdout=sys.stderr) as proc:
        try:
            for _ in range(200):
                if proc.poll() is not None:
                    raise RuntimeError("Rust server stopped during startup")
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=1):
                        break
                except OSError:
                    time.sleep(.05)
            else:
                raise TimeoutError("Rust server did not start")
            print(json.dumps(dict(stage=stage, base=f"http://127.0.0.1:{port}",
                                  batch_digest=batch_digest)), flush=True)
            if input() != "stop":
                raise RuntimeError("Expected stopped writers")
        finally:
            proc.terminate()
            proc.wait(timeout=10)


def rejected(verify, reason):
    try:
        verify()
    except SystemExit as exc:
        assert reason in str(exc), exc
        return str(exc)
    else:
        raise AssertionError(f"Expected verification failure containing {reason!r}")


def reject_archive_members(root):
    work = root / "bad-archive"
    work.mkdir()
    for kind, name, reason in [
        (tarfile.SYMTYPE, "storage/symlink", "link"),
        (tarfile.LNKTYPE, "storage/hardlink", "link"),
        (tarfile.REGTYPE, "/storage/absolute", "path"),
        (tarfile.REGTYPE, "storage/../manifest.json", "path"),
    ]:
        with tarfile.open(work / "pair.tar", "w") as pair:
            member = tarfile.TarInfo(name)
            member.type = kind
            if member.islnk() or member.issym():
                member.linkname = "db.dump"
            pair.addfile(member)
        rejected(lambda: recovery["extract_pair"](work), reason)


def reject_storage_entries(verify, storage, pdf):
    entry = storage / "unexpected"
    entry.symlink_to(pdf)
    rejected(verify, "link")
    entry.unlink()
    os.mkfifo(entry)
    rejected(verify, "special file")
    entry.unlink()

    # A crash can leave either an incomplete file or a second name for the published PDF.
    partial = pdf.with_name(".00000000-0000-4000-8000-000000000001.staged")
    linked = pdf.with_name(".00000000-0000-4000-8000-000000000002.staged")
    partial.write_bytes(b"%PDF-")
    linked.hardlink_to(pdf)
    message = rejected(verify, "crash leftover")
    assert "stopped pair" in message and "remove" in message
    for path in (partial, linked):
        assert path.relative_to(storage).as_posix() in message
        path.unlink()
    verify()


def reject_corruption(verify, path):
    original = path.read_bytes()
    path.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
    try:
        rejected(verify, "hash")
    finally:
        path.write_bytes(original)
    verify()


def snapshot(env):
    # Compare every row before any deliberate invalidations or new access events.
    tables = sql(env, "-c", "SELECT tablename FROM pg_tables WHERE schemaname='public'")
    return {name: sql(env, "-c", f'SELECT to_jsonb(t) FROM "{name}" t ORDER BY 1').splitlines()
            for name in tables.decode().splitlines()}


def exercise(root, recipient):
    reject_archive_members(root)
    source, target = root / "source", root / "restored"
    source.mkdir()
    target.mkdir()
    archive = root / "backup.gpg"
    # Use the server's own pg_dump and pg_restore (local clients can be a different major).
    project = os.environ.get("COMPOSE_PROJECT_NAME")
    if not project:
        raise SystemExit("Export COMPOSE_PROJECT_NAME for the disposable recording project")
    postgres = ["docker", "compose", "-p", project, "exec", "-T", "postgres"]
    with database(source / "storage") as env:
        run(binary, "migrate", env=env)
        old = populate(env, source / "storage")
        members = sql(env, "-c", "COPY audit_batch_members TO STDOUT")
        assert members.endswith(b"\towner\t2026-11\n")
        serve(env, "source", hashlib.sha256(members).hexdigest())
        before = snapshot(env)
        for table in ("leave_previews", "employee_google_identities", "employee_credential_versions",
                      "leave_request_history", "payroll_roster", "import_reviews", "audit_batch_members"):
            assert before[table], table
        name = urlsplit(env["ADMIN_DATABASE_URL"]).path[1:]
        run(*postgres, "psql", "-Xq", "-U", "hr_admin", "-d", name, "-v", "ON_ERROR_STOP=1",
            "-c", (APP / "src/disposable.sql").read_text())
        (source / "db.dump").write_bytes(run(*postgres, "pg_dump", "-Fc", "-U", "hr_admin", name))
        with contextlib.redirect_stdout(sys.stderr):
            recovery["seal"](psql(env), source, archive, recipient)

    start = time.monotonic()
    recovery["unpack"](target, archive)
    storage = target / "storage"
    with database(storage) as env:
        # Send plain SQL through the guard in the very same psql session.
        restore = subprocess.check_output([*postgres, "pg_restore", "-f", "-"],
                                          cwd=ROOT, input=(target / "db.dump").read_bytes())
        subprocess.run(psql(env) + ["-f", "-"], input=restore, stdout=subprocess.DEVNULL, check=True)
        run(binary, "migrate", env=env)

        def verify():
            return recovery["verify"](psql(env), target, storage)

        assert verify() == 2
        manifest = json.loads((target / "manifest.json").read_text())
        file_count = len(manifest["files"])
        assert file_count == 3
        assert snapshot(env) == before, "row loss or change at cutover"
        probe_start = time.monotonic()
        reject_storage_entries(verify, storage, storage / old)
        reject_corruption(verify, storage / document)
        reject_corruption(verify, storage / old)
        sql(env, "-c", "UPDATE payslips SET employee_id='other'")
        rejected(verify, "owner")
        sql(env, "-c", "UPDATE payslips SET employee_id='owner'")
        sql(env, "-c", "UPDATE leave_request_history SET reason='changed'")
        rejected(verify, "history")
        sql(env, "-c", "UPDATE leave_request_history SET reason='Full day'")
        sql(env, "-c", "UPDATE audit_batch_members SET record_key='2026-12'")
        rejected(verify, "history")
        sql(env, "-c", "UPDATE audit_batch_members SET record_key='2026-11'")
        for privilege in ("SELECT", "SELECT (employee_id)", "UPDATE (record_key)"):
            sql(env, "-c", f"GRANT {privilege} ON audit_batch_members TO hr_app")
            rejected(verify, "append-only")
            sql(env, "-c", f"REVOKE {privilege} ON audit_batch_members FROM hr_app")
        for table in ("audit_log", "leave_request_history", "audit_batch_members"):
            sql(env, "-c", f"GRANT DELETE ON {table} TO hr_app")
            rejected(verify, "append-only")
            sql(env, "-c", f"REVOKE DELETE ON {table} FROM hr_app")
        verify()
        probe_time = time.monotonic() - probe_start
        recovery["invalidate"](psql(env))
        assert sql(env, "-c", """SELECT
            (SELECT count(*) FROM oauth_login_states),
            (SELECT count(*) FROM browser_sessions WHERE revoked_at IS NOT NULL),
            (SELECT count(*) FROM oauth_authorization_codes WHERE used_at IS NULL),
            (SELECT count(*) FROM oauth_refresh_tokens WHERE revoked_at IS NOT NULL)
        """).strip() == b"0|1|0|1"
        # Only in this disposable clone, exercise the Rust path guard with a real outside file.
        (target / "outside.pdf").write_bytes(b"%PDF-private")
        sql(env, "-c", """INSERT INTO payslips VALUES
            ('owner','2026-12',current_date,'../outside.pdf','owner')""")
        rejected(verify, "unsafe file")
        serve(env, "restored", manifest["audit_batch_members_sha256"])
        assert sql(env, "-c", """SELECT
            count(*) FILTER (WHERE action_name='restore_invalidate_credentials'),
            count(*) FILTER (WHERE outcome='FILE_READ'),
            count(*) FILTER (WHERE actor_employee_id='other' AND action_name='download_payslip'
                               AND outcome='FORBIDDEN') FROM audit_log
        """).strip() == b"1|2|1"
        after = sql(env, "-c", "SELECT to_jsonb(t) FROM audit_log t").splitlines()
        assert set(before["audit_log"]).issubset(after)
        elapsed = time.monotonic() - start
        print(f"Paired recovery through access checks: {elapsed - probe_time:.2f}s "
              f"({elapsed:.2f}s including fault injection), "
              f"{sum(map(len, before.values()))} identical rows, {file_count} files, zero loss",
              file=sys.stderr)


os.umask(0o077)
with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
    home = Path(tmp) / "gpg"
    home.mkdir()
    os.environ["GNUPGHOME"] = str(home)
    try:
        run("gpg", "--batch", "--pinentry-mode", "loopback", "--passphrase", "",
            "--quick-generate-key", "Drill <drill@example.test>", "rsa2048", "encr", "0")
        keys = run("gpg", "--with-colons", "--list-keys").decode().splitlines()
        exercise(Path(tmp), next(line.split(":")[9] for line in keys if line.startswith("fpr:")))
    finally:
        run("gpgconf", "--kill", "gpg-agent")
