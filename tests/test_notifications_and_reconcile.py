"""Tests for outbound leave emails (PRD Templates) and hourly Google Directory reconcile."""
from __future__ import annotations

import json
import ssl
from typing import Any

import httpx
import psycopg
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

from hr_leave_mcp.db import Database
from hr_leave_mcp.directory_reconcile import (
    DirectoryReconcileService,
    GoogleAdminSDKDirectoryClient,
    ReconcileSafetyError,
)
from hr_leave_mcp.domain import ForbiddenError, LeaveDomainService
from hr_leave_mcp import notifications
from hr_leave_mcp.notifications import (
    OutboundEmail,
    SMTPEmailTransport,
    TemplateEmailNotifier,
)
from tests.conftest import MCPTestClient, MutableClock


class CaptureTransport:
    def __init__(self) -> None:
        self.messages: list[OutboundEmail] = []

    def send(self, message: OutboundEmail) -> None:
        self.messages.append(message)


class FailingTransport:
    def send(self, message: OutboundEmail) -> None:
        raise RuntimeError("SMTP server unreachable")


class FakeDirectoryClient:
    def __init__(self, states: dict[str, bool]) -> None:
        self.states = states

    def fetch_user_states(self) -> dict[str, bool]:
        return dict(self.states)


# ---------------------------------------------------------------------------
# Outbound email tests (submission, decision, cancellation, failure resilience)
# ---------------------------------------------------------------------------


def test_submission_decision_and_cancellation_emails_match_prd_fields(
    db_pool: Database, clock: MutableClock
) -> None:
    transport = CaptureTransport()
    notifier = TemplateEmailNotifier(transport, admin_url="https://hr.acme.test")
    domain = LeaveDomainService(db_pool, clock=clock, notifier=notifier)

    # 1. Submission email to manager (with document status, working days, dates, type — NO free-text reason)
    p1 = domain.preview_leave_request("emp-alice", "SICK", "2026-07-06", "2026-07-07")
    s1 = domain.submit_leave_request(
        "emp-alice", p1.preview_id, reason="Sensitive private clinic details"
    )
    assert len(transport.messages) == 1
    sub_msg = transport.messages[0]
    assert sub_msg.to == ["mgr.a@acme.test"]
    assert "Alice Chong" in sub_msg.body_text
    assert "Sick Leave" in sub_msg.body_text
    assert "2026-07-06 to 2026-07-07" in sub_msg.body_text
    assert "2.0" in sub_msg.body_text
    assert "MISSING" in sub_msg.body_text
    assert "Sensitive private clinic details" not in sub_msg.body_text
    assert "Review my team's pending leave" in sub_msg.body_text
    assert str(s1.request_id) not in sub_msg.body_text

    # 2. Mark MC received and approve -> decision email to employee with status, remaining balance, approver, note
    domain.mark_document_received("emp-alice", s1.request_id, source="WEB_ROUTE")
    domain.approve_leave_request("emp-mgr-a", s1.request_id, comment="Get well soon")
    assert len(transport.messages) == 2
    dec_msg = transport.messages[1]
    assert dec_msg.to == ["alice@acme.test"]
    assert "APPROVED" in dec_msg.body_text
    assert "12.0" in dec_msg.body_text
    assert "Priya Nair" in dec_msg.body_text
    assert "Get well soon" in dec_msg.body_text

    # 3. No-manager submission routes email to HR admins
    p_ceo = domain.preview_leave_request("emp-ceo", "ANNUAL", "2026-08-03", "2026-08-04")
    s_ceo = domain.submit_leave_request("emp-ceo", p_ceo.preview_id)
    assert len(transport.messages) == 3
    hr_msg = transport.messages[2]
    assert hr_msg.to == ["hr.admin@acme.test"]
    assert "https://hr.acme.test/admin/leave-requests" in hr_msg.body_text

    # 4. Cancellation email to manager/HR confirming withdrawal
    domain.cancel_leave_request("emp-ceo", s_ceo.request_id, reason="Moved to next week")
    assert len(transport.messages) == 4
    cancel_msg = transport.messages[3]
    assert cancel_msg.to == ["hr.admin@acme.test"]
    assert "Amina Rahman" in cancel_msg.body_text
    assert "Moved to next week" in cancel_msg.body_text


def test_smtp_outage_does_not_roll_back_leave_submission(
    db_pool: Database, clock: MutableClock
) -> None:
    notifier = TemplateEmailNotifier(FailingTransport())
    domain = LeaveDomainService(db_pool, clock=clock, notifier=notifier)

    p = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-06-08", "2026-06-09")
    s = domain.submit_leave_request("emp-alice", p.preview_id)
    assert s.status == "PENDING_APPROVAL"
    reqs = domain.list_my_leave_requests("emp-alice", 2026).requests
    assert len(reqs) == 1


