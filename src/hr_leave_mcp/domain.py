"""Core domain module for HR Leave & Payslip v1.

Every authorization check, working-day calculation, balance transition,
preview lifecycle rule, and audit log write lives here and nowhere else.
"""
from __future__ import annotations

import ipaddress
import re
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal
from typing import Callable, Literal, Protocol
from uuid import UUID

import psycopg

from hr_leave_mcp.db import Database
from hr_leave_mcp.models import (
    Actor,
    CancelLeaveResponse,
    LeaveBalanceItem,
    LeaveBalanceListResponse,
    LeavePreviewResponse,
    ManagerDecisionResponse,
    MyLeaveRequestItem,
    MyLeaveRequestListResponse,
    PayslipDownload,
    PayslipItem,
    PayslipListResponse,
    PendingTeamLeaveResponse,
    SubmitLeaveResponse,
    TeamLeaveRequestItem,
)
from hr_leave_mcp.storage import ObjectNotFoundError, ObjectStorage

AuditSource = Literal["MCP_TOOL", "WEB_ROUTE", "HR_ADMIN", "SYSTEM"]
AuditOutcome = Literal["OK", "VALIDATION_ERROR", "FORBIDDEN", "DOWNLOAD_COMPLETED"]

PREVIEW_TTL = timedelta(minutes=10)
MAX_DOCUMENT_BYTES = 10 * 1024 * 1024  # 10 MiB max MC/document upload
# \Z, not $: in Python, $ also matches just before a trailing newline.
ISO_DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}\Z")
VALID_LEAVE_STATUSES = frozenset(
    {"PENDING_DOCUMENT", "PENDING_APPROVAL", "APPROVED", "REJECTED", "CANCELLED"}
)
VALID_EMPLOYEE_STATUSES = frozenset({"ACTIVE", "SUSPENDED", "TERMINATED"})
UNIFORM_DENIAL_MESSAGE = "Access denied."


class DomainError(Exception):
    """Base domain exception with HTTP-compatible status code."""

    def __init__(self, message: str, status_code: int) -> None:
        super().__init__(message)
        self.message = message
        self.status_code = status_code


class ForbiddenError(DomainError):
    """Uniform 403 error returned for both missing and forbidden records."""

    def __init__(self) -> None:
        super().__init__(UNIFORM_DENIAL_MESSAGE, status_code=403)


class ValidationError(DomainError):
    """400-class error for invalid inputs or disallowed state transitions."""

    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=400)


class EmailNotifier(Protocol):
    """Hook for outbound email notifications (implemented in a later milestone)."""

    def on_submission(
        self,
        *,
        request_id: UUID,
        employee_name: str,
        leave_type_display: str,
        start_date: date,
        end_date: date,
        working_days: Decimal,
        document_status: str | None,
        approver_emails: list[str],
    ) -> None: ...

    def on_decision(
        self,
        *,
        request_id: UUID,
        employee_email: str,
        status: str,
        remaining_balance: Decimal,
        approver_name: str,
        note: str | None,
    ) -> None: ...

    def on_cancellation(
        self,
        *,
        request_id: UUID,
        employee_name: str,
        approver_emails: list[str],
        reason: str | None,
    ) -> None: ...


class NullEmailNotifier:
    """Stateless no-op notifier for Milestone 1 (emails are a later milestone)."""

    def on_submission(self, **kwargs: object) -> None:
        return None

    def on_decision(self, **kwargs: object) -> None:
        return None

    def on_cancellation(self, **kwargs: object) -> None:
        return None


def _utc_now() -> datetime:
    return datetime.now(timezone.utc)


def _normalize_ip(client_ip: str | None) -> str | None:
    if not client_ip:
        return None
    try:
        return str(ipaddress.ip_address(client_ip.strip()))
    except ValueError:
        return None


def parse_iso_date(value: str | date, field_name: str) -> date:
    """Parse strict ISO YYYY-MM-DD dates as required by PRD v1.2."""
    if isinstance(value, date) and not isinstance(value, datetime):
        return value
    if not isinstance(value, str) or not ISO_DATE_RE.match(value):
        raise ValidationError(f"{field_name} must be a strict ISO date (YYYY-MM-DD).")
    try:
        return date.fromisoformat(value)
    except ValueError as exc:
        raise ValidationError(
            f"{field_name} is not a valid calendar date: {value}"
        ) from exc


def parse_uuid(value: str | UUID, field_name: str) -> UUID:
    if isinstance(value, UUID):
        return value
    if not isinstance(value, str):
        raise ValidationError(f"{field_name} must be a valid UUID.")
    try:
        return UUID(value)
    except ValueError as exc:
        raise ValidationError(f"{field_name} must be a valid UUID.") from exc


def _d1(value: Decimal | int | float | str) -> Decimal:
    return Decimal(str(value)).quantize(Decimal("0.1"))


def _detect_allowed_document_type(data: bytes) -> tuple[str, str]:
    """Validate uploaded MC/supporting document bytes via magic headers.

    Allows PDF, PNG, and JPEG only (prevents HTML/JS/script uploads).
    Returns (canonical_content_type, extension).
    """
    if not data:
        raise ValidationError("Uploaded file is empty.")
    if len(data) > MAX_DOCUMENT_BYTES:
        raise ValidationError("Uploaded file exceeds the 10 MB size limit.")
    if data.startswith(b"%PDF-"):
        return "application/pdf", ".pdf"
    if data.startswith(b"\x89PNG\r\n\x1a\n"):
        return "image/png", ".png"
    if data.startswith(b"\xff\xd8\xff"):
        return "image/jpeg", ".jpg"
    raise ValidationError(
        "Unsupported file format. Please upload a PDF, PNG, or JPEG document."
    )


