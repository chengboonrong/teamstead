#!/usr/bin/env bash
# From the repository root, with a locally built TEAMSTEAD_IMAGE. No host ports or egress.
set -euo pipefail
umask 077
: "${TEAMSTEAD_IMAGE:?set the local Rust image tag}"
docker image inspect "$TEAMSTEAD_IMAGE" >/dev/null
work=$(mktemp -d)
export COMPOSE_PROJECT_NAME="teamstead-b6-$(openssl rand -hex 8)"
prefix="10.$((RANDOM % 256)).$((RANDOM % 256))"
export NETWORK_SUBNET="$prefix.0/24" NETWORK_IP_RANGE="$prefix.0/25" NETWORK_GATEWAY_IP="$prefix.254"
export PUBLIC_HOST=hr.example.test GOOGLE_WORKSPACE_DOMAIN=example.test TIME_ZONE=Europe/London
export TLS_DIR="$work/tls" DIRECTORY_KEY_FILE="$work/directory.json"
export GOOGLE_DIRECTORY_DELEGATED_ADMIN=admin@example.test
export OAUTH_CLIENTS='[{"client_id":"quota-client","name":"Synthetic recipient","redirect_uris":["https://client.example.test/cb"]}]'
export GOOGLE_CLIENT_ID=synthetic.apps.googleusercontent.com
export SMTP_HOST=mail.example.test SMTP_PORT=587 SMTP_FROM_EMAIL=leave@example.test SMTP_USERNAME=test
export MAIL_DIR="$work/mail" SMTP_CA="$TLS_DIR/fullchain.pem"
for name in POSTGRES_PASSWORD HR_APP_PASSWORD TOKEN_SECRET GOOGLE_CLIENT_SECRET SMTP_PASSWORD; do
    export "$name=$(openssl rand -hex 32)"
done

stack() { docker compose -p "$COMPOSE_PROJECT_NAME" -f deploy/compose.yaml -f "$work/private.yaml" "$@"; }
db() { stack exec -T postgres psql -U hr_admin -d teamstead -XAt -v ON_ERROR_STOP=1 -c "$1"; }
trap 'stack down -v || true; rm -rf "$work"' EXIT
cat > "$work/private.yaml" <<'YAML'
networks:
  default:
    internal: true
services:
  gateway:
    ports: !reset []
  app: &trust-smtp-ca
    environment:
      SSL_CERT_FILE: /smtp-ca.pem
    volumes:
      - ${SMTP_CA}:/smtp-ca.pem:ro
  reconcile: *trust-smtp-ca
  mailpit:
    image: axllent/mailpit:v1.35.1@sha256:1f1a10999bb1ff72519f4d2693b1e08d878dd90f3beeb6abb5ecf1889f960721
    networks:
      default:
        aliases: [mail.example.test]
    environment:
      MP_SMTP_BIND_ADDR: "0.0.0.0:587"
      MP_SMTP_TLS_CERT: /cert.pem
      MP_SMTP_TLS_KEY: /key.pem
      MP_SMTP_REQUIRE_STARTTLS: "true"
      MP_SMTP_AUTH: "${SMTP_USERNAME}:${SMTP_PASSWORD}"
    volumes:
      - ${MAIL_DIR}/key.pem:/key.pem:ro
      - ${MAIL_DIR}/cert.pem:/cert.pem:ro
YAML
mkdir "$TLS_DIR" "$MAIL_DIR"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/CN=$PUBLIC_HOST" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "subjectAltName=DNS:$PUBLIC_HOST" -keyout "$TLS_DIR/privkey.pem" \
    -out "$TLS_DIR/fullchain.pem" 2>/dev/null
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/CN=Smoke SMTP CA" \
    -addext "basicConstraints=critical,CA:TRUE" -keyout "$MAIL_DIR/ca.key" \
    -out "$MAIL_DIR/ca.pem" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj "/CN=$SMTP_HOST" \
    -addext "subjectAltName=DNS:$SMTP_HOST" -keyout "$MAIL_DIR/key.pem" 2>/dev/null |
    openssl x509 -req -days 1 -copy_extensions copy -CA "$MAIL_DIR/ca.pem" \
        -CAkey "$MAIL_DIR/ca.key" -out "$MAIL_DIR/cert.pem"
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 2>/dev/null |
    jq -Rs '{client_email:"sync@example.test",private_key:.}' > "$DIRECTORY_KEY_FILE"

stack config --format json | jq -e '
    .services as $s |
    ([$s.app, $s.migrate, $s.reconcile] | all(.environment.APP_PROFILE == "production")) and
    ($s.app.environment.TRUSTED_INGRESS_IPS == $s.gateway.networks.default.ipv4_address) and
    (.networks.default.ipam.config[0].ip_range == env.NETWORK_IP_RANGE) and
    ($s.migrate.environment.DATABASE_URL == null) and
    ([$s.app, $s.reconcile] | all(.environment.ADMIN_DATABASE_URL == null)) and
    ($s.app.environment.GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON == null) and
    ([$s[] | .ports[]?] | length == 0) and .networks.default.internal
' >/dev/null

