-- Dev-mode fixtures (ADR-023), loaded by `db.sh reset fixtures.sql` after ../recording/fixtures.sql.
-- /dev/authorize deletes the login state it is given once the state check passes, so every case
-- that gets that far has a state of its own. The codes and cookies it issues are random.

-- A client whose name needs HTML escaping, with a redirect URI that already has a query.
INSERT INTO oauth_clients (client_id, client_name, redirect_uris, grant_types, response_types,
                           token_endpoint_auth_method, client_secret_hash, registration_type, metadata,
                           created_at, updated_at)
VALUES ('rec-dev-client', 'Tom & Jerry''s <"Dev"> App', ARRAY['https://client.example.test/cb?tenant=acme'],
        ARRAY['authorization_code', 'refresh_token'], ARRAY['code'], 'none', NULL, 'DCR', '{}',
        '2026-01-01T00:07:00Z', '2026-01-01T00:07:00Z');

-- MCP login states, with the PKCE challenge and resource of ../recording/fixtures.sql.
INSERT INTO oauth_login_states (state_hash, nonce, flow_type, client_id, redirect_uri, client_state,
                                code_challenge, code_challenge_method, scope, resource,
                                browser_next_url, expires_at, created_at)
SELECT encode(sha256(convert_to(raw, 'UTF8')), 'hex'), 'rec-nonce-dev', 'MCP_OAUTH', client_id, redirect_uri,
       client_state,
       rtrim(translate(encode(sha256(convert_to('rec-verifier-0123456789-abcdefghijklmnopqrstuvwxyz', 'UTF8')), 'base64'), '+/', '-_'), '='),
       'S256', 'mcp:employee', 'http://hr.example.test/mcp/employee', NULL, expires_at::timestamptz,
       '2026-01-01T00:00:00Z'
FROM (VALUES
  ('rec-dev-alice', 'rec-public-client', 'http://127.0.0.1:33418/callback', 'dev-state-1', '2100-01-01T00:00:00Z'),
  ('rec-dev-expired', 'rec-public-client', 'http://127.0.0.1:33418/callback', 'dev-state-2', '2000-01-01T00:00:00Z'),
  ('rec-dev-sam', 'rec-public-client', 'http://127.0.0.1:33418/callback', 'dev-state-3', '2100-01-01T00:00:00Z'),
  ('rec-dev-unknown', 'rec-public-client', 'http://127.0.0.1:33418/callback', 'dev-state-4', '2100-01-01T00:00:00Z'),
  ('rec-dev-padded', 'rec-public-client', 'http://127.0.0.1:33418/callback', 'dev-state-5', '2100-01-01T00:00:00Z'),
  ('rec-dev-nostate', 'rec-public-client', 'http://127.0.0.1:33418/callback', NULL, '2100-01-01T00:00:00Z'),
  ('rec-dev-query', 'rec-dev-client', 'https://client.example.test/cb?tenant=acme', 'dev-state-7', '2100-01-01T00:00:00Z')
) AS f(raw, client_id, redirect_uri, client_state, expires_at);

-- Keep the self-cancellation and invalid object keys out of the main lists and audit pages.
UPDATE leave_requests SET employee_id = 'emp-hr' WHERE id = '5eed0000-0000-8000-8000-000000000104';
UPDATE leave_previews SET employee_id = 'emp-hr' WHERE id = '5eed0000-0000-8000-8000-000000000204';
INSERT INTO payslips (employee_id, period_id, pay_date, file_key, uploaded_by, uploaded_at)
VALUES ('emp-alice', '2026-07', '2026-07-28', '/bad.pdf', 'emp-hr', '2026-07-28T08:00:00Z'),
       ('emp-alice', '2026-08', '2026-08-28', '../bad.pdf', 'emp-hr', '2026-08-28T08:00:00Z');
