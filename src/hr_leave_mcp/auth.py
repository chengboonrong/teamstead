from __future__ import annotations

from datetime import datetime, timedelta, timezone

import jwt

from hr_leave_mcp.config import Settings


class TokenValidationError(Exception):
    """Raised when an access token is missing, malformed, or expired."""


def issue_access_token(
    employee_id: str,
    settings: Settings,
    *,
    client_id: str | None = None,
    scope: str = "mcp:employee",
    now: datetime | None = None,
    ttl_seconds: int | None = None,
) -> str:
    """Issue an app-signed JWT access token (15-minute default TTL).

    Contains only the subject (`sub` = employee_id) and standard OAuth/JWT claims.
    Status and permissions are NEVER cached in the token; Layer 2 always
    checks Postgres live on every request.
    """
    issued_at = now or datetime.now(timezone.utc)
    ttl = settings.access_token_ttl_seconds if ttl_seconds is None else ttl_seconds
    payload: dict[str, object] = {
        "sub": employee_id,
        "iss": settings.public_issuer,
        "aud": settings.mcp_resource_url,
        "scope": scope,
        "iat": int(issued_at.timestamp()),
        "exp": int((issued_at + timedelta(seconds=ttl)).timestamp()),
    }
    if client_id is not None:
        payload["client_id"] = client_id
    return jwt.encode(payload, settings.token_secret, algorithm="HS256")


def decode_access_token(token: str, settings: Settings) -> str:
    """Validate signature, issuer, audience, and expiry, returning `employee_id`."""
    try:
        payload = jwt.decode(
            token,
            settings.token_secret,
            algorithms=["HS256"],
            issuer=settings.public_issuer,
            audience=settings.mcp_resource_url,
            leeway=5,
            options={"require": ["sub", "iss", "aud", "iat", "exp"]},
        )
    except jwt.PyJWTError as exc:
        raise TokenValidationError("Invalid or expired access token") from exc

    sub = payload.get("sub")
    if not isinstance(sub, str) or not sub.strip():
        raise TokenValidationError("Token missing subject")
    return sub
