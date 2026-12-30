#!/usr/bin/env bash
# publish.sh <sha>        after the cross build and its arm64 smoke tests: the images
# publish.sh <sha> warm   beside the cross build: the layers that need no binary, kept by BuildKit
set -euo pipefail
sha=$1
registry=$(cat ../registry)
repo=$registry/roll-cloud
exists() {
  [[ $(aws ecr batch-get-image --repository-name roll-cloud --image-ids "imageTag=$1" --query 'length(images)' --output text) == 1 ]]
}
if exists "$sha"; then exit 0; fi
aws ecr get-login-password | docker login --username AWS --password-stdin "$registry"
trap 'docker logout "$registry" >/dev/null' EXIT
docker buildx inspect fleet >/dev/null 2>&1 ||
  docker buildx create --name fleet --driver docker-container --driver-opt network=host
# shellcheck source=deploy/cloud/bases.sh
source deploy/cloud/bases.sh
build() {
  build_image --builder fleet --network host --allow network.host --platform linux/arm64 \
    -f deploy/cloud/Dockerfile --build-arg ROLLD_STAGE=rolld-prebuilt \
    --build-arg "ROLL_COMMIT=$sha" --build-arg "ROLL_COMMITTED_AT=$(git show -s --format=%cI HEAD)" \
    --label "org.opencontainers.image.revision=$sha" --label "sh.roll.compile-seconds=${COMPILE_SECONDS:-}" "$@" .
}
history=$repo-cache:dashboard-assets
if [[ ${2:-} == warm ]]; then
  build --target dashboard-runtime --output type=cacheonly &
  build --target dashboard-assets --build-arg "DASHBOARD_ASSETS=$history" --output type=cacheonly
  wait
  exit 0
fi
if ! exists "fetch-$sha"; then build --target fetch --push -t "$repo:fetch-$sha"; fi
build --build-arg "DASHBOARD_ASSETS=$history" --push -t "$repo:$sha"
build --target dashboard-assets --build-arg "DASHBOARD_ASSETS=$history" --push -t "$history"
docker buildx prune --builder fleet --force --keep-storage 16GB
