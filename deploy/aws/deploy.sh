#!/usr/bin/env bash
# Deploys (or upgrades) Argus on the host created by provision.sh. No SSH: everything goes
# through SSM. Secrets are generated ON the server and never pass through this machine or the SSM
# command history; the bootstrap output (DSN, keys, admin password) is written by the server into
# SSM Parameter Store as SecureStrings under /argus/<name>/.
#
#   AWS_PROFILE=… deploy/aws/deploy.sh [name]                  # default: argus-staging, newest green image build
#   ARGUS_DOMAIN=argus.example.com deploy/aws/deploy.sh        # real hostname instead of sslip.io
#   ARGUS_MCP_REMOTE=true deploy/aws/deploy.sh                 # turn the remote MCP endpoint on (or false: off); unset keeps the server's setting
#   ARGUS_RETENTION_TIMELINE_DAYS=14 ARGUS_RETENTION_ERROR_DAYS=30 deploy/aws/deploy.sh   # retention (disk); unset keeps the server's
#
# Split deployment (private dashboard behind Cloudflare Access, docs/adr/0032, docs/operations.md
# "Production with a private dashboard"): name the public ingest hostname too. The tunnel token is
# read ON the server from SSM /argus/<name>/tunnel-token (deploy/cloudflare/setup.sh puts it there):
#
#   ARGUS_DOMAIN=argus.example.com ARGUS_INGEST_DOMAIN=argus-in.example.com deploy/aws/deploy.sh argus-prod
#   ARGUS_INGEST_PIPELINE=on …  # a build pipeline's routes (uploads, release proof, fix-attempt report) on the
#                               # ingest hostname too (or off); unset keeps the server's setting
#
# A split installation stays split: a later run without ARGUS_INGEST_DOMAIN is refused instead of
# turning the private dashboard into a public one.
#
# Image: the CI artifact is pushed to the account's ECR with your credentials; the server pulls
# with its instance role and holds no registry token.
set -euo pipefail
NAME="${1:-argus-staging}"
HERE="$(cd "$(dirname "$0")" && pwd)"
export AWS_PAGER=""; REGION="${AWS_REGION:-$(aws configure get region)}"; export AWS_DEFAULT_REGION="$REGION"
ACCOUNT="$(aws sts get-caller-identity --query Account --output text)"
ECR="$ACCOUNT.dkr.ecr.$REGION.amazonaws.com/argus"
ID="$(aws ec2 describe-instances --filters "Name=tag:Name,Values=$NAME" "Name=tag:Project,Values=argus" "Name=instance-state-name,Values=running" --query 'Reservations[0].Instances[0].InstanceId' --output text)"
IP="$(aws ec2 describe-addresses --filters "Name=tag:Name,Values=$NAME" --query 'Addresses[0].PublicIp' --output text)"
[ "$ID" != None ] && [ "$IP" != None ] || { echo "no running instance named $NAME; run provision.sh first"; exit 1; }
DOMAIN="${ARGUS_DOMAIN:-$(echo "$IP" | tr . -).sslip.io}"
PROJECT="${ARGUS_PROJECT:-app}"; ADMIN_EMAIL="${ARGUS_ADMIN_EMAIL:-admin@$DOMAIN}"
# Split deployment: the hostname that reaches this machine directly is the ingest one.
INGEST="${ARGUS_INGEST_DOMAIN:-}"
if [ -n "$INGEST" ]; then
  [ -n "${ARGUS_DOMAIN:-}" ] || { echo "ARGUS_INGEST_DOMAIN needs ARGUS_DOMAIN (the private hostname)"; exit 1; }
  [ "$INGEST" != "$DOMAIN" ] || { echo "ARGUS_INGEST_DOMAIN must differ from ARGUS_DOMAIN"; exit 1; }
fi
PUBLIC="${INGEST:-$DOMAIN}"

