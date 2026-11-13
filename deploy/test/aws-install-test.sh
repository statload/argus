#!/usr/bin/env bash
# Installs, re-runs, upgrades, rolls back and restores Argus on short-lived, empty AWS machines
# (Ubuntu 24.04 arm64, Debian 13 amd64) and tears everything down again. docs/operations.md, G4.
#
#   AWS_PROFILE=… AWS_REGION=eu-central-1 deploy/test/aws-install-test.sh run <prev-bundles> <next-bundles> [evidence-dir]
#   AWS_PROFILE=… deploy/test/aws-install-test.sh teardown [evidence-dir]      # delete what the ledger lists
#   AWS_PROFILE=… deploy/test/aws-install-test.sh leftovers                    # everything tagged Project=argus-g4-test
#
# <prev-bundles> and <next-bundles> are directories with argus-<version>-linux-<arch>.tar.gz
# (deploy/release/make-bundle.sh, or the image workflow's `argus-bundles` artifact). ARCHES picks
# architectures (default "arm64 amd64"); they run in parallel, one machine per architecture at a
# time. Per architecture:
#   machine A (empty): check without Docker -> fresh install of NEXT -> second run changes nothing
#     -> data (kept event, artifact set, deleted subject) -> enable-backups to S3 (backup, drill,
#     timers, disk alarm) -> terminated
#   machine C (empty): fresh install of PREV -> data -> upgrade that fails in a migration ->
#     rollback -> upgrade -> data checks -> rollback after a good upgrade (deletion replay) ->
#     upgrade again -> restore of A's backup from S3 (a separate machine) -> checks -> terminated
# Every resource is tagged Project=argus-g4-test, Name=argus-g4-…, and written to the ledger
# before it is used; `teardown` deletes the ledger's resources and lists what is left by tag.
# Ports: by default NONE are opened. The machine is named after its private address
# (<private-ip>.sslip.io) and Caddy uses its internal CA (ARGUS_TLS=internal), so nothing outside
# the machine needs to reach it; access is SSM only, no SSH. PUBLIC_TLS=1 instead opens 80/443 to
# the internet while the machines run and names them after their public address, so the public
# CA can issue a real certificate: only with the owner's explicit go-ahead.
# Cost: two small instances for about an hour, an S3 bucket with < 1 GB for a day at most.
set -euo pipefail
export AWS_PAGER=""
REGION="${AWS_REGION:-$(aws configure get region)}"; export AWS_DEFAULT_REGION="$REGION"
TAG_PROJECT=argus-g4-test
CMD="${1:-}"; shift || true

ledger() { echo "$1 $2" >>"$LEDGER"; }
log() { printf '[%s] %s\n' "$(date -u +%H:%M:%S)" "$*" >&2; }
tags() { echo "ResourceType=$1,Tags=[{Key=Project,Value=$TAG_PROJECT},{Key=Name,Value=$2}]"; }

