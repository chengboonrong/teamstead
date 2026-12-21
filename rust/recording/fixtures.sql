-- Fixed credentials and leave data for recording (ADR-020), loaded after seed.sql. Raw values
-- are fixed strings that make_inputs.py sends; the app stores only their SHA-256 hex, as here.
-- Fixed UUIDs use version 8 (5eed0000-0000-8000-8000-...), so the v4-only normalizer leaves
-- them compared: previews ...0000000000NN, leave requests ...0000000001NN (backed by previews
-- ...0000000002NN), refresh token families ...0000000003NN.
-- Times are explicit and distinct wherever the app sorts by them.

CREATE TEMPORARY TABLE f_const AS SELECT
  'http://hr.example.test/mcp/employee'::text AS resource,
  -- PKCE S256 of the verifier rec-verifier-0123456789-abcdefghijklmnopqrstuvwxyz
  rtrim(translate(encode(sha256(convert_to('rec-verifier-0123456789-abcdefghijklmnopqrstuvwxyz', 'UTF8')), 'base64'), '+/', '-_'), '=') AS challenge;

CREATE FUNCTION pg_temp.h(raw text) RETURNS text LANGUAGE sql IMMUTABLE
  AS $$ SELECT encode(sha256(convert_to(raw, 'UTF8')), 'hex') $$;

CREATE FUNCTION pg_temp.u(n text) RETURNS uuid LANGUAGE sql IMMUTABLE
  AS $$ SELECT ('5eed0000-0000-8000-8000-' || lpad(n, 12, '0'))::uuid $$;

-- Two more people, for the status checks: one suspended, one terminated.
INSERT INTO employees (id, work_email, full_name, department, status, reporting_manager_id, is_hr_admin, updated_at)
VALUES ('emp-sam', 'sam@acme.test', 'Sam Lee', 'Engineering', 'SUSPENDED', 'emp-mgr-a', false, '2026-01-01T00:00:00Z'),
       ('emp-tess', 'tess@acme.test', 'Tess Ong', 'Design', 'TERMINATED', 'emp-mgr-b', false, '2026-01-01T00:00:00Z');
INSERT INTO leave_balances (employee_id, leave_type, year, entitled_days, used_days, held_days)
SELECT 'emp-sam', leave_type, year, entitled_days, 0.0, 0.0
FROM leave_balances WHERE employee_id = 'emp-alice';

-- Browser sessions: cookie hr_session=rec-session-<who>.
INSERT INTO browser_sessions (session_hash, employee_id, expires_at, revoked_at, created_at, last_seen_at)
SELECT pg_temp.h('rec-session-' || who), employee_id, expires_at::timestamptz, revoked_at::timestamptz,
       '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
FROM (VALUES
  ('alice', 'emp-alice', '2100-01-01T00:00:00Z', NULL),
  ('bob', 'emp-bob', '2100-01-01T00:00:00Z', NULL),
  ('carol', 'emp-carol', '2100-01-01T00:00:00Z', NULL),
  ('mgr-a', 'emp-mgr-a', '2100-01-01T00:00:00Z', NULL),
  ('mgr-b', 'emp-mgr-b', '2100-01-01T00:00:00Z', NULL),
  ('hr', 'emp-hr', '2100-01-01T00:00:00Z', NULL),
  ('ceo', 'emp-ceo', '2100-01-01T00:00:00Z', NULL),
  ('sam', 'emp-sam', '2100-01-01T00:00:00Z', NULL),
  ('tess', 'emp-tess', '2100-01-01T00:00:00Z', NULL),
  ('logout', 'emp-alice', '2100-01-01T00:00:00Z', NULL),
  ('expired', 'emp-alice', '2000-01-01T00:00:00Z', NULL),
  ('revoked', 'emp-bob', '2100-01-01T00:00:00Z', '2026-01-01T00:00:00Z')
) AS f(who, employee_id, expires_at, revoked_at);

-- OAuth clients. DCR and STATIC rows behave alike; CIMD rows are documents fetched earlier.
INSERT INTO oauth_clients (client_id, client_name, redirect_uris, grant_types, response_types,
                           token_endpoint_auth_method, client_secret_hash, registration_type, metadata,
                           created_at, updated_at)
