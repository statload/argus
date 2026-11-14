#!/usr/bin/env bash
# The production-shape capacity measurement (docs/adr/0027, G16), on two short-lived AWS machines,
# end to end: install a release bundle on a fresh t4g.small (the staging shape: 2 vCPU, 2 GiB, 30 GB
# gp3, Ubuntu 24.04 arm64, the Lite compose stack with fsync on), drive it from a second machine
# in the same subnet (so the load generator takes no CPU from the server), write the capacity
# report, copy everything back, delete everything.
#
#   scripts/capacity-load/aws.sh plan                                  # what it creates and costs; touches nothing
#   CONFIRM=yes AWS_PROFILE=… AWS_REGION=… scripts/capacity-load/aws.sh run <bundle-dir> [evidence-dir]
#   AWS_PROFILE=… scripts/capacity-load/aws.sh resume <evidence-dir> <phase>   # phase: install client poll results report
#   AWS_PROFILE=… scripts/capacity-load/aws.sh teardown <evidence-dir> # delete what the ledger lists (idempotent)
#   AWS_PROFILE=… scripts/capacity-load/aws.sh leftovers               # anything of Project=argus-g16-capacity still there
#
# <bundle-dir> holds argus-<version>-linux-arm64.tar.gz (deploy/release/make-bundle.sh, or the image
# workflow's `argus-bundles` artifact). Never the staging server: both machines are new, tagged
# Project=argus-g16-capacity, written to the ledger before use, and deleted at the end. A failed step
# keeps its stdout / stderr, the instance's step log and a diagnosis in the evidence directory, then
# deletes everything — unless KEEP=1 (keep always) or KEEP_ON_FAILURE=1 (keep only on failure, to
# fix and `resume` that phase on the same machines; `teardown` afterwards). Each machine powers itself
# off — and is thereby terminated — MAX_HOURS after launch whatever happens here (budget guard).
# No inbound port from the internet: SSM only; the security group of the machine under test admits
# the load generator's group on 443 (Argus through Caddy), 5432 (Postgres, for the harness's sizes and
# queue reads) and 56490 (sut_agent.py: memory, disk, backup).
#
# Settings: SEED_EVENTS (2000000), SOAK_MINUTES (120), STEP_SECS (180), START_RATE (50), PROJECTS (8,
# spreads the per-project ingest limit of 200 events/s), CREDITS (unlimited | standard: the CPU credit
# mode of the t4g.small; staging's own mode decides which number applies to it), CLIENT_TYPE (t4g.medium),
# MAX_HOURS (8, whole hours), DRAIN_TIMEOUT (14400 s: how long run.py waits for the queue to drain after the seed),
# RUN_ARGS (extra run.py options, e.g. for `resume … client`: "--skip seed,sizing"), OUT_NAME (out).
#
# macOS bash 3.2 and the AWS CLI v2 are enough on this side.
set -euo pipefail
export AWS_PAGER=""
TAG_PROJECT=argus-g16-capacity
HERE="$(cd "$(dirname "$0")" && pwd)"
CMD="${1:-}"; shift || true
SEED_EVENTS="${SEED_EVENTS:-2000000}" SOAK_MINUTES="${SOAK_MINUTES:-120}" STEP_SECS="${STEP_SECS:-180}" START_RATE="${START_RATE:-50}"
PROJECTS="${PROJECTS:-8}" CREDITS="${CREDITS:-unlimited}" CLIENT_TYPE="${CLIENT_TYPE:-t4g.medium}"
MAX_HOURS="${MAX_HOURS:-8}" DRAIN_TIMEOUT="${DRAIN_TIMEOUT:-14400}" RUN_ARGS="${RUN_ARGS:-}" OUT_NAME="${OUT_NAME:-out}"
PHASES="install client poll results report"

plan() {
  cat <<PLAN
scripts/capacity-load/aws.sh run — what it creates (all tagged Project=$TAG_PROJECT, deleted at the end):

  EC2  1 × t4g.small  (machine under test: Ubuntu 24.04 arm64, 30 GB gp3 encrypted, CPU credits: $CREDITS)
  EC2  1 × $CLIENT_TYPE (load generator: Ubuntu 24.04 arm64, 12 GB gp3 encrypted), same subnet (no transfer charge)
  S3   1 bucket (bundle, harness, keys, results; public access blocked, objects expire after 1 day)
  IAM  1 role + instance profile (AmazonSSMManagedInstanceCore + read/write of that bucket only)
  VPC  2 security groups in the default VPC, no inbound rule from the internet

Both machines power off (and are thereby terminated) $MAX_HOURS h after launch whatever happens (MAX_HOURS).

Run time, estimated: install 10 min + seed $SEED_EVENTS events (≈ 1–3 h, at what the machine processes) + per-kind
sizing 10 min + rate steps of $STEP_SECS s (≈ 30 min) + soak $SOAK_MINUTES min + backup ≈ 5–7 h in all.

Cost, list prices (eu-central-1, 2026-11; us-east-1 is ≈ 12 % lower), for 7 h:
  t4g.small  \$0.0192/h × 7 h                          ≈ \$0.13
  $CLIENT_TYPE \$0.0384/h × 7 h                          ≈ \$0.27
  t4g.small CPU credits above the baseline (unlimited mode: \$0.04 per vCPU-hour, both vCPUs busy)
                                                    ≤ \$0.45   (standard mode: \$0, the CPU is throttled instead)
  EBS gp3 42 GB × \$0.0952/GB-month × 7 h              ≈ \$0.04
  S3 < 1 GB for a day, requests                       < \$0.01
  Total                                               ≈ \$0.90, under \$2 even if it runs twice as long.

Nothing is created until: CONFIRM=yes scripts/capacity-load/aws.sh run <bundle-dir>
PLAN
}