# Registry logins go to a throwaway config: nothing is written to ~/.docker (and a broken
# Docker Desktop credential helper cannot get in the way).
DOCKER_CONFIG="$(mktemp -d)"; export DOCKER_CONFIG; trap 'rm -rf "$DOCKER_CONFIG"' EXIT
echo "== image → ECR"
# The image is built by CI (.github/workflows/image.yml) and exported as a workflow artifact.
# It is downloaded with the GitHub CLI and pushed to this account's ECR with YOUR AWS credentials;
# the server then pulls it with its instance role, so no registry token ever lives on it.
REPO="${ARGUS_GITHUB_REPO:-Saati-Ne-Kadar/argus}"
RUN="${ARGUS_IMAGE_RUN:-$(gh run list --repo "$REPO" --workflow image --branch main --status success --limit 1 --json databaseId -q '.[0].databaseId')}"
[ -n "$RUN" ] || { echo "no successful image build found in $REPO"; exit 1; }
WORK="$(mktemp -d)"; export DOCKER_CONFIG="$WORK/docker"; mkdir -p "$DOCKER_CONFIG"; trap 'rm -rf "$WORK"' EXIT
gh run download "$RUN" --repo "$REPO" --name argus-image-arm64 --dir "$WORK"
gunzip "$WORK/argus-image-arm64.tar.gz"
aws ecr get-login-password | crane auth login "$ACCOUNT.dkr.ecr.$REGION.amazonaws.com" -u AWS --password-stdin 2>/dev/null
TAG="run-$RUN"
crane push "$WORK/argus-image-arm64.tar" "$ECR:$TAG" >/dev/null
DIGEST="$(crane digest "$ECR:$TAG")"; IMAGE="$ECR@$DIGEST"; echo "   build $RUN → $IMAGE"

# The server may write its bootstrap output to Parameter Store (and nothing else); a split
# installation may also read its tunnel token there.
STATEMENTS="{\"Effect\":\"Allow\",\"Action\":[\"ssm:PutParameter\"],\"Resource\":\"arn:aws:ssm:$REGION:$ACCOUNT:parameter/argus/$NAME/*\"}"
[ -n "$INGEST" ] && STATEMENTS="$STATEMENTS,{\"Effect\":\"Allow\",\"Action\":[\"ssm:GetParameter\"],\"Resource\":\"arn:aws:ssm:$REGION:$ACCOUNT:parameter/argus/$NAME/tunnel-token\"}"
# The triage provider key and workspace id, when the operator stored them, are read by the server too.
STATEMENTS="$STATEMENTS,{\"Effect\":\"Allow\",\"Action\":[\"ssm:GetParameter\"],\"Resource\":[\"arn:aws:ssm:$REGION:$ACCOUNT:parameter/argus/$NAME/triage-anthropic-api-key\",\"arn:aws:ssm:$REGION:$ACCOUNT:parameter/argus/$NAME/triage-anthropic-workspace-id\"]}"
aws iam put-role-policy --role-name "$NAME" --policy-name argus-parameters --policy-document "{\"Version\":\"2012-10-17\",\"Statement\":[$STATEMENTS]}"

b64() { base64 < "$1" | tr -d '\n'; }
REMOTE="$(cat <<'SH'
set -euo pipefail
cd /opt/argus
for i in $(seq 1 90); do [ -f .provisioned ] && break; sleep 2; done
# A split installation is never turned back into a single-hostname one by omission.
if [ -z "$INGEST" ] && [ -f .env ] && grep -q '^ARGUS_INGEST_DOMAIN=.' .env; then
  echo "this installation is split ($(grep '^ARGUS_INGEST_DOMAIN=' .env | cut -d= -f2) public, $(grep '^ARGUS_DOMAIN=' .env | cut -d= -f2) private): pass ARGUS_DOMAIN and ARGUS_INGEST_DOMAIN"
  exit 1
