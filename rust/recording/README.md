# Recording harness

How the original's behavior is recorded into `rust/app-cases/` (ADR-016, ADR-020 to ADR-023).

- `env.sh`: the app's settings for recording and replay. The server command is
  `sh rust/recording/env.sh python -m hr_leave_mcp.main`; a build replays as
  `sh rust/recording/env.sh <binary>`.
- `seed.sql`: the app's own seed (`python -m hr_leave_mcp.seed`), dumped. `storage/` holds the
  payslip PDFs it writes.
- `fixtures.sql`: the fixed credentials and leave data the cases use (ADR-020).
- `db.sh`: `reset` before every server start, `dump` after every request; `dump.sql` lists the
  tables and their order.
- `make_inputs.py`: writes `inputs.jsonl`, the requests in the order they run, and once only the
  Google replies `google-token.json` and `google-jwks.json` (ADR-021).

## Disposable Postgres and replay

All four suites truncate **every** business and audit table. Use an unused recording port
(55440–55449, CI uses 55439), a fresh Compose project and the standard synthetic credentials.
Never mark an existing database or add the marker command to a reset script. A port alone
cannot distinguish a disposable volume from development data (ADR-119).

Replay and drift require `rust-anything` 6.1.0 or a later 6.x release. Check
`rust-anything --version` in the shell you use. If an older Homebrew copy takes
precedence over the Cargo install, run `export PATH="$HOME/.cargo/bin:$PATH"`.

Run this from the repository root in a dedicated shell with Docker Compose, psql, Rust,
rust-anything, OpenSSL, Python 3.12+ and GnuPG on PATH.
Substitute your assigned free port and keep the exports for
direct recording commands. The separate Docker test creates and removes its own project first.

```sh
set -eu
unset PGHOSTADDR PGSERVICE
export POSTGRES_PORT=55445
export RECORDING_POSTGRES_PORT="$POSTGRES_PORT" HR_ALLOW_TEST_TRUNCATE=1
export DATABASE_URL="postgresql://hr_app:hr_app_dev_password@localhost:$POSTGRES_PORT/hr_leave"
export ADMIN_DATABASE_URL="postgresql://hr_admin:hr_admin_dev_password@localhost:$POSTGRES_PORT/hr_leave"
cargo test --locked --manifest-path rust/app/Cargo.toml --features recording-isolation --test recording
cargo build --locked --manifest-path rust/app/Cargo.toml
project="hr-leave-replay-$(openssl rand -hex 8)"
export COMPOSE_PROJECT_NAME="$project"
scratch=$(mktemp -d)
cleanup() {
  if [ -n "${server:-}" ]; then kill -TERM "$server" 2>/dev/null || true; fi
  docker compose -f docker-compose.yml -p "$project" down -v
  rm -rf "$scratch"
}
trap cleanup EXIT
docker compose -f docker-compose.yml -p "$project" up -d --wait postgres
docker compose -f docker-compose.yml -p "$project" exec -T postgres \
  psql -X -v ON_ERROR_STOP=1 -U hr_admin -d hr_leave \
  -c "COMMENT ON DATABASE hr_leave IS 'hr-leave-disposable-test'"
sh rust/recording/db.sh check
sh rust/test-db.sh
HOST=127.0.0.1 PORT=25438 STORAGE_LOCAL_DIR="$scratch" rust/app/target/debug/teamstead serve &
server=$!
curl -fsS --retry 10 --retry-connrefused --retry-delay 1 http://127.0.0.1:25438/health
kill -TERM "$server"
wait "$server" || test "$?" = 143
unset server
sh rust/replay.sh
```

After marking the database and exporting the variables above, run `sh rust/test-db.sh`.
It creates and marks a fresh `foundation_*` database, sets both URLs for the test process
and runs `cargo test --locked -- --ignored --skip against_python --test-threads=1` in
`rust/app`. Tests that use `seeded_test_pools` share one migration and seed.
The script checks that each named test passed and drops the database on exit.
The [recovery test](../../deploy/RECOVERY.md) uses the project's Postgres tools and
two additional fresh, marked databases.
Run the recording isolation test before starting Postgres. It needs the same port
for its own project.

