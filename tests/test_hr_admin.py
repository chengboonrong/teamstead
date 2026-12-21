"""Tests for HR Admin UI (/admin): is_hr_admin gate, CRUD, approved-leave corrections,
atomic opening-balance CSV import, and atomic bulk payslip zip upload.
"""
from __future__ import annotations

import io
import secrets
import zipfile
from decimal import Decimal
from typing import Any

import httpx
import psycopg
import pytest

from hr_leave_mcp.admin_domain import _parse_half_day_decimal
from hr_leave_mcp.admin_routes import _admin_csrf_token
from hr_leave_mcp.auth import issue_access_token
from hr_leave_mcp.config import Settings
from hr_leave_mcp.domain import LeaveDomainService, ValidationError
from hr_leave_mcp.storage import LocalPrivateStorage, build_synthetic_pdf
from tests.conftest import FakeGoogleOIDCClient


async def _login_browser(
    client: httpx.AsyncClient, fake_google_oidc: FakeGoogleOIDCClient, email: str
) -> str:
    r = await client.get("/login", follow_redirects=False)
    assert r.status_code == 302
    assert fake_google_oidc.last_state is not None
    gcode = f"gcode_{secrets.token_urlsafe(10)}"
    fake_google_oidc.code_to_email[gcode] = email
    cb = await client.get(
        "/oauth/google/callback",
        params={"state": fake_google_oidc.last_state, "code": gcode},
        follow_redirects=False,
    )
    assert cb.status_code == 302
    cookie = client.cookies.get("hr_session")
    assert cookie
    return cookie


