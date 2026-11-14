#!/usr/bin/env bash
# Tests of the pure parts of install.sh, backup.sh, restore-drill.sh and the release bundle.
# No Docker, no root, no network:  deploy/test/install_test.sh
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
DEPLOY="$(dirname "$HERE")"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
PASS=0; FAILS=0
check() { # check NAME EXPECTED ACTUAL
  if [ "$2" = "$3" ]; then PASS=$((PASS + 1)); else FAILS=$((FAILS + 1)); printf 'FAIL %s\n  expected: %s\n  actual:   %s\n' "$1" "$2" "$3"; fi
}
yes_no() { if "$@"; then echo yes; else echo no; fi; }

# shellcheck source=../install.sh
ARGUS_INSTALL_LIB=1 source "$DEPLOY/install.sh"
set +e

# --- versions -------------------------------------------------------------------------------
check "equal" yes "$(yes_no version_ge 2.20.0 2.20.0)"
check "minor" yes "$(yes_no version_ge 2.29.1 2.20)"
check "numeric, not lexical" yes "$(yes_no version_ge 2.100.0 2.20.0)"
check "older" no "$(yes_no version_ge 2.19.9 2.20.0)"
check "docker suffix" yes "$(yes_no version_ge 27.5.1+dfsg 24.0.0)"
check "compose v prefix stripped by caller" yes "$(yes_no version_ge 2.26.1 2.20.0)"
check "pre-release ignored" yes "$(yes_no version_ge 0.2.0-rc.1 0.2.0)"
check "older major" no "$(yes_no version_ge 20.10.24 24.0.0)"

# --- architecture -----------------------------------------------------------------------------
check "x86_64" amd64 "$(docker_arch x86_64)"
check "aarch64" arm64 "$(docker_arch aarch64)"
check "arm64" arm64 "$(docker_arch arm64)"
check "unsupported" unsupported:riscv64 "$(docker_arch riscv64)"

# --- env files ----------------------------------------------------------------------------------
ENVF="$WORK/.env"
printf 'A=1\nARGUS_IMAGE=old\nB=x=y\n' >"$ENVF"; chmod 600 "$ENVF"
check "get" 1 "$(env_get "$ENVF" A)"
check "get with = in value" x=y "$(env_get "$ENVF" B)"
check "get missing" "" "$(env_get "$ENVF" C)"
check "get no file" "" "$(env_get "$WORK/none" A)"
env_set "$ENVF" ARGUS_IMAGE new
check "set replaces" new "$(env_get "$ENVF" ARGUS_IMAGE)"
check "set keeps the rest" "A=1 B=x=y" "$(grep -v ARGUS_IMAGE "$ENVF" | tr '\n' ' ' | sed 's/ $//')"
check "set once" 1 "$(grep -c '^ARGUS_IMAGE=' "$ENVF")"
env_set "$ENVF" NEW v
check "set appends" v "$(env_get "$ENVF" NEW)"
check "set keeps mode 600" 600 "$(stat -c %a "$ENVF" 2>/dev/null || stat -f %Lp "$ENVF")"

# --- thresholds ---------------------------------------------------------------------------------
check "disk fail" fail "$(disk_verdict 4000)"
check "disk warn" warn "$(disk_verdict 10000)"
check "disk ok" ok "$(disk_verdict 30000)"
check "memory t*.small (1.9 GiB) warns" warn "$(memory_verdict 1910)"
check "memory 1 GiB fails" fail "$(memory_verdict 990)"
check "memory 8 GiB ok" ok "$(memory_verdict 7900)"

