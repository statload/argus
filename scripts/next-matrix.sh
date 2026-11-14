#!/usr/bin/env bash
# G8 acceptance: the Next.js / browser matrix (scripts/next-matrix/matrix.json) against real
# production builds of examples/next-matrix: webpack, Turbopack, `output: 'standalone'` (both
# bundlers) and `serverExternalPackages`; Node and Edge runtime; Chromium, Firefox and WebKit
# (Playwright). Every cell goes from a real `next build` (maps uploaded by withArgus) and a real
# server to the source line Argus resolved. Results: $NEXT_MATRIX_OUT/results.{json,md}.
#
# This script owns the Argus side: a fresh database on the given Postgres, `argus migrate`,
# `argus server` and `argus worker` as separate processes. scripts/next-matrix/run.mjs does the rest.
#
# Needs: Postgres (scripts/dev-pg.sh, or a CI service), `cargo build -p argus-cli` (target/debug/argus),
# the SDKs built (pnpm -r build or pnpm --filter "./packages/*" build), `pnpm install` (the example and
# Playwright), and the browsers: `pnpm --filter @argus-examples/next-matrix exec playwright install
# chromium firefox webkit` (add `--with-deps` on Linux).
#   ARGUS_DEV_PG_PORT=54481 scripts/dev-pg.sh start
#   PG_PORT=54481 scripts/next-matrix.sh                       # everything
#   PG_PORT=54481 MATRIX_BUILDS=webpack MATRIX_ENGINES=chromium scripts/next-matrix.sh
# CI (.github/workflows/next-matrix.yml, called by ci.yml or run by hand with filters) sets PG_URL to its
# service and MATRIX_CI=1.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
: "${PG_PORT:=54481}" "${ARGUS_PORT:=56100}" "${APP_PORT:=56110}" "${PROXY_PORT:=56111}"
: "${PG_URL:=postgres://postgres@127.0.0.1:$PG_PORT}"
ARGUS_BIN="${ARGUS_BIN:-$ROOT/target/debug/argus}"
PSQL="$(command -v psql 2>/dev/null || echo /opt/homebrew/opt/postgresql@18/bin/psql)"
RUN="$(date +%s)"
OUT="${NEXT_MATRIX_OUT:-$ROOT/.dev/next-matrix-$RUN}"
mkdir -p "$OUT/data"
[ -x "$ARGUS_BIN" ] || { echo "no argus binary at $ARGUS_BIN (cargo build -p argus-cli)"; exit 1; }
[ -f "$ROOT/packages/sdk-core/dist/index.js" ] || { echo "the SDKs are not built (pnpm --filter \"./packages/*\" build)"; exit 1; }
for port in "$ARGUS_PORT" "$APP_PORT" "$PROXY_PORT"; do
  if lsof -ti "tcp:$port" -sTCP:LISTEN > /dev/null 2>&1; then echo "port $port is in use"; exit 1; fi
done

PIDS=()
cleanup() {
  for p in "${PIDS[@]:-}"; do [ -n "$p" ] && kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
}
trap cleanup EXIT

DB="argus_next_matrix_$RUN"
"$PSQL" "$PG_URL/postgres" -v ON_ERROR_STOP=1 -qc "CREATE DATABASE $DB" > /dev/null
export ARGUS_MIGRATE_DATABASE_URL="$PG_URL/$DB" ARGUS_APP_DB_PASSWORD=argus_app_matrix
# The app role connects with a password: same host and port as the owner URL, other credentials.
APP_URL="$(python3 -c 'import sys,urllib.parse as u;p=u.urlsplit(sys.argv[1]);print(u.urlunsplit((p.scheme,"argus_app:argus_app_matrix@"+p.hostname+":"+str(p.port or 5432),p.path,"","")))' "$PG_URL/$DB")"
export ARGUS_DATABASE_URL="$APP_URL" ARGUS_DATA_DIR="$OUT/data"
export ARGUS_URL="http://127.0.0.1:$ARGUS_PORT" ARGUS_BIN NEXT_MATRIX_OUT="$OUT" MATRIX_RUN_ID="$RUN" APP_PORT PROXY_PORT
"$ARGUS_BIN" migrate --set-app-password > "$OUT/migrate.log"
ARGUS_BIND="127.0.0.1:$ARGUS_PORT" "$ARGUS_BIN" server > "$OUT/argus-server.log" 2>&1 & PIDS+=($!)
"$ARGUS_BIN" worker --no-maintenance > "$OUT/argus-worker.log" 2>&1 & PIDS+=($!)
for _ in $(seq 1 100); do curl -fs -o /dev/null "$ARGUS_URL/health" && break; sleep 0.2; done
curl -fs -o /dev/null "$ARGUS_URL/health" || { echo "argus server did not start"; tail -20 "$OUT/argus-server.log"; exit 1; }

node "$ROOT/scripts/next-matrix/run.mjs"
