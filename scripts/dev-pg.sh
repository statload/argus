#!/usr/bin/env bash
# Local throwaway Postgres for development and integration tests (no Docker needed).
# Usage: scripts/dev-pg.sh start|stop|reset|url
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PGBIN="${PGBIN:-$(dirname "$(command -v pg_ctl 2>/dev/null || echo /opt/homebrew/opt/postgresql@18/bin/pg_ctl)")}"
DATA="$ROOT/.dev/pg"
PORT="${ARGUS_DEV_PG_PORT:-54329}"
case "${1:-start}" in
  start)
    if [ ! -d "$DATA" ]; then
      mkdir -p "$ROOT/.dev"
      "$PGBIN/initdb" -D "$DATA" -U postgres --auth=trust -E UTF8 --locale=C >/dev/null
    fi
    "$PGBIN/pg_isready" -q -h 127.0.0.1 -p "$PORT" || \
      "$PGBIN/pg_ctl" -D "$DATA" -o "-p $PORT -c listen_addresses=127.0.0.1 -c fsync=off -c max_connections=200" -l "$ROOT/.dev/pg.log" -w start >/dev/null
    "$PGBIN/psql" -h 127.0.0.1 -p "$PORT" -U postgres -tc "SELECT 1 FROM pg_database WHERE datname='argus'" | grep -q 1 || \
      "$PGBIN/createdb" -h 127.0.0.1 -p "$PORT" -U postgres argus
    echo "postgres://postgres@127.0.0.1:$PORT/argus"
    ;;
  stop) "$PGBIN/pg_ctl" -D "$DATA" -m fast stop ;;
  reset) "$PGBIN/pg_ctl" -D "$DATA" -m fast stop 2>/dev/null || true; rm -rf "$DATA"; exec "$0" start ;;
  url) echo "postgres://postgres@127.0.0.1:$PORT/argus" ;;
esac
