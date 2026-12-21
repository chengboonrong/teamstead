"""Tests for Postgres schema fidelity, CHECK constraints, and append-only audit_log."""
from __future__ import annotations

from uuid import uuid4

import psycopg
import pytest

from hr_leave_mcp.db import Database
from hr_leave_mcp.domain import ForbiddenError, LeaveDomainService, ValidationError
from tests.conftest import require_disposable_database

EXPECTED_TABLES = {
    "employees",
    "leave_types",
    "leave_balances",
    "holidays",
    "leave_requests",
    "payslips",
    "audit_log",
    "oauth_clients",
    "oauth_refresh_tokens",
    "oauth_login_states",
    "oauth_authorization_codes",
    "browser_sessions",
    "leave_documents",
    "leave_previews",
}

FORBIDDEN_PAY_COLUMN_SUBSTRINGS = (
    "salary",
    "allowance",
    "deduction",
    "bank",
    "iban",
    "account_number",
    "ic_number",
    "nric",
    "epf",
    "socso",
    "tax_id",
    "gross_pay",
    "net_pay",
)


def test_disposable_guard_rejects_shadowed_marker(admin_conn: psycopg.Connection) -> None:
    # Hide the real marker only inside this transaction. Roll back even on success.
    with admin_conn.transaction(force_rollback=True):
        admin_conn.execute(
            psycopg.sql.SQL("COMMENT ON DATABASE {} IS NULL").format(
                psycopg.sql.Identifier(admin_conn.info.dbname)
            )
        )
        admin_conn.execute(
            """
            CREATE SCHEMA hostile;
            CREATE FUNCTION hostile.shobj_description(oid, text) RETURNS text
                LANGUAGE sql AS $$ SELECT 'hr-leave-disposable-test'::text $$;
            SET LOCAL search_path = hostile, pg_catalog
            """
        )
        with pytest.raises(pytest.exit.Exception) as denial:
            require_disposable_database(admin_conn)
        assert denial.value.returncode == 4
    require_disposable_database(admin_conn)


def test_schema_contains_all_required_tables_and_no_pay_columns(
    admin_conn: psycopg.Connection,
) -> None:
    rows = admin_conn.execute(
        """
        SELECT table_name
        FROM information_schema.tables
        WHERE table_schema = 'public'
        """
    ).fetchall()
    tables = {r["table_name"] for r in rows}
    assert EXPECTED_TABLES.issubset(tables)

    cols = admin_conn.execute(
        """
        SELECT table_name, column_name
        FROM information_schema.columns
        WHERE table_schema = 'public'
        """
    ).fetchall()
    for col in cols:
        name_lower = col["column_name"].lower()
        for forbidden in FORBIDDEN_PAY_COLUMN_SUBSTRINGS:
            assert (
                forbidden not in name_lower
            ), f"Forbidden pay/statutory column found: {col['table_name']}.{col['column_name']}"


def test_employee_check_constraints_enforced_by_postgres(
    admin_conn: psycopg.Connection,
) -> None:
    # Invalid status
    with pytest.raises(psycopg.errors.CheckViolation):
        admin_conn.execute(
            """
            INSERT INTO employees (id, work_email, full_name, department, status)
            VALUES ('emp-bad', 'bad@acme.test', 'Bad Status', 'Eng', 'ON_LEAVE')
            """
        )

    # Self-reporting manager
    with pytest.raises(psycopg.errors.CheckViolation):
        admin_conn.execute(
            """
            INSERT INTO employees (
              id, work_email, full_name, department, status, reporting_manager_id
            )
            VALUES ('emp-self-mgr', 'self@acme.test', 'Self Mgr', 'Eng', 'ACTIVE', 'emp-self-mgr')
            """
        )


