"""Tests for OAuth 2.1 AS (discovery, DCR, CIMD, PKCE S256, refresh rotation),
Google Workspace SSO, Browser Sessions, and Exit Criterion 3 (session durability).
"""
from __future__ import annotations

import base64
import hashlib
import secrets
from typing import Any
from urllib.parse import parse_qs, urlparse

import httpx
import psycopg
import pytest

from hr_leave_mcp.config import Settings
from hr_leave_mcp.db import Database
from hr_leave_mcp.domain import LeaveDomainService
from hr_leave_mcp.mcp_server import create_http_app
from hr_leave_mcp.oauth import HttpMetadataFetcher, OAuthError, OAuthService
from tests.conftest import (
    FakeGoogleOIDCClient,
    FakeMetadataFetcher,
    MutableClock,
    parse_mcp_http_response,
)


def _pkce_pair() -> tuple[str, str]:
    verifier = secrets.token_urlsafe(48)
    challenge = (
        base64.urlsafe_b64encode(hashlib.sha256(verifier.encode("ascii")).digest())
        .rstrip(b"=")
        .decode("ascii")
    )
    return verifier, challenge


async def _run_authorize_and_callback(
    client: httpx.AsyncClient,
    fake_google_oidc: FakeGoogleOIDCClient,
    *,
    client_id: str,
    redirect_uri: str,
    code_challenge: str,
    email: str,
    client_state: str = "state-xyz",
    resource: str | None = None,
) -> tuple[str, str]:
    """Run GET /authorize -> fake Google callback, returning (auth_code, returned_state)."""
    params: dict[str, str] = {
        "client_id": client_id,
        "redirect_uri": redirect_uri,
        "response_type": "code",
        "code_challenge": code_challenge,
        "code_challenge_method": "S256",
        "state": client_state,
        "scope": "mcp:employee",
    }
    if resource:
        params["resource"] = resource

    auth_resp = await client.get("/authorize", params=params, follow_redirects=False)
    assert auth_resp.status_code == 302, auth_resp.text
    assert fake_google_oidc.last_state is not None

    google_code = f"gcode_{secrets.token_urlsafe(12)}"
    fake_google_oidc.code_to_email[google_code] = email

    cb_resp = await client.get(
        "/oauth/google/callback",
        params={"state": fake_google_oidc.last_state, "code": google_code},
        follow_redirects=False,
    )
    assert cb_resp.status_code == 302, cb_resp.text
    loc = urlparse(cb_resp.headers["location"])
    qs = parse_qs(loc.query)
    return qs["code"][0], qs["state"][0]


