"""Tests for 10-minute preview_id TTL, idempotency, and re-validation on submit."""
from __future__ import annotations

from datetime import date
from decimal import Decimal
from uuid import uuid4

import psycopg
import pytest

from hr_leave_mcp.domain import ForbiddenError, LeaveDomainService, ValidationError
from tests.conftest import MutableClock


def test_preview_valid_within_10_minutes_and_expired_after(
    domain: LeaveDomainService, clock: MutableClock
) -> None:
    p1 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-08", "2026-06-09")
    # 9m 59s later -> still valid
    clock.advance(minutes=9, seconds=59)
    s1 = domain.submit_leave_request("emp-alice", p1.preview_id)
    assert s1.status == "PENDING_APPROVAL"

    # New preview, advance 10m 01s -> expired
    p2 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-15", "2026-06-16")
    clock.advance(minutes=10, seconds=1)
    with pytest.raises(ValidationError, match="expired"):
        domain.submit_leave_request("emp-alice", p2.preview_id)


def test_preview_id_is_idempotency_key_and_does_not_double_hold(
    domain: LeaveDomainService, clock: MutableClock
) -> None:
    p = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-08", "2026-06-10")
    first = domain.submit_leave_request("emp-alice", p.preview_id, reason="First try")
    second = domain.submit_leave_request("emp-alice", p.preview_id, reason="Retry")

    assert second.request_id == first.request_id
    assert second.working_days == Decimal("3.0")

    # Even after 10 minutes, retrying the already-submitted preview_id returns same request_id
    clock.advance(minutes=20)
    third = domain.submit_leave_request("emp-alice", p.preview_id)
    assert third.request_id == first.request_id

    # Held days were incremented ONLY ONCE
    annual = next(
        b
        for b in domain.get_leave_balance("emp-alice", 2026).balances
        if b.leave_type_code == "ANNUAL"
    )
    assert annual.held_days == Decimal("3.0")
    assert annual.remaining_days == Decimal("15.0")


def test_submitting_foreign_or_unknown_preview_id_returns_uniform_403(
    domain: LeaveDomainService,
) -> None:
    p_alice = domain.preview_leave_request(
        "emp-alice", "ANNUAL", "2026-06-08", "2026-06-09"
    )

    # Bob tries Alice's unsubmitted preview_id
    with pytest.raises(ForbiddenError) as err_foreign_unsubmitted:
        domain.submit_leave_request("emp-bob", p_alice.preview_id)

    # Bob tries a random nonexistent UUID
    with pytest.raises(ForbiddenError) as err_missing:
        domain.submit_leave_request("emp-bob", uuid4())

    # Alice submits it; Bob tries Alice's already-submitted preview_id
    domain.submit_leave_request("emp-alice", p_alice.preview_id)
    with pytest.raises(ForbiddenError) as err_foreign_submitted:
        domain.submit_leave_request("emp-bob", p_alice.preview_id)

    assert err_foreign_unsubmitted.value.status_code == 403
    assert err_missing.value.status_code == 403
    assert err_foreign_submitted.value.status_code == 403
    assert (
        err_foreign_unsubmitted.value.message
        == err_missing.value.message
        == err_foreign_submitted.value.message
    )


def test_submit_revalidates_holidays_and_balance_against_current_data(
    domain: LeaveDomainService, admin_conn: psycopg.Connection
) -> None:
    # Case A: holiday added between preview and submit
    p_hol = domain.preview_leave_request(
        "emp-alice", "ANNUAL", "2026-06-08", "2026-06-10"
    )
    assert p_hol.working_days == Decimal("3.0")

    admin_conn.execute(
        "INSERT INTO holidays (date, name) VALUES (%s, %s)",
        (date(2026, 6, 9), "Special Public Holiday"),
    )
    with pytest.raises(ValidationError, match="holiday calendar updated"):
        domain.submit_leave_request("emp-alice", p_hol.preview_id)

    # Case B: balance consumed between preview and submit
    # Set Bob's ANNUAL balance to 4.0 days
    admin_conn.execute(
        """
        UPDATE leave_balances
        SET entitled_days = 4.0, used_days = 0.0, held_days = 0.0
        WHERE employee_id = 'emp-bob' AND leave_type = 'ANNUAL' AND year = 2026
        """
    )
    p_a = domain.preview_leave_request("emp-bob", "ANNUAL", "2026-07-06", "2026-07-08")  # 3 days
    p_b = domain.preview_leave_request("emp-bob", "ANNUAL", "2026-07-13", "2026-07-15")  # 3 days

    domain.submit_leave_request("emp-bob", p_a.preview_id)  # leaves 1.0 remaining
    with pytest.raises(ValidationError, match="Insufficient balance"):
        domain.submit_leave_request("emp-bob", p_b.preview_id)
