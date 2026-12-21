"""Add Postgres-backed OAuth 2.1 login states, authorization codes, and browser sessions.

Revision ID: 0002_oauth_flows_and_sessions
Revises: 0001_initial_schema
Create Date: 2026-12-08
"""
from __future__ import annotations

from alembic import op

revision = "0002_oauth_flows_and_sessions"
down_revision = "0001_initial_schema"
branch_labels = None
depends_on = None

UPGRADE_SQL = """
CREATE TABLE oauth_login_states (
  state_hash            VARCHAR(128) PRIMARY KEY,
  nonce                 VARCHAR(128) NOT NULL,
  flow_type             VARCHAR(16)  NOT NULL CHECK (flow_type IN ('MCP_OAUTH', 'BROWSER_SSO')),
  client_id             VARCHAR(255) REFERENCES oauth_clients(client_id) ON DELETE CASCADE,
  redirect_uri          TEXT,
  client_state          TEXT,
  code_challenge        VARCHAR(255),
  code_challenge_method VARCHAR(16),
  scope                 TEXT NOT NULL DEFAULT '',
  resource              TEXT,
  browser_next_url      TEXT,
  expires_at            TIMESTAMPTZ NOT NULL,
  created_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_oauth_login_states_expires_at ON oauth_login_states (expires_at);

CREATE TABLE oauth_authorization_codes (
  code_hash             VARCHAR(128) PRIMARY KEY,
  client_id             VARCHAR(255) NOT NULL REFERENCES oauth_clients(client_id) ON DELETE CASCADE,
  employee_id           VARCHAR(64)  NOT NULL REFERENCES employees(id) ON DELETE CASCADE,
  redirect_uri          TEXT NOT NULL,
  code_challenge        VARCHAR(255) NOT NULL,
  code_challenge_method VARCHAR(16)  NOT NULL CHECK (code_challenge_method = 'S256'),
  scope                 TEXT NOT NULL DEFAULT '',
  resource              TEXT,
  expires_at            TIMESTAMPTZ NOT NULL,
  used_at               TIMESTAMPTZ,
  created_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_oauth_authorization_codes_employee ON oauth_authorization_codes (employee_id);
CREATE INDEX idx_oauth_authorization_codes_expires ON oauth_authorization_codes (expires_at);

CREATE TABLE browser_sessions (
  session_hash VARCHAR(128) PRIMARY KEY,
  employee_id  VARCHAR(64) NOT NULL REFERENCES employees(id) ON DELETE CASCADE,
  expires_at   TIMESTAMPTZ NOT NULL,
  revoked_at   TIMESTAMPTZ,
  created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  last_seen_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_browser_sessions_employee_id ON browser_sessions (employee_id);
CREATE INDEX idx_browser_sessions_expires_at ON browser_sessions (expires_at);

DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'hr_app') THEN
    GRANT SELECT, INSERT, UPDATE, DELETE ON
      oauth_login_states,
      oauth_authorization_codes,
      browser_sessions
    TO hr_app;
  END IF;
END
$$;
"""


def upgrade() -> None:
    op.execute(UPGRADE_SQL)


def downgrade() -> None:
    op.execute(
        """
        DROP TABLE IF EXISTS browser_sessions;
        DROP TABLE IF EXISTS oauth_authorization_codes;
        DROP TABLE IF EXISTS oauth_login_states;
        """
    )
