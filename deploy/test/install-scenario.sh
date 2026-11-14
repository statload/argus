#!/usr/bin/env bash
# The install / second run / upgrade / rollback / restore scenario, run ON the machine under
# test as root. Two drivers run it: .github/workflows/install-test.yml (fresh GitHub-hosted VMs)
# and deploy/test/aws-install-test.sh (empty EC2 machines). docs/operations.md, G4.
#
#   install-scenario.sh a <next-bundle-dir> <evidence-dir> <domain>
#       check -> fresh install of NEXT -> second run changes nothing -> data -> backups + alarm.
#       Writes <evidence-dir>/results.env (kept event, artifact set, deleted subject, backup dir).
#   install-scenario.sh c <prev-bundle-dir> <next-bundle-dir> <evidence-dir> <domain> <backup-of-a> <results-of-a>
#       fresh install of PREV -> data -> upgrade failing in a migration -> rollback -> upgrade ->
#       data checks -> rollback of a good upgrade (deletion replay) -> upgrade again -> restore of
#       machine A's backup into this (separate) installation -> checks.
# Environment: ARGUS_TLS=internal where no public CA can reach the machine (CI); BACKUP_S3 to
# also send A's backup to S3. Every step leaves <evidence-dir>/<step>.txt; summary.txt is the table.
set -uo pipefail
PHASE="${1:?phase a or c}"; shift
export ARGUS_YES=1 ARGUS_ADMIN_EMAIL="${ARGUS_ADMIN_EMAIL:-admin@example.com}"
ARCH="$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')"
FAILED=0

# step ID EXPECTED_EXIT "pattern|pattern" SCRIPT: runs SCRIPT, keeps its output, checks exit + patterns.
step() {
  local id="$1" want="$2" patterns="$3" script="$4" got verdict="PASS" missing="" p
  printf '\n######## %s (%s)\n' "$id" "$(date -u +%H:%M:%S)"
  bash -c "$PRELUDE
$script" 2>&1 | tee "$EVID/$id.txt"
  got="${PIPESTATUS[0]}"
  [ "$want" = any ] || [ "$got" = "$want" ] || verdict="FAIL"
  IFS='|' read -r -a pats <<<"$patterns"
  for p in "${pats[@]}"; do
    [ -z "$p" ] || grep -qF -- "$p" "$EVID/$id.txt" || { verdict="FAIL"; missing="$missing [$p]"; }
  done
  printf '%s\t%s\texit %s (expected %s)%s\n' "$verdict" "$id" "$got" "$want" "${missing:+ missing:$missing}" | tee -a "$EVID/summary.txt"
  [ "$verdict" = PASS ] || FAILED=1
  [ "$verdict" = PASS ]
}

# The selftest of NEXT as a plain client, against an installation of any version.
PRELUDE='set -uo pipefail
client() {
  gunzip -c "$NEXT"/images/argus-*.tar.gz | docker load -q >/dev/null
  local ca=()
  [ -s /opt/argus/caddy-root.crt ] && grep -q internal /opt/argus/.env && ca=(-v /opt/argus/caddy-root.crt:/etc/argus/ca.crt:ro -e SSL_CERT_FILE=/etc/argus/ca.crt)
  docker run --rm -i "${ca[@]}" argus:export selftest --url "https://$DOMAIN" --keys - "$@" </opt/argus/selftest.json
}
pg() { docker compose --project-directory /opt/argus exec -T postgres psql -U argus_owner -d argus -v ON_ERROR_STOP=1 "$@"; }
fingerprint() { sha256sum /opt/argus/.env /opt/argus/bootstrap.json /opt/argus/selftest.json; docker ps --format "{{.ID}} {{.Names}} {{.Image}} {{.CreatedAt}}" | sort; }'

val() { sed -n "s/.*$2=\([^ ]*\).*/\1/p" "$EVID/$1.txt" | tail -1; }
deleted_in() { sed -n 's/.*subject deletion: \([^:]*\):.*/\1/p' "$EVID/$1.txt" | tail -1; }

