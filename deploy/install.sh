#!/usr/bin/env bash
# Argus server installer and operator tool for the single-host "Lite" profile (Caddy + server +
# worker + Postgres). Run it from an unpacked release bundle; it installs itself as
# /opt/argus/install.sh and every later operation goes through that copy. docs/operations.md.
#
#   tar xzf argus-<version>-linux-<arch>.tar.gz && cd argus-<version>
#   sudo ARGUS_DOMAIN=argus.example.com ARGUS_ADMIN_EMAIL=you@example.com ./install.sh
#
# Split deployment (private dashboard, docs/adr/0032, docs/operations.md "Production with a private
# dashboard"): ARGUS_INGEST_DOMAIN names a second, public hostname that serves ingest only; the
# dashboard, API, uploads and /mcp stay on ARGUS_DOMAIN, which this machine serves only through a
# Cloudflare Tunnel (token from deploy/cloudflare/setup.sh, in a file named by ARGUS_TUNNEL_TOKEN_FILE):
#
#   sudo ARGUS_DOMAIN=argus.example.com ARGUS_INGEST_DOMAIN=argus-in.example.com \
#        ARGUS_TUNNEL_TOKEN_FILE=/root/tunnel-token ARGUS_ADMIN_EMAIL=you@example.com ./install.sh
#
# Commands (default: install):
#   check            pre-install checks only (Docker / Compose, DNS + ports, disk, memory, files)
#   install          fresh install, or nothing to do if this version is already installed and
#                    healthy; a newer bundle upgrades (same as `upgrade`)
#   upgrade          compatibility report + migration pre-check, backup with the service stopped,
#                    switch to this bundle's version, verify; prints the way back if it fails
#   rollback         back to the version before the last upgrade, from that upgrade's backup
#   verify           end-to-end check through the public URL (argus selftest)
#   status           versions, schema, containers, disk, backups
#   backup           one backup now (deploy/backup.sh)
#   restore <dir>    restore a backup into THIS installation (a separate machine is the test)
#   enable-backups   nightly backup (optionally to S3) + operator alarms, as systemd timers
#   alarm-check      the alarms themselves (run by the timer every 10 min): host disks, backup
#                    outcome and age, worker lag, failing / dead-lettered jobs, lost leases,
#                    artifact and symbolication errors (`argus alarms`); journal + webhook
#   disk-check       the disk part alone (kept for timers installed before alarm-check)
#
# The release is pinned as a whole: release.env names one version, the image (registry digest
# and layer digest per architecture, git revision) and compose.yaml carries the same version.
# Nothing is fetched from a branch and no image is resolved through `latest`.
set -euo pipefail

DIR="${ARGUS_DIR:-/opt/argus}"
BACKUP_DIR="${ARGUS_BACKUP_DIR:-/var/backups/argus}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK_FAILED=0
CURL_CA=()

say() { printf '%s\n' "$*"; }
ok() { printf 'ok    %s\n' "$*"; }
warn() { printf 'WARN  %s\n' "$*"; }
fail() { printf 'FAIL  %s\n' "$*"; CHECK_FAILED=1; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

# ---------------------------------------------------------------------------------------------
# Pure helpers (tested by deploy/test/install_test.sh)

# version_ge A B: A >= B for dotted numeric versions (pre-release suffixes are ignored).
version_ge() {
  local a b i x y
  IFS=. read -r -a a <<<"${1%%[-+]*}"
  IFS=. read -r -a b <<<"${2%%[-+]*}"
  for i in 0 1 2; do
    x="${a[$i]:-0}"; y="${b[$i]:-0}"
    x="${x//[^0-9]/}"; y="${y//[^0-9]/}"
    [ "${x:-0}" -gt "${y:-0}" ] && return 0
    [ "${x:-0}" -lt "${y:-0}" ] && return 1
  done
  return 0
}

# Machine architecture (uname -m) in Docker's naming.
docker_arch() {
  case "$1" in
    x86_64 | amd64) echo amd64 ;;
    aarch64 | arm64) echo arm64 ;;
    *) echo "unsupported:$1" ;;
  esac
}

# env_get FILE KEY: value of KEY=… in an env file (last one wins), empty if absent.
env_get() {
  [ -f "$1" ] || return 0
  sed -n "s/^$2=//p" "$1" | tail -1
}

# env_set FILE KEY VALUE: replace or append KEY=VALUE, keeping every other line and the mode.
env_set() {
  local tmp
  tmp="$(mktemp "$1.XXXXXX")"
  chmod 600 "$tmp"
  grep -v "^$2=" "$1" >"$tmp" 2>/dev/null || true
  printf '%s=%s\n' "$2" "$3" >>"$tmp"
  mv "$tmp" "$1"
}

# Percentage of the filesystem holding PATH that is used, and free MiB.
disk_used_pct() { df -P "$1" | awk 'NR==2 {gsub("%","",$5); print $5}'; }
disk_free_mb() { df -Pm "$1" | awk 'NR==2 {print $4}'; }

# Classifies free space: ok, warn or fail, against thresholds in MiB.
disk_verdict() {
  local free="$1" fail_below="${2:-5120}" warn_below="${3:-20480}"
  if [ "$free" -lt "$fail_below" ]; then echo fail; elif [ "$free" -lt "$warn_below" ]; then echo warn; else echo ok; fi
}

# Classifies total memory (MiB): fail below 1800 (the profile does not fit), warn below 3800.
memory_verdict() {
  if [ "$1" -lt 1800 ]; then echo fail; elif [ "$1" -lt 3800 ]; then echo warn; else echo ok; fi
}

# What going back to the old version means, from `argus migrate --plan` JSON on stdin.
reversibility() {
  local plan
  plan="$(cat)"
  case "$plan" in
    *'"action":"none"'*) echo "no schema change: the previous version runs on this database; going back needs no restore" ;;
    *'"action":"migrate"'*) echo "schema changes (pending: $(printf '%s' "$plan" | sed -n 's/.*"pending":\[\([^]]*\)\].*/\1/p' | tr -d '"')): after the upgrade the previous version must not run on this database (versions from 2026-11 on refuse it, older ones do not check); going back = restoring the backup taken now (install.sh rollback)" ;;
    *) echo "refused: $(printf '%s' "$plan" | sed -n 's/.*"summary":"\([^"]*\)".*/\1/p')" ;;
  esac
}

# Split deployment: the hostname apps send to, and the one that must reach this machine directly
# (80/443, Let's Encrypt). Pure: domain and ingest domain in.
ingest_host() { if [ -n "$2" ]; then echo "$2"; else echo "$1"; fi; }

# Refuses a split configuration that would not separate anything. Empty ingest domain = single mode.
split_domains_error() {
  local domain="$1" ingest="$2" re='^[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?)+$'
  [ -n "$ingest" ] || return 0
  if [ -z "$domain" ]; then echo "ARGUS_INGEST_DOMAIN needs ARGUS_DOMAIN (the private hostname)"
  elif ! [[ "$ingest" =~ $re ]]; then echo "ARGUS_INGEST_DOMAIN '$ingest' is not a hostname"
  elif [ "$(printf '%s' "$ingest" | tr '[:upper:]' '[:lower:]')" = "$(printf '%s' "$domain" | tr '[:upper:]' '[:lower:]')" ]; then echo "ARGUS_INGEST_DOMAIN must differ from ARGUS_DOMAIN (one public, one private)"
  fi
}

# What the private hostname answers an anonymous request from outside, through Cloudflare:
#   access_verdict HTTP_STATUS REDIRECT_URL  →  access | open | unreachable
# Asked of the dashboard root `/`, which Argus itself always answers with 200: "access" = something
# in front stopped it (a redirect to the team's *.cloudflareaccess.com login, or a 401 / 403 from
# Access or from cloudflared's token check); "open" = anything else (the dashboard would be public).
access_verdict() {
  local status="$1" location="$2" host
  host="$(printf '%s' "$location" | sed -n 's|^https://\([^/:?]*\).*|\1|p' | tr '[:upper:]' '[:lower:]')"
  case "$status" in
    000 | "") echo unreachable ;;
    301 | 302 | 303 | 307 | 308) case "$host" in *.cloudflareaccess.com) echo access ;; *) echo open ;; esac ;;
    401 | 403) echo access ;;
    *) echo open ;;
  esac
}

