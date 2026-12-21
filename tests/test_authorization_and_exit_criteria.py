"""Tests for Layer 2 live gate, Layer 3 checks, and Exit Criteria 1 & 2."""
from __future__ import annotations

from datetime import datetime, timedelta, timezone
from uuid import uuid4

import psycopg
import pytest

from hr_leave_mcp.auth import issue_access_token
from hr_leave_mcp.config import Settings
from hr_leave_mcp.domain import ForbiddenError, LeaveDomainService
from tests.conftest import MCPTestClient, SpyEmailNotifier


# ---------------------------------------------------------------------------
# Exit Criterion 1: No unauthorised access + uniform 403
# ---------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_exit_criterion_1_no_unauthorised_access_uniform_403(
    domain: LeaveDomainService, mcp_client: MCPTestClient
) -> None:
    # Alice submits a pending leave request
    p_alice = domain.preview_leave_request(
        "emp-alice", "ANNUAL", "2026-06-08", "2026-06-09"
    )
    s_alice = domain.submit_leave_request(
        "emp-alice", p_alice.preview_id, reason="Private medical appointment"
    )
    missing_uuid = str(uuid4())

    # 1. Another employee's period_id vs missing period_id -> IDENTICAL 403
    # (2026-10 exists ONLY for emp-alice; 2026-01 exists for nobody)
    with pytest.raises(ForbiddenError) as bob_other_period:
        domain.get_payslip_for_download("emp-bob", "2026-10")
    with pytest.raises(ForbiddenError) as bob_missing_period:
        domain.get_payslip_for_download("emp-bob", "2026-01")

    assert bob_other_period.value.status_code == 403
    assert bob_missing_period.value.status_code == 403
    assert bob_other_period.value.message == bob_missing_period.value.message

    # Alice CAN download her own period_id
    own_dl = domain.get_payslip_for_download("emp-alice", "2026-10")
    assert own_dl.file_key == "payslips/2026-10/emp-alice.pdf"

    # 2. Another employee's request_id in cancel_leave_request vs missing -> IDENTICAL 403 over MCP
    _, res_foreign_cancel, _ = await mcp_client.call_tool(
        "emp-bob", "cancel_leave_request", {"request_id": str(s_alice.request_id)}
    )
    _, res_missing_cancel, _ = await mcp_client.call_tool(
        "emp-bob", "cancel_leave_request", {"request_id": missing_uuid}
    )
    assert res_foreign_cancel["result"]["isError"] is True
    assert res_missing_cancel["result"]["isError"] is True
    assert (
        res_foreign_cancel["result"]["content"][0]["text"]
        == res_missing_cancel["result"]["content"][0]["text"]
        == "403: Access denied."
    )

    # 3. Self-approval attempt via MCP vs missing -> IDENTICAL 403
    _, res_self_approve, _ = await mcp_client.call_tool(
        "emp-alice", "approve_leave_request", {"request_id": str(s_alice.request_id)}
    )
    _, res_missing_approve, _ = await mcp_client.call_tool(
        "emp-alice", "approve_leave_request", {"request_id": missing_uuid}
    )
    assert res_self_approve["result"]["isError"] is True
    assert (
        res_self_approve["result"]["content"][0]["text"]
        == res_missing_approve["result"]["content"][0]["text"]
        == "403: Access denied."
    )

    # Even a manager cannot self-approve their own request
    p_mgr = domain.preview_leave_request(
        "emp-mgr-a", "ANNUAL", "2026-06-15", "2026-06-16"
    )
    s_mgr = domain.submit_leave_request("emp-mgr-a", p_mgr.preview_id)
    _, res_mgr_self, _ = await mcp_client.call_tool(
        "emp-mgr-a", "approve_leave_request", {"request_id": str(s_mgr.request_id)}
    )
    assert res_mgr_self["result"]["isError"] is True
    assert res_mgr_self["result"]["content"][0]["text"] == "403: Access denied."

    # 4. Approving or rejecting a non-direct report (emp-mgr-b on Alice) vs missing -> IDENTICAL 403
    _, res_wrong_mgr_approve, _ = await mcp_client.call_tool(
        "emp-mgr-b", "approve_leave_request", {"request_id": str(s_alice.request_id)}
    )
    _, res_wrong_mgr_reject, _ = await mcp_client.call_tool(
        "emp-mgr-b",
        "reject_leave_request",
        {"request_id": str(s_alice.request_id), "rejection_reason": "Not my report"},
    )
    _, res_wrong_mgr_missing, _ = await mcp_client.call_tool(
        "emp-mgr-b", "approve_leave_request", {"request_id": missing_uuid}
    )
    assert (
        res_wrong_mgr_approve["result"]["content"][0]["text"]
        == res_wrong_mgr_reject["result"]["content"][0]["text"]
        == res_wrong_mgr_missing["result"]["content"][0]["text"]
        == "403: Access denied."
    )


