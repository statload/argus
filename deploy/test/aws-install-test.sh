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
# Ports: 80 and 443 are open to the internet while a machine runs (the public CA must reach
# them to issue the certificate); no SSH, access is SSM only. Cost: two small instances for about
# an hour, an S3 bucket with < 1 GB for a day at most.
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
  SG="$(aws ec2 create-security-group --group-name "$NAME" --description "Argus G4 install test: 80/443 for ACME, no SSH" --vpc-id "$VPC" \
        --tag-specifications "$(tags security-group "$NAME")" --query GroupId --output text)"
  ledger sg "$SG"
  aws ec2 authorize-security-group-ingress --group-id "$SG" --ip-permissions \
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

public_ip() { aws ec2 describe-instances --instance-ids "$1" --query 'Reservations[0].Instances[0].PublicIpAddress' --output text; }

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

fetch_bundles() { # on the machine, without curl: python3 is in every cloud image
  echo "python3 -c \"import urllib.request,sys; urllib.request.urlretrieve(sys.argv[1], 'prev.tgz'); urllib.request.urlretrieve(sys.argv[2], 'next.tgz')\" '$(presign "bundles/prev-$ARCH.tgz")' '$(presign "bundles/next-$ARCH.tgz")'
mkdir -p prev next && tar -xzf prev.tgz -C prev && tar -xzf next.tgz -C next
PREV=\$(ls -d /root/g4/prev/argus-*) NEXT=\$(ls -d /root/g4/next/argus-*)
echo \"PREV=\$PREV NEXT=\$NEXT\" > /root/g4/dirs
uname -m; . /etc/os-release; echo \"\$PRETTY_NAME\"; command -v docker curl || true"
}

# The selftest of NEXT as a plain client, against an installation of any version.
CLIENT='client() { gunzip -c $NEXT/images/argus-$ARCH.tar.gz | docker load -q >/dev/null; docker run --rm -i argus:export selftest --url https://$DOMAIN --keys - "$@" < /opt/argus/selftest.json; }'

field() { sed -n "s/.*$2=\([^ ]*\).*/\1/p" "$EVID/$ARCH/$1.txt" | tail -1; }
deleted_in() { sed -n 's/.*subject deletion: \([^:]*\):.*/\1/p' "$EVID/$ARCH/$1.txt" | tail -1; }