ledger() { echo "$1 $2" >>"$LEDGER"; }
log() { printf '[%s] %s\n' "$(date -u +%H:%M:%S)" "$*" >&2; }
tags() { echo "ResourceType=$1,Tags=[{Key=Project,Value=$TAG_PROJECT},{Key=Name,Value=$2}]"; }
region() { REGION="${AWS_REGION:-${AWS_DEFAULT_REGION:-$(aws configure get region || true)}}"; [ -n "$REGION" ] || { echo "set AWS_REGION"; exit 2; }; export AWS_DEFAULT_REGION="$REGION"; }

# gone CMD…: runs an AWS call that deletes something; "it is not there (any more)" counts as done.
gone() {
  local out
  if out="$("$@" 2>&1)"; then return 0; fi
  case "$out" in
    *NoSuchEntity* | *NoSuchBucket* | *NotFound* | *"does not exist"*) return 0 ;;
  esac
  log "  failed: $1 $2 $3 … : $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-300)"
  return 1
}

setup() {
  ACCOUNT="$(aws sts get-caller-identity --query Account --output text)"
  RUN="$(date -u +%m%d%H%M)"
  NAME="argus-g16-$RUN"
  BUCKET="argus-g16-capacity-$ACCOUNT-$RUN"
  if [ "$REGION" = us-east-1 ]; then
    aws s3api create-bucket --bucket "$BUCKET" >/dev/null
  else
    aws s3api create-bucket --bucket "$BUCKET" --create-bucket-configuration "LocationConstraint=$REGION" >/dev/null
  fi
  ledger bucket "$BUCKET"
  aws s3api wait bucket-exists --bucket "$BUCKET"
  aws s3api put-bucket-tagging --bucket "$BUCKET" --tagging "TagSet=[{Key=Project,Value=$TAG_PROJECT},{Key=Name,Value=$NAME}]"
  aws s3api put-public-access-block --bucket "$BUCKET" --public-access-block-configuration BlockPublicAcls=true,IgnorePublicAcls=true,BlockPublicPolicy=true,RestrictPublicBuckets=true
  aws s3api put-bucket-lifecycle-configuration --bucket "$BUCKET" --lifecycle-configuration '{"Rules":[{"ID":"expire","Status":"Enabled","Filter":{"Prefix":""},"Expiration":{"Days":1}}]}' >/dev/null
  log "bucket $BUCKET ($REGION)"
  aws iam create-role --role-name "$NAME" --tags "Key=Project,Value=$TAG_PROJECT" "Key=Name,Value=$NAME" --assume-role-policy-document \
    '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":{"Service":"ec2.amazonaws.com"},"Action":"sts:AssumeRole"}]}' >/dev/null
  ledger role "$NAME"
  aws iam attach-role-policy --role-name "$NAME" --policy-arn arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore
  aws iam put-role-policy --role-name "$NAME" --policy-name bucket --policy-document "{\"Version\":\"2012-10-17\",\"Statement\":[{\"Effect\":\"Allow\",\"Action\":[\"s3:PutObject\",\"s3:GetObject\"],\"Resource\":\"arn:aws:s3:::$BUCKET/*\"},{\"Effect\":\"Allow\",\"Action\":\"s3:ListBucket\",\"Resource\":\"arn:aws:s3:::$BUCKET\"}]}"
  aws iam create-instance-profile --instance-profile-name "$NAME" --tags "Key=Project,Value=$TAG_PROJECT" "Key=Name,Value=$NAME" >/dev/null
  ledger profile "$NAME"
  aws iam add-role-to-instance-profile --instance-profile-name "$NAME" --role-name "$NAME"
  aws iam wait instance-profile-exists --instance-profile-name "$NAME"
  log "role + instance profile $NAME"
  VPC="$(aws ec2 describe-vpcs --filters Name=isDefault,Values=true --query 'Vpcs[0].VpcId' --output text)"
  SUBNET="$(aws ec2 describe-subnets --filters "Name=vpc-id,Values=$VPC" Name=default-for-az,Values=true --query 'Subnets[0].SubnetId' --output text)"
  case "$VPC$SUBNET" in *None*) log "no default VPC / subnet in $REGION"; exit 1 ;; esac
  SG_CLIENT="$(aws ec2 create-security-group --group-name "$NAME-client" --description "Argus G16 load generator, no inbound" --vpc-id "$VPC" \
               --tag-specifications "$(tags security-group "$NAME-client")" --query GroupId --output text)"
  ledger sg "$SG_CLIENT"
  SG_SUT="$(aws ec2 create-security-group --group-name "$NAME-sut" --description "Argus G16 machine under test, load generator only" --vpc-id "$VPC" \
            --tag-specifications "$(tags security-group "$NAME-sut")" --query GroupId --output text)"
  ledger sg "$SG_SUT"
  for port in 443 5432 56490; do
    aws ec2 authorize-security-group-ingress --group-id "$SG_SUT" --ip-permissions \
      "IpProtocol=tcp,FromPort=$port,ToPort=$port,UserIdGroupPairs=[{GroupId=$SG_CLIENT,Description=load-generator}]" >/dev/null
  done
  log "security groups $SG_SUT (sut), $SG_CLIENT (client) in $VPC / $SUBNET"
  { echo "REGION=$REGION"; echo "NAME=$NAME"; echo "BUCKET=$BUCKET"; echo "SG_SUT=$SG_SUT"; echo "SG_CLIENT=$SG_CLIENT"; echo "SUBNET=$SUBNET"; } >"$EVID/shared.env"
}

