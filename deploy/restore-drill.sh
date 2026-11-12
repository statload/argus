#!/usr/bin/env bash
# Restores a backup into a scratch database and checks it is usable. Does not touch production data.
#   deploy/restore-drill.sh ./backups/20261112T030000Z
set -euo pipefail
cd "$(dirname "$0")"
SRC="${1:?usage: restore-drill.sh <backup dir>}"
SUM="$(command -v sha256sum || true)"; [ -n "$SUM" ] || SUM="shasum -a 256"
( cd "$SRC" && $SUM -c SHA256SUMS )
docker compose exec -T postgres psql -U argus_owner -d postgres -c "DROP DATABASE IF EXISTS argus_restore_drill" -c "CREATE DATABASE argus_restore_drill"
docker compose exec -T postgres pg_restore -U argus_owner -d argus_restore_drill --no-owner < "$SRC/argus.pgdump"
docker compose exec -T postgres psql -U argus_owner -d argus_restore_drill -v ON_ERROR_STOP=1 -c "
  SELECT (SELECT max(version) FROM _argus_migrations) AS schema_version,
         (SELECT count(*) FROM projects) AS projects,
         (SELECT count(*) FROM issues) AS issues,
         (SELECT count(*) FROM artifacts WHERE state = 'uploaded') AS artifacts,
         (SELECT count(*) FROM deletion_requests WHERE state = 'completed') AS deletions_to_replay;"
# Every uploaded artifact row must have its blob in the archive.
docker compose exec -T postgres psql -U argus_owner -d argus_restore_drill -At -c "SELECT DISTINCT sha256 FROM artifacts WHERE state = 'uploaded'" | sort > /tmp/argus-drill-db.txt
tar -tf "$SRC/blobs.tar" | awk -F/ 'length($NF)==64 {print $NF}' | sort -u > /tmp/argus-drill-blobs.txt
MISSING=$(comm -23 /tmp/argus-drill-db.txt /tmp/argus-drill-blobs.txt | wc -l | tr -d ' ')
docker compose exec -T postgres psql -U argus_owner -d postgres -c "DROP DATABASE argus_restore_drill"
if [ "$MISSING" != "0" ]; then echo "FAIL: $MISSING artifact blobs missing from the backup"; exit 1; fi
echo "restore drill ok. After a real restore, re-apply deletion requests newer than the backup (subjects deleted after the dump come back otherwise)."
