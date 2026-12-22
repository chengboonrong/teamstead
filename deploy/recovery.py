"""Back up a stopped pair, rehearse recovery or verify a restored Compose project."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import time

DEPLOY = Path(__file__).resolve().parent
PSQL = ["psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-U", "hr_admin", "-d", "teamstead"]
ROWS = """
SELECT json_build_array('payslip', employee_id, period_id, uploaded_by, file_key, NULL)::text
FROM payslips
UNION ALL
SELECT json_build_array('document', r.employee_id, request_id, uploaded_by, file_key, size_bytes)::text
FROM leave_documents JOIN leave_requests r ON r.id = request_id
"""


def output(cmd):
    return subprocess.check_output(cmd, text=True).splitlines()


def manifest(psql, storage):
    """Bind owners, keys and the whole storage tree (including old versions)."""
    if storage.is_symlink() or not storage.is_dir():
        raise SystemExit("Expected a storage directory without symlinks")
    paths = []
    staged = []
    for directory, dirs, names in storage.walk(on_error=raise_error):
        if any((directory / name).is_symlink() for name in dirs):
            raise SystemExit("Unexpected link in storage")
        for name in names:
            path = directory / name
            if path.is_symlink() or not path.is_file():
                raise SystemExit("Unexpected link or special file in storage")
            relative = path.relative_to(storage)
            if relative.match("payslips/*/*/.*.staged") and len(relative.parts) == 4:
                staged.append(relative.as_posix())
            paths.append(relative)
    if staged:
        raise SystemExit("Payslip crash leftovers. On the stopped pair, remove only these "
                         "staging files and retry.\n" + "\n".join(sorted(staged)))

    files = {}
    for relative in paths:
        with (storage / relative).open("rb") as file:
            digest = hashlib.file_digest(file, "sha256").hexdigest()
        if relative.parts[0] == "payslips" and len(relative.parts) == 4:
            if relative.name != digest + ".pdf":
                raise SystemExit("Immutable payslip hash mismatch")
        files[relative.as_posix()] = digest

    rows = [json.loads(line) for line in output(psql + ["-c", ROWS])]
    for kind, owner, record, uploader, key, size in rows:
        if key not in files or any("/" in field or field in ("", ".", "..")
                                   for field in (owner, record, uploader)):
            raise SystemExit("Missing or unsafe file in database inventory")
        if kind == "payslip":
            base = f"payslips/{record}/{owner}"
            if key not in (base + ".pdf", f"{base}/{files[key]}.pdf"):
                raise SystemExit("Payslip key does not match its owner and period")
        else:
            base = f"leave-documents/{uploader}/{record}"
            if key not in (base + ext for ext in (".pdf", ".png", ".jpg")):
                raise SystemExit("Document key does not match its uploader and request")
            if (storage / key).stat().st_size != size:
                raise SystemExit("Document length differs from database")

    return {"rows": sorted(rows), "files": files,
            "audit_sha256": history_digest(psql, "audit_log", "event_id"),
            "audit_batch_members_sha256": history_digest(
                psql, "audit_batch_members", "event_id, employee_id, record_key", readable=False),
            "leave_history_sha256": history_digest(psql, "leave_request_history", "id")}


def history_digest(psql, table, primary_key, *, readable=True):
    # A column grant alone would expose protected membership to the app.
    access = ("has_table_privilege('hr_app',oid,'SELECT')" if readable else
              "NOT has_any_column_privilege('hr_app',oid,'SELECT')")
    grants = f"""SELECT {access}
        AND has_table_privilege('hr_app',oid,'INSERT')
        AND NOT pg_has_role('hr_app',relowner,'MEMBER')
        AND NOT has_table_privilege('hr_app',oid,'UPDATE,DELETE,TRUNCATE,TRIGGER')
        AND NOT has_any_column_privilege('hr_app',oid,'UPDATE')
        FROM pg_class WHERE oid = 'public.{table}'::regclass"""
    if output(psql + ["-c", grants]) != ["t"]:
        raise SystemExit(f"Expected append-only grants on {table}")
    history = f"""SET TIME ZONE 'UTC'; SET DateStyle = 'ISO, YMD';
        COPY (SELECT * FROM public.{table} ORDER BY {primary_key}) TO STDOUT"""
    with subprocess.Popen(psql + ["-c", history], stdout=subprocess.PIPE) as proc:
        digest = hashlib.file_digest(proc.stdout, "sha256").hexdigest()
        if proc.wait():
            raise SystemExit(f"Cannot read {table}")
    return digest


def raise_error(error):
    raise error


def verify(psql, work, storage):
    expected = json.loads((work / "manifest.json").read_text())
    if manifest(psql, storage) != expected:
        raise SystemExit("Restored rows, file hashes or history differ from manifest")
    return len(expected["rows"])


def invalidate(psql):
    with (DEPLOY / "invalidate-restored.sql").open("rb") as script:
        subprocess.run(psql + ["-f", "-"], stdin=script, check=True)


def stopped_project(project):
    if not re.fullmatch(r"[a-z0-9][a-z0-9_-]*", project):
        raise SystemExit("Provide the restored Compose project name")
    compose = ["docker", "compose", "-p", project, "-f", str(DEPLOY / "compose.yaml")]
    running = output(compose + ["ps", "--services", "--status", "running"])
    if set(running) != {"postgres"}:
        raise SystemExit("Stop all production writers and leave only postgres running")
    return compose


def copy_storage(compose, storage):
    storage.mkdir()
    subprocess.run(compose + ["cp", "app:/data/storage/.", storage], check=True)


def backup(work, archive, recipient):
    # Trust is established out of band. Never let GPG match a name or short ID.
    if not re.fullmatch(r"[0-9a-fA-F]{40}(?:[0-9a-fA-F]{24})?", recipient):
        raise SystemExit("Provide the verified full GPG recipient fingerprint")
    compose = stopped_project("teamstead")
    db = compose + ["exec", "-T", "postgres"]
    with (work / "db.dump").open("wb") as dump:
        subprocess.run(db + ["pg_dump", "-Fc", "-U", "hr_admin", "teamstead"],
                       stdout=dump, check=True)
    copy_storage(compose, work / "storage")
    seal(db + PSQL, work, archive, recipient)


def seal(psql, work, archive, recipient):
    inventory = manifest(psql, work / "storage")
    (work / "manifest.json").write_text(json.dumps(inventory))
    with tarfile.open(work / "pair.tar", "w") as pair:
        for name in ("db.dump", "storage", "manifest.json"):
            pair.add(work / name, arcname=name)
    subprocess.run(["gpg", "--batch", "--trust-model", "always", "--encrypt",
                    "--recipient", recipient, "--output", archive, work / "pair.tar"], check=True)
    print(f"Encrypted backup created with {len(inventory['rows'])} database file references")


def unpack(work, archive):
    subprocess.run(["gpg", "--batch", "--output", work / "pair.tar",
                    "--decrypt", archive], check=True)
    extract_pair(work)


def extract_pair(work):
    with tarfile.open(work / "pair.tar") as pair:
        for member in pair:
            path = Path(member.name)
            if path.is_absolute() or ".." in path.parts or not (
                member.name in ("manifest.json", "db.dump") or path.is_relative_to("storage")
            ):
                raise SystemExit("Unexpected path in archive")
            if not (member.isdir() or member.isfile()):
                raise SystemExit("Unexpected link or special file in archive")
            pair.extract(member, work, filter="data")


def verify_project(work, archive, project):
    unpack(work, archive)
    compose = stopped_project(project)
    # Compare the actual restored volume, never the archive's own copy of storage.
    storage = work / "restored"
    copy_storage(compose, storage)
    count = verify(compose + ["exec", "-T", "postgres"] + PSQL, work, storage)
    print(f"Verified {count} references, storage and histories on {project}.")


def drill(work, archive):
    start = time.monotonic()
    unpack(work, archive)
    # No externally supplied DSN, port, volume, application or outbound network.
    container, = output([
        "docker", "run", "--rm", "-d", "--network", "none",
        "--tmpfs", "/var/lib/postgresql/data", "-e", "POSTGRES_HOST_AUTH_METHOD=trust",
        "-e", "POSTGRES_USER=hr_admin", "-e", "POSTGRES_DB=teamstead",
        "postgres:16.16-alpine@sha256:e7642ac3e515e24afb33f63eb6a21f3326e4c0ae6110129f5ef206ee48502c93",
    ])
    db = ["docker", "exec", "-i", container]
    try:
        for _ in range(60):
            if subprocess.run(db + ["pg_isready", "-q", "-h", "127.0.0.1",
                                    "-U", "hr_admin", "-d", "teamstead"]).returncode == 0:
                break
            time.sleep(1)
        else:
            raise SystemExit("Isolated Postgres failed to start")
        subprocess.run(db + PSQL + ["-c", "CREATE ROLE hr_app NOLOGIN"], check=True)
        with (work / "db.dump").open("rb") as dump:
            subprocess.run(db + ["pg_restore", "--exit-on-error", "-U", "hr_admin",
                                 "-d", "teamstead"], stdin=dump, check=True)
        count = verify(db + PSQL, work, work / "storage")
        invalidate(db + PSQL)
        print(f"Verified {count} references, storage and audit history, invalidated "
              f"restored grants in {time.monotonic() - start:.2f}s. Rotate TOKEN_SECRET before use.")
    finally:
        subprocess.run(["docker", "stop", container], check=True, stdout=subprocess.DEVNULL)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    create = commands.add_parser("backup")
    create.add_argument("archive", type=Path)
    create.add_argument("recipient", help="trusted GPG encryption key fingerprint")
    commands.add_parser("drill").add_argument("archive", type=Path)
    check = commands.add_parser("verify", help="read-only check of a restored production project")
    check.add_argument("archive", type=Path)
    check.add_argument("--project", required=True, help="restored Compose project name")
    args = parser.parse_args()
    if args.archive.resolve().is_relative_to(DEPLOY.parent):
        parser.error("keep archives outside the repository")
    scratch = os.environ.get("TMPDIR")
    if not scratch or Path(scratch).resolve().is_relative_to(DEPLOY.parent):
        parser.error("set TMPDIR to an encrypted scratch directory outside the repository")
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="leave-recovery-", dir=scratch) as temp:
        if args.action == "backup":
            backup(Path(temp), args.archive, args.recipient)
        elif args.action == "verify":
            verify_project(Path(temp), args.archive, args.project)
        else:
            drill(Path(temp), args.archive)