# ---------------------------------------------------------------------------------------------
# Release and compose

load_release() {
  local src="$1"
  [ -f "$src/release.env" ] || die "no release.env next to $src/install.sh: run the installer from an unpacked release bundle (docs/operations.md)"
  # A bundle carries SHA256SUMS; the installed copy in $DIR does not (it holds .env and keys).
  if [ -f "$src/SHA256SUMS" ] && [ ! "$src" -ef "$DIR" ]; then
    (cd "$src" && sha256sum -c --quiet SHA256SUMS) || die "the bundle in $src fails its checksums (incomplete download?)"
  fi
  REL_VERSION="$(env_get "$src/release.env" ARGUS_VERSION)"
  REL_REPO="$(env_get "$src/release.env" ARGUS_IMAGE_REPO)"
  REL_DIGEST="$(env_get "$src/release.env" ARGUS_IMAGE_DIGEST)"
  REL_GIT_SHA="$(env_get "$src/release.env" ARGUS_GIT_SHA)"
  ARCH="$(docker_arch "$(uname -m)")"
  REL_LAYERS="$(env_get "$src/release.env" "ARGUS_IMAGE_LAYERS_$(printf '%s' "$ARCH" | tr '[:lower:]' '[:upper:]')")"
  [ -n "$REL_VERSION" ] && [ -n "$REL_REPO" ] || die "$src/release.env is incomplete"
  local stamp
  stamp="$(sed -n 's/^# argus-release: //p' "$src/compose.yaml" | head -1)"
  [ "$stamp" = "$REL_VERSION" ] || die "$src/compose.yaml belongs to release '${stamp:-none}', release.env to '$REL_VERSION': do not mix files of different releases"
  REL_IMAGE="$REL_REPO:$REL_VERSION"
}

# The tunnel (cloudflared) runs only in a split installation that has its token.
dc() {
  local profile=()
  [ -n "$(env_get "$DIR/.env" ARGUS_TUNNEL_TOKEN)" ] && profile=(--profile tunnel)
  docker compose --project-directory "$DIR" -f "$DIR/compose.yaml" --env-file "$DIR/.env" ${profile[@]+"${profile[@]}"} "$@"
}
split_installed() { [ -n "$(env_get "$DIR/.env" ARGUS_INGEST_DOMAIN)" ]; }
# The hostname that must reach this machine directly, and the base URL of the DSN.
public_host() { ingest_host "$(env_get "$DIR/.env" ARGUS_DOMAIN)" "$(env_get "$DIR/.env" ARGUS_INGEST_DOMAIN)"; }

# Layer digest of a local image: identical across registries, `docker save` / `load` and image
# stores (the image id is not: the containerd store reports the manifest digest instead).
image_layers() { docker image inspect -f '{{json .RootFS.Layers}}' "$1" 2>/dev/null | sha256sum | cut -c1-64; }
image_revision() { docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$1" 2>/dev/null; }

# Puts this release's image into the local store as $REL_IMAGE and proves it is the pinned one.
obtain_image() {
  local src="$1" tar="$1/images/argus-$ARCH.tar.gz" loaded
  if [ -f "$tar" ]; then
    say "== image: loading $tar"
    loaded="$(gunzip -c "$tar" | docker load | sed -n 's/^Loaded image: //p' | tail -1)"
    [ -n "$loaded" ] || die "docker load of $tar printed no image name"
    [ "$loaded" = "$REL_IMAGE" ] || docker tag "$loaded" "$REL_IMAGE"
  elif docker image inspect "$REL_IMAGE" >/dev/null 2>&1 && [ -n "$REL_LAYERS" ] && [ "$(image_layers "$REL_IMAGE")" = "$REL_LAYERS" ]; then
    :
  else
    [ -n "$REL_DIGEST" ] || die "bundle has no image for $ARCH and release.env names no registry digest"
    say "== image: pulling $REL_REPO@$REL_DIGEST"
    docker pull -q "$REL_REPO@$REL_DIGEST" >/dev/null || die "cannot pull $REL_REPO@$REL_DIGEST (private registry? use a bundle with images/)"
    docker tag "$REL_REPO@$REL_DIGEST" "$REL_IMAGE"
  fi
  if [ -n "$REL_LAYERS" ]; then
    [ "$(image_layers "$REL_IMAGE")" = "$REL_LAYERS" ] || die "image $REL_IMAGE is not the one release $REL_VERSION pins for $ARCH (layer digest differs)"
  else
    warn "release.env pins no layer digest for $ARCH; image identity not verified"
  fi
  if [ -n "$REL_GIT_SHA" ] && [ "$(image_revision "$REL_IMAGE")" != "$REL_GIT_SHA" ]; then
    die "image $REL_IMAGE was built from $(image_revision "$REL_IMAGE"), release $REL_VERSION from $REL_GIT_SHA"
  fi
  ok "image $REL_IMAGE ($ARCH, revision ${REL_GIT_SHA:-unknown}) matches the release"
}

# ---------------------------------------------------------------------------------------------
# Pre-install checks

install_docker() {
  command -v apt-get >/dev/null || die "--install-docker supports Debian and Ubuntu (apt); install Docker Engine + the compose plugin yourself"
  say "== installing Docker from the distribution packages"
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq docker.io curl >/dev/null
  # Ubuntu ships the v2 plugin as docker-compose-v2, Debian as docker-compose (2.x).
  apt-get install -y -qq docker-compose-v2 >/dev/null 2>&1 || apt-get install -y -qq docker-compose >/dev/null
  systemctl enable --now docker >/dev/null 2>&1 || true
}

installed_caddy_holds() {
  [ -f "$DIR/.env" ] && [ -n "$(dc ps -q caddy 2>/dev/null)" ]
}

# Checks the domain reaches THIS machine on 80 and 443 (what Caddy needs for the certificate):
# a throwaway container answers a random token on both ports and we ask for it by name.
reach_check() {
  local domain="$1" token cid p body
  token="argus-preflight-$(head -c 8 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  cid="$(docker run -d --rm -p 80:8080 -p 443:8080 "$(caddy_image)" caddy respond --listen :8080 --body "$token" 2>/dev/null)" || {
    fail "cannot start the port probe (are 80/443 free?)"
    return
  }
  sleep 2
  for p in 80 443; do
    body="$(curl -s --max-time 8 "http://$domain:$p/" 2>/dev/null || true)"
    if [ "$body" = "$token" ]; then ok "http://$domain:$p reaches this machine"; else fail "port $p of $domain does not reach this machine (DNS record, firewall / security group, or NAT without hairpin: ARGUS_PREFLIGHT_SKIP=reach)"; fi
  done
  docker rm -f "$cid" >/dev/null 2>&1 || true
}

caddy_image() { sed -n 's/^ *image: *\(caddy:[^ ]*\).*/\1/p' "$HERE/compose.yaml" | head -1; }

