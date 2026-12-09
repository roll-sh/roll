#!/usr/bin/env bash
# Builds, ships and rolls back the roll cloud fleet (deploy/cloud/README.md). The deploy workflow
# (.github/workflows/deploy.yml) runs it; so can you, with AWS credentials for the stack.
#
#   deploy.sh build           build rolld and roll-fetch here (an arm64 Linux host), with the
#                             compiler cache in the stack's build cache bucket, for `push`
#   deploy.sh push [tag]      build the image for linux/arm64 and push it to ECR (default tag:
#                             the commit; skipped if it's there already, and a commit that changed
#                             nothing the image is built from gets the last image that did), then
#                             its dashboard assets to the bucket
#   deploy.sh unchanged [tag] exit 0 when the fleet already runs tag's image: nothing to deploy
#   deploy.sh deploy [tag]    canary (one node of the new version) → bake → replace the fleet one
#                             node at a time → canary to 0. Any failure puts the previous
#                             revision back. The image's dashboard assets are in the bucket first.
#   deploy.sh rollback [td]   put back the revision the last deploy replaced (or the task
#                             definition ARN given), canary to 0
#   deploy.sh current         the image tag the fleet runs (pass it as ImageTag to stack updates)
#   deploy.sh status          what's live (commit, since when, what the API says), services,
#                             deployments, alarms and an open deploy-failure issue
#   deploy.sh diagnose [hours]  read only: each deploy alarm's state and reason, the minutes its
#                             metric breached in the last hours (default 24, at most 360), the
#                             services' recent events and the stopped nodes' reasons
#
# Settings: ROLL_CLOUD_STACK (roll-cloud), AWS_REGION (us-east-1), BAKE_SECONDS (600),
# ALARM_WAIT (3600: how long a deploy waits for alarms in ALARM, or instances without a node,
# to clear), SETTLE_SECONDS (1200: how long the canary may take to settle before its bake on a
# stack from before #1337; SETTLE_FLOOR, 480, the least), ROLL_DEPLOY_STATE (where the previous
# revision is kept for `rollback`), CARGO_BUILD_JOBS.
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

log() { printf '%s deploy: %s\n' "$(date -u +%H:%M:%S)" "$*" >&2; }
die() { log "error: $*"; exit 1; }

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
ecr_login() { aws ecr get-login-password | docker login --username AWS --password-stdin "${REPO%%/*}" >/dev/null; }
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

# Image tag $1's own dashboard assets (the image lists them in /opt/roll/dashboard/builds/<tag>)
# to the bucket, then their list. Read from the image in ECR: exactly what its nodes serve.
upload_assets() {
  local tag=$1 tmp name n=0
  tmp=$(mktemp -d)
  printf 'FROM %s AS image\nFROM scratch\nCOPY --from=image /opt/roll/dashboard/dist/client/assets /assets\nCOPY --from=image /opt/roll/dashboard/builds /builds\n' "$REPO:$tag" |
    docker buildx build "${BUILDER[@]}" --platform linux/arm64 --output "type=local,dest=$tmp/image" -
  mkdir -p "$tmp/own"
  if [ -s "$tmp/image/builds/$tag" ]; then
    while IFS= read -r name; do
      [ -n "$name" ] || continue
      cp "$tmp/image/assets/$name" "$tmp/own/"
      n=$(( n + 1 ))
    done <"$tmp/image/builds/$tag"
  else
    log "$tag lists no assets of its own: uploading every one it carries"
    cp "$tmp/image/assets/"* "$tmp/own/"
    n=$(find "$tmp/own" -type f | wc -l)
  fi
  (( n > 0 )) || die "$REPO:$tag carries no dashboard assets"
  aws s3 cp --recursive --only-show-errors "$tmp/own" "s3://$BUCKET/$ASSETS_PREFIX"
  (cd "$tmp/own" && ls) >"$tmp/list"
  aws s3 cp --only-show-errors "$tmp/list" "s3://$BUCKET/$BUILDS_PREFIX$tag"
  rm -rf "$tmp"
  log "uploaded $n dashboard assets of $tag to s3://$BUCKET/$ASSETS_PREFIX"
}

