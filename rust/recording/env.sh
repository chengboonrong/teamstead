#!/bin/sh
# Runs a command with the app's recording settings (ADR-016, ADR-020, ADR-021): the original
# when recording, every build when replaying. These values exist only for recording; none is a
# secret anywhere. The recorder sets PORT, SMTP_HOST, SMTP_PORT and the proxy variables itself.
recording_db_port=$(sh "$(dirname "$0")/db.sh" port) || exit 2
export DATABASE_URL=postgresql://hr_app:hr_app_dev_password@localhost:$recording_db_port/hr_leave
export ADMIN_DATABASE_URL=postgresql://hr_admin:hr_admin_dev_password@localhost:$recording_db_port/hr_leave
export TOKEN_SECRET=recording-only-token-secret-not-used-anywhere-else
export TOKEN_ISSUER=http://hr.example.test
# Dev login stays off while GOOGLE_CLIENT_ID is set: this is a Google-mode recording.
export DEV_LOGIN_ENABLED=true
export GOOGLE_CLIENT_ID=recording.apps.googleusercontent.com
export GOOGLE_CLIENT_SECRET=recording-only-google-client-secret
export GOOGLE_WORKSPACE_DOMAIN=acme.test
# Plain http on reserved names: the recorder's proxy variables send these to its HTTP sink.
export GOOGLE_TOKEN_ENDPOINT=http://oauth2.googleapis.test/token
export GOOGLE_JWKS_URI=http://www.googleapis.test/oauth2/v3/certs
export SMTP_USE_TLS=false
export SMTP_FROM_EMAIL=hr-leave@acme.test
# Relative to the working directory, a fresh copy of rust/recording/storage on every start.
export STORAGE_LOCAL_DIR=rust/recording/storage
export HOST=127.0.0.1
# Every other setting is pinned to its default too: the recorder passes on the caller's
# environment, and a stray APP_BASE_URL, for one, would change every issuer and URL.
export APP_BASE_URL=
export TOKEN_AUDIENCE=http://hr.example.test/mcp/employee
export ACCESS_TOKEN_TTL_SECONDS=900
export REFRESH_TOKEN_TTL_SECONDS=2592000
export AUTH_CODE_TTL_SECONDS=60
export LOGIN_STATE_TTL_SECONDS=600
export BROWSER_SESSION_TTL_SECONDS=604800
export SESSION_COOKIE_NAME=hr_session
export SESSION_COOKIE_SECURE=false
export GOOGLE_AUTHORIZATION_ENDPOINT=https://accounts.google.com/o/oauth2/v2/auth
export GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON=
export GOOGLE_DIRECTORY_DELEGATED_ADMIN=
export GOOGLE_DIRECTORY_USERS_URL=http://admin.googleapis.test/admin/directory/v1/users
export DIRECTORY_RECONCILE_INTERVAL_SECONDS=3600
export SMTP_USERNAME=
export SMTP_PASSWORD=
# `python` is the app's virtualenv. The recorder resolves a path it is given to its target,
# which for .venv/bin/python is the base interpreter, outside the virtualenv.
PATH="$(cd "$(dirname "$0")/../.." && pwd)/.venv/bin:$PATH"
exec "$@"
