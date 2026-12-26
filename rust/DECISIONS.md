# Rust port decisions

The source of truth for the port. One section per decision, numbered in order and never
renumbered. A changed decision gets a new ADR that supersedes the old one.

## ADR-001: Rewrite the whole service as one Rust binary
Status: accepted (2026-12-18)
Context: The goal is a small footprint, with Rust as the main language. The service has no CPU
hot spot, so porting single functions would not change its footprint; only a whole-app port does.
The original service runs on Python, FastMCP, Pydantic and Postgres.
Decision: Port the whole service (the MCP endpoint, the OAuth 2.1 server, the browser routes, the
HR admin, emails and the Google Directory reconcile) to one Rust binary, following the
rust-anything whole-app process. The Python service stays as the reference until the Rust app
matches its recorded behaviour, then retires.
Consequences: Only the stack changes. The requirements other than the stack are unchanged.

## ADR-002: Lightweight acceptance targets
Status: accepted (2026-12-18)
Context: Baseline measured on 2026-12-18 on a development machine (Docker, `python:3.12-slim` image): the
image is 93 MB compressed and 309 MB unpacked; the app uses 147 MiB idle (Postgres 29 MiB on its
own); container start to a passing `/health` takes 3.0 s, migrations included.
Decision: Ship one static binary. Image at most 30 MB; app idle memory at most 30 MiB; startup at
most 0.5 s. Each is measured the same way as the baseline. The database is measured separately.
Consequences: Every checkpoint reports these three numbers against the baseline.

## ADR-003: Toolchain
Status: accepted (2026-12-18)
Context: `rmcp` needs Rust 1.88 or later (edition 2024). `~/.cargo/bin` is not always on the
PATH, for example on a CI runner.
Decision: Use stable Rust through rustup. Install the rust-anything CLI with
`cargo install rust-anything --locked`. Commands put `~/.cargo/bin` on the PATH themselves.
Consequences: CI needs `~/.cargo/bin` on the runner's PATH before it can build Rust.

## ADR-004: Keep Postgres
Status: accepted (2026-12-18)
Context: The audit log is append-only at the database-role level: migration 0001 revokes every
privilege on `audit_log` from `hr_app` and grants back only SELECT and INSERT. The domain takes 13
row locks (`SELECT ... FOR UPDATE`) against double approvals and double deductions. The schema
uses TIMESTAMPTZ, CHECK constraints, `gen_random_uuid()` and JSONB. SQLite has no roles and no row
locks.
Decision: Keep Postgres, with the same schema, roles and data.
Consequences: The original's audit and concurrency guarantees carry over unchanged. The database stays
outside the ADR-002 targets.

## ADR-005: Port every feature
Status: accepted (2026-12-18)
Context: The specification requires every feature. Local tunnel testing with Claude and ChatGPT needs the
dev login.
Decision: Port every HTTP route (39 routes over 34 paths), the MCP endpoint, the Google Directory reconcile and the seed
command. The dev login stays behind `DEV_LOGIN_ENABLED`, off by default.
Consequences: Dropping a feature later needs a new ADR.

## ADR-006: One binary with three subcommands
Status: accepted (2026-12-18)
Context: The original has three entry points: `main.py` (the server), `reconcile_job.py` and
`seed.py`. Its container runs `alembic upgrade head` before starting the server.
Decision: One binary, `hr-leave-mcp`, with `serve` (the default: run the migrations, then serve),
`reconcile` and `seed`.
Consequences: Deployment stays one file, and the image's entry point is the binary.

## ADR-007: Equivalence bar
Status: accepted (2026-12-18)   (later: superseded in part by ADR-014, refined by ADR-015)
Context: MCP tool errors are read by the AI model, and clients parse the OAuth and HTTP responses.
Decision: Status codes, the headers that matter and bodies match the original byte for byte.
Values that change on every run (tokens, UUIDs, timestamps) are normalized in the recorded cases,
never in the port. Error text stays exact.
Consequences: `app record` keeps its default exact error-body comparison. The port reproduces the
Pydantic, FastMCP and Starlette output formats wherever they reach a client.
Known differences, measured outside the recordings and accepted by the maintainer on 2026-12-19
after the lift:
- Hyper answers 400 before routing to a chunked HTTP/1.0 request; uvicorn answers 404 on the
  same unmatched path.
- A JSON body whose object holds 9,990 nested lists: Python sometimes accepts it and sometimes
  rejects it; Rust always rejects it. Both accept 9,989.
- When an SMTP send is under way at shutdown and the server never answers, Rust stops waiting
  at the drain deadline, 10 s after shutdown starts. Python times each socket operation
  instead, so the exit can come at a different time (10.04 s and 10.34 s measured). The
  response and the exit status are the same.

## ADR-008: Drop-in compatibility
Status: accepted (2026-12-18)   (later: superseded in part by ADR-012)
Context: The Rust app replaces the Python one on the same database, with no data migration.
Decision: Keep the same routes and status codes; the same MCP tools (names, arguments, results and
annotations); the same OAuth metadata; the same environment variable names and defaults; the same
database. Tokens and sessions issued by the Python app stay valid after the switch.
Consequences: The port verifies tokens with the same keys and algorithm, and reads stored token
and session hashes the same way.

## ADR-009: Targets
Status: accepted (2026-12-18)
Context: Static binaries keep the image small (ADR-002), and hosting is not chosen yet.
Decision: Static Linux binaries for x86_64 and aarch64 (musl) in a minimal container image;
macOS arm64 for local development. TLS through rustls only, no OpenSSL. Rust pinned to 1.100.0
with `rust-toolchain.toml`.
Consequences: Every crate must build on musl without OpenSSL.

## ADR-010: Dependencies
Status: accepted (2026-12-18)
Context: rmcp's HTTP service differs from FastMCP in most wire details. sqlx 0.9.1 supports chrono and time, not jiff. jsonwebtoken supports
aws-lc-rs or RustCrypto, not ring, and sqlx 0.9.1 can run rustls on aws-lc-rs with the system
trust store. webpki-roots is under CDLA-Permissive-2.0. The app runs uvicorn's default
protocol (httptools), which serves HTTP/1.1 only.
Decision:
- HTTP: axum on tokio, HTTP/1.1 only. The 404 and 405 bodies, Set-Cookie and redirects are built
  by hand.
- MCP: no rmcp. `/mcp/employee` is a hand-written handler, with the 18 JSON Schemas embedded as
  the original serves them.
- Database: sqlx 0.9.1 runtime queries with `FromRow`, default features off, no compile-time
  macros. Features: `runtime-tokio`, `postgres`, `derive`, `rust_decimal`, `chrono`, `uuid`,
  `json`, `tls-rustls-aws-lc-rs-native-roots`.
- Data: serde, serde_json with `preserve_order`, chrono, uuid, rust_decimal.
- Auth and outbound calls: jsonwebtoken (`aws_lc_rs`), reqwest (rustls, redirects off), lettre
  (rustls). aws-lc-rs directly for SHA-256, random bytes and constant-time comparison. The Google
  service-account JWT is hand-written.
- One crypto provider, aws-lc-rs, with the system trust store; the image ships a CA bundle.
- The rest: `std::env` for settings, CLI arguments parsed by hand (no clap), HTML built with
  string formatting (no template engine).
- Parsers written to match Python's errors (maintainer, 2026-12-19):
  - Query strings, forms and uploads: `pycompat`, as Starlette and python-multipart parse them. No
    `form_urlencoded`, no axum multipart.
  - CSV imports: a hand port of CPython's excel-dialect reader, in place of the csv crate.
  - ZIP imports: a hand port of `zipfile`'s reader over flate2 (raw inflate) and crc32fast, in
    place of the zip crate.
  - Known difference: a ZIP entry compressed with bzip2 or lzma, which Python reads, answers 500.