# Makes sure image tag $1's dashboard assets are in the bucket, if the dashboards of task
# definition $2 (the fleet's) read it. Nothing to do when its list is there and fresh.
ensure_assets() {
  local tag=$1 td=$2 head age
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
  ecr_login
  upload_assets "$tag"
}

# ── build ──
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PREBUILT=$ROOT/deploy/cloud/.prebuilt

# rolld and roll-fetch for the image, built outside Docker so the compiler cache (sccache, objects
# in s3://<BuildCacheBucket>/sccache/) carries every crate a commit didn't change from the last
# build: a build compiles what changed and what depends on it, then links. The image's
# `rolld-prebuilt` stage takes them (Dockerfile). Linked with mold. Needs an arm64 Linux host with
# Rust, libclang, mold and sccache (the deploy workflow's build job sets them up).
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
    sccache --start-server
  else
    log "no compiler cache (sccache, or the stack's BuildCacheBucket, is missing): building everything"
  fi
  export CARGO_INCREMENTAL=0 RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-fuse-ld=mold"
  local jobs=()
  [ -z "${CARGO_BUILD_JOBS:-}" ] || jobs=(-j "$CARGO_BUILD_JOBS")
  log "building rolld and roll-fetch (fleet profile)"
  (cd "$ROOT" && cargo build --locked "${jobs[@]}" --profile fleet -p rolld --bin rolld -p roll-fetch --bin roll-fetch)
  [ -z "${RUSTC_WRAPPER:-}" ] || sccache --show-stats >&2 || true
  rm -rf "$PREBUILT" && mkdir -p "$PREBUILT"
  cp "$ROOT/target/fleet/rolld" "$ROOT/target/fleet/roll-fetch" "$PREBUILT/"
  strip --strip-debug "$PREBUILT/rolld" "$PREBUILT/roll-fetch"
  log "built: $(du -h "$PREBUILT/rolld" | cut -f1) rolld; needs $(readelf -d "$PREBUILT/rolld" | awk '/NEEDED/ { gsub(/[][]/, "", $5); printf "%s ", $5 }')"
}

# ── push ──
# What the image is built from at commit $1: its build context (Dockerfile.dockerignore) and the
# Dockerfile. A commit that changed none of it (docs, workflows, other tools) gets the image of the
# last commit that did, and then deploys nothing (`unchanged`). Its ROLL_COMMIT stays that commit.
INPUTS=(Cargo.toml Cargo.lock crates vendor package.json pnpm-lock.yaml pnpm-workspace.yaml packages apps/dashboard
  deploy/cloud/Dockerfile deploy/cloud/Dockerfile.dockerignore deploy/cloud/entrypoint.sh deploy/cloud/health.sh)
inputs_of() { git -C "$ROOT" ls-tree "$1" -- "${INPUTS[@]}" | sha256sum | cut -c1-40; }

# Tag image $1 as $2 too (the same manifest, a new immutable tag).
tag_image() {
  local manifest
  manifest=$(aws ecr batch-get-image --repository-name "${REPO#*/}" --image-ids "imageTag=$1" --query 'images[0].imageManifest' --output text)
  aws ecr put-image --repository-name "${REPO#*/}" --image-tag "$2" --image-manifest "$manifest" >/dev/null
}

digest_of() { aws ecr describe-images --repository-name "${REPO#*/}" --image-ids "imageTag=$1" --query 'imageDetails[0].imageDigest' --output text 2>/dev/null; }

