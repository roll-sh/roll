#!/usr/bin/env bash
# Offline build and swap checks. All external services are fixtures.
set -euo pipefail
# shellcheck source=deploy/cloud/deploy.sh
source "$(dirname "$0")/deploy.sh"
# The scheduler can only choose a group restricted to this workflow on main.
(
  export GITHUB_REPOSITORY=roll-sh/roll GITHUB_REF=refs/heads/main GITHUB_EVENT_NAME=push
  export DEPLOY_RUNNER_GROUP_ID=42 GH_TOKEN=fixture
  gh() {
    [[ $2 == orgs/roll-sh/actions/runner-groups/42* && $fixture != denied ]] || return 1
    case "$2" in
      */runners) jq -nc --arg state "$fixture" '{total_count:1,runners:[{os:"linux",status:$state,labels:[{name:"roll-fleet-amd64"}]}]}' ;;
      */repositories) jq -nc --arg name "$GITHUB_REPOSITORY" '{total_count:1,repositories:[{full_name:$name}]}' ;;
      *) jq -nc --arg ref "$ref" '{name:"roll-production-build",visibility:"selected",allows_public_repositories:true,
           restricted_to_workflows:true,selected_workflows:["roll-sh/roll/.github/workflows/deploy.yml@"+$ref]}' ;;
    esac
  }
  # shellcheck source=deploy/cloud/select-builder.sh
  select_runner() { source "$ROOT/deploy/cloud/select-builder.sh"; }
  fallback='runner="ubuntu-24.04-arm"'
  fixture=online ref=refs/heads/main
  for event in push workflow_dispatch; do
    [[ $(GITHUB_EVENT_NAME=$event select_runner) == 'runner={"group":"roll-production-build","labels":"roll-fleet-amd64"}' ]]
  done
  for event in pull_request pull_request_target; do
    [[ $(GITHUB_EVENT_NAME=$event select_runner) == "$fallback" ]]
  done
  [[ $(GITHUB_REF=refs/heads/topic select_runner) == "$fallback" ]]
  [[ $(ref=refs/heads/topic select_runner) == "$fallback" ]]
  [[ $(fixture=offline select_runner) == "$fallback" ]]
  [[ $(fixture=denied select_runner) == "$fallback" ]]
  [[ $(GH_TOKEN='' select_runner) == "$fallback" ]]
)

ROOT=$(mktemp -d)
trap 'rm -rf "$ROOT"' EXIT
cd "$ROOT"
git init -q
mkdir -p crates .cargo apps/dashboard
touch Cargo.toml Cargo.lock crates/main.rs .cargo/config.toml apps/dashboard/server.mjs
commit() {
  git add .
  git -c user.email=fixture@example.org -c user.name=Fixture commit -qm fixture
  GITHUB_SHA=$(git rev-parse HEAD)
}
commit
GITHUB_ACTIONS=true
REPO=registry.example.org/roll
CACHE=registry.example.org/cache
SERVICE=fixture
PREBUILT=$ROOT/prebuilt
outputs() { :; }
image_exists() { return 1; }
task_def_of() { echo task; }
ecr_login() { :; }
aws() { return 1; }
digest_of() {
  case "$1" in
    "rust-$saved") printf 'sha256:%064d\n' 1 ;;
    "fetch-rust-$saved") printf 'sha256:%064d\n' 2 ;;
    *) return 1 ;;
  esac
}
saved=none
plan=$(cmd_plan)
grep -qx build=true <<<"$plan"
saved=$(sed -n 's/^key=//p' <<<"$plan")
[[ $saved =~ ^[0-9a-f]{64}$ ]]
echo edit >apps/dashboard/server.mjs
commit
plan=$(cmd_plan)
grep -qx build=false <<<"$plan"
# On the VM a web-only change uses the local target, even on an ECR binary hit.
# Exercise the artifact paths and reject an incompatible binary before push.
(
  export RUNNER_ENVIRONMENT=self-hosted
  cmd_plan | grep -qx build=true
  uname() { if [[ $1 == -s ]]; then echo Linux; else echo x86_64; fi; }
  cargo() {
    [[ $* == *"--target aarch64-unknown-linux-gnu"* && $CARGO_INCREMENTAL == 1 && $RUSTC_WRAPPER == sccache ]]
    mkdir -p "$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/fleet"
    touch "$CARGO_TARGET_DIR"/aarch64-unknown-linux-gnu/fleet/{rolld,roll-fetch}
  }
  # shellcheck disable=SC2329 # called through strip_tool
  aarch64-linux-gnu-strip() { cp "$4" "$3"; }
  readelf() {
    case $1 in
      -h) echo "Machine: AArch64" ;;
      --version-info) echo "Name: GLIBC_$glibc" ;;
      -d) echo NEEDED ;;
    esac
  }
  # shellcheck disable=SC2329 # called through emulator
  qemu-aarch64() { [[ -f $3 ]] && echo "${3##*/} $4" >>ran; }
  glibc=2.41
  (CARGO_TARGET_DIR="$ROOT/artifacts" cmd_build)
  grep -qx 'rolld --version' ran
  grep -qx 'roll-fetch deadline' ran
  (
    unset -f cargo uname
    FLEET_KEY=$saved
    docker() { echo "$*" >>vm-builds; }
    ensure_push_release() { :; }
    ensure_assets() { :; }
    tag_image() { echo "$*" >>vm-tags; }
    cmd_push "$GITHUB_SHA"
    grep -q -- '--builder roll-cloud --network host .*ROLLD_STAGE=rolld-prebuilt' vm-builds
    test ! -f vm-tags
  )
  glibc=2.42
  if (CARGO_TARGET_DIR="$ROOT/artifacts" cmd_build); then exit 1; fi
  test ! -e "$PREBUILT/rolld"
  rm -rf "$PREBUILT"
)