setup_shared() {
  ACCOUNT="$(aws sts get-caller-identity --query Account --output text)"
  RUN="$(date -u +%m%d%H%M)"
  NAME="argus-g4-$RUN"
  BUCKET="argus-g4-test-$ACCOUNT-$RUN"
  log "shared resources $NAME"
  aws s3api create-bucket --bucket "$BUCKET" --create-bucket-configuration "LocationConstraint=$REGION" >/dev/null
  ledger bucket "$BUCKET"
  aws s3api put-bucket-tagging --bucket "$BUCKET" --tagging "TagSet=[{Key=Project,Value=$TAG_PROJECT},{Key=Name,Value=$NAME-bucket}]"
  aws s3api put-public-access-block --bucket "$BUCKET" --public-access-block-configuration BlockPublicAcls=true,IgnorePublicAcls=true,BlockPublicPolicy=true,RestrictPublicBuckets=true
  aws s3api put-bucket-lifecycle-configuration --bucket "$BUCKET" --lifecycle-configuration '{"Rules":[{"ID":"expire","Status":"Enabled","Filter":{"Prefix":""},"Expiration":{"Days":1}}]}'

  aws iam create-role --role-name "$NAME" --tags "Key=Project,Value=$TAG_PROJECT" "Key=Name,Value=$NAME" --assume-role-policy-document \
    '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":{"Service":"ec2.amazonaws.com"},"Action":"sts:AssumeRole"}]}' >/dev/null
  ledger role "$NAME"
  aws iam attach-role-policy --role-name "$NAME" --policy-arn arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore
  aws iam put-role-policy --role-name "$NAME" --policy-name backups --policy-document "{\"Version\":\"2012-10-17\",\"Statement\":[{\"Effect\":\"Allow\",\"Action\":[\"s3:PutObject\",\"s3:GetObject\"],\"Resource\":\"arn:aws:s3:::$BUCKET/*\"},{\"Effect\":\"Allow\",\"Action\":\"s3:ListBucket\",\"Resource\":\"arn:aws:s3:::$BUCKET\"}]}"
  aws iam create-instance-profile --instance-profile-name "$NAME" --tags "Key=Project,Value=$TAG_PROJECT" "Key=Name,Value=$NAME" >/dev/null
  ledger profile "$NAME"
  aws iam add-role-to-instance-profile --instance-profile-name "$NAME" --role-name "$NAME"

  VPC="$(aws ec2 describe-vpcs --filters Name=isDefault,Values=true --query 'Vpcs[0].VpcId' --output text)"
  SG="$(aws ec2 create-security-group --group-name "$NAME" --description "Argus G4 install test, no SSH" --vpc-id "$VPC" \
        --tag-specifications "$(tags security-group "$NAME")" --query GroupId --output text)"
  ledger sg "$SG"
  [ "${PUBLIC_TLS:-0}" = 1 ] && aws ec2 authorize-security-group-ingress --group-id "$SG" --ip-permissions \
    'IpProtocol=tcp,FromPort=443,ToPort=443,IpRanges=[{CidrIp=0.0.0.0/0,Description=https}]' \
    'IpProtocol=tcp,FromPort=80,ToPort=80,IpRanges=[{CidrIp=0.0.0.0/0,Description="http (ACME)"}]' >/dev/null
  sleep 15 # instance profiles take a moment to become usable
  { echo "ACCOUNT=$ACCOUNT"; echo "NAME=$NAME"; echo "BUCKET=$BUCKET"; echo "SG=$SG"; } >"$EVID/shared.env"
}

launch() { # launch ARCH ROLE -> instance id
  local arch="$1" role="$2" ami type dev userdata name id
  name="$NAME-$arch-$role"
  if [ "$arch" = arm64 ]; then
    ami="$(aws ssm get-parameter --name /aws/service/canonical/ubuntu/server/24.04/stable/current/arm64/hvm/ebs-gp3/ami-id --query Parameter.Value --output text)"
    type=t4g.small; dev=/dev/sda1
    userdata="" # Ubuntu ships the SSM agent
  else
    ami="$(aws ssm get-parameter --name /aws/service/debian/release/13/latest/amd64 --query Parameter.Value --output text)"
    type=t3.small; dev=/dev/xvda
    # Debian's image has no SSM agent: the only thing added to the empty machine (no Docker, no curl).
    userdata="$(printf '%s\n' '#!/bin/bash' "python3 -c \"import urllib.request; urllib.request.urlretrieve('https://s3.$REGION.amazonaws.com/amazon-ssm-$REGION/latest/debian_amd64/amazon-ssm-agent.deb', '/tmp/ssm.deb')\"" 'dpkg -i /tmp/ssm.deb' 'systemctl enable --now amazon-ssm-agent')"
  fi
  id="$(aws ec2 run-instances --image-id "$ami" --instance-type "$type" --iam-instance-profile "Name=$NAME" --security-group-ids "$SG" \
        --block-device-mappings "DeviceName=$dev,Ebs={VolumeSize=12,VolumeType=gp3,Encrypted=true,DeleteOnTermination=true}" \
        --metadata-options "HttpTokens=required,HttpEndpoint=enabled,HttpPutResponseHopLimit=2" \
        --tag-specifications "$(tags instance "$name")" "$(tags volume "$name")" \
        ${userdata:+--user-data "$userdata"} --query 'Instances[0].InstanceId' --output text)"
  ledger instance "$id"
  log "$name: $id ($type, $ami)"
  aws ec2 wait instance-running --instance-ids "$id"
  local i
  for i in $(seq 1 60); do
    aws ssm describe-instance-information --filters "Key=InstanceIds,Values=$id" --query 'InstanceInformationList[0].PingStatus' --output text 2>/dev/null | grep -q Online && break
    sleep 5
  done
  echo "$id"
}

