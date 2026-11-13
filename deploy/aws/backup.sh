#!/usr/bin/env bash
# Nightly off-machine backups for a host created by provision.sh: a private, encrypted S3 bucket
# (30-day expiry), write access for the instance role only, a systemd timer on the host, then one
# backup and a restore drill right away so the first night is not the first test.
#
#   AWS_PROFILE=… deploy/aws/backup.sh [name]         # default: argus-staging
set -euo pipefail
NAME="${1:-argus-staging}"
HERE="$(cd "$(dirname "$0")" && pwd)"
export AWS_PAGER=""; REGION="${AWS_REGION:-$(aws configure get region)}"; export AWS_DEFAULT_REGION="$REGION"
ACCOUNT="$(aws sts get-caller-identity --query Account --output text)"
BUCKET="${ARGUS_BACKUP_BUCKET:-$NAME-backups-$ACCOUNT}"
ID="$(aws ec2 describe-instances --filters "Name=tag:Name,Values=$NAME" "Name=tag:Project,Values=argus" "Name=instance-state-name,Values=running" --query 'Reservations[0].Instances[0].InstanceId' --output text)"
[ "$ID" != None ] || { echo "no running instance named $NAME"; exit 1; }

echo "== bucket s3://$BUCKET"
if ! aws s3api head-bucket --bucket "$BUCKET" 2>/dev/null; then
  aws s3api create-bucket --bucket "$BUCKET" --create-bucket-configuration "LocationConstraint=$REGION" >/dev/null
  aws s3api put-bucket-tagging --bucket "$BUCKET" --tagging "TagSet=[{Key=Project,Value=argus},{Key=Name,Value=$NAME}]"
fi
aws s3api put-public-access-block --bucket "$BUCKET" --public-access-block-configuration BlockPublicAcls=true,IgnorePublicAcls=true,BlockPublicPolicy=true,RestrictPublicBuckets=true
aws s3api put-bucket-encryption --bucket "$BUCKET" --server-side-encryption-configuration '{"Rules":[{"ApplyServerSideEncryptionByDefault":{"SSEAlgorithm":"AES256"}}]}'
aws s3api put-bucket-lifecycle-configuration --bucket "$BUCKET" --lifecycle-configuration '{"Rules":[{"ID":"expire","Status":"Enabled","Filter":{"Prefix":""},"Expiration":{"Days":30},"AbortIncompleteMultipartUpload":{"DaysAfterInitiation":2}}]}'
# The host may write and read its own backups, nothing else in the account.
aws iam put-role-policy --role-name "$NAME" --policy-name argus-backups --policy-document "{\"Version\":\"2012-10-17\",\"Statement\":[{\"Effect\":\"Allow\",\"Action\":[\"s3:PutObject\",\"s3:GetObject\"],\"Resource\":\"arn:aws:s3:::$BUCKET/*\"},{\"Effect\":\"Allow\",\"Action\":\"s3:ListBucket\",\"Resource\":\"arn:aws:s3:::$BUCKET\"}]}"

# A new role policy takes a few seconds to reach the instance credentials; the first upload fails without this.
sleep 15

b64() { base64 < "$1" | tr -d '\n'; }
REMOTE="$(cat <<'SH'
set -euo pipefail
cd /opt/argus
echo "$BACKUP_B64" | base64 -d > backup.sh; echo "$DRILL_B64" | base64 -d > restore-drill.sh; chmod 700 backup.sh restore-drill.sh
cat > /etc/systemd/system/argus-backup.service <<UNIT
[Unit]
Description=Argus backup (database + artifact blobs) to S3
[Service]
Type=oneshot
WorkingDirectory=/opt/argus
Environment=BACKUP_DIR=/var/backups/argus BACKUP_S3_URI=s3://$BUCKET/$NAME AWS_DEFAULT_REGION=$REGION
ExecStart=/opt/argus/backup.sh
UNIT
cat > /etc/systemd/system/argus-backup.timer <<UNIT
[Unit]
Description=Nightly Argus backup
[Timer]
OnCalendar=*-*-* 02:30:00 UTC
RandomizedDelaySec=600
Persistent=true
[Install]
WantedBy=timers.target
UNIT
systemctl daemon-reload && systemctl enable --now argus-backup.timer >/dev/null 2>&1
systemctl start argus-backup.service
journalctl -u argus-backup.service -n 4 --no-pager -o cat
LATEST="$(ls -1d /var/backups/argus/*/ | tail -1)"
./restore-drill.sh "$LATEST" | tail -4
systemctl list-timers argus-backup.timer --no-pager | sed -n 2p
SH
)"
ENVS="export NAME='$NAME' REGION='$REGION' BUCKET='$BUCKET' BACKUP_B64='$(b64 "$HERE/../backup.sh")' DRILL_B64='$(b64 "$HERE/../restore-drill.sh")'"
PARAMS="$(python3 -c "import json,sys;print(json.dumps({'commands':[sys.argv[1], sys.argv[2]], 'executionTimeout':['900']}))" "$ENVS" "$REMOTE")"
echo "== timer + first backup + restore drill on $ID"
CMD="$(aws ssm send-command --instance-ids "$ID" --document-name AWS-RunShellScript --parameters "$PARAMS" --query Command.CommandId --output text)"
for _ in $(seq 1 120); do
  STATUS="$(aws ssm get-command-invocation --command-id "$CMD" --instance-id "$ID" --query Status --output text 2>/dev/null || echo Pending)"
  case "$STATUS" in Pending|InProgress|Delayed) sleep 5 ;; *) break ;; esac
done
aws ssm get-command-invocation --command-id "$CMD" --instance-id "$ID" --query '[StandardOutputContent,StandardErrorContent]' --output text | tail -20
[ "$STATUS" = Success ] || { echo "backup setup ended with status $STATUS"; exit 1; }
echo "== in the bucket"
aws s3 ls --recursive "s3://$BUCKET/$NAME/" | tail -4
