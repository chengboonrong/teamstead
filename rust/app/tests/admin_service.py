"""Compare HRAdminDomainService calls on two fresh local databases.

Set HR_ALLOW_TEST_TRUNCATE=1. Run with python -I, DATABASE_URL and ADMIN_DATABASE_URL pointing
at a dedicated Postgres instance. Reuses the foundation test's create/drop guard.
Python runs the calls on one database, the Rust admin service the same calls on
the other (the ignored test admin_service_against_python); the results and the
tables they touch must match.
"""

import hashlib
import hmac
import io
import os
import json
import re
import runpy
import tempfile
import zipfile
from pathlib import Path

from hr_leave_mcp.admin_domain import BulkUploadError, HRAdminDomainService
from hr_leave_mcp.admin_routes import _json_safe
from hr_leave_mcp.db import Database
from hr_leave_mcp.domain import DomainError, LeaveDomainService
from hr_leave_mcp.storage import LocalPrivateStorage

helpers = runpy.run_path(str(Path(__file__).with_name("foundation.py")))
database = helpers["database"]
run = helpers["run"]
sql = helpers["sql"]
recording = helpers["RECORDING"]

HR = "emp-hr"
PDF = b"%PDF-1.4 payslip"


def rid(n):
    return f"5eed0000-0000-8000-8000-{n:012x}"


def zip_hex(files):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        for name, data in files:
            z.writestr(name, data)
    return buf.getvalue().hex()


def emp(employee_id, **kw):
    return dict(
        employee_id=employee_id,
        work_email=kw.get("work_email", f"{employee_id}@acme.test"),
        full_name=kw.get("full_name", "New Person"),
        department=kw.get("department", "Ops"),
        status=kw.get("status", "ACTIVE"),
        reporting_manager_id=kw.get("reporting_manager_id"),
        is_hr_admin=kw.get("is_hr_admin", False),
    )


