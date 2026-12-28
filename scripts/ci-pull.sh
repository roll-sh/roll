#!/usr/bin/env bash
# scripts/ci-pull.sh IMAGE...: pull images before a build needs them, with retries. AWS's mirror
# sometimes refuses a pull ("toomanyrequests"), and a build that pulls for itself tries once.
# deploy.yml has its own copy of this ("Pull BuildKit"): switch it over the next time deploy.yml
# changes for another reason, since a change to that file alone rebuilds rolld and deploys.
set -euo pipefail

[ $# -gt 0 ] || { echo "usage: $0 IMAGE..." >&2; exit 2; }
for image in "$@"; do
  pulled=0
  for wait in 5 10 20 40 0; do
    if docker pull -q "$image"; then pulled=1; break; fi
    sleep "$wait"
  done
  [ $pulled = 1 ] || { echo "$image: refused five times" >&2; exit 1; }
done
