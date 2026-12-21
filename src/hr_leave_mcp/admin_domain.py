"""HR Admin domain operations (gated by ACTIVE + is_hr_admin = true).

Handles CRUD over employees, leave types, balances, holidays, and leave requests,
cancelling/correcting approved leave, opening-balance CSV import, and atomic
bulk payslip zip upload. Every mutation writes to audit_log with source='HR_ADMIN'.
"""
from __future__ import annotations

import csv
import io
import re
import zipfile
from datetime import date
from decimal import Decimal, InvalidOperation
from pathlib import PurePosixPath
from typing import Any, Literal
from uuid import UUID

import psycopg

from hr_leave_mcp.db import Database
from hr_leave_mcp.domain import (
    VALID_EMPLOYEE_STATUSES,
    VALID_LEAVE_STATUSES,
    DomainError,
    ForbiddenError,
    LeaveDomainService,
    ValidationError,
    _d1,
    parse_iso_date,
    parse_uuid,
)
from hr_leave_mcp.models import Actor
from hr_leave_mcp.storage import ObjectStorage

PERIOD_ID_RE = re.compile(r"^\d{4}-(0[1-9]|1[0-2])$")
MAX_ZIP_ENTRIES = 1_000
MAX_SINGLE_PDF_BYTES = 10 * 1024 * 1024  # 10 MiB per payslip PDF
MAX_TOTAL_ZIP_UNCOMPRESSED_BYTES = 100 * 1024 * 1024  # 100 MiB total


class BulkUploadError(ValidationError):
    """Raised when a bulk payslip zip has unmatched or invalid files (whole batch rejected)."""

    def __init__(self, message: str, unmatched_files: list[str]) -> None:
        super().__init__(message)
        self.unmatched_files = unmatched_files


def _parse_half_day_decimal(raw: str | Decimal | int | float, field_name: str) -> Decimal:
    try:
        val = Decimal(str(raw).strip())
    except (InvalidOperation, ValueError) as exc:
        raise ValidationError(f"{field_name} must be a valid number.") from exc
    if not val.is_finite():  # NaN and Infinity parse, then break the checks below
        raise ValidationError(f"{field_name} must be a valid number.")
    if val < Decimal("0"):
        raise ValidationError(f"{field_name} must be non-negative.")
    if val >= Decimal("10000"):  # NUMERIC(5,1) holds at most 9999.9
        raise ValidationError(f"{field_name} must be less than 10000.")
    if (val * 2) % 1 != 0:
        raise ValidationError(f"{field_name} must be in 0.5-day increments.")
    return _d1(val)


