#!/usr/bin/env bash
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
if [[ ! -f /tools-installed ]]; then
  apt-get update -q
  apt-get install -y --no-install-recommends g++-aarch64-linux-gnu libclang-dev mold qemu-user awscli docker-cli docker-buildx
  rustup target add aarch64-unknown-linux-gnu
  touch /tools-installed
fi

url=https://github.com/roll-sh/roll
mkdir -p src
git init -q src
cd src
head_sha() { timeout 30 git ls-remote --exit-code "$url" refs/heads/main | cut -f1; }
while sleep 10; do
  sha=$(head_sha) || continue
  [[ $sha =~ ^[0-9a-f]{40}$ && $sha != "$(cat ../last 2>/dev/null || true)" ]] || continue
  timeout 120 git fetch -q --no-tags --depth=1 "$url" refs/heads/main || continue
  git checkout --detach -f FETCH_HEAD
  git clean -fdx
  sha=$(git rev-parse HEAD)
  mkdir -p ../target
  if (( $(du -sm ../target | cut -f1) > 81920 || $(df -Pm .. | awk 'END {print $4}') < 16384 )); then
    rm -rf ../target
    docker image prune -f
  fi
  date -u
  time timeout 3600 bash ../cross-build.sh
  [[ $(head_sha) == "$sha" ]] || continue
  if [[ -s /root/.aws/credentials && -f deploy/cloud/builder/run.sh ]]; then
    timeout 1800 bash ../publish.sh "$sha"
  fi
  echo "$sha" >../last
done