stack up -d --wait --wait-timeout 60
stack exec -T gateway curl -fsS --cacert /etc/tls/fullchain.pem \
    --resolve "$PUBLIC_HOST:443:127.0.0.1" "https://$PUBLIC_HOST/health" | jq -e '.status == "ok"'
# The gateway must replace a spoofed address with this probe’s loopback IP.
edge() {
    stack exec -T gateway curl -sS --cacert /etc/tls/fullchain.pem \
        --resolve "$PUBLIC_HOST:443:127.0.0.1" -X POST -o /dev/null -w '%{http_code}' \
        "$@" "https://$PUBLIC_HOST/mcp/employee"
}
stack exec -T gateway nginx -t
test "$(edge -H 'Origin;')" = 403
test "$(edge -H "Origin: https://$PUBLIC_HOST" -H "Origin: https://$PUBLIC_HOST")" = 403
test "$(edge -H 'Origin: null')" = 403
test "$(db "SELECT count(*) FROM audit_log WHERE action_name='auth_gate'")" = 0
test "$(edge -H "Origin: https://$PUBLIC_HOST" -H 'X-Forwarded-For: 203.0.113.9')" = 401
test "$(db "SELECT host(client_ip) FROM audit_log WHERE action_name='auth_gate'")" = 127.0.0.1
test "$(edge)" = 401
# No binding cookie. The app denies in JSON, whereas nginx rejects null before proxying.
consent_post() {
    stack exec -T gateway curl -sS --cacert /etc/tls/fullchain.pem \
        --resolve "$PUBLIC_HOST:443:127.0.0.1" -H "Origin: $1" -d 'decision=allow' \
        -o /dev/null -w '%{http_code} %{content_type}' "https://$PUBLIC_HOST/oauth/consent"
}
test "$(consent_post "https://$PUBLIC_HOST")" = '403 application/json'
test "$(consent_post null)" = '403 text/html'
test "$(db "SELECT has_table_privilege('hr_app','alembic_version','SELECT') AND NOT has_table_privilege('hr_app','alembic_version','UPDATE')")" = t
stack run --rm --no-deps -T reconcile reconcile --help
# The hourly job would also email HR. The last mail check runs one cycle on its own.
stack stop reconcile
db "INSERT INTO employees (id,work_email,full_name,department,status,is_hr_admin)
    VALUES ('upload-test','upload@example.test','Test','HR','ACTIVE',true);
    INSERT INTO browser_sessions(session_hash,employee_id,expires_at)
    VALUES (encode(sha256('upload-test'::bytea),'hex'),'upload-test',now()+interval '5 minutes')"

# Curl supplies Origin explicitly, so also check the policy on the form itself.
holidays() {
    stack exec -T gateway curl -sS --cacert /etc/tls/fullchain.pem \
        --resolve "$PUBLIC_HOST:443:127.0.0.1" -H 'Accept: text/html' -b hr_session=upload-test \
        "$@" "https://$PUBLIC_HOST/admin/holidays"
}
holidays -fi > "$work/holidays"
grep -iq '^referrer-policy: same-origin[[:space:]]*$' "$work/holidays" || {
    echo "Expected Referrer-Policy: same-origin on the holidays form" >&2
    exit 1
}
csrf=$(sed -n 's/.*name="csrf_token" value="\([^"]*\)".*/\1/p' "$work/holidays")
test -n "$csrf"
form="csrf_token=$csrf&date=2027-05-06&name=ReferrerProbe"
before=$(db "SELECT count(*) FROM audit_log")
test "$(holidays -H 'Origin: null' -d "$form" -o /dev/null -w '%{http_code}')" = 403
test "$(db "SELECT count(*) FROM holidays")" = 0
test "$(db "SELECT count(*) FROM audit_log")" = "$before"
test "$(holidays -H "Origin: https://$PUBLIC_HOST" -d "$form" -o /dev/null -w '%{http_code}')" = 303
test "$(db "SELECT count(*) FROM holidays WHERE date='2027-05-06' AND name='ReferrerProbe'")" = 1
echo "Admin form passed through TLS gateway (null Origin 403, same origin 303)"

# Change the client address on every upload. All three handlers must still
# share the verified employee's allowance before reading the multipart body.
stack exec -T gateway sh -eu <<'PROBE'
for i in 1 2 3 4 5 6 7 8 9; do
    case $i in
        7) path=/admin/balances/import-csv ;;
        8) path=/admin/payslips/bulk-upload ;;
        *) path=/leave/test/document ;;
    esac
    code=$(curl -sS -o /dev/null -w '%{http_code}' -X POST -b hr_session=upload-test \
        -H "X-Forwarded-For: 192.0.2.$i" "http://app:8000$path")
    if [ "$i" -le 6 ]; then
        test "$code" = 403
    else
        test "$code" = 429
    fi
done
PROBE
# Vary the source for the session quota. Anonymous requests use a fixed source.
db "INSERT INTO oauth_clients(client_id,redirect_uris,registration_type)
    VALUES ('quota-client',ARRAY['https://client.example.test/cb'],'STATIC')"
