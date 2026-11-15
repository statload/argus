#!/usr/bin/env bash
# Runs deploy/Caddyfile.split in a real Caddy (the version compose pins) in front of a stub upstream
# and asserts, per hostname and per route class, what reaches the server and what does not
# (docs/adr/0032). No Docker, no root, no network beyond 127.0.0.1:
#
#   CADDY=/path/to/caddy deploy/test/split_caddy_test.sh      # or caddy on PATH
#
# What it stands in for: the public listener is the host's 443/80 (here ARGUS_TEST_PORT_BASE+43 / +80),
# the private listener is what cloudflared reaches inside compose (+81, never published). Cloudflare
# itself (Access, the tunnel's token check) is not part of this test: deploy/cloudflare/ and the
# checks of `install.sh verify` cover the edge.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
DEPLOY="$(dirname "$HERE")"
CADDY="${CADDY:-$(command -v caddy || true)}"
[ -x "$CADDY" ] || { echo "no caddy binary (CADDY=/path/to/caddy)"; exit 2; }
BASE="${ARGUS_TEST_PORT_BASE:-57200}"
HTTPS=$((BASE + 43)) HTTP=$((BASE + 80)) PRIV=$((BASE + 81)) UP=$((BASE + 90)) ADMIN=$((BASE + 99))
INGEST=argus-in.test.invalid PRIVATE=argus.test.invalid
WORK="$(mktemp -d)"
PIDS=()
cleanup() {
  local p
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done
  sleep 0.5
  for p in "${PIDS[@]}"; do kill -9 "$p" 2>/dev/null; done
  rm -rf "$WORK"
}
trap cleanup EXIT INT TERM PIPE
PASS=0; FAILS=0
check() { # check NAME EXPECTED ACTUAL
  if [ "$2" = "$3" ]; then PASS=$((PASS + 1)); else FAILS=$((FAILS + 1)); printf 'FAIL %s\n  expected: %s\n  actual:   %s\n' "$1" "$2" "$3"; fi
}

# What compose would pass to Caddy, with the ports moved and the internal CA kept in $WORK.
export XDG_DATA_HOME="$WORK/data" XDG_CONFIG_HOME="$WORK/config" \
  ARGUS_INGEST_DOMAIN="$INGEST" ARGUS_CADDY_TLS="tls internal" ARGUS_HTTP_PORT="$HTTP" ARGUS_HTTPS_PORT="$HTTPS" \
  ARGUS_PRIVATE_PORT="$PRIV" ARGUS_CADDY_ADMIN="localhost:$ADMIN" ARGUS_CADDY_GLOBAL=skip_install_trust \
  ARGUS_UPSTREAM="127.0.0.1:$UP"
unset ARGUS_INGEST_UPLOADS ARGUS_INGEST_PIPELINE

for port in "$HTTPS" "$HTTP" "$PRIV" "$UP" "$ADMIN"; do
  ! curl -s -o /dev/null --max-time 1 "http://127.0.0.1:$port/" || { echo "port $port is in use (set ARGUS_TEST_PORT_BASE)"; exit 2; }
done
python3 -I "$HERE/stub_upstream.py" "$UP" & PIDS+=($!)
"$CADDY" run --config "$DEPLOY/Caddyfile.split" --adapter caddyfile >"$WORK/caddy.log" 2>&1 & PIDS+=($!)
CA="$WORK/data/caddy/pki/authorities/local/root.crt"
up=0
for _ in $(seq 1 100); do
  if [ -s "$CA" ] && curl -s -o /dev/null "http://127.0.0.1:$PRIV/" && curl -s -o /dev/null "http://127.0.0.1:$UP/"; then up=1; break; fi
  sleep 0.1
done
[ "$up" = 1 ] || { echo "caddy or the stub did not start"; cat "$WORK/caddy.log"; exit 1; }
# The internal CA's leaf for the ingest name is issued on first use: wait for a handshake.
for _ in $(seq 1 100); do curl -s -o /dev/null --cacert "$CA" --resolve "$INGEST:$HTTPS:127.0.0.1" "https://$INGEST:$HTTPS/health" && break; sleep 0.1; done

# pub METHOD PATH [curl args…]: status + whether the stub saw it, via the public HTTPS listener.
pub() {
  local m="$1" p="$2"; shift 2
  curl -s --path-as-is -X "$m" --cacert "$CA" --resolve "$INGEST:$HTTPS:127.0.0.1" --resolve "$PRIVATE:$HTTPS:127.0.0.1" \
    -o "$WORK/body" -w '%{http_code}' "$@" "https://$INGEST:$HTTPS$p"
  if grep -q '"upstream": true' "$WORK/body" 2>/dev/null; then echo " upstream"; else echo " caddy"; fi
}
# priv METHOD PATH [curl args…]: the private listener, as cloudflared reaches it.
priv() {
  local m="$1" p="$2"; shift 2
  curl -s --path-as-is -X "$m" -H "Host: $PRIVATE" -o "$WORK/body" -w '%{http_code}' "$@" "http://127.0.0.1:$PRIV$p"
  if grep -q '"upstream": true' "$WORK/body" 2>/dev/null; then echo " upstream"; else echo " caddy"; fi
}
xff() { python3 -I -c 'import json,sys; print(",".join(json.load(open(sys.argv[1]))["xff"]))' "$WORK/body"; }