# ---------------------------------------------------------------------------
# No-manager route & self-approval block for HR admins
# ---------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_no_manager_request_routes_to_hr_admin_and_blocks_chat_and_self_approval(
    domain: LeaveDomainService,
    mcp_client: MCPTestClient,
    notifier: SpyEmailNotifier,
    admin_conn: psycopg.Connection,
) -> None:
    # emp-ceo has reporting_manager_id = NULL
    p_ceo = domain.preview_leave_request("emp-ceo", "ANNUAL", "2026-06-08", "2026-06-09")
    s_ceo = domain.submit_leave_request("emp-ceo", p_ceo.preview_id)

    # Submission routes email notification to HR admins (emp-hr)
    assert len(notifier.submissions) == 1
    assert notifier.submissions[0]["approver_emails"] == ["hr.admin@acme.test"]

    # HR admin CANNOT approve CEO's request via MCP chat tool (must use HR admin route)
    _, res_hr_chat, _ = await mcp_client.call_tool(
        "emp-hr", "approve_leave_request", {"request_id": str(s_ceo.request_id)}
    )
    assert res_hr_chat["result"]["isError"] is True
    assert res_hr_chat["result"]["content"][0]["text"] == "403: Access denied."

    # Non-HR admin cannot use decide_no_manager_request
    with pytest.raises(ForbiddenError):
        domain.decide_no_manager_request("emp-mgr-a", s_ceo.request_id, "APPROVED")

    # Even if CEO were also marked is_hr_admin = true, self-approval block STILL applies!
    admin_conn.execute("UPDATE employees SET is_hr_admin = true WHERE id = 'emp-ceo'")
    with pytest.raises(ForbiddenError):
        domain.decide_no_manager_request("emp-ceo", s_ceo.request_id, "APPROVED")

    # Another active HR admin (emp-hr) CAN approve the no-manager request
    dec = domain.decide_no_manager_request(
        "emp-hr", s_ceo.request_id, "APPROVED", note="Approved by People Ops"
    )
    assert dec.status == "APPROVED"


