#!/bin/sh
set -eu

psql -v ON_ERROR_STOP=1 --username "$POSTGRES_USER" --dbname "$POSTGRES_DB" <<-EOSQL
    DO \$\$
    BEGIN
        IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '${HR_APP_USER}') THEN
            CREATE ROLE ${HR_APP_USER} LOGIN PASSWORD '${HR_APP_PASSWORD}';
        END IF;
    END
    \$\$;
    GRANT CONNECT ON DATABASE "${POSTGRES_DB}" TO ${HR_APP_USER};
    GRANT USAGE ON SCHEMA public TO ${HR_APP_USER};
EOSQL
