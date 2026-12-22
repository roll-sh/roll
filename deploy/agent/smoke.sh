#!/usr/bin/env bash
# Starts an agent sandbox image as roll's machines start it, and fails unless `roll agent up` stays
# up with its data on the home disk. The docker backend's own start (root, three capabilities) hides
# what breaks there: machined (its bundle.rs) runs every image as uid 1000, whatever the image's
# user, with no capability and no new privileges, HOME naming the home disk, under gVisor.
#
#   deploy/agent/smoke.sh IMAGE
#
# On an amd64 Linux with root (CI) it runs under the fleet's gVisor release; elsewhere, or with
# ROLL_SMOKE_RUNTIME=runc, under Docker's default runtime.
set -euo pipefail
image=${1:?usage: deploy/agent/smoke.sh IMAGE}
runtime=${ROLL_SMOKE_RUNTIME:-}

# The release and checksum machined's deploy/install.sh pins.
RUNSC_VERSION=20261116.0
RUNSC_SHA512=a34261504066142b6c1cc4d1813bb2d092761675416e350edc98c4cc66469b63b6f41acdeed09681b6c717c00e80e437f5f2f9c8d37705b8a9260632867c2b7d
if [ -z "$runtime" ] && [ "$(uname -sm)" = "Linux x86_64" ] && sudo -n true 2>/dev/null; then
  work=$(mktemp -d)
  curl -sSfL --retry 3 -o "$work/gvisor.tar.zstd" "https://storage.googleapis.com/gvisor/releases/release/$RUNSC_VERSION/x86_64/gvisor.tar.zstd"
  echo "$RUNSC_SHA512  $work/gvisor.tar.zstd" | sha512sum -c --quiet -
  mkdir "$work/bin"
  tar --zstd -xf "$work/gvisor.tar.zstd" -C "$work/bin"
  sudo cp -a "$work/bin/." /usr/local/bin/
  rm -rf "$work"
  sudo /usr/local/bin/runsc install >/dev/null
  sudo systemctl restart docker
  runtime=runsc
fi

name=roll-agent-smoke-$$
trap 'docker rm -fv "$name" >/dev/null 2>&1 || true' EXIT
# Nothing listens at the API's address: the daemon keeps retrying, which is all this looks for.
docker run -d --name "$name" --platform linux/amd64 --runtime "${runtime:-runc}" --user 1000:1000 --cap-drop ALL \
  --security-opt no-new-privileges --tmpfs /home/roll:uid=1000,gid=1000,mode=0755 -e HOME=/home/roll \
  -e ROLL_API_URL=https://127.0.0.1:9 -e ROLL_AGENT_TOKEN=rlm_smoke -e ROLL_AGENT_MACHINE=mch_smoke "$image" >/dev/null
for _ in $(seq 60); do
  logs=$(docker logs "$name" 2>&1)
  state=$(docker inspect -f '{{.State.Status}}' "$name")
  # Up: it said where its data is, and went on to dial roll.
  if [ "$state" = running ] && grep -q 'data in /home/roll/' <<<"$logs" && grep -q 'connecting to ' <<<"$logs"; then
    echo "$image starts as roll's machines start it (${runtime:-runc})"
    exit 0
  fi
  [ "$state" = running ] || break
  sleep 1
done
echo "$image doesn't start as roll's machines start it (${runtime:-runc}); it's $state:" >&2
tail -20 <<<"$logs" >&2
exit 1
