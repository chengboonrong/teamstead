"""OAuth 2.1 Authorization Server and Google Workspace SSO (login only).

Implements:
- RFC 9728 Protected Resource Metadata
- RFC 8414 Authorization Server Metadata
- RFC 7591 Dynamic Client Registration (DCR)
- Client ID Metadata Documents (CIMD) with SSRF guards
- OAuth 2.1 Authorization Code + PKCE (S256 required)
- Rotating refresh tokens with reuse detection revoking the entire family chain
- Google Workspace OIDC login (stores ZERO Google tokens)
- Postgres-backed SSO browser sessions sharing Layer 2 live status checks
"""
from __future__ import annotations

import base64
import hashlib
import hmac
import ipaddress
import re
import secrets
import socket
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from typing import Any, Callable, Protocol
from urllib.parse import urlencode, urlparse
from uuid import UUID, uuid4

import httpx
import jwt

from hr_leave_mcp.auth import issue_access_token
from hr_leave_mcp.config import Settings
from hr_leave_mcp.db import Database
from hr_leave_mcp.domain import ForbiddenError, LeaveDomainService, _normalize_ip
from hr_leave_mcp.models import Actor

# \Z, not $: in Python, $ also matches just before a trailing newline.
PKCE_VERIFIER_RE = re.compile(r"^[A-Za-z0-9\-._~]{43,128}\Z")
SUPPORTED_AUTH_METHODS = frozenset(
    {"none", "client_secret_post", "client_secret_basic", "private_key_jwt"}
)
CIMD_AUTH_METHODS = frozenset({"none", "private_key_jwt"})
JWT_BEARER_ASSERTION_TYPE = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
LOOPBACK_HOSTS = frozenset({"localhost", "127.0.0.1", "::1"})
SUPPORTED_GRANT_TYPES = frozenset({"authorization_code", "refresh_token"})
DEFAULT_SCOPE = "mcp:employee"
MAX_CIMD_BYTES = 65_536


class OAuthError(Exception):
    """RFC 6749 / OAuth 2.1 structured error."""

    def __init__(
        self, error: str, description: str, status_code: int = 400
    ) -> None:
        super().__init__(description)
        self.error = error
        self.description = description
        self.status_code = status_code


@dataclass(frozen=True)
class CallbackResult:
    redirect_url: str
    session_cookie: str | None = None


class MetadataFetcher(Protocol):
    """Fetches a Client ID Metadata Document JSON from an HTTPS client_id URL."""

    def fetch_client_metadata(self, client_id_url: str) -> dict[str, Any]: ...


class GoogleOIDCClient(Protocol):
    """Handles Google Workspace OIDC redirect and callback verification.

    Google is called ONLY at login; implementations MUST NOT persist Google tokens.
    """

    def build_authorization_url(
        self, *, state: str, nonce: str, callback_uri: str
    ) -> str: ...

    def verify_callback_code(
        self, *, code: str, expected_nonce: str, callback_uri: str
    ) -> str:
        """Exchange Google code and verify ID token, returning verified email only."""
        ...


def _utc_now() -> datetime:
    return datetime.now(timezone.utc)


