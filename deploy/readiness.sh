#!/usr/bin/env bash
# Run from a client network. Never follow redirects to sign-in or print credentials.
set -euo pipefail
base="https://${PUBLIC_HOST:?set the public DNS name}"
resource="$base/mcp/employee"
probe() {
    curl -q --silent --show-error --proto '=https' --max-time 8 "$@"
}
trap 'echo "Readiness failed at line $LINENO" >&2' ERR

probe -f "$base/health" | jq -e '.status == "ok"' >/dev/null
probe -f "$base/.well-known/oauth-protected-resource/mcp/employee" |
    jq -e --arg url "$resource" --arg issuer "$base" \
        '.resource == $url and (.authorization_servers | index($issuer) != null)' >/dev/null
probe -f "$base/.well-known/oauth-authorization-server" |
    jq -e --arg issuer "$base" \
        '.issuer == $issuer and .token_endpoint == ($issuer + "/token") and
        (.code_challenge_methods_supported | index("S256") != null)' >/dev/null

# The unauthenticated POST also exercises the database-backed audit gate.
challenge=$(probe -X POST -D - -o /dev/null "$resource" | tr -d '\r')
grep -Eq '^HTTP/[^ ]+ 401( |$)' <<<"$challenge"
grep -Fiq "www-authenticate: Bearer resource_metadata=\"$base/.well-known/oauth-protected-resource\"" <<<"$challenge"
test "$(probe -X POST -o /dev/null -w '%{http_code}' -H 'Origin: https://invalid.example' "$resource")" = 403
test "$(probe -X POST -o /dev/null -w '%{http_code}' -H 'Origin;' "$resource")" = 403
test "$(probe -X POST -o /dev/null -w '%{http_code}' -H "Origin: $base" -H "Origin: $base" "$resource")" = 403
echo "Ready — health, discovery, bearer challenge and Origin policy passed"
