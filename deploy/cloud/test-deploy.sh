#!/usr/bin/env bash
# Offline build and swap checks. All external services are fixtures.
set -euo pipefail
# shellcheck source=deploy/cloud/deploy.sh
source "$(dirname "$0")/deploy.sh"
PROVISION=$(cd "$(dirname "$0")/builder" && pwd)/provision.sh
DEPLOY=$(cd "$(dirname "$0")" && pwd)/deploy.sh
PULL=$(cd "$(dirname "$0")/../../scripts" && pwd)/ci-pull.sh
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
# A build races the fleet builder: the builder's image stops it, a dead builder never holds it up.
(
  FLEET_BUILDER=true RACE_POLL=0.1 saved=none
  ensure_builder() { echo running >"$1"; }
  image_exists() { [[ $1 == "$GITHUB_SHA" && -f published ]]; }
  cmd_plan | grep -qx build=true
  won=$(race_builder "$GITHUB_SHA" bash -c 'touch published; sleep 60 & echo $! >compiler; wait; touch finished')
  grep -qx reuse=true <<<"$won"
  grep -qx builder=up <<<"$won"
  [[ ! -f finished ]]
  for _ in 1 2 3 4 5 6 7 8 9 10; do kill -0 "$(cat compiler)" 2>/dev/null || break; sleep 0.1; done
  if kill -0 "$(cat compiler)" 2>/dev/null; then exit 1; fi
  cmd_plan | grep -qx reuse=true
  rm published
  ensure_builder() { echo down >"$1"; }
  [[ $(race_builder "$GITHUB_SHA" sleep 0.3) == builder=down ]]
  if race_builder "$GITHUB_SHA" false >/dev/null; then exit 1; fi
  # One that published nothing for long is stuck only when it does nothing.
  ensure_builder() { echo running >"$1"; }
  unstick_builder() { echo busy; }
  [[ -z $(STUCK_AFTER=-1 race_builder "$GITHUB_SHA" sleep 0.3) ]]
  unstick_builder() { echo stuck; }
  [[ $(STUCK_AFTER=-1 race_builder "$GITHUB_SHA" sleep 0.3) == builder=stuck ]]
)
# The builder's VM, against a controller that answers $fleet and writes down what it's asked to do.
(
  mkdir bin
  printf '#!/bin/sh\necho mk_fixture\n' >bin/aws
  cat >bin/curl <<'CURL'
#!/usr/bin/env bash
for a; do case $a in https://*) path=${a#https://machines.example.org} ;; esac; done
case $path in
  *role=*) cat "$fleet" ;;
  */stop | */start) echo "${path##*/}" >>"$calls"; [[ ! -f $fleet.then ]] || mv "$fleet.then" "$fleet"; echo '{}' ;;
  /m_*) jq --arg id "${path#/}" '.machines[] | select(.id == $id)' "$fleet" ;;
  *) echo make >>"$calls"; echo '{"id":"m_new"}' ;;
