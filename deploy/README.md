# Deploy Teamstead on one host

This example runs Teamstead on one encrypted host with Docker Compose.
Rehearse on an isolated host with synthetic accounts. Complete the
[production checklist](OPERATIONS.md#before-using-employee-data) before loading any employee data.

This standalone [Compose stack](compose.yaml) runs the Rust binary in a scratch image. Never merge it with the development stack. Use a dedicated host, private Docker socket, Compose 2.24.4+ and a trusted image built from a clean checkout. Pin reviewed image digests before launch. Keep the same project name across upgrades. On a Mac, run the stack in a bridged Colima VM, as described in [Mac host](MAC-HOST.md).

## Build and rehearse

From a clean checkout, build for the local Docker host and run the isolated release check.
The smoke test needs Bash, OpenSSL 3 and jq. It uses a fresh project, synthetic secrets, an
internal network with no host ports or external access, and removes its volumes.
It checks that an HR alert reaches Mailpit over authenticated STARTTLS only when the app trusts the SMTP certificate,
and that a failed Directory sync emails HR.
It checks the deployed profile, migration, app permissions, HTTPS, Directory key loading,
storage across app recreation and refusal of an incompatible schema.

```sh
docker buildx build -f rust/Dockerfile --load -t teamstead:rehearsal .
TEAMSTEAD_IMAGE=teamstead:rehearsal bash deploy/smoke.sh
```

For deployment, supply the reviewed Rust image digest built from the same Dockerfile
for the target architecture. Each [release](https://github.com/chengboonrong/teamstead/releases)
publishes that image as `ghcr.io/chengboonrong/teamstead:<version>` for linux/amd64 and
linux/arm64, with its digest in the release notes. For upgrades, keep the previous release’s image digest and Compose
definition for [rollback](OPERATIONS.md#upgrade-and-rollback).

## Provision

Inject these values from a secret manager into the deployment shell. Keep keys, environment files and rendered configuration outside Git and logs. Docker administrators can read container environment variables.

| Inputs | Required value |
|---|---|
| `TEAMSTEAD_IMAGE`, `PUBLIC_HOST` | Reviewed image reference and a lowercase public DNS name without scheme, port or path. Register `https://<host>/oauth/google/callback` with Google. |
| `TLS_DIR` | Absolute path containing only `fullchain.pem` and `privkey.pem`. Renew externally, then test and reload nginx. |
| `POSTGRES_PASSWORD`, `HR_APP_PASSWORD`, `TOKEN_SECRET` | Three independent random secrets, each generated from 32 bytes and encoded as 64 lowercase hex characters for safe interpolation. DB initialization runs only on an empty volume. Rotate DB roles and injected credentials together. |
| `TIME_ZONE` | The organization's time zone as `UTC` or an IANA `Area/Location` name such as `Asia/Kuala_Lumpur`. AI clients use it to resolve relative dates such as "tomorrow". |
| `GOOGLE_WORKSPACE_DOMAIN`, `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET` | Lowercase corporate DNS domain and Workspace OIDC credentials. |
| `OAUTH_CLIENTS` | Nonempty JSON array of IT-approved client IDs, recipient names and callbacks. See below. |
| `DIRECTORY_KEY_FILE`, `GOOGLE_DIRECTORY_DELEGATED_ADMIN` | Absolute path to delegated service-account JSON and admin email. Organizations created since May 2024 block these keys: an Organization Policy Administrator first turns off `iam.managed.disableServiceAccountKeyCreation`, or the older `iam.disableServiceAccountKeyCreation`, for that project. Grant Directory users read-only scope. Confirm the returned domain covers every active employee before starting hourly sync. |
| `SMTP_HOST`, `SMTP_PORT` (default 587), `SMTP_USERNAME`, `SMTP_PASSWORD`, `SMTP_FROM_EMAIL` | Authenticated STARTTLS relay with a lowercase DNS name and verified sender. Test delivery to a controlled inbox. |

Three optional settings control how pages and emails look.

| Input | Value |
|---|---|
| `COMPANY_NAME` | Up to 80 characters. Replaces "Teamstead" at the top of pages and HTML emails and in the "Sent by" line of every email. |
| `COMPANY_COLOR` | One colour as `#0b5cad` or `0b5cad`. Teamstead darkens it if needed to keep text readable. Email headers and buttons use the same shade as the pages. |
| `COMPANY_LOGO_FILE` | Absolute path of a PNG or SVG file of at most 512 KB. Only pages show the logo, 32 pixels high on white, next to the name. |

Both services read their settings at startup. After a change, recreate both with
`teamstead_compose up -d --force-recreate app reconcile` (see [Deployment shell](#deployment-shell)).
Browsers show the new look within five minutes. The logo and the name are public, like the start page.
Cards in the chat keep the chat app's look.

Compose sets `APP_PROFILE=production` for the three Rust commands. The app accepts only
the canonical origin `https://<host>` for both issuer and base URL. Its MCP audience
is that origin plus `/mcp/employee`. Keep Google endpoints at their defaults. The
profile rejects seed, insecure cookies, development login and missing credentials.

### OAuth client registry

For an isolated synthetic rehearsal only, a registry entry looks like this.

```sh
export OAUTH_CLIENTS='[{"client_id":"test-client","name":"Synthetic recipient","redirect_uris":["https://client.example.test/cb"]}]'
```

IT must supply the real IDs, recipient names and callback URLs. Enter each client
ID once. Use exact canonical HTTPS URLs, including any port and path, or an HTTP
loopback URL for a local client. A loopback URL without a port accepts any port,
because local clients listen on whichever port is free (RFC 8252). Wildcards and
fragments are rejected.
For a static client, provision its matching `oauth_clients` row and authentication
method separately before testing. For a client ID metadata document, list the
exact document URL as the ID. The document and the client's key set can be up to
64 KB each. The registry must cover every registered or cached callback.
Production disables dynamic registration.

After editing the registry, load the new environment and run
`teamstead_compose up -d --force-recreate app`. Changing the recipient name or
callback list requires fresh consent for code exchange or renewal. Existing
access tokens can remain valid until expiry. Use one sign-in at a time. A new
start replaces the browser cookie. Each verified MCP login replaces that
employee’s pending consent page across all browsers. An app restart clears
pending decisions, so start again if a decision fails.

### Connect AI clients

Open `https://<host>/#connect` and choose **Set up a custom MCP server** to
copy the server URL, `https://<host>/mcp/employee`. Register every client in
`OAUTH_CLIENTS` before users connect it. Once your workspace has the approved
connector, share `https://<host>/#connect` with employees so they can sign in.

A client with a client ID metadata document uses the document's URL as its
client ID. Register that URL with every `redirect_uris` entry the document
lists. Teamstead rejects the client if the document lists a callback that the
registry entry does not cover.

A client that authenticates with `private_key_jwt` must sign a new assertion for
each token request, with an expiry at most one hour ahead.

**Claude Code** has a metadata document. Add this entry to `OAUTH_CLIENTS`:

```json
{"client_id":"https://claude.ai/oauth/claude-code-client-metadata","name":"Claude Code","redirect_uris":["http://localhost/callback","http://127.0.0.1/callback"]}
```

Each user runs `claude mcp add --transport http teamstead https://<host>/mcp/employee`,
then signs in with `claude mcp login teamstead`, or with `/mcp` in a session.

**Claude on the web, Desktop and mobile** connects from Anthropic's servers, so
the host must be reachable from the internet on port 443. Its metadata document
URL is not published, so register a public client with a fixed ID instead.
After `migrate` exits 0, insert its row from the [deployment shell](#deployment-shell),
then add the matching entry to `OAUTH_CLIENTS`:

```sh
teamstead_compose exec -T postgres psql -X -U hr_admin -d teamstead -v ON_ERROR_STOP=1 \
    -c "INSERT INTO oauth_clients (client_id, client_name, redirect_uris, registration_type)
        VALUES ('claude-connector', 'Claude', ARRAY['https://claude.ai/api/mcp/auth_callback'], 'STATIC')"
```

```json
{"client_id":"claude-connector","name":"Claude","redirect_uris":["https://claude.ai/api/mcp/auth_callback"]}
```

When adding the custom connector in Claude, choose **Your own OAuth client**
under advanced settings. Enter `claude-connector` and leave the secret blank.
On Team and Enterprise plans, an Owner adds connectors for the organization.

**ChatGPT** gives each connector its own callback, because Teamstead does not
return the `iss` authorization response parameter (RFC 9207). In ChatGPT's form
for a custom MCP server, open Advanced OAuth settings and copy the callback URL,
`https://chatgpt.com/connector/oauth/<callback_id>`. Register
`https://chatgpt.com/oauth/<callback_id>/client.json` with the `redirect_uris`
that document lists, then create the connector.

Claude, Claude Code 2.1.355 and ChatGPT signed in and called tools against
v0.1.0-rc.3 on a public address in December 2026. The steps follow
[Anthropic's](https://claude.com/docs/connectors/building/authentication) and
[OpenAI's](https://developers.openai.com/plugins/build/auth) documentation.

### Database transport

The bundled single-host stack uses a private Docker network for Postgres.
For Postgres on another host, set `PGSSLMODE=verify-full` and
`PGSSLROOTCERT=/run/secrets/postgres-ca.pem` in the environment of **each**
service (`migrate`, `app` and `reconcile`). Mount the trusted CA certificate
read-only at that path in all three and use the database hostname on the
certificate. SQLx reads these variables directly. Production DSNs must use
the path `/teamstead` and reject all query parameters, including `sslmode`. The bundled stack needs neither variable.

### Deployment shell

From the repository root, use this shell function throughout the runbooks. The operator
can compare the three independently generated secrets before Compose separates them
by role. Use lowercase hex and a confidential shell without command tracing.

```sh
teamstead_compose() {
    if [ "${POSTGRES_PASSWORD:?}" = "${HR_APP_PASSWORD:?}" ] ||
       [ "$POSTGRES_PASSWORD" = "${TOKEN_SECRET:?}" ] ||
       [ "$HR_APP_PASSWORD" = "$TOKEN_SECRET" ]; then
        echo 'Generate independent production secrets' >&2
        return 1
    fi
    docker compose -p teamstead -f deploy/compose.yaml "$@"
}
teamstead_compose config -q
teamstead_compose up -d --wait postgres
teamstead_compose up -d app
```

Keep public ingress closed. [Create and enrol the first admin](OPERATIONS.md#first-admin).
Use HR1 from the [acceptance walkthrough](WALKTHROUGH.md) for a rehearsal.
Validate Directory coverage before starting the gateway and hourly worker.

```sh
teamstead_compose up -d --wait gateway reconcile
teamstead_compose exec gateway nginx -t
teamstead_compose ps -a
```

[Compose dependencies](https://docs.docker.com/compose/how-tos/startup-order/) gate `serve` and
`reconcile --interval-seconds 3600` on a successful one-shot `migrate`. Only that command
gets the admin DSN. The app reads the migration stamp as `hr_app` before binding and
never receives the Directory key. Only reconcile mounts the key. Both get the SMTP
settings, because reconcile emails HR when the sync needs attention. The gateway checks
`http://app:8000/health` with wget, outside the shell-free app image.

### Operator readiness

- [ ] Check that `migrate` exited with status 0, the gateway is healthy and nginx
  accepts its configuration. Keep public ingress closed during these checks.
- [ ] Allow a test client to run `PUBLIC_HOST=hr.example.com deploy/readiness.sh`
  from outside the host. Substitute your hostname. Verify the client's IP in audit.
- [ ] Restrict the rehearsal to testers and complete the synthetic
  [acceptance walkthrough](WALKTHROUGH.md).
- [ ] Use a separate database and storage volume, fresh secrets and a verified
  admin account for the live deployment. Repeat the readiness checks before
  opening access.

Never point seed or pytest at this stack. Drain writers and [back up](RECOVERY.md)
before changing images or schema.

## Gateway contract

The [gateway](nginx.conf.template) must see the real client socket. Only TCP 443
is published. The supplied nginx Alpine image includes the HTTP njs module.
[The Origin check in Compose](compose.yaml) uses raw header fields so an empty or duplicate
field cannot disappear on the way to Rust. Both the gateway and the MCP endpoint
allow an absent Origin or the exact configured HTTPS origin. All other values get
403 before authentication or any slash redirect. Verify with `deploy/readiness.sh`.

The app trusts no proxy by default. Compose reserves `NETWORK_GATEWAY_IP`
(default `172.30.247.254`) for nginx on `NETWORK_SUBNET` (default
`172.30.247.0/24`) and passes just that address to the app as
`TRUSTED_INGRESS_IPS`. Choose a non-overlapping subnet and set `NETWORK_IP_RANGE`
(default `172.30.247.0/25`) to a range within it for dynamic container addresses.
`NETWORK_GATEWAY_IP` must be free and inside the subnet but outside that range.
This keeps temporary containers from receiving the trusted address while nginx
is down.

When upgrading an existing stack, stop the stack and recreate the project network
with the new subnet, preserving both named volumes. Use `teamstead_compose down`
without `-v` after taking a paired backup. Restrict network membership.

For other deployments, list only exact, comma-separated ingress IPs. Each ingress
must overwrite `X-Forwarded-For` with one bare IP and `X-Forwarded-Proto` with
the verified scheme. Untrusted peers, missing addresses, chains, duplicates and
malformed addresses use the actual TCP peer for audit and source limits. Check
the IP in audit before opening ingress, especially behind NAT.

The gateway and production server apply [source limits](https://nginx.org/en/docs/http/ngx_http_limit_req_module.html)
of 2 requests/s for registration, authorization and login, 10/s for tokens and
10/min for uploads, with bursts of 10, 30 and 5 respectively. Rust also limits
accounts with live sessions on registration and authorization, and signed-in employees
across all three upload endpoints. Token requests consume the client and account
allowances only after successful PKCE or refresh token validation. Exhaustion
returns 429. The app keeps limits in memory and resets them on restart.
Keep buffering and retries disabled, preserve authorization and MCP headers,
allow 101 MiB multipart bodies and keep the read timeout at least 300 s.
