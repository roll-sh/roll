#!/usr/bin/env bash
# Run only after the cross build and its arm64 smoke tests.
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
build() {
  docker buildx build --builder fleet --network host --allow network.host --platform linux/arm64 \
    -f deploy/cloud/Dockerfile --build-arg ROLLD_STAGE=rolld-prebuilt \
    --build-arg "ROLL_COMMIT=$sha" --build-arg "ROLL_COMMITTED_AT=$(git show -s --format=%cI HEAD)" \
    --label "org.opencontainers.image.revision=$sha" --push "$@" .
}
history=$repo-cache:dashboard-assets
if ! exists "fetch-$sha"; then build --target fetch -t "$repo:fetch-$sha"; fi
build --build-arg "DASHBOARD_ASSETS=$history" -t "$repo:$sha"
build --target dashboard-assets --build-arg "DASHBOARD_ASSETS=$history" -t "$history"
docker buildx prune --builder fleet --force --keep-storage 16GB
