#!/usr/bin/env bash
# Backup of one installation: database dump + artifact blobs + configuration, taken together so
# artifact metadata and object contents stay consistent (RFC §21). Starting target: RPO 24 h.
# A backup that has never been restored is not a backup: restore-drill.sh checks one, and
# `install.sh restore` restores one into another installation (docs/operations.md).
#
#   BACKUP_DIR=/var/backups/argus KEEP_DAYS=14 ./backup.sh       (run in the install directory)
#   BACKUP_S3_URI=s3://bucket/prefix …    also copy the backup off the machine (the aws CLI, or the
#                                         pinned amazon/aws-cli image, with the host's credentials);
#                                         local copies are then kept KEEP_LOCAL_DAYS (2).
#   BACKUP_INCLUDE_CONFIG=0               leave out config.tar (.env with the dashboard password,
#                                         bootstrap.json with the project keys). Without it a
#                                         restore elsewhere needs those from you.
#
# Output: <dir>/argus.pgdump, blobs.tar, config.tar, MANIFEST (version, start time, row counts of
# the dumped snapshot), SHA256SUMS. Everything is mode 600: the dump holds all event data.
#
# Outcome markers for the alarm (`install.sh alarm-check`, docs/adr/0027): $BACKUP_DIR/.last-success
# ("<epoch> <dir> <bytes>") when everything, the off-site copy included, succeeded;
# $BACKUP_DIR/.last-failure ("<epoch> exit=<code>") when it exited with an error at any step.
set -euo pipefail
cd "$(dirname "$0")"
BACKUP_DIR="${BACKUP_DIR:-/var/backups/argus}"
KEEP_DAYS="${KEEP_DAYS:-14}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
OUT="${BACKUP_OUT:-$BACKUP_DIR/$STAMP}"
AWS_IMAGE="amazon/aws-cli:2.39.7"
umask 077
mkdir -p "$BACKUP_DIR" "$OUT"
on_exit() {
  local code=$?
  if [ "$code" != 0 ]; then
    printf '%s exit=%s\n' "$(date -u +%s)" "$code" >"$BACKUP_DIR/.last-failure.tmp" && mv -f "$BACKUP_DIR/.last-failure.tmp" "$BACKUP_DIR/.last-failure"
  fi
}
trap on_exit EXIT

# The row counts restore compares against. Keep identical to counts_sql in install.sh.
COUNTS_SQL="SELECT * FROM (VALUES ('artifacts_uploaded', (SELECT count(*) FROM artifacts WHERE state = 'uploaded')), ('deletions_completed', (SELECT count(*) FROM deletion_requests WHERE state = 'completed')), ('events', (SELECT count(*) FROM events)), ('issues', (SELECT count(*) FROM issues)), ('projects', (SELECT count(*) FROM projects)), ('tombstones', (SELECT count(*) FROM subject_tombstones)), ('users', (SELECT count(*) FROM users))) c(name, n) ORDER BY name"

# One snapshot for the dump and the counts: a session exports it and stays open while pg_dump
# reads from it, so MANIFEST describes exactly what argus.pgdump contains.
coproc PG { docker compose exec -T postgres psql -U argus_owner -d argus -At -q -v ON_ERROR_STOP=1 2>&1; }
printf '%s\n' "BEGIN ISOLATION LEVEL REPEATABLE READ;" "SELECT pg_export_snapshot() || '|' || to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"');" >&"${PG[1]}"
IFS='|' read -r -t 60 SNAP STARTED <&"${PG[0]}" || { echo "could not open a snapshot session with postgres"; exit 1; }
case "$SNAP" in *-*) ;; *) echo "postgres did not export a snapshot: $SNAP $STARTED"; exit 1 ;; esac
docker compose exec -T postgres pg_dump -U argus_owner -d argus --snapshot="$SNAP" --format=custom --compress=6 >"$OUT/argus.pgdump"
printf '%s\n' "SELECT string_agg(name || '=' || n, ' ' ORDER BY name) FROM ($COUNTS_SQL) x;" >&"${PG[1]}"
read -r -t 120 COUNTS <&"${PG[0]}" || { echo "could not read the row counts"; exit 1; }
printf '%s\n' "COMMIT;" >&"${PG[1]}"
eval "exec ${PG[1]}>&-"
wait "$PG_PID" || true

# Blobs are content-addressed and immutable: an archive taken after the dump holds every blob the
# dump references (and perhaps a few newer ones, which are harmless).
docker compose run --rm --no-deps -T --entrypoint tar server -C /var/lib/argus/data -cf - blobs >"$OUT/blobs.tar"
FILES="argus.pgdump blobs.tar"
if [ "${BACKUP_INCLUDE_CONFIG:-1}" = 1 ]; then
  CONFIG=""
  for f in .env bootstrap.json release.env; do [ -f "$f" ] && CONFIG="$CONFIG $f"; done
  # shellcheck disable=SC2086 # the list is file names without spaces
  tar -cf "$OUT/config.tar" $CONFIG
  FILES="$FILES config.tar"
fi
{
  echo "version=$(sed -n 's/^ARGUS_VERSION=//p' .env | tail -1)"
  echo "image=$(sed -n 's/^ARGUS_IMAGE=//p' .env | tail -1)"
  echo "started_at=$STARTED"
  echo "host=$(hostname)"
  for c in $COUNTS; do echo "count_$c"; done
} >"$OUT/MANIFEST"
FILES="$FILES MANIFEST"
SUM="$(command -v sha256sum || true)"; [ -n "$SUM" ] || SUM="shasum -a 256"
# shellcheck disable=SC2086
(cd "$OUT" && $SUM $FILES >SHA256SUMS)
echo "backup written to $OUT ($(du -sh "$OUT" | cut -f1); snapshot $STARTED)"

if [ -n "${BACKUP_S3_URI:-}" ]; then
  # A backup on the disk it protects is lost with it: the copy in the bucket is the real one.
  DEST="${BACKUP_S3_URI%/}/$(basename "$OUT")/"
  if command -v aws >/dev/null; then
    aws s3 cp --only-show-errors --recursive "$OUT" "$DEST"
  else
    docker run --rm --network host -e AWS_DEFAULT_REGION -e AWS_REGION -v "$OUT:/backup:ro" "$AWS_IMAGE" s3 cp --only-show-errors --recursive /backup "$DEST"
  fi
  echo "backup copied to $DEST"
  KEEP_DAYS="${KEEP_LOCAL_DAYS:-2}"
fi
find "$BACKUP_DIR" -mindepth 1 -maxdepth 1 -type d -mtime +"$KEEP_DAYS" -exec rm -rf {} +
printf '%s %s %s\n' "$(date -u +%s)" "$OUT" "$(($(du -sk "$OUT" | cut -f1) * 1024))" >"$BACKUP_DIR/.last-success.tmp"
mv -f "$BACKUP_DIR/.last-success.tmp" "$BACKUP_DIR/.last-success"