preflight() {
  local domain="$1" mode="$2" # mode: fresh | installed
  CHECK_FAILED=0
  say "== pre-install checks"
  if [ "$(uname -s)" = Linux ]; then ok "Linux $(uname -r)"; else fail "Linux is required (this is $(uname -s))"; fi
  case "$ARCH" in unsupported:*) fail "architecture ${ARCH#unsupported:} (amd64 and arm64 are supported)" ;; *) ok "architecture $ARCH" ;; esac
  if [ "$(id -u)" = 0 ]; then ok "running as root"; else fail "run as root (sudo): the installer writes $DIR and systemd units"; fi

  if command -v curl >/dev/null; then ok "curl $(curl --version | head -1 | cut -d' ' -f2)"; else fail "curl is missing (apt install curl; --install-docker installs it)"; fi
  if command -v docker >/dev/null; then
    local dv cv
    if dv="$(docker version -f '{{.Server.Version}}' 2>/dev/null)"; then
      if version_ge "$dv" 24.0.0; then ok "Docker Engine $dv"; else fail "Docker Engine $dv is older than 24.0"; fi
    else
      fail "Docker is installed but the daemon is not reachable (systemctl start docker)"
    fi
    if cv="$(docker compose version --short 2>/dev/null)"; then
      if version_ge "${cv#v}" 2.20.0; then ok "Docker Compose $cv"; else fail "Docker Compose $cv is older than 2.20"; fi
    else
      fail "the docker compose plugin is missing (Debian: apt install docker-compose, Ubuntu: docker-compose-v2)"
    fi
  else
    fail "Docker is not installed (re-run with --install-docker, or https://docs.docker.com/engine/install/)"
  fi

  if [ -z "$domain" ]; then
    fail "ARGUS_DOMAIN is not set (the public hostname; Caddy obtains its certificate)"
  elif ! getent ahostsv4 "$domain" >/dev/null 2>&1 && ! getent ahosts "$domain" >/dev/null 2>&1; then
    fail "$domain does not resolve (create the DNS record first)"
  else
    ok "$domain resolves to $(getent ahosts "$domain" | awk '{print $1}' | sort -u | tr '\n' ' ')"
    if [ "$mode" = fresh ]; then
      local port busy=0
      for port in 80 443; do
        if ss -ltnH "sport = :$port" 2>/dev/null | grep -q .; then fail "port $port is already in use: $(ss -ltnpH "sport = :$port" 2>/dev/null | sed 's/.*users:((\("[^"]*"\).*/\1/' | head -1)"; busy=1; fi
      done
      if [ "$busy" = 0 ] && [ "$CHECK_FAILED" = 0 ]; then
        case ",${ARGUS_PREFLIGHT_SKIP:-}," in *,reach,*) warn "reachability of 80/443 not checked (ARGUS_PREFLIGHT_SKIP=reach)" ;; *) reach_check "$domain" ;; esac
      fi
    elif installed_caddy_holds; then
      ok "ports 80/443 are held by this installation's Caddy"
    fi
  fi

  local mem root free v
  mem="$(awk '/^MemTotal:/ {print int($2/1024)}' /proc/meminfo 2>/dev/null || echo 0)"
  case "$(memory_verdict "$mem")" in
    ok) ok "memory ${mem} MiB" ;;
    warn) if awk '/^SwapTotal:/ {exit !($2 > 0)}' /proc/meminfo; then ok "memory ${mem} MiB + swap (small: keep the worker concurrency at 2)"; else warn "memory ${mem} MiB and no swap: add swap or use a 4 GiB machine"; fi ;;
    fail) fail "memory ${mem} MiB: at least 2 GiB is needed" ;;
  esac
  root="$(docker info -f '{{.DockerRootDir}}' 2>/dev/null || echo /var/lib/docker)"
  [ -d "$root" ] || root=/
  for v in "$root" "$(dirname "$DIR")" "$(dirname "$BACKUP_DIR")"; do
    [ -d "$v" ] || continue
    free="$(disk_free_mb "$v")"
    case "$(disk_verdict "$free")" in
      ok) ok "disk: $((free / 1024)) GiB free for $v" ;;
      warn) warn "disk: only $((free / 1024)) GiB free for $v (database, artifacts and local backups grow; 20 GiB+ recommended)" ;;
      fail) fail "disk: $free MiB free for $v; at least 5 GiB is needed" ;;
    esac
  done

  if [ -e "$DIR" ]; then
    local owner perm
    owner="$(stat -c %u "$DIR")"; perm="$(stat -c %a "$DIR")"
    if [ "$owner" != 0 ]; then fail "$DIR is owned by uid $owner, not root"; elif [ $((8#$perm & 8#022)) -ne 0 ]; then fail "$DIR is writable by group/others (mode $perm): it holds the secrets"; else ok "$DIR owned by root, mode $perm"; fi
    if [ -f "$DIR/.env" ]; then
      perm="$(stat -c %a "$DIR/.env")"
      if [ $((8#$perm & 8#077)) -ne 0 ]; then fail "$DIR/.env is readable by others (mode $perm): chmod 600"; else ok "$DIR/.env mode $perm"; fi
    fi
  else
    ok "$DIR will be created (root, mode 700)"
  fi
  if [ "$(timedatectl show -p NTPSynchronized --value 2>/dev/null || echo unknown)" = no ]; then warn "the clock is not NTP-synchronized (TLS and event times depend on it)"; fi
  return "$CHECK_FAILED"
}

# ---------------------------------------------------------------------------------------------
# Install steps

secret() { head -c 20 /dev/urandom | od -An -tx1 | tr -d ' \n'; }

# The umask is scoped to the secret file (a subshell): a umask left at 077 would make every file
# written later private too, e.g. Caddy's public root certificate, which the selftest container
# (uid 10001) must read.
write_env() (
  umask 077
  cat >"$DIR/.env" <<ENV
ARGUS_OWNER_DB_PASSWORD=$(secret)
ARGUS_APP_DB_PASSWORD=$(secret)
ARGUS_PROJECT=${ARGUS_PROJECT:-app}
ARGUS_ADMIN_EMAIL=${ARGUS_ADMIN_EMAIL:-admin@$1}
ARGUS_ADMIN_PASSWORD=$(secret)
ARGUS_WORKER_CONCURRENCY=2
ARGUS_MCP_REMOTE=${ARGUS_MCP_REMOTE:-false}
ENV
)

# The tunnel token for a split install: from the file ARGUS_TUNNEL_TOKEN_FILE names (as
# deploy/cloudflare/setup.sh --tunnel-token-file wrote it), else ARGUS_TUNNEL_TOKEN. Never printed.
tunnel_token_input() {
  if [ -n "${ARGUS_TUNNEL_TOKEN_FILE:-}" ]; then
    [ -s "$ARGUS_TUNNEL_TOKEN_FILE" ] || die "ARGUS_TUNNEL_TOKEN_FILE=$ARGUS_TUNNEL_TOKEN_FILE is missing or empty"
    tr -d ' \r\n' <"$ARGUS_TUNNEL_TOKEN_FILE"
  else
    printf '%s' "${ARGUS_TUNNEL_TOKEN:-}"
  fi
}

# The remote MCP switch (docs/mcp-remote.md) is a boolean for the server: anything else would
# stop it from starting.
check_mcp_remote() {
  case "${1:-false}" in
    true | false) ;;
    *) die "ARGUS_MCP_REMOTE must be true or false (got '$1')" ;;
  esac
}

# With remote MCP on: the discovery document names this domain's /mcp, and /mcp answers an
# unauthenticated request with the 401 a client starts sign-in from.
verify_mcp_remote() {
  local domain="$1" prm status
  [ "$(env_get "$DIR/.env" ARGUS_MCP_REMOTE)" = true ] || return 0
  prm="$(curl -fsS --max-time 10 "${CURL_CA[@]}" "https://$domain/.well-known/oauth-protected-resource/mcp")" ||
    die "ARGUS_MCP_REMOTE=true, but https://$domain/.well-known/oauth-protected-resource/mcp does not answer"
  case "$prm" in *"\"resource\":\"https://$domain/mcp\""*) ;; *) die "the MCP discovery document does not name https://$domain/mcp: $prm" ;; esac
  status="$(curl -sS -o /dev/null -w '%{http_code}' --max-time 10 "${CURL_CA[@]}" -X POST -H 'content-type: application/json' \
    -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' "https://$domain/mcp")" || true
  [ "$status" = 401 ] || die "https://$domain/mcp answered $status to an unauthenticated request (expected 401)"
  ok "remote MCP: https://$domain/mcp asks for sign-in, discovery names it"
}

# put SRC DEST MODE: replace DEST by a new file (rename, never rewrite in place: DEST may be the
# script bash is executing right now, and bash reads its script as it goes).
put() {
  install -m "$3" "$1" "$2.new.$$" && mv -f "$2.new.$$" "$2"
}

# Files of the release copied into $DIR. Caddyfile.split (split deployment) exists in bundles from
# 2026-11 on; older bundles have none, and a single-host install does not use it.
RELEASE_FILES="compose.yaml Caddyfile Caddyfile.split release.env backup.sh restore-drill.sh install.sh"

copy_release_files() {
  local src="$1" f
  for f in $RELEASE_FILES; do
    [ "$f" = Caddyfile.split ] && [ ! -f "$src/$f" ] && continue
    [ "$src/$f" -ef "$DIR/$f" ] || put "$src/$f" "$DIR/$f" "$( [ "${f##*.}" = sh ] && echo 700 || echo 600)"
  done
}

# write_public FILE: stdin into FILE, mode 644 whatever the umask (for files other processes or
# containers read, such as Caddy's public root certificate). Empty input leaves FILE as it was.
write_public() {
  local tmp="$1.new.$$"
  cat >"$tmp" || { rm -f "$tmp"; return 1; }
  [ -s "$tmp" ] || { rm -f "$tmp"; return 1; }
  chmod 644 "$tmp" && mv -f "$tmp" "$1"
}

wait_healthy() {
  local i
  for i in $(seq 1 80); do
    [ "$(dc ps server --format '{{.Health}}' 2>/dev/null)" = healthy ] && [ "$(dc ps worker --format '{{.State}}' 2>/dev/null)" = running ] && return 0
    sleep 3
  done
  dc ps -a
  dc logs --tail 40 migrate server worker
  return 1
}

wait_https() {
  local domain="$1" i
  for i in $(seq 1 60); do
    curl -fsS --max-time 10 "${CURL_CA[@]}" "https://$domain/health" >/dev/null 2>&1 && return 0
    sleep 3
  done
  curl -sS --max-time 10 "${CURL_CA[@]}" "https://$domain/health" || true
  return 1
}

# The DSNs name the hostname apps send to (public_host: the ingest hostname when split).
bootstrap_projects() {
  if [ ! -f "$DIR/.bootstrapped" ]; then
    (umask 077; dc run --rm --no-deps -T bootstrap bootstrap --project "$(env_get "$DIR/.env" ARGUS_PROJECT)" --admin-email "$(env_get "$DIR/.env" ARGUS_ADMIN_EMAIL)" --public-url "https://$(public_host)" --json | tail -1 >"$DIR/bootstrap.json")
    touch "$DIR/.bootstrapped"
    ok "bootstrapped project $(env_get "$DIR/.env" ARGUS_PROJECT)"
  fi
  # The selftest works in a project of its own (installs from before 2026-11 get it on upgrade).
  if [ ! -s "$DIR/selftest.json" ]; then
    (umask 077; dc run --rm --no-deps -T bootstrap bootstrap --project argus-selftest --public-url "https://$(public_host)" --json | tail -1 >"$DIR/selftest.json")
    ok "bootstrapped project argus-selftest (used by install.sh verify)"
  fi
}

supports_selftest() { dc run --rm --no-deps -T bootstrap selftest --help >/dev/null 2>&1; }

# With `tls internal` clients trust Caddy's own root (copied out of its volume); otherwise the
# system trust store, exactly as applications will.
internal_tls() { case "$(env_get "$DIR/.env" ARGUS_CADDY_TLS)" in *internal*) return 0 ;; *) return 1 ;; esac; }
fetch_internal_ca() {
  local i
  for i in $(seq 1 30); do
    dc exec -T caddy cat /data/caddy/pki/authorities/local/root.crt 2>/dev/null | write_public "$DIR/caddy-root.crt" && return 0
    sleep 2
  done
  return 1
}

