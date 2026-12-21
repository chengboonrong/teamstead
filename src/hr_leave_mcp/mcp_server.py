"""FastMCP server exposing the nine employee/manager tools on /mcp/employee.

Each tool is a thin handler that extracts the request-scoped actor set by
Layer 2 middleware, delegates to LeaveDomainService, and returns an explicit
Pydantic AllowlistModel. No authorization logic or SQL lives in this module.
"""
from __future__ import annotations

import re
from contextvars import ContextVar
from dataclasses import dataclass
from typing import Callable, TypeVar

from fastmcp import FastMCP
from fastmcp.exceptions import ToolError
from starlette.middleware import Middleware
from starlette.requests import Request
from starlette.responses import JSONResponse, PlainTextResponse
from starlette.types import ASGIApp, Message, Receive, Scope, Send

from hr_leave_mcp.auth import TokenValidationError, decode_access_token
from hr_leave_mcp.config import Settings
from hr_leave_mcp.domain import (
    DomainError,
    ForbiddenError,
    LeaveDomainService,
    ValidationError,
)
from hr_leave_mcp.models import (
    CancelLeaveResponse,
    LeaveBalanceListResponse,
    LeavePreviewResponse,
    ManagerDecisionResponse,
    MyLeaveRequestListResponse,
    PayslipListResponse,
    PendingTeamLeaveResponse,
    SubmitLeaveResponse,
)
from hr_leave_mcp.admin_domain import HRAdminDomainService
from hr_leave_mcp.admin_routes import register_admin_routes
from hr_leave_mcp.browser_routes import register_browser_routes
from hr_leave_mcp.oauth import OAuthService
from hr_leave_mcp.oauth_routes import register_oauth_routes

T = TypeVar("T")


@dataclass(frozen=True)
class RequestAuthContext:
    actor_id: str
    client_ip: str | None


_request_auth_ctx: ContextVar[RequestAuthContext | None] = ContextVar(
    "hr_leave_mcp_request_auth_ctx", default=None
)


def _current_auth() -> RequestAuthContext:
    ctx = _request_auth_ctx.get()
    if ctx is None:
        raise ToolError("403: Access denied.")
    return ctx


def _extract_client_ip(scope: Scope) -> str | None:
    headers = dict(scope.get("headers", []))
    forwarded = headers.get(b"x-forwarded-for")
    if forwarded:
        first = forwarded.decode("latin-1").split(",")[0].strip()
        if first:
            return first
    client = scope.get("client")
    if client and isinstance(client, (tuple, list)) and client[0]:
        return str(client[0])
    return None


class Layer2AuthMiddleware:
    """Pure ASGI middleware enforcing Layer 2 on every /mcp/employee request.

    1. Validates the Bearer access token.
    2. Calls domain.authenticate_actor() -> live Postgres status lookup (no cache).
    3. Rejects non-ACTIVE employees immediately with HTTP 403.
    4. Stores actor_id in request-scoped ContextVar (no persistent in-process state).
    """

    def __init__(
        self,
        app: ASGIApp,
        *,
        domain: LeaveDomainService,
        settings: Settings,
        protected_path: str = "/mcp/employee",
    ) -> None:
        self.app = app
        self.domain = domain
        self.settings = settings
        self.protected_path = protected_path.rstrip("/")

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await self.app(scope, receive, send)
            return

        path = scope.get("path", "").rstrip("/")
        if path != self.protected_path:
            await self.app(scope, receive, send)
            return

        client_ip = _extract_client_ip(scope)
        headers = {k.lower(): v for k, v in scope.get("headers", [])}
        raw_auth = headers.get(b"authorization", b"").decode("latin-1").strip()

        www_authenticate = (
            f'Bearer resource_metadata="{self.settings.public_issuer}'
            '/.well-known/oauth-protected-resource"'
        )

        if not raw_auth.lower().startswith("bearer "):
            self.domain.record_auth_failure(
                source="MCP_TOOL", action_name="auth_gate", client_ip=client_ip
            )
            response = JSONResponse(
                {"error": "unauthorized", "detail": "Bearer token required."},
                status_code=401,
                headers={"WWW-Authenticate": www_authenticate},
            )
            await response(scope, receive, send)
            return

        token = raw_auth[7:].strip()
        try:
            employee_id = decode_access_token(token, self.settings)
        except TokenValidationError:
            self.domain.record_auth_failure(
                source="MCP_TOOL", action_name="auth_gate", client_ip=client_ip
            )
            response = JSONResponse(
                {"error": "unauthorized", "detail": "Invalid or expired access token."},
                status_code=401,
                headers={"WWW-Authenticate": www_authenticate},
            )
            await response(scope, receive, send)
            return

        try:
            actor = self.domain.authenticate_actor(
                employee_id,
                source="MCP_TOOL",
                action_name="auth_gate",
                client_ip=client_ip,
            )
        except ForbiddenError:
            response = JSONResponse(
                {"error": "forbidden", "detail": "Access denied."},
                status_code=403,
            )
            await response(scope, receive, send)
            return

        ctx_token = _request_auth_ctx.set(
            RequestAuthContext(actor_id=actor.id, client_ip=client_ip)
        )
        try:
            await self.app(scope, receive, send)
        finally:
            _request_auth_ctx.reset(ctx_token)


