"""Set HR_ALLOW_TEST_TRUNCATE=1. Run with python -I, DATABASE_URL and ADMIN_DATABASE_URL
pointing at a disposable local Postgres. Creates and drops two fresh databases.
Set COMPOSE_PROJECT_NAME, POSTGRES_PORT and DOCKER to use the server's pg_dump.
"""

import difflib
import http.client
import os
import re
import runpy
import subprocess
import sys
import tempfile
import tomllib
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch
from urllib.parse import urlsplit
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[3]
APP = ROOT / "rust/app"
DRIVER = APP / "target/debug/examples/foundation-check"
ALEMBIC = (sys.executable, "-I", APP / "tests/guarded_alembic.py")
RECORDING = ROOT / "rust/recording"


def run(*args, env=None):
    return subprocess.run(
        args, cwd=ROOT, env=env, stdout=subprocess.PIPE, check=True
    ).stdout


@contextmanager
def database(storage):
    if (
        os.environ.get("HR_ALLOW_TEST_TRUNCATE") != "1"
        or {"PGHOSTADDR", "PGSERVICE"} & os.environ.keys()
    ):
        raise ValueError("Set HR_ALLOW_TEST_TRUNCATE=1 and unset PGHOSTADDR and PGSERVICE")
    admin = os.environ["ADMIN_DATABASE_URL"]
    app = os.environ["DATABASE_URL"]
    for url in (admin, app):
        parts = urlsplit(url)
        if (
            parts.hostname not in ("localhost", "127.0.0.1", "::1")
            or parts.port in (None, 5439)
            or parts.query
            or parts.fragment
        ):
            raise ValueError("Use a local test URL with an explicit, dedicated port")
    admin_url, app_url = urlsplit(admin), urlsplit(app)
    if (admin_url.hostname, admin_url.port) != (app_url.hostname, app_url.port):
        raise ValueError("Expected the same host and port for both roles")
    name = "foundation_" + uuid4().hex
    run("createdb", "--maintenance-db", admin, name)
    try:
        run(
            "psql", admin, "-Xq", "-v", "ON_ERROR_STOP=1", "-c",
            f"COMMENT ON DATABASE {name} IS 'hr-leave-disposable-test'",
        )
        yield dict(
            {
                k: v
                for k, v in os.environ.items()
                if k.upper()
                not in {
                    "DATABASE_URL",
                    "ADMIN_DATABASE_URL",
                    "STORAGE_LOCAL_DIR",
                    "SESSION_COOKIE_NAME",
                }
            },
            ADMIN_DATABASE_URL=admin.rsplit("/", 1)[0] + "/" + name,
            DATABASE_URL=app.rsplit("/", 1)[0] + "/" + name,
            STORAGE_LOCAL_DIR=str(storage),
            SESSION_COOKIE_NAME="hr_session",
        )
    finally:
        run("dropdb", "--maintenance-db", admin, name)


def sql(env, *args):
    if env.get("HR_ALLOW_TEST_TRUNCATE") != "1":
        raise ValueError("Set HR_ALLOW_TEST_TRUNCATE=1")
    return run(
        "psql", env["ADMIN_DATABASE_URL"], "-XqAt", "-v", "ON_ERROR_STOP=1",
        "-f", APP / "src/disposable.sql", *args, env=env
    )


def schema(env):
    # Fix pg_dump's randomized psql delimiter so even its comments compare.
    args = ["--schema-only", "--restrict-key=FoundationCheck"]
    url = urlsplit(env["ADMIN_DATABASE_URL"])
    if os.environ.get("DOCKER"):
        assert (
            os.environ["COMPOSE_PROJECT_NAME"]
            and int(os.environ["POSTGRES_PORT"]) == url.port
        )
        return run(
            os.environ["DOCKER"],
            "compose",
            "exec",
            "-T",
            "postgres",
            "pg_dump",
            *args,
            "-U",
            url.username,
            url.path[1:],
        )
    return run("pg_dump", *args, url.geturl())


# Rust-only revisions after Python's head (ADR-124, ADR-126, ADR-127, ADR-128, ADR-131, ADR-138, ADR-173). Python's schema plus exactly
# these is what Rust's migrate leaves: each revision's SQL, both checks validated on a
# database with no bad rows, and the last stamp.
RUST_ONLY = [APP / "migrations/0004_leave_balance_invariants.sql", APP / "migrations/0005_preview_quotes.sql",
             APP / "migrations/0006_employee_identity.sql", APP / "migrations/0008_leave_request_history.sql",
             APP / "migrations/0009_import_reviews.sql",
             APP / "migrations/0010_audit_batch_members.sql",
             APP / "migrations/0011_oauth_code_family.sql"]
