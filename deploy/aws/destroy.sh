#!/usr/bin/env bash
# Removes everything provision.sh / deploy.sh created for one Argus host (data included).
#   AWS_PROFILE=… deploy/aws/destroy.sh argus-staging --yes
set -euo pipefail
NAME="${1:?name}"; [ "${2:-}" = "--yes" ] || { echo "this deletes the server and its data; pass --yes"; exit 1; }
export AWS_PAGER=""; export AWS_DEFAULT_REGION="${AWS_REGION:-$(aws configure get region)}"
ID="$(aws ec2 describe-instances --filters "Name=tag:Name,Values=$NAME" "Name=tag:Project,Values=argus" "Name=instance-state-name,Values=pending,running,stopped" --query 'Reservations[0].Instances[0].InstanceId' --output text)"
ALLOC="$(aws ec2 describe-addresses --filters "Name=tag:Name,Values=$NAME" --query 'Addresses[0].AllocationId' --output text)"
[ "$ID" = None ] || { aws ec2 terminate-instances --instance-ids "$ID" >/dev/null; aws ec2 wait instance-terminated --instance-ids "$ID"; }
[ "$ALLOC" = None ] || aws ec2 release-address --allocation-id "$ALLOC"
SG="$(aws ec2 describe-security-groups --filters "Name=group-name,Values=$NAME" --query 'SecurityGroups[0].GroupId' --output text)"
[ "$SG" = None ] || aws ec2 delete-security-group --group-id "$SG"
aws iam remove-role-from-instance-profile --instance-profile-name "$NAME" --role-name "$NAME" 2>/dev/null || true
aws iam delete-instance-profile --instance-profile-name "$NAME" 2>/dev/null || true
for p in arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore arn:aws:iam::aws:policy/AmazonEC2ContainerRegistryReadOnly; do aws iam detach-role-policy --role-name "$NAME" --policy-arn "$p" 2>/dev/null || true; done
aws iam delete-role-policy --role-name "$NAME" --policy-name argus-parameters 2>/dev/null || true
aws iam delete-role --role-name "$NAME" 2>/dev/null || true
for p in bootstrap admin-password; do aws ssm delete-parameter --name "/argus/$NAME/$p" 2>/dev/null || true; done
echo "removed $NAME (the ECR repository 'argus' is kept; delete it separately if no other host uses it)"
