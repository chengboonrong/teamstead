# Dev-mode recording

The dev login answers only while `GOOGLE_CLIENT_ID` is empty, so the main recording (Google
mode) reaches `/dev/authorize` and `/dev/login` only as a 403. This recording runs the same
server with `GOOGLE_CLIENT_ID` empty and records the persona pickers of `/login` and
`/authorize`, then both dev routes, success and failure (ADR-023). Cases are in
`rust/app-cases/` under this folder.

- `fixtures.sql`: the login states `/dev/authorize` consumes and a client whose name needs HTML
  escaping, the HR self-cancellation and malformed storage keys. Loaded after the shared fixtures by `db.sh reset fixtures.sql`.
- `make_inputs.py`: writes `inputs.jsonl` with the main recording's helpers.

The extra callback case exercises missing Google credentials. Submitting leave uses the
log-only notifier in this suite. Its pending leave also permits an oversized document
without changing the main recording’s later audit page.

It uses the recording database of `../recording/README.md`. The server runs in this folder;
`.gitignore` keeps out what it leaves here.

Keep the opt-in and both database URLs exported from the [disposable project setup](../recording/README.md#disposable-postgres-and-replay).

```sh
.venv/bin/python -I rust/devmode/make_inputs.py
(
frozen=$(mktemp)
trap 'rm "$frozen"' EXIT
.venv/bin/python -I rust/recording/freeze_traps.py rust/devmode/inputs.jsonl > "$frozen"
rust-anything app record rust/devmode --inputs "$frozen" --no-traps --ready "GET /health" \
  --db-reset "sh ../recording/db.sh reset fixtures.sql" --db-dump "sh ../recording/db.sh dump" \
  --normalize timestamps \
  --normalize 'uuid4=\b[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\b' \
  --normalize 'secret=\b(?:ac|bs|cs|rt|dcr)_[A-Za-z0-9_-]{20,}' \
  --normalize 'devstate=name="state" value="[A-Za-z0-9_-]{43}"' \
  -- sh ../recording/env.sh env GOOGLE_CLIENT_ID= STORAGE_LOCAL_DIR=storage python -m hr_leave_mcp.main
rust-anything app replay rust/devmode
)
```

`devstate` masks the random state in the `/authorize` picker's form. A build replays with
`--build "sh ../recording/env.sh env GOOGLE_CLIENT_ID= STORAGE_LOCAL_DIR=storage <binary>"`.
