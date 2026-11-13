#!/usr/bin/env bash
# G5 acceptance: `argus-build doctor` against REAL broken integrations — a real `next build` of
# examples/next-trpc, real `next start`, real headless Chrome, a real Argus server and worker
# (separate processes, so the worker can be stopped), and a fault proxy that breaks one thing at
# a time (scripts/doctor-fault-proxy.mjs). Each case asserts that the report names the cause.
#
#   case            what is broken                                   the report must say
#   trace-stripped  a proxy drops `traceparent` on the way to Next   server:trace_link not pass
#   healthy         nothing                                          network + app checks pass, events arrived
#   csp             the page's CSP is connect-src 'self'             network:csp fail AND app:csp_blocked (seen by the SDK in the page)
#   cors            a proxy in front of Argus refuses the preflight  network:cors fail AND app:delivery_fetch_failed
#   no-dsn          next starts without ARGUS_BROWSER_DSN            app:no_dsn fail
#   wrong-key       the DSN carries the upload key                   network:dsn fail ("upload key"), network:key 403
#   worker-stopped  the worker process is killed                     server:processing fail (lane backlog, no worker)
#
# Needs: Postgres (scripts/dev-pg.sh), Chrome, `cargo build` (target/debug/argus), the SDKs built
# (pnpm --filter "./packages/*" build) and examples/next-trpc installed (pnpm install).
#   ARGUS_DEV_PG_PORT=54473 scripts/dev-pg.sh start
#   PG_PORT=54473 scripts/doctor-real-e2e.sh
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$ROOT/target/debug:$PATH"
: "${PG_PORT:=54473}" "${ARGUS_PORT:=18796}" "${APP_PORT:=13296}" "${APP_PROXY_PORT:=13297}" "${ARGUS_PROXY_PORT:=18797}"
CHROME="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
PGBIN="${PGBIN:-$(dirname "$(command -v psql 2>/dev/null || echo /opt/homebrew/opt/postgresql@18/bin/psql)")}"
RUN="$(date +%s)"
WORK="${DOCTOR_WORK:-$ROOT/.dev/doctor-$RUN}"
APP="$ROOT/examples/next-trpc"
BUILD="node $ROOT/packages/build-tools/bin/argus-build.cjs"
mkdir -p "$WORK/data"
PIDS=()
cleanup() {
  for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
  # next-server renames itself; make sure nothing of this run still holds its ports.
  [ -n "${STARTED:-}" ] || return 0
  for port in "$APP_PORT" "$APP_PROXY_PORT" "$ARGUS_PORT" "$ARGUS_PROXY_PORT"; do lsof -ti "tcp:$port" -sTCP:LISTEN 2>/dev/null | xargs kill 2>/dev/null || true; done
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; exit 1; }

DB="argus_doctor_$RUN"
"$PGBIN/createdb" -h 127.0.0.1 -p "$PG_PORT" -U postgres "$DB"
export ARGUS_MIGRATE_DATABASE_URL="postgres://postgres@127.0.0.1:$PG_PORT/$DB" ARGUS_APP_DB_PASSWORD=argus_app_test
export ARGUS_DATABASE_URL="postgres://argus_app:argus_app_test@127.0.0.1:$PG_PORT/$DB" ARGUS_DATA_DIR="$WORK/data"
ARGUS_URL="http://127.0.0.1:$ARGUS_PORT"
argus migrate --set-app-password > "$WORK/migrate.log"
argus bootstrap --project "doctor-$RUN" --public-url "$ARGUS_URL" --json > "$WORK/project.json"
val() { python3 -c "import json;print(json.load(open('$WORK/project.json'))['$1'])"; }
DSN="$(val dsn)"; UPLOAD_KEY="$(val upload_key)"; READ_KEY="$(val read_key)"; PROJECT="doctor-$RUN"
PROXY_DSN="${DSN/:$ARGUS_PORT/:$ARGUS_PROXY_PORT}"

for port in "$ARGUS_PORT" "$APP_PORT" "$APP_PROXY_PORT" "$ARGUS_PROXY_PORT"; do lsof -ti "tcp:$port" -sTCP:LISTEN > /dev/null 2>&1 && { echo "port $port is in use"; exit 1; }; done
STARTED=1
ARGUS_BIND="127.0.0.1:$ARGUS_PORT" argus server > "$WORK/server.log" 2>&1 & PIDS+=($!)
start_worker() { argus worker --no-maintenance > "$WORK/worker.log" 2>&1 & WORKER_PID=$!; PIDS+=($WORKER_PID); }
start_worker
for _ in $(seq 1 50); do curl -fs -o /dev/null "$ARGUS_URL/health" && break; sleep 0.2; done

echo "== next build (withArgus uploads the build's source maps)"
(cd "$APP" && ARGUS_URL="$ARGUS_URL" ARGUS_UPLOAD_KEY="$UPLOAD_KEY" ARGUS_ARTIFACT_SET_ID="doctor-$RUN" ARGUS_RELEASE="next-trpc@1.0.0" \
  npx next build > "$WORK/next-build.log" 2>&1) || { tail -30 "$WORK/next-build.log"; fail "next build"; }

