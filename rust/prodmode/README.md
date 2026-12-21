# Production-settings recording

The main recording runs with `SESSION_COOKIE_SECURE=false` and an empty `APP_BASE_URL`, so the
OAuth issuer is `TOKEN_ISSUER` there, and no case shows the `Secure` flag of the session cookie.
This recording runs the same server with production settings (ADR-025):

- `APP_BASE_URL=https://hr.example.test/portal//`: with its trailing slashes stripped, it is the
  OAuth issuer (`config.py` `public_issuer`): the metadata, the MCP challenge, the resources
  `/authorize` accepts, the Google redirect, the issuer and audience of access tokens. The
  links of MCP answers (`upload_url`, `download_url`) start with it. The inputs sign access
  tokens for it; one case shows a token for `TOKEN_ISSUER` refused.
- `SESSION_COOKIE_SECURE=true`: the cookie set by the Google sign-in carries `Secure`. The cookie
  logout clears does not: the original deletes it without the flag.
- `DEV_LOGIN_ENABLED=false`, as in production. The dev routes answer 403, but `GOOGLE_CLIENT_ID`
  alone already closes them; unit 3 tests the gate's combinations (ADR-025).

It uses the main recording's fixtures, canned Google replies and database (see
`../recording/README.md`). Cases are in `rust/app-cases/` under this folder. The server runs in
this folder; `.gitignore` keeps out what it leaves here.

Keep the opt-in and both database URLs exported from the [disposable project setup](../recording/README.md#disposable-postgres-and-replay).

```sh
.venv/bin/python -I rust/prodmode/make_inputs.py
(
frozen=$(mktemp)
trap 'rm "$frozen"' EXIT
.venv/bin/python -I rust/recording/freeze_traps.py rust/prodmode/inputs.jsonl > "$frozen"
rust-anything app record rust/prodmode --inputs "$frozen" --no-traps --ready "GET /health" \
  --effects http,smtp \
  --effect-response "POST /token=200 @../recording/google-token.json" \
  --effect-response "GET /oauth2/v3/certs=200 @../recording/google-jwks.json" \
  --db-reset "sh ../recording/db.sh reset" --db-dump "sh ../recording/db.sh dump" \
  --normalize timestamps \
  --normalize 'uuid4=\b[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\b' \
  --normalize 'allow=\b(?:GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS)(?:, (?:GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS))+\b' \
  --normalize 'httpdate=\b(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun), \d{2} (?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) \d{4} (?:\d{2}:\d{2}:\d{2}|\[\.\.\]) GMT\b' \
  --normalize 'secret=\b(?:ac|bs|cs|rt|dcr)_[A-Za-z0-9_-]{20,}' \
  --normalize 'jwt=\beyJ[A-Za-z0-9_-]+\.eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+' \
  --normalize 'oauthparam=(?:state|nonce)=[A-Za-z0-9_-]{43}' \
  --normalize 'parseerror=Parse error: (?:[^"\\]|\\.)*' \
  -- sh ../recording/env.sh env SESSION_COOKIE_SECURE=true 'APP_BASE_URL=https://hr.example.test/portal//' \
     DEV_LOGIN_ENABLED=false STORAGE_LOCAL_DIR=storage python -m hr_leave_mcp.main
rust-anything app replay rust/prodmode
)
```

A build replays with `--build "sh ../recording/env.sh env SESSION_COOKIE_SECURE=true
'APP_BASE_URL=https://hr.example.test/portal//' DEV_LOGIN_ENABLED=false STORAGE_LOCAL_DIR=storage
<binary>"`.
