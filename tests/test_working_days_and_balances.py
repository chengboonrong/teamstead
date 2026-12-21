"""Tests for working-day calculation, balance lifecycle, and Exit Criterion 4."""
from __future__ import annotations

from datetime import date, timedelta
from decimal import Decimal

import psycopg
import pytest

from hr_leave_mcp.domain import LeaveDomainService, ValidationError, parse_iso_date
from hr_leave_mcp.storage import LocalPrivateStorage, build_synthetic_pdf


def _independent_working_days(
    start: date, end: date, holidays: set[date], half_day: bool = False
) -> Decimal:
    """Independent reference implementation for Exit Criterion 4 verification."""
    count = 0
    d = start
    while d <= end:
        if d.weekday() < 5 and d not in holidays:
            count += 1
        d += timedelta(days=1)
    if half_day:
        return Decimal("0.5") if count == 1 else Decimal("0.0")
    return Decimal(count).quantize(Decimal("0.1"))


def test_working_days_excludes_weekends_and_public_holidays(
    domain: LeaveDomainService,
) -> None:
    # 2026-04-30 (Thu) to 2026-05-04 (Mon):
    # Thu Apr 30 = working (1)
    # Fri May 1  = Labour Day holiday (excluded)
    # Sat May 2  = weekend (excluded)
    # Sun May 3  = weekend (excluded)
    # Mon May 4  = working (2)
    preview = domain.preview_leave_request(
        "emp-alice", "ANNUAL", "2026-04-30", "2026-05-04"
    )
    assert preview.working_days == Decimal("2.0")
    assert preview.remaining_balance_before == Decimal("18.0")
    assert preview.remaining_balance_after == Decimal("16.0")

    # Full Mon-Fri week with no holidays (2026-06-08 to 2026-06-12) -> 5.0 days
    p_week = domain.preview_leave_request(
        "emp-alice", "ANNUAL", "2026-06-08", "2026-06-12"
    )
    assert p_week.working_days == Decimal("5.0")


def test_half_day_and_edge_date_validation(domain: LeaveDomainService) -> None:
    # Valid single working day half-day -> 0.5
    p_half = domain.preview_leave_request(
        "emp-alice", "ANNUAL", "2026-06-10", "2026-06-10", half_day=True
    )
    assert p_half.working_days == Decimal("0.5")
    assert p_half.remaining_balance_after == Decimal("17.5")

    # Half-day across multiple days -> rejected
    with pytest.raises(ValidationError, match="same date"):
        domain.preview_leave_request(
            "emp-alice", "ANNUAL", "2026-06-10", "2026-06-11", half_day=True
        )

    # Half-day on weekend -> rejected (0 working days)
    with pytest.raises(ValidationError, match="no working days"):
        domain.preview_leave_request(
            "emp-alice", "ANNUAL", "2026-06-06", "2026-06-06", half_day=True
        )

    # Half-day on public holiday (2026-05-01 Labour Day) -> rejected
    with pytest.raises(ValidationError, match="no working days"):
        domain.preview_leave_request(
            "emp-alice", "ANNUAL", "2026-05-01", "2026-05-01", half_day=True
        )

    # Weekend-only range -> rejected
    with pytest.raises(ValidationError, match="no working days"):
        domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-06", "2026-06-07")

    # Cross-year range -> rejected per documented v1 rule
    with pytest.raises(ValidationError, match="two calendar years"):
        domain.preview_leave_request("emp-alice", "ANNUAL", "2026-12-30", "2027-01-04")

    # Strict ISO date format enforcement
    for bad_date in ("2026/06/10", "2026-6-10", "2026-02-30", "2026-06-10T09:00:00"):
        with pytest.raises(ValidationError):
            domain.preview_leave_request("emp-alice", "ANNUAL", bad_date, "2026-06-10")