Exit the shell to remove the project. The harness pins both roles to the selected local
recording port and checks the connected database comment before test migrations and resets.
Neither replay nor drift grants itself permission. To compare with Python, install the reference
environment and run `sh rust/replay.sh drift` in the same shell. Rust must match every case.
Python must differ on exactly the cases in [approved-changes.txt](../approved-changes.txt).
Get the maintainer's approval for each new difference. Record the approval in the
relevant ADR in [DECISIONS.md](../DECISIONS.md). Add the suite, case name and ADR
number to [approved-changes.txt](../approved-changes.txt) (ADR-122).

The optional comparison scripts
in `rust/app/tests/` also require the opt-in and both URLs. They mark only the fresh
`foundation_*` databases they create and drop.

## Recording

Record in a disposable checkout. Appending inputs changes the recorder’s round-robin selection
of 300 traps. `freeze_traps.py` copies their original names and requests from the checked-in
TOMLs. Pass the combined JSONL with `--no-traps` to keep the same traps in the same order.
Copy out only the new cases and insert their names into the existing manifest. Replay with
the unchanged earlier cases before accepting the additions. Use the same procedure for dev
and production mode. The server command, `--fresh`, the ready request and the database commands
are saved in `rust/app-cases/rust-anything.json`; the canned Google replies and the
normalizers are given again on every record:

```sh
.venv/bin/python -I rust/recording/make_inputs.py
(
frozen=$(mktemp)
trap 'rm "$frozen"' EXIT
.venv/bin/python -I rust/recording/freeze_traps.py rust/recording/inputs.jsonl > "$frozen"
rust-anything app record . --inputs "$frozen" --no-traps \
  --effect-response "POST /token=200 @rust/recording/google-token.json" \
  --effect-response "GET /oauth2/v3/certs=200 @rust/recording/google-jwks.json" \
  --normalize timestamps \
  --normalize 'uuid4=\b[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\b' \
  --normalize 'allow=\b(?:GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS)(?:, (?:GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS))+\b' \
  --normalize 'httpdate=\b(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun), \d{2} (?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) \d{4} (?:\d{2}:\d{2}:\d{2}|\[\.\.\]) GMT\b' \
  --normalize 'secret=\b(?:ac|bs|cs|rt|dcr)_[A-Za-z0-9_-]{20,}' \
  --normalize 'jwt=\beyJ[A-Za-z0-9_-]+\.eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+' \
  --normalize 'oauthparam=(?:state|nonce)=[A-Za-z0-9_-]{43}' \
  --normalize 'parseerror=Parse error: (?:[^"\\]|\\.)*'
rust-anything app replay .
)
```

What the normalizers mask: `uuid4` only random IDs, so the fixed version-8 IDs of
`fixtures.sql` stay compared; `allow` the method list of a 405, whose order Python takes from a
set; `httpdate` the logout cookie's expiry, date and all (the `timestamps` mask runs first and
leaves its time as `[..]`, so the pattern takes that too); `secret` the random codes, sessions, refresh tokens,
client secrets and DCR client IDs; `jwt` issued access tokens; `oauthparam` the random state and
nonce in Google redirects; `parseerror` the `json` module's text in the MCP answer to a body that
is not JSON (ADR-024). Other values that differ between the two runs (the server port in a
307, `client_id_issued_at`, hashes of random secrets in the database dump) become `[..]` on
their own.

Not recorded, and left to unit tests: bodies over the HTTP caps (413), NUL bytes and
over-long strings (driver errors, ADR-014), and the Google ID token checks the canned token
cannot fail (unverified email, wrong `hd`, wrong `iss`), the first CIMD metadata fetch and the
`private_key_jwt` key fetch (ADR-021).

The dev-mode 10 MiB + 1 leave document tests the domain limit inside the 11 MiB HTTP limit.
The ZIP cases test entry count, expanded size and a bad checksum. The latter elicits a
generic 500 without depending on a database driver error. The malformed cached JWKS URI
fails before any network lookup. The inactive login state lets production mode reuse the
original Google response after HR suspends its employee.