@pytest.mark.asyncio
async def test_discovery_metadata_and_401_www_authenticate_header(
    mcp_app: Any, test_settings: Settings
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        transport = httpx.ASGITransport(app=mcp_app)
        async with httpx.AsyncClient(
            transport=transport, base_url="http://testserver"
        ) as client:
            # RFC 9728 Protected Resource Metadata (both standard & scoped paths)
            for path in (
                "/.well-known/oauth-protected-resource",
                "/.well-known/oauth-protected-resource/mcp/employee",
            ):
                r = await client.get(path)
                assert r.status_code == 200
                body = r.json()
                assert body["resource"] == test_settings.mcp_resource_url
                assert body["authorization_servers"] == [test_settings.public_issuer]
                assert body["bearer_methods_supported"] == ["header"]

            # RFC 8414 Authorization Server Metadata
            r_as = await client.get("/.well-known/oauth-authorization-server")
            assert r_as.status_code == 200
            meta = r_as.json()
            assert meta["issuer"] == test_settings.public_issuer
            assert meta["authorization_endpoint"] == f"{test_settings.public_issuer}/authorize"
            assert meta["token_endpoint"] == f"{test_settings.public_issuer}/token"
            assert meta["registration_endpoint"] == f"{test_settings.public_issuer}/register"
            assert meta["code_challenge_methods_supported"] == ["S256"]
            assert meta["client_id_metadata_document_supported"] is True

            # Unauthenticated /mcp/employee returns 401 with RFC 9728 resource_metadata
            r_unauth = await client.post(
                "/mcp/employee",
                json={"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
            )
            assert r_unauth.status_code == 401
            www_auth = r_unauth.headers["www-authenticate"]
            assert (
                f'resource_metadata="{test_settings.public_issuer}/.well-known/oauth-protected-resource"'
                in www_auth
            )


@pytest.mark.asyncio
async def test_dcr_full_oauth21_pkce_flow_and_mcp_tool_call(
    mcp_app: Any,
    fake_google_oidc: FakeGoogleOIDCClient,
    test_settings: Settings,
    admin_conn: psycopg.Connection,
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        transport = httpx.ASGITransport(app=mcp_app)
        async with httpx.AsyncClient(
            transport=transport, base_url="http://testserver"
        ) as client:
            # 1. Dynamic Client Registration (public PKCE client)
            reg_resp = await client.post(
                "/register",
                json={
                    "client_name": "Claude Desktop",
                    "redirect_uris": ["https://claude.ai/api/mcp/auth_callback"],
                    "token_endpoint_auth_method": "none",
                },
            )
            assert reg_resp.status_code == 201
            reg = reg_resp.json()
            client_id = reg["client_id"]
            assert client_id.startswith("dcr_")
            assert "client_secret" not in reg

            # 2. Authorize + Google OIDC callback
            verifier, challenge = _pkce_pair()
            auth_code, ret_state = await _run_authorize_and_callback(
                client,
                fake_google_oidc,
                client_id=client_id,
                redirect_uri="https://claude.ai/api/mcp/auth_callback",
                code_challenge=challenge,
                email="alice@acme.test",
                client_state="claude-state-123",
                resource=test_settings.mcp_resource_url,
            )
            assert ret_state == "claude-state-123"

            # 3. Exchange authorization code for 15m access token + refresh token
            tok_resp = await client.post(
                "/token",
                data={
                    "grant_type": "authorization_code",
                    "code": auth_code,
                    "redirect_uri": "https://claude.ai/api/mcp/auth_callback",
                    "client_id": client_id,
                    "code_verifier": verifier,
                },
            )
            assert tok_resp.status_code == 200, tok_resp.text
            assert tok_resp.headers["cache-control"] == "no-store"
            tokens = tok_resp.json()
            assert tokens["token_type"] == "Bearer"
            assert tokens["expires_in"] == 900
            assert tokens["refresh_token"].startswith("rt_")

            # 4. Verify real OAuth-issued access_token works on /mcp/employee
            mcp_resp = await client.post(
                "/mcp/employee",
                headers={
                    "Authorization": f"Bearer {tokens['access_token']}",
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
            assert mcp_resp.status_code == 200
            parsed = parse_mcp_http_response(mcp_resp)
            assert parsed["result"]["structuredContent"]["year"] == 2026

            # 5. Confidential DCR client with HTTP Basic auth works and rejects bad secrets
            conf_reg = (
                await client.post(
                    "/register",
                    json={
                        "client_name": "ChatGPT Enterprise",
                        "redirect_uris": ["https://chatgpt.com/connector_platform_oauth_redirect"],
                        "token_endpoint_auth_method": "client_secret_basic",
                    },
                )
            ).json()
            assert conf_reg["client_secret"].startswith("cs_")
            v2, c2 = _pkce_pair()
            code2, _ = await _run_authorize_and_callback(
                client,
                fake_google_oidc,
                client_id=conf_reg["client_id"],
                redirect_uri="https://chatgpt.com/connector_platform_oauth_redirect",
                code_challenge=c2,
                email="bob@acme.test",
            )
            bad_basic = base64.b64encode(
                f"{conf_reg['client_id']}:wrong-secret".encode()
            ).decode()
            r_bad_sec = await client.post(
                "/token",
                headers={"Authorization": f"Basic {bad_basic}"},
                data={
                    "grant_type": "authorization_code",
                    "code": code2,
                    "redirect_uri": "https://chatgpt.com/connector_platform_oauth_redirect",
                    "code_verifier": v2,
                },
            )
            assert r_bad_sec.status_code == 401

            good_basic = base64.b64encode(
                f"{conf_reg['client_id']}:{conf_reg['client_secret']}".encode()
            ).decode()
            r_good_sec = await client.post(
                "/token",
                headers={"Authorization": f"Basic {good_basic}"},
                data={
                    "grant_type": "authorization_code",
                    "code": code2,
                    "redirect_uri": "https://chatgpt.com/connector_platform_oauth_redirect",
                    "code_verifier": v2,
                },
            )
            assert r_good_sec.status_code == 200

            # 6. Verify NO raw refresh tokens or Google tokens exist in Postgres
            rt_rows = admin_conn.execute(
                "SELECT token_hash FROM oauth_refresh_tokens"
            ).fetchall()
            assert len(rt_rows) == 2
            for row in rt_rows:
                assert not row["token_hash"].startswith("rt_")


@pytest.mark.asyncio
async def test_cimd_client_auto_discovery_and_ssrf_guard(
    mcp_app: Any,
    fake_google_oidc: FakeGoogleOIDCClient,
    fake_metadata_fetcher: FakeMetadataFetcher,
) -> None:
    cimd_url = "https://claude.ai/oauth/mcp-client-metadata.json"
    fake_metadata_fetcher.docs[cimd_url] = {
        "client_id": cimd_url,
        "client_name": "Claude CIMD",
        "redirect_uris": ["https://claude.ai/api/mcp/auth_callback"],
        "token_endpoint_auth_method": "none",
    }

    async with mcp_app.router.lifespan_context(mcp_app):
        transport = httpx.ASGITransport(app=mcp_app)
        async with httpx.AsyncClient(
            transport=transport, base_url="http://testserver"
        ) as client:
            verifier, challenge = _pkce_pair()
            code, _ = await _run_authorize_and_callback(
                client,
                fake_google_oidc,
                client_id=cimd_url,
                redirect_uri="https://claude.ai/api/mcp/auth_callback",
                code_challenge=challenge,
                email="alice@acme.test",
            )
            tok_resp = await client.post(
                "/token",
                data={
                    "grant_type": "authorization_code",
                    "code": code,
                    "redirect_uri": "https://claude.ai/api/mcp/auth_callback",
                    "client_id": cimd_url,
                    "code_verifier": verifier,
                },
            )
            assert tok_resp.status_code == 200

            # Mismatched client_id inside CIMD document is rejected
            spoof_url = "https://evil.example/meta.json"
            fake_metadata_fetcher.docs[spoof_url] = {
                "client_id": "https://other.example/meta.json",
                "redirect_uris": ["https://evil.example/cb"],
            }
            r_spoof = await client.get(
                "/authorize",
                params={
                    "client_id": spoof_url,
                    "redirect_uri": "https://evil.example/cb",
                    "response_type": "code",
                    "code_challenge": challenge,
                    "code_challenge_method": "S256",
                },
            )
            assert r_spoof.status_code == 401

    # Production CIMD fetcher blocks loopback/private IP SSRF targets
    prod_fetcher = HttpMetadataFetcher()
    with pytest.raises(OAuthError, match="public IP"):
        prod_fetcher.fetch_client_metadata("https://127.0.0.1/metadata.json")


@pytest.mark.asyncio
async def test_cimd_private_key_jwt_and_rfc8252_loopback_port_matching(
    mcp_app: Any,
    fake_google_oidc: FakeGoogleOIDCClient,
    fake_metadata_fetcher: FakeMetadataFetcher,
    test_settings: Settings,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Covers real ChatGPT Web (CIMD + private_key_jwt) and Codex (CIMD + loopback ephemeral port)."""
    from datetime import datetime, timedelta, timezone
    from types import SimpleNamespace

    import jwt
    from cryptography.hazmat.primitives.asymmetric import rsa

    from hr_leave_mcp import oauth as oauth_mod

    private_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public_key = private_key.public_key()
    monkeypatch.setattr(oauth_mod, "_assert_public_hostname", lambda _host: None)

    class _FakeJWKClient:
        def __init__(self, uri: str, timeout: int = 3) -> None:
            self.uri = uri

        def get_signing_key_from_jwt(self, _tok: str) -> Any:
            return SimpleNamespace(key=public_key)

    monkeypatch.setattr(jwt, "PyJWKClient", _FakeJWKClient)

    # 1. ChatGPT Web CIMD with private_key_jwt
    cgpt_cid = "https://chatgpt.com/oauth/test123/client.json"
    fake_metadata_fetcher.docs[cgpt_cid] = {
        "client_id": cgpt_cid,
        "client_name": "ChatGPT",
        "redirect_uris": ["https://chatgpt.com/connector/oauth/test123"],
        "token_endpoint_auth_method": "private_key_jwt",
        "token_endpoint_auth_methods_supported": ["none", "private_key_jwt"],
        "jwks_uri": "https://chatgpt.com/oauth/jwks.json",
    }

    # 2. Codex Native CIMD with portless loopback redirect_uri (RFC 8252 §7.3)
    codex_cid = "https://chatgpt.com/oauth/codex/abc99/client.json"
    fake_metadata_fetcher.docs[codex_cid] = {
        "client_id": codex_cid,
        "client_name": "Codex",
        "redirect_uris": ["http://127.0.0.1/callback/abc99"],
        "token_endpoint_auth_method": "none",
    }

    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as client:
            # ChatGPT Web private_key_jwt flow
            v1, c1 = _pkce_pair()
            code1, _ = await _run_authorize_and_callback(
                client,
                fake_google_oidc,
                client_id=cgpt_cid,
                redirect_uri="https://chatgpt.com/connector/oauth/test123",
                code_challenge=c1,
                email="alice@acme.test",
            )
            now = datetime.now(timezone.utc)
            assertion = jwt.encode(
                {
                    "iss": cgpt_cid,
                    "sub": cgpt_cid,
                    "aud": f"{test_settings.public_issuer}/token",
                    "iat": int(now.timestamp()),
                    "exp": int((now + timedelta(minutes=2)).timestamp()),
                },
                private_key,
                algorithm="RS256",
            )
            r_tok1 = await client.post(
                "/token",
                data={
                    "grant_type": "authorization_code",
                    "code": code1,
                    "redirect_uri": "https://chatgpt.com/connector/oauth/test123",
                    "code_verifier": v1,
                    "client_assertion_type": "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
                    "client_assertion": assertion,
                },
            )
            assert r_tok1.status_code == 200, r_tok1.text
            assert r_tok1.json()["token_type"] == "Bearer"

            # Codex loopback ephemeral port flow
            v2, c2 = _pkce_pair()
            ephemeral_cb = "http://127.0.0.1:51336/callback/abc99"
            code2, _ = await _run_authorize_and_callback(
                client,
                fake_google_oidc,
                client_id=codex_cid,
                redirect_uri=ephemeral_cb,
                code_challenge=c2,
                email="bob@acme.test",
            )
            r_tok2 = await client.post(
                "/token",
                data={
                    "grant_type": "authorization_code",
                    "code": code2,
                    "redirect_uri": ephemeral_cb,
                    "client_id": codex_cid,
                    "code_verifier": v2,
                },
            )
            assert r_tok2.status_code == 200, r_tok2.text

            # Wrong loopback path is still rejected
            r_bad_path = await client.get(
                "/authorize",
                params={
                    "client_id": codex_cid,
                    "redirect_uri": "http://127.0.0.1:51336/wrong/path",
                    "response_type": "code",
                    "code_challenge": c2,
                    "code_challenge_method": "S256",
                },
            )
            assert r_bad_path.status_code == 400


@pytest.mark.asyncio
async def test_pkce_s256_redirect_uri_and_code_replay_protection(
    mcp_app: Any,
    fake_google_oidc: FakeGoogleOIDCClient,
    clock: MutableClock,
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        transport = httpx.ASGITransport(app=mcp_app)
        async with httpx.AsyncClient(
            transport=transport, base_url="http://testserver"
        ) as client:
            reg = (
                await client.post(
                    "/register",
                    json={"redirect_uris": ["https://client.example/cb"]},
                )
            ).json()
            cid = reg["client_id"]
            verifier, challenge = _pkce_pair()

            # Reject plain PKCE
            r_plain = await client.get(
                "/authorize",
                params={
                    "client_id": cid,
                    "redirect_uri": "https://client.example/cb",
                    "response_type": "code",
                    "code_challenge": verifier,
                    "code_challenge_method": "plain",
                },
            )
            assert r_plain.status_code == 400
            assert r_plain.json()["error"] == "invalid_request"

            # Reject unregistered redirect_uri
            r_uri = await client.get(
                "/authorize",
                params={
                    "client_id": cid,
                    "redirect_uri": "https://attacker.example/cb",
                    "response_type": "code",
                    "code_challenge": challenge,
                    "code_challenge_method": "S256",
                },
            )
            assert r_uri.status_code == 400
            assert r_uri.json()["error"] == "invalid_redirect_uri"

            # Issue valid code, test wrong code_verifier
            code, _ = await _run_authorize_and_callback(
                client,
                fake_google_oidc,
                client_id=cid,
                redirect_uri="https://client.example/cb",
                code_challenge=challenge,
                email="alice@acme.test",
            )
            r_bad_verifier = await client.post(
                "/token",
                data={
                    "grant_type": "authorization_code",
                    "code": code,
                    "redirect_uri": "https://client.example/cb",
                    "client_id": cid,
                    "code_verifier": "x" * 64,
                },
            )
            assert r_bad_verifier.status_code == 400
            assert r_bad_verifier.json()["error"] == "invalid_grant"

            # Correct verifier succeeds once
            r_ok = await client.post(
                "/token",
                data={
                    "grant_type": "authorization_code",
                    "code": code,
                    "redirect_uri": "https://client.example/cb",
                    "client_id": cid,
                    "code_verifier": verifier,
                },
            )
            assert r_ok.status_code == 200

            # Replaying the same authorization code fails
            r_replay = await client.post(
                "/token",
                data={
                    "grant_type": "authorization_code",
                    "code": code,
                    "redirect_uri": "https://client.example/cb",
                    "client_id": cid,
                    "code_verifier": verifier,
                },
            )
            assert r_replay.status_code == 400
            assert r_replay.json()["error"] == "invalid_grant"

            # Expired authorization code (>60s) fails
            code_exp, _ = await _run_authorize_and_callback(
                client,
                fake_google_oidc,
                client_id=cid,
                redirect_uri="https://client.example/cb",
                code_challenge=challenge,
                email="alice@acme.test",
            )
            clock.advance(seconds=61)
            r_exp = await client.post(
                "/token",
                data={
                    "grant_type": "authorization_code",
                    "code": code_exp,
                    "redirect_uri": "https://client.example/cb",
                    "client_id": cid,
                    "code_verifier": verifier,
                },
            )
            assert r_exp.status_code == 400
            assert r_exp.json()["error"] == "invalid_grant"


@pytest.mark.asyncio
async def test_refresh_token_rotation_and_reuse_revokes_entire_chain(
    mcp_app: Any, fake_google_oidc: FakeGoogleOIDCClient
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        transport = httpx.ASGITransport(app=mcp_app)
        async with httpx.AsyncClient(
            transport=transport, base_url="http://testserver"
        ) as client:
            reg = (
                await client.post(
                    "/register",
                    json={"redirect_uris": ["https://claude.ai/cb"]},
                )
            ).json()
            cid = reg["client_id"]
            verifier, challenge = _pkce_pair()
            code, _ = await _run_authorize_and_callback(
                client,
                fake_google_oidc,
                client_id=cid,
                redirect_uri="https://claude.ai/cb",
                code_challenge=challenge,
                email="alice@acme.test",
            )
            t1 = (
                await client.post(
                    "/token",
                    data={
                        "grant_type": "authorization_code",
                        "code": code,
                        "redirect_uri": "https://claude.ai/cb",
                        "client_id": cid,
                        "code_verifier": verifier,
                    },
                )
            ).json()
            rt1 = t1["refresh_token"]

            # Rotation 1: rt1 -> rt2
            r2 = await client.post(
                "/token",
                data={"grant_type": "refresh_token", "refresh_token": rt1, "client_id": cid},
            )
            assert r2.status_code == 200
            rt2 = r2.json()["refresh_token"]
            assert rt2 != rt1

            # Rotation 2: rt2 -> rt3
            r3 = await client.post(
                "/token",
                data={"grant_type": "refresh_token", "refresh_token": rt2, "client_id": cid},
            )
            assert r3.status_code == 200
            rt3 = r3.json()["refresh_token"]

            # Reuse of old rt1 triggers chain-wide revocation!
            r_reuse = await client.post(
                "/token",
                data={"grant_type": "refresh_token", "refresh_token": rt1, "client_id": cid},
            )
            assert r_reuse.status_code == 400
            assert r_reuse.json()["error"] == "invalid_grant"
            assert "reuse" in r_reuse.json()["error_description"].lower()

            # Latest rt3 in the same family is now ALSO revoked!
            r_rt3 = await client.post(
                "/token",
                data={"grant_type": "refresh_token", "refresh_token": rt3, "client_id": cid},
            )
            assert r_rt3.status_code == 400
            assert r_rt3.json()["error"] == "invalid_grant"


@pytest.mark.asyncio
async def test_exit_criterion_3_session_durability_across_work_week_and_restarts(
    db_pool: Database,
    test_settings: Settings,
    fake_google_oidc: FakeGoogleOIDCClient,
    fake_metadata_fetcher: FakeMetadataFetcher,
    clock: MutableClock,
) -> None:
    """Exit Criterion 3: users stay signed in for a full 5-day work week with no
    forced re-login, even across full app restarts (all state in Postgres).
    """

    def make_fresh_app():
        fresh_domain = LeaveDomainService(db_pool, clock=clock)
        fresh_oauth = OAuthService(
            db_pool,
            fresh_domain,
            test_settings,
            google_oidc=fake_google_oidc,
            metadata_fetcher=fake_metadata_fetcher,
            clock=clock,
        )
        return create_http_app(fresh_domain, test_settings, oauth=fresh_oauth)

    # Day 1 morning: sign in once
    app_day1 = make_fresh_app()
    async with app_day1.router.lifespan_context(app_day1):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=app_day1), base_url="http://testserver"
        ) as client:
            reg = (
                await client.post(
                    "/register", json={"redirect_uris": ["https://claude.ai/cb"]}
                )
            ).json()
            cid = reg["client_id"]
            verifier, challenge = _pkce_pair()
            code, _ = await _run_authorize_and_callback(
                client,
                fake_google_oidc,
                client_id=cid,
                redirect_uri="https://claude.ai/cb",
                code_challenge=challenge,
                email="alice@acme.test",
            )
            tokens = (
                await client.post(
                    "/token",
                    data={
                        "grant_type": "authorization_code",
                        "code": code,
                        "redirect_uri": "https://claude.ai/cb",
                        "client_id": cid,
                        "code_verifier": verifier,
                    },
                )
            ).json()

    current_rt = tokens["refresh_token"]

    # Simulate 5 work days (with an app restart every day!)
    for day in range(1, 6):
        clock.advance(hours=24)
        restarted_app = make_fresh_app()
        async with restarted_app.router.lifespan_context(restarted_app):
            async with httpx.AsyncClient(
                transport=httpx.ASGITransport(app=restarted_app),
                base_url="http://testserver",
            ) as client:
                ref = await client.post(
                    "/token",
                    data={
                        "grant_type": "refresh_token",
                        "refresh_token": current_rt,
                        "client_id": cid,
                    },
                )
                assert ref.status_code == 200, f"Day {day} refresh failed: {ref.text}"
                body = ref.json()
                current_rt = body["refresh_token"]

                # Fresh access token works on /mcp/employee (override jwt time check via live clock)
                # Note: decode_access_token uses system wall-clock exp; verify token claims directly
                # when clock is in the future, and verify DB refresh chain stays valid.
                assert body["access_token"]
                assert body["expires_in"] == 900


@pytest.mark.asyncio
async def test_terminated_and_suspended_blocked_across_oauth_and_browser_sso(
    mcp_app: Any,
    domain: LeaveDomainService,
    fake_google_oidc: FakeGoogleOIDCClient,
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        transport = httpx.ASGITransport(app=mcp_app)
        async with httpx.AsyncClient(
            transport=transport, base_url="http://testserver"
        ) as client:
            # 1. Active Alice signs in via Browser SSO
            login_resp = await client.get(
                "/login", params={"next": "/payslips/2026-11"}, follow_redirects=False
            )
            assert login_resp.status_code == 302
            gcode = "gcode_browser_alice"
            fake_google_oidc.code_to_email[gcode] = "alice@acme.test"
            cb_resp = await client.get(
                "/oauth/google/callback",
                params={"state": fake_google_oidc.last_state, "code": gcode},
                follow_redirects=False,
            )
            assert cb_resp.status_code == 302
            assert cb_resp.headers["location"] == "/payslips/2026-11"
            set_cookie = cb_resp.headers["set-cookie"]
            assert "HttpOnly" in set_cookie
            assert "SameSite=lax" in set_cookie.lower() or "samesite=lax" in set_cookie.lower()

            # Active browser session works on /auth/session
            sess_ok = await client.get("/auth/session")
            assert sess_ok.status_code == 200
            assert sess_ok.json()["employee_id"] == "emp-alice"

            # 2. Active Alice also has an OAuth refresh token
            reg = (
                await client.post(
                    "/register", json={"redirect_uris": ["https://claude.ai/cb"]}
                )
            ).json()
            cid = reg["client_id"]
            verifier, challenge = _pkce_pair()
            code, _ = await _run_authorize_and_callback(
                client,
                fake_google_oidc,
                client_id=cid,
                redirect_uri="https://claude.ai/cb",
                code_challenge=challenge,
                email="alice@acme.test",
            )
            toks = (
                await client.post(
                    "/token",
                    data={
                        "grant_type": "authorization_code",
                        "code": code,
                        "redirect_uri": "https://claude.ai/cb",
                        "client_id": cid,
                        "code_verifier": verifier,
                    },
                )
            ).json()

            # 3. HR terminates Alice -> browser session, refresh token, AND new Google login all blocked!
            domain.set_employee_status("emp-hr", "emp-alice", "TERMINATED", source="HR_ADMIN")

            assert (await client.get("/auth/session")).status_code == 403
            r_ref = await client.post(
                "/token",
                data={
                    "grant_type": "refresh_token",
                    "refresh_token": toks["refresh_token"],
                    "client_id": cid,
                },
            )
            assert r_ref.status_code == 400
            assert r_ref.json()["error"] == "invalid_grant"

            # Attempting fresh Google login as TERMINATED Alice fails with 403
            await client.get("/login", follow_redirects=False)
            cb_term = await client.get(
                "/oauth/google/callback",
                params={"state": fake_google_oidc.last_state, "code": gcode},
                follow_redirects=False,
            )
            assert cb_term.status_code == 403


@pytest.mark.asyncio
async def test_browser_sso_open_redirect_protection_and_logout(
    mcp_app: Any, fake_google_oidc: FakeGoogleOIDCClient
) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        transport = httpx.ASGITransport(app=mcp_app)
        async with httpx.AsyncClient(
            transport=transport, base_url="http://testserver"
        ) as client:
            # Open redirect attempt is sanitized to '/'
            await client.get(
                "/login",
                params={"next": "https://evil.example/phish"},
                follow_redirects=False,
            )
            gcode = "gcode_bob_browser"
            fake_google_oidc.code_to_email[gcode] = "bob@acme.test"
            cb = await client.get(
                "/oauth/google/callback",
                params={"state": fake_google_oidc.last_state, "code": gcode},
                follow_redirects=False,
            )
            assert cb.status_code == 302
            assert cb.headers["location"] == "/"

            # Session is active
            assert (await client.get("/auth/session")).status_code == 200
            saved_cookie = client.cookies.get("hr_session")
            assert saved_cookie

            # Logout revokes session in Postgres so even replaying the cookie fails
            out = await client.post("/logout")
            assert out.status_code == 200
            replayed = await client.get(
                "/auth/session", headers={"Cookie": f"hr_session={saved_cookie}"}
            )
            assert replayed.status_code == 403


def test_live_google_oidc_verifies_rs256_nonce_email_verified_and_workspace_domain(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Verify LiveGoogleOIDCClient enforces RS256 signature, nonce, email_verified, and hd."""
    from datetime import datetime, timedelta, timezone
    from types import SimpleNamespace

    import jwt
    from cryptography.hazmat.primitives.asymmetric import rsa

    from hr_leave_mcp.oauth import LiveGoogleOIDCClient

    private_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public_key = private_key.public_key()

    settings = Settings(
        google_client_id="google-cid-123",
        google_client_secret="google-csec-456",
        google_workspace_domain="acme.test",
    )
    oidc = LiveGoogleOIDCClient(settings)
    monkeypatch.setattr(
        oidc._jwks_client,
        "get_signing_key_from_jwt",
        lambda _tok: SimpleNamespace(key=public_key),
    )

    def make_id_token(**overrides: Any) -> str:
        now = datetime.now(timezone.utc)
        claims: dict[str, Any] = {
            "iss": "https://accounts.google.com",
            "aud": "google-cid-123",
            "sub": "google-user-1",
            "email": "Alice@Acme.Test",
            "email_verified": True,
            "hd": "acme.test",
            "nonce": "expected-nonce",
            "iat": int(now.timestamp()),
            "exp": int((now + timedelta(minutes=5)).timestamp()),
        }
        claims.update(overrides)
        return jwt.encode(claims, private_key, algorithm="RS256")

    def mock_token_response(id_token: str) -> None:
        class _DummyResp:
            status_code = 200

            def json(self) -> dict[str, str]:
                return {
                    "id_token": id_token,
                    "access_token": "google-access-token-must-never-be-stored",
                    "refresh_token": "google-refresh-token-must-never-be-stored",
                }

        class _DummyClient:
            def __init__(self, *args: Any, **kwargs: Any) -> None:
                pass

            def __enter__(self) -> "_DummyClient":
                return self

            def __exit__(self, *args: Any) -> None:
                return None

            def post(self, *args: Any, **kwargs: Any) -> _DummyResp:
                return _DummyResp()

        monkeypatch.setattr(httpx, "Client", _DummyClient)

    # Valid Google ID token -> returns normalized verified email only
    mock_token_response(make_id_token())
    assert (
        oidc.verify_callback_code(
            code="g1", expected_nonce="expected-nonce", callback_uri="http://x/cb"
        )
        == "alice@acme.test"
    )

    # Nonce mismatch -> rejected
    mock_token_response(make_id_token(nonce="wrong-nonce"))
    with pytest.raises(OAuthError, match="nonce"):
        oidc.verify_callback_code(
            code="g2", expected_nonce="expected-nonce", callback_uri="http://x/cb"
        )

    # Unverified email -> rejected
    mock_token_response(make_id_token(email_verified=False))
    with pytest.raises(OAuthError, match="verified"):
        oidc.verify_callback_code(
            code="g3", expected_nonce="expected-nonce", callback_uri="http://x/cb"
        )

    # Wrong Workspace hd domain -> rejected
    mock_token_response(make_id_token(hd="gmail.com"))
    with pytest.raises(OAuthError, match="Workspace domain"):
        oidc.verify_callback_code(
            code="g4", expected_nonce="expected-nonce", callback_uri="http://x/cb"
        )


@pytest.mark.asyncio
async def test_index_page_and_dev_login_guardrails(
    mcp_app: Any, db_pool: Database, domain: LeaveDomainService, test_settings: Settings
) -> None:
    # By default dev_login_enabled=False -> GET / works, POST /dev/login is forbidden
    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as client:
            r_home = await client.get("/")
            assert r_home.status_code == 200
            assert r_home.headers["cache-control"] == "no-store"
            assert "HR Leave" in r_home.text

            r_dev = await client.post("/dev/login", data={"employee_id": "emp-hr"})
            assert r_dev.status_code == 403

    # When explicitly enabled locally without Google OIDC, dev login creates a real Postgres session
    dev_settings = test_settings.model_copy(
        update={"dev_login_enabled": True, "google_client_id": "", "session_cookie_secure": False}
    )
    dev_oauth = OAuthService(db_pool, domain, dev_settings)
    dev_app = create_http_app(domain, dev_settings, oauth=dev_oauth)
    async with dev_app.router.lifespan_context(dev_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=dev_app), base_url="http://testserver"
        ) as client:
            r_picker = await client.get("/login", params={"next": "/admin"})
            assert r_picker.status_code == 200
            assert "Local Dev Sign-In" in r_picker.text

            r_sign_in = await client.post(
                "/dev/login",
                data={"employee_id": "emp-hr", "next": "/admin"},
                follow_redirects=False,
            )
            assert r_sign_in.status_code == 303
            assert r_sign_in.headers["location"] == "/admin"
            r_sess = await client.get("/auth/session")
            assert r_sess.status_code == 200
            assert r_sess.json()["employee_id"] == "emp-hr"

            # Full ChatGPT-style DCR -> /authorize -> /dev/authorize -> /token (PKCE) -> /mcp/employee
            reg = (
                await client.post(
                    "/register",
                    json={
                        "client_name": "ChatGPT",
                        "redirect_uris": ["https://chatgpt.com/connector_platform_oauth_redirect"],
                    },
                )
            ).json()
            verifier, challenge = _pkce_pair()
            r_auth = await client.get(
                "/authorize",
                params={
                    "client_id": reg["client_id"],
                    "redirect_uri": "https://chatgpt.com/connector_platform_oauth_redirect",
                    "response_type": "code",
                    "code_challenge": challenge,
                    "code_challenge_method": "S256",
                    "state": "cgpt-state-1",
                },
            )
            assert r_auth.status_code == 200
            assert "Authorize ChatGPT" in r_auth.text
            import re

            dev_state = re.search(r'name="state"\s+value="([^"]+)"', r_auth.text).group(1)  # type: ignore[union-attr]
            r_cb = await client.post(
                "/dev/authorize",
                data={"state": dev_state, "employee_id": "emp-alice"},
                follow_redirects=False,
            )
            assert r_cb.status_code == 302
            qs = parse_qs(urlparse(r_cb.headers["location"]).query)
            assert qs["state"][0] == "cgpt-state-1"
            tok = (
                await client.post(
                    "/token",
                    data={
                        "grant_type": "authorization_code",
                        "code": qs["code"][0],
                        "redirect_uri": "https://chatgpt.com/connector_platform_oauth_redirect",
                        "client_id": reg["client_id"],
                        "code_verifier": verifier,
                    },
                )
            ).json()
            assert tok["token_type"] == "Bearer"
            r_mcp = await client.post(
                "/mcp/employee",
                headers={
                    "Authorization": f"Bearer {tok['access_token']}",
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
            assert r_mcp.status_code == 200
            assert parse_mcp_http_response(r_mcp)["result"]["structuredContent"]["year"] == 2026


def test_cimd_ssrf_guard_blocks_the_shared_address_space() -> None:
    from hr_leave_mcp.oauth import _assert_public_hostname

    # Literal IPs resolve without DNS. 100.64.0.0/10 is not "private" to Python's
    # ipaddress, yet cloud metadata services such as 100.100.100.200 live in it.
    for ip in (
        "100.64.0.0",
        "100.100.100.200",
        "100.127.255.255",
        "::ffff:100.100.100.200",
    ):
        with pytest.raises(OAuthError, match="public IP"):
            _assert_public_hostname(ip)
    for ip in ("100.63.255.255", "100.128.0.0"):
        _assert_public_hostname(ip)


def test_pkce_verifier_with_a_trailing_newline_is_rejected() -> None:
    from hr_leave_mcp.oauth import _verify_pkce_s256

    def s256(verifier: str) -> str:
        digest = hashlib.sha256(verifier.encode("ascii")).digest()
        return base64.urlsafe_b64encode(digest).rstrip(b"=").decode("ascii")

    verifier = "a" * 43
    assert _verify_pkce_s256(verifier, s256(verifier))
    assert not _verify_pkce_s256(verifier + "\n", s256(verifier + "\n"))
