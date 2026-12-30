# Contributing to Teamstead

Thanks for helping. Teamstead is early, so open an issue to discuss a change
before you spend time on a large pull request. Report security problems as
described in [SECURITY.md](SECURITY.md), never in a public issue.

## Setup

You need:

- the Rust toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml);
- Docker Compose;
- `psql`, `createdb` and `dropdb` (Postgres client tools) and `openssl`;
- Python 3.12 and [uv](https://docs.astral.sh/uv/), for the Python reference
  and drift checks (run `uv sync --locked`);
- Node 22 or later, for the MCP conformance check;
- rust-anything on `PATH`, for the replays and the drift check. Install the
  version CI uses, set as `RUST_ANYTHING_VERSION` in
  [.github/workflows/ci.yml](.github/workflows/ci.yml):
  `cargo install rust-anything --locked --version <version>`.

The app is in `rust/app`. `src/` is the frozen Python reference: do not change
it. To run the app locally, follow the quick start in [README.md](README.md).

## Checks a change must pass

CI runs these checks on GitHub-hosted Ubuntu runners for every pull request,
except the drift check, which runs only when a maintainer starts the workflow
by hand. Run them all before you open a pull request.

Database tests and replays truncate tables. Run them only on a disposable
Postgres in its own Compose project, never on a database you care about. The
replay tools accept only port 55439 or a port from 55440 to 55449. Set this up
in the repository root:

```sh
export COMPOSE_PROJECT_NAME=teamstead-test HR_ALLOW_TEST_TRUNCATE=1
export POSTGRES_PORT=55439 RECORDING_POSTGRES_PORT=55439
export DATABASE_URL=postgresql://hr_app:hr_app_dev_password@localhost:55439/hr_leave
export ADMIN_DATABASE_URL=postgresql://hr_admin:hr_admin_dev_password@localhost:55439/hr_leave
```

Then, from `rust/app`, while nothing listens on the port yet (the recording
test starts its own Postgres there):

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --features recording-isolation -- -D warnings
cargo test --locked
cargo test --locked --features recording-isolation --test recording
```

Back in the repository root, start, mark and migrate the test database, then
run the database tests and the replays:

```sh
docker compose up -d --wait postgres
docker compose exec -T postgres psql -X -v ON_ERROR_STOP=1 -U hr_admin -d hr_leave \
  -c "COMMENT ON DATABASE hr_leave IS 'hr-leave-disposable-test'"
cargo build --locked --manifest-path rust/app/Cargo.toml
rust/app/target/debug/teamstead migrate
sh rust/test-db.sh
npm ci --prefix rust/conformance --ignore-scripts
node rust/conformance/run.mjs
node tests/connect-page.mjs
sh rust/replay.sh
sh rust/replay.sh drift
docker compose down -v
```

- The comment marks the database as disposable. The test tools refuse an
  unmarked database; `sh rust/recording/db.sh check` shows whether it is
  marked.
- `rust/test-db.sh` runs the database tests on a fresh child database.
- `rust/conformance/run.mjs` checks the MCP endpoint with the official
  [MCP conformance suite](https://github.com/modelcontextprotocol/conformance).
  [expected-failures.yml](rust/conformance/expected-failures.yml) lists the
  checks that Teamstead is expected to fail, with the reasons. To see why a
  scenario fails, add `--scenario <name>`.
- `tests/connect-page.mjs` checks the connect guide (`site/connect.js`) in
  headless Chrome. Set `CHROME` if Chrome is not on `PATH`.
- `rust/replay.sh` runs all four replays: main (`rust/app-cases`), dev mode
  (`rust/devmode`), production settings (`rust/prodmode`) and jobs
  (`rust/jobs`). Every case must pass.
- `rust/replay.sh drift` compares the Rust app with the Python reference. The
  only differences allowed are those listed in `rust/approved-changes.txt`.
- The Python reference tests: see [README.md](README.md#python-reference).

If you change HTTP handling, OAuth, pages or `deploy/`, also build the image
with `docker buildx build -f rust/Dockerfile --load -t teamstead:dev .` and
run the smoke test in the [deployment guide](deploy/README.md).

## How behaviour is pinned

The recorded cases under `rust/app-cases`, `rust/devmode`, `rust/prodmode` and
`rust/jobs` define how Teamstead behaves. A pull request that changes the
result of a recorded case changes behaviour, even when every test passes.

Such a change needs a maintainer's approval first. The approval is written as
an ADR in [rust/DECISIONS.md](rust/DECISIONS.md), and each affected case is
listed in `rust/approved-changes.txt` with that ADR's number. Propose the
change in an issue before you change a recorded case.

A new dependency also needs approval before you add it (ADR-010 in
[rust/DECISIONS.md](rust/DECISIONS.md)). The image build checks the licence of
every crate in the binary against `rust/about.toml`. It fails on a licence that
file does not accept, or when a licence file that it clarifies changes. Review
the new licence before you update the file.

## Chat cards

`rust/app/src/mcp/cards.rs` decides what a card shows. The page that draws it is
built from `rust/app/card` into `rust/app/src/mcp/card.html`, which is checked
in, so the Rust build needs no Node. After a change in `rust/app/card`, run this
with Node 22 or later:

```sh
cd rust/app/card
npm ci --ignore-scripts
npm run build
```

CI builds the page again and fails when the files differ. The page's address in
the tool list ends with its checksum, so the replay then names four recorded
tool lists. Put the new checksum into them. This needs no new approval
(ADR-165).

## Style

- Repository text is in English: plain words, short sentences.
- Commit messages have an imperative subject line and a short body.
- Never put real personal data in code, tests, fixtures or docs. Use synthetic
  data only.

## Releasing

A version tag on main publishes a release.

1. Set `version` in `rust/app/Cargo.toml` to the release version without any
   `-rc.N` suffix, and merge that change.
2. Once CI has passed on main, tag that commit and push the tag:
   `git tag -a v0.1.0-rc.1 -m "Teamstead 0.1.0-rc.1"`, then
   `git push origin v0.1.0-rc.1`.
3. The [release workflow](.github/workflows/release.yml) checks that the tag is
   on main and matches the Cargo version. It pushes
   `ghcr.io/chengboonrong/teamstead:<version>` for linux/amd64 and linux/arm64.
   It then creates a GitHub release with the static musl binaries for both and
   their licence notices, `SHA256SUMS` and the image digest. A tag with a `-` suffix makes a
   prerelease and does not move `latest`. Each tag publishes once: the workflow
   refuses a tag whose release already exists.

The first push creates the image package as private. Make it public once in the
package settings on GitHub.

## Licence

Teamstead is licensed under the
[GNU Affero General Public License v3.0 only](LICENSE). By contributing, you
agree that your contribution is licensed under the same terms
(inbound = outbound).