RUST_HEAD = "0011_oauth_code_family"
PYTHON_HEAD = "0003_leave_documents"
CHECKS = ("leave_balances_nonnegative", "leave_balances_within_entitlement")


def add_rust_only(env):
    validate = "; ".join(f"ALTER TABLE leave_balances VALIDATE CONSTRAINT {c}" for c in CHECKS)
    sql(
        env,
        *(a for f in RUST_ONLY for a in ("-f", f)),
        "-c",
        validate,
        "-c",
        f"UPDATE alembic_version SET version_num = '{RUST_HEAD}' WHERE version_num = '{PYTHON_HEAD}'",
    )


def to_python_head(env):
    """Undo exactly the Rust-only revisions, so Alembic sees a revision it knows."""
    drop = ", ".join(f"DROP CONSTRAINT {c}" for c in CHECKS)
    sql(
        env,
        "-c",
        "ALTER TABLE oauth_authorization_codes DROP COLUMN family_id; "
        "DROP TABLE audit_batch_members, import_reviews, payroll_roster, leave_request_history, employee_credential_versions, employee_google_identities; "
        "DROP FUNCTION lock_payroll_roster(); ALTER TABLE leave_previews DROP COLUMN remaining_before; "
        f"DROP VIEW leave_balance_discrepancies; ALTER TABLE leave_balances {drop}; "
        f"UPDATE alembic_version SET version_num = '{PYTHON_HEAD}' WHERE version_num = '{RUST_HEAD}'",
    )


def migrations(py, rs):
    for path in sorted((ROOT / "migrations/versions").glob("*.py")):
        with patch("alembic.op.execute") as execute:
            runpy.run_path(str(path))["upgrade"]()
            expected = b"".join(c.args[0].encode() for c in execute.call_args_list)
            assert (
                APP / "migrations" / (path.stem + ".sql")
            ).read_bytes() == expected, path
    run(*ALEMBIC, "upgrade", "head", env=py)
    run(DRIVER, "migrate", env=rs)
    add_rust_only(py)
    version = "SELECT version_num FROM alembic_version"
    assert schema(py) == schema(rs)
    assert sql(py, "-c", version) == sql(rs, "-c", version)
    for env in (py, rs):
        stamp = "SELECT xmin, version_num FROM alembic_version"
        before = sql(env, "-c", stamp)
        run(DRIVER, "migrate", env=env)
        assert sql(env, "-c", stamp) == before
    assert schema(py) == schema(rs)
    print("SQL bytes, schema, version and both no-op upgrades matched")

    # Fail the final revision. None of revision two or its stamp may survive.
    to_python_head(rs)
    run(*ALEMBIC, "downgrade", "0001_initial_schema", env=rs)
    sql(rs, "-c", "CREATE TABLE leave_documents (id int)")
    before = schema(rs), sql(rs, "-c", version)
    failed = subprocess.run(
        [DRIVER, "migrate"], env=rs, capture_output=True, check=False
    )
    assert failed.returncode == 1 and b"leave_documents" in failed.stderr, failed
    assert before == (schema(rs), sql(rs, "-c", version))
    sql(rs, "-c", "DROP TABLE leave_documents")
    # Empty ADMIN_DATABASE_URL falls through to the case-sensitive DATABASE_URL.
    run(
        DRIVER,
        "migrate",
        env=dict(rs, ADMIN_DATABASE_URL="", DATABASE_URL=rs["ADMIN_DATABASE_URL"]),
    )
    assert schema(py) == schema(rs)
    assert sql(py, "-c", version) == sql(rs, "-c", version)
    print(
        "Failed upgrade rolled back, then resumed from revision one via the URL fallback"
    )


