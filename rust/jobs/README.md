# Jobs recording

The `reconcile` and `seed` subcommands, recorded as a CLI (ADR-023). This folder is the
recording's repository root, so the cases are in `rust/jobs/rust/app-cases/`. It uses the
server recording's database. Follow [the disposable Postgres setup](../recording/README.md#disposable-postgres-and-replay)
to start and mark a new project before any test migration.

- `env.sh`: the job settings. It forces the recording database, since the app's settings
  default to the dev one, and drops standard error (log lines only; see the file).
- `reset.sh`: before every case, in the case's folder: the database with the seed and fixtures,
  or empty when the case brings `.empty-database`. OpenSSL makes a fresh service-account key
  for each case. No Python installation is needed to replay the Rust build.
- `replies/`: the Google token and Directory answers the recorder's HTTP sink gives.
- `make_inputs.py`: writes `inputs.jsonl`. Each reconcile case has its own Directory path;
  `REC_EXCHANGE_PATH` picks the token endpoint's path (the recorder refuses to store the value of
  a variable named like a secret, such as `GOOGLE_TOKEN_ENDPOINT`). The two transport errors
  use an unsupported URL scheme so the failed request never leaves the process. The Directory
  failure still exchanges a token with the sink first.

From the repository root, use `sh rust/replay.sh` for all four suites after building the
debug binary and starting it once to migrate the disposable database. Keep
`HR_ALLOW_TEST_TRUNCATE=1`, `RECORDING_POSTGRES_PORT` and both database URLs exported.
Both paths in `reset.sh` check the `hr-leave-disposable-test` comment on the actual
Postgres connection before loading data or generating a key. For `rust-anything app drift`, install the
reference app with `uv sync --locked` and run `sh rust/replay.sh drift`. Only the drift check
creates the Python job adapter named by the frozen manifest, in a temporary copy.

Historical: the cases were recorded against the Python service with the command below. Its
`original.sh` is the Python job adapter that the `drift` branch of `rust/replay.sh` writes into a
temporary copy of this folder. Create it the same way in a scratch copy before re-recording. To
check the Rust build, use the replay and drift commands above.

```sh
.venv/bin/python -I rust/jobs/make_inputs.py
rust-anything app record rust/jobs --inputs rust/jobs/inputs.jsonl --no-traps \
  --effect-response "POST /token=200 @replies/token.json" \
  --effect-response "POST /token-rejected=401" \
  --effect-response "POST /token-empty=200 {}" \
  --effect-response "GET /all-active/users=200 @replies/all-active.json" \
  --effect-response "GET /deactivations/users=200 @replies/deactivations.json" \
  --effect-response "GET /paging/users?*rec-page-2*=200 @replies/paging-2.json" \
  --effect-response "GET /paging/users=200 @replies/paging-1.json" \
  --effect-response "GET /partial/users?*rec-partial-2*=200 @replies/partial-2.json" \
  --effect-response "GET /partial/users=200 @replies/partial-1.json" \
  --effect-response "GET /last-hr-admin/users=200 @replies/last-hr-admin.json" \
  --effect-response "GET /empty/users=200 @replies/empty.json" \
  --effect-response "GET /error/users=500" \
  --db-reset "sh reset.sh" --db-dump "sh ../recording/db.sh dump" \
  --normalize timestamps \
  --normalize 'uuid4=\b[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\b' \
  --normalize 'jwt=\beyJ[A-Za-z0-9_-]+\.eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+' \
  -- sh env.sh sh original.sh
```

`--no-traps`: generated arguments could start `reconcile` without `--once`, which never ends.
`reconcile-interval-not-a-number` is the one case without `--once`: argparse stops it before the
loop (exit 2).
Reconcile reads no manager data, so there is no manager-change case.
