#!/usr/bin/env bash
# G13 acceptance (docs/adr/0030): a real regression in one release, a general backend outage, low
# traffic and telemetry loss (ingest refusals, SDK drops) — plus a healthy control — each in its
# own project of a REAL Argus server and worker, driven through the real SDK
# (scripts/release-scenarios/drive.mjs, situations in scenarios.json). Then
# scripts/release-scenarios/check.py reads release health, the signal / error verdicts and fix
# verification back through the API and asserts that each situation is named correctly and that
# none of the look-alikes is called a regression.
#
# Time: verdicts compare hour buckets. "Yesterday" cannot be ingested, so the old release's
# traffic is sent first and its rollup rows are then moved 30 hours back (as the e2e tests'
# `age` does); everything else happens in the current hour.
#
# Needs: Postgres (scripts/dev-pg.sh), `cargo build -p argus-cli` (target/debug/argus),
# `pnpm --filter @getargus/core build`.
#   ARGUS_DEV_PG_PORT=54491 scripts/dev-pg.sh start
#   PG_PORT=54491 scripts/release-scenarios.sh
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$ROOT/target/debug:$PATH"
: "${PG_PORT:=54491}" "${ARGUS_PORT:=56920}"
PGBIN="${PGBIN:-$(dirname "$(command -v psql 2>/dev/null || echo /opt/homebrew/opt/postgresql@18/bin/psql)")}"
RUN="$(date +%s)"
WORK="${RS_WORK:-$ROOT/.dev/release-scenarios-$RUN}"
mkdir -p "$WORK/data"
PIDS=()
cleanup() {
  for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
}
trap cleanup EXIT

if lsof -ti "tcp:$ARGUS_PORT" -sTCP:LISTEN > /dev/null 2>&1; then echo "port $ARGUS_PORT is in use"; exit 1; fi
# Verdicts are per hour bucket and a run takes about ten minutes: one that would straddle the top
# of the hour waits for it.
INTO_HOUR=$(( $(date +%s) % 3600 ))
if [ "$INTO_HOUR" -gt 2700 ]; then echo "waiting $(( 3600 - INTO_HOUR + 5 )) s for the next hour"; sleep $(( 3600 - INTO_HOUR + 5 )); fi

DB="argus_release_scenarios_$RUN"
"$PGBIN/createdb" -h 127.0.0.1 -p "$PG_PORT" -U postgres "$DB"
export ARGUS_MIGRATE_DATABASE_URL="postgres://postgres@127.0.0.1:$PG_PORT/$DB" ARGUS_APP_DB_PASSWORD=argus_app_test
export ARGUS_DATABASE_URL="postgres://argus_app:argus_app_test@127.0.0.1:$PG_PORT/$DB" ARGUS_DATA_DIR="$WORK/data"
export ARGUS_URL="http://127.0.0.1:$ARGUS_PORT" RS_WORK="$WORK" PSQL="$PGBIN/psql -h 127.0.0.1 -p $PG_PORT -U postgres -d $DB"
argus migrate --set-app-password > "$WORK/migrate.log"

SITUATIONS="$(python3 -c "import json,sys;print(' '.join(json.load(open(sys.argv[1]))['situations']))" "$ROOT/scripts/release-scenarios/scenarios.json")"
echo "{" > "$WORK/projects.json"
first=1
for s in $SITUATIONS; do
  argus bootstrap --project "rs-${s//_/-}" --public-url "$ARGUS_URL" --json > "$WORK/project-$s.json"
  if [ "$first" -eq 0 ]; then echo "," >> "$WORK/projects.json"; fi
  first=0
  printf '"%s": %s' "$s" "$(cat "$WORK/project-$s.json")" >> "$WORK/projects.json"
done
echo "}" >> "$WORK/projects.json"
dsn() { python3 -c "import json,sys;print(json.load(open(sys.argv[1]))[sys.argv[2]]['dsn'])" "$WORK/projects.json" "$1"; }

ARGUS_BIND="127.0.0.1:$ARGUS_PORT" ARGUS_INGEST_RATE=100000 ARGUS_INGEST_BURST=100000 argus server > "$WORK/server.log" 2>&1 &
PIDS+=($!)
argus worker --no-maintenance > "$WORK/worker.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 1 100); do curl -fs -o /dev/null "$ARGUS_URL/health" && break; sleep 0.2; done
curl -fs -o /dev/null "$ARGUS_URL/health" || { echo "argus server did not start"; tail -20 "$WORK/server.log"; exit 1; }

echo "== history: the old release, then moved 30 hours back"
for s in $SITUATIONS; do node "$ROOT/scripts/release-scenarios/drive.mjs" "$s" history "$(dsn "$s")" "$WORK/sent-$s-history.json"; done
python3 "$ROOT/scripts/release-scenarios/check.py" idle
python3 "$ROOT/scripts/release-scenarios/check.py" age 30
python3 "$ROOT/scripts/release-scenarios/check.py" prepare

echo "== now: both releases in the current hour"
for s in $SITUATIONS; do node "$ROOT/scripts/release-scenarios/drive.mjs" "$s" now "$(dsn "$s")" "$WORK/sent-$s-now.json"; done

echo "== verify (waits for abandonment deadlines, the sweeper and the evaluation debounce)"
python3 "$ROOT/scripts/release-scenarios/check.py" verify | tee "$WORK/verify.log"