# Every route of deploy/routes.tsv with its parameters filled in, by class.
route_lines() { awk -v c="$1" '$1 == c { print $2, $3 }' "$DEPLOY/routes.tsv" | sed -e 's/{sha256}/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef/g' -e 's/{[a-z_]*}/x1/g'; }

# --- public ingest hostname ---------------------------------------------------------------------
while read -r m p; do
  [ "$m" = "*" ] && m=POST
  check "ingest host serves $m $p" "200 upstream" "$(pub "$m" "$p" -d '{}')"
done < <(route_lines ingest)
for class in machine pipeline private internal; do
  while read -r m p; do
    [ "$m" = "*" ] && m=POST
    check "ingest host refuses $class $m $p" "404 caddy" "$(pub "$m" "$p")"
  done < <(route_lines "$class")
done
check "ingest host: dashboard page refused" "404 caddy" "$(pub GET /)"
check "ingest host: dashboard asset refused" "404 caddy" "$(pub GET /assets/index.js)"
check "ingest host: GET /v1/events refused" "404 caddy" "$(pub GET /v1/events)"
check "ingest host: DELETE /health refused" "404 caddy" "$(pub DELETE /health)"
check "ingest host: traversal from /health" "404 caddy" "$(pub GET /health/../api/v1/projects)"
check "ingest host: traversal from /v1/events" "404 caddy" "$(pub POST /v1/events/../../api/v1/auth/login -d '{}')"
check "ingest host: encoded traversal" "404 caddy" "$(pub GET /health/%2e%2e/api/v1/projects)"
check "ingest host: /metrics refused" "404 caddy" "$(pub GET /metrics)"
check "ingest host: CORS preflight reaches the server" "200 upstream" "$(pub OPTIONS /v1/events -H 'Origin: https://app.example' -H 'Access-Control-Request-Method: POST')"

# Client address: a forwarded-for header sent by the client is not passed on as the client.
pub POST /v1/events -d '{}' -H 'X-Forwarded-For: 6.6.6.6' -H 'Cf-Connecting-Ip: 7.7.7.7' >/dev/null
check "ingest host: spoofed X-Forwarded-For / Cf-Connecting-Ip ignored" "127.0.0.1" "$(xff)"