start_next() { # $1 = browser DSN ("" = none)
  [ -n "${NEXT_PID:-}" ] && { kill "$NEXT_PID" 2>/dev/null || true; wait "$NEXT_PID" 2>/dev/null || true; }
  (cd "$APP" && exec env ${1:+ARGUS_BROWSER_DSN="$1"} ARGUS_DSN="$DSN" ARGUS_RELEASE="next-trpc@1.0.0" ARGUS_ENVIRONMENT=doctor ARGUS_UPLOAD_KEY= \
    node node_modules/next/dist/bin/next start -p "$APP_PORT" > "$WORK/next.log" 2>&1) & NEXT_PID=$!; PIDS+=($NEXT_PID)
  for _ in $(seq 1 75); do curl -fs -o /dev/null "http://127.0.0.1:$APP_PORT/" && return 0; sleep 0.2; done
  fail "next start"
}
proxy() { node "$ROOT/scripts/doctor-fault-proxy.mjs" "$1" "$2" "$3" > "$WORK/proxy-$3.log" 2>&1 & PROXY_PID=$!; PIDS+=($PROXY_PID); sleep 0.5; }
stop_proxy() { kill "$PROXY_PID" 2>/dev/null || true; wait "$PROXY_PID" 2>/dev/null || true; }
doctor() { # $1 = case name, rest = doctor flags
  local name="$1"; shift
  set +e
  # From the work directory: only --dir points the static part at code.
  (cd "$WORK" && ARGUS_API_KEY="$READ_KEY" $BUILD doctor --project "$PROJECT" --url "$ARGUS_URL" --work-dir "$WORK" "$@" > "$WORK/$name.txt")
  (cd "$WORK" && ARGUS_API_KEY="$READ_KEY" $BUILD doctor --project "$PROJECT" --url "$ARGUS_URL" --work-dir "$WORK" --json "$@" > "$WORK/$name.json")
  set -e
  echo "-- $name"; grep -E "FAIL|WARN|PROBLEMS|OK:" "$WORK/$name.txt" | sed 's/^/   /' | head -14
}
expect() { # file, check id, wanted status (a|b), text the cause/fix/detail must contain ("" = any)
  python3 - "$WORK/$1.json" "$2" "$3" "$4" <<'PY' || fail "$1: $2"
import json, sys
r = json.load(open(sys.argv[1])); cid, want, text = sys.argv[2], sys.argv[3].split("|"), sys.argv[4]
c = next((c for c in r["checks"] if c["id"] == cid), None)
assert c, f"no {cid}: {[x['id'] for x in r['checks']]}"
blob = " ".join(str(c.get(k, "")) for k in ("detail", "cause", "fix"))
assert c["status"] in want, f"{cid} is {c['status']}, wanted {want}: {blob}"
assert text in blob, f"{cid}: {text!r} not in {blob!r}"
print(f"   ok  {cid} {c['status']}: {blob[:160]}")
PY
}

start_next "$DSN"
echo "== healthy"
doctor healthy --dir "$APP" --dsn "$DSN" --app-url "http://127.0.0.1:$APP_PORT" --browser "$CHROME" --click '#trpc' --page-wait 10 --minutes 5
for id in network:dsn network:server network:key network:cors network:csp server:arrival; do expect healthy "$id" pass ""; done
expect healthy server:trace_link pass "joined a server trace"
HEALTHY_AT=$(date +%s)
expect healthy app:sdk pass "enabled"

proxy "$APP_PROXY_PORT" "http://127.0.0.1:$APP_PORT" csp
echo "== csp"
doctor csp --dsn "$DSN" --app-url "http://127.0.0.1:$APP_PROXY_PORT" --browser "$CHROME" --page-wait 8
expect csp network:csp fail "add $ARGUS_URL to connect-src"
expect csp app:csp_blocked fail "connect-src"
stop_proxy

echo "== cors"
proxy "$ARGUS_PROXY_PORT" "$ARGUS_URL" block-cors
start_next "$PROXY_DSN"
doctor cors --dsn "$PROXY_DSN" --app-url "http://127.0.0.1:$APP_PORT" --browser "$CHROME" --page-wait 8
expect cors network:cors fail "the origin is not allowed"
expect cors app:delivery_fetch_failed fail "CORS"

echo "== no-dsn"
start_next ""
doctor no-dsn --dsn "$DSN" --app-url "http://127.0.0.1:$APP_PORT" --browser "$CHROME" --page-wait 5
expect no-dsn app:no_dsn fail "ARGUS_BROWSER_DSN"

echo "== wrong-key"
WRONG_DSN="$(python3 -c "import re,sys;print(re.sub(r'//[^@]+@', '//'+sys.argv[2]+'@', sys.argv[1]))" "$DSN" "$UPLOAD_KEY")"
doctor wrong-key --dsn "$WRONG_DSN"
expect wrong-key network:dsn fail "upload key"
expect wrong-key network:key fail "403"
if grep -qF "$UPLOAD_KEY" "$WORK/wrong-key.json" "$WORK/wrong-key.txt"; then fail "the upload key was printed"; fi

echo "== trace-stripped (after the healthy traffic left the 1-minute window)"
start_next "$DSN"
while [ $(( $(date +%s) - HEALTHY_AT )) -lt 65 ]; do sleep 1; done
proxy "$APP_PROXY_PORT" "http://127.0.0.1:$APP_PORT" strip-traceparent
doctor trace-stripped --dsn "$DSN" --app-url "http://127.0.0.1:$APP_PROXY_PORT" --browser "$CHROME" --click '#trpc' --page-wait 10 --minutes 1
expect trace-stripped server:trace_link fail 'none continued a browser trace: the `traceparent` header did not reach it'
stop_proxy


echo "== worker-stopped"
kill "$WORKER_PID"; wait "$WORKER_PID" 2>/dev/null || true
start_next "$DSN"
for _ in 1 2 3; do curl -s -o /dev/null "http://127.0.0.1:$APP_PORT/api/boom" || true; done
echo "   waiting 70 s so the queued jobs are older than the 60 s lag threshold"
sleep 70
doctor worker-stopped --dsn "$DSN" --minutes 5
expect worker-stopped server:processing fail "no worker is processing jobs"

echo "PASS ($WORK)"