# [method, arguments]; years, limits and day counts are the strings the routes pass on.
CASES = [
    ["list_employees", {"actor_id": "emp-bob"}],
    ["list_employees", {"actor_id": HR}],
    ["upsert_employee", {"actor_id": HR, **emp("emp-new", reporting_manager_id="emp-hr")}],
    ["upsert_employee", {"actor_id": HR, **emp("emp-new", full_name="  Renamed  ", is_hr_admin=True)}],
    ["upsert_employee", {"actor_id": HR, **emp("emp-x", work_email="not-an-email")}],
    ["upsert_employee", {"actor_id": HR, **emp("emp-x", status="BOGUS")}],
    ["upsert_employee", {"actor_id": HR, **emp("emp-x", reporting_manager_id="nobody")}],
    ["upsert_employee", {"actor_id": HR, **emp("emp-x", reporting_manager_id="emp-x")}],
    ["upsert_employee", {"actor_id": HR, **emp("", work_email="")}],
    ["list_leave_types", {"actor_id": HR}],
    ["upsert_leave_type", {"actor_id": HR, "code": " study ", "display_name": "Study", "chat_label": "Study leave", "requires_document": True}],
    ["upsert_leave_type", {"actor_id": HR, "code": "bad code!", "display_name": "X", "chat_label": "X", "requires_document": False}],
    ["upsert_leave_type", {"actor_id": HR, "code": "", "display_name": "", "chat_label": "", "requires_document": False}],
    ["list_leave_balances", {"actor_id": HR, "year": None}],
    ["list_leave_balances", {"actor_id": HR, "year": "2026"}],
    ["upsert_leave_balance", {"actor_id": HR, "employee_id": "emp-carol", "leave_type": "unpaid", "year": "2027", "entitled_days": "10", "used_days": None}],
    ["upsert_leave_balance", {"actor_id": HR, "employee_id": "emp-alice", "leave_type": "ANNUAL", "year": "2027", "entitled_days": "12.5", "used_days": "1.5"}],
    ["upsert_leave_balance", {"actor_id": HR, "employee_id": "emp-alice", "leave_type": "ANNUAL", "year": "2027", "entitled_days": "0.25", "used_days": None}],
    ["upsert_leave_balance", {"actor_id": HR, "employee_id": "emp-alice", "leave_type": "ANNUAL", "year": "2027", "entitled_days": "abc", "used_days": None}],
    ["upsert_leave_balance", {"actor_id": HR, "employee_id": "emp-alice", "leave_type": "ANNUAL", "year": "2027", "entitled_days": "-1", "used_days": None}],
    ["upsert_leave_balance", {"actor_id": HR, "employee_id": "nobody", "leave_type": "ANNUAL", "year": "2027", "entitled_days": "1", "used_days": None}],
    ["upsert_leave_balance", {"actor_id": HR, "employee_id": "emp-alice", "leave_type": "NOPE", "year": "2027", "entitled_days": "1", "used_days": " "}],
    ["import_opening_balances_csv", {"actor_id": HR, "csv_text": "employee_id,leave_type,year,entitled_days,used_days\nemp-alice,ANNUAL,2028,14,2.5\nemp-bob,sick,2028,10,\n"}],
    ["import_opening_balances_csv", {"actor_id": HR, "csv_text": "employee_id,year\nemp-alice,2028\n"}],
    ["import_opening_balances_csv", {"actor_id": HR, "csv_text": "employee_id,leave_type,year,entitled_days\nnobody,ANNUAL,2028,1\n"}],
    ["import_opening_balances_csv", {"actor_id": HR, "csv_text": ""}],
    ["list_holidays", {"actor_id": HR, "year": None}],
    ["list_holidays", {"actor_id": HR, "year": "2026"}],
    ["upsert_holiday", {"actor_id": HR, "holiday_date": "2026-12-31", "name": " New Year's Eve "}],
    ["upsert_holiday", {"actor_id": HR, "holiday_date": "2026-13-01", "name": "Bad"}],
    ["upsert_holiday", {"actor_id": HR, "holiday_date": "2026-12-30", "name": ""}],
    ["delete_holiday", {"actor_id": HR, "holiday_date": "2026-12-31"}],
    ["delete_holiday", {"actor_id": HR, "holiday_date": "2026-12-31"}],
    ["delete_holiday", {"actor_id": HR, "holiday_date": "nope"}],
    ["list_all_leave_requests", {"actor_id": HR, "status": None, "year": None}],
    ["list_all_leave_requests", {"actor_id": HR, "status": " pending_approval ", "year": "2026"}],
    ["list_all_leave_requests", {"actor_id": HR, "status": "bogus", "year": None}],
    ["cancel_leave_request_as_hr", {"actor_id": HR, "request_id": rid(0x104), "note": " Overlap "}],
    ["cancel_leave_request_as_hr", {"actor_id": HR, "request_id": rid(0x104), "note": None}],
    ["cancel_leave_request_as_hr", {"actor_id": HR, "request_id": rid(0x105), "note": None}],
    ["cancel_leave_request_as_hr", {"actor_id": HR, "request_id": "bad", "note": None}],
    ["cancel_leave_request_as_hr", {"actor_id": HR, "request_id": rid(0x199), "note": None}],
    ["correct_approved_leave_days", {"actor_id": HR, "request_id": rid(0x10B), "new_working_days": "0.5", "note": "fix"}],
    ["correct_approved_leave_days", {"actor_id": HR, "request_id": rid(0x10B), "new_working_days": "0", "note": None}],
    ["correct_approved_leave_days", {"actor_id": HR, "request_id": rid(0x10B), "new_working_days": "500", "note": None}],
    ["correct_approved_leave_days", {"actor_id": HR, "request_id": rid(0x101), "new_working_days": "1", "note": None}],
    ["correct_approved_leave_days", {"actor_id": HR, "request_id": rid(0x10B), "new_working_days": "abc", "note": None}],
    ["list_all_payslips", {"actor_id": HR, "period_id": None}],
    ["list_all_payslips", {"actor_id": HR, "period_id": " 2026-11 "}],
    ["bulk_upload_payslips_zip", {"actor_id": HR, "period_id": "2027-01", "pay_date": "2027-01-31", "zip_hex": zip_hex([("emp-alice.pdf", PDF), ("dir/emp-bob.PDF", PDF), ("__MACOSX/x.pdf", b""), ("notes.txt", b"x")])}],
    ["bulk_upload_payslips_zip", {"actor_id": HR, "period_id": "2027-02", "pay_date": "2027-02-28", "zip_hex": zip_hex([("emp-alice.pdf", PDF), ("nobody.pdf", PDF)])}],
    ["bulk_upload_payslips_zip", {"actor_id": HR, "period_id": "2027-13", "pay_date": "2027-02-28", "zip_hex": zip_hex([("emp-alice.pdf", PDF)])}],
    ["bulk_upload_payslips_zip", {"actor_id": HR, "period_id": "2027-03", "pay_date": "2027-03-31", "zip_hex": "00"}],
    ["bulk_upload_payslips_zip", {"actor_id": HR, "period_id": "2027-03", "pay_date": "2027-03-31", "zip_hex": zip_hex([("emp-alice.pdf", b"not a pdf")])}],
    # ADR-121: one accepted batch, so the published key is compared.
    ["bulk_upload_payslips_zip", {"actor_id": HR, "period_id": "2027-04", "pay_date": "2027-04-30", "zip_hex": zip_hex([("emp-alice.pdf", PDF), ("emp-bob.pdf", PDF + b" bob")])}],
    ["list_all_payslips", {"actor_id": HR, "period_id": "2027-01"}],
    ["list_recent_audit_events", {"actor_id": HR, "limit": "7"}],
    ["list_recent_audit_events", {"actor_id": "emp-bob", "limit": "7"}],
]


