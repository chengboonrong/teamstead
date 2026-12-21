"""Employee SSO browser routes: GET /payslips/{period_id} and /leave/{request_id}/document.

No SQL or direct object storage access lives here; every authorization check,
PDF read, document write, and audit log entry delegates to LeaveDomainService.
"""
from __future__ import annotations

import hashlib
import hmac
import html
import re
from urllib.parse import quote

from fastmcp import FastMCP
from starlette.datastructures import UploadFile
from starlette.requests import Request
from starlette.responses import HTMLResponse, JSONResponse, RedirectResponse, Response

from hr_leave_mcp.config import Settings
from hr_leave_mcp.domain import (
    DomainError,
    ForbiddenError,
    LeaveDomainService,
    ValidationError,
)
from hr_leave_mcp.models import Actor, MyLeaveRequestItem
from hr_leave_mcp.oauth import OAuthService

BROWSER_SECURITY_HEADERS = {
    "Cache-Control": "no-store",
    "Pragma": "no-cache",
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer",
}
SAFE_FILENAME_RE = re.compile(r"[^A-Za-z0-9._-]")


def _client_ip(request: Request) -> str | None:
    forwarded = request.headers.get("x-forwarded-for")
    if forwarded:
        first = forwarded.split(",")[0].strip()
        if first:
            return first
    if request.client and request.client.host:
        return request.client.host
    return None


def _wants_html(request: Request) -> bool:
    accept = request.headers.get("accept", "").lower()
    return "text/html" in accept


def _csrf_token(secret: str, session_cookie: str, request_id: str) -> str:
    msg = f"{session_cookie}:{request_id}".encode("utf-8")
    return hmac.new(secret.encode("utf-8"), msg, hashlib.sha256).hexdigest()


def _forbidden_response() -> JSONResponse:
    return JSONResponse(
        {"error": "forbidden", "detail": "Access denied."},
        status_code=403,
        headers=BROWSER_SECURITY_HEADERS,
    )


def _render_upload_page(
    item: MyLeaveRequestItem,
    *,
    csrf_token: str | None = None,
    message: str | None = None,
) -> str:
    leave_type = html.escape(item.leave_type)
    req_id = html.escape(str(item.request_id))
    dates = f"{html.escape(str(item.start_date))} to {html.escape(str(item.end_date))}"
    days = html.escape(str(item.working_days))
    status = html.escape(item.status)
    doc_status = html.escape(item.document_status or "NONE")

    banner = f"<p><strong>{html.escape(message)}</strong></p>" if message else ""
    if item.status == "PENDING_DOCUMENT" and csrf_token:
        form_html = f"""
        <form method="post" action="/leave/{req_id}/document" enctype="multipart/form-data">
          <input type="hidden" name="csrf_token" value="{html.escape(csrf_token)}" />
          <label for="file">Supporting document (PDF, PNG, or JPEG, max 10 MB):</label><br />
          <input id="file" name="file" type="file" accept=".pdf,.png,.jpg,.jpeg,application/pdf,image/png,image/jpeg" required /><br /><br />
          <button type="submit">Upload document</button>
        </form>
        """
    else:
        form_html = "<p>No document upload is currently required for this request.</p>"

    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Leave Document Upload</title>
</head>
<body>
  <h1>Leave Supporting Document</h1>
  {banner}
  <dl>
    <dt>Leave type</dt><dd>{leave_type}</dd>
    <dt>Dates</dt><dd>{dates} ({days} working days)</dd>
    <dt>Status</dt><dd>{status}</dd>
    <dt>Document status</dt><dd>{doc_status}</dd>
  </dl>
  {form_html}
