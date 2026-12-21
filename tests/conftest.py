from __future__ import annotations

import json
import os
import re
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from typing import Any

import httpx
import psycopg
import pytest
from alembic import command
from alembic.config import Config
from psycopg.rows import dict_row

from hr_leave_mcp.admin_domain import HRAdminDomainService
from hr_leave_mcp.auth import issue_access_token
from hr_leave_mcp.config import Settings
from hr_leave_mcp.db import Database
from hr_leave_mcp.domain import LeaveDomainService
from hr_leave_mcp.mcp_server import create_http_app
from hr_leave_mcp.oauth import OAuthError, OAuthService
from hr_leave_mcp.seed import seed_synthetic_data
from hr_leave_mcp.storage import LocalPrivateStorage

# Only the isolated CI and local test Compose projects may run destructive fixtures.
_TEST_DSN = re.compile(
    r"postgresql://(hr_admin|hr_app):[A-Za-z0-9_-]+@"
    r"(localhost|127\.0\.0\.1):(55439|55450)/hr_leave"
)


@dataclass
class MutableClock:
    current: datetime = field(default_factory=lambda: datetime.now(timezone.utc))

    def __call__(self) -> datetime:
        return self.current

    def advance(self, **kwargs: float) -> datetime:
        self.current = self.current + timedelta(**kwargs)
        return self.current


class SpyEmailNotifier:
    """In-memory spy for testing notification triggers without real email delivery."""

    def __init__(self) -> None:
        self.submissions: list[dict[str, Any]] = []
        self.decisions: list[dict[str, Any]] = []
        self.cancellations: list[dict[str, Any]] = []

    def on_submission(self, **kwargs: Any) -> None:
        self.submissions.append(kwargs)

    def on_decision(self, **kwargs: Any) -> None:
        self.decisions.append(kwargs)

    def on_cancellation(self, **kwargs: Any) -> None:
        self.cancellations.append(kwargs)


@pytest.fixture(scope="session")
def test_settings() -> Settings:
    app = os.environ.get("DATABASE_URL", "")
    admin = os.environ.get("ADMIN_DATABASE_URL", "")
    app_match = _TEST_DSN.fullmatch(app)
    admin_match = _TEST_DSN.fullmatch(admin)
    if (
        os.environ.get("HR_ALLOW_TEST_TRUNCATE") != "1"
        or not app_match
        or not admin_match
        or app_match[1] != "hr_app"
        or admin_match[1] != "hr_admin"
        or app_match.groups()[1:] != admin_match.groups()[1:]
        or "PGHOSTADDR" in os.environ
        or "PGSERVICE" in os.environ
    ):
        pytest.exit(
            "Refusing to migrate or truncate. Set HR_ALLOW_TEST_TRUNCATE=1 and both "
            "DSNs for the same disposable loopback database (see README).",
            returncode=4,
        )
    return Settings(
        database_url=app,
        admin_database_url=admin,
        token_secret="test-secret-for-automated-suite-32bytes!",
        app_base_url="",
    )


def require_disposable_database(conn: psycopg.Connection) -> None:
    # A development volume could be published on an allowed test port.
    row = conn.execute(
        "SELECT pg_catalog.shobj_description(oid, 'pg_database') AS marker "
        "FROM pg_catalog.pg_database "
        "WHERE datname OPERATOR(pg_catalog.=) pg_catalog.current_database()"
    ).fetchone()
    if not row or row["marker"] != "hr-leave-disposable-test":
        pytest.exit(
            "Refusing to migrate or truncate an unmarked database. "
            "Create a fresh disposable test project (see README).",
            returncode=4,
        )


@pytest.fixture(scope="session", autouse=True)
def apply_migrations(test_settings: Settings) -> None:
    with psycopg.connect(test_settings.admin_database_url, row_factory=dict_row) as conn:
        require_disposable_database(conn)
    os.environ["ADMIN_DATABASE_URL"] = test_settings.admin_database_url
    alembic_cfg = Config("alembic.ini")
    command.upgrade(alembic_cfg, "head")


@pytest.fixture(scope="session")
def db_pool(test_settings: Settings) -> Database:
    db = Database(test_settings.database_url, min_size=1, max_size=10)
    yield db
    db.close()


@pytest.fixture()
def admin_conn(test_settings: Settings):
    with psycopg.connect(
        test_settings.admin_database_url, row_factory=dict_row, autocommit=True
    ) as conn:
        require_disposable_database(conn)
        yield conn


class FakeGoogleOIDCClient:
    """Deterministic Google OIDC test double (zero network calls)."""

    def __init__(self) -> None:
        self.code_to_email: dict[str, str] = {}
        self.last_state: str | None = None
        self.last_nonce: str | None = None
        self.last_callback_uri: str | None = None

    def build_authorization_url(
        self, *, state: str, nonce: str, callback_uri: str
    ) -> str:
        self.last_state = state
        self.last_nonce = nonce
        self.last_callback_uri = callback_uri
        return f"https://accounts.google.test/auth?state={state}&nonce={nonce}"

    def verify_callback_code(
        self, *, code: str, expected_nonce: str, callback_uri: str
    ) -> str:
        if code not in self.code_to_email:
            raise OAuthError("access_denied", "Invalid Google code.", status_code=401)
        return self.code_to_email[code]


class FakeMetadataFetcher:
    """Deterministic CIMD fetcher test double."""

    def __init__(self) -> None:
        self.docs: dict[str, dict[str, Any]] = {}

    def fetch_client_metadata(self, client_id_url: str) -> dict[str, Any]:
        if client_id_url not in self.docs:
            raise OAuthError("invalid_client", "CIMD document not found.", status_code=401)
        return self.docs[client_id_url]


