#!/usr/bin/env bash
# The capacity load run on this machine, end to end (docs/adr/0027): a Postgres cluster of its own
# with fsync ON, `argus server` and `argus worker` as two processes (the production shape), a stand-in
# model for triage, the load (run.py), a backup (pg_dump + blob archive) and the capacity report.
# Everything it starts it stops; the cluster's data dir is kept for inspection (delete it after).
#
#   scripts/capacity-load/local.sh OUT_DIR [run.py options…]
#
# Environment: ARGUS_BIN (default target/release/argus), CAP_PG_PORT (54484), CAP_PORT (56401, server),
# CAP_MODEL_PORT (56411), CAP_PROJECTS (4), CAP_PG_DATA (.dev/pg-capacity), CAP_LABEL (required: what this
# machine is and what else runs on it).
#
# A number from this script describes THIS machine under its current load; it is not a capacity figure
# for a server. The production-shape measurement is scripts/capacity-load/aws.sh.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${1:?usage: local.sh OUT_DIR [run.py options]}"; shift
ARGUS="${ARGUS_BIN:-$ROOT/target/release/argus}"
PG_PORT="${CAP_PG_PORT:-54484}"
PORT="${CAP_PORT:-56401}"
MODEL_PORT="${CAP_MODEL_PORT:-56411}"
PROJECTS="${CAP_PROJECTS:-4}"
PG_DATA="${CAP_PG_DATA:-$ROOT/.dev/pg-capacity}"
LABEL="${CAP_LABEL:?set CAP_LABEL to what this machine is and what else runs on it}"
PGBIN="${PGBIN:-$(dirname "$(command -v pg_ctl 2>/dev/null || echo /opt/homebrew/opt/postgresql@18/bin/pg_ctl)")}"
[ -x "$ARGUS" ] || { echo "no argus binary at $ARGUS (cargo build --release -p argus-cli)"; exit 1; }
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
DATA_DIR="$OUT/data"
mkdir -p "$DATA_DIR"
PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  for p in "${PIDS[@]}"; do wait "$p" 2>/dev/null || true; done
  ARGUS_DEV_PG_PORT="$PG_PORT" ARGUS_DEV_PG_DATA="$PG_DATA" "$ROOT/scripts/dev-pg.sh" stop >/dev/null 2>&1 || true
}
trap cleanup EXIT

# A fresh cluster with fsync on (the default dev cluster runs with fsync off and is not touched).
ARGUS_DEV_PG_PORT="$PG_PORT" ARGUS_DEV_PG_DATA="$PG_DATA" "$ROOT/scripts/dev-pg.sh" stop >/dev/null 2>&1 || true
rm -rf "$PG_DATA"
ARGUS_DEV_PG_PORT="$PG_PORT" ARGUS_DEV_PG_DATA="$PG_DATA" ARGUS_DEV_PG_FSYNC=on "$ROOT/scripts/dev-pg.sh" start >/dev/null
OWNER="postgres://postgres@127.0.0.1:$PG_PORT/argus"
APP_PW="capacity-$(head -c 8 /dev/urandom | od -An -tx1 | tr -d ' \n')"
ARGUS_APP_DB_PASSWORD="$APP_PW" "$ARGUS" migrate --migrate-database-url "$OWNER" --set-app-password >/dev/null
APP="postgres://argus_app:$APP_PW@127.0.0.1:$PG_PORT/argus"
: >"$OUT/keys.jsonl"
for i in $(seq 1 "$PROJECTS"); do
  ARGUS_DATABASE_URL="$APP" "$ARGUS" bootstrap --project "load$i" --public-url "http://127.0.0.1:$PORT" --json | tail -1 >>"$OUT/keys.jsonl"
done
chmod 600 "$OUT/keys.jsonl"

python3 -I "$ROOT/scripts/capacity-load/fake_model.py" --port "$MODEL_PORT" --latency 3 >"$OUT/fake-model.log" 2>&1 &
PIDS+=($!)
export ARGUS_DATABASE_URL="$APP" ARGUS_DATA_DIR="$DATA_DIR" ARGUS_BIND="127.0.0.1:$PORT" ARGUS_INSECURE_COOKIES=true ARGUS_LOG_FORMAT=json \
  ARGUS_TRIAGE_ANTHROPIC_API_KEY=capacity-fake ARGUS_TRIAGE_ANTHROPIC_BASE_URL="http://127.0.0.1:$MODEL_PORT"
"$ARGUS" server >"$OUT/server.log" 2>&1 &
SERVER=$!; PIDS+=("$SERVER")
"$ARGUS" worker >"$OUT/worker.log" 2>&1 &
WORKER=$!; PIDS+=("$WORKER")
for _ in $(seq 1 100); do curl -fsS "http://127.0.0.1:$PORT/ready" >/dev/null 2>&1 && break; sleep 0.2; done
curl -fsS "http://127.0.0.1:$PORT/ready" >/dev/null || { tail -5 "$OUT/server.log"; exit 1; }
PG_PID="$(head -1 "$PG_DATA/postmaster.pid")"

python3 -I "$ROOT/scripts/capacity-load/run.py" --url "http://127.0.0.1:$PORT" --keys "$OUT/keys.jsonl" \
  --psql "$PGBIN/psql $OWNER" --mem-pids "server=$SERVER,worker=$WORKER,postgres=$PG_PID" \
  --disk-cmd "df -Pk $DATA_DIR" \
  --backup-cmd "'$ROOT/scripts/capacity-load/local-backup.sh' '$PGBIN' '$OWNER' '$DATA_DIR' '$OUT/backup'" \
  --out "$OUT" --label "$LABEL" "$@"

ARGUS_DATABASE_URL="$APP" "$ARGUS" capacity --profile "$OUT/results.json" >"$OUT/capacity.md"
ARGUS_DATABASE_URL="$APP" "$ARGUS" capacity --profile "$OUT/results.json" --format json >"$OUT/capacity.json"
ARGUS_DATABASE_URL="$APP" "$ARGUS" alarms >"$OUT/alarms.txt" || true
ARGUS_DATABASE_URL="$APP" "$ARGUS" jobs metrics --minutes 600 >"$OUT/job-metrics.jsonl"
echo "results: $OUT/results.md, $OUT/capacity.md"
