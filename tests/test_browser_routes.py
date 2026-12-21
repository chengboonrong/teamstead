"""Tests for SSO browser routes (/payslips/{period_id} and /leave/{request_id}/document),
private object storage containment, CSRF/file validation, and browser Exit Criteria 1 & 2.
"""
from __future__ import annotations

import re
import secrets
from typing import Any
from uuid import uuid4

import httpx
import psycopg
import pytest

from hr_leave_mcp.browser_routes import _csrf_token
from hr_leave_mcp.config import Settings
from hr_leave_mcp.domain import LeaveDomainService
from hr_leave_mcp.storage import (
    InvalidObjectKeyError,
    LocalPrivateStorage,
    build_synthetic_pdf,
)
from tests.conftest import FakeGoogleOIDCClient

CSRF_INPUT_RE = re.compile(r'name="csrf_token"\s+value="([^"]+)"')


async def _login_browser_user(
    client: httpx.AsyncClient,
    fake_google_oidc: FakeGoogleOIDCClient,
    email: str,
) -> str:
    """Complete Browser SSO login and return the active session cookie value."""
    r_login = await client.get("/login", follow_redirects=False)
    assert r_login.status_code == 302
    assert fake_google_oidc.last_state is not None
    gcode = f"gcode_{secrets.token_urlsafe(12)}"
    fake_google_oidc.code_to_email[gcode] = email
    r_cb = await client.get(
        "/oauth/google/callback",
        params={"state": fake_google_oidc.last_state, "code": gcode},
        follow_redirects=False,
    )
    assert r_cb.status_code == 302
    cookie = client.cookies.get("hr_session")
    assert cookie
    return cookie