VALUES
  ('rec-public-client', 'Recording Client', ARRAY['http://127.0.0.1/callback', 'https://client.example.test/cb'],
   ARRAY['authorization_code', 'refresh_token'], ARRAY['code'], 'none', NULL, 'DCR', '{}', '2026-01-01T00:01:00Z', '2026-01-01T00:01:00Z'),
  ('rec-secret-client', 'Secret Client', ARRAY['https://client.example.test/cb'],
   ARRAY['authorization_code', 'refresh_token'], ARRAY['code'], 'client_secret_post',
   pg_temp.h('rec-client-secret'), 'DCR', '{}', '2026-01-01T00:02:00Z', '2026-01-01T00:02:00Z'),
  ('rec-basic-client', NULL, ARRAY['https://client.example.test/cb'],
   ARRAY['authorization_code', 'refresh_token'], ARRAY['code'], 'client_secret_basic',
   pg_temp.h('rec-basic-secret'), 'STATIC', '{}', '2026-01-01T00:03:00Z', '2026-01-01T00:03:00Z'),
  ('https://client.example.test/oauth/client.json', 'CIMD Client', ARRAY['https://client.example.test/cb'],
   ARRAY['authorization_code', 'refresh_token'], ARRAY['code'], 'none', NULL, 'CIMD', '{}', '2026-01-01T00:04:00Z', '2026-01-01T00:04:00Z'),
  ('https://keys.example.invalid/oauth/client.json', 'CIMD Key Client', ARRAY['https://keys.example.invalid/cb'],
   ARRAY['authorization_code', 'refresh_token'], ARRAY['code'], 'private_key_jwt', NULL, 'CIMD',
   '{"jwks_uri": "https://keys.example.invalid/jwks.json"}', '2026-01-01T00:05:00Z', '2026-01-01T00:05:00Z'),
  ('https://badkeys.example.test/oauth/client.json', NULL, ARRAY['https://badkeys.example.test/cb'],
   ARRAY['authorization_code', 'refresh_token'], ARRAY['code'], 'private_key_jwt', NULL, 'CIMD',
   '{"jwks_uri": "https:///keys"}', '2026-01-01T00:08:00Z', '2026-01-01T00:08:00Z'),
  ('https://nokeys.example.test/oauth/client.json', NULL, ARRAY['https://nokeys.example.test/cb'],
   ARRAY['authorization_code', 'refresh_token'], ARRAY['code'], 'private_key_jwt', NULL, 'CIMD',
   '{"token_endpoint_auth_methods_supported": ["private_key_jwt"]}', '2026-01-01T00:06:00Z', '2026-01-01T00:06:00Z');

-- Login states for the Google callback; the canned ID token carries nonce rec-nonce-google.
INSERT INTO oauth_login_states (state_hash, nonce, flow_type, client_id, redirect_uri, client_state,
                                code_challenge, code_challenge_method, scope, resource,
                                browser_next_url, expires_at, created_at)
SELECT pg_temp.h(raw), nonce, flow, client_id, redirect_uri, client_state,
       CASE WHEN flow = 'MCP_OAUTH' THEN c.challenge END, CASE WHEN flow = 'MCP_OAUTH' THEN 'S256' END,
       scope, CASE WHEN flow = 'MCP_OAUTH' THEN c.resource END, next_url, expires_at::timestamptz,
       '2026-01-01T00:00:00Z'
FROM f_const c, (VALUES
  ('rec-state-inactive', 'rec-nonce-google', 'BROWSER_SSO', NULL, NULL, NULL, '', '/', '2100-01-01T00:00:00Z'),
  ('rec-state-browser', 'rec-nonce-google', 'BROWSER_SSO', NULL, NULL, NULL, '', '/admin', '2100-01-01T00:00:00Z'),
  ('rec-state-mcp', 'rec-nonce-google', 'MCP_OAUTH', 'rec-public-client', 'http://127.0.0.1:33418/callback',
   'client-state-1', 'mcp:employee', NULL, '2100-01-01T00:00:00Z'),
  ('rec-state-nonce', 'rec-nonce-other', 'BROWSER_SSO', NULL, NULL, NULL, '', '/', '2100-01-01T00:00:00Z'),
  ('rec-state-expired', 'rec-nonce-google', 'BROWSER_SSO', NULL, NULL, NULL, '', '/', '2000-01-01T00:00:00Z')
) AS f(raw, nonce, flow, client_id, redirect_uri, client_state, scope, next_url, expires_at);

-- Authorization codes, all with the PKCE challenge above.
INSERT INTO oauth_authorization_codes (code_hash, client_id, employee_id, redirect_uri, code_challenge,
                                       code_challenge_method, scope, resource, expires_at, used_at, created_at)
