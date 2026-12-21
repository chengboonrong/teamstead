"""HTTP routes for OAuth 2.1 AS, discovery metadata, and Google SSO browser sessions."""
from __future__ import annotations

import base64
import html
from urllib.parse import unquote

from fastmcp import FastMCP
from starlette.requests import Request
from starlette.responses import HTMLResponse, JSONResponse, RedirectResponse, Response

from hr_leave_mcp.config import Settings
from hr_leave_mcp.domain import ForbiddenError
from hr_leave_mcp.oauth import OAuthError, OAuthService, validate_safe_next_url

NO_STORE_HEADERS = {
    "Cache-Control": "no-store",
    "Pragma": "no-cache",
}


def _client_ip(request: Request) -> str | None:
    forwarded = request.headers.get("x-forwarded-for")
    if forwarded:
        first = forwarded.split(",")[0].strip()
        if first:
            return first
    if request.client and request.client.host:
        return request.client.host
    return None


def _oauth_error_response(exc: OAuthError) -> JSONResponse:
    return JSONResponse(
        {"error": exc.error, "error_description": exc.description},
        status_code=exc.status_code,
        headers=NO_STORE_HEADERS,
    )


def _extract_basic_auth(request: Request) -> tuple[str | None, str | None]:
    raw = request.headers.get("authorization", "").strip()
    if not raw.lower().startswith("basic "):
        return None, None
    try:
        decoded = base64.b64decode(raw[6:].strip()).decode("utf-8")
    except Exception:
        return None, None
    if ":" not in decoded:
        return None, None
    cid, csec = decoded.split(":", 1)
    return unquote(cid), unquote(csec)