case "$PHASE" in
  a)
    NEXT="$(cd "$1" && pwd)"; EVID="$2"; DOMAIN="$3"
    mkdir -p "$EVID"; : >"$EVID/summary.txt"
    export NEXT DOMAIN EVID
    step 01-check any "" 'cd "$NEXT" && ARGUS_DOMAIN="$DOMAIN" ./install.sh check; echo "check exit=$?"; command -v docker || echo "(no Docker on this machine yet)"'
    step 02-fresh-install 0 "selftest ok|Argus 0" 'cd "$NEXT" && ARGUS_DOMAIN="$DOMAIN" ./install.sh --install-docker'
    step 03-second-run 0 "nothing changed|selftest ok|SAME" 'before="$(fingerprint)"; cd "$NEXT" && ./install.sh; s=$?
      if [ "$before" = "$(fingerprint)" ]; then echo "SAME secrets, keys and containers"; else echo "CHANGED:"; diff <(echo "$before") <(fingerprint); s=1; fi; exit $s'
    step 04-data 0 "kept  event=|subject deletion:" '/opt/argus/install.sh verify --keep && /opt/argus/install.sh verify'
    step 05-backups-and-alarm 0 "restore drill ok|disk-check at 1% exit=1|Argus disk alarm|disk ok|alarm-check exit=0|alarm-check at 1% exit=1" '/opt/argus/install.sh enable-backups ${BACKUP_S3:+--s3 "$BACKUP_S3"} || exit 1
      ARGUS_DISK_ALARM_PCT=1 /opt/argus/install.sh disk-check; echo "disk-check at 1% exit=$?"
      journalctl -t argus -n 1 --no-pager -o cat
      ARGUS_DISK_ALARM_PCT=99 /opt/argus/install.sh disk-check
      /opt/argus/install.sh alarm-check; echo "alarm-check exit=$?"
      ARGUS_DISK_ALARM_PCT=1 /opt/argus/install.sh alarm-check; echo "alarm-check at 1% exit=$?"
      systemctl is-active argus-alarm-check.timer
      /opt/argus/install.sh status; ls -l /var/backups/argus/*/'
    {
      echo "A_EVENT=$(val 04-data event)"
      echo "A_SET=$(val 04-data set)"
      echo "A_DELETED=$(deleted_in 04-data)"
      echo "A_BACKUP=$(find /var/backups/argus -mindepth 1 -maxdepth 1 -type d | sort | tail -1)"
    } >"$EVID/results.env"
    cat "$EVID/results.env"
    ;;
  c)
    PREV="$(cd "$1" && pwd)"; NEXT="$(cd "$2" && pwd)"; EVID="$3"; DOMAIN="$4"; ABACKUP="$5"; ARESULTS="$6"
    mkdir -p "$EVID"; : >"$EVID/summary.txt"
    export PREV NEXT DOMAIN EVID
    step 11-fresh-install-prev 0 "Argus 0" 'cd "$PREV" && ARGUS_DOMAIN="$DOMAIN" ./install.sh --install-docker'
    step 12-data-prev 0 "kept  event=|subject deletion:" 'client --keep && client'
    E="$(val 12-data-prev event)"; S="$(val 12-data-prev set)"; D="$(deleted_in 12-data-prev)"
    step 13-failed-upgrade 1 "compatibility report|0014_flows_and_signals|did not come up|install.sh rollback" \
      'pg -q -c "CREATE TABLE flow_runs (blocker int)" && cd "$NEXT" && ./install.sh upgrade'
    step 14-rollback-failed-upgrade 0 "rolled back|restored event|restored deletion|selftest ok|ARGUS_VERSION=$(sed -n 's/^ARGUS_VERSION=//p' "$PREV/release.env")" \
      "/opt/argus/install.sh rollback || exit 1; grep ^ARGUS_VERSION= /opt/argus/.env
       docker compose --project-directory /opt/argus ps --format '{{.Service}} {{.Image}} {{.State}} {{.Health}}'
       client --check-event $E --check-set $S --check-deleted-subject $D"
    step 15-upgrade 0 "compatibility report|pending: 0014_flows_and_signals|backup /var/backups/argus|selftest ok|upgraded" \
      'pg -q -c "DROP TABLE flow_runs" && cd "$NEXT" && ./install.sh upgrade'
    step 16-data-after-upgrade 0 "restored event|restored deletion|restored artifact worker|selftest ok" \
      "/opt/argus/install.sh verify --check-event $E --check-set $S --check-deleted-subject $D"
    U="$(deleted_in 15-upgrade)"
    step 17-rollback-good-upgrade 0 "re-applied|rolled back|restored event|restored deletion|selftest ok" \
      "/opt/argus/install.sh rollback || exit 1; grep ^ARGUS_VERSION= /opt/argus/.env
       client --check-event $E --check-deleted-subject $U"
    step 18-upgrade-again 0 "pending: 0014_flows_and_signals|upgraded" 'cd "$NEXT" && ./install.sh upgrade'
    # shellcheck source=/dev/null
    . "$ARESULTS"
    step 19-restore-a-backup 0 "row counts equal|every uploaded artifact has its blob|dashboard login|selftest ok" \
      "ls -l $ABACKUP; cat $ABACKUP/MANIFEST; /opt/argus/install.sh restore $ABACKUP"
    step 20-checks-after-restore 0 "restored event|restored deletion|restored artifact set|restored artifact worker|selftest ok" \
      "/opt/argus/install.sh verify --check-event $A_EVENT --check-set $A_SET --check-deleted-subject $A_DELETED"
    ;;
  *) echo "phase a or c"; exit 2 ;;
esac
printf '\n==== %s summary (%s)\n' "$PHASE" "$ARCH"
cat "$EVID/summary.txt"
exit "$FAILED"