SELECT pg_temp.h(raw), client_id, employee_id, redirect_uri, c.challenge, 'S256', 'mcp:employee',
       c.resource, expires_at::timestamptz, used_at::timestamptz, '2026-01-01T00:00:00Z'
FROM f_const c, (VALUES
  ('rec-code-valid', 'rec-public-client', 'emp-alice', 'http://127.0.0.1:33418/callback', '2100-01-01T00:00:00Z', NULL),
  ('rec-code-json', 'rec-public-client', 'emp-bob', 'http://127.0.0.1:33418/callback', '2100-01-01T00:00:00Z', NULL),
  ('rec-code-used', 'rec-public-client', 'emp-alice', 'http://127.0.0.1:33418/callback', '2100-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
  ('rec-code-expired', 'rec-public-client', 'emp-alice', 'http://127.0.0.1:33418/callback', '2000-01-01T00:00:00Z', NULL),
  ('rec-code-pkce', 'rec-public-client', 'emp-alice', 'http://127.0.0.1:33418/callback', '2100-01-01T00:00:00Z', NULL),
  ('rec-code-secret', 'rec-secret-client', 'emp-bob', 'https://client.example.test/cb', '2100-01-01T00:00:00Z', NULL),
  ('rec-code-basic', 'rec-basic-client', 'emp-carol', 'https://client.example.test/cb', '2100-01-01T00:00:00Z', NULL),
  ('rec-code-sam', 'rec-public-client', 'emp-sam', 'http://127.0.0.1:33418/callback', '2100-01-01T00:00:00Z', NULL)
) AS f(raw, client_id, employee_id, redirect_uri, expires_at, used_at);

-- Refresh tokens; rec-refresh-used was rotated to rec-refresh-next, so presenting it again is reuse.
INSERT INTO oauth_refresh_tokens (token_hash, family_id, employee_id, client_id, scope, expires_at,
                                  used_at, replaced_by_hash, created_at)
SELECT pg_temp.h(raw), pg_temp.u(family), employee_id, client_id, 'mcp:employee', expires_at::timestamptz,
       used_at::timestamptz, CASE WHEN next IS NOT NULL THEN pg_temp.h(next) END, '2026-01-01T00:00:00Z'
FROM (VALUES
  ('rec-refresh-valid', '301', 'emp-alice', 'rec-public-client', '2100-01-01T00:00:00Z', NULL, NULL),
  ('rec-refresh-used', '302', 'emp-alice', 'rec-public-client', '2100-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'rec-refresh-next'),
  ('rec-refresh-next', '302', 'emp-alice', 'rec-public-client', '2100-01-01T00:00:00Z', NULL, NULL),
  ('rec-refresh-expired', '303', 'emp-bob', 'rec-public-client', '2000-01-01T00:00:00Z', NULL, NULL),
  ('rec-refresh-sam', '304', 'emp-sam', 'rec-public-client', '2100-01-01T00:00:00Z', NULL, NULL),
  ('rec-refresh-secret', '305', 'emp-bob', 'rec-secret-client', '2100-01-01T00:00:00Z', NULL, NULL)
) AS f(raw, family, employee_id, client_id, expires_at, used_at, next);

-- Leave requests in every state, each backed by its own used preview.
CREATE TEMPORARY TABLE f_requests (n text, employee_id text, leave_type text, start_date date, end_date date,
  working_days numeric, reason text, status text, document_status text, decided_by text, decision_note text,
  created_at timestamptz);
INSERT INTO f_requests VALUES
  ('101', 'emp-alice', 'ANNUAL', '2026-01-12', '2026-01-13', 2.0, 'Family trip', 'PENDING_APPROVAL', NULL, NULL, NULL, '2026-01-02T09:00:00Z'),
  ('102', 'emp-alice', 'ANNUAL', '2026-01-19', '2026-01-19', 1.0, 'Errands', 'PENDING_APPROVAL', NULL, NULL, NULL, '2026-01-03T09:00:00Z'),
  ('103', 'emp-alice', 'SICK', '2026-01-26', '2026-01-26', 1.0, 'Flu', 'PENDING_DOCUMENT', 'MISSING', NULL, NULL, '2026-01-04T09:00:00Z'),
  ('104', 'emp-bob', 'ANNUAL', '2026-02-02', '2026-02-04', 3.0, 'Holiday', 'APPROVED', NULL, 'emp-mgr-a', 'Enjoy', '2026-01-05T09:00:00Z'),
  ('105', 'emp-bob', 'ANNUAL', '2026-02-09', '2026-02-09', 1.0, NULL, 'PENDING_APPROVAL', NULL, NULL, NULL, '2026-01-06T09:00:00Z'),
  ('106', 'emp-carol', 'ANNUAL', '2026-02-10', '2026-02-10', 1.0, 'Moving house', 'PENDING_APPROVAL', NULL, NULL, NULL, '2026-01-07T09:00:00Z'),
  ('107', 'emp-ceo', 'ANNUAL', '2026-02-16', '2026-02-16', 1.0, 'Board travel', 'PENDING_APPROVAL', NULL, NULL, NULL, '2026-01-08T09:00:00Z'),
  ('108', 'emp-alice', 'HOSPITALISATION', '2026-02-23', '2026-02-24', 2.0, 'Surgery', 'PENDING_DOCUMENT', 'MISSING', NULL, NULL, '2026-01-09T09:00:00Z'),
  ('109', 'emp-bob', 'ANNUAL', '2026-01-05', '2026-01-05', 1.0, 'Offsite', 'REJECTED', NULL, 'emp-mgr-a', 'Team offsite that day', '2026-01-01T09:00:00Z'),
  ('10a', 'emp-alice', 'ANNUAL', '2026-01-07', '2026-01-07', 1.0, NULL, 'CANCELLED', NULL, NULL, 'Plans changed', '2026-01-01T10:00:00Z'),
  ('10b', 'emp-alice', 'ANNUAL', '2026-01-05', '2026-01-05', 1.0, 'New year break', 'APPROVED', NULL, 'emp-mgr-a', NULL, '2026-01-01T11:00:00Z'),
  ('10c', 'emp-bob', 'SICK', '2026-01-20', '2026-01-20', 1.0, 'Clinic visit', 'PENDING_APPROVAL', 'RECEIVED', NULL, NULL, '2026-01-10T09:00:00Z'),
  ('10d', 'emp-sam', 'ANNUAL', '2026-02-18', '2026-02-18', 1.0, NULL, 'PENDING_APPROVAL', NULL, NULL, NULL, '2026-01-11T09:00:00Z'),
  ('10e', 'emp-alice', 'COMPASSIONATE', '2026-03-23', '2026-03-23', 1.0, 'Funeral', 'PENDING_DOCUMENT', 'MISSING', NULL, NULL, '2026-01-12T09:00:00Z');

INSERT INTO leave_previews (id, employee_id, leave_type, start_date, end_date, half_day, working_days,
                            requires_document, expires_at, created_at)
SELECT pg_temp.u('2' || substr(r.n, 2)), r.employee_id, r.leave_type, r.start_date, r.end_date, false,
       r.working_days, t.requires_document, r.created_at + interval '9 minutes', r.created_at - interval '1 minute'
FROM f_requests r JOIN leave_types t ON t.code = r.leave_type;

INSERT INTO leave_requests (id, employee_id, leave_type, start_date, end_date, half_day, working_days, reason,
                            status, document_status, decided_by, decision_note, preview_id, created_at)
SELECT pg_temp.u(r.n), r.employee_id, r.leave_type, r.start_date, r.end_date, false, r.working_days, r.reason,
       r.status, r.document_status, r.decided_by, r.decision_note, pg_temp.u('2' || substr(r.n, 2)), r.created_at
FROM f_requests r;

-- Balances follow the requests: pending ones hold their days, approved ones use them.
UPDATE leave_balances b
SET held_days = b.held_days + s.held, used_days = b.used_days + s.used
FROM (SELECT employee_id, leave_type, extract(year FROM start_date)::int AS year,
             coalesce(sum(working_days) FILTER (WHERE status IN ('PENDING_DOCUMENT', 'PENDING_APPROVAL')), 0) AS held,
             coalesce(sum(working_days) FILTER (WHERE status = 'APPROVED'), 0) AS used
      FROM f_requests GROUP BY 1, 2, 3) s
WHERE b.employee_id = s.employee_id AND b.leave_type = s.leave_type AND b.year = s.year;

-- Previews to submit, unused. 002 has expired; 006 stored 5.0 days, but 1 May is a holiday.
INSERT INTO leave_previews (id, employee_id, leave_type, start_date, end_date, half_day, working_days,
                            requires_document, expires_at, created_at)
SELECT pg_temp.u(n), employee_id, leave_type, start_date::date, end_date::date, half_day, working_days,
       requires_document, expires_at::timestamptz, '2026-01-20T09:00:00Z'::timestamptz + (n::int * interval '1 minute')
FROM (VALUES
  ('001', 'emp-alice', 'ANNUAL', '2026-03-02', '2026-03-04', false, 3.0, false, '2100-01-01T00:00:00Z'),
  ('002', 'emp-alice', 'ANNUAL', '2026-03-09', '2026-03-09', false, 1.0, false, '2000-01-01T00:00:00Z'),
  ('003', 'emp-bob', 'ANNUAL', '2026-04-06', '2026-04-07', false, 2.0, false, '2100-01-01T00:00:00Z'),
  ('004', 'emp-alice', 'SICK', '2026-02-16', '2026-02-17', false, 2.0, true, '2100-01-01T00:00:00Z'),
  ('005', 'emp-alice', 'ANNUAL', '2026-03-03', '2026-03-03', false, 1.0, false, '2100-01-01T00:00:00Z'),
  ('006', 'emp-alice', 'ANNUAL', '2026-04-27', '2026-05-01', false, 5.0, false, '2100-01-01T00:00:00Z'),
  ('007', 'emp-ceo', 'ANNUAL', '2026-06-01', '2026-06-02', false, 2.0, false, '2100-01-01T00:00:00Z'),
  ('008', 'emp-alice', 'ANNUAL', '2026-05-04', '2026-05-04', true, 0.5, false, '2100-01-01T00:00:00Z'),
  -- Saturday with a zero-day preview, then a weekday in a year without a balance.
  ('010', 'emp-alice', 'ANNUAL', '2026-03-07', '2026-03-07', false, 0.0, false, '2100-01-01T00:00:00Z'),
  ('011', 'emp-alice', 'ANNUAL', '2028-03-02', '2028-03-02', false, 1.0, false, '2100-01-01T00:00:00Z'),
  ('009', 'emp-alice', 'UNPAID', '2026-06-01', '2026-07-13', false, 31.0, false, '2100-01-01T00:00:00Z'),
  -- Valid in every other way, but made before the quote was stored (ADR-126).
  ('012', 'emp-alice', 'ANNUAL', '2026-10-05', '2026-10-05', false, 1.0, false, '2100-01-01T00:00:00Z')
) AS f(n, employee_id, leave_type, start_date, end_date, half_day, working_days, requires_document, expires_at);

-- The remaining balance each successful submission was quoted (ADR-126): 008 is quoted after
-- 001 is held. Python's schema has no such column, so drift skips this.
DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM information_schema.columns
             WHERE table_name = 'leave_previews' AND column_name = 'remaining_before') THEN
    UPDATE leave_previews p SET remaining_before = q.remaining
    FROM (VALUES ('001', 14.0), ('004', 13.0), ('007', 17.0), ('008', 11.0)) AS q(n, remaining)
    WHERE p.id = pg_temp.u(q.n);
  END IF;
END $$;

-- A payslip whose file is missing from storage.
INSERT INTO payslips (employee_id, period_id, pay_date, file_key, uploaded_by, uploaded_at)
VALUES ('emp-alice', '2026-09', '2026-09-28', 'payslips/2026-09/emp-alice.pdf', 'emp-hr', '2026-09-28T08:00:00Z');

-- Proposed U9 fixtures. Static requests use equivalent prepared reviews like the U2 previews.
DO $$
BEGIN
  IF to_regclass('import_reviews') IS NOT NULL THEN
    INSERT INTO payroll_roster (roster_id, employee_id, period_id, sha256) VALUES
      (pg_temp.u('900'),'emp-alice','2026-12',decode('b33d993e7d531bee3c074125a3b53c7e506b9c8a282219b553d2ccf336104e07','hex')),
      (pg_temp.u('900'),'emp-bob','2026-12',decode('a9f6a24878bb24880fc737b9f0cd77026a06aeb7424e72b424d50977285abb4c','hex'));
    INSERT INTO import_reviews (id, actor_id, binding, expires_at) VALUES
      (pg_temp.u('901'),'emp-hr',decode('ade2fd57f693c3d06ec526954bfef45d943571066c67ec717bb97ff167a7081b','hex'),'2100-01-01T00:00:00Z'),
      (pg_temp.u('902'),'emp-hr',decode('69015235c4df3251b662b9f39754293a4a7d0ac61faf8d832f1e993b9272d8b7','hex'),'2100-01-01T00:00:00Z');
  END IF;
END $$;