# --- reversibility statement from `argus migrate --plan` ----------------------------------------
NONE='{"action":"none","binary_latest":17,"database_latest":17,"modified":[],"pending":[],"summary":"version 17","unknown":[]}'
MIG='{"action":"migrate","binary_latest":17,"database_latest":17,"modified":[],"pending":["0014_flows_and_signals"],"summary":"pending 0014_flows_and_signals (run `argus migrate`)","unknown":[]}'
REF='{"action":"refuse","binary_latest":17,"database_latest":18,"modified":[],"pending":[],"summary":"applied by a newer binary: 0018","unknown":[18]}'
case "$(printf '%s' "$NONE" | reversibility)" in "no schema change"*) check "none" ok ok ;; *) check "none" ok "$(printf '%s' "$NONE" | reversibility)" ;; esac
case "$(printf '%s' "$MIG" | reversibility)" in *"pending: 0014_flows_and_signals"*"must not run on this database"*"rollback"*) check "migrate" ok ok ;; *) check "migrate" ok "$(printf '%s' "$MIG" | reversibility)" ;; esac
case "$(printf '%s' "$REF" | reversibility)" in "refused: applied by a newer binary: 0018") check "refuse" ok ok ;; *) check "refuse" ok "$(printf '%s' "$REF" | reversibility)" ;; esac

# --- the three copies of the row-count query are the same ---------------------------------------
A="$(counts_sql)"
B="$(sed -n 's/^COUNTS_SQL="\(.*\)"$/\1/p' "$DEPLOY/backup.sh")"
C="$(sed -n 's/^COUNTS_SQL="\(.*\)"$/\1/p' "$DEPLOY/restore-drill.sh")"
check "backup.sh counts = install.sh" "$A" "$B"
check "restore-drill.sh counts = install.sh" "$A" "$C"

# --- release bundle: one version everywhere, mixing refused --------------------------------------
python3 -I - "$WORK/img.tar.gz" <<'PY'
import gzip, io, json, sys, tarfile, hashlib
config = json.dumps({"rootfs": {"type": "layers", "diff_ids": ["sha256:" + "a" * 64, "sha256:" + "b" * 64]},
                     "config": {"Labels": {"org.opencontainers.image.revision": "abc123"}}}).encode()
name = "blobs/sha256/" + hashlib.sha256(config).hexdigest()
manifest = json.dumps([{"Config": name, "RepoTags": ["argus:export"], "Layers": []}]).encode()
with gzip.open(sys.argv[1], "wb") as gz, tarfile.open(fileobj=gz, mode="w") as tar:
    for n, data in ((name, config), ("manifest.json", manifest)):
        info = tarfile.TarInfo(n); info.size = len(data); tar.addfile(info, io.BytesIO(data))
PY
EXPECTED_LAYERS="$(printf '%s\n' '["sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"]' | (sha256sum 2>/dev/null || shasum -a 256) | cut -c1-64)"
check "layer digest = docker inspect RootFS.Layers | sha256sum" "$EXPECTED_LAYERS" "$(python3 -I "$DEPLOY/release/image-layers.py" "$WORK/img.tar.gz")"
check "revision label" abc123 "$(python3 -I "$DEPLOY/release/image-layers.py" --revision "$WORK/img.tar.gz")"

VERSION=9.8.7 GIT_SHA=abc123 IMAGE_ARM64="$WORK/img.tar.gz" OUT="$WORK/dist" "$DEPLOY/release/make-bundle.sh" >/dev/null 2>&1
check "bundle built" yes "$(yes_no test -f "$WORK/dist/argus-9.8.7-linux-arm64.tar.gz")"
check "no online bundle without a digest" no "$(yes_no test -f "$WORK/dist/argus-9.8.7.tar.gz")"
mkdir -p "$WORK/b" && tar -xzf "$WORK/dist/argus-9.8.7-linux-arm64.tar.gz" -C "$WORK/b"
B="$WORK/b/argus-9.8.7"
check "compose stamped" "# argus-release: 9.8.7" "$(head -1 "$B/compose.yaml")"
check "release version" 9.8.7 "$(env_get "$B/release.env" ARGUS_VERSION)"
check "release pins layers" "$EXPECTED_LAYERS" "$(env_get "$B/release.env" ARGUS_IMAGE_LAYERS_ARM64)"
check "image inside" yes "$(yes_no test -f "$B/images/argus-arm64.tar.gz")"
check "bundle checksums" yes "$(yes_no sh -c "cd '$B' && (sha256sum -c --quiet SHA256SUMS 2>/dev/null || shasum -a 256 -c --quiet SHA256SUMS)")"
check "no latest, no branch in the bundle" "" "$(grep -rn -e ':latest' -e '/main/' "$B" --include='*.sh' --include='*.yaml' --include='*.env' | grep -v '^.*#' || true)"
bundle_other_sha() { VERSION=1 GIT_SHA=other IMAGE_ARM64="$WORK/img.tar.gz" OUT="$WORK/dist2" "$DEPLOY/release/make-bundle.sh" >/dev/null 2>&1; }
check "wrong revision refused" no "$(yes_no bundle_other_sha)"

