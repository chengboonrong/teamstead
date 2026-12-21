"""Initial schema: seven core tables plus OAuth and preview tables.

Revision ID: 0001_initial_schema
Revises:
Create Date: 2026-12-08
"""
from __future__ import annotations

from alembic import op

revision = "0001_initial_schema"
down_revision = None
branch_labels = None
depends_on = None

# Verbatim SQL from the product specification (Data model section)
PRD_CORE_TABLES_SQL = """
CREATE TABLE employees (
  id                   VARCHAR(64) PRIMARY KEY,
  work_email           VARCHAR(255) NOT NULL UNIQUE,
  full_name            VARCHAR(255) NOT NULL,
  department           VARCHAR(128) NOT NULL,
  status               VARCHAR(16)  NOT NULL CHECK (status IN ('ACTIVE','SUSPENDED','TERMINATED')),
  reporting_manager_id VARCHAR(64)  REFERENCES employees(id),
  is_hr_admin          BOOLEAN      NOT NULL DEFAULT false,
  updated_at           TIMESTAMPTZ  NOT NULL DEFAULT now(),
  CHECK (reporting_manager_id <> id)
);

CREATE TABLE leave_types (
  code          VARCHAR(32) PRIMARY KEY,        -- e.g. ANNUAL, SICK
  display_name  VARCHAR(64) NOT NULL,
  chat_label    VARCHAR(64) NOT NULL,           -- what managers see in chat, e.g. 'Leave'
  requires_document BOOLEAN NOT NULL DEFAULT false
);

CREATE TABLE leave_balances (
  employee_id   VARCHAR(64) REFERENCES employees(id),
  leave_type    VARCHAR(32) REFERENCES leave_types(code),
  year          INT NOT NULL,
  entitled_days NUMERIC(5,1) NOT NULL,
  used_days     NUMERIC(5,1) NOT NULL DEFAULT 0,
  held_days     NUMERIC(5,1) NOT NULL DEFAULT 0,  -- pending requests
  PRIMARY KEY (employee_id, leave_type, year)
);

CREATE TABLE holidays (
  date DATE PRIMARY KEY,
  name VARCHAR(128) NOT NULL
);

CREATE TABLE leave_requests (
  id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  employee_id   VARCHAR(64) NOT NULL REFERENCES employees(id),
  leave_type    VARCHAR(32) NOT NULL REFERENCES leave_types(code),
  start_date    DATE NOT NULL,
  end_date      DATE NOT NULL,
  half_day      BOOLEAN NOT NULL DEFAULT false,
  working_days  NUMERIC(5,1) NOT NULL,
  reason        TEXT,                            -- never returned to a manager's chat
  status        VARCHAR(24) NOT NULL CHECK (status IN
                  ('PENDING_DOCUMENT','PENDING_APPROVAL','APPROVED','REJECTED','CANCELLED')),
  document_status VARCHAR(16) CHECK (document_status IN ('MISSING','RECEIVED')),
  decided_by    VARCHAR(64) REFERENCES employees(id),
  decision_note TEXT,
  preview_id    UUID NOT NULL UNIQUE,            -- idempotency key
  created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  CHECK (end_date >= start_date),
  CHECK (decided_by IS NULL OR decided_by <> employee_id)
);

CREATE TABLE payslips (
  employee_id VARCHAR(64) NOT NULL REFERENCES employees(id),
  period_id   VARCHAR(16) NOT NULL,              -- e.g. 2026-11
  pay_date    DATE NOT NULL,
  file_key    TEXT NOT NULL,                     -- object storage key of the PDF
  uploaded_by VARCHAR(64) NOT NULL REFERENCES employees(id),
  uploaded_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (employee_id, period_id)
);

CREATE TABLE audit_log (
  event_id        UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  timestamp_utc   TIMESTAMPTZ NOT NULL DEFAULT now(),
  source          VARCHAR(16) NOT NULL,          -- MCP_TOOL | WEB_ROUTE | HR_ADMIN | SYSTEM
  action_name     VARCHAR(64) NOT NULL,
  actor_employee_id VARCHAR(64),
  actor_email     VARCHAR(255),
  client_ip       INET,
  target_record_id TEXT,
  outcome         VARCHAR(24) NOT NULL           -- OK | VALIDATION_ERROR | FORBIDDEN | DOWNLOAD_COMPLETED
);
"""