@pytest.fixture()
def storage(tmp_path) -> LocalPrivateStorage:
    return LocalPrivateStorage(tmp_path / "private-storage")


@pytest.fixture(autouse=True)
def reset_and_seed_db(
    admin_conn: psycopg.Connection, storage: LocalPrivateStorage
) -> None:
    """Reset all tables and reload fresh synthetic seed data before each test."""
    admin_conn.execute(
        """
        TRUNCATE TABLE
          audit_log,
          leave_documents,
          browser_sessions,
          oauth_authorization_codes,
          oauth_login_states,
          leave_previews,
          oauth_refresh_tokens,
          oauth_clients,
          payslips,
          leave_requests,
          leave_balances,
          holidays,
          leave_types,
          employees
        RESTART IDENTITY CASCADE
        """
    )
    seed_synthetic_data(admin_conn, storage=storage)


@pytest.fixture()
def clock() -> MutableClock:
    return MutableClock()


@pytest.fixture()
def notifier() -> SpyEmailNotifier:
    return SpyEmailNotifier()


@pytest.fixture()
def fake_google_oidc() -> FakeGoogleOIDCClient:
    return FakeGoogleOIDCClient()


@pytest.fixture()
def fake_metadata_fetcher() -> FakeMetadataFetcher:
    return FakeMetadataFetcher()


@pytest.fixture()
def domain(
    db_pool: Database,
    clock: MutableClock,
    notifier: SpyEmailNotifier,
    storage: LocalPrivateStorage,
) -> LeaveDomainService:
    return LeaveDomainService(
        db_pool, app_base_url="", clock=clock, notifier=notifier, storage=storage
    )


@pytest.fixture()
def oauth_service(
    db_pool: Database,
    domain: LeaveDomainService,
    test_settings: Settings,
    fake_google_oidc: FakeGoogleOIDCClient,
    fake_metadata_fetcher: FakeMetadataFetcher,
    clock: MutableClock,
) -> OAuthService:
    return OAuthService(
        db_pool,
        domain,
        test_settings,
        google_oidc=fake_google_oidc,
        metadata_fetcher=fake_metadata_fetcher,
        clock=clock,
    )


@pytest.fixture()
def admin_domain(
    db_pool: Database,
    domain: LeaveDomainService,
    storage: LocalPrivateStorage,
) -> HRAdminDomainService:
    return HRAdminDomainService(db_pool, domain, storage=storage)


@pytest.fixture()
def mcp_app(
    domain: LeaveDomainService,
    test_settings: Settings,
    oauth_service: OAuthService,
    admin_domain: HRAdminDomainService,
):
    return create_http_app(
        domain, test_settings, oauth=oauth_service, admin_domain=admin_domain
    )


def parse_mcp_http_response(response: httpx.Response) -> dict[str, Any]:
    """Parse Streamable HTTP response (either application/json or text/event-stream)."""
    content_type = response.headers.get("content-type", "")
    if "application/json" in content_type:
        return response.json()
    for line in response.text.splitlines():
        if line.startswith("data: "):
            return json.loads(line[6:])
    raise AssertionError(
        f"Could not parse MCP response (status={response.status_code}): {response.text}"
    )


class MCPTestClient:
    """Helper for making authenticated Streamable HTTP requests to /mcp/employee."""

    def __init__(self, app: Any, settings: Settings) -> None:
        self._app = app
        self._settings = settings

    async def post_raw(
        self,
        payload: dict[str, Any],
        *,
        employee_id: str | None = None,
        bearer_token: str | None = None,
        client_ip: str = "198.51.100.10",
    ) -> httpx.Response:
        headers = {
            "Accept": "application/json, text/event-stream",
            "Content-Type": "application/json",
            "X-Forwarded-For": client_ip,
        }
        if bearer_token is not None:
            headers["Authorization"] = f"Bearer {bearer_token}"
        elif employee_id is not None:
            token = issue_access_token(employee_id, self._settings)
            headers["Authorization"] = f"Bearer {token}"

        async with self._app.router.lifespan_context(self._app):
            transport = httpx.ASGITransport(app=self._app)
            async with httpx.AsyncClient(
                transport=transport, base_url="http://testserver"
            ) as client:
                return await client.post("/mcp/employee", headers=headers, json=payload)

    async def list_tools(self, employee_id: str) -> list[dict[str, Any]]:
        resp = await self.post_raw(
            {"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
            employee_id=employee_id,
        )
        assert resp.status_code == 200, resp.text
        parsed = parse_mcp_http_response(resp)
        return parsed["result"]["tools"]

    async def call_tool(
        self,
        employee_id: str,
        tool_name: str,
        arguments: dict[str, Any] | None = None,
        *,
        bearer_token: str | None = None,
    ) -> tuple[int, dict[str, Any], str]:
        resp = await self.post_raw(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": tool_name, "arguments": arguments or {}},
            },
            employee_id=None if bearer_token is not None else employee_id,
            bearer_token=bearer_token,
        )
        raw_text = resp.text
        if resp.status_code != 200:
            return resp.status_code, resp.json(), raw_text
        return resp.status_code, parse_mcp_http_response(resp), raw_text


@pytest.fixture()
def mcp_client(mcp_app: Any, test_settings: Settings) -> MCPTestClient:
    return MCPTestClient(mcp_app, test_settings)