def test_balance_hold_release_and_use_transitions(domain: LeaveDomainService) -> None:
    def annual_bal(emp_id: str):
        bals = domain.get_leave_balance(emp_id, 2026).balances
        return next(b for b in bals if b.leave_type_code == "ANNUAL")

    # 1. Preview does NOT hold days
    p1 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-08", "2026-06-10")
    assert p1.working_days == Decimal("3.0")
    b = annual_bal("emp-alice")
    assert (b.entitled_days, b.used_days, b.held_days, b.remaining_days) == (
        Decimal("18.0"),
        Decimal("0.0"),
        Decimal("0.0"),
        Decimal("18.0"),
    )

    # 2. Submit holds 3.0 days
    s1 = domain.submit_leave_request("emp-alice", p1.preview_id, reason="Family trip")
    assert s1.status == "PENDING_APPROVAL"
    assert s1.upload_url is None
    b = annual_bal("emp-alice")
    assert (b.used_days, b.held_days, b.remaining_days) == (
        Decimal("0.0"),
        Decimal("3.0"),
        Decimal("15.0"),
    )

    # 3. Cancel pending releases 3.0 held days
    c1 = domain.cancel_leave_request("emp-alice", s1.request_id, reason="Plans changed")
    assert c1.status == "CANCELLED"
    assert c1.released_days == Decimal("3.0")
    b = annual_bal("emp-alice")
    assert (b.used_days, b.held_days, b.remaining_days) == (
        Decimal("0.0"),
        Decimal("0.0"),
        Decimal("18.0"),
    )

    # 4. Submit again, then reject -> releases held days
    p2 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-15", "2026-06-16")
    s2 = domain.submit_leave_request("emp-alice", p2.preview_id)
    assert annual_bal("emp-alice").held_days == Decimal("2.0")

    r2 = domain.reject_leave_request("emp-mgr-a", s2.request_id, "Release week crunch")
    assert r2.status == "REJECTED"
    b = annual_bal("emp-alice")
    assert (b.used_days, b.held_days, b.remaining_days) == (
        Decimal("0.0"),
        Decimal("0.0"),
        Decimal("18.0"),
    )

    # 5. Submit again, then approve -> moves held_days to used_days
    p3 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-22", "2026-06-24")
    s3 = domain.submit_leave_request("emp-alice", p3.preview_id)
    assert annual_bal("emp-alice").held_days == Decimal("3.0")

    a3 = domain.approve_leave_request("emp-mgr-a", s3.request_id, comment="Enjoy")
    assert a3.status == "APPROVED"
    b = annual_bal("emp-alice")
    assert (b.used_days, b.held_days, b.remaining_days) == (
        Decimal("3.0"),
        Decimal("0.0"),
        Decimal("15.0"),
    )

    # 6. Already-approved leave cannot be cancelled from chat or re-decided
    with pytest.raises(ValidationError):
        domain.cancel_leave_request("emp-alice", s3.request_id)
    with pytest.raises(ValidationError):
        domain.approve_leave_request("emp-mgr-a", s3.request_id)
    with pytest.raises(ValidationError):
        domain.reject_leave_request("emp-mgr-a", s3.request_id, "Too late")


def test_document_required_lifecycle_blocks_approval_until_received(
    domain: LeaveDomainService,
) -> None:
    # SICK leave requires a document (MC)
    p = domain.preview_leave_request("emp-alice", "SICK", "2026-07-06", "2026-07-07")
    assert p.requires_document is True

    s = domain.submit_leave_request("emp-alice", p.preview_id, reason="Flu and fever")
    assert s.status == "PENDING_DOCUMENT"
    assert s.document_status == "MISSING"
    assert s.upload_url == f"/leave/{s.request_id}/document"

    # Held immediately
    sick_bal = next(
        b
        for b in domain.get_leave_balance("emp-alice", 2026).balances
        if b.leave_type_code == "SICK"
    )
    assert sick_bal.held_days == Decimal("2.0")

    # Manager sees it in pending team leave with document_status=MISSING, chat_label="Leave"
    team = domain.list_pending_team_leave("emp-mgr-a").requests
    assert len(team) == 1
    assert team[0].status == "PENDING_DOCUMENT"
    assert team[0].document_status == "MISSING"
    assert team[0].leave_type == "Leave"

    # Manager cannot approve while still PENDING_DOCUMENT
    with pytest.raises(ValidationError, match="PENDING_APPROVAL"):
        domain.approve_leave_request("emp-mgr-a", s.request_id)

    # Employee uploads MC -> document_status=RECEIVED, status=PENDING_APPROVAL
    updated = domain.mark_document_received("emp-alice", s.request_id, source="WEB_ROUTE")
    assert updated.status == "PENDING_APPROVAL"
    assert updated.document_status == "RECEIVED"

    # Now manager approves
    decision = domain.approve_leave_request("emp-mgr-a", s.request_id)
    assert decision.status == "APPROVED"
    sick_bal_after = next(
        b
        for b in domain.get_leave_balance("emp-alice", 2026).balances
        if b.leave_type_code == "SICK"
    )
    assert sick_bal_after.held_days == Decimal("0.0")
    assert sick_bal_after.used_days == Decimal("2.0")


