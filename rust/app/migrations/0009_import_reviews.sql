-- Payroll provisions a complete roster under a fresh ID, separately from HR's ZIP.
CREATE TABLE payroll_roster (
    -- The statement trigger serializes loads before identity values are assigned.
    load_order bigint GENERATED ALWAYS AS IDENTITY,
    roster_id uuid NOT NULL,
    employee_id varchar(64) NOT NULL REFERENCES employees(id),
    period_id varchar(16) NOT NULL,
    sha256 bytea NOT NULL CHECK (octet_length(sha256) = 32),
    PRIMARY KEY (roster_id, employee_id)
);

CREATE INDEX payroll_roster_latest ON payroll_roster (period_id, load_order DESC);

CREATE TABLE import_reviews (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    actor_id varchar(64) NOT NULL REFERENCES employees(id),
    binding bytea NOT NULL CHECK (octet_length(binding) = 32),
    expires_at timestamptz NOT NULL DEFAULT clock_timestamp() + interval '10 minutes'
);
CREATE INDEX import_reviews_expiry ON import_reviews (expires_at);

DO $$
BEGIN
  IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'hr_app') THEN
    REVOKE ALL ON payroll_roster, import_reviews FROM hr_app;
    GRANT SELECT ON payroll_roster TO hr_app;
    GRANT SELECT, INSERT, DELETE ON import_reviews TO hr_app;
  END IF;
END $$;

-- The read-only app takes the shared side only while publishing. A row lock
-- would require write privileges and could not prevent a new member appearing.
CREATE FUNCTION lock_payroll_roster() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(9009, 1);
    RETURN NULL;
END $$;
CREATE TRIGGER payroll_roster_change BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE
    ON payroll_roster FOR EACH STATEMENT EXECUTE FUNCTION lock_payroll_roster();