# ---------------------------------------------------------------------------
# Exit Criterion 2: Instant offboarding (TERMINATED / SUSPENDED) + live gate
# ---------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_exit_criterion_2_terminated_blocks_next_call_and_deletes_refresh_tokens(
    domain: LeaveDomainService,
    mcp_client: MCPTestClient,
    test_settings: Settings,
    admin_conn: psycopg.Connection,
) -> None:
    # Seed an OAuth client and active refresh token for emp-alice
    admin_conn.execute(
        """
        INSERT INTO oauth_clients (client_id, client_name, redirect_uris, registration_type)
        VALUES ('client-claude', 'Claude', ARRAY['https://claude.ai/callback'], 'DCR')
        """
    )
    admin_conn.execute(
        """
        INSERT INTO oauth_refresh_tokens (
          token_hash, family_id, employee_id, client_id, expires_at
        )
        VALUES ('hash-alice-1', %s, 'emp-alice', 'client-claude', now() + interval '7 days')
        """,
        (uuid4(),),
    )

    # Issue a valid 15-minute access token for Alice; verify MCP call succeeds while ACTIVE
    alice_token = issue_access_token("emp-alice", test_settings)
    status_ok, body_ok, _ = await mcp_client.call_tool(
        "emp-alice", "get_leave_balance", {"year": 2026}, bearer_token=alice_token
    )
    assert status_ok == 200
    assert body_ok["result"].get("isError") is not True

    # HR admin sets Alice to TERMINATED through the domain module (no Google revocation)
    domain.set_employee_status("emp-hr", "emp-alice", "TERMINATED", source="HR_ADMIN")

    # 1. All refresh tokens for Alice were immediately deleted
    remaining_tokens = admin_conn.execute(
        "SELECT COUNT(*) AS cnt FROM oauth_refresh_tokens WHERE employee_id = 'emp-alice'"
    ).fetchone()["cnt"]
    assert remaining_tokens == 0

    # 2. Alice's VERY NEXT MCP call with the same still-unexpired JWT is blocked with HTTP 403
    status_blocked, body_blocked, _ = await mcp_client.call_tool(
        "emp-alice", "get_leave_balance", {"year": 2026}, bearer_token=alice_token
    )
    assert status_blocked == 403
    assert body_blocked["detail"] == "Access denied."

    # 3. Payslip download route check is also immediately blocked with 403
    with pytest.raises(ForbiddenError):
        domain.get_payslip_for_download("emp-alice", "2026-11")


@pytest.mark.asyncio
async def test_suspended_by_system_reconcile_blocks_immediately_with_no_cache(
    domain: LeaveDomainService,
    mcp_client: MCPTestClient,
    test_settings: Settings,
) -> None:
    bob_token = issue_access_token("emp-bob", test_settings)

    # Succeeds while ACTIVE
    status_1, _, _ = await mcp_client.call_tool(
        "emp-bob", "get_leave_balance", {"year": 2026}, bearer_token=bob_token
    )
    assert status_1 == 200

    # Hourly Google Directory reconcile marks Bob SUSPENDED
    domain.set_employee_status(None, "emp-bob", "SUSPENDED", source="SYSTEM")

    # Immediately blocked on next request (zero cache)
    status_2, body_2, _ = await mcp_client.call_tool(
        "emp-bob", "get_leave_balance", {"year": 2026}, bearer_token=bob_token
    )
    assert status_2 == 403
    assert body_2["detail"] == "Access denied."

    # Payslip route also blocked
    with pytest.raises(ForbiddenError):
        domain.get_payslip_for_download("emp-bob", "2026-11")

    # Reactivating unblocks immediately on next request (proving live lookup, no cache)
    domain.set_employee_status("emp-hr", "emp-bob", "ACTIVE", source="HR_ADMIN")
    status_3, _, _ = await mcp_client.call_tool(
        "emp-bob", "get_leave_balance", {"year": 2026}, bearer_token=bob_token
    )
    assert status_3 == 200


@pytest.mark.asyncio
async def test_layer2_rejects_expired_and_invalid_tokens_with_401(
    mcp_client: MCPTestClient, test_settings: Settings
) -> None:
    expired_token = issue_access_token(
        "emp-alice",
        test_settings,
        now=datetime.now(timezone.utc) - timedelta(minutes=20),
        ttl_seconds=900,
    )
    status_exp, _, _ = await mcp_client.call_tool(
        "emp-alice", "get_leave_balance", {"year": 2026}, bearer_token=expired_token
    )
    assert status_exp == 401

    status_bad, _, _ = await mcp_client.call_tool(
        "emp-alice", "get_leave_balance", {"year": 2026}, bearer_token="not.a.jwt"
    )
    assert status_bad == 401
