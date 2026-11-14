#!/usr/bin/env bash
# The production-shape capacity measurement (docs/adr/0027, G16), on two short-lived AWS machines,
# end to end: install a release bundle on a fresh t4g.small (the staging shape: 2 vCPU, 2 GiB, 30 GB
# gp3, Ubuntu 24.04 arm64, the Lite compose stack with fsync on), drive it from a second machine
# in the same subnet (so the load generator takes no CPU from the server), write the capacity
# report, copy everything back, delete everything.
#
#   scripts/capacity-load/aws.sh plan                                  # what it creates and costs; touches nothing
#   CONFIRM=yes AWS_PROFILE=… AWS_REGION=… scripts/capacity-load/aws.sh run <bundle-dir> [evidence-dir]
#   AWS_PROFILE=… scripts/capacity-load/aws.sh teardown <evidence-dir> # delete what the ledger lists
#   AWS_PROFILE=… scripts/capacity-load/aws.sh leftovers               # everything tagged Project=argus-g16-capacity
#
# <bundle-dir> holds argus-<version>-linux-arm64.tar.gz (deploy/release/make-bundle.sh, or the image
# workflow's `argus-bundles` artifact). Never the staging server: both machines are new, tagged
# Project=argus-g16-capacity, written to the ledger before use, and deleted at the end (KEEP=1 keeps
# them for a look; then `teardown`). No inbound port from the internet: SSM only; the security group
# of the machine under test admits the load generator's group on 443 (Argus through Caddy), 5432
# (Postgres, for the harness's sizes and queue reads) and 56490 (sut_agent.py: memory, disk, backup).
#
# Settings: SEED_EVENTS (2000000), SOAK_MINUTES (120), STEP_SECS (180), START_RATE (50), PROJECTS (8,
# spreads the per-project ingest limit of 200 events/s), CREDITS (unlimited | standard: the CPU credit
# mode of the t4g.small; staging's own mode decides which number applies to it), CLIENT_TYPE (t4g.medium).
set -euo pipefail
export AWS_PAGER=""
TAG_PROJECT=argus-g16-capacity
HERE="$(cd "$(dirname "$0")" && pwd)"
CMD="${1:-}"; shift || true
SEED_EVENTS="${SEED_EVENTS:-2000000}" SOAK_MINUTES="${SOAK_MINUTES:-120}" STEP_SECS="${STEP_SECS:-180}" START_RATE="${START_RATE:-50}"
PROJECTS="${PROJECTS:-8}" CREDITS="${CREDITS:-unlimited}" CLIENT_TYPE="${CLIENT_TYPE:-t4g.medium}"

