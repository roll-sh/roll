#!/usr/bin/env bash
# Install on a fresh stopped VM, or (`reload <id>`) put the scripts and a new push key on the
# running builder again: it stops, starts with them, and keeps its disk (Cargo's target too).
# The controller seals env, never returning it.
set -euo pipefail
cd "$(dirname "$0")"
export AWS_REGION=us-east-1 AWS_PROFILE=roll
api=https://machines.roll.sh/v1/machines
token=$(aws secretsmanager get-secret-value --secret-id roll-cloud/machines-api-key --query SecretString --output text)
machines() {
  curl -fsS --config <(printf 'header = "Authorization: Bearer %s"\n' "$token") \
    -H 'Content-Type: application/json' "$api$1" "${@:2}"
}
if [[ ${1:-} == create ]]; then
  machines '?metadata.role=roll-main-builder' | jq -e '.machines | length == 0' >/dev/null
  machines '' --data-binary @machine.json | jq -er .id
  exit
fi
reload=0
if [[ ${1:-} == reload ]]; then reload=1; shift; fi
id=${1:?pass create, the new stopped machine id, or reload and the builder id}
[[ $id =~ ^m_[a-z0-9]+$ ]]
if (( reload )); then
  # A builder that stopped on its own (its processes exited) is already stopped.
  [[ $(machines "/$id" | jq -r .state) == stopped ]] || machines "/$id/stop" -X POST >/dev/null
  for _ in $(seq 120); do [[ $(machines "/$id" | jq -r .state) == stopped ]] && break; sleep 5; done
fi
machines "/$id" | jq -e --slurpfile spec machine.json '
  .state == "stopped" and .account == $spec[0].account and .image == $spec[0].image
  and .metadata == $spec[0].metadata and .command == $spec[0].command' >/dev/null
account=$(aws sts get-caller-identity --query Account --output text)
registry=$account.dkr.ecr.us-east-1.amazonaws.com
user=roll-main-builder
arn=arn:aws:ecr:us-east-1:$account:repository/roll-cloud
policy=$(jq -n --arg arn "$arn" '{Version:"2012-10-17",Statement:[
  {Effect:"Allow",Action:"ecr:GetAuthorizationToken",Resource:"*"},
  {Effect:"Allow",Action:["ecr:BatchCheckLayerAvailability","ecr:InitiateLayerUpload",
   "ecr:UploadLayerPart","ecr:CompleteLayerUpload","ecr:PutImage","ecr:BatchGetImage"],
   Resource:[$arn,($arn+"-cache")]},
  {Effect:"Allow",Action:"ecr:GetDownloadUrlForLayer",Resource:($arn+"-cache")}
]}')
setup=$(
  printf 'set -eu\nmkdir -p work\necho %s >work/registry\n' "$registry"
  for file in run.sh ../cross-build.sh publish.sh; do
    printf "cat >work/%s <<'SCRIPT'\n" "${file##*/}"
    cat "$file"
    echo SCRIPT
  done
  cat setup.sh
)
old=()
if (( reload )); then
  mapfile -t old < <(aws iam list-access-keys --user-name "$user" --query 'AccessKeyMetadata[].AccessKeyId' --output text | tr '\t' '\n' | grep .)
else
  aws iam create-user --user-name "$user" >/dev/null
fi
aws iam put-user-policy --user-name "$user" --policy-name publish --policy-document "$policy"
credentials=$(aws iam create-access-key --user-name "$user" --output json |
  jq -er '.AccessKey | "[default]\naws_access_key_id=\(.AccessKeyId)\naws_secret_access_key=\(.SecretAccessKey)\n"')
printf '%s\n' "$credentials" | jq -Rs --arg setup "$setup" '{env:{SETUP:$setup,PUSH_KEY:.}}' |
  machines "/$id/start" --data-binary @- | jq -er .desired
# The old key goes once the builder has the new one.
for key in "${old[@]}"; do aws iam delete-access-key --user-name "$user" --access-key-id "$key"; done