# load_release (no Docker needed): accepts the bundle, refuses a compose file from another release.
export DIR="$WORK/installed" # read by load_release
check "load_release ok" "ghcr.io/saati-ne-kadar/argus:9.8.7" "$( (load_release "$B" && echo "$REL_IMAGE") 2>&1 | tail -1)"
sed -i.bak '1s/.*/# argus-release: 9.8.6/' "$B/compose.yaml" && rm -f "$B/compose.yaml.bak"
case "$( (load_release "$B") 2>&1)" in *"fails its checksums"* | *"do not mix files"*) check "mixed release refused" ok ok ;; *) check "mixed release refused" ok "accepted" ;; esac
(cd "$B" && (sha256sum compose.yaml 2>/dev/null || shasum -a 256 compose.yaml) >/dev/null)
rm -f "$B/SHA256SUMS"
case "$( (load_release "$B") 2>&1)" in *"belongs to release '9.8.6', release.env to '9.8.7'"*) check "stamp mismatch named" ok ok ;; *) check "stamp mismatch named" ok "$( (load_release "$B") 2>&1)" ;; esac

# --- remote MCP switch -------------------------------------------------------------------------
check "mcp true" yes "$(yes_no eval '(check_mcp_remote true) 2>/dev/null')"
check "mcp false" yes "$(yes_no eval '(check_mcp_remote false) 2>/dev/null')"
check "mcp unset" yes "$(yes_no eval '(check_mcp_remote "") 2>/dev/null')"
check "mcp not a boolean" no "$(yes_no eval '(check_mcp_remote yes) 2>/dev/null')"
DIR="$WORK/mcp-env"; mkdir -p "$DIR"
( umask 077; ARGUS_MCP_REMOTE=true write_env example.com )
check "install writes the MCP switch" true "$(env_get "$DIR/.env" ARGUS_MCP_REMOTE)"
( umask 077; unset ARGUS_MCP_REMOTE; write_env example.com )
check "default MCP switch is off" false "$(env_get "$DIR/.env" ARGUS_MCP_REMOTE)"
check "MCP off: no MCP check" yes "$(yes_no verify_mcp_remote example.com)"

# --- settings the compose file passes to the server: documented ones reach it, defaults equal the binary's
CLI_SRC="$DEPLOY/../crates/cli/src/main.rs"
for v in ARGUS_INGEST_RATE ARGUS_INGEST_BURST; do
  binary_default="$(grep -A1 "env = \"$v\"" "$CLI_SRC" | sed -n 's/.*default_value_t = \([0-9.]*\).*/\1/p' | head -1)"
  compose_default="$(sed -n "s/^ *$v: \${$v:-\([0-9.]*\)}$/\1/p" "$DEPLOY/compose.yaml")"
  check "compose passes $v" yes "$(yes_no test -n "$compose_default")"
  check "compose default of $v = the binary's" "${binary_default%.0}" "$compose_default"
