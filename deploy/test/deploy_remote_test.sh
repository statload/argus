#!/usr/bin/env bash
# The on-server part of deploy/aws/deploy.sh (the script it sends through SSM), run locally against a
# scratch directory with docker and aws stubbed: single-hostname mode writes what it always wrote,
# the split mode adds its settings and the tunnel token without printing it, and a split
# installation is refused (unchanged) when a later run forgets ARGUS_INGEST_DOMAIN.
#
#   deploy/test/deploy_remote_test.sh
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
DEPLOY="$(dirname "$HERE")"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
PASS=0; FAILS=0
check() { # check NAME EXPECTED ACTUAL
  if [ "$2" = "$3" ]; then PASS=$((PASS + 1)); else FAILS=$((FAILS + 1)); printf 'FAIL %s\n  expected: %s\n  actual:   %s\n' "$1" "$2" "$3"; fi
}
yes_no() { if "$@"; then echo yes; else echo no; fi; }

# The heredoc deploy.sh sends, with /opt/argus moved into the scratch directory.
awk '/^REMOTE="\$\(cat <<'"'"'SH'"'"'$/ {on=1; next} on && /^SH$/ {exit} on' "$DEPLOY/aws/deploy.sh" >"$WORK/remote.sh"
check "remote script extracted" yes "$(yes_no grep -q 'docker compose up -d' "$WORK/remote.sh")"
sed -i.bak 's|^cd /opt/argus$|cd "$ARGUS_TEST_DIR"|' "$WORK/remote.sh" && rm -f "$WORK/remote.sh.bak"
check "remote script works in /opt/argus" 1 "$(grep -c '^cd "\$ARGUS_TEST_DIR"$' "$WORK/remote.sh")"

mkdir -p "$WORK/bin"
cat >"$WORK/bin/docker" <<'STUB'
#!/usr/bin/env bash
echo "docker $*" >>"$CALLS"
case "$*" in
  *"ps server --format"*) echo healthy ;;
  *"compose ps --format"*) echo "server running healthy" ;;
  *"run --rm -T bootstrap bootstrap"*) echo '{"dsn":"https://k@x","project":"app"}' ;;
esac
exit 0
STUB
cat >"$WORK/bin/aws" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  *"ssm get-parameter"*"tunnel-token"*) echo "aws get tunnel-token" >>"$CALLS"; [ -n "${FAKE_TOKEN:-}" ] || exit 255; echo "$FAKE_TOKEN" ;;
  *"ssm put-parameter"*) echo "aws put $(printf '%s\n' "$@" | grep -A1 -- '--name' | tail -1)" >>"$CALLS" ;;
  *) echo "aws $*" >>"$CALLS" ;;
esac
STUB
chmod +x "$WORK/bin/docker" "$WORK/bin/aws"
b64() { base64 <"$1" | tr -d '\n'; }
# The server has GNU sed (`sed -i` without a suffix); on macOS the BSD one needs `-i ''`.
if ! sed --version >/dev/null 2>&1; then
  printf '#!/usr/bin/env bash\nif [ "$1" = -i ]; then shift; exec /usr/bin/sed -i "" "$@"; fi\nexec /usr/bin/sed "$@"\n' >"$WORK/bin/sed"
  chmod +x "$WORK/bin/sed"
fi

# remote DIR [VAR=VALUE…]: one run of the on-server script; prints its output, returns its status.
remote() {
  local dir="$1"; shift
  mkdir -p "$dir"; touch "$dir/.provisioned"
  env PATH="$WORK/bin:$PATH" CALLS="$dir/calls" ARGUS_TEST_DIR="$dir" NAME=argus-test REGION=eu-central-1 \
    IMAGE=registry.example/argus@sha256:abc MCP_REMOTE="" PIPELINE="" PROJECT=app ADMIN_EMAIL=owner@example.com \
    COMPOSE_B64="$(b64 "$DEPLOY/compose.yaml")" CADDY_B64="$(b64 "$DEPLOY/Caddyfile")" CADDY_SPLIT_B64="$(b64 "$DEPLOY/Caddyfile.split")" \
    INGEST="" RET_TIMELINE="" RET_ERROR="" "$@" bash "$WORK/remote.sh" 2>&1
}
keys() { sed -n 's/^\([A-Z_]*\)=.*/\1/p' "$1/.env" | sort | tr '\n' ' ' | sed 's/ $//'; }