def test_teammate_overlap_counts_only_approved_same_team_teammates(
    domain: LeaveDomainService,
) -> None:
    # Carol is on a different team (emp-mgr-b) - approved leave should NOT count for Alice
    p_carol = domain.preview_leave_request("emp-carol", "ANNUAL", "2026-07-13", "2026-07-15")
    s_carol = domain.submit_leave_request("emp-carol", p_carol.preview_id)
    domain.approve_leave_request("emp-mgr-b", s_carol.request_id)

    # Bob is on Alice's team (emp-mgr-a) - PENDING leave should NOT count yet
    p_bob = domain.preview_leave_request("emp-bob", "ANNUAL", "2026-07-14", "2026-07-16")
    s_bob = domain.submit_leave_request("emp-bob", p_bob.preview_id)

    p_alice_before = domain.preview_leave_request(
        "emp-alice", "ANNUAL", "2026-07-13", "2026-07-15"
    )
    assert p_alice_before.teammate_overlap_count == 0

    # Once Bob is APPROVED, Alice's overlap count becomes 1
    domain.approve_leave_request("emp-mgr-a", s_bob.request_id)
    p_alice_after = domain.preview_leave_request(
        "emp-alice", "ANNUAL", "2026-07-13", "2026-07-15"
    )
    assert p_alice_after.teammate_overlap_count == 1

    # Submitting Alice's request: manager also sees overlap_count = 1
    domain.submit_leave_request("emp-alice", p_alice_after.preview_id)
    team = domain.list_pending_team_leave("emp-mgr-a").requests
    assert len(team) == 1
    assert team[0].teammate_overlap_count == 1


def test_exit_criterion_4_independent_recomputation_zero_discrepancies(
    domain: LeaveDomainService, admin_conn: psycopg.Connection
) -> None:
    """Exit Criterion 4: HR independently recomputes working days, holiday exclusions,
    and balance changes across a realistic multi-request workload with zero discrepancies.
    """
    holidays = {
        r["date"]
        for r in admin_conn.execute("SELECT date FROM holidays").fetchall()
    }

    # Execute a diverse batch of requests for Alice (ANNUAL: 18.0, SICK: 14.0)
    # 1. Approved multi-day spanning Labour Day holiday (2026-05-01) and weekend
    p1 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-04-30", "2026-05-05")
    s1 = domain.submit_leave_request("emp-alice", p1.preview_id)
    domain.approve_leave_request("emp-mgr-a", s1.request_id)

    # 2. Approved half-day
    p2 = domain.preview_leave_request(
        "emp-alice", "ANNUAL", "2026-08-28", "2026-08-28", half_day=True
    )
    s2 = domain.submit_leave_request("emp-alice", p2.preview_id)
    domain.approve_leave_request("emp-mgr-a", s2.request_id)

    # 3. Pending approval spanning National Day holiday (2026-08-31 Mon)
    p3 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-08-31", "2026-09-02")
    s3 = domain.submit_leave_request("emp-alice", p3.preview_id)

    # 4. Cancelled pending spanning Malaysia Day (2026-09-16 Wed)
    p4 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-09-15", "2026-09-17")
    s4 = domain.submit_leave_request("emp-alice", p4.preview_id)
    domain.cancel_leave_request("emp-alice", s4.request_id)

    # 5. Rejected spanning Christmas Day (2026-12-25 Fri)
    p5 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-12-24", "2026-12-28")
    s5 = domain.submit_leave_request("emp-alice", p5.preview_id)
    domain.reject_leave_request("emp-mgr-a", s5.request_id, "Year-end freeze")

    # 6. Pending document SICK leave (held until decided/cancelled)
    p6 = domain.preview_leave_request("emp-alice", "SICK", "2026-10-05", "2026-10-06")
    s6 = domain.submit_leave_request("emp-alice", p6.preview_id)

    # Independent HR audit directly from Postgres rows
    reqs = admin_conn.execute(
        """
        SELECT id, leave_type, start_date, end_date, half_day, working_days, status
        FROM leave_requests
        WHERE employee_id = 'emp-alice'
        """
    ).fetchall()
    assert len(reqs) == 6

    expected_used: dict[str, Decimal] = {"ANNUAL": Decimal("0.0"), "SICK": Decimal("0.0")}
    expected_held: dict[str, Decimal] = {"ANNUAL": Decimal("0.0"), "SICK": Decimal("0.0")}

    for r in reqs:
        recomputed = _independent_working_days(
            r["start_date"], r["end_date"], holidays, half_day=r["half_day"]
        )
        assert r["working_days"] == recomputed, f"Working-day mismatch on {r['id']}"
        if r["status"] == "APPROVED":
            expected_used[r["leave_type"]] += recomputed
        elif r["status"] in ("PENDING_APPROVAL", "PENDING_DOCUMENT"):
            expected_held[r["leave_type"]] += recomputed

    # Verify stored balances match independent recomputation with ZERO discrepancies
    balances = {
        b.leave_type_code: b
        for b in domain.get_leave_balance("emp-alice", 2026).balances
    }

    assert balances["ANNUAL"].used_days == expected_used["ANNUAL"] == Decimal("3.5")
    assert balances["ANNUAL"].held_days == expected_held["ANNUAL"] == Decimal("2.0")
    assert balances["ANNUAL"].remaining_days == Decimal("18.0") - Decimal("3.5") - Decimal("2.0")

    assert balances["SICK"].used_days == expected_used["SICK"] == Decimal("0.0")
    assert balances["SICK"].held_days == expected_held["SICK"] == Decimal("2.0")
    assert balances["SICK"].remaining_days == Decimal("14.0") - Decimal("2.0")


