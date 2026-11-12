#!/usr/bin/env bash
# Provisions the single-server "Lite" Argus host on AWS (RFC §4, §15). Idempotent: re-running
# reuses what exists. Creates only resources tagged Project=argus and touches nothing else.
#
#   AWS_PROFILE=… AWS_REGION=eu-central-1 deploy/aws/provision.sh [name]   # default name: argus-staging
#
# What you get: one Graviton instance (default t4g.small), encrypted 30 GB gp3 root volume,
# an Elastic IP, a security group that allows only 80/443 from the internet (no SSH: access is
# through SSM Session Manager), an instance role that may pull from ECR and be managed by SSM,
# and an ECR repository for the image.
set -euo pipefail
NAME="${1:-argus-staging}"
TYPE="${ARGUS_INSTANCE_TYPE:-t4g.small}"
DISK_GB="${ARGUS_DISK_GB:-30}"
export AWS_PAGER=""
REGION="${AWS_REGION:-$(aws configure get region)}"; export AWS_DEFAULT_REGION="$REGION"
TAGS="{Key=Project,Value=argus},{Key=Name,Value=$NAME}"

echo "== ECR repository"
aws ecr describe-repositories --repository-names argus >/dev/null 2>&1 || \
  aws ecr create-repository --repository-name argus --image-scanning-configuration scanOnPush=true --tags Key=Project,Value=argus >/dev/null
ECR="$(aws ecr describe-repositories --repository-names argus --query 'repositories[0].repositoryUri' --output text)"

echo "== instance role"
if ! aws iam get-role --role-name "$NAME" >/dev/null 2>&1; then
  aws iam create-role --role-name "$NAME" --tags Key=Project,Value=argus --assume-role-policy-document \
    '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":{"Service":"ec2.amazonaws.com"},"Action":"sts:AssumeRole"}]}' >/dev/null
  aws iam attach-role-policy --role-name "$NAME" --policy-arn arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore
  aws iam attach-role-policy --role-name "$NAME" --policy-arn arn:aws:iam::aws:policy/AmazonEC2ContainerRegistryReadOnly
  aws iam create-instance-profile --instance-profile-name "$NAME" >/dev/null
  aws iam add-role-to-instance-profile --instance-profile-name "$NAME" --role-name "$NAME"
  sleep 12   # instance profiles take a moment to become usable
fi

echo "== security group"
VPC="$(aws ec2 describe-vpcs --filters Name=isDefault,Values=true --query 'Vpcs[0].VpcId' --output text)"
SG="$(aws ec2 describe-security-groups --filters "Name=group-name,Values=$NAME" "Name=vpc-id,Values=$VPC" --query 'SecurityGroups[0].GroupId' --output text)"
if [ "$SG" = "None" ]; then
  SG="$(aws ec2 create-security-group --group-name "$NAME" --description "Argus: HTTPS only" --vpc-id "$VPC" \
        --tag-specifications "ResourceType=security-group,Tags=[$TAGS]" --query GroupId --output text)"
  aws ec2 authorize-security-group-ingress --group-id "$SG" --ip-permissions \
    'IpProtocol=tcp,FromPort=443,ToPort=443,IpRanges=[{CidrIp=0.0.0.0/0,Description=https}]' \
    'IpProtocol=tcp,FromPort=80,ToPort=80,IpRanges=[{CidrIp=0.0.0.0/0,Description="http (ACME + redirect)"}]' >/dev/null
fi

echo "== instance"
ID="$(aws ec2 describe-instances --filters "Name=tag:Name,Values=$NAME" "Name=tag:Project,Values=argus" "Name=instance-state-name,Values=pending,running,stopped" \
      --query 'Reservations[0].Instances[0].InstanceId' --output text)"
if [ "$ID" = "None" ]; then
  AMI="$(aws ssm get-parameter --name /aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-arm64 --query Parameter.Value --output text)"
  USERDATA="$(cat <<'UD'
#!/bin/bash
set -eux
dnf install -y docker
systemctl enable --now docker
mkdir -p /usr/local/lib/docker/cli-plugins
curl -fsSL "https://github.com/docker/compose/releases/download/v2.39.4/docker-compose-linux-aarch64" -o /usr/local/lib/docker/cli-plugins/docker-compose
chmod +x /usr/local/lib/docker/cli-plugins/docker-compose
dnf install -y amazon-ecr-credential-helper
mkdir -p /root/.docker && echo '{"credsStore":"ecr-login"}' > /root/.docker/config.json
mkdir -p /opt/argus && chmod 700 /opt/argus
# 2 GB instances: give the kernel some room under memory pressure.
fallocate -l 2G /swapfile && chmod 600 /swapfile && mkswap /swapfile && swapon /swapfile && echo '/swapfile none swap sw 0 0' >> /etc/fstab
touch /opt/argus/.provisioned
UD
)"
  ID="$(aws ec2 run-instances --image-id "$AMI" --instance-type "$TYPE" --iam-instance-profile "Name=$NAME" --security-group-ids "$SG" \
        --block-device-mappings "DeviceName=/dev/xvda,Ebs={VolumeSize=$DISK_GB,VolumeType=gp3,Encrypted=true,DeleteOnTermination=true}" \
        --metadata-options "HttpTokens=required,HttpEndpoint=enabled" \
        --tag-specifications "ResourceType=instance,Tags=[$TAGS]" "ResourceType=volume,Tags=[$TAGS]" \
        --user-data "$USERDATA" --query 'Instances[0].InstanceId' --output text)"
  aws ec2 wait instance-running --instance-ids "$ID"
fi

echo "== elastic ip"
IP="$(aws ec2 describe-addresses --filters "Name=tag:Name,Values=$NAME" --query 'Addresses[0].PublicIp' --output text)"
if [ "$IP" = "None" ]; then
  ALLOC="$(aws ec2 allocate-address --domain vpc --tag-specifications "ResourceType=elastic-ip,Tags=[$TAGS]" --query AllocationId --output text)"
  aws ec2 associate-address --instance-id "$ID" --allocation-id "$ALLOC" >/dev/null
  IP="$(aws ec2 describe-addresses --allocation-ids "$ALLOC" --query 'Addresses[0].PublicIp' --output text)"
fi

cat <<OUT
instance  $ID ($TYPE, $REGION)
address   $IP
hostname  $(echo "$IP" | tr . -).sslip.io   (works without DNS access; point a real record at $IP when ready)
ecr       $ECR
OUT