# --- single hostname (staging) --------------------------------------------------------------------
S="$WORK/single"
remote "$S" DOMAIN=1-2-3-4.sslip.io >"$WORK/single.out"; rc=$?; [ "$rc" = 0 ] || cat "$WORK/single.out"
check "single: deploy succeeds" 0 "$rc"
check "single: .env keys as before" "ARGUS_ADMIN_EMAIL ARGUS_ADMIN_PASSWORD ARGUS_APP_DB_PASSWORD ARGUS_DOMAIN ARGUS_IMAGE ARGUS_OWNER_DB_PASSWORD ARGUS_PROJECT ARGUS_WORKER_CONCURRENCY" "$(keys "$S")"
check "single: DSN from the one hostname" 1 "$(grep -c -- '--public-url https://1-2-3-4.sslip.io --json' "$S/calls")"
check "single: no tunnel token asked" 0 "$(grep -c 'tunnel-token' "$S/calls")"
check "single: no cloudflared pulled" 0 "$(grep -c 'pull -q cloudflared' "$S/calls")"
check "single: compose and Caddyfile written" "yes yes" "$(yes_no cmp -s "$S/compose.yaml" "$DEPLOY/compose.yaml") $(yes_no cmp -s "$S/Caddyfile" "$DEPLOY/Caddyfile")"
before="$(cat "$S/.env")"
remote "$S" DOMAIN=1-2-3-4.sslip.io >/dev/null
check "single: a redeploy keeps the secrets" "$(grep PASSWORD <<<"$before")" "$(grep PASSWORD "$S/.env")"
remote "$S" DOMAIN=1-2-3-4.sslip.io RET_TIMELINE=7 RET_ERROR=30 >/dev/null
remote "$S" DOMAIN=1-2-3-4.sslip.io RET_TIMELINE="" RET_ERROR="" >/dev/null
check "retention: set once, kept when not given" "ARGUS_RETENTION_TIMELINE_DAYS=7 ARGUS_RETENTION_ERROR_DAYS=30" "$(grep '^ARGUS_RETENTION_' "$S/.env" | tr '\n' ' ' | sed 's/ $//')"

# --- split ----------------------------------------------------------------------------------------
P="$WORK/split"
TOKEN="tok_$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')"
remote "$P" DOMAIN=argus.example.com INGEST=argus-in.example.com FAKE_TOKEN="$TOKEN" >"$WORK/split.out"; rc=$?
check "split: deploy succeeds" 0 "$rc"
check "split: settings" "argus-in.example.com Caddyfile.split tunnel" "$(sed -n 's/^ARGUS_INGEST_DOMAIN=//p' "$P/.env") $(sed -n 's/^ARGUS_CADDYFILE=//p' "$P/.env") $(sed -n 's/^COMPOSE_PROFILES=//p' "$P/.env")"
check "split: token stored" "$TOKEN" "$(sed -n 's/^ARGUS_TUNNEL_TOKEN=//p' "$P/.env")"
check "split: token never printed" 0 "$(grep -c "$TOKEN" "$WORK/split.out")"
check "split: DSN from the ingest hostname" 1 "$(grep -c -- '--public-url https://argus-in.example.com --json' "$P/calls")"
check "split: cloudflared pulled" 1 "$(grep -c 'pull -q cloudflared' "$P/calls")"
check "split: Caddyfile.split written" yes "$(yes_no cmp -s "$P/Caddyfile.split" "$DEPLOY/Caddyfile.split")"
remote "$P" DOMAIN=argus.example.com INGEST=argus-in.example.com FAKE_TOKEN="$TOKEN" >/dev/null
check "split: a redeploy keeps one line per setting" "1 1 1 1" "$(for k in ARGUS_INGEST_DOMAIN ARGUS_CADDYFILE ARGUS_TUNNEL_TOKEN COMPOSE_PROFILES; do grep -c "^$k=" "$P/.env"; done | tr '\n' ' ' | sed 's/ $//')"
echo "ARGUS_INGEST_UPLOADS=on" >>"$P/.env"
remote "$P" DOMAIN=argus.example.com INGEST=argus-in.example.com FAKE_TOKEN="$TOKEN" >/dev/null
check "split: an old ARGUS_INGEST_UPLOADS is kept while the switch is not given" "ARGUS_INGEST_UPLOADS=on" "$(grep '^ARGUS_INGEST_' "$P/.env" | grep -v DOMAIN | tr '\n' ' ' | sed 's/ $//')"
remote "$P" DOMAIN=argus.example.com INGEST=argus-in.example.com FAKE_TOKEN="$TOKEN" PIPELINE=on >/dev/null
remote "$P" DOMAIN=argus.example.com INGEST=argus-in.example.com FAKE_TOKEN="$TOKEN" >/dev/null
check "split: pipeline switch set once (replacing the old name), kept when not given" "ARGUS_INGEST_PIPELINE=on" "$(grep '^ARGUS_INGEST_' "$P/.env" | grep -v DOMAIN | tr '\n' ' ' | sed 's/ $//')"
remote "$P" DOMAIN=argus.example.com INGEST=argus-in.example.com FAKE_TOKEN="$TOKEN" PIPELINE=off >/dev/null
check "split: pipeline switch off" "ARGUS_INGEST_PIPELINE=off" "$(grep '^ARGUS_INGEST_PIPELINE' "$P/.env")"
before="$(cat "$P/.env")"
out="$(remote "$P" DOMAIN=1-2-3-4.sslip.io)"; rc=$?
check "split: a run without ARGUS_INGEST_DOMAIN is refused" 1 "$rc"
check "split: refusal says why" yes "$(yes_no grep -q 'this installation is split' <<<"$out")"
check "split: refused run changed nothing" "$before" "$(cat "$P/.env")"

N="$WORK/notoken"
out="$(remote "$N" DOMAIN=argus.example.com INGEST=argus-in.example.com)"; rc=$?
check "split without token: deploy succeeds" 0 "$rc"
check "split without token: warns" yes "$(yes_no grep -q 'no tunnel token' <<<"$out")"
check "split without token: no tunnel profile" 0 "$(grep -c '^COMPOSE_PROFILES=\|^ARGUS_TUNNEL_TOKEN=' "$N/.env")"

echo "deploy remote: $PASS passed, $FAILS failed"
[ "$FAILS" = 0 ]
