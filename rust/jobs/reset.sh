#!/bin/sh
# Before every job case, in the case's folder: the recording database with the seed and fixtures,
# or empty when the case brings a `.empty-database` file; then a service-account key made for
# this case only, so no private key is ever stored in the repository.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
# Both paths use the same opt-in and in-session marker check before key creation.
action=reset
if [ -e .empty-database ]; then action=empty; fi
sh "$here/../recording/db.sh" "$action"
# genpkey writes PKCS#8 PEM. Its ASCII lines need only newline escapes in JSON.
pem=$(openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 2>/dev/null)
printf '%s\n' "$pem" | awk '
    BEGIN { printf "{\"client_email\":\"reconcile@recording.iam.gserviceaccount.test\",\"private_key\":\"" }
    { printf "%s\\n", $0 }
    END { print "\"}" }
' > service-account.json