def register_oauth_routes(
    mcp: FastMCP, oauth: OAuthService, settings: Settings
) -> None:
    """Attach OAuth 2.1 discovery, DCR, authorize, callback, token, and SSO routes."""

    @mcp.custom_route("/", methods=["GET"])
    async def index(request: Request) -> Response:
        cookie = request.cookies.get(settings.session_cookie_name)
        actor = None
        if cookie:
            try:
                actor = oauth.authenticate_browser_session(
                    cookie, client_ip=_client_ip(request)
                )
            except ForbiddenError:
                actor = None

        if actor is not None:
            admin_link = '<li><a href="/admin">HR Admin UI</a></li>' if actor.is_hr_admin else ""
            session_block = (
                f"<p>Signed in as <strong>{html.escape(actor.full_name)}</strong> "
                f"({html.escape(actor.work_email)})</p>"
                f"<ul>"
                f'<li><a href="/payslips/2026-11">Sample Payslip (2026-11)</a></li>'
                f"{admin_link}"
                f"</ul>"
                f'<form method="post" action="/logout"><button type="submit">Sign out</button></form>'
            )
        else:
            session_block = '<p><a href="/login">Sign in</a> to access browser routes or HR Admin.</p>'

        page = f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>HR Leave &amp; Payslip MCP Connector</title>
  <style>
    body {{ font-family: system-ui, sans-serif; max-width: 760px; margin: 32px auto; padding: 0 16px; line-height: 1.5; }}
    code {{ background: #f4f4f4; padding: 2px 5px; border-radius: 3px; }}
  </style>
</head>
<body>
  <h1>HR Leave &amp; Payslip MCP Connector</h1>
  {session_block}
  <h2>Endpoints</h2>
  <ul>
    <li>MCP endpoint (Streamable HTTP, Bearer JWT): <code>POST /mcp/employee</code></li>
    <li><a href="/.well-known/oauth-protected-resource">OAuth Protected Resource Metadata</a></li>
    <li><a href="/.well-known/oauth-authorization-server">OAuth Authorization Server Metadata</a></li>
    <li><a href="/admin">HR Admin UI</a> (requires <code>is_hr_admin = true</code>)</li>
    <li><a href="/health">Health Check</a></li>
  </ul>
</body>
</html>"""
        return HTMLResponse(page, status_code=200, headers=NO_STORE_HEADERS)

    @mcp.custom_route("/.well-known/oauth-protected-resource", methods=["GET"])
    async def protected_resource_metadata(_request: Request) -> JSONResponse:
        return JSONResponse(oauth.protected_resource_metadata())

    @mcp.custom_route(
        "/.well-known/oauth-protected-resource/mcp/employee", methods=["GET"]
    )
    async def protected_resource_metadata_scoped(_request: Request) -> JSONResponse:
        return JSONResponse(oauth.protected_resource_metadata())

    @mcp.custom_route("/.well-known/oauth-authorization-server", methods=["GET"])
    async def authorization_server_metadata(_request: Request) -> JSONResponse:
        return JSONResponse(oauth.authorization_server_metadata())

    @mcp.custom_route("/.well-known/openid-configuration", methods=["GET"])
    async def openid_configuration_alias(_request: Request) -> JSONResponse:
        return JSONResponse(oauth.authorization_server_metadata())

    @mcp.custom_route("/register", methods=["POST"])
    async def register_client(request: Request) -> JSONResponse:
        try:
            payload = await request.json()
        except Exception:
            return _oauth_error_response(
                OAuthError("invalid_client_metadata", "Request body must be valid JSON.")
            )
        if not isinstance(payload, dict):
            return _oauth_error_response(
                OAuthError("invalid_client_metadata", "Request body must be a JSON object.")
            )
        try:
            registered = oauth.register_client(payload, client_ip=_client_ip(request))
        except OAuthError as exc:
            return _oauth_error_response(exc)
        return JSONResponse(registered, status_code=201, headers=NO_STORE_HEADERS)

    @mcp.custom_route("/authorize", methods=["GET"])
    async def authorize(request: Request) -> Response:
        params = request.query_params
        if oauth.is_dev_login_active():
            try:
                dev_state, client_name = oauth.start_dev_mcp_authorization(
                    client_id=params.get("client_id", ""),
                    redirect_uri=params.get("redirect_uri", ""),
                    response_type=params.get("response_type", ""),
                    code_challenge=params.get("code_challenge", ""),
                    code_challenge_method=params.get("code_challenge_method", ""),
                    state=params.get("state"),
                    scope=params.get("scope"),
                    resource=params.get("resource"),
                )
            except OAuthError as exc:
                return _oauth_error_response(exc)

            label = html.escape(client_name or "MCP Client")
            page = f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Authorize {label} — HR Leave MCP (Local Dev)</title>
  <style>
    body {{ font-family: system-ui, sans-serif; max-width: 560px; margin: 32px auto; padding: 0 16px; line-height: 1.5; }}
    button {{ margin: 4px 0; padding: 8px 12px; cursor: pointer; width: 100%; text-align: left; }}
  </style>
</head>
<body>
  <h1>Authorize {label}</h1>
  <p>Local dev mode (synthetic data only). Pick which employee persona to connect:</p>
  <form method="post" action="/dev/authorize">
    <input type="hidden" name="state" value="{html.escape(dev_state)}" />
    <div><button name="employee_id" value="emp-alice" type="submit">Alice Chong — Employee (emp-alice)</button></div>
    <div><button name="employee_id" value="emp-mgr-a" type="submit">Priya Nair — Manager of Alice &amp; Bob (emp-mgr-a)</button></div>
    <div><button name="employee_id" value="emp-bob" type="submit">Bob Ismail — Employee (emp-bob)</button></div>
    <div><button name="employee_id" value="emp-hr" type="submit">Daniel Lim — HR Admin (emp-hr)</button></div>
    <div><button name="employee_id" value="emp-ceo" type="submit">Amina Rahman — CEO / No Manager (emp-ceo)</button></div>
  </form>
</body>
</html>"""
            return HTMLResponse(page, status_code=200, headers=NO_STORE_HEADERS)

        try:
            redirect_url = oauth.start_mcp_authorization(
                client_id=params.get("client_id", ""),
                redirect_uri=params.get("redirect_uri", ""),
                response_type=params.get("response_type", ""),
                code_challenge=params.get("code_challenge", ""),
                code_challenge_method=params.get("code_challenge_method", ""),
                state=params.get("state"),
                scope=params.get("scope"),
                resource=params.get("resource"),
                client_ip=_client_ip(request),
            )
        except OAuthError as exc:
            return _oauth_error_response(exc)
        return RedirectResponse(redirect_url, status_code=302, headers=NO_STORE_HEADERS)

    @mcp.custom_route("/dev/authorize", methods=["POST"])
    async def dev_authorize_complete(request: Request) -> Response:
        if not oauth.is_dev_login_active():
            return _oauth_error_response(
                OAuthError("access_denied", "Dev login is disabled.", status_code=403)
            )
        form = await request.form()
        try:
            result = oauth.complete_dev_mcp_authorization(
                state=str(form.get("state") or ""),
                employee_id=str(form.get("employee_id") or ""),
                client_ip=_client_ip(request),
            )
        except OAuthError as exc:
            return _oauth_error_response(exc)
        return RedirectResponse(
            result.redirect_url, status_code=302, headers=NO_STORE_HEADERS
        )

    @mcp.custom_route("/login", methods=["GET"])
    async def browser_login(request: Request) -> Response:
        next_url = validate_safe_next_url(request.query_params.get("next"))
        if oauth.is_dev_login_active():
            page = f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Local Dev Sign-In — HR Leave MCP</title>
  <style>
    body {{ font-family: system-ui, sans-serif; max-width: 560px; margin: 32px auto; padding: 0 16px; line-height: 1.5; }}
    button {{ margin: 4px 0; padding: 8px 12px; cursor: pointer; }}
  </style>
</head>
<body>
  <h1>Local Dev Sign-In</h1>
  <p>Google SSO is not configured locally. Pick a synthetic employee to create a real Postgres session cookie:</p>
  <form method="post" action="/dev/login">
    <input type="hidden" name="next" value="{html.escape(next_url)}" />
    <div><button name="employee_id" value="emp-hr" type="submit">Daniel Lim — HR Admin (emp-hr)</button></div>
    <div><button name="employee_id" value="emp-alice" type="submit">Alice Chong — Employee (emp-alice)</button></div>
    <div><button name="employee_id" value="emp-mgr-a" type="submit">Priya Nair — Manager (emp-mgr-a)</button></div>
    <div><button name="employee_id" value="emp-bob" type="submit">Bob Ismail — Employee (emp-bob)</button></div>
    <div><button name="employee_id" value="emp-ceo" type="submit">Amina Rahman — CEO / No Manager (emp-ceo)</button></div>
  </form>
</body>
</html>"""
            return HTMLResponse(page, status_code=200, headers=NO_STORE_HEADERS)

        try:
            redirect_url = oauth.start_browser_login(next_url=next_url)
        except OAuthError as exc:
            return _oauth_error_response(exc)
        return RedirectResponse(redirect_url, status_code=302, headers=NO_STORE_HEADERS)

    @mcp.custom_route("/dev/login", methods=["POST"])
    async def dev_browser_login(request: Request) -> Response:
        if not oauth.is_dev_login_active():
            return _oauth_error_response(
                OAuthError("access_denied", "Dev login is disabled.", status_code=403)
            )
        form = await request.form()
        emp_id = str(form.get("employee_id") or "")
        next_url = str(form.get("next") or "/")
        try:
            result = oauth.create_dev_browser_session(
                employee_id=emp_id, next_url=next_url, client_ip=_client_ip(request)
            )
        except OAuthError as exc:
            return _oauth_error_response(exc)
        response = RedirectResponse(
            result.redirect_url, status_code=303, headers=NO_STORE_HEADERS
        )
        assert result.session_cookie is not None
        response.set_cookie(
            key=settings.session_cookie_name,
            value=result.session_cookie,
            max_age=settings.browser_session_ttl_seconds,
            httponly=True,
            secure=settings.session_cookie_secure,
            samesite="lax",
            path="/",
        )
        return response

    @mcp.custom_route("/oauth/google/callback", methods=["GET"])
    async def google_callback(request: Request) -> Response:
        params = request.query_params
        if params.get("error"):
            return _oauth_error_response(
                OAuthError("access_denied", "Google sign-in was cancelled or denied.", 403)
            )
        try:
            result = oauth.handle_google_callback(
                state=params.get("state", ""),
                code=params.get("code", ""),
                client_ip=_client_ip(request),
            )
        except OAuthError as exc:
            return _oauth_error_response(exc)

        response = RedirectResponse(
            result.redirect_url, status_code=302, headers=NO_STORE_HEADERS
        )
        if result.session_cookie is not None:
            response.set_cookie(
                key=settings.session_cookie_name,
                value=result.session_cookie,
                max_age=settings.browser_session_ttl_seconds,
                httponly=True,
                secure=settings.session_cookie_secure,
                samesite="lax",
                path="/",
            )
        return response

    @mcp.custom_route("/token", methods=["POST"])
    async def token_endpoint(request: Request) -> JSONResponse:
        content_type = request.headers.get("content-type", "").lower()
        data: dict[str, str] = {}
        if "application/json" in content_type:
            try:
                raw_json = await request.json()
                if isinstance(raw_json, dict):
                    data = {str(k): str(v) for k, v in raw_json.items() if v is not None}
            except Exception:
                return _oauth_error_response(
                    OAuthError("invalid_request", "Malformed JSON body.")
                )
        else:
            form = await request.form()
            data = {str(k): str(v) for k, v in form.items()}

        basic_id, basic_secret = _extract_basic_auth(request)
        client_id = basic_id or data.get("client_id", "")
        client_secret = basic_secret if basic_secret is not None else data.get("client_secret")
        client_assertion_type = data.get("client_assertion_type")
        client_assertion = data.get("client_assertion")
        grant_type = data.get("grant_type", "")
        ip = _client_ip(request)

        try:
            if grant_type == "authorization_code":
                token_payload = oauth.exchange_authorization_code(
                    code=data.get("code", ""),
                    redirect_uri=data.get("redirect_uri", ""),
                    client_id=client_id,
                    code_verifier=data.get("code_verifier", ""),
                    client_secret=client_secret,
                    client_assertion_type=client_assertion_type,
                    client_assertion=client_assertion,
                    client_ip=ip,
                )
            elif grant_type == "refresh_token":
                token_payload = oauth.refresh_access_token(
                    refresh_token=data.get("refresh_token", ""),
                    client_id=client_id,
                    client_secret=client_secret,
                    client_assertion_type=client_assertion_type,
                    client_assertion=client_assertion,
                    client_ip=ip,
                )
            else:
                raise OAuthError(
                    "unsupported_grant_type",
                    "Only authorization_code and refresh_token grants are supported.",
                )
        except OAuthError as exc:
            return _oauth_error_response(exc)

        return JSONResponse(token_payload, status_code=200, headers=NO_STORE_HEADERS)

    @mcp.custom_route("/logout", methods=["POST"])
    async def browser_logout(request: Request) -> JSONResponse:
        cookie = request.cookies.get(settings.session_cookie_name)
        oauth.revoke_browser_session(cookie, client_ip=_client_ip(request))
        resp = JSONResponse({"status": "signed_out"}, headers=NO_STORE_HEADERS)
        resp.delete_cookie(key=settings.session_cookie_name, path="/")
        return resp

    @mcp.custom_route("/auth/session", methods=["GET"])
    async def browser_session_info(request: Request) -> JSONResponse:
        cookie = request.cookies.get(settings.session_cookie_name)
        try:
            actor = oauth.authenticate_browser_session(
                cookie, client_ip=_client_ip(request)
            )
        except ForbiddenError:
            return JSONResponse(
                {"error": "forbidden", "detail": "Access denied."},
                status_code=403,
                headers=NO_STORE_HEADERS,
            )
        return JSONResponse(
            {
                "employee_id": actor.id,
                "work_email": actor.work_email,
                "full_name": actor.full_name,
                "is_hr_admin": actor.is_hr_admin,
            },
            status_code=200,
            headers=NO_STORE_HEADERS,
        )