# Route checks: a multipart part with a filename is an UploadFile, and str() of it is its repr.
TOKEN_SECRET = "admin-service-check-secret"
COOKIE = "rec-session-hr"
CSRF = hmac.new(TOKEN_SECRET.encode(), f"hr-admin-csrf:{COOKIE}".encode(), hashlib.sha256).hexdigest()


def multipart(*parts):
    """parts: (name, value, filename or None, extra header lines)."""
    out = b""
    for name, value, filename, extra in parts:
        disposition = f'form-data; name="{name}"'
        if filename is not None:
            disposition += f'; filename="{filename}"'
        head = f"Content-Disposition: {disposition}\r\n" + "".join(f"{h}\r\n" for h in extra)
        out += b"--XyZ\r\n" + head.encode() + b"\r\n" + value.encode() + b"\r\n"
    return out + b"--XyZ--\r\n"


def employee(**over):
    fields = {"employee_id": "emp-file", "work_email": "file@acme.test", "full_name": "F", "department": "Ops", "status": "ACTIVE"}
    return [over.get(k, (k, v, None, [])) for k, v in fields.items()]


ROUTES = [
    # An ASCII file as the CSRF token: a mismatch, so the audit row and 403.
    [("csrf_token", "x", "a.txt", ["Content-Type: text/plain"]), *employee()],
    # A non-ASCII filename: compare_digest raises, a 500 without the audit row.
    [("csrf_token", "x", "\u00e4.txt", []), *employee()],
    # A file where text is read: the repr goes on and comes back in the validation error.
    [("csrf_token", CSRF, None, []), *employee(status=("status", "x", "s.txt", ["Content-Type: text/plain"]))],
    # A repeated part header: Headers prints the raw byte pairs.
    [("csrf_token", CSRF, None, []), *employee(status=("status", "x", "s'.txt", ["X-A: 1", "X-A: \t2"]))],
]
ROUTE_CASES = [
    {"path": "/admin/employees", "content_type": "multipart/form-data; boundary=XyZ", "body_hex": multipart(*parts).hex()}
    for parts in ROUTES
]
ROUTE_HEADERS = ("content-type", "cache-control", "pragma", "x-content-type-options", "referrer-policy")