fi
echo "$COMPOSE_B64" | base64 -d > compose.yaml
echo "$CADDY_B64" | base64 -d > Caddyfile
echo "$CADDY_SPLIT_B64" | base64 -d > Caddyfile.split
if [ ! -f .env ]; then
  umask 077
  r() { openssl rand -hex 20; }
  cat > .env <<ENV
ARGUS_DOMAIN=$DOMAIN
ARGUS_OWNER_DB_PASSWORD=$(r)
ARGUS_APP_DB_PASSWORD=$(r)
ARGUS_PROJECT=$PROJECT
ARGUS_ADMIN_EMAIL=$ADMIN_EMAIL
ARGUS_ADMIN_PASSWORD=$(r)
ARGUS_WORKER_CONCURRENCY=2
ENV
fi
sed -i "/^ARGUS_IMAGE=/d;/^ARGUS_DOMAIN=/d" .env
{ echo "ARGUS_IMAGE=$IMAGE"; echo "ARGUS_DOMAIN=$DOMAIN"; } >> .env
# Remote MCP endpoint (ADR 0018): only changed when the caller says so; otherwise the server keeps its setting.
if [ -n "$MCP_REMOTE" ]; then sed -i "/^ARGUS_MCP_REMOTE=/d" .env; echo "ARGUS_MCP_REMOTE=$MCP_REMOTE" >> .env; fi
# Retention in days (disk choice, docs/operations.md "Disk and retention"): only changed when given.
if [ -n "$RET_TIMELINE" ]; then sed -i "/^ARGUS_RETENTION_TIMELINE_DAYS=/d" .env; echo "ARGUS_RETENTION_TIMELINE_DAYS=$RET_TIMELINE" >> .env; fi
if [ -n "$RET_ERROR" ]; then sed -i "/^ARGUS_RETENTION_ERROR_DAYS=/d" .env; echo "ARGUS_RETENTION_ERROR_DAYS=$RET_ERROR" >> .env; fi
# The routes of a build pipeline on the ingest hostname (Caddyfile.split): only changed when given; the old
# name ARGUS_INGEST_UPLOADS is replaced by it.
if [ -n "$PIPELINE" ]; then sed -i "/^ARGUS_INGEST_PIPELINE=/d;/^ARGUS_INGEST_UPLOADS=/d" .env; echo "ARGUS_INGEST_PIPELINE=$PIPELINE" >> .env; fi
if [ -n "$INGEST" ]; then
  # Split: Caddy serves only ingest on 80/443; the private hostname comes through the tunnel.
  sed -i "/^ARGUS_INGEST_DOMAIN=/d;/^ARGUS_CADDYFILE=/d;/^ARGUS_TUNNEL_TOKEN=/d;/^COMPOSE_PROFILES=/d" .env
  { echo "ARGUS_INGEST_DOMAIN=$INGEST"; echo "ARGUS_CADDYFILE=Caddyfile.split"; } >> .env
  if TOKEN="$(aws ssm get-parameter --region "$REGION" --with-decryption --name "/argus/$NAME/tunnel-token" --query Parameter.Value --output text 2>/dev/null)" && [ -n "$TOKEN" ]; then
    { echo "ARGUS_TUNNEL_TOKEN=$TOKEN"; echo "COMPOSE_PROFILES=tunnel"; } >> .env
    echo "tunnel token read from SSM /argus/$NAME/tunnel-token"
  else
    echo "WARN no tunnel token in SSM /argus/$NAME/tunnel-token yet (deploy/cloudflare/setup.sh apply): $DOMAIN is not served until it exists and this runs again"
  fi
  unset TOKEN