cmd_verify() {
  local domain public extra=("$@") tls=() trust="the system trust store" url
  domain="$(env_get "$DIR/.env" ARGUS_DOMAIN)"
  public="$(public_host)"
  say "== verification through https://$public"
  if internal_tls; then
    fetch_internal_ca || die "Caddy's internal CA root did not appear"
    CURL_CA=(--cacert "$DIR/caddy-root.crt")
    tls=(-v "$DIR/caddy-root.crt:/etc/argus/ca.crt:ro" -e SSL_CERT_FILE=/etc/argus/ca.crt)
    trust="Caddy's internal CA ($DIR/caddy-root.crt)"
  fi
  wait_https "$public" || die "https://$public/health does not answer with a valid certificate"
  ok "TLS certificate for $public accepted by $trust (curl)"
  if split_installed; then
    verify_split "$domain" "$public"
    # The selftest drives the private routes (sign-in, uploads, API) through the listener the tunnel
    # uses, from inside the compose network: Access in front of the public path would stop it.
    url="http://caddy:8080"
    tls=()
  else
    verify_mcp_remote "$domain"
    url="https://$domain"
  fi
  if ! supports_selftest; then
    warn "version $(env_get "$DIR/.env" ARGUS_VERSION) has no selftest; checked TLS + health only"
    dc run --rm --no-deps -T bootstrap doctor
    return
  fi
  dc run --rm --no-deps -T ${tls[@]+"${tls[@]}"} bootstrap selftest --url "$url" --keys - --admin-email "$(env_get "$DIR/.env" ARGUS_ADMIN_EMAIL)" ${extra[@]+"${extra[@]}"} <"$DIR/selftest.json"
}

# Split deployment: the public hostname serves ingest and nothing else, this machine does not serve
# the private hostname on its public ports, and from the internet the private hostname is behind
# Cloudflare Access (once deploy/cloudflare/setup.sh has run; before, it does not resolve).
verify_split() {
  local domain="$1" public="$2" code verdict ip
  code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 10 "${CURL_CA[@]}" "https://$public/api/v1/projects")" || true
  [ "$code" = 404 ] || die "https://$public/api/v1/projects answered $code: the ingest hostname must serve ingest only (404)"
  code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 10 "${CURL_CA[@]}" "https://$public/")" || true
  [ "$code" = 404 ] || die "https://$public/ answered $code: the ingest hostname must not serve the dashboard (404)"
  ok "https://$public serves ingest only (API and dashboard: 404)"
  # This machine's own 443, asked for the private name: no certificate, no answer.
  if curl -s -o /dev/null --max-time 10 -k --resolve "$domain:443:127.0.0.1" "https://$domain/"; then
    die "this machine's port 443 answers for $domain: the private hostname must only be reachable through the tunnel"
  fi
  ok "port 443 of this machine does not serve $domain"
  if [ -z "$(env_get "$DIR/.env" ARGUS_TUNNEL_TOKEN)" ]; then
    warn "no tunnel token (ARGUS_TUNNEL_TOKEN_FILE): $domain is not served at all until deploy/cloudflare/setup.sh has run and install.sh is re-run with the token"
    return 0
  fi
  [ "$(dc ps cloudflared --format '{{.State}}' 2>/dev/null)" = running ] || { dc logs --tail 20 cloudflared; die "the tunnel (cloudflared) is not running"; }
  ok "tunnel (cloudflared) running"
  ip="$(getent ahosts "$domain" 2>/dev/null | awk 'NR==1 {print $1}')"
  if [ -z "$ip" ]; then
    warn "$domain does not resolve yet (deploy/cloudflare/setup.sh creates its record): Access not checked"
    return 0
  fi
  read -r code verdict < <(curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' --max-time 15 "https://$domain/" || echo "000 ")
  verdict="$(access_verdict "$code" "$verdict")"
  case "$verdict" in
    access) ok "https://$domain/ from outside: Cloudflare Access asks for the login ($code)" ;;
    unreachable) warn "https://$domain/ does not answer from this machine (tunnel still connecting?): Access not checked; re-run install.sh verify"; return 0 ;;
    *) die "https://$domain/ answered $code without the Access login: THE DASHBOARD IS PUBLIC. Check the Access application (deploy/cloudflare/setup.sh plan)" ;;
  esac
  # Remote MCP passes Access without its login (it has its own OAuth): checked through Cloudflare.
  local saved=("${CURL_CA[@]}")
  CURL_CA=()
  verify_mcp_remote "$domain"
  CURL_CA=("${saved[@]}")
}

# Long-running containers of this installation: a re-run that changes nothing keeps all of them.
container_fingerprint() { docker ps --filter "label=com.docker.compose.project=argus" --format '{{.ID}} {{.Names}} {{.Image}} {{.CreatedAt}}' | sort; }

