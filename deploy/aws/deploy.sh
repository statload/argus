#!/usr/bin/env bash
# Deploys (or upgrades) Argus on the host created by provision.sh. No SSH: everything goes
# through SSM. Secrets are generated ON the server and never pass through this machine or the SSM
# command history; the bootstrap output (DSN, keys, admin password) is written by the server into
# SSM Parameter Store as SecureStrings under /argus/<name>/.
#
#   AWS_PROFILE=… deploy/aws/deploy.sh [name]                  # default: argus-staging, newest green image build
#   ARGUS_DOMAIN=argus.example.com deploy/aws/deploy.sh        # real hostname instead of sslip.io
#   ARGUS_MCP_REMOTE=true deploy/aws/deploy.sh                 # turn the remote MCP endpoint on (or false: off); unset keeps the server's setting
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

# The server may write its bootstrap output to Parameter Store (and nothing else).
aws iam put-role-policy --role-name "$NAME" --policy-name argus-parameters --policy-document "{\"Version\":\"2012-10-17\",\"Statement\":[{\"Effect\":\"Allow\",\"Action\":[\"ssm:PutParameter\"],\"Resource\":\"arn:aws:ssm:$REGION:$ACCOUNT:parameter/argus/$NAME/*\"}]}"

b64() { base64 < "$1" | tr -d '\n'; }
REMOTE="$(cat <<'SH'
set -euo pipefail
cd /opt/argus
for i in $(seq 1 90); do [ -f .provisioned ] && break; sleep 2; done
echo "$COMPOSE_B64" | base64 -d > compose.yaml
echo "$CADDY_B64" | base64 -d > Caddyfile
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
# compose never pulls the Argus image itself (pull_policy: never): it is pulled here, by digest.
docker pull -q "$IMAGE" >/dev/null
docker compose pull -q postgres caddy
docker compose up -d --no-build --remove-orphans
for i in $(seq 1 60); do [ "$(docker compose ps server --format '{{.Health}}')" = healthy ] && break; sleep 3; done
docker compose ps --format '{{.Service}} {{.State}} {{.Health}}'
[ "$(docker compose ps server --format '{{.Health}}')" = healthy ] || { docker compose logs --tail 40 server worker; echo "server did not become healthy"; exit 1; }
if [ ! -f .bootstrapped ]; then
  OUT="$(docker compose run --rm -T bootstrap bootstrap --project "$PROJECT" --admin-email "$ADMIN_EMAIL" --public-url "https://$DOMAIN" --json | tail -1)"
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
ENVS="export NAME='$NAME' REGION='$REGION' DOMAIN='$DOMAIN' IMAGE='$IMAGE' MCP_REMOTE='$MCP_REMOTE' PROJECT='$PROJECT' ADMIN_EMAIL='$ADMIN_EMAIL' COMPOSE_B64='$(b64 "$HERE/../compose.yaml")' CADDY_B64='$(b64 "$HERE/../Caddyfile")'"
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
for _ in $(seq 1 30); do curl -fsS --max-time 20 "https://$DOMAIN/health" 2>/dev/null && { echo " ← https://$DOMAIN/health"; OK=1; break; }; sleep 4; done
[ "${OK:-}" = 1 ] || { echo "https://$DOMAIN/health did not become healthy"; exit 1; }
echo "keys:  aws ssm get-parameter --with-decryption --name /argus/$NAME/bootstrap --query Parameter.Value --output text"
