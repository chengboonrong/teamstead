# Synthetic MCP evaluations

Compare Teamstead's MCP instructions and input schemas against a local Rust
server. The default pair compares `pre-adr147` (the contract at `2ec935d`) with
`baseline` (the unmodified [instructions](../../rust/app/src/mcp/initialize.json)
and [tools](../../rust/app/src/mcp/tools.json) in the binary you build).
The suite borrows the practice of comparing prompt changes with objective checks
and shuffled, anonymous reviews from [Harness²](https://github.com/google-research/harness2).

## Prerequisites

Use synthetic data only. Run from the repository root with Rust, uv, and Docker
Compose installed and Docker running. Unset `PGHOSTADDR` and `PGSERVICE` so
Postgres connections stay on loopback. Rebuild after changing either JSON file.

```sh
uv sync --locked
cargo build --locked --manifest-path rust/app/Cargo.toml
```

## Offline checks

```sh
.venv/bin/python evals/mcp/harness.py --variants pre-adr147 baseline --check-only
```

The harness starts a disposable Postgres project, refuses a database that
already holds tables, marks the new one, and runs `teamstead migrate`, `seed`,
and `serve`. A local proxy supplies a synthetic
employee or manager token and applies the variant to `initialize` and
`tools/list`. Tool calls go to the Rust server. The checks cover the eleven-tool
contract, character limits, proxy responses, and each scenario's setup. The
harness checks the database marker before each reset and verifies that setup
leaves no balance discrepancies. This mode makes no model calls.

## Live comparison

Live probes require an authenticated Claude CLI. They send synthetic prompts
and tool outputs to Anthropic and incur API costs.

```sh
.venv/bin/python evals/mcp/harness.py \
  --variants pre-adr147 baseline \
  --model haiku \
  --out-dir .eval-runs/latest
```

To probe two scenarios with Sonnet, run

```sh
.venv/bin/python evals/mcp/harness.py \
  --variants pre-adr147 baseline \
  --scenarios emp_relative_date_myt emp_status_filter_no_guess_error \
  --model sonnet
```

Identical contracts stop the run before any model calls unless you pass
`--allow-identical`. A failed scenario sets exit status 1 after reporting results.
Use `--no-fail` to report failed scenarios without failing the command.

With `--out-dir`, `results.json` includes full replies, tool arguments, HTTP
statuses, error flags, latencies, and up to 400 characters of text per tool
call. For comparisons, review `blind-review.md` before opening
`blind-review.key.json`. Keep these files under the ignored `.eval-runs/` directory.

When evaluating a new variant, check both the objective results and blind
reviews before adopting edits. Follow the [recording approval process](../../CONTRIBUTING.md)
before updating fixtures, then run `cargo test --locked --manifest-path rust/app/Cargo.toml`
and `sh rust/replay.sh`.
