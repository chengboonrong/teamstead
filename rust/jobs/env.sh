#!/bin/sh
# Runs a job with the recording settings (ADR-023): the recording database on the selected port, never
# the dev one the settings default to. Each case sets the Directory URL and the service-account
# file itself, and the token endpoint's path as REC_EXCHANGE_PATH: the recorder refuses to store
# the value of a variable named like a secret, such as GOOGLE_TOKEN_ENDPOINT. Standard error is
# dropped: it holds only log lines (Python's logging format, httpx's request lines, tracebacks),
# which are not part of the port's contract; the exit code, standard output, database changes
# and outbound calls are.
recording_db_port=$(sh "$(dirname "$0")/../recording/db.sh" port) || exit 2
export DATABASE_URL=postgresql://hr_app:hr_app_dev_password@localhost:$recording_db_port/hr_leave
export ADMIN_DATABASE_URL=postgresql://hr_admin:hr_admin_dev_password@localhost:$recording_db_port/hr_leave
export GOOGLE_WORKSPACE_DOMAIN=acme.test
export GOOGLE_TOKEN_ENDPOINT="http://oauth2.googleapis.test/${REC_EXCHANGE_PATH:-token}"
# Exercise a transport error before the client can send anything to the sink.
if [ "${REC_EXCHANGE_PATH:-}" = unsupported-scheme ]; then
  export GOOGLE_TOKEN_ENDPOINT=unsupported://oauth2.googleapis.test/token
fi
export STORAGE_LOCAL_DIR=storage
exec "$@" 2>/dev/null