def test_overlapping_own_leave_blocked_until_cancelled_or_rejected(
    domain: LeaveDomainService,
) -> None:
    p1 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-08", "2026-06-10")
    s1 = domain.submit_leave_request("emp-alice", p1.preview_id)

    # Overlapping own pending leave is blocked at preview
    with pytest.raises(ValidationError, match="overlap"):
        domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-10", "2026-06-12")

    # After cancelling s1, the same dates are available again
    domain.cancel_leave_request("emp-alice", s1.request_id)
    p2 = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-10", "2026-06-12")
    assert p2.working_days == Decimal("3.0")


def test_cancel_pending_document_releases_held_days(
    domain: LeaveDomainService,
) -> None:
    p = domain.preview_leave_request("emp-alice", "SICK", "2026-07-20", "2026-07-21")
    s = domain.submit_leave_request("emp-alice", p.preview_id)
    assert s.status == "PENDING_DOCUMENT"

    c = domain.cancel_leave_request("emp-alice", s.request_id)
    assert c.status == "CANCELLED"
    assert c.released_days == Decimal("2.0")

    sick_bal = next(
        b
        for b in domain.get_leave_balance("emp-alice", 2026).balances
        if b.leave_type_code == "SICK"
    )
    assert sick_bal.held_days == Decimal("0.0")
    assert sick_bal.remaining_days == Decimal("14.0")


def test_a_date_with_a_trailing_newline_is_not_a_strict_iso_date() -> None:
    with pytest.raises(ValidationError, match="strict ISO date"):
        parse_iso_date("2026-07-06\n", "start_date")


def test_a_failed_document_upload_leaves_no_file_behind(
    domain: LeaveDomainService,
    storage: LocalPrivateStorage,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    p = domain.preview_leave_request("emp-alice", "SICK", "2026-07-06", "2026-07-07")
    s = domain.submit_leave_request("emp-alice", p.preview_id, reason="Flu and fever")
    key = f"leave-documents/emp-alice/{s.request_id}.pdf"
    real_insert_audit = domain._insert_audit

    def insert_audit(conn, **fields):
        if fields.get("outcome") == "OK":
            raise RuntimeError("audit insert failed")
        return real_insert_audit(conn, **fields)

    monkeypatch.setattr(domain, "_insert_audit", insert_audit)
    with pytest.raises(RuntimeError):
        domain.upload_leave_document(
            "emp-alice", s.request_id, data=build_synthetic_pdf("MC")
        )
    assert not storage.exists(key)

    monkeypatch.undo()
    item = domain.upload_leave_document(
        "emp-alice", s.request_id, data=build_synthetic_pdf("MC")
    )
    assert item.status == "PENDING_APPROVAL"
    assert storage.exists(key)
