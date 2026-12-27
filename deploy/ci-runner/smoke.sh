#!/usr/bin/env bash
# Starts an image of roll's CI machines and fails unless it gets as far as asking roll for work (nothing
# listens at the API's address), with a Docker that runs a container and, for GitHub's jobs, a
# runner that starts, sudo, and room where jobs write. The virtual machine itself isn't tried here.
#
#   deploy/ci-runner/smoke.sh checks|actions IMAGE
set -euo pipefail
kind=${1:?usage: deploy/ci-runner/smoke.sh checks|actions IMAGE} image=${2:?the image}
name=roll-ci-smoke-$$
trap 'docker rm -fv "$name" >/dev/null 2>&1 || true' EXIT
case $kind in
  checks) home=/home/roll env=(-e ROLL_CI_RUNNER_TOKEN=rlcm_smoke -e ROLL_CI_MACHINE=cim_smoke) says='connecting to roll' ;;
  actions) home=/home/runner env=(-e ROLL_CI_ACTIONS_TOKEN=rlca_smoke -e ROLL_CI_ACTIONS_MACHINE=ghr_smoke) says="roll doesn't answer" ;;
  *) echo "checks or actions, not $kind" >&2; exit 1 ;;
esac
# Privileged, as a machine of its own is; its home empty, as a new disk is.
docker run -d --name "$name" --platform linux/amd64 --privileged --tmpfs "$home" -e ROLL_API_URL=http://127.0.0.1:9 "${env[@]}" "$image" >/dev/null
in_it() { docker exec "$name" "$@"; }
for _ in $(seq 60); do
  docker logs "$name" 2>&1 | grep -q "$says" && break
  [ "$(docker inspect -f '{{.State.Running}}' "$name")" = true ] || break
  sleep 1
done
docker logs "$name" 2>&1 | grep -q "$says" || { echo "$image doesn't ask roll for work:" >&2; docker logs "$name" 2>&1 | tail -20 >&2; exit 1; }

docker exec -d "$name" sh -c "dockerd --data-root $home/.docker-data >/var/log/dockerd.log 2>&1"
for _ in $(seq 30); do in_it docker info >/dev/null 2>&1 && break; sleep 1; done
in_it docker run --rm busybox echo ok | grep -qx ok || { in_it tail -20 /var/log/dockerd.log >&2; exit 1; }
in_it docker buildx version >/dev/null

if [ "$kind" = actions ]; then
  as() { docker exec --user runner -e HOME=/home/runner "$name" "$@"; }
  as /opt/actions-runner/bin/Runner.Listener --version
  as sudo -n true
  as sh -ec 'touch /tmp/a /opt/hostedtoolcache/a /home/runner/work/a /opt/actions-runner/a; test -e /opt/actions-runner/_work/a'
  as sh -ec 'docker ps >/dev/null; for t in node npm npx python python3 cc c++ cmake gh jq zstd git git-lfs unzip rsync curl wget; do command -v $t >/dev/null || { echo "no $t" >&2; exit 1; }; done'
fi
echo "$image starts, and has what its jobs need"
