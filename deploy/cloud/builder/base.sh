#!/usr/bin/env bash
# Publish only Alpine and the init hook.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export DOCKER_CONFIG=$tmp/auth
mkdir -p "$DOCKER_CONFIG" "$tmp/layer/usr/local/bin" "$tmp/layer/etc"
base=public.ecr.aws/docker/library/alpine@sha256:9db2934886712d877c932e07249c75a59e6ca27adfbccc05261987a17bef2d63
cd "$tmp"
# From Docker Hub when AWS's registry refuses (deploy/cloud/bases.sh): the same digest.
crane manifest "$base" >/dev/null || base=docker.io/library/${base##*/}
crane export "$base" - | tar -xOf - etc/group >layer/etc/group
echo 'docker:x:995:' >>layer/etc/group
cat >layer/usr/local/bin/dockerd <<'INIT'
#!/bin/sh
set -eu
cd /home/roll
# Extract onto the data disk. Use a fresh directory on each boot.
dir=$(mktemp -d /home/roll/.engine.XXXXXX)
wget -qO "$dir/docker.tgz" https://download.docker.com/linux/static/stable/x86_64/docker-28.5.2.tgz
echo "ea90cfd12e1eeb12aa1c971741adb8bd4ed88e2a574eaac13f5029a1dbc6300d  $dir/docker.tgz" | sha256sum -c -
tar -xzf "$dir/docker.tgz" -C "$dir"
rm "$dir/docker.tgz"
chmod 755 "$dir"
export PATH="$dir/docker:$PATH"
ln -sf "$dir/docker/docker" /usr/local/bin/docker
exec "$dir/docker/dockerd" "$@"
INIT
chmod 755 layer/usr/local/bin/dockerd
COPYFILE_DISABLE=1 tar -cf layer.tar -C layer etc/group usr/local/bin/dockerd
repo=$(aws ecr-public describe-repositories --repository-names roll-builder-base --query 'repositories[0].repositoryUri' --output text 2>/dev/null ||
  aws ecr-public create-repository --repository-name roll-builder-base --query repository.repositoryUri --output text)
aws ecr-public get-login-password | crane auth login public.ecr.aws -u AWS --password-stdin
crane append -b "$base" -f layer.tar -t "$repo:docker28"
