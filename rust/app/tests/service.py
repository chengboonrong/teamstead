"""Compare domain service calls on two fresh local databases.

Set HR_ALLOW_TEST_TRUNCATE=1. Run with python -I, DATABASE_URL and ADMIN_DATABASE_URL pointing
at a dedicated Postgres instance. Reuse the foundation test's create/drop guard.
"""

import json
import runpy
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from hr_leave_mcp.db import Database
from hr_leave_mcp.domain import DomainError, LeaveDomainService

helpers = runpy.run_path(str(Path(__file__).with_name("foundation.py")))
database = helpers["database"]
run = helpers["run"]
sql = helpers["sql"]
recording = helpers["RECORDING"]


def run_reference(url):
    db = Database(url)
    domain = LeaveDomainService(db)
    cases = []
    try:

        def check(**args):
            fn = (
                domain.set_employee_status
                if "new_status" in args
                else domain.authenticate_actor
            )
            try:
                fn(**args)
            except DomainError as exc:
                cases.append([args, exc.message])
            else:
                cases.append([args, None])

        # Request IDs and roles are fixed by fixtures.sql. CEO is also
        # made an admin to check the no-self-decision rule below.
        def request(n):
            return f"5eed0000-0000-8000-8000-{n:012x}" if isinstance(n, int) else n

        def invoke(fn, **args):
            try:
                item = fn(**args)
            except DomainError as exc:
                result = exc.message
            else:
                result = item.model_dump_json()
            cases.append([args, result])

        for actor, rid, source in [
            ("emp-hr", "invalid", "HR_ADMIN"),
            ("emp-bob", 0x103, "HR_ADMIN"),
            ("emp-bob", 0x103, "WEB_ROUTE"),
            ("emp-hr", 0x199, "HR_ADMIN"),
            ("emp-alice", 0x103, "WEB_ROUTE"),
            ("emp-hr", 0x103, "HR_ADMIN"),
            ("emp-hr", 0x108, "HR_ADMIN"),
        ]:
            invoke(
                domain.mark_document_received,
                actor_id=actor,
                request_id=request(rid),
                source=source,
                client_ip=None,
            )

        for actor, rid, decision, note in [
            ("emp-bob", "bad", "bogus", None),
            ("emp-bob", "bad", "APPROVED", None),
            ("emp-hr", "bad", "REJECTED", None),
            ("emp-hr", 0x107, "REJECTED", "  "),
            ("emp-hr", 0x101, "APPROVED", None),
            ("emp-ceo", 0x107, "APPROVED", None),
            ("emp-hr", 0x199, "APPROVED", None),
            ("emp-hr", 0x107, "APPROVED", " OK "),
            ("emp-hr", 0x107, "APPROVED", None),
            ("emp-hr", 0x106, "REJECTED", " duplicate "),
        ]:
            invoke(
                domain.decide_no_manager_request,
                actor_id=actor,
                request_id=request(rid),
                decision=decision,
                note=note,
                client_ip="127.0.0.1",
            )

        for actor, admin, ip in [
            ("emp-bob", False, None),
            ("emp-bob", True, " 192.0.2.41 "),
            ("emp-hr", True, None),
            ("emp-sam", False, "invalid"),
            ("unknown", False, None),
        ]:
            check(
                actor_id=actor,
                require_hr_admin=admin,
                source="HR_ADMIN" if admin else "MCP_TOOL",
                client_ip=ip,
            )

        for source, actor, target, status in [
            ("SYSTEM", None, "emp-alice", "SUSPENDED"),
            ("SYSTEM", None, "unknown", "SUSPENDED"),
            ("HR_ADMIN", "emp-bob", "emp-alice", "ACTIVE"),
            ("HR_ADMIN", "emp-hr", "emp-alice", "TERMINATED"),
            ("HR_ADMIN", "emp-hr", "emp-bob", "invalid"),
            ("WEB_ROUTE", None, "emp-carol", "SUSPENDED"),
        ]:
            check(
                source=source,
                actor_id=actor,
                target_employee_id=target,
                new_status=status,
                client_ip=" 2001:db8::1 ",
            )

        with db.connection() as conn, conn.transaction(force_rollback=True):
            conn.execute("UPDATE employees SET status='SUSPENDED' WHERE id='emp-hr'")
            domain._audit_standalone(
                source="SYSTEM",
                action_name="google_directory_reconcile",
                actor_employee_id=None,
                actor_email=None,
                client_ip=None,
                target_record_id="rollback",
                outcome="VALIDATION_ERROR",
            )

        # Duplicate submissions contend on the preview. Duplicate approvals
        # contend on the resulting request, and only one can change the balance.
        def submit(_):
            return domain.submit_leave_request(
                "emp-bob", "5eed0000-0000-8000-8000-000000000003", "trip"
            ).request_id

        def approve(request_id):
            try:
                return domain.approve_leave_request("emp-mgr-a", request_id).status
            except DomainError as exc:
                return exc.message

        with ThreadPoolExecutor(max_workers=6) as workers:
            requests = list(workers.map(submit, range(6)))
            approvals = sorted(workers.map(approve, requests[:2]))
        return cases, [len(set(requests)), approvals]
    finally:
        db.close()


# Compare every employee and the surviving grants, so accidentally deleting
# another employee's sessions or retaining one expired token both fail.
snapshot = """
SELECT source,action_name,actor_employee_id,actor_email,client_ip,
       COALESCE(lr.preview_id::text, target_record_id),outcome
FROM audit_log LEFT JOIN leave_requests lr ON target_record_id=lr.id::text
ORDER BY 1,2,3,4,5,6,7;
SELECT preview_id,status,document_status,decision_note,decided_by FROM leave_requests ORDER BY preview_id;
SELECT employee_id,year,leave_type,held_days,used_days FROM leave_balances ORDER BY 1,2,3;
SELECT id,status FROM employees ORDER BY id;
SELECT employee_id,token_hash FROM oauth_refresh_tokens ORDER BY token_hash;
SELECT employee_id,code_hash FROM oauth_authorization_codes ORDER BY code_hash;
SELECT employee_id,session_hash FROM browser_sessions ORDER BY session_hash;
"""

if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, database(tmp) as py, database(tmp) as rs:
        for env in (py, rs):
            run(*helpers["ALEMBIC"], "upgrade", "head", env=env)
            sql(env, "-f", recording / "seed.sql", "-f", recording / "fixtures.sql")
            sql(
                env,
                "-c",
                "UPDATE employees SET is_hr_admin=true WHERE id='emp-ceo'; UPDATE employees SET reporting_manager_id=NULL WHERE id='emp-carol'",
            )
        cases, race = run_reference(py["DATABASE_URL"])
        run(
            "cargo",
            "test",
            "--manifest-path",
            "rust/app/Cargo.toml",
            "--bins",
            "domain::service::tests::service_against_python",
            "--",
            "--ignored",
            env=rs
            | {"SERVICE_CASES": json.dumps(cases), "SERVICE_RACE": json.dumps(race)},
        )
        expected = sql(py, "-P", "null=<null>", "-c", snapshot)
        actual = sql(rs, "-P", "null=<null>", "-c", snapshot)
        assert actual == expected, (actual, expected)
        print(
            f"{len(cases)} calls, concurrent submissions and approvals, rollback, audits, employee statuses and surviving grants match Python"
        )
