-- Only on the restored database, before starting any process with the new TOKEN_SECRET.
BEGIN;
DELETE FROM oauth_login_states;
UPDATE browser_sessions SET revoked_at = now() WHERE revoked_at IS NULL;
UPDATE oauth_authorization_codes SET used_at = now() WHERE used_at IS NULL;
UPDATE oauth_refresh_tokens SET revoked_at = now() WHERE revoked_at IS NULL;
INSERT INTO audit_log (source, action_name, outcome)
VALUES ('SYSTEM', 'restore_invalidate_credentials', 'OK');
COMMIT;
