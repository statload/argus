#!/usr/bin/env bash
# A throwaway Argus for the dashboard check (G15): its own Postgres cluster, server + worker serving the built
# dashboard, three projects (shop, bulk, empty), an owner and a viewer login. Prints nothing secret to stdout;
# keys are written to $OUT/keys.jsonl (mode 600).
#
#   scripts/dashboard-check/server.sh start OUT_DIR    # then seed.py --url http://127.0.0.1:$PORT --keys OUT_DIR/keys.jsonl
#   scripts/dashboard-check/server.sh stop OUT_DIR
#
# Env: ARGUS_BIN (default target/debug/argus), DC_PG_PORT (54489), DC_PORT (56701),
#      DC_PASSWORD (login password of both users, default "dashboard-check-pw"),
#      DC_PG_URL (superuser URL of a Postgres that is already running, e.g. postgres://postgres@127.0.0.1:54502: then no
#      cluster of its own is started; a fresh database DC_PG_DB (default argus_dc) is made there and dropped on stop. The
#      runtime role argus_app is cluster-wide: on a shared cluster it gets the password the e2e tests set,
#      DC_APP_PW (default argus_app_test), so a concurrent test run is not locked out).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CMD="${1:?usage: server.sh start|stop OUT_DIR}"
OUT="${2:?usage: server.sh start|stop OUT_DIR}"
ARGUS="${ARGUS_BIN:-$ROOT/target/debug/argus}"
PG_PORT="${DC_PG_PORT:-54489}"
PORT="${DC_PORT:-56701}"
PG_DATA="$OUT/pg"
PG_URL="${DC_PG_URL:-}"
PG_DB="${DC_PG_DB:-argus_dc}"
PGBIN="${PGBIN:-$(dirname "$(command -v pg_ctl 2>/dev/null || echo /opt/homebrew/opt/postgresql@18/bin/pg_ctl)")}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"

stop() {
  for f in server worker; do
    if [ -f "$OUT/$f.pid" ]; then kill "$(cat "$OUT/$f.pid")" 2>/dev/null || true; rm -f "$OUT/$f.pid"; fi
  done
  if [ -n "$PG_URL" ]; then
    "$PGBIN/psql" -q "$PG_URL/postgres" -c "DROP DATABASE IF EXISTS $PG_DB WITH (FORCE)" >/dev/null 2>&1 || true
  else
    ARGUS_DEV_PG_PORT="$PG_PORT" ARGUS_DEV_PG_DATA="$PG_DATA" "$ROOT/scripts/dev-pg.sh" stop >/dev/null 2>&1 || true
  fi
}

case "$CMD" in
  stop) stop; exit 0 ;;
  start) ;;
  *) echo "usage: server.sh start|stop OUT_DIR"; exit 2 ;;
esac

[ -x "$ARGUS" ] || { echo "no argus binary at $ARGUS (cargo build -p argus-cli)"; exit 1; }
[ -f "$ROOT/apps/dashboard/dist/index.html" ] || { echo "build the dashboard first: pnpm --filter @argus/dashboard build"; exit 1; }
stop
rm -rf "$PG_DATA" "$OUT/data"
if [ -n "$PG_URL" ]; then
  "$PGBIN/psql" -q "$PG_URL/postgres" -c "CREATE DATABASE $PG_DB" >/dev/null
  OWNER="$PG_URL/$PG_DB"
  APP_PW="${DC_APP_PW:-argus_app_test}"
  HOST_PORT="${PG_URL##*@}"
else
  ARGUS_DEV_PG_PORT="$PG_PORT" ARGUS_DEV_PG_DATA="$PG_DATA" "$ROOT/scripts/dev-pg.sh" start >/dev/null
  PG_DB=argus
  OWNER="postgres://postgres@127.0.0.1:$PG_PORT/$PG_DB"
  APP_PW="dc-$(head -c 8 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  HOST_PORT="127.0.0.1:$PG_PORT"
fi
ARGUS_APP_DB_PASSWORD="$APP_PW" "$ARGUS" migrate --migrate-database-url "$OWNER" --set-app-password >/dev/null
APP="postgres://argus_app:$APP_PW@$HOST_PORT/$PG_DB"
PW="${DC_PASSWORD:-dashboard-check-pw}"
: >"$OUT/keys.jsonl"
chmod 600 "$OUT/keys.jsonl"
ARGUS_DATABASE_URL="$APP" ARGUS_ADMIN_PASSWORD="$PW" "$ARGUS" bootstrap --project shop --project-name "Shop" --admin-email owner@example.test \
  --public-url "http://127.0.0.1:$PORT" --json | tail -1 >>"$OUT/keys.jsonl"
ARGUS_DATABASE_URL="$APP" "$ARGUS" bootstrap --project bulk --project-name "Bulk import" --public-url "http://127.0.0.1:$PORT" --json | tail -1 >>"$OUT/keys.jsonl"
ARGUS_DATABASE_URL="$APP" ARGUS_ADMIN_PASSWORD="$PW" "$ARGUS" bootstrap --project empty --project-name "Empty" --admin-email viewer@example.test \
  --public-url "http://127.0.0.1:$PORT" --json | tail -1 >>"$OUT/keys.jsonl"
"$PGBIN/psql" -q "$OWNER" -c "UPDATE memberships SET role = 'viewer' WHERE user_id = (SELECT id FROM users WHERE email = 'viewer@example.test')" >/dev/null

mkdir -p "$OUT/data"
export ARGUS_DATABASE_URL="$APP" ARGUS_DATA_DIR="$OUT/data" ARGUS_BIND="127.0.0.1:$PORT" ARGUS_INSECURE_COOKIES=true \
  ARGUS_PUBLIC_URL="http://127.0.0.1:$PORT" ARGUS_DASHBOARD_DIR="$ROOT/apps/dashboard/dist"
"$ARGUS" server >"$OUT/server.log" 2>&1 &
echo $! >"$OUT/server.pid"
"$ARGUS" worker >"$OUT/worker.log" 2>&1 &
echo $! >"$OUT/worker.pid"
for _ in $(seq 1 150); do curl -fsS "http://127.0.0.1:$PORT/ready" >/dev/null 2>&1 && break; sleep 0.2; done
curl -fsS "http://127.0.0.1:$PORT/ready" >/dev/null || { tail -5 "$OUT/server.log"; exit 1; }
echo "argus on http://127.0.0.1:$PORT (owner@example.test / viewer@example.test), keys in $OUT/keys.jsonl"