FLEET_KEY=$saved
FLEET_ROLLD=$(sed -n 's/^rolld=//p' <<<"$plan")
FLEET_FETCH=$(sed -n 's/^fetch=//p' <<<"$plan")
(
  digest_of() { [[ $1 == rust-* ]] && printf 'sha256:%064d\n' 1; }
  cmd_plan | grep -qx build=true
)
RUSTFLAGS=-Copt-level=1 cmd_plan | grep -qx build=true
(
  docker() {
    [[ $2 == inspect ]] && return 0
    echo "$*" >>builds
    [[ $* != *"--target fetch"* || ${FAIL:-} != fetch ]]
  }
  ensure_push_release() { return 1; }
  ensure_assets() { [[ ${FAIL:-} != assets ]]; }
  cmd_push "$GITHUB_SHA"
  grep -Fq "ROLLD_STAGE=$REPO@$FLEET_ROLLD" builds
  grep -Fq "FETCH_STAGE=$REPO@$FLEET_FETCH" builds
  grep -q -- '--target dashboard-assets' builds
  (
    unset FLEET_ROLLD FLEET_FETCH
    mkdir "$PREBUILT"
    touch "$PREBUILT/rolld" "$PREBUILT/roll-fetch"
    chmod +x "$PREBUILT/rolld" "$PREBUILT/roll-fetch"
    tag_image() { echo "$1 $2" >>tags; }
    cmd_push "$GITHUB_SHA"
    grep -q 'ROLLD_STAGE=rolld-prebuilt' builds
    grep -qx "$GITHUB_SHA rust-$saved" tags
    grep -qx "fetch-$GITHUB_SHA fetch-rust-$saved" tags
    rm -rf "$PREBUILT" tags
  )
  for FAIL in fetch assets; do
    : >builds
    if (cmd_push "$GITHUB_SHA"); then exit 1; fi
    if grep -q -- '--target dashboard-assets' builds; then exit 1; fi
  done
  rm builds
)
echo edit >crates/main.rs
if (cmd_plan); then exit 1; fi
commit
cmd_plan | grep -qx build=true
saved=$(fleet_key)
echo edit >.cargo/config.toml
commit
cmd_plan | grep -qx build=true

