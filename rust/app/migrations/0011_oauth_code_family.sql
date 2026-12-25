-- ADR-173. Leave unexchanged codes and earlier exchanges unlinked.
-- An employee and client can have more than one active grant.
ALTER TABLE oauth_authorization_codes ADD COLUMN family_id uuid;