fi
# Triage provider: the key and the workspace id live in SSM (/argus/$NAME/triage-anthropic-api-key, SecureString;
# /argus/$NAME/triage-anthropic-workspace-id) and are read here, on the server; absent parameters leave triage without
# a provider. Whether triage runs, with which model and budget, is a project setting (PUT …/settings/triage).
sed -i "/^ARGUS_TRIAGE_ANTHROPIC_API_KEY=/d;/^ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID=/d" .env
if TK="$(aws ssm get-parameter --region "$REGION" --with-decryption --name "/argus/$NAME/triage-anthropic-api-key" --query Parameter.Value --output text 2>/dev/null)" && [ -n "$TK" ]; then
  echo "ARGUS_TRIAGE_ANTHROPIC_API_KEY=$TK" >> .env
  if TW="$(aws ssm get-parameter --region "$REGION" --name "/argus/$NAME/triage-anthropic-workspace-id" --query Parameter.Value --output text 2>/dev/null)" && [ -n "$TW" ]; then echo "ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID=$TW" >> .env; fi
  echo "triage provider key read from SSM /argus/$NAME/triage-anthropic-api-key"
fi
unset TK TW
# compose never pulls the Argus image itself (pull_policy: never): it is pulled here, by digest.
docker pull -q "$IMAGE" >/dev/null
docker compose pull -q postgres caddy
if grep -q '^COMPOSE_PROFILES=tunnel' .env; then docker compose pull -q cloudflared; fi
docker compose up -d --no-build --remove-orphans
for i in $(seq 1 60); do [ "$(docker compose ps server --format '{{.Health}}')" = healthy ] && break; sleep 3; done
docker compose ps --format '{{.Service}} {{.State}} {{.Health}}'
[ "$(docker compose ps server --format '{{.Health}}')" = healthy ] || { docker compose logs --tail 40 server worker; echo "server did not become healthy"; exit 1; }
if [ ! -f .bootstrapped ]; then
  # The DSN names the hostname apps send to (the ingest hostname when split).
  OUT="$(docker compose run --rm -T bootstrap bootstrap --project "$PROJECT" --admin-email "$ADMIN_EMAIL" --public-url "https://${INGEST:-$DOMAIN}" --json | tail -1)"
  aws ssm put-parameter --region "$REGION" --name "/argus/$NAME/bootstrap" --type SecureString --overwrite --value "$OUT" >/dev/null
  aws ssm put-parameter --region "$REGION" --name "/argus/$NAME/admin-password" --type SecureString --overwrite --value "$(grep ^ARGUS_ADMIN_PASSWORD= .env | cut -d= -f2)" >/dev/null
  touch .bootstrapped
  echo "bootstrapped project $PROJECT"
fi
docker image prune -f >/dev/null
SH
)"
MCP_REMOTE="${ARGUS_MCP_REMOTE:-}"
case "$MCP_REMOTE" in ""|true|false) ;; *) echo "ARGUS_MCP_REMOTE must be true or false"; exit 1 ;; esac
# ARGUS_INGEST_UPLOADS is the old name of the switch: it still works when the new one is not given.
PIPELINE="${ARGUS_INGEST_PIPELINE:-${ARGUS_INGEST_UPLOADS:-}}"
case "$PIPELINE" in ""|on|off) ;; *) echo "ARGUS_INGEST_PIPELINE must be on or off"; exit 1 ;; esac
[ -z "$PIPELINE" ] || [ -n "$INGEST" ] || { echo "ARGUS_INGEST_PIPELINE belongs to a split deployment (ARGUS_INGEST_DOMAIN)"; exit 1; }
RET_TIMELINE="${ARGUS_RETENTION_TIMELINE_DAYS:-}"; RET_ERROR="${ARGUS_RETENTION_ERROR_DAYS:-}"
for v in "$RET_TIMELINE" "$RET_ERROR"; do case "$v" in ""|[1-9]|[1-9][0-9]|[1-9][0-9][0-9]) ;; *) echo "ARGUS_RETENTION_*_DAYS must be a number of days (1-999)"; exit 1 ;; esac; done
ENVS="export NAME='$NAME' REGION='$REGION' DOMAIN='$DOMAIN' INGEST='$INGEST' RET_TIMELINE='$RET_TIMELINE' RET_ERROR='$RET_ERROR' IMAGE='$IMAGE' MCP_REMOTE='$MCP_REMOTE' PIPELINE='$PIPELINE' PROJECT='$PROJECT' ADMIN_EMAIL='$ADMIN_EMAIL' COMPOSE_B64='$(b64 "$HERE/../compose.yaml")' CADDY_B64='$(b64 "$HERE/../Caddyfile")' CADDY_SPLIT_B64='$(b64 "$HERE/../Caddyfile.split")'"
PARAMS="$(python3 -c "import json,sys;print(json.dumps({'commands':[sys.argv[1], sys.argv[2]], 'executionTimeout':['900']}))" "$ENVS" "$REMOTE")"
echo "== deploy on $ID ($DOMAIN)"
for _ in $(seq 1 40); do aws ssm describe-instance-information --filters "Key=InstanceIds,Values=$ID" --query 'InstanceInformationList[0].PingStatus' --output text 2>/dev/null | grep -q Online && break; sleep 5; done
CMD="$(aws ssm send-command --instance-ids "$ID" --document-name AWS-RunShellScript --parameters "$PARAMS" --query Command.CommandId --output text)"
# `aws ssm wait` gives up after ~100 s; a first deploy (image pull + migrations) takes longer.
for _ in $(seq 1 180); do
  STATUS="$(aws ssm get-command-invocation --command-id "$CMD" --instance-id "$ID" --query Status --output text 2>/dev/null || echo Pending)"
  case "$STATUS" in Pending|InProgress|Delayed) sleep 5 ;; *) break ;; esac
