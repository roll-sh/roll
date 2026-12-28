#!/usr/bin/env bash
# Swap for a GitHub runner that builds rolld: 12 GB, unless it has 8 already. Building rolld takes
# more than the runner's 16 GB of memory (deploy/cloud/Dockerfile prints a build's peak).
# deploy.yml has its own copy of this ("Swap"): switch it over the next time deploy.yml changes for
# another reason, since a change to that file alone rebuilds rolld and deploys.
set -euo pipefail

free -m
if [ "$(swapon --show=SIZE --bytes --noheadings | awk '{s += $1} END {print s + 0}')" -lt 8000000000 ]; then
  sudo fallocate -l 12G /swapfile.roll
  sudo chmod 600 /swapfile.roll
  sudo mkswap /swapfile.roll >/dev/null
  sudo swapon /swapfile.roll
fi
free -m
df -h /
