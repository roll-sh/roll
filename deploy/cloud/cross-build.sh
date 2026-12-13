#!/usr/bin/env bash
# Run in the disposable roll CI workspace with R2 credentials scoped to sccache.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PREBUILT=$ROOT/deploy/cloud/.prebuilt
log() { echo "$*" >&2; }
die() { log "$*"; exit 1; }
compile_fleet() {
  local target=aarch64-unknown-linux-gnu dir=${CARGO_TARGET_DIR:-$ROOT/target}
  local strip_tool=strip args=() emulator=()
  export LC_ALL=C
  [[ $dir == /* ]] || dir="$ROOT/$dir"
  [[ $(uname -s)/$(uname -m) == Linux/x86_64 ]] || die "cross build requires x86_64 Linux"
  args=(--target "$target")
  dir="$dir/$target"
  strip_tool=aarch64-linux-gnu-strip
  emulator=(qemu-aarch64 -L /usr/aarch64-linux-gnu)
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-fuse-ld=mold"
  export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
  export CXX_aarch64_unknown_linux_gnu=aarch64-linux-gnu-g++
  export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
  export BINDGEN_EXTRA_CLANG_ARGS_aarch64_unknown_linux_gnu="--target=aarch64-linux-gnu -isystem /usr/aarch64-linux-gnu/include"
  export CARGO_INCREMENTAL=0 RUSTC_WRAPPER=sccache SCCACHE_IGNORE_SERVER_IO_ERROR=1
  rm -rf "$PREBUILT"
  log "building rolld and roll-fetch (fleet profile)"
  (cd "$ROOT" && cargo build --locked "${args[@]}" --profile fleet -p rolld --bin rolld -p roll-fetch --bin roll-fetch)
  local stage=$PREBUILT/stage
  mkdir -p "$stage"
  local bin
  for bin in rolld roll-fetch; do
    "$strip_tool" --strip-debug -o "$stage/$bin" "$dir/fleet/$bin"
    chmod 755 "$stage/$bin"
    # Both runtime bases are Debian trixie (glibc 2.41). Check every
    # requirement, including a future incompatible toolchain upgrade.
    readelf -h "$stage/$bin" | grep -q 'Machine:.*AArch64' || die "$bin is not arm64"
    readelf --version-info "$stage/$bin" | awk -F 'GLIBC_' '
      /Name: GLIBC_/ { split($2, v, "."); if (v[1]+0 > 2 || (v[1]+0 == 2 && v[2]+0 > 41)) bad=1 }
      END { exit bad }
    ' || die "$bin needs a newer glibc than trixie"
    log "built: $(du -h "$stage/$bin" | cut -f1) $bin; needs $(readelf -d "$stage/$bin" | awk '/NEEDED/ { gsub(/[][]/, "", $5); printf "%s ", $5 }')"
  done
  "${emulator[@]}" "$stage/rolld" --version
  "${emulator[@]}" "$stage/roll-fetch" deadline 0
  mv "$stage/rolld" "$stage/roll-fetch" "$PREBUILT/"
  rmdir "$stage"
}

compile_fleet
