#!/usr/bin/env bash
# Restores a backup into a scratch database next to the live one and checks it is usable: the
# checksums, the dump restoring cleanly, the row counts the backup recorded, and every uploaded
# artifact's blob being in the archive. Does not touch production data. A full restore into
# another installation is `install.sh restore` (docs/operations.md).
#   ./restore-drill.sh /var/backups/argus/20261112T030000Z       (run in the install directory)
set -euo pipefail
cd "$(dirname "$0")"
SRC="${1:?usage: restore-drill.sh <backup dir>}"
SUM="$(command -v sha256sum || true)"; [ -n "$SUM" ] || SUM="shasum -a 256"
(cd "$SRC" && $SUM -c --quiet SHA256SUMS)
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"; docker compose exec -T postgres psql -U argus_owner -d postgres -q -c "DROP DATABASE IF EXISTS argus_restore_drill" >/dev/null 2>&1 || true' EXIT
psql_() { docker compose exec -T postgres psql -U argus_owner -v ON_ERROR_STOP=1 -q "$@"; }
psql_ -d postgres -c "DROP DATABASE IF EXISTS argus_restore_drill" -c "CREATE DATABASE argus_restore_drill"
docker compose exec -T postgres pg_restore -U argus_owner -d argus_restore_drill --no-owner --exit-on-error <"$SRC/argus.pgdump"
# Keep identical to counts_sql in install.sh and COUNTS_SQL in backup.sh.
COUNTS_SQL="SELECT * FROM (VALUES ('artifacts_uploaded', (SELECT count(*) FROM artifacts WHERE state = 'uploaded')), ('deletions_completed', (SELECT count(*) FROM deletion_requests WHERE state = 'completed')), ('events', (SELECT count(*) FROM events)), ('issues', (SELECT count(*) FROM issues)), ('projects', (SELECT count(*) FROM projects)), ('tombstones', (SELECT count(*) FROM subject_tombstones)), ('users', (SELECT count(*) FROM users))) c(name, n) ORDER BY name"
psql_ -d argus_restore_drill -At -F= -c "$COUNTS_SQL" >"$WORK/restored"
echo "schema version $(psql_ -d argus_restore_drill -At -c 'SELECT max(version) FROM _argus_migrations'); restored rows: $(tr '\n' ' ' <"$WORK/restored")"
FAILED=0
if [ -f "$SRC/MANIFEST" ]; then
  sed -n 's/^count_//p' "$SRC/MANIFEST" >"$WORK/recorded"
  if cmp -s "$WORK/restored" "$WORK/recorded"; then echo "ok: row counts equal the ones recorded at backup time"; else echo "FAIL: row counts differ from MANIFEST"; diff "$WORK/recorded" "$WORK/restored" || true; FAILED=1; fi
fi
# Every uploaded artifact row must have its blob in the archive.
psql_ -d argus_restore_drill -At -c "SELECT DISTINCT sha256 FROM artifacts WHERE state = 'uploaded'" | sort >"$WORK/db"
tar -tf "$SRC/blobs.tar" | awk -F/ 'length($NF)==64 {print $NF}' | sort -u >"$WORK/blobs"
MISSING=$(comm -23 "$WORK/db" "$WORK/blobs" | wc -l | tr -d ' ')
if [ "$MISSING" != "0" ]; then echo "FAIL: $MISSING artifact blobs missing from the backup"; FAILED=1; else echo "ok: all $(wc -l <"$WORK/db" | tr -d ' ') uploaded artifacts have their blob"; fi
[ "$FAILED" = 0 ] || exit 1
echo "restore drill ok"