# Request body caps. POST upload routes take their file cap plus 1 MiB for the
# multipart framing and other fields; FastMCP caps /mcp/employee itself (4 MiB),
# after auth. A streamed body is counted as the app reads it, so a route that never
# reads its body (a 404, a 405, an early 403) answers as before; uvicorn stops
# buffering an unread body after 64 KiB.
_MIB = 1024 * 1024
_UPLOAD_BODY_LIMITS = (
    (re.compile(r"/leave/[^/]+/document"), 11 * _MIB),
    (re.compile(r"/admin/balances/import-csv"), 11 * _MIB),
    (re.compile(r"/admin/payslips/bulk-upload"), 101 * _MIB),
)


class BodySizeLimitMiddleware:
    """Answer 413 once a request body passes its route's cap, declared or streamed."""

    def __init__(self, app: ASGIApp, *, skip_path: str = "/mcp/employee") -> None:
        self.app = app
        self.skip_path = skip_path

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        path = scope.get("path", "")
        if scope["type"] != "http" or path.rstrip("/") == self.skip_path:
            await self.app(scope, receive, send)
            return
        uploads = _UPLOAD_BODY_LIMITS if scope.get("method") == "POST" else ()
        limit = next((cap for pattern, cap in uploads if pattern.fullmatch(path)), _MIB)
        too_large = PlainTextResponse("Request body too large", status_code=413)
        declared = dict(scope.get("headers", [])).get(b"content-length", b"")
        if declared.isdigit() and int(declared) > limit:
            await too_large(scope, receive, send)
            return

        received = 0
        rejected = started = False

        async def guarded_receive() -> Message:
            nonlocal received, rejected
            if rejected:
                return {"type": "http.disconnect"}
            message = await receive()
            if message["type"] == "http.request":
                received += len(message.get("body", b""))
                if received > limit:
                    rejected = True
                    if not started:
                        await too_large(scope, receive, send)
                    return {"type": "http.disconnect"}
            return message

        async def guarded_send(message: Message) -> None:
            nonlocal started
            if not rejected:  # after a 413, the app's own answer is dropped
                started = started or message["type"] == "http.response.start"
                await send(message)

        try:
            await self.app(scope, guarded_receive, guarded_send)
        except Exception:
            if not rejected:
                raise  # a real failure; failing to read a cut-off body is expected


class TrailingNewlineNotFoundMiddleware:
    """Answer a path ending in a newline as an unknown route.

    Starlette's route patterns end in $, which in Python also matches just before a
    trailing newline: /health\\n was served as /health, and /mcp/employee\\n got past
    Layer2AuthMiddleware's exact path check to the MCP endpoint. Trailing slashes are
    stripped first, as Starlette's redirect does, so /health\\n/ is not redirected to
    /health\\n either.
    """

    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] == "http" and scope.get("path", "").rstrip("/").endswith("\n"):
            await PlainTextResponse("Not Found", status_code=404)(scope, receive, send)
            return
        await self.app(scope, receive, send)


def _call_domain(fn: Callable[[], T]) -> T:
    try:
        return fn()
    except ForbiddenError as exc:
        raise ToolError(f"403: {exc.message}") from None
    except ValidationError as exc:
        raise ToolError(f"400: {exc.message}") from None
    except DomainError as exc:
        raise ToolError(f"{exc.status_code}: {exc.message}") from None


# Client UX hints only, never the control. The HR system is a closed domain, so
# openWorldHint is False. A repeated write is a no-op (submit is keyed on
# preview_id; cancel/approve/reject hit the status guard), so idempotentHint is True.
# Cancel/approve/reject overwrite a request's status, so they stay destructive.
_READ_ONLY = {"readOnlyHint": True, "destructiveHint": False, "openWorldHint": False}
_STATUS_WRITE = {
    "readOnlyHint": False,
    "destructiveHint": True,
    "idempotentHint": True,
    "openWorldHint": False,
}


