#!/bin/bash
# The fleet image's entrypoint (under tini). Two commands:
#
#   rolld [args]   a fleet node. ROLL_NODE_ID, ROLL_ZONE and ROLL_ADVERTISE_URL come from the
#                  instance's metadata (IMDSv2) unless they're already set, so the task
#                  definition is the same on every node (docs/cloud/README.md, "Node settings").
#   dashboard      the dashboard's production server on 127.0.0.1:3000 (DASHBOARD_HOST and
#                  DASHBOARD_PORT change it); rolld proxies to it (ROLL_DASHBOARD_UPSTREAM).
#
# With ROLL_SWAP_SOURCE set, each runs under `rolld supervise` (deploy/cloud/README.md, "Swaps"):
# the supervisor holds the ports and runs the build the fleet serves, swapping it for the next
# without the task being replaced. rolld's arguments then go to no one: the task gives none.
#
# Anything else runs as given (`roll-cloud-entrypoint bash`).
set -euo pipefail

# ROLL_IMDS_URL is for tests.
imds=${ROLL_IMDS_URL:-http://169.254.169.254/latest}
token=

# One metadata value, or nothing if there's no instance metadata (outside EC2).
meta() {
  if [ -z "$token" ]; then
    token=$(curl -sf -m 2 -X PUT "$imds/api/token" -H 'X-aws-ec2-metadata-token-ttl-seconds: 300') || return 1
  fi
  curl -sf -m 2 -H "X-aws-ec2-metadata-token: $token" "$imds/meta-data/$1"
}

# Sets $1 from instance metadata path $2 (through $3, a printf format) if $1 is unset.
from_meta() {
  local name=$1 path=$2 format=${3:-%s} value
  [ -n "${!name:-}" ] && return 0
  if ! value=$(meta "$path") || [ -z "$value" ]; then
    # A cluster node can't join without an identity; a single node doesn't need one.
    if [ "${ROLL_CLUSTER_BACKEND:-memory}" != memory ]; then
      echo "roll-cloud: $name is unset and instance metadata ($path) is unreachable" >&2
      exit 1
    fi
    return 0
  fi
  # shellcheck disable=SC2059 # the format is ours
  printf -v "$name" "$format" "$value"
  export "${name?}"
}

# The ECS task this container is in (supervised: its reports name it, and deploy.sh reads a
# node's report only when its task is the one ECS runs on that instance). Under ECS it's asked
# for until it answers (about 30 s): a node whose reports name no task would never count, so it
# exits instead and ECS starts it again.
task_arn() {
  local i
  if [ -z "${ROLL_SWAP_TASK:-}" ] && [ -n "${ECS_CONTAINER_METADATA_URI_V4:-}" ]; then
    for i in $(seq 1 15); do
      ROLL_SWAP_TASK=$(curl -sf -m 2 "$ECS_CONTAINER_METADATA_URI_V4/task" | sed -n 's/.*"TaskARN": *"\([^"]*\)".*/\1/p') || true
      [ -z "$ROLL_SWAP_TASK" ] || break
      echo "roll-cloud: the task metadata endpoint didn't answer (try $i)" >&2
      sleep 1
    done
    [ -n "$ROLL_SWAP_TASK" ] || { echo "roll-cloud: no task ARN from $ECS_CONTAINER_METADATA_URI_V4/task" >&2; exit 1; }
  fi
  export ROLL_SWAP_TASK=${ROLL_SWAP_TASK:-}
}

[ $# -gt 0 ] || set -- rolld
api=${ROLL_API:-0.0.0.0:7070}
case "$1" in
  rolld)
    from_meta ROLL_NODE_ID instance-id
    from_meta ROLL_ZONE placement/availability-zone
    from_meta ROLL_ADVERTISE_URL local-ipv4 "http://%s:${api##*:}"
    echo "roll-cloud: node ${ROLL_NODE_ID:-?} in ${ROLL_ZONE:-?} at ${ROLL_ADVERTISE_URL:-?}" >&2
    if [ -n "${ROLL_SWAP_SOURCE:-}" ]; then
      [ $# -eq 1 ] || { echo "roll-cloud: rolld's arguments go in the environment under ROLL_SWAP_SOURCE" >&2; exit 1; }
      # /data is the instance's cache, rolld's alone (the dashboard's /data is its own). The
      # supervisor's is /data/rolld (its slots' homes, the builds it fetched); anything else is an
      # unsupervised rolld's home from before, which nothing reads again.
      export ROLL_SWAP_HOME=${ROLL_SWAP_HOME:-/data/rolld}
      task_arn
      find /data -mindepth 1 -maxdepth 1 ! -name rolld -exec rm -rf {} + || true
      exec rolld supervise rolld
    fi
    exec "$@"
    ;;
  dashboard)
    if [ -n "${ROLL_SWAP_SOURCE:-}" ]; then
      # The dashboard's node id is only where its reports go: the instance, like rolld's. Its
      # /data is the container's own volume.
      from_meta ROLL_NODE_ID instance-id
      export ROLL_SWAP_HOME=${ROLL_SWAP_HOME:-/data/dashboard}
      task_arn
      export ROLL_SWAP_SHARE=${ROLL_SWAP_SHARE:-${DASHBOARD_HOST:-127.0.0.1}:${DASHBOARD_PORT:-3000}}
      exec rolld supervise dashboard
    fi
    cd /opt/roll/dashboard
    exec node server.mjs -H "${DASHBOARD_HOST:-127.0.0.1}" -p "${DASHBOARD_PORT:-3000}"
    ;;
  *)
    exec "$@"
    ;;
esac
