#!/usr/bin/env bash
# Builds, ships and rolls back the roll cloud fleet (deploy/cloud/README.md). The deploy workflow
# (.github/workflows/deploy.yml) runs it; so can you, with AWS credentials for the stack.
#
#   deploy.sh plan            CI only: look up both linked binaries before installing build tools
#   deploy.sh build           build rolld and roll-fetch here (an arm64 Linux host), with the
#                             compiler cache in the stack's build cache bucket, for `push`
#   deploy.sh push [tag]      build the image for linux/arm64 and push it to ECR (default tag:
#                             the commit; skipped if it's there already, and a commit that changed
#                             nothing the image is built from gets the last image that did), then
#                             its dashboard assets to the bucket
#   deploy.sh unchanged [tag] exit 0 when the fleet already runs tag's image: nothing to deploy
#   deploy.sh deploy [tag]    a swap when it can (deploy/cloud/README.md, "Swaps"): every node
#                             starts the new build beside the old one, held, then the nodes
#                             switch one at a time, and the alarms are watched for WATCH_SECONDS;
#                             any failure or alarm swaps back, node by node. Else (another base, a
#                             stack from before swaps, too little memory) it replaces the tasks:
#                             canary (one node of the new version) → bake → replace the fleet one
#                             node at a time → canary to 0, any failure putting the previous
#                             revision back. The image's dashboard assets are in the bucket first.
#   deploy.sh rollback [td]   put back what the last deploy replaced (the build the nodes served,
#                             or the revision; or the task definition ARN given; with neither,
#                             only a record a deploy left half-done), canary to 0
#   deploy.sh current         the image tag of the fleet's tasks (pass it as ImageTag to stack
#                             updates; the build they serve may be a newer one, swapped in)
#   deploy.sh status          what's live (commit, since when, what the API says, what each node
#                             serves), services, deployments, alarms and an open deploy-failure issue
#   deploy.sh diagnose [hours]  read only: each deploy alarm's state and reason, the minutes its
#                             metric breached in the last hours (default 24, at most 360), the
#                             services' recent events and the stopped nodes' reasons
#
# Settings: ROLL_CLOUD_STACK (roll-cloud), AWS_REGION (us-east-1), BAKE_SECONDS (600),
# ALARM_WAIT (3600: how long a deploy waits for alarms in ALARM, instances without a node, or
# nodes still starting, to clear), SETTLE_SECONDS (1200: how long the canary may take to settle before its bake on a
# stack from before #1337; SETTLE_FLOOR, 480, the least), ROLL_DEPLOY_STATE (where the previous
# revision is kept for `rollback`), CARGO_BUILD_JOBS. Swaps: SWAP (auto; never replaces tasks
# every time), WATCH_SECONDS (300: the alarms watched after a swap), STAGE_TIMEOUT (600: for every
# node to have the new build ready), FLIP_GAP (5 s between nodes), NODE_SWAP_TIMEOUT (150: for one
# node to switch), SWAP_TIMEOUT (300: for the whole fleet), ROLLBACK_GAP (2), ROLLBACK_STAGE_TIMEOUT
# (60: for the build before to be ready again; past it, each node switches back once it's ready),
# TASK_MISMATCH_GRACE (30: a node whose reports never name its task is replaced, not swapped).
set -euo pipefail

STACK=${ROLL_CLOUD_STACK:-roll-cloud}
export AWS_REGION=${AWS_REGION:-us-east-1}
export AWS_PAGER=""
BAKE_SECONDS=${BAKE_SECONDS:-600}
STATE=${ROLL_DEPLOY_STATE:-${RUNNER_TEMP:-${XDG_STATE_HOME:-$HOME/.local/state}}/roll-cloud-deploy-$STACK}
# Polling: a step that doesn't finish in time fails the deploy (and rolls it back).
POLL=${POLL:-15}
CANARY_TIMEOUT=${CANARY_TIMEOUT:-1500}
NODE_TIMEOUT=${NODE_TIMEOUT:-900}
ALARM_WAIT=${ALARM_WAIT:-3600}
SETTLE_SECONDS=${SETTLE_SECONDS:-1200}
SETTLE_FLOOR=${SETTLE_FLOOR:-480}
WATCH_SECONDS=${WATCH_SECONDS:-300}
STAGE_TIMEOUT=${STAGE_TIMEOUT:-600}
SWAP_TIMEOUT=${SWAP_TIMEOUT:-300}

log() { printf '%s deploy: %s\n' "$(date -u +%H:%M:%S)" "$*" >&2; }
die() { log "error: $*"; exit 1; }

# Runs a command (args after $2) for at most $1 seconds, then fails it with status 124 and says so,
# naming it by $2. For calls to the registry, BuildKit and S3 that can stop answering: one did after
# ea4ccfec4's fetch image was pushed (2026-12-10, 18:04 UTC) and held the build until the step's
# 75-minute limit, with nothing in the log. GNU timeout (gtimeout on macOS); without it, unbounded.
bounded() {
  local secs=$1 what=$2 t rc=0
  shift 2
  t=$(command -v timeout || command -v gtimeout || true)
  [ -n "$t" ] || { "$@"; return; }
  "$t" -k 30 "$secs" "$@" || rc=$?
  (( rc != 124 && rc != 137 )) || log "$what: no answer in ${secs}s, stopped"
  return "$rc"
}

# The same, once more when it fails.
again() {
  bounded "$@" && return 0
  log "$2: once more"
  bounded "$@"
}

# An export of the fleet image's files takes under a minute; now and then BuildKit never answers
# (2 of 10 deploys, 2026-12-21), and the same command right after does. The files are what Dockerfile $4 names.
export_image() {
  local what=$1 image=$2 dest=$3 dockerfile=$4 n
  for n in 1 2; do
    rm -rf "$dest"
    bounded 150 "$what: exporting $REPO:$image" docker buildx build "${BUILDER[@]}" --quiet --platform linux/arm64 \
      --output "type=local,dest=$dest" - >/dev/null <<<"$dockerfile" && return 0
    (( n == 2 )) || log "$what: exporting again"
  done
  return 1
}

# ── the stack's outputs ──
outputs() {
  [ -n "${CLUSTER:-}" ] && return 0
  local json
  json=$(aws cloudformation describe-stacks --stack-name "$STACK" --query 'Stacks[0].Outputs' --output json)
  out() { jq -r --arg k "$1" '.[] | select(.OutputKey == $k) | .OutputValue' <<<"$json"; }
  CLUSTER=$(out ClusterName)
  SERVICE=$(out NodeServiceName)
  CANARY=$(out CanaryServiceName)
  REPO=$(out RepositoryUri)
  CACHE=$(out CacheRepositoryUri)
  ALARMS=$(out DeployAlarms)
  SUPPLIED=$(out SuppliedSecrets)
  NODE_LOGS=$(out NodeLogGroup)
  BUCKET=$(out DataBucket)
  BUILD_CACHE=$(out BuildCacheBucket)
  [ -n "$CLUSTER" ] && [ -n "$REPO" ] || die "stack $STACK has no outputs (is it created?)"
}

service() { aws ecs describe-services --cluster "$CLUSTER" --services "$1" --query 'services[0]' --output json; }
task_def_of() { service "$1" | jq -r '.taskDefinition'; }
image_of() {
  aws ecs describe-task-definition --task-definition "$1" --output json |
    jq -r '.taskDefinition.containerDefinitions[] | select(.name == "rolld") | .image'
}
default_tag() { git rev-parse HEAD 2>/dev/null || die "no tag given and not in a git checkout"; }
image_exists() { aws ecr describe-images --repository-name "${REPO#*/}" --image-ids "imageTag=$1" >/dev/null 2>&1; }
ecr_login() {
  local n
  for n in 1 2 3; do
    aws ecr get-login-password | bounded 60 "signing in to ECR" docker login --username AWS --password-stdin "${REPO%%/*}" >/dev/null && return 0
    (( n == 3 )) || sleep $(( n * 5 ))
  done
  return 1
}
# shellcheck source=deploy/cloud/bases.sh
source "$(dirname "${BASH_SOURCE[0]}")/bases.sh"
# The buildx builder: `push` sets one with registry caches; elsewhere the default one does.
BUILDER=()

# ── the dashboard's assets in the bucket ──
# While a deploy rolls (the canary's bake too), a page of the new build reaches nodes still on the
# old one, which have never seen its chunks: they fetch them from s3://<bucket>/dashboard/assets/
# (apps/dashboard/assets.mjs). So every build's own assets are there before anything rolls, with
# dashboard/builds/<tag> listing them, written last. The bucket forgets both after 30 days.
ASSETS_PREFIX=dashboard/assets/
BUILDS_PREFIX=dashboard/builds/
# A list older than this is uploaded again, so nothing it names expires before it does.
ASSETS_FRESH_DAYS=25

# Whether the dashboards of task definition $1 read the bucket (ROLL_DASHBOARD_ASSETS_BUCKET): a
# stack from before that gives deploys no right to write there either.
assets_wanted() {
  aws ecs describe-task-definition --task-definition "$1" --output json |
    jq -e '[.taskDefinition.containerDefinitions[] | select(.name == "dashboard") | .environment[]? | select(.name == "ROLL_DASHBOARD_ASSETS_BUCKET")] | length > 0' >/dev/null
}

