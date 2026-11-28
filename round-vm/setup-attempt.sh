#!/usr/bin/env bash
# Usage: setup-attempt.sh, from the checkout root. Launches one build instance and sets it up.
# FIRST_HUNG empty: success writes id=<instance> to GITHUB_OUTPUT, and a hang writes
# hung=<instance> and exits 0 so the workflow retries. FIRST_HUNG naming the first hung
# instance: a hang fails. A setup that fails is never retried.
set -euo pipefail
: "${BASE_PARAM:?}" "${INSTANCE_TYPE:?}" "${SUBNET:?}" "${SECURITY_GROUP:?}" "${INSTANCE_PROFILE:?}"
: "${STAGING_BUCKET:?}" "${RUN_TAG:?}" "${GITHUB_RUN_ID:?}" "${GITHUB_OUTPUT:?}" "${ROUND_AMI_SETUP_MAX:?}"
first="${FIRST_HUNG:-}"
attempt=1
[ -z "$first" ] || attempt=2

id=""
phase=launch
status_file="$(mktemp)"
reported=""
finished() {
    local rc=$?
    rm -f "$status_file"
    [ "$rc" = 0 ] || [ -n "$reported" ] || echo "round image setup failed on ${id:-no instance} in $phase" >&2
}
trap finished EXIT

# Usage: hung <seconds> <last status>. Never returns.
hung() {
    local next=""
    [ -n "$first" ] || next="; retrying on a new instance"
    echo "::warning title=round image setup hung::attempt $attempt on $id hung in $phase after ${1}s (last status $2)$next"
    # Not fatal: the workflow's removal step finds the instance by the run's tag.
    aws ec2 terminate-instances --instance-ids "$id" >/dev/null \
        || echo "could not terminate $id; left to the removal step" >&2
    if [ -z "$first" ]; then
        echo "hung=$id" >> "$GITHUB_OUTPUT"
        exit 0
    fi
    reported=1
    echo "round image setup hung twice ($first, $id)" >&2
    exit 1
}

base="$(aws ssm get-parameter --name "$BASE_PARAM" --query Parameter.Value --output text)"
toolchain="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)"
id="$(aws ec2 run-instances --image-id "$base" \
    --instance-type "$INSTANCE_TYPE" \
    --subnet-id "$SUBNET" \
    --security-group-ids "$SECURITY_GROUP" \
    --iam-instance-profile "Name=$INSTANCE_PROFILE" \
    --block-device-mappings 'DeviceName=/dev/sda1,Ebs={VolumeSize=100,VolumeType=gp3}' \
    --instance-initiated-shutdown-behavior terminate \
    --tag-specifications "ResourceType=instance,Tags=[{Key=spill:owner,Value=round},{Key=Name,Value=spira-round-build},{Key=spira:round-build-run,Value=$RUN_TAG}]" \
    --query 'Instances[0].InstanceId' --output text)"
echo "attempt $attempt: launched $id"

phase=instance-status
started=$SECONDS
if ! aws ec2 wait instance-status-ok --instance-ids "$id"; then
    waited=$((SECONDS - started))
    last="$(aws ec2 describe-instance-status --instance-ids "$id" --include-all-instances \
        --query 'InstanceStatuses[0].[InstanceState.Name,InstanceStatus.Status,SystemStatus.Status]' \
        --output text | tr '\t' '/')" || last=unknown
    echo "$id did not reach instance-status-ok; last reported ${last:-unknown}"
    echo "--- console output of $id (tail)"
    aws ec2 get-console-output --instance-id "$id" --latest --output text | tail -n 60 \
        || echo "console output of $id unreadable" >&2
    hung "$waited" "${last:-unknown}"
fi

phase=setup
url="$(aws s3 presign "s3://$STAGING_BUCKET/round-ami/$GITHUB_RUN_ID.tgz" --expires-in 14400)"
cmds="$(jq -nc --arg u "$url" --arg t "$toolchain" \
    -f round-vm/ssm-commands.jq)"
cid="$(aws ssm send-command --instance-ids "$id" --document-name AWS-RunShellScript \
    --timeout-seconds "$ROUND_AMI_SETUP_MAX" --parameters "$cmds" --query Command.CommandId --output text)"
started=$SECONDS
rc=0
ROUND_AMI_SETUP_STATUS_FILE="$status_file" bash round-vm/wait-setup.sh "$cid" "$id" || rc=$?
case "$rc" in
    0) ;;
    3) last="$(cat "$status_file")"
       hung "$((SECONDS - started))" "${last:-unknown}" ;;
    *) exit 1 ;;
esac
echo "id=$id" >> "$GITHUB_OUTPUT"
