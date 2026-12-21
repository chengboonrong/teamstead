"""Synthetic seed data loader for local development and manual testing.

Uses purely synthetic employees, holidays, leave types, balances, and payslip
file keys. Contains zero real employee data and zero pay figures.
"""
from __future__ import annotations

from datetime import date
from decimal import Decimal

import psycopg

from hr_leave_mcp.config import get_settings
from hr_leave_mcp.storage import (
    LocalPrivateStorage,
    ObjectStorage,
    build_synthetic_pdf,
)


def seed_synthetic_data(
    conn: psycopg.Connection, storage: ObjectStorage | None = None
) -> None:
    """Idempotently load synthetic pilot data into Postgres."""
    with conn.transaction():
        # Employees: CEO (no manager), HR Admin (reports to CEO), Manager (reports to CEO),
        # two direct reports of Manager, and a peer manager + report on another team.
        employees = [
            ("emp-ceo", "ceo@acme.test", "Amina Rahman", "Executive", "ACTIVE", None, False),
            ("emp-hr", "hr.admin@acme.test", "Daniel Lim", "People Ops", "ACTIVE", "emp-ceo", True),
            ("emp-mgr-a", "mgr.a@acme.test", "Priya Nair", "Engineering", "ACTIVE", "emp-ceo", False),
            ("emp-mgr-b", "mgr.b@acme.test", "Kenji Tan", "Design", "ACTIVE", "emp-ceo", False),
            ("emp-alice", "alice@acme.test", "Alice Chong", "Engineering", "ACTIVE", "emp-mgr-a", False),
            ("emp-bob", "bob@acme.test", "Bob Ismail", "Engineering", "ACTIVE", "emp-mgr-a", False),
            ("emp-carol", "carol@acme.test", "Carol Wong", "Design", "ACTIVE", "emp-mgr-b", False),
        ]
        for row in employees:
            conn.execute(
                """
                INSERT INTO employees (
                  id, work_email, full_name, department, status, reporting_manager_id, is_hr_admin
                )
                VALUES (%s, %s, %s, %s, %s, %s, %s)
                ON CONFLICT (id) DO NOTHING
                """,
                row,
            )

        leave_types = [
            ("ANNUAL", "Annual Leave", "Leave", False),
            ("SICK", "Sick Leave", "Leave", True),
            ("HOSPITALISATION", "Hospitalisation Leave", "Leave", True),
            ("COMPASSIONATE", "Compassionate Leave", "Leave", True),
            ("UNPAID", "Unpaid Leave", "Leave", False),
        ]
        for row in leave_types:
            conn.execute(
                """
                INSERT INTO leave_types (code, display_name, chat_label, requires_document)
                VALUES (%s, %s, %s, %s)
                ON CONFLICT (code) DO NOTHING
                """,
                row,
            )

        holidays_2026 = [
            (date(2026, 1, 1), "New Year's Day"),
            (date(2026, 5, 1), "Labour Day"),
            (date(2026, 8, 31), "National Day"),
            (date(2026, 9, 16), "Malaysia Day"),
            (date(2026, 12, 25), "Christmas Day"),
        ]
        for h_date, h_name in holidays_2026:
            conn.execute(
                """
                INSERT INTO holidays (date, name)
                VALUES (%s, %s)
                ON CONFLICT (date) DO NOTHING
                """,
                (h_date, h_name),
            )

        default_entitlements = [
            ("ANNUAL", Decimal("18.0")),
            ("SICK", Decimal("14.0")),
            ("HOSPITALISATION", Decimal("60.0")),
            ("COMPASSIONATE", Decimal("3.0")),
            ("UNPAID", Decimal("30.0")),
        ]
        for emp_id, *_ in employees:
            for lt_code, entitled in default_entitlements:
                conn.execute(
                    """
                    INSERT INTO leave_balances (employee_id, leave_type, year, entitled_days, used_days, held_days)
                    VALUES (%s, %s, 2026, %s, 0.0, 0.0)
                    ON CONFLICT (employee_id, leave_type, year) DO NOTHING
                    """,
                    (emp_id, lt_code, entitled),
                )

        # Synthetic payslip PDF pointers only (no pay figures stored)
        payslips = [
            ("emp-alice", "2026-10", date(2026, 10, 28), "payslips/2026-10/emp-alice.pdf", "emp-hr"),
            ("emp-alice", "2026-11", date(2026, 11, 27), "payslips/2026-11/emp-alice.pdf", "emp-hr"),
            ("emp-bob", "2026-11", date(2026, 11, 27), "payslips/2026-11/emp-bob.pdf", "emp-hr"),
            ("emp-mgr-a", "2026-11", date(2026, 11, 27), "payslips/2026-11/emp-mgr-a.pdf", "emp-hr"),
        ]
        for row in payslips:
            conn.execute(
                """
                INSERT INTO payslips (employee_id, period_id, pay_date, file_key, uploaded_by)
                VALUES (%s, %s, %s, %s, %s)
                ON CONFLICT (employee_id, period_id) DO NOTHING
                """,
                row,
            )
            if storage is not None:
                emp_id, period_id, _pay_date, file_key, _uploaded_by = row
                storage.put_bytes(
                    file_key,
                    build_synthetic_pdf(
                        f"Synthetic Payslip Placeholder - {emp_id} - {period_id} (No Pay Figures)"
                    ),
                    content_type="application/pdf",
                )


def main() -> None:
    settings = get_settings()
    storage = LocalPrivateStorage(settings.storage_local_dir)
    with psycopg.connect(settings.database_url) as conn:
        seed_synthetic_data(conn, storage=storage)
    print("Synthetic seed data loaded.")


if __name__ == "__main__":
    main()