# Image aliases use the build that is actually serving, and only after the watch.
(
  image_exists() { return 0; }
  cmd_plan | grep -qx reuse=true
  CANARY=canary
  service() { echo '{"desiredCount":0}'; }
  aws() {
    [[ $2 == describe-task-definition ]] || return 1
    jq -nc '{taskDefinition:{containerDefinitions:[
      {name:"rolld",image:"registry/roll:base",environment:[{name:"ROLL_SWAP_SOURCE"}]},
      {name:"dashboard",environment:[{name:"ROLL_SWAP_SOURCE"}]}]}}'
  }
  digest_of() { case "$1" in alias|current) echo same ;; *) echo other ;; esac; }
  build_of() { echo base; }
  scaling_held() { echo "${HELD:-False}"; }
  record() { echo "$fixture_record"; }
  fixture_record='{"image":"base","serve":"current"}'
  cmd_unchanged alias
  if HELD=True cmd_unchanged alias; then exit 1; fi
  for fixture_record in '' '{"image":"base","serve":"current","next":"new"}' \
      '{"image":"base","serve":"current","nodes":{"a":"new"}}' \
      '{"image":"base","serve":"old"}' '{"image":"other","serve":"current"}'; do
    if cmd_unchanged alias; then exit 1; fi
  done
)

# Upload only the original build's files, including a partial final batch.
(
  BUCKET=fixture
  assets_wanted() { return 0; }
  bounded() {
    grep -q '^FROM registry.example.org/roll:alias AS image'
    local dest="${*: -2:1}" i
    dest=${dest#type=local,dest=}
    mkdir -p "$dest/assets" "$dest/builds"
    touch "$dest/assets/old"
    for ((i=0; i<257; i++)); do
      : >"$dest/assets/$i"
      echo "$i" >>"$dest/builds/current"
    done
  }
  aws() {
    case "$1" in
      s3api)
        [[ $* == *'--key dashboard/builds/current '* && -e uploaded ]] || return 1
        jq -nc '{LastModified:(now | todateiso8601)}' ;;
      s3)
        if [[ $* == *--recursive* ]]; then
          [[ ! -e "$5/old" && -e "$5/256" ]]
        else
          [[ $5 == s3://fixture/dashboard/builds/current && ! -e uploaded ]]
          cp "$4" uploaded
        fi ;;
      *) return 1 ;;
    esac
  }
  ensure_assets alias task current
  [[ $(wc -l <uploaded) -eq 257 ]]
  ensure_assets alias task current
)

# Skip unused secrets, wait for the last batch, and fail closed on API errors.
(
  SUPPLIED=a,b,c,d,e,unused
  aws() {
    [[ $1 == secretsmanager && $2 == list-secret-version-ids ]] || return 1
    echo "$4" >>checked
    case "$4" in
      unused) return 1 ;;
      b) echo "${VERSIONS:-2}" ;;
      e) [[ -z ${UNAVAILABLE:-} ]] || return 1; echo 2 ;;
      *) echo 2 ;;
    esac
  }
  check_supplied_secrets a,b,c,d,e
  [[ $(sort checked | paste -sd, -) == a,b,c,d,e ]]
  if VERSIONS=1 check_supplied_secrets a,b,c,d,e; then exit 1; fi
  if UNAVAILABLE=1 check_supplied_secrets a,b,c,d,e; then exit 1; fi
)
(
  BUCKET=fixture
  image_env() { return 1; }
  aws() { echo '{"tag":"already-resolved"}'; }
  ensure_release alias already-resolved | jq -e '.tag == "already-resolved"' >/dev/null
  if ensure_release alias wrong; then exit 1; fi
)

# The first deploy needs a supervisor that can enforce the shared cap.
(
  swaps_on() { return 0; }
  tag_of() { echo base; }
  image_expiring() { return 1; }
  ensure_release() { printf '{"protocol":"roll-swap-protocol-%s","base":"same"}\n' "$2"; }
  swap_blocker task new 1 1 | grep -q 'database budget'
  swap_blocker task new 1 2 | grep -q 'database budget'
  swap_blocker task new 2 1 | grep -q 'speaks'
  if swap_blocker task new 2 2; then exit 1; fi
)

# Each component must acknowledge the right record, image and task.
RECORD_ID=current
node_report() {
  if [[ $1 == b && $2 == dashboard ]]; then
    case "$report" in
      stale) echo '{"record":"old","image":"base","task":"two","staged":"new","staged_ready":true}'; return ;;
      memory) echo '{"record":"current","image":"base","task":"two","failed":"new","error":"memory available"}'; return ;;
      failed) echo '{"record":"current","image":"base","task":"two","failed":"new"}'; return ;;
    esac
  fi
  local id=one
  [[ $1 == a ]] || id=two
  printf '{"record":"current","image":"base","task":"%s","staged":"new","staged_ready":true}\n' "$id"
}
for report in ready stale memory failed; do
  rc=0
  wait_nodes base new -1 staged "a one" "b two" || rc=$?
  case "$report" in
    ready) (( rc == 0 )) ;;
    memory) (( rc == 3 )) ;;
    *) (( rc == 1 )) ;;
  esac