done
check "ingest rate is a server setting" 1 "$(awk '/^  server:/{s=1} /^  worker:/{s=0} s && /ARGUS_INGEST_RATE:/' "$DEPLOY/compose.yaml" | wc -l | tr -d ' ')"
# Retention is the worker's (it deletes; `argus capacity` in the worker container reads the same values).
for v in ARGUS_RETENTION_TIMELINE_DAYS ARGUS_RETENTION_ERROR_DAYS; do
  binary_default="$(grep "env = \"$v\"" "$CLI_SRC" | sed -n 's/.*default_value_t = \([0-9]*\).*/\1/p' | head -1)"
  compose_default="$(awk '/^  worker:/{s=1} /^  caddy:/{s=0} s' "$DEPLOY/compose.yaml" | sed -n "s/^ *$v: \${$v:-\([0-9]*\)}$/\1/p")"
  check "worker gets $v, default = the binary's" "$binary_default" "$compose_default"
  check "$v documented in .env.example" yes "$(yes_no grep -q "^# $v=" "$DEPLOY/.env.example")"
done

# --- operator alarms (docs/adr/0027) -------------------------------------------------------------
NOW=1800000000
check "backup fresh" "ok 3" "$(backup_verdict $NOW $((NOW - 3 * 3600)) "" 26)"
case "$(backup_verdict $NOW $((NOW - 30 * 3600)) "" 26)" in "alarm the newest successful backup is 30 h old (limit 26 h)") check "backup stale" ok ok ;; *) check "backup stale" ok "$(backup_verdict $NOW $((NOW - 30 * 3600)) "" 26)" ;; esac
case "$(backup_verdict $NOW $((NOW - 30 * 3600)) $((NOW - 3600)) 26)" in "alarm the last backup run failed (1 h ago)"*) check "backup failed after a success" ok ok ;; *) check "backup failed after a success" ok "$(backup_verdict $NOW $((NOW - 30 * 3600)) $((NOW - 3600)) 26)" ;; esac
check "a success after a failure clears it" "ok 1" "$(backup_verdict $NOW $((NOW - 3600)) $((NOW - 7200)) 26)"
check "never backed up" "alarm no backup has succeeded yet" "$(backup_verdict $NOW "" "" 26)"
check "notify a new alarm" yes "$(yes_no alarm_should_notify "" "" "disk.host" $NOW 21600)"
check "same alarm, quiet" no "$(yes_no alarm_should_notify "disk.host" $((NOW - 600)) "disk.host" $NOW 21600)"
check "same alarm, repeated after 6 h" yes "$(yes_no alarm_should_notify "disk.host" $((NOW - 21600)) "disk.host" $NOW 21600)"
check "another alarm joins" yes "$(yes_no alarm_should_notify "disk.host" $((NOW - 600)) "backup disk.host" $NOW 21600)"
check "cleared: one all-clear" yes "$(yes_no alarm_should_notify "disk.host" $((NOW - 600)) "" $NOW 21600)"
check "still clear: nothing" no "$(yes_no alarm_should_notify "" $((NOW - 99999)) "" $NOW 21600)"
check "json string escaping" 'a \"b\" c\\d e' "$(json_str 'a "b" c\d
e')"

# cmd_alarm_check with the outside world stubbed: compose reports the worker running and its
# `argus alarms` prints one alarm; the webhook is a file.
STUB="$WORK/stub"; mkdir -p "$STUB"
cat >"$STUB/docker" <<'SH'
#!/usr/bin/env bash
case "$*" in
  *"ps --status running --services"*) echo worker ;;
  *"exec -T worker argus alarms"*) printf 'ok    worker_lag.event: fine\nALARM dead_letters: 2 job(s) dead-lettered\n      fix: argus jobs dead\nWARN  lease_loss.event: 1\n'; exit 1 ;;
  "info -f"*) echo "$STUB_ROOT" ;;