def test_leave_requests_check_and_unique_constraints_enforced_by_postgres(
    admin_conn: psycopg.Connection,
) -> None:
    # end_date < start_date
    with pytest.raises(psycopg.errors.CheckViolation):
        admin_conn.execute(
            """
            INSERT INTO leave_requests (
              employee_id, leave_type, start_date, end_date,
              working_days, status, preview_id
            )
            VALUES ('emp-alice', 'ANNUAL', '2026-06-10', '2026-06-09', 1.0, 'PENDING_APPROVAL', %s)
            """,
            (uuid4(),),
        )

    # Self-approval DB CHECK (decided_by <> employee_id)
    with pytest.raises(psycopg.errors.CheckViolation):
        admin_conn.execute(
            """
            INSERT INTO leave_requests (
              employee_id, leave_type, start_date, end_date,
              working_days, status, decided_by, preview_id
            )
            VALUES (
              'emp-alice', 'ANNUAL', '2026-06-10', '2026-06-10',
              1.0, 'APPROVED', 'emp-alice', %s
            )
            """,
            (uuid4(),),
        )

    # Invalid status
    with pytest.raises(psycopg.errors.CheckViolation):
        admin_conn.execute(
            """
            INSERT INTO leave_requests (
              employee_id, leave_type, start_date, end_date,
              working_days, status, preview_id
            )
            VALUES ('emp-alice', 'ANNUAL', '2026-06-10', '2026-06-10', 1.0, 'DRAFT', %s)
            """,
            (uuid4(),),
        )

    # Invalid document_status
    with pytest.raises(psycopg.errors.CheckViolation):
        admin_conn.execute(
            """
            INSERT INTO leave_requests (
              employee_id, leave_type, start_date, end_date,
              working_days, status, document_status, preview_id
            )
            VALUES (
              'emp-alice', 'SICK', '2026-06-10', '2026-06-10',
              1.0, 'PENDING_DOCUMENT', 'UPLOADED', %s
            )
            """,
            (uuid4(),),
        )

    # preview_id UNIQUE constraint
    shared_preview = uuid4()
    admin_conn.execute(
        """
        INSERT INTO leave_requests (
          employee_id, leave_type, start_date, end_date,
          working_days, status, preview_id
        )
        VALUES ('emp-alice', 'ANNUAL', '2026-06-10', '2026-06-10', 1.0, 'PENDING_APPROVAL', %s)
        """,
        (shared_preview,),
    )
    with pytest.raises(psycopg.errors.UniqueViolation):
        admin_conn.execute(
            """
            INSERT INTO leave_requests (
              employee_id, leave_type, start_date, end_date,
              working_days, status, preview_id
            )
            VALUES ('emp-bob', 'ANNUAL', '2026-06-11', '2026-06-11', 1.0, 'PENDING_APPROVAL', %s)
            """,
            (shared_preview,),
        )


def test_audit_log_is_append_only_for_app_role(
    db_pool: Database, domain: LeaveDomainService
) -> None:
    # Perform a normal action to create an audit_log entry via the app role
    domain.get_leave_balance("emp-alice", 2026, client_ip="203.0.113.5")

    with db_pool.connection() as conn:
        rows = conn.execute("SELECT event_id, outcome FROM audit_log").fetchall()
        assert len(rows) == 1
        assert rows[0]["outcome"] == "OK"

        # UPDATE must be denied at Postgres role level
        with pytest.raises(psycopg.errors.InsufficientPrivilege):
            conn.execute("UPDATE audit_log SET outcome = 'FORBIDDEN'")
        conn.rollback()

        # DELETE must be denied at Postgres role level
        with pytest.raises(psycopg.errors.InsufficientPrivilege):
            conn.execute("DELETE FROM audit_log")
        conn.rollback()


def test_audit_log_persists_entries_even_when_business_tx_rolls_back(
    db_pool: Database, domain: LeaveDomainService
) -> None:
    with pytest.raises(ValidationError):
        domain.preview_leave_request(
            "emp-alice", "ANNUAL", "2026-06-06", "2026-06-07", client_ip="203.0.113.9"
        )

    with pytest.raises(ForbiddenError):
        domain.cancel_leave_request(
            "emp-alice", str(uuid4()), client_ip="203.0.113.9"
        )

    with db_pool.connection() as conn:
        rows = conn.execute(
            """
            SELECT action_name, outcome, actor_employee_id, client_ip::text AS ip
            FROM audit_log
            ORDER BY timestamp_utc ASC
            """
        ).fetchall()
    assert len(rows) == 2
    assert rows[0]["action_name"] == "preview_leave_request"
    assert rows[0]["outcome"] == "VALIDATION_ERROR"
    assert rows[0]["ip"] == "203.0.113.9/32"
    assert rows[1]["action_name"] == "cancel_leave_request"
    assert rows[1]["outcome"] == "FORBIDDEN"