terminate() {
  aws ec2 terminate-instances --instance-ids "$1" >/dev/null
  log "terminating $1"
}

# The name the machine is installed under: its private address unless PUBLIC_TLS=1.
address() {
  local field=PrivateIpAddress
  [ "${PUBLIC_TLS:-0}" = 1 ] && field=PublicIpAddress
  aws ec2 describe-instances --instance-ids "$1" --query "Reservations[0].Instances[0].$field" --output text
}

# remote ID STEP SCRIPT: runs SCRIPT as root over SSM, keeps the output as evidence, returns its status.
remote() {
  local id="$1" step="$2" script="$3" cmd status i out
  local params
  # SSM runs commands with /bin/sh (dash on Debian / Ubuntu): the step itself runs under bash.
  params="$(python3 -c "import json,sys;print(json.dumps({'commands':['mkdir -p /root/g4', 'cat > /root/g4/step.sh <<\'G4STEP\'\n' + sys.argv[1] + '\nG4STEP', 'bash /root/g4/step.sh'], 'executionTimeout':['3000']}))" "$ENVS
set -uo pipefail
cd /root/g4
exec > >(tee /root/g4/$step.log) 2>&1
$script")"
  cmd="$(aws ssm send-command --instance-ids "$id" --document-name AWS-RunShellScript --parameters "$params" --timeout-seconds 600 --query Command.CommandId --output text)"
  for i in $(seq 1 600); do
    status="$(aws ssm get-command-invocation --command-id "$cmd" --instance-id "$id" --query Status --output text 2>/dev/null || echo Pending)"
    case "$status" in Pending | InProgress | Delayed) sleep 5 ;; *) break ;; esac
  done
  out="$EVID/$ARCH/$step.txt"
  {
    echo "# $step on $id ($ARCH) — SSM status $status"
    aws ssm get-command-invocation --command-id "$cmd" --instance-id "$id" --query StandardOutputContent --output text
  } >"$out"
  log "$ARCH $step: $status"
  [ "$status" = Success ]
}

presign() { aws s3 presign "s3://$BUCKET/$1" --expires-in 7200; }

# On the machine, without curl (python3 is in every cloud image): the bundles and the scenario.
fetch() {
  echo "python3 -c \"import urllib.request,sys; [urllib.request.urlretrieve(u, f) for u, f in zip(sys.argv[1::2], sys.argv[2::2])]\" \
'$(presign "bundles/prev-$ARCH.tgz")' prev.tgz '$(presign "bundles/next-$ARCH.tgz")' next.tgz '$(presign bundles/install-scenario.sh)' install-scenario.sh
rm -rf prev next && mkdir -p prev next && tar -xzf prev.tgz -C prev && tar -xzf next.tgz -C next
uname -m; . /etc/os-release; echo \"\$PRETTY_NAME\"; command -v docker curl || echo '(no docker / curl)'"
}

