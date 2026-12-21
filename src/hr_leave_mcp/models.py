"""Strict Pydantic allowlist models for chat responses and internal domain types.

Every MCP tool response MUST pass through one of the AllowlistModel subclasses
below (with `extra="forbid"`), matching the Chat field allowlist in PRD v1.2.
"""
from __future__ import annotations

from dataclasses import dataclass
from datetime import date, datetime
from decimal import Decimal
from typing import Literal
from uuid import UUID

from pydantic import BaseModel, ConfigDict


class AllowlistModel(BaseModel):
    """Base model enforcing strict field allowlisting (no accidental extra keys)."""

    model_config = ConfigDict(extra="forbid", frozen=True)


# --- Employee (own records) chat response models ---


class LeaveBalanceItem(AllowlistModel):
    leave_type_code: str
    leave_type: str  # leave_types.display_name
    entitled_days: Decimal
    used_days: Decimal
    held_days: Decimal
    remaining_days: Decimal


class LeaveBalanceListResponse(AllowlistModel):
    year: int
    balances: list[LeaveBalanceItem]


class LeavePreviewResponse(AllowlistModel):
    preview_id: UUID
    expires_at: datetime
    leave_type: str  # leave_types.display_name
    start_date: date
    end_date: date
    half_day: bool
    working_days: Decimal
    remaining_balance_before: Decimal
    remaining_balance_after: Decimal
    requires_document: bool
    teammate_overlap_count: int


class SubmitLeaveResponse(AllowlistModel):
    request_id: UUID
    status: Literal[
        "PENDING_DOCUMENT", "PENDING_APPROVAL", "APPROVED", "REJECTED", "CANCELLED"
    ]
    leave_type: str  # leave_types.display_name
    start_date: date
    end_date: date
    half_day: bool
    working_days: Decimal
    reason: str | None
    document_status: Literal["MISSING", "RECEIVED"] | None
    upload_url: str | None


class MyLeaveRequestItem(AllowlistModel):
    request_id: UUID
    leave_type: str  # leave_types.display_name
    start_date: date
    end_date: date
    half_day: bool
    working_days: Decimal
    status: Literal[
        "PENDING_DOCUMENT", "PENDING_APPROVAL", "APPROVED", "REJECTED", "CANCELLED"
    ]
    document_status: Literal["MISSING", "RECEIVED"] | None
    reason: str | None
    decision_note: str | None
    created_at: datetime


class MyLeaveRequestListResponse(AllowlistModel):
    year: int
    requests: list[MyLeaveRequestItem]


class CancelLeaveResponse(AllowlistModel):
    request_id: UUID
    status: Literal["CANCELLED"]
    released_days: Decimal


class PayslipItem(AllowlistModel):
    period_id: str
    pay_date: date
    download_url: str  # /payslips/{period_id}; never file_key, never pay figures


class PayslipListResponse(AllowlistModel):
    year: int
    payslips: list[PayslipItem]


# --- Manager (direct reports) chat response models ---
# STRICT ALLOWLIST: chat_label only (never real leave type), NO reason, NO balances,
# NO payslips, overlap as count only.


class TeamLeaveRequestItem(AllowlistModel):
    request_id: UUID
    employee_name: str
    leave_type: str  # leave_types.chat_label ONLY
    start_date: date
    end_date: date
    half_day: bool
    working_days: Decimal
    status: Literal["PENDING_DOCUMENT", "PENDING_APPROVAL"]
    document_status: Literal["MISSING", "RECEIVED"] | None
    teammate_overlap_count: int


class PendingTeamLeaveResponse(AllowlistModel):
    requests: list[TeamLeaveRequestItem]


class ManagerDecisionResponse(AllowlistModel):
    request_id: UUID
    employee_name: str
    leave_type: str  # leave_types.chat_label ONLY
    start_date: date
    end_date: date
    working_days: Decimal
    status: Literal["APPROVED", "REJECTED"]
    decision_note: str | None


# --- Internal domain types (never serialized directly to chat) ---


@dataclass(frozen=True)
class Actor:
    id: str
    work_email: str
    full_name: str
    department: str
    status: str
    reporting_manager_id: str | None
    is_hr_admin: bool


@dataclass(frozen=True)
class PayslipDownload:
    employee_id: str
    period_id: str
    pay_date: date
    file_key: str
