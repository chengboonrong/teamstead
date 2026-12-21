-- Every table, one CSV line per row with the table name first, in an order both recording runs
-- share (ADR-016): seeded keys or business keys, then creation time; random UUIDs only last.
SET TimeZone = 'UTC';
\copy (SELECT 'audit_log', t.* FROM audit_log t ORDER BY timestamp_utc, source, action_name, actor_employee_id, target_record_id, outcome, actor_email, client_ip, event_id) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'browser_sessions', t.* FROM browser_sessions t ORDER BY created_at, employee_id, session_hash) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'employees', t.* FROM employees t ORDER BY id) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'holidays', t.* FROM holidays t ORDER BY date) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'leave_balances', t.* FROM leave_balances t ORDER BY employee_id, leave_type, year) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'leave_documents', t.* FROM leave_documents t ORDER BY uploaded_at, file_key) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'leave_previews', t.* FROM leave_previews t ORDER BY created_at, employee_id, start_date, end_date, leave_type, half_day, id) TO STDOUT WITH (FORMAT csv)
-- Rust only (ADR-131): Python's schema has no history table, so drift skips it there.
SELECT to_regclass('leave_request_history') IS NOT NULL AS has_history \gset
\if :has_history
\copy (SELECT 'leave_request_history', t.* FROM leave_request_history t ORDER BY id) TO STDOUT WITH (FORMAT csv)
\endif
\copy (SELECT 'leave_requests', t.* FROM leave_requests t ORDER BY created_at, employee_id, start_date, end_date, leave_type, half_day, id) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'leave_types', t.* FROM leave_types t ORDER BY code) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'oauth_authorization_codes', t.* FROM oauth_authorization_codes t ORDER BY created_at, client_id, employee_id, code_hash) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'oauth_clients', t.* FROM oauth_clients t ORDER BY created_at, client_id) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'oauth_login_states', t.* FROM oauth_login_states t ORDER BY created_at, flow_type, client_id, state_hash) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'oauth_refresh_tokens', t.* FROM oauth_refresh_tokens t ORDER BY created_at, employee_id, client_id, token_hash) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'payslips', t.* FROM payslips t ORDER BY employee_id, period_id) TO STDOUT WITH (FORMAT csv)

SELECT to_regclass('import_reviews') IS NOT NULL AS has_reviews \gset
\if :has_reviews
\copy (SELECT 'import_reviews', t.* FROM import_reviews t ORDER BY actor_id, binding, expires_at, id) TO STDOUT WITH (FORMAT csv)
\copy (SELECT 'payroll_roster', t.* FROM payroll_roster t ORDER BY roster_id, employee_id) TO STDOUT WITH (FORMAT csv)
\endif

-- ADR-138. Python has no protected batch membership table.
SELECT to_regclass('audit_batch_members') IS NOT NULL AS has_batch_members \gset
\if :has_batch_members
\copy (SELECT 'audit_batch_members', m.* FROM audit_batch_members m JOIN audit_log a USING(event_id) ORDER BY a.timestamp_utc, a.action_name, m.employee_id, m.record_key, m.event_id) TO STDOUT WITH (FORMAT csv)
\endif