def _make_zip(files: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for name, data in files.items():
            zf.writestr(name, data)
    return buf.getvalue()


@pytest.mark.asyncio
async def test_admin_routes_require_active_hr_admin_and_csrf(
    mcp_app: Any,
    fake_google_oidc: FakeGoogleOIDCClient,
    test_settings: Settings,
    admin_conn: psycopg.Connection,
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        # 1. Non-HR active employee & manager are blocked on every /admin route with 403
        for email in ("alice@acme.test", "mgr.a@acme.test"):
            async with httpx.AsyncClient(
                transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
            ) as client:
                await _login_browser(client, fake_google_oidc, email)
                assert (await client.get("/admin")).status_code == 403
                assert (await client.get("/admin/employees")).status_code == 403
                assert (await client.get("/admin/leave-requests")).status_code == 403
                assert (await client.post("/admin/holidays")).status_code == 403

        # 2. Active HR admin can access /admin HTML and JSON with Cache-Control: no-store
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as hr_client:
            hr_cookie = await _login_browser(
                hr_client, fake_google_oidc, "hr.admin@acme.test"
            )
            r_html = await hr_client.get("/admin", headers={"Accept": "text/html"})
            assert r_html.status_code == 200
            assert r_html.headers["cache-control"] == "no-store"
            assert "HR Admin Dashboard" in r_html.text

            r_json = await hr_client.get("/admin", headers={"Accept": "application/json"})
            assert r_json.status_code == 200
            csrf = r_json.json()["csrf_token"]
            assert csrf == _admin_csrf_token(test_settings.token_secret, hr_cookie)

            # POST without valid CSRF -> 403
            r_no_csrf = await hr_client.post(
                "/admin/holidays",
                headers={"Accept": "application/json"},
                json={"date": "2026-10-19", "name": "Test Holiday"},
            )
            assert r_no_csrf.status_code == 403

            # Revoking is_hr_admin takes effect immediately on next request (live lookup)
            admin_conn.execute(
                "UPDATE employees SET is_hr_admin = false WHERE id = 'emp-hr'"
            )
            assert (await hr_client.get("/admin/employees")).status_code == 403


@pytest.mark.asyncio
async def test_admin_crud_employees_leave_types_holidays_balances_and_immediate_termination(
    mcp_app: Any,
    fake_google_oidc: FakeGoogleOIDCClient,
    test_settings: Settings,
    admin_conn: psycopg.Connection,
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as hr_client:
            hr_cookie = await _login_browser(
                hr_client, fake_google_oidc, "hr.admin@acme.test"
            )
            csrf = _admin_csrf_token(test_settings.token_secret, hr_cookie)
            headers = {"Accept": "application/json", "X-CSRF-Token": csrf}

            # 1. Create a new employee
            r_emp = await hr_client.post(
                "/admin/employees",
                headers=headers,
                json={
                    "employee_id": "emp-dave",
                    "work_email": "dave@acme.test",
                    "full_name": "Dave Tan",
                    "department": "Engineering",
                    "status": "ACTIVE",
                    "reporting_manager_id": "emp-mgr-a",
                    "is_hr_admin": False,
                },
            )
            assert r_emp.status_code == 200, r_emp.text
            assert r_emp.json()["id"] == "emp-dave"

            # 2. Upsert leave type
            r_lt = await hr_client.post(
                "/admin/leave-types",
                headers=headers,
                json={
                    "code": "PARENTAL",
                    "display_name": "Parental Leave",
                    "chat_label": "Leave",
                    "requires_document": True,
                },
            )
            assert r_lt.status_code == 200
            assert r_lt.json()["code"] == "PARENTAL"

            # 3. Upsert and delete holiday
            r_hol = await hr_client.post(
                "/admin/holidays",
                headers=headers,
                json={"date": "2026-10-19", "name": "Company Day"},
            )
            assert r_hol.status_code == 200
            r_del = await hr_client.post(
                "/admin/holidays/2026-10-19/delete",
                headers=headers,
                json={},
            )
            assert r_del.status_code == 200

            # 4. Set balance for new employee
            r_bal = await hr_client.post(
                "/admin/balances",
                headers=headers,
                json={
                    "employee_id": "emp-dave",
                    "leave_type": "PARENTAL",
                    "year": 2026,
                    "entitled_days": "10.0",
                },
            )
            assert r_bal.status_code == 200

            # 5. Terminate emp-dave via HR admin UI -> immediately blocks MCP token
            dave_token = issue_access_token("emp-dave", test_settings)
            r_mcp_ok = await hr_client.post(
                "/mcp/employee",
                headers={
                    "Authorization": f"Bearer {dave_token}",
                    "Accept": "application/json, text/event-stream",
                    "Content-Type": "application/json",
                },
                json={
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": "get_leave_balance", "arguments": {"year": 2026}},
                },
            )
            assert r_mcp_ok.status_code == 200

            r_term = await hr_client.post(
                "/admin/employees/emp-dave/status",
                headers=headers,
                json={"status": "TERMINATED"},
            )
            assert r_term.status_code == 200

            r_mcp_blocked = await hr_client.post(
                "/mcp/employee",
                headers={
                    "Authorization": f"Bearer {dave_token}",
                    "Accept": "application/json, text/event-stream",
                    "Content-Type": "application/json",
                },
                json={
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {"name": "get_leave_balance", "arguments": {"year": 2026}},
                },
            )
            assert r_mcp_blocked.status_code == 403

            # Audit log recorded every HR_ADMIN change
            audit_actions = {
                r["action_name"]
                for r in admin_conn.execute(
                    "SELECT action_name FROM audit_log WHERE source = 'HR_ADMIN' AND outcome = 'OK'"
                ).fetchall()
            }
            assert {
                "admin_upsert_employee",
                "admin_upsert_leave_type",
                "admin_upsert_holiday",
                "admin_delete_holiday",
                "admin_upsert_balance",
                "set_employee_status",
            }.issubset(audit_actions)


@pytest.mark.asyncio
async def test_admin_leave_requests_reason_visibility_no_manager_decide_and_approved_corrections(
    mcp_app: Any,
    domain: LeaveDomainService,
    fake_google_oidc: FakeGoogleOIDCClient,
    test_settings: Settings,
) -> None:
    # Alice submits SICK leave (PENDING_DOCUMENT) with private reason + approved ANNUAL leave
    p_sick = domain.preview_leave_request("emp-alice", "SICK", "2026-07-06", "2026-07-07")
    s_sick = domain.submit_leave_request("emp-alice", p_sick.preview_id, reason="Dental surgery")

    p_ann = domain.preview_leave_request("emp-alice", "ANNUAL", "2026-08-03", "2026-08-05")
    s_ann = domain.submit_leave_request("emp-alice", p_ann.preview_id, reason="Family holiday")
    domain.approve_leave_request("emp-mgr-a", s_ann.request_id)  # used_days = 3.0

    # CEO (no manager) submits ANNUAL leave
    p_ceo = domain.preview_leave_request("emp-ceo", "ANNUAL", "2026-08-10", "2026-08-11")
    s_ceo = domain.submit_leave_request("emp-ceo", p_ceo.preview_id, reason="Board break")

    # HR admin submits own approved leave (to verify self-correction block)
    p_hr = domain.preview_leave_request("emp-hr", "ANNUAL", "2026-08-17", "2026-08-18")
    s_hr = domain.submit_leave_request("emp-hr", p_hr.preview_id)
    domain.approve_leave_request("emp-ceo", s_hr.request_id)

    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as hr_client:
            hr_cookie = await _login_browser(
                hr_client, fake_google_oidc, "hr.admin@acme.test"
            )
            csrf = _admin_csrf_token(test_settings.token_secret, hr_cookie)
            headers = {"Accept": "application/json", "X-CSRF-Token": csrf}

            # 1. HR admin sees free-text reason in /admin/leave-requests
            r_list = await hr_client.get("/admin/leave-requests", headers=headers)
            assert r_list.status_code == 200
            by_id = {r["id"]: r for r in r_list.json()["leave_requests"]}
            assert by_id[str(s_sick.request_id)]["reason"] == "Dental surgery"

            # 2. HR admin marks document received on SICK request
            r_doc = await hr_client.post(
                f"/admin/leave-requests/{s_sick.request_id}/document-received",
                headers=headers,
                json={},
            )
            assert r_doc.status_code == 200
            assert r_doc.json()["status"] == "PENDING_APPROVAL"
            assert r_doc.json()["document_status"] == "RECEIVED"

            # 3. HR admin approves CEO's no-manager request
            r_ceo = await hr_client.post(
                f"/admin/leave-requests/{s_ceo.request_id}/decide",
                headers=headers,
                json={"decision": "APPROVED", "note": "Approved by HR"},
            )
            assert r_ceo.status_code == 200
            assert r_ceo.json()["status"] == "APPROVED"

            # 4. HR admin adjusts Alice's already-APPROVED leave from 3.0 -> 2.0 days
            r_adj = await hr_client.post(
                f"/admin/leave-requests/{s_ann.request_id}/adjust",
                headers=headers,
                json={"new_working_days": "2.0", "note": "Returned 1 day early"},
            )
            assert r_adj.status_code == 200
            alice_ann = next(
                b
                for b in domain.get_leave_balance("emp-alice", 2026).balances
                if b.leave_type_code == "ANNUAL"
            )
            assert alice_ann.used_days == Decimal("2.0")
            assert alice_ann.remaining_days == Decimal("16.0")

            # 5. HR admin cancels Alice's already-APPROVED leave -> restores 2.0 used_days
            r_cancel = await hr_client.post(
                f"/admin/leave-requests/{s_ann.request_id}/cancel",
                headers=headers,
                json={"note": "Trip cancelled"},
            )
            assert r_cancel.status_code == 200
            assert r_cancel.json()["status"] == "CANCELLED"
            assert r_cancel.json()["restored_days"] == "2.0"

            alice_ann_after = next(
                b
                for b in domain.get_leave_balance("emp-alice", 2026).balances
                if b.leave_type_code == "ANNUAL"
            )
            assert alice_ann_after.used_days == Decimal("0.0")
            assert alice_ann_after.remaining_days == Decimal("18.0")

            # 6. HR admin CANNOT adjust or cancel their OWN approved leave (403)
            assert (
                await hr_client.post(
                    f"/admin/leave-requests/{s_hr.request_id}/adjust",
                    headers=headers,
                    json={"new_working_days": "1.0"},
                )
            ).status_code == 403
            assert (
                await hr_client.post(
                    f"/admin/leave-requests/{s_hr.request_id}/cancel",
                    headers=headers,
                    json={},
                )
            ).status_code == 403


@pytest.mark.asyncio
async def test_admin_opening_balances_csv_import_is_atomic(
    mcp_app: Any,
    domain: LeaveDomainService,
    fake_google_oidc: FakeGoogleOIDCClient,
    test_settings: Settings,
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as hr_client:
            hr_cookie = await _login_browser(
                hr_client, fake_google_oidc, "hr.admin@acme.test"
            )
            csrf = _admin_csrf_token(test_settings.token_secret, hr_cookie)

            # Batch with ONE bad row (unknown employee) -> whole batch rejected, ZERO changes applied
            bad_csv = (
                "employee_id,leave_type,year,entitled_days,used_days\n"
                "emp-alice,ANNUAL,2027,20.0,0.0\n"
                "emp-nobody,ANNUAL,2027,18.0,0.0\n"
            )
            r_bad = await hr_client.post(
                "/admin/balances/import-csv",
                headers={"Accept": "application/json"},
                data={"csrf_token": csrf},
                files={"file": ("balances.csv", bad_csv.encode("utf-8"), "text/csv")},
            )
            assert r_bad.status_code == 400
            assert "emp-nobody" in r_bad.json()["detail"]
            assert domain.get_leave_balance("emp-alice", 2027).balances == []

            # Clean CSV -> imports all rows atomically
            good_csv = (
                "employee_id,leave_type,year,entitled_days,used_days\n"
                "emp-alice,ANNUAL,2027,20.5,1.5\n"
                "emp-bob,ANNUAL,2027,18.0,0.0\n"
            )
            r_ok = await hr_client.post(
                "/admin/balances/import-csv",
                headers={"Accept": "application/json"},
                data={"csrf_token": csrf},
                files={"file": ("balances.csv", good_csv.encode("utf-8"), "text/csv")},
            )
            assert r_ok.status_code == 200, r_ok.text
            assert r_ok.json() == {"imported_count": 2}

            alice_2027 = domain.get_leave_balance("emp-alice", 2027).balances[0]
            assert alice_2027.entitled_days == Decimal("20.5")
            assert alice_2027.used_days == Decimal("1.5")
            assert alice_2027.remaining_days == Decimal("19.0")


@pytest.mark.asyncio
async def test_admin_bulk_payslip_zip_upload_fails_whole_batch_on_any_unmatched_file(
    mcp_app: Any,
    storage: LocalPrivateStorage,
    fake_google_oidc: FakeGoogleOIDCClient,
    test_settings: Settings,
    admin_conn: psycopg.Connection,
) -> None:
    alice_pdf = build_synthetic_pdf("Payslip 2026-12 Alice (No Pay Figures)")
    bob_pdf = build_synthetic_pdf("Payslip 2026-12 Bob (No Pay Figures)")

    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as hr_client:
            hr_cookie = await _login_browser(
                hr_client, fake_google_oidc, "hr.admin@acme.test"
            )
            csrf = _admin_csrf_token(test_settings.token_secret, hr_cookie)

            # 1. Zip with unmatched employee + non-PDF -> whole batch fails, NOTHING stored
            bad_zip = _make_zip(
                {
                    "emp-alice.pdf": alice_pdf,
                    "emp-ghost.pdf": build_synthetic_pdf("Ghost"),
                    "readme.txt": b"ignore me?",
                }
            )
            r_bad = await hr_client.post(
                "/admin/payslips/bulk-upload",
                headers={"Accept": "application/json"},
                data={
                    "csrf_token": csrf,
                    "period_id": "2026-12",
                    "pay_date": "2026-12-28",
                },
                files={"file": ("2026-12.zip", bad_zip, "application/zip")},
            )
            assert r_bad.status_code == 400
            body = r_bad.json()
            assert body["unmatched_files"] == ["emp-ghost.pdf", "readme.txt"]
            assert not storage.exists("payslips/2026-12/emp-alice.pdf")
            count_2026_12 = admin_conn.execute(
                "SELECT COUNT(*) AS cnt FROM payslips WHERE period_id = '2026-12'"
            ).fetchone()["cnt"]
            assert count_2026_12 == 0

            # 2. Zip with non-PDF bytes masquerading as emp-alice.pdf -> whole batch fails
            fake_pdf_zip = _make_zip({"emp-alice.pdf": b"<html>not a pdf</html>"})
            r_fake = await hr_client.post(
                "/admin/payslips/bulk-upload",
                headers={"Accept": "application/json"},
                data={
                    "csrf_token": csrf,
                    "period_id": "2026-12",
                    "pay_date": "2026-12-28",
                },
                files={"file": ("2026-12.zip", fake_pdf_zip, "application/zip")},
            )
            assert r_fake.status_code == 400
            assert r_fake.json()["unmatched_files"] == ["emp-alice.pdf"]

            # 3. Clean zip (with macOS __MACOSX noise ignored) -> succeeds atomically
            good_zip = _make_zip(
                {
                    "emp-alice.pdf": alice_pdf,
                    "emp-bob.pdf": bob_pdf,
                    "__MACOSX/._emp-alice.pdf": b"appledouble",
                    ".DS_Store": b"finder",
                }
            )
            r_ok = await hr_client.post(
                "/admin/payslips/bulk-upload",
                headers={"Accept": "application/json"},
                data={
                    "csrf_token": csrf,
                    "period_id": "2026-12",
                    "pay_date": "2026-12-28",
                },
                files={"file": ("2026-12.zip", good_zip, "application/zip")},
            )
            assert r_ok.status_code == 200, r_ok.text
            assert r_ok.json() == {
                "period_id": "2026-12",
                "pay_date": "2026-12-28",
                "uploaded_count": 2,
                "employee_ids": ["emp-alice", "emp-bob"],
            }
            assert storage.exists("payslips/2026-12/emp-alice.pdf")
            assert storage.exists("payslips/2026-12/emp-bob.pdf")

        # 4. Alice can immediately download the newly uploaded 2026-12 payslip via SSO browser route!
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as alice_client:
            await _login_browser(alice_client, fake_google_oidc, "alice@acme.test")
            dl = await alice_client.get("/payslips/2026-12")
            assert dl.status_code == 200
            assert dl.headers["cache-control"] == "no-store"
            assert dl.content == alice_pdf


def test_admin_day_counts_reject_values_the_database_cannot_hold() -> None:
    # Before: NaN and Infinity raised decimal.InvalidOperation, and 10000 or more
    # overflowed NUMERIC(5,1) in Postgres. Both ended as a 500.
    for raw in ("NaN", "sNaN", "Infinity", "-Infinity"):
        with pytest.raises(ValidationError, match="must be a valid number"):
            _parse_half_day_decimal(raw, "entitled_days")
    for raw in ("10000", "1e30"):
        with pytest.raises(ValidationError, match="must be less than 10000"):
            _parse_half_day_decimal(raw, "entitled_days")
    assert _parse_half_day_decimal("9999.5", "entitled_days") == Decimal("9999.5")


@pytest.mark.asyncio
async def test_admin_number_queries_ignore_digits_that_int_refuses(
    mcp_app: Any, fake_google_oidc: FakeGoogleOIDCClient
) -> None:
    # str.isdigit() takes "²", which int() refuses, and int() reads at most 4300
    # digits: these answered 500.
    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as hr_client:
            await _login_browser(hr_client, fake_google_oidc, "hr.admin@acme.test")
            for path, name in (
                ("/admin/balances", "year"),
                ("/admin/leave-requests", "year"),
                ("/admin/audit", "limit"),
            ):
                for value in ("²", "1" * 4301):
                    answer = await hr_client.get(path, params={name: value})
                    assert answer.status_code == 200, (path, value[:3])