cmd_install() {
  local domain installed_version
  if [ "${INSTALL_DOCKER:-0}" = 1 ] && { ! command -v docker >/dev/null || ! command -v curl >/dev/null; }; then install_docker; fi
  load_release "$HERE"
  installed_version="$(env_get "$DIR/.env" ARGUS_VERSION)"
  if [ -f "$DIR/.env" ]; then
    domain="${ARGUS_DOMAIN:-$(env_get "$DIR/.env" ARGUS_DOMAIN)}"
    [ "$domain" = "$(env_get "$DIR/.env" ARGUS_DOMAIN)" ] || die "this host is installed for $(env_get "$DIR/.env" ARGUS_DOMAIN); changing the domain is not an install (edit $DIR/.env)"
    [ "${ARGUS_INGEST_DOMAIN-$(env_get "$DIR/.env" ARGUS_INGEST_DOMAIN)}" = "$(env_get "$DIR/.env" ARGUS_INGEST_DOMAIN)" ] ||
      die "this host is installed with ARGUS_INGEST_DOMAIN='$(env_get "$DIR/.env" ARGUS_INGEST_DOMAIN)'; switching between one and two hostnames is not an install (docs/operations.md)"
    take_tunnel_token
    if [ "$installed_version" != "$REL_VERSION" ]; then
      cmd_upgrade
      return
    fi
    check_mcp_remote "$(env_get "$DIR/.env" ARGUS_MCP_REMOTE)"
    preflight "$(public_host)" installed || die "pre-install checks failed"
    say "== release $REL_VERSION is already installed: checking it is complete"
    obtain_image "$HERE"
    copy_release_files "$HERE"
    local before after
    before="$(container_fingerprint)"
    dc up -d --no-build --remove-orphans
    wait_healthy || die "the server did not become healthy"
    bootstrap_projects "$domain"
    after="$(container_fingerprint)"
    if [ "$before" = "$after" ]; then ok "nothing changed: same containers, secrets and keys"; else say "containers changed:"; diff <(echo "$before") <(echo "$after") || true; fi
    cmd_verify
    return
  fi

  domain="${ARGUS_DOMAIN:-}"
  local ingest="${ARGUS_INGEST_DOMAIN:-}" err
  err="$(split_domains_error "$domain" "$ingest")"
  [ -z "$err" ] || die "$err"
  if [ -n "$ingest" ] && [ ! -f "$HERE/Caddyfile.split" ]; then die "this bundle has no Caddyfile.split: the split deployment needs a release from 2026-11 on"; fi
  check_mcp_remote "${ARGUS_MCP_REMOTE:-false}"
  # Split: only the ingest hostname has to reach this machine (the private one comes through the tunnel).
  preflight "$(ingest_host "$domain" "$ingest")" fresh || die "pre-install checks failed; nothing was changed"
  if [ -n "$ingest" ]; then say "== installing Argus $REL_VERSION: ingest https://$ingest (public), dashboard https://$domain (private, tunnel)"; else say "== installing Argus $REL_VERSION for https://$domain"; fi
  install -d -m 700 "$DIR"
  obtain_image "$HERE"
  copy_release_files "$HERE"
  write_env "$domain"
  env_set "$DIR/.env" ARGUS_DOMAIN "$domain"
  if [ -n "$ingest" ]; then
    env_set "$DIR/.env" ARGUS_INGEST_DOMAIN "$ingest"
    env_set "$DIR/.env" ARGUS_CADDYFILE Caddyfile.split
    take_tunnel_token
  fi
  env_set "$DIR/.env" ARGUS_IMAGE "$REL_IMAGE"
  env_set "$DIR/.env" ARGUS_VERSION "$REL_VERSION"
  case "${ARGUS_TLS:-acme}" in
    acme) ;;
    internal) env_set "$DIR/.env" ARGUS_CADDY_TLS "tls internal" ;;
    *) die "ARGUS_TLS must be acme (default) or internal" ;;
  esac
  dc pull -q postgres caddy
  [ -n "$(env_get "$DIR/.env" ARGUS_TUNNEL_TOKEN)" ] && dc pull -q cloudflared
  dc up -d --no-build --remove-orphans
  wait_healthy || die "the server did not become healthy (logs above)"
  bootstrap_projects "$domain"
  cmd_verify
  say
  say "Argus $REL_VERSION is running at https://$domain"
  if [ -n "$ingest" ]; then
    say "  dashboard       : https://$domain, behind Cloudflare Access (deploy/cloudflare/setup.sh); not served on this machine's public ports"
    say "  apps send to    : https://$ingest (the DSN host); CI uploads and ARGUS_URL use https://$domain"
  fi
  say "  dashboard login : $(env_get "$DIR/.env" ARGUS_ADMIN_EMAIL) / password in $DIR/.env (ARGUS_ADMIN_PASSWORD)"
  say "  DSN and keys    : $DIR/bootstrap.json (mode 600): put \"dsn\" into ARGUS_DSN in your app"
  say "  next            : sudo $DIR/install.sh enable-backups [--s3 s3://bucket/prefix]"
}

# Stores the tunnel token (if one was given) in .env of a split installation.
take_tunnel_token() {
  local token
  token="$(tunnel_token_input)"
  [ -n "$token" ] || return 0
  [ -n "${ARGUS_INGEST_DOMAIN:-$(env_get "$DIR/.env" ARGUS_INGEST_DOMAIN)}" ] || die "a tunnel token is only used with ARGUS_INGEST_DOMAIN (split deployment)"
  case "$token" in *[!A-Za-z0-9+/=_-]*) die "the tunnel token has unexpected characters (is ARGUS_TUNNEL_TOKEN_FILE the token from deploy/cloudflare/setup.sh?)" ;; esac
  env_set "$DIR/.env" ARGUS_TUNNEL_TOKEN "$token"
  ok "tunnel token stored in $DIR/.env (mode 600)"
}

# ---------------------------------------------------------------------------------------------
# Upgrade, rollback

cmd_upgrade() {
  local domain from_version from_image plan stamp backup
  load_release "$HERE"
  [ -f "$DIR/.env" ] || die "nothing installed in $DIR; run install"
  domain="$(env_get "$DIR/.env" ARGUS_DOMAIN)"
  from_version="$(env_get "$DIR/.env" ARGUS_VERSION)"
  from_image="$(env_get "$DIR/.env" ARGUS_IMAGE)"
  [ "$from_version" = "$REL_VERSION" ] && { say "release $REL_VERSION is already installed"; cmd_install; return; }
  check_mcp_remote "$(env_get "$DIR/.env" ARGUS_MCP_REMOTE)"
  preflight "$(public_host)" installed || die "pre-install checks failed; nothing was changed"
  obtain_image "$HERE"

  say "== compatibility report"
  say "   installed : ${from_version:-unknown (installed before versioned releases)} ($from_image)"
  say "   target    : $REL_VERSION ($REL_IMAGE, revision ${REL_GIT_SHA:-unknown})"
  if [ -n "$from_version" ] && ! version_ge "$REL_VERSION" "$from_version"; then
    say "   direction : DOWNGRADE (only possible when the schema allows it; see below)"
  fi
  plan="$(ARGUS_IMAGE="$REL_IMAGE" dc run --rm -T migrate migrate --plan 2>/dev/null | tail -1)" || true
  [ -n "$plan" ] || die "the migration pre-check of $REL_VERSION did not run (is postgres up? docker compose logs postgres)"
  say "   schema    : $plan"
  say "   going back: $(printf '%s' "$plan" | reversibility)"
  case "$plan" in *'"action":"refuse"'*) die "upgrade refused by the migration pre-check; nothing was changed" ;; esac
  [ "${ARGUS_YES:-0}" = 1 ] || [ ! -t 0 ] || { read -r -p "continue? [y/N] " a; [ "$a" = y ] || die "aborted"; }

  # Stop intake for the backup + migration window: the backup is then exactly the state the old
  # version left. SDKs retry while the server is away.
  say "== backup before the upgrade (server and worker stopped)"
  dc stop server worker >/dev/null
  stamp="$(date -u +%Y%m%dT%H%M%SZ)"
  backup="$BACKUP_DIR/$stamp-pre-$REL_VERSION"
  BACKUP_OUT="$backup" BACKUP_DIR="$BACKUP_DIR" "$DIR/backup.sh" >/dev/null || { dc start server worker >/dev/null; die "backup failed; the old version keeps running"; }
  ok "backup $backup"
  install -d -m 700 "$DIR/state/previous"
  local f
  for f in $RELEASE_FILES .env; do [ -f "$DIR/$f" ] && cp -p "$DIR/$f" "$DIR/state/previous/$f"; done
  {
    echo "FROM_VERSION=$from_version"
    echo "FROM_IMAGE=$from_image"
    echo "TO_VERSION=$REL_VERSION"
    echo "BACKUP=$backup"
    echo "PLAN_ACTION=$(printf '%s' "$plan" | sed -n 's/.*"action":"\([a-z]*\)".*/\1/p')"
  } >"$DIR/state/last-upgrade.env"
  chmod 600 "$DIR/state/last-upgrade.env"

  say "== switching to $REL_VERSION"
  copy_release_files "$HERE"
  env_set "$DIR/.env" ARGUS_IMAGE "$REL_IMAGE"
  env_set "$DIR/.env" ARGUS_VERSION "$REL_VERSION"
  if ! { dc up -d --no-build --remove-orphans && wait_healthy; }; then
    say
    say "The upgrade to $REL_VERSION did not come up. The way back:"
    say "  sudo $DIR/install.sh rollback      # restores $backup and $from_version"
    exit 1
  fi
  bootstrap_projects "$domain"
  if ! cmd_verify; then
    say
    say "$REL_VERSION runs but did not pass verification. To go back: sudo $DIR/install.sh rollback"
    exit 1
  fi
  ok "upgraded $from_version -> $REL_VERSION; backup kept at $backup"
}