run_arch() {
  ARCH="$1"
  mkdir -p "$EVID/$ARCH"
  aws s3 cp --only-show-errors "$(ls "$PREV_DIR"/argus-*-linux-"$ARCH".tar.gz)" "s3://$BUCKET/bundles/prev-$ARCH.tgz"
  aws s3 cp --only-show-errors "$(ls "$NEXT_DIR"/argus-*-linux-"$ARCH".tar.gz)" "s3://$BUCKET/bundles/next-$ARCH.tgz"
  local a c ip domain backup
  # ---------------- machine A ----------------
  a="$(launch "$ARCH" a)"
  ip="$(public_ip "$a")"; domain="$(echo "$ip" | tr . -).sslip.io"
  ENVS="export ARCH=$ARCH DOMAIN=$domain BUCKET=$BUCKET ARGUS_YES=1 ARGUS_ADMIN_EMAIL=admin@example.com; [ -f /root/g4/dirs ] && . /root/g4/dirs; $CLIENT"
  remote "$a" 00-fetch "$(fetch_bundles)"
  remote "$a" 01-check-empty-machine 'cd $NEXT && ARGUS_DOMAIN=$DOMAIN ./install.sh check; echo "check exit=$? (expected 1: no Docker yet)"' || true
  remote "$a" 02-fresh-install 'cd $NEXT && ARGUS_DOMAIN=$DOMAIN ./install.sh --install-docker; s=$?; echo "install exit=$s"; exit $s'
  remote "$a" 03-second-run 'B=$(sha256sum /opt/argus/.env /opt/argus/bootstrap.json /opt/argus/selftest.json); C=$(docker ps --format "{{.ID}} {{.Names}} {{.CreatedAt}}" | sort)
cd $NEXT && ./install.sh; s=$?
[ "$B" = "$(sha256sum /opt/argus/.env /opt/argus/bootstrap.json /opt/argus/selftest.json)" ] && echo "SAME secrets and keys" || { echo "CHANGED secrets"; s=1; }
[ "$C" = "$(docker ps --format "{{.ID}} {{.Names}} {{.CreatedAt}}" | sort)" ] && echo "SAME containers: $(echo "$C" | wc -l)" || { echo "CHANGED containers"; s=1; }
echo "second run exit=$s"; exit $s'
  remote "$a" 04-data '/opt/argus/install.sh verify --keep && /opt/argus/install.sh verify'
  remote "$a" 05-enable-backups '/opt/argus/install.sh enable-backups --s3 s3://$BUCKET/backups/$ARCH && ls /var/backups/argus
ARGUS_DISK_ALARM_PCT=1 /opt/argus/install.sh disk-check; echo "disk-check at 1% exit=$? (expected 1)"
journalctl -t argus -n 2 --no-pager -o cat
/opt/argus/install.sh status'
  backup="$(sed -n 's#^backup copied to s3://[^/]*/backups/[a-z0-9]*/\([^/]*\)/$#\1#p' "$EVID/$ARCH/05-enable-backups.txt" | tail -1)"
  terminate "$a"
  # ---------------- machine C ----------------
  c="$(launch "$ARCH" c)"
  ip="$(public_ip "$c")"; domain="$(echo "$ip" | tr . -).sslip.io"
  ENVS="export ARCH=$ARCH DOMAIN=$domain BUCKET=$BUCKET ARGUS_YES=1 ARGUS_ADMIN_EMAIL=admin@example.com; [ -f /root/g4/dirs ] && . /root/g4/dirs; $CLIENT; pg() { docker compose --project-directory /opt/argus exec -T postgres psql -U argus_owner -d argus -v ON_ERROR_STOP=1 \"\$@\"; }"
  remote "$c" 10-fetch "$(fetch_bundles)"
  remote "$c" 11-fresh-install-prev 'cd $PREV && ARGUS_DOMAIN=$DOMAIN ./install.sh --install-docker'
  remote "$c" 12-data-prev 'client --keep && client'
  remote "$c" 13-failed-upgrade 'pg -c "CREATE TABLE flow_runs (blocker int)"; cd $NEXT && ./install.sh upgrade; echo "upgrade exit=$? (expected 1: migration 0014 collides with the table made above)"' || true
  remote "$c" 14-rollback-failed '/opt/argus/install.sh rollback; s=$?; grep ^ARGUS_VERSION= /opt/argus/.env; docker compose --project-directory /opt/argus ps --format "{{.Service}} {{.Image}} {{.State}} {{.Health}}"
client --check-event '"$(field 12-data-prev event)"' --check-set '"$(field 12-data-prev set)"' --check-deleted-subject '"$(deleted_in 12-data-prev)"'; echo "rollback exit=$s"; exit $s'
  remote "$c" 15-upgrade 'pg -c "DROP TABLE flow_runs"; cd $NEXT && ./install.sh upgrade'
  remote "$c" 16-data-after-upgrade '/opt/argus/install.sh verify --check-event '"$(field 12-data-prev event)"' --check-set '"$(field 12-data-prev set)"' --check-deleted-subject '"$(deleted_in 12-data-prev)"
  remote "$c" 17-rollback-good-upgrade '/opt/argus/install.sh rollback; s=$?; grep ^ARGUS_VERSION= /opt/argus/.env
client --check-event '"$(field 12-data-prev event)"' --check-deleted-subject '"$(deleted_in 15-upgrade)"'; echo "rollback exit=$s"; exit $s'
  remote "$c" 18-upgrade-again 'cd $NEXT && ./install.sh upgrade'
  if [ -n "$backup" ]; then
    remote "$c" 19-restore-from-a 'mkdir -p /root/g4/restore && docker run --rm --network host -v /root/g4/restore:/r amazon/aws-cli:2.39.7 s3 cp --only-show-errors --recursive s3://$BUCKET/backups/$ARCH/'"$backup"'/ /r/'"$backup"'/ && ls -la /root/g4/restore/'"$backup"'
/opt/argus/install.sh restore /root/g4/restore/'"$backup"'; s=$?; echo "restore exit=$s"; exit $s'
    remote "$c" 20-checks-after-restore '/opt/argus/install.sh verify --check-event '"$(field 04-data event)"' --check-set '"$(field 04-data set)"' --check-deleted-subject '"$(deleted_in 04-data)"
  else
    log "$ARCH: no backup name found in 05-enable-backups; restore skipped"
  fi
  terminate "$c"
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