- Approved by the maintainer on 2026-12-19, all already locked as dependencies of tokio, hyper or
  jsonwebtoken: socket2 (IPV6_V6ONLY before bind, as asyncio's `create_server` sets it),
  http-body (a body limit counted while the body streams, as `BodySizeLimitMiddleware` counts it)
  and base64 (PKCE, `token_urlsafe`; Basic auth decoding keeps Python's lenient `b64decode`).
- Also approved by the maintainer on 2026-12-19:
  - zlib-rs as flate2's backend, so every malformed deflate stream fails as zlib does in
    Python.
  - libc 0.2, already locked through tokio, as a direct dependency. Its `unsafe` calls are
    limited to sigaction, signal, raise and kill, in one signal module, each with a `SAFETY`
    comment. It replaces the front door's `/bin/sh` and `/bin/kill`, which a static image lacks.
Any crate not listed here needs the maintainer's approval first.
Consequences: argparse's help and error text is not reproduced; the program name changes anyway.
The ZIP and CSV import edge cases need research before the HR admin unit.

## ADR-011: Adopt the alembic migrations with an embedded runner
Status: accepted (2026-12-18)
Context: The three revisions are raw SQL, and alembic records the head in `alembic_version`. The
sqlx migrator and refinery each keep their own tracking table, so neither can adopt an existing
database. `hr_app` can neither create tables nor read `alembic_version`.
Decision: Before it opens its pool, `serve` runs a migration runner of its own (about 50 lines).
It connects with `ADMIN_DATABASE_URL` through the same fallback chain as `migrations/env.py`,
works in one transaction, creates `alembic_version` with alembic's DDL when it is missing,
applies the embedded SQL of each later revision byte for byte, and stamps versions the way
alembic does. An unknown version, or more than one row, stops startup.
Consequences: A database at head runs nothing and gains no table, and the Python app can take it
back at any time. Until Python retires, each new migration is written twice, as an alembic file
and as a Rust SQL file, with an id of at most 32 characters. Known difference
(maintainer, 2026-12-19): an `ADMIN_DATABASE_URL` in SQLAlchemy's `?host=address:port` form, which
alembic accepts and sqlx cannot connect with, stops `serve` with exit 1. Only the migration reads
that variable. Known difference (maintainer, 2026-12-19): a `DATABASE_URL` that sqlx cannot parse (libpq's
`key=value` form, or a URL with an invalid parameter such as `?sslmode=bogus`) stops `serve` at
startup with exit 1, where Python's lazily opened pool starts and fails only on database use.

## ADR-012: Read the process environment only, no `.env`
Status: accepted (2026-12-18). Supersedes ADR-008 in part.
Context: pydantic-settings also reads a `.env` file, expanding `${VAR}`. The repo has no `.env`,
and a `.env` that docker compose loads through `env_file` keeps working, because compose reads it.
Decision: The Rust app reads only the process environment. The rest of ADR-008 stands: names
match case-insensitively, booleans and integers parse the way pydantic-settings parses them, and
an invalid value exits with status 1.
Consequences: A deployment that relied on the app itself reading `.env` passes the variables in.

## ADR-013: Fix the original's bugs in Python first
Status: accepted (2026-12-18) (later: extended by ADR-022)
Context: A review of the original found the bugs below. Under ADR-007 the port reproduces the original, so a
bug left in place would be ported, or carried as a known difference in every case it touches.
Decision: Fix each one in the Python service first, one small PR with tests each, and record
after they merge:
1. SMTP STARTTLS verifies the server certificate.
2. The SSRF check on CIMD fetches blocks 100.64.0.0/10.
3. PKCE verifiers and date parameters reject a trailing newline.
4. HR admin numbers reject NaN, Infinity and values beyond NUMERIC(5,1) with a validation error,
   not a 500.
5. Request bodies get a size limit: upload routes their file cap plus form overhead (10 MiB per
   file, 100 MiB for the payslip ZIP import), every other route 1 MiB; above it, 413.
6. An uploaded leave document is written after its database changes, so a failed statement
   leaves no file behind. A failed COMMIT keeps the file, because the commit may have happened.
Consequences: Recording waits for these PRs. jti replay protection, optional under RFC 7523,
stays an open item.

## ADR-014: Error text outside the byte-for-byte bar
Status: accepted (2026-12-18). Supersedes ADR-007 in part.
Context: Reproducing every Pydantic validation message would mean rewriting much of Pydantic.
Database errors other than 23505 appear only when infrastructure fails, cannot be recorded, and
read differently in psycopg and sqlx.
Decision: The port reproduces Pydantic's text for missing fields, wrong types, bad date formats
and invalid enum values, and its lax coercions (`"2026"`, `2026.0` and `true` accepted as an
integer); the cases record only these. Any other argument error still returns an `isError`
result. An unexpected database error returns fixed text, never the driver's message.
Consequences: Rare argument errors and infrastructure failures are not compared byte for byte.

## ADR-015: The headers that matter
Status: accepted (2026-12-18)
Context: uvicorn adds `date` and `server: uvicorn`, and the order of the headers and of the
methods in `Allow` changes from one process to the next.
Decision: Compare every header the app itself sets, byte for byte. Ignore `date`, `server`,
`content-length`, `transfer-encoding` and `connection`, the order of headers, and the order of
the methods in `Allow`. The Rust app sends no `server` header.
Consequences: The cases normalize exactly these headers and nothing else.

## ADR-016: Recording setup
Status: accepted (2026-12-18), amended the same day (resets, dump order, Google URLs,
normalizers)
Context: The test suite truncates every table, so recording must never touch the dev database.
The app talks to Google, to CIMD clients' metadata and keys, and to an SMTP server.
Decision:
- A dedicated recording database, in its own compose project and port.
- The recorder resets the database once per server start, not per case: two runs per
  recording, each one server start. Before it, truncate the tables and load the seed rows with
  psql. Requests then run in case-name order against that one server, so the recording is one
  ordered scenario with numbered case names (`010-...`).
- After each request, dump each table ordered by a stable key (a seeded ID or a business key,
  never a random UUID), so that the two runs agree.
- `--normalize timestamps`, and two normalizers of our own instead of `uuids`: `uuid4` masks
  only random version-4 UUIDs, so the fixed version-8 IDs of ADR-020 stay compared, and
  `allow` masks a list of HTTP methods, whose order ADR-015 ignores.
- SMTP: `SMTP_USE_TLS=false`, pointed at the local sink.
- Google and CIMD: a local HTTP sink with canned replies. The Google token, JWKS and Directory
  URLs are settings and point at `http://*.googleapis.test/...`,
  which the recorder's proxy variables send to the sink (ADR-021).
- Record against real uvicorn.
Consequences: One more small Python PR before recording, for the Directory URL override.

## ADR-017: Checkpoints
Status: accepted (2026-12-18)   (later: superseded by ADR-139)
Decision: One PR per unit, each with its gate output, replay results and the ADR-002
measurements, in this order: (1) front door; (2) foundation: settings, pool, migrations, seed,
health and index; (3) OAuth and sessions; (4) domain and MCP; (5) browser routes; (6) HR admin;
(7) emails and reconcile; (8) lift.

## ADR-018: CI for the Rust app
Status: accepted (2026-12-18)
Context: The CI runner's PATH lacks `~/.cargo/bin` (ADR-003), and tests must never touch the
dev database.
Decision: A Rust job runs fmt, clippy with `-D warnings`, the tests and
replay. It adds `~/.cargo/bin` through `GITHUB_PATH` and runs Postgres in its own compose project
and port. It becomes a required check once `rust/app` exists. The Python job stays until the
lift.
Consequences: Branch protection on `main` gains a second required check with the front door PR.

## ADR-019: Cutover
Status: accepted (2026-12-18)
Context: The service has no live users yet, and the Rust app keeps alembic's version table
(ADR-011).
Decision: After the lift, switch at once when replay passes 100% and the ADR-002 targets are met,
with no shadow period. The Python code stays as reference until the maintainer says otherwise.
Consequences: Going back means running the Python image again.

## ADR-020: Fixed credentials for recording
Status: accepted (2026-12-18)
Context: The recorder carries a value from one request to the next only from a JSON response body
into a later request's path. Session cookies, CSRF tokens, OAuth codes (in `Location`) and access
tokens (MCP answers are SSE) cannot be carried. The app keeps every login state in Postgres,
hashed: a session as the SHA-256 of its cookie, and likewise codes, refresh tokens and login
states. CSRF tokens are an HMAC of the cookie under `TOKEN_SECRET`, and access tokens are
stateless HS256 JWTs.
Decision: The recording seed adds fixed rows with far-future expiry: browser sessions, OAuth
clients (DCR, static and CIMD), authorization codes, refresh tokens, login states, previews and
leave requests with fixed UUIDs. A recording-only `TOKEN_SECRET` signs fixed access tokens that
expire in 2100. The dev login, `/authorize` and `/token` flows are still recorded, and the random
values they return are noise (`[..]`).
Consequences: The fixture values live in the harness (`rust/recording/`), never in the app. The
Rust app accepts them only if it keeps the same hashing, HMAC and JWT rules, which the port needs
anyway.

## ADR-021: Google SSO recorded at the app level
Status: accepted (2026-12-18)
Context: Google SSO was planned as unit cases, because a canned ID token cannot match the random
nonce of a login. Login states are rows, though, so a seeded state fixes the nonce. The CIMD
metadata fetch and the private_key_jwt key fetch need HTTPS to a public address.
Decision: The seed adds login states with a fixed state and nonce, one per flow (browser SSO and
MCP OAuth). The HTTP sink answers the Google token endpoint with an ID token signed by a
recording-only RSA key, and serves that key's JWKS. Recorded: both success paths, a nonce
mismatch, an unknown or expired state, and Google's error parameter. Unit cases in unit 3, since
they need a second token or a public HTTPS host: an unverified email, a wrong `hd`, a wrong
`iss`, the first CIMD metadata fetch and the private_key_jwt key fetch. Only the signed token and
the public JWKS are committed; the private key is not kept.
Consequences: The sink serves one token per recording. A new token means a new key and JWKS.

## ADR-022: A path ending in a newline answers 404
Status: accepted (2026-12-18)
Context: Starlette's route patterns end in `$`, which in Python also matches just before a
trailing newline: `/health%0A` was served as `/health`, and `/mcp/employee%0A` got past the
Layer 2 auth gate, answering `initialize` and `tools/list` without a token (tool calls still
failed with 403). axum answers 404 for a literal route, but `/payslips/{period_id}` would take
`2026-01\n` as its parameter.
Decision: Python answers any path ending in a newline as an unknown route, as with the
fixes of ADR-013. The Rust app does the same with one explicit check before routing.
Consequences: The recording has one case each for a literal route, a parameter route and the MCP
endpoint.

## ADR-023: Record the reconcile and seed subcommands separately
Status: accepted (2026-12-18)
Context: One recording is either a server or a CLI, and the server takes `rust/app-cases/`.
Decision: A second, CLI recording in its own folder, `rust/jobs/`, with the same recording
database and sinks. `reconcile --once` cases each point the Directory URL at their own sink path
and canned reply (a deactivation, a manager change, an API error, paging). `seed` runs on an
empty database, then a second time. The Rust binary is replayed against it with
`app replay --build`.
Consequences: Two case sets to keep at 100%; the second checks the `reconcile` and `seed`
subcommands of the front door and of every later build.
Amended when recorded (2026-12-18): reconcile reads no manager data, so there is no
manager-change case. Standard error is not compared: it holds only log lines (Python's
logging format, httpx's request lines, tracebacks); exit codes, standard output, database
changes and outbound calls are (`jobs/env.sh`).
Extended (2026-12-18): a third recording, `rust/devmode/`, for dev mode. The dev login answers
only while `GOOGLE_CLIENT_ID` is empty, so the main recording reaches `/dev/authorize` and
`/dev/login` only as a 403. The same server, with `GOOGLE_CLIENT_ID` empty, records the persona
pickers of `/login` and `/authorize` and both dev routes, success and failure. Its own login
states and one client are in `devmode/fixtures.sql`, loaded after the shared fixtures
(`db.sh reset fixtures.sql`). Three case sets to keep at 100%.

## ADR-024: Python number quirks and the MCP parse-error text
Status: accepted (2026-12-18)
Context: Three answers carry Python internals. `?year=` on `/admin/balances` and
`/admin/leave-requests` and `?limit=` on `/admin/audit` are parsed when `str.isdigit()` holds,
but `int()` refuses some of those characters ("²", "①"): `?year=²` and `?limit=²` answer 500
(cases 0287 and 0360). The opening-balance CSV import reports a bad year with `int()`'s text
("Row 7: invalid literal for int() with base 10: '20x7'", case 0304). The MCP endpoint answers
a body that is not JSON with the `json` module's text ("Parse error: Expecting property name
enclosed in double quotes: line 1 column 2 (char 1)", case 0032), which serde_json cannot
produce. `app replay` has no known-difference list: every recorded case must match.
Decision:
1. Those query parameters take a value only when `int()` reads it as a plain number: every
   character a decimal digit (`str.isdecimal()`, fullwidth digits included) and at most 4300 of
   them, `int()`'s limit. Any other value counts as absent. To keep replay at 100%, Python got
   the same fix first, as in ADR-013 (merged 2026-12-18), and the server was recorded
   again: cases 0287 and 0360 now answer 200, as with no value.
2. The CSV import copies `int()` on the stripped cell: a sign, underscores between digits and
   any Unicode decimal digits are accepted, an out-of-range year prints as `int()` reads it
   (`Invalid year: 2101`, without the zeros, `+` or underscores of the cell), and a failure
   reads `invalid literal for int() with base 10: <Python repr of the cell>`, the repr cut to
   200 characters (CPython's `%.200R`, so a long cell loses its closing quote), or past 4300
   digits `int()`'s limit message.
3. The MCP parse error keeps its status, JSON-RPC shape and code -32700; only its message text
   is excused, by the `parseerror` normalizer (`Parse error: ...` becomes `[..]`). Case 0032 is
   the only one that carries it.
Consequences: Unit 6 needs Python's `repr()` of a string for the CSV message.

## ADR-025: Production settings, the dev-login gate and the reconcile flags
Status: accepted (2026-12-18)
Context: The obligations ledger lists every setting no case sets. The recordings pin dev values
(ADR-016, ADR-020): with `SESSION_COOKIE_SECURE=false` and an empty `APP_BASE_URL`, no case
shows the `Secure` flag of the session cookie, and the OAuth issuer is `TOKEN_ISSUER`. In
production `APP_BASE_URL` is the issuer (`config.py` `public_issuer`): the metadata, the MCP
challenge, the resources `/authorize` accepts, the Google redirect, the issuer and audience of
access tokens, and the links of MCP answers all start with it. The dev login answers only while
`DEV_LOGIN_ENABLED` is on, `GOOGLE_CLIENT_ID` is empty and `SESSION_COOKIE_SECURE` is off
(`OAuthService.is_dev_login_active`). The recordings showed two of its eight combinations (dev
mode: on; the main recording: off by `GOOGLE_CLIENT_ID` alone), so a port that dropped either
other check would still replay at 100%. `reconcile --interval-seconds` had no case.
Decision:
1. A fourth recording, `rust/prodmode/`: the same server with `SESSION_COOKIE_SECURE=true`,
   `APP_BASE_URL=https://hr.example.test/portal//` and `DEV_LOGIN_ENABLED=false`, on the shared
   fixtures: the metadata and the MCP challenge, `/login` and `/authorize`, the Google sign-in
   and logout, the session, the dev routes, and MCP answers with links, under tokens for that
   issuer (and one for `TOKEN_ISSUER`, refused).
2. The dev-login gate: each combination needs its own server settings, so unit 3 pins all eight
   with a Rust test whose expected values come from running the Python method. Unit 3 also
   compares the claims of the access tokens it mints with Python's for the same input: every
   recording masks whole JWTs, and `app replay` can carry an earlier answer's value only into a
   path, not into the `Authorization` header of a later request.
3. Two `reconcile` cases in `rust/jobs/`: `--once --interval-seconds 5`, and
   `--interval-seconds x` (exit 2 before the loop).
Consequences: Four case sets to keep at 100%. The rest of the ledger is decided per unit and at
the lift: exports and the error paths in methods get unit cases when their unit is bridged; the
error paths no message matches, the settings and the five families that cannot be listed in full
go to the maintainer item by item.

## ADR-026: Product fixes after the lift, in Rust only
Status: accepted (2026-12-19)
Context: The Python service has these blocking issues, which the port keeps by design
(ADR-007):
- the HR pages offer no decision controls;
- an import can erase used leave;
- two previews can hold the same day twice;
- a failed payslip batch can change a published PDF;
- the audit log has gaps;
- `/mcp/employee` has no Origin check.
Decision: Finish the lift first: zero fallback, then the ADR-019 cutover. After that, fix each
finding once, in Rust, starting with a failing test. A recorded case changes only with the
maintainer's approval, and each change is recorded here. The items that keep the recorded behavior go
ahead now: the pilot deployment profile, the ingress requirements, backups and restore, the test
database guard, and onboarding.
Consequences: Deployment waits for the lift. ADR-013's rule of fixing Python first ends at the
lift. From then on the Python service is reference only for the recorded behavior.

## ADR-027: Waive 7 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 7 obligations: `env:DIRECTORY_RECONCILE_INTERVAL_SECONDS`, `export:src/hr_leave_mcp/config.py#Settings`, `export:src/hr_leave_mcp/config.py#Settings.database_url`, `export:src/hr_leave_mcp/config.py#Settings.directory_reconcile_interval_seconds`, `export:src/hr_leave_mcp/config.py#get_settings`, `export:src/hr_leave_mcp/db.py#Database.close`, `flag:src/hr_leave_mcp/reconcile_job.py#--once`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-all-active` in CI.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-028: Waive 6 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 6 obligations: `env:GOOGLE_DIRECTORY_DELEGATED_ADMIN`, `env:GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON`, `env:GOOGLE_DIRECTORY_USERS_URL`, `export:src/hr_leave_mcp/config.py#Settings.google_directory_delegated_admin`, `export:src/hr_leave_mcp/config.py#Settings.google_directory_service_account_json`, `export:src/hr_leave_mcp/config.py#Settings.google_directory_users_url`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-paging` in CI.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-029: Waive 5 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 5 obligations: `env:STORAGE_LOCAL_DIR`, `export:src/hr_leave_mcp/config.py#Settings.storage_local_dir`, `export:src/hr_leave_mcp/seed.py#main`, `export:src/hr_leave_mcp/seed.py#seed_synthetic_data`, `export:src/hr_leave_mcp/storage.py#build_synthetic_pdf`
Decision: waived, because Separate jobs manifest only. Keep `jobs/seed-empty-database` in CI.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-030: Waive 9 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 9 obligations: `export:src/hr_leave_mcp/directory_reconcile.py#DirectoryReconcileService.run_once`, `export:src/hr_leave_mcp/directory_reconcile.py#GOOGLE_DIRECTORY_READONLY_SCOPE`, `export:src/hr_leave_mcp/directory_reconcile.py#GoogleAdminSDKDirectoryClient.fetch_user_states`, `export:src/hr_leave_mcp/directory_reconcile.py#ReconcileResult`, `export:src/hr_leave_mcp/directory_reconcile.py#ReconcileResult.checked_active_count`, `export:src/hr_leave_mcp/directory_reconcile.py#ReconcileResult.suspended_employee_ids`, `export:src/hr_leave_mcp/directory_reconcile.py#ReconcileResult.unchanged_count`, `export:src/hr_leave_mcp/directory_reconcile.py#build_directory_client_from_settings`, `export:src/hr_leave_mcp/directory_reconcile.py#logger`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-deactivations` in CI.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-031: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `error:src/hr_leave_mcp/directory_reconcile.py#DirectoryReconcileService.run_once:raise ReconcileSafetyError( "Google Directory returned zero `, `export:src/hr_leave_mcp/directory_reconcile.py#ReconcileSafetyError`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-empty-directory` in CI.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-032: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `error:src/hr_leave_mcp/directory_reconcile.py#GoogleAdminSDKDirectoryClient._mint_ephemeral_access_token:raise DirectoryFetchError( f"Google token exchange returned `, `export:src/hr_leave_mcp/directory_reconcile.py#DirectoryFetchError`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-token-rejected` in CI.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-033: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `export:src/hr_leave_mcp/notifications.py#LoggingEmailTransport.send`, `export:src/hr_leave_mcp/notifications.py#logger`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0030-submit-without-smtp` in CI.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-034: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/oauth.py#OAuthService.start_dev_mcp_authorization`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0004-authorize-picker` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-035: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/oauth.py#OAuthService.complete_dev_mcp_authorization`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0008-dev-authorize` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-036: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/oauth.py#OAuthService.create_dev_browser_session`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0020-dev-login` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-037: Waive 4 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 4 obligations: `error:src/hr_leave_mcp/reconcile_job.py#(module):raise SystemExit(main())`, `export:src/hr_leave_mcp/reconcile_job.py#logger`, `export:src/hr_leave_mcp/reconcile_job.py#main`, `flag:src/hr_leave_mcp/reconcile_job.py#--interval-seconds`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-with-interval` in CI.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-038: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `error:src/hr_leave_mcp/storage.py#LocalPrivateStorage._safe_path:raise InvalidObjectKeyError("Invalid object storage key.")`, `export:src/hr_leave_mcp/storage.py#InvalidObjectKeyError`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0032-payslip-absolute-key` in CI.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-039: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/admin_domain.py#HRAdminDomainService.cancel_leave_request_as_hr:raise ForbiddenError()~2`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0031-admin-cancel-own-approved-leave` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-040: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/directory_reconcile.py#GoogleAdminSDKDirectoryClient._load_service_account:raise DirectoryFetchError( "GOOGLE_DIRECTORY_SERVICE_ACCOUNT`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-without-service-account` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-041: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/directory_reconcile.py#GoogleAdminSDKDirectoryClient._mint_ephemeral_access_token:raise DirectoryFetchError( "GOOGLE_DIRECTORY_DELEGATED_ADMIN`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-without-delegated-admin` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-042: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/directory_reconcile.py#GoogleAdminSDKDirectoryClient._mint_ephemeral_access_token:raise DirectoryFetchError(f"Google token request failed: {ex`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-token-transport-error` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-043: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/directory_reconcile.py#GoogleAdminSDKDirectoryClient._mint_ephemeral_access_token:raise DirectoryFetchError("Google token response missing acc`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-token-without-access-token` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-044: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/directory_reconcile.py#GoogleAdminSDKDirectoryClient.fetch_user_states:raise DirectoryFetchError( f"Google Directory API returned H`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-directory-error` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-045: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/directory_reconcile.py#GoogleAdminSDKDirectoryClient.fetch_user_states:raise DirectoryFetchError(f"Google Directory request failed:`
Decision: waived, because Separate jobs manifest only. Keep `jobs/reconcile-directory-transport-error` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-046: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/domain.py#_detect_allowed_document_type:raise ValidationError("Uploaded file exceeds the 10 MB size `
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0034-document-over-file-limit` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-047: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#LiveGoogleOIDCClient.verify_callback_code:raise OAuthError( "server_error", "Google OIDC credentials a`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0029-google-callback-without-credentials` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-048: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#OAuthService.complete_dev_mcp_authorization:raise OAuthError("invalid_request", "Missing state parameter`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0010-dev-authorize-without-state` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-049: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#OAuthService.complete_dev_mcp_authorization:raise OAuthError( "invalid_request", "Authorization state is`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0013-dev-authorize-expired-state` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-050: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#OAuthService.complete_dev_mcp_authorization:raise OAuthError("access_denied", "Access denied.", status_c`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0014-dev-authorize-suspended-employee` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-051: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#OAuthService.handle_google_callback:raise OAuthError("access_denied", "Access denied.", status_c`
Decision: waived, because Separate production manifest only. Keep `prodmode/0021-google-sign-in-suspended-employee` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-052: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#OAuthService.create_dev_browser_session:raise OAuthError("access_denied", "Access denied.", status_c`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0024-dev-login-suspended-employee` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-053: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/storage.py#LocalPrivateStorage._safe_path:raise InvalidObjectKeyError("Object key escapes private stor`
Decision: waived, because Separate dev mode manifest only. Keep `devmode/0033-payslip-parent-key` in CI.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-054: Waive 4 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 4 obligations: `export:migrations/env.py#config`, `export:migrations/env.py#run_migrations_offline`, `export:migrations/env.py#run_migrations_online`, `export:migrations/env.py#target_metadata`
Decision: waived, because Alembic process configuration and online/offline runners stay outside the service under ADR-011.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-055: Waive 23 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 23 obligations: `export:migrations/versions/0001_initial_schema.py#APP_ROLE_GRANTS_SQL`, `export:migrations/versions/0001_initial_schema.py#PRD_CORE_TABLES_SQL`, `export:migrations/versions/0001_initial_schema.py#SUPPORTING_TABLES_SQL`, `export:migrations/versions/0001_initial_schema.py#branch_labels`, `export:migrations/versions/0001_initial_schema.py#depends_on`, `export:migrations/versions/0001_initial_schema.py#down_revision`, `export:migrations/versions/0001_initial_schema.py#downgrade`, `export:migrations/versions/0001_initial_schema.py#revision`, `export:migrations/versions/0001_initial_schema.py#upgrade`, `export:migrations/versions/0002_oauth_flows_and_sessions.py#UPGRADE_SQL` and 13 more, listed in rust/obligations-decisions.toml
Decision: waived, because Revision metadata and Python callbacks run in Alembic only. Compare the embedded up SQL against this revision on a disposable database. Downgrades remain operator work.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-056: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/admin_routes.py#register_admin_routes`
Decision: waived, because Missed M0258. Only server initialization calls this. Check startup and route registration separately.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-057: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/browser_routes.py#register_browser_routes`
Decision: waived, because Missed M0232. Only server initialization calls this. Check startup and route registration separately.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-058: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/config.py#Settings.model_config`
Decision: waived, because Python .env loader intentionally dropped (ADR-012).
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-059: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/config.py#Settings.admin_database_url`
Decision: waived, because Alembic reads the environment directly outside replay. The Python service never uses this field.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-060: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `env:TOKEN_AUDIENCE`, `export:src/hr_leave_mcp/config.py#Settings.token_audience`
Decision: waived, because `http:0019-token-for-another-audience` Unused compatibility field. Audience is derived from the issuer. Case rejects a different audience but cannot establish a read of this setting.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-061: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `env:GOOGLE_JWKS_URI`, `export:src/hr_leave_mcp/config.py#Settings.google_jwks_uri`
Decision: waived, because Missed M0088, M0089. Client configured at startup. Check the JWKS endpoint in the server fixture.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-062: Waive 8 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 8 obligations: `env:SMTP_FROM_EMAIL`, `env:SMTP_HOST`, `env:SMTP_PORT`, `env:SMTP_USE_TLS`, `export:src/hr_leave_mcp/config.py#Settings.smtp_from_email`, `export:src/hr_leave_mcp/config.py#Settings.smtp_host`, `export:src/hr_leave_mcp/config.py#Settings.smtp_port`, `export:src/hr_leave_mcp/config.py#Settings.smtp_use_tls`
Decision: waived, because Missed M0181. Configured when building the notifier. Verify transport options at startup.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-063: Waive 4 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 4 obligations: `env:SMTP_PASSWORD`, `env:SMTP_USERNAME`, `export:src/hr_leave_mcp/config.py#Settings.smtp_password`, `export:src/hr_leave_mcp/config.py#Settings.smtp_username`
Decision: waived, because The SMTP sink does not exercise AUTH. A one-off probe against a local SMTP sink showed that the Rust notifier matched Python: STARTTLS was required before authentication, PLAIN credentials were sent the same way, and partial recipient refusal behaved the same.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-064: Waive 3 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 3 obligations: `env:HOST`, `export:src/hr_leave_mcp/config.py#Settings.host`, `export:src/hr_leave_mcp/config.py#Settings.port`
Decision: waived, because Missed M0002. Listener setup precedes every HTTP request. Check launch and bind behavior separately.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-065: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/directory_reconcile.py#GOOGLE_DIRECTORY_USERS_URL`
Decision: waived, because Default constant evaluated on import. The factory passes the configured URL explicitly.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-066: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/directory_reconcile.py#GoogleDirectoryClient.fetch_user_states`
Decision: waived, because `jobs/reconcile-paging` Protocol stub only. The concrete client runs in jobs.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-067: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `export:src/hr_leave_mcp/domain.py#AuditOutcome`, `export:src/hr_leave_mcp/domain.py#AuditSource`
Decision: waived, because `http:0181-submit` Type aliases only. Check the emitted audit rows.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-068: Waive 6 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 6 obligations: `export:src/hr_leave_mcp/domain.py#EmailNotifier.on_cancellation`, `export:src/hr_leave_mcp/domain.py#EmailNotifier.on_decision`, `export:src/hr_leave_mcp/domain.py#EmailNotifier.on_submission`, `export:src/hr_leave_mcp/domain.py#NullEmailNotifier.on_cancellation`, `export:src/hr_leave_mcp/domain.py#NullEmailNotifier.on_decision`, `export:src/hr_leave_mcp/domain.py#NullEmailNotifier.on_submission`
Decision: waived, because Protocol and no-op callbacks. The server injects TemplateEmailNotifier. Reconcile never calls these callbacks.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-069: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/domain.py#LeaveDomainService.get_payslip_for_download`
Decision: waived, because `http:0232-payslip` No route calls the metadata-only helper. The browser calls download_payslip_pdf.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-070: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `export:src/hr_leave_mcp/main.py#build_app`, `export:src/hr_leave_mcp/main.py#main`
Decision: waived, because Missed M0002. Only server initialization calls this. Check startup and route registration separately.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-071: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/mcp_server.py#T`
Decision: waived, because Generic type variable has no wire behavior.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-072: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `export:src/hr_leave_mcp/mcp_server.py#create_http_app`, `export:src/hr_leave_mcp/mcp_server.py#create_mcp_server`
Decision: waived, because Missed M0151. Only server initialization calls this. Check startup and route registration separately.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-073: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/models.py#AllowlistModel.model_config`
Decision: waived, because Missed M0142. Pydantic consumes this at class creation. Check extra-field policy in model tests.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-074: Waive 4 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 4 obligations: `export:src/hr_leave_mcp/notifications.py#EmailTransport.send`, `export:src/hr_leave_mcp/storage.py#ObjectStorage.exists`, `export:src/hr_leave_mcp/storage.py#ObjectStorage.get_bytes`, `export:src/hr_leave_mcp/storage.py#ObjectStorage.put_bytes`
Decision: waived, because Protocol only.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-075: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `error:src/hr_leave_mcp/oauth.py#OAuthService.resolve_client:raise OAuthError( "invalid_client", "CIMD clients must use t`, `export:src/hr_leave_mcp/oauth.py#CIMD_AUTH_METHODS`
Decision: waived, because Unsupported client authentication. Testing it requires a public HTTPS fetch (ADR-021). M0074 stops at DNS. See `cimd_document_failures` for related unit checks.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-076: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/oauth.py#MAX_CIMD_BYTES`
Decision: waived, because Metadata size cap. Testing it requires a public HTTPS fetch (ADR-021). M0074 stops at DNS. See `cimd_document_failures` for related unit checks.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-077: Waive 3 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 3 obligations: `export:src/hr_leave_mcp/oauth.py#GoogleOIDCClient.build_authorization_url`, `export:src/hr_leave_mcp/oauth.py#GoogleOIDCClient.verify_callback_code`, `export:src/hr_leave_mcp/oauth.py#MetadataFetcher.fetch_client_metadata`
Decision: waived, because Protocol methods, implemented by the HTTP and live Google clients.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-078: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/oauth_routes.py#register_oauth_routes`
Decision: waived, because Missed M0105. Only server initialization calls this. Check startup and route registration separately.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-079: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `export:src/hr_leave_mcp/storage.py#LocalPrivateStorage.exists`
Decision: waived, because No caller in the service. get_bytes checks is_file itself.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-080: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `env:ADMIN_DATABASE_URL`, `env:DATABASE_URL`
Decision: waived, because `http:0142-balance` Alembic URL selection runs before case recording. Verify both roles in migration tests (ADR-011). The application uses DATABASE_URL for the pool.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-081: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/admin_domain.py#HRAdminDomainService.bulk_upload_payslips_zip:raise DomainError("Private object storage is not configured.`
Decision: waived, because `http:0340-admin-upload-payslips` main.build_app always supplies LocalPrivateStorage.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-082: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/domain.py#parse_uuid:raise ValidationError(f"{field_name} must be a valid UUID.")`
Decision: waived, because `http:0198-submit-preview-id-not-a-string` Non-string rejected by MCP validation before parse_uuid. Route IDs are strings.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-083: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/domain.py#LeaveDomainService.submit_leave_request:raise ValidationError("Leave type is no longer available.")`
Decision: waived, because `http:0181-submit` Preview references leave_types by foreign key. No deletion surface.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-084: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/domain.py#LeaveDomainService.set_employee_status:raise ForbiddenError()`
Decision: waived, because `http:0277-admin-employee-status` HR routes always supply the authenticated actor. Directory uses a different source.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-085: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/domain.py#LeaveDomainService.mark_document_received:raise ForbiddenError()~2`
Decision: waived, because `http:0325-admin-document-received` Only the HR route invokes this method. Browser uploads use upload_leave_document.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-086: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `error:src/hr_leave_mcp/domain.py#LeaveDomainService.get_payslip_for_download:raise`, `error:src/hr_leave_mcp/domain.py#LeaveDomainService.get_payslip_for_download:raise ForbiddenError()`
Decision: waived, because `http:0235-payslip-not-found` No caller of the metadata-only method. The PDF failure follows a different method.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-087: Waive 2 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 2 obligations: `error:src/hr_leave_mcp/domain.py#LeaveDomainService.download_payslip_pdf:raise DomainError("Private object storage is not configured.`, `error:src/hr_leave_mcp/domain.py#LeaveDomainService.upload_leave_document:raise DomainError("Private object storage is not configured.`
Decision: waived, because `http:0232-payslip`, `http:0256-document-upload` Storage always supplied by build_app.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-088: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/mcp_server.py#_current_auth:raise ToolError("403: Access denied.")`
Decision: waived, because `http:0015-no-token` The bearer middleware installs a context or stops the request before tool dispatch.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-089: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/mcp_server.py#_call_domain:raise ToolError(f"{exc.status_code}: {exc.message}") from No`
Decision: waived, because The nine tools raise the two mapped subclasses. The domain’s generic storage errors belong to the browser routes.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-090: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#HttpMetadataFetcher.fetch_client_metadata:raise OAuthError("invalid_client", "Invalid CIMD client_id U`
Decision: waived, because `http:0076-authorize-cimd-url-without-path` resolve_client rejects a malformed ID at 566 before invoking the fetcher.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-091: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#HttpMetadataFetcher.fetch_client_metadata:raise OAuthError( "invalid_client", "Failed to fetch client `
Decision: waived, because Connection closed before headers. Testing it requires a public HTTPS fetch (ADR-021). M0074 stops at DNS.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-092: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#HttpMetadataFetcher.fetch_client_metadata:raise OAuthError( "invalid_client", f"Client metadata docume`
Decision: waived, because HTTP 404. Testing it requires a public HTTPS fetch (ADR-021). M0074 stops at DNS. See `cimd_document_failures` for related unit checks.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-093: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#HttpMetadataFetcher.fetch_client_metadata:raise OAuthError( "invalid_client", "Client metadata documen`
Decision: waived, because 65,537-byte response. Testing it requires a public HTTPS fetch (ADR-021). M0074 stops at DNS. See `cimd_document_failures` for related unit checks.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-094: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#HttpMetadataFetcher.fetch_client_metadata:raise OAuthError( "invalid_client", "Client metadata documen~2`
Decision: waived, because Malformed JSON. Testing it requires a public HTTPS fetch (ADR-021). M0074 stops at DNS. See `cimd_document_failures` for related unit checks.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-095: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#HttpMetadataFetcher.fetch_client_metadata:raise OAuthError( "invalid_client", "Client metadata documen~3`
Decision: waived, because Array in place of object. Testing it requires a public HTTPS fetch (ADR-021). M0074 stops at DNS. See `cimd_document_failures` for related unit checks.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-096: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#LiveGoogleOIDCClient.build_authorization_url:raise OAuthError( "server_error", "Google OIDC is not config`
Decision: waived, because No suite has both an empty client ID and dev login off. D0001 opens the picker. `dev_gate_all_combinations` checks selection only.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-097: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#LiveGoogleOIDCClient.verify_callback_code:raise OAuthError( "access_denied", "Google token exchange fa`
Decision: waived, because M0089 uses the single successful token reply (ADR-021). No connection-close action in this sink.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-098: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#LiveGoogleOIDCClient.verify_callback_code:raise OAuthError( "access_denied", "Google rejected the auth`
Decision: waived, because M0089 uses the single successful token reply (ADR-021). HTTP 400 would replace all successful exchanges.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-099: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#LiveGoogleOIDCClient.verify_callback_code:raise OAuthError( "access_denied", "Google response missing `
Decision: waived, because M0089 uses the single successful token reply (ADR-021). A missing ID token would replace all successful exchanges.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-100: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#LiveGoogleOIDCClient.verify_callback_code:raise OAuthError( "access_denied", "Google ID token verifica`
Decision: waived, because M0089 uses the single successful token reply (ADR-021). An invalid ID token would replace all successful exchanges.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-101: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#LiveGoogleOIDCClient.verify_callback_code:raise OAuthError("access_denied", "Invalid Google token issu`
Decision: waived, because The single signed Google token cannot vary issuer (ADR-021). See `google_signature_and_claims_with_cached_keys`.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-102: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#LiveGoogleOIDCClient.verify_callback_code:raise OAuthError("access_denied", "Google email is not verif`
Decision: waived, because The single signed Google token cannot vary email verification (ADR-021). See `google_signature_and_claims_with_cached_keys`.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-103: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#LiveGoogleOIDCClient.verify_callback_code:raise OAuthError( "access_denied", "Account does not belong `
Decision: waived, because The single signed Google token cannot vary hosted domain (ADR-021). See `google_signature_and_claims_with_cached_keys`.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-104: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#OAuthService.resolve_client:raise OAuthError( "invalid_client", "CIMD metadata client_id`
Decision: waived, because Missing client ID. Testing it requires a public HTTPS fetch (ADR-021). M0074 stops at DNS. See `cimd_document_failures` for related unit checks.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-105: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#OAuthService.resolve_client:raise OAuthError( "invalid_client", "CIMD metadata must cont`
Decision: waived, because Missing redirect list. Testing it requires a public HTTPS fetch (ADR-021). M0074 stops at DNS. See `cimd_document_failures` for related unit checks.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-106: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#OAuthService.resolve_client:raise OAuthError( "invalid_client", "CIMD private_key_jwt cl`
Decision: waived, because Missing JWKS URI. Testing it requires a public HTTPS fetch (ADR-021). M0074 stops at DNS. See `cimd_document_failures` for related unit checks.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-107: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#OAuthService._verify_private_key_jwt:raise OAuthError( "invalid_client", "Client JWT assertion ve`
Decision: waived, because Invalid assertion. JWKS fetch requires public HTTPS (ADR-021). M0116 stops at DNS. Compare `client_keys_fetched_per_assertion`.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-108: Waive 1 obligation
Status: accepted (2026-12-19)
Context: no recorded case exercises 1 obligation: `error:src/hr_leave_mcp/oauth.py#OAuthService._verify_private_key_jwt:raise OAuthError( "invalid_client", "Client JWT assertion cl`
Decision: waived, because Wrong audience. JWKS fetch requires public HTTPS (ADR-021). M0116 stops at DNS. Compare `client_keys_fetched_per_assertion`.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-19.

## ADR-109: Waive 3 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 3 obligations: `error:src/hr_leave_mcp/oauth.py#OAuthService.complete_dev_mcp_authorization:raise OAuthError("access_denied", "Dev login is disabled.", `, `error:src/hr_leave_mcp/oauth.py#OAuthService.create_dev_browser_session:raise OAuthError("access_denied", "Dev login is disabled.", `, `error:src/hr_leave_mcp/oauth.py#OAuthService.start_dev_mcp_authorization:raise OAuthError("access_denied", "Dev login is disabled.", `
Decision: waived, because `http:0082-dev-authorize-in-google-mode`, `http:0083-dev-login-in-google-mode` Service guards shadowed by earlier dev gate in oauth_routes.py. Main cases hit route guards.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19.

## ADR-110: Waive 24 obligations
Status: accepted (2026-12-19)
Context: no recorded case exercises 24 obligations: `command:deploy/recovery.py#backup`, `command:deploy/recovery.py#drill`, `env:TMPDIR`, `error:deploy/recovery.py#(module):parser.error("keep archives outside the repository")`, `error:deploy/recovery.py#(module):parser.error("set TMPDIR to an encrypted scratch directory o`, `error:deploy/recovery.py#backup:raise SystemExit("Provide the verified full GPG recipient fi`, `error:deploy/recovery.py#backup:raise SystemExit("Stop all pilot writers and leave only post`, `error:deploy/recovery.py#drill:raise SystemExit("Isolated Postgres failed to start")`, `error:deploy/recovery.py#drill:raise SystemExit("Restored database rows or file hashes diff`, `error:deploy/recovery.py#drill:raise SystemExit("Unexpected link or special file in archive` and 14 more, listed in rust/obligations-decisions.toml
Decision: waived, because Pilot backup and restore are separate deployment tooling retained in Python under ADR-026 and exercised by the drill in deploy/RECOVERY.md.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-19 after reviewing all 24 IDs.

On 2026-12-20 ADR-134 removed four IDs from this waiver because the code no longer contains them.

## ADR-111: Attest 1 family: command
Status: accepted (2026-12-19)
Context: the ledger cannot prove this family complete (`command`: partial, 2 listed, 6 not listed)
Decision: attested by a person, because Service entry points in main, reconcile_job and seed map to serve (also default), reconcile and seed. Check `http:0002-health`, `jobs/reconcile-with-interval`, `jobs/seed-empty-database`. Alembic belongs to ADR-011. deploy/recovery.py is operations tooling outside the service.
Consequences: `app lift` accepts the family as it is listed today; the attestation stops holding as soon as the ledger of the family changes, and a new one is then needed

The maintainer approved this decision on 2026-12-19 and confirmed the deployment exclusion the same day.

## ADR-112: Attest 1 family: flag
Status: accepted (2026-12-19)
Context: the ledger cannot prove this family complete (`flag`: partial, 5 listed, 6 not listed)
Decision: attested by a person, because Both argparse options above plus `jobs/reconcile-unknown-option`. Review implicit help and exit handling under ADR-010. deploy/recovery.py is operations tooling outside the service.
Consequences: `app lift` accepts the family as it is listed today; the attestation stops holding as soon as the ledger of the family changes, and a new one is then needed

The maintainer approved this decision on 2026-12-19 and confirmed the deployment exclusion the same day.

## ADR-113: Attest 1 family: route
Status: accepted (2026-12-19)
Context: the ledger cannot prove this family complete (`route`: unknown, 0 listed, 8 not listed)
Decision: attested by a person, because All 38 FastMCP custom method/path declarations have matching recorded requests by inspection of the routes and TOMLs (20 admin, 3 browser, 14 OAuth/index, 1 health). Also check the MCP mount and nine tools (`http:0038-tools-list` and the domain cases), HEAD, redirects, 404/405, body caps and newline handling (`http:0003-health-head`, `http:0010-admin-with-trailing-slash`, `http:0005-unknown-route`, `http:0004-health-post`, `http:0014-newline-after-mcp`). A method/path match alone does not test streaming limits. deploy/recovery.py is operations tooling outside the service.
Consequences: `app lift` accepts the family as it is listed today; the attestation stops holding as soon as the ledger of the family changes, and a new one is then needed

The maintainer approved this decision on 2026-12-19 and confirmed the deployment exclusion the same day.

## ADR-114: Attest 1 family: env
Status: accepted (2026-12-19)
Context: the ledger cannot prove this family complete (`env`: partial, 34 listed, 6 not listed)
Decision: attested by a person, because PORT matched automatically. Check all 32 above against Settings and migration inputs. Decide separately on implicit proxy, certificate and database driver inputs. ADR-012 excludes .env. deploy/recovery.py is operations tooling outside the service.
Consequences: `app lift` accepts the family as it is listed today; the attestation stops holding as soon as the ledger of the family changes, and a new one is then needed

The maintainer approved this decision on 2026-12-19 and confirmed the deployment exclusion the same day.

## ADR-115: Attest 1 family: error-path
Status: accepted (2026-12-19)
Context: the ledger cannot prove this family complete (`error-path`: partial, 217 listed, 0 not listed)
Decision: attested by a person, because Explicit raises above. Review framework validation, returned HTTP errors, exceptions from dependencies and transport failures separately. Include `http:0032-mcp-body-not-json`, `http:0148-balance-year-not-a-number`, `http:0275-admin-employee-malformed-json` and ADR-014’s error-text exclusions. deploy/recovery.py is operations tooling outside the service.
Consequences: `app lift` accepts the family as it is listed today; the attestation stops holding as soon as the ledger of the family changes, and a new one is then needed

The maintainer approved this decision on 2026-12-19 and confirmed the deployment exclusion the same day.

## ADR-116: Designs for the product fixes after the lift
Status: accepted (2026-12-19)
Context: The Python service has ten blocking issues, B1 to B10, and four paired usability
issues, U2, U3, U4 and U9. The policy choices behind their fixes are numbered Q1 to Q16.
Decision: Adopt the Rust designs for B1 to B10 and U2, U3, U4 and U9 that ADR-117 to ADR-138
record. This adopts the designs only: every change to a recorded case still needs the
maintainer's approval by manifest, case name and exact diff, recorded here (ADR-026). Recovery
targets for Q15 (RPO and RTO) are set by each site.
Consequences: After the lift and the ADR-019 cutover, the fixes start, each with a failing test
first.

## ADR-117: Pilot startup and Rust cutover (B6, Q10)

Status: accepted under ADR-116 (2026-12-19).

The standalone Rust build met ADR-019's replay and resource gates. The pilot
uses the reviewed scratch image from `rust/Dockerfile` for all three commands.
Keep the last Python image with its matching deployment files for rollback.

`APP_PROFILE=pilot` selects startup validation before database access or bind.
Reject an empty or unknown selector. An absent selector preserves development
and recorded behavior, including migration before ordinary server settings.
The pilot rejects seed. Errors identify invalid settings without their values.

- `migrate` is a one-shot command. In the pilot only this job receives the
  `hr_admin` DSN. It applies the embedded Alembic revisions and grants
  `hr_app` read access to the version stamp even on an existing database.
- `serve` (also the default) takes the `hr_app` DSN, checks for exactly one
  matching head revision and never migrates in the pilot. It requires an
  absolute storage path, matching canonical HTTPS issuer and base URL,
  Workspace login, dev login explicitly off, Secure cookies and authenticated
  STARTTLS mail. The audience is the issuer plus `/mcp/employee`. Keep the
  reviewed Google endpoints. Use independent random 32-byte hex signing and
  database secrets. The deployment shell checks separation across roles.
- `reconcile` alone receives delegated Directory credentials. Check the
  domain, delegated address, service account and ability to sign an assertion
  before connecting. Keep the hourly schedule. The app and sync start only
  after migration succeeds.

The nginx gateway checks the private app's `/health` from outside the scratch
image. No shell or probe subcommand is required in the app. Verify the
deployed selector and role separation with `deploy/smoke.sh` before release.

Pilot DSNs reject all query parameters, including `sslmode`. For Postgres on
another host, set `PGSSLMODE=verify-full` and `PGSSLROOTCERT` in the environment
of `migrate`, `app` and `reconcile`. SQLx reads both variables. Mount the CA
certificate at the specified path in each container. The bundled single-host
Compose stack requires neither setting.

## ADR-118: Lock order for leave writes (B3)
Status: accepted (2026-12-19)
Context: B3 (Q3, ADR-116). `submit` checked for overlapping
requests before it locked the balance, so two previews of one day, or of one day in two leave
types, could both be reserved by concurrent submissions.
Decision: Every leave write that takes more than one lock first locks the employee row
(`SELECT ... FOR NO KEY UPDATE`, which leaves foreign key checks free), then the request or
preview, then the balance. The helpers are `domain/service/tools/writes.rs::{lock_employee,
lock_request_employee}`, used by `submit`, `cancel`, `apply_decision` and
`admin/service.rs::lock_request` (HR cancel and correction). Reads after the wait run under READ
COMMITTED and see what the previous holder committed. Writers that take one lock (document
receipt and upload) and the balance-only HR writers are unchanged; B2 adds its locks in this order.
Consequences: One employee's leave writes run one at a time; different employees do not wait for
each other. Sequential behavior, messages and validation order are unchanged. The ignored test
`domain::service::tests::concurrent_previews_reserve_one_employee_day_once` needs a new, empty
`foundation_*` database in DATABASE_URL and ADMIN_DATABASE_URL on each run; it migrates and seeds it.

## ADR-119: Require a disposable database for test resets and migrations
Status: accepted (2026-12-19)
Context: B9 under ADR-116. A development volume can appear on a recording port.
The Rust integration test `unmarked_database_refuses_recording_reset` lost its sentinel
on the old reset path even with a dedicated Compose project.
Decision: Require `HR_ALLOW_TEST_TRUNCATE=1` and the database comment
`hr-leave-disposable-test` used by pytest. Only provisioning may set the comment, on a
freshly created test database. Use a unique Compose project per CI attempt and local run.
Check `shobj_description` for the current database on the connection that will run test
DDL or reset SQL. Resolve catalog functions, tables and equality operators explicitly
in `pg_catalog` because the database can supply its own search path. Both job reset
modes delegate to the same guard. Comparison tests check the admin and application
databases and retain their separate application pool.

Seed is outside this guarantee. It inserts synthetic rows and skips conflicts without
truncating tables or migrating the schema. `foundation-check seed` checks the marker as a preflight,
then `seed::run` opens a separate connection. Use a fresh test database and isolated
storage because seed can rewrite synthetic payslip files even when a row already exists.

Consequences: Set both database URLs and the explicit recording port before test startup.
Either test environment variable selects guarded Rust migration. Ordinary startup with
neither set and the privileges of `db::server_pool` are unchanged. Replay and drift
fail early on an unmarked volume. No recorded case changes. See the
[setup commands](recording/README.md#disposable-postgres-and-replay).

## ADR-120: Origin, trusted ingress and pilot quotas (B10, Q11)

Status: design accepted under ADR-116 (2026-12-19).

Check every method at the decoded MCP endpoint, including slash redirects,
before bearer validation, audit or tool dispatch. Accept no Origin header or
exactly one field equal to the configured HTTPS origin. Return 403 otherwise.
Use nginx's bundled njs module to inspect raw fields before proxying can hide
an empty field. Keep the same policy in Rust for direct requests.

Preserve the TCP peer. Only exact addresses in `TRUSTED_INGRESS_IPS` (empty
by default) can supply a single client IP and HTTPS forwarding scheme.
Ignore chains, duplicates and invalid IPs. All routes and source quotas use
the same sanitized address. Compose reserves one gateway IP outside the
dynamic address range so other containers cannot inherit its trust when
the gateway is down. nginx overwrites incoming forwarding headers.

In the ADR-117 pilot, mirror the gateway source rates and bursts in Rust.
Registration and authorization also charge the account of a live browser
session. This lookup leaves the audit log and `last_seen_at` unchanged.
Starting authorization never consumes a client allowance. Charge the client
and account at token exchange only after PKCE or refresh token validation,
before rotating credentials. Charge signed-in uploaders before body parsing.
Return a generic 429 on exhaustion.

Buckets are shared across listeners, expire when replenished and reset on
restart. At the 16,384-key limit, admit a new key by evicting the bucket
that will refill first. Revisit shared enforcement before scaling beyond
the single-host pilot.

On 2026-12-19 the maintainer approved each of the three changes below separately
under ADR-026 and ADR-116. In the main manifest (`rust/app-cases/rust-anything.json`),
only line 2 of each named `.effects` file changes. With no trusted ingress
configured, the server ignores the direct client's forwarded address and
records the socket peer. All three requests still return 200 SSE.

`0151-balance-forwarded-ip`

```diff
- +audit_log,[..],[..]+00,MCP_TOOL,get_leave_balance,emp-alice,alice@acme.test,203.0.113.9,emp-alice:2026,OK
+ +audit_log,[..],[..]+00,MCP_TOOL,get_leave_balance,emp-alice,alice@acme.test,127.0.0.1,emp-alice:2026,OK
```

`0152-balance-forwarded-ipv6`

```diff
- +audit_log,[..],[..]+00,MCP_TOOL,get_leave_balance,emp-alice,alice@acme.test,2001:db8::1,emp-alice:2026,OK
+ +audit_log,[..],[..]+00,MCP_TOOL,get_leave_balance,emp-alice,alice@acme.test,127.0.0.1,emp-alice:2026,OK
```

`0153-balance-forwarded-garbage`

```diff
- +audit_log,[..],[..]+00,MCP_TOOL,get_leave_balance,emp-alice,alice@acme.test,,emp-alice:2026,OK
+ +audit_log,[..],[..]+00,MCP_TOOL,get_leave_balance,emp-alice,alice@acme.test,127.0.0.1,emp-alice:2026,OK
```

## ADR-121: Atomic payslip publication (B4, Q6)
Status: accepted (2026-12-19)
Context: B4 (Q6, ADR-116). `bulk_upload_payslips_zip` wrote each
PDF over its stable key `payslips/<period>/<employee>.pdf` before the batch transaction could
roll back, so a failure on the second file left the first owner's browser serving the new bytes.
Decision: Each payslip version is created once, under `payslips/<period>/<employee>/<sha256>.pdf`
(`storage.rs::publish_bytes`: a synced staged file linked only if the key is free; a retry must
find the same bytes; every success syncs each directory from the key's up to the storage root).
All files are stored before any reference changes. One transaction then locks the employees and
their payslips (ADR-118 order), rechecks the prior keys and row versions (`xmin`), switches every
reference and writes the success audit. A failed upload therefore leaves the published batch
intact. Rows with legacy keys stay readable, since downloads follow `file_key`. Superseded files
are kept: Q6 keeps them recoverable until the retention and backup window closes, and no
retention length is approved yet.
New message: if another upload changes the same payslips between staging and commit, the upload
fails validation with "Payslips for <period> changed during this upload. Upload the ZIP again."
No recorded case reaches it.
Recorded case: on 2026-12-19 the maintainer approved main `0340-admin-upload-payslips` on its own,
lines 5 to 8 of its `.effects`, and nothing else. Before:
```
+payslips,emp-alice,2026-12,2026-12-28,payslips/2026-12/emp-alice.pdf,emp-hr,[..]+00
+payslips,emp-bob,2026-12,2026-12-28,payslips/2026-12/emp-bob.pdf,emp-hr,[..]+00
+file,payslips/2026-12/emp-alice.pdf,b33d993e7d531bee3c074125a3b53c7e506b9c8a282219b553d2ccf336104e07
+file,payslips/2026-12/emp-bob.pdf,a9f6a24878bb24880fc737b9f0cd77026a06aeb7424e72b424d50977285abb4c
```
After:
```
+payslips,emp-alice,2026-12,2026-12-28,payslips/2026-12/emp-alice/b33d993e7d531bee3c074125a3b53c7e506b9c8a282219b553d2ccf336104e07.pdf,emp-hr,[..]+00
+payslips,emp-bob,2026-12,2026-12-28,payslips/2026-12/emp-bob/a9f6a24878bb24880fc737b9f0cd77026a06aeb7424e72b424d50977285abb4c.pdf,emp-hr,[..]+00
+file,payslips/2026-12/emp-alice/b33d993e7d531bee3c074125a3b53c7e506b9c8a282219b553d2ccf336104e07.pdf,b33d993e7d531bee3c074125a3b53c7e506b9c8a282219b553d2ccf336104e07
+file,payslips/2026-12/emp-bob/a9f6a24878bb24880fc737b9f0cd77026a06aeb7424e72b424d50977285abb4c.pdf,a9f6a24878bb24880fc737b9f0cd77026a06aeb7424e72b424d50977285abb4c
```
Python comparison: `tests/admin_service.py` (`admin_service_against_python`) now expects exactly
this key for every payslip Python stores. It derives the key from Python's period, employee and the
stored file's SHA-256, in both the `payslips` snapshot and the stored file list. Its only batch
upload used to be rejected before any write, so it gained one accepted two-file batch (2027-04)
to make the key comparison real.
Consequences: Storage grows by one file per published version until a retention policy allows
collection. U9 adds replacement consent on top of this publication step.

## ADR-122: Check the exact set of approved original differences

Status: accepted (2026-12-19)

ADRs 120 and 121 changed four main recordings with the maintainer's approval.
The Python reference still produces the previous effects. `rust-anything app drift`
returns exit code 1 for these differences and for regressions alike.

Add a line to `rust/approved-changes.txt` only with the maintainer's approval of
that individual case, recorded in its ADR. Each line contains the suite path
used by `replay.sh`, the full case name and the ADR number. Use `.` for main
and `rust/jobs` for jobs even when the runner copies jobs to a temporary directory.

For each suite, `sh rust/replay.sh drift` checks the JSON report with the
virtual environment's isolated Python interpreter. Every Rust case must match.
Python must differ on exactly the listed cases. Both an unexpected difference
and a listed case matching again fail the check. Changed recordings reported
by the tool and new unrecorded examples still fail. Replay reads no approvals.

The list checks case identities. Review the actual effects against each ADR
when changing a recording, since a different Python mismatch on the same case
would leave the set unchanged.

## ADR-123 · Approved pilot clients and browser-bound consent (B5)

The pilot server requires `PILOT_CLIENTS` (see [deployment](../deploy/README.md#oauth-client-registry)).
IT supplies unique client IDs, recipient names and exact callback URLs. Check the
ID before any metadata lookup and check all registered callbacks on cache hits
and new metadata. Reject a different requested callback even on loopback. The
pilot disables DCR. Registration alone cannot confer approval. Recheck approval
at authentication, exchange and renewal. Pilot code and refresh token hashes
include the recipient, ID and sorted callbacks, so earlier credentials cannot
be used under a different approval. Access tokens retain their existing lifetime.

Bind every Google MCP start and pilot browser sign-in to the initiating browser.
Send a short-lived HttpOnly SameSite=Lax cookie, Secure with a `__Host-` prefix
on secure deployments. Google receives only its digest as state. Consume the
state and reject a missing or wrong binding before exchanging the Google code.
The synthetic development picker stays separate.

After a verified MCP login, show a no-store page with the recipient, callback,
scope, capabilities, fields and privacy notice. Only the original browser can
submit its random CSRF token to POST `/oauth/consent`. Consume the decision once,
including denial. Recheck the active employee and verified email before issuing
a code with the server-held parameters. The single pilot process holds at most
1,024 pending decisions until login state expiry. A verified MCP callback
replaces that employee's previous pending decision before the capacity check.
The consent page uses `Referrer-Policy: same-origin` so the browser sends the
expected Origin on the form POST through the gateway. Restarting clears pending
decisions. A second start in the same browser replaces the cookie. No schema
change is needed.

The registry examples are synthetic.

### Recording approvals

On 2026-12-19 the maintainer approved each of the following 26 cases under
ADR-026 and ADR-116. Requests, manifests and normalizers are unchanged. The existing
secret normalizer masks the random cookie value. The literal declarations
ensure that each normalized value is compared exactly.

**Main starts** in `rust/app-cases/rust-anything.json` gain the
initiating browser cookie. Status 302 and Location stay unchanged.
Each of these `.toml` files under `http/` has the same change.

- `0061-authorize`
- `0062-authorize-head`
- `0063-authorize-with-issuer-as-resource-and-blank-scope`
- `0068-authorize-registered-https-redirect-without-state`
- `0073-authorize-cached-cimd-client`

```diff
-literal = ["header location"]
+literal = ["header location", "header set-cookie"]
+set-cookie = "hr_login=[..]; HttpOnly; Max-Age=600; Path=/; SameSite=lax"
```

**Prod starts** in `rust/prodmode/rust/app-cases/rust-anything.json` gain the
initiating browser cookie. Status 302 and Location stay unchanged.
Each of these `.toml` files under `http/` has the same change.

- `0006-authorize`
- `0007-authorize-with-the-issuer-as-resource`
- `trap-083-get-authorize`
- `trap-084-get-authorize`
- `trap-097-get-authorize`
- `trap-173-get-authorize`
- `trap-179-get-authorize`
- `trap-186-get-authorize`
- `trap-207-get-authorize`
- `trap-221-get-authorize`
- `trap-226-get-authorize`
- `trap-242-get-authorize`
- `trap-243-get-authorize`
- `trap-261-get-authorize`
- `trap-266-get-authorize`
- `trap-271-get-authorize`
- `trap-272-get-authorize`
- `trap-297-get-authorize`
- `trap-300-get-authorize`

```diff
-literal = ["header location"]
+literal = ["header location", "header set-cookie"]
+set-cookie = "__Host-hr_login=[..]; HttpOnly; Max-Age=600; Path=/; SameSite=lax; Secure"
```

**Callbacks without a binding cookie** consume the seeded state and
record a denial before contacting Google. Neither issues a code.

- `rust/app-cases/rust-anything.json` · `0091-google-mcp-authorization`
- `rust/prodmode/rust/app-cases/rust-anything.json` · `0010-google-mcp-authorization`

Both responses have the same `.toml` change.

```diff
-status = 302
-literal = ["header location"]
+status = 403
+literal = ["effects"]
-location = "http://127.0.0.1:33418/callback?code=[..]&state=client-state-1"
+content-type = "application/json"
```

Both `.body` files go from empty to this line without a trailing newline.

```diff
+{"error":"access_denied","error_description":"Access denied."}
```

`0091-google-mcp-authorization.effects` keeps the state deletion unchanged.

```diff
-http POST http://oauth2.googleapis.test/token
-content-type: application/x-www-form-urlencoded
-
-code=rec-google-code&client_id=recording.apps.googleusercontent.com&client_secret=recording-only-google-client-secret&redirect_uri=http%3A%2F%2Fhr.example.test%2Foauth%2Fgoogle%2Fcallback&grant_type=authorization_code
-+audit_log,[..],[..]+00,WEB_ROUTE,oauth_authorize,emp-alice,alice@acme.test,127.0.0.1,rec-public-client,OK
-+oauth_authorization_codes,[..],rec-public-client,emp-alice,http://127.0.0.1:33418/callback,13QMMIJtH9CDpRlj-SUHoYAaIEVxRWBOdnaTwlvDJVY,S256,mcp:employee,http://hr.example.test/mcp/employee,[..]+00,,[..]+00
++audit_log,[..],[..]+00,WEB_ROUTE,google_oidc_callback,,,127.0.0.1,rec-public-client,FORBIDDEN
```

`0010-google-mcp-authorization.effects` keeps the state deletion unchanged.

```diff
-http POST http://oauth2.googleapis.test/token
-content-type: application/x-www-form-urlencoded
-
-code=rec-google-code&client_id=recording.apps.googleusercontent.com&client_secret=recording-only-google-client-secret&redirect_uri=https%3A%2F%2Fhr.example.test%2Fportal%2Foauth%2Fgoogle%2Fcallback&grant_type=authorization_code
-+audit_log,[..],[..]+00,WEB_ROUTE,oauth_authorize,emp-alice,alice@acme.test,127.0.0.1,rec-public-client,OK
-+oauth_authorization_codes,[..],rec-public-client,emp-alice,http://127.0.0.1:33418/callback,13QMMIJtH9CDpRlj-SUHoYAaIEVxRWBOdnaTwlvDJVY,S256,mcp:employee,http://hr.example.test/mcp/employee,[..]+00,,[..]+00
++audit_log,[..],[..]+00,WEB_ROUTE,google_oidc_callback,,,127.0.0.1,rec-public-client,FORBIDDEN
```

## ADR-124: Opening balances agree with live leave (B2, Q2)
Status: accepted (2026-12-19)
Context: B2 (Q2, ADR-116). A CSV import without `used_days`
wrote 0 over the stored total, so HR cancellation of approved leave could take used below zero,
and a single save accepted used above the entitlement.
Decision:
- `used_days` is HR's total, approved leave included. When it is omitted (empty cell, missing
  column, empty or null field) the stored total stays; a new row starts at the approved days.
  A total below the approved days is rejected, and so is an entitlement below used plus held.
- Holds are never set by HR writes: a new row starts with the pending days, an existing row keeps
  its own. Mismatches with pending rows are reported, not changed. A stored negative used or held
  that a write would keep is a row error saying the row needs repair in the database: the app
  cannot repair a negative hold, only an operator with database access can.
- A CSV batch with a duplicate normalized key (employee, upper-case type, year) is rejected
  whole, as is a batch with any row that breaks a rule above. Row numbers follow `check_known`.
- `upsert_leave_balance` and `import_opening_balances_csv` lock the employees (sorted), then each
  balance in key order (ADR-118). `cancel_leave_request_as_hr` locks the balance after the
  request and refuses to take used or held below zero. `correct_approved_leave_days` already
  checked both bounds. Submit, cancel and decide keep their ADR-118 order and are bounded by the
  checks below.
- Revision 0004 (Rust only, after Python's 0003) adds `leave_balances_nonnegative` and
  `leave_balances_within_entitlement` as NOT VALID checks, and the `leave_balance_discrepancies`
  view (negative, over entitlement, used below approved, held unlike pending). Every migrate run
  prints the number of such rows to stderr when it is not zero. Nothing is repaired automatically.
Historical rows: NOT VALID lets the revision succeed on a database that still has bad rows,
while every inserted or changed row must pass. A write that would leave a bad row bad violates a
check; `From<sqlx::Error> for DomainError` turns that violation of either check into the
validation error "This leave balance needs HR repair before it can change.", so every employee,
manager and HR path answers 400, not 500. Every migrate run counts the discrepancies and then runs
`VALIDATE CONSTRAINT` for each check that is still NOT VALID and that no row breaks. A fresh
database ends with both validated; an old one gets each validated on the first migrate after HR
repairs its rows. This is the approved design (report first, validate after repair).
Consequences: Messages are new only where Python accepted inconsistent data. No recorded case
changes. `admin/tests::csv_imports_match_python` checks that the Rust-only duplicate-key errors are
exactly the repeated normalized keys of each input, then compares the rest with Python as before,
and maps an omitted `used_days` to Python's 0.0 for the parse comparison. `tests/foundation.py`
expects exactly what 0004 adds beyond Python's head (its SQL, both checks validated, its stamp),
and returns a database to Python's head before each Alembic command. CI checks for revision
0004 after startup.

## ADR-125: Preserve the origin of browser form submissions

Status: accepted by the maintainer on 2026-12-19.

Under the [Fetch rules for the Origin header](https://fetch.spec.whatwg.org/#append-a-request-origin-header),
a form POST from a page with `Referrer-Policy: no-referrer` carries `Origin: null`
even when it posts back to the same origin. The pilot gateway rejects this with
403. HR forms and employee document uploads therefore fail before the app
can check the session and CSRF token.

On the Rust image before the referrer-policy change, an authenticated GET of
`/admin/holidays` through the TLS gateway returned 200 with `no-referrer`.
We submitted the same valid form twice with curl, setting Origin explicitly.
With `null`, nginx returned 403, the holidays table stayed empty and the audit
count stayed at one. With `https://hr.example.test`, the app returned 303 to
`/admin/holidays`, saved one holiday and added one audit row.

Use `Referrer-Policy: same-origin` on every response that uses
`BROWSER_SECURITY_HEADERS`. A form posting back to this origin retains the
real Origin, so nginx can keep rejecting null or foreign origins.
[Referrer Policy §3](https://www.w3.org/TR/referrer-policy/#referrer-policy-same-origin)
allows the referring URL on the same origin and sends no referrer to other
origins. The smoke test checks the form's policy as well as both POST outcomes
because curl does not derive Origin from the page.

The maintainer approved each of the 154 cases below on 2026-12-19. The only
approved change in each recording under this decision is

```diff
-referrer-policy = "no-referrer"
+referrer-policy = "same-origin"
```

For ADR-122, keep one line per suite and case. List distinct ADR numbers
separated by commas when multiple approvals apply. Main case
`0340-admin-upload-payslips` has both ADR-121 for the payslip storage effects
and ADR-125 for this header. Its effects stay unchanged here. Together with
ADR-120 and ADR-121 this gives 153 distinct approved main differences, two
each in devmode and prodmode, and none in jobs. ADR-123 adds 6 main and
20 prodmode cases, so `approved-changes.txt` then lists
159 main, 2 devmode, 22 prodmode and 0 jobs.

### Main (`.`, 150 cases)

```text
0232-payslip
0233-payslip-head
0234-payslip-file-missing
0235-payslip-not-found
0236-payslip-of-another-employee
0237-payslip-signed-out-browser
0238-payslip-signed-out
0239-payslip-expired-session
0240-payslip-suspended-employee
0241-document-page
0242-document-page-uppercase-id
0243-document-page-not-required
0244-document-page-of-another-employee
0245-document-page-bad-id
0246-document-page-signed-out-browser
0247-document-upload-wrong-csrf
0248-document-upload-without-csrf
0249-document-upload-by-another-employee
0250-document-upload-empty-file
0251-document-upload-unsupported-file
0252-document-upload-bad-id
0253-document-upload-signed-out
0254-document-upload-malformed-multipart
0255-document-upload-uppercase-id
0256-document-upload
0257-document-upload-again
0258-admin
0259-admin-page
0260-admin-not-an-admin
0261-admin-signed-out-browser
0262-admin-signed-out
0263-admin-employees
0264-admin-create-employee
0265-admin-create-employee-by-form
0266-admin-employees-page
0267-admin-employee-missing-fields
0268-admin-employee-bad-status
0269-admin-employee-own-manager
0270-admin-employee-unknown-manager
0271-admin-employee-duplicate-email
0272-admin-employee-without-csrf
0273-admin-employee-wrong-csrf
0274-admin-employee-as-non-admin
0275-admin-employee-malformed-json
0276-admin-employee-json-not-an-object
0277-admin-employee-status
0278-admin-employee-status-invalid
0279-admin-employee-status-unknown-employee
0280-admin-leave-types
0281-admin-create-leave-type
0282-admin-update-leave-type-by-form
0283-admin-leave-type-missing-fields
0284-admin-leave-types-page
0285-admin-balances-for-year
0286-admin-balances-bad-year-ignored
0287-admin-balances-superscript-year
0288-admin-set-balance
0289-admin-update-balance
0290-admin-set-balance-by-form
0291-admin-balance-year-not-a-number
0292-admin-balance-negative
0293-admin-balance-too-large
0294-admin-balance-quarter-day
0295-admin-balance-nan
0296-admin-balance-used-days-not-a-number
0297-admin-balance-unknown-employee
0298-admin-balance-unknown-leave-type
0299-admin-balances-page
0300-admin-import-balances
0301-admin-import-balances-as-json
0302-admin-import-bad-header
0303-admin-import-header-only
0304-admin-import-with-errors
0306-admin-holidays
0307-admin-add-holiday
0308-admin-rename-holiday-by-form
0309-admin-holiday-loose-date
0310-admin-holiday-impossible-date
0311-admin-holiday-without-name
0312-admin-holidays-page
0313-admin-delete-holiday
0314-admin-delete-missing-holiday
0315-admin-delete-holiday-bad-date
0316-admin-leave-requests
0317-admin-pending-leave-requests
0318-admin-leave-requests-bad-status
0319-admin-decide
0320-admin-decide-again
0321-admin-decide-bad-decision
0322-admin-reject-without-note
0323-admin-decide-request-with-manager
0324-admin-decide-bad-request-id
0325-admin-document-received
0326-admin-document-received-again
0327-admin-document-received-unknown-request
0328-admin-cancel-approved-request
0329-admin-cancel-again
0330-admin-cancel-rejected-request
0331-admin-cancel-bad-request-id
0332-admin-adjust
0333-admin-adjust-to-zero
0334-admin-adjust-pending-request
0335-admin-adjust-beyond-balance
0336-admin-adjust-not-a-number
0337-admin-leave-requests-page
0338-admin-payslips
0339-admin-payslips-for-period
0340-admin-upload-payslips
0341-admin-upload-payslips-with-unmatched-files
0342-admin-upload-payslips-not-pdf
0343-admin-upload-payslips-repeated-name
0344-admin-upload-payslips-only-junk
0345-admin-upload-payslips-bad-period
0346-admin-upload-payslips-bad-pay-date
0347-admin-upload-payslips-not-a-zip
0348-admin-upload-payslips-empty-file
0349-admin-payslips-page
0353-new-payslip
0354-admin-terminate-employee
0358-admin-audit
0359-admin-audit-page
0360-admin-audit-superscript-limit
0361-admin-cancel-unknown
0362-admin-adjust-unknown
0363-admin-reject-approved
0367-admin-zip-entry-limit
0368-admin-zip-expanded-limit
trap-008-get-payslips
trap-178-get-payslips
trap-179-head-payslips
trap-180-get-payslips
trap-182-get-payslips
trap-183-get-payslips
trap-184-get-payslips
trap-185-get-payslips
trap-186-get-payslips
trap-187-get-leave
trap-192-get-leave
trap-193-post-leave
trap-194-post-leave
trap-195-post-leave
trap-196-post-leave
trap-197-post-leave
trap-198-post-leave
trap-199-post-leave
trap-200-post-leave
trap-201-post-leave
trap-202-post-leave
trap-267-post-admin
trap-294-get-payslips
```

### Devmode (`rust/devmode`, 2 cases)

```text
0031-admin-cancel-own-approved-leave
0034-document-over-file-limit
```

### Prodmode (`rust/prodmode`, 2 cases)

```text
0020-suspend-before-google-sign-in
0022-reactivate-after-google-sign-in
```

## ADR-126: Material changes after preview need a fresh preview (U2, Q4)
Status: accepted (2026-12-20)
Context: U2 (Q4, ADR-116). Python accepts a preview ID even when
the document rule or the remaining balance it quoted has changed, so the employee's agreement
covers terms that no longer hold.
Decision:
- Revision 0005 (Rust only) adds `leave_previews.remaining_before NUMERIC(5,1)`. Preview stores
  the remaining balance it quoted before the debit, next to the stored days and document flag.
- Submit, after ownership, expiry, calendar, own-overlap and sufficiency checks and under the
  balance lock (ADR-118 order), compares the stored document flag with the leave type's current
  one and the stored remaining balance with the current one. A difference, or a NULL quote (an
  unused preview made before 0005), is the validation error "Leave terms changed since the
  preview; please preview the leave request again.": a tool error with no hold, request or mail.
  Old quotes are never inferred. Team overlap stays advisory. An already consumed ID still
  returns its original request, whatever changed since.
- The MCP instructions and the preview and submit descriptions tell clients (Claude's and
  ChatGPT's connectors use the same endpoint) to show the dates, half day, working days, balance
  before and after, document rule, expiry and advisory overlap, to wait for explicit agreement
  and to submit that exact preview_id. A client instruction cannot prove human assent, and the
  pilot settings do not enforce confirmation.
Consequences: approved in advance by ADR-130. Exact changes in main (`.`):
- 0035-initialize: `instructions` gains, after "...before submitting.", " Show the employee the
  preview's dates, half day, working days, remaining balance before and after, document rule,
  expiry and teammate overlap (advisory only), wait for their explicit agreement, then submit
  that exact preview_id. A submission whose balance or document rule changed since the preview
  is rejected; preview again."
- 0034, 0038, 0039 and 0042 (tools/list in SSE): the `preview_leave_request` description gains
  "\n\nShow the employee every quoted term: dates, half_day, working_days, remaining balance
  before and after, requires_document, expires_at and the advisory teammate_overlap_count. Wait
  for their explicit agreement before submit_leave_request."; the `submit_leave_request`
  description gains "\n\nCall only after the employee explicitly agrees to that preview's terms,
  and pass its exact preview_id. If the remaining balance or document rule changed since the
  preview, the submission is rejected; preview again."
- The `+leave_previews` line gains the quote as its last field: 0154, 0155, 0158, 0170 and 0176
  `,14.0`; 0177 `,13.0`; 0178 `,17.0`. Each still answers 200.
- `recording/fixtures.sql` stores quotes for previews 001 (14.0), 004 (13.0), 007 (17.0) and 008
  (11.0, after 001 is held), in a block that skips Python's schema, so main 0181, 0192, 0193 and
  0194, devmode 0030 and prodmode 0017 keep their recorded outputs. It adds preview 012 (Alice,
  ANNUAL, 2026-10-05, no quote).
- New case 0370-submit-unquoted-preview submits 012 and answers 200 with the tool error
  `400: Leave terms changed since the preview; please preview the leave request again.` and only
  a VALIDATION_ERROR audit row.
`mcp::tests::python_transport` maps Python's instructions, which must appear exactly twice in
`mcp/cases.json` (both initialize cases), before comparing; the replays check the descriptions.
`domain::service::tests::submit_rejects_changed_terms_without_a_hold` covers both rule
directions, a balance change that still leaves enough, a NULL quote, the tool error, an unchanged
quote and the consumed-ID retry. `tests/foundation.py` and CI expect revision 0005.

## ADR-127: Employee identities and separate HR grants (U4, Q12)

The maintainer accepted Q12 in ADR-116 and approved the recording changes below
on 2026-12-20 in ADR-130. Creating a profile must never transfer an identity
or silently grant access.

`POST /admin/employees` defaults to creating an active employee without HR
access. Duplicate IDs are rejected. The prefilled profile form changes only
name, department and manager. Omitting the manager preserves it and sending
an empty field clears it. Grant, revoke, status and rebind each require a
separate authenticated, CSRF-checked action. The status form and the existing
status endpoint call the same service. A transaction advisory lock serializes
role and status decisions, including Directory suspensions. Recheck the
caller and the remaining active HR administrators under the lock. Terminated
IDs stay retired.

### Enrollment and email changes

Migration `0006_employee_identity` adds two tables outside the employee listing.
IT must independently verify each pilot employee, including the first admin,
and insert their employee ID, canonical issuer `https://accounts.google.com`
and stable Google subject into `employee_google_identities` with the privileged
database role. The application has read access only. The subject must be
unique. Never overwrite a subject to transfer an account. The verified Google
email must match the active employee, and both the issuer and subject must
match the mapping. An absent pilot mapping denies login. Outside pilot only,
the legacy email lookup remains for unchanged, unenrolled employees when
the subject is also unassigned.

For a verified same-person move, IT verifies the new address belongs to that
same Google subject, then sets `approved_email` and `approved_generation`
on its existing row. Use the current `employee_credential_versions.generation`
plus one, counting an absent row as zero. HR submits the approved address
with `action=rebind`. No subject or generation is accepted from the form.
A successful rebind consumes that approval by advancing the generation.

Hold the employee lock through the change and deletion of browser sessions,
authorization codes and refresh families. Termination performs the same
cleanup. Only rebind advances the identity generation. Check it on issuance
and use, including refresh rotation and the MCP bearer gate. The generation
is signed in the access token and hashed with opaque credentials. Missing
versions mean zero, so revocation works even in the issuing second. Pending
consent also checks a persistent counter advanced on rebind, termination or
suspension, including after reactivation.

### Approved main recording changes

The following changes are relative to the recording before the identity changes. Existing response headers
and session visit effects remain unchanged except as shown.

`0265-admin-create-employee-by-form` keeps the request with `is_hr_admin=yes`.
The empty response body becomes the JSON below. The audit records the rejection.

```diff
-status = 303
+status = 400
-location = "/admin/employees"
+content-type = "application/json"
+{"error":"validation_error","detail":"Create the employee first, then grant HR access separately."}
-+audit_log,[..],[..]+00,HR_ADMIN,admin_upsert_employee,emp-hr,hr.admin@acme.test,127.0.0.1,emp-eli,OK
++audit_log,[..],[..]+00,HR_ADMIN,admin_upsert_employee,emp-hr,hr.admin@acme.test,127.0.0.1,emp-eli,VALIDATION_ERROR
-+employees,emp-eli,eli@acme.test,Eli O'Neil <Ops>,Finance,ACTIVE,,t,[..]+00
```

Insert these two requests in order immediately after 0265. Both use the same
form headers, CSRF token and HR cookie as 0265. Both return the previous
empty 303 response with `location = "/admin/employees"` and the same session
visit. The following lines give the exact form bodies and affected rows.

`0265a-admin-create-ordinary-employee`

```text
POST /admin/employees
csrf_token=12f2a8f75f6c47bd8089d58d568f2bf651aeb2b779785a2c393de67c379f5972&employee_id=emp-eli&work_email=eli%40acme.test&full_name=Eli+O%27Neil+%3COps%3E&department=Finance&status=active
+audit_log,[..],[..]+00,HR_ADMIN,admin_upsert_employee,emp-hr,hr.admin@acme.test,127.0.0.1,emp-eli,OK
+employees,emp-eli,eli@acme.test,Eli O'Neil <Ops>,Finance,ACTIVE,,f,[..]+00
```

`0265b-admin-grant-hr`

```text
POST /admin/employees
csrf_token=12f2a8f75f6c47bd8089d58d568f2bf651aeb2b779785a2c393de67c379f5972&employee_id=emp-eli&action=grant
+audit_log,[..],[..]+00,HR_ADMIN,admin_grant_hr,emp-hr,hr.admin@acme.test,127.0.0.1,emp-eli,OK
-employees,emp-eli,eli@acme.test,Eli O'Neil <Ops>,Finance,ACTIVE,,f,[..]+00
+employees,emp-eli,eli@acme.test,Eli O'Neil <Ops>,Finance,ACTIVE,,t,[..]+00
```

`0266-admin-employees-page` stays 200. Its only change is the HTML body.
The combined form becomes a create form. The new Actions column contains
separate profile, grant or revoke, status and verified email forms, or
`Retired` for a terminated employee. Eli appears with HR access. The new
HTML is the recorded `http/0266-admin-employees-page.body`.

`0360-admin-audit-superscript-limit` stays 200. In the 100-event body
(zero-based), insert a copy of event 82 immediately before it with
`action_name` changed from `admin_upsert_employee` to `admin_grant_hr`.
Insert another copy immediately after the original with `outcome` changed
from `OK` to `VALIDATION_ERROR`. Drop old events 98 and 99, the two
`view_document_upload` entries for targets ending in `0104` and `010b`.
All other fields and responses, including 0264, 0277, 0358 and 0359, stay
unchanged.

## ADR-128: Import review and payroll confirmation (U9, Q7)

Status: The maintainer accepted the design in ADR-116 and approved the part 1
case change on 2026-12-20 under ADR-130.

The balance importer reports the physical line where each CSV record starts.
Blank lines, quoted newlines and rejected records still count. The parser
keeps this number on each balance for employee, leave type and duplicate
checks. Database write errors also use the physical start line and appear
in CSV order even when the service locks balances in a different order.

Valid employee filenames alone cannot reveal swapped PDFs. After the existing
ZIP and employee checks, `zip_import::reconcile` requires a separate payroll
roster for the requested period. Each employee must occur once on each side
and the SHA-256 digest of the uncompressed PDF bytes must match payroll's
digest. Any discrepancy blocks the batch and both sides of a swap are reported.

Payroll supplies one complete roster per period under a fresh UUID. A trusted
operator loads the rows in a single transaction with the administrative role
from payroll's independent export. Each row contains the roster UUID, employee
ID, period (YYYY-MM) and the 32-byte SHA-256 digest of the intended PDF
(`decode(hex_digest, 'hex')` in PostgreSQL). Payroll gives HR the UUID through
its separate channel. HR enters only that ID alongside the ZIP. The application
role can read the roster and cannot change it.
The [operator procedure](../deploy/OPERATIONS.md#load-a-payroll-roster) loads
each complete export in one transaction. The write trigger serializes
loads before PostgreSQL assigns identity values. The last inserted row for
each period identifies its current roster, even for loads in quick succession.
Keep superseded rosters as evidence. Only the current roster can pass review
or confirmation, including the final check after staging. Missing or unmatched
proof gives a blocked review with no confirmation. This requires an independent payroll
export and a trusted operator. It cannot detect a payroll error already present
in both the PDFs and that export. No salary fields are read from PDFs.

Both import forms follow ADR-133. The default POST or `step=preview` shows
the changes, omissions, counts and replacements. CSV omissions are active
employees absent from the file. ZIP omissions are missing roster members.
Duplicate keys and invalid files still fail validation before a review can
be confirmed. These invalid inputs retain the import action name and
`VALIDATION_ERROR` audit even during preview, as in main 0304. A ready or
blocked review audits the review action without publishing. HR posts the
same file again with `step=confirm`, the returned `version` and the same ZIP
metadata if applicable. HTML keeps the usual CSRF token and shows a receipt.
JSON uses the same steps and returns the existing counts on success.

Revision 0009 uses the expiring, single-use preview ID pattern from ADR-126.
A leave preview describes one person's dates and leave type and the queue's
version alone has no expiry or one-use state. A separate import review holds
only its random UUID, actor, deadline and a digest of the terms. The digest
covers the import kind, exact payload hash, old row versions (including
`xmin`), and either the effective balance totals or the period, pay date,
roster ID and ordered roster. The caller must claim the matching ID within
ten minutes. A later review removes expired rows.

CSV confirmation locks the employees in ID order, checks HR authority,
claims the review, then locks balances in key order (ADR-118). It recomputes
the plan, checks the binding and deadline, and writes the batch in the same
transaction. Failure rolls back the claim. ZIP confirmation consumes its review
before staging immutable files under ADR-121, so an I/O failure requires a new
review. Before switching references it takes the shared payroll advisory
lock first so a slow payroll load cannot stall leave operations by tying up
employee locks. It then locks employees and payslips in ADR-118 order, rechecks
the actor, old versions, current roster, PDF digests and deadline, and commits
the references and publication audit together. The payroll trigger takes the
exclusive transaction lock so changes cannot race the final comparison.
A failed publication can leave unreferenced immutable files under the ADR-121
retention rule.

In main `0304-admin-import-with-errors`, only the final error in the JSON
`detail` changes from `Row 2: unknown employee_id 'emp-nobody'` to
`Row 6: unknown employee_id 'emp-nobody'`. The response remains HTTP 400
with the same headers and effects.

### Part 2 approval and recordings

On 2026-12-20 the maintainer approved the operator procedure, latest-roster
rule, retention of superseded evidence, invalid-input audit behavior,
fixture and dump additions, and these ten main cases together. All ten
return 200. The seven existing requests and their response headers stay
the same. Only the three new cases send the extra confirmation or proof
fields. Page and audit reads retain their effects.

- `0299-admin-balances-page` replaces the columns hint with the UTF-8 header
  and `emp-alice,ANNUAL,2027,18,` example, omitted-use and duplicate guidance.
  `Import CSV` becomes `Review CSV` with hidden `step=preview`.
- `0300-admin-import-balances` changes `{"imported_count":2}` to a ready
  review with a version, six omissions and two new 2027 annual balances.
  Line 2 proposes Alice's 20.5 entitled and 1.5 used. Line 3 proposes Bob's
  18 entitled and zero used by omission. Both have zero held. The two
  balance inserts become one review insert and the `rows:2` audit changes
  from `admin_import_balances_csv` to `admin_review_balances_csv`, still OK.
- `0300b-admin-confirm-balances` is a new case. Repost 0300 with
  `step=confirm` and version 901. Assert consumption of 901, both balance
  inserts, the OK import audit for `rows:2` and `{"imported_count":2}`.
- `0301-admin-import-balances-as-json` changes `{"imported_count":1}` to
  a ready review with a version, seven omissions and Carol's new 2027
  annual balance on line 2 (18 entitled, zero used by omission, zero held).
  The balance insert becomes a review insert. The `rows:1` audit changes
  from `admin_import_balances_csv` to `admin_review_balances_csv`, still OK.
- `0340-admin-upload-payslips` changes the December 28 upload receipt for
  Alice and Bob to a blocked review with two unverified files, zero matches,
  no version and `Payroll roster required`. Remove both payslip and file
  inserts. The `2026-12:count=2` audit changes from
  `admin_bulk_upload_payslips` OK to `admin_review_payslips` BLOCKED.
- `0340b-admin-review-payroll` is a new case. Repost 0340 with `step=preview`
  and roster 900. Assert a ready review with a version, both files verified,
  no missing or replaced entries, one review insert and an OK review audit.
  Neither the payslip rows nor the files change.
- `0340c-admin-confirm-payroll` is a new case. Repost 0340 with
  `step=confirm`, roster 900 and version 902. Assert consumption of 902,
  both December payslip inserts and immutable files, the OK upload audit
  and the receipt with `uploaded_count` 2 and IDs `emp-alice`, `emp-bob`.
- `0349-admin-payslips-page` adds the December ZIP example, payroll
  instructions and roster ID field. `Upload Zip` becomes `Review ZIP` with
  hidden `step=preview`. The two December rows remain.
- `0358-admin-audit` inserts `admin_review_payslips` OK and BLOCKED at
  positions 19 and 20. Old positions 24 and 25, the correction validation
  errors for IDs ending in 010c and 010b, leave the 25-event window.
- `0360-admin-audit-superscript-limit` makes the same insertions at 19 and
  20. Old 51, the `rows:1` import, becomes a review at 53. The `rows:2`
  import moves to 54 with its new review at 55. Old 98–100 leave the
  window, two `upload_leave_document_csrf` denials and the
  `view_document_upload` denial for `nope`.

The new cases run before the later reads. 0353 still downloads the same
December PDF and 0359 still shows the same five subsequent events.

The two `payroll_roster` rows for 900 in `recording/fixtures.sql` supply
independent December digests for Alice and Bob so the complete ZIP can
be verified. Static requests cannot interpolate the random review UUIDs.
Prepared `import_reviews` rows 901 and 902 bind the same HR actor and terms
as the CSV and verified ZIP reviews respectively. Only these fixture reviews
expire at `2100-01-01T00:00:00Z` so a slow replay cannot exhaust their
lifetime between reset and confirmation. Database tests use live versions.
The `import_reviews` copy in `recording/dump.sql` checks review issuance and
one-use consumption. The `payroll_roster` copy checks that requests leave
the evidence unchanged. Both additions skip the Python schema, which lacks
these tables.

## ADR-129: Prove paired recovery and invalidate restored credentials (B9, Q15)

Status: design accepted under ADR-116 (2026-12-20). Each site sets its own RPO and RTO.

A stopped pair includes the database dump and all private files, including superseded
immutable payslips (ADR-121). Bind the file inventory, ownership, audit log and leave
request history (ADR-131) to the encrypted backup. Verify both histories and the app
role's append-only grants before changing the restored database. Keep earlier archives
with their matching tools because their manifests lack this evidence.

Before reopening, invalidate pending logins, browser sessions, authorization codes
and refresh grants together and record the action. Replace the signing key outside the
database so restored access tokens also fail. The synthetic test exercises the Rust
binary on both sides of the restore, including successful fresh access and denial of
the old credentials. See [the drill and cutover procedure](../deploy/RECOVERY.md) for
measurements and limits. Launch requires a timed restore that meets the site's targets.
No recorded cases change.

On 2026-12-20 the revision 0010 drill covered the quote in `leave_previews`,
`employee_google_identities`, `employee_credential_versions`, `leave_request_history`,
`payroll_roster`, `import_reviews`, `audit_log` and insert-only `audit_batch_members`.
Both immutable payslip versions and the medical certificate survived. The CLI drill
took 1.54 s through credential invalidation. Verification on a separate restored
project matched all 17 rows and three files, then rejected a one-byte change. The
Rust test included live credential and access checks and matched 23 rows and three
files in 2.15 s (5.50 s including fault injection). Neither stopped pair lost data.
The verifier rejected a changed batch member and any tested grant exposing membership.

## ADR-130: Advance approval of predicted case changes for ADR-126 through ADR-129

Status: accepted by the maintainer on 2026-12-20.

Context: ADR-126 to ADR-129 each predict their effect on the recorded cases, as listed
below.

Decision: the maintainer approved these predicted case changes in advance:

- U2 (ADR-126):
  - main 0035-initialize changes its instructions;
  - main 0034, 0038, 0039 and 0042 change their tool descriptions;
  - main 0154, 0155, 0158, 0170, 0176, 0177 and 0178 still answer 200 and gain
    the quoted balance in `+leave_previews`;
  - `rust/recording/fixtures.sql` seeds explicit quotes, so that main 0181,
    0192, 0193 and 0194, devmode 0030 and prodmode 0017 keep their outputs;
  - one new case: a preview without a stored quote is rejected.
- U4 (ADR-127):
  - main 0265-admin-create-employee-by-form answers 400 instead of 303, with a
    validation audit and no Eli insert;
  - an ordinary create, then an explicit grant, run before main
    0266-admin-employees-page, which shows the new 200 forms;
  - main 0360-admin-audit-superscript-limit reflects the rejection and the
    separate actions;
  - main 0264 and 0277 keep their answers.
- U9 part 1 (ADR-128): main 0304-admin-import-with-errors still answers 400, and
  the unknown emp-nobody error moves from Row 2 to Row 6.
- B9 restore drill (ADR-129): no case changes.

How the approval applies:

- Only these changes are approved in advance.
- Any other changed case still needs its own approval. So does a listed case that
  changes beyond its description.
- Each item's ADR records the exact diffs.
- Each line in `approved-changes.txt` names the item's ADR and ADR-130.

## ADR-131: HR corrections follow the approved dates and keep a history (U3, Q5)
Status: accepted (2026-12-20); the maintainer approved the case changes below together on 2026-12-20.
Context: U3 (Q5, ADR-116). Python let HR set any number of days
on an approved request, two for a single date included, and overwrote the decider and decision
note on correction and cancellation, so the approval was lost.
Decision:
- `correct_approved_leave_days` keeps Python's checks and their order (number, above zero,
  request, status, balance). Then the new days must equal `Period::working_days` of the
  request's own dates, with holidays: full, or half for a single working day, which sets
  `half_day` to match. Anything else is "Only a single-day request can switch between a full and
  a half day; cancel it and apply again to change the dates." A correction then needs a reason
  ("A reason is required to correct approved leave."). It no longer writes `decision_note`.
  A request whose dates span one working day but more than one date (Saturday to Monday)
  cannot become a half day: a half day starts and ends on the same date, as at submit, so it
  is cancelled and applied for again. A correction to the stored days and half day answers 200
  with its audit row as before, but writes no history and sends no notice.
- `cancel_leave_request_as_hr` keeps an approved request's `decided_by` and `decision_note`. A
  pending request is still decided by the HR cancellation, as before.
- Revision 0008 (Rust only) adds `leave_request_history`: action (CORRECTED or CANCELLED),
  actor, time, reason, and the status, working days and half day before and after, written in
  the change's transaction. The application role may only insert and read it.
- After the commit, the employee gets a notice with the request ID and the days
  (`on_hr_cancellation`, `on_correction`), following `on_cancellation` but with no free text.
  The service returns the notice and the route sends it.
Consequences: the maintainer approved these main changes together on 2026-12-20, each listed in
`approved-changes.txt` with ADR-131 (0328 and 0332 as ADR-125,ADR-131, already approved there):
- 0328-admin-cancel-approved-request (effects):
  - new SMTP to bob@acme.test, subject "Leave request cancelled by HR:
    5eed0000-0000-8000-8000-000000000104", body "HR has cancelled your leave request.\n\nRequest
    ID: 5eed0000-0000-8000-8000-000000000104\nRestored days: 3.0".
  - new `+leave_request_history,1,5eed0000-0000-8000-8000-000000000104,CANCELLED,emp-hr,Business
    need,"{""status"": ""APPROVED"", ""half_day"": false, ""working_days"": ""3.0""}","{""status"":
    ""CANCELLED"", ""half_day"": false, ""working_days"": ""3.0""}",[..]+00`.
  - before `+leave_requests,...104,emp-bob,ANNUAL,2026-02-02,2026-02-04,f,3.0,Holiday,CANCELLED,,emp-hr,Business need,...`;
    after `+leave_requests,...104,emp-bob,ANNUAL,2026-02-02,2026-02-04,f,3.0,Holiday,CANCELLED,,emp-mgr-a,Enjoy,...`.
- 0332-admin-adjust (effects):
  - new SMTP to alice@acme.test, subject "Leave request corrected by HR:
    5eed0000-0000-8000-8000-00000000010b", body "HR has corrected your approved leave
    request.\n\nRequest ID: 5eed0000-0000-8000-8000-00000000010b\nWorking days: 1.0 -> 0.5".
  - new `+leave_request_history,2,5eed0000-0000-8000-8000-00000000010b,CORRECTED,emp-hr,Half day
    only,"{""status"": ""APPROVED"", ""half_day"": false, ""working_days"": ""1.0""}","{""status"":
    ""APPROVED"", ""half_day"": true, ""working_days"": ""0.5""}",[..]+00`.
  - before `+leave_requests,...10b,emp-alice,ANNUAL,2026-01-05,2026-01-05,f,0.5,New year break,APPROVED,,emp-mgr-a,Half day only,...`;
    after `+leave_requests,...10b,emp-alice,ANNUAL,2026-01-05,2026-01-05,t,0.5,New year break,APPROVED,,emp-mgr-a,,...`.
- 0352-my-requests-after-changes (body): Alice's 2026-01-05 request goes from `"half_day":false`
  and `"decision_note":"Half day only"` to `"half_day":true` and `"decision_note":null`, in the
  text and in structuredContent.
- `recording/dump.sql` dumps `leave_request_history` before `leave_requests`, inside `\if` on
  `to_regclass('leave_request_history')`: without it the history rows are not effects at all,
  and the guard lets drift run the same dump on Python's schema, which has no such table.
`tests/admin_service.py` gives the Rust database the Rust-only revisions, expects exactly the
two kept decision rows (0x104, 0x10B) and checks the three history rows.
`admin::tests::corrections::approved_correction_cannot_exceed_calendar_days` covers the rules.
`tests/foundation.py` and CI expect revision 0008.

## ADR-132: Directory reconcile safety and stranded work (B7, Q13, Q14)
Status: accepted (2026-12-20); the maintainer approved the case changes below together on 2026-12-20.
Context: B7 (ADR-116, Q13 and Q14). The reconcile job suspended
every active employee not marked active in whatever the Directory returned, and a submission
whose manager had left reached no one. Part 2 (after U4) joins the status change and its
cause, guards stale suspensions and moves pending work only by explicit reassignment.
Decision:
- `directory_reconcile.rs` reads every page into one snapshot and aborts the whole batch before
  any status change when the reply is unsafe:
  - broken pagination: a page token that repeats, a present token that is not a string (only
    a missing key or "" ends the scan), or 100 empty pages in a row that still promise more.
    Shorter empty runs continue the scan, as AIP-158 allows;
  - an incomplete reply: a user that is not an object or lacks a nonempty string primary
    email, or an alias that is not one;
  - a conflicting identity: one address on two Directory users;
  - a suspicious drop: more than one active employee, and more than a quarter of them, missing
    from a complete reply;
  - the existing empty-directory abort, unchanged.
  Each abort writes one `google_directory_reconcile` audit row, outcome `VALIDATION_ERROR`, with
  target `directory_abort:<KIND>` (`empty_directory_abort` as before).
- On a complete reply each suspension keeps its `set_employee_status` row and adds a
  `google_directory_reconcile` row `<id>:MISSING_FROM_DIRECTORY`, `<id>:SUSPENDED_IN_DIRECTORY` or
  `<id>:ARCHIVED_IN_DIRECTORY`, in the same transaction as the status change.
- A Directory suspension acts only on the person the snapshot saw. Under the employee lock
  (advisory lock, then the row), `change_employee_status` rechecks that the employee is still
  ACTIVE with the same normalized email; otherwise it changes nothing and writes no row. So a
  stale reply cannot turn TERMINATED into SUSPENDED or act on an old address, and the summary
  `suspended=N` counts only transitions that happened.
- Leaving ACTIVE, by HR or by the Directory, checks the employee's direct reports. With active
  reports, or pending requests (PENDING_APPROVAL or PENDING_DOCUMENT, which `check_decision`
  also lets a manager act on) from active reports, HR gets one alert with the employee ID and
  both counts.
  Nothing moves: the old manager receives nothing, HR gains no authority (`check_decision` is
  unchanged), and pending work waits for HR.
- Pending work moves only through the HR profile edit (`admin/service.rs::change_employee`,
  where U4 moved manager changes out of `upsert_employee`). A changed manager must be ACTIVE;
  the form reposts the current manager, so an unchanged one is not checked and HR can still
  edit the reports of a suspended manager. An
  explicit reassignment notifies only the new manager; an authorized unassignment (an empty
  manager) notifies the other active HR admins, who then decide it as a no-manager request.
  Each notice has the employee ID and the pending count (both pending statuses) only.
- The last active HR admin: U4's guard refuses its suspension with a validation error, and
  writes that `set_employee_status` VALIDATION_ERROR row. The reconcile then takes the employee
  lock (advisory lock, then the row) and rechecks that the admin is still ACTIVE with the
  snapshot's email and still the only active HR admin; any other validation error, or a failed
  recheck, fails the cycle instead. It keeps the admin ACTIVE so HR is never locked out of the
  database, revokes every session, code and refresh token and bumps the consent epoch, then
  goes on with the other employees and alerts HR once. Each cycle repeats this, with one
  VALIDATION_ERROR row, one revocation and one alert, while the Directory keeps the admin
  disabled.
- Access tokens carry the consent epoch at minting (claim `epoch`, left out when 0), and the
  MCP gate requires the generation and, for an ACTIVE employee who is an HR admin
  (`employees.is_hr_admin`), the epoch to match `employee_credential_versions`; a missing claim
  or row is 0. Only the protected sign-out revokes an employee who stays ACTIVE, and it applies
  only to the last HR admin, so that is the one case the epoch must catch. Everyone else is
  stopped by the status check while suspended or terminated (recorded `0355-terminated-employee-
  token` keeps its 403), and a reactivated employee's old token has in practice expired, since
  an access token lives at most 15 minutes. Comparing the epoch for every ACTIVE employee broke
  prodmode `trap-033-post-mcp` and `trap-051-post-mcp`, whose Python-minted token for emp-alice
  has no epoch after she was suspended and reactivated.
- Deploy note: after deploy, only HR admins whose consent epoch is above 0 have their existing
  access tokens refused once (one 401, then a normal refresh mints a token with the epoch).
  `rebind` stays false for the protected admin: a nonzero generation would block the legacy
  unbound Google login, and the admin must be able to sign in again once IT restores the
  account.
- The alert for a protected admin may reach only that disabled mailbox. The job also writes
  the line to stderr, and the hourly check in `deploy/OPERATIONS.md` looks for a SYSTEM
  `set_employee_status` VALIDATION_ERROR row and tells IT.
- A cycle that fails after committing suspensions still alerts on what it committed (protected
  admins, stranded teams) next to the failure line, since the next cycle no longer sees those
  employees as ACTIVE. A disabled
  identity still cannot sign in: Google refuses the Directory-suspended account, and dev login
  is off in the pilot. Recovery: IT restores the account in the Directory, the admin signs in,
  grants HR access to a second employee, and the next cycle can then suspend them.
- Completed cycles are matched exactly by target `^checked=[0-9]+:suspended=[0-9]+$`, in the
  missing-cycle check and in the hourly query in `deploy/OPERATIONS.md`, so cause rows from a
  cycle that then fails do not count as a completed cycle.
- A suspicious drop needs a person: the alert tells HR to check the Directory and, if the drop
  is real, suspend the leavers in the HR admin UI, so that the next cycle completes.
- `reconcile_job.rs` sends active HR admins at most one alert per cycle. It names a missing cycle
  (no completed cycle within twice the interval), this cycle's failure or abort, a protected
  last admin and each stranded team, in fixed text and identifiers only, never Directory
  content.
- A submission whose manager is not active goes to no one and is flagged once to active HR
  admins with the request and employee IDs only. HR gains no authority over it;
  `check_decision` is unchanged. An idempotent retry sends nothing.
Consequences: A user renamed during a scan can appear under both addresses and read as a
conflicting identity; that is a known false alert for one cycle. Python never aborts these replies, so drift differs on the changed jobs cases.
`reconcile_job::tests::{unsafe_directory_batches_abort_with_one_alert,
reconcile_cannot_resurrect_terminated_manager, directory_keeps_last_hr_admin_signed_out}`,
`admin::tests::stranded::manual_suspension_flags_team_and_unassignment_notifies_hr` and
`domain::service::tools::writes::tests::stranded_submission_is_flagged_to_hr_once` cover it.
A recorded jobs replay cannot pause the Directory, so the race stays a DB test.

Approval (2026-12-20): the maintainer approved these jobs changes together on 2026-12-20, each
listed in `rust/approved-changes.txt` under ADR-132:
- `reconcile-deactivations`: exit 0 as before. Before, the effects had only the three
  `set_employee_status` rows `emp-alice:SUSPENDED`, `emp-bob:SUSPENDED` and `emp-carol:SUSPENDED`.
  After, each is preceded by its OK cause row: `emp-alice:SUSPENDED_IN_DIRECTORY`,
  `emp-bob:ARCHIVED_IN_DIRECTORY` and `emp-carol:MISSING_FROM_DIRECTORY`.
- `reconcile-paging`: before, only `emp-carol:SUSPENDED`; after, it is preceded by the OK cause
  row `emp-carol:SUSPENDED_IN_DIRECTORY`.
- `reconcile-partial-page`: new case. Page one (`replies/partial-1.json`) lists four users and
  `nextPageToken` `rec-partial-2`; page two (`replies/partial-2.json`) has a user with no
  `primaryEmail`. It asserts exit 1, empty output, both page requests, one audit row
  `directory_abort:INCOMPLETE_REPLY` VALIDATION_ERROR, and no employee change.
- `reconcile-last-hr-admin`: new case. `replies/last-hr-admin.json` lists the seven active
  employees with hr.admin suspended. It asserts exit 0, empty stdout and stderr (`env.sh` drops
  stderr), the SYSTEM `set_employee_status` VALIDATION_ERROR row for `emp-hr`, the
  `checked=7:suspended=0` OK row, the deletion of emp-hr's fixture browser session
  (`rec-session-hr`) by the sign-out, no status change and no mail.
- `reconcile-deactivations` and `reconcile-paging` are no longer listed in
  `rust/jobs/rust/app-cases/rust-anything.cases.json`, whose digests flag a hand-edited
  recorded case. Like `reconcile-directory-transport-error`, they are read as hand-written cases.
- The last-HR-admin handling above is approved as designed: no status change, sign-out, the
  VALIDATION_ERROR row and the stderr alert, repeated every cycle, and the
  `deploy/OPERATIONS.md` query.
Known limitations: HR admins whose consent epoch is above 0 must sign in again once after
deployment, and the rare race between a cycle and a concurrent employee change can abort one
cycle (the next cycle runs normally). There is no setting for a separate IT alert email. The epoch
is compared only for active HR admins, so prodmode `trap-033-post-mcp` and `trap-051-post-mcp`
keep their recorded results.

## ADR-133: HR decision controls in the leave queue (B1, Q1)

Status: accepted under ADR-116 (2026-12-20). The maintainer approved the case changes below together on
2026-12-20 (ADR-026).
Context: B1 (Q1). `/admin/leave-requests` listed requests
read-only, though HR could post four actions to it directly.
Decision:
- The HTML queue shows the decided-by and decision-note columns, the U3 history of the listed
  requests and, per row, the controls `admin::pages::hr_actions` allows. Approve and reject
  follow `check_decision`, so only a request with no manager that is not HR's own gets them;
  a stranded request (B7) gets none. HR may receive another employee's missing document, and
  correct or cancel another employee's approved leave. Every value is escaped.
- Each control posts `step=preview`. The preview runs the confirmation's checks (a
  rejection's note, a correction's days, dates and balance row, a cancellation's balance)
  and writes nothing. It shows the impact
  and the balance, or why the confirmation would be refused, as HTML. Otherwise it carries
  a CSRF form with `step=confirm` and a version.
- The version is `domain::service::QUEUE_VERSION`: md5 over the request's id, its mutable
  columns (status, document_status, working_days, half_day, decided_by, decision_note,
  reason) and the action's inputs (action, decision, note, new days). The preview reads it
  in the same statement as the fields it shows, and every confirmation recomputes it under
  the request's lock. It is the same in every run, binds the confirmation to what was
  previewed, and is valid only for its own request. **A column that any UPDATE
  changes must join the fingerprint.**
- The confirmation refuses a control the queue would not offer (403). It also refuses a
  version that no longer matches (400), and every service checks that right after locking
  the request. It then answers with an HTML receipt.
- Only a form post with `step` takes the queue flow. JSON bodies and form posts without
  `step` keep the direct API's behaviour, so recorded posts are unchanged. The gateway
  grants no action authority.
- The maintainer approved three HR rules on 2026-12-20. HR may mark a missing document received
  on a request assigned to it, but not on its own. HR corrects or cancels only another
  employee's approved leave. The queue shows no cancel control on pending rows, though the
  direct API still allows that cancellation.
Consequences: `0316` and `0317` are unchanged. The maintainer approved these main case changes
together on 2026-12-20:
- `0337-admin-leave-requests-page`: the body grows from 4498 to 10839 bytes. It keeps the 200 and headers. Before: the read-only table
  (ID, Employee, Type, Dates, Days, Status, Doc, Reason). After: an intro line ("Decision
  controls appear only on requests without a manager that are not your own. ..."), the
  Decided by, Decision note and Actions columns with one decide, one document-received and
  five adjust and cancel preview forms, and a History table (When (UTC), Request, Change,
  By, Reason, Before, After).
- New case `queue-a-cancel-preview`: an HR form post with `step=preview` and note "Plans
  changed" to cancel `...0107` (emp-ceo, APPROVED, 1.0 day). It answers 200 with the
  preview: the balance "entitled 18.0, used 1.0, held 2.0", the impact and a Confirm form
  with version `776d3cc9b4a985db268f6ab93ca41feb`. It writes nothing but the session's
  last-seen time.
- New case `queue-b-cancel-stale-confirm`: `step=confirm` with an all-zero version answers 400
  `validation_error` "This leave request changed after the preview. Reload the queue and
  review it again." Its only write is one `admin_cancel_leave_request` VALIDATION_ERROR
  audit row.
- New case `queue-c-cancel-confirm`: `step=confirm` with the previewed version answers 200
  with the HTML receipt (APPROVED to CANCELLED, 1.0 days restored). `...0107` becomes
  CANCELLED, emp-ceo's 2026 ANNUAL used goes from 1.0 to 0.0, and it adds one history row,
  one OK audit row and the cancellation mail to ceo@acme.test.
- New case `queue-d-forged-decide-preview`: a decide preview on `...010c` (emp-bob, who has a
  manager) answers 403 `forbidden` and writes nothing but the session's last-seen time.
The four new cases follow `trap-300-get-admin` and use the suite's end state. Python has no
queue flow, so drift lists them, and they are in `approved-changes.txt` with `0337`.
`admin::tests::queue::hr_queue_can_decide_only_eligible_rows` covers the rest.

## ADR-134: Waive 27 obligations
Status: accepted (2026-12-20)
No recorded case exercises these 27 recovery obligations.

- `export:deploy/recovery.py#copy_storage`
- `export:deploy/recovery.py#extract_pair`
- `export:deploy/recovery.py#history_digest`
- `export:deploy/recovery.py#invalidate`
- `export:deploy/recovery.py#raise_error`
- `export:deploy/recovery.py#seal`
- `export:deploy/recovery.py#stopped_project`
- `export:deploy/recovery.py#unpack`
- `export:deploy/recovery.py#verify`
- `export:deploy/recovery.py#verify_project`
- `command:deploy/recovery.py#verify`
- `flag:deploy/recovery.py#verify/--project`
- `flag:deploy/recovery.py#verify/<archive>`
- `error:deploy/recovery.py#extract_pair:raise SystemExit("Unexpected link or special file in archive`
- `error:deploy/recovery.py#extract_pair:raise SystemExit("Unexpected path in archive")`
- `error:deploy/recovery.py#history_digest:raise SystemExit(f"Cannot read {table}")`
- `error:deploy/recovery.py#history_digest:raise SystemExit(f"Expected append-only grants on {table}")`
- `error:deploy/recovery.py#manifest:raise SystemExit("Document key does not match its uploader a`
- `error:deploy/recovery.py#manifest:raise SystemExit("Immutable payslip hash mismatch")`
- `error:deploy/recovery.py#manifest:raise SystemExit("Payslip crash leftovers. On the stopped pa`
- `error:deploy/recovery.py#manifest:raise SystemExit("Payslip key does not match its owner and p`
- `error:deploy/recovery.py#manifest:raise SystemExit("Unexpected link in storage")`
- `error:deploy/recovery.py#manifest:raise SystemExit("Unexpected link or special file in storage`
- `error:deploy/recovery.py#raise_error:raise error`
- `error:deploy/recovery.py#stopped_project:raise SystemExit("Provide the restored Compose project name"`
- `error:deploy/recovery.py#stopped_project:raise SystemExit("Stop all pilot writers and leave only post`
- `error:deploy/recovery.py#verify:raise SystemExit("Restored rows, file hashes or history diff`

Pilot backup, restore and verification are separate deployment tooling retained in Python under ADR-026 and exercised by the drill in deploy/RECOVERY.md and rust/app/tests/recovery.rs.
The service lift excludes these IDs. Removing the waiver makes them block the lift again.

The following four IDs no longer appear in the code and were removed from ADR-110.

- `error:deploy/recovery.py#backup:raise SystemExit("Stop all pilot writers and leave only post`
- `error:deploy/recovery.py#drill:raise SystemExit("Restored database rows or file hashes diff`
- `error:deploy/recovery.py#drill:raise SystemExit("Unexpected link or special file in archive`
- `export:deploy/recovery.py#COMPOSE`

The maintainer approved this decision on 2026-12-20.

## ADR-135: Attest 1 family: command
Status: accepted (2026-12-20)
The ledger lists 3 obligations in the partial `command` family and reports 6 unlisted sites.
Service entry points in main, reconcile_job and seed map to serve (also default), reconcile and seed. Check `http:0002-health`, `jobs/reconcile-with-interval`, `jobs/seed-empty-database`. Alembic belongs to ADR-011. deploy/recovery.py is operations tooling outside the service. deploy/recovery.py now also has the verify subcommand and is still operations tooling outside the service port under ADR-026.
This attestation expires when the family changes.

The maintainer approved this decision on 2026-12-20.

## ADR-136: Attest 1 family: flag
Status: accepted (2026-12-20)
The ledger lists 7 obligations in the partial `flag` family and reports 6 unlisted sites.
Both argparse options above plus `jobs/reconcile-unknown-option`. Review implicit help and exit handling under ADR-010. deploy/recovery.py is operations tooling outside the service. deploy/recovery.py now also has the verify subcommand and is still operations tooling outside the service port under ADR-026.
This attestation expires when the family changes.

The maintainer approved this decision on 2026-12-20.

## ADR-137: Attest 1 family: error-path
Status: accepted (2026-12-20)
The ledger lists 228 obligations in the partial `error-path` family and reports 0 unlisted sites.
Explicit raises above. Review framework validation, returned HTTP errors, exceptions from dependencies and transport failures separately. Include `http:0032-mcp-body-not-json`, `http:0148-balance-year-not-a-number`, `http:0275-admin-employee-malformed-json` and ADR-014’s error-text exclusions. deploy/recovery.py is operations tooling outside the service. deploy/recovery.py now also has the verify subcommand and is still operations tooling outside the service port under ADR-026.
This attestation expires when the family changes.

The maintainer approved this decision on 2026-12-20.

## ADR-138: Audit handled operations and retain restricted import membership (B8)

Status: design accepted under ADR-116, Q16 (2026-12-20).

A handled browser, HR or OAuth operation needs evidence even when it stops
before a domain call. Include login redirects, authorization starts, read
failures, MCP tool calls and failed MCP parsing, including errors delivered
inside successful HTTP streams. Exclude discovery, health, unmatched routes,
method errors, slash redirects and successful protocol-only exchanges.
An authentication denial already recorded before routing keeps its gate event.

The server scopes audit state to each request. Handlers choose fixed actions
after route checks. Authentication supplies the actor, and the front door
supplies the peer. The shared insert returns the existing event UUID. Once
the handler releases its transaction the boundary checks that exact UUID
for visibility, so an attempted insert that rolled back cannot suppress a
failure event. This costs one indexed lookup on an already audited request.
The boundary writes missing events independently before releasing the
response, returning 500 if the audit fails. In particular, the audit list
reads its window before recording the read. The detached MCP invocation
continues to own its transaction and audits before producing its result.

The visibility check fails closed. If the lookup fails after a committed
write, the client receives HTTP 500 even though the change took effect.
During refresh rotation the client may miss the replacement token and
need to sign in again.

Domain writes, registration, login starts, grant issuance, successful
refresh and logout record success within the writing transaction. Build
the Google redirect before recording a successful start. Once a grant
identifies the employee, retain that ID for PKCE errors and quota refusals.
On refresh denial, commit any revocation before writing a standalone
FORBIDDEN event so audit failure cannot keep a replayed family live.
Preserve single-use state consumption and session visit
bookkeeping at their existing boundaries. A PDF event records FILE_READ
when the server reads the bytes. It makes no assertion about delivery.
Storage failures record UNAVAILABLE or ERROR after rollback.

Migration 0010 links each published balance or payslip to that publication's
event UUID, employee ID and remaining business key (leave type and year,
or payslip period). Two balances for the same person remain distinguishable.
Only confirmations publish under ADR-128. Reviews and blocked uploads retain
their review outcomes without creating publication membership. The insert
runs in the same transaction after the existing ADR-118 business locks.
The app role can insert only. Administrative evidence readers can join the
table to the audit log under the approved retention policy. No path from
the HR audit view exposes the membership, amounts, filenames or file bytes.

Use the embedded tool schema for action names and a fixed label for unknown
tools. Keep targets bounded and omit malformed UUIDs, unstructured path
values, query strings and credential-shaped values. Application diagnostics
use counts and fixed messages instead of mail recipients, subjects, remote
errors or directory response details. Reviewers can use the restricted
status audit for the last-administrator alert.

The integrated inventory has 400 gaps (133 main, 132 devmode, 135 prodmode,
none in jobs). The two queue previews add gaps. Main 0040 now performs a
successful resources/list exchange despite its case name. Audit views
account for three of the 133 main gaps.

### Recording approval

On 2026-12-20 the maintainer approved all 418 case changes and the dump
extension together. Requests, response statuses and headers stay the same.
Only the three audit views change their response bodies. Jobs are unchanged.

**Group (a)** adds exactly one `+audit_log` effect per case, with no
other change. The 397 cases comprise 130 main, 132 devmode and 135 prodmode.
Their names are the ADR-138 entries in `rust/approved-changes.txt` after
excluding the 21 main cases listed below.

**Group (b)** changes eight main cases. The PDF requests keep their bytes
or empty HEAD response. The two confirmations gain two member rows each,
linked to their publication event. No review publishes members.

Each audit view records its own read after selecting its window. In 0358
the fifth of the previous 25 events now says `FILE_READ`. The newer U9
events keep the additional failures outside these 25. In 0359 the read
from 0358 becomes the first of five HTML rows, displacing the PDF read.
In 0360 the preceding 100 events start with the two earlier audit reads
and include newly recorded failures. No view includes its own read.

The following diffs show the normalized effects. A lone addition has no
previous row.

```diff
0232-payslip
-+audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:2026-11,DOWNLOAD_COMPLETED
++audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:2026-11,FILE_READ

0233-payslip-head
-+audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:2026-10,DOWNLOAD_COMPLETED
++audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:2026-10,FILE_READ

0300b-admin-confirm-balances
++audit_batch_members,[..],emp-alice,ANNUAL:2027
++audit_batch_members,[..],emp-bob,ANNUAL:2027

0340c-admin-confirm-payroll
++audit_batch_members,[..],emp-alice,2026-12
++audit_batch_members,[..],emp-bob,2026-12

0353-new-payslip
-+audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:2026-12,DOWNLOAD_COMPLETED
++audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:2026-12,FILE_READ

0358-admin-audit
++audit_log,[..],[..]+00,HR_ADMIN,admin_audit,emp-hr,hr.admin@acme.test,127.0.0.1,,OK

0359-admin-audit-page
++audit_log,[..],[..]+00,HR_ADMIN,admin_audit,emp-hr,hr.admin@acme.test,127.0.0.1,,OK

0360-admin-audit-superscript-limit
++audit_log,[..],[..]+00,HR_ADMIN,admin_audit,emp-hr,hr.admin@acme.test,127.0.0.1,,OK
```

**Group (c)** clears the unvalidated target in 13 main cases. Rejected
identifiers, path segments and invalid dates can contain arbitrary text.
The remaining fields of each event stay the same.

```diff
0196-submit-bad-preview-id
-+audit_log,[..],[..]+00,MCP_TOOL,submit_leave_request,emp-alice,alice@acme.test,127.0.0.1,not-a-uuid,VALIDATION_ERROR
++audit_log,[..],[..]+00,MCP_TOOL,submit_leave_request,emp-alice,alice@acme.test,127.0.0.1,,VALIDATION_ERROR

0209-cancel-bad-request-id
-+audit_log,[..],[..]+00,MCP_TOOL,cancel_leave_request,emp-bob,bob@acme.test,127.0.0.1,nope,VALIDATION_ERROR
++audit_log,[..],[..]+00,MCP_TOOL,cancel_leave_request,emp-bob,bob@acme.test,127.0.0.1,,VALIDATION_ERROR

0225-approve-bad-request-id
-+audit_log,[..],[..]+00,MCP_TOOL,approve_leave_request,emp-mgr-a,mgr.a@acme.test,127.0.0.1,R01,VALIDATION_ERROR
++audit_log,[..],[..]+00,MCP_TOOL,approve_leave_request,emp-mgr-a,mgr.a@acme.test,127.0.0.1,,VALIDATION_ERROR

0230-reject-bad-request-id
-+audit_log,[..],[..]+00,MCP_TOOL,reject_leave_request,emp-mgr-a,mgr.a@acme.test,127.0.0.1,nope,VALIDATION_ERROR
++audit_log,[..],[..]+00,MCP_TOOL,reject_leave_request,emp-mgr-a,mgr.a@acme.test,127.0.0.1,,VALIDATION_ERROR

0245-document-page-bad-id
-+audit_log,[..],[..]+00,WEB_ROUTE,view_document_upload,emp-alice,alice@acme.test,127.0.0.1,nope,FORBIDDEN
++audit_log,[..],[..]+00,WEB_ROUTE,view_document_upload,emp-alice,alice@acme.test,127.0.0.1,,FORBIDDEN

0252-document-upload-bad-id
-+audit_log,[..],[..]+00,WEB_ROUTE,upload_leave_document,emp-alice,alice@acme.test,127.0.0.1,nope,FORBIDDEN
++audit_log,[..],[..]+00,WEB_ROUTE,upload_leave_document,emp-alice,alice@acme.test,127.0.0.1,,FORBIDDEN

0309-admin-holiday-loose-date
-+audit_log,[..],[..]+00,HR_ADMIN,admin_upsert_holiday,emp-hr,hr.admin@acme.test,127.0.0.1,2026/10/20,VALIDATION_ERROR
++audit_log,[..],[..]+00,HR_ADMIN,admin_upsert_holiday,emp-hr,hr.admin@acme.test,127.0.0.1,,VALIDATION_ERROR

trap-008-get-payslips
-+audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:héllo wörld,FORBIDDEN
++audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,,FORBIDDEN

trap-178-get-payslips
-+audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:👍🏽 thumbs,FORBIDDEN
++audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,,FORBIDDEN

trap-179-head-payslips
-+audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:héllo wörld,FORBIDDEN
++audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,,FORBIDDEN

trap-180-get-payslips
-+audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:日本語,FORBIDDEN
++audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,,FORBIDDEN

trap-187-get-leave
-+audit_log,[..],[..]+00,WEB_ROUTE,view_document_upload,emp-alice,alice@acme.test,127.0.0.1,héllo wörld,FORBIDDEN
++audit_log,[..],[..]+00,WEB_ROUTE,view_document_upload,emp-alice,alice@acme.test,127.0.0.1,,FORBIDDEN

trap-294-get-payslips
-+audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,emp-alice:é,FORBIDDEN
++audit_log,[..],[..]+00,WEB_ROUTE,download_payslip,emp-alice,alice@acme.test,127.0.0.1,,FORBIDDEN
```

The guard in `rust/recording/dump.sql` lets the original Python schema run
without the Rust membership table. The administrative dump joins each
member to its publication to compare rows in publication order, then by
employee and record key. This makes omissions and extra members visible
in the two confirmations without granting the app read access.

```sql
-- ADR-138. Python has no protected batch membership table.
SELECT to_regclass('audit_batch_members') IS NOT NULL AS has_batch_members \gset
\if :has_batch_members
\copy (SELECT 'audit_batch_members', m.* FROM audit_batch_members m JOIN audit_log a USING(event_id) ORDER BY a.timestamp_utc, a.action_name, m.employee_id, m.record_key, m.event_id) TO STDOUT WITH (FORMAT csv)
\endif
```

## ADR-139: One pull request for the Rust app
Status: accepted (2026-12-20)
The Rust app, the lift and the product fixes merge as one change that passes one integrated gate,
superseding the per-unit plan of ADR-017.

## ADR-140: Rename the product to Teamstead
Status: accepted (2026-12-21)
Context: The product is released as open source for others to self-host, and needed one
international brand in place of generic names such as "hr-leave" and "hr-pilot". On 2026-12-21
the maintainer chose Teamstead and approved renaming the product itself, including the MCP server
name, knowing that this changes recorded cases.
Decision: What the product ships and shows is called Teamstead:
- the binary `teamstead` (was `hr-leave-mcp`), with its image entrypoint and usage lines;
- the MCP `serverInfo.name` `teamstead`, and instructions that begin "Internal Teamstead HR
  assistant for leave and payslips.";
- the landing page title and heading "Teamstead MCP Connector", and "Teamstead" in the titles of
  the dev sign-in and authorize pages;
- the deploy kit: Compose project `teamstead`, database `teamstead` (pilot settings now require
  that path), image tag `teamstead`, host paths `~/.teamstead` and `~/teamstead`;
- the README and the architecture diagram.
These stay as they are: the frozen Python reference and its tests; the development Compose file
and its database on port 5439; the recording, CI and test databases and the
`hr-leave-disposable-test` marker; and the obligations and earlier ADRs, which record work done
under the old name.
Consequences: Scripts that call `target/*/hr-leave-mcp` must call `teamstead`. A pilot database
named `hr_leave` is refused; there is no deployment to migrate.

### Recording approval

On 2026-12-21 the maintainer approved the rename, including the server name. 32 cases
change only in these strings. Requests, statuses, headers and effects stay the same.

- Main 0035-initialize: `serverInfo.name` and the first sentence of the instructions.
- Main 0001-index, 0136-index-signed-in, 0137-index-signed-in-as-hr and
  0138-index-with-expired-session: the page title and heading.
- Devmode 0001 to 0006 and the 21 `get-login` and `get-authorize` trap cases: the page title.

Their entries in `rust/approved-changes.txt` include ADR-140. `mcp::tests::python_transport` maps
Python's server name to the new one, as it already maps Python's instructions (ADR-126).

## ADR-141: License under AGPL-3.0-only
Status: accepted (2026-12-21)
Context: The product is published as open source so that organisations can host it themselves.
Decision: GNU AGPL v3.0 only. Running an unmodified copy carries no obligation. Anyone who lets
users reach a modified copy over a network must offer those users its source, so nobody can turn
it into a closed hosted service.
Consequences: `LICENSE` holds the GNU text and `rust/app/Cargo.toml` says `AGPL-3.0-only`. Every
dependency in `rust/app/Cargo.lock` has a licence that AGPL-3.0 can include. Contributions arrive
under the same licence, so offering another licence later needs every contributor's agreement.

## ADR-143: Production profile replaces the pilot profile
Status: proposed (2026-12-21)

Teamstead is self-hosted. The hardened settings in ADR-117 describe production
for any organisation. No deployment needs the old names, so there are no aliases.

| Previous name | New name |
|---|---|
| `APP_PROFILE=pilot` | `APP_PROFILE=production` |
| `PILOT_CLIENTS` | `OAUTH_CLIENTS` |
| `PILOT_HOST` | `PUBLIC_HOST` |
| `PILOT_IMAGE` | `TEAMSTEAD_IMAGE` |
| `PILOT_SUBNET`, `PILOT_IP_RANGE`, `PILOT_GATEWAY_IP` | `NETWORK_SUBNET`, `NETWORK_IP_RANGE`, `NETWORK_GATEWAY_IP` |
| `PILOT_MAC`, `PILOT_ACCOUNT` | `MAC_HOST`, `MAC_ACCOUNT` |
| `pilot_compose` | `teamstead_compose` |
| `pilot.rs` in `src/` and `tests/` | `production.rs` |
| `PilotClient`, `pilot_clients` | `OAuthClient`, `oauth_clients` |
| `pilot-consent` in grant hashes | `production-consent` |
| nginx log format `pilot` | `teamstead` |
| Walkthrough IDs starting with `pilot-` | IDs starting with `demo-` |

The old selector fails before database access. Startup errors now name production.
Role checks, the required `/teamstead` database path, quotas and exit codes stay
the same. Codes and refresh tokens from earlier rehearsals require fresh consent.
The [production checklist](../deploy/OPERATIONS.md#before-using-employee-data)
covers what to verify before using employee data.

No recorded case changes. The replays leave `APP_PROFILE` unset.

## ADR-144: Waive 1 obligation
Status: accepted (2026-12-21)
Context: no recorded case exercises 1 obligation: `error:deploy/recovery.py#stopped_project:raise SystemExit("Stop all production writers and leave only`
Decision: waived, because Carries over the ADR-134 waiver. ADR-143 renamed the pilot profile, so this stopped_project message now says "production writers" and has a new id. Backup, restore and verification are separate deployment tooling retained in Python and exercised by the drill in deploy/RECOVERY.md and rust/app/tests/recovery.rs. This entry replaces the ADR-134 entry for the old message.
Consequences: `app lift` no longer stops on it, and nothing proves the lifted program reproduces it; delete the entry from the decisions file to make it block again

The maintainer approved this decision on 2026-12-21.

## ADR-145: Waive 15 obligations
Status: accepted (2026-12-21)
Context: no recorded case exercises 15 obligations: `error:deploy/synthetic.py#main:parser.error("--period must be YYYY-MM")`, `error:deploy/synthetic.py#main:sys.exit(f"Leave dates from {days[0]} to {days[-1]} leave {a`, `export:deploy/synthetic.py#ENTITLEMENTS`, `export:deploy/synthetic.py#PEOPLE`, `export:deploy/synthetic.py#REISSUED`, `export:deploy/synthetic.py#digests`, `export:deploy/synthetic.py#main`, `export:deploy/synthetic.py#payslips`, `export:deploy/synthetic.py#pdf`, `export:deploy/synthetic.py#write_csv` and 5 more, listed in rust/obligations-decisions.toml
Decision: waived, because deploy/synthetic.py writes the synthetic walkthrough kit (deploy/WALKTHROUGH.md). Like deploy/recovery.py (ADR-134), it is operator tooling outside the service that stays in Python, so the Rust app has nothing to record against it. No automated test runs it: the walkthrough is its check.
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

The maintainer approved this decision on 2026-12-21.

## ADR-146: Attest 2 families: flag, error-path
Status: accepted (2026-12-21)
Context: the ledger cannot prove these families complete (`flag`: partial, 11 listed, 6 not listed; `error-path`: partial, 230 listed, 0 not listed)
Decision: attested by a person, because Both families grew only through deploy/synthetic.py: its 4 flags (flag 7 to 11 listed) and its 2 exits (error-path 228 to 230 listed), all waived under ADR-145 as operator tooling. Without them the families have the 7 and 228 obligations attested under ADR-136 and ADR-137, with one error-path id renamed under ADR-144, and those review notes still apply.
Consequences: `app lift` accepts the families as they are listed today; the attestation stops holding as soon as the ledger of any of them changes, and a new one is then needed

The maintainer approved this decision on 2026-12-21.

## ADR-147: Tighten MCP instructions and tool schemas (U6, F1)
Status: accepted (2026-12-21)
Context: Synthetic multi-turn MCP evaluations (`evals/mcp/harness.py`) against the compiled Rust
server caught three recurring client failure modes across Claude Haiku and Sonnet on the baseline
`initialize.json` and `tools.json` contract:
1. Relative dates near midnight Malaysia time (`Asia/Kuala_Lumpur`, UTC+8) resolved to the wrong UTC
   date (F1).
2. Asking for "all pending leave requests" passed `status="PENDING_APPROVAL"` and silently hid
   `PENDING_DOCUMENT` requests because `list_my_leave_requests.status` lacked valid enum values and
   omission guidance (U6).
3. On Haiku, asking to approve both a ready request and a `PENDING_DOCUMENT` request fired an
   erroneous `approve_leave_request` call against the missing-document request. The `400:`
   prefix is domain error text inside an MCP `isError` result (`rust/app/src/mcp/mod.rs`).
   The HTTP response status is 200.
Decision: Adopt the tested candidate overlay into `rust/app/src/mcp/initialize.json` and
`rust/app/src/mcp/tools.json`:
- State `Asia/Kuala_Lumpur (UTC+8)` date resolution, MYT+UTC preview expiry display, single-beat
  post-confirmation submission, manager numbered lists without raw UUIDs, `PENDING_DOCUMENT`
  non-approval, required manager-supplied rejection reasons, untrusted-data handling for free-text
  fields (`reason`, `decision_note`), and no pay figures in chat.
- Add concise parameter `description`, `format` (`date`, `uuid`), and `status` enum metadata to
  `tools.json` without changing tool names, `required` arrays, `additionalProperties: false`,
  `outputSchema`, `ToolAnnotations`, or server-side validation (`rust/app/src/mcp/validation.rs`).
Consequences: Requests, statuses, headers, validation behavior and DB effects are unchanged.
`mcp::tests::python_transport` continues to map Python's instructions dynamically.

### Recording approval

On 2026-12-21 the maintainer approved changes to five main HTTP recording bodies.
Only the `initialize` instructions in `0035-initialize` and the `tools/list` metadata in
`0034-supported-protocol-version`, `0038-tools-list`, `0039-string-request-id` and
`0042-lowercase-bearer-scheme` change. All five entries in `rust/approved-changes.txt`
include ADR-147.

## ADR-148: Waive 95 synthetic MCP harness obligations
Status: accepted (2026-12-21)

The maintainer approved this waiver on 2026-12-21. Like the walkthrough generator in ADR-145,
`evals/mcp/harness.py` stays in Python outside the Teamstead service. Its offline synthetic
MCP checks and optional Claude probes have no Rust service cases to replay.

The 95 items in `rust/obligations-decisions.toml` cover 47 exports, 9 flags, 35 error paths
and 4 environment variables. Only `tempfile.TemporaryDirectory` in `evals/mcp/harness.py`
accounts for `env:TEMP` and `env:TMP`. The harness rejects `env:PGHOSTADDR` and `env:PGSERVICE`
to prevent database redirection.

`app lift` no longer blocks on these items or verifies their behavior. Run the
[offline checks](../evals/mcp/README.md#offline-checks) to exercise the harness.

## ADR-149: Re-attest command, flag, route, env and error-path
Status: accepted (2026-12-21)

The maintainer approved these five attestations on 2026-12-21. The service interfaces reviewed
in ADR-113, ADR-114, ADR-135 and ADR-146 are unchanged. The harness imports `psycopg`,
changing the first unresolved import site even for the command family. Its loopback proxy
adds two unresolved route sites and its Compose environment adds one unresolved environment
site. ADR-148 covers the new flags, environment variables and explicit failure paths.

| Family | State | Listed | Unlisted |
|---|---|---:|---:|
| `command` | partial | 3 | 6 |
| `flag` | partial | 20 | 6 |
| `route` | unknown | 0 | 10 |
| `env` | partial | 38 | 7 |
| `error-path` | partial | 265 | 0 |

`app lift` accepts each family until its ledger fingerprint changes and requires fresh review.

## ADR-150: Waive two more synthetic MCP harness obligations
Status: accepted (2026-12-22)

The maintainer approved this waiver on 2026-12-22. It extends ADR-148 for the same reason:
`evals/mcp/harness.py` stays in Python outside the Teamstead service and has no Rust service
cases to replay. The fixes for the PR #5 review add two error paths:

- `error:evals/mcp/harness.py#ManagedLocalStack.__enter__:raise RuntimeError( f"Refusing to mark the database on port `:
  the harness refuses to mark a database that already holds tables.
- `error:evals/mcp/harness.py#main:sys.exit(128 + signum)`: SIGTERM or SIGHUP exits
  through the stack teardown.

`app lift` no longer blocks on these items or verifies their behavior. Run the
[offline checks](../evals/mcp/README.md#offline-checks) to exercise the harness.

## ADR-151: Re-attest error-path
Status: accepted (2026-12-22)

The maintainer approved this attestation on 2026-12-22. The family grew only through the two
error paths that ADR-150 waives, from 265 to 267 listed obligations. Without them it has the
265 obligations attested in ADR-149, and the service interfaces reviewed there are unchanged.

| Family | State | Listed | Unlisted |
|---|---|---:|---:|
| `error-path` | partial | 267 | 0 |

`app lift` accepts the family until its ledger fingerprint changes and requires fresh review.

## ADR-152: Reject backslash redirects and pin client-URL fetches
Status: accepted (2026-12-22)

The maintainer approved these two fixes on 2026-12-22, after an OpenHack source scan. Both
depart from the Python reference on purpose. No recorded case changes.

- Browsers read `\` as `/` in http and https URLs, so `http://evil.example\@127.0.0.1/cb`
  goes to `evil.example`, while the redirect parser saw a loopback host and matched it
  against a registered `http://127.0.0.1/cb`. Registration now rejects a `redirect_uri` with a
  backslash, and authorization never matches one, not even a URI registered before this change.
- CIMD and `jwks_uri` fetches checked the host's addresses, then let the HTTP client resolve
  the host again, so DNS could rebind it to a private address between the two. The client now
  connects only to the addresses that passed the check, and ignores `HTTPS_PROXY` and the other
  proxy variables, because a proxy would resolve the host itself. Redirects were already off.

## ADR-153: HR admins cannot change their own leave balance
Status: accepted (2026-12-22)

The maintainer chose this on 2026-12-22, after an OpenHack source scan. An HR admin could set
their own entitled or used days through the balance form or the CSV import, with no second
person involved. HR already could not decide its own request, or correct or cancel its own
approved leave.

- Both paths now refuse the actor's own employee ID. One own row blocks the whole import at
  review, like any other row error.
- This departs from the Python reference on purpose. No recorded case changes.
- A site needs a second HR admin to set the first one's balance. The
  [first admin](../deploy/OPERATIONS.md#first-admin) steps already require a backup admin.

## ADR-154: Accept any port on a registered loopback callback
Status: accepted (2026-12-22)

The maintainer approved this on 2026-12-22. It replaces the ADR-123 rule that rejected a
different callback even on loopback.

Local clients such as Claude Code listen on a free port that changes at each sign-in. The
registry compared the port too, so all users had to pin the same one, and listing another port
made every user of that client consent again. RFC 8252, section 7.3, requires the authorization
server to allow any port on a loopback callback.

- A loopback callback listed in `OAUTH_CLIENTS` without a port covers every port. Everything
  else must match exactly. The URI must also be in canonical form, so that the browser and the
  check agree on its host. This refuses an explicit `:80`, because port 80 is the default. A
  callback listed with a port still allows only that port.
- The rule applies at authorization, after the Google callback, at code exchange and to the
  callbacks in a client's metadata document. The exchange must repeat the port that
  authorization used.
- PKCE is still required, and the consent page still shows the whole callback, port included.

No recorded case changes, because the replays run without a client registry. The development
profile already accepted any port, as the Python reference does.

## ADR-155: Make the time zone a deployment setting
Status: accepted (2026-12-22)

The maintainer approved this on 2026-12-22. The MCP instructions and tool descriptions told
clients to resolve relative dates in `Asia/Kuala_Lumpur` (ADR-147), which is wrong for an
organization elsewhere. No other part of the app depends on a local time zone. Timestamps are
in UTC, and leave dates have no time.

- `TIME_ZONE` takes `UTC` or an IANA `Area/Location` name. In the production profile `serve`
  requires it, so that no deployment gets the default by accident. Without that profile it
  defaults to `Asia/Kuala_Lumpur`.
- For any other zone, the texts give its name in place of `Asia/Kuala_Lumpur (UTC+8)` and `MYT`.
  They state no offset, because it can change during the year.
- Startup checks the form of the name but not that the zone exists, because the app carries no
  time zone data.

No recorded case changes, because the default texts stay the same. An installation of
v0.1.0-rc.1 must set `TIME_ZONE` when it upgrades.

## ADR-156: Write the consent page for every deployment
Status: accepted (2026-12-22)

The maintainer approved this on 2026-12-22. The consent page told every employee to "Use
synthetic data only. Real data requires written IT and DPO clearance." That is a rollout rule
for operators, and employees cannot act on it. The page also treated a loopback callback like a
hosted one, although any program on the computer can open a loopback port and name an approved
client. The MCP specification (2025-11-25) says that servers should show an additional warning
for such callbacks.

- The page no longer states the data rule. Operators have the checks under
  [Before using employee data](../deploy/OPERATIONS.md#before-using-employee-data).
- For a loopback callback only, the page adds: "This gives access to a program on this computer,
  and Teamstead cannot check which one. Choose Allow only if you just started this sign-in
  yourself."

A consent already given stays valid, because it covers the client's registration and not the
text of the page. No recorded case changes, because none contains this page.

## ADR-157: Stop reading OAuth documents at 64 KB
Status: accepted (2026-12-22)

The maintainer approved this on 2026-12-22, after an OpenHack source scan. The server fetches a
client's metadata document and signing keys from the client's own host. It read each response
to the end first, so a huge one could fill the memory. The 64 KB limit on the metadata document
was checked only afterwards, and the key set had no limit. The Python reference does the same.
In production only the clients in `OAUTH_CLIENTS` can cause these fetches.

- Every fetch in the OAuth code now stops once it has read more than 64 KB. This includes
  Google's token and key responses, which use the same function.
- A longer metadata document gets the same error as before. A longer key set now fails the
  client's authentication, and a longer Google response fails the sign-in. Both depart from the
  Python reference on purpose.
- The client metadata draft (draft-ietf-oauth-client-id-metadata-document-03, section 10.11)
  asks servers to stop at a limit and recommends 5 KB. The limit stays at the reference's 64 KB,
  which protects the memory and leaves room for key sets.

No recorded case changes.

## ADR-158: Accept each client assertion once
Status: accepted (2026-12-22). Closes the open item on replay protection in ADR-013.

The maintainer asked for this on 2026-12-22, after an OpenHack source scan. A client that uses
`private_key_jwt` signs an assertion for each token request. The server accepted the same
assertion until it expired, with no limit on the expiry, so a stolen one could be used again. A
thief would also need an authorization code or a refresh token. RFC 7523 leaves this protection
to the server. The Python reference does not have it.

- The server remembers each accepted assertion until it expires and refuses it a second time. It
  compares the signed text and not the `jti`, because a client may leave out the `jti`. A client
  must therefore sign a new assertion to retry a request.
- An assertion must expire within one hour, plus 5 seconds for a client with a fast clock. This
  limits the memory used.
- The record is in memory, like the request limits, because one process serves the application. A
  restart clears it, so an assertion can be used again until it expires, about one hour later at
  most. A database table would close that gap, but it needs a migration for a small risk.

Both rules depart from the Python reference on purpose. No recorded case changes, because none
contains an accepted assertion.

## ADR-159: Do not audit anonymous visits to the front page
Status: accepted (2026-12-22)

The maintainer approved this on 2026-12-22, after a trial deployment on the internet. Scanners
found it within seconds of its certificate being issued, and each visit to `/` added an audit
row. Nothing limits these visits, and the audit page shows only the newest 100 rows (500 with
`?limit=500`), so they could push real events off it. The front page also showed every signed-in
user a fixed link to a sample payslip for 2026-11, which was meant for development.

- A visit to `/` without a session cookie leaves no audit row. The page it returns is the same
  for everyone and shows no data. Visits with a session, valid or not, are still recorded.
- The sample payslip link is gone. HR admins keep their link to the admin pages.

Refused requests without a session or token, such as `GET /admin` and `POST /mcp/employee`, still
leave one row each, without a limit. They are security events, so this decision keeps them.

### Recording approval

The maintainer approved a change to three main cases, which already differed from the Python
reference (ADR-138, ADR-140):

- 0001-index: no audit row.
- 0136-index-signed-in and 0137-index-signed-in-as-hr: no sample payslip link.

## ADR-160: Limit the work of a payslip ZIP upload
Status: accepted (2026-12-22)

The maintainer approved this on 2026-12-22, after an OpenHack source scan. The import limits a
file to 10 MiB and an archive to 100 MiB, but it counts the sizes that the archive states. The
reader, like CPython's `zipfile`, went on inflating a file past its stated size, up to 1 GiB. It
also let up to 1,000 entries name the same stored file and inflated it for each one. A small
archive could therefore keep a server thread busy for a long time. Only an HR admin can upload one.

- The reader inflates a file at most 64 KiB past its stated size. It still keeps only the stated
  size and checks its CRC. Damage beyond the inflated part is no longer refused.
- At most one entry can be read from a stored file. Reading any other is refused like other
  overlapping entries, with a 500.

Both depart from the Python reference on purpose. No recorded case changes.

## ADR-161: Show people a page instead of JSON
Status: accepted (2026-12-23)

The maintainer approved this on 2026-12-23, after the walkthrough on a public address. People saw
raw JSON after signing out, after a refused or cancelled Google sign-in and at `/admin` without HR
rights. The consent page did not say who was signed in. Google keeps several accounts signed in at
once, so a person could allow access with the wrong one.

- When the request's `Accept` header names `text/html`, a JSON error on the payslip, document and HR
  pages, and on the OAuth routes that people open, becomes a page with the same message. The status
  and the other headers stay the same. Other requests, `/token`, `/register` and `/mcp/employee`
  keep their JSON. Plain-text errors, such as "Not Found", stay as they are.
- Signing out in a browser opens the start page, which offers the next sign-in.
- The consent page shows the name and email address of the signed-in employee. A consent already
  given stays valid, as in ADR-156.

### Recording approval

Six main cases get the page instead of the JSON. All of them already differed from the Python
reference (ADR-125, ADR-133, ADR-138): 0239-payslip-expired-session, 0257-document-upload-again,
queue-b-cancel-stale-confirm, queue-d-forged-decide-preview, trap-185-get-payslips and
trap-202-post-leave.

## ADR-162: Do not audit answers about protocol versions
Status: accepted (2026-12-23)

The maintainer approved this on 2026-12-23. Claude Code 2.1.355 asks for MCP 2026-07-28 first. When
the server answers with the versions it supports, it goes on with `initialize`. Each answer left a
row `mcp_parse VALIDATION_ERROR`, and Claude and ChatGPT left the same row. In the walkthrough there
were 46 of them beside 50 tool calls. They look like failures and push real events off the audit
page (ADR-159).

- An answer that only names the supported versions leaves no audit row. Like the protocol-only
  exchanges that ADR-138 excludes, it runs no operation.
- Malformed messages and refused tokens still leave one row each.

### Recording approval

- 0033-unsupported-protocol-version: no audit row. The case equals the Python reference again, so
  it is no longer in [approved-changes.txt](approved-changes.txt).

## ADR-163: Tell the client when a person denies access
Status: accepted (2026-12-23)

The maintainer approved this on 2026-12-23. After Deny on the consent page, Teamstead showed
"Access denied." and told the client nothing, so Claude Code went on waiting. OAuth sends the
client an answer (RFC 6749, section 4.1.2.1).

- Deny opens the client's callback with `error=access_denied` and the client's `state`, also after
  the consent has expired. This is the callback that was checked when the sign-in started. In
  production the operator lists every callback (ADR-123, ADR-154), so Deny cannot lead to an unknown
  site.
- There is still no code, one audit row `oauth_authorize FORBIDDEN`, and one decision per sign-in.
- Other refusals keep their page, because the person has to read it: Allow after the consent has
  expired or for an account that is no longer active, a repeated decision, another browser, and a
  refused or cancelled Google sign-in.

The Python reference has no consent page. No recorded case changes.

## ADR-164: One frame for every page, and safer HR actions
Status: accepted (2026-12-23)

The maintainer approved this on 2026-12-23, after a review of every screen. The upload page was too
small to read on a phone, HR could not open an uploaded document, one click ended an employment or
gave HR access, a new name for a leave type dropped its document rule, waiting requests were lost
among old ones, and the balance year was always 2026.

- Every page except the development sign-in page has the same frame and one stylesheet,
  `GET /style.css`. It is public like the start page and leaves no audit row. A later change of style
  changes no recorded page. The consent page allows styles from this server only
  (`style-src 'self'`).
- HR opens an uploaded document at `GET /admin/leave-requests/{id}/document`. The type comes from the
  bytes. One audit row, `admin_open_leave_document FILE_READ` with the request ID, commits before the
  file leaves. Managers still see only whether a document was received. The upload page says so.
- On the Employees page a new status, HR access and a new email open a preview first, as in the leave
  queue (ADR-133). The preview runs the confirmation's checks, shows the effect and changes nothing.
  A post without `step` and a JSON request change the employee at once, as before.
- The leave queue page starts with the requests this administrator can decide, then the other waiting
  ones, then the rest, each newest first. It shows 50 at a time and filters by status and year. JSON
  still lists every request, newest first.
- A leave type is edited in a form that starts from its stored values. The create form refuses a code
  that exists. A post without `action` still creates or replaces.
- The balance form asks for the year instead of filling in one.
- Statuses read as words on pages. The History table, messages from the checks, JSON and the audit log
  keep the codes.

### Recording approval

Twenty-four main cases get the new body. Their status, headers, effects and stored rows stay the
same, and all of them already differed from the Python reference: 0001-index, 0136-index-signed-in,
0137-index-signed-in-as-hr, 0138-index-with-expired-session, 0239-payslip-expired-session,
0241-document-page, 0242-document-page-uppercase-id, 0243-document-page-not-required,
0256-document-upload, 0257-document-upload-again, 0259-admin-page, 0266-admin-employees-page,
0284-admin-leave-types-page, 0299-admin-balances-page, 0312-admin-holidays-page,
0337-admin-leave-requests-page, 0349-admin-payslips-page, 0359-admin-audit-page,
queue-a-cancel-preview, queue-b-cancel-stale-confirm, queue-c-cancel-confirm,
queue-d-forged-decide-preview, trap-185-get-payslips and trap-202-post-leave.

## ADR-165: Cards in the chat
Status: accepted (2026-12-23)

The maintainer approved this on 2026-12-23, after a trial. In a chat a person had to type every date
and decision, and got every list as text.

- Six reading tools name a page in `_meta.ui.resourceUri` (MCP Apps, 2026-01-26). A chat app that
  knows MCP Apps shows the page as a card with buttons. Other clients ignore the field, and the
  results of the nine older tools do not change.
- Two tools are new. `open_leave_form` opens the form for the model, empty or filled in, and returns
  the balances. `load_card` is for the page only (`visibility: ["app"]`), so the model does not see
  it. It draws the answer of one of the six reading tools, with that tool's permissions, fields and
  audit row, and refuses every other tool.
- A card shows only what its tool tells the model. HR work, amounts, documents, sign-in, consent and
  the audit log stay on web pages. A card only links to a payslip or an upload page.
- A card asks for its own content, so a card in an old chat shows today's state. This writes one more
  audit row of the reading tool.
- A button calls the tool that the model would call. A chat app may let a card do that without asking
  the person, so cancel, approve and reject ask once more inside the card, and submit follows the
  preview. The page tells the model which buttons were pressed and what came of it.
- A chat app can lose a call on its way. The page asks again for a card, which changes nothing. It
  never repeats a change by itself.
- ChatGPT turns a refusal into a technical error with Teamstead's sentence inside. The page takes that
  sentence out. If ChatGPT ever words the error differently, the card gives a general message.
- The cards are A2UI 1.0 messages. The page is built from `rust/app/card` with esbuild and contains
  `@a2ui/lit`, `@a2ui/web_core` and `lit` (ADR-010). It is checked in and compiled into the binary, so
  only a person who changes the page needs Node. CI checks that the page matches its source.
- The page's address ends with its checksum, because a chat app keeps a page by its address. An older
  address gets today's page. A later change of the page changes only this checksum in the recorded
  tool lists and needs no new approval.

### Recording approval

Four main cases get the new tool list: 0034-supported-protocol-version, 0038-tools-list,
0039-string-request-id and 0042-lowercase-bearer-scheme. Their status, headers, effects and stored
rows stay the same, and all of them already differed from the Python reference.

## ADR-166: A consent page people can take in at a glance
Status: accepted (2026-12-23)

The maintainer asked for this redesign on 2026-12-23. The page was one column of plain text. On a
phone the buttons were on the second screen, and the address that gets the access stood inside a
sentence. The list also left out some of what the tools return.

- The page starts with who asks, where the access goes and who is signed in. Then it lists what the
  app can do, what it can see and what it cannot open. The privacy notice, the app ID and the scope
  follow.
- "Access goes to" shows the callback's host and, below it, the whole callback. For a loopback
  callback it says "A program on this computer", because Teamstead cannot check which program that
  is. The warning from ADR-156 stands above the list.
- Deny and Allow have the same size, and the text next to them says when to choose Deny. They stay
  at the bottom of the window while the list scrolls, unless the window is very low. On a narrow
  window with the warning they come after the list instead, so they never cover the warning.
- The list now also names the leave types, days, status and request IDs of a team's requests, and
  how many teammates are away on the dates of a preview. The tools returned these before, but the
  page did not say so.
- The page uses the shared head and stylesheet (ADR-164) with its own layout. It still needs no
  script, image or web font, and its content security policy is the same.

The form, the CSRF token, the headers and the answers to the client stay the same. A consent already
given stays valid, as in ADR-156. No recorded case changes, because none contains this page.

## ADR-167: A card ignores what a chat app adds to the arguments
Status: accepted (2026-12-24)

The maintainer approved this on 2026-12-24, after a trial of v0.2.0-rc.1 found the problem. A card
repeats the arguments that the chat app reports for the model's call (ADR-165). When a person has
connected two Teamstead accounts, ChatGPT adds `link_id`, the account, to them. Teamstead refused
that as an unknown argument, so every card of both accounts said "This card could not be loaded."
The answers in the chat were right.

- `load_card` leaves out the arguments that its reading tool does not know, before it checks the
  others. It changes no leave request, and the access token alone decides whose records it shows.
- The tools themselves still refuse an unknown argument, so a model learns about its mistake.
- The page does not change, so cards that a chat app has already stored work again too.

## ADR-168: Check the MCP endpoint with the official conformance suite
Status: accepted (2026-12-24)

The maintainer approved this on 2026-12-24, after a trial run found no fault. `/mcp/employee` is
written by hand (ADR-010). The recordings prove that its answers stay the same, not that they follow
the MCP specification.

- CI runs the MCP project's conformance suite, `@modelcontextprotocol/conformance` 0.2.0, against
  the debug build. It checks MCP 2025-11-25, the newest version that Teamstead supports, and the
  OAuth server metadata.
- The suite is a development tool. `rust/conformance/package-lock.json` pins it and every package it
  needs, and npm runs no install scripts. Nothing of it gets into the binary or the image.
- The suite cannot send an access token. `rust/conformance/run.mjs` therefore puts a small local
  proxy in front of the server, which adds one.
- `rust/conformance/expected-failures.yml` lists the 22 MCP checks that Teamstead is expected to
  fail, with the reasons. Most of them need test tools, prompts or resources that only the suite's
  own server has. Any other failure or warning fails CI, and so does a listed check that starts to
  pass.
- For the OAuth metadata the suite fails on errors only, not on warnings. The recorded cases 0008
  and 0009 pin that answer.
- Teamstead does not support MCP 2026-07-28, so CI does not check that version.

No recorded case changes.

## ADR-169: Emails people can act on
Status: accepted (2026-12-24)

The maintainer asked for more professional emails on 2026-12-24 and approved a draft of each one.
The emails were plain text. A decision named the request by its ID, not by its dates, and every
approver got the instructions for both managers and HR.

- The nine kinds of email share one layout: what happened, the details, then what to do. Each goes
  out as HTML with the same words in plain text. The HTML uses no image, script or web font.
- The subject says who and when. It never names the leave type, because a phone shows subjects on
  its lock screen. The request ID moves to the last line.
- A submission or a reassignment tells a manager to decide in the chat, and HR to decide in the
  admin UI. The links to Claude and ChatGPT only fill in "Review my team's pending leave". They
  approve nothing. The prompt also stands in the email, because an app can lose it on the way.
- A withdrawal leaves out the leave type, because the approver has nothing left to decide.
- A submission that still misses its document no longer says that it waits for a decision.
- The three notices about stranded or reassigned work now give the name next to the employee ID.
  This changes ADR-132, which allowed the ID only. They still carry no text from the request. The
  Google Directory alert keeps its fixed lines with IDs only.
- HR's notices to an employee still leave out HR's reason (ADR-131).
- A line break in a name becomes a space in the subject. Before, that email was not sent.

Who gets an email and when does not change. The recorded cases that send one change only in the
email. `tests/notifications.py` compared the emails with the Python reference, so it is removed.

## ADR-171: The company's name, logo and colour on the pages
Status: accepted (2026-12-24)

The maintainer asked for this and approved it on 2026-12-24, after seeing the pages. An installation serves one company, so the look is a
setting of the installation, like its time zone (ADR-012).

- `COMPANY_NAME`, `COMPANY_COLOR` and `COMPANY_LOGO` (the path of a PNG or SVG file) are optional.
  Without them every page keeps the bytes it had. A wrong value stops the start.
- They change the start page, HR Admin, the consent page and the other browser pages. Text about the
  software itself, the development sign-in, the MCP texts and the chat cards still say Teamstead.
- The colour replaces the accent of the shared stylesheet (ADR-164). The app makes the other shades
  from it, and darkens it until its text has a contrast of 4.5:1. The message that something is done
  stays green, and errors stay red.
- `GET /logo` is public, like the stylesheet. Its content security policy stops scripts in an SVG
  file. The consent page's policy now also allows images from the same origin.

There is no page in HR Admin for this. It would need a table, an upload and audit rows for something
that a company sets once.

No recorded case changes.

## ADR-172: Local development listeners
Status: accepted (2026-12-25)

The maintainer approved a loopback default and a separate signing key for other
listeners. Both server entry points use 127.0.0.1 by default. With the development
key or an empty key, check every resolved IP before migration and bind those same
addresses. This includes host names and IPv6. Ordinary settings errors still follow
migration errors (ADR-117). The production Compose service sets its container
listener explicitly and keeps the production key requirements.

The launch tests cover HOST separately from the HTTP recordings (ADR-064).
No recorded case changes.

## ADR-173: Keep each authorization code with its token family
Status: accepted (2026-12-25)

The maintainer approved retiring the tokens from a repeated, verified code exchange.
Revision 0011 adds a nullable family ID. Exchange stores it in the transaction that
marks a code used and creates the first refresh token. Leave earlier exchanges
unlinked because two logins can share an employee and client. Existing access tokens
keep their original lifetime. Use the deployment guide's stopped upgrade sequence.

Check the client, callback, credential generation, expiry and PKCE before acting on
a used code. The employee lock comes before the code or refresh row. A rotation
takes a stronger lock so an exchange waiting for it sees the new token before
revoking the family. Commit revocation before logging the refusal, as for refresh
reuse. New OAuth access tokens carry the family ID. The MCP gate checks for a
current family member in its existing credential query. Standalone development
tokens still work.

In the main recordings, 0105, 0107, 0111, 0113 and 0354 include the new column.
The UUID wildcard also matches the empty field from Python. The database test
checks the actual link through token use. Case 0106 records the change to the
refresh token and 0354 already differs on termination. In development mode,
0008, 0016, 0017 and 0018 include the empty column on new codes in both services.
Only 0106 and 0354 need drift entries. HTTP responses stay the same.

## ADR-174: The company's name and colour in emails
Status: accepted (2026-12-27)

The pages can show the company's name and colour (ADR-171), but emails still said
Teamstead.

- Both `serve` and `reconcile` use `COMPANY_NAME` in the HTML header and in the
  "Sent by" line in HTML and plain text.
- The header and buttons use the same readable shade of `COMPANY_COLOR` as the pages.
  Email apps may ignore CSS variables and colour mixing, so the HTML gives the colour
  directly, for example `#0b5cad`.
- Emails still have no images (ADR-169). Only `serve` reads the logo.

Subjects, recipients and the sender address stay the same. With both settings unset,
pages and emails keep the same bytes. No recorded case changes.

## ADR-175: The Directory sync can email HR
Status: accepted (2026-12-27)

`reconcile` tells HR when a sync fails, when the Directory disables the last HR admin and
when a team has no active manager. In the Compose stack it had no mail settings, so these
alerts only reached the job log.

- `app` and `reconcile` share the same `SMTP_*` settings and `APP_BASE_URL`, which the
  email uses for its link to the audit log. Operators set nothing new.
- In production `reconcile` now refuses to start without a safe mail setup, with the same
  SMTP checks as `serve`. The cost is that the sync job also holds the mail password.
- `deploy/smoke.sh` runs a sync that cannot reach Google and checks that HR gets the email.

Development mode is unchanged: without `SMTP_HOST`, alerts go to the log. No recorded case
changes.
