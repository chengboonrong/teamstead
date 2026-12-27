<h1 id="teamstead">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="site/logo-dark.svg">
    <img src="site/logo.svg" alt="Teamstead" height="56">
  </picture>
</h1>

Teamstead is a self-hosted HR system for leave, payslips and HR administration.
It has an HR admin UI and an MCP connector, so employees and managers can work
with it from Claude or ChatGPT.

[![Watch the 27-second intro video: leave, approvals and payslips from Claude or ChatGPT](docs/intro.png)](docs/intro.mp4)

The people and the company in the [video](docs/intro.mp4) are made up. Its music
is credited under [License](#license).

**Status: early.** Teamstead has been tested with synthetic data only. It has
not yet been used with real employee data. Google sign-in has been tested with
a real Google organization. The Directory reconcile has been tested only against
stub Google endpoints.

## Features

One Rust service (`rust/app`) on Postgres:

- **Leave.** Preview, submit, cancel, approve and reject leave with holiday-aware
  working-day counts and held, used and released balances. Previews expire
  after 10 minutes. Submitting the same preview again returns the same
  request, with no second hold. Managers cannot approve their own leave, and
  requests without a manager go to HR.
- **Medical certificates.** Owner-only upload form (PDF, PNG or JPEG, checked by
  magic bytes, CSRF-protected) that moves a request from `PENDING_DOCUMENT` to
  `PENDING_APPROVAL`. Only HR can open the file, and each opening is audited.
  Managers see only whether it was received.
- **Payslips.** Employees download their own payslips from private storage
  (`GET /payslips/{period_id}`, `Cache-Control: no-store`). Each download is
  audited.
- **HR admin UI** at `/admin`, for active HR admins only: employees (with
  immediate revocation on `TERMINATED`), leave types, balances, holidays and
  leave requests; atomic opening-balance CSV import; atomic bulk payslip zip
  upload (`<employee_id>.pdf`); a read-only audit log viewer. A change of
  status, HR access or email shows its effect first and waits for a
  confirmation.
- **MCP connector.** Stateless Streamable HTTP at `/mcp/employee` with 10
  employee and manager tools. Every tool input goes through an allowlist.
- **Cards in the chat.** Claude and ChatGPT show balances, the leave form, own
  requests, payslips and waiting approvals as cards with buttons, drawn with
  [A2UI](https://a2ui.org/). Other clients get the same answers as text.
- **OAuth 2.1 authorization server.** Discovery metadata, dynamic client
  registration (RFC 7591) and Client ID Metadata Documents, PKCE S256,
  15-minute access tokens and rotating refresh tokens that revoke the chain on
  reuse. A repeated valid code exchange also retires that login’s access and
  refresh tokens. Teamstead uses Google sign-in without storing Google tokens.
- **Browser sign-in** through Google with a Postgres-backed `HttpOnly` session
  cookie. Account status is checked live on every request, with no cache.
- **Email** for submissions, decisions and cancellations over SMTP, or to the
  log in local development.
- **Google Directory reconcile.** `teamstead reconcile --once` or
  `--interval-seconds 3600` marks employees `SUSPENDED` when Google suspends,
  archives or deletes them.
- **Audit log** in an append-only table: the app's database role can insert but
  not change or delete entries.

Leave rules: Monday to Friday are working days, minus the holidays HR enters.
Half-day leave covers a single date. A request stays within one calendar year
and cannot take a balance below zero. There is no automatic carry-forward: HR
sets each year's entitlement.

## Screenshots

All screenshots below were captured from a local Teamstead instance using
synthetic data. The people and the company are made up.

### Chat cards (Claude and ChatGPT)

| Leave balance | Manager approvals |
| --- | --- |
| ![Employee leave balance card in chat showing 2027 entitlements, used and waiting days, and Request leave and My requests buttons](site/screenshots/chat-balance-card.webp) | ![Manager approval card in chat showing pending requests from Alice Chong and Bob Ismail with teammate overlap counts and Approve and Reject buttons](site/screenshots/chat-approvals-card.webp) |

### HR admin UI (desktop and mobile)

![HR Admin Leave Requests page on desktop showing synthetic 2027 leave requests, statuses, HR Manage actions and navigation bar](site/screenshots/admin-leave-requests.webp)

<p>
  <img src="site/screenshots/admin-employees-mobile.webp" alt="HR Admin Employees page on a mobile screen showing responsive header, wrapped navigation and stacked Create Employee form" width="320">
</p>

## Architecture

![Teamstead architecture](docs/architecture.png)

Also available as a [dark diagram](docs/architecture-dark.png) and as
[HTML](docs/architecture.html).

## Quick start: local synthetic demo

You need Docker Compose and the Rust toolchain pinned in
[rust-toolchain.toml](rust-toolchain.toml). Use a clean shell in the repository
root. The root Compose file also defines the Python reference service, so start
only its Postgres service, on a free local port and in a separate project.
Leave `APP_PROFILE` unset. The server defaults to `HOST=127.0.0.1`. With the
built-in development key, every address for `HOST` must be loopback, such as
`127.0.0.1` or `::1`. For another interface, generate a private key once with
`openssl rand -hex 32` and set the same `TOKEN_SECRET` in both shells.
Keep the demo private and use the production profile for a deployment.

```sh
export POSTGRES_PORT=55451 COMPOSE_PROJECT_NAME=teamstead-demo
export DATABASE_URL="postgresql://hr_app:hr_app_dev_password@127.0.0.1:$POSTGRES_PORT/hr_leave"
export ADMIN_DATABASE_URL="postgresql://hr_admin:hr_admin_dev_password@127.0.0.1:$POSTGRES_PORT/hr_leave"
export HOST=127.0.0.1 PORT=8090 DEV_LOGIN_ENABLED=true
export TOKEN_ISSUER=http://127.0.0.1:8090 TOKEN_AUDIENCE=http://127.0.0.1:8090/mcp/employee
export STORAGE_LOCAL_DIR="$PWD/.local-storage"
docker compose up -d --wait postgres
cargo build --locked --manifest-path rust/app/Cargo.toml
bin="$PWD/rust/app/target/debug/teamstead"
"$bin" migrate
"$bin" seed
"$bin" serve
```

Open <http://127.0.0.1:8090/> and sign in with the development login, or check
`GET /health`. Without `APP_PROFILE`, `serve` also runs migrations. Stop the
server with Ctrl-C, then run `docker compose down -v` in the same shell to
remove the demo database.

To call the MCP connector from the command line, mint a development token with
the Python reference (see [below](#python-reference)). In a second shell with
the same exports, run `uv sync --locked`, then:

```sh
uv run python -c "from hr_leave_mcp.auth import issue_access_token; from hr_leave_mcp.config import get_settings; print(issue_access_token('emp-alice', get_settings()))"
```

Send it as `Authorization: Bearer <token>` to
`POST http://127.0.0.1:8090/mcp/employee`. Use this only with the demo, never
with production secrets.

## Try it for free

Run a release on your own computer with a public HTTPS address, Google sign-in
and real mail, and use it from Claude or ChatGPT. It needs only free plans,
besides a domain you own. The [free setup guide](deploy/free/README.md)
has a prompt for an AI agent that does most of the work with you.

## Self-hosting

A deployment needs:

- a Linux host with Docker Compose;
- Postgres (Compose runs it next to the app);
- a Google Workspace domain, for sign-in and for the Directory reconcile;
- an SMTP server for notification email;
- a public DNS name with TLS in front of the app.

The [deployment guide](deploy/README.md) covers the production profile
(`APP_PROFILE=production`), its settings (`TEAMSTEAD_IMAGE`, `PUBLIC_HOST`,
`OAUTH_CLIENTS` and others), the `teamstead_compose` helper and an isolated
smoke test. See also [operations](deploy/OPERATIONS.md),
[recovery](deploy/RECOVERY.md), the [employee and HR guide](deploy/ONBOARDING.md)
and the [walkthrough](deploy/WALKTHROUGH.md).

## Development

```sh
cd rust/app
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Behaviour is pinned by recorded cases, checked by four replays (main, dev mode,
production settings and jobs) with `sh rust/replay.sh`. Design decisions are
in [rust/DECISIONS.md](rust/DECISIONS.md). [CONTRIBUTING.md](CONTRIBUTING.md)
has the full list of checks and how to change pinned behaviour. To report a
vulnerability, see [SECURITY.md](SECURITY.md).

### Python reference

`src/` holds the original Python service. It is frozen: it is the behaviour
baseline that the Rust app was recorded and checked against, and
`sh rust/replay.sh drift` still compares the two. Do not change it.

Its test suite needs Python 3.12 and [uv](https://docs.astral.sh/uv/).
**Run it on disposable Postgres only.** It truncates every table, including
the audit log. The guard requires a database marker before migrations and
truncation, so mark only the fresh, isolated project created below. Both DSNs
must point at localhost or 127.0.0.1, port 55450 (CI uses 55439), database
`hr_leave`, with simple URL-safe passwords (letters, digits, hyphen or
underscore). Run from the repository root.

```sh
(
  set -eu
  unset PGHOSTADDR PGSERVICE
  export POSTGRES_PORT=55450 POSTGRES_DB=hr_leave POSTGRES_USER=hr_admin HR_APP_USER=hr_app
  export POSTGRES_PASSWORD="$(openssl rand -hex 24)" HR_APP_PASSWORD="$(openssl rand -hex 24)"
  project="hr-leave-tests-$(openssl rand -hex 8)"
  trap 'docker compose -f docker-compose.yml -p "$project" down -v' EXIT
  docker compose -f docker-compose.yml -p "$project" up -d --wait postgres
  export DATABASE_URL="postgresql://hr_app:$HR_APP_PASSWORD@127.0.0.1:55450/hr_leave"
  export ADMIN_DATABASE_URL="postgresql://hr_admin:$POSTGRES_PASSWORD@127.0.0.1:55450/hr_leave"
  docker compose -f docker-compose.yml -p "$project" exec -T postgres \
    psql -X -v ON_ERROR_STOP=1 -U hr_admin -d hr_leave \
    -c "COMMENT ON DATABASE hr_leave IS 'hr-leave-disposable-test'"
  HR_ALLOW_TEST_TRUNCATE=1 uv run pytest -v
)
```

## License

Teamstead is free software under the [GNU Affero General Public License v3.0 only](LICENSE).
Licences of bundled third-party components are listed in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

The [intro video](docs/intro.mp4) uses "Wonderful" by
[Scott Buckley](https://www.scottbuckley.com.au/library/wonderful/), released
under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/), shortened and
mixed with sound effects. The music stays under that licence. The interface
sounds are by [Kenney](https://opengameart.org/content/interface-sounds) (CC0).
