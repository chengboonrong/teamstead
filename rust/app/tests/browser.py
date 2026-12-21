"""Compare the browser domain calls and CSRF uploads on two fresh local databases.

Set HR_ALLOW_TEST_TRUNCATE=1. Run with python -I, DATABASE_URL and ADMIN_DATABASE_URL pointing
at a dedicated Postgres instance. Reuses the foundation test's create/drop guard.
Calls download_payslip_pdf, get_document_upload_context, upload_leave_document
and record_auth_failure, then compares their results, the audit, leave and
document rows, and the files in private storage.
"""

import hashlib
import json
import os
import runpy
import shutil
import tempfile
from pathlib import Path
from unittest.mock import patch

from starlette.testclient import TestClient

from hr_leave_mcp.db import Database
from hr_leave_mcp.domain import DomainError, LeaveDomainService
from hr_leave_mcp.storage import LocalPrivateStorage

helpers = runpy.run_path(str(Path(__file__).with_name("foundation.py")))
database = helpers["database"]
run = helpers["run"]
sql = helpers["sql"]
recording = helpers["RECORDING"]

R = "5eed0000-0000-8000-8000-000000000"
PDF = b"%PDF-1.4\n% doc\n%%EOF\n"
PNG = b"\x89PNG\r\n\x1a\n" + b"\x00" * 8
JPEG = b"\xff\xd8\xff\xe0 jpeg"
CALLS = [
    ("download", "emp-alice", "2026-11", None, " 192.0.2.7 "),
    ("download", "emp-alice", "2026-10", None, None),
    ("download", "emp-alice", "2026-09", None, None),
    ("download", "emp-alice", "2099-01", None, "2001:db8::1"),
    ("download", "emp-bob", "2026-10", None, None),
    ("download", "emp-sam", "2026-11", None, None),
    ("download", "unknown", "2026-11", None, None),
    ("download", "emp-alice", "héllo wörld", None, None),
    ("download", "emp-alice", "../2026-11", None, None),
    ("context", "emp-alice", R + "103", None, "127.0.0.1"),
    ("context", "emp-alice", (R + "10e").upper(), None, None),
    ("context", "emp-alice", "nope", None, None),
    ("context", "emp-bob", R + "103", None, None),
    ("context", "emp-alice", R + "101", None, None),
    ("context", "emp-alice", R + "fff", None, None),
    ("context", "emp-sam", R + "103", None, None),
    ("upload", "emp-alice", R + "103", PDF, "127.0.0.1"),
    ("upload", "emp-alice", R + "103", PDF, None),
    ("upload", "emp-alice", R + "108", b"", None),
    ("upload", "emp-alice", R + "108", b"GIF89a", None),
    ("upload", "emp-alice", R + "108", (b"%PDF-", 10 * 1024 * 1024), None),
    ("upload", "emp-alice", R + "108", PNG, None),
    ("upload", "emp-bob", R + "10e", PDF, None),
    ("upload", "emp-alice", "nope", PDF, None),
    ("upload", "emp-alice", R + "fff", PDF, None),
    ("upload", "emp-alice", (R + "10e").upper(), JPEG, " 10.0.0.1 "),
    ("upload", "emp-sam", R + "10e", PDF, None),
    ("csrf", "emp-alice", None, None, "192.0.2.9"),
]


def outcome(domain, kind, actor, key, data, ip):
    if isinstance(data, tuple):
        data = data[0] + b"x" * data[1]
    try:
        if kind == "download":
            meta, pdf = domain.download_payslip_pdf(actor, key, client_ip=ip)
            return {
                "period_id": meta.period_id,
                "file_key": meta.file_key,
                "pay_date": str(meta.pay_date),
                "sha256": hashlib.sha256(pdf).hexdigest(),
            }
        if kind == "context":
            item = domain.get_document_upload_context(actor, key, client_ip=ip)
            return item.model_dump(mode="json")
        if kind == "upload":
            item = domain.upload_leave_document(actor, key, data=data, client_ip=ip)
            return item.model_dump(mode="json")
        domain.record_auth_failure(
            source="WEB_ROUTE",
            action_name="upload_leave_document_csrf",
            actor_employee_id=actor,
            client_ip=ip,
        )
        return None
    except DomainError as exc:
        return {"error": exc.message, "status": exc.status_code}


