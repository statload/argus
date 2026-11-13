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

printf '%s passed, %s failed\n' "$PASS" "$FAILS"
[ "$FAILS" = 0 ]