esac
SH
printf '#!/usr/bin/env bash\ncat >/dev/null\n' >"$STUB/logger"
printf '#!/usr/bin/env bash\nfor a in "$@"; do case "$prev" in -d) printf "%%s\\n" "$a" >>"$WEBHOOK_LOG" ;; esac; prev="$a"; done\n' >"$STUB/curl"
chmod +x "$STUB/docker" "$STUB/logger" "$STUB/curl"
mkdir -p "$WORK/alarm/opt" "$WORK/alarm/backups"
alarm_run() {
  PATH="$STUB:$PATH" STUB_ROOT="$WORK/alarm/opt" WEBHOOK_LOG="$WORK/alarm/hook" ARGUS_ALERT_WEBHOOK=http://hook.invalid ARGUS_DISK_ALARM_PCT=100 \
    ARGUS_DIR="$WORK/alarm/opt" ARGUS_BACKUP_DIR="$WORK/alarm/backups" bash -c 'ARGUS_INSTALL_LIB=1 source "$1"; cmd_alarm_check' _ "$DEPLOY/install.sh"
}
touch "$WORK/alarm/opt/backup.env"
printf '%s /x 1\n' "$(($(date -u +%s) - 3600))" >"$WORK/alarm/backups/.last-success"
OUT1="$(alarm_run)"; RC1=$?
check "alarm-check fails the unit on an alarm" 1 "$RC1"
case "$OUT1" in *"ALARM dead_letters"*"WARN  lease_loss.event"*) check "alarm-check prints the app's alarms" ok ok ;; *) check "alarm-check prints the app's alarms" ok "$OUT1" ;; esac
check "webhook sent once" 1 "$(grep -c '"kind":"argus.alarm"' "$WORK/alarm/hook")"
check "webhook names the firing checks" yes "$(yes_no grep -q '"firing":"dead_letters"' "$WORK/alarm/hook")"
alarm_run >/dev/null
check "same alarm again: no second webhook" 1 "$(grep -c '"kind":"argus.alarm"' "$WORK/alarm/hook")"
printf '%s exit=1\n' "$(date -u +%s)" >"$WORK/alarm/backups/.last-failure"
alarm_run >/dev/null
check "a failed backup joins: webhook again" yes "$(yes_no grep -q '"firing":"backup dead_letters"' "$WORK/alarm/hook")"
# backup.sh itself records a failed run (no Docker reachable: the snapshot session fails).
# backup.sh uses `coproc` (bash ≥ 4, every Linux host); macOS's /bin/bash 3.2 cannot parse it.
if bash -c '[ "${BASH_VERSINFO[0]}" -ge 4 ]'; then
  mkdir -p "$WORK/nodocker"; printf '#!/usr/bin/env bash\nexit 1\n' >"$WORK/nodocker/docker"; chmod +x "$WORK/nodocker/docker"
  PATH="$WORK/nodocker:$PATH" BACKUP_DIR="$WORK/bk" "$DEPLOY/backup.sh" >/dev/null 2>&1
  check "backup.sh failure marker" yes "$(yes_no test -s "$WORK/bk/.last-failure")"
  check "no success marker for a failed run" no "$(yes_no test -e "$WORK/bk/.last-success")"
else
  printf 'not run: backup.sh failure marker (bash %s < 4 here)\n' "$(bash -c 'echo "$BASH_VERSION"')"
fi