# CSV of deletion requests made since TIME (with their tombstone expiry), from the live database.
export_deletions_since() {
  dc exec -T postgres psql -U argus_owner -d argus -v ON_ERROR_STOP=1 -q -c "\\copy (SELECT r.id, r.tenant_id, r.project_id, r.subject_id, r.requested_by, COALESCE(t.expires_at, now() + interval '30 days') FROM deletion_requests r LEFT JOIN subject_tombstones t ON t.project_id = r.project_id AND t.subject_id = r.subject_id WHERE r.requested_at >= '$1') TO STDOUT WITH (FORMAT csv)"
}

# Re-applies exported deletion requests: same ids (idempotent), tombstone first, then the job
# that deletes the data — what the API does, so a restore cannot bring a deleted person back.
replay_deletions() {
  local csv="$1"
  [ -s "$csv" ] || return 0
  {
    printf '%s\n' "BEGIN;" "CREATE TEMP TABLE replay (id uuid, tenant_id uuid, project_id uuid, subject_id text, requested_by text, expires_at timestamptz);" "COPY replay FROM STDIN WITH (FORMAT csv);"
    cat "$csv"
    printf '%s\n' '\.' \
      "INSERT INTO subject_tombstones (tenant_id, project_id, subject_id, expires_at) SELECT tenant_id, project_id, subject_id, expires_at FROM replay ON CONFLICT (project_id, subject_id) DO UPDATE SET expires_at = GREATEST(subject_tombstones.expires_at, EXCLUDED.expires_at);" \
      "WITH added AS (INSERT INTO deletion_requests (id, tenant_id, project_id, subject_id, requested_by) SELECT id, tenant_id, project_id, subject_id, requested_by FROM replay ON CONFLICT (id) DO NOTHING RETURNING id, tenant_id, project_id, subject_id)" \
      "INSERT INTO jobs (tenant_id, project_id, kind, payload) SELECT tenant_id, project_id, 'delete_subject', jsonb_build_object('request_id', id, 'subject_id', subject_id) FROM added;" \
      "COMMIT;"
  } | dc exec -T postgres psql -U argus_owner -d argus -v ON_ERROR_STOP=1 -q
  ok "re-applied $(wc -l <"$csv" | tr -d ' ') deletion request(s) made after the backup"
}

# Replaces the database (and adds the artifact blobs) with a backup. Server and worker must be stopped.
load_backup() {
  local src="$1"
  dc exec -T postgres psql -U argus_owner -d postgres -v ON_ERROR_STOP=1 -q -c "DROP DATABASE IF EXISTS argus WITH (FORCE)" -c "CREATE DATABASE argus OWNER argus_owner"
  dc exec -T postgres pg_restore -U argus_owner -d argus --no-owner --exit-on-error <"$src/argus.pgdump"
  # Blobs are content-addressed: extracting over existing ones changes nothing.
  dc run --rm --no-deps -T --entrypoint tar server -C /var/lib/argus/data -xf - <"$src/blobs.tar"
}

cmd_rollback() {
  [ -f "$DIR/state/last-upgrade.env" ] || die "no upgrade to roll back (no $DIR/state/last-upgrade.env)"
  local backup from_version action started csv
  backup="$(env_get "$DIR/state/last-upgrade.env" BACKUP)"
  from_version="$(env_get "$DIR/state/last-upgrade.env" FROM_VERSION)"
  action="$(env_get "$DIR/state/last-upgrade.env" PLAN_ACTION)"
  [ -f "$backup/argus.pgdump" ] || die "the pre-upgrade backup $backup is missing"
  (cd "$backup" && sha256sum -c --quiet SHA256SUMS) || die "the pre-upgrade backup $backup is damaged"
  say "== rolling back $(env_get "$DIR/.env" ARGUS_VERSION) -> ${from_version:-previous} from $backup"
  dc stop server worker >/dev/null 2>&1 || true
  if [ "$action" != none ]; then
    # The upgrade changed the schema: the old binary only runs on the backup. Deletions made in
    # between are carried over; everything else written since the upgrade is lost (said plainly).
    started="$(env_get "$backup/MANIFEST" started_at)"
    csv="$DIR/state/deletions-since-upgrade.csv"
    (umask 077; export_deletions_since "$started" >"$csv")
    load_backup "$backup"
    ok "database restored to the state before the upgrade ($started)"
  else
    ok "the upgrade changed no schema: database kept as it is"
  fi
  local f
  for f in $RELEASE_FILES .env; do
    [ -f "$DIR/state/previous/$f" ] && put "$DIR/state/previous/$f" "$DIR/$f" "$(stat -c %a "$DIR/state/previous/$f")"
  done
  dc up -d --no-build --remove-orphans
  wait_healthy || die "the previous version did not become healthy either (logs above)"
  [ -n "${csv:-}" ] && replay_deletions "$csv"
  mv "$DIR/state/last-upgrade.env" "$DIR/state/rolled-back-$(date -u +%Y%m%dT%H%M%SZ).env"
  cmd_verify
  ok "rolled back to ${from_version:-the previous version}"
}

# ---------------------------------------------------------------------------------------------
# Backup, restore, alarms

cmd_backup() { BACKUP_DIR="$BACKUP_DIR" "$DIR/backup.sh"; }

cmd_restore() {
  local src="${1:-}" replay="${2:-}"
  [ -n "$src" ] && [ -f "$src/argus.pgdump" ] || die "usage: install.sh restore <backup dir> [deletions.csv]"
  [ -f "$DIR/.env" ] || die "install this release first (same or newer version than the backup), then restore into it"
  (cd "$src" && sha256sum -c --quiet SHA256SUMS) || die "$src fails its checksums"
  say "== restoring $src (taken $(env_get "$src/MANIFEST" started_at) by $(env_get "$src/MANIFEST" version)) into this installation"
  dc stop server worker >/dev/null
  load_backup "$src"
  local plan
  plan="$(dc run --rm -T migrate migrate --plan 2>/dev/null | tail -1)" || true
  case "$plan" in
    *'"action":"refuse"'*) die "the backup comes from a newer version than this installation ($plan): install that version first" ;;
    *'"action":"migrate"'*) say "   the backup is from an older version; its schema is migrated on start: $plan" ;;
  esac
  if [ -f "$src/config.tar" ]; then
    # Keep this machine's database passwords and domain; take over the dashboard login and keys.
    local tmp k
    tmp="$(mktemp -d)"
    tar -xf "$src/config.tar" -C "$tmp"
    for k in ARGUS_PROJECT ARGUS_ADMIN_EMAIL ARGUS_ADMIN_PASSWORD; do
      [ -n "$(env_get "$tmp/.env" "$k")" ] && env_set "$DIR/.env" "$k" "$(env_get "$tmp/.env" "$k")"
    done
    [ -f "$tmp/bootstrap.json" ] && install -m 600 "$tmp/bootstrap.json" "$DIR/bootstrap.json"
    rm -rf "$tmp"
    ok "dashboard login and project keys taken from the backup"
  fi
  rm -f "$DIR/selftest.json" # its keys belong to the replaced database
  touch "$DIR/.bootstrapped"
  dc up -d --no-build --remove-orphans
  wait_healthy || die "the server did not become healthy on the restored database"
  [ -n "$replay" ] && replay_deletions "$replay"
  bootstrap_projects "$(env_get "$DIR/.env" ARGUS_DOMAIN)"
  say "== consistency"
  restore_counts | sed 's/^/   restored : /'
  sed -n 's/^count_/   backup   : /p' "$src/MANIFEST"
  local missing
  missing="$(missing_blobs)"
  if [ "$missing" = 0 ]; then ok "every uploaded artifact has its blob"; else fail "$missing artifact blob(s) missing"; fi
  if [ "$(restore_counts)" = "$(sed -n 's/^count_//p' "$src/MANIFEST")" ]; then ok "row counts equal the backup's"; else fail "row counts differ from the backup's"; fi
  cmd_verify
  [ "$CHECK_FAILED" = 0 ] || exit 1
}