SUPPORTING_TABLES_SQL = """
CREATE TABLE oauth_clients (
  client_id                  VARCHAR(255) PRIMARY KEY,
  client_name                VARCHAR(255),
  redirect_uris              TEXT[] NOT NULL,
  grant_types                TEXT[] NOT NULL DEFAULT ARRAY['authorization_code', 'refresh_token'],
  response_types             TEXT[] NOT NULL DEFAULT ARRAY['code'],
  token_endpoint_auth_method VARCHAR(32) NOT NULL DEFAULT 'none',
  client_secret_hash         TEXT,
  registration_type          VARCHAR(16) NOT NULL CHECK (registration_type IN ('DCR', 'CIMD', 'STATIC')),
  metadata                   JSONB NOT NULL DEFAULT '{}'::jsonb,
  created_at                 TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at                 TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE oauth_refresh_tokens (
  token_hash       VARCHAR(128) PRIMARY KEY,
  family_id        UUID NOT NULL,
  employee_id      VARCHAR(64) NOT NULL REFERENCES employees(id) ON DELETE CASCADE,
  client_id        VARCHAR(255) NOT NULL REFERENCES oauth_clients(client_id) ON DELETE CASCADE,
  scope            TEXT NOT NULL DEFAULT '',
  expires_at       TIMESTAMPTZ NOT NULL,
  used_at          TIMESTAMPTZ,
  revoked_at       TIMESTAMPTZ,
  replaced_by_hash VARCHAR(128),
  created_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_oauth_refresh_tokens_employee_id ON oauth_refresh_tokens (employee_id);
CREATE INDEX idx_oauth_refresh_tokens_family_id ON oauth_refresh_tokens (family_id);

CREATE TABLE leave_previews (
  id                UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  employee_id       VARCHAR(64) NOT NULL REFERENCES employees(id),
  leave_type        VARCHAR(32) NOT NULL REFERENCES leave_types(code),
  start_date        DATE NOT NULL,
  end_date          DATE NOT NULL,
  half_day          BOOLEAN NOT NULL DEFAULT false,
  working_days      NUMERIC(5,1) NOT NULL,
  requires_document BOOLEAN NOT NULL,
  expires_at        TIMESTAMPTZ NOT NULL,
  created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
  CHECK (end_date >= start_date)
);

CREATE INDEX idx_leave_previews_employee_expires ON leave_previews (employee_id, expires_at);
CREATE INDEX idx_leave_requests_employee_dates ON leave_requests (employee_id, start_date, end_date);
CREATE INDEX idx_employees_reporting_manager ON employees (reporting_manager_id);
"""

APP_ROLE_GRANTS_SQL = """
DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'hr_app') THEN
    GRANT SELECT, INSERT, UPDATE, DELETE ON
      employees,
      leave_types,
      leave_balances,
      holidays,
      leave_requests,
      payslips,
      oauth_clients,
      oauth_refresh_tokens,
      leave_previews
    TO hr_app;

    -- Append-only audit_log for the application DB role
    REVOKE ALL ON audit_log FROM hr_app;
    GRANT SELECT, INSERT ON audit_log TO hr_app;
  END IF;
END
$$;
"""


def upgrade() -> None:
    op.execute(PRD_CORE_TABLES_SQL)
    op.execute(SUPPORTING_TABLES_SQL)
    op.execute(APP_ROLE_GRANTS_SQL)


def downgrade() -> None:
    op.execute(
        """
        DROP TABLE IF EXISTS leave_previews;
        DROP TABLE IF EXISTS oauth_refresh_tokens;
        DROP TABLE IF EXISTS oauth_clients;
        DROP TABLE IF EXISTS audit_log;
        DROP TABLE IF EXISTS payslips;
        DROP TABLE IF EXISTS leave_requests;
        DROP TABLE IF EXISTS holidays;
        DROP TABLE IF EXISTS leave_balances;
        DROP TABLE IF EXISTS leave_types;
        DROP TABLE IF EXISTS employees;
        """
    )
