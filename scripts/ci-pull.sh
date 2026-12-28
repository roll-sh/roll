#!/usr/bin/env bash
# scripts/ci-pull.sh IMAGE...: pull images before a build needs them, with retries. AWS's mirror
# sometimes refuses a pull ("toomanyrequests"), and `docker build` tries once, then uses the image
# that's already here. From .github/workflows/deploy.yml, "Pull BuildKit".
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
