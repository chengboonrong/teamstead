-- ADR-138. The event supplies actor, time and operation. Keep membership out
-- of the HR audit view and retain it independently of employee lifecycle.
CREATE TABLE audit_batch_members (
    event_id uuid NOT NULL REFERENCES audit_log(event_id),
    employee_id varchar(64) NOT NULL,
    record_key varchar(48) NOT NULL, -- leave type and year, or payslip period
    PRIMARY KEY (event_id, employee_id, record_key)
);

REVOKE ALL ON audit_batch_members FROM PUBLIC;
DO $$
BEGIN
  IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'hr_app') THEN
    REVOKE ALL ON audit_batch_members FROM hr_app;
    GRANT INSERT ON audit_batch_members TO hr_app;
  END IF;
END $$;
