#!/usr/bin/env bash
# scripts/ci-pull.sh IMAGE...: pull images before a build needs them, and print the name each one came
# by, a line for each: use that name, not the one asked for.
#
# AWS's public registry and Docker Hub both limit pulls without a login by address, and GitHub's
# runners share theirs. Docker Hub refused a deploy's pulls on 2026-12-16 ("429 Too Many Requests"),
# AWS's all five of one on 2026-12-30 ("toomanyrequests: Data limit exceeded"). The images we build
# with are in both under the same digest, so what one refuses is asked of the other at once, then of
# both again after a pause. Only an image pinned by digest: a tag needn't be the same image there.
set -euo pipefail

[ $# -gt 0 ] || { echo "usage: $0 IMAGE..." >&2; exit 2; }

# Image $1's name in the other registry, or nothing.
other() {
  [[ $1 =~ @sha256:[0-9a-f]{64}$ ]] || return 0
  case "$1" in
    public.ecr.aws/docker/library/*) echo "docker.io/library/${1#public.ecr.aws/docker/library/}" ;;
    public.ecr.aws/vend/moby/*) echo "docker.io/moby/${1#public.ecr.aws/vend/moby/}" ;;
    docker.io/library/*) echo "public.ecr.aws/docker/library/${1#docker.io/library/}" ;;
    docker.io/moby/*) echo "public.ecr.aws/vend/moby/${1#docker.io/moby/}" ;;
  esac
}

for image in "$@"; do
  names=("$image")
  second=$(other "$image")
  [ -z "$second" ] || names+=("$second")
  came=
  for wait in 5 10 20 40 0; do
    for name in "${names[@]}"; do
      if docker pull -q "$name" >&2; then came=$name; break 2; fi
    done
    sleep "$wait"
  done
  [ -n "$came" ] || { echo "$image: refused five times by ${#names[@]} registries" >&2; exit 1; }
  echo "$came"
done
