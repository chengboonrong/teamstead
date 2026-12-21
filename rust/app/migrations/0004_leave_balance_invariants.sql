-- B2 (ADR-124): balances must agree with live leave. Rust-only revision after Python's 0003.
--
-- Rows that already break a rule are reported, never repaired here: HR repairs them, and
-- `migrate` prints how many remain on every run. The checks are NOT VALID, so this revision
-- succeeds on a database that still has such rows, and every new or changed row must pass.
-- A later `migrate` run validates each check once no row breaks it (ADR-124).
CREATE VIEW leave_balance_discrepancies AS
SELECT b.employee_id, b.leave_type, b.year, b.entitled_days, b.used_days, b.held_days,
       coalesce(l.approved_days, 0) AS approved_days,
       coalesce(l.pending_days, 0) AS pending_days
FROM leave_balances b
LEFT JOIN (
  SELECT employee_id, leave_type, extract(year FROM start_date)::int AS year,
         sum(working_days) FILTER (WHERE status = 'APPROVED') AS approved_days,
         sum(working_days) FILTER (WHERE status IN ('PENDING_DOCUMENT', 'PENDING_APPROVAL')) AS pending_days
  FROM leave_requests
  GROUP BY 1, 2, 3
) l USING (employee_id, leave_type, year)
WHERE b.used_days < 0
   OR b.held_days < 0
   OR b.used_days + b.held_days > b.entitled_days
   OR b.used_days < coalesce(l.approved_days, 0)
   OR b.held_days <> coalesce(l.pending_days, 0);

ALTER TABLE leave_balances
  ADD CONSTRAINT leave_balances_nonnegative CHECK (used_days >= 0 AND held_days >= 0) NOT VALID,
  ADD CONSTRAINT leave_balances_within_entitlement CHECK (used_days + held_days <= entitled_days) NOT VALID;