# Same queries as backup.sh writes into MANIFEST (count_<name>=<n>, sorted).
restore_counts() {
  dc exec -T postgres psql -U argus_owner -d argus -At -F= -c "$(counts_sql)"
}
counts_sql() {
  echo "SELECT * FROM (VALUES ('artifacts_uploaded', (SELECT count(*) FROM artifacts WHERE state = 'uploaded')), ('deletions_completed', (SELECT count(*) FROM deletion_requests WHERE state = 'completed')), ('events', (SELECT count(*) FROM events)), ('issues', (SELECT count(*) FROM issues)), ('projects', (SELECT count(*) FROM projects)), ('tombstones', (SELECT count(*) FROM subject_tombstones)), ('users', (SELECT count(*) FROM users))) c(name, n) ORDER BY name"
}

missing_blobs() {
  comm -23 \
    <(dc exec -T postgres psql -U argus_owner -d argus -At -c "SELECT DISTINCT sha256 FROM artifacts WHERE state = 'uploaded'" | sort) \
    <(dc run --rm --no-deps -T --entrypoint find server /var/lib/argus/data/blobs -type f | awk -F/ 'length($NF)==64 {print $NF}' | sort -u) | wc -l | tr -d ' '
}

cmd_enable_backups() {
  local s3="" at="02:30" pct="${ARGUS_DISK_ALARM_PCT:-85}" webhook="${ARGUS_ALERT_WEBHOOK:-}"
  while [ $# -gt 0 ]; do
    case "$1" in
      --s3) s3="$2"; shift 2 ;;
      --at) at="$2"; shift 2 ;;
      --disk-alarm-pct) pct="$2"; shift 2 ;;
      --webhook) webhook="$2"; shift 2 ;;
      *) die "unknown option $1" ;;
    esac
  done
  command -v systemctl >/dev/null || die "systemd is required for the timers"
  install -d -m 700 "$BACKUP_DIR"
  # Private: backup.env (it may carry the webhook URL). The systemd units below are not secret and
  # are written with the normal 644, so the umask is scoped to this one file.
  (umask 077; cat >"$DIR/backup.env") <<ENV
BACKUP_DIR=$BACKUP_DIR
KEEP_DAYS=${KEEP_DAYS:-14}
BACKUP_S3_URI=$s3
ARGUS_DISK_ALARM_PCT=$pct
ARGUS_ALERT_WEBHOOK=$webhook
ARGUS_BACKUP_MAX_AGE_HOURS=${ARGUS_BACKUP_MAX_AGE_HOURS:-26}
ARGUS_ALARM_REPEAT_HOURS=${ARGUS_ALARM_REPEAT_HOURS:-6}
ENV
  cat >/etc/systemd/system/argus-backup.service <<UNIT
[Unit]
Description=Argus backup (database + artifact blobs + configuration)
After=docker.service
[Service]
Type=oneshot
WorkingDirectory=$DIR
EnvironmentFile=$DIR/backup.env
ExecStart=$DIR/backup.sh
UNIT
  cat >/etc/systemd/system/argus-backup.timer <<UNIT
[Unit]
Description=Nightly Argus backup
[Timer]
OnCalendar=*-*-* $at:00 UTC
RandomizedDelaySec=600
Persistent=true
[Install]
WantedBy=timers.target
UNIT
  cat >/etc/systemd/system/argus-alarm-check.service <<UNIT
[Unit]
Description=Argus operator alarms (disk, backup, worker lag, jobs, artifacts)
After=docker.service
[Service]
Type=oneshot
EnvironmentFile=$DIR/backup.env
ExecStart=$DIR/install.sh alarm-check
UNIT
  cat >/etc/systemd/system/argus-alarm-check.timer <<UNIT
[Unit]
Description=Argus operator alarms every 10 minutes
[Timer]
OnBootSec=2min
OnUnitActiveSec=10min
[Install]
WantedBy=timers.target
UNIT
  # The disk-only timer of earlier versions: alarm-check includes it.
  if [ -f /etc/systemd/system/argus-disk-check.timer ]; then
    systemctl disable --now argus-disk-check.timer >/dev/null 2>&1 || true
    rm -f /etc/systemd/system/argus-disk-check.timer /etc/systemd/system/argus-disk-check.service
  fi
  systemctl daemon-reload
  systemctl enable --now argus-backup.timer argus-alarm-check.timer >/dev/null 2>&1
  say "== first backup now"
  systemctl start argus-backup.service || { journalctl -u argus-backup.service -n 20 --no-pager; die "the first backup failed"; }
  journalctl -u argus-backup.service -n 3 --no-pager -o cat
  local latest
  latest="$(find "$BACKUP_DIR" -mindepth 1 -maxdepth 1 -type d | sort | tail -1)"
  "$DIR/restore-drill.sh" "$latest" | tail -3
  systemctl start argus-alarm-check.service || journalctl -u argus-alarm-check.service -n 20 --no-pager -o cat
  systemctl list-timers argus-backup.timer argus-alarm-check.timer --no-pager | sed -n '1,3p'
  ok "nightly backup at $at UTC${s3:+ to $s3}; alarms every 10 min, disk at ${pct}% (journal${webhook:+ + webhook})"
}

cmd_disk_check() {
  local pct="${ARGUS_DISK_ALARM_PCT:-85}" path used worst=0 msg="" root
  root="$(docker info -f '{{.DockerRootDir}}' 2>/dev/null || echo /var/lib/docker)"
  for path in "$root" "$DIR" "$BACKUP_DIR"; do
    [ -d "$path" ] || continue
    used="$(disk_used_pct "$path")"
    [ "$used" -gt "$worst" ] && worst="$used"
    [ "$used" -ge "$pct" ] && msg="$msg $path=${used}%"
  done
  if [ -z "$msg" ]; then
    say "disk ok (highest ${worst}%, alarm at ${pct}%)"
    return 0
  fi
  logger -t argus -p user.warning "Argus disk alarm on $(hostname):$msg (threshold ${pct}%)" 2>/dev/null || true
  say "DISK ALARM:$msg (threshold ${pct}%)"
  if [ -n "${ARGUS_ALERT_WEBHOOK:-}" ]; then
    curl -fsS --max-time 10 -H 'content-type: application/json' \
      -d "{\"text\":\"Argus disk alarm on $(hostname):$msg (threshold ${pct}%)\",\"host\":\"$(hostname)\",\"kind\":\"argus.disk\"}" "$ARGUS_ALERT_WEBHOOK" >/dev/null || say "webhook delivery failed"
  fi
  return 1 # a failed unit is visible in `systemctl --failed` and monitoring
}

# --- Operator alarms (docs/adr/0027) ---------------------------------------------------------
# One check on a timer, no extra service: the host's disks, the backup's outcome and age, and
# `argus alarms` inside the worker container (worker lag per lane, failing / dead-lettered jobs,
# lost leases, artifact and symbolication errors). Delivered to the journal and, when set, a
# webhook; a webhook is sent when the set of alarms changes, again every ARGUS_ALARM_REPEAT_HOURS
# (6) while it persists, and once when everything is clear again.

