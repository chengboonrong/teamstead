"""Application entrypoint serving OAuth 2.1 AS, browser routes, HR admin, and /mcp/employee."""
from __future__ import annotations

import uvicorn

from hr_leave_mcp.admin_domain import HRAdminDomainService
from hr_leave_mcp.config import Settings, get_settings
from hr_leave_mcp.db import Database
from hr_leave_mcp.domain import LeaveDomainService
from hr_leave_mcp.mcp_server import create_http_app
from hr_leave_mcp.notifications import (
    LoggingEmailTransport,
    SMTPEmailTransport,
    TemplateEmailNotifier,
)
from hr_leave_mcp.oauth import OAuthService
from hr_leave_mcp.storage import LocalPrivateStorage


def _build_notifier(settings: Settings) -> TemplateEmailNotifier:
    if settings.smtp_host:
        transport = SMTPEmailTransport(
            host=settings.smtp_host,
            port=settings.smtp_port,
            from_email=settings.smtp_from_email,
            username=settings.smtp_username,
            password=settings.smtp_password,
            use_tls=settings.smtp_use_tls,
        )
    else:
        transport = LoggingEmailTransport()
    return TemplateEmailNotifier(transport, admin_url=settings.public_issuer)


def build_app():
    settings = get_settings()
    db = Database(settings.database_url)
    storage = LocalPrivateStorage(settings.storage_local_dir)
    notifier = _build_notifier(settings)
    domain = LeaveDomainService(
        db,
        app_base_url=settings.app_base_url,
        notifier=notifier,
        storage=storage,
    )
    admin_domain = HRAdminDomainService(db, domain, storage=storage)
    oauth = OAuthService(db, domain, settings)
    app = create_http_app(domain, settings, oauth=oauth, admin_domain=admin_domain)
    app.state.db = db
    app.state.storage = storage
    app.state.notifier = notifier
    app.state.domain = domain
    app.state.admin_domain = admin_domain
    app.state.oauth = oauth
    return app


def main() -> None:
    settings = get_settings()
    app = build_app()
    try:
        uvicorn.run(app, host=settings.host, port=settings.port)
    finally:
        app.state.db.close()


if __name__ == "__main__":
    main()
