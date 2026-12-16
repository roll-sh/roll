#!/bin/sh
set -eu
mkdir -p work
if docker inspect compiler >/dev/null 2>&1; then exec docker start -a compiler; fi
docker run --name compiler --network host --log-driver none \
  -v "$HOME/work:/work" -v "$HOME/credentials:/root/.aws/credentials:ro" \
  -v /var/run/docker.sock:/var/run/docker.sock -w /work \
  -e AWS_DEFAULT_REGION=us-east-1 -e CARGO_BUILD_JOBS=10 -e CARGO_TARGET_DIR=/work/target \
  -e CARGO_HOME=/work/cargo public.ecr.aws/docker/library/rust:1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 bash /work/run.sh
