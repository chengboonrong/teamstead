
CREATE TABLE leave_documents (
  request_id   UUID PRIMARY KEY REFERENCES leave_requests(id) ON DELETE CASCADE,
  file_key     TEXT NOT NULL,
  content_type VARCHAR(128) NOT NULL,
  size_bytes   INT NOT NULL CHECK (size_bytes > 0),
  uploaded_by  VARCHAR(64) NOT NULL REFERENCES employees(id),
  uploaded_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'hr_app') THEN
    GRANT SELECT, INSERT, UPDATE, DELETE ON leave_documents TO hr_app;
  END IF;
END
$$;