launch() { # launch ROLE TYPE DISK_GB SG -> instance id (stdout)
  local role="$1" type="$2" disk="$3" sg="$4" ami id="" out try credit=() userdata
  ami="$(aws ssm get-parameter --name /aws/service/canonical/ubuntu/server/24.04/stable/current/arm64/hvm/ebs-gp3/ami-id --query Parameter.Value --output text)"
  [ "$role" = sut ] && credit=(--credit-specification "CpuCredits=$CREDITS")
  # The budget guard: an OS power-off with instance-initiated-shutdown-behavior=terminate deletes the machine.
  userdata="#!/bin/bash
shutdown -P +$((MAX_HOURS * 60)) 'argus-g16 budget guard: $MAX_HOURS h'"
  for try in 1 2 3 4 5 6; do
    # A new instance profile takes a little while before EC2 accepts it.
    if out="$(aws ec2 run-instances --image-id "$ami" --instance-type "$type" --iam-instance-profile "Name=$NAME" --security-group-ids "$sg" --subnet-id "$SUBNET" \
          --block-device-mappings "DeviceName=/dev/sda1,Ebs={VolumeSize=$disk,VolumeType=gp3,Encrypted=true,DeleteOnTermination=true}" \
          --metadata-options "HttpTokens=required,HttpEndpoint=enabled,HttpPutResponseHopLimit=2" ${credit[@]+"${credit[@]}"} \
          --instance-initiated-shutdown-behavior terminate --user-data "$userdata" \
          --tag-specifications "$(tags instance "$NAME-$role")" "$(tags volume "$NAME-$role")" --query 'Instances[0].InstanceId' --output text 2>&1)"; then
      id="$out"; break
    fi
    case "$out" in
      *"nstance profile"* | *iamInstanceProfile*) log "$role: instance profile not usable yet (try $try)"; sleep 10 ;;
      *) log "$role: run-instances failed: $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-300)"; return 1 ;;
    esac
  done
  case "$id" in i-*) ;; *) log "$role: no instance"; return 1 ;; esac
  ledger instance "$id"
  log "$role: $id ($type, $ami)"
  echo "$id"
}

wait_ssm() { # wait_ssm ID: running, and its SSM agent online
  local id="$1" ping=""
  aws ec2 wait instance-running --instance-ids "$id"
  for _ in $(seq 1 120); do
    ping="$(aws ssm describe-instance-information --filters "Key=InstanceIds,Values=$id" --query 'InstanceInformationList[0].PingStatus' --output text 2>/dev/null || true)"
    [ "$ping" = Online ] && { log "$id: SSM agent online"; return 0; }
    sleep 5
  done
  log "$id: SSM agent not online after 10 min (last: $ping)"
  return 1
}

save_state() { { echo "SUT=$SUT"; echo "CLIENT=$CLIENT"; echo "IP=$IP"; echo "DOMAIN=$DOMAIN"; echo "LAUNCHED_AT=$LAUNCHED_AT"; } >"$EVID/state.env"; }

# remote ID STEP SCRIPT [TIMEOUT]: SCRIPT as root over SSM (bash). Its output is kept as evidence
# ($EVID/STEP.txt, STEP.err, and /root/g16/STEP.log on the instance); returns its status. A failed
# step also leaves STEP.diag.txt (the instance's view: its step log, cloud-init, containers) and,
# when the instance could upload it, the whole step log as STEP.log.
remote() {
  local id="$1" step="$2" script="$3" tmo="${4:-3600}" params cmd="" status="" detail="" st try i
  case "$script" in *'{{'*) log "$step: the script contains '{{' (SSM parameter syntax)"; return 1 ;; esac
  params="$(python3 -I -c "import json,sys;print(json.dumps({'commands':['mkdir -p /root/g16', 'cat > /root/g16/$step.sh <<\'G16STEP\'\n' + sys.argv[1] + '\nG16STEP', 'bash /root/g16/$step.sh'], 'executionTimeout':[sys.argv[2]]}))" "set -euo pipefail