</body>
</html>"""


def _authenticate_get_route(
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
        actor = oauth.authenticate_browser_session(cookie, client_ip=_client_ip(request))
    except ForbiddenError:
        return None, None, _forbidden_response()
    return actor, cookie, None


def register_browser_routes(
    mcp: FastMCP,
    domain: LeaveDomainService,
    oauth: OAuthService,
    settings: Settings,
) -> None:
    """Attach the two employee SSO browser routes from PRD v1.2."""

    @mcp.custom_route("/payslips/{period_id}", methods=["GET"])
    async def get_payslip(request: Request) -> Response:
        actor, _cookie, early = _authenticate_get_route(request, oauth, settings)
        if early is not None:
            return early
        assert actor is not None

        period_id = request.path_params["period_id"]
        try:
            meta, pdf_bytes = domain.download_payslip_pdf(
                actor.id, period_id, source="WEB_ROUTE", client_ip=_client_ip(request)
            )
        except ForbiddenError:
            return _forbidden_response()
        except DomainError as exc:
            return JSONResponse(
                {"error": "unavailable", "detail": exc.message},
                status_code=exc.status_code,
                headers=BROWSER_SECURITY_HEADERS,
            )

        safe_period = SAFE_FILENAME_RE.sub("_", meta.period_id)
        headers = {
            **BROWSER_SECURITY_HEADERS,
            "Content-Disposition": f'inline; filename="payslip-{safe_period}.pdf"',
        }
        return Response(
            content=pdf_bytes,
            status_code=200,
            media_type="application/pdf",
            headers=headers,
        )

    @mcp.custom_route("/leave/{request_id}/document", methods=["GET"])
    async def get_leave_document_form(request: Request) -> Response:
        actor, cookie, early = _authenticate_get_route(request, oauth, settings)
        if early is not None:
            return early
        assert actor is not None and cookie is not None

        request_id = request.path_params["request_id"]
        try:
            item = domain.get_document_upload_context(
                actor.id, request_id, source="WEB_ROUTE", client_ip=_client_ip(request)
            )
        except ForbiddenError:
            return _forbidden_response()

        csrf = _csrf_token(settings.token_secret, cookie, str(item.request_id))
        page = _render_upload_page(item, csrf_token=csrf)
        return HTMLResponse(page, status_code=200, headers=BROWSER_SECURITY_HEADERS)

    @mcp.custom_route("/leave/{request_id}/document", methods=["POST"])
    async def post_leave_document(request: Request) -> Response:
        cookie = request.cookies.get(settings.session_cookie_name)
        ip = _client_ip(request)
        try:
            actor = oauth.authenticate_browser_session(cookie, client_ip=ip)
        except ForbiddenError:
            return _forbidden_response()
        assert cookie is not None

        request_id = request.path_params["request_id"]
        try:
            form = await request.form()
        except Exception:
            return JSONResponse(
                {"error": "validation_error", "detail": "Invalid multipart form data."},
                status_code=400,
                headers=BROWSER_SECURITY_HEADERS,
            )

        submitted_csrf = str(form.get("csrf_token") or "")
        expected_csrf = _csrf_token(settings.token_secret, cookie, request_id)
        if not submitted_csrf or not hmac.compare_digest(submitted_csrf, expected_csrf):
            domain.record_auth_failure(
                source="WEB_ROUTE",
                action_name="upload_leave_document_csrf",
                actor_employee_id=actor.id,
                client_ip=ip,
            )
            return _forbidden_response()

        uploaded = form.get("file")
        if not isinstance(uploaded, UploadFile):
            file_bytes = b""
        else:
            file_bytes = await uploaded.read()

        try:
            updated = domain.upload_leave_document(
                actor.id,
                request_id,
                data=file_bytes,
                source="WEB_ROUTE",
                client_ip=ip,
            )
        except ForbiddenError:
            return _forbidden_response()
        except ValidationError as exc:
            return JSONResponse(
                {"error": "validation_error", "detail": exc.message},
                status_code=400,
                headers=BROWSER_SECURITY_HEADERS,
            )
        except DomainError as exc:
            return JSONResponse(
                {"error": "error", "detail": exc.message},
                status_code=exc.status_code,
                headers=BROWSER_SECURITY_HEADERS,
            )

        if _wants_html(request):
            page = _render_upload_page(
                updated,
                message="Document uploaded. Your leave request is now pending manager approval.",
            )
            return HTMLResponse(page, status_code=200, headers=BROWSER_SECURITY_HEADERS)

        return JSONResponse(
            updated.model_dump(mode="json"),
            status_code=200,
            headers=BROWSER_SECURITY_HEADERS,
        )