cmd_push() {
  outputs
  local tag=${1:-$(default_tag)} live
  live=$(task_def_of "$SERVICE")
  if image_exists "$tag"; then
    log "$REPO:$tag is already in ECR"
    ensure_assets "$tag" "$live"
    return 0
  fi
  local key
  key=inputs-$(inputs_of "$tag")
  if image_exists "$key"; then
    log "$tag changed nothing the image is built from: $REPO:$tag is $key"
    tag_image "$key" "$tag"
    image_exists "fetch-$key" && tag_image "fetch-$key" "fetch-$tag"
    ensure_assets "$tag" "$live"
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
  if [ -x "$PREBUILT/rolld" ] && [ -x "$PREBUILT/roll-fetch" ]; then
    stage=(--build-arg ROLLD_STAGE=rolld-prebuilt)
    log "using the rolld built outside Docker ($PREBUILT)"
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
  docker buildx build "${BUILDER[@]}" "${jobs[@]}" "${history[@]}" "${stage[@]}" --platform linux/arm64 \
    -f "$root/deploy/cloud/Dockerfile" \
    --build-arg "ROLL_COMMIT=$tag" --build-arg "ROLL_COMMITTED_AT=$made" \
    --cache-from "type=registry,ref=$CACHE:main" \
    --cache-to "type=registry,ref=$CACHE:main,mode=max,image-manifest=true,oci-mediatypes=true" \
    --label "org.opencontainers.image.revision=$tag" \
    -t "$REPO:$tag" -t "$REPO:$key" --push "$root"
  log "pushed $REPO:$tag"
  # roll-fetch, beside customer code in isolated tasks (the runner templates use fetch-<tag>);
  # its layers come from the build above.
  docker buildx build "${BUILDER[@]}" "${jobs[@]}" "${stage[@]}" --platform linux/arm64 \
    -f "$root/deploy/cloud/Dockerfile" --target fetch \
    --cache-from "type=registry,ref=$CACHE:main" \
    --label "org.opencontainers.image.revision=$tag" \
    -t "$REPO:fetch-$tag" -t "$REPO:fetch-$key" --push "$root"
  log "pushed $REPO:fetch-$tag"
  # Before any deploy of it: a page of this build on a node of an older one gets its chunks there.
  ensure_assets "$tag" "$live"
  # The assets this image carries, for the next build to carry forward. Only after the image is
  # pushed: a build that failed never drops the last builds' assets.
  docker buildx build "${BUILDER[@]}" "${jobs[@]}" "${history[@]}" --platform linux/arm64 \
    -f "$root/deploy/cloud/Dockerfile" --target dashboard-assets \
    --cache-from "type=registry,ref=$CACHE:main" \
    --build-arg "ROLL_COMMIT=$tag" \
    -t "$CACHE:dashboard-assets" --push "$root"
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
    log "deploy failed; what happened:"
    explain "$DEPLOY_STARTED" || log "couldn't read why"
    log "rolling back"
    cmd_rollback "$ROLLBACK_TO" || log "rollback failed: deploy.sh rollback $ROLLBACK_TO"
  fi
  exit "$rc"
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
  # The secrets filled in after creation that the nodes read: an OAuth client's only once its
  # sign-in is on (its client id parameter set).
  local secret used
  used=$(aws ecs describe-task-definition --task-definition "$(jq -r '.taskDefinition' <<<"$s")" --output json |
    jq -r '[.taskDefinition.containerDefinitions[].secrets[]?.valueFrom] | join(",")')
  for secret in ${SUPPLIED//,/ }; do
    [[ ",$used," == *",$secret,"* ]] || continue
    [ "$(aws secretsmanager list-secret-version-ids --secret-id "$secret" --query 'length(Versions)' --output text)" -gt 1 ] ||
      die "secret $secret still has its placeholder (deploy/cloud/README.md, \"Fill in the secrets\")"
  done
  prev=$(jq -r '.taskDefinition' <<<"$s")
  if [ "$(image_of "$prev")" = "$image" ]; then
    log "$SERVICE already runs $image"
    return 0
  fi
  # The old nodes serve the new build's chunks from the bucket, from the canary's first page on.
  # `push` put them there; a tag deployed by hand that it didn't (or a month ago) gets them now.
  ensure_assets "$tag" "$prev"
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

  # From here on, a failure (or a cancelled job) puts the previous revision back.
  mkdir -p "$(dirname "$STATE")"
  printf '%s\n' "$prev" >"$STATE"
  ROLLBACK_TO=$prev
  DEPLOY_STARTED=$(date -u +%s)
  trap on_deploy_exit EXIT
  trap 'exit 130' INT TERM

  local next
  next=$(register_with_image "$prev" "$image")
  log "registered $next ($image), replacing $prev"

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
}

cmd_rollback() {
  outputs
  local prev=${1:-}
  if [ -z "$prev" ]; then
    [ -s "$STATE" ] || die "no previous revision recorded in $STATE: pass a task definition ARN"
    prev=$(cat "$STATE")
  fi
  log "rollback: $CANARY → 0"
  aws ecs update-service --cluster "$CLUSTER" --service "$CANARY" --desired-count 0 >/dev/null
  if [ "$(task_def_of "$SERVICE")" != "$prev" ]; then
    log "rollback: $SERVICE → $prev"
    aws ecs update-service --cluster "$CLUSTER" --service "$SERVICE" --task-definition "$prev" >/dev/null
  fi
  wait_rolled_out "$SERVICE" "$prev" $(( NODE_TIMEOUT * 4 ))
  log "rolled back to $prev"
}

# Whether the fleet (and no canary) already runs tag $1's image: then a deploy has nothing to do.
cmd_unchanged() {
  outputs
  local tag=${1:-$(default_tag)} live want
  live=$(image_of "$(task_def_of "$SERVICE")")
  want=$(digest_of "$tag")
  [ -n "$want" ] && [ "$want" != None ] || return 1
  [ "$(service "$CANARY" | jq -r '.desiredCount')" = 0 ] || return 1
  if [ "$(digest_of "${live##*:}")" = "$want" ]; then
    log "the fleet runs ${live##*:}, the same image as $tag: nothing to deploy"
    return 0
  fi
  return 1
}

cmd_current() {
  outputs
  local image
  image=$(image_of "$(task_def_of "$SERVICE")")
  echo "${image##*:}"
}

cmd_status() {
  outputs
  local name names td tag
  td=$(task_def_of "$SERVICE")
  tag=$(image_of "$td")
  tag=${tag##*:}
  log "live: $tag ($(git log -1 --format='%s, %cI' "$tag" 2>/dev/null || echo "not in this checkout"))"
  log "since: $(aws ecs describe-task-definition --task-definition "$td" --query 'taskDefinition.registeredAt' --output text) (${td##*/} registered)"
  log "api: $(curl -fsS --max-time 10 "https://api.${ROLL_DOMAIN:-roll.sh}/v1/info" 2>/dev/null || echo unreachable)"
  if command -v gh >/dev/null; then
    log "deploy-failure issue: $(gh issue list --label deploy-failure --state open --json number,url --jq '.[0].url // "none open"' 2>/dev/null || echo "gh can't say")"
  fi
  for name in "$SERVICE" "$CANARY"; do
    service "$name" | jq -r '"\(.serviceName): \(.runningCount)/\(.desiredCount) running, zone rebalancing \(.availabilityZoneRebalancing // "DISABLED")",(.deployments[] | "  \(.status) \(.rolloutState) \(.taskDefinition | split("/")[-1]) \(.runningCount)/\(.desiredCount)")'
  done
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
crashes() {
  local events ids id
  events=$(aws logs filter-log-events --log-group-name "/aws/events/$STACK/task-failures" --start-time "$(( $1 * 1000 ))" --output json 2>/dev/null) ||
    { echo "  (can't read /aws/events/$STACK/task-failures)"; return 0; }
  jq -r '.events[].message | fromjson | .detail | "  \(.stoppedAt) \(.group) rev \(.taskDefinitionArn | split(":")[-1]) \(.taskArn | split("/")[-1]): \(.stopCode) \(.containers | map("\(.name) exit \(.exitCode // "none")") | join(", "))"' <<<"$events"
  ids=$(jq -r '[.events[].message | fromjson | .detail.taskArn | split("/")[-1]] | unique | .[-3:][]' <<<"$events")
  for id in $ids; do
    echo "  last lines of $id:"
    aws logs get-log-events --log-group-name "$NODE_LOGS" --log-stream-name "node/rolld/$id" --limit 200 --output json 2>/dev/null |
      jq -r '[.events[].message | select(startswith("{") | not)] | .[-8:][] | "    \(.[0:300])"' || echo "    (no log stream)"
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
  log "resets and load balancer hosts (per 5 minutes):"
  resets "$since"
  log "service events:"
  service_events "$since"
  log "stopped nodes:"
  stopped_tasks
  log "crashed nodes:"
  crashes "$since"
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

case "${1:-}" in
  build | push | unchanged | deploy | rollback | current | status | diagnose | aws-cli)
    cmd=$1
    shift
    "cmd_$cmd" "$@"
    ;;
  *)
    sed -n '2,28p' "$0" >&2
    exit 2
    ;;
esac