class HRAdminDomainService:
    """Domain operations exclusively for active HR admins (is_hr_admin = true)."""

    def __init__(
        self,
        db: Database,
        domain: LeaveDomainService,
        storage: ObjectStorage | None = None,
    ) -> None:
        self._db = db
        self._domain = domain
        self._storage = storage

    def _require_hr_admin(
        self,
        actor_id: str,
        *,
        action_name: str,
        client_ip: str | None = None,
    ) -> Actor:
        return self._domain.authenticate_actor(
            actor_id,
            require_hr_admin=True,
            source="HR_ADMIN",
            action_name=action_name,
            client_ip=client_ip,
        )

    def _insert_audit(
        self,
        conn: psycopg.Connection,
        *,
        action_name: str,
        actor: Actor,
        client_ip: str | None,
        target_record_id: str | None,
        outcome: Literal["OK", "VALIDATION_ERROR", "FORBIDDEN", "DOWNLOAD_COMPLETED"],
    ) -> None:
        self._domain._insert_audit(
            conn,
            source="HR_ADMIN",
            action_name=action_name,
            actor_employee_id=actor.id,
            actor_email=actor.work_email,
            client_ip=client_ip,
            target_record_id=target_record_id,
            outcome=outcome,
        )

    def _audit_error(
        self,
        *,
        action_name: str,
        actor: Actor,
        client_ip: str | None,
        target_record_id: str | None,
        outcome: Literal["VALIDATION_ERROR", "FORBIDDEN"],
    ) -> None:
        self._domain._audit_standalone(
            source="HR_ADMIN",
            action_name=action_name,
            actor_employee_id=actor.id,
            actor_email=actor.work_email,
            client_ip=client_ip,
            target_record_id=target_record_id,
            outcome=outcome,
        )

    # ------------------------------------------------------------------
    # Employees CRUD
    # ------------------------------------------------------------------

    def list_employees(
        self, actor_id: str, *, client_ip: str | None = None
    ) -> list[dict[str, Any]]:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_list_employees", client_ip=client_ip
        )
        with self._db.connection() as conn:
            with conn.transaction():
                rows = conn.execute(
                    """
                    SELECT id, work_email, full_name, department, status,
                           reporting_manager_id, is_hr_admin, updated_at
                    FROM employees
                    ORDER BY id ASC
                    """
                ).fetchall()
                self._insert_audit(
                    conn,
                    action_name="admin_list_employees",
                    actor=actor,
                    client_ip=client_ip,
                    target_record_id=None,
                    outcome="OK",
                )
                return [dict(r) for r in rows]

    def upsert_employee(
        self,
        actor_id: str,
        *,
        employee_id: str,
        work_email: str,
        full_name: str,
        department: str,
        status: Literal["ACTIVE", "SUSPENDED", "TERMINATED"] = "ACTIVE",
        reporting_manager_id: str | None = None,
        is_hr_admin: bool = False,
        client_ip: str | None = None,
    ) -> dict[str, Any]:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_upsert_employee", client_ip=client_ip
        )
        emp_id = employee_id.strip()
        email = work_email.strip().lower()
        name = full_name.strip()
        dept = department.strip()
        mgr_id = (
            reporting_manager_id.strip()
            if isinstance(reporting_manager_id, str) and reporting_manager_id.strip()
            else None
        )

        try:
            if not emp_id or not email or not name or not dept:
                raise ValidationError(
                    "employee_id, work_email, full_name, and department are required."
                )
            if status not in VALID_EMPLOYEE_STATUSES:
                raise ValidationError(f"Invalid employee status: {status}")
            if mgr_id == emp_id:
                raise ValidationError("An employee cannot be their own reporting manager.")

            with self._db.connection() as conn:
                with conn.transaction():
                    if mgr_id is not None:
                        mgr = conn.execute(
                            "SELECT id FROM employees WHERE id = %s", (mgr_id,)
                        ).fetchone()
                        if mgr is None:
                            raise ValidationError(
                                f"Unknown reporting_manager_id: {mgr_id}"
                            )

                    row = conn.execute(
                        """
                        INSERT INTO employees (
                          id, work_email, full_name, department, status,
                          reporting_manager_id, is_hr_admin, updated_at
                        )
                        VALUES (%s, %s, %s, %s, %s, %s, %s, now())
                        ON CONFLICT (id) DO UPDATE
                          SET work_email = EXCLUDED.work_email,
                              full_name = EXCLUDED.full_name,
                              department = EXCLUDED.department,
                              status = EXCLUDED.status,
                              reporting_manager_id = EXCLUDED.reporting_manager_id,
                              is_hr_admin = EXCLUDED.is_hr_admin,
                              updated_at = now()
                        RETURNING id, work_email, full_name, department, status,
                                  reporting_manager_id, is_hr_admin, updated_at
                        """,
                        (emp_id, email, name, dept, status, mgr_id, is_hr_admin),
                    ).fetchone()

                    if status == "TERMINATED":
                        conn.execute(
                            "DELETE FROM oauth_refresh_tokens WHERE employee_id = %s",
                            (emp_id,),
                        )
                        conn.execute(
                            "DELETE FROM oauth_authorization_codes WHERE employee_id = %s",
                            (emp_id,),
                        )
                        conn.execute(
                            "DELETE FROM browser_sessions WHERE employee_id = %s",
                            (emp_id,),
                        )

                    self._insert_audit(
                        conn,
                        action_name="admin_upsert_employee",
                        actor=actor,
                        client_ip=client_ip,
                        target_record_id=emp_id,
                        outcome="OK",
                    )
                    return dict(row)
        except ValidationError:
            self._audit_error(
                action_name="admin_upsert_employee",
                actor=actor,
                client_ip=client_ip,
                target_record_id=emp_id or None,
                outcome="VALIDATION_ERROR",
            )
            raise
        except psycopg.errors.UniqueViolation as exc:
            self._audit_error(
                action_name="admin_upsert_employee",
                actor=actor,
                client_ip=client_ip,
                target_record_id=emp_id or None,
                outcome="VALIDATION_ERROR",
            )
            raise ValidationError("work_email is already in use by another employee.") from exc

    # ------------------------------------------------------------------
    # Leave Types CRUD
    # ------------------------------------------------------------------

    def list_leave_types(
        self, actor_id: str, *, client_ip: str | None = None
    ) -> list[dict[str, Any]]:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_list_leave_types", client_ip=client_ip
        )
        with self._db.connection() as conn:
            with conn.transaction():
                rows = conn.execute(
                    """
                    SELECT code, display_name, chat_label, requires_document
                    FROM leave_types
                    ORDER BY code ASC
                    """
                ).fetchall()
                self._insert_audit(
                    conn,
                    action_name="admin_list_leave_types",
                    actor=actor,
                    client_ip=client_ip,
                    target_record_id=None,
                    outcome="OK",
                )
                return [dict(r) for r in rows]

    def upsert_leave_type(
        self,
        actor_id: str,
        *,
        code: str,
        display_name: str,
        chat_label: str,
        requires_document: bool = False,
        client_ip: str | None = None,
    ) -> dict[str, Any]:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_upsert_leave_type", client_ip=client_ip
        )
        norm_code = code.strip().upper()
        norm_display = display_name.strip()
        norm_chat = chat_label.strip()
        if not norm_code or not norm_display or not norm_chat:
            self._audit_error(
                action_name="admin_upsert_leave_type",
                actor=actor,
                client_ip=client_ip,
                target_record_id=norm_code or None,
                outcome="VALIDATION_ERROR",
            )
            raise ValidationError("code, display_name, and chat_label are required.")

        with self._db.connection() as conn:
            with conn.transaction():
                row = conn.execute(
                    """
                    INSERT INTO leave_types (code, display_name, chat_label, requires_document)
                    VALUES (%s, %s, %s, %s)
                    ON CONFLICT (code) DO UPDATE
                      SET display_name = EXCLUDED.display_name,
                          chat_label = EXCLUDED.chat_label,
                          requires_document = EXCLUDED.requires_document
                    RETURNING code, display_name, chat_label, requires_document
                    """,
                    (norm_code, norm_display, norm_chat, requires_document),
                ).fetchone()
                self._insert_audit(
                    conn,
                    action_name="admin_upsert_leave_type",
                    actor=actor,
                    client_ip=client_ip,
                    target_record_id=norm_code,
                    outcome="OK",
                )
                return dict(row)

    # ------------------------------------------------------------------
    # Leave Balances CRUD + CSV Opening Balance Import
    # ------------------------------------------------------------------

    def list_leave_balances(
        self,
        actor_id: str,
        *,
        year: int | None = None,
        client_ip: str | None = None,
    ) -> list[dict[str, Any]]:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_list_balances", client_ip=client_ip
        )
        with self._db.connection() as conn:
            with conn.transaction():
                if year is not None:
                    rows = conn.execute(
                        """
                        SELECT lb.employee_id, e.full_name, lb.leave_type, lt.display_name,
                               lb.year, lb.entitled_days, lb.used_days, lb.held_days
                        FROM leave_balances lb
                        JOIN employees e ON e.id = lb.employee_id
                        JOIN leave_types lt ON lt.code = lb.leave_type
                        WHERE lb.year = %s
                        ORDER BY lb.employee_id, lb.leave_type
                        """,
                        (year,),
                    ).fetchall()
                else:
                    rows = conn.execute(
                        """
                        SELECT lb.employee_id, e.full_name, lb.leave_type, lt.display_name,
                               lb.year, lb.entitled_days, lb.used_days, lb.held_days
                        FROM leave_balances lb
                        JOIN employees e ON e.id = lb.employee_id
                        JOIN leave_types lt ON lt.code = lb.leave_type
                        ORDER BY lb.year DESC, lb.employee_id, lb.leave_type
                        """
                    ).fetchall()
                self._insert_audit(
                    conn,
                    action_name="admin_list_balances",
                    actor=actor,
                    client_ip=client_ip,
                    target_record_id=str(year) if year is not None else None,
                    outcome="OK",
                )
                return [
                    {
                        **dict(r),
                        "entitled_days": _d1(r["entitled_days"]),
                        "used_days": _d1(r["used_days"]),
                        "held_days": _d1(r["held_days"]),
                        "remaining_days": _d1(
                            r["entitled_days"] - r["used_days"] - r["held_days"]
                        ),
                    }
                    for r in rows
                ]

    def upsert_leave_balance(
        self,
        actor_id: str,
        *,
        employee_id: str,
        leave_type: str,
        year: int,
        entitled_days: Decimal | str | int | float,
        used_days: Decimal | str | int | float | None = None,
        client_ip: str | None = None,
    ) -> dict[str, Any]:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_upsert_balance", client_ip=client_ip
        )
        emp_id = employee_id.strip()
        lt_code = leave_type.strip().upper()
        target = f"{emp_id}:{lt_code}:{year}"
        try:
            entitled = _parse_half_day_decimal(entitled_days, "entitled_days")
            used = (
                _parse_half_day_decimal(used_days, "used_days")
                if used_days is not None and str(used_days).strip() != ""
                else None
            )
            with self._db.connection() as conn:
                with conn.transaction():
                    if not conn.execute(
                        "SELECT 1 FROM employees WHERE id = %s", (emp_id,)
                    ).fetchone():
                        raise ValidationError(f"Unknown employee_id: {emp_id}")
                    if not conn.execute(
                        "SELECT 1 FROM leave_types WHERE code = %s", (lt_code,)
                    ).fetchone():
                        raise ValidationError(f"Unknown leave_type: {lt_code}")

                    if used is None:
                        row = conn.execute(
                            """
                            INSERT INTO leave_balances (
                              employee_id, leave_type, year, entitled_days, used_days, held_days
                            )
                            VALUES (%s, %s, %s, %s, 0.0, 0.0)
                            ON CONFLICT (employee_id, leave_type, year) DO UPDATE
                              SET entitled_days = EXCLUDED.entitled_days
                            RETURNING employee_id, leave_type, year, entitled_days, used_days, held_days
                            """,
                            (emp_id, lt_code, year, entitled),
                        ).fetchone()
                    else:
                        row = conn.execute(
                            """
                            INSERT INTO leave_balances (
                              employee_id, leave_type, year, entitled_days, used_days, held_days
                            )
                            VALUES (%s, %s, %s, %s, %s, 0.0)
                            ON CONFLICT (employee_id, leave_type, year) DO UPDATE
                              SET entitled_days = EXCLUDED.entitled_days,
                                  used_days = EXCLUDED.used_days
                            RETURNING employee_id, leave_type, year, entitled_days, used_days, held_days
                            """,
                            (emp_id, lt_code, year, entitled, used),
                        ).fetchone()

                    self._insert_audit(
                        conn,
                        action_name="admin_upsert_balance",
                        actor=actor,
                        client_ip=client_ip,
                        target_record_id=target,
                        outcome="OK",
                    )
                    return dict(row)
        except ValidationError:
            self._audit_error(
                action_name="admin_upsert_balance",
                actor=actor,
                client_ip=client_ip,
                target_record_id=target,
                outcome="VALIDATION_ERROR",
            )
            raise

    def import_opening_balances_csv(
        self,
        actor_id: str,
        *,
        csv_text: str,
        client_ip: str | None = None,
    ) -> dict[str, Any]:
        """Atomically import opening leave balances from CSV.

        Required columns: employee_id, leave_type, year, entitled_days
        Optional column:  used_days (defaults to 0.0)
        Fails the entire batch if any row is invalid or references an unknown employee/leave type.
        """
        actor = self._require_hr_admin(
            actor_id, action_name="admin_import_balances_csv", client_ip=client_ip
        )
        try:
            reader = csv.DictReader(io.StringIO(csv_text.lstrip("\ufeff")))
            required_cols = {"employee_id", "leave_type", "year", "entitled_days"}
            if not reader.fieldnames or not required_cols.issubset(
                {f.strip() for f in reader.fieldnames}
            ):
                raise ValidationError(
                    "CSV header must include: employee_id, leave_type, year, entitled_days"
                )

            parsed_rows: list[tuple[str, str, int, Decimal, Decimal]] = []
            errors: list[str] = []

            for line_num, raw_row in enumerate(reader, start=2):
                row = {
                    (k.strip() if k else ""): (v.strip() if isinstance(v, str) else "")
                    for k, v in raw_row.items()
                }
                if not any(row.values()):
                    continue
                emp_id = row.get("employee_id", "")
                lt_code = row.get("leave_type", "").upper()
                year_str = row.get("year", "")
                entitled_str = row.get("entitled_days", "")
                used_str = row.get("used_days", "")

                try:
                    if not emp_id or not lt_code:
                        raise ValidationError("employee_id and leave_type are required.")
                    year_val = int(year_str)
                    if year_val < 2000 or year_val > 2100:
                        raise ValidationError(f"Invalid year: {year_val}")
                    entitled = _parse_half_day_decimal(entitled_str, "entitled_days")
                    used = (
                        _parse_half_day_decimal(used_str, "used_days")
                        if used_str != ""
                        else Decimal("0.0")
                    )
                    if used > entitled:
                        raise ValidationError("used_days cannot exceed entitled_days.")
                    parsed_rows.append((emp_id, lt_code, year_val, entitled, used))
                except (ValidationError, ValueError) as exc:
                    errors.append(f"Row {line_num}: {exc}")

            if not parsed_rows and not errors:
                raise ValidationError("CSV contains no balance rows.")

            with self._db.connection() as conn:
                with conn.transaction():
                    known_emps = {
                        r["id"]
                        for r in conn.execute("SELECT id FROM employees").fetchall()
                    }
                    known_types = {
                        r["code"]
                        for r in conn.execute("SELECT code FROM leave_types").fetchall()
                    }
                    for idx, (emp_id, lt_code, *_rest) in enumerate(parsed_rows, start=2):
                        if emp_id not in known_emps:
                            errors.append(f"Row {idx}: unknown employee_id '{emp_id}'")
                        if lt_code not in known_types:
                            errors.append(f"Row {idx}: unknown leave_type '{lt_code}'")

                    if errors:
                        raise ValidationError(
                            "CSV import failed (no rows applied): " + "; ".join(errors)
                        )

                    for emp_id, lt_code, year_val, entitled, used in parsed_rows:
                        conn.execute(
                            """
                            INSERT INTO leave_balances (
                              employee_id, leave_type, year, entitled_days, used_days, held_days
                            )
                            VALUES (%s, %s, %s, %s, %s, 0.0)
                            ON CONFLICT (employee_id, leave_type, year) DO UPDATE
                              SET entitled_days = EXCLUDED.entitled_days,
                                  used_days = EXCLUDED.used_days
                            """,
                            (emp_id, lt_code, year_val, entitled, used),
                        )

                    self._insert_audit(
                        conn,
                        action_name="admin_import_balances_csv",
                        actor=actor,
                        client_ip=client_ip,
                        target_record_id=f"rows:{len(parsed_rows)}",
                        outcome="OK",
                    )
                    return {"imported_count": len(parsed_rows)}
        except ValidationError:
            self._audit_error(
                action_name="admin_import_balances_csv",
                actor=actor,
                client_ip=client_ip,
                target_record_id=None,
                outcome="VALIDATION_ERROR",
            )
            raise

    # ------------------------------------------------------------------
    # Holidays CRUD
    # ------------------------------------------------------------------

    def list_holidays(
        self,
        actor_id: str,
        *,
        year: int | None = None,
        client_ip: str | None = None,
    ) -> list[dict[str, Any]]:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_list_holidays", client_ip=client_ip
        )
        with self._db.connection() as conn:
            with conn.transaction():
                if year is not None:
                    rows = conn.execute(
                        """
                        SELECT date, name
                        FROM holidays
                        WHERE EXTRACT(YEAR FROM date) = %s
                        ORDER BY date ASC
                        """,
                        (year,),
                    ).fetchall()
                else:
                    rows = conn.execute(
                        "SELECT date, name FROM holidays ORDER BY date ASC"
                    ).fetchall()
                self._insert_audit(
                    conn,
                    action_name="admin_list_holidays",
                    actor=actor,
                    client_ip=client_ip,
                    target_record_id=str(year) if year is not None else None,
                    outcome="OK",
                )
                return [dict(r) for r in rows]

    def upsert_holiday(
        self,
        actor_id: str,
        *,
        holiday_date: str | date,
        name: str,
        client_ip: str | None = None,
    ) -> dict[str, Any]:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_upsert_holiday", client_ip=client_ip
        )
        try:
            d = parse_iso_date(holiday_date, "date")
            cleaned = name.strip()
            if not cleaned:
                raise ValidationError("Holiday name is required.")
            with self._db.connection() as conn:
                with conn.transaction():
                    row = conn.execute(
                        """
                        INSERT INTO holidays (date, name)
                        VALUES (%s, %s)
                        ON CONFLICT (date) DO UPDATE SET name = EXCLUDED.name
                        RETURNING date, name
                        """,
                        (d, cleaned),
                    ).fetchone()
                    self._insert_audit(
                        conn,
                        action_name="admin_upsert_holiday",
                        actor=actor,
                        client_ip=client_ip,
                        target_record_id=str(d),
                        outcome="OK",
                    )
                    return dict(row)
        except ValidationError:
            self._audit_error(
                action_name="admin_upsert_holiday",
                actor=actor,
                client_ip=client_ip,
                target_record_id=str(holiday_date),
                outcome="VALIDATION_ERROR",
            )
            raise

    def delete_holiday(
        self,
        actor_id: str,
        *,
        holiday_date: str | date,
        client_ip: str | None = None,
    ) -> None:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_delete_holiday", client_ip=client_ip
        )
        d = parse_iso_date(holiday_date, "date")
        with self._db.connection() as conn:
            with conn.transaction():
                conn.execute("DELETE FROM holidays WHERE date = %s", (d,))
                self._insert_audit(
                    conn,
                    action_name="admin_delete_holiday",
                    actor=actor,
                    client_ip=client_ip,
                    target_record_id=str(d),
                    outcome="OK",
                )

    # ------------------------------------------------------------------
    # Leave Requests (HR view incl. reason, cancel/correct approved leave)
    # ------------------------------------------------------------------

    def list_all_leave_requests(
        self,
        actor_id: str,
        *,
        status: str | None = None,
        year: int | None = None,
        client_ip: str | None = None,
    ) -> list[dict[str, Any]]:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_list_leave_requests", client_ip=client_ip
        )
        clauses: list[str] = []
        params: list[Any] = []
        if status:
            norm_status = status.strip().upper()
            if norm_status not in VALID_LEAVE_STATUSES:
                raise ValidationError(f"Invalid status filter: {status}")
            clauses.append("lr.status = %s")
            params.append(norm_status)
        if year is not None:
            clauses.append("EXTRACT(YEAR FROM lr.start_date) = %s")
            params.append(year)
        where_sql = ("WHERE " + " AND ".join(clauses)) if clauses else ""

        with self._db.connection() as conn:
            with conn.transaction():
                rows = conn.execute(
                    f"""
                    SELECT lr.id, lr.employee_id, e.full_name, e.reporting_manager_id,
                           lr.leave_type, lt.display_name, lr.start_date, lr.end_date,
                           lr.half_day, lr.working_days, lr.reason, lr.status,
                           lr.document_status, lr.decided_by, lr.decision_note,
                           lr.created_at
                    FROM leave_requests lr
                    JOIN employees e ON e.id = lr.employee_id
                    JOIN leave_types lt ON lt.code = lr.leave_type
                    {where_sql}
                    ORDER BY lr.created_at DESC, lr.id DESC
                    """,
                    tuple(params),
                ).fetchall()
                self._insert_audit(
                    conn,
                    action_name="admin_list_leave_requests",
                    actor=actor,
                    client_ip=client_ip,
                    target_record_id=None,
                    outcome="OK",
                )
                return [
                    {**dict(r), "working_days": _d1(r["working_days"])}
                    for r in rows
                ]

    def cancel_leave_request_as_hr(
        self,
        actor_id: str,
        *,
        request_id: str | UUID,
        note: str | None = None,
        client_ip: str | None = None,
    ) -> dict[str, Any]:
        """HR admin cancellation of PENDING or already-APPROVED leave.

        - APPROVED -> returns working_days from used_days
        - PENDING_* -> releases working_days from held_days
        Self-modification of own approved leave is blocked.
        """
        actor = self._require_hr_admin(
            actor_id, action_name="admin_cancel_leave_request", client_ip=client_ip
        )
        rid = parse_uuid(request_id, "request_id")
        cleaned_note = note.strip() if isinstance(note, str) and note.strip() else None

        try:
            with self._db.connection() as conn:
                with conn.transaction():
                    req = conn.execute(
                        """
                        SELECT id, employee_id, leave_type, start_date,
                               working_days, status
                        FROM leave_requests
                        WHERE id = %s
                        FOR UPDATE
                        """,
                        (rid,),
                    ).fetchone()
                    if req is None:
                        raise ForbiddenError()
                    if req["employee_id"] == actor.id and req["status"] == "APPROVED":
                        raise ForbiddenError()
                    if req["status"] in ("CANCELLED", "REJECTED"):
                        raise ValidationError(
                            f"Leave request is already {req['status']}."
                        )

                    days = _d1(req["working_days"])
                    if req["status"] == "APPROVED":
                        conn.execute(
                            """
                            UPDATE leave_balances
                            SET used_days = used_days - %s
                            WHERE employee_id = %s AND leave_type = %s AND year = %s
                            """,
                            (days, req["employee_id"], req["leave_type"], req["start_date"].year),
                        )
                    else:
                        conn.execute(
                            """
                            UPDATE leave_balances
                            SET held_days = held_days - %s
                            WHERE employee_id = %s AND leave_type = %s AND year = %s
                            """,
                            (days, req["employee_id"], req["leave_type"], req["start_date"].year),
                        )

                    decider = actor.id if req["employee_id"] != actor.id else None
                    conn.execute(
                        """
                        UPDATE leave_requests
                        SET status = 'CANCELLED',
                            decided_by = COALESCE(%s, decided_by),
                            decision_note = COALESCE(%s, decision_note)
                        WHERE id = %s
                        """,
                        (decider, cleaned_note, rid),
                    )
                    self._insert_audit(
                        conn,
                        action_name="admin_cancel_leave_request",
                        actor=actor,
                        client_ip=client_ip,
                        target_record_id=str(rid),
                        outcome="OK",
                    )
                    return {
                        "request_id": rid,
                        "previous_status": req["status"],
                        "status": "CANCELLED",
                        "restored_days": days,
                    }
        except ForbiddenError:
            self._audit_error(
                action_name="admin_cancel_leave_request",
                actor=actor,
                client_ip=client_ip,
                target_record_id=str(rid),
                outcome="FORBIDDEN",
            )
            raise
        except ValidationError:
            self._audit_error(
                action_name="admin_cancel_leave_request",
                actor=actor,
                client_ip=client_ip,
                target_record_id=str(rid),
                outcome="VALIDATION_ERROR",
            )
            raise

    def correct_approved_leave_days(
        self,
        actor_id: str,
        *,
        request_id: str | UUID,
        new_working_days: Decimal | str | int | float,
        note: str | None = None,
        client_ip: str | None = None,
    ) -> dict[str, Any]:
        """HR admin correction of working_days on an already-APPROVED leave request."""
        actor = self._require_hr_admin(
            actor_id, action_name="admin_correct_approved_leave", client_ip=client_ip
        )
        rid = parse_uuid(request_id, "request_id")
        cleaned_note = note.strip() if isinstance(note, str) and note.strip() else None

        try:
            new_days = _parse_half_day_decimal(new_working_days, "new_working_days")
            if new_days <= Decimal("0.0"):
                raise ValidationError(
                    "new_working_days must be greater than 0 (use cancel to remove leave)."
                )
            with self._db.connection() as conn:
                with conn.transaction():
                    req = conn.execute(
                        """
                        SELECT id, employee_id, leave_type, start_date,
                               working_days, status
                        FROM leave_requests
                        WHERE id = %s
                        FOR UPDATE
                        """,
                        (rid,),
                    ).fetchone()
                    if req is None or req["employee_id"] == actor.id:
                        raise ForbiddenError()
                    if req["status"] != "APPROVED":
                        raise ValidationError(
                            "Only APPROVED leave requests can have working_days corrected."
                        )

                    old_days = _d1(req["working_days"])
                    delta = _d1(new_days - old_days)

                    bal = conn.execute(
                        """
                        SELECT entitled_days, used_days, held_days
                        FROM leave_balances
                        WHERE employee_id = %s AND leave_type = %s AND year = %s
                        FOR UPDATE
                        """,
                        (req["employee_id"], req["leave_type"], req["start_date"].year),
                    ).fetchone()
                    new_used = _d1(bal["used_days"] + delta)
                    if new_used < Decimal("0.0") or (
                        bal["entitled_days"] - new_used - bal["held_days"]
                    ) < Decimal("0.0"):
                        raise ValidationError(
                            "Adjusted working_days would exceed the employee's available balance."
                        )

                    conn.execute(
                        """
                        UPDATE leave_balances
                        SET used_days = %s
                        WHERE employee_id = %s AND leave_type = %s AND year = %s
                        """,
                        (new_used, req["employee_id"], req["leave_type"], req["start_date"].year),
                    )
                    conn.execute(
                        """
                        UPDATE leave_requests
                        SET working_days = %s,
                            decision_note = COALESCE(%s, decision_note)
                        WHERE id = %s
                        """,
                        (new_days, cleaned_note, rid),
                    )
                    self._insert_audit(
                        conn,
                        action_name="admin_correct_approved_leave",
                        actor=actor,
                        client_ip=client_ip,
                        target_record_id=str(rid),
                        outcome="OK",
                    )
                    return {
                        "request_id": rid,
                        "old_working_days": old_days,
                        "new_working_days": new_days,
                        "status": "APPROVED",
                    }
        except ForbiddenError:
            self._audit_error(
                action_name="admin_correct_approved_leave",
                actor=actor,
                client_ip=client_ip,
                target_record_id=str(rid),
                outcome="FORBIDDEN",
            )
            raise
        except ValidationError:
            self._audit_error(
                action_name="admin_correct_approved_leave",
                actor=actor,
                client_ip=client_ip,
                target_record_id=str(rid),
                outcome="VALIDATION_ERROR",
            )
            raise

    # ------------------------------------------------------------------
    # Payslips List & Atomic Bulk Zip Upload (<employee_id>.pdf)
    # ------------------------------------------------------------------

    def list_all_payslips(
        self,
        actor_id: str,
        *,
        period_id: str | None = None,
        client_ip: str | None = None,
    ) -> list[dict[str, Any]]:
        actor = self._require_hr_admin(
            actor_id, action_name="admin_list_payslips", client_ip=client_ip
        )
        with self._db.connection() as conn:
            with conn.transaction():
                if period_id:
                    rows = conn.execute(
                        """
                        SELECT p.employee_id, e.full_name, p.period_id, p.pay_date,
                               p.uploaded_by, p.uploaded_at
                        FROM payslips p
                        JOIN employees e ON e.id = p.employee_id
                        WHERE p.period_id = %s
                        ORDER BY p.employee_id ASC
                        """,
                        (period_id.strip(),),
                    ).fetchall()
                else:
                    rows = conn.execute(
                        """
                        SELECT p.employee_id, e.full_name, p.period_id, p.pay_date,
                               p.uploaded_by, p.uploaded_at
                        FROM payslips p
                        JOIN employees e ON e.id = p.employee_id
                        ORDER BY p.period_id DESC, p.employee_id ASC
                        """
                    ).fetchall()
                self._insert_audit(
                    conn,
                    action_name="admin_list_payslips",
                    actor=actor,
                    client_ip=client_ip,
                    target_record_id=period_id,
                    outcome="OK",
                )
                return [dict(r) for r in rows]

    def bulk_upload_payslips_zip(
        self,
        actor_id: str,
        *,
        period_id: str,
        pay_date: str | date,
        zip_bytes: bytes,
        client_ip: str | None = None,
    ) -> dict[str, Any]:
        """Atomically upload a zip of <employee_id>.pdf files for one period.

        Per PRD v1.2: reports all unmatched files and fails the whole batch if
        ANY file is unmatched or invalid. Stores PDFs only (no pay figures).
        """
        actor = self._require_hr_admin(
            actor_id, action_name="admin_bulk_upload_payslips", client_ip=client_ip
        )
        if self._storage is None:
            raise DomainError("Private object storage is not configured.", status_code=503)

        norm_period = period_id.strip()
        try:
            if not PERIOD_ID_RE.match(norm_period):
                raise ValidationError("period_id must be in YYYY-MM format (e.g. 2026-11).")
            parsed_pay_date = parse_iso_date(pay_date, "pay_date")
            if not zip_bytes:
                raise ValidationError("Uploaded zip file is empty.")

            try:
                zf = zipfile.ZipFile(io.BytesIO(zip_bytes))
            except zipfile.BadZipFile as exc:
                raise ValidationError("Uploaded file is not a valid ZIP archive.") from exc

            entries: list[tuple[str, str, bytes]] = []  # (employee_id, display_name, pdf_bytes)
            unmatched: list[str] = []
            seen_emp_ids: set[str] = set()
            total_uncompressed = 0

            with zf:
                infos = [i for i in zf.infolist() if not i.is_dir()]
                if len(infos) > MAX_ZIP_ENTRIES:
                    raise ValidationError("ZIP archive exceeds maximum entry count.")

                for info in infos:
                    posix_path = PurePosixPath(info.filename)
                    # Skip macOS finder metadata folders/files
                    if "__MACOSX" in posix_path.parts or posix_path.name == ".DS_Store":
                        continue
                    fname = posix_path.name
                    if not fname.lower().endswith(".pdf"):
                        unmatched.append(info.filename)
                        continue
                    if info.file_size > MAX_SINGLE_PDF_BYTES:
                        unmatched.append(info.filename)
                        continue
                    total_uncompressed += info.file_size
                    if total_uncompressed > MAX_TOTAL_ZIP_UNCOMPRESSED_BYTES:
                        raise ValidationError("ZIP archive exceeds total uncompressed size limit.")

                    data = zf.read(info)
                    if len(data) > MAX_SINGLE_PDF_BYTES or not data.startswith(b"%PDF-"):
                        unmatched.append(info.filename)
                        continue

                    emp_id = fname[:-4]
                    if not emp_id or emp_id in seen_emp_ids:
                        unmatched.append(info.filename)
                        continue
                    seen_emp_ids.add(emp_id)
                    entries.append((emp_id, info.filename, data))

            if not entries and not unmatched:
                raise ValidationError("ZIP archive contains no payslip PDF files.")

            with self._db.connection() as conn:
                with conn.transaction():
                    known_emps = {
                        r["id"]
                        for r in conn.execute("SELECT id FROM employees").fetchall()
                    }
                    for emp_id, orig_name, _data in entries:
                        if emp_id not in known_emps:
                            unmatched.append(orig_name)

                    if unmatched:
                        sorted_unmatched = sorted(set(unmatched))
                        raise BulkUploadError(
                            "Bulk payslip upload aborted; unmatched or invalid files: "
                            + ", ".join(sorted_unmatched),
                            unmatched_files=sorted_unmatched,
                        )

                    uploaded_ids: list[str] = []
                    for emp_id, _orig_name, pdf_bytes in entries:
                        file_key = f"payslips/{norm_period}/{emp_id}.pdf"
                        self._storage.put_bytes(
                            file_key, pdf_bytes, content_type="application/pdf"
                        )
                        conn.execute(
                            """
                            INSERT INTO payslips (
                              employee_id, period_id, pay_date, file_key, uploaded_by, uploaded_at
                            )
                            VALUES (%s, %s, %s, %s, %s, now())
                            ON CONFLICT (employee_id, period_id) DO UPDATE
                              SET pay_date = EXCLUDED.pay_date,
                                  file_key = EXCLUDED.file_key,
                                  uploaded_by = EXCLUDED.uploaded_by,
                                  uploaded_at = now()
                            """,
                            (emp_id, norm_period, parsed_pay_date, file_key, actor.id),
                        )
                        uploaded_ids.append(emp_id)

                    self._insert_audit(
                        conn,
                        action_name="admin_bulk_upload_payslips",
                        actor=actor,
                        client_ip=client_ip,
                        target_record_id=f"{norm_period}:count={len(uploaded_ids)}",
                        outcome="OK",
                    )
                    return {
                        "period_id": norm_period,
                        "pay_date": str(parsed_pay_date),
                        "uploaded_count": len(uploaded_ids),
                        "employee_ids": sorted(uploaded_ids),
                    }
        except ValidationError:
            self._audit_error(
                action_name="admin_bulk_upload_payslips",
                actor=actor,
                client_ip=client_ip,
                target_record_id=norm_period or None,
                outcome="VALIDATION_ERROR",
            )
            raise

    # ------------------------------------------------------------------
    # Audit Log Viewer (read-only)
    # ------------------------------------------------------------------

    def list_recent_audit_events(
        self,
        actor_id: str,
        *,
        limit: int = 100,
        client_ip: str | None = None,
    ) -> list[dict[str, Any]]:
        self._require_hr_admin(
            actor_id, action_name="admin_list_audit_log", client_ip=client_ip
        )
        clamped = max(1, min(limit, 500))
        with self._db.connection() as conn:
            rows = conn.execute(
                """
                SELECT event_id, timestamp_utc, source, action_name,
                       actor_employee_id, actor_email, client_ip::text AS client_ip,
                       target_record_id, outcome
                FROM audit_log
                ORDER BY timestamp_utc DESC
                LIMIT %s
                """,
                (clamped,),
            ).fetchall()
            return [dict(r) for r in rows]