@pytest.mark.asyncio
async def test_payslip_download_streams_pdf_with_no_store_and_audits(
    mcp_app: Any,
    fake_google_oidc: FakeGoogleOIDCClient,
    admin_conn: psycopg.Connection,
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as client:
            await _login_browser_user(client, fake_google_oidc, "alice@acme.test")

            resp = await client.get("/payslips/2026-11")
            assert resp.status_code == 200
            assert resp.headers["content-type"] == "application/pdf"
            assert resp.headers["cache-control"] == "no-store"
            assert resp.headers["x-content-type-options"] == "nosniff"
            assert 'filename="payslip-2026-11.pdf"' in resp.headers["content-disposition"]
            assert resp.content.startswith(b"%PDF-1.4")

    audit = admin_conn.execute(
        """
        SELECT source, action_name, actor_employee_id, target_record_id, outcome
        FROM audit_log
        WHERE action_name = 'download_payslip'
        """
    ).fetchall()
    assert len(audit) == 1
    assert audit[0]["source"] == "WEB_ROUTE"
    assert audit[0]["actor_employee_id"] == "emp-alice"
    assert audit[0]["target_record_id"] == "emp-alice:2026-11"
    assert audit[0]["outcome"] == "DOWNLOAD_COMPLETED"


@pytest.mark.asyncio
async def test_browser_routes_exit_criterion_1_uniform_403_for_foreign_and_missing_ids(
    mcp_app: Any,
    domain: LeaveDomainService,
    fake_google_oidc: FakeGoogleOIDCClient,
    test_settings: Settings,
) -> None:
    # Alice submits a SICK leave request awaiting document
    p_alice = domain.preview_leave_request("emp-alice", "SICK", "2026-07-06", "2026-07-07")
    s_alice = domain.submit_leave_request("emp-alice", p_alice.preview_id)
    missing_uuid = str(uuid4())

    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as client:
            bob_cookie = await _login_browser_user(
                client, fake_google_oidc, "bob@acme.test"
            )

            # 1. Another employee's period_id (2026-10 belongs ONLY to Alice) vs missing -> IDENTICAL 403
            r_other_ps = await client.get("/payslips/2026-10")
            r_missing_ps = await client.get("/payslips/2026-01")
            assert r_other_ps.status_code == 403
            assert r_missing_ps.status_code == 403
            assert r_other_ps.json() == r_missing_ps.json()
            assert r_other_ps.headers["cache-control"] == "no-store"

            # 2. Another employee's request_id vs missing vs invalid UUID on GET /leave/{id}/document -> IDENTICAL 403
            r_other_doc = await client.get(f"/leave/{s_alice.request_id}/document")
            r_missing_doc = await client.get(f"/leave/{missing_uuid}/document")
            r_bad_doc = await client.get("/leave/not-a-uuid/document")
            assert r_other_doc.status_code == 403
            assert r_missing_doc.status_code == 403
            assert r_bad_doc.status_code == 403
            assert r_other_doc.json() == r_missing_doc.json() == r_bad_doc.json()

            # 3. POST /leave/{alice_id}/document vs POST /leave/{missing_id}/document -> IDENTICAL 403
            csrf_other = _csrf_token(
                test_settings.token_secret, bob_cookie, str(s_alice.request_id)
            )
            csrf_missing = _csrf_token(
                test_settings.token_secret, bob_cookie, missing_uuid
            )
            pdf_bytes = build_synthetic_pdf("Fake MC")

            p_other = await client.post(
                f"/leave/{s_alice.request_id}/document",
                data={"csrf_token": csrf_other},
                files={"file": ("mc.pdf", pdf_bytes, "application/pdf")},
            )
            p_missing = await client.post(
                f"/leave/{missing_uuid}/document",
                data={"csrf_token": csrf_missing},
                files={"file": ("mc.pdf", pdf_bytes, "application/pdf")},
            )
            assert p_other.status_code == 403
            assert p_missing.status_code == 403
            assert p_other.json() == p_missing.json()


@pytest.mark.asyncio
async def test_browser_routes_exit_criterion_2_terminated_and_suspended_immediately_blocked(
    mcp_app: Any,
    domain: LeaveDomainService,
    fake_google_oidc: FakeGoogleOIDCClient,
) -> None:
    p_alice = domain.preview_leave_request("emp-alice", "SICK", "2026-07-06", "2026-07-07")
    s_alice = domain.submit_leave_request("emp-alice", p_alice.preview_id)

    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as client:
            await _login_browser_user(client, fake_google_oidc, "alice@acme.test")
            assert (await client.get("/payslips/2026-11")).status_code == 200
            assert (await client.get(f"/leave/{s_alice.request_id}/document")).status_code == 200

            # HR terminates Alice -> next browser route requests immediately blocked with 403
            domain.set_employee_status("emp-hr", "emp-alice", "TERMINATED", source="HR_ADMIN")
            r_ps = await client.get("/payslips/2026-11")
            r_doc = await client.get(f"/leave/{s_alice.request_id}/document")
            assert r_ps.status_code == 403
            assert r_ps.headers["cache-control"] == "no-store"
            assert r_doc.status_code == 403

        # Bob suspended by Google Directory reconcile -> immediately blocked on payslip route
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as bob_client:
            await _login_browser_user(bob_client, fake_google_oidc, "bob@acme.test")
            assert (await bob_client.get("/payslips/2026-11")).status_code == 200

            domain.set_employee_status(None, "emp-bob", "SUSPENDED", source="SYSTEM")
            assert (await bob_client.get("/payslips/2026-11")).status_code == 403


@pytest.mark.asyncio
async def test_unauthenticated_html_redirects_to_login_while_non_html_and_post_get_403(
    mcp_app: Any,
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as client:
            # Browser navigation without session redirects to /login?next=... without leaking existence
            r_html = await client.get(
                "/payslips/2026-11",
                headers={"Accept": "text/html"},
                follow_redirects=False,
            )
            assert r_html.status_code == 302
            assert r_html.headers["location"] == "/login?next=/payslips/2026-11"
            assert r_html.headers["cache-control"] == "no-store"

            # Non-HTML / link preview bot gets 403
            r_bot = await client.get(
                "/payslips/2026-11", headers={"Accept": "application/pdf"}
            )
            assert r_bot.status_code == 403

            # Unauthenticated POST always gets 403 (never redirects)
            r_post = await client.post(f"/leave/{uuid4()}/document")
            assert r_post.status_code == 403


@pytest.mark.asyncio
async def test_leave_document_upload_end_to_end_transitions_to_pending_approval(
    mcp_app: Any,
    domain: LeaveDomainService,
    storage: LocalPrivateStorage,
    fake_google_oidc: FakeGoogleOIDCClient,
    admin_conn: psycopg.Connection,
) -> None:
    p = domain.preview_leave_request("emp-alice", "SICK", "2026-07-06", "2026-07-07")
    s = domain.submit_leave_request("emp-alice", p.preview_id, reason="Clinic MC")
    assert s.status == "PENDING_DOCUMENT"
    assert s.upload_url == f"/leave/{s.request_id}/document"

    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as client:
            await _login_browser_user(client, fake_google_oidc, "alice@acme.test")

            # 1. GET upload form
            form_resp = await client.get(
                s.upload_url, headers={"Accept": "text/html"}
            )
            assert form_resp.status_code == 200
            assert form_resp.headers["cache-control"] == "no-store"
            assert "PENDING_DOCUMENT" in form_resp.text
            match = CSRF_INPUT_RE.search(form_resp.text)
            assert match is not None
            csrf_token = match.group(1)

            # 2. POST valid PDF medical certificate
            mc_bytes = build_synthetic_pdf("Synthetic Medical Certificate")
            upload_resp = await client.post(
                s.upload_url,
                headers={"Accept": "application/json"},
                data={"csrf_token": csrf_token},
                files={"file": ("clinic-mc.pdf", mc_bytes, "application/pdf")},
            )
            assert upload_resp.status_code == 200, upload_resp.text
            assert upload_resp.headers["cache-control"] == "no-store"
            body = upload_resp.json()
            assert body["status"] == "PENDING_APPROVAL"
            assert body["document_status"] == "RECEIVED"

            # 3. Verify stored privately in object storage and recorded in leave_documents
            expected_key = f"leave-documents/emp-alice/{s.request_id}.pdf"
            assert storage.exists(expected_key)
            assert storage.get_bytes(expected_key) == mc_bytes

            doc_row = admin_conn.execute(
                "SELECT file_key, content_type, size_bytes, uploaded_by FROM leave_documents WHERE request_id = %s",
                (s.request_id,),
            ).fetchone()
            assert doc_row is not None
            assert doc_row["file_key"] == expected_key
            assert doc_row["content_type"] == "application/pdf"
            assert doc_row["size_bytes"] == len(mc_bytes)
            assert doc_row["uploaded_by"] == "emp-alice"

            # 4. Re-uploading now fails with 400 (no longer PENDING_DOCUMENT)
            second_upload = await client.post(
                s.upload_url,
                data={"csrf_token": csrf_token},
                files={"file": ("mc2.pdf", mc_bytes, "application/pdf")},
            )
            assert second_upload.status_code == 400

    # 5. Manager can now approve the request!
    decision = domain.approve_leave_request("emp-mgr-a", s.request_id)
    assert decision.status == "APPROVED"


@pytest.mark.asyncio
async def test_leave_document_upload_rejects_bad_csrf_and_unsupported_files_and_accepts_png(
    mcp_app: Any,
    domain: LeaveDomainService,
    storage: LocalPrivateStorage,
    fake_google_oidc: FakeGoogleOIDCClient,
) -> None:
    p = domain.preview_leave_request("emp-alice", "SICK", "2026-07-13", "2026-07-13")
    s = domain.submit_leave_request("emp-alice", p.preview_id)

    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as client:
            await _login_browser_user(client, fake_google_oidc, "alice@acme.test")
            form_resp = await client.get(f"/leave/{s.request_id}/document")
            csrf_token = CSRF_INPUT_RE.search(form_resp.text).group(1)  # type: ignore[union-attr]

            # Missing / wrong CSRF -> 403
            r_no_csrf = await client.post(
                f"/leave/{s.request_id}/document",
                data={"csrf_token": "forged-token"},
                files={"file": ("mc.pdf", build_synthetic_pdf("x"), "application/pdf")},
            )
            assert r_no_csrf.status_code == 403

            # HTML/JS disguised as PDF -> 400 (magic-byte check blocks it)
            r_xss = await client.post(
                f"/leave/{s.request_id}/document",
                data={"csrf_token": csrf_token},
                files={"file": ("mc.pdf", b"<html><script>alert(1)</script></html>", "application/pdf")},
            )
            assert r_xss.status_code == 400

            # Empty file -> 400
            r_empty = await client.post(
                f"/leave/{s.request_id}/document",
                data={"csrf_token": csrf_token},
                files={"file": ("mc.pdf", b"", "application/pdf")},
            )
            assert r_empty.status_code == 400

            # Valid PNG photo of MC -> 200 OK
            png_bytes = b"\x89PNG\r\n\x1a\n" + b"\x00" * 32
            r_png = await client.post(
                f"/leave/{s.request_id}/document",
                headers={"Accept": "text/html"},
                data={"csrf_token": csrf_token},
                files={"file": ("mc-photo.png", png_bytes, "image/png")},
            )
            assert r_png.status_code == 200
            assert "PENDING_APPROVAL" in r_png.text
            assert storage.exists(f"leave-documents/emp-alice/{s.request_id}.png")


def test_local_private_storage_blocks_path_traversal(tmp_path) -> None:
    store = LocalPrivateStorage(tmp_path / "vault")
    for bad_key in ("../escape.pdf", "/etc/passwd", "a/../../outside.pdf", "bad\x00key.pdf", ""):
        with pytest.raises(InvalidObjectKeyError):
            store.put_bytes(bad_key, b"data", content_type="application/pdf")
        with pytest.raises(InvalidObjectKeyError):
            store.get_bytes(bad_key)