done
aws ssm get-command-invocation --command-id "$CMD" --instance-id "$ID" --query '[Status,StandardOutputContent,StandardErrorContent]' --output text | tail -25
[ "$STATUS" = Success ] || { echo "deploy command ended with status $STATUS"; exit 1; }
echo "== check"
# The first request also waits for the TLS certificate to be issued.
for _ in $(seq 1 30); do curl -fsS --max-time 20 "https://$PUBLIC/health" 2>/dev/null && { echo " ← https://$PUBLIC/health"; OK=1; break; }; sleep 4; done
[ "${OK:-}" = 1 ] || { echo "https://$PUBLIC/health did not become healthy"; exit 1; }
if [ -n "$INGEST" ]; then
  # From here (outside): the ingest hostname serves ingest only, the origin IP does not serve the
  # private hostname, and the private hostname asks for the Access login.
  code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 20 "https://$INGEST/api/v1/projects" || true)"
  [ "$code" = 404 ] || { echo "https://$INGEST/api/v1/projects answered $code (must be 404: ingest only)"; exit 1; }
  echo "ok    https://$INGEST serves ingest only"
  if curl -s -o /dev/null -k --max-time 20 --resolve "$DOMAIN:443:$IP" "https://$DOMAIN/"; then
    echo "the origin $IP answers https for $DOMAIN: the private hostname must only come through the tunnel"; exit 1
  fi
  echo "ok    the origin $IP does not serve $DOMAIN"
  read -r code location < <(curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' --max-time 20 "https://$DOMAIN/" || echo "000 ")
  host="$(printf '%s' "${location:-}" | sed -n 's|^https://\([^/:?]*\).*|\1|p')"
  case "$code $host" in
    30[1278]\ *.cloudflareaccess.com | 401\ * | 403\ *) echo "ok    https://$DOMAIN/ asks for the Cloudflare Access login ($code)" ;;
    000\ *) echo "WARN  https://$DOMAIN/ does not answer (DNS / tunnel not set up yet: deploy/cloudflare/setup.sh apply, then run this again)" ;;
    *) echo "https://$DOMAIN/ answered $code ${location:-} WITHOUT the Access login: the dashboard is public; check deploy/cloudflare/setup.sh plan"; exit 1 ;;
  esac
  echo "dashboard: https://$DOMAIN (Access login, then the Argus login)   apps send to: https://$INGEST"
fi
echo "keys:  aws ssm get-parameter --with-decryption --name /argus/$NAME/bootstrap --query Parameter.Value --output text"
