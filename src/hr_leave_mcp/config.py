from __future__ import annotations

from pydantic_settings import BaseSettings, SettingsConfigDict


class Settings(BaseSettings):
    model_config = SettingsConfigDict(env_file=".env", extra="ignore")

    database_url: str = "postgresql://hr_app:hr_app_dev_password@localhost:5439/hr_leave"
    admin_database_url: str = (
        "postgresql://hr_admin:hr_admin_dev_password@localhost:5439/hr_leave"
    )
    token_secret: str = "dev-only-secret-change-in-production-32bytes!"
    token_issuer: str = "http://localhost:8090"
    token_audience: str = "http://localhost:8090/mcp/employee"
    access_token_ttl_seconds: int = 900  # 15 minutes per PRD v1.2
    refresh_token_ttl_seconds: int = 30 * 24 * 3600  # 30 days (exceeds 1-week pilot durability)
    auth_code_ttl_seconds: int = 60  # Single-use authorization code TTL
    login_state_ttl_seconds: int = 600  # 10-minute Google OIDC round-trip state
    browser_session_ttl_seconds: int = 7 * 24 * 3600  # 7-day SSO browser session
    session_cookie_name: str = "hr_session"
    session_cookie_secure: bool = False  # Set True behind public HTTPS
    dev_login_enabled: bool = False  # Local synthetic persona switcher; never enable in prod

    # Google Workspace OIDC (login only; no Google tokens are ever stored)
    google_client_id: str = ""
    google_client_secret: str = ""
    google_workspace_domain: str = ""  # Optional hd restriction, e.g. acme.com
    google_authorization_endpoint: str = "https://accounts.google.com/o/oauth2/v2/auth"
    google_token_endpoint: str = "https://oauth2.googleapis.com/token"
    google_jwks_uri: str = "https://www.googleapis.com/oauth2/v3/certs"

    # Google Workspace Directory reconcile (read-only service account, hourly)
    google_directory_service_account_json: str = ""
    google_directory_delegated_admin: str = ""
    # Changed only to point reconcile at a stand-in server (recording, tests)
    google_directory_users_url: str = "https://admin.googleapis.com/admin/directory/v1/users"
    directory_reconcile_interval_seconds: int = 3600

    # Outbound SMTP email notifications (leave empty for log-only transport in local dev)
    smtp_host: str = ""
    smtp_port: int = 587
    smtp_username: str = ""
    smtp_password: str = ""
    smtp_use_tls: bool = True
    smtp_from_email: str = "hr-leave@localhost"

    app_base_url: str = ""
    storage_local_dir: str = ".local-storage"
    host: str = "0.0.0.0"
    port: int = 8000

    @property
    def public_issuer(self) -> str:
        """Canonical base URL for OAuth metadata and callbacks."""
        return (self.app_base_url or self.token_issuer).rstrip("/")

    @property
    def mcp_resource_url(self) -> str:
        return f"{self.public_issuer}/mcp/employee"


def get_settings() -> Settings:
    return Settings()