class CommittedStatusNotifier:
    """Records each request's status as a second connection sees it when an email fires."""

    def __init__(self, db: Database) -> None:
        self._db = db
        self.seen: list[str | None] = []

    def _record(self, *, request_id: Any, **_: Any) -> None:
        with self._db.connection() as conn:
            row = conn.execute(
                "SELECT status FROM leave_requests WHERE id = %s", (request_id,)
            ).fetchone()
        self.seen.append(row["status"] if row else None)

    on_submission = on_decision = on_cancellation = _record


def test_emails_are_sent_only_after_the_change_commits(
    db_pool: Database, clock: MutableClock
) -> None:
    notifier = CommittedStatusNotifier(db_pool)
    domain = LeaveDomainService(db_pool, clock=clock, notifier=notifier)

    def submit(actor: str, start: str, end: str) -> Any:
        p = domain.preview_leave_request(actor, "ANNUAL", start, end)
        return domain.submit_leave_request(actor, p.preview_id).request_id

    domain.approve_leave_request("emp-mgr-a", submit("emp-alice", "2026-06-08", "2026-06-09"))
    domain.reject_leave_request(
        "emp-mgr-a", submit("emp-alice", "2026-06-15", "2026-06-16"), "Release week"
    )
    domain.cancel_leave_request("emp-alice", submit("emp-alice", "2026-06-22", "2026-06-23"))
    domain.decide_no_manager_request("emp-hr", submit("emp-ceo", "2026-08-03", "2026-08-04"), "APPROVED")

    # Seeing the old state here means the email went out before the commit.
    assert notifier.seen == [
        "PENDING_APPROVAL", "APPROVED",
        "PENDING_APPROVAL", "REJECTED",
        "PENDING_APPROVAL", "CANCELLED",
        "PENDING_APPROVAL", "APPROVED",
    ]


# ---------------------------------------------------------------------------
# Hourly Google Workspace Directory reconcile tests (Exit Criterion 2)
# ---------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_directory_reconcile_suspends_google_suspended_and_deleted_users_and_blocks_immediately(
    db_pool: Database,
    domain: LeaveDomainService,
    mcp_client: MCPTestClient,
    admin_conn: psycopg.Connection,
) -> None:
    """Exit Criterion 2 (Google Directory half): suspending or deleting a user in Google
    sets status=SUSPENDED within one reconcile cycle and immediately blocks MCP & payslip access.
    """
    # Carol is already TERMINATED by HR -> reconcile must NOT downgrade TERMINATED to SUSPENDED
    domain.set_employee_status("emp-hr", "emp-carol", "TERMINATED", source="HR_ADMIN")

    # Google Directory state:
    # - alice@acme.test: suspended in Google (False)
    # - bob@acme.test: deleted in Google (absent from dict)
    # - all other active employees: active in Google (True)
    directory = FakeDirectoryClient(
        {
            "ceo@acme.test": True,
            "hr.admin@acme.test": True,
            "mgr.a@acme.test": True,
            "mgr.b@acme.test": True,
            "alice@acme.test": False,  # Suspended in Google
            # bob@acme.test omitted -> Deleted in Google
        }
    )
    reconciler = DirectoryReconcileService(db_pool, domain, directory)
    result = reconciler.run_once()

    assert result.checked_active_count == 6
    assert set(result.suspended_employee_ids) == {"emp-alice", "emp-bob"}
    assert result.unchanged_count == 4

    # Verify DB statuses: Alice & Bob -> SUSPENDED; Carol stays TERMINATED; Manager stays ACTIVE
    statuses = {
        r["id"]: r["status"]
        for r in admin_conn.execute("SELECT id, status FROM employees").fetchall()
    }
    assert statuses["emp-alice"] == "SUSPENDED"
    assert statuses["emp-bob"] == "SUSPENDED"
    assert statuses["emp-carol"] == "TERMINATED"
    assert statuses["emp-mgr-a"] == "ACTIVE"

    # Both Alice & Bob are immediately blocked on /mcp/employee (HTTP 403) and payslip route
    status_alice, _, _ = await mcp_client.call_tool(
        "emp-alice", "get_leave_balance", {"year": 2026}
    )
    status_bob, _, _ = await mcp_client.call_tool(
        "emp-bob", "get_leave_balance", {"year": 2026}
    )
    assert status_alice == 403
    assert status_bob == 403
    with pytest.raises(ForbiddenError):
        domain.get_payslip_for_download("emp-alice", "2026-11")

    # Running a second cycle is idempotent (no redundant status changes)
    result2 = reconciler.run_once()
    assert result2.checked_active_count == 4
    assert result2.suspended_employee_ids == []

    # Verify SYSTEM audit entries were recorded
    audit = admin_conn.execute(
        """
        SELECT action_name, target_record_id, outcome
        FROM audit_log
        WHERE source = 'SYSTEM' AND action_name IN ('set_employee_status', 'google_directory_reconcile')
        """
    ).fetchall()
    targets = {r["target_record_id"] for r in audit}
    assert "emp-alice:SUSPENDED" in targets
    assert "emp-bob:SUSPENDED" in targets
    assert "checked=6:suspended=2" in targets