def python_routes(env):
    os.environ.update(
        {k: env[k] for k in ("DATABASE_URL", "ADMIN_DATABASE_URL", "STORAGE_LOCAL_DIR")},
        TOKEN_SECRET=TOKEN_SECRET,
        SESSION_COOKIE_NAME="hr_session",
        SMTP_HOST="",
    )
    from starlette.testclient import TestClient

    from hr_leave_mcp.main import build_app

    app = build_app()
    client = TestClient(app, raise_server_exceptions=False)
    out = []
    for case in ROUTE_CASES:
        r = client.post(
            case["path"],
            content=bytes.fromhex(case["body_hex"]),
            headers={
                "content-type": case["content_type"],
                "accept": "application/json",
                "cookie": f"hr_session={COOKIE}",
                "x-forwarded-for": "192.0.2.9",
            },
        )
        headers = dict(r.headers)
        if r.status_code != 500:  # ADR-125 applies to page responses.
            assert headers["referrer-policy"] == "no-referrer"
            headers["referrer-policy"] = "same-origin"
        out.append([r.status_code, [[h, headers.get(h)] for h in ROUTE_HEADERS], r.text])
    app.state.db.close()
    print(json.dumps(out, ensure_ascii=False))
    return out


def call(service, method, args):
    args = dict(args)
    if "zip_hex" in args:
        args["zip_bytes"] = bytes.fromhex(args.pop("zip_hex"))
    for key in ("year", "limit"):
        if args.get(key) is not None:
            args[key] = int(args[key])
    try:
        return _json_safe(getattr(service, method)(**args))
    except BulkUploadError as exc:
        return {"error": exc.message, "unmatched_files": exc.unmatched_files}
    except DomainError as exc:
        return {"error": exc.message}


# Values that differ between two runs by design: now() timestamps and random IDs.
# The pattern is Python's str() of a UTC datetime, so a Rust format change still fails.
VOLATILE = re.compile(
    r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d(?:\.\d{1,6})?\+00:00"
    r"|\b[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\b"
)


def masked(results):
    return [VOLATILE.sub("[..]", json.dumps(r, ensure_ascii=False)) for r in results]


snapshot = """
SELECT source,action_name,actor_employee_id,actor_email,client_ip,target_record_id,outcome
FROM audit_log ORDER BY 1,2,3,4,5,6,7;
SELECT * FROM employees ORDER BY id;
SELECT * FROM leave_types ORDER BY code;
SELECT * FROM leave_balances ORDER BY 1,2,3;
SELECT * FROM holidays ORDER BY 1;
SELECT id,status,working_days,decided_by,decision_note FROM leave_requests ORDER BY id;
SELECT employee_id,period_id,pay_date,file_key,uploaded_by FROM payslips ORDER BY 1,2;
"""

