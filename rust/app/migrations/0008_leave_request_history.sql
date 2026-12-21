-- U3 (ADR-131): every HR correction or cancellation of a leave request keeps who, when, why and
-- the before and after values. The application role may add and read rows, never change them.
CREATE TABLE leave_request_history (
  id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  request_id  UUID NOT NULL REFERENCES leave_requests(id),
  action      VARCHAR(16) NOT NULL CHECK (action IN ('CORRECTED', 'CANCELLED')),
  actor_id    VARCHAR(64) NOT NULL REFERENCES employees(id),
  reason      TEXT,
  before      JSONB NOT NULL,
  after       JSONB NOT NULL,
  created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_leave_request_history_request ON leave_request_history (request_id, id);

DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'hr_app') THEN
    REVOKE ALL ON leave_request_history FROM hr_app;
    GRANT SELECT, INSERT ON leave_request_history TO hr_app;
  END IF;
END
$$;