def create_mcp_server(domain: LeaveDomainService) -> FastMCP:
    """Create the FastMCP instance with the nine PRD v1.2 tools."""
    mcp = FastMCP(
        name="hr-leave-mcp",
        instructions=(
            "Internal HR Leave & Payslip assistant. All employee leave requests "
            "require a preview_id from preview_leave_request before submitting."
        ),
    )

    @mcp.custom_route("/health", methods=["GET"])
    async def health(_request: Request) -> JSONResponse:
        return JSONResponse({"status": "ok"})

    @mcp.tool(annotations=_READ_ONLY)
    def get_leave_balance(year: int) -> LeaveBalanceListResponse:
        """Return entitled, used, held, and remaining leave days per leave type for the year."""
        auth = _current_auth()
        return _call_domain(
            lambda: domain.get_leave_balance(
                auth.actor_id, year, source="MCP_TOOL", client_ip=auth.client_ip
            )
        )

    @mcp.tool(annotations=_READ_ONLY)
    def preview_leave_request(
        leave_type: str,
        start_date: str,
        end_date: str,
        half_day: bool = False,
    ) -> LeavePreviewResponse:
        """Preview a leave request and return a preview_id valid for 10 minutes.

        Dates must be strict ISO YYYY-MM-DD.
        """
        auth = _current_auth()
        return _call_domain(
            lambda: domain.preview_leave_request(
                auth.actor_id,
                leave_type,
                start_date,
                end_date,
                half_day=half_day,
                source="MCP_TOOL",
                client_ip=auth.client_ip,
            )
        )

    @mcp.tool(
        annotations={
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": True,
            "openWorldHint": False,
        }
    )
    def submit_leave_request(
        preview_id: str,
        reason: str | None = None,
    ) -> SubmitLeaveResponse:
        """Submit a leave request from a server-issued preview_id (idempotent)."""
        auth = _current_auth()
        return _call_domain(
            lambda: domain.submit_leave_request(
                auth.actor_id,
                preview_id,
                reason=reason,
                source="MCP_TOOL",
                client_ip=auth.client_ip,
            )
        )

    @mcp.tool(annotations=_READ_ONLY)
    def list_my_leave_requests(
        year: int,
        status: str | None = None,
    ) -> MyLeaveRequestListResponse:
        """List the authenticated employee's own leave requests for the given year."""
        auth = _current_auth()
        return _call_domain(
            lambda: domain.list_my_leave_requests(
                auth.actor_id,
                year,
                status=status,
                source="MCP_TOOL",
                client_ip=auth.client_ip,
            )
        )

    @mcp.tool(annotations=_STATUS_WRITE)
    def cancel_leave_request(
        request_id: str,
        reason: str | None = None,
    ) -> CancelLeaveResponse:
        """Cancel own pending leave request and release held days."""
        auth = _current_auth()
        return _call_domain(
            lambda: domain.cancel_leave_request(
                auth.actor_id,
                request_id,
                reason=reason,
                source="MCP_TOOL",
                client_ip=auth.client_ip,
            )
        )

    @mcp.tool(annotations=_READ_ONLY)
    def list_payslips(year: int) -> PayslipListResponse:
        """List payslip periods, pay dates, and SSO browser links for the given year."""
        auth = _current_auth()
        return _call_domain(
            lambda: domain.list_payslips(
                auth.actor_id, year, source="MCP_TOOL", client_ip=auth.client_ip
            )
        )

    @mcp.tool(annotations=_READ_ONLY)
    def list_pending_team_leave() -> PendingTeamLeaveResponse:
        """List pending leave requests for direct reports (empty list for non-managers)."""
        auth = _current_auth()
        return _call_domain(
            lambda: domain.list_pending_team_leave(
                auth.actor_id, source="MCP_TOOL", client_ip=auth.client_ip
            )
        )

    @mcp.tool(annotations=_STATUS_WRITE)
    def approve_leave_request(
        request_id: str,
        comment: str | None = None,
    ) -> ManagerDecisionResponse:
        """Approve a direct report's PENDING_APPROVAL leave request."""
        auth = _current_auth()
        return _call_domain(
            lambda: domain.approve_leave_request(
                auth.actor_id,
                request_id,
                comment=comment,
                source="MCP_TOOL",
                client_ip=auth.client_ip,
            )
        )

    @mcp.tool(annotations=_STATUS_WRITE)
    def reject_leave_request(
        request_id: str,
        rejection_reason: str,
    ) -> ManagerDecisionResponse:
        """Reject a direct report's pending leave request with a required non-empty reason."""
        auth = _current_auth()
        return _call_domain(
            lambda: domain.reject_leave_request(
                auth.actor_id,
                request_id,
                rejection_reason=rejection_reason,
                source="MCP_TOOL",
                client_ip=auth.client_ip,
            )
        )

    return mcp


def create_http_app(
    domain: LeaveDomainService,
    settings: Settings,
    oauth: OAuthService | None = None,
    admin_domain: HRAdminDomainService | None = None,
):
    """Build the stateless Streamable HTTP ASGI app with OAuth 2.1, browser, admin & MCP routes."""
    mcp = create_mcp_server(domain)
    if oauth is not None:
        register_oauth_routes(mcp, oauth, settings)
        register_browser_routes(mcp, domain, oauth, settings)
        if admin_domain is not None:
            register_admin_routes(mcp, domain, admin_domain, oauth, settings)
    return mcp.http_app(
        path="/mcp/employee",
        transport="streamable-http",
        stateless_http=True,
        middleware=[
            Middleware(BodySizeLimitMiddleware),
            Middleware(TrailingNewlineNotFoundMiddleware),
            Middleware(
                Layer2AuthMiddleware,
                domain=domain,
                settings=settings,
                protected_path="/mcp/employee",
            )
        ],
    )
