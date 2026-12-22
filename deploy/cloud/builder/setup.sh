#!/bin/sh
set -eu
mkdir -p work
# The container outlives restarts with the tools it installed; its name changes with its settings.
if docker inspect compiler-2 >/dev/null 2>&1; then exec docker start -a compiler-2; fi
docker rm -fv compiler >/dev/null 2>&1 || true
# Every CPU: .cargo/config.toml holds a checkout to 4 jobs.
docker run --name compiler-2 --network host --log-driver none \
  -v "$HOME/work:/work" -v "$HOME/credentials:/root/.aws/credentials:ro" \
  -v /var/run/docker.sock:/var/run/docker.sock -w /work \
  -e AWS_DEFAULT_REGION=us-east-1 -e "CARGO_BUILD_JOBS=$(nproc)" -e CARGO_TARGET_DIR=/work/target \
  -e CARGO_HOME=/work/cargo public.ecr.aws/docker/library/rust:1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 bash /work/run.sh
