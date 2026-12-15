#!/usr/bin/env bash
# Writes the SPDX SBOM of a release asset or of one platform of a pushed release image:
#
#   deploy/cli/sbom.sh <asset> <version> <out.spdx.json>     # roll-<target>.tar.gz or .zip, rolld-<target>.tar.gz
#   deploy/cli/sbom.sh --image <name>@sha256:<digest> <platform> <out.spdx.json>
#
# syft (pinned below, checked against its release's checksum) reads the dependency list that
# `cargo auditable build` embeds in roll and rolld: the crates compiled into that binary, for its
# target, with the features it was built with. Cargo.lock lists the whole workspace's crates, and
# `cargo metadata`, which cargo-cyclonedx and cargo-sbom read, resolves a package's graph apart from
# the build: for roll it adds 27 proc macros (syn, serde_derive, …) the binary doesn't link, and it
# describes the source, not the file that was shipped. In an image it also reads Go's build info (the operator, the CSI
# provider) and the base image's Debian packages. It fails when it finds no crate or Go module: a
# binary built without cargo-auditable holds no dependency list, and an empty SBOM says nothing.
set -euo pipefail
die() { echo "sbom.sh: $*" >&2; exit 1; }

syft_version=1.57.2
case $(uname -s)-$(uname -m) in
  Linux-x86_64) arch=amd64 sum=ad92bd3ec1b94a3df01d4d0aec199afa9c42b72e86da436ff5f837914d32706b ;;
  Linux-aarch64) arch=arm64 sum=8efe605309c98798e1ee0cffdcf8c05ca26819b4cd44c0b03650f1e963e9bdb6 ;;
  *) die "no pinned syft for $(uname -sm)" ;;
esac
tool=${RUNNER_TEMP:-${XDG_CACHE_HOME:-$HOME/.cache}}/syft-$syft_version-$arch
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if [[ ! -x $tool/syft ]]; then
  tarball=syft_${syft_version}_linux_$arch.tar.gz
  curl -fsSL --retry 3 -o "$work/$tarball" "https://github.com/anchore/syft/releases/download/v$syft_version/$tarball"
  got=$(sha256sum "$work/$tarball" | cut -d' ' -f1)
  [[ $got == "$sum" ]] || die "$tarball is $got, not syft $syft_version's $sum"
  mkdir -p "$work/syft"
  tar -xzf "$work/$tarball" -C "$work/syft" syft
  mkdir -p "$(dirname "$tool")"
  # Another run may have put it there first: theirs is the same checked file.
  mv -T "$work/syft" "$tool" 2>/dev/null || [[ -x $tool/syft ]] || die "couldn't install syft in $tool"
fi
syft() { SYFT_CHECK_FOR_APP_UPDATE=false "$tool/syft" "$@"; }

if [[ ${1-} == --image ]]; then
  [[ $# == 4 && $2 =~ ^[^@]+@sha256:[0-9a-f]{64}$ && $3 == */* ]] || die "usage: sbom.sh --image <name>@sha256:<digest> <os/arch> <out>"
  ref=$2 platform=$3 out=$4
  # The registry's copy, by digest (docker login's credentials): what was pushed, not a local image.
  syft scan "registry:$ref" --platform "$platform" -o "spdx-json=$out"
else
  [[ $# == 3 && -f $1 ]] || die "usage: sbom.sh <asset> <version> <out>"
  asset=$1 version=$2 out=$3
  name=$(basename "$asset")
  mkdir "$work/unpacked"
  case $name in
    *.tar.gz) tar -xzf "$asset" -C "$work/unpacked" ;;
    *.zip) python3 -I -m zipfile -e "$asset" "$work/unpacked" ;;
    *) die "$name is neither a .tar.gz nor a .zip" ;;
  esac
  mapfile -t files < <(find "$work/unpacked" -mindepth 1)
  [[ ${#files[@]} == 1 && -f ${files[0]} && ! -L ${files[0]} ]] || die "$name holds ${#files[@]} entries, not one binary"
  syft scan "file:${files[0]}" --source-name "$name" --source-version "$version" -o "spdx-json=$out"
fi

crates=$(jq '[.packages[].externalRefs[]? | select(.referenceType == "purl") | .referenceLocator
  | select(startswith("pkg:cargo/") or startswith("pkg:golang/"))] | length' "$out")
[[ $crates -gt 0 ]] || die "$out lists no crate or Go module: was the binary built with cargo auditable?"
echo "$out: $(jq '.packages | length' "$out") packages, $crates of them crates or Go modules"