esac
CURL
  chmod +x bin/aws bin/curl
  export PATH="$PWD/bin:$PATH" MACHINES_API=https://machines.example.org LOOK_PAUSE=0 START_WAIT=1 fleet=$PWD/fleet calls=$PWD/calls
  ask() { : >calls; echo "{\"machines\":[$2]}" >fleet; [[ -z ${3:-} ]] || echo "{\"machines\":[$3]}" >fleet.then; got=$(bash "$PROVISION" "$1" 2>/dev/null) || true; }
  ask unstick '{"id":"m_a","state":"running","desired":"running","usage":{"cpu_ms":40074}}'
  [[ $got == busy && ! -s calls ]]
  ask unstick '{"id":"m_a","state":"running","desired":"running","usage":{"cpu_ms":205}}'
  [[ $got == stuck && $(cat calls) == stop ]]
  # Waiting for a host with room: it's started once, and no other machine is made for it.
  waits='{"id":"m_a","state":"stopped","desired":"running","error":{"code":"no_capacity"},"created_at":"2026-01-01T00:00:00Z"}'
  ask ensure '{"id":"m_a","state":"stopped","desired":"stopped","created_at":"2026-01-01T00:00:00Z"}' "$waits"
  [[ $got == started && $(cat calls) == start ]]
  ask ensure "$waits"
  [[ $got == running && ! -s calls ]]
)
# An export BuildKit never answers is stopped and asked again.
(
  bounded() { shift 2; "$@"; }
  docker() { cat >>exports; [[ $(wc -l <exports) -gt 1 ]]; }
  export_image fixture image "$ROOT/export" "FROM fixture"
  [[ $(wc -l <exports) -eq 2 ]]
  docker() { cat >/dev/null; return 124; }
  if export_image fixture image "$ROOT/export" "FROM fixture"; then exit 1; fi
)
# What one registry refuses is taken from the other, under the same digest. A push that breaks off is tried
# again, three times in all. No other failure is.
(
  BASES_PAUSE=0
  docker() {
    echo "$*" >>builds
    case "$refuses" in
      nobody) ;;
      aws) [[ $* == *docker.io/library/* ]] || { echo "429 Too Many Requests - Server message: toomanyrequests: Data limit exceeded" >&2; return 1; } ;;
      both) echo "toomanyrequests: Rate exceeded" >&2; return 1 ;;
      broken) echo "a RUN that fails: failed to push" >&2; return 7 ;;
      push*) [[ $(wc -l <builds) -le ${refuses#push} ]] || return 0
        echo "ERROR: failed to build: failed to solve: failed to push $CACHE:x: unknown: The upload with id 'e7' does not exist" >&2; return 1 ;;
      taken) echo "ERROR: failed to build: failed to solve: failed to push $REPO:x: the tag exists and the repository is immutable" >&2; return 1 ;;
    esac
  }
  digests() { grep -o 'sha256:[0-9a-f]*' <<<"$1" | sort; }
  refuses=nobody
  build_image one 2>/dev/null
  [[ $(cat builds) == "buildx build one" ]]
  rm builds
  refuses=aws
  build_image two 2>/dev/null
  [[ $(wc -l <builds) -eq 2 ]]
  pinned=$(sed -n 's/^ARG [A-Z]*_IMAGE=//p' "$BASES_DOCKERFILE")
  [[ $(wc -l <<<"$pinned") -eq 3 && $(digests "$(tail -1 builds)") == "$(digests "$pinned")" ]]
  # The next build begins with the one that gave them.
  build_image three 2>/dev/null
  [[ $(wc -l <builds) -eq 3 ]]
  rm builds
  refuses=both
  if build_image four 2>/dev/null; then exit 1; fi
  [[ $(wc -l <builds) -eq 4 ]]
  rm builds
  refuses=broken rc=0
  build_image five 2>/dev/null || rc=$?
  [[ $rc -eq 7 && $(wc -l <builds) -eq 1 ]]
  rm builds
  refuses=push2
  build_image six 2>/dev/null
  [[ $(wc -l <builds) -eq 3 && $(sort -u builds | wc -l) -eq 1 ]]
  rm builds
  for refuses in push9:3 taken:1; do
    tries=${refuses#*:} refuses=${refuses%:*}
    if build_image seven 2>/dev/null; then exit 1; fi
    [[ $(wc -l <builds) -eq $tries ]]
    rm builds
  done
)
# A push that never ends is stopped and made again.
(
  mkdir stubs
  cat >stubs/docker <<'STUB'
#!/bin/sh
echo "$*" >>"$BUILDS"
[ "$(wc -l <"$BUILDS")" -gt 1 ] || exec sleep 60
STUB
  chmod +x stubs/docker
  export PATH=$ROOT/stubs:$PATH BUILDS=$ROOT/builds
  BUILD_SECONDS=1 build_image eight 2>/dev/null
  [[ $(cat builds) == $'buildx build eight\nbuildx build eight' ]]
  rm -r stubs builds
)
# So is a sign-in to the registry.
(
  eval "$(sed -n '/^ecr_login() {$/,/^}$/p' "$DEPLOY")"
  aws() { echo password; }
  sleep() { :; }
  bounded() { cat >/dev/null; echo "$4" >>logins; [[ $(wc -l <logins) -ge $answers ]]; }
  answers=3
  ecr_login
  answers=9
  : >logins
  if ecr_login; then exit 1; fi
  [[ $(wc -l <logins) -eq 3 ]]
  rm logins
)
# The same for an image that is pulled ahead, which has to be used by the name it came by.
(
  mkdir stubs
  cat >stubs/docker <<'STUB'
#!/bin/sh
echo "$3" >>"$PULLS"
case "$3" in "$REFUSED"*) echo "toomanyrequests: Data limit exceeded" >&2; exit 1 ;; esac
STUB
  printf '#!/bin/sh\n' >stubs/sleep
  chmod +x stubs/docker stubs/sleep
  export PATH=$ROOT/stubs:$PATH PULLS=$ROOT/pulls REFUSED
  at=@sha256:$(printf '%064d' 1)
  REFUSED=public.ecr.aws/
  [[ $("$PULL" "public.ecr.aws/vend/moby/buildkit:x$at" 2>/dev/null) == "docker.io/moby/buildkit:x$at" ]]
  [[ $("$PULL" "public.ecr.aws/docker/library/debian:x$at" 2>/dev/null) == "docker.io/library/debian:x$at" ]]
  REFUSED=docker.io/
  [[ $("$PULL" "docker.io/library/debian:x$at" 2>/dev/null) == "public.ecr.aws/docker/library/debian:x$at" ]]
  [[ $(wc -l <pulls) -eq 6 ]]
  # Without a digest another registry's image may be another one.
  if "$PULL" docker.io/library/debian:x 2>/dev/null; then exit 1; fi
  if grep -q '^public.ecr.aws/docker/library/debian:x$' pulls; then exit 1; fi
  rm -r stubs pulls
)
saved=none
plan=$(cmd_plan)
grep -qx build=true <<<"$plan"
saved=$(sed -n 's/^key=//p' <<<"$plan")
[[ $saved =~ ^[0-9a-f]{64}$ ]]
echo edit >apps/dashboard/server.mjs
commit
plan=$(cmd_plan)
grep -qx build=false <<<"$plan"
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
    [[ -z ${FAIL:-} || $* != *"--target $FAIL "* ]]
  }
  bounded() { [[ $3 != docker ]] || echo "$1" >>limits; shift 2; "$@"; }
  ensure_push_release() { return 1; }
  ensure_assets() { [[ ${FAIL:-} != assets ]]; }
  cmd_push "$GITHUB_SHA"
  grep -Fq "ROLLD_STAGE=$REPO@$FLEET_ROLLD" builds
  grep -Fq "FETCH_STAGE=$REPO@$FLEET_FETCH" builds
  grep -q -- '--target dashboard-assets' builds
  [[ $(cat limits) == $'600\n150\n150' ]]
  # The assets of this build would be missing from the next images.
  if (FAIL=dashboard-assets; cmd_push "$GITHUB_SHA"); then exit 1; fi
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
  # A late VM can win both immutable tags while the hosted push is running.
  (
    image_exists() { [[ -f published && ( $1 == "$GITHUB_SHA" || $1 == "fetch-$GITHUB_SHA" ) ]]; }
    docker() {
      [[ $2 == inspect || $* == *"--target dashboard-assets"* ]] && return 0
      touch published
      return 1
    }
    cmd_push "$GITHUB_SHA"
    [[ -f published ]]
  )
  for FAIL in fetch assets; do
    : >builds
    if (cmd_push "$GITHUB_SHA"); then exit 1; fi
    if grep -q -- '--target dashboard-assets' builds; then exit 1; fi
  done
  rm builds limits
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
    if [[ $3 == aws ]]; then shift 2; "$@"; return; fi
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
# Slow minutes from before the switch aren't the release's; three of its own are, and any other
# alarm is at once.
(
  breaches() { echo "  $ALARMS (GreaterThanThreshold 2000.0): $minutes breaching minute(s)"; }
  minutes=2
  [[ -z $(own_alarms "$STACK-latency" 0) ]]
  [[ $(own_alarms "$STACK-latency $STACK-errors" 0) == "$STACK-errors" ]]
  minutes=3
  [[ $(own_alarms "$STACK-latency" 0) == "$STACK-latency" ]]
  breaches() { return 1; }
  if own_alarms "$STACK-latency" 0; then exit 1; fi
  # In the minute of the switch there's nothing to ask yet; another alarm still counts.
  [[ $(own_alarms "$STACK-latency $STACK-errors" $(( $(date -u +%s) + 60 ))) == "$STACK-errors" ]]
)
# `diagnose` names the slow routes, the most time spent first; a log it can't read fails nothing.
(
  NODE_LOGS=fixture
  aws() {
    [[ $* == *'$.Latency > 2000'* ]]
    jq -nc '{events: [
      {route: "/v1/code/a", Latency: 2100.5, status: 200}, {route: "/v1/code/b", Latency: 30000.1, status: 504},
      {route: "/v1/code/a", Latency: 4000, status: 200}, "a plain line"
    ] | map({message: (if type == "string" then . else . + {timestamp: "2026-12-25T23:53:58.1Z", target: "access", method: "GET", product: "code"} | tojson end)})}'
  }
  slow_routes 0 >slow
  [[ $(wc -l <slow) -eq 2 ]]
  sed -n 1p slow | grep -qF 'code: GET /v1/code/b: 1 slow, middle 30000 ms, worst 30000 ms (504 x1), slowest at 23:53 30000'
  sed -n 2p slow | grep -qF 'code: GET /v1/code/a: 2 slow, middle 4000 ms, worst 4000 ms (200 x2), slowest at 23:53 4000, 23:53 2100'
  aws() { return 1; }
  slow_routes 0 | grep -qF "can't read"
)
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
# A deploy ships a newer main commit's image when its own has none (it includes it).
(
  first=$GITHUB_SHA
  git remote add origin "$ROOT"
  echo newer >newer.txt
  commit
  later=$GITHUB_SHA
  git update-ref refs/heads/main "$later"
  image_exists() { return 1; }
  aws() { [[ $* == *"batch-get-image"*"imageTag=$later"* ]] && printf '%s\n' "$later"; }
  [[ $(builder_image "$first") == "tag=$later" ]]
  aws() { return 1; }
  if builder_image "$first" >/dev/null; then exit 1; fi
)
echo "deploy checks passed"