stack exec -T gateway sh -eu <<'PROBE'
check_quota() {
    expected=$1
    mode=$2
    shift 2
    for i in $(seq 1 80); do
        source=198.51.100.200
        if [ "$mode" = account ]; then source="198.51.100.$i"; fi
        code=$(curl -sS -o /dev/null -w '%{http_code}' -H "X-Forwarded-For: $source" "$@")
        if [ "$code" = 429 ]; then
            echo "Quota reached after $((i-1)) responses of $expected"
            test "$i" -gt 1
            return
        fi
        test "$code" = "$expected"
    done
    exit 1
}
check_quota 403 account -b hr_session=upload-test -d '{}' http://app:8000/register
check_quota 302 source 'http://app:8000/authorize?client_id=quota-client&redirect_uri=https://client.example.test/cb&response_type=code&code_challenge_method=S256&code_challenge=0123456789012345678901234567890123456789012'
check_quota 400 source -d 'grant_type=unsupported' http://app:8000/token
PROBE

# The status handler waits for the HR notification when an active report loses a manager.
db "INSERT INTO employees (id,work_email,full_name,department,status,reporting_manager_id)
    VALUES ('manager','manager@example.test','Manager','Ops','ACTIVE',NULL),
           ('report','report@example.test','Report','Ops','ACTIVE','manager')"
manager_status() {
    stack exec -T gateway curl -fsS --max-time 15 -H "Origin: https://$PUBLIC_HOST" \
        -H 'Accept: application/json' -b hr_session=upload-test -d "csrf_token=$csrf&status=$1" \
        http://app:8000/admin/employees/manager/status |
        jq -e --arg status "$1" '.status == $status' >/dev/null
}
inbox() {
    stack exec -T gateway curl -fsS --max-time 2 http://mailpit:8025/api/v1/messages
}
wait_for_tls_rejection() {
    # Docker may publish Mailpit's handshake log after the status handler returns.
    for attempt in 1 2 3 4 5; do
        if [ "$attempt" -gt 1 ]; then sleep 1; fi
        if stack logs mailpit | grep -F '403 4.7.0 TLS handshake failed' >/dev/null; then
            return
        fi
    done
    echo "Expected the app to reject the untrusted SMTP certificate" >&2
    exit 1
}
wait_for_alert() {
    for _ in 1 2 3 4 5; do
        if inbox | jq -e '.total == 1 and (.messages[0] |
            .Username == env.SMTP_USERNAME and .From.Address == env.SMTP_FROM_EMAIL and
            [.To[].Address] == ["upload@example.test"] and
            .Subject == "Manager\u0027s team needs a new manager")' >/dev/null; then
            # Allow time for a duplicate to appear after the first match.
            sleep 1
            inbox | jq -e '.total == 1' >/dev/null || {
                echo "Expected exactly one HR alert in Mailpit" >&2
                exit 1
            }
            return
        fi
        sleep 1
    done
    echo "Timed out waiting for the manager suspension email to HR in Mailpit" >&2
    exit 1
}

# Only the unrelated gateway CA is trusted on the first attempt.
manager_status SUSPENDED
wait_for_tls_rejection
inbox | jq -e '.total == 0' >/dev/null || { echo "Expected an empty Mailpit inbox" >&2; exit 1; }
manager_status ACTIVE

# Recreate the app and confirm that the private storage mount survives.
echo synthetic > "$work/marker"
stack cp "$work/marker" app:/data/storage/marker
SMTP_CA="$MAIL_DIR/ca.pem"
stack up -d --no-deps --force-recreate app
stack cp app:/data/storage/marker "$work/readback"
cmp "$work/marker" "$work/readback"

# Repeat the same action with the SMTP CA trusted.
stack exec -T gateway curl -fsS --retry 5 --retry-connrefused --retry-delay 1 \
    -o /dev/null http://app:8000/health
manager_status SUSPENDED
wait_for_alert
echo "HR notification delivered over STARTTLS with SMTP AUTH"

# Google is out of reach here, so the Directory sync fails and must tell HR.
if stack run --rm --no-deps -T reconcile reconcile --once > "$work/reconcile" 2>&1; then exit 1; fi
inbox | jq -e '.total == 2 and (.messages[0] |
    .Username == env.SMTP_USERNAME and [.To[].Address] == ["upload@example.test"] and
    .Subject == "Google Directory sync needs attention")' >/dev/null || {
    echo "Expected the failed Directory sync to email HR" >&2
    cat "$work/reconcile" >&2
    exit 1
}
echo "Directory sync alert delivered to HR"

# A future schema must stop a fresh app without changing the version.
db "UPDATE alembic_version SET version_num = 'future'"
if stack run --rm --no-deps -T app > "$work/mismatch" 2>&1; then exit 1; fi
grep -q 'production schema mismatch' "$work/mismatch"
if stack run --rm --no-deps -T migrate > "$work/migrate" 2>&1; then exit 1; fi
grep -Fxq 'Error: "production migration: unknown version stamp"' "$work/migrate"
test "$(db 'SELECT version_num FROM alembic_version')" = future
echo "Production smoke passed"
