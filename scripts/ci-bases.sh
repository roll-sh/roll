#!/usr/bin/env bash
# scripts/ci-bases.sh DOCKERFILE: where a build takes the official images that DOCKERFILE names by a tag
# (`FROM debian:trixie-slim`, `COPY --from=node:24-…`), a line for each, as `docker buildx build
# --build-context` and build-push-action's `build-contexts` want it: from AWS's mirror of Docker Hub's.
#
# For a job that is logged in to public.ecr.aws: its pulls count for the account there. Docker Hub knows
# only the address, which GitHub's runners share, and refuses it at times (scripts/ci-pull.sh).
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 DOCKERFILE" >&2; exit 2; }
images=$(sed -nE 's/^FROM (--platform=[^ ]+ )?([a-z0-9]+:[A-Za-z0-9._-]+)( .*)?$/\2/p; s/^COPY .*--from=([a-z0-9]+:[A-Za-z0-9._-]+) .*$/\1/p' "$1" | sort -u)
[ -n "$images" ] || { echo "$1 names no official image" >&2; exit 1; }
while IFS= read -r image; do
  echo "$image=docker-image://public.ecr.aws/docker/library/$image"
done <<<"$images"
