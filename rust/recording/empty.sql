-- Empties every table the app writes (alembic_version stays). db.sh runs it before seed.sql, and
-- alone for a job case that needs an empty database (ADR-023).
TRUNCATE audit_log, browser_sessions, employees, holidays, leave_balances, leave_documents,
  leave_previews, leave_requests, leave_types, oauth_authorization_codes, oauth_clients,
  oauth_login_states, oauth_refresh_tokens, payslips RESTART IDENTITY CASCADE;