def migration_urls(env):
    # Probe the actual installed dialects through migrations/env.py. All URLs
    # point at the same disposable database, already at head.
    url = env["ADMIN_DATABASE_URL"]
    rest = url.split("://", 1)[1]
    schemes = [
        "postgresql",
        "postgresql+psycopg",
        "postgres",
        "postgres+psycopg",
        "postgresql+psycopg2",
        "postgresql+asyncpg",
        "postgresql+pg8000",
        "POSTGRESQL",
        "postgresql+PSYCOPG",
        " postgresql",
        "foo",
    ]
    suffixes = [
        "?sslmode=disable",
        "?sslmode=",
        "?sslmode=DISABLE",
        "?sslmode=invalid",
        "?sslmode=prefer&sslmode=disable",
        "?application_name=test&sslmode=prefer",
        "?connect_timeout=2",
        "?connect_timeout=abc",
        "?foo=bar",
        "?foo=",
        "?service=missing",
        "?ssl-mode=disable",
        "?statement-cache-capacity=0",
        "?options[application_name]=test",
        "?keepalives=invalid",
        "?sslcertmode=invalid",
        "?sslcertmode=require",
        "?channel_binding=require",
        "?channel_binding=prefer",
        "?channel_binding=foo",
        "?sslnegotiation=bad",
        "?load_balance_hosts=foo",
        "?target_session_attrs=any",
        "?target_session_attrs=primary",
        "?target_session_attrs=standby",
        "?target_session_attrs=prefer-standby",
        "?target_session_attrs=read-write",
        "?target_session_attrs=read-only",
        "?target_session_attrs=foo",
        "?client_encoding=utf8",
        "?client_encoding=INVALID",
        "#fragment",
    ]
    parts = urlsplit(url)
    pair = f"host={parts.hostname}&port={parts.port}"
    suffixes.append(f"?{pair}&{pair}")
    urls = [f"{scheme}://{rest}" for scheme in schemes] + [url + s for s in suffixes]
    for candidate in urls:
        test_env = dict(env, ADMIN_DATABASE_URL=candidate)
        # Alembic stops at Python's head; start both from it, as Rust's upgrade is real.
        to_python_head(env)
        codes = [
            subprocess.run(
                cmd,
                cwd=ROOT,
                env=test_env,
                check=False,
                capture_output=True,
                timeout=15,
            ).returncode
            for cmd in ([*ALEMBIC, "upgrade", "head"], [DRIVER, "migrate"])
        ]
        assert codes[0] == codes[1], (candidate.replace(rest, "..."), codes)
        if codes[1]:
            add_rust_only(env)
    print(len(urls), "migration URL exit codes matched Alembic")


def invalid_versions(env):
    for statement, error in [
        (
            "INSERT INTO alembic_version VALUES ('0001_initial_schema')",
            b"multiple rows",
        ),
        (
            "TRUNCATE alembic_version; INSERT INTO alembic_version VALUES ('future')",
            b"unknown",
        ),
    ]:
        sql(env, "-c", statement)
        before = sql(env, "-c", "TABLE alembic_version")
        result = subprocess.run(
            [DRIVER, "migrate"], env=env, capture_output=True, check=False
        )
        assert result.returncode == 1 and error in result.stderr, result
        assert sql(env, "-c", "TABLE alembic_version") == before
    print("Multiple and unknown versions rejected without stamping")


def dump(env):
    return sql(env, "-f", RECORDING / "dump.sql").splitlines()


def normalize(data):
    data = re.sub(rb"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d(?:\.\d+)?(?=\+00)", b"[..]", data)
    return re.sub(
        rb"[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}",
        b"[..]",
        data,
    )


def files(root):
    return {p.relative_to(root): p.read_bytes() for p in root.rglob("*") if p.is_file()}


def seed(py, rs):
    for cmd, env in [
        ([sys.executable, "-I", "-m", "hr_leave_mcp.seed"], py),
        ([DRIVER, "seed"], rs),
    ]:
        invalid = subprocess.run(
            cmd, env=dict(env, SMTP_PORT=""), capture_output=True, check=False
        )
        assert invalid.returncode == 1 and not invalid.stdout and not dump(env)
    for case in ("seed-empty-database", "seed-seeded-database"):
        base = ROOT / "rust/jobs/rust/app-cases" / case
        expected = run(sys.executable, "-I", "-m", "hr_leave_mcp.seed", env=py)
        actual = run(DRIVER, "seed", env=rs)
        assert expected == actual == base.with_suffix(".stdout").read_bytes()
        rows = dump(rs)
        assert normalize(b"\n".join(dump(py))) == normalize(b"\n".join(rows))
        if case == "seed-empty-database":
            first = rows
        else:
            assert first == rows
        assert (
            files(Path(py["STORAGE_LOCAL_DIR"]))
            == files(Path(rs["STORAGE_LOCAL_DIR"]))
            == files(base.with_suffix(".out") / "storage")
        )
        print(case, len(rows), "rows, PDFs, stdout and exit code matched")


