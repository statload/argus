#!/usr/bin/env bash
# P1 acceptance against REAL libraries: Next.js (next build / next start), tRPC, BullMQ, Chrome.
# Builds examples/next-trpc, uploads its real source maps, triggers every failure path and
# asserts what Argus recorded (scripts/p1-real-e2e-check.py). Then measures Web Vitals in real
# Chrome (scripts/p1-drive-vitals.mjs): real input, a client-side navigation, tab close / hide.
#
# The browser gets its DSN at RUNTIME: the build has no DSN in it (asserted below), `next start`
# is given ARGUS_BROWSER_DSN and the root layout renders it into a meta tag.
#
# One tRPC procedure runs real statements against a real PostgreSQL through `@getargus/node/pg`
# and fails with a statement timeout; the checker asserts the causal chain query → error, the
# dependency context, and — from a dump of everything the server stored for the project — that
# neither the bind parameter nor the inline literal of those statements arrived anywhere.
#
# Needs: a running Argus (`argus all`) + its database env for `argus bootstrap`, Redis, Chrome,
# and a PostgreSQL the APP may use (APP_DATABASE_URL; default: database `postgres` of the cluster
# in ARGUS_MIGRATE_DATABASE_URL, which is also what the dump is read with).
#   scripts/dev-pg.sh start; (env from README "Run it locally"); ARGUS_BIND=127.0.0.1:8790 argus all &
#   redis-server --port 6390 --save "" &
#   ARGUS_URL=http://127.0.0.1:8790 ARGUS_DATABASE_URL=… ARGUS_MIGRATE_DATABASE_URL=… REDIS_PORT=6390 scripts/p1-real-e2e.sh
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/examples/next-trpc"
export PATH="$ROOT/target/debug:$PATH"
: "${ARGUS_URL:=http://127.0.0.1:8790}" "${REDIS_PORT:=6390}" "${APP_PORT:=3210}"
: "${ARGUS_MIGRATE_DATABASE_URL:?set ARGUS_MIGRATE_DATABASE_URL (the owner URL of the Argus database: the stored-data dump is read with it)}"
: "${APP_DATABASE_URL:=${ARGUS_MIGRATE_DATABASE_URL%/*}/postgres}"
PGBIN="${PGBIN:-$(dirname "$(command -v psql 2>/dev/null || echo /opt/homebrew/opt/postgresql@18/bin/psql)")}"
# What the app's statements carry and Argus must never see: a bind parameter and an inline literal.
export RESERVE_LISTING="L-reserve-7781" RESERVE_LITERAL="inline-lit-4417"
grep -qF "$RESERVE_LITERAL" "$APP/server/reserve.ts" || { echo "fixture changed: $RESERVE_LITERAL is not in server/reserve.ts"; exit 1; }
RUN="$(date +%s)"
WORK="$ROOT/.dev/p1-$RUN"; mkdir -p "$WORK"

argus bootstrap --project "p1-$RUN" --public-url "$ARGUS_URL" --json > "$WORK/project.json"
val() { python3 -c "import json,sys;print(json.load(open('$WORK/project.json'))['$1'])"; }
export ARGUS_DSN="$(val dsn)" ARGUS_UPLOAD_KEY="$(val upload_key)" ARGUS_API_KEY="$(val read_key)" ARGUS_PROJECT="p1-$RUN" ARGUS_URL
export ARGUS_ARTIFACT_SET_ID="next-$RUN" REDIS_PORT RUN_ID="$RUN"

cd "$APP"
echo "== build (real next build + worker bundle)"
rm -rf .next dist-worker .argus-spool
pnpm build:next > "$WORK/next-build.log" 2>&1 || { tail -30 "$WORK/next-build.log"; exit 1; }
pnpm build:worker > /dev/null
# One build for every environment: the ingest key must not be in what the browser downloads.
INGEST_KEY="$(python3 -c "import os,re;print(re.sub(r'^https?://([^@]+)@.*$', r'\1', os.environ['ARGUS_DSN']))")"
if grep -rqF "$INGEST_KEY" .next/static; then echo "the DSN was inlined into the client bundle at build time"; exit 1; fi
# The app passes no artifactSetId anywhere: the SDK entry points must have got the build's ids
# compiled in (withArgus → Next `env` → the literal inside the SDK), for browser, Node and Edge.
has_id() { grep -rlF --include='*.js' "$1" "$2" > /dev/null; }
has_id "$ARGUS_ARTIFACT_SET_ID" .next/static || { echo "the browser artifact set id is not in the client bundle"; exit 1; }
has_id "$ARGUS_ARTIFACT_SET_ID-node" .next/server/chunks || { echo "the server artifact set id is not in the Node server bundle"; exit 1; }
has_id "$ARGUS_ARTIFACT_SET_ID-node" .next/server/edge-instrumentation.js || { echo "the server artifact set id is not in the Edge instrumentation bundle"; exit 1; }