class LeaveDomainService:
    """Single domain module enforcing every PRD v1.2 rule over Postgres."""

    def __init__(
        self,
        db: Database,
        *,
        app_base_url: str = "",
        clock: Callable[[], datetime] = _utc_now,
        notifier: EmailNotifier | None = None,
        storage: ObjectStorage | None = None,
    ) -> None:
        self._db = db
        self._app_base_url = app_base_url.rstrip("/")
        self._clock = clock
        self._notifier: EmailNotifier = notifier or NullEmailNotifier()
        self._storage = storage

    # ------------------------------------------------------------------
    # Audit logging (append-only)
    # ------------------------------------------------------------------

    def _insert_audit(
        self,
        conn: psycopg.Connection,
        *,
        source: AuditSource,
        action_name: str,
        actor_employee_id: str | None,
        actor_email: str | None,
        client_ip: str | None,
        target_record_id: str | None,
        outcome: AuditOutcome,
    ) -> None:
        conn.execute(
            """
            INSERT INTO audit_log (
              source, action_name, actor_employee_id, actor_email,
              client_ip, target_record_id, outcome
            )
            VALUES (%s, %s, %s, %s, %s::inet, %s, %s)
            """,
            (
                source,
                action_name,
                actor_employee_id,
                actor_email,
                _normalize_ip(client_ip),
                target_record_id,
                outcome,
            ),
        )

    def _audit_standalone(
        self,
        *,
        source: AuditSource,
        action_name: str,
        actor_employee_id: str | None,
        actor_email: str | None,
        client_ip: str | None,
        target_record_id: str | None,
        outcome: AuditOutcome,
    ) -> None:
        """Persist an audit entry in its own transaction (survives business rollbacks)."""
        with self._db.connection() as audit_conn:
            with audit_conn.transaction():
                self._insert_audit(
                    audit_conn,
                    source=source,
                    action_name=action_name,
                    actor_employee_id=actor_employee_id,
                    actor_email=actor_email,
                    client_ip=client_ip,
                    target_record_id=target_record_id,
                    outcome=outcome,
                )

    def record_auth_failure(
        self,
        *,
        source: AuditSource = "MCP_TOOL",
        action_name: str = "auth_gate",
        actor_employee_id: str | None = None,
        client_ip: str | None = None,
    ) -> None:
        self._audit_standalone(
            source=source,
            action_name=action_name,
            actor_employee_id=actor_employee_id,
            actor_email=None,
            client_ip=client_ip,
            target_record_id=None,
            outcome="FORBIDDEN",
        )

    # ------------------------------------------------------------------
    # Layer 2: live status gate (no cache)
    # ------------------------------------------------------------------

    def _load_active_actor_in_tx(
        self,
        conn: psycopg.Connection,
        actor_id: str,
        *,
        require_hr_admin: bool = False,
        source: AuditSource,
        action_name: str,
        client_ip: str | None,
    ) -> Actor:
        row = conn.execute(
            """
            SELECT id, work_email, full_name, department, status,
                   reporting_manager_id, is_hr_admin
            FROM employees
            WHERE id = %s
            """,
            (actor_id,),
        ).fetchone()

        if row is None or row["status"] != "ACTIVE":
            self._audit_standalone(
                source=source,
                action_name=action_name,
                actor_employee_id=actor_id,
                actor_email=row["work_email"] if row else None,
                client_ip=client_ip,
                target_record_id=None,
                outcome="FORBIDDEN",
            )
            raise ForbiddenError()

        if require_hr_admin and not row["is_hr_admin"]:
            self._audit_standalone(
                source=source,
                action_name=action_name,
                actor_employee_id=row["id"],
                actor_email=row["work_email"],
                client_ip=client_ip,
                target_record_id=None,
                outcome="FORBIDDEN",
            )
            raise ForbiddenError()

        return Actor(
            id=row["id"],
            work_email=row["work_email"],
            full_name=row["full_name"],
            department=row["department"],
            status=row["status"],
            reporting_manager_id=row["reporting_manager_id"],
            is_hr_admin=row["is_hr_admin"],
        )

    def authenticate_actor(
        self,
        actor_id: str,
        *,
        require_hr_admin: bool = False,
        source: AuditSource = "MCP_TOOL",
        action_name: str = "auth_gate",
        client_ip: str | None = None,
    ) -> Actor:
        """Layer 2 live Postgres lookup. Rejects non-ACTIVE employees with 403."""
        with self._db.connection() as conn:
            return self._load_active_actor_in_tx(
                conn,
                actor_id,
                require_hr_admin=require_hr_admin,
                source=source,
                action_name=action_name,
                client_ip=client_ip,
            )

    # ------------------------------------------------------------------
    # Working days, leave types, overlap, approver helpers
    # ------------------------------------------------------------------

    def _compute_working_days(
        self,
        conn: psycopg.Connection,
        start_date: date,
        end_date: date,
        half_day: bool,
    ) -> Decimal:
        if end_date < start_date:
            raise ValidationError("end_date must be on or after start_date.")
        if start_date.year != end_date.year:
            raise ValidationError(
                "Leave requests cannot span two calendar years; submit one request per year."
            )
        if half_day and start_date != end_date:
            raise ValidationError(
                "Half-day leave requires start_date and end_date to be the same date."
            )

        rows = conn.execute(
            "SELECT date FROM holidays WHERE date BETWEEN %s AND %s",
            (start_date, end_date),
        ).fetchall()
        holiday_dates = {r["date"] for r in rows}

        weekday_count = 0
        cursor = start_date
        while cursor <= end_date:
            if cursor.weekday() < 5 and cursor not in holiday_dates:
                weekday_count += 1
            cursor += timedelta(days=1)

        if half_day:
            return Decimal("0.5") if weekday_count == 1 else Decimal("0.0")
        return _d1(weekday_count)

    def _resolve_leave_type(
        self, conn: psycopg.Connection, leave_type_input: str
    ) -> dict:
        normalized = leave_type_input.strip()
        if not normalized:
            raise ValidationError("leave_type is required.")
        row = conn.execute(
            """
            SELECT code, display_name, chat_label, requires_document
            FROM leave_types
            WHERE UPPER(code) = UPPER(%s) OR UPPER(display_name) = UPPER(%s)
            """,
            (normalized, normalized),
        ).fetchone()
        if row is None:
            raise ValidationError(f"Unknown leave_type: {leave_type_input}")
        return row

    def _count_teammate_overlap(
        self,
        conn: psycopg.Connection,
        *,
        employee_id: str,
        reporting_manager_id: str | None,
        start_date: date,
        end_date: date,
    ) -> int:
        if reporting_manager_id is None:
            return 0
        row = conn.execute(
            """
            SELECT COUNT(DISTINCT lr.employee_id) AS overlap_count
            FROM leave_requests lr
            JOIN employees e ON e.id = lr.employee_id
            WHERE e.reporting_manager_id = %s
              AND lr.employee_id <> %s
              AND lr.status = 'APPROVED'
              AND lr.start_date <= %s
              AND lr.end_date >= %s
            """,
            (reporting_manager_id, employee_id, end_date, start_date),
        ).fetchone()
        return int(row["overlap_count"])

    def _has_own_overlapping_request(
        self,
        conn: psycopg.Connection,
        *,
        employee_id: str,
        start_date: date,
        end_date: date,
    ) -> bool:
        row = conn.execute(
            """
            SELECT 1
            FROM leave_requests
            WHERE employee_id = %s
              AND status IN ('PENDING_DOCUMENT', 'PENDING_APPROVAL', 'APPROVED')
              AND start_date <= %s
              AND end_date >= %s
            LIMIT 1
            """,
            (employee_id, end_date, start_date),
        ).fetchone()
        return row is not None

    def _approver_emails_for_employee(
        self, conn: psycopg.Connection, actor: Actor
    ) -> list[str]:
        if actor.reporting_manager_id is not None:
            mgr = conn.execute(
                "SELECT work_email FROM employees WHERE id = %s AND status = 'ACTIVE'",
                (actor.reporting_manager_id,),
            ).fetchone()
            return [mgr["work_email"]] if mgr else []
        # No manager -> routes to HR admins (excluding self)
        rows = conn.execute(
            """
            SELECT work_email
            FROM employees
            WHERE is_hr_admin = true AND status = 'ACTIVE' AND id <> %s
            ORDER BY id
            """,
            (actor.id,),
        ).fetchall()
        return [r["work_email"] for r in rows]

    def _upload_url(self, request_id: UUID) -> str:
        return f"{self._app_base_url}/leave/{request_id}/document"

    def _payslip_url(self, period_id: str) -> str:
        return f"{self._app_base_url}/payslips/{period_id}"

    # ------------------------------------------------------------------
    # Tool 1: get_leave_balance
    # ------------------------------------------------------------------

    def get_leave_balance(
        self,
        actor_id: str,
        year: int,
        *,
        source: AuditSource = "MCP_TOOL",
        client_ip: str | None = None,
    ) -> LeaveBalanceListResponse:
        with self._db.connection() as conn:
            with conn.transaction():
                actor = self._load_active_actor_in_tx(
                    conn,
                    actor_id,
                    source=source,
                    action_name="get_leave_balance",
                    client_ip=client_ip,
                )
                rows = conn.execute(
                    """
                    SELECT lb.leave_type, lt.display_name,
                           lb.entitled_days, lb.used_days, lb.held_days
                    FROM leave_balances lb
                    JOIN leave_types lt ON lt.code = lb.leave_type
                    WHERE lb.employee_id = %s AND lb.year = %s
                    ORDER BY lt.code
                    """,
                    (actor.id, year),
                ).fetchall()

                items = [
                    LeaveBalanceItem(
                        leave_type_code=r["leave_type"],
                        leave_type=r["display_name"],
                        entitled_days=_d1(r["entitled_days"]),
                        used_days=_d1(r["used_days"]),
                        held_days=_d1(r["held_days"]),
                        remaining_days=_d1(
                            r["entitled_days"] - r["used_days"] - r["held_days"]
                        ),
                    )
                    for r in rows
                ]

                self._insert_audit(
                    conn,
                    source=source,
                    action_name="get_leave_balance",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=f"{actor.id}:{year}",
                    outcome="OK",
                )
                return LeaveBalanceListResponse(year=year, balances=items)

    # ------------------------------------------------------------------
    # Tool 2: preview_leave_request
    # ------------------------------------------------------------------

    def preview_leave_request(
        self,
        actor_id: str,
        leave_type: str,
        start_date: str | date,
        end_date: str | date,
        half_day: bool = False,
        *,
        source: AuditSource = "MCP_TOOL",
        client_ip: str | None = None,
    ) -> LeavePreviewResponse:
        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                source=source,
                action_name="preview_leave_request",
                client_ip=client_ip,
            )
            try:
                start = parse_iso_date(start_date, "start_date")
                end = parse_iso_date(end_date, "end_date")
                with conn.transaction():
                    lt = self._resolve_leave_type(conn, leave_type)
                    working_days = self._compute_working_days(
                        conn, start, end, half_day
                    )
                    if working_days <= Decimal("0.0"):
                        raise ValidationError(
                            "Requested dates contain no working days."
                        )

                    if self._has_own_overlapping_request(
                        conn,
                        employee_id=actor.id,
                        start_date=start,
                        end_date=end,
                    ):
                        raise ValidationError(
                            "Requested dates overlap with an existing pending or approved leave request."
                        )

                    bal = conn.execute(
                        """
                        SELECT entitled_days, used_days, held_days
                        FROM leave_balances
                        WHERE employee_id = %s AND leave_type = %s AND year = %s
                        """,
                        (actor.id, lt["code"], start.year),
                    ).fetchone()
                    if bal is None:
                        raise ValidationError(
                            f"No {lt['display_name']} balance configured for {start.year}."
                        )

                    remaining_before = _d1(
                        bal["entitled_days"] - bal["used_days"] - bal["held_days"]
                    )
                    remaining_after = _d1(remaining_before - working_days)
                    if remaining_after < Decimal("0.0"):
                        raise ValidationError(
                            f"Insufficient balance: {remaining_before} days remaining, "
                            f"{working_days} days requested."
                        )

                    overlap_count = self._count_teammate_overlap(
                        conn,
                        employee_id=actor.id,
                        reporting_manager_id=actor.reporting_manager_id,
                        start_date=start,
                        end_date=end,
                    )

                    now = self._clock()
                    expires_at = now + PREVIEW_TTL
                    inserted = conn.execute(
                        """
                        INSERT INTO leave_previews (
                          employee_id, leave_type, start_date, end_date,
                          half_day, working_days, requires_document,
                          expires_at, created_at
                        )
                        VALUES (%s, %s, %s, %s, %s, %s, %s, %s, %s)
                        RETURNING id, expires_at
                        """,
                        (
                            actor.id,
                            lt["code"],
                            start,
                            end,
                            half_day,
                            working_days,
                            lt["requires_document"],
                            expires_at,
                            now,
                        ),
                    ).fetchone()

                    preview_id: UUID = inserted["id"]
                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="preview_leave_request",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=str(preview_id),
                        outcome="OK",
                    )

                    return LeavePreviewResponse(
                        preview_id=preview_id,
                        expires_at=inserted["expires_at"],
                        leave_type=lt["display_name"],
                        start_date=start,
                        end_date=end,
                        half_day=half_day,
                        working_days=working_days,
                        remaining_balance_before=remaining_before,
                        remaining_balance_after=remaining_after,
                        requires_document=lt["requires_document"],
                        teammate_overlap_count=overlap_count,
                    )
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="preview_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=None,
                    outcome="VALIDATION_ERROR",
                )
                raise

    # ------------------------------------------------------------------
    # Tool 3: submit_leave_request
    # ------------------------------------------------------------------

    def submit_leave_request(
        self,
        actor_id: str,
        preview_id: str | UUID,
        reason: str | None = None,
        *,
        source: AuditSource = "MCP_TOOL",
        client_ip: str | None = None,
    ) -> SubmitLeaveResponse:
        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                source=source,
                action_name="submit_leave_request",
                client_ip=client_ip,
            )
            try:
                pid = parse_uuid(preview_id, "preview_id")
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="submit_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(preview_id),
                    outcome="VALIDATION_ERROR",
                )
                raise

            notify_payload: dict | None = None
            try:
                with conn.transaction():
                    # Check idempotency FIRST (existing request with this preview_id)
                    existing = conn.execute(
                        """
                        SELECT lr.id, lr.employee_id, lr.status, lr.start_date,
                               lr.end_date, lr.half_day, lr.working_days,
                               lr.reason, lr.document_status, lt.display_name
                        FROM leave_requests lr
                        JOIN leave_types lt ON lt.code = lr.leave_type
                        WHERE lr.preview_id = %s
                        """,
                        (pid,),
                    ).fetchone()

                    if existing is not None:
                        if existing["employee_id"] != actor.id:
                            raise ForbiddenError()
                        self._insert_audit(
                            conn,
                            source=source,
                            action_name="submit_leave_request",
                            actor_employee_id=actor.id,
                            actor_email=actor.work_email,
                            client_ip=client_ip,
                            target_record_id=str(existing["id"]),
                            outcome="OK",
                        )
                        return SubmitLeaveResponse(
                            request_id=existing["id"],
                            status=existing["status"],
                            leave_type=existing["display_name"],
                            start_date=existing["start_date"],
                            end_date=existing["end_date"],
                            half_day=existing["half_day"],
                            working_days=_d1(existing["working_days"]),
                            reason=existing["reason"],
                            document_status=existing["document_status"],
                            upload_url=(
                                self._upload_url(existing["id"])
                                if existing["status"] == "PENDING_DOCUMENT"
                                else None
                            ),
                        )

                    # Lock the preview row to serialize concurrent duplicate submits
                    preview = conn.execute(
                        """
                        SELECT id, employee_id, leave_type, start_date, end_date,
                               half_day, working_days, requires_document, expires_at
                        FROM leave_previews
                        WHERE id = %s
                        FOR UPDATE
                        """,
                        (pid,),
                    ).fetchone()

                    # Uniform 403 for missing or another employee's preview_id
                    if preview is None or preview["employee_id"] != actor.id:
                        raise ForbiddenError()

                    # Re-check existing request after acquiring preview row lock
                    existing_after_lock = conn.execute(
                        """
                        SELECT lr.id, lr.status, lr.start_date, lr.end_date,
                               lr.half_day, lr.working_days, lr.reason,
                               lr.document_status, lt.display_name
                        FROM leave_requests lr
                        JOIN leave_types lt ON lt.code = lr.leave_type
                        WHERE lr.preview_id = %s
                        """,
                        (pid,),
                    ).fetchone()
                    if existing_after_lock is not None:
                        self._insert_audit(
                            conn,
                            source=source,
                            action_name="submit_leave_request",
                            actor_employee_id=actor.id,
                            actor_email=actor.work_email,
                            client_ip=client_ip,
                            target_record_id=str(existing_after_lock["id"]),
                            outcome="OK",
                        )
                        return SubmitLeaveResponse(
                            request_id=existing_after_lock["id"],
                            status=existing_after_lock["status"],
                            leave_type=existing_after_lock["display_name"],
                            start_date=existing_after_lock["start_date"],
                            end_date=existing_after_lock["end_date"],
                            half_day=existing_after_lock["half_day"],
                            working_days=_d1(existing_after_lock["working_days"]),
                            reason=existing_after_lock["reason"],
                            document_status=existing_after_lock["document_status"],
                            upload_url=(
                                self._upload_url(existing_after_lock["id"])
                                if existing_after_lock["status"] == "PENDING_DOCUMENT"
                                else None
                            ),
                        )

                    now = self._clock()
                    if now > preview["expires_at"]:
                        raise ValidationError(
                            "Preview has expired; please preview the leave request again."
                        )

                    # Re-validate against current database state
                    lt = conn.execute(
                        """
                        SELECT code, display_name, requires_document
                        FROM leave_types
                        WHERE code = %s
                        """,
                        (preview["leave_type"],),
                    ).fetchone()
                    if lt is None:
                        raise ValidationError("Leave type is no longer available.")

                    recomputed_days = self._compute_working_days(
                        conn,
                        preview["start_date"],
                        preview["end_date"],
                        preview["half_day"],
                    )
                    if recomputed_days != _d1(preview["working_days"]):
                        raise ValidationError(
                            "Working days changed since preview (holiday calendar updated); "
                            "please preview again."
                        )
                    if recomputed_days <= Decimal("0.0"):
                        raise ValidationError(
                            "Requested dates contain no working days."
                        )

                    if self._has_own_overlapping_request(
                        conn,
                        employee_id=actor.id,
                        start_date=preview["start_date"],
                        end_date=preview["end_date"],
                    ):
                        raise ValidationError(
                            "Requested dates overlap with an existing pending or approved leave request."
                        )

                    bal = conn.execute(
                        """
                        SELECT entitled_days, used_days, held_days
                        FROM leave_balances
                        WHERE employee_id = %s AND leave_type = %s AND year = %s
                        FOR UPDATE
                        """,
                        (actor.id, lt["code"], preview["start_date"].year),
                    ).fetchone()
                    if bal is None:
                        raise ValidationError(
                            f"No {lt['display_name']} balance configured for {preview['start_date'].year}."
                        )

                    remaining = _d1(
                        bal["entitled_days"] - bal["used_days"] - bal["held_days"]
                    )
                    if remaining < recomputed_days:
                        raise ValidationError(
                            f"Insufficient balance: {remaining} days remaining, "
                            f"{recomputed_days} days requested."
                        )

                    # Hold days immediately
                    conn.execute(
                        """
                        UPDATE leave_balances
                        SET held_days = held_days + %s
                        WHERE employee_id = %s AND leave_type = %s AND year = %s
                        """,
                        (
                            recomputed_days,
                            actor.id,
                            lt["code"],
                            preview["start_date"].year,
                        ),
                    )

                    if lt["requires_document"]:
                        req_status = "PENDING_DOCUMENT"
                        doc_status = "MISSING"
                    else:
                        req_status = "PENDING_APPROVAL"
                        doc_status = None

                    cleaned_reason = (
                        reason.strip() if isinstance(reason, str) and reason.strip() else None
                    )
                    inserted = conn.execute(
                        """
                        INSERT INTO leave_requests (
                          employee_id, leave_type, start_date, end_date,
                          half_day, working_days, reason, status,
                          document_status, preview_id
                        )
                        VALUES (%s, %s, %s, %s, %s, %s, %s, %s, %s, %s)
                        RETURNING id
                        """,
                        (
                            actor.id,
                            lt["code"],
                            preview["start_date"],
                            preview["end_date"],
                            preview["half_day"],
                            recomputed_days,
                            cleaned_reason,
                            req_status,
                            doc_status,
                            pid,
                        ),
                    ).fetchone()
                    request_id: UUID = inserted["id"]

                    approver_emails = self._approver_emails_for_employee(conn, actor)
                    notify_payload = {
                        "request_id": request_id,
                        "employee_name": actor.full_name,
                        "leave_type_display": lt["display_name"],
                        "start_date": preview["start_date"],
                        "end_date": preview["end_date"],
                        "working_days": recomputed_days,
                        "document_status": doc_status,
                        "approver_emails": approver_emails,
                    }

                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="submit_leave_request",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=str(request_id),
                        outcome="OK",
                    )

                    response = SubmitLeaveResponse(
                        request_id=request_id,
                        status=req_status,
                        leave_type=lt["display_name"],
                        start_date=preview["start_date"],
                        end_date=preview["end_date"],
                        half_day=preview["half_day"],
                        working_days=recomputed_days,
                        reason=cleaned_reason,
                        document_status=doc_status,
                        upload_url=(
                            self._upload_url(request_id)
                            if req_status == "PENDING_DOCUMENT"
                            else None
                        ),
                    )
            except ForbiddenError:
                self._audit_standalone(
                    source=source,
                    action_name="submit_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(pid),
                    outcome="FORBIDDEN",
                )
                raise
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="submit_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(pid),
                    outcome="VALIDATION_ERROR",
                )
                raise

        # Outside the with block: the email goes only after the commit.
        if notify_payload is not None:
            self._notifier.on_submission(**notify_payload)
        return response

    # ------------------------------------------------------------------
    # Tool 4: list_my_leave_requests
    # ------------------------------------------------------------------

    def list_my_leave_requests(
        self,
        actor_id: str,
        year: int,
        status: str | None = None,
        *,
        source: AuditSource = "MCP_TOOL",
        client_ip: str | None = None,
    ) -> MyLeaveRequestListResponse:
        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                source=source,
                action_name="list_my_leave_requests",
                client_ip=client_ip,
            )
            normalized_status: str | None = None
            if status is not None:
                normalized_status = status.strip().upper()
                if normalized_status not in VALID_LEAVE_STATUSES:
                    self._audit_standalone(
                        source=source,
                        action_name="list_my_leave_requests",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=None,
                        outcome="VALIDATION_ERROR",
                    )
                    raise ValidationError(f"Invalid status filter: {status}")

            with conn.transaction():
                params: list[object] = [actor.id, year]
                where_status = ""
                if normalized_status is not None:
                    where_status = "AND lr.status = %s"
                    params.append(normalized_status)

                rows = conn.execute(
                    f"""
                    SELECT lr.id, lt.display_name, lr.start_date, lr.end_date,
                           lr.half_day, lr.working_days, lr.status,
                           lr.document_status, lr.reason, lr.decision_note,
                           lr.created_at
                    FROM leave_requests lr
                    JOIN leave_types lt ON lt.code = lr.leave_type
                    WHERE lr.employee_id = %s
                      AND EXTRACT(YEAR FROM lr.start_date) = %s
                      {where_status}
                    ORDER BY lr.created_at DESC, lr.id DESC
                    """,
                    tuple(params),
                ).fetchall()

                items = [
                    MyLeaveRequestItem(
                        request_id=r["id"],
                        leave_type=r["display_name"],
                        start_date=r["start_date"],
                        end_date=r["end_date"],
                        half_day=r["half_day"],
                        working_days=_d1(r["working_days"]),
                        status=r["status"],
                        document_status=r["document_status"],
                        reason=r["reason"],
                        decision_note=r["decision_note"],
                        created_at=r["created_at"],
                    )
                    for r in rows
                ]

                self._insert_audit(
                    conn,
                    source=source,
                    action_name="list_my_leave_requests",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=f"{actor.id}:{year}",
                    outcome="OK",
                )
                return MyLeaveRequestListResponse(year=year, requests=items)

    # ------------------------------------------------------------------
    # Tool 5: cancel_leave_request
    # ------------------------------------------------------------------

    def cancel_leave_request(
        self,
        actor_id: str,
        request_id: str | UUID,
        reason: str | None = None,
        *,
        source: AuditSource = "MCP_TOOL",
        client_ip: str | None = None,
    ) -> CancelLeaveResponse:
        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                source=source,
                action_name="cancel_leave_request",
                client_ip=client_ip,
            )
            try:
                rid = parse_uuid(request_id, "request_id")
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="cancel_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(request_id),
                    outcome="VALIDATION_ERROR",
                )
                raise

            notify_payload: dict | None = None
            try:
                with conn.transaction():
                    req = conn.execute(
                        """
                        SELECT id, employee_id, leave_type, start_date, working_days, status
                        FROM leave_requests
                        WHERE id = %s
                        FOR UPDATE
                        """,
                        (rid,),
                    ).fetchone()

                    # Layer 3 ownership + uniform 403 for missing or foreign request
                    if req is None or req["employee_id"] != actor.id:
                        raise ForbiddenError()

                    if req["status"] not in ("PENDING_DOCUMENT", "PENDING_APPROVAL"):
                        raise ValidationError(
                            "Only pending leave requests can be cancelled from chat."
                        )

                    working_days = _d1(req["working_days"])
                    # Release held days
                    conn.execute(
                        """
                        UPDATE leave_balances
                        SET held_days = held_days - %s
                        WHERE employee_id = %s AND leave_type = %s AND year = %s
                        """,
                        (
                            working_days,
                            actor.id,
                            req["leave_type"],
                            req["start_date"].year,
                        ),
                    )

                    cleaned_reason = (
                        reason.strip() if isinstance(reason, str) and reason.strip() else None
                    )
                    # Keep decided_by NULL so self-approval CHECK (decided_by <> employee_id) holds
                    conn.execute(
                        """
                        UPDATE leave_requests
                        SET status = 'CANCELLED',
                            decision_note = COALESCE(%s, decision_note)
                        WHERE id = %s
                        """,
                        (cleaned_reason, rid),
                    )

                    approver_emails = self._approver_emails_for_employee(conn, actor)
                    notify_payload = {
                        "request_id": rid,
                        "employee_name": actor.full_name,
                        "approver_emails": approver_emails,
                        "reason": cleaned_reason,
                    }

                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="cancel_leave_request",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=str(rid),
                        outcome="OK",
                    )

                    response = CancelLeaveResponse(
                        request_id=rid,
                        status="CANCELLED",
                        released_days=working_days,
                    )
            except ForbiddenError:
                self._audit_standalone(
                    source=source,
                    action_name="cancel_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="FORBIDDEN",
                )
                raise
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="cancel_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="VALIDATION_ERROR",
                )
                raise

        # Outside the with block: the email goes only after the commit.
        if notify_payload is not None:
            self._notifier.on_cancellation(**notify_payload)
        return response

    # ------------------------------------------------------------------
    # Tool 6: list_payslips
    # ------------------------------------------------------------------

    def list_payslips(
        self,
        actor_id: str,
        year: int,
        *,
        source: AuditSource = "MCP_TOOL",
        client_ip: str | None = None,
    ) -> PayslipListResponse:
        with self._db.connection() as conn:
            with conn.transaction():
                actor = self._load_active_actor_in_tx(
                    conn,
                    actor_id,
                    source=source,
                    action_name="list_payslips",
                    client_ip=client_ip,
                )
                rows = conn.execute(
                    """
                    SELECT period_id, pay_date
                    FROM payslips
                    WHERE employee_id = %s
                      AND LEFT(period_id, 4) = %s
                    ORDER BY period_id DESC
                    """,
                    (actor.id, str(year)),
                ).fetchall()

                items = [
                    PayslipItem(
                        period_id=r["period_id"],
                        pay_date=r["pay_date"],
                        download_url=self._payslip_url(r["period_id"]),
                    )
                    for r in rows
                ]

                self._insert_audit(
                    conn,
                    source=source,
                    action_name="list_payslips",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=f"{actor.id}:{year}",
                    outcome="OK",
                )
                return PayslipListResponse(year=year, payslips=items)

    # ------------------------------------------------------------------
    # Tool 7: list_pending_team_leave
    # ------------------------------------------------------------------

    def list_pending_team_leave(
        self,
        actor_id: str,
        *,
        source: AuditSource = "MCP_TOOL",
        client_ip: str | None = None,
    ) -> PendingTeamLeaveResponse:
        with self._db.connection() as conn:
            with conn.transaction():
                actor = self._load_active_actor_in_tx(
                    conn,
                    actor_id,
                    source=source,
                    action_name="list_pending_team_leave",
                    client_ip=client_ip,
                )
                rows = conn.execute(
                    """
                    SELECT lr.id, lr.employee_id, e.full_name, lt.chat_label,
                           lr.start_date, lr.end_date, lr.half_day,
                           lr.working_days, lr.status, lr.document_status
                    FROM leave_requests lr
                    JOIN employees e ON e.id = lr.employee_id
                    JOIN leave_types lt ON lt.code = lr.leave_type
                    WHERE e.reporting_manager_id = %s
                      AND lr.status IN ('PENDING_APPROVAL', 'PENDING_DOCUMENT')
                    ORDER BY lr.start_date ASC, lr.created_at ASC
                    """,
                    (actor.id,),
                ).fetchall()

                items: list[TeamLeaveRequestItem] = []
                for r in rows:
                    overlap_count = self._count_teammate_overlap(
                        conn,
                        employee_id=r["employee_id"],
                        reporting_manager_id=actor.id,
                        start_date=r["start_date"],
                        end_date=r["end_date"],
                    )
                    items.append(
                        TeamLeaveRequestItem(
                            request_id=r["id"],
                            employee_name=r["full_name"],
                            leave_type=r["chat_label"],  # STRICTLY chat_label ONLY
                            start_date=r["start_date"],
                            end_date=r["end_date"],
                            half_day=r["half_day"],
                            working_days=_d1(r["working_days"]),
                            status=r["status"],
                            document_status=r["document_status"],
                            teammate_overlap_count=overlap_count,
                        )
                    )

                self._insert_audit(
                    conn,
                    source=source,
                    action_name="list_pending_team_leave",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=actor.id,
                    outcome="OK",
                )
                return PendingTeamLeaveResponse(requests=items)

    # ------------------------------------------------------------------
    # Tool 8: approve_leave_request
    # ------------------------------------------------------------------

    def approve_leave_request(
        self,
        actor_id: str,
        request_id: str | UUID,
        comment: str | None = None,
        *,
        source: AuditSource = "MCP_TOOL",
        client_ip: str | None = None,
    ) -> ManagerDecisionResponse:
        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                source=source,
                action_name="approve_leave_request",
                client_ip=client_ip,
            )
            try:
                rid = parse_uuid(request_id, "request_id")
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="approve_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(request_id),
                    outcome="VALIDATION_ERROR",
                )
                raise

            notify_payload: dict | None = None
            try:
                with conn.transaction():
                    req = conn.execute(
                        """
                        SELECT lr.id, lr.employee_id, lr.leave_type,
                               lr.start_date, lr.end_date, lr.working_days,
                               lr.status, e.full_name, e.work_email,
                               e.reporting_manager_id, lt.chat_label
                        FROM leave_requests lr
                        JOIN employees e ON e.id = lr.employee_id
                        JOIN leave_types lt ON lt.code = lr.leave_type
                        WHERE lr.id = %s
                        FOR UPDATE OF lr
                        """,
                        (rid,),
                    ).fetchone()

                    # Layer 3: uniform 403 for missing, self-approval, no-manager, or non-direct-report
                    if (
                        req is None
                        or req["employee_id"] == actor.id
                        or req["reporting_manager_id"] is None
                        or req["reporting_manager_id"] != actor.id
                    ):
                        raise ForbiddenError()

                    if req["status"] != "PENDING_APPROVAL":
                        raise ValidationError(
                            "Leave request must be in PENDING_APPROVAL status to be approved."
                        )

                    working_days = _d1(req["working_days"])
                    bal = conn.execute(
                        """
                        UPDATE leave_balances
                        SET held_days = held_days - %s,
                            used_days = used_days + %s
                        WHERE employee_id = %s AND leave_type = %s AND year = %s
                        RETURNING entitled_days, used_days, held_days
                        """,
                        (
                            working_days,
                            working_days,
                            req["employee_id"],
                            req["leave_type"],
                            req["start_date"].year,
                        ),
                    ).fetchone()

                    cleaned_comment = (
                        comment.strip()
                        if isinstance(comment, str) and comment.strip()
                        else None
                    )
                    conn.execute(
                        """
                        UPDATE leave_requests
                        SET status = 'APPROVED',
                            decided_by = %s,
                            decision_note = %s
                        WHERE id = %s
                        """,
                        (actor.id, cleaned_comment, rid),
                    )

                    remaining_balance = _d1(
                        bal["entitled_days"] - bal["used_days"] - bal["held_days"]
                    )
                    notify_payload = {
                        "request_id": rid,
                        "employee_email": req["work_email"],
                        "status": "APPROVED",
                        "remaining_balance": remaining_balance,
                        "approver_name": actor.full_name,
                        "note": cleaned_comment,
                    }

                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="approve_leave_request",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=str(rid),
                        outcome="OK",
                    )

                    response = ManagerDecisionResponse(
                        request_id=rid,
                        employee_name=req["full_name"],
                        leave_type=req["chat_label"],  # STRICTLY chat_label ONLY
                        start_date=req["start_date"],
                        end_date=req["end_date"],
                        working_days=working_days,
                        status="APPROVED",
                        decision_note=cleaned_comment,
                    )
            except ForbiddenError:
                self._audit_standalone(
                    source=source,
                    action_name="approve_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="FORBIDDEN",
                )
                raise
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="approve_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="VALIDATION_ERROR",
                )
                raise

        # Outside the with block: the email goes only after the commit.
        if notify_payload is not None:
            self._notifier.on_decision(**notify_payload)
        return response

    # ------------------------------------------------------------------
    # Tool 9: reject_leave_request
    # ------------------------------------------------------------------

    def reject_leave_request(
        self,
        actor_id: str,
        request_id: str | UUID,
        rejection_reason: str,
        *,
        source: AuditSource = "MCP_TOOL",
        client_ip: str | None = None,
    ) -> ManagerDecisionResponse:
        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                source=source,
                action_name="reject_leave_request",
                client_ip=client_ip,
            )
            try:
                rid = parse_uuid(request_id, "request_id")
                cleaned_reason = (
                    rejection_reason.strip()
                    if isinstance(rejection_reason, str)
                    else ""
                )
                if not cleaned_reason:
                    raise ValidationError("rejection_reason must be non-empty.")
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="reject_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(request_id),
                    outcome="VALIDATION_ERROR",
                )
                raise

            notify_payload: dict | None = None
            try:
                with conn.transaction():
                    req = conn.execute(
                        """
                        SELECT lr.id, lr.employee_id, lr.leave_type,
                               lr.start_date, lr.end_date, lr.working_days,
                               lr.status, e.full_name, e.work_email,
                               e.reporting_manager_id, lt.chat_label
                        FROM leave_requests lr
                        JOIN employees e ON e.id = lr.employee_id
                        JOIN leave_types lt ON lt.code = lr.leave_type
                        WHERE lr.id = %s
                        FOR UPDATE OF lr
                        """,
                        (rid,),
                    ).fetchone()

                    # Layer 3: uniform 403 for missing, self-approval, no-manager, or non-direct-report
                    if (
                        req is None
                        or req["employee_id"] == actor.id
                        or req["reporting_manager_id"] is None
                        or req["reporting_manager_id"] != actor.id
                    ):
                        raise ForbiddenError()

                    if req["status"] not in ("PENDING_APPROVAL", "PENDING_DOCUMENT"):
                        raise ValidationError(
                            "Decided or cancelled leave requests cannot be rejected."
                        )

                    working_days = _d1(req["working_days"])
                    bal = conn.execute(
                        """
                        UPDATE leave_balances
                        SET held_days = held_days - %s
                        WHERE employee_id = %s AND leave_type = %s AND year = %s
                        RETURNING entitled_days, used_days, held_days
                        """,
                        (
                            working_days,
                            req["employee_id"],
                            req["leave_type"],
                            req["start_date"].year,
                        ),
                    ).fetchone()

                    conn.execute(
                        """
                        UPDATE leave_requests
                        SET status = 'REJECTED',
                            decided_by = %s,
                            decision_note = %s
                        WHERE id = %s
                        """,
                        (actor.id, cleaned_reason, rid),
                    )

                    remaining_balance = _d1(
                        bal["entitled_days"] - bal["used_days"] - bal["held_days"]
                    )
                    notify_payload = {
                        "request_id": rid,
                        "employee_email": req["work_email"],
                        "status": "REJECTED",
                        "remaining_balance": remaining_balance,
                        "approver_name": actor.full_name,
                        "note": cleaned_reason,
                    }

                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="reject_leave_request",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=str(rid),
                        outcome="OK",
                    )

                    response = ManagerDecisionResponse(
                        request_id=rid,
                        employee_name=req["full_name"],
                        leave_type=req["chat_label"],  # STRICTLY chat_label ONLY
                        start_date=req["start_date"],
                        end_date=req["end_date"],
                        working_days=working_days,
                        status="REJECTED",
                        decision_note=cleaned_reason,
                    )
            except ForbiddenError:
                self._audit_standalone(
                    source=source,
                    action_name="reject_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="FORBIDDEN",
                )
                raise
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="reject_leave_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="VALIDATION_ERROR",
                )
                raise

        # Outside the with block: the email goes only after the commit.
        if notify_payload is not None:
            self._notifier.on_decision(**notify_payload)
        return response

    # ------------------------------------------------------------------
    # Domain rules for HR Admin / Browser / Revocation (PRD Layer 2 & 3)
    # ------------------------------------------------------------------

    def set_employee_status(
        self,
        actor_id: str | None,
        target_employee_id: str,
        new_status: Literal["ACTIVE", "SUSPENDED", "TERMINATED"],
        *,
        source: Literal["HR_ADMIN", "SYSTEM"] = "HR_ADMIN",
        client_ip: str | None = None,
    ) -> None:
        """Update employee status; TERMINATED immediately deletes all refresh tokens."""
        if new_status not in VALID_EMPLOYEE_STATUSES:
            raise ValidationError(f"Invalid employee status: {new_status}")

        with self._db.connection() as conn:
            actor: Actor | None = None
            if source == "HR_ADMIN":
                if actor_id is None:
                    raise ForbiddenError()
                actor = self._load_active_actor_in_tx(
                    conn,
                    actor_id,
                    require_hr_admin=True,
                    source=source,
                    action_name="set_employee_status",
                    client_ip=client_ip,
                )

            try:
                with conn.transaction():
                    updated = conn.execute(
                        """
                        UPDATE employees
                        SET status = %s, updated_at = now()
                        WHERE id = %s
                        RETURNING id
                        """,
                        (new_status, target_employee_id),
                    ).fetchone()
                    if updated is None:
                        raise ForbiddenError()

                    if new_status == "TERMINATED":
                        conn.execute(
                            "DELETE FROM oauth_refresh_tokens WHERE employee_id = %s",
                            (target_employee_id,),
                        )
                        conn.execute(
                            "DELETE FROM oauth_authorization_codes WHERE employee_id = %s",
                            (target_employee_id,),
                        )
                        conn.execute(
                            "DELETE FROM browser_sessions WHERE employee_id = %s",
                            (target_employee_id,),
                        )

                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="set_employee_status",
                        actor_employee_id=actor.id if actor else None,
                        actor_email=actor.work_email if actor else None,
                        client_ip=client_ip,
                        target_record_id=f"{target_employee_id}:{new_status}",
                        outcome="OK",
                    )
            except ForbiddenError:
                self._audit_standalone(
                    source=source,
                    action_name="set_employee_status",
                    actor_employee_id=actor.id if actor else actor_id,
                    actor_email=actor.work_email if actor else None,
                    client_ip=client_ip,
                    target_record_id=target_employee_id,
                    outcome="FORBIDDEN",
                )
                raise

    def mark_document_received(
        self,
        actor_id: str,
        request_id: str | UUID,
        *,
        source: Literal["WEB_ROUTE", "HR_ADMIN"] = "WEB_ROUTE",
        client_ip: str | None = None,
    ) -> MyLeaveRequestItem:
        """Mark required document RECEIVED and advance PENDING_DOCUMENT -> PENDING_APPROVAL."""
        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                require_hr_admin=(source == "HR_ADMIN"),
                source=source,
                action_name="mark_document_received",
                client_ip=client_ip,
            )
            rid = parse_uuid(request_id, "request_id")

            try:
                with conn.transaction():
                    req = conn.execute(
                        """
                        SELECT lr.id, lr.employee_id, lr.start_date, lr.end_date,
                               lr.half_day, lr.working_days, lr.status,
                               lr.reason, lr.decision_note, lr.created_at,
                               lt.display_name
                        FROM leave_requests lr
                        JOIN leave_types lt ON lt.code = lr.leave_type
                        WHERE lr.id = %s
                        FOR UPDATE OF lr
                        """,
                        (rid,),
                    ).fetchone()

                    if req is None:
                        raise ForbiddenError()
                    if source == "WEB_ROUTE" and req["employee_id"] != actor.id:
                        raise ForbiddenError()

                    if req["status"] != "PENDING_DOCUMENT":
                        raise ValidationError(
                            "Leave request is not awaiting a document."
                        )

                    conn.execute(
                        """
                        UPDATE leave_requests
                        SET document_status = 'RECEIVED',
                            status = 'PENDING_APPROVAL'
                        WHERE id = %s
                        """,
                        (rid,),
                    )

                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="mark_document_received",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=str(rid),
                        outcome="OK",
                    )

                    return MyLeaveRequestItem(
                        request_id=req["id"],
                        leave_type=req["display_name"],
                        start_date=req["start_date"],
                        end_date=req["end_date"],
                        half_day=req["half_day"],
                        working_days=_d1(req["working_days"]),
                        status="PENDING_APPROVAL",
                        document_status="RECEIVED",
                        reason=req["reason"],
                        decision_note=req["decision_note"],
                        created_at=req["created_at"],
                    )
            except ForbiddenError:
                self._audit_standalone(
                    source=source,
                    action_name="mark_document_received",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="FORBIDDEN",
                )
                raise
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="mark_document_received",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="VALIDATION_ERROR",
                )
                raise

    def decide_no_manager_request(
        self,
        actor_id: str,
        request_id: str | UUID,
        decision: Literal["APPROVED", "REJECTED"],
        note: str | None = None,
        *,
        client_ip: str | None = None,
    ) -> ManagerDecisionResponse:
        """HR admin decision route for employees with reporting_manager_id IS NULL.

        Self-approval block still applies even for HR admins.
        """
        if decision not in ("APPROVED", "REJECTED"):
            raise ValidationError("decision must be APPROVED or REJECTED.")

        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                require_hr_admin=True,
                source="HR_ADMIN",
                action_name="decide_no_manager_request",
                client_ip=client_ip,
            )
            rid = parse_uuid(request_id, "request_id")
            cleaned_note = (
                note.strip() if isinstance(note, str) and note.strip() else None
            )
            if decision == "REJECTED" and not cleaned_note:
                self._audit_standalone(
                    source="HR_ADMIN",
                    action_name="decide_no_manager_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="VALIDATION_ERROR",
                )
                raise ValidationError("A non-empty note is required when rejecting.")

            notify_payload: dict | None = None
            try:
                with conn.transaction():
                    req = conn.execute(
                        """
                        SELECT lr.id, lr.employee_id, lr.leave_type,
                               lr.start_date, lr.end_date, lr.working_days,
                               lr.status, e.full_name, e.work_email,
                               e.reporting_manager_id, lt.chat_label
                        FROM leave_requests lr
                        JOIN employees e ON e.id = lr.employee_id
                        JOIN leave_types lt ON lt.code = lr.leave_type
                        WHERE lr.id = %s
                        FOR UPDATE OF lr
                        """,
                        (rid,),
                    ).fetchone()

                    # Uniform 403 if missing, self-approval, or requester has a manager
                    if (
                        req is None
                        or req["employee_id"] == actor.id
                        or req["reporting_manager_id"] is not None
                    ):
                        raise ForbiddenError()

                    working_days = _d1(req["working_days"])
                    if decision == "APPROVED":
                        if req["status"] != "PENDING_APPROVAL":
                            raise ValidationError(
                                "Leave request must be in PENDING_APPROVAL status to be approved."
                            )
                        bal = conn.execute(
                            """
                            UPDATE leave_balances
                            SET held_days = held_days - %s,
                                used_days = used_days + %s
                            WHERE employee_id = %s AND leave_type = %s AND year = %s
                            RETURNING entitled_days, used_days, held_days
                            """,
                            (
                                working_days,
                                working_days,
                                req["employee_id"],
                                req["leave_type"],
                                req["start_date"].year,
                            ),
                        ).fetchone()
                    else:
                        if req["status"] not in ("PENDING_APPROVAL", "PENDING_DOCUMENT"):
                            raise ValidationError(
                                "Decided or cancelled leave requests cannot be rejected."
                            )
                        bal = conn.execute(
                            """
                            UPDATE leave_balances
                            SET held_days = held_days - %s
                            WHERE employee_id = %s AND leave_type = %s AND year = %s
                            RETURNING entitled_days, used_days, held_days
                            """,
                            (
                                working_days,
                                req["employee_id"],
                                req["leave_type"],
                                req["start_date"].year,
                            ),
                        ).fetchone()

                    conn.execute(
                        """
                        UPDATE leave_requests
                        SET status = %s,
                            decided_by = %s,
                            decision_note = %s
                        WHERE id = %s
                        """,
                        (decision, actor.id, cleaned_note, rid),
                    )

                    remaining_balance = _d1(
                        bal["entitled_days"] - bal["used_days"] - bal["held_days"]
                    )
                    notify_payload = {
                        "request_id": rid,
                        "employee_email": req["work_email"],
                        "status": decision,
                        "remaining_balance": remaining_balance,
                        "approver_name": actor.full_name,
                        "note": cleaned_note,
                    }

                    self._insert_audit(
                        conn,
                        source="HR_ADMIN",
                        action_name="decide_no_manager_request",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=str(rid),
                        outcome="OK",
                    )

                    response = ManagerDecisionResponse(
                        request_id=rid,
                        employee_name=req["full_name"],
                        leave_type=req["chat_label"],
                        start_date=req["start_date"],
                        end_date=req["end_date"],
                        working_days=working_days,
                        status=decision,
                        decision_note=cleaned_note,
                    )
            except ForbiddenError:
                self._audit_standalone(
                    source="HR_ADMIN",
                    action_name="decide_no_manager_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="FORBIDDEN",
                )
                raise
            except ValidationError:
                self._audit_standalone(
                    source="HR_ADMIN",
                    action_name="decide_no_manager_request",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="VALIDATION_ERROR",
                )
                raise

        # Outside the with block: the email goes only after the commit.
        if notify_payload is not None:
            self._notifier.on_decision(**notify_payload)
        return response

    def get_payslip_for_download(
        self,
        actor_id: str,
        period_id: str,
        *,
        source: AuditSource = "WEB_ROUTE",
        client_ip: str | None = None,
    ) -> PayslipDownload:
        """Layer 2 + Layer 3 check for GET /payslips/{period_id}.

        Returns uniform 403 if the period does not exist for this employee,
        revealing nothing about whether another employee has a payslip for period_id.
        """
        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                source=source,
                action_name="get_payslip_for_download",
                client_ip=client_ip,
            )
            try:
                with conn.transaction():
                    row = conn.execute(
                        """
                        SELECT employee_id, period_id, pay_date, file_key
                        FROM payslips
                        WHERE employee_id = %s AND period_id = %s
                        """,
                        (actor.id, period_id),
                    ).fetchone()
                    if row is None:
                        raise ForbiddenError()

                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="get_payslip_for_download",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=f"{actor.id}:{period_id}",
                        outcome="DOWNLOAD_COMPLETED",
                    )
                    return PayslipDownload(
                        employee_id=row["employee_id"],
                        period_id=row["period_id"],
                        pay_date=row["pay_date"],
                        file_key=row["file_key"],
                    )
            except ForbiddenError:
                self._audit_standalone(
                    source=source,
                    action_name="get_payslip_for_download",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=f"{actor.id}:{period_id}",
                    outcome="FORBIDDEN",
                )
                raise

    def download_payslip_pdf(
        self,
        actor_id: str,
        period_id: str,
        *,
        source: AuditSource = "WEB_ROUTE",
        client_ip: str | None = None,
    ) -> tuple[PayslipDownload, bytes]:
        """Authorize and load payslip PDF bytes from private object storage.

        Enforces Layer 2 (ACTIVE) + Layer 3 (ownership, uniform 403) and writes
        DOWNLOAD_COMPLETED to audit_log only after the PDF bytes are loaded.
        """
        if self._storage is None:
            raise DomainError("Private object storage is not configured.", status_code=503)

        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                source=source,
                action_name="download_payslip",
                client_ip=client_ip,
            )
            try:
                with conn.transaction():
                    row = conn.execute(
                        """
                        SELECT employee_id, period_id, pay_date, file_key
                        FROM payslips
                        WHERE employee_id = %s AND period_id = %s
                        """,
                        (actor.id, period_id),
                    ).fetchone()
                    if row is None:
                        raise ForbiddenError()

                    try:
                        pdf_bytes = self._storage.get_bytes(row["file_key"])
                    except ObjectNotFoundError as exc:
                        raise DomainError(
                            "Payslip file is unavailable in private storage.",
                            status_code=503,
                        ) from exc

                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="download_payslip",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=f"{actor.id}:{period_id}",
                        outcome="DOWNLOAD_COMPLETED",
                    )
                    meta = PayslipDownload(
                        employee_id=row["employee_id"],
                        period_id=row["period_id"],
                        pay_date=row["pay_date"],
                        file_key=row["file_key"],
                    )
                    return meta, pdf_bytes
            except ForbiddenError:
                self._audit_standalone(
                    source=source,
                    action_name="download_payslip",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=f"{actor.id}:{period_id}",
                    outcome="FORBIDDEN",
                )
                raise

    def get_document_upload_context(
        self,
        actor_id: str,
        request_id: str | UUID,
        *,
        source: AuditSource = "WEB_ROUTE",
        client_ip: str | None = None,
    ) -> MyLeaveRequestItem:
        """Layer 2 + Layer 3 ownership check for GET /leave/{request_id}/document."""
        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                source=source,
                action_name="view_document_upload",
                client_ip=client_ip,
            )
            try:
                rid = parse_uuid(request_id, "request_id")
            except ValidationError:
                # Uniform 403 on browser route so bad/unknown IDs never leak existence
                self._audit_standalone(
                    source=source,
                    action_name="view_document_upload",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(request_id),
                    outcome="FORBIDDEN",
                )
                raise ForbiddenError() from None

            try:
                with conn.transaction():
                    req = conn.execute(
                        """
                        SELECT lr.id, lr.employee_id, lr.start_date, lr.end_date,
                               lr.half_day, lr.working_days, lr.status,
                               lr.document_status, lr.reason, lr.decision_note,
                               lr.created_at, lt.display_name
                        FROM leave_requests lr
                        JOIN leave_types lt ON lt.code = lr.leave_type
                        WHERE lr.id = %s
                        """,
                        (rid,),
                    ).fetchone()
                    if req is None or req["employee_id"] != actor.id:
                        raise ForbiddenError()

                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="view_document_upload",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=str(rid),
                        outcome="OK",
                    )
                    return MyLeaveRequestItem(
                        request_id=req["id"],
                        leave_type=req["display_name"],
                        start_date=req["start_date"],
                        end_date=req["end_date"],
                        half_day=req["half_day"],
                        working_days=_d1(req["working_days"]),
                        status=req["status"],
                        document_status=req["document_status"],
                        reason=req["reason"],
                        decision_note=req["decision_note"],
                        created_at=req["created_at"],
                    )
            except ForbiddenError:
                self._audit_standalone(
                    source=source,
                    action_name="view_document_upload",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="FORBIDDEN",
                )
                raise

    def upload_leave_document(
        self,
        actor_id: str,
        request_id: str | UUID,
        *,
        data: bytes,
        source: AuditSource = "WEB_ROUTE",
        client_ip: str | None = None,
    ) -> MyLeaveRequestItem:
        """Store an owner's MC/supporting document privately and move to PENDING_APPROVAL."""
        if self._storage is None:
            raise DomainError("Private object storage is not configured.", status_code=503)

        with self._db.connection() as conn:
            actor = self._load_active_actor_in_tx(
                conn,
                actor_id,
                source=source,
                action_name="upload_leave_document",
                client_ip=client_ip,
            )
            try:
                rid = parse_uuid(request_id, "request_id")
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="upload_leave_document",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(request_id),
                    outcome="FORBIDDEN",
                )
                raise ForbiddenError() from None

            try:
                with conn.transaction():
                    req = conn.execute(
                        """
                        SELECT lr.id, lr.employee_id, lr.start_date, lr.end_date,
                               lr.half_day, lr.working_days, lr.status,
                               lr.reason, lr.decision_note, lr.created_at,
                               lt.display_name
                        FROM leave_requests lr
                        JOIN leave_types lt ON lt.code = lr.leave_type
                        WHERE lr.id = %s
                        FOR UPDATE OF lr
                        """,
                        (rid,),
                    ).fetchone()

                    # Layer 3 ownership check FIRST (uniform 403 before any validation)
                    if req is None or req["employee_id"] != actor.id:
                        raise ForbiddenError()

                    if req["status"] != "PENDING_DOCUMENT":
                        raise ValidationError(
                            "Leave request is not awaiting a document."
                        )

                    content_type, ext = _detect_allowed_document_type(data)
                    file_key = f"leave-documents/{actor.id}/{rid}{ext}"

                    conn.execute(
                        """
                        INSERT INTO leave_documents (
                          request_id, file_key, content_type, size_bytes, uploaded_by
                        )
                        VALUES (%s, %s, %s, %s, %s)
                        ON CONFLICT (request_id) DO UPDATE
                          SET file_key = EXCLUDED.file_key,
                              content_type = EXCLUDED.content_type,
                              size_bytes = EXCLUDED.size_bytes,
                              uploaded_by = EXCLUDED.uploaded_by,
                              uploaded_at = now()
                        """,
                        (rid, file_key, content_type, len(data), actor.id),
                    )
                    conn.execute(
                        """
                        UPDATE leave_requests
                        SET document_status = 'RECEIVED',
                            status = 'PENDING_APPROVAL'
                        WHERE id = %s
                        """,
                        (rid,),
                    )

                    self._insert_audit(
                        conn,
                        source=source,
                        action_name="upload_leave_document",
                        actor_employee_id=actor.id,
                        actor_email=actor.work_email,
                        client_ip=client_ip,
                        target_record_id=str(rid),
                        outcome="OK",
                    )

                    # Written last, so a failed statement above leaves no file behind.
                    # A failed COMMIT still keeps it: the commit may have happened.
                    self._storage.put_bytes(file_key, data, content_type=content_type)

                    return MyLeaveRequestItem(
                        request_id=req["id"],
                        leave_type=req["display_name"],
                        start_date=req["start_date"],
                        end_date=req["end_date"],
                        half_day=req["half_day"],
                        working_days=_d1(req["working_days"]),
                        status="PENDING_APPROVAL",
                        document_status="RECEIVED",
                        reason=req["reason"],
                        decision_note=req["decision_note"],
                        created_at=req["created_at"],
                    )
            except ForbiddenError:
                self._audit_standalone(
                    source=source,
                    action_name="upload_leave_document",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="FORBIDDEN",
                )
                raise
            except ValidationError:
                self._audit_standalone(
                    source=source,
                    action_name="upload_leave_document",
                    actor_employee_id=actor.id,
                    actor_email=actor.work_email,
                    client_ip=client_ip,
                    target_record_id=str(rid),
                    outcome="VALIDATION_ERROR",
                )
                raise