# Evidence of a phase, copied out through the bucket (SSM output is cut at 24 kB).
collect() { # collect ID PHASE
  remote "$1" "collect-$2" "docker run --rm --network host -v /root/g4/evidence-$2:/e:ro amazon/aws-cli:2.39.7 s3 cp --only-show-errors --recursive /e s3://$BUCKET/evidence/$ARCH/$2/" || true
  aws s3 cp --only-show-errors --recursive "s3://$BUCKET/evidence/$ARCH/$2/" "$EVID/$ARCH/$2/" || true
}

run_arch() {
  ARCH="$1"
  mkdir -p "$EVID/$ARCH"
  aws s3 cp --only-show-errors "$(ls "$PREV_DIR"/argus-*-linux-"$ARCH".tar.gz)" "s3://$BUCKET/bundles/prev-$ARCH.tgz"
  aws s3 cp --only-show-errors "$(ls "$NEXT_DIR"/argus-*-linux-"$ARCH".tar.gz)" "s3://$BUCKET/bundles/next-$ARCH.tgz"
  aws s3 cp --only-show-errors "$(dirname "$0")/install-scenario.sh" "s3://$BUCKET/bundles/install-scenario.sh"
  local a c domain backup rc=0
  # Machine A: empty -> fresh install -> second run -> data -> backups to S3 -> terminated.
  a="$(launch "$ARCH" a)"
  domain="$(address "$a" | tr . -).sslip.io"
  ENVS="export ARGUS_ADMIN_EMAIL=admin@example.com BACKUP_S3=s3://$BUCKET/backups/$ARCH"
  [ "${PUBLIC_TLS:-0}" = 1 ] || ENVS="$ENVS ARGUS_TLS=internal"
  remote "$a" 00-fetch "$(fetch)"
  remote "$a" phase-a "bash install-scenario.sh a next/argus-* /root/g4/evidence-a $domain" || rc=1
  collect "$a" a
  backup="$(sed -n 's#^A_BACKUP=.*/##p' "$EVID/$ARCH/a/results.env" 2>/dev/null)"
  terminate "$a"
  [ -n "$backup" ] || { log "$ARCH: machine A left no backup; machine C skipped"; return 1; }
  # Machine C (a separate, empty machine): previous version -> upgrades, rollbacks -> restore of A's backup.
  c="$(launch "$ARCH" c)"
  domain="$(address "$c" | tr . -).sslip.io"
  remote "$c" 10-fetch "$(fetch)"
  # A's backup and results, file by file through presigned URLs (no aws CLI on the machine).
  local f get="" key
  for f in argus.pgdump blobs.tar config.tar MANIFEST SHA256SUMS; do
    key="backups/$ARCH/$backup/$f"
    get="$get '$(presign "$key")' restore/$backup/$f"
  done
  get="$get '$(presign "evidence/$ARCH/a/results.env")' a-results.env"
  remote "$c" phase-c "mkdir -p restore/$backup && chmod 700 restore && python3 -c \"import urllib.request,sys; [urllib.request.urlretrieve(u, f) for u, f in zip(sys.argv[1::2], sys.argv[2::2])]\" $get
bash install-scenario.sh c prev/argus-* next/argus-* /root/g4/evidence-c $domain /root/g4/restore/$backup /root/g4/a-results.env" || rc=1
  collect "$c" c
  terminate "$c"
  return $rc
}

