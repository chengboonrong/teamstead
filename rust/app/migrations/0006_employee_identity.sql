-- IT enrolls a Google identity and can attest a replacement address for
-- exactly one generation. The application can read but never supply proof.
CREATE TABLE employee_google_identities (
    employee_id varchar(64) PRIMARY KEY REFERENCES employees(id),
    issuer text NOT NULL CHECK (issuer = 'https://accounts.google.com'),
    subject text NOT NULL CHECK (btrim(subject) <> ''),
    UNIQUE (issuer, subject),
    approved_email varchar(255),
    approved_generation bigint CHECK (approved_generation > 0),
    CHECK ((approved_email IS NULL) = (approved_generation IS NULL))
);

-- Missing rows represent unchanged identities, including pre-migration ones.
CREATE TABLE employee_credential_versions (
    employee_id varchar(64) PRIMARY KEY REFERENCES employees(id),
    generation bigint NOT NULL DEFAULT 0 CHECK (generation >= 0),
    consent_epoch bigint NOT NULL DEFAULT 0 CHECK (consent_epoch >= 0)
);

DO $$
BEGIN
  IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'hr_app') THEN
    REVOKE ALL ON employee_google_identities FROM hr_app;
    GRANT SELECT ON employee_google_identities TO hr_app;
    GRANT SELECT, INSERT, UPDATE ON employee_credential_versions TO hr_app;
  END IF;
END $$;