export HOME=/root PATH=\"\$PATH:/snap/bin\" DEBIAN_FRONTEND=noninteractive AWS_DEFAULT_REGION=$REGION
cd /root/g16
exec > >(tee /root/g16/$step.log) 2>&1
$script" "$tmo")"
  for try in 1 2 3; do
    status="" detail=""
    if ! cmd="$(aws ssm send-command --instance-ids "$id" --document-name AWS-RunShellScript --parameters "$params" --timeout-seconds 600 \
                 --comment "argus-g16 $step" --query Command.CommandId --output text 2>&1)"; then
      log "$step: send-command failed (try $try): $(printf '%s' "$cmd" | tr '\n' ' ' | cut -c1-200)"; sleep 20; continue
    fi
    for i in $(seq 1 $(((tmo + 900) / 5))); do
      st="$(aws ssm get-command-invocation --command-id "$cmd" --instance-id "$id" --query '[Status,StatusDetails]' --output text 2>/dev/null || echo "Pending Pending")"
      status="${st%%[[:space:]]*}"; detail="${st##*[[:space:]]}"
      case "$status" in Pending | InProgress | Delayed | Cancelling) sleep 5 ;; *) break ;; esac
    done
    # Undeliverable / never delivered: the script did not run; the agent may be restarting.
    case "$detail" in Undeliverable | DeliveryTimedOut) log "$step: $status ($detail), try $try"; wait_ssm "$id" || true; sleep 20; continue ;; esac
    break
  done
  aws ssm get-command-invocation --command-id "$cmd" --instance-id "$id" --query StandardOutputContent --output text >"$EVID/$step.txt" 2>&1 || true
  aws ssm get-command-invocation --command-id "$cmd" --instance-id "$id" --query StandardErrorContent --output text >"$EVID/$step.err" 2>&1 || true
  [ -s "$EVID/$step.err" ] && [ "$(tr -d '[:space:]' <"$EVID/$step.err")" = "" ] && rm -f "$EVID/$step.err"
  log "$step: $status${detail:+ ($detail)}"
  [ "$status" = Success ] && return 0
  case "$step" in *.diag | 30-poll) return 1 ;; esac
  log "$step: output in $EVID/$step.txt; collecting the instance's view"
  remote "$id" "$step.diag" "(aws s3 cp --only-show-errors /root/g16/$step.log s3://$BUCKET/diag/$step.log 2>&1 || true)
echo '== tail of /root/g16/$step.log'; tail -c 12000 /root/g16/$step.log 2>/dev/null || echo '(none)'
echo '== cloud-init'; cloud-init status --long 2>&1 || true; tail -n 30 /var/log/cloud-init-output.log 2>/dev/null || true
echo '== containers'; docker ps -a 2>&1 || true
echo '== disk / memory'; df -h / 2>&1; free -m 2>&1
echo '== recent journal errors'; journalctl -p err -n 40 --no-pager 2>&1 || true" 600 || true
  aws s3 cp --only-show-errors "s3://$BUCKET/diag/$step.log" "$EVID/$step.log" 2>/dev/null || true
  return 1
}