# Verdict on the newest backup: "ok <age h>", or "alarm <reason>". Pure: epochs and hours in.
#   backup_verdict NOW LAST_SUCCESS_EPOCH LAST_FAILURE_EPOCH MAX_AGE_HOURS  (empty = none)
backup_verdict() {
  local now="$1" success="$2" failure="$3" max_h="$4"
  if [ -n "$failure" ] && { [ -z "$success" ] || [ "$failure" -gt "$success" ]; }; then
    echo "alarm the last backup run failed ($(((now - failure) / 3600)) h ago); see journalctl -u argus-backup.service"
  elif [ -z "$success" ]; then
    echo "alarm no backup has succeeded yet"
  elif [ $(((now - success) / 3600)) -ge "$max_h" ]; then
    echo "alarm the newest successful backup is $(((now - success) / 3600)) h old (limit ${max_h} h)"
  else
    echo "ok $(((now - success) / 3600))"
  fi
}

# Whether to send the webhook: the set of alarms (KEY, empty = clear) differs from the one last
# sent, or the same set is still firing REPEAT seconds after it was last sent. Pure.
#   alarm_should_notify PREV_KEY PREV_EPOCH KEY NOW REPEAT_SECS
alarm_should_notify() {
  local prev="$1" prev_at="$2" key="$3" now="$4" repeat="$5"
  if [ "$prev" != "$key" ]; then return 0; fi
  [ -n "$key" ] && [ $((now - ${prev_at:-0})) -ge "$repeat" ]
}

# JSON string body (backslash, quote, control characters).
json_str() { printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' | tr '\n\t\r' '   '; }

# Lines "ALARM <check>: <summary>" for the host side; returns 0 always.
host_alarms() {
  local pct="${ARGUS_DISK_ALARM_PCT:-85}" path used root
  root="$(docker info -f '{{.DockerRootDir}}' 2>/dev/null || echo /var/lib/docker)"
  for path in "$root" "$DIR" "$BACKUP_DIR"; do
    [ -d "$path" ] || continue
    used="$(disk_used_pct "$path")"
    [ "$used" -ge "$pct" ] && echo "ALARM disk.host: $path is ${used}% used (threshold ${pct}%)"
  done
  if [ -f "$DIR/backup.env" ]; then
    local success="" failure="" verdict
    [ -f "$BACKUP_DIR/.last-success" ] && success="$(cut -d' ' -f1 "$BACKUP_DIR/.last-success")"
    [ -f "$BACKUP_DIR/.last-failure" ] && failure="$(cut -d' ' -f1 "$BACKUP_DIR/.last-failure")"
    verdict="$(backup_verdict "$(date -u +%s)" "$success" "$failure" "${ARGUS_BACKUP_MAX_AGE_HOURS:-26}")"
    case "$verdict" in alarm*) echo "ALARM backup: ${verdict#alarm }" ;; esac
  else
    echo "WARN backup: nightly backups are not enabled (install.sh enable-backups)"
  fi
  return 0
}

cmd_alarm_check() {
  local host app lines firing key state="$DIR/.alarm-state" prev="" prev_at="" now
  host="$(host_alarms)"
  if dc ps --status running --services 2>/dev/null | grep -qx worker; then
    app="$(dc exec -T worker argus alarms --window-minutes "${ARGUS_ALARM_WINDOW_MINUTES:-15}" 2>&1 | grep -E '^(ALARM|WARN)' || true)"
  else
    app="ALARM worker: the worker container is not running (docker compose ps worker)"
  fi
  lines="$(printf '%s\n%s\n' "$host" "$app" | sed '/^$/d')"
  firing="$(printf '%s\n' "$lines" | grep '^ALARM' || true)"
  [ -n "$lines" ] && printf '%s\n' "$lines"
  # The set of firing checks (names only: a growing number in a summary is the same alarm).
  key="$(printf '%s\n' "$firing" | sed -n 's/^ALARM \([^:]*\):.*/\1/p' | sort -u | tr '\n' ' ' | sed 's/ $//')"
  now="$(date -u +%s)"
  if [ -f "$state" ]; then
    prev_at="$(head -1 "$state" | cut -d' ' -f1)"
    prev="$(head -1 "$state" | cut -d' ' -f2-)"
    [ "$prev" = "$prev_at" ] && prev=""
  fi
  if [ -n "$firing" ]; then
    logger -t argus -p user.warning "Argus alarm on $(hostname): $(printf '%s' "$firing" | tr '\n' ';')" 2>/dev/null || true
  fi
  if alarm_should_notify "$prev" "$prev_at" "$key" "$now" "$((${ARGUS_ALARM_REPEAT_HOURS:-6} * 3600))"; then
    local text
    if [ -n "$firing" ]; then text="Argus alarm on $(hostname): $(printf '%s' "$firing" | tr '\n' ';')"; else text="Argus on $(hostname): all alarms clear"; fi
    if [ -n "${ARGUS_ALERT_WEBHOOK:-}" ]; then
      curl -fsS --max-time 10 -H 'content-type: application/json' \
        -d "{\"text\":\"$(json_str "$text")\",\"host\":\"$(json_str "$(hostname)")\",\"kind\":\"argus.alarm\",\"firing\":\"$(json_str "$key")\"}" "$ARGUS_ALERT_WEBHOOK" >/dev/null || say "webhook delivery failed"
    fi
    printf '%s %s\n' "$now" "$key" >"$state"
  fi
  if [ -n "$firing" ]; then
    return 1 # a failed unit is visible in `systemctl --failed` and monitoring
  fi
  say "no alarm"
}

cmd_status() {
  [ -f "$DIR/.env" ] || die "nothing installed in $DIR"
  say "version   : $(env_get "$DIR/.env" ARGUS_VERSION) ($(env_get "$DIR/.env" ARGUS_IMAGE))"
  if split_installed; then
    say "domain    : https://$(env_get "$DIR/.env" ARGUS_DOMAIN) (private: tunnel + Cloudflare Access$([ -n "$(env_get "$DIR/.env" ARGUS_TUNNEL_TOKEN)" ] || echo ', NO TUNNEL TOKEN YET'))"
    say "ingest    : https://$(env_get "$DIR/.env" ARGUS_INGEST_DOMAIN) (public, ingest only)"
  else
    say "domain    : https://$(env_get "$DIR/.env" ARGUS_DOMAIN)"
  fi
  say "schema    : $(dc run --rm -T migrate migrate --plan 2>/dev/null | tail -1)"
  dc ps --format '            {{.Service}} {{.State}} {{.Health}}'
  say "backups   : $(find "$BACKUP_DIR" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | wc -l | tr -d ' ') in $BACKUP_DIR, newest $(find "$BACKUP_DIR" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort | tail -1)"
  say "timers    : $(systemctl is-active argus-backup.timer 2>/dev/null || true) backup, $(systemctl is-active argus-alarm-check.timer 2>/dev/null || true) alarms"
  cmd_alarm_check || true
}

main() {
  local cmd="install"
  INSTALL_DOCKER=0
  while [ $# -gt 0 ]; do
    case "$1" in
      --install-docker) INSTALL_DOCKER=1; shift ;;
      -y | --yes) export ARGUS_YES=1; shift ;;
      -h | --help) sed -n '2,/^set -euo/p' "${BASH_SOURCE[0]}" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
      *) cmd="$1"; shift; break ;;
    esac
  done
  case "$cmd" in
    check)
      if [ "$INSTALL_DOCKER" = 1 ] && { ! command -v docker >/dev/null || ! command -v curl >/dev/null; }; then install_docker; fi
      load_release "$HERE"
      if [ -f "$DIR/.env" ]; then preflight "$(public_host)" installed; else preflight "$(ingest_host "${ARGUS_DOMAIN:-}" "${ARGUS_INGEST_DOMAIN:-}")" fresh; fi
      ;;
    install) cmd_install ;;
    upgrade) cmd_upgrade ;;
    rollback) cmd_rollback ;;
    verify) cmd_verify "$@" ;;
    status) cmd_status ;;
    backup) cmd_backup ;;
    restore) cmd_restore "$@" ;;
    enable-backups) cmd_enable_backups "$@" ;;
    disk-check) cmd_disk_check ;;
    alarm-check) cmd_alarm_check ;;
    *) die "unknown command $cmd (install.sh --help)" ;;
  esac
}

[ "${ARGUS_INSTALL_LIB:-0}" = 1 ] || main "$@"
