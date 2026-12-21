#!/bin/sh
# The recording database (ADR-016). `reset` runs before every server start: the seed, the
# fixtures, then any extra SQL files it is given (the dev-mode fixtures, ADR-023). `empty` leaves
# every table empty, for a job case that needs that (ADR-023). `dump` runs after every request
# and prints what that request changed, table rows and private files, as diff lines (- before,
# + after). They run in the server's working directory.
set -eu
here=$(cd "$(dirname "$0")" && pwd -P)
# Only disposable databases are valid targets for TRUNCATE.
port=${RECORDING_POSTGRES_PORT:?Set the disposable Postgres port}
case "$port" in
  55439|5544[0-9]) ;;
  *) echo "Unknown recording database port" >&2; exit 2 ;;
esac
admin=postgresql://hr_admin:hr_admin_dev_password@localhost:$port/hr_leave

# One psql session checks its own database before running any supplied files.
guarded_psql() {
  if [ "${HR_ALLOW_TEST_TRUNCATE:-}" != 1 ] || [ "${PGHOSTADDR+x}${PGSERVICE+x}" ]; then
    echo "Refusing test database access. Set HR_ALLOW_TEST_TRUNCATE=1 and unset PGHOSTADDR and PGSERVICE." >&2
    exit 4
  fi
  psql "$admin" -X -q -v ON_ERROR_STOP=1 -f "$here/../app/src/disposable.sql" "$@"
}

state() {
  psql "$admin" -X -q -v ON_ERROR_STOP=1 -f "$here/dump.sql"
  if [ -d rust/recording/storage ]; then
    find rust/recording/storage -type f | LC_ALL=C sort | while read -r f; do
      printf 'file,%s,%s\n' "${f#rust/recording/storage/}" "$(shasum -a 256 < "$f" | cut -c1-64)"
    done
  fi
}

case "${1:-}" in
  port) echo "$port" ;;
  check) guarded_psql ;;
  reset)
    shift
    guarded_psql -f "$here/empty.sql" -f "$here/seed.sql" -f "$here/fixtures.sql"
    for extra; do guarded_psql -f "$extra"; done
    state > .recording-state ;;
  empty)
    guarded_psql -f "$here/empty.sql"
    state > .recording-state ;;
  dump)
    state > .recording-state.new
    diff -U0 .recording-state .recording-state.new | grep -E '^[-+]' | grep -vE '^(---|\+\+\+) ' || true
    mv .recording-state.new .recording-state ;;
  *)
    echo "usage: db.sh port | check | reset [extra.sql...] | empty | dump" >&2
    exit 2 ;;
esac
