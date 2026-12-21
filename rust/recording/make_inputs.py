"""Write inputs.jsonl: the requests recorded against the original, in the order they run.

Run with the app's virtualenv (it has PyJWT): .venv/bin/python -I rust/recording/make_inputs.py
The recorder runs inputs in name order against one server started on fresh fixtures
(ADR-016), so each name starts with its position. Credentials are the fixed ones of
fixtures.sql and env.sh (ADR-020).
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import io
import json
import re
import zipfile
from pathlib import Path
from urllib.parse import urlencode

import jwt

HERE = Path(__file__).resolve().parent
SECRET = "recording-only-token-secret-not-used-anywhere-else"  # env.sh TOKEN_SECRET
ISSUER = "http://hr.example.test"  # env.sh TOKEN_ISSUER
MCP = "/mcp/employee"
JAN_2026 = 1767225600  # 2026-01-01T00:00:00Z
YEAR_2100 = 4102444800  # 2100-01-01T00:00:00Z

cases: list[dict] = []


def case(label: str, method: str, path: str, *, headers=None, body=None, body_base64=None):
    name = f"{len(cases) + 1:04d}-{re.sub(r'[^a-z0-9]+', '-', label.lower()).strip('-')}"
    entry = {"name": name, "method": method, "path": path}
    if headers:
        entry["headers"] = headers
    if body is not None:
        entry["body"] = body
    if body_base64 is not None:
        entry["body_base64"] = body_base64
    cases.append(entry)


def cookie(who: str) -> dict:
    return {"cookie": f"hr_session=rec-session-{who}"}


def admin_csrf(who: str) -> str:
    msg = f"hr-admin-csrf:rec-session-{who}".encode()
    return hmac.new(SECRET.encode(), msg, hashlib.sha256).hexdigest()


def upload_csrf(who: str, request_id: str) -> str:
    msg = f"rec-session-{who}:{request_id}".encode()
    return hmac.new(SECRET.encode(), msg, hashlib.sha256).hexdigest()


def access_token(subject: str, **claims) -> str:
    payload = {
        "sub": subject,
        "iss": ISSUER,
        "aud": f"{ISSUER}{MCP}",
        "scope": "mcp:employee",
        "iat": JAN_2026,
        "exp": YEAR_2100,
    }
    payload.update(claims)
    return jwt.encode(payload, SECRET, algorithm="HS256")


def form(label: str, path: str, fields: dict, headers=None):
    case(
        label,
        "POST",
        path,
        headers={"content-type": "application/x-www-form-urlencoded", **(headers or {})},
        body=urlencode(fields),
    )


def mcp(label: str, who: str | None, method: str, params=None, *, rpc_id=1, headers=None):
    message = {"jsonrpc": "2.0", "id": rpc_id, "method": method}
    if params is not None:
        message["params"] = params
    sent = {"content-type": "application/json", "accept": "application/json, text/event-stream"}
    if who is not None:
        sent["authorization"] = f"Bearer {access_token(who)}"
    case(label, "POST", MCP, headers={**sent, **(headers or {})}, body=json.dumps(message))


def tool(label: str, who: str, name: str, arguments: dict, **kw):
    mcp(label, who, "tools/call", {"name": name, "arguments": arguments}, **kw)


def u(n: str) -> str:
    """A fixed UUID of fixtures.sql: 001-012 previews, 101-10e leave requests."""
    return "5eed0000-0000-8000-8000-" + n.rjust(12, "0")


BOUNDARY = "rec-boundary-7d2f"


def upload(label: str, path: str, fields: dict, files: dict, headers: dict):
    """A multipart POST. files maps a field name to (filename, content type, bytes)."""
    parts = [
        f'--{BOUNDARY}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode()
        for k, v in fields.items()
    ]
    for k, (filename, ctype, data) in files.items():
        head = f'--{BOUNDARY}\r\nContent-Disposition: form-data; name="{k}"; filename="{filename}"\r\n'
        parts.append(f"{head}Content-Type: {ctype}\r\n\r\n".encode() + data + b"\r\n")
    parts.append(f"--{BOUNDARY}--\r\n".encode())
    case(
        label,
        "POST",
        path,
        headers={**headers, "content-type": f"multipart/form-data; boundary={BOUNDARY}"},
        body_base64=base64.b64encode(b"".join(parts)).decode(),
    )


def admin_get(label: str, path: str, who: str = "hr", accept: str = "application/json"):
    case(label, "GET", path, headers={"accept": accept, **cookie(who)})


def admin_post(label: str, path: str, payload, who: str = "hr", csrf: str | None = None):
    """A JSON admin POST; csrf None means the right token, "" means none."""
    headers = {"content-type": "application/json", "accept": "application/json", **cookie(who)}
    token = admin_csrf(who) if csrf is None else csrf
    if token:
        headers["x-csrf-token"] = token
    case(label, "POST", path, headers=headers, body=json.dumps(payload, ensure_ascii=False))


def admin_form(label: str, path: str, fields: dict, who: str = "hr"):
    """A browser form POST: no JSON accept, so success is a 303."""
    form(label, path, {"csrf_token": admin_csrf(who), **fields}, headers=cookie(who))


def zip_bytes(entries: list[tuple[str, bytes]], *, compression=zipfile.ZIP_STORED) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_STORED) as z:
        for name, data in entries:
            z.writestr(zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0)), data, compress_type=compression)
    return buf.getvalue()


def pdf(text: str) -> bytes:
    return f"%PDF-1.4\n% {text}\n%%EOF\n".encode()


GOOGLE_NONCE = "rec-nonce-google"  # fixtures.sql login states that match the canned ID token


def google_fixtures() -> None:
    """The sink's canned Google replies (ADR-021), made once and then kept.

    The ID token is signed by a key made here and never stored: only the token and the public
    JWKS are kept. A new token needs a new key, so both files are made together or not at all.
    """
    token_file, jwks_file = HERE / "google-token.json", HERE / "google-jwks.json"
    if token_file.exists() and jwks_file.exists():
        return
    from cryptography.hazmat.primitives.asymmetric import rsa

    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    jwk = json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(key.public_key()))
    jwk.update({"kid": "rec-key-1", "use": "sig", "alg": "RS256"})
    claims = {
        "iss": "https://accounts.google.com",
        "aud": "recording.apps.googleusercontent.com",  # env.sh GOOGLE_CLIENT_ID
        "sub": "100000000000000000001",
        "email": "alice@acme.test",
        "email_verified": True,
        "hd": "acme.test",  # env.sh GOOGLE_WORKSPACE_DOMAIN
        "nonce": GOOGLE_NONCE,
        "iat": JAN_2026,
        "exp": YEAR_2100,
    }
    id_token = jwt.encode(claims, key, algorithm="RS256", headers={"kid": "rec-key-1"})
    reply = {
        "access_token": "rec-google-access-token",
        "expires_in": 3599,
        "id_token": id_token,
        "scope": "openid email",
        "token_type": "Bearer",
    }
    token_file.write_text(json.dumps(reply, indent=2) + "\n", encoding="utf-8")
    jwks_file.write_text(json.dumps({"keys": [jwk]}, indent=2) + "\n", encoding="utf-8")


JSON_RPC = {"content-type": "application/json", "accept": "application/json, text/event-stream"}

# --- public routes, routing ------------------------------------------------------------------
case("index", "GET", "/")
case("health", "GET", "/health")
case("health head", "HEAD", "/health")
case("health post", "POST", "/health")
case("unknown route", "GET", "/no-such-route")
case("protected resource metadata", "GET", "/.well-known/oauth-protected-resource")
case("protected resource metadata for mcp", "GET", "/.well-known/oauth-protected-resource/mcp/employee")
case("authorization server metadata", "GET", "/.well-known/oauth-authorization-server")
case("openid configuration", "GET", "/.well-known/openid-configuration")
case("admin with trailing slash", "GET", "/admin/", headers=cookie("hr"))
# ADR-022: a path ending in a newline is an unknown route, also after a slash and on /mcp.
case("newline after health", "GET", "/health%0A")
case("newline then slash after health", "GET", "/health%0A/")
case("newline after payslip period", "GET", "/payslips/2026-11%0A", headers=cookie("alice"))
case(
    "newline after mcp",
    "POST",
    f"{MCP}%0A",
    headers=JSON_RPC,
    body=json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
)

# --- MCP endpoint: Layer 2 auth and the Streamable HTTP checks -------------
tools_list = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
mcp("no token", None, "tools/list")
mcp("not a bearer", None, "tools/list", headers={"authorization": "Basic YWxpY2U6eA=="})
mcp("bad token", None, "tools/list", headers={"authorization": "Bearer not-a-jwt"})
for label, claims in [
    ("expired token", {"exp": JAN_2026 + 900}),
    ("token for another audience", {"aud": "http://elsewhere.test/mcp/employee"}),
    ("token from another issuer", {"iss": "http://elsewhere.test"}),
    ("token without subject", {"sub": ""}),
]:
    mcp(label, None, "tools/list", headers={"authorization": f"Bearer {access_token('emp-alice', **claims)}"})
mcp(
    "token signed with another secret",
    None,
    "tools/list",
    headers={"authorization": "Bearer " + jwt.encode(
        {"sub": "emp-alice", "iss": ISSUER, "aud": f"{ISSUER}{MCP}", "iat": JAN_2026, "exp": YEAR_2100},
        "some-other-secret-of-sufficient-length-0000",
        algorithm="HS256",
    )},
)
mcp("token for an unknown employee", "emp-nobody", "tools/list")
mcp("token for a suspended employee", "emp-sam", "tools/list")
mcp("token for a terminated employee", "emp-tess", "tools/list")
bearer = {"authorization": f"Bearer {access_token('emp-alice')}"}
case("mcp get", "GET", MCP, headers={**JSON_RPC, **bearer})
case("mcp delete", "DELETE", MCP, headers={**JSON_RPC, **bearer})
case("mcp with trailing slash", "POST", f"{MCP}/", headers={**JSON_RPC, **bearer}, body=tools_list)
case("mcp text body", "POST", MCP, headers={**JSON_RPC, **bearer, "content-type": "text/plain"}, body=tools_list)
case("mcp json only accept", "POST", MCP, headers={**JSON_RPC, **bearer, "accept": "application/json"}, body=tools_list)
case("mcp no accept", "POST", MCP, headers={"content-type": "application/json", **bearer}, body=tools_list)
case("mcp body not json", "POST", MCP, headers={**JSON_RPC, **bearer}, body="{not json")
mcp("unsupported protocol version", "emp-alice", "tools/list", headers={"mcp-protocol-version": "2026-07-28"})
mcp("supported protocol version", "emp-alice", "tools/list", headers={"mcp-protocol-version": "2025-06-18"})
mcp(
    "initialize",
    "emp-alice",
    "initialize",
    {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "recording", "version": "1"}},
)
case(
    "initialized notification",
    "POST",
    MCP,
    headers={**JSON_RPC, **bearer},
    body=json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}),
)
mcp("ping", "emp-alice", "ping")
mcp("tools list", "emp-alice", "tools/list")
mcp("string request id", "emp-alice", "tools/list", rpc_id="req-1")
mcp("unknown method", "emp-alice", "resources/list")
tool("unknown tool", "emp-alice", "nope", {})
mcp("lowercase bearer scheme", None, "tools/list", headers={"authorization": f"  bearer {access_token('emp-alice')}"})

# --- routing extras ----------------------------------------------------------------------------
case("token get", "GET", "/token")
case("token with trailing slash", "POST", "/token/", headers={"content-type": "application/x-www-form-urlencoded"}, body="grant_type=refresh_token")
case("admin employees put", "PUT", "/admin/employees", headers=cookie("hr"))

# --- OAuth: dynamic client registration --------------------------------------------------------
REG = {"redirect_uris": ["https://app.example.test/cb"]}


def register(label: str, payload=None, raw: str | None = None):
    body = raw if raw is not None else json.dumps(payload)
    case(label, "POST", "/register", headers={"content-type": "application/json"}, body=body)


register("register public client", {"redirect_uris": ["http://127.0.0.1/callback"], "client_name": "Recorded DCR"})
register(
    "register confidential client",
    {**REG, "token_endpoint_auth_method": "client_secret_post", "grant_types": ["authorization_code"]},
)
register(
    "register loopback with port and ipv6",
    {"redirect_uris": ["http://localhost:8080/cb", "http://[::1]/cb"], "token_endpoint_auth_method": "client_secret_basic"},
)
register("register body not json", raw="{")
register("register body not object", raw="[]")
register("register without redirect uris", {})
register("register empty redirect uris", {"redirect_uris": []})
register("register redirect uri not a string", {"redirect_uris": [1]})
register("register redirect uri with fragment", {"redirect_uris": ["https://app.example.test/cb#x"]})
register("register plain http redirect", {"redirect_uris": ["http://app.example.test/cb"]})
register("register unsupported auth method", {**REG, "token_endpoint_auth_method": "client_secret_jwt"})
register("register null auth method", {**REG, "token_endpoint_auth_method": None})
register("register implicit grant", {**REG, "grant_types": ["implicit"]})
register("register token response type", {**REG, "response_types": ["token"]})
register("register numeric client name", {**REG, "client_name": 5})

# --- OAuth: /authorize and /login in Google mode (ADR-021) -------------------------------------
VERIFIER = "rec-verifier-0123456789-abcdefghijklmnopqrstuvwxyz"  # fixtures.sql challenge
CHALLENGE = base64.urlsafe_b64encode(hashlib.sha256(VERIFIER.encode()).digest()).rstrip(b"=").decode()
AUTHZ = {
    "client_id": "rec-public-client",
    "redirect_uri": "http://127.0.0.1:41000/callback",
    "response_type": "code",
    "code_challenge": CHALLENGE,
    "code_challenge_method": "S256",
    "state": "client-state-2",
}


def authorize(label: str, method: str = "GET", **changes):
    params = {k: v for k, v in {**AUTHZ, **changes}.items() if v is not None}
    case(label, method, "/authorize?" + urlencode(params))


authorize("authorize", scope="mcp:employee", resource=f"{ISSUER}{MCP}")
authorize("authorize head", method="HEAD")
authorize("authorize with issuer as resource and blank scope", resource=f"{ISSUER}/", scope="  ")
authorize("authorize without client", client_id=None)
authorize("authorize unknown client", client_id="no-such-client")
authorize("authorize redirect not registered", redirect_uri="https://client.example.test/other")
authorize("authorize loopback on another host", redirect_uri="http://localhost:41000/callback")
authorize("authorize registered https redirect without state", redirect_uri="https://client.example.test/cb", state=None)
authorize("authorize token response type", response_type="token")
authorize("authorize plain pkce", code_challenge_method="plain")
authorize("authorize short challenge", code_challenge=CHALLENGE[:42])
authorize("authorize other resource", resource="http://elsewhere.test/mcp/employee")
authorize(
    "authorize cached cimd client",
    client_id="https://client.example.test/oauth/client.json",
    redirect_uri="https://client.example.test/cb",
)
authorize(
    "authorize unresolvable cimd client",
    client_id="https://new.example.test/oauth/client.json",
    redirect_uri="https://new.example.test/cb",
)
authorize(
    "authorize loopback cimd client",
    client_id="https://127.0.0.1/oauth/client.json",
    redirect_uri="https://127.0.0.1/cb",
)
authorize("authorize cimd url without path", client_id="https://client.example.test/")
case("login", "GET", "/login")
case("login with next", "GET", "/login?next=/admin")
case("login with repeated next", "GET", "/login?next=/a&next=/admin/audit")
case("login with protocol relative next", "GET", "/login?" + urlencode({"next": "//evil.example.test/x"}))
case("login with absolute next", "GET", "/login?" + urlencode({"next": "https://evil.example.test/"}))
form("dev authorize in google mode", "/dev/authorize", {"state": "x", "employee_id": "emp-alice"})
form("dev login in google mode", "/dev/login", {"employee_id": "emp-alice", "next": "/"})

# --- OAuth: the Google callback, answered by the sink's canned token (ADR-021) -----------------


def google_callback(label: str, **params):
    case(label, "GET", "/oauth/google/callback?" + urlencode(params))


google_callback("google callback cancelled", error="access_denied", state="rec-state-browser")
google_callback("google callback without code", state="rec-state-browser")
google_callback("google callback unknown state", state="no-such-state", code="rec-google-code")
google_callback("google callback expired state", state="rec-state-expired", code="rec-google-code")
google_callback("google callback nonce mismatch", state="rec-state-nonce", code="rec-google-code")
google_callback("google sign in", state="rec-state-browser", code="rec-google-code")
google_callback("google sign in state reused", state="rec-state-browser", code="rec-google-code")
google_callback("google mcp authorization", state="rec-state-mcp", code="rec-google-code")

# --- OAuth: /token, authorization code grant --------------------------------------------------
CODE_REDIRECT = "http://127.0.0.1:33418/callback"
CLIENT_REDIRECT = "https://client.example.test/cb"
JWT_BEARER = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
KEYS_CLIENT = "https://keys.example.invalid/oauth/client.json"
NOKEYS_CLIENT = "https://nokeys.example.test/oauth/client.json"


def code_grant(label: str, code: str, *, client_id="rec-public-client", headers=None, **extra):
    fields = {"grant_type": "authorization_code", "code": code, "redirect_uri": CODE_REDIRECT, "code_verifier": VERIFIER}
    if client_id is not None:
        fields["client_id"] = client_id
    fields.update(extra)
    form(label, "/token", fields, headers)


def assertion(client_id: str) -> str:
    claims = {"iss": client_id, "sub": client_id, "aud": f"{ISSUER}/token", "exp": YEAR_2100}
    return jwt.encode(claims, "recording-assertion-key-000000000000", algorithm="HS256")


form("token without grant type", "/token", {"code": "rec-code-valid"})
form("token password grant", "/token", {"grant_type": "password", "username": "alice", "password": "x"})
code_grant("token code without verifier", "rec-code-valid", code_verifier="")
code_grant("token code without client", "rec-code-valid", client_id=None)
code_grant("token code unknown client", "rec-code-valid", client_id="no-such-client")
code_grant("token unknown code", "rec-code-nope")
code_grant("token used code", "rec-code-used")
code_grant("token expired code", "rec-code-expired")
code_grant("token wrong verifier", "rec-code-pkce", code_verifier="rec-verifier-9876543210-abcdefghijklmnopqrstuvwxyz")
code_grant("token verifier with bad characters", "rec-code-pkce", code_verifier=VERIFIER + "!")
code_grant("token verifier with trailing newline", "rec-code-pkce", code_verifier=VERIFIER + "\n")
code_grant("token redirect on another port", "rec-code-pkce", redirect_uri="http://127.0.0.1:33419/callback")
code_grant("token code of another client", "rec-code-pkce", client_id="rec-secret-client", client_secret="rec-client-secret")
code_grant("token code exchange", "rec-code-valid")
code_grant("token code replay", "rec-code-valid")
case(
    "token code exchange as json",
    "POST",
    "/token",
    headers={"content-type": "application/json"},
    body=json.dumps({
        "grant_type": "authorization_code",
        "code": "rec-code-json",
        "redirect_uri": CODE_REDIRECT,
        "code_verifier": VERIFIER,
        "client_id": "rec-public-client",
    }),
)
case("token malformed json", "POST", "/token", headers={"content-type": "application/json"}, body="{")
code_grant("token secret client without secret", "rec-code-secret", client_id="rec-secret-client", redirect_uri=CLIENT_REDIRECT)
code_grant(
    "token secret client wrong secret",
    "rec-code-secret",
    client_id="rec-secret-client",
    client_secret="wrong",
    redirect_uri=CLIENT_REDIRECT,
)
code_grant(
    "token secret client",
    "rec-code-secret",
    client_id="rec-secret-client",
    client_secret="rec-client-secret",
    redirect_uri=CLIENT_REDIRECT,
)
code_grant(
    "token basic header not base64",
    "rec-code-basic",
    client_id=None,
    redirect_uri=CLIENT_REDIRECT,
    headers={"authorization": "Basic %%%"},
)
code_grant(
    "token basic client",
    "rec-code-basic",
    client_id=None,
    redirect_uri=CLIENT_REDIRECT,
    headers={"authorization": "Basic " + base64.b64encode(b"rec-basic-client:rec-basic-secret").decode()},
)
code_grant("token suspended employee", "rec-code-sam")
code_grant("token suspended employee again", "rec-code-sam")
code_grant(
    "token key client with unresolvable keys",
    "rec-code-nope",
    client_id=KEYS_CLIENT,
    redirect_uri="https://keys.example.invalid/cb",
    client_assertion_type=JWT_BEARER,
    client_assertion=assertion(KEYS_CLIENT),
)
code_grant("token key client without assertion", "rec-code-nope", client_id=KEYS_CLIENT, redirect_uri="https://keys.example.invalid/cb")
code_grant(
    "token key client without keys",
    "rec-code-nope",
    client_id=NOKEYS_CLIENT,
    redirect_uri="https://nokeys.example.test/cb",
    client_assertion_type=JWT_BEARER,
    client_assertion=assertion(NOKEYS_CLIENT),
)
code_grant(
    "token client from assertion subject",
    "rec-code-nope",
    client_id=None,
    client_assertion_type=JWT_BEARER,
    client_assertion=assertion("rec-public-client"),
)

# --- OAuth: /token, refresh grant -------------------------------------------------------------


def refresh(label: str, token: str, client_id: str = "rec-public-client", **extra):
    form(label, "/token", {"grant_type": "refresh_token", "refresh_token": token, "client_id": client_id, **extra})


refresh("refresh without token", "")
refresh("refresh unknown token", "rec-refresh-nope")
refresh("refresh token of another client", "rec-refresh-valid", client_id="rec-secret-client", client_secret="rec-client-secret")
refresh("refresh", "rec-refresh-valid")
refresh("refresh token reused", "rec-refresh-valid")
refresh("refresh rotated token reused", "rec-refresh-used")
refresh("refresh revoked successor", "rec-refresh-next")
refresh("refresh expired token", "rec-refresh-expired")
refresh("refresh suspended employee", "rec-refresh-sam")
refresh("refresh secret client", "rec-refresh-secret", client_id="rec-secret-client", client_secret="rec-client-secret")

# --- browser session, index and logout --------------------------------------------------------
case("session without cookie", "GET", "/auth/session")
case("session", "GET", "/auth/session", headers=cookie("alice"))
case("session expired", "GET", "/auth/session", headers=cookie("expired"))
case("session revoked", "GET", "/auth/session", headers=cookie("revoked"))
case("session unknown cookie", "GET", "/auth/session", headers={"cookie": "hr_session=nope"})
case("session suspended employee", "GET", "/auth/session", headers=cookie("sam"))
case("index signed in", "GET", "/", headers=cookie("alice"))
case("index signed in as hr", "GET", "/", headers=cookie("hr"))
case("index with expired session", "GET", "/", headers=cookie("expired"))
case("logout", "POST", "/logout", headers=cookie("logout"))
case("session after logout", "GET", "/auth/session", headers=cookie("logout"))
case("logout without cookie", "POST", "/logout")

# --- MCP tools: balances (ADR-014 lax coercions included) -------------------------------------
ALICE, BOB, CEO, MGR_A, MGR_B = "emp-alice", "emp-bob", "emp-ceo", "emp-mgr-a", "emp-mgr-b"
P01, P02, P03, P04, P05, P06, P07, P08, P09 = (u(f"{i:03d}") for i in range(1, 10))
R01, R02, R03, R04, R05, R06, R07, R08, R09, R10, R11, R12, R13, R14 = (u(f"10{c}") for c in "123456789abcde")


def balance(label: str, who: str, args: dict, **kw):
    tool(label, who, "get_leave_balance", args, **kw)


balance("balance", ALICE, {"year": 2026})
balance("balance year as string", ALICE, {"year": "2026"})
balance("balance year as float", ALICE, {"year": 2026.0})
balance("balance year as bool", ALICE, {"year": True})
balance("balance other year", ALICE, {"year": 2025})
balance("balance huge year", ALICE, {"year": 10**20})
balance("balance year not a number", ALICE, {"year": "abc"})
balance("balance year null", ALICE, {"year": None})
balance("balance without year", ALICE, {})
balance("balance forwarded ip", ALICE, {"year": 2026}, headers={"x-forwarded-for": "203.0.113.9, 10.0.0.1"})
balance("balance forwarded ipv6", ALICE, {"year": 2026}, headers={"x-forwarded-for": "2001:db8::1"})
balance("balance forwarded garbage", ALICE, {"year": 2026}, headers={"x-forwarded-for": "not-an-ip"})

# --- MCP tools: preview ------------------------------------------------------------------------


def preview(label: str, who: str, leave_type, start: str, end: str | None = None, **extra):
    args = {"leave_type": leave_type, "start_date": start, "end_date": end or start, **extra}
    tool(label, who, "preview_leave_request", args)


preview("preview", ALICE, "ANNUAL", "2026-04-13", "2026-04-14")
preview("preview by display name", ALICE, "annual leave", "2026-04-20")
preview("preview by chat label", ALICE, "Leave", "2026-04-20")
preview("preview blank leave type", ALICE, "   ", "2026-04-20")
preview("preview leave type with control padding", ALICE, "\x1fANNUAL\x1c", "2026-04-20")
preview("preview unknown leave type", ALICE, " Gardening ", "2026-04-20")
preview("preview loose date", ALICE, "ANNUAL", "2026-4-20")
preview("preview impossible date", ALICE, "ANNUAL", "2026-02-30")
preview("preview fullwidth digits", ALICE, "ANNUAL", "２０２６-０４-２０")
preview("preview date with newline", ALICE, "ANNUAL", "2026-04-20\n")
preview("preview bad end date", ALICE, "ANNUAL", "2026-04-20", "2026-04-31")
preview("preview end before start", ALICE, "ANNUAL", "2026-04-21", "2026-04-20")
preview("preview across years", ALICE, "ANNUAL", "2026-12-30", "2027-01-04")
preview("preview half day over two days", ALICE, "ANNUAL", "2026-04-20", "2026-04-21", half_day=True)
preview("preview weekend", ALICE, "ANNUAL", "2026-03-07", "2026-03-08")
preview("preview half day on weekend", ALICE, "ANNUAL", "2026-03-07", half_day=True)
preview("preview half day as yes", ALICE, "ANNUAL", "2026-05-05", half_day="yes")
preview("preview half day as maybe", ALICE, "ANNUAL", "2026-05-05", half_day="maybe")
preview("preview half day as two", ALICE, "ANNUAL", "2026-05-05", half_day=2)
preview("preview overlapping own request", ALICE, "ANNUAL", "2026-01-13")
preview("preview without balance row", ALICE, "ANNUAL", "2027-01-05")
preview("preview over balance", ALICE, "UNPAID", "2026-06-01", "2026-07-13")
preview("preview with approved teammate", ALICE, "ANNUAL", "2026-02-03")
preview("preview document type", ALICE, "SICK", "2026-04-22")
preview("preview without manager", CEO, "ANNUAL", "2026-04-22")
preview("preview leave type not a string", ALICE, 5, "2026-04-20")
tool("preview without dates", ALICE, "preview_leave_request", {"leave_type": "ANNUAL"})

# --- MCP tools: submit (fixture previews P01-P09) ---------------------------------------------


def submit(label: str, who: str, preview_id, **extra):
    tool(label, who, "submit_leave_request", {"preview_id": preview_id, **extra})


submit("submit", ALICE, P01, reason="  Spring break  ")
submit("submit replay", ALICE, P01, reason="ignored")
submit("submit uppercase preview id", ALICE, P01.upper())
submit("submit braced preview id", ALICE, "{" + P01 + "}")
submit("submit urn preview id", ALICE, "urn:uuid:" + P01)
submit("submit preview id without hyphens", ALICE, P01.replace("-", ""))
submit("submit used preview of another employee", BOB, P01)
submit("submit overlapping preview", ALICE, P05)
submit("submit expired preview", ALICE, P02)
submit("submit preview of another employee", ALICE, P03)
submit("submit after holiday change", ALICE, P06)
submit("submit document type", ALICE, P04, reason="\x1fClinic visit\x1f")
submit("submit without manager", CEO, P07)
submit("submit half day", ALICE, P08)
submit("submit over balance", ALICE, P09)
submit("submit bad preview id", ALICE, "not-a-uuid")
submit("submit unknown preview", ALICE, u("099"))
submit("submit preview id not a string", ALICE, 123)

# --- MCP tools: own requests, cancel, payslips -------------------------------------------------


def my_requests(label: str, who: str, year=2026, **extra):
    tool(label, who, "list_my_leave_requests", {"year": year, **extra})


my_requests("my requests", ALICE)
my_requests("my approved requests", ALICE, status=" approved ")
my_requests("my requests bad status", ALICE, status="bogus")
my_requests("my requests empty status", ALICE, status="")
my_requests("my requests status not a string", ALICE, status=5)
my_requests("my requests other year", ALICE, year=2025)


def cancel(label: str, who: str, request_id: str, **extra):
    tool(label, who, "cancel_leave_request", {"request_id": request_id, **extra})


cancel("cancel", BOB, R05, reason="Not needed")
cancel("cancel again", BOB, R05)
cancel("cancel approved request", BOB, R04)
cancel("cancel request of another employee", BOB, R01)
cancel("cancel bad request id", BOB, "nope")
cancel("cancel unknown request", BOB, u("199"))
tool("payslips", ALICE, "list_payslips", {"year": 2026})
tool("payslips of another employee", BOB, "list_payslips", {"year": 2026})
tool("payslips other year", ALICE, "list_payslips", {"year": 2025})

# --- MCP tools: manager decisions --------------------------------------------------------------
tool("team pending", MGR_A, "list_pending_team_leave", {})
tool("team pending other manager", MGR_B, "list_pending_team_leave", {})
tool("team pending not a manager", ALICE, "list_pending_team_leave", {})


def approve(label: str, who: str, request_id: str, **extra):
    tool(label, who, "approve_leave_request", {"request_id": request_id, **extra})


def reject(label: str, who: str, request_id: str, reason):
    tool(label, who, "reject_leave_request", {"request_id": request_id, "rejection_reason": reason})


approve("approve", MGR_A, R01, comment="  Enjoy  ")
approve("approve again", MGR_A, R01)
approve("approve request awaiting document", MGR_A, R03)
approve("approve request of another team", MGR_A, R06)
approve("approve as its manager", MGR_B, R06)
approve("approve own request", ALICE, R02)
approve("approve request without manager", MGR_A, R07)
approve("approve request of suspended employee", MGR_A, R13)
approve("approve bad request id", MGR_A, "R01")
reject("reject", MGR_A, R02, "Busy week")
reject("reject again", MGR_A, R02, "Busy week")
reject("reject without reason", MGR_A, R12, "  ")
reject("reject reason null", MGR_A, R12, None)
reject("reject bad request id", MGR_A, "nope", "x")
reject("reject request of another team", MGR_B, R12, "x")

# --- browser routes: payslip download and document upload -------------------------------------
HTML = {"accept": "text/html"}
case("payslip", "GET", "/payslips/2026-11", headers=cookie("alice"))
case("payslip head", "HEAD", "/payslips/2026-10", headers=cookie("alice"))
case("payslip file missing", "GET", "/payslips/2026-09", headers=cookie("alice"))
case("payslip not found", "GET", "/payslips/2025-01", headers=cookie("alice"))
case("payslip of another employee", "GET", "/payslips/2026-10", headers=cookie("bob"))
case("payslip signed out browser", "GET", "/payslips/2026-11", headers=HTML)
case("payslip signed out", "GET", "/payslips/2026-11")
case("payslip expired session", "GET", "/payslips/2026-11", headers={**HTML, **cookie("expired")})
case("payslip suspended employee", "GET", "/payslips/2026-11", headers=cookie("sam"))
case("document page", "GET", f"/leave/{R03}/document", headers=cookie("alice"))
case("document page uppercase id", "GET", f"/leave/{R03.upper()}/document", headers=cookie("alice"))
case("document page not required", "GET", f"/leave/{R11}/document", headers=cookie("alice"))
case("document page of another employee", "GET", f"/leave/{R04}/document", headers=cookie("alice"))
case("document page bad id", "GET", "/leave/nope/document", headers=cookie("alice"))
case("document page signed out browser", "GET", f"/leave/{R03}/document", headers=HTML)


def upload_doc(label: str, who: str, segment: str, data: bytes, *, csrf=None, accept=None, name="doc.pdf"):
    fields = {"csrf_token": upload_csrf(who, segment) if csrf is None else csrf} if csrf != "" else {}
    headers = cookie(who) if who else {}
    if accept:
        headers = {**headers, "accept": accept}
    upload(label, f"/leave/{segment}/document", fields, {"file": (name, "application/octet-stream", data)}, headers)


upload_doc("document upload wrong csrf", "alice", R14, pdf("doc"), csrf="0" * 64)
upload_doc("document upload without csrf", "alice", R14, pdf("doc"), csrf="")
upload_doc("document upload by another employee", "bob", R14, pdf("doc"))
upload_doc("document upload empty file", "alice", R14, b"")
upload_doc("document upload unsupported file", "alice", R14, b"hello", name="doc.pdf")
upload_doc("document upload bad id", "alice", "nope", pdf("doc"))
upload_doc("document upload signed out", "", R14, pdf("doc"), csrf="0" * 64)
case(
    "document upload malformed multipart",
    "POST",
    f"/leave/{R14}/document",
    headers={**cookie("alice"), "content-type": "multipart/form-data"},
    body="x",
)
upload_doc(
    "document upload uppercase id",
    "alice",
    R14.upper(),
    b"\x89PNG\r\n\x1a\n" + bytes(8),
    accept="application/json",
    name="scan.png",
)
upload_doc("document upload", "alice", R03, pdf("medical certificate"), accept="text/html")
upload_doc("document upload again", "alice", R03, pdf("medical certificate"), accept="text/html")

# --- admin: dashboard and employees -----------------------------------------------------------
admin_get("admin", "/admin")
admin_get("admin page", "/admin", accept="text/html")
admin_get("admin not an admin", "/admin", who="alice")
case("admin signed out browser", "GET", "/admin", headers=HTML)
case("admin signed out", "GET", "/admin", headers={"accept": "application/json"})
admin_get("admin employees", "/admin/employees")
EMP = {"employee_id": "emp-x", "work_email": "x@acme.test", "full_name": "X", "department": "Ops"}
admin_post(
    "admin create employee",
    "/admin/employees",
    {
        "employee_id": " emp-dina ",
        "work_email": " Dina@ACME.test ",
        "full_name": "Dína Rahim",
        "department": "Finance",
        "reporting_manager_id": "emp-mgr-b",
        "is_hr_admin": False,
    },
)
admin_form(
    "admin create employee by form",
    "/admin/employees",
    {
        "employee_id": "emp-eli",
        "work_email": "eli@acme.test",
        "full_name": "Eli O'Neil <Ops>",
        "department": "Finance",
        "status": "active",
        "is_hr_admin": "yes",
    },
)
admin_get("admin employees page", "/admin/employees", accept="text/html")
admin_post("admin employee missing fields", "/admin/employees", {"employee_id": "emp-x"})
admin_post("admin employee bad status", "/admin/employees", {**EMP, "status": "RETIRED"})
admin_post("admin employee own manager", "/admin/employees", {**EMP, "reporting_manager_id": "emp-x"})
admin_post("admin employee unknown manager", "/admin/employees", {**EMP, "reporting_manager_id": "emp-nobody"})
admin_post("admin employee duplicate email", "/admin/employees", {**EMP, "work_email": "ALICE@acme.test"})
admin_post("admin employee without csrf", "/admin/employees", EMP, csrf="")
admin_post("admin employee wrong csrf", "/admin/employees", EMP, csrf="0" * 64)
admin_post("admin employee as non admin", "/admin/employees", EMP, who="alice")
case(
    "admin employee malformed json",
    "POST",
    "/admin/employees",
    headers={"content-type": "application/json", "accept": "application/json", "x-csrf-token": admin_csrf("hr"), **cookie("hr")},
    body="{",
)
admin_post("admin employee json not an object", "/admin/employees", [1])
admin_post("admin employee status", "/admin/employees/emp-eli/status", {"status": " suspended "})
admin_post("admin employee status invalid", "/admin/employees/emp-eli/status", {"status": "GONE"})
admin_post("admin employee status unknown employee", "/admin/employees/emp-nobody/status", {"status": "ACTIVE"})

# --- admin: leave types and balances ----------------------------------------------------------
admin_get("admin leave types", "/admin/leave-types")
admin_post(
    "admin create leave type",
    "/admin/leave-types",
    {"code": " study ", "display_name": "Study Leave", "chat_label": "Leave", "requires_document": "on"},
)
admin_form("admin update leave type by form", "/admin/leave-types", {"code": "STUDY", "display_name": "Study Leave", "chat_label": "Leave"})
admin_post("admin leave type missing fields", "/admin/leave-types", {"code": "X"})
admin_get("admin leave types page", "/admin/leave-types", accept="text/html")
admin_get("admin balances for year", "/admin/balances?year=2026")
admin_get("admin balances bad year ignored", "/admin/balances?year=abc")
admin_get("admin balances superscript year", "/admin/balances?year=%C2%B2")
BAL = {"employee_id": "emp-carol", "leave_type": "UNPAID", "year": 2027, "entitled_days": "10"}
admin_post("admin set balance", "/admin/balances", {**BAL, "leave_type": "unpaid"})
admin_post("admin update balance", "/admin/balances", {**BAL, "employee_id": "emp-alice", "leave_type": "ANNUAL", "year": "2026", "entitled_days": "20", "used_days": ""})
admin_form("admin set balance by form", "/admin/balances", {**BAL, "employee_id": "emp-bob", "year": "２０２７", "entitled_days": " 1_0 ", "used_days": "2.5"})
admin_post("admin balance year not a number", "/admin/balances", {**BAL, "year": "abc"})
admin_post("admin balance negative", "/admin/balances", {**BAL, "entitled_days": "-1"})
admin_post("admin balance too large", "/admin/balances", {**BAL, "entitled_days": "10000"})
admin_post("admin balance quarter day", "/admin/balances", {**BAL, "entitled_days": "1.25"})
admin_post("admin balance nan", "/admin/balances", {**BAL, "entitled_days": "NaN"})
admin_post("admin balance used days not a number", "/admin/balances", {**BAL, "used_days": "x"})
admin_post("admin balance unknown employee", "/admin/balances", {**BAL, "employee_id": "emp-nobody"})
admin_post("admin balance unknown leave type", "/admin/balances", {**BAL, "leave_type": "nope"})
admin_get("admin balances page", "/admin/balances?year=2027", accept="text/html")


def import_csv(label: str, text: str):
    upload(
        label,
        "/admin/balances/import-csv",
        {"csrf_token": admin_csrf("hr")},
        {"file": ("balances.csv", "text/csv", text.encode())},
        {"accept": "application/json", **cookie("hr")},
    )


HEADER = "employee_id,leave_type,year,entitled_days,used_days\n"
import_csv("admin import balances", HEADER + "emp-alice,annual,2027,20.5,1.5\nemp-bob,ANNUAL,2027,18,\n")
admin_post(
    "admin import balances as json",
    "/admin/balances/import-csv",
    {"csv_text": "\ufeffemployee_id,leave_type,year,entitled_days\r\nemp-carol,ANNUAL,2027,18\r\n\r\n"},
)
import_csv("admin import bad header", "employee_id,leave_type,entitled_days\nemp-alice,ANNUAL,10\n")
admin_post("admin import header only", "/admin/balances/import-csv", {"csv_text": HEADER})
import_csv(
    "admin import with errors",
    HEADER
    + "emp-alice,ANNUAL,1999,10,\nemp-alice,ANNUAL,2027,10.25,\nemp-alice,ANNUAL,2027,5,6\n"
    + ",ANNUAL,2027,5,\nemp-nobody,ANNUAL,2027,5,\nemp-alice,ANNUAL,20x7,5,\n",
)
case(
    "admin import malformed multipart",
    "POST",
    "/admin/balances/import-csv",
    headers={**cookie("hr"), "content-type": "multipart/form-data", "accept": "application/json"},
    body="x",
)

# --- admin: holidays ---------------------------------------------------------------------------
admin_get("admin holidays", "/admin/holidays")
admin_post("admin add holiday", "/admin/holidays", {"date": "2026-10-20", "name": " Deepavali "})
admin_form("admin rename holiday by form", "/admin/holidays", {"date": "2026-12-25", "name": "Christmas"})
admin_post("admin holiday loose date", "/admin/holidays", {"date": "2026/10/20", "name": "x"})
admin_post("admin holiday impossible date", "/admin/holidays", {"date": "2026-02-30", "name": "x"})
admin_post("admin holiday without name", "/admin/holidays", {"date": "2026-10-21", "name": "  "})
admin_get("admin holidays page", "/admin/holidays", accept="text/html")
admin_post("admin delete holiday", "/admin/holidays/2026-10-20/delete", {})
admin_post("admin delete missing holiday", "/admin/holidays/2026-10-22/delete", {})
admin_post("admin delete holiday bad date", "/admin/holidays/2026-10-32/delete", {})

# --- admin: leave requests ---------------------------------------------------------------------
admin_get("admin leave requests", "/admin/leave-requests")
admin_get("admin pending leave requests", "/admin/leave-requests?status=%20pending_approval%20&year=2026")
admin_get("admin leave requests bad status", "/admin/leave-requests?status=bogus")
admin_post("admin decide", f"/admin/leave-requests/{R07}/decide", {"decision": " approved ", "note": "Approved by HR"})
admin_post("admin decide again", f"/admin/leave-requests/{R07}/decide", {"decision": "APPROVED"})
admin_post("admin decide bad decision", f"/admin/leave-requests/{R07}/decide", {"decision": "MAYBE"})
admin_post("admin reject without note", f"/admin/leave-requests/{R07}/decide", {"decision": "REJECTED", "note": " "})
admin_post("admin decide request with manager", f"/admin/leave-requests/{R12}/decide", {"decision": "APPROVED"})
admin_post("admin decide bad request id", "/admin/leave-requests/nope/decide", {"decision": "APPROVED"})
admin_post("admin document received", f"/admin/leave-requests/{R08}/document-received", {})
admin_post("admin document received again", f"/admin/leave-requests/{R08}/document-received", {})
admin_post("admin document received unknown request", f"/admin/leave-requests/{u('199')}/document-received", {})
admin_post("admin cancel approved request", f"/admin/leave-requests/{R04}/cancel", {"note": "Business need"})
admin_post("admin cancel again", f"/admin/leave-requests/{R04}/cancel", {})
admin_post("admin cancel rejected request", f"/admin/leave-requests/{R09}/cancel", {})
admin_post("admin cancel bad request id", "/admin/leave-requests/nope/cancel", {})
admin_post("admin adjust", f"/admin/leave-requests/{R11}/adjust", {"new_working_days": "0.5", "note": "Half day only"})
admin_post("admin adjust to zero", f"/admin/leave-requests/{R11}/adjust", {"new_working_days": "0"})
admin_post("admin adjust pending request", f"/admin/leave-requests/{R12}/adjust", {"new_working_days": "1"})
admin_post("admin adjust beyond balance", f"/admin/leave-requests/{R11}/adjust", {"new_working_days": "1000"})
admin_post("admin adjust not a number", f"/admin/leave-requests/{R11}/adjust", {"new_working_days": "x"})
admin_get("admin leave requests page", "/admin/leave-requests", accept="text/html")

# --- admin: payslips ---------------------------------------------------------------------------
admin_get("admin payslips", "/admin/payslips")
admin_get("admin payslips for period", "/admin/payslips?period_id=2026-11")


def payslip_upload(label: str, period: str, pay_date: str, data: bytes):
    upload(
        label,
        "/admin/payslips/bulk-upload",
        {"csrf_token": admin_csrf("hr"), "period_id": period, "pay_date": pay_date},
        {"file": ("payslips.zip", "application/zip", data)},
        {"accept": "application/json", **cookie("hr")},
    )


GOOD_ZIP = zip_bytes([
    ("emp-alice.pdf", pdf("payslip emp-alice 2026-12")),
    ("emp-bob.pdf", pdf("payslip emp-bob 2026-12")),
    ("__MACOSX/._emp-alice.pdf", b"resource fork"),
    (".DS_Store", b"finder"),
])
payslip_upload("admin upload payslips", "2026-12", "2026-12-28", GOOD_ZIP)
payslip_upload(
    "admin upload payslips with unmatched files",
    "2026-12",
    "2026-12-28",
    zip_bytes([("emp-alice.pdf", pdf("a")), ("emp-ghost.pdf", pdf("g")), ("readme.txt", b"hi")]),
)
payslip_upload("admin upload payslips not pdf", "2026-12", "2026-12-28", zip_bytes([("emp-alice.pdf", b"<html>")]))
payslip_upload(
    "admin upload payslips repeated name",
    "2026-12",
    "2026-12-28",
    zip_bytes([("a/emp-alice.pdf", pdf("a")), ("b/emp-alice.pdf", pdf("b"))]),
)
payslip_upload("admin upload payslips only junk", "2026-12", "2026-12-28", zip_bytes([("__MACOSX/._x.pdf", b"x")]))
payslip_upload("admin upload payslips bad period", "2026-13", "2026-12-28", GOOD_ZIP)
payslip_upload("admin upload payslips bad pay date", "2026-12", "2026-12-32", GOOD_ZIP)
payslip_upload("admin upload payslips not a zip", "2026-12", "2026-12-28", pdf("not a zip"))
payslip_upload("admin upload payslips empty file", "2026-12", "2026-12-28", b"")
admin_get("admin payslips page", "/admin/payslips", accept="text/html")

# --- late reads, then a termination ------------------------------------------------------------
balance("balance after changes", ALICE, {"year": 2026})
tool("team pending after decisions", MGR_A, "list_pending_team_leave", {})
my_requests("my requests after changes", ALICE)
case("new payslip", "GET", "/payslips/2026-12", headers=cookie("alice"))
admin_post("admin terminate employee", "/admin/employees/emp-bob/status", {"status": "terminated"})
mcp("terminated employee token", BOB, "tools/list")
case("terminated employee session", "GET", "/auth/session", headers=cookie("bob"))
refresh("terminated employee refresh", "rec-refresh-secret", client_id="rec-secret-client", client_secret="rec-client-secret")

# --- audit last: it shows the latest rows -----------------------------------------------------
admin_get("admin audit", "/admin/audit?limit=25")
admin_get("admin audit page", "/admin/audit?limit=5", accept="text/html")
admin_get("admin audit superscript limit", "/admin/audit?limit=%C2%B2")


if __name__ == "__main__":
    # Extend the original numbered requests. Keep the large bodies out of helper imports.
    unknown = "00000000-0000-0000-0000-000000000000"
    admin_post("admin cancel unknown", f"/admin/leave-requests/{unknown}/cancel", {"note": "Business need"})
    admin_post("admin adjust unknown", f"/admin/leave-requests/{unknown}/adjust", {"new_working_days": "0.5"})
    admin_post("admin reject approved", f"/admin/leave-requests/{R07}/decide", {"decision": "REJECTED", "note": "changed"})
    submit("submit weekend preview", ALICE, u("010"))
    submit("submit without balance", ALICE, u("011"))
    bad_keys = "https://badkeys.example.test/oauth/client.json"
    code_grant(
        "token jwks without host", "rec-code-nope", client_id=bad_keys,
        redirect_uri="https://badkeys.example.test/cb",
        client_assertion_type=JWT_BEARER, client_assertion=assertion(bad_keys),
    )
    payslip_upload("admin zip entry limit", "2026-12", "2026-12-28",
                   zip_bytes([(f"{i}.pdf", b"") for i in range(1001)]))
    ten_mib = 10 * 1024 * 1024
    large_pdf = b"%PDF-" + bytes(ten_mib - 5)
    payslip_upload("admin zip expanded limit", "2026-12", "2026-12-28",
                   zip_bytes([(f"{i}.pdf", large_pdf) for i in range(11)], compression=zipfile.ZIP_DEFLATED))
    # A corrupt member reaches the exception handler without depending on database error text.
    corrupt = GOOD_ZIP.replace(b"%PDF-", b"%BAD-", 1)
    payslip_upload("admin zip bad crc", "2026-12", "2026-12-28", corrupt)
    submit("submit unquoted preview", ALICE, u("012"))
    google_fixtures()
    out = HERE / "inputs.jsonl"
    out.write_text("".join(json.dumps(c, ensure_ascii=False) + "\n" for c in cases), encoding="utf-8")
    print(f"{len(cases)} cases -> {out}")