plan() {
  cat <<PLAN
scripts/capacity-load/aws.sh run — what it creates (all tagged Project=$TAG_PROJECT, deleted at the end):

  EC2  1 × t4g.small  (machine under test: Ubuntu 24.04 arm64, 30 GB gp3 encrypted, CPU credits: $CREDITS)
  EC2  1 × $CLIENT_TYPE (load generator: Ubuntu 24.04 arm64, 12 GB gp3 encrypted), same subnet (no transfer charge)
  S3   1 bucket (bundle, harness, keys, results; public access blocked, objects expire after 1 day)
  IAM  1 role + instance profile (AmazonSSMManagedInstanceCore + read/write of that bucket only)
  VPC  2 security groups in the default VPC, no inbound rule from the internet

Run time, estimated: install 10 min + seed $SEED_EVENTS events (≈ 1–3 h, at what the machine accepts) + per-kind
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

setup() {
  ACCOUNT="$(aws sts get-caller-identity --query Account --output text)"
  RUN="$(date -u +%m%d%H%M)"
  NAME="argus-g16-$RUN"
  BUCKET="argus-g16-capacity-$ACCOUNT-$RUN"
  aws s3api create-bucket --bucket "$BUCKET" --create-bucket-configuration "LocationConstraint=$REGION" >/dev/null
  ledger bucket "$BUCKET"
  aws s3api put-bucket-tagging --bucket "$BUCKET" --tagging "TagSet=[{Key=Project,Value=$TAG_PROJECT},{Key=Name,Value=$NAME}]"
  aws s3api put-public-access-block --bucket "$BUCKET" --public-access-block-configuration BlockPublicAcls=true,IgnorePublicAcls=true,BlockPublicPolicy=true,RestrictPublicBuckets=true
  aws s3api put-bucket-lifecycle-configuration --bucket "$BUCKET" --lifecycle-configuration '{"Rules":[{"ID":"expire","Status":"Enabled","Filter":{"Prefix":""},"Expiration":{"Days":1}}]}'
  aws iam create-role --role-name "$NAME" --tags "Key=Project,Value=$TAG_PROJECT" "Key=Name,Value=$NAME" --assume-role-policy-document \
    '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":{"Service":"ec2.amazonaws.com"},"Action":"sts:AssumeRole"}]}' >/dev/null
  ledger role "$NAME"
  aws iam attach-role-policy --role-name "$NAME" --policy-arn arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore
  aws iam put-role-policy --role-name "$NAME" --policy-name bucket --policy-document "{\"Version\":\"2012-10-17\",\"Statement\":[{\"Effect\":\"Allow\",\"Action\":[\"s3:PutObject\",\"s3:GetObject\"],\"Resource\":\"arn:aws:s3:::$BUCKET/*\"},{\"Effect\":\"Allow\",\"Action\":\"s3:ListBucket\",\"Resource\":\"arn:aws:s3:::$BUCKET\"}]}"
  aws iam create-instance-profile --instance-profile-name "$NAME" --tags "Key=Project,Value=$TAG_PROJECT" "Key=Name,Value=$NAME" >/dev/null
  ledger profile "$NAME"
  aws iam add-role-to-instance-profile --instance-profile-name "$NAME" --role-name "$NAME"
  VPC="$(aws ec2 describe-vpcs --filters Name=isDefault,Values=true --query 'Vpcs[0].VpcId' --output text)"
  SUBNET="$(aws ec2 describe-subnets --filters "Name=vpc-id,Values=$VPC" Name=default-for-az,Values=true --query 'Subnets[0].SubnetId' --output text)"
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
  sleep 15 # instance profiles take a moment to become usable
  { echo "NAME=$NAME"; echo "BUCKET=$BUCKET"; echo "SG_SUT=$SG_SUT"; echo "SG_CLIENT=$SG_CLIENT"; echo "SUBNET=$SUBNET"; } >"$EVID/shared.env"
}

launch() { # launch ROLE TYPE DISK_GB SG -> instance id
  local role="$1" type="$2" disk="$3" sg="$4" ami id credit=()
  ami="$(aws ssm get-parameter --name /aws/service/canonical/ubuntu/server/24.04/stable/current/arm64/hvm/ebs-gp3/ami-id --query Parameter.Value --output text)"
  [ "$role" = sut ] && credit=(--credit-specification "CpuCredits=$CREDITS")
  id="$(aws ec2 run-instances --image-id "$ami" --instance-type "$type" --iam-instance-profile "Name=$NAME" --security-group-ids "$sg" --subnet-id "$SUBNET" \
        --block-device-mappings "DeviceName=/dev/sda1,Ebs={VolumeSize=$disk,VolumeType=gp3,Encrypted=true,DeleteOnTermination=true}" \
        --metadata-options "HttpTokens=required,HttpEndpoint=enabled,HttpPutResponseHopLimit=2" "${credit[@]}" \
        --tag-specifications "$(tags instance "$NAME-$role")" "$(tags volume "$NAME-$role")" --query 'Instances[0].InstanceId' --output text)"
  ledger instance "$id"
  log "$role: $id ($type, $ami)"
  aws ec2 wait instance-running --instance-ids "$id"
  for _ in $(seq 1 60); do
    aws ssm describe-instance-information --filters "Key=InstanceIds,Values=$id" --query 'InstanceInformationList[0].PingStatus' --output text 2>/dev/null | grep -q Online && break
    sleep 5
  done
  echo "$id"
}

# remote ID STEP SCRIPT: SCRIPT as root over SSM (bash), output kept as evidence, returns its status.
remote() {
  local id="$1" step="$2" script="$3" params cmd status
  params="$(python3 -c "import json,sys;print(json.dumps({'commands':['mkdir -p /root/g16', 'cat > /root/g16/step.sh <<\'G16STEP\'\n' + sys.argv[1] + '\nG16STEP', 'bash /root/g16/step.sh'], 'executionTimeout':['3600']}))" "set -euo pipefail
cd /root/g16
exec > >(tee /root/g16/$step.log) 2>&1
$script")"
  cmd="$(aws ssm send-command --instance-ids "$id" --document-name AWS-RunShellScript --parameters "$params" --timeout-seconds 600 --query Command.CommandId --output text)"
  for _ in $(seq 1 800); do
    status="$(aws ssm get-command-invocation --command-id "$cmd" --instance-id "$id" --query Status --output text 2>/dev/null || echo Pending)"
    case "$status" in Pending | InProgress | Delayed) sleep 5 ;; *) break ;; esac
  done
  aws ssm get-command-invocation --command-id "$cmd" --instance-id "$id" --query StandardOutputContent --output text >"$EVID/$step.txt" 2>&1 || true
  log "$step: $status"
  [ "$status" = Success ]
}

