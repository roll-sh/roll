#!/usr/bin/env bash
# The fleet builder's VM (deploy/cloud/README.md, "Fleet builder"). Its disk holds only caches, so
# a VM that won't start is replaced, never repaired.
#
#   provision.sh ensure        what a deploy runs: a running builder is left alone, a stopped or
#                              failed one is started, and one that won't start is replaced
#   provision.sh create        a new VM with the scripts and the kept push key
#   provision.sh rotate [id]   a new push key: kept in Secrets Manager, given to the builder (it
#                              stops, starts with it and keeps its disk), then the old key goes
#   provision.sh reload <id>   this checkout's scripts on the builder (main's reach it by themselves)
#   provision.sh unstick       stops it only if it does nothing: one that's compiling is late, not
#                              stuck (the next deploy's ensure starts a stopped one again)
#   provision.sh stop          stops it, whatever it does
#
# ensure prints one word: running, started, created or down (with status 1); unstick prints busy or
# stuck. The controller seals a VM's env and never returns it.
set -euo pipefail
cd "$(dirname "$0")"
export AWS_REGION=us-east-1
[[ -n ${GITHUB_ACTIONS:-} ]] || export AWS_PROFILE=${AWS_PROFILE:-roll}
api=${MACHINES_API:-https://machines.roll.sh/v1/machines}
user=roll-main-builder
key_secret=roll-cloud/builder-push-key
log() { echo "builder: $*" >&2; }

token=$(aws secretsmanager get-secret-value --secret-id roll-cloud/machines-api-key --query SecretString --output text)
[[ $token == mk_* ]] || { log "no machines API key"; exit 1; }
machines() {
  curl -fsS --max-time 30 --config <(printf 'header = "Authorization: Bearer %s"\n' "$token") \
    -H 'Content-Type: application/json' "$api$1" "${@:2}"
}
builders() { machines '?metadata.role=roll-main-builder' | jq -c '[.machines[] | select(.desired != "deleted")]'; }
state() { machines "/$1" | jq -r .state; }
# Whether machine $1 is on its way up and only waits for a host with room: the controller starts it
# by itself once there is one, so it needs neither another start nor another machine in its place.
waits_for_room() { machines "/$1" | jq -e '.desired == "running" and .error.code == "no_capacity"' >/dev/null; }
# Until machine $1 is $2, or $3 seconds have passed.
wait_state() {
  local end=$((SECONDS + $3))
  while (( SECONDS < end )); do
    [[ $(state "$1") == "$2" ]] && return 0
    sleep 3
  done
  return 1
}

# The env a builder boots with: its scripts (run.sh then keeps them at main's) and the push key.
boot_env() {
  local registry setup file
  registry=$(aws sts get-caller-identity --query Account --output text).dkr.ecr.us-east-1.amazonaws.com
  setup=$(
    printf 'set -eu\nmkdir -p work\necho %s >work/registry\n' "$registry"
    for file in run.sh ../cross-build.sh publish.sh; do
      printf "cat >work/%s <<'SCRIPT'\n" "${file##*/}"
      cat "$file"
      echo SCRIPT
    done
    cat setup.sh
  )
  aws secretsmanager get-secret-value --secret-id "$key_secret" --query SecretString --output text |
    jq -Rs --arg setup "$setup" 'if startswith("[default]") then {SETUP: $setup, PUSH_KEY: .} else error("no push key") end'
}

create() {
  local env id
  env=$(boot_env)
  id=$(jq --slurpfile env <(printf '%s' "$env") '.env = $env[0]' machine.json | machines '' --data-binary @- | jq -er .id)
  log "made $id"
  wait_state "$id" running 300 || { log "$id didn't start: $(machines "/$id" | jq -c .error)"; return 1; }
  echo "$id"
}

ensure() {
  local all id made
  all=$(builders)
  if jq -e 'any(.[]; .state == "running" or .state == "creating" or (.desired == "running" and .error.code == "no_capacity"))' <<<"$all" >/dev/null; then
    # One that was replaced stays two days, for whoever looks into why it died.
    for id in $(jq -r '.[] | select(.state == "failed" and (.updated_at | sub("\\.[0-9]+"; "") | fromdateiso8601) < now - 172800) | .id' <<<"$all"); do
      machines "/$id" -X DELETE >/dev/null && log "deleted $id, failed two days ago"
    done
    echo running
    return 0
  fi
  for id in $(jq -r '.[] | select(.state == "stopped" or .state == "failed") | .id' <<<"$all"); do
    log "$id is $(jq -r --arg id "$id" '.[] | select(.id == $id) | "\(.state) \(.error.message // "")"' <<<"$all"): starting it"
    if machines "/$id/start" -X POST -d '{}' >/dev/null && { wait_state "$id" running "${START_WAIT:-45}" || waits_for_room "$id"; }; then
      echo started
      return 0
    fi
  done
  # Never one after another: a fault that isn't the VM's would make one each deploy.
  made=$(jq '[.[].created_at | sub("\\.[0-9]+"; "") | fromdateiso8601] | max // 0' <<<"$all")
  if (( $(date +%s) - made < 21600 )); then
    log "the last builder was made less than six hours ago and doesn't run either"
  elif create >/dev/null; then
    echo created
    return 0
  fi
  echo down
  return 1
}

reload() {
  local id=${1:?the builder id}
  [[ $id =~ ^m_[a-z0-9]+$ ]]
  [[ $(state "$id") == stopped ]] || machines "/$id/stop" -X POST >/dev/null
  wait_state "$id" stopped 600
  boot_env | jq '{env: .}' | machines "/$id/start" --data-binary @- | jq -er .desired
}

rotate() {
  local id=${1:-} account arn policy old credentials kms
  account=$(aws sts get-caller-identity --query Account --output text)
  arn=arn:aws:ecr:us-east-1:$account:repository/roll-cloud
  policy=$(jq -n --arg arn "$arn" --arg logs "arn:aws:logs:us-east-1:$account:log-group:/roll-cloud/builder:*" '{Version:"2012-10-17",Statement:[
    {Effect:"Allow",Action:"ecr:GetAuthorizationToken",Resource:"*"},
    {Effect:"Allow",Action:["ecr:BatchCheckLayerAvailability","ecr:InitiateLayerUpload",
     "ecr:UploadLayerPart","ecr:CompleteLayerUpload","ecr:PutImage","ecr:BatchGetImage"],
     Resource:[$arn,($arn+"-cache")]},
    {Effect:"Allow",Action:"ecr:GetDownloadUrlForLayer",Resource:($arn+"-cache")},
    {Effect:"Allow",Action:["logs:CreateLogStream","logs:PutLogEvents"],Resource:$logs}
  ]}')
  aws logs create-log-group --log-group-name /roll-cloud/builder 2>/dev/null || true
  aws logs put-retention-policy --log-group-name /roll-cloud/builder --retention-in-days 30
  aws iam get-user --user-name "$user" >/dev/null 2>&1 || aws iam create-user --user-name "$user" >/dev/null
  aws iam put-user-policy --user-name "$user" --policy-name publish --policy-document "$policy"
  old=$(aws iam list-access-keys --user-name "$user" --query 'AccessKeyMetadata[].AccessKeyId' --output text)
  credentials=$(aws iam create-access-key --user-name "$user" --output json |
    jq -er '.AccessKey | "[default]\naws_access_key_id=\(.AccessKeyId)\naws_secret_access_key=\(.SecretAccessKey)\n"')
  if ! aws secretsmanager describe-secret --secret-id "$key_secret" >/dev/null 2>&1; then
    kms=$(aws secretsmanager describe-secret --secret-id roll-cloud/machines-api-key --query KmsKeyId --output text)
    aws secretsmanager create-secret --name "$key_secret" --kms-key-id "$kms" \
      --description "The fleet builder's ECR push key (deploy/cloud/builder/provision.sh), for a VM that replaces it" >/dev/null
  fi
  # A deploy that replaces the builder reads it (`ensure`).
  aws secretsmanager put-resource-policy --secret-id "$key_secret" --block-public-policy --resource-policy "$(
    jq -n --arg role "arn:aws:iam::$account:role/roll-cloud-deploy" '{Version:"2012-10-17",Statement:[{Sid:"DeployMakesANewBuilder",
      Effect:"Allow",Principal:{AWS:$role},Action:"secretsmanager:GetSecretValue",Resource:"*"}]}'
  )" >/dev/null
  aws secretsmanager put-secret-value --secret-id "$key_secret" --secret-string file:///dev/stdin <<<"$credentials" >/dev/null
  [[ -z $id ]] || reload "$id"
  # The old keys go once the new one is where it's needed. With no builder given they stay: one
  # may still be running on them.
  if [[ -n $id || $(builders | jq 'any(.[]; .state == "running")') == false ]]; then
    for key in $old; do aws iam delete-access-key --user-name "$user" --access-key-id "$key"; done
  else
    log "the old key stays: pass the builder's id to move it to the new one"
  fi
}

stop() {
  local id
  for id in $(builders | jq -r '.[] | select(.state == "running") | .id'); do
    machines "/$id/stop" -X POST >/dev/null && log "stopped $id"
  done
}

# A builder that compiles uses whole cores; one whose loop died uses a fraction of one. The
# controller has a new reading (`usage.cpu_ms`, over about ten seconds) every ten seconds or so.
unstick() {
  local n busy=3000
  for n in 1 2 3; do
    (( n == 1 )) || sleep "${LOOK_PAUSE:-12}"
    if builders | jq -e --argjson busy "$busy" 'any(.[]; .state == "running" and (.usage.cpu_ms // 0) >= $busy)' >/dev/null; then
      echo busy
      return 0
    fi
  done
  stop
  echo stuck
}

case "${1:-}" in
  ensure | create | rotate | reload | unstick | stop) "$@" ;;
  *) sed -n '2,18p' "${0##*/}" >&2; exit 2 ;;
esac
