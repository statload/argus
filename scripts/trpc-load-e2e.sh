#!/usr/bin/env bash
# G9 acceptance: many users, many concurrent tRPC HTTP batches, mixed success and failure, against
# a REAL Argus server and worker. A real tRPC 11 server (scripts/trpc-load/server.mjs) and real
# tRPC clients in another process (scripts/trpc-load/client.mjs) send through the SDKs; then
# scripts/trpc-load-check.py reads what the server STORED and the causal graph it built, and checks
# every event against what its call really was: procedure, batch member, user, backend cause,
# classification — and that no input or context value was stored anywhere.
#
# Needs: Postgres (scripts/dev-pg.sh), `cargo build -p argus-cli` (target/debug/argus), the SDKs
# built (pnpm -r build) and installed (pnpm install).
#   ARGUS_DEV_PG_PORT=54482 scripts/dev-pg.sh start
#   PG_PORT=54482 scripts/trpc-load-e2e.sh            # USERS=24 BATCHES=6 by default
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$ROOT/target/debug:$PATH"
: "${PG_PORT:=54482}" "${ARGUS_PORT:=56210}" "${APP_PORT:=56211}"
PGBIN="${PGBIN:-$(dirname "$(command -v psql 2>/dev/null || echo /opt/homebrew/opt/postgresql@18/bin/psql)")}"
RUN="$(date +%s)"
WORK="${TRPC_LOAD_WORK:-$ROOT/.dev/trpc-load-$RUN}"
mkdir -p "$WORK/data"
PIDS=()
cleanup() {
  for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
}
trap cleanup EXIT

for port in "$ARGUS_PORT" "$APP_PORT"; do
  if lsof -ti "tcp:$port" -sTCP:LISTEN > /dev/null 2>&1; then echo "port $port is in use"; exit 1; fi
done
DB="argus_trpc_load_$RUN"
"$PGBIN/createdb" -h 127.0.0.1 -p "$PG_PORT" -U postgres "$DB"
export ARGUS_MIGRATE_DATABASE_URL="postgres://postgres@127.0.0.1:$PG_PORT/$DB" ARGUS_APP_DB_PASSWORD=argus_app_test
export ARGUS_DATABASE_URL="postgres://argus_app:argus_app_test@127.0.0.1:$PG_PORT/$DB" ARGUS_DATA_DIR="$WORK/data"
export ARGUS_URL="http://127.0.0.1:$ARGUS_PORT" ARGUS_PROJECT="trpc-load-$RUN"
argus migrate --set-app-password > "$WORK/migrate.log"
argus bootstrap --project "$ARGUS_PROJECT" --public-url "$ARGUS_URL" --json > "$WORK/project.json"
val() { python3 -c "import json,sys;print(json.load(open(sys.argv[1]))[sys.argv[2]])" "$WORK/project.json" "$1"; }
ARGUS_DSN="$(val dsn)"
ARGUS_API_KEY="$(val read_key)"
export ARGUS_DSN ARGUS_API_KEY

ARGUS_BIND="127.0.0.1:$ARGUS_PORT" argus server > "$WORK/server.log" 2>&1 &
PIDS+=($!)
argus worker --no-maintenance > "$WORK/worker.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 1 100); do curl -fs -o /dev/null "$ARGUS_URL/health" && break; sleep 0.2; done
curl -fs -o /dev/null "$ARGUS_URL/health" || { echo "argus server did not start"; tail -20 "$WORK/server.log"; exit 1; }

node "$ROOT/scripts/trpc-load/server.mjs" "$APP_PORT" > "$WORK/app.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 1 100); do grep -q "^listening" "$WORK/app.log" && break; sleep 0.1; done
grep -q "^listening" "$WORK/app.log" || { echo "the tRPC server did not start"; cat "$WORK/app.log"; exit 1; }

echo "== load"
node "$ROOT/scripts/trpc-load/client.mjs" "http://127.0.0.1:$APP_PORT" "$WORK" | tee "$WORK/client.log"
echo "== server SDK flush: $(curl -fs "http://127.0.0.1:$APP_PORT/__flush")"

echo "== verify (waits for the worker: grouping, then the causal links after their 30 s delay)"
TRPC_LOAD_WORK="$WORK" PGBIN="$PGBIN" python3 "$ROOT/scripts/trpc-load-check.py"