def run_reference(url, storage):
    db = Database(url)
    try:
        domain = LeaveDomainService(db, storage=LocalPrivateStorage(storage))
        return [
            [
                {
                    "kind": kind,
                    "actor": actor,
                    "key": key,
                    # [prefix, count of b"x" after it], to keep the environment small.
                    "data": None
                    if data is None
                    else [(data[0] if isinstance(data, tuple) else data).hex(),
                          data[1] if isinstance(data, tuple) else 0],
                    "ip": ip,
                },
                outcome(domain, kind, actor, key, data, ip),
            ]
            for kind, actor, key, data, ip in CALLS
        ]
    finally:
        db.close()


def csrf_routes(env):
    from hr_leave_mcp.main import build_app

    cases = []
    with patch.dict(os.environ, env | {"SMTP_HOST": ""}):
        app = build_app()
        with TestClient(app, raise_server_exceptions=False) as client:
            for ip, filename, extra in [
                ("192.0.2.10", b"a.txt", "Content-Type: täxt\r\n".encode()),
                ("192.0.2.11", b"\x85", b""),
            ]:
                body = (
                    b'--b\r\nContent-Disposition: form-data; name="csrf_token"; filename="'
                    + filename + b'"\r\n' + extra + b"\r\nx\r\n--b--\r\n"
                )
                path = f"/leave/{R}103/document"
                headers = {
                    "content-type": "multipart/form-data; boundary=b",
                    "cookie": "hr_session=rec-session-alice",
                    "x-forwarded-for": ip,
                }
                r = client.post(path, headers=headers, content=body)
                response_headers = dict(r.headers)
                if r.status_code != 500:  # ADR-125 applies to page responses.
                    assert response_headers["referrer-policy"] == "no-referrer"
                    response_headers["referrer-policy"] = "same-origin"
                cases.append({
                    "path": path,
                    "headers": headers,
                    "body_hex": body.hex(),
                    "status": r.status_code,
                    "response_headers": response_headers,
                    "text": r.text,
                })
        app.state.db.close()
    return cases


snapshot = """
SELECT source,action_name,actor_employee_id,actor_email,client_ip,target_record_id,outcome
FROM audit_log ORDER BY timestamp_utc;
SELECT request_id,file_key,content_type,size_bytes,uploaded_by FROM leave_documents ORDER BY request_id;
SELECT id,status,document_status FROM leave_requests ORDER BY id;
"""


def files(root):
    return sorted(
        (str(p.relative_to(root)), hashlib.sha256(p.read_bytes()).hexdigest())
        for p in Path(root).rglob("*")
        if p.is_file()
    )


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        stores = [Path(tmp) / "py", Path(tmp) / "rs"]
        for store in stores:
            shutil.copytree(recording / "storage", store)
        with database(stores[0]) as py, database(stores[1]) as rs:
            for env in (py, rs):
                run(*helpers["ALEMBIC"], "upgrade", "head", env=env)
                sql(env, "-f", recording / "seed.sql", "-f", recording / "fixtures.sql")
            cases = run_reference(py["DATABASE_URL"], stores[0])
            routes = csrf_routes(py)
            assert [case["status"] for case in routes] == [500, 403]
            run(
                "cargo",
                "test",
                "--manifest-path",
                "rust/app/Cargo.toml",
                "--bins",
                "browser_against_python",
                "--",
                "--ignored",
                env=rs | {
                    "BROWSER_CASES": json.dumps(cases),
                    "BROWSER_ROUTES": json.dumps(routes),
                },
            )
            expected = sql(py, "-P", "null=<null>", "-c", snapshot)
            actual = sql(rs, "-P", "null=<null>", "-c", snapshot)
            # The domain call above used .9. Only the escaped filename adds a route failure.
            csrf_ips = sql(py, "-c", """
                SELECT client_ip FROM audit_log WHERE source='WEB_ROUTE'
                AND action_name='upload_leave_document_csrf' ORDER BY timestamp_utc
            """)
            assert csrf_ips.splitlines() == [b"192.0.2.9", b"192.0.2.11"], csrf_ips
            # ADR-120: the route must audit the socket peer. The direct domain
            # call still uses its explicit IP, and every other field must match.
            row = b"WEB_ROUTE|upload_leave_document_csrf|emp-alice|<null>|192.0.2.11|<null>|FORBIDDEN"
            assert expected.splitlines().count(row) == 1
            expected = expected.replace(row, row.replace(b"192.0.2.11", b"127.0.0.1"))
            assert actual == expected, (actual, expected)
        assert files(stores[1]) == files(stores[0]), (files(stores[1]), files(stores[0]))
        print(
            f"{len(cases)} calls, {len(routes)} CSRF uploads, audit, leave and document rows "
            "and stored files matched with ADR-120 and ADR-125"
        )