teardown() {
  [ -f "$LEDGER" ] || { echo "no ledger at $LEDGER"; return 0; }
  local kind id
  # Instances first (security group and profile are in use until they are gone).
  while read -r kind id; do [ "$kind" = instance ] && aws ec2 terminate-instances --instance-ids "$id" >/dev/null 2>&1 && log "terminate $id"; done <"$LEDGER"
  while read -r kind id; do [ "$kind" = instance ] && aws ec2 wait instance-terminated --instance-ids "$id"; done <"$LEDGER"
  while read -r kind id; do
    case "$kind" in
      sg) aws ec2 delete-security-group --group-id "$id" && log "deleted sg $id" ;;
      profile)
        for r in $(aws iam get-instance-profile --instance-profile-name "$id" --query 'InstanceProfile.Roles[].RoleName' --output text 2>/dev/null); do aws iam remove-role-from-instance-profile --instance-profile-name "$id" --role-name "$r"; done
        aws iam delete-instance-profile --instance-profile-name "$id" && log "deleted profile $id" ;;
      role)
        for p in $(aws iam list-role-policies --role-name "$id" --query PolicyNames --output text); do aws iam delete-role-policy --role-name "$id" --policy-name "$p"; done
        for p in $(aws iam list-attached-role-policies --role-name "$id" --query 'AttachedPolicies[].PolicyArn' --output text); do aws iam detach-role-policy --role-name "$id" --policy-arn "$p"; done
        ;;
      bucket) aws s3 rb --force "s3://$id" >/dev/null && log "deleted bucket $id" ;;
    esac
  done <"$LEDGER"
  # Roles last: the profile must be gone first.
  while read -r kind id; do [ "$kind" = role ] && aws iam delete-role --role-name "$id" && log "deleted role $id"; done <"$LEDGER"
  leftovers
}

leftovers() {
  echo "== resources still tagged Project=$TAG_PROJECT"
  echo "instances (not terminated):"
  aws ec2 describe-instances --filters "Name=tag:Project,Values=$TAG_PROJECT" "Name=instance-state-name,Values=pending,running,stopping,stopped,shutting-down" --query 'Reservations[].Instances[].[InstanceId,State.Name]' --output text
  echo "volumes:"; aws ec2 describe-volumes --filters "Name=tag:Project,Values=$TAG_PROJECT" --query 'Volumes[].[VolumeId,State]' --output text
  echo "security groups:"; aws ec2 describe-security-groups --filters "Name=tag:Project,Values=$TAG_PROJECT" --query 'SecurityGroups[].GroupId' --output text
  echo "elastic ips:"; aws ec2 describe-addresses --filters "Name=tag:Project,Values=$TAG_PROJECT" --query 'Addresses[].PublicIp' --output text
  echo "iam roles:"; aws iam list-roles --query "Roles[?starts_with(RoleName, 'argus-g4-')].RoleName" --output text
  echo "instance profiles:"; aws iam list-instance-profiles --query "InstanceProfiles[?starts_with(InstanceProfileName, 'argus-g4-')].InstanceProfileName" --output text
  echo "buckets:"; aws s3api list-buckets --query "Buckets[?starts_with(Name, 'argus-g4-')].Name" --output text
  echo "tagging api (may list terminated instances for up to an hour):"
  aws resourcegroupstaggingapi get-resources --tag-filters "Key=Project,Values=$TAG_PROJECT" --query 'ResourceTagMappingList[].ResourceARN' --output text
}

case "$CMD" in
  run)
    PREV_DIR="$(cd "${1:?prev bundle dir}" && pwd)"; NEXT_DIR="$(cd "${2:?next bundle dir}" && pwd)"
    EVID="${3:-$PWD/g4-evidence}"; mkdir -p "$EVID"; EVID="$(cd "$EVID" && pwd)"
    LEDGER="$EVID/ledger.txt"
    trap 'log "interrupted: run teardown $EVID"' INT TERM
    setup_shared
    pids=""
    for arch in ${ARCHES:-arm64 amd64}; do
      (run_arch "$arch") >"$EVID/run-$arch.log" 2>&1 &
      pids="$pids $!"
    done
    rc=0
    for p in $pids; do wait "$p" || rc=1; done
    [ "${KEEP:-0}" = 1 ] || teardown
    grep -h "SSM status\|^\[" "$EVID"/run-*.log || true
    exit $rc
    ;;
  teardown)
    EVID="$(cd "${1:-$PWD/g4-evidence}" && pwd)"; LEDGER="$EVID/ledger.txt"
    teardown
    ;;
  leftovers) leftovers ;;
  *) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 2 ;;
esac
