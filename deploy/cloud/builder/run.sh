#!/usr/bin/env bash
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
if [[ ! -f /tools-installed-2 ]]; then
  apt-get update -q
  apt-get install -y --no-install-recommends g++-aarch64-linux-gnu libclang-dev mold qemu-user awscli docker-cli docker-buildx jq
  rustup target add aarch64-unknown-linux-gnu
  touch /tools-installed-2
fi

# Everything this prints goes to CloudWatch (README.md, "Fleet builder"): nobody can log in here,
# and a builder that died twice took why with it. A log that can't be sent never stops a build.
ship() {
  local stream line end rc=0 batch
  stream=$(date -u +%Y/%m/%d/%H%M%S)
  aws logs create-log-stream --log-group-name /roll-cloud/builder --log-stream-name "$stream" 2>/dev/null || true
  while (( rc != 1 )); do
    batch='' end=$((SECONDS + 5))
    while (( SECONDS < end && ${#batch} < 200000 )); do
      rc=0
      IFS= read -r -t 5 line || rc=$?
      (( rc == 0 )) || break
      batch+="${line:0:2000}"$'\n'
    done
    [[ -n $batch ]] || continue
    jq -Rnc --argjson at "$(date +%s%3N)" '[inputs | select(test("\\S")) | {timestamp: $at, message: .}]' <<<"$batch" >/tmp/events
    aws logs put-log-events --log-group-name /roll-cloud/builder --log-stream-name "$stream" \
      --log-events file:///tmp/events >/dev/null 2>&1 || true
  done
}
if [[ -z ${SHIPPING:-} && -s /root/.aws/credentials ]]; then
  export SHIPPING=1
  exec > >(ship) 2>&1
fi
# .cargo/config.toml holds a checkout to 4 jobs; this is a machine of its own.
CARGO_BUILD_JOBS=$(nproc)
# code-control alone is most of a build, and a merge touches little of it: a one-file change took
# 19 s with this and a real merge 91 s, against 11 minutes from nothing (2026-12-22, a Mac).
export CARGO_BUILD_JOBS CARGO_INCREMENTAL=1
echo "builder: $(nproc) CPUs, $(free -g | awk '/^Mem/ {print $2}') GB of memory, $(df -Pm . | awk 'END {print $4}') MB of disk free"

url=https://github.com/roll-sh/roll
mkdir -p src
git init -q src
cd src
head_sha() { timeout 30 git ls-remote --exit-code "$url" refs/heads/main | cut -f1; }
while sleep 5; do
  sha=$(head_sha) || continue
  [[ $sha =~ ^[0-9a-f]{40}$ && $sha != "$(cat ../last 2>/dev/null || true)" ]] || continue
  timeout 120 git fetch -q --no-tags --depth=1 "$url" refs/heads/main || continue
  git checkout --detach -f FETCH_HEAD
  git clean -fdx
  sha=$(git rev-parse HEAD)
  # The builder runs main's copy of its scripts: main is all it ever builds.
  updated=0
  for f in deploy/cloud/builder/run.sh deploy/cloud/cross-build.sh deploy/cloud/builder/publish.sh; do
    [[ -f $f ]] && ! cmp -s "$f" "../${f##*/}" && cp "$f" "../${f##*/}" && updated=1
  done
  (( updated )) && cd .. && exec bash run.sh
  mkdir -p ../target
  if (( $(du -sm ../target | cut -f1) > 81920 || $(df -Pm .. | awk 'END {print $4}') < 16384 )); then
    rm -rf ../target
    docker image prune -f
  fi
  echo "building $sha"
  # The dashboard builds beside the compiler: publish.sh then only copies its layers.
  if [[ -s /root/.aws/credentials ]]; then timeout 1800 bash ../publish.sh "$sha" warm & fi
  started=$SECONDS
  timeout 3600 bash ../cross-build.sh || {
    # Failing twice on one commit may be the incremental cache's fault.
    [[ ${failed:-} != "$sha" ]] || rm -rf ../target/*/fleet/incremental
    failed=$sha
    wait || true
    sleep 60
    continue
  }
  export COMPILE_SECONDS=$(( SECONDS - started ))
  echo "compiled $sha in ${COMPILE_SECONDS}s"
  wait || true
  # Published even when main moved on: a deploy may be waiting for this commit, and a deploy of
  # an older commit takes a newer one's image (deploy.sh newer_image).
  if [[ -s /root/.aws/credentials && -f deploy/cloud/builder/run.sh ]]; then
    timeout 1800 bash ../publish.sh "$sha"
    echo "published $sha $(( SECONDS - started ))s after it began"
  fi
  echo "$sha" >../last
done
