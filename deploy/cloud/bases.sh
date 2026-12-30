# shellcheck shell=bash
# For deploy.sh and builder/publish.sh to source: `docker buildx build` of the Dockerfile beside this
# file, whose base images come from whichever registry gives them.
#
# BuildKit pulls them itself and tries once. AWS's public registry, which the Dockerfile names, and
# Docker Hub both limit pulls without a login by address (scripts/ci-pull.sh says when each refused a
# deploy). Both have the images under the same digests, so when one refuses, the build goes on with
# the other: what it has done already is in BuildKit's cache.
BASES=()
BASES_DOCKERFILE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/Dockerfile

build_image() {
  local said n base rc=0
  said=$(mktemp)
  for n in 0 1 2 3; do
    (( n < 2 )) || sleep $(( (n - 1) * ${BASES_PAUSE:-10} ))
    rc=0
    docker buildx build "${BASES[@]}" "$@" 2>&1 | tee "$said" >&2 || rc=$?
    if (( rc == 0 || n == 3 )) || ! grep -qiE 'toomanyrequests|429 Too Many Requests' "$said"; then break; fi
    if (( ${#BASES[@]} )); then
      BASES=()
      echo "a registry refused: once more, with AWS's base images" >&2
    else
      while IFS= read -r base; do BASES+=(--build-arg "$base"); done < <(
        sed -n 's|^ARG \([A-Z]*_IMAGE\)=public\.ecr\.aws/docker/|\1=docker.io/|p' "$BASES_DOCKERFILE")
      echo "a registry refused: once more, with Docker Hub's base images" >&2
    fi
  done
  rm -f "$said"
  return "$rc"
}
