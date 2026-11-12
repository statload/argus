#!/usr/bin/env bash
# One-command install of the Argus "Lite" profile (Caddy + server + worker + Postgres) on a
# fresh Linux host with Docker and the compose plugin:
#
#   curl -fsSL https://raw.githubusercontent.com/Saati-Ne-Kadar/argus/main/deploy/install.sh \
#     | ARGUS_DOMAIN=argus.example.com ARGUS_ADMIN_EMAIL=you@example.com bash
#
# ARGUS_DOMAIN must already resolve to this host (ports 80 and 443 open): Caddy obtains the
# certificate for it. Secrets are generated here and stay in $ARGUS_DIR/.env (mode 600).
# Re-running upgrades to ARGUS_IMAGE and never regenerates secrets or bootstraps twice.
set -euo pipefail
DIR="${ARGUS_DIR:-/opt/argus}"
REF="${ARGUS_REF:-main}"
RAW="${ARGUS_RAW_BASE:-https://raw.githubusercontent.com/Saati-Ne-Kadar/argus/$REF/deploy}"
IMAGE="${ARGUS_IMAGE:-ghcr.io/saati-ne-kadar/argus:latest}"
PROJECT="${ARGUS_PROJECT:-app}"
: "${ARGUS_DOMAIN:?set ARGUS_DOMAIN to the public hostname of this server}"
ADMIN_EMAIL="${ARGUS_ADMIN_EMAIL:-admin@$ARGUS_DOMAIN}"

case "$(uname -m)" in
  aarch64|arm64) ;;
  *) [ -n "${ARGUS_IMAGE:-}" ] || { echo "the published image is arm64 only for now; on $(uname -m) build it (deploy/Dockerfile) and pass ARGUS_IMAGE"; exit 1; } ;;
esac
command -v docker >/dev/null || { echo "docker is not installed (https://docs.docker.com/engine/install/)"; exit 1; }
docker compose version >/dev/null 2>&1 || { echo "the docker compose plugin is not installed"; exit 1; }

mkdir -p "$DIR" && cd "$DIR"
curl -fsSL "$RAW/compose.yaml" -o compose.yaml
curl -fsSL "$RAW/Caddyfile" -o Caddyfile
if [ ! -f .env ]; then
  umask 077
  r() { head -c 20 /dev/urandom | od -An -tx1 | tr -d ' \n'; }
  cat > .env <<ENV
ARGUS_OWNER_DB_PASSWORD=$(r)
ARGUS_APP_DB_PASSWORD=$(r)
ARGUS_PROJECT=$PROJECT
ARGUS_ADMIN_EMAIL=$ADMIN_EMAIL
ARGUS_ADMIN_PASSWORD=$(r)
ARGUS_WORKER_CONCURRENCY=2
ENV
fi
sed -i.bak '/^ARGUS_IMAGE=/d;/^ARGUS_DOMAIN=/d' .env && rm -f .env.bak
{ echo "ARGUS_IMAGE=$IMAGE"; echo "ARGUS_DOMAIN=$ARGUS_DOMAIN"; } >> .env

docker compose pull -q postgres caddy server
docker compose up -d --no-build --remove-orphans
for i in $(seq 1 60); do [ "$(docker compose ps server --format '{{.Health}}')" = healthy ] && break; sleep 3; done
if [ "$(docker compose ps server --format '{{.Health}}')" != healthy ]; then
  docker compose logs --tail 40 migrate server worker
  echo "the server did not become healthy"; exit 1
fi

if [ ! -f .bootstrapped ]; then
  ( umask 077; docker compose run --rm -T bootstrap bootstrap --project "$PROJECT" --admin-email "$ADMIN_EMAIL" --public-url "https://$ARGUS_DOMAIN" --json | tail -1 > bootstrap.json )
  touch .bootstrapped
  echo
  echo "Argus is running at https://$ARGUS_DOMAIN"
  echo "  dashboard login : $ADMIN_EMAIL / password in $DIR/.env (ARGUS_ADMIN_PASSWORD)"
  echo "  DSN and keys    : $DIR/bootstrap.json (mode 600) — put \"dsn\" into ARGUS_DSN in your app"
else
  echo "Argus upgraded to $IMAGE at https://$ARGUS_DOMAIN"
fi
