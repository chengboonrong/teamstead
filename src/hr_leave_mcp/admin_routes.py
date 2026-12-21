"""HR Admin web UI and routes under /admin (gated by ACTIVE + is_hr_admin = true).

Every read and write delegates strictly to LeaveDomainService / HRAdminDomainService.
All responses set Cache-Control: no-store; all POST mutations require a stateless
session-bound HMAC CSRF token.
"""
from __future__ import annotations

import hashlib
import hmac
import html
from datetime import date, datetime
from decimal import Decimal
from typing import Any, TypeVar
from urllib.parse import quote
from uuid import UUID

from fastmcp import FastMCP
from starlette.datastructures import UploadFile
from starlette.requests import Request
from starlette.responses import HTMLResponse, JSONResponse, RedirectResponse, Response

from hr_leave_mcp.admin_domain import BulkUploadError, HRAdminDomainService
from hr_leave_mcp.browser_routes import BROWSER_SECURITY_HEADERS
from hr_leave_mcp.config import Settings
from hr_leave_mcp.domain import (
    DomainError,
    ForbiddenError,
    LeaveDomainService,
    ValidationError,
)
from hr_leave_mcp.models import Actor
from hr_leave_mcp.oauth import OAuthService


def _client_ip(request: Request) -> str | None:
    forwarded = request.headers.get("x-forwarded-for")
    if forwarded:
        first = forwarded.split(",")[0].strip()
        if first:
            return first
    if request.client and request.client.host:
        return request.client.host
    return None


_Default = TypeVar("_Default", int, None)


def _query_number(raw: str | None, default: _Default) -> int | _Default:
    """A query value of decimal digits as a number; any other value gives the default."""
    if raw and raw.isdecimal():
        try:
            return int(raw)
        except ValueError:  # more digits than int() reads (4300 by default)
            pass
    return default


def _wants_json(request: Request) -> bool:
    accept = request.headers.get("accept", "").lower()
    return "application/json" in accept and "text/html" not in accept


def _wants_html(request: Request) -> bool:
    return "text/html" in request.headers.get("accept", "").lower()


def _admin_csrf_token(secret: str, session_cookie: str) -> str:
    msg = f"hr-admin-csrf:{session_cookie}".encode("utf-8")
    return hmac.new(secret.encode("utf-8"), msg, hashlib.sha256).hexdigest()


def _json_safe(obj: Any) -> Any:
    if isinstance(obj, dict):
        return {k: _json_safe(v) for k, v in obj.items()}
    if isinstance(obj, list):
        return [_json_safe(v) for v in obj]
    if isinstance(obj, (UUID, Decimal, date, datetime)):
        return str(obj)
    return obj


def _forbidden() -> JSONResponse:
    return JSONResponse(
        {"error": "forbidden", "detail": "Access denied."},
        status_code=403,
        headers=BROWSER_SECURITY_HEADERS,
    )


def _error_response(exc: Exception) -> JSONResponse:
    if isinstance(exc, ForbiddenError):
        return _forbidden()
    if isinstance(exc, BulkUploadError):
        return JSONResponse(
            {
                "error": "validation_error",
                "detail": exc.message,
                "unmatched_files": exc.unmatched_files,
            },
            status_code=400,
            headers=BROWSER_SECURITY_HEADERS,
        )
    if isinstance(exc, ValidationError):
        return JSONResponse(
            {"error": "validation_error", "detail": exc.message},
            status_code=400,
            headers=BROWSER_SECURITY_HEADERS,
        )
    if isinstance(exc, DomainError):
        return JSONResponse(
            {"error": "error", "detail": exc.message},
            status_code=exc.status_code,
            headers=BROWSER_SECURITY_HEADERS,
        )
    raise exc