# Files between this machine and the instances go through the bucket; the instances use the AWS
# CLI (snap, installed by the ready step) with their instance role, which may read and write that bucket only.
fetch() { # fetch KEY FILE [KEY FILE …]
  local out=":"
  while [ $# -gt 0 ]; do out="$out
aws s3 cp --only-show-errors s3://$BUCKET/$1 $2"; shift 2; done
  echo "$out"
}
put() { echo "aws s3 cp --only-show-errors $2 s3://$BUCKET/$1"; } # put KEY FILE

# First thing on each machine: cloud-init done, snaps seeded, apt waits for its lock instead of
# failing, no package upgrades or snap refreshes during the measurement, the AWS CLI.
READY='cloud-init status --wait >/dev/null 2>&1 || true
snap wait system seed.loaded 2>/dev/null || true
printf "DPkg::Lock::Timeout \"1200\";\n" >/etc/apt/apt.conf.d/90-argus-g16-lock
systemctl disable --now apt-daily.timer apt-daily-upgrade.timer >/dev/null 2>&1 || true
systemctl stop unattended-upgrades.service >/dev/null 2>&1 || true
snap refresh --hold=24h >/dev/null 2>&1 || true
command -v aws >/dev/null || snap install aws-cli --classic
aws --version
nproc; free -m | sed -n 2p; df -h / | tail -1'

phase_install() {
  remote "$CLIENT" 05-client-ready "$READY" 1800
  remote "$SUT" 10-install "$READY
$(fetch bundle.tgz bundle.tgz harness.tgz harness.tgz)
rm -rf bundle && mkdir -p bundle && tar -xzf bundle.tgz -C bundle && tar -xzf harness.tgz
cd bundle/argus-*/
# A fresh install with ARGUS_TLS=internal writes caddy-root.crt under the umask 077 of write_env, so the selftest
# container (uid 10001) cannot read it and verification fails (deploy/install.sh, found by this run). The root
# certificate is public: make it readable and verify again (a later install.sh run has the normal umask).
if ! ARGUS_DOMAIN=$DOMAIN ARGUS_TLS=internal ARGUS_ADMIN_EMAIL=capacity@example.com ./install.sh --install-docker -y; then
  [ -f /opt/argus/.env ] || exit 1
  echo '== install.sh failed after installing: caddy-root.crt readable, verify again'
  chmod 644 /opt/argus/caddy-root.crt
  /opt/argus/install.sh verify
fi
cd /root/g16
/opt/argus/install.sh enable-backups
# Triage against the stand-in model inside the worker's network namespace (loopback, as Argus requires).
grep -q '^ARGUS_TRIAGE_ANTHROPIC_API_KEY=capacity-fake' /opt/argus/.env || printf 'ARGUS_TRIAGE_ANTHROPIC_API_KEY=capacity-fake\nARGUS_TRIAGE_ANTHROPIC_BASE_URL=http://127.0.0.1:56411\n' >>/opt/argus/.env
cat >capacity.override.yaml <<YAML
services:
  fake-model:
    image: python:3.13-alpine
    network_mode: \"service:worker\"
    restart: unless-stopped
    command: [\"python3\", \"-I\", \"/cap/fake_model.py\", \"--port\", \"56411\", \"--latency\", \"3\"]
    volumes: [\"/root/g16/scripts/capacity-load:/cap:ro\"]
YAML
DC='docker compose --project-directory /opt/argus -f /opt/argus/compose.yaml -f /root/g16/capacity.override.yaml --env-file /opt/argus/.env'
\$DC up -d
for i in \$(seq 1 60); do \$DC ps server | grep -q '(healthy)' && \$DC ps worker | grep -q ' Up ' && break; sleep 3; done
\$DC ps
\$DC ps fake-model | grep -q ' Up ' || { \$DC logs --tail 20 fake-model; exit 1; }
# Postgres for the harness's reads, through a forwarder of its own on the compose network: a port published by the
# override would vanish whenever postgres is recreated from compose.yaml alone (install.sh status does that).
docker rm -f argus-g16-pgfwd >/dev/null 2>&1 || true
docker run -d --name argus-g16-pgfwd --restart unless-stopped --network argus_default -p $IP:5432:5432 alpine:3.20 \\
  sh -c 'apk add --no-cache socat >/dev/null && exec socat TCP-LISTEN:5432,fork,reuseaddr TCP:postgres:5432'
umask 077
if [ \"\$(wc -l <keys.jsonl 2>/dev/null || echo 0)\" -ne $PROJECTS ]; then
  : >keys.jsonl
  for i in \$(seq 1 $PROJECTS); do \$DC run --rm --no-deps -T bootstrap bootstrap --project load\$i --public-url https://$DOMAIN --json | tail -1 >>keys.jsonl; done
fi
[ \"\$(wc -l <keys.jsonl)\" -eq $PROJECTS ] || { echo 'bootstrap did not give a key line per project'; exit 1; }
grep '^ARGUS_OWNER_DB_PASSWORD=' /opt/argus/.env | cut -d= -f2- >owner.pw
cp /opt/argus/caddy-root.crt caddy-root.crt
umask 022
systemctl reset-failed argus-sut-agent >/dev/null 2>&1 || true
systemctl is-active argus-sut-agent >/dev/null 2>&1 || systemd-run --unit=argus-sut-agent --description='argus-g16 sut agent' /usr/bin/python3 -I /root/g16/scripts/capacity-load/sut_agent.py --bind $IP --port 56490
$(put keys.jsonl keys.jsonl)
$(put owner.pw owner.pw)
$(put caddy-root.crt caddy-root.crt)
/opt/argus/install.sh status || true" 3600
}

phase_client() {
  # The load generator: the whole run as a unit of its own, polled until it ends. The database
  # password goes into a pgpass file, never onto a command line (systemd logs the command line).
  remote "$CLIENT" 20-client "$(fetch harness.tgz harness.tgz keys.jsonl keys.jsonl owner.pw owner.pw caddy-root.crt caddy-root.crt)
tar -xzf harness.tgz
apt-get update -qq && apt-get install -y -qq postgresql-client >/dev/null
chmod 600 keys.jsonl owner.pw
(umask 077; printf '%s:5432:argus:argus_owner:%s\n' $IP \"\$(cat owner.pw)\" >pgpass)
export PGPASSFILE=/root/g16/pgpass
for i in \$(seq 1 30); do psql postgres://argus_owner@$IP:5432/argus -At -c 'SHOW fsync' 2>/dev/null && break; sleep 2; done
psql postgres://argus_owner@$IP:5432/argus -At -c 'SELECT 1' >/dev/null
curl -fsS --cacert caddy-root.crt https://$DOMAIN/health; echo
curl -fsS http://$IP:56490/disk >/dev/null && echo 'sut agent answers'
systemctl stop argus-capacity >/dev/null 2>&1 || true
systemctl reset-failed argus-capacity >/dev/null 2>&1 || true
systemd-run --unit=argus-capacity --description='argus-g16 capacity load run' --setenv=SSL_CERT_FILE=/root/g16/caddy-root.crt \
  --setenv=PGPASSFILE=/root/g16/pgpass --setenv=PYTHONUNBUFFERED=1 --working-directory=/root/g16 \
  /usr/bin/python3 -I scripts/capacity-load/run.py --url https://$DOMAIN --keys keys.jsonl \
  --psql 'psql postgres://argus_owner@$IP:5432/argus' --sut-agent http://$IP:56490 --ready-path /health \
  --seed-events $SEED_EVENTS --soak-minutes $SOAK_MINUTES --step-secs $STEP_SECS --start-rate $START_RATE --clients 16 \
  --drain-timeout $DRAIN_TIMEOUT --out /root/g16/$OUT_NAME --run-id $NAME $RUN_ARGS \
  --label 'AWS t4g.small ($CREDITS CPU credits), Lite compose stack (install.sh, release bundle), fsync on, 30 GB gp3; load from a $CLIENT_TYPE in the same subnet'
sleep 10; systemctl is-active argus-capacity || { journalctl -u argus-capacity -n 40 --no-pager -o cat; exit 1; }" 1800
}

phase_poll() {
  local state deadline=$((LAUNCHED_AT + MAX_HOURS * 3600 - 1800)) misses=0
  CAP_STATE=unknown
  while :; do
    sleep 300
    if [ "$(date +%s)" -ge "$deadline" ]; then log "poll: the budget guard ends the run (MAX_HOURS=$MAX_HOURS); fetching what there is"; CAP_STATE=deadline; return 0; fi
    if remote "$CLIENT" 30-poll "echo \"state=\$(systemctl is-active argus-capacity || true)\"; journalctl -u argus-capacity -n 3 --no-pager -o cat || true" 300; then
      misses=0
      state="$(sed -n 's/^state=//p' "$EVID/30-poll.txt" | head -1)"
      sed -n '2,$p' "$EVID/30-poll.txt" | sed 's/^/    /' >&2
      { date -u +%H:%M:%S; cat "$EVID/30-poll.txt"; } >>"$EVID/30-poll.history"
      case "$state" in
        active | activating | reloading) ;;
        inactive) CAP_STATE=complete; return 0 ;;
        *) CAP_STATE="$state"; log "poll: the load run ended as '$state'"; return 0 ;;
      esac
    else
      misses=$((misses + 1))
      [ "$misses" -ge 6 ] && { log "poll: six polls in a row failed"; CAP_STATE=unreachable; return 0; }
    fi
  done
}

phase_results() {
  remote "$CLIENT" 40-results "journalctl -u argus-capacity --no-pager -o cat >$OUT_NAME/run.log || true
tar -czf results.tgz $OUT_NAME
$(put results-$OUT_NAME.tgz results.tgz)
tail -5 $OUT_NAME/run.log" 900
  aws s3 cp --only-show-errors "s3://$BUCKET/results-$OUT_NAME.tgz" "$EVID/results-$OUT_NAME.tgz"
  tar -xzf "$EVID/results-$OUT_NAME.tgz" -C "$EVID"
  [ -f "$EVID/$OUT_NAME/results.json" ] || { log "results: no results.json"; return 1; }
  aws s3 cp --only-show-errors "$EVID/$OUT_NAME/results.json" "s3://$BUCKET/results.json"
}

phase_report() {
  # The report, by the installation itself, from its own numbers and the measured profile.
  remote "$SUT" 50-capacity "$(fetch results.json results.json)
DC='docker compose --project-directory /opt/argus -f /opt/argus/compose.yaml -f /root/g16/capacity.override.yaml --env-file /opt/argus/.env'
\$DC exec -T worker argus capacity --profile /dev/stdin <results.json >capacity.md
\$DC exec -T worker argus capacity --profile /dev/stdin --format json <results.json >capacity.json
\$DC exec -T worker argus jobs metrics --minutes 1440 >job-metrics.jsonl
/opt/argus/install.sh alarm-check >alarms.txt 2>&1 || true
{ df -h / /var/lib/docker /var/backups/argus; du -sh /var/backups/argus/* 2>/dev/null; \$DC ps; } >host.txt 2>&1 || true
tar -czf report.tgz capacity.md capacity.json job-metrics.jsonl alarms.txt host.txt
$(put report.tgz report.tgz)
cat capacity.md" 900
  aws s3 cp --only-show-errors "s3://$BUCKET/report.tgz" "$EVID/report.tgz"
  tar -xzf "$EVID/report.tgz" -C "$EVID"
  log "done: $EVID/$OUT_NAME/results.md, $EVID/capacity.md"
}

# The harness as it is in this checkout now (a resume after a fix takes the fixed one).
upload_harness() {
  COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$HERE/../.." --exclude __pycache__ -czf "$EVID/harness.tgz" scripts/capacity-load fixtures/js/dist fixtures/hermes/stacks.json fixtures/hermes/ota1.hbc.map.gz fixtures/native
  aws s3 cp --only-show-errors "$EVID/harness.tgz" "s3://$BUCKET/harness.tgz"
}

run_phases() { # run_phases FIRST: that phase and every later one
  local p on=0
  for p in $PHASES; do
    [ "$p" = "$1" ] && on=1
    [ "$on" = 1 ] || continue
    PHASE="$p"; log "== phase $p"
    "phase_$p"
  done
  PHASE=finished
  case "$CAP_STATE" in complete | n/a) ;; *) log "the load run did not end cleanly ($CAP_STATE); results so far are in $EVID"; return 1 ;; esac
}

on_exit() {
  local status=$?
  set +e
  trap - EXIT; trap "" INT TERM HUP # a signal now would cut the teardown short
  if [ "$status" = 0 ] && [ "${KEEP:-0}" != 1 ]; then
    teardown_ledger
  elif [ "${KEEP:-0}" = 1 ] || [ "${KEEP_ON_FAILURE:-0}" = 1 ]; then
    log "kept (exit $status in phase ${PHASE:-setup}); resume: scripts/capacity-load/aws.sh resume $EVID <phase>; delete: … teardown $EVID"
  else
    log "failed in phase ${PHASE:-setup} (exit $status); evidence in $EVID; deleting everything"
    teardown_ledger
  fi
  exit "$status"
}

run() {
  [ "${CONFIRM:-}" = yes ] || { plan; echo; echo "refusing: set CONFIRM=yes to create the resources above"; exit 2; }
  local bundles="${1:?bundle dir}" bundle
  bundle="$(find "$bundles" -maxdepth 1 -name 'argus-*-linux-arm64.tar.gz' | sort | tail -1)"
  [ -f "$bundle" ] || { echo "no argus-*-linux-arm64.tar.gz in $bundles"; exit 1; }
  region
  EVID="${2:-$PWD/g16-capacity-$(date -u +%Y%m%dT%H%M%SZ)}"; mkdir -p "$EVID"; EVID="$(cd "$EVID" && pwd)"; LEDGER="$EVID/ledger"
  [ -e "$LEDGER" ] && { echo "$EVID already has a ledger: use a fresh evidence directory per run (or resume / teardown that one)"; exit 2; }
  log "evidence and ledger in $EVID"
  PHASE=setup CAP_STATE=n/a
  trap on_exit EXIT
  trap 'exit 130' INT TERM HUP
  setup
  aws s3 cp --only-show-errors "$bundle" "s3://$BUCKET/bundle.tgz"
  upload_harness
  log "bundle $(basename "$bundle") and harness in s3://$BUCKET"

  LAUNCHED_AT="$(date +%s)"
  SUT="$(launch sut t4g.small 30 "$SG_SUT")"
  CLIENT="$(launch client "$CLIENT_TYPE" 12 "$SG_CLIENT")"
  wait_ssm "$SUT"
  wait_ssm "$CLIENT"
  IP="$(aws ec2 describe-instances --instance-ids "$SUT" --query 'Reservations[0].Instances[0].PrivateIpAddress' --output text)"
  DOMAIN="$(echo "$IP" | tr . -).sslip.io"
  save_state
  run_phases install
}

resume() {
  EVID="$(cd "${1:?evidence dir}" && pwd)"; LEDGER="$EVID/ledger"
  local from="${2:?phase: $PHASES}"
  case " $PHASES " in *" $from "*) ;; *) echo "phase must be one of: $PHASES"; exit 2 ;; esac
  # shellcheck disable=SC1091
  . "$EVID/shared.env"; . "$EVID/state.env"
  export AWS_DEFAULT_REGION="$REGION"
  PHASE=resume CAP_STATE=n/a # set by the poll phase when that runs
  trap on_exit EXIT
  trap 'exit 130' INT TERM HUP
  log "resuming $EVID at $from (sut $SUT, client $CLIENT)"
  upload_harness
  run_phases "$from"
}

teardown_ledger() {
  [ -f "$LEDGER" ] || return 0
  # One teardown at a time per ledger (a second one would race the first and report its deletions as errors).
  mkdir "$EVID/.teardown" 2>/dev/null || { log "a teardown of $EVID is already running (remove $EVID/.teardown if not)"; return 1; }
  local kind id ids="" left=0 r p i
  log "teardown of $EVID"
  while read -r kind id; do [ "$kind" = instance ] && ids="$ids $id"; done <"$LEDGER"
  if [ -n "$ids" ]; then
    # shellcheck disable=SC2086
    gone aws ec2 terminate-instances --instance-ids $ids && log "terminating$ids"
    for id in $ids; do
      aws ec2 wait instance-terminated --instance-ids "$id" 2>/dev/null || true
      case "$(aws ec2 describe-instances --instance-ids "$id" --query 'Reservations[0].Instances[0].State.Name' --output text 2>/dev/null || echo terminated)" in
        terminated) log "  $id terminated" ;;
        *) log "  $id NOT terminated"; left=1 ;;
      esac
    done
  fi
  # Security groups: the machine-under-test group refers to the client group, so rules go first;
  # a group stays in use until the terminated machines' network interfaces are gone.
  while read -r kind id; do
    [ "$kind" = sg ] || continue
    r="$(aws ec2 describe-security-group-rules --filters "Name=group-id,Values=$id" --query 'SecurityGroupRules[?IsEgress==`false`].SecurityGroupRuleId' --output text 2>/dev/null || true)"
    # shellcheck disable=SC2086
    [ -n "$r" ] && [ "$r" != None ] && { gone aws ec2 revoke-security-group-ingress --group-id "$id" --security-group-rule-ids $r || true; }
  done <"$LEDGER"
  while read -r kind id; do
    [ "$kind" = sg ] || continue
    for i in $(seq 1 18); do
      if r="$(aws ec2 delete-security-group --group-id "$id" 2>&1)"; then log "  security group $id deleted"; break; fi
      case "$r" in *NotFound*) log "  security group $id not there (deleted already)"; break ;; esac
      [ "$i" = 18 ] && { log "  security group $id NOT deleted: $(printf '%s' "$r" | tr '\n' ' ' | cut -c1-200)"; left=1; }
      sleep 10 # DependencyViolation while the terminated machines' network interfaces go away
    done
  done <"$LEDGER"
  # IAM: the role leaves the instance profile first, then profile, policies, role.
  while read -r kind id; do
    [ "$kind" = profile ] || continue
    for r in $(aws iam get-instance-profile --instance-profile-name "$id" --query 'InstanceProfile.Roles[].RoleName' --output text 2>/dev/null || true); do
      gone aws iam remove-role-from-instance-profile --instance-profile-name "$id" --role-name "$r" || left=1
    done
    if gone aws iam delete-instance-profile --instance-profile-name "$id"; then log "  instance profile $id deleted"; else left=1; fi
  done <"$LEDGER"
  while read -r kind id; do
    [ "$kind" = role ] || continue
    for p in $(aws iam list-instance-profiles-for-role --role-name "$id" --query 'InstanceProfiles[].InstanceProfileName' --output text 2>/dev/null || true); do
      gone aws iam remove-role-from-instance-profile --instance-profile-name "$p" --role-name "$id" || left=1
    done
    for p in $(aws iam list-role-policies --role-name "$id" --query PolicyNames --output text 2>/dev/null || true); do
      gone aws iam delete-role-policy --role-name "$id" --policy-name "$p" || left=1
    done
    for p in $(aws iam list-attached-role-policies --role-name "$id" --query 'AttachedPolicies[].PolicyArn' --output text 2>/dev/null || true); do
      gone aws iam detach-role-policy --role-name "$id" --policy-arn "$p" || left=1
    done
    if gone aws iam delete-role --role-name "$id"; then log "  role $id deleted"; else left=1; fi
  done <"$LEDGER"
  while read -r kind id; do
    [ "$kind" = bucket ] || continue
    if aws s3api head-bucket --bucket "$id" >/dev/null 2>&1; then
      gone aws s3 rm --recursive --only-show-errors "s3://$id" || left=1
      if gone aws s3api delete-bucket --bucket "$id"; then log "  bucket $id deleted"; else left=1; fi
    else
      log "  bucket $id not there (deleted already)"
    fi
  done <"$LEDGER"
  rmdir "$EVID/.teardown" 2>/dev/null || true
  leftovers || left=1
  return "$left"
}

# Everything of this measurement still in the account, checked per service (the tagging API keeps
# listing terminated instances and their deleted volumes for a while: those are not leftovers).
leftovers() {
  local out="" x arn
  x="$(aws ec2 describe-instances --filters "Name=tag:Project,Values=$TAG_PROJECT" Name=instance-state-name,Values=pending,running,stopping,stopped,shutting-down \
        --query 'Reservations[].Instances[].[InstanceId,State.Name]' --output text)"
  [ -n "$x" ] && out="$out
instances: $x"
  x="$(aws ec2 describe-volumes --filters "Name=tag:Project,Values=$TAG_PROJECT" --query 'Volumes[].[VolumeId,State]' --output text)"
  [ -n "$x" ] && out="$out
volumes: $x"
  x="$(aws ec2 describe-security-groups --filters "Name=tag:Project,Values=$TAG_PROJECT" --query 'SecurityGroups[].GroupId' --output text)"
  [ -n "$x" ] && out="$out
security groups: $x"
  x="$(aws iam list-roles --query "Roles[?starts_with(RoleName, 'argus-g16-')].RoleName" --output text)"
  [ -n "$x" ] && out="$out
IAM roles: $x"
  x="$(aws iam list-instance-profiles --query "InstanceProfiles[?starts_with(InstanceProfileName, 'argus-g16-')].InstanceProfileName" --output text)"
  [ -n "$x" ] && out="$out
instance profiles: $x"
  x="$(aws s3api list-buckets --query "Buckets[?starts_with(Name, 'argus-g16-capacity-')].Name" --output text)"
  [ -n "$x" ] && out="$out
buckets: $x"
  # Anything else carrying the tag (a kind of resource this script does not create).
  for arn in $(aws resourcegroupstaggingapi get-resources --tag-filters "Key=Project,Values=$TAG_PROJECT" --query 'ResourceTagMappingList[].ResourceARN' --output text); do
    case "$arn" in *:instance/* | *:volume/* | *:security-group/*) ;; *) out="$out
other: $arn" ;; esac
  done
  if [ -z "$out" ]; then
    log "leftovers of Project=$TAG_PROJECT in $AWS_DEFAULT_REGION (+ IAM, S3): none (terminated instances and their deleted volumes are not counted)"
    return 0
  fi
  log "leftovers of Project=$TAG_PROJECT in $AWS_DEFAULT_REGION:$out"
  return 1
}

case "$CMD" in
  plan) plan ;;
  run) run "$@" ;;
  resume) resume "$@" ;;
  teardown) EVID="$(cd "${1:?evidence dir}" && pwd)"; LEDGER="$EVID/ledger"; region; teardown_ledger ;;
  leftovers) region; leftovers ;;
  *) sed -n '2,32p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