def forwarded_for(env, addr):
    # B10 (ADR-120): with no trusted ingress configured, a direct peer's
    # X-Forwarded-For is ignored and the socket peer is recorded. Python trusts
    # the header (owner-approved for main 0151-0153), so these are the values
    # Python mishandled: every expired-session visit audits 127.0.0.1, and a
    # signed-in visit records the same peer under ADR-138.
    headers = [
        b"\xa0203.0.113.9",
        b"\xe9",
        b"203.0.113.9, \xe9",
        b"\xa0",
        b"\xa0, 203.0.113.100",
        b", 203.0.113.100, 127.0.0.1",
        b", [2001:db8::1]:80",
        b"2001:db8::1",
        b"fe80::1%eth0",
        b"fe80::1%",
        b"fe80::1%%eth0",
        b"fe80::1%lo/1",
        b"192.0.2.1%eth0",
    ]
    cases = [(h, "expired", 200, b"127.0.0.1\n") for h in headers]
    cases.append((b"fe80::1%eth0", "alice", 200, b"127.0.0.1\n"))
    query = "SELECT host(client_ip) FROM audit_log ORDER BY timestamp_utc"
    before = sql(env, "-c", query)
    for header, session, status, audit in cases:
        conn = http.client.HTTPConnection(addr, timeout=5)
        headers = {
            "cookie": f"hr_session=rec-session-{session}",
            "x-forwarded-for": header,
        }
        conn.request("GET", "/", headers=headers)
        answer = conn.getresponse()
        assert answer.status == status, (header, answer.status)
        if status == 500:
            assert answer.read() == b"Internal Server Error"
        else:
            case = "0136-index-signed-in" if session == "alice" else "0001-index"
            assert (
                answer.read()
                == (ROOT / "rust/app-cases/http" / f"{case}.body").read_bytes()
            )
        conn.close()
        after = sql(env, "-c", query)
        assert after == before + audit, (header, after)
        before = after
    print(len(cases), "X-Forwarded-For responses and audit rows matched B10 (socket peer, ADR-120)")


def http_cases(env):
    sql(env, "-f", RECORDING / "fixtures.sql")
    before = dump(env)
    with subprocess.Popen([DRIVER, "serve"], env=env, stdout=subprocess.PIPE) as server:
        try:
            addr = server.stdout.readline().decode().strip()
            for path in sorted((ROOT / "rust/app-cases/http").glob("*.toml")):
                case = tomllib.loads(path.read_text())
                req, resp = case["request"], case["response"]
                if req["path"] not in ("/", "/health"):
                    continue
                conn = http.client.HTTPConnection(addr, timeout=5)
                conn.request(req["method"], req["path"], headers=req.get("headers", {}))
                answer = conn.getresponse()
                assert answer.status == resp["status"], path
                ignored = {
                    "date",
                    "server",
                    "content-length",
                    "transfer-encoding",
                    "connection",
                }
                headers = [
                    (k.lower(), v)
                    for k, v in answer.getheaders()
                    if k.lower() not in ignored
                ]
                if "allow" in resp["headers"]:
                    assert sorted(
                        x.strip() for x in answer.getheader("allow").split(",")
                    ) == ["GET", "HEAD"]
                    resp["headers"]["allow"] = answer.getheader("allow")
                assert sorted(headers) == sorted(resp["headers"].items()), (
                    path,
                    headers,
                )
                assert answer.read() == path.with_suffix(".body").read_bytes(), path
                conn.close()
                after = dump(env)
                diff = difflib.diff_bytes(difflib.unified_diff, before, after, n=0)
                effects = b"db\n" + b"".join(
                    line + b"\n"
                    for line in diff
                    if line[:1] in (b"+", b"-")
                    and not line.startswith((b"+++", b"---"))
                )
                assert (
                    normalize(effects) == path.with_suffix(".effects").read_bytes()
                ), (path, effects)
                before = after
                print(path.stem, "status, headers, body and database effects matched")
            forwarded_for(env, addr)
        finally:
            server.terminate()


if __name__ == "__main__":
    run(
        "cargo",
        "build",
        "--manifest-path",
        APP / "Cargo.toml",
        "--example",
        "foundation-check",
    )
    with (
        tempfile.TemporaryDirectory() as tmp,
        database(Path(tmp) / "py") as py,
        database(Path(tmp) / "rs") as rs,
    ):
        migrations(py, rs)
        migration_urls(rs)
        seed(py, rs)
        http_cases(rs)
        invalid_versions(rs)
