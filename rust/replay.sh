#!/bin/sh
# From the repository root with a migrated, disposable database and a debug build.
set -eu
if [ "${1:-replay}" = drift ]; then
  export PATH="$PWD/.venv/bin:$PATH"
fi
if ! version=$(rust-anything --version 2>&1) ||
   ! printf '%s\n' "$version" | grep -Eq '^rust-anything 6\.[1-9][0-9]*\.(0|[1-9][0-9]*)$'; then
  echo "Replay and drift require rust-anything 6.1.0 or later 6.x on PATH. Found: $version" >&2
  exit 1
fi

: "${RECORDING_POSTGRES_PORT:?Set the disposable Postgres port}"
# Fail before starting a server or copying a drift workspace. Never mark an existing DB.
sh rust/recording/db.sh check
bin="$PWD/rust/app/target/debug/teamstead"
jobs=rust/jobs
case "${1:-replay}" in
  replay) check=replay ;;
  drift)
    check=drift
    # The frozen CLI manifest calls "sh original.sh". Only drift needs that
    # adapter. Supply it in a scratch copy, outside the app and the recording.
    scratch=$(mktemp -d)
    trap 'rm -rf "$scratch"' EXIT
    jobs=$scratch/jobs
    cp -R rust/jobs "$jobs"
    ln -s "$PWD/rust/recording" "$scratch/recording"
    cat > "$jobs/original.sh" <<'PYTHON_JOBS'
case "$1" in
  reconcile) shift; exec python -m hr_leave_mcp.reconcile_job "$@" ;;
  seed) shift; exec python -m hr_leave_mcp.seed "$@" ;;
  *) exit 2 ;;
esac
PYTHON_JOBS
    ;;
  *) echo "usage: sh rust/replay.sh [replay|drift] [main|devmode|prodmode|jobs]..." >&2; exit 2 ;;
esac
# Suite names after the mode run only those suites, so CI can run them in parallel jobs.
[ $# -eq 0 ] || shift
suites=${*:-main devmode prodmode jobs}
for suite in $suites; do
  case "$suite" in
    main|devmode|prodmode|jobs) ;;
    *) echo "usage: sh rust/replay.sh [replay|drift] [main|devmode|prodmode|jobs]..." >&2; exit 2 ;;
  esac
done
selected() {
  case " $suites " in *" $1 "*) ;; *) return 1 ;; esac
}

run_suite() {
  if [ "$check" = replay ]; then
    rust-anything app replay "$@"
  else
    # Approvals use a stable suite path even when jobs runs in a scratch copy.
    suite=$1
    if [ "$suite" = "$jobs" ]; then suite=rust/jobs; fi
    .venv/bin/python -I rust/check-drift.py "$suite" "$@"
  fi
}

if selected main; then
  run_suite . --build "sh rust/recording/env.sh '$bin'"
fi
if selected devmode; then
  run_suite rust/devmode \
    --build "sh ../recording/env.sh env GOOGLE_CLIENT_ID= STORAGE_LOCAL_DIR=storage '$bin'"
fi
if selected prodmode; then
  run_suite rust/prodmode \
    --build "sh ../recording/env.sh env SESSION_COOKIE_SECURE=true APP_BASE_URL=https://hr.example.test/portal// DEV_LOGIN_ENABLED=false STORAGE_LOCAL_DIR=storage '$bin'"
fi
if selected jobs; then
  run_suite "$jobs" --build "sh env.sh '$bin'"
fi
