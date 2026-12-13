#!/usr/bin/env bash
# Makes the build context of the `roll` image (deploy/cli/Dockerfile): <dir>/linux/amd64/roll and
# <dir>/linux/arm64/roll.
#
#   deploy/cli/image-context.sh <dir> cli-v0.3.0        # a release's own binaries (gh, logged in)
#   deploy/cli/image-context.sh <dir> --binary <roll>   # a roll you built, for this machine's platform
#
# From a release it downloads the two Linux tarballs and SHA256SUMS, checks each tarball against
# SHA256SUMS and its build provenance as install.sh does (release-cli.yml at refs/tags/<tag>, on a
# GitHub-hosted runner), and unpacks the binary: the image holds the released binary, byte for byte.
# `--binary` is for checking the image locally before a release exists.
set -euo pipefail
die() { echo "image-context.sh: $*" >&2; exit 1; }
[[ $# == 2 || $# == 3 ]] || die "usage: image-context.sh <dir> cli-v<version> | <dir> --binary <roll>"
dir=$1
mkdir -p "$dir"

if [[ $2 == --binary ]]; then
  [[ $# == 3 && -f $3 ]] || die "--binary needs a roll binary"
  case $(uname -m) in
    x86_64) platform=linux/amd64 ;;
    aarch64 | arm64) platform=linux/arm64 ;;
    *) die "no image platform for $(uname -m)" ;;
  esac
  install -D -m 0755 "$3" "$dir/$platform/roll"
  echo "$dir/$platform/roll"
  exit 0
fi

tag=$2
[[ ${tag#cli-v} =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ && $tag == cli-v* ]] || die "$tag isn't cli-v<version>"
repo=${GITHUB_REPOSITORY:-roll-sh/roll}
dl=$(mktemp -d)
trap 'rm -rf "$dl"' EXIT
gh release download "$tag" --repo "$repo" --dir "$dl" \
  -p roll-x86_64-unknown-linux-gnu.tar.gz -p roll-aarch64-unknown-linux-gnu.tar.gz -p SHA256SUMS
for pair in x86_64:linux/amd64 aarch64:linux/arm64; do
  tarball=roll-${pair%%:*}-unknown-linux-gnu.tar.gz platform=${pair#*:}
  want=$(awk -v f="$tarball" '$2 == f || $2 == "*" f { print $1 }' "$dl/SHA256SUMS")
  [[ $want =~ ^[0-9a-f]{64}$ ]] || die "SHA256SUMS has no checksum for $tarball"
  got=$(sha256sum "$dl/$tarball" | cut -d' ' -f1)
  [[ $got == "$want" ]] || die "$tarball doesn't match SHA256SUMS ($got, not $want)"
  gh attestation verify "$dl/$tarball" --repo "$repo" \
    --signer-workflow "$repo/.github/workflows/release-cli.yml" --source-ref "refs/tags/$tag" --deny-self-hosted-runners
  mkdir -p "$dir/$platform"
  tar -xzf "$dl/$tarball" -C "$dir/$platform" roll
  [[ -f $dir/$platform/roll && ! -L $dir/$platform/roll ]] || die "$tarball holds no roll binary"
  echo "$dir/$platform/roll"
done