def test_directory_reconcile_aborts_on_empty_directory_without_mass_suspension(
    db_pool: Database,
    domain: LeaveDomainService,
    admin_conn: psycopg.Connection,
) -> None:
    reconciler = DirectoryReconcileService(db_pool, domain, FakeDirectoryClient({}))
    with pytest.raises(ReconcileSafetyError, match="zero users"):
        reconciler.run_once()

    # Every employee remains ACTIVE
    suspended_cnt = admin_conn.execute(
        "SELECT COUNT(*) AS cnt FROM employees WHERE status = 'SUSPENDED'"
    ).fetchone()["cnt"]
    assert suspended_cnt == 0


def test_google_admin_sdk_directory_client_signs_rs256_jwt_and_paginates(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    private_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    pem = private_key.private_bytes(
        encoding=serialization.Encoding.PEM,
        format=serialization.PrivateFormat.PKCS8,
        encryption_algorithm=serialization.NoEncryption(),
    ).decode("utf-8")
    sa_json = json.dumps(
        {"client_email": "reconcile@acme.iam.gserviceaccount.com", "private_key": pem}
    )

    calls: list[tuple[str, Any]] = []

    class _DummyResp:
        def __init__(self, payload: dict[str, Any]) -> None:
            self.status_code = 200
            self._payload = payload

        def json(self) -> dict[str, Any]:
            return self._payload

    class _DummyClient:
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            pass

        def __enter__(self) -> "_DummyClient":
            return self

        def __exit__(self, *args: Any) -> None:
            return None

        def post(self, url: str, data: dict[str, str]) -> _DummyResp:
            calls.append(("POST", data["grant_type"]))
            return _DummyResp({"access_token": "ephemeral-google-token"})

        def get(self, url: str, headers: dict[str, str], params: dict[str, Any]) -> _DummyResp:
            assert headers["Authorization"] == "Bearer ephemeral-google-token"
            page = params.get("pageToken")
            calls.append(("GET", page))
            if page is None:
                return _DummyResp(
                    {
                        "users": [
                            {
                                "primaryEmail": "Alice@Acme.Test",
                                "suspended": False,
                                "archived": False,
                                "aliases": ["a.chong@acme.test"],
                            }
                        ],
                        "nextPageToken": "page-2",
                    }
                )
            return _DummyResp(
                {
                    "users": [
                        {"primaryEmail": "bob@acme.test", "suspended": True, "archived": False},
                        {"primaryEmail": "carol@acme.test", "suspended": False, "archived": True},
                    ]
                }
            )

    monkeypatch.setattr(httpx, "Client", _DummyClient)

    client = GoogleAdminSDKDirectoryClient(
        service_account_json=sa_json,
        delegated_admin_email="it.admin@acme.test",
        domain="acme.test",
    )
    states = client.fetch_user_states()
    assert states == {
        "alice@acme.test": True,
        "a.chong@acme.test": True,
        "bob@acme.test": False,
        "carol@acme.test": False,
    }
    assert calls == [
        ("POST", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
        ("GET", None),
        ("GET", "page-2"),
    ]


def test_smtp_starttls_verifies_the_server_certificate(monkeypatch) -> None:
    contexts: list[ssl.SSLContext | None] = []

    class FakeSMTP:
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            pass

        def __enter__(self) -> FakeSMTP:
            return self

        def __exit__(self, *exc: Any) -> None:
            return None

        def ehlo(self) -> None:
            pass

        def starttls(self, context: ssl.SSLContext | None = None) -> None:
            contexts.append(context)

        def send_message(self, message: Any) -> None:
            pass

    monkeypatch.setattr(notifications.smtplib, "SMTP", FakeSMTP)
    SMTPEmailTransport(host="smtp.example.com", from_email="hr@example.com").send(
        OutboundEmail(to=["alice@example.com"], subject="Leave", body_text="Hi")
    )

    [context] = contexts
    assert context is not None
    assert context.verify_mode == ssl.CERT_REQUIRED
    assert context.check_hostname


def test_directory_users_url_is_a_setting(monkeypatch) -> None:
    from hr_leave_mcp.config import Settings
    from hr_leave_mcp.directory_reconcile import (
        GOOGLE_DIRECTORY_USERS_URL,
        build_directory_client_from_settings,
    )

    assert Settings().google_directory_users_url == GOOGLE_DIRECTORY_USERS_URL
    monkeypatch.setenv("GOOGLE_DIRECTORY_USERS_URL", "http://127.0.0.1:9/users")
    client = build_directory_client_from_settings(Settings())
    assert client._directory_url == "http://127.0.0.1:9/users"
