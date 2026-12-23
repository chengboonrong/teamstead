#!/usr/bin/env bash
# Runs setup.sh from address to remove without Tailscale, Google or mail: synthetic secrets, an
# internal network and a stand-in `tailscale`.
# usage: test.sh IMAGE, for example a locally built teamstead:rehearsal
set -euo pipefail; umask 077
export TEAMSTEAD_IMAGE=${1:?give the application image}
here=$(cd "$(dirname "$0")" && pwd); work=$(mktemp -d /tmp/teamstead-free.XXXXXX); cd "$work"
host=teamstead.example.test client=right-$(openssl rand -hex 16) mail=right-$(openssl rand -hex 16)
export TRIAL_PROJECT="teamstead-freetest-$(openssl rand -hex 3)" TRIAL_DIR="$work/state" TRIAL_OVERLAY="$work/test.yaml" TIME_ZONE=Asia/Kuala_Lumpur
# Its own network, so that it can run next to a real trial.
n="10.$((RANDOM % 256)).$((RANDOM % 256))"; export NETWORK_SUBNET="$n.0/24" NETWORK_IP_RANGE="$n.0/25" NETWORK_GATEWAY_IP="$n.254" FUNNEL_IP="$n.253"
mkdir bin log stub cert state
container() { docker ps -aq --filter "label=com.docker.compose.project=$TRIAL_PROJECT" ${1:+--filter "label=com.docker.compose.service=$1"}; }
running() { docker ps --filter "label=com.docker.compose.project=$TRIAL_PROJECT" --format '{{.Label "com.docker.compose.service"}}' | sort | xargs; }
cleanup() {
    left=$(container); [ -z "$left" ] || docker rm -f $left >/dev/null
    docker volume rm -f "${TRIAL_PROJECT}_database" "${TRIAL_PROJECT}_files" "${TRIAL_PROJECT}_funnel" >/dev/null 2>&1 || true
    docker network rm "${TRIAL_PROJECT}_default" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT

# Tailscale: the real image needs an account. The gateway's image has curl, which plays the Funnel.
printf '#!/bin/sh\nexec sleep 60\n' > stub/tailscaled
cat > stub/tailscale <<'SH'
#!/bin/sh
shift; echo "$*" >> /log/calls
case "$1" in
  up) echo "To authenticate, visit: https://login.example.test/a/1"; touch /var/lib/tailscale/in ;;
  status) if [ -e /var/lib/tailscale/in ]; then echo '{"BackendState":"Running","Self":{"DNSName":"teamstead.example.test."}}'; else echo '{"BackendState":"NeedsLogin"}'; fi ;;
  cert) cp /cert/cert.pem "$3"; cp /cert/key.pem "$5" ;;
