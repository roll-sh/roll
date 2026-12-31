#!/usr/bin/env bash
# Starts an agent sandbox image as roll's machines start it, and fails unless `roll agent up` stays
# up with its data on the home disk. Both ways machined (its bundle.rs) starts one, under gVisor,
# with no new privileges and HOME naming the home disk:
#
#   two users   a sandbox made now (`own_users`): root with CAP_SETUID, CAP_SETGID and CAP_KILL
#               alone, the home disk `roll`'s. The daemon must have laid it out for two users.
#   one user    a sandbox from before that: uid 1000, with no capability.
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

# start WHAT DOCKER_ARGS…: it's up when it said where its data is, and went on to dial roll (nothing
# listens at the API's address: the daemon keeps retrying, which is all this looks for).
start() {
  local what=$1 logs state
  shift
  docker rm -fv "$name" >/dev/null 2>&1 || true
  docker run -d --name "$name" --platform linux/amd64 --runtime "${runtime:-runc}" --cap-drop ALL \
    --security-opt no-new-privileges -e HOME=/home/roll -e ROLL_API_URL=https://127.0.0.1:9 \
    -e ROLL_AGENT_TOKEN=rlm_smoke -e ROLL_AGENT_MACHINE=mch_smoke "$@" "$image" >/dev/null
  for _ in $(seq 60); do
    logs=$(docker logs "$name" 2>&1)
    state=$(docker inspect -f '{{.State.Status}}' "$name")
    if [ "$state" = running ] && grep -q 'data in /home/roll/' <<<"$logs" && grep -q 'connecting to ' <<<"$logs"; then
      echo "$image starts as roll's machines start it, $what (${runtime:-runc})"
      return 0
    fi
    [ "$state" = running ] || break
    sleep 1
  done
  echo "$image doesn't start as roll's machines start it, $what (${runtime:-runc}); it's $state:" >&2
  tail -20 <<<"$logs" >&2
  return 1
}

start "one user" --user 1000:1000 --tmpfs /home/roll:uid=1000,gid=1000,mode=0755
start "two users" --user 0:0 --cap-add SETUID --cap-add SETGID --cap-add KILL \
  --tmpfs /home/roll:uid=10001,gid=10001,mode=0711 -e ROLL_AGENT_LAYOUT=two-users
# Two users for real: a daemon that couldn't switch would be up too, as one user. Only one that can
# act as `agent` makes this marker.
marker=$(docker exec --user 10001 "$name" stat -c %u /home/roll/.local/share/roll/agent/layout 2>&1) || true
if [ "$marker" != 10002 ]; then
  echo "$image doesn't run as two users (its layout marker: $marker):" >&2
  docker logs "$name" 2>&1 | tail -20 >&2
  exit 1
fi
echo "$image runs its daemon and its agents as two users"
# Names of the machine itself need no name server: a dev server's `app.localhost` too.
docker exec --user 10002 "$name" sh -ec 'for n in localhost app.localhost "$(hostname)"; do getent hosts "$n" >/dev/null || { echo "$n does not resolve" >&2; exit 1; }; done'
echo "$image resolves localhost"
# What an agent runs can compile and link, as the user it runs as.
docker exec --user 10002 -w /tmp "$name" sh -ec \
  'echo "int main(void) { return 0; }" > ok.c; cc -o ok ok.c; ./ok; ld --version | grep -q mold; command -v cargo c++ cmake pkg-config >/dev/null'
echo "$image compiles"
# A bot's commands run sealed there (docs/code/bots.md, "Sealed commands"; agent_host::seal): as the
# agent user in its home, with no network. Docker's own runtime allows no user namespace, so only
# under gVisor, as roll's machines run it.
if [ "$runtime" = runsc ]; then
  sealed=$(docker exec --user 10002 -w /home/roll/agent "$name" bwrap --ro-bind / / --dev /dev --proc /proc --unshare-net --unshare-pid --die-with-parent \
    --bind /home/roll/agent /home/roll/agent -- sh -c 'echo hi > sealed.txt && cat sealed.txt && tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d " "' 2>&1) || true
  if [ "$sealed" != $'hi\nlo' ]; then
    echo "$image can't seal an agent's commands:" >&2
    echo "$sealed" >&2
    exit 1
  fi
  echo "$image seals an agent's commands"
fi