def _render_layout(title: str, actor: Actor, body_html: str) -> HTMLResponse:
    nav = (
        '<nav style="margin-bottom:16px">'
        '<a href="/admin">Dashboard</a> | '
        '<a href="/admin/employees">Employees</a> | '
        '<a href="/admin/leave-types">Leave Types</a> | '
        '<a href="/admin/balances">Balances &amp; CSV</a> | '
        '<a href="/admin/holidays">Holidays</a> | '
        '<a href="/admin/leave-requests">Leave Requests</a> | '
        '<a href="/admin/payslips">Payslips Zip</a> | '
        '<a href="/admin/audit">Audit Log</a>'
        "</nav>"
    )
    page = f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>{html.escape(title)} — HR Admin</title>
  <style>
    body {{ font-family: system-ui, sans-serif; max-width: 1100px; margin: 24px auto; padding: 0 16px; }}
    table {{ border-collapse: collapse; width: 100%; margin: 12px 0; }}
    th, td {{ border: 1px solid #ddd; padding: 6px 8px; text-align: left; font-size: 14px; }}
    th {{ background: #f5f5f5; }}
    form.inline {{ display: inline; }}
    .card {{ border: 1px solid #ddd; padding: 12px; margin: 12px 0; }}
  </style>
</head>
<body>
  <header>
    <h1>{html.escape(title)}</h1>
    <p>Signed in as {html.escape(actor.full_name)} ({html.escape(actor.work_email)})</p>
    {nav}
  </header>
  {body_html}
</body>
</html>"""
    return HTMLResponse(page, status_code=200, headers=BROWSER_SECURITY_HEADERS)


def _auth_admin_get(
    request: Request, oauth: OAuthService, settings: Settings
) -> tuple[Actor | None, str | None, Response | None]:
    cookie = request.cookies.get(settings.session_cookie_name)
    if not cookie and _wants_html(request):
        next_param = quote(request.url.path, safe="/")
        return (
            None,
            None,
            RedirectResponse(
                f"/login?next={next_param}",
                status_code=302,
                headers=BROWSER_SECURITY_HEADERS,
            ),
        )
    try:
        actor = oauth.authenticate_browser_session(
            cookie, require_hr_admin=True, client_ip=_client_ip(request)
        )
    except ForbiddenError:
        return None, None, _forbidden()
    return actor, cookie, None


async def _auth_admin_post(
    request: Request,
    oauth: OAuthService,
    domain: LeaveDomainService,
    settings: Settings,
) -> tuple[Actor | None, dict[str, Any] | None, Response | None]:
    cookie = request.cookies.get(settings.session_cookie_name)
    ip = _client_ip(request)
    try:
        actor = oauth.authenticate_browser_session(
            cookie, require_hr_admin=True, client_ip=ip
        )
    except ForbiddenError:
        return None, None, _forbidden()
    assert cookie is not None

    content_type = request.headers.get("content-type", "").lower()
    if "application/json" in content_type:
        try:
            body = await request.json()
        except Exception:
            return (
                None,
                None,
                JSONResponse(
                    {"error": "validation_error", "detail": "Malformed JSON body."},
                    status_code=400,
                    headers=BROWSER_SECURITY_HEADERS,
                ),
            )
        if not isinstance(body, dict):
            return (
                None,
                None,
                JSONResponse(
                    {"error": "validation_error", "detail": "JSON body must be an object."},
                    status_code=400,
                    headers=BROWSER_SECURITY_HEADERS,
                ),
            )
        data: dict[str, Any] = body
        submitted_csrf = str(
            request.headers.get("x-csrf-token") or data.get("csrf_token") or ""
        )
    else:
        form = await request.form()
        data = dict(form)
        submitted_csrf = str(data.get("csrf_token") or "")

    expected_csrf = _admin_csrf_token(settings.token_secret, cookie)
    if not submitted_csrf or not hmac.compare_digest(submitted_csrf, expected_csrf):
        domain.record_auth_failure(
            source="HR_ADMIN",
            action_name="admin_csrf_check",
            actor_employee_id=actor.id,
            client_ip=ip,
        )
        return None, None, _forbidden()

    return actor, data, None


def _to_bool(val: Any) -> bool:
    if isinstance(val, bool):
        return val
    return str(val).strip().lower() in ("true", "1", "yes", "on")


def register_admin_routes(
    mcp: FastMCP,
    domain: LeaveDomainService,
    admin_domain: HRAdminDomainService,
    oauth: OAuthService,
    settings: Settings,
) -> None:
    """Attach all /admin HR management routes."""

    @mcp.custom_route("/admin", methods=["GET"])
    async def admin_dashboard(request: Request) -> Response:
        actor, cookie, early = _auth_admin_get(request, oauth, settings)
        if early is not None:
            return early
        assert actor is not None and cookie is not None
        csrf = _admin_csrf_token(settings.token_secret, cookie)

        if _wants_json(request):
            return JSONResponse(
                {
                    "actor": actor.id,
                    "csrf_token": csrf,
                    "sections": [
                        "/admin/employees",
                        "/admin/leave-types",
                        "/admin/balances",
                        "/admin/holidays",
                        "/admin/leave-requests",
                        "/admin/payslips",
                        "/admin/audit",
                    ],
                },
                headers=BROWSER_SECURITY_HEADERS,
            )
        body = (
            "<p>Use the navigation bar to manage employees, leave types, opening balances, "
            "holidays, leave requests (including no-manager approvals and approved-leave corrections), "
            "bulk payslip PDFs, and the append-only audit log.</p>"
            f'<input type="hidden" name="csrf_token" value="{html.escape(csrf)}" />'
        )
        return _render_layout("HR Admin Dashboard", actor, body)

    # ------------------------------------------------------------------
    # Employees
    # ------------------------------------------------------------------

    @mcp.custom_route("/admin/employees", methods=["GET"])
    async def admin_employees_list(request: Request) -> Response:
        actor, cookie, early = _auth_admin_get(request, oauth, settings)
        if early is not None:
            return early
        assert actor is not None and cookie is not None
        rows = admin_domain.list_employees(actor.id, client_ip=_client_ip(request))
        if _wants_json(request):
            return JSONResponse(
                {"employees": _json_safe(rows)}, headers=BROWSER_SECURITY_HEADERS
            )

        csrf = html.escape(_admin_csrf_token(settings.token_secret, cookie))
        trs = "".join(
            f"<tr><td>{html.escape(r['id'])}</td>"
            f"<td>{html.escape(r['full_name'])}</td>"
            f"<td>{html.escape(r['work_email'])}</td>"
            f"<td>{html.escape(r['department'])}</td>"
            f"<td>{html.escape(r['status'])}</td>"
            f"<td>{html.escape(r['reporting_manager_id'] or '')}</td>"
            f"<td>{'Yes' if r['is_hr_admin'] else 'No'}</td></tr>"
            for r in rows
        )
        body = f"""
        <div class="card">
          <h2>Create or Update Employee</h2>
          <form method="post" action="/admin/employees">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input name="employee_id" placeholder="emp-id" required />
            <input name="work_email" placeholder="email@acme.test" required />
            <input name="full_name" placeholder="Full Name" required />
            <input name="department" placeholder="Department" required />
            <select name="status">
              <option value="ACTIVE">ACTIVE</option>
              <option value="SUSPENDED">SUSPENDED</option>
              <option value="TERMINATED">TERMINATED</option>
            </select>
            <input name="reporting_manager_id" placeholder="manager id (optional)" />
            <label><input type="checkbox" name="is_hr_admin" value="true" /> HR Admin</label>
            <button type="submit">Save</button>
          </form>
        </div>
        <table>
          <thead><tr><th>ID</th><th>Name</th><th>Email</th><th>Department</th><th>Status</th><th>Manager</th><th>HR Admin</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        """
        return _render_layout("Employees", actor, body)

    @mcp.custom_route("/admin/employees", methods=["POST"])
    async def admin_employees_upsert(request: Request) -> Response:
        actor, data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None and data is not None
        try:
            emp = admin_domain.upsert_employee(
                actor.id,
                employee_id=str(data.get("employee_id", "")),
                work_email=str(data.get("work_email", "")),
                full_name=str(data.get("full_name", "")),
                department=str(data.get("department", "")),
                status=str(data.get("status", "ACTIVE")).upper(),  # type: ignore[arg-type]
                reporting_manager_id=data.get("reporting_manager_id") or None,
                is_hr_admin=_to_bool(data.get("is_hr_admin", False)),
                client_ip=_client_ip(request),
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(_json_safe(emp), status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/employees", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    @mcp.custom_route("/admin/employees/{employee_id}/status", methods=["POST"])
    async def admin_employee_set_status(request: Request) -> Response:
        actor, data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None and data is not None
        target_id = request.path_params["employee_id"]
        new_status = str(data.get("status", "")).strip().upper()
        try:
            domain.set_employee_status(
                actor.id,
                target_id,
                new_status,  # type: ignore[arg-type]
                source="HR_ADMIN",
                client_ip=_client_ip(request),
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(
                {"employee_id": target_id, "status": new_status},
                status_code=200,
                headers=BROWSER_SECURITY_HEADERS,
            )
        return RedirectResponse("/admin/employees", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    # ------------------------------------------------------------------
    # Leave Types
    # ------------------------------------------------------------------

    @mcp.custom_route("/admin/leave-types", methods=["GET"])
    async def admin_leave_types_list(request: Request) -> Response:
        actor, cookie, early = _auth_admin_get(request, oauth, settings)
        if early is not None:
            return early
        assert actor is not None and cookie is not None
        rows = admin_domain.list_leave_types(actor.id, client_ip=_client_ip(request))
        if _wants_json(request):
            return JSONResponse(
                {"leave_types": _json_safe(rows)}, headers=BROWSER_SECURITY_HEADERS
            )
        csrf = html.escape(_admin_csrf_token(settings.token_secret, cookie))
        trs = "".join(
            f"<tr><td>{html.escape(r['code'])}</td>"
            f"<td>{html.escape(r['display_name'])}</td>"
            f"<td>{html.escape(r['chat_label'])}</td>"
            f"<td>{'Yes' if r['requires_document'] else 'No'}</td></tr>"
            for r in rows
        )
        body = f"""
        <div class="card">
          <h2>Create or Update Leave Type</h2>
          <form method="post" action="/admin/leave-types">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input name="code" placeholder="CODE" required />
            <input name="display_name" placeholder="Display Name" required />
            <input name="chat_label" placeholder="Chat Label (e.g. Leave)" required />
            <label><input type="checkbox" name="requires_document" value="true" /> Requires Document</label>
            <button type="submit">Save</button>
          </form>
        </div>
        <table>
          <thead><tr><th>Code</th><th>Display Name</th><th>Chat Label</th><th>Requires Doc</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        """
        return _render_layout("Leave Types", actor, body)

    @mcp.custom_route("/admin/leave-types", methods=["POST"])
    async def admin_leave_types_upsert(request: Request) -> Response:
        actor, data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None and data is not None
        try:
            lt = admin_domain.upsert_leave_type(
                actor.id,
                code=str(data.get("code", "")),
                display_name=str(data.get("display_name", "")),
                chat_label=str(data.get("chat_label", "")),
                requires_document=_to_bool(data.get("requires_document", False)),
                client_ip=_client_ip(request),
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(_json_safe(lt), status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/leave-types", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    # ------------------------------------------------------------------
    # Balances & Opening Balance CSV Import
    # ------------------------------------------------------------------

    @mcp.custom_route("/admin/balances", methods=["GET"])
    async def admin_balances_list(request: Request) -> Response:
        actor, cookie, early = _auth_admin_get(request, oauth, settings)
        if early is not None:
            return early
        assert actor is not None and cookie is not None
        year_val = _query_number(request.query_params.get("year"), None)
        rows = admin_domain.list_leave_balances(
            actor.id, year=year_val, client_ip=_client_ip(request)
        )
        if _wants_json(request):
            return JSONResponse(
                {"balances": _json_safe(rows)}, headers=BROWSER_SECURITY_HEADERS
            )
        csrf = html.escape(_admin_csrf_token(settings.token_secret, cookie))
        trs = "".join(
            f"<tr><td>{html.escape(r['employee_id'])}</td>"
            f"<td>{html.escape(r['full_name'])}</td>"
            f"<td>{html.escape(r['leave_type'])}</td>"
            f"<td>{r['year']}</td>"
            f"<td>{r['entitled_days']}</td>"
            f"<td>{r['used_days']}</td>"
            f"<td>{r['held_days']}</td>"
            f"<td>{r['remaining_days']}</td></tr>"
            for r in rows
        )
        body = f"""
        <div class="card">
          <h2>Import Opening Balances (CSV)</h2>
          <p>Columns: <code>employee_id,leave_type,year,entitled_days[,used_days]</code></p>
          <form method="post" action="/admin/balances/import-csv" enctype="multipart/form-data">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input type="file" name="file" accept=".csv,text/csv" required />
            <button type="submit">Import CSV</button>
          </form>
        </div>
        <div class="card">
          <h2>Set Single Balance</h2>
          <form method="post" action="/admin/balances">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input name="employee_id" placeholder="employee_id" required />
            <input name="leave_type" placeholder="ANNUAL" required />
            <input name="year" type="number" value="2026" required />
            <input name="entitled_days" placeholder="18.0" required />
            <input name="used_days" placeholder="used (optional)" />
            <button type="submit">Save</button>
          </form>
        </div>
        <table>
          <thead><tr><th>Employee ID</th><th>Name</th><th>Type</th><th>Year</th><th>Entitled</th><th>Used</th><th>Held</th><th>Remaining</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        """
        return _render_layout("Leave Balances", actor, body)

    @mcp.custom_route("/admin/balances", methods=["POST"])
    async def admin_balances_upsert(request: Request) -> Response:
        actor, data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None and data is not None
        try:
            year_int = int(str(data.get("year", "")).strip())
        except ValueError:
            return _error_response(ValidationError("year must be an integer."))
        try:
            bal = admin_domain.upsert_leave_balance(
                actor.id,
                employee_id=str(data.get("employee_id", "")),
                leave_type=str(data.get("leave_type", "")),
                year=year_int,
                entitled_days=data.get("entitled_days", ""),
                used_days=data.get("used_days"),
                client_ip=_client_ip(request),
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(_json_safe(bal), status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/balances", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    @mcp.custom_route("/admin/balances/import-csv", methods=["POST"])
    async def admin_balances_import_csv(request: Request) -> Response:
        actor, data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None and data is not None
        uploaded = data.get("file")
        if isinstance(uploaded, UploadFile):
            raw_bytes = await uploaded.read()
            csv_text = raw_bytes.decode("utf-8", errors="replace")
        else:
            csv_text = str(data.get("csv_text", ""))
        try:
            res = admin_domain.import_opening_balances_csv(
                actor.id, csv_text=csv_text, client_ip=_client_ip(request)
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(res, status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/balances", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    # ------------------------------------------------------------------
    # Holidays
    # ------------------------------------------------------------------

    @mcp.custom_route("/admin/holidays", methods=["GET"])
    async def admin_holidays_list(request: Request) -> Response:
        actor, cookie, early = _auth_admin_get(request, oauth, settings)
        if early is not None:
            return early
        assert actor is not None and cookie is not None
        rows = admin_domain.list_holidays(actor.id, client_ip=_client_ip(request))
        if _wants_json(request):
            return JSONResponse(
                {"holidays": _json_safe(rows)}, headers=BROWSER_SECURITY_HEADERS
            )
        csrf = html.escape(_admin_csrf_token(settings.token_secret, cookie))
        trs = "".join(
            f"<tr><td>{html.escape(str(r['date']))}</td><td>{html.escape(r['name'])}</td></tr>"
            for r in rows
        )
        body = f"""
        <div class="card">
          <h2>Add or Update Holiday</h2>
          <form method="post" action="/admin/holidays">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input name="date" placeholder="YYYY-MM-DD" required />
            <input name="name" placeholder="Holiday Name" required />
            <button type="submit">Save</button>
          </form>
        </div>
        <table>
          <thead><tr><th>Date</th><th>Name</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        """
        return _render_layout("Holidays", actor, body)

    @mcp.custom_route("/admin/holidays", methods=["POST"])
    async def admin_holidays_upsert(request: Request) -> Response:
        actor, data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None and data is not None
        try:
            hol = admin_domain.upsert_holiday(
                actor.id,
                holiday_date=str(data.get("date", "")),
                name=str(data.get("name", "")),
                client_ip=_client_ip(request),
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(_json_safe(hol), status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/holidays", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    @mcp.custom_route("/admin/holidays/{holiday_date}/delete", methods=["POST"])
    async def admin_holidays_delete(request: Request) -> Response:
        actor, _data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None
        hdate = request.path_params["holiday_date"]
        try:
            admin_domain.delete_holiday(
                actor.id, holiday_date=hdate, client_ip=_client_ip(request)
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse({"deleted": hdate}, status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/holidays", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    # ------------------------------------------------------------------
    # Leave Requests (HR view with reason, no-manager decide, doc received, cancel/correct)
    # ------------------------------------------------------------------

    @mcp.custom_route("/admin/leave-requests", methods=["GET"])
    async def admin_leave_requests_list(request: Request) -> Response:
        actor, cookie, early = _auth_admin_get(request, oauth, settings)
        if early is not None:
            return early
        assert actor is not None and cookie is not None
        status_q = request.query_params.get("status")
        year_val = _query_number(request.query_params.get("year"), None)
        try:
            rows = admin_domain.list_all_leave_requests(
                actor.id, status=status_q, year=year_val, client_ip=_client_ip(request)
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(
                {"leave_requests": _json_safe(rows)}, headers=BROWSER_SECURITY_HEADERS
            )
        trs = "".join(
            f"<tr><td>{html.escape(str(r['id']))}</td>"
            f"<td>{html.escape(r['full_name'])}</td>"
            f"<td>{html.escape(r['display_name'])}</td>"
            f"<td>{html.escape(str(r['start_date']))}..{html.escape(str(r['end_date']))}</td>"
            f"<td>{r['working_days']}</td>"
            f"<td>{html.escape(r['status'])}</td>"
            f"<td>{html.escape(r['document_status'] or '')}</td>"
            f"<td>{html.escape(r['reason'] or '')}</td></tr>"
            for r in rows
        )
        body = f"""
        <table>
          <thead><tr><th>ID</th><th>Employee</th><th>Type</th><th>Dates</th><th>Days</th><th>Status</th><th>Doc</th><th>Reason</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        """
        return _render_layout("Leave Requests", actor, body)

    @mcp.custom_route("/admin/leave-requests/{request_id}/decide", methods=["POST"])
    async def admin_decide_no_manager(request: Request) -> Response:
        actor, data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None and data is not None
        rid = request.path_params["request_id"]
        decision = str(data.get("decision", "")).strip().upper()
        note = data.get("note")
        try:
            res = domain.decide_no_manager_request(
                actor.id,
                rid,
                decision,  # type: ignore[arg-type]
                note=str(note) if note is not None else None,
                client_ip=_client_ip(request),
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(res.model_dump(mode="json"), status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/leave-requests", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    @mcp.custom_route(
        "/admin/leave-requests/{request_id}/document-received", methods=["POST"]
    )
    async def admin_mark_document_received(request: Request) -> Response:
        actor, _data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None
        rid = request.path_params["request_id"]
        try:
            res = domain.mark_document_received(
                actor.id, rid, source="HR_ADMIN", client_ip=_client_ip(request)
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(res.model_dump(mode="json"), status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/leave-requests", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    @mcp.custom_route("/admin/leave-requests/{request_id}/cancel", methods=["POST"])
    async def admin_cancel_leave(request: Request) -> Response:
        actor, data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None and data is not None
        rid = request.path_params["request_id"]
        note = data.get("note")
        try:
            res = admin_domain.cancel_leave_request_as_hr(
                actor.id,
                request_id=rid,
                note=str(note) if note is not None else None,
                client_ip=_client_ip(request),
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(_json_safe(res), status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/leave-requests", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    @mcp.custom_route("/admin/leave-requests/{request_id}/adjust", methods=["POST"])
    async def admin_adjust_approved_leave(request: Request) -> Response:
        actor, data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None and data is not None
        rid = request.path_params["request_id"]
        try:
            res = admin_domain.correct_approved_leave_days(
                actor.id,
                request_id=rid,
                new_working_days=data.get("new_working_days", ""),
                note=str(data["note"]) if data.get("note") is not None else None,
                client_ip=_client_ip(request),
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(_json_safe(res), status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/leave-requests", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    # ------------------------------------------------------------------
    # Payslips & Atomic Bulk Zip Upload
    # ------------------------------------------------------------------

    @mcp.custom_route("/admin/payslips", methods=["GET"])
    async def admin_payslips_list(request: Request) -> Response:
        actor, cookie, early = _auth_admin_get(request, oauth, settings)
        if early is not None:
            return early
        assert actor is not None and cookie is not None
        period_q = request.query_params.get("period_id")
        rows = admin_domain.list_all_payslips(
            actor.id, period_id=period_q, client_ip=_client_ip(request)
        )
        if _wants_json(request):
            return JSONResponse(
                {"payslips": _json_safe(rows)}, headers=BROWSER_SECURITY_HEADERS
            )
        csrf = html.escape(_admin_csrf_token(settings.token_secret, cookie))
        trs = "".join(
            f"<tr><td>{html.escape(r['period_id'])}</td>"
            f"<td>{html.escape(r['employee_id'])}</td>"
            f"<td>{html.escape(r['full_name'])}</td>"
            f"<td>{html.escape(str(r['pay_date']))}</td>"
            f"<td>{html.escape(r['uploaded_by'])}</td></tr>"
            for r in rows
        )
        body = f"""
        <div class="card">
          <h2>Bulk Upload Payslips (ZIP of &lt;employee_id&gt;.pdf)</h2>
          <form method="post" action="/admin/payslips/bulk-upload" enctype="multipart/form-data">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input name="period_id" placeholder="YYYY-MM (e.g. 2026-12)" required />
            <input name="pay_date" placeholder="YYYY-MM-DD" required />
            <input type="file" name="file" accept=".zip,application/zip" required />
            <button type="submit">Upload Zip</button>
          </form>
        </div>
        <table>
          <thead><tr><th>Period</th><th>Employee ID</th><th>Name</th><th>Pay Date</th><th>Uploaded By</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        """
        return _render_layout("Payslips", actor, body)

    @mcp.custom_route("/admin/payslips/bulk-upload", methods=["POST"])
    async def admin_payslips_bulk_upload(request: Request) -> Response:
        actor, data, early = await _auth_admin_post(request, oauth, domain, settings)
        if early is not None:
            return early
        assert actor is not None and data is not None
        uploaded = data.get("file")
        zip_bytes = await uploaded.read() if isinstance(uploaded, UploadFile) else b""
        try:
            res = admin_domain.bulk_upload_payslips_zip(
                actor.id,
                period_id=str(data.get("period_id", "")),
                pay_date=str(data.get("pay_date", "")),
                zip_bytes=zip_bytes,
                client_ip=_client_ip(request),
            )
        except Exception as exc:
            return _error_response(exc)
        if _wants_json(request):
            return JSONResponse(_json_safe(res), status_code=200, headers=BROWSER_SECURITY_HEADERS)
        return RedirectResponse("/admin/payslips", status_code=303, headers=BROWSER_SECURITY_HEADERS)

    # ------------------------------------------------------------------
    # Audit Log Viewer (read-only)
    # ------------------------------------------------------------------

    @mcp.custom_route("/admin/audit", methods=["GET"])
    async def admin_audit_list(request: Request) -> Response:
        actor, _cookie, early = _auth_admin_get(request, oauth, settings)
        if early is not None:
            return early
        assert actor is not None
        limit_val = _query_number(request.query_params.get("limit"), 100)
        rows = admin_domain.list_recent_audit_events(
            actor.id, limit=limit_val, client_ip=_client_ip(request)
        )
        if _wants_json(request):
            return JSONResponse(
                {"events": _json_safe(rows)}, headers=BROWSER_SECURITY_HEADERS
            )
        trs = "".join(
            f"<tr><td>{html.escape(str(r['timestamp_utc']))}</td>"
            f"<td>{html.escape(r['source'])}</td>"
            f"<td>{html.escape(r['action_name'])}</td>"
            f"<td>{html.escape(r['actor_employee_id'] or '')}</td>"
            f"<td>{html.escape(r['target_record_id'] or '')}</td>"
            f"<td>{html.escape(r['outcome'])}</td></tr>"
            for r in rows
        )
        body = f"""
        <table>
          <thead><tr><th>Timestamp (UTC)</th><th>Source</th><th>Action</th><th>Actor</th><th>Target</th><th>Outcome</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        """
        return _render_layout("Audit Log", actor, body)
