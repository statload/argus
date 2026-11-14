#!/usr/bin/env bash
# The backup of a local capacity run, shaped like deploy/backup.sh (custom-format dump, compression 6,
# plus the artifact blobs): prints the backup's size in bytes on its last line.
#   local-backup.sh PGBIN OWNER_URL DATA_DIR OUT_DIR
set -euo pipefail
PGBIN="$1"; URL="$2"; DATA="$3"; OUT="$4"
rm -rf "$OUT"; mkdir -p "$OUT"
"$PGBIN/pg_dump" --format=custom --compress=6 -f "$OUT/argus.pgdump" "$URL"
tar -C "$DATA" -cf "$OUT/blobs.tar" blobs
echo "$(($(du -sk "$OUT" | cut -f1) * 1024))"