# The server must be able to process events that arrive BEFORE their maps: trigger one now.
echo "== upload artifacts"
node "$ROOT/packages/build-tools/bin/argus-build.cjs" upload next > "$WORK/upload.log" 2>&1 || { tail -20 "$WORK/upload.log"; exit 1; }
argus artifacts upload --set-id "$ARGUS_ARTIFACT_SET_ID-worker" --platform node --release worker@1.0.0 dist-worker >> "$WORK/upload.log" 2>&1

echo "== run"
# ARGUS_ENVIRONMENT reaches the browser only through the runtime meta tags (the checker asserts it).
# No artifact set id in the server's environment: only the compiled-in one can symbolicate.
ARGUS_BROWSER_DSN="$ARGUS_DSN" ARGUS_ENVIRONMENT=e2e-runtime ARGUS_ARTIFACT_SET_ID= APP_DATABASE_URL="$APP_DATABASE_URL" \
node node_modules/next/dist/bin/next start -p "$APP_PORT" > "$WORK/next.log" 2>&1 &
NEXT_PID=$!
trap 'kill $NEXT_PID 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do curl -fs -o /dev/null "http://127.0.0.1:$APP_PORT/" && break; sleep 0.2; done

curl -s -o /dev/null "http://127.0.0.1:$APP_PORT/rsc-boom"
curl -s -o /dev/null "http://127.0.0.1:$APP_PORT/api/boom"
# A real statement timeout in PostgreSQL below a tRPC procedure (server/reserve.ts).
curl -s -o "$WORK/reserve.json" -X POST -H 'content-type: application/json' -d "{\"listingId\":\"$RESERVE_LISTING\"}" "http://127.0.0.1:$APP_PORT/api/trpc/offer.reserve"
grep -q 'INTERNAL_SERVER_ERROR' "$WORK/reserve.json" || { echo "offer.reserve did not fail as expected:"; cat "$WORK/reserve.json"; exit 1; }
curl -fs "http://127.0.0.1:$APP_PORT/api/edge-ping" | grep -q '"runtime":"edge"' || { echo "the Edge route (and its instrumentation) does not run"; exit 1; }
node "$ROOT/scripts/p1-drive-browser.mjs" "http://127.0.0.1:$APP_PORT" "$WORK" | tee "$WORK/browser.log"
node "$ROOT/scripts/p1-drive-vitals.mjs" "http://127.0.0.1:$APP_PORT" "$WORK" | tee "$WORK/vitals.log"

export ARGUS_WORKER_ARTIFACT_SET_ID="$ARGUS_ARTIFACT_SET_ID-worker" ARGUS_SPOOL_DIR="$APP/.argus-spool"
node dist-worker/worker.mjs > "$WORK/worker.log" 2>&1; echo "worker exit=$?" | tee -a "$WORK/worker.log"
set +e
FATAL=1 node dist-worker/fatal.mjs > "$WORK/fatal.log" 2>&1; FATAL_EXIT=$?
set -e
node dist-worker/fatal.mjs >> "$WORK/fatal.log" 2>&1
sleep 4   # let the Argus worker drain

# Everything the server stored for this project, read past row level security with the owner
# role: event payloads, error projections, issue titles and the dependency tables.
"$PGBIN/psql" "$ARGUS_MIGRATE_DATABASE_URL" -At -v ON_ERROR_STOP=1 -v slug="p1-$RUN" > "$WORK/stored.txt" <<'SQL'
SELECT 'event ' || e.payload::text FROM events e JOIN projects p ON p.id = e.project_id WHERE p.slug = :'slug'
UNION ALL SELECT 'error ' || e.payload::text FROM error_events e JOIN projects p ON p.id = e.project_id WHERE p.slug = :'slug'
UNION ALL SELECT 'derived ' || e.derived::text FROM error_events e JOIN projects p ON p.id = e.project_id WHERE p.slug = :'slug' AND e.derived IS NOT NULL
UNION ALL SELECT 'issue ' || i.title || ' ' || COALESCE(i.culprit, '') FROM issues i JOIN projects p ON p.id = i.project_id WHERE p.slug = :'slug'
UNION ALL SELECT 'call ' || concat_ws(' ', c.fingerprint, c.system, c.operation, c.target, c.shape) FROM dependency_calls c JOIN projects p ON p.id = c.project_id WHERE p.slug = :'slug'
UNION ALL SELECT 'found ' || concat_ws(' ', d.fingerprint, d.relation, d.strength, d.rule, d.error_class) FROM dependency_occurrences d JOIN projects p ON p.id = d.project_id WHERE p.slug = :'slug'
UNION ALL SELECT 'rollup ' || concat_ws(' ', r.fingerprint, r.system, r.release, r.calls::text, r.errors::text) FROM dependency_rollups r JOIN projects p ON p.id = r.project_id WHERE p.slug = :'slug';
SQL

echo "== verify"
P1_WORK="$WORK" FATAL_EXIT=$FATAL_EXIT python3 "$ROOT/scripts/p1-real-e2e-check.py"
