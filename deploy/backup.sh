#!/usr/bin/env bash
# Daily backup: database dump + artifact blobs, taken together so artifact metadata and object
# contents stay consistent (RFC §21). Starting target: RPO 24 h. A backup that has never been
# restored is not a backup — run deploy/restore-drill.sh regularly.
#
#   BACKUP_DIR=/var/backups/argus KEEP_DAYS=14 deploy/backup.sh
set -euo pipefail
cd "$(dirname "$0")"
BACKUP_DIR="${BACKUP_DIR:-./backups}"
KEEP_DAYS="${KEEP_DAYS:-14}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
OUT="$BACKUP_DIR/$STAMP"
mkdir -p "$OUT"

docker compose exec -T postgres pg_dump -U argus_owner -d argus --format=custom --compress=6 > "$OUT/argus.pgdump"
# Blobs are content-addressed and immutable: a plain archive is consistent with any later dump.
docker compose run --rm --no-deps -T --entrypoint tar server -C /var/lib/argus/data -cf - blobs > "$OUT/blobs.tar"
( cd "$OUT" && shasum -a 256 argus.pgdump blobs.tar > SHA256SUMS )
echo "backup written to $OUT"

find "$BACKUP_DIR" -mindepth 1 -maxdepth 1 -type d -mtime +"$KEEP_DAYS" -exec rm -rf {} +