# Image $1's own dashboard assets (the image lists them in /opt/roll/dashboard/builds/<build>)
# to the bucket, then their list. Read from the image in ECR: exactly what its nodes serve.
upload_assets() {
  local image=$1 tag=$2 tmp name n=0 files=()
  tmp=$(mktemp -d)
  export_image "$tag's dashboard assets" "$image" "$tmp/image" "$(printf '%s\n' "FROM $REPO:$image AS image" 'FROM scratch' \
    'COPY --from=image /opt/roll/dashboard/dist/client/assets /assets' \
    'COPY --from=image /opt/roll/dashboard/builds /builds')" || return 1
  mkdir -p "$tmp/own"
  if [ -s "$tmp/image/builds/$tag" ]; then
    while IFS= read -r name; do
      [ -n "$name" ] || continue
      [[ $name != */* && -f $tmp/image/assets/$name ]] || die "bad dashboard asset $name"
      files+=("$tmp/image/assets/$name")
      n=$(( n + 1 ))
      if (( ${#files[@]} == 256 )); then
        mv "${files[@]}" "$tmp/own/"
        files=()
      fi
    done <"$tmp/image/builds/$tag"
    if (( ${#files[@]} )); then mv "${files[@]}" "$tmp/own/"; fi
  else
    log "$tag lists no assets of its own: uploading every one it carries"
    mv "$tmp/image/assets/"* "$tmp/own/"
    n=$(find "$tmp/own" -type f | wc -l)
  fi
  (( n > 0 )) || die "$REPO:$tag carries no dashboard assets"
  again 300 "uploading $tag's dashboard assets" aws s3 cp --recursive --only-show-errors "$tmp/own" "s3://$BUCKET/$ASSETS_PREFIX" || return 1
  (cd "$tmp/own" && ls) >"$tmp/list"
  again 60 "listing $tag's dashboard assets" aws s3 cp --only-show-errors "$tmp/list" "s3://$BUCKET/$BUILDS_PREFIX$tag" || return 1
  rm -rf "$tmp"
  log "uploaded $n dashboard assets of $tag to s3://$BUCKET/$ASSETS_PREFIX"
}

# Makes sure image tag $1's dashboard assets are in the bucket, if the dashboards of task
# definition $2 (the fleet's) read it. Nothing to do when its list is there and fresh.
ensure_assets() {
  # A newer commit can tag an older image. Its assets and freshness marker
  # are keyed by the original build even if only the alias is still in ECR.
  local image=$1 td=$2 tag=${3:-$1} head age
  if ! assets_wanted "$td"; then
    log "the fleet's dashboards don't read assets from the bucket (a stack from before it): not uploading $tag's"
    return 0
  fi
  if head=$(aws s3api head-object --bucket "$BUCKET" --key "$BUILDS_PREFIX$tag" --output json 2>/dev/null); then
    age=$(jq -r '(now - (.LastModified | sub("\\.[0-9]+"; "") | sub("[+-][0-9]{2}:[0-9]{2}$"; "Z") | fromdateiso8601)) / 86400 | floor' <<<"$head" 2>/dev/null) || age=$ASSETS_FRESH_DAYS
    if (( age < ASSETS_FRESH_DAYS )); then
      log "$tag's dashboard assets are in the bucket"
      return 0
    fi
  fi
  [ "${4:-}" = logged-in ] || ecr_login
  upload_assets "$image" "$tag"
}

# ── swaps (deploy/cloud/README.md, "Swaps") ──
# On a stack whose nodes run under `rolld supervise` (the task definition sets ROLL_SWAP_SOURCE),
# a deploy keeps the tasks: every node starts the new build beside the one serving, held, on the
# same sockets; then the nodes switch to it one at a time. fleet/release.json says what the fleet
# runs (supervise.rs, `Desired`): {"image": <the tasks' image's build>, "serve": <build>,
# "next": <build every node starts beside>, "nodes": {<node>[/<component>]: <the build it serves
# instead>}, "back": <a rollback's>, "before": <the slow path's: what the image before serves>,
# "id": <new with every write>}, read by the supervisors of that image only. Each node reports to
# fleet/nodes/<instance>/<component>.json, saying which record (`id`) it answers. A build is the
# commit its image was built from (its ROLL_COMMIT: `push` gives an image a later commit's tag too
# when that commit changed nothing it's built from). A build's files are in releases/<build>/,
# taken from its image in ECR and checked by every node against the manifest, written last. Only
# the deploy role writes either (the bucket's policy).
RELEASES_PREFIX=releases/
RECORD_KEY=fleet/release.json
# Between one node's switch and the next's (seconds), and how long each may take (a node switches
# once its old processes have handed their leases over: up to ROLL_DRAIN_TIMEOUT, 90 s).
FLIP_GAP=${FLIP_GAP:-5}
NODE_SWAP_TIMEOUT=${NODE_SWAP_TIMEOUT:-150}
# A rollback: the build before starts beside the new one on every node (from disk), then the
# nodes switch back one at a time, ROLLBACK_GAP apart; past ROLLBACK_STAGE_TIMEOUT, all at once.
ROLLBACK_GAP=${ROLLBACK_GAP:-2}
ROLLBACK_STAGE_TIMEOUT=${ROLLBACK_STAGE_TIMEOUT:-60}
# The id of the record last written (`put_record`): reports answering an older one don't count.
RECORD_ID=

sha256() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }
tag_of() { local image; image=$(image_of "$1"); echo "${image##*:}"; }

# Image tag $1's environment (its config's Env, as JSON).
image_env() {
  local out
  out=$(bounded 120 "inspecting $REPO:$1" docker buildx imagetools inspect "$REPO:$1" --format '{{json .Image}}' 2>/dev/null) ||
    { ecr_login && out=$(bounded 120 "inspecting $REPO:$1" docker buildx imagetools inspect "$REPO:$1" --format '{{json .Image}}'); } || return 1
  jq -c '(if .config then . else (.["linux/arm64"] // (to_entries[0].value)) end).config.Env // []' <<<"$out"
}

# The build image tag $1 carries: the commit it was built from (ROLL_COMMIT), what its supervisor
# reports and the record names.
build_of() {
  local env commit
  env=$(image_env "$1") || die "can't read $REPO:$1's environment"
  commit=$(jq -r 'map(select(startswith("ROLL_COMMIT=")))[0] // "" | sub("^ROLL_COMMIT="; "")' <<<"$env")
  echo "${commit:-$1}"
}

# The build of task definition $1's image.
td_build() { build_of "$(tag_of "$1")"; }

# Whether task definition $1's two containers run under the supervisor.
has_supervisors() {
  jq -e '[.taskDefinition.containerDefinitions[] | select(.name == "rolld" or .name == "dashboard")
    | select([.environment[]?.name] | index("ROLL_SWAP_SOURCE"))] | length == 2' >/dev/null
}

swaps_on() {
  aws ecs describe-task-definition --task-definition "$1" --output json | has_supervisors
}

# The record (fleet/release.json), or nothing.
record() { aws s3 cp --only-show-errors "s3://$BUCKET/$RECORD_KEY" - 2>/dev/null || true; }

# Writes record $1 (JSON) with a new id, kept in RECORD_ID.
put_record() {
  local id
  id="$(date -u +%s)-$RANDOM$RANDOM"
  jq -c --arg id "$id" '. + {id: $id}' <<<"$1" |
    aws s3 cp --only-show-errors --content-type application/json - "s3://$BUCKET/$RECORD_KEY" || return 1
  RECORD_ID=$id
}

# Writes the record: image $1 serves $2, with $3 (if given) started beside it on every node.
write_record() {
  put_record "$(jq -nc --arg image "$1" --arg serve "$2" --arg next "${3:-}" \
    '{image: $image, serve: $serve} + (if $next == "" then {} else {next: $next} end)')"
}

# What record $1 has image (build) $2 serve: its own `serve`, the slow path's `before`, or the
# image's own build.
serve_in() {
  jq -r --arg image "$2" 'if .image == $image then .serve elif .before.image == $image then .before.serve else $image end' <<<"${1:-null}" 2>/dev/null || echo "$2"
}

# The build the nodes of task definition $1 serve (or, mid-deploy, served before it).
serving_of() { serve_in "$(record)" "$(td_build "$1")"; }

# Image tag $1's build as a release (printing its manifest, whose `tag` is the build): rolld and the dashboard as the image
# has them, their sha256s, the swap protocol rolld speaks (none: a build from before swaps, never
# swapped to), and its base: what the image gives them that a swap doesn't change (OS packages,
# node, the entrypoint, the health check, the environment). Two builds on different bases never
# swap: deploy replaces the tasks. Every step checks itself: callers test it (`|| …`), which
# turns off `set -e` inside.
# If preflight already resolved this immutable image's build, look up its
# manifest directly. Only an export needs to inspect the image again.
ensure_release() {
  local image=$1 tag=${2:-} tmp manifest protocol env='' made base
  if [ -z "$tag" ]; then
    env=$(image_env "$image") || return 1
    tag=$(jq -r 'map(select(startswith("ROLL_COMMIT=")))[0] // "" | sub("^ROLL_COMMIT="; "")' <<<"$env")
    tag=${tag:-$image}
  fi
  if manifest=$(aws s3 cp --only-show-errors "s3://$BUCKET/$RELEASES_PREFIX$tag/manifest.json" - 2>/dev/null) && [ -n "$manifest" ]; then
    jq -e --arg tag "$tag" '.tag == $tag' <<<"$manifest" >/dev/null || return 1
    printf '%s\n' "$manifest"
    return 0
  fi
  [ -n "$env" ] || env=$(image_env "$image") || return 1
  tmp=$(mktemp -d)
  export_image "release of $tag" "$image" "$tmp/image" "$(printf '%s\n' "FROM $REPO:$image AS image" 'FROM scratch' \
    'COPY --from=image /usr/local/bin/rolld /usr/local/bin/roll-cloud-entrypoint /usr/local/bin/roll-health /usr/local/bin/node /bin/' \
    'COPY --from=image /var/lib/dpkg/status /etc/roll/rds-global-bundle.pem /base/' \
    'COPY --from=image /opt/roll/dashboard /dashboard')" || return 1
  [ -s "$tmp/image/bin/rolld" ] && [ -s "$tmp/image/dashboard/server.mjs" ] || return 1
  protocol=$(LC_ALL=C grep -aoE 'roll-swap-protocol-[0-9]+' "$tmp/image/bin/rolld" | head -n1 || true)
  made=$(jq -r 'map(select(startswith("ROLL_COMMITTED_AT=")))[0] // "" | sub("^ROLL_COMMITTED_AT="; "")' <<<"$env")
  base=$({
    jq -c 'map(select(startswith("ROLL_COMMIT=") or startswith("ROLL_COMMITTED_AT=") | not)) | sort' <<<"$env"
    cd "$tmp/image" && sha256 bin/roll-cloud-entrypoint bin/roll-health bin/node base/status base/rds-global-bundle.pem
  } | sha256 | cut -d' ' -f1) || return 1
  COPYFILE_DISABLE=1 tar -czf "$tmp/dashboard.tar.gz" -C "$tmp/image/dashboard" . || return 1
  mv "$tmp/image/bin/rolld" "$tmp/rolld" || return 1
  manifest=$(jq -nc --arg tag "$tag" --arg made "$made" --arg protocol "$protocol" --arg base "$base" \
    --arg rolld "$(sha256 "$tmp/rolld" | cut -d' ' -f1)" --arg dashboard "$(sha256 "$tmp/dashboard.tar.gz" | cut -d' ' -f1)" \
    '{tag: $tag, committed_at: $made, protocol: $protocol, base: $base, files: {rolld: $rolld, "dashboard.tar.gz": $dashboard}}') || return 1
  if [ -n "$protocol" ]; then
    local upload rc=0
    bounded 600 "release of $tag: uploading rolld" aws s3 cp --only-show-errors "$tmp/rolld" "s3://$BUCKET/$RELEASES_PREFIX$tag/rolld" &
    upload=$!
    bounded 600 "release of $tag: uploading dashboard.tar.gz" aws s3 cp --only-show-errors "$tmp/dashboard.tar.gz" "s3://$BUCKET/$RELEASES_PREFIX$tag/dashboard.tar.gz" || rc=1
    wait "$upload" || rc=1
    (( rc == 0 )) || return 1
  fi
  printf '%s' "$manifest" | bounded 120 "release of $tag: its manifest" aws s3 cp --only-show-errors --content-type application/json - "s3://$BUCKET/$RELEASES_PREFIX$tag/manifest.json" || return 1
  rm -rf "$tmp"
  log "release $tag in s3://$BUCKET/$RELEASES_PREFIX$tag/ (protocol ${protocol:-none})"
  printf '%s\n' "$manifest"
}

# The last few releases stay (a rollback's, a new node's), and the ones the record names.
prune_releases() {
  local keep rec tags tag
  rec=$(record)
  [ -n "$rec" ] || rec='{}'
  keep=" $(jq -r '[.serve, .next, .image, .before.serve, (.nodes // {} | .[])] | map(select(. != null)) | join(" ")' <<<"$rec") "
  tags=$(aws s3api list-objects-v2 --bucket "$BUCKET" --prefix "$RELEASES_PREFIX" --output json |
    jq -r '[.Contents[]? | select(.Key | endswith("/manifest.json"))] | sort_by(.LastModified) | reverse | .[5:][] | .Key | split("/")[1]')
  for tag in $tags; do
    [[ "$keep" == *" $tag "* ]] && continue
    aws s3 rm --only-show-errors --recursive "s3://$BUCKET/$RELEASES_PREFIX$tag/" || log "couldn't delete release $tag"
  done
}

# ── the images the fleet needs ──
# A swap serves another build on the tasks' image, so their task definition can name an image
# older than the last 30 the repository keeps (its lifecycle policy): a node that ECS replaces
# (Spot, a failed instance, scaling out) or a rollback would then have nothing to pull. Each image
# the fleet may need carries a live-<tag> tag, which the policy's second rule never expires: the
# tasks' image and the one a rollback goes back to, each with its fetch image, and the stack's
# fetch image (isolated tasks' templates name fetch-<ImageTag>). Any other image's live- tag goes (only the tag).
LIVE=live-

stack_image_tag() {
  aws cloudformation describe-stacks --stack-name "$STACK" --query "Stacks[0].Parameters[?ParameterKey=='ImageTag'].ParameterValue | [0]" --output text
}

# Tags live-<tag> onto the images of task definitions $@, theirs and the stack's fetch images, and takes
# it off every other one. Fails (status 1) when it can't.
protect_images() {
  local keep=() td t it tags
  for td in "$@"; do
    [ -n "$td" ] || continue
    t=$(tag_of "$td")
    keep+=("$t")
    # A stack update passes this tag as ImageTag, and the isolated tasks' templates then name it.
    ! image_exists "fetch-$t" || keep+=("fetch-$t")
  done
  it=$(stack_image_tag) && [ -n "$it" ] && [ "$it" != None ] && image_exists "fetch-$it" && keep+=("fetch-$it")
  for t in "${keep[@]}"; do
    image_exists "$LIVE$t" || tag_image "$t" "$LIVE$t" || return 1
  done
  tags=$(aws ecr describe-images --repository-name "${REPO#*/}" --filter tagStatus=TAGGED --query 'imageDetails[].imageTags[]' --output text | tr '\t' '\n' | grep "^$LIVE" || true)
  for t in $tags; do
    [[ " ${keep[*]} " == *" ${t#"$LIVE"} "* ]] && continue
    aws ecr batch-delete-image --repository-name "${REPO#*/}" --image-ids "imageTag=$t" >/dev/null || return 1
  done
}

# Why task definition $1's image may expire under the lifecycle policy (printed), or nothing
# (status 1): it's protected (its live- tag, a policy that keeps those), or among the last 25.
image_expiring() {
  local tag=$1 policy pushed newer
  policy=$(aws ecr get-lifecycle-policy --repository-name "${REPO#*/}" --query lifecyclePolicyText --output text 2>/dev/null || true)
  if [[ "$policy" == *"\"$LIVE\""* ]] && image_exists "$LIVE$tag"; then
    return 1
  fi
  pushed=$(aws ecr describe-images --repository-name "${REPO#*/}" --image-ids "imageTag=$tag" --query 'imageDetails[0].imagePushedAt' --output text) || { echo "can't read when $tag was pushed"; return 0; }
  newer=$(aws ecr describe-images --repository-name "${REPO#*/}" --output json |
    jq --arg p "$pushed" '[.imageDetails[] | select((.imagePushedAt | tostring) > $p)] | length')
  (( newer < 25 )) && return 1
  echo "the tasks' image ($tag) has $newer newer images: the lifecycle policy expires it past 30, and nothing keeps it (a stack from before live- tags)"
}

# ── scaling, held still during a swap ──
# Both processes of a node for the moment of a swap (memory, database connections), and the watch
# counts nodes: no node is added or taken away from the swap's start to the watch's end.
SCALING_HELD=0
hold_scaling() {
  local on=$1 try
  # "ConcurrentUpdateException: You already have a pending update": an update a moment before
  # (bfc2822aa's rollback, 2026-12-12) is still applying. Three tries, 5 s apart.
  for try in 1 2 3; do
    if aws application-autoscaling register-scalable-target --service-namespace ecs --scalable-dimension ecs:service:DesiredCount \
      --resource-id "service/$CLUSTER/$SERVICE" \
      --suspended-state "DynamicScalingInSuspended=$on,DynamicScalingOutSuspended=$on,ScheduledScalingSuspended=$on" >/dev/null; then
      if [ "$on" = true ]; then SCALING_HELD=1; else SCALING_HELD=0; fi
      return 0
    fi
    (( try < 3 )) && sleep 5
  done
  return 1
}

scaling_held() {
  aws application-autoscaling describe-scalable-targets --service-namespace ecs --resource-ids "service/$CLUSTER/$SERVICE" \
    --query 'ScalableTargets[0].SuspendedState.DynamicScalingOutSuspended' --output text 2>/dev/null
}

# Lets scaling go, if a deploy (this one, or one that died) held it.
release_scaling() {
  local held
  held=$(scaling_held || echo unknown)
  if [ "$held" = True ] || [ "$held" = true ] || (( SCALING_HELD )); then
    log "scaling: let go"
    hold_scaling false || log "couldn't let scaling go: aws application-autoscaling register-scalable-target … --suspended-state DynamicScalingInSuspended=false,DynamicScalingOutSuspended=false,ScheduledScalingSuspended=false"
  fi
}

# Why task definition $1 can't swap to image tag $2 (printed), or nothing (status 1) when it can.
swap_blocker() {
  local td=$1 tag=$2 image mine theirs why
  [ "${SWAP:-auto}" != never ] || { echo "SWAP=never"; return 0; }
  swaps_on "$td" || { echo "the task definition runs no supervisor (a stack from before swaps)"; return 0; }
  image=$(tag_of "$td")
  # The tasks keep their image: it must stay pullable for as long as they run on it.
  why=$(image_expiring "$image") && { echo "$why"; return 0; }
  # What runs under the supervisor must be built on the image's base, for its protocol.
  mine=$(ensure_release "$image" "$3") || { echo "couldn't make a release of $image"; return 0; }
  theirs=$(ensure_release "$tag" "$4") || { echo "couldn't make a release of $tag"; return 0; }
  # Only protocol 2 and later share a node's budget. A manual deploy
  # selecting two older releases must also take the replacement path.
  [[ "$(jq -r '.protocol' <<<"$mine")" =~ ^roll-swap-protocol-([2-9]|[1-9][0-9]+)$ ]] ||
    { echo "the nodes' image ($image) doesn't share its database budget during swaps"; return 0; }
  [ "$(jq -r '.protocol' <<<"$theirs")" = "$(jq -r '.protocol' <<<"$mine")" ] ||
    { echo "$tag speaks $(jq -r '.protocol // "no swap protocol"' <<<"$theirs"), the nodes' supervisor $(jq -r '.protocol' <<<"$mine")"; return 0; }
  [ "$(jq -r '.base' <<<"$theirs")" = "$(jq -r '.base' <<<"$mine")" ] ||
    { echo "$tag is built on another base than the nodes' image (OS packages, node, entrypoint, health check or environment)"; return 0; }
  return 1
}

# The fleet's nodes now, one `<instance id> <task ARN>` line each: the node service's running tasks
# that have an instance. One still being placed (PROVISIONING: a scale-out waiting for the capacity
# provider's instance) has none yet, and its `null` failed DescribeContainerInstances ("instanceId
# length should be one of [32,36]"), the swap and its rollback with it (bd29e8400, 2026-12-10).
fleet_nodes() {
  local tasks json
  tasks=$(aws ecs list-tasks --cluster "$CLUSTER" --service-name "$SERVICE" --desired-status RUNNING --query 'taskArns' --output text)
  [ -n "$tasks" ] && [ "$tasks" != None ] || return 0
  # shellcheck disable=SC2086 # one ARN per word
  json=$(aws ecs describe-tasks --cluster "$CLUSTER" --tasks $tasks --query 'tasks[?containerInstanceArn].[containerInstanceArn, taskArn]' --output json)
  [ "$(jq length <<<"$json")" -gt 0 ] || return 0
  # shellcheck disable=SC2046
  aws ecs describe-container-instances --cluster "$CLUSTER" --container-instances $(jq -r '.[][0]' <<<"$json") \
    --query 'containerInstances[].[containerInstanceArn, ec2InstanceId]' --output json |
    jq -r --argjson t "$json" '(map({(.[0]): .[1]}) | add) as $i | $t[] | "\($i[.[0]]) \(.[1])"' | sort
}

# How many of the node service's running tasks ECS doesn't count HEALTHY (a node failing its health
# checks, or one still starting).
sick_nodes() {
  local tasks
  tasks=$(aws ecs list-tasks --cluster "$CLUSTER" --service-name "$SERVICE" --desired-status RUNNING --query 'taskArns' --output text)
  [ -n "$tasks" ] && [ "$tasks" != None ] || { echo 0; return; }
  # shellcheck disable=SC2086 # one ARN per word
  aws ecs describe-tasks --cluster "$CLUSTER" --tasks $tasks --query "length(tasks[?healthStatus!='HEALTHY'])" --output text
}

# Node $1's report for component $2 (rolld, dashboard), or {}.
node_report() { aws s3 cp --only-show-errors "s3://$BUCKET/fleet/nodes/$1/$2.json" - 2>/dev/null || echo '{}'; }

# Waits up to $3 seconds until the supervisors (of image $1) of the nodes given after $4 (`<node>
# <task> [<component>,…]` lines, both components by default; every node if none) have build $2 $4: `staged` (started beside the one serving,
# held, and ready) or `serving` (and the old one gone). Only reports answering the record last
# written (RECORD_ID), from the task ECS runs on that instance, count. Fails at once on a node that
# couldn't start $2 (status 3 when for want of memory: that's the slow path's to do). Status 3 too
# when a node answers this record but never as the task ECS runs there for TASK_MISMATCH_GRACE
# (its supervisor couldn't read its task's metadata): it can't be told from another, so replace it.
TASK_MISMATCH_GRACE=${TASK_MISMATCH_GRACE:-30}
wait_nodes() (
  local image=$1 want=$2 timeout=$3 state=$4 test start=$SECONDS nodes node task comps c r raw waiting failed
  local mismatched mismatch_from='' reports i
  reports=$(mktemp -d) || return 1
  trap 'rm -rf "$reports"' EXIT
  shift 4
  # shellcheck disable=SC2016 # jq's variables
  case "$state" in
    staged) test='.staged == $want and .staged_ready' ;;
    serving) test='.serving == $want and .serving_ready and .retiring == 0 and .staged == null' ;;
  esac
  while :; do
    if (( $# > 0 )); then nodes=$(printf '%s\n' "$@"); else nodes=$(fleet_nodes); fi
    [ -n "$nodes" ] || die "no running nodes"
    waiting=()
    mismatched=''
    # Read the independent S3 objects together. Keep the validation and the
    # switch of each node serial. This subshell owns only these readers.
    i=0
    while read -r node task comps <&3; do
      [ -n "$node" ] || continue
      comps=${comps:-rolld,dashboard}
      for c in ${comps//,/ }; do
        i=$(( i + 1 ))
        node_report "$node" "$c" >"$reports/$i" &
        (( i % 8 )) || wait
      done
    done 3<<<"$nodes"
    wait
    i=0
    while read -r node task comps <&3; do
      [ -n "$node" ] || continue
      comps=${comps:-rolld,dashboard}
      for c in ${comps//,/ }; do
        i=$(( i + 1 ))
        raw=$(cat "$reports/$i") || return 1
        rm -f "$reports/$i" || return 1
        r=$(jq -c --arg id "$RECORD_ID" --arg image "$image" --arg task "$task" \
          'select(.record == $id and .image == $image and .task == $task)' <<<"$raw" 2>/dev/null || true)
        if [ -z "$r" ] && jq -e --arg id "$RECORD_ID" --arg image "$image" --arg task "$task" \
          '.record == $id and .image == $image and .task != $task' <<<"$raw" >/dev/null 2>&1; then
          mismatched="$node $c answers as task $(jq -r '.task' <<<"$raw"), not $task (the one ECS runs there)"
        fi
        failed=$(jq -r --arg want "$want" 'select(.failed == $want) | .error // "failed"' <<<"${r:-null}" 2>/dev/null || true)
        if [ -n "$failed" ]; then
          log "$node $c couldn't start $want: $failed"
          [[ "$failed" == *"memory available"* ]] && return 3
          return 1
        fi
        [ -n "$r" ] && jq -e --arg want "$want" "$test" <<<"$r" >/dev/null || waiting+=("$node/$c")
      done
    done 3<<<"$nodes"
    (( ${#waiting[@]} > 0 )) || return 0
    if [ -n "$mismatched" ]; then
      mismatch_from=${mismatch_from:-$SECONDS}
      if (( SECONDS - mismatch_from > TASK_MISMATCH_GRACE )); then
        log "$mismatched"
        return 3
      fi
    else
      mismatch_from=''
    fi
    if (( SECONDS - start > timeout )); then
      log "after ${timeout}s, still waiting for: ${waiting[*]}"
      return 1
    fi
    log "waiting for ${#waiting[@]} to have $want $state: ${waiting[*]}"
    sleep 2
  done
)

# The alarms $1 (`alarming`), without the latency one while the release that serves since epoch $2
# doesn't meet its rule by itself (3 slow minutes): it looks 5 minutes back, and minutes from before
# the switch aren't the release's (50eb76e5, 2026-12-25: two of its three were). Before $2 it has no
# minute of its own, and CloudWatch refuses an empty range: asking undid 23c75d3 (2026-12-28).
own_alarms() {
  local name slow
  for name in $1; do
    if [ "$name" = "$STACK-latency" ]; then
      (( $(date -u +%s) > $2 )) || continue
      slow=$(ALARMS=$name breaches "$2" | sed -nE 's/.*: ([0-9]+) breaching minute.*/\1/p') || return 1
      [[ $slow =~ ^[0-9]+$ ]] || return 1
      (( slow >= 3 )) || continue
    fi
    echo "$name"
  done
}

# Follow task identities even when a replacement is already running by the next poll.
# Describe the previous set too: RUNNING lists omit a task as soon as ECS wants it
# stopped. Only an explicit external stop can excuse a lost task.
watch_swap() {
  local image=$1 tag=$2 tracked current tasks states bad s until=$((SECONDS + WATCH_SECONDS)) short='' count since all
  # The first whole minute only the new build answers.
  since=$(( ($(date -u +%s) / 60 + 1) * 60 ))
  tracked=$(awk 'NF {print $2}' <<<"$3" | jq -Rsc 'split("\n") - [""]') || die "couldn't read the swapped tasks"
  while :; do
    all=$(alarming) || die "couldn't read the alarms"
    bad=$(own_alarms "$all" "$since") || die "couldn't read the slow minutes"
    [ -z "$bad" ] || die "in ALARM after the swap: $(echo $bad)"
    s=$(service "$SERVICE") || die "couldn't read $SERVICE"
    count=$(jq -er '.desiredCount | select(. > 0)' <<<"$s") || die "no desired nodes after the swap"
    current=$(aws ecs list-tasks --cluster "$CLUSTER" --service-name "$SERVICE" --desired-status RUNNING --output json) || die "couldn't list $SERVICE tasks"
    tasks=$(jq -er --argjson old "$tracked" '(.taskArns + $old | unique) | select(length > 0) | join(" ")' <<<"$current") || die "no tasks after the swap"
    # shellcheck disable=SC2086 # one ARN per word
    states=$(aws ecs describe-tasks --cluster "$CLUSTER" --tasks $tasks --output json) || die "couldn't check the swapped tasks"
    jq -e --arg ids "$tasks" '(.tasks | map(.taskArn) | sort) == ($ids | split(" ") | sort)' <<<"$states" >/dev/null ||
      die "ECS didn't account for every swapped task"
    bad=$(jq -r '
      def external:
        .stopCode == "SpotInterruption" or .stopCode == "TerminationNotice" or .stopCode == "UserInitiated"
        or (.stopCode == "ServiceSchedulerInitiated" and ((.stoppedReason // "") | test("draining|scaling activity|rebalanc"; "i")));
      def failed:
        .healthStatus == "UNHEALTHY" or ((.stoppedReason // "") | test("health check"; "i"))
        or any(.containers[]?; .healthStatus == "UNHEALTHY" or ((.reason // "") | test("OutOfMemory"; "i")));
      .tasks[] | select(.desiredStatus == "STOPPED" or .lastStatus == "STOPPED") |
      select(failed or (external | not)) | "\(.taskArn) \(.stopCode) \(.stoppedReason)"' <<<"$states") || die "couldn't classify stopped tasks"
    [ -z "$bad" ] || die "a node failed after the swap: $bad"
    tracked=$(jq -c '[.tasks[] | select(.desiredStatus == "RUNNING") | .taskArn]' <<<"$states") || die "couldn't track the swapped tasks"
    if jq -e --argjson n "$count" '[.tasks[] | select(.desiredStatus == "RUNNING" and .lastStatus == "RUNNING" and .healthStatus == "HEALTHY")] | length >= $n' <<<"$states" >/dev/null; then
      # An alarm from before the switch goes, or becomes the release's, within its 5 minutes.
      if (( SECONDS >= until )) && { [ -z "$all" ] || (( SECONDS >= until + 300 )); }; then
        wait_nodes "$image" "$tag" -1 serving && return 0
      else
        short=''
        sleep "$POLL"
        continue
      fi
    fi
    if [ -z "$short" ]; then
      short=$SECONDS
      log "swap: waiting for $count healthy nodes serving $tag"
    fi
    (( SECONDS - short < SWAP_TIMEOUT )) || die "the fleet didn't recover after the swap"
    sleep "$POLL"
  done
}

# Deploys build $2 onto the nodes of image build $1 without replacing them: every node starts
# it, held, beside the one it serves; then the nodes switch to it one at a time, FLIP_GAP apart,
# each once the last has handed its leases over; then the alarms are watched for WATCH_SECONDS
# (any one in ALARM, or a failed node, swaps back). Scaling is held still throughout.
# Status 3: a node hasn't the memory for a second process, or scaling can't be held (nothing
# changed; replace the tasks). Called as `deploy_swap … || rc=$?`, so `set -e` is off inside:
# every step checks itself.
deploy_swap() {
  local image=$1 tag=$2 live rc=0 nodes node task flipped='{}' started=$SECONDS
  live=$(serve_in "$(record)" "$image")
  hold_scaling true || { log "couldn't hold scaling still"; return 3; }
  log "swap: starting $tag beside $live on every node (held)"
  write_record "$image" "$live" "$tag" || die "couldn't write fleet/release.json"
  wait_nodes "$image" "$tag" "$STAGE_TIMEOUT" staged || rc=$?
  if (( rc == 3 )); then
    # Nothing switched: the record goes back, and the tasks are replaced.
    write_record "$image" "$live" || die "couldn't write fleet/release.json"
    release_scaling
    return 3
  fi
  (( rc == 0 )) || die "the new build didn't start on every node"
  nodes=$(fleet_nodes) || die "couldn't read the staged tasks"
  [ -n "$nodes" ] || die "no staged tasks"
  log "swap: $tag ready on every node after $(( SECONDS - started ))s; switching them one at a time"
  while read -r node task <&3; do
    [ -n "$node" ] || continue
    [ "$flipped" = '{}' ] || sleep "$FLIP_GAP"
    if ! fleet_nodes | grep -qx "$node $task"; then
      log "swap: $node is gone; the others go on"
      continue
    fi
    flipped=$(jq -c --arg n "$node" --arg t "$tag" '. + {($n): $t}' <<<"$flipped")
    put_record "$(jq -nc --arg image "$image" --arg serve "$live" --arg next "$tag" --argjson nodes "$flipped" \
      '{image: $image, serve: $serve, next: $next, nodes: $nodes}')" || die "couldn't write fleet/release.json"
    wait_nodes "$image" "$tag" "$NODE_SWAP_TIMEOUT" serving "$node $task" || die "$node didn't switch to $tag"
    log "swap: $node serves $tag"
  done 3<<<"$nodes"
  write_record "$image" "$tag" || die "couldn't write fleet/release.json"
  wait_nodes "$image" "$tag" "$SWAP_TIMEOUT" serving || die "the nodes didn't all serve $tag"
  log "swap: every node serves $tag ($(( SECONDS - started ))s); watching for ${WATCH_SECONDS}s: $ALARMS"
  if (( WATCH_SECONDS > 0 )); then
    watch_swap "$image" "$tag" "$nodes"
  fi
  release_scaling
  prune_releases || log "couldn't prune old releases"
}

# Puts the record back for task definition $1's image to serve $2 (and nothing beside it), and
# moves the nodes still on another build back, one at a time: on every node that serves another
# build, $2 starts beside it (from disk, whatever memory is free), then those nodes switch back,
# ROLLBACK_GAP apart. Past ROLLBACK_STAGE_TIMEOUT for that, or for a node, each of the rest
# switches back as soon as it's ready. A node starts the build before only once an old process of
# its own has handed over (two rolld processes at most), which takes seconds.
swap_back() {
  local image=$1 serve=$2 nodes node task c r away='{}' staging=() line
  nodes=$(fleet_nodes)
  # What each node's components serve now, where it isn't $serve.
  while read -r node task <&3; do
    [ -n "$node" ] || continue
    for c in rolld dashboard; do
      r=$(node_report "$node" "$c")
      if jq -e --arg image "$image" --arg task "$task" --arg serve "$serve" \
        '.image == $image and .task == $task and .serving != null and .serving != $serve' <<<"$r" >/dev/null 2>&1; then
        away=$(jq -c --arg k "$node/$c" --arg b "$(jq -r '.serving' <<<"$r")" '. + {($k): $b}' <<<"$away")
      fi
    done
    c=$(jq -r --arg n "$node" '[keys[] | select(startswith($n + "/")) | ltrimstr($n + "/")] | join(",")' <<<"$away")
    [ -z "$c" ] || staging+=("$node $task $c")
  done 3<<<"$nodes"
  if (( ${#staging[@]} > 0 )); then
    log "rollback: $serve starts beside what $(jq -r 'to_entries | map("\(.key) serves (\(.value))") | join(", ")' <<<"$away")"
    put_record "$(jq -nc --arg image "$image" --arg serve "$serve" --argjson nodes "$away" \
      '{image: $image, serve: $serve, next: $serve, nodes: $nodes, back: true}')" || return 1
    if wait_nodes "$image" "$serve" "$ROLLBACK_STAGE_TIMEOUT" staged "${staging[@]}"; then
      for line in "${staging[@]}"; do
        node=${line%% *}
        away=$(jq -c --arg n "$node" 'with_entries(select(.key | startswith($n + "/") | not))' <<<"$away")
        put_record "$(jq -nc --arg image "$image" --arg serve "$serve" --argjson nodes "$away" \
          '{image: $image, serve: $serve, next: $serve, nodes: $nodes, back: true}')" || return 1
        wait_nodes "$image" "$serve" "$NODE_SWAP_TIMEOUT" serving "${line% *}" || { log "rollback: $node didn't switch back; the rest switch back each once it's ready"; break; }
        log "rollback: $node serves $serve"
        sleep "$ROLLBACK_GAP"
      done
    else
      log "rollback: $serve wasn't ready everywhere in ${ROLLBACK_STAGE_TIMEOUT}s; the rest switch back each once it's ready"
    fi
  fi
  put_record "$(jq -nc --arg image "$image" --arg serve "$serve" '{image: $image, serve: $serve, back: true}')" || return 1
  wait_nodes "$image" "$serve" "$SWAP_TIMEOUT" serving
}

# ── build ──
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
PREBUILT=$ROOT/deploy/cloud/.prebuilt

# rolld and roll-fetch for the image, built outside Docker so the compiler cache (sccache, objects
# in s3://<BuildCacheBucket>/sccache/) carries every crate a commit didn't change from the last
# build: a build compiles what changed and what depends on it, then links. The image's
# `rolld-prebuilt` stage takes them (Dockerfile). Linked with mold. Needs an arm64 Linux host with
# Rust, libclang, mold and sccache (the deploy workflow's build job sets them up).
# Runs build command $2… for commit $1 beside the fleet builder: whichever has it first. The
# builder's image stops the command and prints `reuse=true` (and `tag=`, a newer commit's); RACE
# is then `builder`, else `own` once the command is done. A builder that's down costs nothing.
RACE_POLL=${RACE_POLL:-10}
race_builder() {
  local tag=$1 pid found start=$SECONDS rc=0 state
  shift
  RACE=own
  if ! with_builder; then
    (cd "$ROOT" && "$@")
    return
  fi
  state=$(mktemp)
  ensure_builder "$state" &
  # Its own process group, so stopping it stops the compilers under it too.
  set -m
  (cd "$ROOT" && exec "$@") >&2 &
  pid=$!
  set +m
  while kill -0 "$pid" 2>/dev/null; do
    if found=$(builder_image "$tag"); then
      RACE=builder
      kill -TERM -- "-$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      echo reuse=true
      [ -z "$found" ] || echo "$found"
      echo builder=up
      return 0
    fi
    sleep "$RACE_POLL"
  done
  wait "$pid" || rc=$?
  # Running all that time and nothing published: stuck, unless it's compiling (it builds main's
  # newest head, and may have begun late). The next deploy starts a stopped one again.
  case $(cat "$state") in
    running)
      if (( SECONDS - start > ${STUCK_AFTER:-1500} )); then
        found=$(unstick_builder) || found=stuck
        log "the fleet builder published nothing in $(( (SECONDS - start) / 60 )) minutes: $found"
        [ "$found" = busy ] || echo builder=stuck
      fi
      ;;
    down) echo builder=down ;;
  esac
  return "$rc"
}

cmd_build() {
  outputs
  local tag
  tag=$(default_tag)
  if image_exists "$tag" || image_exists "inputs-$(inputs_of "$tag")"; then
    log "an image of $tag's build inputs is in ECR already: nothing to build"
    return 0
  fi
  [ "$(uname -s)/$(uname -m)" = Linux/aarch64 ] || die "build runs on an arm64 Linux host (the fleet's); elsewhere push builds in Docker"
  if command -v sccache >/dev/null && [ -n "$BUILD_CACHE" ]; then
    export RUSTC_WRAPPER=sccache SCCACHE_BUCKET=$BUILD_CACHE SCCACHE_REGION=$AWS_REGION SCCACHE_S3_KEY_PREFIX=sccache/
    # The cache unreachable: compile without it, never fail the build.
    export SCCACHE_IGNORE_SERVER_IO_ERROR=1
    sccache --stop-server >/dev/null 2>&1 || true
    sccache --start-server >&2
  else
    log "no compiler cache (sccache, or the stack's BuildCacheBucket, is missing): building everything"
  fi
  export CARGO_INCREMENTAL=0 RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-fuse-ld=mold"
  local jobs=()
  [ -z "${CARGO_BUILD_JOBS:-}" ] || jobs=(-j "$CARGO_BUILD_JOBS")
  log "building rolld and roll-fetch (fleet profile)"
  race_builder "$tag" cargo build --locked "${jobs[@]}" --profile fleet -p rolld --bin rolld -p roll-fetch --bin roll-fetch || return 1
  [ -z "${RUSTC_WRAPPER:-}" ] || sccache --show-stats >&2 || true
  [ "$RACE" = own ] || return 0
  rm -rf "$PREBUILT" && mkdir -p "$PREBUILT"
  cp "$ROOT/target/fleet/rolld" "$ROOT/target/fleet/roll-fetch" "$PREBUILT/"
  strip --strip-debug "$PREBUILT/rolld" "$PREBUILT/roll-fetch"
  log "built: $(du -h "$PREBUILT/rolld" | cut -f1) rolld; needs $(readelf -d "$PREBUILT/rolld" | awk '/NEEDED/ { gsub(/[][]/, "", $5); printf "%s ", $5 }')"
}

# ── push ──
# What the image is built from at commit $1: its build context (Dockerfile.dockerignore) and the
# Dockerfile. A commit that changed none of it (docs, workflows, other tools) gets the image of the
# last commit that did, and then deploys nothing (`unchanged`). Its ROLL_COMMIT stays that commit.
RUST_INPUTS=(Cargo.toml Cargo.lock .cargo crates vendor deploy/cloud/deploy.sh .github/workflows/deploy.yml)
INPUTS=("${RUST_INPUTS[@]}" package.json pnpm-lock.yaml pnpm-workspace.yaml packages apps/dashboard
  deploy/cloud/Dockerfile deploy/cloud/Dockerfile.dockerignore deploy/cloud/entrypoint.sh deploy/cloud/health.sh)
inputs_of() { git -C "$ROOT" ls-tree "$1" -- "${INPUTS[@]}" | sha256sum | cut -c1-40; }

# Tag image $1 as $2 too (the same manifest, a new immutable tag).
tag_image() {
  local manifest
  manifest=$(aws ecr batch-get-image --repository-name "${REPO#*/}" --image-ids "imageTag=$1" --query 'images[0].imageManifest' --output text)
  aws ecr put-image --repository-name "${REPO#*/}" --image-tag "$2" --image-manifest "$manifest" >/dev/null
}

digest_of() { aws ecr describe-images --repository-name "${REPO#*/}" --image-ids "imageTag=$1" --query 'imageDetails[0].imageDigest' --output text 2>/dev/null; }

# sccache doesn't cache the final binary crate. An extra immutable tag on each
# existing image lets a web-only build copy the two executables by digest. ECR
# expires them with their images. Never seed this cache from a local checkout.
fleet_key() {
  local changes
  changes=$(git -C "$ROOT" status --porcelain --untracked-files=all -- "${RUST_INPUTS[@]}") || return 1
  [ -z "$changes" ] || die "fleet build requires a clean checkout"
  {
    git -C "$ROOT" ls-tree HEAD -- "${RUST_INPUTS[@]}" || return 1
    rustc -vV || return 1
    cargo -V || return 1
    env | LC_ALL=C sort | grep -E '^(RUSTFLAGS|CARGO_(ENCODED_RUSTFLAGS|PROFILE_.*|TARGET_.*|BUILD_RUSTFLAGS)|CFLAGS|CXXFLAGS|CC|CXX)=' || true
  } | sha256 | cut -d' ' -f1
}

# The newest commit on main after $1, and so including it, whose image is in ECR. The fleet
# builder builds main's newest head, so with merges minutes apart it may never build $1 itself.
newer_image() {
  local tag=$1 commits found c
  git -C "$ROOT" fetch -q --no-tags --depth=200 origin refs/heads/main 2>/dev/null || return 1
  git -C "$ROOT" merge-base --is-ancestor "$tag" FETCH_HEAD 2>/dev/null || return 1
  mapfile -t commits < <(git -C "$ROOT" rev-list --max-count=100 "$tag..FETCH_HEAD")
  (( ${#commits[@]} > 0 )) || return 1
  found=$(AWS_MAX_ATTEMPTS=1 aws ecr batch-get-image --repository-name "${REPO#*/}" --image-ids "${commits[@]/#/imageTag=}" \
    --query 'images[].imageId.imageTag' --output text 2>/dev/null) || return 1
  for c in "${commits[@]}"; do
    [[ $'\t'$found$'\t' == *$'\t'$c$'\t'* ]] && { echo "$c"; return 0; }
  done
  return 1
}

# Whether deploys use the fleet builder (the repository variable FLEET_BUILDER, main pushes only).
with_builder() { [ "${FLEET_BUILDER:-}" = true ]; }

# The fleet builder running, started again or replaced (builder/provision.sh ensure), in the
# background of a build that doesn't wait for it: its word goes to $1. A dead builder once made
# every deploy of six days wait 12 minutes for it, and nobody was told (2026-12-16 to 22).
ensure_builder() {
  local word
  word=$(bounded 420 "the fleet builder" bash "$(dirname "${BASH_SOURCE[0]}")/builder/provision.sh" ensure) || word=down
  log "fleet builder: $word"
  echo "$word" >"$1"
}

# Stops the fleet builder if it does nothing, and says busy or stuck.
unstick_builder() {
  bounded 90 "looking at the fleet builder" bash "$(dirname "${BASH_SOURCE[0]}")/builder/provision.sh" unstick
}

# The fleet builder's image for commit $1, if it's in ECR: its own, or a newer main commit's
# (`tag=<commit>` on stdout then).
builder_image() {
  local newer
  if AWS_MAX_ATTEMPTS=1 image_exists "$1"; then
    log "fleet builder published $1"
  elif newer=$(newer_image "$1"); then
    log "fleet builder published $newer, which includes $1: deploying that"
    echo "tag=$newer"
  else
    return 1
  fi
}

cmd_plan() {
  local tag key rolld fetch
  tag=$(default_tag)
  [ "${GITHUB_ACTIONS:-}" = true ] && [ "${GITHUB_SHA:-}" = "$tag" ] ||
    die "plan requires an Actions checkout of GITHUB_SHA"
  outputs
  if image_exists "$tag" || image_exists "inputs-$(inputs_of "$tag")" || { with_builder && builder_image "$tag"; }; then
    echo build=false
    echo reuse=true
    return
  fi
  key=$(fleet_key) || return 1
  echo "key=$key"
  if rolld=$(digest_of "rust-$key") && [[ $rolld =~ ^sha256:[0-9a-f]{64}$ ]] &&
     fetch=$(digest_of "fetch-rust-$key") && [[ $fetch =~ ^sha256:[0-9a-f]{64}$ ]]; then
    log "matching fleet binaries in ECR, skipping Rust compilation and linking"
    printf 'build=false\nrolld=%s\nfetch=%s\n' "$rolld" "$fetch"
  else
    echo build=true
  fi
}

# Image tag $1's release, when the fleet (task definition $2) swaps: a deploy that has to make it
# spends about a minute on it. Never fails the push (the deploy makes it then).
ensure_push_release() {
  swaps_on "$2" || return 0
  ensure_release "$1" "${3:-}" >/dev/null || log "couldn't make $1's release (the deploy will)"
}

cmd_push() {
  outputs
  local tag=${1:-$(default_tag)} live build
  live=$(task_def_of "$SERVICE")
  if image_exists "$tag"; then
    log "$REPO:$tag is already in ECR"
    build=$(build_of "$tag")
    ensure_push_release "$tag" "$live" "$build"
    ensure_assets "$tag" "$live" "$build"
    return 0
  fi
  local key
  key=inputs-$(inputs_of "$tag")
  if image_exists "$key"; then
    log "$tag changed nothing the image is built from: $REPO:$tag is $key"
    tag_image "$key" "$tag"
    image_exists "fetch-$key" && tag_image "fetch-$key" "fetch-$tag"
    build=$(build_of "$tag")
    ensure_push_release "$tag" "$live" "$build"
    ensure_assets "$tag" "$live" "$build"
    return 0
  fi
  ecr_login
  # Registry caches need BuildKit in a container (the workflow's setup-buildx-action makes one).
  if [ "$(docker buildx inspect 2>/dev/null | awk '/^Driver:/ { print $2; exit }')" = docker ]; then
    docker buildx inspect roll-cloud >/dev/null 2>&1 || docker buildx create --name roll-cloud --driver docker-container >/dev/null
    BUILDER=(--builder roll-cloud)
  fi
  local jobs=()
  [ -z "${CARGO_BUILD_JOBS:-}" ] || jobs=(--build-arg "CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS")
  local root=$ROOT stage=()
  # rolld from `deploy.sh build` when it ran (the workflow), else built in Docker.
  if [ -n "${FLEET_KEY:-}" ]; then
    [ "${GITHUB_ACTIONS:-}" = true ] && [ "${GITHUB_SHA:-}" = "$tag" ] &&
      [ "$tag" = "$(default_tag)" ] && [ "$FLEET_KEY" = "$(fleet_key)" ] ||
      die "fleet build inputs changed after planning"
  fi
  if [ -n "${FLEET_ROLLD:-}" ]; then
    [[ -n ${FLEET_KEY:-} && $FLEET_ROLLD =~ ^sha256:[0-9a-f]{64}$ && ${FLEET_FETCH:-} =~ ^sha256:[0-9a-f]{64}$ ]] ||
      die "invalid fleet image digests"
    stage=(--build-arg "ROLLD_STAGE=$REPO@$FLEET_ROLLD" --build-arg "FETCH_STAGE=$REPO@$FLEET_FETCH")
    log "using the linked binaries from ECR"
  elif [ -x "$PREBUILT/rolld" ] && [ -x "$PREBUILT/roll-fetch" ]; then
    stage=(--build-arg ROLLD_STAGE=rolld-prebuilt)
    log "using the rolld built outside Docker ($PREBUILT)"
  elif [ -n "${FLEET_KEY:-}" ]; then
    die "missing fleet binaries"
  fi
  # What's deployed, for GET /v1/info (and the footer): the commit and when it was made.
  local made
  made=$(git -C "$root" show -s --format=%cI "$tag" 2>/dev/null || true)
  # The dashboard assets of the last builds, which open tabs still load (apps/dashboard/assets.mjs):
  # the previous build's, carried forward in one image in the cache repository.
  local history=()
  if aws ecr describe-images --repository-name "${CACHE#*/}" --image-ids imageTag=dashboard-assets >/dev/null 2>&1; then
    history=(--build-arg "DASHBOARD_ASSETS=$CACHE:dashboard-assets")
  else
    log "no dashboard-assets image yet: this build carries its own assets only"
  fi
  log "building $REPO:$tag (linux/arm64)"
  # About a minute with the binaries there; without them it compiles rolld, for as long as that takes.
  BUILD_SECONDS=${stage:+600} build_image "${BUILDER[@]}" "${jobs[@]}" "${history[@]}" "${stage[@]}" --platform linux/arm64 \
    -f "$root/deploy/cloud/Dockerfile" \
    --build-arg "ROLL_COMMIT=$tag" --build-arg "ROLL_COMMITTED_AT=$made" \
    --label "org.opencontainers.image.revision=$tag" \
    -t "$REPO:$tag" -t "$REPO:$key" --push "$root" || image_exists "$tag" || die "fleet image push failed"
  log "pushed $REPO:$tag"
  # The release and the asset list both read the immutable fleet image.
  # Fetch can build alongside them. Wait for every required upload before
  # updating asset history. A missing release is retried by deploy.
  local release_pid assets_pid rc=0
  ensure_push_release "$tag" "$live" &
  release_pid=$!
  ensure_assets "$tag" "$live" "$tag" logged-in &
  assets_pid=$!
  # roll-fetch, beside customer code in isolated tasks (the runner templates use fetch-<tag>);
  # its layers come from the build above.
  if ! image_exists "fetch-$tag"; then
    BUILD_SECONDS=150 build_image "${BUILDER[@]}" "${jobs[@]}" "${stage[@]}" --platform linux/arm64 \
      -f "$root/deploy/cloud/Dockerfile" --target fetch \
      --label "org.opencontainers.image.revision=$tag" \
      -t "$REPO:fetch-$tag" -t "$REPO:fetch-$key" --push "$root" || image_exists "fetch-$tag" || rc=1
  fi
  wait "$assets_pid" || rc=1
  wait "$release_pid" || log "release preparation failed (the deploy will retry)"
  (( rc == 0 )) || die "fetch image or dashboard asset upload failed"
  log "pushed $REPO:fetch-$tag"
  if [ -n "${FLEET_KEY:-}" ] && [ -z "${FLEET_ROLLD:-}" ]; then
    tag_image "$tag" "rust-$FLEET_KEY" || log "couldn't cache rolld"
    tag_image "fetch-$tag" "fetch-rust-$FLEET_KEY" || log "couldn't cache roll-fetch"
  fi
  # The assets this image carries, for the next build to carry forward. Only after the image is
  # pushed: a build that failed never drops the last builds' assets. Without it the next images would
  # lack this build's, so a push that fails for good fails the deploy.
  BUILD_SECONDS=150 build_image "${BUILDER[@]}" "${jobs[@]}" "${history[@]}" --platform linux/arm64 \
    -f "$root/deploy/cloud/Dockerfile" --target dashboard-assets \
    --build-arg "ROLL_COMMIT=$tag" \
    -t "$CACHE:dashboard-assets" --push "$root" || die "the push of the dashboard's assets failed"
  log "pushed $CACHE:dashboard-assets"
}

# ── waiting ──

# Waits until service $1's deployment of task definition $2 has rolled out with every task
# running (ECS counts a task once its health checks pass). Fails if ECS gives up on it.
wait_rolled_out() {
  local name=$1 td=$2 timeout=$3 start=$SECONDS s state running desired
  while :; do
    s=$(service "$name")
    state=$(jq -r --arg td "$td" '[.deployments[] | select(.taskDefinition == $td)][0].rolloutState // "GONE"' <<<"$s")
    running=$(jq -r '.runningCount' <<<"$s")
    desired=$(jq -r '.desiredCount' <<<"$s")
    case "$state" in
      COMPLETED)
        if [ "$(jq '.deployments | length' <<<"$s")" = 1 ] && [ "$running" = "$desired" ]; then
          log "$name: $td rolled out ($running/$desired)"
          return 0
        fi
        ;;
      FAILED | GONE)
        log "$name: deployment of $td $state: $(jq -r '.deployments[0].rolloutStateReason // ""' <<<"$s")"
        return 1
        ;;
    esac
    if (( SECONDS - start > timeout )); then
      log "$name: $td still $state after ${timeout}s ($running/$desired running)"
      return 1
    fi
    log "$name: $state, $running/$desired running"
    sleep "$POLL"
  done
}

# Prints the deploy alarms that are in ALARM, if any.
alarming() {
  local names
  IFS=, read -r -a names <<<"$ALARMS"
  aws cloudwatch describe-alarms --alarm-names "${names[@]}" --state-value ALARM --query 'MetricAlarms[].AlarmName' --output text
}

# ── deploy ──

# Whether the tcp-resets alarm counts the NLB's health checks of instances without a node: its
# definition before #1337 has no UnHealthyHostCount term to take them out.
resets_count_health_checks() {
  aws cloudwatch describe-alarms --alarm-names "$STACK-tcp-resets" --output json |
    jq -e '.MetricAlarms[0] and ([.MetricAlarms[0].Metrics[]? | .MetricStat.Metric.MetricName // empty] | index("UnHealthyHostCount") == null)' >/dev/null
}

# When either service's newest deployment last changed (epoch): a roll's end, a rollback, the
# canary scaled to 0.
last_fleet_change() {
  local name t latest=0
  for name in "$SERVICE" "$CANARY"; do
    t=$(service "$name" | jq -r '[.deployments[].updatedAt | sub("\\.[0-9]+"; "") | sub("[+-][0-9]{2}:[0-9]{2}$"; "Z") | fromdateiso8601] | max // 0')
    (( t > latest )) && latest=$t
  done
  echo "$latest"
}

# The most unhealthy hosts behind the load balancer in any of the last 5 minutes (the healthy-nodes
# alarm's target group): instances without a node, waiting for one or for scale-in.
unhealthy_hosts() {
  local dims queries now
  dims=$(aws cloudwatch describe-alarms --alarm-names "$STACK-healthy-nodes" --query 'MetricAlarms[0].Dimensions' --output json)
  queries=$(jq -nc --argjson d "$dims" '[{Id: "u", ReturnData: true, MetricStat: {Metric: {Namespace: "AWS/NetworkELB", MetricName: "UnHealthyHostCount", Dimensions: $d}, Period: 60, Stat: "Maximum"}}]')
  now=$(date -u +%s)
  aws cloudwatch get-metric-data --metric-data-queries "$queries" --start-time "$(iso $(( now - 300 )))" --end-time "$(iso "$now")" --output json |
    jq '[.MetricDataResults[0].Values[]] | max // 0 | floor'
}

# Registers task definition $1 again with every container on image $2; prints the new ARN.
# Task definition $1 as it would be registered, without its image: what a deploy doesn't change.
# Nothing for a revision that's no longer ACTIVE (one a stack rollback took back).
def_shape() {
  aws ecs describe-task-definition --task-definition "$1" --output json | jq -S '
    .taskDefinition
    | select(.status == "ACTIVE")
    | .containerDefinitions |= map(del(.image))
    | del(.taskDefinitionArn, .revision, .status, .requiresAttributes, .compatibilities,
          .registeredAt, .registeredBy, .deregisteredAt)'
}

# What the next revision is made from, for a service running $1: the newest revision of its family
# after $1 that differs from it in more than the image (the stack registered it: a stack update),
# else $1. Newer ones that only changed the image (deploys that failed after registering) don't
# count. At most the 20 newest are read.
base_def() {
  local family newest n mine theirs
  family=$(basename "${1%:*}")
  newest=$(aws ecs describe-task-definition --task-definition "$family" --query 'taskDefinition.revision' --output text 2>/dev/null) || { echo "$1"; return; }
  [[ "$newest" =~ ^[0-9]+$ ]] || { echo "$1"; return; }
  mine=$(def_shape "$1") && [ -n "$mine" ] || { echo "$1"; return; }
  for (( n = newest; n > ${1##*:} && n > newest - 20; n-- )); do
    theirs=$(def_shape "$family:$n" 2>/dev/null) && [ -n "$theirs" ] || continue
    if [ "$theirs" != "$mine" ]; then
      echo "${1%:*}:$n"
      return
    fi
  done
  echo "$1"
}

register_with_image() {
  aws ecs describe-task-definition --task-definition "$1" --include TAGS --output json |
    jq --arg image "$2" '
      (.tags // []) as $tags
      | .taskDefinition
      | .containerDefinitions |= map(.image = $image)
      | del(.taskDefinitionArn, .revision, .status, .requiresAttributes, .compatibilities,
            .registeredAt, .registeredBy, .deregisteredAt)
      | if ($tags | length) > 0 then .tags = $tags else . end
    ' >"$STATE.td.json"
  aws ecs register-task-definition --cli-input-json "file://$STATE.td.json" --query 'taskDefinition.taskDefinitionArn' --output text
}

# One extra task at a time, whatever the fleet's size: ceil(100 × (n + 1) / n), at most 200.
max_percent() {
  local n=$1 p
  (( n >= 1 )) || n=1
  p=$(( (100 * (n + 1) + n - 1) / n ))
  (( p <= 200 )) || p=200
  echo "$p"
}

on_deploy_exit() {
  local rc=$?
  trap - EXIT
  if [ "$rc" -ne 0 ]; then
    log "rolling back"
    # Rollback first, the explanation after: a swap goes back in seconds.
    (cmd_rollback "$ROLLBACK_TO") || log "rollback failed: deploy.sh rollback $ROLLBACK_TO"
    log "deploy failed; what happened:"
    explain "$DEPLOY_STARTED" || log "couldn't read why"
  fi
  release_scaling
  exit "$rc"
}

# These independent metadata reads can take several seconds apiece.
# Wait for all of them and fail closed on missing values or API errors.
check_supplied_secrets() {
  local used=$1 secret count pid rc=0 pids=()
  for secret in ${SUPPLIED//,/ }; do
    [[ ",$used," == *",$secret,"* ]] || continue
    (
      count=$(aws secretsmanager list-secret-version-ids --secret-id "$secret" --query 'length(Versions)' --output text) ||
        die "couldn't read secret versions for $secret"
      if [[ ! $count =~ ^[0-9]+$ ]] || (( count <= 1 )); then
        die "secret $secret still has its placeholder (deploy/cloud/README.md, \"Fill in the secrets\")"
      fi
    ) &
    pids+=("$!")
    if (( ${#pids[@]} == 4 )); then
      for pid in "${pids[@]}"; do wait "$pid" || rc=1; done
      pids=()
    fi
  done
  for pid in "${pids[@]}"; do wait "$pid" || rc=1; done
  return "$rc"
}

cmd_deploy() {
  outputs
  local tag=${1:-$(default_tag)} image
  image="$REPO:$tag"

  # Preflight: nothing half-done, the image is there, the fleet is bootstrapped, secrets filled.
  image_exists "$tag" || die "$image isn't in ECR (deploy.sh push $tag)"
  local s prev
  s=$(service "$SERVICE")
  [ "$(jq -r '.desiredCount' <<<"$s")" -gt 0 ] || die "$SERVICE runs no nodes: bootstrap the stack first (deploy/cloud/README.md)"
  [ "$(jq '.deployments | length' <<<"$s")" = 1 ] || die "$SERVICE has a deployment in progress"
  [ "$(service "$CANARY" | jq -r '.desiredCount')" = 0 ] || die "$CANARY is running: another deploy, or one that didn't clean up (deploy.sh rollback)"
  # The revision the next one is made from: the family's newest when that's newer than the tasks'
  # and differs from it in more than the image (a stack update's that never reached the tasks), else
  # the tasks' own. A swap never registers a revision, so without this the stack's changes (its
  # environment, secrets, roles) wait for a stack update's own roll, which a rollback can undo.
  local base stale=""
  base=$(base_def "$(jq -r '.taskDefinition' <<<"$s")")
  [ "$base" = "$(jq -r '.taskDefinition' <<<"$s")" ] ||
    stale="the tasks run $(jq -r '.taskDefinition | split("/")[-1]' <<<"$s"), but the newer ${base##*/} differs (a stack update that didn't reach them): tasks made from it replace them"
  # The secrets filled in after creation that the nodes read: an OAuth client's only once its
  # sign-in is on (its client id parameter set).
  local used
  used=$(aws ecs describe-task-definition --task-definition "$base" --output json |
    jq -r '[.taskDefinition.containerDefinitions[].secrets[]?.valueFrom] | join(",")')
  check_supplied_secrets "$used" || die "secret preflight failed"
  prev=$(jq -r '.taskDefinition' <<<"$s")
  # Builds by the commit their image was built from: a tag `push` gave a later commit names it too.
  # The task revision and ECR tags are immutable. Resolve them once, while
  # continuing to read the live supervisors' record before the swap.
  local live rec want previous_image previous_build
  want=$(build_of "$tag")
  previous_image=$(tag_of "$prev")
  previous_build=$(build_of "$previous_image")
  rec=$(record)
  live=$(serve_in "$rec" "$previous_build")
  if [ "$live" = "$want" ]; then
    log "$SERVICE already serves $want ($tag's build)"
    return 0
  fi
  if [ -n "$rec" ] && [ "$(jq -r '.image' <<<"$rec")" = "$previous_build" ] && jq -e '.next != null or (.nodes // {} | length > 0)' <<<"$rec" >/dev/null; then
    # Kept for `rollback` (the workflow's runs on this failure): it puts back what the record
    # served, and takes the rest away.
    mkdir -p "$(dirname "$STATE")"
    printf '%s\n' "$prev" >"$STATE"
    rm -f "$STATE.ours"
    jq -nc --arg i "$previous_build" --arg s "$live" '{image: $i, serve: $s}' >"$STATE.release"
    die "fleet/release.json starts $(jq -r '.next // "a build"' <<<"$rec") beside $live: another deploy, or one that didn't clean up (deploy.sh rollback puts $live back)"
  fi
  # Scaling a deploy that died left held.
  release_scaling
  # The old nodes serve the new build's chunks from the bucket, from the canary's first page on.
  # `push` put them there; a tag deployed by hand that it didn't (or a month ago) gets them now.
  ensure_assets "$tag" "$prev" "$want"
  # Never start while an alarm is in ALARM; wait for it to clear (one the last deploy left, say)
  # rather than fail, up to ALARM_WAIT. While the tcp-resets alarm still counts the health checks
  # of instances without a node (a stack from before #1337), also wait until there are none: the
  # last deploy's leftovers would trip it during this one's bake.
  local current said="" waited=0 hosts=0 unhealthy since
  resets_count_health_checks && hosts=1
  # On such a stack, also keep ECS from rebalancing the fleet across zones: each rebalance brings
  # up an instance without a node and leaves another, which trips that alarm for most of an hour,
  # in a bake (08d43db49, 2026-12-04) or while a deploy waits here (531d79b47). Zones may then stay
  # uneven until the next roll places nodes by spread. Once the alarm leaves those health checks
  # out, rebalancing goes back on. Neither starts a deployment.
  local rebalancing=ENABLED
  (( hosts )) && rebalancing=DISABLED
  if [ "$(jq -r '.availabilityZoneRebalancing // "DISABLED"' <<<"$s")" != "$rebalancing" ]; then
    log "zone rebalancing of $SERVICE: $rebalancing"
    aws ecs update-service --cluster "$CLUSTER" --service "$SERVICE" --availability-zone-rebalancing "$rebalancing" >/dev/null
  fi
  while :; do
    current=$(alarming)
    if [ -z "$current" ] && (( hosts )); then
      # A roll or rollback that just ended leaves instances without a node, which the load
      # balancer's metrics show a minute or two later: give them 5 minutes to show first.
      since=$(( $(date -u +%s) - $(last_fleet_change) ))
      if (( since < 300 )); then
        current="the last deploy changed the fleet ${since}s ago (its instances without a node show within 5 minutes)"
      else
        unhealthy=$(unhealthy_hosts)
        [ "$unhealthy" = 0 ] || current="$unhealthy instance(s) without a node behind the load balancer in the last 5 minutes (their health checks count as resets)"
      fi
    fi
    # A scale-out (or a replaced node) still starting: a swap holds scaling and counts the nodes
    # from its start to its watch's end, so let it finish first.
    if [ -z "$current" ]; then
      s=$(service "$SERVICE")
      [ "$(jq -r '.runningCount' <<<"$s")" -ge "$(jq -r '.desiredCount' <<<"$s")" ] ||
        current="$SERVICE is starting nodes: $(jq -r '"\(.runningCount) of \(.desiredCount) running"' <<<"$s")"
    fi
    # Every node healthy to ECS, read now (CloudWatch's alarms trail a node going bad by minutes):
    # e0efe7dee's canary started beside a node already failing its health checks (2026-12-11).
    if [ -z "$current" ]; then
      local sick
      sick=$(sick_nodes)
      [ "$sick" = 0 ] || current="$sick node(s) of $SERVICE not healthy to ECS"
    fi
    # A stack update rolls the service itself: never beside one (31692c858's swap and rollback
    # ran into one on 2026-12-10). Pause deploys for an update all the same (README, "Stack updates").
    if [ -z "$current" ]; then
      local stack_status
      stack_status=$(aws cloudformation describe-stacks --stack-name "$STACK" --query 'Stacks[0].StackStatus' --output text)
      [[ "$stack_status" != *_IN_PROGRESS ]] || current="the stack is $stack_status"
    fi
    [ -n "$current" ] || break
    if (( waited >= ALARM_WAIT )); then
      # Nothing was deployed: say why it isn't clear (the issue a failure opens carries it).
      log "deploy failed; what happened:"
      explain $(( $(date -u +%s) - ALARM_WAIT - 600 )) || log "couldn't read why"
      die "still not clear after ${ALARM_WAIT}s, not deploying: $current"
    fi
    # Once when it changes, then every 10 minutes.
    if [ "$current" != "$said" ] || (( waited % 600 == 0 )); then
      log "waiting before deploying (${waited}s so far): $current"
      said=$current
    fi
    sleep 60
    waited=$(( waited + 60 ))
  done

  # From here on, a failure (or a cancelled job) puts back the revision and the build the nodes
  # served (the record, when their supervisors read one).
  mkdir -p "$(dirname "$STATE")"
  printf '%s\n' "$prev" >"$STATE"
  rm -f "$STATE.ours"
  if swaps_on "$prev"; then
    # What the tasks' image serves, whatever the record said (another image's, after a rollback
    # to an older revision).
    jq -nc --arg i "$previous_build" --arg s "$live" '{image: $i, serve: $s}' >"$STATE.release"
    protect_images "$prev" || log "couldn't tag the images the fleet needs live- (a stack from before it?)"
  else
    rm -f "$STATE.release"
  fi
  ROLLBACK_TO=$prev
  DEPLOY_STARTED=$(date -u +%s)
  trap on_deploy_exit EXIT
  trap 'exit 130' INT TERM

  local why rc=0
  if [ -n "$stale" ]; then
    log "replacing tasks: $stale"
  elif why=$(swap_blocker "$prev" "$tag" "$previous_build" "$want"); then
    log "replacing tasks: $why"
  else
    deploy_swap "$previous_build" "$want" || rc=$?
    if (( rc == 0 )); then
      trap - EXIT INT TERM
      log "deployed $want (swapped onto the tasks of $previous_image)"
      return 0
    fi
    (( rc == 3 )) || exit "$rc"
    log "replacing tasks: the swap couldn't start (above); nothing changed"
  fi

  # Tasks of the new image run its own build: say so before any starts. Tasks of the old image
  # (still running, or started meanwhile) serve what they served (`before`); a rollback puts the
  # old record back first.
  if swaps_on "$prev"; then
    put_record "$(jq -nc --arg w "$want" --arg i "$previous_build" --arg s "$live" '{image: $w, serve: $w, before: {image: $i, serve: $s}}')"
  fi

  local next
  next=$(register_with_image "$base" "$image")
  # What this deploy puts on the service, so that its rollback moves only that back.
  printf '%s\n' "$next" >>"$STATE.ours"
  log "registered $next ($image, from $base), replacing $prev"
  if swaps_on "$prev"; then
    protect_images "$next" "$prev" || log "couldn't tag the images the fleet needs live-"
  fi

  # 1. canary: one node of the new version joins the fleet and takes its share.
  log "canary: $CANARY → 1 × $next"
  aws ecs update-service --cluster "$CLUSTER" --service "$CANARY" --task-definition "$next" --desired-count 1 >/dev/null
  wait_rolled_out "$CANARY" "$next" "$CANARY_TIMEOUT"

  # 1b. settle, before a stack from before #1337 only: the canary's instance stood behind the load
  # balancer without a node until the canary started (and the last deploy may have left one), and
  # each health check of such an instance counts as a tcp reset there. Wait until no instance is
  # without a node and tcp-resets is quiet again, so the bake measures the canary serving. Any
  # other alarm fails the deploy here as in the bake, and so does tcp-resets still in ALARM 10
  # minutes after every instance is healthy: those resets are real. The bake that follows still
  # watches everything for its full length.
  # It never ends before SETTLE_FLOOR has passed since the canary rolled out: a just-registered
  # instance is `initial` to the load balancer, not unhealthy, and CloudWatch publishes and
  # evaluates minutes late, so the alarm can go to ALARM minutes after the instance got its node
  # (16405f0c9, 2026-12-02: rolled out 02:04:59, ALARM at 02:08:27 on 02:01-02:03).
  local bad
  if (( hosts )); then
    local settle_until=$(( SECONDS + SETTLE_SECONDS )) settle_from=$(( SECONDS + SETTLE_FLOOR )) healthy_at=0 why all
    while :; do
      all=$(alarming)
      bad=$(tr '\t' '\n' <<<"$all" | grep -v -x -e "$STACK-tcp-resets" -e '' | paste -sd ' ' -) || true
      [ -z "$bad" ] || die "in ALARM while the canary settles: $bad"
      [ "$(service "$CANARY" | jq -r '.runningCount')" = 1 ] || die "the canary stopped while it settled"
      unhealthy=$(unhealthy_hosts)
      if [ "$unhealthy" = 0 ]; then
        (( healthy_at )) || healthy_at=$SECONDS
        if [ -z "$all" ]; then
          (( SECONDS < settle_from )) || break
          why="waiting $(( settle_from - SECONDS ))s more for the load balancer's metrics of the canary's start"
        else
          (( SECONDS - healthy_at < 600 )) || die "in ALARM with every instance healthy for 10 minutes: $STACK-tcp-resets"
          why="tcp-resets in ALARM, every instance healthy for $(( SECONDS - healthy_at ))s"
        fi
      else
        healthy_at=0
        why="$unhealthy instance(s) without a node behind the load balancer"
      fi
      (( SECONDS < settle_until )) || die "the canary didn't settle in ${SETTLE_SECONDS}s: $why"
      log "settling before the bake: $why"
      sleep 30
    done
  fi

  # 2. bake: the alarms stay quiet and the canary stays up.
  log "baking for ${BAKE_SECONDS}s, watching: $ALARMS"
  local until=$(( SECONDS + BAKE_SECONDS ))
  while (( SECONDS < until )); do
    bad=$(alarming)
    [ -z "$bad" ] || die "in ALARM during the bake: $bad"
    [ "$(service "$CANARY" | jq -r '.runningCount')" = 1 ] || die "the canary stopped during the bake"
    sleep "$(( POLL * 2 ))"
  done
  log "bake passed"

  # 3. roll: replace the fleet one node at a time. MinimumHealthyPercent 100 keeps every old node
  # until its replacement is healthy; MaximumPercent allows exactly one extra.
  local n config
  s=$(service "$SERVICE")
  n=$(jq -r '.desiredCount' <<<"$s")
  config=$(jq -c --argjson max "$(max_percent "$n")" '.deploymentConfiguration | .maximumPercent = $max | .minimumHealthyPercent = 100' <<<"$s")
  log "rolling $SERVICE ($n nodes) to $next"
  aws ecs update-service --cluster "$CLUSTER" --service "$SERVICE" --task-definition "$next" --deployment-configuration "$config" >/dev/null
  wait_rolled_out "$SERVICE" "$next" $(( NODE_TIMEOUT * (n + 1) ))

  # 4. the canary's node goes; the fleet runs the new version.
  aws ecs update-service --cluster "$CLUSTER" --service "$CANARY" --desired-count 0 >/dev/null
  trap - EXIT INT TERM
  log "deployed $image"
  if swaps_on "$next"; then
    # The next deploy can swap onto these tasks: their image's release is made now, not then.
    ensure_release "$tag" >/dev/null || log "couldn't make $tag's release (the next deploy will)"
  fi
}

cmd_rollback() {
  outputs
  local prev=${1:-} saved="" image serve rec
  if [ -z "$prev" ]; then
    if [ -s "$STATE" ]; then
      prev=$(cat "$STATE")
    else
      # Nothing recorded: the revision the service runs, so what's left is only the record's.
      prev=$(task_def_of "$SERVICE")
      log "rollback: no previous revision recorded in $STATE; keeping $prev"
    fi
  fi
  # The record first, before anything else can fail: the build the last deploy's nodes served,
  # when it's this revision's, else what the record has the revision's image serve, else the
  # image's own. Nothing beside it.
  if swaps_on "$prev"; then
    image=$(td_build "$prev")
    [ "$prev" != "$(cat "$STATE" 2>/dev/null)" ] || saved=$(cat "$STATE.release" 2>/dev/null || true)
    rec=$(record)
    if [ -n "$saved" ] && [ "$(jq -r '.image' <<<"$saved")" = "$image" ]; then
      serve=$(jq -r '.serve' <<<"$saved")
    else
      serve=$(serve_in "$rec" "$image")
    fi
    if [ "$(task_def_of "$SERVICE")" = "$prev" ]; then
      # The same tasks: each node goes back to the build it kept on disk, node by node.
      log "rollback: the nodes serve $serve"
      swap_back "$image" "$serve" || log "rollback: not every node is back on $serve yet (deploy.sh status)"
    else
      log "rollback: fleet/release.json → $image serves $serve"
      put_record "$(jq -nc --arg i "$image" --arg s "$serve" '{image: $i, serve: $s, back: true}')" || log "rollback: couldn't write fleet/release.json"
    fi
    protect_images "$prev" || log "couldn't tag the images the fleet needs live-"
  fi
  log "rollback: $CANARY → 0"
  aws ecs update-service --cluster "$CLUSTER" --service "$CANARY" --desired-count 0 >/dev/null || log "rollback: couldn't scale $CANARY to 0"
  local cur
  cur=$(task_def_of "$SERVICE")
  if [ "$cur" != "$prev" ] && [ "$prev" = "$(cat "$STATE" 2>/dev/null)" ] && ! grep -qxF "$cur" "$STATE.ours" 2>/dev/null; then
    # The last deploy's rollback undoes only what it did: it never put $cur on the service (a swap
    # puts none), so someone else did, a stack update most likely. Putting $prev back over a stack
    # update brought back what the update took away: on 2026-12-10 its execution role could no
    # longer read the agent37 secret $prev still named, and no node of $prev could start.
    log "rollback: $SERVICE runs $cur, which this deploy didn't put there (a stack update meanwhile?): leaving it"
  elif [ "$cur" != "$prev" ]; then
    log "rollback: $SERVICE → $prev"
    aws ecs update-service --cluster "$CLUSTER" --service "$SERVICE" --task-definition "$prev" >/dev/null
    wait_rolled_out "$SERVICE" "$prev" $(( NODE_TIMEOUT * 4 ))
  elif ! swaps_on "$prev"; then
    wait_rolled_out "$SERVICE" "$prev" $(( NODE_TIMEOUT * 4 ))
  fi
  release_scaling
  log "rolled back to $prev${serve:+, serving $serve}"
}

# Whether the fleet (and no canary) already runs tag $1's image: then a deploy has nothing to do.
cmd_unchanged() {
  outputs
  local tag=${1:-$(default_tag)} td definition live want rec base
  td=$(task_def_of "$SERVICE") || return 1
  definition=$(aws ecs describe-task-definition --task-definition "$td" --output json) || return 1
  live=$(jq -er '.taskDefinition.containerDefinitions[] | select(.name == "rolld") | .image | split(":")[-1]' <<<"$definition") || return 1
  want=$(digest_of "$tag")
  [ -n "$want" ] && [ "$want" != None ] || return 1
  [ "$(service "$CANARY" | jq -r '.desiredCount')" = 0 ] || return 1
  if has_supervisors <<<"$definition"; then
    # A completed swap serves a different build on the original tasks.
    # A missing or transitional record must go through deploy preflight.
    # Scaling stays held through the alarm watch and a possible rollback.
    case $(scaling_held) in False|false) ;; *) return 1 ;; esac
    base=$(build_of "$live") || return 1
    rec=$(record)
    live=$(jq -er --arg base "$base" '
      select(.image == $base and .next == null and (.nodes // {} | length == 0))
      | .serve | select(type == "string" and length > 0)' <<<"$rec") || return 1
  fi
  [ "$(digest_of "$live")" = "$want" ] || return 1
  log "the fleet serves $live, the same image as $tag: nothing to deploy"
}

cmd_current() {
  outputs
  local td image
  td=$(task_def_of "$SERVICE")
  image=$(tag_of "$td")
  if swaps_on "$td" && [ "$(serving_of "$td")" != "$(td_build "$td")" ]; then
    log "the tasks' image is $image; they serve $(serving_of "$td") (swapped in)"
  fi
  echo "$image"
}

# Prints the target groups whose live health check isn't the template's (GET :7070/healthz). Any
# other check (a TCP one on a public port, say) can't see a node stopping: the load balancer keeps
# sending it connections until it's gone, and each replaced node drops some.
wrong_health_checks() {
  local lb
  lb=$(aws elbv2 describe-load-balancers --names "$STACK" --query 'LoadBalancers[0].LoadBalancerArn' --output text) || return 1
  aws elbv2 describe-target-groups --load-balancer-arn "$lb" --output json |
    jq -r '.TargetGroups[] | select([.HealthCheckProtocol, .HealthCheckPort, .HealthCheckPath] != ["HTTP", "7070", "/healthz"]) | "\(.Port): \(.HealthCheckProtocol) \(.HealthCheckPort)\(.HealthCheckPath // "")"'
}

cmd_status() {
  outputs
  local name names td tag
  td=$(task_def_of "$SERVICE")
  tag=$(serving_of "$td")
  log "live: $tag ($(git log -1 --format='%s, %cI' "$tag" 2>/dev/null || echo "not in this checkout"))"
  log "since: $(aws ecs describe-task-definition --task-definition "$td" --query 'taskDefinition.registeredAt' --output text) (${td##*/} registered, image $(tag_of "$td"))"
  if swaps_on "$td"; then
    log "fleet/release.json: $(record)"
    local node c
    for node in $(fleet_nodes | cut -d' ' -f1); do
      for c in rolld dashboard; do
        node_report "$node" "$c" | jq -r --arg n "$node" --arg c "$c" --argjson now "$(date -u +%s)" --arg id "$(record | jq -r '.id // ""' 2>/dev/null)" \
          '"  \($n) \($c): serves \(.serving // "?")\(if .serving_ready then "" else " (not ready)" end)\(if .staged then ", \(.staged) beside it\(if .staged_ready then " (ready)" else "" end)" else "" end)\(if .retiring > 0 then ", \(.retiring) handing over" else "" end)\(if .fetching then ", fetching \(.fetching)" else "" end)\(if .failed then ", \(.failed) failed: \(.error)" else "" end), \($now - (.at // 0))s ago\(if .record != $id then " (an older record)" else "" end)"' >&2
      done
    done
  fi
  log "api: $(curl -fsS --max-time 10 "https://api.${ROLL_DOMAIN:-roll.sh}/v1/info" 2>/dev/null || echo unreachable)"
  if command -v gh >/dev/null; then
    log "deploy-failure issue: $(gh issue list --label deploy-failure --state open --json number,url --jq '.[0].url // "none open"' 2>/dev/null || echo "gh can't say")"
  fi
  for name in "$SERVICE" "$CANARY"; do
    service "$name" | jq -r '"\(.serviceName): \(.runningCount)/\(.desiredCount) running, zone rebalancing \(.availabilityZoneRebalancing // "DISABLED")",(.deployments[] | "  \(.status) \(.rolloutState) \(.taskDefinition | split("/")[-1]) \(.runningCount)/\(.desiredCount)")'
  done
  local wrong
  if ! wrong=$(wrong_health_checks); then
    log "health checks: can't read them"
  elif [ -n "$wrong" ]; then
    log "WARNING: health checks changed by hand, stopping nodes will drop connections (README, \"How it fits together\"):"
    sed 's/^/  /' <<<"$wrong" >&2
  fi
  IFS=, read -r -a names <<<"$ALARMS"
  aws cloudwatch describe-alarms --alarm-names "${names[@]}" --query 'MetricAlarms[].[AlarmName, StateValue]' --output text
}

# ── why: alarms, metrics, events and stopped tasks (read only; the deploy role's own rights) ──

iso() { date -u -d "@$1" +%Y-%m-%dT%H:%M:%SZ; }

# Every deploy alarm: its state, when it changed and why.
alarm_reasons() {
  local names
  IFS=, read -r -a names <<<"$ALARMS"
  aws cloudwatch describe-alarms --alarm-names "${names[@]}" --output json |
    jq -r '.MetricAlarms[] | "  \(.AlarmName): \(.StateValue) since \(.StateUpdatedTimestamp)\n    \(.StateReason)"'
}

# For each deploy alarm, the minutes since epoch $1 its own metric (or metric math) breached its
# threshold, from the alarm's definition: what tripped it, and when.
breaches() {
  local since=$1 names json
  IFS=, read -r -a names <<<"$ALARMS"
  json=$(aws cloudwatch describe-alarms --alarm-names "${names[@]}" --output json)
  local i n
  n=$(jq '.MetricAlarms | length' <<<"$json")
  for (( i = 0; i < n; i++ )); do
    local alarm queries name
    alarm=$(jq -c ".MetricAlarms[$i]" <<<"$json")
    name=$(jq -r '.AlarmName' <<<"$alarm")
    queries=$(jq -c '
      if (.Metrics // []) | length > 0 then
        [.Metrics[] | del(.AccountId, .Period) | if .MetricStat then .MetricStat.Period = 60 else . end]
      else
        [{Id: "m", ReturnData: true, MetricStat: {Metric: {Namespace, MetricName, Dimensions: (.Dimensions // [])}, Period: 60, Stat: (.Statistic // .ExtendedStatistic)}}]
      end' <<<"$alarm")
    aws cloudwatch get-metric-data --metric-data-queries "$queries" \
      --start-time "$(iso "$since")" --end-time "$(iso "$(date -u +%s)")" --scan-by TimestampAscending --output json |
      jq -r --argjson a "$alarm" --arg name "$name" '
        def breach(v): ($a.Threshold) as $t | $a.ComparisonOperator as $op
          | if $op == "GreaterThanThreshold" then v > $t
            elif $op == "GreaterThanOrEqualToThreshold" then v >= $t
            elif $op == "LessThanThreshold" then v < $t
            else v <= $t end;
        [.MetricDataResults[] | . as $r | range(0; .Values | length) as $j
          | select(breach($r.Values[$j])) | "\($r.Timestamps[$j][0:16]) \($r.Values[$j])"] as $hits
        | "  \($name) (\($a.ComparisonOperator) \($a.Threshold)): \($hits | length) breaching minute(s)",
          ($hits | if length > 60 then .[-60:] else . end | .[] | "    \(.)")'
  done
}

# The fleet's 5xx answers by product, per minute, since epoch $1: which product the errors are.
errors_by_product() {
  local queries
  queries='[{"Id":"e","Expression":"SEARCH('"'"'{RollCloud,product} MetricName=\"Http5xx\"'"'"', '"'"'Sum'"'"', 60)","Period":60,"ReturnData":true}]'
  aws cloudwatch get-metric-data --metric-data-queries "$queries" \
    --start-time "$(iso "$1")" --end-time "$(iso "$(date -u +%s)")" --scan-by TimestampAscending --output json |
    jq -r '.MetricDataResults[] | select(any(.Values[]; . > 0)) | "  \(.Label): \([.Values[]] | add) in \([.Values[] | select(. > 0)] | length) minute(s), last at \(.Timestamps[[.Values[]] | to_entries | map(select(.value > 0)) | last.key][0:16])"'
}

# The products whose p99 time to the response head (the latency alarm's metric) passed
# LATENCY_P99_MS (the stack's LatencyP99Ms, 2000) in a minute since epoch $1, with those minutes:
# which product a latency alarm is (bfc2822aa's, 2026-12-12, didn't say).
latency_by_product() {
  local queries
  queries='[{"Id":"l","Expression":"SEARCH('"'"'{RollCloud,product} MetricName=\"Latency\"'"'"', '"'"'p99'"'"', 60)","Period":60,"ReturnData":true}]'
  aws cloudwatch get-metric-data --metric-data-queries "$queries" \
    --start-time "$(iso "$1")" --end-time "$(iso "$(date -u +%s)")" --scan-by TimestampAscending --output json |
    jq -r --argjson max "${LATENCY_P99_MS:-2000}" '.MetricDataResults[] | [range(0; .Values | length) as $i | {t: .Timestamps[$i], v: .Values[$i]} | select(.v > $max)] as $over
      | select($over | length > 0) | "  \(.Label): \($over | map("\(.t[11:16]) \(.v | floor) ms") | join(", "))"'
}

# The requests since epoch $1 that took over LATENCY_P99_MS to their response head, from the nodes'
# access lines (route patterns, never a path): each route with its count, middle and worst time,
# statuses and slowest minutes, the most time spent first. A product's p99 doesn't say which of
# its routes was slow (ad23887d6's undo, 2026-12-25).
slow_routes() {
  local lines
  lines=$(aws logs filter-log-events --log-group-name "$NODE_LOGS" --log-stream-name-prefix node/rolld/ --start-time "$(( $1 * 1000 ))" \
    --filter-pattern "{ (\$.target = \"access\") && (\$.Latency > ${LATENCY_P99_MS:-2000}) }" --max-items 20000 --output json 2>/dev/null) ||
    { echo "  (can't read $NODE_LOGS)"; return 0; }
  jq -r '[.events[].message | fromjson? | select(.route and .Latency)] | group_by([.product, .method, .route])
    | map({p: .[0].product, r: "\(.[0].method) \(.[0].route)", n: length, all: (map(.Latency) | add), ms: (map(.Latency | floor) | sort),
        st: (group_by(.status) | map("\(.[0].status) x\(length)") | join(" ")),
        at: (sort_by(-.Latency) | .[0:5] | map("\(.timestamp[11:16]) \(.Latency | floor)") | join(", "))})
    | sort_by(-.all) | .[0:60][]
    | "  \(.p): \(.r): \(.n) slow, middle \(.ms[(.ms | length) / 2 | floor]) ms, worst \(.ms[-1]) ms (\(.st)), slowest at \(.at)"' <<<"$lines"
}

# Every series a CloudWatch SEARCH $1 finds, summed (or $2: Average, Maximum…) over 5 minutes
# since epoch $3: one line per series and hour, oldest first, a value per 5 minutes.
series() {
  local queries
  queries=$(jq -nc --arg e "SEARCH('$1', '${2:-Sum}', 300)" '[{Id: "s", Expression: $e, Period: 300, ReturnData: true}]')
  aws cloudwatch get-metric-data --metric-data-queries "$queries" \
    --start-time "$(iso "$3")" --end-time "$(iso "$(date -u +%s)")" --scan-by TimestampAscending --output json |
    jq -r '.MetricDataResults[] | select(any(.Values[]; . > 0)) | "  \(.Label):",
      ([range(0; .Values | length)] as $i | [$i[] as $j | {t: .Timestamps[$j], v: .Values[$j]}] | group_by(.t[0:13])[]
        | "    \(.[0].t[0:13]):00 \(map(.v | floor | tostring) | join(" "))")'
}

# Where TCP resets come from (the tcp-resets alarm), and the hosts the load balancer sees as
# unhealthy (an instance without a node still gets health checks), since epoch $1.
resets() {
  series '{AWS/NetworkELB,LoadBalancer} MetricName="TCP_Target_Reset_Count" OR MetricName="TCP_ELB_Reset_Count" OR MetricName="TCP_Client_Reset_Count"' Sum "$1"
  series '{AWS/NetworkELB,AvailabilityZone,LoadBalancer} MetricName="TCP_Target_Reset_Count"' Sum "$1"
  series '{AWS/NetworkELB,LoadBalancer,TargetGroup} MetricName="UnHealthyHostCount" OR MetricName="HealthyHostCount"' Maximum "$1"
}

# Service events since epoch $1 (ECS keeps the last 100).
service_events() {
  local name
  for name in "$SERVICE" "$CANARY"; do
    service "$name" | jq -r --argjson since "$1" '.serviceName as $s | .events | reverse[]
      | select((.createdAt | sub("\\.[0-9]+"; "") | sub("[+-][0-9]{2}:[0-9]{2}$"; "Z") | fromdateiso8601) >= $since)
      | "  \(.createdAt[0:19]) \($s): \(.message)"'
  done
}

# Nodes that stopped (ECS keeps stopped tasks about an hour): why, and each container's exit.
stopped_tasks() {
  local name arns
  for name in "$SERVICE" "$CANARY"; do
    arns=$(aws ecs list-tasks --cluster "$CLUSTER" --service-name "$name" --desired-status STOPPED --max-items 100 --query 'taskArns' --output text)
    [ -n "$arns" ] && [ "$arns" != None ] || continue
    # shellcheck disable=SC2086 # one ARN per word
    aws ecs describe-tasks --cluster "$CLUSTER" --tasks $arns --output json | jq -r --arg s "$name" '.tasks[]
      | "  \($s) \(.taskArn | split("/")[-1]) rev \(.taskDefinitionArn | split(":")[-1]) started \(.startedAt // "never") stopped \(.stoppedAt // "?"): \(.stopCode // "") \(.stoppedReason // "")",
        (.containers[] | "    \(.name): exit \(.exitCode // "none") \(.reason // "") health \(.healthStatus // "")")'
  done
}

# Nodes that crashed since epoch $1 (what the task-failures alarm counts), each with the last
# lines it wrote: a crash's error is the plain text after its JSON log lines.
# The nodes log JSON (ROLL_LOG_FORMAT=json): their events, as `time level target: msg {fields}`,
# without access lines and EMF metrics (`route`, `_aws`; dropping every `{` line printed nothing at
# all, 2026-12-11) or Postgres's "already exists, skipping" notices (dozens at every start). The
# last `$n` (a jq argument).
# shellcheck disable=SC2016 # a jq program
NODE_LOG_FMT='[.events[].message | . as $m | (try fromjson catch $m) | if type == "object" then (select((has("_aws") or has("route")) | not)
    | select((.msg // "" | test("^NOTICE: .* already exists, skipping")) | not)
    | "\(.timestamp // "") \(.level // "") \(.target // ""): \(.msg // .message // "") \(del(.timestamp, .level, .target, .msg, .message) | if length > 0 then tojson else "" end)")
    else . end] | .[-$n:][] | "    \(.[0:400])"'

# Every node's warnings and errors since epoch $1, running or stopped since (ECS keeps a stopped
# task about an hour), the last NODE_LOG_WARNINGS_EACH (15) of each: a node that went unhealthy
# without crashing, or a build that couldn't start beside the serving one, says why only in its
# own log (be099b2b4, 2026-12-13: neither is a task failure, so `crashes` read nothing).
node_warnings() {
  local tasks id out st svc
  tasks=$(for st in RUNNING STOPPED; do for svc in "$SERVICE" "$CANARY"; do
    aws ecs list-tasks --cluster "$CLUSTER" --service-name "$svc" --desired-status "$st" --query 'taskArns' --output text 2>/dev/null
  done; done | tr '\t' '\n' | grep -v -e '^None$' -e '^$' | sed 's|.*/||' | sort -u)
  [ -n "$tasks" ] || { echo "  (no node tasks)"; return 0; }
  for id in $tasks; do
    out=$(aws logs filter-log-events --log-group-name "$NODE_LOGS" --log-stream-names "node/rolld/$id" --start-time "$(( $1 * 1000 ))" \
      --filter-pattern '{ ($.level = "WARN") || ($.level = "ERROR") }' --max-items 500 --output json 2>/dev/null |
      jq -r --argjson n "${NODE_LOG_WARNINGS_EACH:-15}" "$NODE_LOG_FMT" 2>/dev/null) || continue
    [ -n "$out" ] || continue
    echo "  $id:"
    printf '%s\n' "$out"
  done
}

crashes() {
  local events ids id
  events=$(aws logs filter-log-events --log-group-name "/aws/events/$STACK/task-failures" --start-time "$(( $1 * 1000 ))" --output json 2>/dev/null) ||
    { echo "  (can't read /aws/events/$STACK/task-failures)"; return 0; }
  jq -r '.events[].message | fromjson | .detail | "  \(.stoppedAt) \(.group) rev \(.taskDefinitionArn | split(":")[-1]) \(.taskArn | split("/")[-1]): \(.stopCode) \(.containers | map("\(.name) exit \(.exitCode // "none")") | join(", "))"' <<<"$events"
  ids=$(jq -r '[.events[].message | fromjson | .detail.taskArn | split("/")[-1]] | unique | .[-3:][]' <<<"$events")
  for id in $ids; do
    # What took a node down is usually minutes before its end, which its last lines (a drain, a
    # child's start) don't reach: its warnings and errors over the whole window, read by level.
    echo "  warnings and errors of $id since $(iso "$1"):"
    aws logs filter-log-events --log-group-name "$NODE_LOGS" --log-stream-names "node/rolld/$id" --start-time "$(( $1 * 1000 ))" \
      --filter-pattern '{ ($.level = "WARN") || ($.level = "ERROR") }' --max-items 2000 --output json 2>/dev/null |
      jq -r --argjson n "${NODE_LOG_WARNINGS:-40}" "$NODE_LOG_FMT" || echo "    (no log stream)"
    echo "  last lines of $id:"
    aws logs get-log-events --log-group-name "$NODE_LOGS" --log-stream-name "node/rolld/$id" --limit 10000 --output json 2>/dev/null |
      jq -r --argjson n "${NODE_LOG_LINES:-20}" "$NODE_LOG_FMT" || echo "    (no log stream)"
  done
}

# Everything above since epoch $1: why a deploy failed (deploy prints it before rolling back).
explain() {
  local since=$1
  log "alarms:"
  alarm_reasons
  log "breaching minutes since $(iso "$since"):"
  breaches "$since"
  log "5xx by product:"
  errors_by_product "$since"
  log "p99 latency by product (minutes over ${LATENCY_P99_MS:-2000} ms):"
  latency_by_product "$since"
  log "slow requests by route (over ${LATENCY_P99_MS:-2000} ms to the response head):"
  slow_routes "$since"
  log "resets and load balancer hosts (per 5 minutes):"
  resets "$since"
  log "service events:"
  service_events "$since"
  log "stopped nodes:"
  stopped_tasks
  log "crashed nodes:"
  crashes "$since"
  log "warnings and errors on the nodes since $(iso "$since"):"
  node_warnings "$since"
}

cmd_diagnose() {
  outputs
  local hours=${1:-24}
  (( hours >= 1 && hours <= 360 )) || die "hours: 1 to 360 (CloudWatch keeps one-minute data for 15 days)"
  log "fleet:"
  cmd_status
  log "running: $(image_of "$(task_def_of "$SERVICE")")"
  explain $(( $(date -u +%s) - hours * 3600 ))
}

# The AWS CLI on an Actions runner that lacks it (the workflow's arm64 runners).
cmd_aws-cli() {
  if ! command -v aws >/dev/null; then
    local tmp=${RUNNER_TEMP:-/tmp}
    curl -fsSL https://awscli.amazonaws.com/awscli-exe-linux-aarch64.zip -o "$tmp/awscli.zip"
    unzip -q "$tmp/awscli.zip" -d "$tmp"
    sudo "$tmp/aws/install"
  fi
  aws --version
}

if [[ ${BASH_SOURCE[0]} != "$0" ]]; then return 0; fi
case "${1:-}" in
  plan | build | push | unchanged | deploy | rollback | current | status | diagnose | aws-cli)
    cmd=$1
    shift
    "cmd_$cmd" "$@"
    ;;
  *)
    sed -n '2,39p' "$0" >&2
    exit 2
    ;;
esac