done
# A switch waits for both components of each node, with one gap between
# nodes. An alarm after the switch must still fail the deploy.
record() { echo '{"image":"base","serve":"old"}'; }
fleet_nodes() { printf 'a one\nb two\n'; }
hold_scaling() { echo "hold $1" >>events; }
release_scaling() { echo release >>events; }
prune_releases() { :; }
put_record() {
  RECORD_ID=$(( RECORD_ID + 1 ))
  echo "$1" | jq -c '[.image, .serve, .next, (.nodes // {} | keys)]' >>events
}
node_report() {
  local task=one
  [[ $1 == a ]] || task=two
  echo "$RECORD_ID $1 $2" >>reports.log
  jq -nc --arg id "$RECORD_ID" --arg task "$task" \
    '{record:$id,task:$task,image:"base"} + (if $id == "1" then {staged:"new", staged_ready:true}
    else {serving:"new", serving_ready:true, retiring:0} end)'
}
sleep() { echo "sleep $1" >>events; }
ALARMS=alarm
RECORD_ID=0
FLIP_GAP=5
WATCH_SECONDS=0 deploy_swap base new
diff -u - events <<'EXPECTED'
hold true
["base","old","new",[]]
["base","old","new",["a"]]
sleep 5
["base","old","new",["a","b"]]
["base","new",null,[]]
release
EXPECTED
[[ $(sort -u reports.log | wc -l) -eq 12 ]]
alarming() { echo alarm; }
RECORD_ID=0
if (WATCH_SECONDS=300 deploy_swap base new) 2>alarm.log; then exit 1; fi
grep -q 'in ALARM after the swap' alarm.log
# Even a replacement between polls can't hide a failed task. A drained
# instance can be replaced while the watch continues through a shortfall.
(
  CLUSTER=fixture
  WATCH_SECONDS=0
  service() { echo '{"desiredCount":2}'; }
  alarming() { :; }
  aws() {
    case "$2" in
      list-tasks)
        if [[ -f replaced ]]; then echo '{"taskArns":["one","three"]}'
        else echo '{"taskArns":["one"]}'; fi ;;
      describe-tasks)
        jq -nc --arg ids "$*" --arg code "$code" --arg why "$why" '
          {tasks: ([{taskArn:"one",desiredStatus:"RUNNING",lastStatus:"RUNNING",healthStatus:"HEALTHY"}]
          + (if ($ids | contains("three")) then [{taskArn:"three",desiredStatus:"RUNNING",lastStatus:"RUNNING",healthStatus:"HEALTHY"}] else [] end)
          + (if ($ids | contains("two")) then [{taskArn:"two",desiredStatus:"STOPPED",stopCode:$code,stoppedReason:$why}] else [] end))}' ;;
      *) return 1 ;;
    esac
  }
  sleep() { [[ ! -f replaced ]] || die "unexpected retry"; touch replaced; }
  wait_nodes() { [[ -f replaced && $2 == new && $4 == serving ]]; }
  code=ServiceSchedulerInitiated why="instance draining"
  watch_swap base new "$(fleet_nodes)"
  for code in EssentialContainerExited ServiceSchedulerInitiated unknown; do
    why="unexplained stop"
    if [[ $code == ServiceSchedulerInitiated ]]; then why="scaling activity after failed container health checks"; fi
    if (watch_swap base new "$(fleet_nodes)") 2>failure; then exit 1; fi
    grep -q 'failed after the swap: two' failure
  done
  code=SpotInterruption why="Spot interruption"
  watch_swap base new "$(fleet_nodes)"
  rm replaced
  if (SWAP_TIMEOUT=0 watch_swap base new "$(fleet_nodes)") 2>failure; then exit 1; fi
  grep -q "didn't recover" failure
)
echo "deploy checks passed"
