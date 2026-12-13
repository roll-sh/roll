#!/usr/bin/env bash
# The check has a materialized tree, without Git metadata. Only publish a
# checkout of the exact GitHub main tree, even if another push races this job.
set -euo pipefail
[[ ${ROLL_REPO:-} == roll/roll && -z ${ROLL_CHANGE:-} ]] || exit 0
umask 077
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git clone --quiet --depth 1 --branch main https://github.com/roll-sh/roll.git "$tmp/src"
# Compare tracked content and modes, including deletions and new files.
git --git-dir="$tmp/src/.git" --work-tree="$PWD" add -f -A -- .
if ! git -C "$tmp/src" diff --cached --quiet HEAD --; then
  echo "This tree no longer matches main, skipping"
  exit 0
fi
cd "$tmp/src"
tag=$(git rev-parse HEAD)
made=$(git show -s --format=%cI HEAD)
export CARGO_BUILD_JOBS=10
(
  unset ECR_ACCESS_KEY_ID ECR_SECRET_ACCESS_KEY BUILDKIT_KEY BUILDKIT_CERT BUILDKIT_CA
  export AWS_ACCESS_KEY_ID=${R2_ACCESS_KEY_ID:?} AWS_SECRET_ACCESS_KEY=${R2_SECRET_ACCESS_KEY:?}
  export SCCACHE_ENDPOINT="https://${R2_ACCOUNT_ID:?}.r2.cloudflarestorage.com"
  export SCCACHE_BUCKET=${R2_BUCKET:?} SCCACHE_REGION=auto SCCACHE_S3_USE_SSL=true
  time bash deploy/cloud/cross-build.sh
  sccache --show-stats
)
unset R2_ACCESS_KEY_ID R2_SECRET_ACCESS_KEY
export DOCKER_CONFIG="$tmp/docker"
mkdir "$DOCKER_CONFIG"
registry="${ECR_ACCOUNT_ID:?}.dkr.ecr.us-east-1.amazonaws.com"
repo="$registry/roll-cloud"
AWS_ACCESS_KEY_ID=${ECR_ACCESS_KEY_ID:?} AWS_SECRET_ACCESS_KEY=${ECR_SECRET_ACCESS_KEY:?} \
  aws ecr get-login-password --region us-east-1 | docker login --username AWS --password-stdin "$registry"
unset ECR_ACCESS_KEY_ID ECR_SECRET_ACCESS_KEY
# Dedicated BuildKit with mTLS. No Docker socket in the job.
for key in CA CERT KEY; do
  var=BUILDKIT_$key
  printf '%s' "${!var}" | base64 -d >"$tmp/$key"
  unset "$var"
done
build() {
  buildctl --addr "${BUILDKIT_HOST:?}" --tlscacert "$tmp/CA" --tlscert "$tmp/CERT" --tlskey "$tmp/KEY" \
    build --frontend dockerfile.v0 --local context=. --local dockerfile=deploy/cloud \
    --opt platform=linux/arm64 --opt build-arg:ROLLD_STAGE=rolld-prebuilt \
    --opt "build-arg:ROLL_COMMIT=$tag" --opt "build-arg:ROLL_COMMITTED_AT=$made" "$@"
}
history="build-arg:DASHBOARD_ASSETS=$repo-cache:dashboard-assets"
build --opt target=fetch --output "type=image,name=$repo:ci-fetch-$tag,push=true"
build --opt "$history" --opt target=dashboard-assets --output "type=image,name=$repo-cache:dashboard-assets,push=true"
# Publish the commit tag last. Its presence releases the hosted deploy.
build --opt "$history" --output "type=image,name=$repo:ci-$tag,push=true"