# The private hostname does not exist on the public listener: no certificate, so no TLS.
curl -s -o /dev/null --cacert "$CA" --resolve "$PRIVATE:$HTTPS:127.0.0.1" "https://$PRIVATE:$HTTPS/api/v1/projects"
rc=$?
check "public 443: private hostname gets no TLS handshake" "refused" "$([ "$rc" -ne 0 ] && echo refused || echo "answered (curl rc 0)")"
curl -s -o /dev/null -k "https://127.0.0.1:$HTTPS/"
rc=$?
check "public 443: bare origin IP (no SNI) gets no TLS handshake" "refused" "$([ "$rc" -ne 0 ] && echo refused || echo "answered (curl rc 0)")"
# Caddy has no site for that Host on 443: an empty answer of its own, never the upstream.
check "public 443: ingest SNI with the private Host header" "caddy, empty" "$(r="$(pub GET /api/v1/projects -H "Host: $PRIVATE")"; [ -s "$WORK/body" ] && echo "$r, body" || echo "${r#* }, empty")"
check "public 443: ingest SNI with the private Host header, dashboard" "caddy, empty" "$(r="$(pub GET / -H "Host: $PRIVATE")"; [ -s "$WORK/body" ] && echo "$r, body" || echo "${r#* }, empty")"
# Port 80 only redirects to https (where the private name has no certificate).
code="$(curl -s -o "$WORK/body" -w '%{http_code}' -H "Host: $PRIVATE" "http://127.0.0.1:$HTTP/api/v1/projects")"
check "public 80: private hostname not proxied" "no" "$(grep -q '"upstream": true' "$WORK/body" && echo yes || echo no)"
code="$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' -H "Host: $INGEST" "http://127.0.0.1:$HTTP/v1/events")"
check "public 80: ingest hostname redirects to https" "308 https://$INGEST/v1/events" "$code"
code="$(curl -s -o "$WORK/body" -w '%{http_code}' "http://127.0.0.1:$HTTP/")"
check "public 80: bare origin IP not proxied" "no" "$(grep -q '"upstream": true' "$WORK/body" && echo yes || echo no)"

# --- a build pipeline's routes over the ingest hostname (ARGUS_INGEST_PIPELINE=on) ---------------
# pipeline_on NAME: what the switch serves (machine routes under /v1/ and the pipeline class, with their
# own method only) and what it never serves.
pipeline_on() {
  local what="$1" m p other
  while read -r m p; do
    case "$p" in
      /v1/*) check "$what: ingest host serves $m $p" "200 upstream" "$(pub "$m" "$p" -d '{}')" ;;
      *) check "$what: ingest host still refuses $m $p" "404 caddy" "$(pub "$m" "$p")" ;;
    esac
  done < <(route_lines machine)
  while read -r m p; do
    check "$what: ingest host serves $m $p" "200 upstream" "$(pub "$m" "$p" -d '{}')"
    other=GET; [ "$m" = GET ] && other=POST
    check "$what: ingest host refuses $other $p" "404 caddy" "$(pub "$other" "$p" -d '{}')"
  done < <(route_lines pipeline)
  for class in private internal; do
    while read -r m p; do
      [ "$m" = "*" ] && m=POST
      check "$what: ingest host still refuses $class $m $p" "404 caddy" "$(pub "$m" "$p")"
    done < <(route_lines "$class")
  done
  check "$what: private API still refused" "404 caddy" "$(pub GET /api/v1/projects)"
  check "$what: traversal out of /v1/artifact-sets" "404 caddy" "$(pub GET /v1/artifact-sets/../../api/v1/projects)"
  check "$what: traversal out of a canary" "404 caddy" "$(pub GET /api/v1/projects/x1/canaries/../issues)"
  check "$what: encoded traversal out of a canary" "404 caddy" "$(pub GET /api/v1/projects/x1/canaries/%2e%2e/issues)"
  check "$what: a second segment in the project" "404 caddy" "$(pub POST /api/v1/projects/a/b/canaries -d '{}')"
  check "$what: a semicolon in the project" "404 caddy" "$(pub POST '/api/v1/projects/a;b/canaries' -d '{}')"
  check "$what: below the monitoring state" "404 caddy" "$(pub GET /api/v1/projects/x1/releases/r1/monitoring/x)"
  check "$what: the project-wide monitoring list stays private" "404 caddy" "$(pub GET /api/v1/projects/x1/monitoring)"
  check "$what: a fix attempt of an issue stays private" "404 caddy" "$(pub POST /api/v1/projects/x1/issues/i1/fix-attempts -d '{}')"
  check "$what: the reproduction run list stays private" "404 caddy" "$(pub GET /api/v1/projects/x1/issues/i1/repro/runs)"
  check "$what: asking for a reproduction run stays private" "404 caddy" "$(pub POST /api/v1/projects/x1/issues/i1/repro/run-requests -d '{}')"
  check "$what: below the runner's queue" "404 caddy" "$(pub GET /api/v1/projects/x1/repro/run-requests/x)"
}
reload_caddy() {
  "$CADDY" reload --config "$DEPLOY/Caddyfile.split" --adapter caddyfile --address "localhost:$ADMIN" >"$WORK/reload.log" 2>&1 ||
    { echo "reload failed"; cat "$WORK/reload.log"; }
}
ARGUS_INGEST_PIPELINE=on reload_caddy
pipeline_on "pipeline on"
reload_caddy
check "pipeline off again: uploads" "404 caddy" "$(pub POST /v1/artifact-sets -d '{}')"
check "pipeline off again: canary" "404 caddy" "$(pub POST /api/v1/projects/x1/canaries -d '{}')"
ARGUS_INGEST_PIPELINE=yes reload_caddy
check "only \"on\" turns it on" "404 caddy" "$(pub POST /api/v1/projects/x1/canaries -d '{}')"
# The old name of the switch serves the same.
ARGUS_INGEST_UPLOADS=on reload_caddy
pipeline_on "old name ARGUS_INGEST_UPLOADS=on"
reload_caddy

# --- private listener (what the tunnel reaches) -------------------------------------------------
for class in machine pipeline private; do
  while read -r m p; do
    [ "$m" = "*" ] && m=POST
    check "private listener serves $class $m $p" "200 upstream" "$(priv "$m" "$p")"
  done < <(route_lines "$class")
done
check "private listener serves the dashboard" "200 upstream" "$(priv GET /)"
while read -r m p; do
  check "private listener refuses internal $m $p" "404 caddy" "$(priv "$m" "$p")"
done < <(route_lines internal)
priv GET /api/v1/projects -H 'Cf-Connecting-Ip: 203.0.113.7' -H 'X-Forwarded-For: 6.6.6.6' >/dev/null
check "private listener: the client is Cloudflare's Cf-Connecting-Ip, not X-Forwarded-For" "203.0.113.7" "$(xff)"
priv GET /api/v1/projects -H 'X-Forwarded-For: 6.6.6.6' >/dev/null
check "private listener: without Cf-Connecting-Ip a forwarded-for is not taken over" "no" "$(xff | grep -q 6.6.6.6 && echo yes || echo no)"
check "private listener keeps the Host" "$PRIVATE" "$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["host"])' "$WORK/body")"
check "private listener: security headers" "nosniff" "$(curl -s -D - -o /dev/null -H "Host: $PRIVATE" "http://127.0.0.1:$PRIV/" | tr -d '\r' | sed -n 's/^[Xx]-[Cc]ontent-[Tt]ype-[Oo]ptions: //p')"

echo "split Caddy: $PASS passed, $FAILS failed"
[ "$FAILS" = 0 ]