PYTHON_PAYSLIP = re.compile(r"payslips/(?P<period>[^/]+)/(?P<employee>[^/]+)\.pdf")
SNAPSHOT_VOLATILE = re.compile(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d(?:\.\d+)?\+00")


def files(root):
    return sorted(
        (str(p.relative_to(root)), hashlib.sha256(p.read_bytes()).hexdigest())
        for p in Path(root).rglob("*")
        if p.is_file()
    )


if __name__ == "__main__":
    with (
        tempfile.TemporaryDirectory() as tmp_py,
        tempfile.TemporaryDirectory() as tmp_rs,
        tempfile.TemporaryDirectory() as out,
        database(tmp_py) as py,
        database(tmp_rs) as rs,
    ):
        for env in (py, rs):
            run(*helpers["ALEMBIC"], "upgrade", "head", env=env)
        # Rust's schema: Python's head plus the Rust-only revisions, as migrate leaves it.
        helpers["add_rust_only"](rs)
        for env in (py, rs):
            sql(env, "-f", recording / "seed.sql", "-f", recording / "fixtures.sql")
        db = Database(py["DATABASE_URL"])
        try:
            service = HRAdminDomainService(
                db, LeaveDomainService(db), LocalPrivateStorage(tmp_py)
            )
            expected = [call(service, m, a) for m, a in CASES]
        finally:
            db.close()
        expected_routes = python_routes(py)
        actual_path = Path(out) / "actual.json"
        routes_path = Path(out) / "routes.json"
        run(
            "cargo",
            "test",
            "--manifest-path",
            "rust/app/Cargo.toml",
            "--bins",
            "admin_service_against_python",
            "--",
            "--ignored",
            env=rs
            | {
                "ADMIN_SERVICE_CASES": json.dumps(CASES),
                "ADMIN_SERVICE_OUT": str(actual_path),
                "ADMIN_ROUTE_CASES": json.dumps(ROUTE_CASES),
                "ADMIN_ROUTE_OUT": str(routes_path),
                "TOKEN_SECRET": TOKEN_SECRET,
            },
        )
        actual = json.loads(actual_path.read_text())
        for case, want, got in zip(CASES, masked(expected), masked(actual), strict=True):
            assert got == want, (case, got, want)
        actual_routes = json.loads(routes_path.read_text())
        for case, want, got in zip(ROUTES, expected_routes, actual_routes, strict=True):
            assert got == want, (case, got, want)
        assert [r[0] for r in expected_routes] == [403, 500, 400, 400], expected_routes
        tables = [
            SNAPSHOT_VOLATILE.sub("[..]", sql(env, "-P", "null=<null>", "-c", snapshot).decode())
            for env in (py, rs)
        ]
        # ADR-121: Rust publishes each payslip once under period/employee/SHA-256
        # where Python overwrites period/employee.pdf. Expect exactly that key.
        published = {}
        for path, digest in files(tmp_py):
            if m := PYTHON_PAYSLIP.fullmatch(path):
                published[path] = f"payslips/{m['period']}/{m['employee']}/{digest}.pdf"
        assert published, "no payslip reached Python's storage"
        want_table = tables[0]
        # ADR-120: only the three HTTP audits use the untrusted forwarded IP
        # in Python. Rust must record the loopback socket peer on each.
        for row, count in [
            ("HR_ADMIN|admin_csrf_check|emp-hr|<null>|192.0.2.9|<null>|FORBIDDEN", 1),
            ("HR_ADMIN|admin_upsert_employee|emp-hr|hr.admin@acme.test|192.0.2.9|emp-file|VALIDATION_ERROR", 2),
        ]:
            assert want_table.splitlines().count(row) == count
            want_table = want_table.replace(row, row.replace("192.0.2.9", "127.0.0.1"))
        for old, new in published.items():
            assert want_table.count(f"|{old}|") == 1, (old, want_table)
            want_table = want_table.replace(f"|{old}|", f"|{new}|")
        # ADR-131: an HR cancellation or correction keeps the approval's decider and note;
        # the HR actor and reason go to the history instead.
        for row, kept in [
            (f"{rid(0x104)}|CANCELLED|3.0|emp-hr|Overlap", f"{rid(0x104)}|CANCELLED|3.0|emp-mgr-a|Enjoy"),
            (f"{rid(0x10B)}|APPROVED|0.5|emp-mgr-a|fix", f"{rid(0x10B)}|APPROVED|0.5|emp-mgr-a|<null>"),
        ]:
            assert want_table.splitlines().count(row) == 1, row
            want_table = want_table.replace(row, kept)
        assert tables[1] == want_table, (tables[1], want_table)
        history = """SELECT action, request_id, actor_id, reason, before::text, after::text
            FROM leave_request_history ORDER BY id"""
        rows = sql(rs, "-c", history).decode().splitlines()

        def terms(status, days, half="false"):
            return f'{{"status": "{status}", "half_day": {half}, "working_days": "{days}"}}'

        assert rows == [
            f"CANCELLED|{rid(0x104)}|emp-hr|Overlap|{terms('APPROVED', '3.0')}|{terms('CANCELLED', '3.0')}",
            f"CANCELLED|{rid(0x105)}|emp-hr||{terms('PENDING_APPROVAL', '1.0')}|{terms('CANCELLED', '1.0')}",
            f"CORRECTED|{rid(0x10B)}|emp-hr|fix|{terms('APPROVED', '1.0')}|{terms('APPROVED', '0.5', 'true')}",
        ], rows
        csrf_rows = "SELECT count(*) FROM audit_log WHERE source='HR_ADMIN' AND action_name='admin_csrf_check'"
        assert sql(py, "-c", csrf_rows).strip() == b"1"
        want_files = sorted((published.get(p, p), d) for p, d in files(tmp_py))
        assert files(tmp_rs) == want_files, (files(tmp_rs), want_files)
        print(
            f"{len(CASES)} admin service calls, {len(ROUTES)} admin routes with file parts, "
            "tables and stored payslips matched with ADR-120, ADR-121, ADR-125 and ADR-131"
        )