# Files between this machine and the instances go through the bucket; the instances use the AWS
# CLI (snap) with their instance role, which may read and write that bucket only.
s3cli() { echo "command -v aws >/dev/null || snap install aws-cli --classic >/dev/null; export AWS_DEFAULT_REGION=$REGION"; }
fetch() { # fetch KEY FILE [KEY FILE …]
  local out
  out="$(s3cli)"
  while [ $# -gt 0 ]; do out="$out
aws s3 cp --only-show-errors s3://$BUCKET/$1 $2"; shift 2; done
  echo "$out"
}
put() { echo "aws s3 cp --only-show-errors $2 s3://$BUCKET/$1"; } # put KEY FILE (after a fetch in the same step)

run() {
  [ "${CONFIRM:-}" = yes ] || { plan; echo; echo "refusing: set CONFIRM=yes to create the resources above"; exit 2; }
  local bundles="${1:?bundle dir}" bundle
  bundle="$(find "$bundles" -maxdepth 1 -name 'argus-*-linux-arm64.tar.gz' | sort | tail -1)"
  [ -f "$bundle" ] || { echo "no argus-*-linux-arm64.tar.gz in $bundles"; exit 1; }
  REGION="${AWS_REGION:-$(aws configure get region)}"; export AWS_DEFAULT_REGION="$REGION"
  EVID="${2:-$PWD/g16-capacity-$(date -u +%Y%m%dT%H%M%SZ)}"; mkdir -p "$EVID"; LEDGER="$EVID/ledger"
  log "evidence and ledger in $EVID"
  setup
  trap '[ "${KEEP:-0}" = 1 ] || teardown_ledger' EXIT
  aws s3 cp --only-show-errors "$bundle" "s3://$BUCKET/bundle.tgz"
  tar -C "$HERE/../.." -czf "$EVID/harness.tgz" scripts/capacity-load fixtures/js/dist fixtures/hermes/stacks.json fixtures/hermes/ota1.hbc.map.gz fixtures/native
  aws s3 cp --only-show-errors "$EVID/harness.tgz" "s3://$BUCKET/harness.tgz"

  local sut client ip domain
  sut="$(launch sut t4g.small 30 "$SG_SUT")"
  client="$(launch client "$CLIENT_TYPE" 12 "$SG_CLIENT")"
  ip="$(aws ec2 describe-instances --instance-ids "$sut" --query 'Reservations[0].Instances[0].PrivateIpAddress' --output text)"
  domain="$(echo "$ip" | tr . -).sslip.io"

  # The machine under test: the release as an operator installs it, plus the measurement's additions.
  remote "$sut" 10-install "$(fetch bundle.tgz bundle.tgz harness.tgz harness.tgz)
mkdir -p bundle && tar -xzf bundle.tgz -C bundle && tar -xzf harness.tgz
cd bundle/argus-* && ARGUS_DOMAIN=$domain ARGUS_TLS=internal ARGUS_ADMIN_EMAIL=capacity@example.com ./install.sh --install-docker -y
cd /root/g16
/opt/argus/install.sh enable-backups
# Triage against the stand-in model inside the worker's network namespace (loopback, as Argus requires).
printf 'ARGUS_TRIAGE_ANTHROPIC_API_KEY=capacity-fake\nARGUS_TRIAGE_ANTHROPIC_BASE_URL=http://127.0.0.1:56411\n' >>/opt/argus/.env
cat >capacity.override.yaml <<YAML
services:
  postgres:
    ports: [\"$ip:5432:5432\"]
  fake-model:
    image: python:3.13-alpine
    network_mode: \"service:worker\"
    restart: unless-stopped
    command: [\"python3\", \"-I\", \"/cap/fake_model.py\", \"--port\", \"56411\", \"--latency\", \"3\"]
    volumes: [\"/root/g16/scripts/capacity-load:/cap:ro\"]
YAML
DC='docker compose --project-directory /opt/argus -f /opt/argus/compose.yaml -f /root/g16/capacity.override.yaml --env-file /opt/argus/.env'
\$DC up -d
: >keys.jsonl
for i in \$(seq 1 $PROJECTS); do \$DC run --rm --no-deps -T bootstrap bootstrap --project load\$i --public-url https://$domain --json | tail -1 >>keys.jsonl; done
grep '^ARGUS_OWNER_DB_PASSWORD=' /opt/argus/.env | cut -d= -f2- >owner.pw
cp /opt/argus/caddy-root.crt caddy-root.crt
systemd-run --unit=argus-sut-agent python3 -I /root/g16/scripts/capacity-load/sut_agent.py --bind $ip --port 56490
$(put keys.jsonl keys.jsonl)
$(put owner.pw owner.pw)
$(put caddy-root.crt caddy-root.crt)
/opt/argus/install.sh status"

  # The load generator: the whole run as a unit of its own, polled until it ends.
  remote "$client" 20-client "$(fetch harness.tgz harness.tgz keys.jsonl keys.jsonl owner.pw owner.pw caddy-root.crt caddy-root.crt)
tar -xzf harness.tgz
apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq postgresql-client >/dev/null
chmod 600 keys.jsonl owner.pw
systemd-run --unit=argus-capacity --setenv=SSL_CERT_FILE=/root/g16/caddy-root.crt --working-directory=/root/g16 \
  python3 -I scripts/capacity-load/run.py --url https://$domain --keys keys.jsonl \
  --psql \"psql postgres://argus_owner:\$(cat owner.pw)@$ip:5432/argus\" --sut-agent http://$ip:56490 \
  --seed-events $SEED_EVENTS --soak-minutes $SOAK_MINUTES --step-secs $STEP_SECS --start-rate $START_RATE --clients 16 \
  --out /root/g16/out --run-id $NAME --label 'AWS t4g.small ($CREDITS credits), Lite compose stack, fsync on, 30 GB gp3; load from a $CLIENT_TYPE in the same subnet'"
  local state
  while :; do
    sleep 300
    remote "$client" 30-poll "systemctl is-active argus-capacity || true; tail -3 /root/g16/out/results.md 2>/dev/null || true" || true
    state="$(head -1 "$EVID/30-poll.txt" 2>/dev/null || true)"
    case "$state" in active | activating) ;; *) break ;; esac
  done
  remote "$client" 40-results "$(s3cli)
journalctl -u argus-capacity --no-pager -o cat >out/run.log; tar -czf results.tgz out; $(put results.tgz results.tgz)" || true
  aws s3 cp --only-show-errors "s3://$BUCKET/results.tgz" "$EVID/results.tgz" && tar -xzf "$EVID/results.tgz" -C "$EVID"
  aws s3 cp --only-show-errors "$EVID/out/results.json" "s3://$BUCKET/results.json"
  # The report, by the installation itself, from its own numbers and the measured profile.
  remote "$sut" 50-capacity "$(fetch results.json results.json)
DC='docker compose --project-directory /opt/argus -f /opt/argus/compose.yaml --env-file /opt/argus/.env'
\$DC exec -T worker argus capacity --profile /dev/stdin <results.json >capacity.md
\$DC exec -T worker argus capacity --profile /dev/stdin --format json <results.json >capacity.json
\$DC exec -T worker argus jobs metrics --minutes 1440 >job-metrics.jsonl
/opt/argus/install.sh alarm-check >alarms.txt || true
tar -czf report.tgz capacity.md capacity.json job-metrics.jsonl alarms.txt
$(put report.tgz report.tgz)
cat capacity.md" || true
  aws s3 cp --only-show-errors "s3://$BUCKET/report.tgz" "$EVID/report.tgz" && tar -xzf "$EVID/report.tgz" -C "$EVID" || true
  log "done: $EVID/out/results.md, $EVID/capacity.md"
}

teardown_ledger() {
  [ -f "$LEDGER" ] || return 0
  local kind id
  while read -r kind id; do [ "$kind" = instance ] && aws ec2 terminate-instances --instance-ids "$id" >/dev/null 2>&1 && log "terminate $id"; done <"$LEDGER"
  while read -r kind id; do [ "$kind" = instance ] && aws ec2 wait instance-terminated --instance-ids "$id"; done <"$LEDGER"
  while read -r kind id; do
    case "$kind" in
      sg) aws ec2 revoke-security-group-ingress --group-id "$id" --ip-permissions "$(aws ec2 describe-security-groups --group-ids "$id" --query 'SecurityGroups[0].IpPermissions' --output json)" >/dev/null 2>&1 || true ;;
    esac
  done <"$LEDGER"
  while read -r kind id; do
    case "$kind" in
      sg) aws ec2 delete-security-group --group-id "$id" && log "deleted sg $id" ;;
      profile)
        for r in $(aws iam get-instance-profile --instance-profile-name "$id" --query 'InstanceProfile.Roles[].RoleName' --output text 2>/dev/null); do aws iam remove-role-from-instance-profile --instance-profile-name "$id" --role-name "$r"; done
        aws iam delete-instance-profile --instance-profile-name "$id" && log "deleted profile $id" ;;
      role)
        for p in $(aws iam list-role-policies --role-name "$id" --query PolicyNames --output text); do aws iam delete-role-policy --role-name "$id" --policy-name "$p"; done
        for p in $(aws iam list-attached-role-policies --role-name "$id" --query 'AttachedPolicies[].PolicyArn' --output text); do aws iam detach-role-policy --role-name "$id" --policy-arn "$p"; done
        aws iam delete-role --role-name "$id" && log "deleted role $id" ;;
      bucket) aws s3 rb --force "s3://$id" >/dev/null && log "deleted bucket $id" ;;
    esac
  done <"$LEDGER"
  leftovers
}

leftovers() {
  log "left with tag Project=$TAG_PROJECT:"
  aws resourcegroupstaggingapi get-resources --tag-filters "Key=Project,Values=$TAG_PROJECT" --query 'ResourceTagMappingList[].ResourceARN' --output text || true
}

case "$CMD" in
  plan) plan ;;
  run) run "$@" ;;
  teardown) EVID="${1:?evidence dir}"; LEDGER="$EVID/ledger"; REGION="${AWS_REGION:-$(aws configure get region)}"; export AWS_DEFAULT_REGION="$REGION"; teardown_ledger ;;
  leftovers) leftovers ;;
  *) sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