def _sha256_hex(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def _verify_pkce_s256(code_verifier: str, code_challenge: str) -> bool:
    if not isinstance(code_verifier, str) or not PKCE_VERIFIER_RE.match(code_verifier):
        return False
    digest = hashlib.sha256(code_verifier.encode("ascii")).digest()
    computed = base64.urlsafe_b64encode(digest).rstrip(b"=").decode("ascii")
    return hmac.compare_digest(computed, code_challenge)


def validate_redirect_uri(uri: str) -> str:
    if not isinstance(uri, str) or not uri.strip():
        raise OAuthError("invalid_redirect_uri", "redirect_uri must be a non-empty URL.")
    parsed = urlparse(uri)
    if parsed.fragment:
        raise OAuthError("invalid_redirect_uri", "redirect_uri must not contain a fragment.")
    if parsed.scheme == "https" and parsed.hostname:
        return uri
    if parsed.scheme == "http" and parsed.hostname in LOOPBACK_HOSTS:
        return uri
    raise OAuthError(
        "invalid_redirect_uri",
        "redirect_uri must use https (or http://localhost / 127.0.0.1 for loopback).",
    )


def redirect_uri_matches(requested: str, registered_uris: list[str]) -> bool:
    """Match redirect_uri strictly, with RFC 8252 Section 7.3 ephemeral port support
    for loopback http://127.0.0.1 / http://[::1] / http://localhost URIs.
    """
    if requested in registered_uris:
        return True
    req = urlparse(requested)
    if req.scheme != "http" or req.hostname not in LOOPBACK_HOSTS or req.fragment:
        return False
    for candidate in registered_uris:
        reg = urlparse(candidate)
        if (
            reg.scheme == "http"
            and reg.hostname == req.hostname
            and reg.port is None
            and reg.path == req.path
            and reg.query == req.query
            and not reg.fragment
        ):
            return True
    return False


def is_cimd_client_id(client_id: str) -> bool:
    """Return True if client_id is a syntactically valid Client ID Metadata Document URL."""
    if not isinstance(client_id, str) or not client_id.startswith("https://"):
        return False
    parsed = urlparse(client_id)
    if parsed.scheme != "https" or not parsed.hostname:
        return False
    if parsed.username or parsed.password or parsed.fragment:
        return False
    if not parsed.path or parsed.path == "/":
        return False
    segments = parsed.path.split("/")
    if any(seg in (".", "..") for seg in segments):
        return False
    return True


def validate_safe_next_url(next_url: str | None) -> str:
    """Allow only relative same-origin paths for browser SSO redirects."""
    if not next_url or not isinstance(next_url, str):
        return "/"
    candidate = next_url.strip()
    if (
        not candidate.startswith("/")
        or candidate.startswith("//")
        or "\\" in candidate
        or "\r" in candidate
        or "\n" in candidate
    ):
        return "/"
    return candidate


# RFC 6598 shared address space. ipaddress does not count it as private, yet cloud
# metadata services such as 100.100.100.200 answer there.
_SHARED_ADDRESS_SPACE = ipaddress.ip_network("100.64.0.0/10")


def _assert_public_hostname(hostname: str) -> None:
    """SSRF guard for CIMD metadata fetches: block loopback/private/link-local IPs."""
    try:
        infos = socket.getaddrinfo(hostname, 443, type=socket.SOCK_STREAM)
    except OSError as exc:
        raise OAuthError(
            "invalid_client", f"Could not resolve CIMD host: {hostname}"
        ) from exc

    for info in infos:
        ip_str = info[4][0]
        ip_obj = ipaddress.ip_address(ip_str)
        if isinstance(ip_obj, ipaddress.IPv6Address) and ip_obj.ipv4_mapped:
            ip_obj = ip_obj.ipv4_mapped  # ::ffff:a.b.c.d connects to a.b.c.d
        if (
            ip_obj.is_private
            or ip_obj.is_loopback
            or ip_obj.is_link_local
            or ip_obj.is_multicast
            or ip_obj.is_reserved
            or ip_obj.is_unspecified
            or ip_obj in _SHARED_ADDRESS_SPACE
        ):
            raise OAuthError(
                "invalid_client",
                "CIMD client_id URL must resolve to a public IP address.",
            )


class HttpMetadataFetcher:
    """Production CIMD fetcher with HTTPS-only, SSRF guard, short timeout, and size cap."""

    def __init__(self, timeout_seconds: float = 3.0) -> None:
        self._timeout = timeout_seconds

    def fetch_client_metadata(self, client_id_url: str) -> dict[str, Any]:
        if not is_cimd_client_id(client_id_url):
            raise OAuthError("invalid_client", "Invalid CIMD client_id URL.")
        parsed = urlparse(client_id_url)
        assert parsed.hostname is not None
        _assert_public_hostname(parsed.hostname)

        try:
            with httpx.Client(timeout=self._timeout, follow_redirects=False) as client:
                resp = client.get(
                    client_id_url, headers={"Accept": "application/json"}
                )
        except httpx.HTTPError as exc:
            raise OAuthError(
                "invalid_client", "Failed to fetch client metadata document."
            ) from exc

        if resp.status_code != 200:
            raise OAuthError(
                "invalid_client",
                f"Client metadata document returned HTTP {resp.status_code}.",
            )
        if len(resp.content) > MAX_CIMD_BYTES:
            raise OAuthError(
                "invalid_client", "Client metadata document exceeds size limit."
            )
        try:
            data = resp.json()
        except ValueError as exc:
            raise OAuthError(
                "invalid_client", "Client metadata document is not valid JSON."
            ) from exc
        if not isinstance(data, dict):
            raise OAuthError(
                "invalid_client", "Client metadata document must be a JSON object."
            )
        return data


class LiveGoogleOIDCClient:
    """Google Workspace OIDC login client. Discards all Google tokens immediately."""

    def __init__(self, settings: Settings, timeout_seconds: float = 5.0) -> None:
        self._settings = settings
        self._timeout = timeout_seconds
        self._jwks_client = jwt.PyJWKClient(settings.google_jwks_uri)

    def build_authorization_url(
        self, *, state: str, nonce: str, callback_uri: str
    ) -> str:
        if not self._settings.google_client_id:
            raise OAuthError(
                "server_error",
                "Google OIDC is not configured (GOOGLE_CLIENT_ID missing).",
                status_code=503,
            )
        params: dict[str, str] = {
            "client_id": self._settings.google_client_id,
            "redirect_uri": callback_uri,
            "response_type": "code",
            "scope": "openid email",
            "state": state,
            "nonce": nonce,
            "prompt": "select_account",
        }
        if self._settings.google_workspace_domain:
            params["hd"] = self._settings.google_workspace_domain
        return f"{self._settings.google_authorization_endpoint}?{urlencode(params)}"

    def verify_callback_code(
        self, *, code: str, expected_nonce: str, callback_uri: str
    ) -> str:
        if not self._settings.google_client_id or not self._settings.google_client_secret:
            raise OAuthError(
                "server_error",
                "Google OIDC credentials are not configured.",
                status_code=503,
            )

        try:
            with httpx.Client(timeout=self._timeout) as client:
                token_resp = client.post(
                    self._settings.google_token_endpoint,
                    data={
                        "code": code,
                        "client_id": self._settings.google_client_id,
                        "client_secret": self._settings.google_client_secret,
                        "redirect_uri": callback_uri,
                        "grant_type": "authorization_code",
                    },
                )
        except httpx.HTTPError as exc:
            raise OAuthError(
                "access_denied", "Google token exchange failed.", status_code=502
            ) from exc

        if token_resp.status_code != 200:
            raise OAuthError(
                "access_denied", "Google rejected the authorization code.", status_code=401
            )

        id_token = token_resp.json().get("id_token")
        if not isinstance(id_token, str) or not id_token:
            raise OAuthError(
                "access_denied", "Google response missing id_token.", status_code=401
            )

        try:
            signing_key = self._jwks_client.get_signing_key_from_jwt(id_token)
            claims = jwt.decode(
                id_token,
                signing_key.key,
                algorithms=["RS256"],
                audience=self._settings.google_client_id,
                options={"require": ["iss", "aud", "exp", "sub", "email", "nonce"]},
            )
        except jwt.PyJWTError as exc:
            raise OAuthError(
                "access_denied", "Google ID token verification failed.", status_code=401
            ) from exc

        if claims.get("iss") not in ("https://accounts.google.com", "accounts.google.com"):
            raise OAuthError("access_denied", "Invalid Google token issuer.", status_code=401)
        if not hmac.compare_digest(str(claims.get("nonce", "")), expected_nonce):
            raise OAuthError("access_denied", "Google OIDC nonce mismatch.", status_code=401)
        if claims.get("email_verified") is not True:
            raise OAuthError("access_denied", "Google email is not verified.", status_code=403)
        if (
            self._settings.google_workspace_domain
            and claims.get("hd") != self._settings.google_workspace_domain
        ):
            raise OAuthError(
                "access_denied",
                "Account does not belong to the required Google Workspace domain.",
                status_code=403,
            )

        email = str(claims["email"]).strip().lower()
        # Google tokens are intentionally discarded here and NEVER stored.
        return email


class OAuthService:
    """Postgres-backed OAuth 2.1 Authorization Server and SSO session manager."""

    def __init__(
        self,
        db: Database,
        domain: LeaveDomainService,
        settings: Settings,
        *,
        google_oidc: GoogleOIDCClient | None = None,
        metadata_fetcher: MetadataFetcher | None = None,
        clock: Callable[[], datetime] = _utc_now,
    ) -> None:
        self._db = db
        self._domain = domain
        self._settings = settings
        self._google_oidc: GoogleOIDCClient = google_oidc or LiveGoogleOIDCClient(settings)
        self._metadata_fetcher: MetadataFetcher = metadata_fetcher or HttpMetadataFetcher()
        self._clock = clock

    # ------------------------------------------------------------------
    # Discovery metadata (RFC 9728 + RFC 8414)
    # ------------------------------------------------------------------

    def protected_resource_metadata(self) -> dict[str, Any]:
        return {
            "resource": self._settings.mcp_resource_url,
            "authorization_servers": [self._settings.public_issuer],
            "bearer_methods_supported": ["header"],
            "scopes_supported": [DEFAULT_SCOPE],
        }

    def authorization_server_metadata(self) -> dict[str, Any]:
        issuer = self._settings.public_issuer
        return {
            "issuer": issuer,
            "authorization_endpoint": f"{issuer}/authorize",
            "token_endpoint": f"{issuer}/token",
            "registration_endpoint": f"{issuer}/register",
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": [
                "none",
                "client_secret_post",
                "client_secret_basic",
                "private_key_jwt",
            ],
            "token_endpoint_auth_signing_alg_values_supported": ["RS256", "ES256"],
            "scopes_supported": [DEFAULT_SCOPE],
            "client_id_metadata_document_supported": True,
        }

    # ------------------------------------------------------------------
    # Audit helper
    # ------------------------------------------------------------------

    def _audit(
        self,
        *,
        source: str,
        action_name: str,
        actor_employee_id: str | None,
        actor_email: str | None,
        client_ip: str | None,
        target_record_id: str | None,
        outcome: str,
    ) -> None:
        with self._db.connection() as conn:
            with conn.transaction():
                conn.execute(
                    """
                    INSERT INTO audit_log (
                      source, action_name, actor_employee_id, actor_email,
                      client_ip, target_record_id, outcome
                    )
                    VALUES (%s, %s, %s, %s, %s::inet, %s, %s)
                    """,
                    (
                        source,
                        action_name,
                        actor_employee_id,
                        actor_email,
                        _normalize_ip(client_ip),
                        target_record_id,
                        outcome,
                    ),
                )

    # ------------------------------------------------------------------
    # Client Registration: DCR (RFC 7591) & CIMD
    # ------------------------------------------------------------------

    def register_client(
        self, payload: dict[str, Any], *, client_ip: str | None = None
    ) -> dict[str, Any]:
        raw_uris = payload.get("redirect_uris")
        if not isinstance(raw_uris, list) or not raw_uris:
            raise OAuthError(
                "invalid_redirect_uri",
                "redirect_uris must be a non-empty list of URLs.",
            )
        redirect_uris = [validate_redirect_uri(u) for u in raw_uris]

        auth_method = payload.get("token_endpoint_auth_method", "none")
        if auth_method not in SUPPORTED_AUTH_METHODS:
            raise OAuthError(
                "invalid_client_metadata",
                f"Unsupported token_endpoint_auth_method: {auth_method}",
            )

        grant_types = payload.get("grant_types", ["authorization_code", "refresh_token"])
        if (
            not isinstance(grant_types, list)
            or not grant_types
            or not set(grant_types).issubset(SUPPORTED_GRANT_TYPES)
        ):
            raise OAuthError(
                "invalid_client_metadata",
                "grant_types must be a subset of ['authorization_code', 'refresh_token'].",
            )

        response_types = payload.get("response_types", ["code"])
        if response_types != ["code"]:
            raise OAuthError(
                "invalid_client_metadata",
                "Only response_types=['code'] is supported.",
            )

        client_name = payload.get("client_name")
        if client_name is not None and not isinstance(client_name, str):
            raise OAuthError("invalid_client_metadata", "client_name must be a string.")

        client_id = f"dcr_{secrets.token_urlsafe(24)}"
        client_secret: str | None = None
        secret_hash: str | None = None
        if auth_method != "none":
            client_secret = f"cs_{secrets.token_urlsafe(32)}"
            secret_hash = _sha256_hex(client_secret)

        with self._db.connection() as conn:
            with conn.transaction():
                conn.execute(
                    """
                    INSERT INTO oauth_clients (
                      client_id, client_name, redirect_uris, grant_types,
                      response_types, token_endpoint_auth_method,
                      client_secret_hash, registration_type, metadata
                    )
                    VALUES (%s, %s, %s, %s, %s, %s, %s, 'DCR', '{}'::jsonb)
                    """,
                    (
                        client_id,
                        client_name,
                        redirect_uris,
                        grant_types,
                        response_types,
                        auth_method,
                        secret_hash,
                    ),
                )

        self._audit(
            source="SYSTEM",
            action_name="oauth_register",
            actor_employee_id=None,
            actor_email=None,
            client_ip=client_ip,
            target_record_id=client_id,
            outcome="OK",
        )

        result: dict[str, Any] = {
            "client_id": client_id,
            "client_id_issued_at": int(self._clock().timestamp()),
            "client_name": client_name,
            "redirect_uris": redirect_uris,
            "grant_types": grant_types,
            "response_types": response_types,
            "token_endpoint_auth_method": auth_method,
        }
        if client_secret is not None:
            result["client_secret"] = client_secret
            result["client_secret_expires_at"] = 0
        return result

    def resolve_client(self, client_id: str) -> dict[str, Any]:
        if not isinstance(client_id, str) or not client_id.strip():
            raise OAuthError("invalid_client", "client_id is required.", status_code=401)

        with self._db.connection() as conn:
            row = conn.execute(
                """
                SELECT client_id, client_name, redirect_uris, grant_types,
                       response_types, token_endpoint_auth_method,
                       client_secret_hash, registration_type, metadata
                FROM oauth_clients
                WHERE client_id = %s
                """,
                (client_id,),
            ).fetchone()
            if row is not None:
                return dict(row)

        if not is_cimd_client_id(client_id):
            raise OAuthError("invalid_client", "Unknown client_id.", status_code=401)

        # Fetch and validate Client ID Metadata Document
        doc = self._metadata_fetcher.fetch_client_metadata(client_id)
        if doc.get("client_id") != client_id:
            raise OAuthError(
                "invalid_client",
                "CIMD metadata client_id does not match the document URL.",
                status_code=401,
            )
        raw_uris = doc.get("redirect_uris")
        if not isinstance(raw_uris, list) or not raw_uris:
            raise OAuthError(
                "invalid_client",
                "CIMD metadata must contain a non-empty redirect_uris list.",
                status_code=401,
            )
        redirect_uris = [validate_redirect_uri(u) for u in raw_uris]

        auth_method = doc.get("token_endpoint_auth_method", "none")
        if auth_method not in CIMD_AUTH_METHODS:
            raise OAuthError(
                "invalid_client",
                "CIMD clients must use token_endpoint_auth_method 'none' or 'private_key_jwt'.",
                status_code=401,
            )
        jwks_uri = doc.get("jwks_uri")
        if auth_method == "private_key_jwt":
            if not isinstance(jwks_uri, str) or not jwks_uri.startswith("https://"):
                raise OAuthError(
                    "invalid_client",
                    "CIMD private_key_jwt clients must provide an https jwks_uri.",
                    status_code=401,
                )

        client_name = doc.get("client_name")
        if client_name is not None and not isinstance(client_name, str):
            client_name = None

        grant_types = doc.get("grant_types", ["authorization_code", "refresh_token"])
        if not isinstance(grant_types, list) or not set(grant_types).issubset(
            SUPPORTED_GRANT_TYPES
        ):
            grant_types = ["authorization_code", "refresh_token"]

        import json as _json

        stored_meta = {
            k: doc[k]
            for k in (
                "jwks_uri",
                "token_endpoint_auth_signing_alg",
                "token_endpoint_auth_methods_supported",
                "application_type",
            )
            if k in doc
        }

        with self._db.connection() as conn:
            with conn.transaction():
                row = conn.execute(
                    """
                    INSERT INTO oauth_clients (
                      client_id, client_name, redirect_uris, grant_types,
                      response_types, token_endpoint_auth_method,
                      client_secret_hash, registration_type, metadata
                    )
                    VALUES (%s, %s, %s, %s, ARRAY['code'], %s, NULL, 'CIMD', %s::jsonb)
                    ON CONFLICT (client_id) DO UPDATE
                      SET client_name = EXCLUDED.client_name,
                          redirect_uris = EXCLUDED.redirect_uris,
                          grant_types = EXCLUDED.grant_types,
                          token_endpoint_auth_method = EXCLUDED.token_endpoint_auth_method,
                          metadata = EXCLUDED.metadata,
                          updated_at = now()
                    RETURNING client_id, client_name, redirect_uris, grant_types,
                              response_types, token_endpoint_auth_method,
                              client_secret_hash, registration_type, metadata
                    """,
                    (
                        client_id,
                        client_name,
                        redirect_uris,
                        grant_types,
                        auth_method,
                        _json.dumps(stored_meta),
                    ),
                ).fetchone()
                return dict(row)

    def _verify_private_key_jwt(
        self, client: dict[str, Any], assertion: str
    ) -> None:
        meta = client.get("metadata") or {}
        jwks_uri = meta.get("jwks_uri")
        if not isinstance(jwks_uri, str) or not jwks_uri.startswith("https://"):
            raise OAuthError(
                "invalid_client", "Client missing jwks_uri for private_key_jwt.", status_code=401
            )
        parsed_jwks = urlparse(jwks_uri)
        if not parsed_jwks.hostname:
            raise OAuthError("invalid_client", "Invalid client jwks_uri.", status_code=401)
        _assert_public_hostname(parsed_jwks.hostname)

        issuer = self._settings.public_issuer
        allowed_auds = {issuer, f"{issuer}/token"}
        try:
            jwks_client = jwt.PyJWKClient(jwks_uri, timeout=3)
            signing_key = jwks_client.get_signing_key_from_jwt(assertion)
            claims = jwt.decode(
                assertion,
                signing_key.key,
                algorithms=["RS256", "ES256"],
                leeway=5,
                options={
                    "verify_aud": False,
                    "require": ["iss", "sub", "aud", "exp"],
                },
            )
        except Exception as exc:
            raise OAuthError(
                "invalid_client", "Client JWT assertion verification failed.", status_code=401
            ) from exc

        aud = claims.get("aud")
        aud_list = aud if isinstance(aud, list) else [aud]
        if (
            claims.get("iss") != client["client_id"]
            or claims.get("sub") != client["client_id"]
            or not any(isinstance(a, str) and a.rstrip("/") in allowed_auds for a in aud_list)
        ):
            raise OAuthError(
                "invalid_client", "Client JWT assertion claims mismatch.", status_code=401
            )

    def _authenticate_client(
        self,
        client_id: str,
        client_secret: str | None,
        *,
        client_assertion_type: str | None = None,
        client_assertion: str | None = None,
    ) -> dict[str, Any]:
        # RFC 7523 allows client_id to be omitted from form body and carried in assertion sub/iss
        if not client_id and client_assertion_type == JWT_BEARER_ASSERTION_TYPE and client_assertion:
            try:
                unverified = jwt.decode(client_assertion, options={"verify_signature": False})
                sub = unverified.get("sub")
                if isinstance(sub, str) and sub.strip():
                    client_id = sub.strip()
            except Exception:
                pass

        client = self.resolve_client(client_id)
        auth_method = client["token_endpoint_auth_method"]
        if auth_method == "none":
            return client
        if auth_method == "private_key_jwt":
            if client_assertion_type == JWT_BEARER_ASSERTION_TYPE and client_assertion:
                self._verify_private_key_jwt(client, client_assertion)
                return client
            supported = (client.get("metadata") or {}).get(
                "token_endpoint_auth_methods_supported", []
            )
            if isinstance(supported, list) and "none" in supported:
                return client
            raise OAuthError(
                "invalid_client", "private_key_jwt client_assertion required.", status_code=401
            )
        if not client_secret or not client["client_secret_hash"]:
            raise OAuthError(
                "invalid_client", "Client authentication failed.", status_code=401
            )
        if not hmac.compare_digest(
            _sha256_hex(client_secret), client["client_secret_hash"]
        ):
            raise OAuthError(
                "invalid_client", "Client authentication failed.", status_code=401
            )
        return client

    # ------------------------------------------------------------------
    # /authorize (MCP OAuth 2.1) & /login (Browser SSO) -> Google OIDC
    # ------------------------------------------------------------------

    def _google_callback_uri(self) -> str:
        return f"{self._settings.public_issuer}/oauth/google/callback"

    def _create_mcp_login_state(
        self,
        *,
        client_id: str,
        redirect_uri: str,
        response_type: str,
        code_challenge: str,
        code_challenge_method: str,
        state: str | None = None,
        scope: str | None = None,
        resource: str | None = None,
    ) -> tuple[str, str, str | None]:
        client = self.resolve_client(client_id)
        if not redirect_uri_matches(redirect_uri, client["redirect_uris"]):
            raise OAuthError(
                "invalid_redirect_uri",
                "redirect_uri does not match any registered URI for this client.",
            )
        if response_type != "code":
            raise OAuthError(
                "unsupported_response_type", "Only response_type=code is supported."
            )
        if code_challenge_method != "S256" or not code_challenge or len(code_challenge) < 43:
            raise OAuthError(
                "invalid_request",
                "PKCE with code_challenge_method=S256 is required.",
            )
        if resource and resource.rstrip("/") not in (
            self._settings.mcp_resource_url,
            self._settings.public_issuer,
        ):
            raise OAuthError(
                "invalid_target",
                "Requested resource does not match this MCP resource server.",
            )

        normalized_scope = (scope or DEFAULT_SCOPE).strip() or DEFAULT_SCOPE
        raw_state = secrets.token_urlsafe(32)
        nonce = secrets.token_urlsafe(32)
        now = self._clock()
        expires_at = now + timedelta(seconds=self._settings.login_state_ttl_seconds)

        with self._db.connection() as conn:
            with conn.transaction():
                conn.execute(
                    """
                    INSERT INTO oauth_login_states (
                      state_hash, nonce, flow_type, client_id, redirect_uri,
                      client_state, code_challenge, code_challenge_method,
                      scope, resource, expires_at, created_at
                    )
                    VALUES (%s, %s, 'MCP_OAUTH', %s, %s, %s, %s, 'S256', %s, %s, %s, %s)
                    """,
                    (
                        _sha256_hex(raw_state),
                        nonce,
                        client["client_id"],
                        redirect_uri,
                        state,
                        code_challenge,
                        normalized_scope,
                        self._settings.mcp_resource_url,
                        expires_at,
                        now,
                    ),
                )
        return raw_state, nonce, client.get("client_name")

    def start_mcp_authorization(
        self,
        *,
        client_id: str,
        redirect_uri: str,
        response_type: str,
        code_challenge: str,
        code_challenge_method: str,
        state: str | None = None,
        scope: str | None = None,
        resource: str | None = None,
        client_ip: str | None = None,
    ) -> str:
        raw_state, nonce, _client_name = self._create_mcp_login_state(
            client_id=client_id,
            redirect_uri=redirect_uri,
            response_type=response_type,
            code_challenge=code_challenge,
            code_challenge_method=code_challenge_method,
            state=state,
            scope=scope,
            resource=resource,
        )
        return self._google_oidc.build_authorization_url(
            state=raw_state,
            nonce=nonce,
            callback_uri=self._google_callback_uri(),
        )

    def start_dev_mcp_authorization(
        self,
        *,
        client_id: str,
        redirect_uri: str,
        response_type: str,
        code_challenge: str,
        code_challenge_method: str,
        state: str | None = None,
        scope: str | None = None,
        resource: str | None = None,
    ) -> tuple[str, str | None]:
        """Validate full OAuth 2.1 PKCE request and return (state, client_name) for local dev picker."""
        if not self.is_dev_login_active():
            raise OAuthError("access_denied", "Dev login is disabled.", status_code=403)
        raw_state, _nonce, client_name = self._create_mcp_login_state(
            client_id=client_id,
            redirect_uri=redirect_uri,
            response_type=response_type,
            code_challenge=code_challenge,
            code_challenge_method=code_challenge_method,
            state=state,
            scope=scope,
            resource=resource,
        )
        return raw_state, client_name

    def complete_dev_mcp_authorization(
        self,
        *,
        state: str,
        employee_id: str,
        client_ip: str | None = None,
    ) -> CallbackResult:
        """Issue a real single-use OAuth 2.1 PKCE authorization code for a local dev persona."""
        if not self.is_dev_login_active():
            raise OAuthError("access_denied", "Dev login is disabled.", status_code=403)
        if not state:
            raise OAuthError("invalid_request", "Missing state parameter.")

        with self._db.connection() as conn:
            with conn.transaction():
                login_state = conn.execute(
                    """
                    DELETE FROM oauth_login_states
                    WHERE state_hash = %s AND flow_type = 'MCP_OAUTH'
                    RETURNING client_id, redirect_uri, client_state,
                              code_challenge, scope, resource, expires_at
                    """,
                    (_sha256_hex(state),),
                ).fetchone()

        now = self._clock()
        if login_state is None or now > login_state["expires_at"]:
            raise OAuthError(
                "invalid_request",
                "Authorization state is invalid or expired. Please reconnect.",
            )

        with self._db.connection() as conn:
            emp = conn.execute(
                "SELECT id, work_email, status FROM employees WHERE id = %s",
                (employee_id.strip(),),
            ).fetchone()
        if emp is None or emp["status"] != "ACTIVE":
            raise OAuthError("access_denied", "Access denied.", status_code=403)

        raw_auth_code = f"ac_{secrets.token_urlsafe(32)}"
        code_expires = now + timedelta(seconds=self._settings.auth_code_ttl_seconds)
        with self._db.connection() as conn:
            with conn.transaction():
                conn.execute(
                    """
                    INSERT INTO oauth_authorization_codes (
                      code_hash, client_id, employee_id, redirect_uri,
                      code_challenge, code_challenge_method, scope,
                      resource, expires_at, created_at
                    )
                    VALUES (%s, %s, %s, %s, %s, 'S256', %s, %s, %s, %s)
                    """,
                    (
                        _sha256_hex(raw_auth_code),
                        login_state["client_id"],
                        emp["id"],
                        login_state["redirect_uri"],
                        login_state["code_challenge"],
                        login_state["scope"],
                        login_state["resource"],
                        code_expires,
                        now,
                    ),
                )

        self._audit(
            source="WEB_ROUTE",
            action_name="dev_oauth_authorize",
            actor_employee_id=emp["id"],
            actor_email=emp["work_email"],
            client_ip=client_ip,
            target_record_id=login_state["client_id"],
            outcome="OK",
        )
        params: dict[str, str] = {"code": raw_auth_code}
        if login_state["client_state"]:
            params["state"] = login_state["client_state"]
        sep = "&" if "?" in login_state["redirect_uri"] else "?"
        return CallbackResult(
            redirect_url=f"{login_state['redirect_uri']}{sep}{urlencode(params)}"
        )

    def start_browser_login(self, *, next_url: str | None = None) -> str:
        safe_next = validate_safe_next_url(next_url)
        raw_state = secrets.token_urlsafe(32)
        nonce = secrets.token_urlsafe(32)
        now = self._clock()
        expires_at = now + timedelta(seconds=self._settings.login_state_ttl_seconds)

        with self._db.connection() as conn:
            with conn.transaction():
                conn.execute(
                    """
                    INSERT INTO oauth_login_states (
                      state_hash, nonce, flow_type, browser_next_url,
                      expires_at, created_at
                    )
                    VALUES (%s, %s, 'BROWSER_SSO', %s, %s, %s)
                    """,
                    (_sha256_hex(raw_state), nonce, safe_next, expires_at, now),
                )

        return self._google_oidc.build_authorization_url(
            state=raw_state,
            nonce=nonce,
            callback_uri=self._google_callback_uri(),
        )

    def handle_google_callback(
        self,
        *,
        state: str,
        code: str,
        client_ip: str | None = None,
    ) -> CallbackResult:
        if not state or not code:
            raise OAuthError("invalid_request", "Missing state or code parameter.")

        # Atomically consume login state (single-use)
        with self._db.connection() as conn:
            with conn.transaction():
                login_state = conn.execute(
                    """
                    DELETE FROM oauth_login_states
                    WHERE state_hash = %s
                    RETURNING nonce, flow_type, client_id, redirect_uri,
                              client_state, code_challenge, code_challenge_method,
                              scope, resource, browser_next_url, expires_at
                    """,
                    (_sha256_hex(state),),
                ).fetchone()

        now = self._clock()
        if login_state is None or now > login_state["expires_at"]:
            self._audit(
                source="WEB_ROUTE",
                action_name="google_oidc_callback",
                actor_employee_id=None,
                actor_email=None,
                client_ip=client_ip,
                target_record_id=None,
                outcome="FORBIDDEN",
            )
            raise OAuthError(
                "invalid_request",
                "Login state is invalid or expired. Please start again.",
                status_code=400,
            )

        verified_email = self._google_oidc.verify_callback_code(
            code=code,
            expected_nonce=login_state["nonce"],
            callback_uri=self._google_callback_uri(),
        )

        # Live Postgres lookup by verified work email — must be ACTIVE
        with self._db.connection() as conn:
            emp = conn.execute(
                """
                SELECT id, work_email, status
                FROM employees
                WHERE LOWER(work_email) = LOWER(%s)
                """,
                (verified_email,),
            ).fetchone()

        if emp is None or emp["status"] != "ACTIVE":
            self._audit(
                source="WEB_ROUTE",
                action_name="google_oidc_callback",
                actor_employee_id=emp["id"] if emp else None,
                actor_email=verified_email,
                client_ip=client_ip,
                target_record_id=None,
                outcome="FORBIDDEN",
            )
            raise OAuthError("access_denied", "Access denied.", status_code=403)

        if login_state["flow_type"] == "MCP_OAUTH":
            raw_auth_code = f"ac_{secrets.token_urlsafe(32)}"
            code_expires = now + timedelta(seconds=self._settings.auth_code_ttl_seconds)
            with self._db.connection() as conn:
                with conn.transaction():
                    conn.execute(
                        """
                        INSERT INTO oauth_authorization_codes (
                          code_hash, client_id, employee_id, redirect_uri,
                          code_challenge, code_challenge_method, scope,
                          resource, expires_at, created_at
                        )
                        VALUES (%s, %s, %s, %s, %s, 'S256', %s, %s, %s, %s)
                        """,
                        (
                            _sha256_hex(raw_auth_code),
                            login_state["client_id"],
                            emp["id"],
                            login_state["redirect_uri"],
                            login_state["code_challenge"],
                            login_state["scope"],
                            login_state["resource"],
                            code_expires,
                            now,
                        ),
                    )

            self._audit(
                source="WEB_ROUTE",
                action_name="oauth_authorize",
                actor_employee_id=emp["id"],
                actor_email=emp["work_email"],
                client_ip=client_ip,
                target_record_id=login_state["client_id"],
                outcome="OK",
            )

            params: dict[str, str] = {"code": raw_auth_code}
            if login_state["client_state"]:
                params["state"] = login_state["client_state"]
            sep = "&" if "?" in login_state["redirect_uri"] else "?"
            return CallbackResult(
                redirect_url=f"{login_state['redirect_uri']}{sep}{urlencode(params)}"
            )

        # BROWSER_SSO flow
        raw_session = f"bs_{secrets.token_urlsafe(32)}"
        session_expires = now + timedelta(
            seconds=self._settings.browser_session_ttl_seconds
        )
        with self._db.connection() as conn:
            with conn.transaction():
                conn.execute(
                    """
                    INSERT INTO browser_sessions (
                      session_hash, employee_id, expires_at, created_at, last_seen_at
                    )
                    VALUES (%s, %s, %s, %s, %s)
                    """,
                    (
                        _sha256_hex(raw_session),
                        emp["id"],
                        session_expires,
                        now,
                        now,
                    ),
                )

        self._audit(
            source="WEB_ROUTE",
            action_name="browser_sso_login",
            actor_employee_id=emp["id"],
            actor_email=emp["work_email"],
            client_ip=client_ip,
            target_record_id=emp["id"],
            outcome="OK",
        )
        return CallbackResult(
            redirect_url=validate_safe_next_url(login_state["browser_next_url"]),
            session_cookie=raw_session,
        )

    # ------------------------------------------------------------------
    # /token: authorization_code (PKCE S256) + rotating refresh_token
    # ------------------------------------------------------------------

    def exchange_authorization_code(
        self,
        *,
        code: str,
        redirect_uri: str,
        client_id: str,
        code_verifier: str,
        client_secret: str | None = None,
        client_assertion_type: str | None = None,
        client_assertion: str | None = None,
        client_ip: str | None = None,
    ) -> dict[str, Any]:
        if not code or not redirect_uri or not code_verifier:
            raise OAuthError(
                "invalid_request",
                "code, redirect_uri, and code_verifier are required.",
            )
        client = self._authenticate_client(
            client_id,
            client_secret,
            client_assertion_type=client_assertion_type,
            client_assertion=client_assertion,
        )
        now = self._clock()

        with self._db.connection() as conn:
            with conn.transaction():
                row = conn.execute(
                    """
                    SELECT code_hash, client_id, employee_id, redirect_uri,
                           code_challenge, scope, expires_at, used_at
                    FROM oauth_authorization_codes
                    WHERE code_hash = %s
                    FOR UPDATE
                    """,
                    (_sha256_hex(code),),
                ).fetchone()

                if row is None:
                    self._audit(
                        source="SYSTEM",
                        action_name="oauth_token_exchange",
                        actor_employee_id=None,
                        actor_email=None,
                        client_ip=client_ip,
                        target_record_id=client["client_id"],
                        outcome="FORBIDDEN",
                    )
                    raise OAuthError("invalid_grant", "Invalid authorization code.")

                if row["used_at"] is not None:
                    # Authorization code replay attempt
                    self._audit(
                        source="SYSTEM",
                        action_name="oauth_code_replay",
                        actor_employee_id=row["employee_id"],
                        actor_email=None,
                        client_ip=client_ip,
                        target_record_id=client["client_id"],
                        outcome="FORBIDDEN",
                    )
                    raise OAuthError(
                        "invalid_grant", "Authorization code has already been used."
                    )

                if (
                    now > row["expires_at"]
                    or row["client_id"] != client["client_id"]
                    or row["redirect_uri"] != redirect_uri
                    or not _verify_pkce_s256(code_verifier, row["code_challenge"])
                ):
                    self._audit(
                        source="SYSTEM",
                        action_name="oauth_token_exchange",
                        actor_employee_id=row["employee_id"],
                        actor_email=None,
                        client_ip=client_ip,
                        target_record_id=client["client_id"],
                        outcome="FORBIDDEN",
                    )
                    raise OAuthError(
                        "invalid_grant",
                        "Authorization code validation or PKCE verification failed.",
                    )

                # Consume the code before issuing tokens
                conn.execute(
                    "UPDATE oauth_authorization_codes SET used_at = %s WHERE code_hash = %s",
                    (now, row["code_hash"]),
                )

                # Live Layer 2 ACTIVE check
                emp = conn.execute(
                    "SELECT id, work_email, status FROM employees WHERE id = %s",
                    (row["employee_id"],),
                ).fetchone()
                if emp is None or emp["status"] != "ACTIVE":
                    self._audit(
                        source="SYSTEM",
                        action_name="oauth_token_exchange",
                        actor_employee_id=row["employee_id"],
                        actor_email=emp["work_email"] if emp else None,
                        client_ip=client_ip,
                        target_record_id=client["client_id"],
                        outcome="FORBIDDEN",
                    )
                    raise OAuthError("invalid_grant", "Access denied.", status_code=403)

                raw_refresh = f"rt_{secrets.token_urlsafe(40)}"
                family_id: UUID = uuid4()
                refresh_expires = now + timedelta(
                    seconds=self._settings.refresh_token_ttl_seconds
                )
                conn.execute(
                    """
                    INSERT INTO oauth_refresh_tokens (
                      token_hash, family_id, employee_id, client_id,
                      scope, expires_at, created_at
                    )
                    VALUES (%s, %s, %s, %s, %s, %s, %s)
                    """,
                    (
                        _sha256_hex(raw_refresh),
                        family_id,
                        emp["id"],
                        client["client_id"],
                        row["scope"],
                        refresh_expires,
                        now,
                    ),
                )

        access_token = issue_access_token(
            emp["id"],
            self._settings,
            client_id=client["client_id"],
            scope=row["scope"],
            now=now,
        )
        self._audit(
            source="SYSTEM",
            action_name="oauth_token_exchange",
            actor_employee_id=emp["id"],
            actor_email=emp["work_email"],
            client_ip=client_ip,
            target_record_id=client["client_id"],
            outcome="OK",
        )
        return {
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": self._settings.access_token_ttl_seconds,
            "refresh_token": raw_refresh,
            "scope": row["scope"],
        }

    def refresh_access_token(
        self,
        *,
        refresh_token: str,
        client_id: str,
        client_secret: str | None = None,
        client_assertion_type: str | None = None,
        client_assertion: str | None = None,
        client_ip: str | None = None,
    ) -> dict[str, Any]:
        if not refresh_token:
            raise OAuthError("invalid_request", "refresh_token is required.")
        client = self._authenticate_client(
            client_id,
            client_secret,
            client_assertion_type=client_assertion_type,
            client_assertion=client_assertion,
        )
        now = self._clock()
        token_hash = _sha256_hex(refresh_token)

        revoked_chain_error: OAuthError | None = None
        result: dict[str, Any] | None = None
        audit_actor_id: str | None = None
        audit_actor_email: str | None = None

        with self._db.connection() as conn:
            with conn.transaction():
                row = conn.execute(
                    """
                    SELECT token_hash, family_id, employee_id, client_id,
                           scope, expires_at, used_at, revoked_at
                    FROM oauth_refresh_tokens
                    WHERE token_hash = %s
                    FOR UPDATE
                    """,
                    (token_hash,),
                ).fetchone()

                if row is None or row["client_id"] != client["client_id"]:
                    revoked_chain_error = OAuthError(
                        "invalid_grant", "Invalid refresh token."
                    )
                elif row["used_at"] is not None or row["revoked_at"] is not None:
                    # REUSE DETECTION: revoke the entire token family chain!
                    conn.execute(
                        """
                        UPDATE oauth_refresh_tokens
                        SET revoked_at = COALESCE(revoked_at, %s)
                        WHERE family_id = %s
                        """,
                        (now, row["family_id"]),
                    )
                    audit_actor_id = row["employee_id"]
                    revoked_chain_error = OAuthError(
                        "invalid_grant",
                        "Refresh token reuse detected; session revoked.",
                    )
                elif now > row["expires_at"]:
                    conn.execute(
                        """
                        UPDATE oauth_refresh_tokens
                        SET revoked_at = COALESCE(revoked_at, %s)
                        WHERE token_hash = %s
                        """,
                        (now, token_hash),
                    )
                    audit_actor_id = row["employee_id"]
                    revoked_chain_error = OAuthError(
                        "invalid_grant", "Refresh token expired."
                    )
                else:
                    # Live Layer 2 ACTIVE check on employee
                    emp = conn.execute(
                        "SELECT id, work_email, status FROM employees WHERE id = %s",
                        (row["employee_id"],),
                    ).fetchone()
                    if emp is None or emp["status"] != "ACTIVE":
                        conn.execute(
                            """
                            UPDATE oauth_refresh_tokens
                            SET revoked_at = COALESCE(revoked_at, %s)
                            WHERE family_id = %s
                            """,
                            (now, row["family_id"]),
                        )
                        audit_actor_id = row["employee_id"]
                        audit_actor_email = emp["work_email"] if emp else None
                        revoked_chain_error = OAuthError(
                            "invalid_grant", "Access denied."
                        )
                    else:
                        # Rotate refresh token within the same family_id
                        new_raw_refresh = f"rt_{secrets.token_urlsafe(40)}"
                        new_hash = _sha256_hex(new_raw_refresh)
                        new_expires = now + timedelta(
                            seconds=self._settings.refresh_token_ttl_seconds
                        )
                        conn.execute(
                            """
                            UPDATE oauth_refresh_tokens
                            SET used_at = %s, replaced_by_hash = %s
                            WHERE token_hash = %s
                            """,
                            (now, new_hash, token_hash),
                        )
                        conn.execute(
                            """
                            INSERT INTO oauth_refresh_tokens (
                              token_hash, family_id, employee_id, client_id,
                              scope, expires_at, created_at
                            )
                            VALUES (%s, %s, %s, %s, %s, %s, %s)
                            """,
                            (
                                new_hash,
                                row["family_id"],
                                emp["id"],
                                client["client_id"],
                                row["scope"],
                                new_expires,
                                now,
                            ),
                        )
                        access_token = issue_access_token(
                            emp["id"],
                            self._settings,
                            client_id=client["client_id"],
                            scope=row["scope"],
                            now=now,
                        )
                        audit_actor_id = emp["id"]
                        audit_actor_email = emp["work_email"]
                        result = {
                            "access_token": access_token,
                            "token_type": "Bearer",
                            "expires_in": self._settings.access_token_ttl_seconds,
                            "refresh_token": new_raw_refresh,
                            "scope": row["scope"],
                        }

        if revoked_chain_error is not None:
            self._audit(
                source="SYSTEM",
                action_name="oauth_token_refresh",
                actor_employee_id=audit_actor_id,
                actor_email=audit_actor_email,
                client_ip=client_ip,
                target_record_id=client["client_id"],
                outcome="FORBIDDEN",
            )
            raise revoked_chain_error

        assert result is not None
        self._audit(
            source="SYSTEM",
            action_name="oauth_token_refresh",
            actor_employee_id=audit_actor_id,
            actor_email=audit_actor_email,
            client_ip=client_ip,
            target_record_id=client["client_id"],
            outcome="OK",
        )
        return result

    # ------------------------------------------------------------------
    # Browser SSO session Layer 2 authentication & logout
    # ------------------------------------------------------------------

    def authenticate_browser_session(
        self,
        session_token: str | None,
        *,
        require_hr_admin: bool = False,
        client_ip: str | None = None,
    ) -> Actor:
        """Validate browser session cookie + live Layer 2 Postgres ACTIVE check."""
        if not session_token or not session_token.strip():
            self._audit(
                source="WEB_ROUTE",
                action_name="browser_session_gate",
                actor_employee_id=None,
                actor_email=None,
                client_ip=client_ip,
                target_record_id=None,
                outcome="FORBIDDEN",
            )
            raise ForbiddenError()

        now = self._clock()
        session_hash = _sha256_hex(session_token)
        with self._db.connection() as conn:
            with conn.transaction():
                row = conn.execute(
                    """
                    SELECT employee_id, expires_at, revoked_at
                    FROM browser_sessions
                    WHERE session_hash = %s
                    """,
                    (session_hash,),
                ).fetchone()
                if (
                    row is None
                    or row["revoked_at"] is not None
                    or now > row["expires_at"]
                ):
                    self._audit(
                        source="WEB_ROUTE",
                        action_name="browser_session_gate",
                        actor_employee_id=row["employee_id"] if row else None,
                        actor_email=None,
                        client_ip=client_ip,
                        target_record_id=None,
                        outcome="FORBIDDEN",
                    )
                    raise ForbiddenError()

                conn.execute(
                    "UPDATE browser_sessions SET last_seen_at = %s WHERE session_hash = %s",
                    (now, session_hash),
                )

        # Live Postgres ACTIVE (and optional is_hr_admin) check via domain module
        return self._domain.authenticate_actor(
            row["employee_id"],
            require_hr_admin=require_hr_admin,
            source="WEB_ROUTE",
            action_name="browser_session_gate",
            client_ip=client_ip,
        )

    def revoke_browser_session(
        self,
        session_token: str | None,
        *,
        client_ip: str | None = None,
    ) -> None:
        if not session_token:
            return
        now = self._clock()
        with self._db.connection() as conn:
            with conn.transaction():
                row = conn.execute(
                    """
                    UPDATE browser_sessions
                    SET revoked_at = COALESCE(revoked_at, %s)
                    WHERE session_hash = %s
                    RETURNING employee_id
                    """,
                    (now, _sha256_hex(session_token)),
                ).fetchone()
        self._audit(
            source="WEB_ROUTE",
            action_name="browser_sso_logout",
            actor_employee_id=row["employee_id"] if row else None,
            actor_email=None,
            client_ip=client_ip,
            target_record_id=None,
            outcome="OK",
        )

    def is_dev_login_active(self) -> bool:
        """Dev persona login is allowed ONLY when explicitly enabled in local non-Google dev."""
        return (
            self._settings.dev_login_enabled
            and not self._settings.google_client_id
            and not self._settings.session_cookie_secure
        )

    def create_dev_browser_session(
        self,
        *,
        employee_id: str,
        next_url: str | None = None,
        client_ip: str | None = None,
    ) -> CallbackResult:
        """Create a real Postgres browser session for local dev exploration (when enabled)."""
        if not self.is_dev_login_active():
            raise OAuthError("access_denied", "Dev login is disabled.", status_code=403)

        now = self._clock()
        with self._db.connection() as conn:
            emp = conn.execute(
                "SELECT id, work_email, status FROM employees WHERE id = %s",
                (employee_id.strip(),),
            ).fetchone()
        if emp is None or emp["status"] != "ACTIVE":
            raise OAuthError("access_denied", "Access denied.", status_code=403)

        raw_session = f"bs_{secrets.token_urlsafe(32)}"
        session_expires = now + timedelta(
            seconds=self._settings.browser_session_ttl_seconds
        )
        with self._db.connection() as conn:
            with conn.transaction():
                conn.execute(
                    """
                    INSERT INTO browser_sessions (
                      session_hash, employee_id, expires_at, created_at, last_seen_at
                    )
                    VALUES (%s, %s, %s, %s, %s)
                    """,
                    (_sha256_hex(raw_session), emp["id"], session_expires, now, now),
                )
        self._audit(
            source="WEB_ROUTE",
            action_name="dev_browser_login",
            actor_employee_id=emp["id"],
            actor_email=emp["work_email"],
            client_ip=client_ip,
            target_record_id=emp["id"],
            outcome="OK",
        )
        return CallbackResult(
            redirect_url=validate_safe_next_url(next_url),
            session_cookie=raw_session,
        )