# --- file modes after write_env: secrets private, public files readable ---------------------------
# A fresh install with ARGUS_TLS=internal wrote caddy-root.crt with mode 600 because write_env's
# umask 077 stayed in effect; the selftest container (uid 10001) then could not read it.
MODES="$WORK/modes"; mkdir -p "$MODES"
(
  umask 022
  DIR="$MODES"
  write_env example.com
  echo "umask=$(umask)"
  printf 'CERT\n' | write_public "$MODES/caddy-root.crt"
  printf '' | write_public "$MODES/empty.crt"; echo "empty=$?"
) >"$WORK/modes.out"
mode_of() { stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1"; }
check "write_env: .env is 600" 600 "$(mode_of "$MODES/.env")"
check "write_env leaves the caller's umask alone" "umask=0022" "$(grep '^umask=' "$WORK/modes.out")"
check "public root certificate is 644" 644 "$(mode_of "$MODES/caddy-root.crt")"
check "an empty certificate is not written" "empty=1 no" "$(grep '^empty=' "$WORK/modes.out") $(yes_no test -e "$MODES/empty.crt")"
(umask 077; printf 'CERT\n' | write_public "$MODES/strict.crt")
check "public file is 644 even under umask 077" 644 "$(mode_of "$MODES/strict.crt")"
# Every umask in install.sh is scoped: a subshell, or write_env's own subshell body.
check "no unscoped umask in install.sh" "" "$(grep -n 'umask 077' "$DEPLOY/install.sh" | grep -v '(umask 077;' | grep -v '^[0-9]*:  umask 077$' || true)"
check "write_env runs in a subshell" 1 "$(grep -c '^write_env() ($' "$DEPLOY/install.sh")"

# --- split deployment (docs/adr/0032) -----------------------------------------------------------
check "single host: apps send to the domain" argus.example.com "$(ingest_host argus.example.com '')"
check "split: apps send to the ingest domain" argus-in.example.com "$(ingest_host argus.example.com argus-in.example.com)"
check "split: no ingest domain is fine (single host)" "" "$(split_domains_error argus.example.com '')"
check "split: valid pair" "" "$(split_domains_error argus.example.com argus-in.example.com)"
check "split: same name refused" "ARGUS_INGEST_DOMAIN must differ from ARGUS_DOMAIN (one public, one private)" "$(split_domains_error argus.example.com ARGUS.example.com)"
check "split: needs the private domain" "ARGUS_INGEST_DOMAIN needs ARGUS_DOMAIN (the private hostname)" "$(split_domains_error '' argus-in.example.com)"
check "split: not a hostname" "ARGUS_INGEST_DOMAIN 'https://x.example' is not a hostname" "$(split_domains_error argus.example.com https://x.example)"
check "access: login redirect" access "$(access_verdict 302 'https://argusteam.cloudflareaccess.com/cdn-cgi/access/login/argus.example.com?kid=1')"
check "access: tunnel refuses without token" access "$(access_verdict 403 '')"
check "access: dashboard answered" open "$(access_verdict 200 '')"
check "access: redirect elsewhere is not Access" open "$(access_verdict 302 'https://evil.example/cloudflareaccess.com')"
check "access: lookalike host" open "$(access_verdict 302 'https://cloudflareaccess.com.evil.example/')"
check "access: no answer" unreachable "$(access_verdict 000 '')"
TOK="$WORK/tok"; printf 'abc123_-=\n' >"$TOK"
check "tunnel token from file, newline stripped" "abc123_-=" "$(ARGUS_TUNNEL_TOKEN_FILE="$TOK" tunnel_token_input)"
check "tunnel token from env" "xyz" "$(ARGUS_TUNNEL_TOKEN_FILE='' ARGUS_TUNNEL_TOKEN=xyz tunnel_token_input)"
check "release files include Caddyfile.split" yes "$(yes_no grep -qw Caddyfile.split <<<"$RELEASE_FILES")"
check "bundle carries Caddyfile.split, routes.tsv and the Cloudflare script" "yes yes yes" \
  "$(yes_no test -f "$B/Caddyfile.split") $(yes_no test -f "$B/routes.tsv") $(yes_no test -x "$B/cloudflare/setup.sh")"
# dc enables the tunnel profile only when a token is in .env (compose stubbed).
DCT="$WORK/dct"; mkdir -p "$DCT/bin"
printf '#!/usr/bin/env bash\necho "$*"\n' >"$DCT/bin/docker"; chmod +x "$DCT/bin/docker"
printf 'ARGUS_DOMAIN=a.example\n' >"$DCT/.env"
check "dc: no tunnel profile without a token" no "$(DIR="$DCT" PATH="$DCT/bin:$PATH" dc ps | grep -q -- '--profile tunnel' && echo yes || echo no)"
printf 'ARGUS_DOMAIN=a.example\nARGUS_INGEST_DOMAIN=in.example\nARGUS_TUNNEL_TOKEN=t\n' >"$DCT/.env"
check "dc: tunnel profile with a token" yes "$(DIR="$DCT" PATH="$DCT/bin:$PATH" dc ps | grep -q -- '--profile tunnel' && echo yes || echo no)"
check "public_host in a split install" in.example "$(DIR="$DCT" public_host)"

printf '%s passed, %s failed\n' "$PASS" "$FAILS"
[ "$FAILS" = 0 ]