esac
SH
chmod 755 stub/*
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/CN=$host" -addext basicConstraints=critical,CA:TRUE -addext "subjectAltName=DNS:$host" -keyout cert/key.pem -out cert/cert.pem 2>/dev/null
cat > test.yaml <<YAML
networks: { default: { internal: true } }
services:
  funnel:
    image: "$(sed -n 's/^    image: \(nginx:.*\)/\1/p' "$here/../compose.yaml")"
    entrypoint: ["sleep", "3600"]
    volumes: ["$work/stub/tailscale:/usr/local/bin/tailscale:ro", "$work/stub/tailscaled:/usr/local/bin/tailscaled:ro", "$work/cert:/cert:ro", "$work/log:/log"]
YAML
# Types the answers into the secrets command, each one after its question.
cat > answer.py <<'PY'
import os, pty, sys
pid, fd = pty.fork()
if pid == 0: os.execvp('bash', ['bash', sys.argv[1], 'secrets'])
def read():
    try: return os.read(fd, 1024)
    except OSError: return b''
for answer in sys.argv[2:]:
    seen = b''
    while not seen.endswith(b': '): seen += read() or sys.exit('no question')
    os.write(1, seen); os.write(fd, answer.encode() + b'\n')
while more := read(): os.write(1, more)
sys.exit(os.waitpid(pid, 0)[1] >> 8)
PY
# The internet: Google and Resend's answers to the secrets command, public DNS, ChatGPT's client
# document, and the site through the Funnel container.
cat > bin/curl <<SH
#!/usr/bin/env bash
[ -z "\${BREAK:-}" ] || case "\$*" in *"\$BREAK"*) exit 22 ;; esac
case "\$*" in
  *"https://oauth2.googleapis.com/token") [ "\$(cat)" = $client ] && echo '{"error":"invalid_grant"}' || echo '{"error":"invalid_client"}'; exit ;;
  *"redirect_uri=https://$host/oauth/google/callback "*"https://accounts.google.com/o/oauth2/v2/auth") echo https://accounts.google.com/v3/signin/identifier; exit ;;
  *"smtp://smtp.resend.com:587") [ "\$(cat)" = 'user = "resend:$mail"' ]; exit ;;
  *"https://1.1.1.1/dns-query?name=$host&type=A"*) echo '{"Answer":[{"type":5,"data":"alias."},{"type":1,"data":"$NETWORK_GATEWAY_IP"}]}'; exit ;;
  *"https://chatgpt.com/oauth/abc123/client.json"*) echo '{"redirect_uris":["https://chatgpt.com/connector/oauth/abc123"]}'; exit ;;
  *"https://chatgpt.com/"*) exit 22 ;;
  *"https://$host"*) exec docker exec -i "\$(docker ps -q --filter label=com.docker.compose.project=$TRIAL_PROJECT --filter label=com.docker.compose.service=funnel)" curl "\$@" --cacert /tls/fullchain.pem --haproxy-protocol --haproxy-clientip 203.0.113.9 ;;
esac
exec $(command -v curl) "\$@"
SH
chmod +x bin/curl; export PATH="$work/bin:$PATH"

setup() { echo "== setup.sh $*"; bash "$here/setup.sh" "$@" > out 2>&1 && code=0 || code=$?; tail -6 out | cut -c1-230; return $code; }
db() { docker exec "$(container postgres)" psql -XqAt -U hr_admin -d teamstead -c "$1"; }
fail=0; check() { if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: got '$2', want '$3'"; fail=1; fi; }
last() { tail -1 out; }

setup address; docker compose -p "$TRIAL_PROJECT" stop 2>/dev/null
# What a sign-in that was cut off leaves behind.
cut_off() { docker run -d --label "com.docker.compose.project=$TRIAL_PROJECT" --label com.docker.compose.oneoff=True --network "${TRIAL_PROJECT}_default" --ip "$FUNNEL_IP" \
    --entrypoint sleep "$(sed -n 's/^    image: "\(.*\)"/\1/p' test.yaml)" 3600 >/dev/null; }
cut_off; setup address; check "the address is saved" "$(cat state/address.env)" "PUBLIC_HOST=$host"
check "only Tailscale runs before up" "$(running)" funnel
setup up || true; check "up needs the secrets" "$(last)" "STOP: $work/state/secrets.env is missing. See the steps in deploy/free/README.md."
domain=example.test; secrets() { python3 answer.py "$here/setup.sh" "$domain" synthetic.apps.googleusercontent.com "$@" > out 2>&1 || true; tr -d '\r' < out > seen; mv seen out; }
secrets wrong-one $mail; check "secrets refuses a wrong client secret" "$(last) $(ls state | xargs)" "STOP: Google does not accept the client ID and secret (invalid_client). Nothing is saved, so run this again. address.env tls"
secrets "not possible" $client wrong-one; check "secrets refuses a wrong API key" "$(last) $(ls state | xargs)" "STOP: Resend does not accept the API key. Nothing is saved, so run this again. address.env tls"
list='{"users":[{"primaryEmail":"admin@example.test","id":"100"},{"primaryEmail":"demo-hr1@example.test","id":"101"},{"primaryEmail":"demo-emp1@example.test","id":"102"}]}'
echo "$list" > state/google-users.json; domain=exmaple.test secrets $client $mail
setup up || true; check "up starts the site, but makes no admin in a mistyped domain" "$(grep -c ^Ready out) $(db 'SELECT count(*) FROM employees') $(last)" \
    "1 0 STOP: google-users.json has no ID for demo-hr1@exmaple.test. Check that list, and the domain you gave to secrets."
secrets $client $mail; check "secrets saves the answers without showing the hidden ones" "$(last) $(grep -cE "=($client|$mail)$" state/secrets.env) $(grep -cE 'right|wrong|possible' out)" "Google and Resend accept them. Saved to $work/state/secrets.env 2 0"
setup up; check "the site passed the check" "$(grep -c "^Ready .*($NETWORK_GATEWAY_IP)$" out)" 1
check "HR1 is the only employee and can sign in" "$(db "SELECT e.id, e.work_email, e.is_hr_admin, g.subject FROM employees e JOIN employee_google_identities g ON g.employee_id = e.id")" "demo-hr1|demo-hr1@example.test|t|101"
check "the image and the time zone are saved" "$(xargs < state/release.env)" "TEAMSTEAD_IMAGE=$TEAMSTEAD_IMAGE TIME_ZONE=Asia/Kuala_Lumpur"
check "only you can read the files" "$(find state -type f ! -perm 600)" ""
check "no Directory sync without its key" "$(running)" "app funnel gateway postgres"
check "the audit log has the client's address" "$(db "SELECT DISTINCT host(client_ip) FROM audit_log WHERE action_name = 'auth_gate'")" 203.0.113.9
setup enrol demo-emp1 || true; check "an employee must exist first" "$(last)" "STOP: no employee demo-emp1 has the address demo-emp1@example.test yet. Create or correct it in the admin site first."
db "INSERT INTO employees (id, work_email, full_name, department, status) VALUES ('demo-emp1', 'arjun@example.test', 'Arjun Nair', 'Ops', 'ACTIVE')"
setup enrol demo-emp1 || true; check "another address stops, as Google's must match it" "$(last)" "STOP: no employee demo-emp1 has the address demo-emp1@example.test yet. Create or correct it in the admin site first."
db "UPDATE employees SET work_email = 'demo-emp1@example.test' WHERE id = 'demo-emp1'"
echo '{"error":{"code":403}}' > state/google-users.json
setup enrol demo-emp1 || true; check "an error from Google is no list" "$(last)" "STOP: google-users.json has no ID for demo-emp1@example.test. Check that list, and the domain you gave to secrets."
echo "$list" > state/google-users.json
setup enrol demo-hr1 demo-emp1; setup enrol demo-emp1; check "the employee can sign in" "$(db "SELECT subject FROM employee_google_identities WHERE employee_id = 'demo-emp1'")" 102
setup enrol nobody || true; check "an unknown Google account stops" "$(last)" "STOP: google-users.json has no ID for nobody@example.test. Check that list, and the domain you gave to secrets."
printf 'employee_id,period_id,sha256\ndemo-emp1,2027-01,%064d\n' 7 > roster.csv
setup roster roster.csv; check "the roster's ID is printed" "$(last)" "$(db "SELECT DISTINCT roster_id FROM payroll_roster")"
setup chatgpt https://chatgpt.com/connector/oauth/wrong || true; check "an unknown ChatGPT connector stops" "$(last)" "STOP: no client document at https://chatgpt.com/oauth/wrong/client.json"
setup chatgpt https://chatgpt.com/connector/oauth/abc123; setup chatgpt https://chatgpt.com/connector/oauth/abc123
check "ChatGPT is allowed once" "$(docker inspect "$(container app)" | jq -r '.[0].Config.Env[] | select(startswith("OAUTH_CLIENTS=")) | ltrimstr("OAUTH_CLIENTS=")' | jq -r '[.[].name] | join(" ")')" "Claude Code Claude ChatGPT"
docker compose -p "$TRIAL_PROJECT" stop 2>/dev/null; check "nothing runs after stop" "$(running)" ""
setup enrol demo-emp1 || true; check "enrol needs the site" "$(last)" "STOP: the site is not running. Run up first."
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 2>/dev/null | jq -Rs '{client_email: "sync@example.test", private_key: .}' > state/directory.json
echo GOOGLE_DIRECTORY_DELEGATED_ADMIN=admin@example.test > state/directory.env; cp state/generated.env first
cut_off; BREAK=oauth-authorization-server setup up || true; check "up stops when the check fails" "$(last)" "STOP: the site did not pass the check on $NETWORK_GATEWAY_IP"
check "up brings the site back, with the Directory sync" "$(running)" "app funnel gateway postgres reconcile"
check "a second up keeps the data and the passwords" "$(db 'SELECT count(*) FROM employees') $(cmp first state/generated.env && echo same)" "2 same"
check "the first admin was made once" "$(db "SELECT count(*) FROM audit_log WHERE action_name = 'bootstrap_hr_admin'")" 1
echo no | setup remove || true; check "remove needs a yes" "$(last)" "STOP: nothing changed"
echo yes | setup remove; check "nothing is left" "$(container)$(docker volume ls -q --filter "label=com.docker.compose.project=$TRIAL_PROJECT")" ""
check "your keys stay" "$(ls state | xargs)" "directory.env directory.json google-users.json secrets.env"
check "Tailscale calls in order" "$(awk '{print $1}' log/calls | uniq | xargs)" "up funnel status up funnel status cert status cert status cert logout"
[ $fail = 0 ] && echo "ALL PASSED" || { echo "SOME FAILED"; exit 1; }
