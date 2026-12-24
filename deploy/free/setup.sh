#!/usr/bin/env bash
# Runs a Teamstead release on your own computer as a free trial with made-up people and data:
# real Google sign-in, mail through Resend and a public HTTPS address from Tailscale Funnel.
# README.md has the steps around it. The operator steps are the commands in ../OPERATIONS.md, run
# as written. Everything this script writes goes to ~/teamstead-free.
#
#   address        sign in to Tailscale and get the public address
#   secrets        type in the Google and mail credentials, in your own terminal
#   up             start or update the site, open it to the internet and check it from there
#   enrol ID...    link employees to their Google accounts
#   roster FILE    load a payroll roster and print its ID
#   chatgpt URL    allow a ChatGPT connector, given its callback URL
#   remove         delete the site with all of its data
set -euo pipefail; umask 077
die() { echo "STOP: $*" >&2; exit 1; }
here=$PWD; deploy=$(cd "$(dirname "$0")/.." && pwd); dir=${TRIAL_DIR:-$HOME/teamstead-free}; project=${TRIAL_PROJECT:-teamstead-free}
usage() { sed -n '7,13s/^# \{0,1\}//p' "$deploy/free/setup.sh"; exit 2; }
[ $# -gt 0 ] || usage
mkdir -p "$dir/tls"; cd "$dir"
need() { local f; for f in "$@"; do [ -s "$f" ] || die "$dir/$f is missing. See the steps in deploy/free/README.md."; done; }
tools() {
  local t; for t in docker git jq openssl curl; do command -v $t >/dev/null || die "$t is not installed"; done
  docker info >/dev/null 2>&1 || die "Docker is not running"
  jq -en --arg v "$(docker compose version --short)" '($v | ltrimstr("v") | [scan("[0-9]+") | tonumber])[:3] >= [2, 24, 4]' >/dev/null || die "Docker Compose 2.24.4 or newer is needed"
}
# Compose checks every setting on every call, so one that does not exist yet gets a stand-in.
load() {
  local v; for v in TEAMSTEAD_IMAGE PUBLIC_HOST POSTGRES_PASSWORD HR_APP_PASSWORD TOKEN_SECRET SMTP_PASSWORD \
    GOOGLE_WORKSPACE_DOMAIN GOOGLE_CLIENT_ID GOOGLE_CLIENT_SECRET GOOGLE_DIRECTORY_DELEGATED_ADMIN; do export "$v=not-set-yet"; done
  export TRIAL_DIR=$dir TLS_DIR=$dir/tls DIRECTORY_KEY_FILE=$dir/directory.json FUNNEL_IP=${FUNNEL_IP:-172.30.247.253} TIME_ZONE=UTC
  export OAUTH_CLIENTS='[]'; [ ! -s clients.json ] || OAUTH_CLIENTS=$(jq -c . clients.json)
  set -a; for v in address.env secrets.env directory.env generated.env release.env company.env; do [ ! -s $v ] || . "./$v"; done; set +a
  export SMTP_HOST=smtp.resend.com SMTP_PORT=587 SMTP_USERNAME=resend SMTP_FROM_EMAIL=teamstead@$GOOGLE_WORKSPACE_DOMAIN
}
teamstead_compose() { docker compose -p "$project" -f "$deploy/compose.yaml" -f "$deploy/free/compose.yaml" ${TRIAL_OVERLAY:+-f "$TRIAL_OVERLAY"} "$@"; }
ts() { teamstead_compose exec -T funnel tailscale --socket=/tmp/tailscaled.sock "$@"; }
db() { teamstead_compose exec -T postgres psql -X -qAt -v ON_ERROR_STOP=1 -U hr_admin -d teamstead -c "$1"; }
# A run that was cut off leaves its container behind, which holds the fixed address and the volume.
drop_runs() { local old; old=$(docker ps -aq --filter "label=com.docker.compose.project=$project" --filter label=com.docker.compose.oneoff=True); [ -z "$old" ] || docker rm -f $old >/dev/null; }
# Starts Tailscale and prints the site's public name.
funnel_name() {
  local name; drop_runs; teamstead_compose up -d funnel >&2
  for _ in $(seq 30); do
    name=$(ts status --json 2>/dev/null | jq -r 'select(.BackendState == "Running").Self.DNSName | rtrimstr(".")' || true)
    [ -z "$name" ] || { echo "$name"; return; }; sleep 2
  done
  die "Tailscale is not signed in. Run the address command."
}
# Runs the first shell block under a heading of ../OPERATIONS.md.
runbook() {
  local b; b=$(awk -v h="## $1" '$0 == h { f = 1; next } /^## / { f = 0 } f && /^```sh$/ { p = 1; next } p && /^```$/ { exit } p' "$deploy/OPERATIONS.md")
  [ -n "$b" ] || die "no command under '$1' in OPERATIONS.md"; eval "$b"
}
insert_one() { local out; out=$(runbook "$1" 2>&1) || true; grep -qx 'INSERT 0 1' <<<"$out" || die "'$1' did not insert exactly one row: $out"; }
# Google's ID for an employee's account, from the list you saved.
google_id() {
  need google-users.json; jq -er --arg e "$1@$GOOGLE_WORKSPACE_DOMAIN" '.users[] | select(.primaryEmail == $e).id | select(test("^[0-9]+$"))' google-users.json 2>/dev/null ||
    die "google-users.json has no ID for $1@$GOOGLE_WORKSPACE_DOMAIN. Check that list, and the domain you gave to secrets."
}
enrol() {
  local id found; for id in "$@"; do
    EMPLOYEE_ID=$id CHANGE_TICKET=FREE-TRIAL GOOGLE_SUBJECT=$(google_id "$id")
    found=$(db "SELECT coalesce(g.subject, 'none') FROM employees e LEFT JOIN employee_google_identities g ON g.employee_id = e.id WHERE e.id = '$id' AND lower(e.work_email) = '$id@$GOOGLE_WORKSPACE_DOMAIN'") || die "the site is not running. Run up first."
    [ -n "$found" ] || die "no employee $id has the address $id@$GOOGLE_WORKSPACE_DOMAIN yet. Create or correct it in the admin site first."
    [ "$found" = "$GOOGLE_SUBJECT" ] || insert_one "Enrol Google identities"
    echo "$id can sign in as $id@$GOOGLE_WORKSPACE_DOMAIN"
  done
}
# True when the site answers on every public address. This computer may be in the same tailnet,
# where the name leads to a private address instead.
public() {
  ips=$(curl -fsS --max-time 8 -H 'accept: application/dns-json' "https://1.1.1.1/dns-query?name=$PUBLIC_HOST&type=A" | jq -r '.Answer[]? | select(.type == 1).data') && [ -n "$ips" ] || return 1
  for IP in $ips; do curl -fs --max-time 8 -o /dev/null --resolve "$PUBLIC_HOST:443:$IP" "https://$PUBLIC_HOST/health" || return 1; done
}
case "$1" in
  address)
    tools; load; echo "Open each link that appears below and follow it. This waits until you have."
    # The image's own start command gives up after a minute without a sign-in, so sign in first.
    # The funnel command offers to turn HTTPS and Funnel on for your account. The container then
    # uses serve.json instead.
    drop_runs; teamstead_compose stop funnel; teamstead_compose run --rm --no-deps --entrypoint sh funnel -c '
      tailscaled --tun=userspace-networking --statedir=/var/lib/tailscale --socket=/tmp/tailscaled.sock 2>/dev/null &
      ts() { tailscale --socket=/tmp/tailscaled.sock "$@"; }
      ts up --accept-dns=false --hostname="$TS_HOSTNAME" && ts funnel --bg --tcp 443 tcp://localhost:443 && ts funnel reset'
    name=$(funnel_name); echo "PUBLIC_HOST=$name" > address.env
    printf '%s\n' "Site:                $name" "Google redirect URI: https://$name/oauth/google/callback" "MCP server URL:      https://$name/mcp/employee" ;;
  secrets)
    [ -t 0 ] || die "run this yourself in a terminal"; need address.env; . ./address.env
    trap 'stty echo; rm -f secrets.tmp' EXIT; rm -f secrets.tmp
    ask() { # variable, question, "hidden" to turn the echo off before the question appears
      local v; [ "${3:-}" != hidden ] || stty -echo
      while :; do
        read -r -p "$2: " v || die "cancelled, nothing is saved"
        [ "${3:-}" != hidden ] || echo
        [[ $v =~ ^[A-Za-z0-9._-]+$ ]] && break; echo "Empty, or an unexpected character. Try again."
      done
      stty echo; printf '%s=%s\n' "$1" "$v" >> secrets.tmp
    }
    ask GOOGLE_WORKSPACE_DOMAIN "Your domain, in lower case"; ask GOOGLE_CLIENT_ID "Google client ID"
    ask GOOGLE_CLIENT_SECRET "Google client secret (hidden)" hidden; ask SMTP_PASSWORD "Resend API key (hidden)" hidden
    . ./secrets.tmp; callback=https://$PUBLIC_HOST/oauth/google/callback
    # Ask both services now, while the pages with the secrets are still open.
    error=$(printf %s "$GOOGLE_CLIENT_SECRET" | curl -sS --max-time 20 --data-urlencode client_secret@- --data-urlencode "client_id=$GOOGLE_CLIENT_ID" --data-urlencode "redirect_uri=$callback" \
      -d grant_type=authorization_code -d code=check https://oauth2.googleapis.com/token | jq -r .error)
    [ "$error" = invalid_grant ] || die "Google does not accept the client ID and secret ($error). Nothing is saved, so run this again."
    page=$(curl -sS --max-time 20 -o /dev/null -w '%{redirect_url}' -G --data-urlencode "client_id=$GOOGLE_CLIENT_ID" --data-urlencode "redirect_uri=$callback" -d response_type=code -d scope=openid https://accounts.google.com/o/oauth2/v2/auth)
    [[ $page != */oauth/error* ]] || die "Google does not know the redirect URI $callback. Add it to the client, then run this again."
    printf 'user = "resend:%s"\n' "$SMTP_PASSWORD" | curl -sS --max-time 20 -K - --ssl-reqd smtp://smtp.resend.com:587 >/dev/null || die "Resend does not accept the API key. Nothing is saved, so run this again."
    mv secrets.tmp secrets.env; echo "Google and Resend accept them. Saved to $dir/secrets.env" ;;
  up)
    tools; need address.env secrets.env; image=${TEAMSTEAD_IMAGE:-}
    if [ -z "$image" ]; then
      tag=$(git -C "$deploy" describe --tags --exact-match 2>/dev/null) || die "check out a release first, for example: git checkout v0.1.0"
      docker pull -q "ghcr.io/chengboonrong/teamstead:${tag#v}" >/dev/null; image=$(docker image inspect --format '{{index .RepoDigests 0}}' "ghcr.io/chengboonrong/teamstead:${tag#v}")
    fi
    zone=${TIME_ZONE:-$(readlink /etc/localtime | sed -n 's#.*/zoneinfo/##p' || true)}; printf 'TEAMSTEAD_IMAGE=%s\nTIME_ZONE=%s\n' "$image" "${zone:-UTC}" > release.env
    [ -s generated.env ] || { for v in POSTGRES_PASSWORD HR_APP_PASSWORD TOKEN_SECRET; do echo "$v=$(openssl rand -hex 32)"; done > generated.tmp; mv generated.tmp generated.env; }
    [ -s clients.json ] || cat > clients.json <<'JSON'
[{"client_id": "https://claude.ai/oauth/claude-code-client-metadata", "name": "Claude Code", "redirect_uris": ["http://localhost/callback", "http://127.0.0.1/callback"]},
 {"client_id": "claude-connector", "name": "Claude", "redirect_uris": ["https://claude.ai/api/mcp/auth_callback"]}]
JSON
    # The shipped gateway configuration, told to take the client's address from Funnel.
    awk -v ip="${FUNNEL_IP:-172.30.247.253}" '$0 == "    listen 443 ssl;" { print "    listen 443 ssl proxy_protocol;\n    set_real_ip_from " ip ";\n    real_ip_header proxy_protocol;"; n++; next }
      { print } END { exit n != 1 }' "$deploy/nginx.conf.template" > nginx.conf.template || die "nginx.conf.template has changed"
    load; teamstead_compose config -q; echo "Starting $image, time zone $TIME_ZONE"
    name=$(funnel_name); [ "$name" = "$PUBLIC_HOST" ] || die "the public address is now $name. Run the address command, then change the redirect URI at Google."
    ts cert --cert-file /tls/fullchain.pem --key-file /tls/privkey.pem --min-validity 840h "$PUBLIC_HOST"
    teamstead_compose up -d --wait postgres; teamstead_compose up -d app
    db "INSERT INTO oauth_clients (client_id, client_name, redirect_uris, registration_type)
        VALUES ('claude-connector', 'Claude', ARRAY['https://claude.ai/api/mcp/auth_callback'], 'STATIC') ON CONFLICT DO NOTHING"
    # A new gateway each time, so that it reads a changed configuration or certificate.
    services=gateway; [ ! -s directory.json ] || services="gateway reconcile"
    teamstead_compose up -d --wait --force-recreate $services
    echo "Waiting for the public address. The first time this can take 15 minutes."
    export IP; until public; do [ $SECONDS -lt 480 ] || die "the public address does not answer yet. Run this again in a few minutes."; sleep 10; done
    curl() { command curl "$@" --resolve "$PUBLIC_HOST:443:$IP"; }; export -f curl
    for IP in $ips; do ready=$(bash "$deploy/readiness.sh") || die "the site did not pass the check on $IP"; echo "$ready ($IP)"; done; unset -f curl
    google_id demo-hr1 >/dev/null # Stops at a mistyped domain, before the first admin gets an address in it.
    if [ "$(db 'SELECT count(*) FROM employees')" = 0 ]; then
      ADMIN_ID=demo-hr1 ADMIN_EMAIL=demo-hr1@$GOOGLE_WORKSPACE_DOMAIN ADMIN_NAME="Hana Rahim" CHANGE_TICKET=FREE-TRIAL
      insert_one "First admin"
    fi
    enrol demo-hr1
    echo "Open https://$PUBLIC_HOST/admin and sign in as demo-hr1@$GOOGLE_WORKSPACE_DOMAIN. Keep this computer on and awake while you use the site." ;;
  enrol) shift; [ $# -gt 0 ] || die "give the employee IDs"; need release.env; load; enrol "$@" ;;
  roster)
    need release.env; load; ROSTER_CSV=${2:?give the roster CSV}; [ "${ROSTER_CSV#/}" != "$ROSTER_CSV" ] || ROSTER_CSV=$here/$ROSTER_CSV
    runbook "Load a payroll roster" ;;
  chatgpt)
    need clients.json release.env; id=${2:-}; id=${id##*/}; [[ $id =~ ^[A-Za-z0-9_-]+$ ]] || die "give the connector's callback URL, https://chatgpt.com/connector/oauth/..."
    client=https://chatgpt.com/oauth/$id/client.json; uris=$(curl -fsS --max-time 20 "$client" | jq -ce '.redirect_uris | select(length > 0 and all(startswith("https://chatgpt.com/")))') || die "no client document at $client"
    jq --arg id "$client" --argjson uris "$uris" 'map(select(.client_id != $id)) + [{client_id: $id, name: "ChatGPT", redirect_uris: $uris}]' clients.json > clients.tmp; mv clients.tmp clients.json
    load; teamstead_compose up -d --force-recreate app; echo "ChatGPT may connect with $uris" ;;
  remove)
    load; read -r -p "This deletes the trial site and all of its data. Type yes: " a; [ "$a" = yes ] || die "nothing changed"
    ts logout 2>/dev/null || true; drop_runs; teamstead_compose down -v; rm -rf tls address.env generated.env release.env clients.json nginx.conf.template
    echo "Removed. Now delete the keys at Google and Resend, and the folder $dir, which still has them." ;;
  *) usage ;;
esac
