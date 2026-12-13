#!/usr/bin/env bash
# Keep the toolchain and flags local to this invocation. Use the same target/
# for every command in a compact checkout.
set -euo pipefail

automatic=0
case ${1:-} in
  --auto)
    automatic=1
    shift
    if [[ ${1:-} == --warm ]]; then
      shift
      set -- warm "$@"
    else
      set -- run "$@"
    fi ;;
  "") set -- build -p rolld -p roll-cli --bin rolld ;;
  build|check|test|run|warm) ;;
  -h|--help)
    echo "usage: roll-compact [build|check|test [Cargo arguments] | warm | run [--refresh] <products> [rolld flags]]"
    echo "warm and run reuse one private build workspace across Git worktrees."
    echo "Set ROLL_COMPACT_INCREMENTAL=0 to skip the shared incremental cache."
    echo "Without arguments, build rolld with the product gates' dependency features."
    exit 0 ;;
  *) echo "expected build, check, test, warm or run (see --help)" >&2; exit 2 ;;
esac
for arg in "$@"; do
  case $arg in
    --) break ;;
    --release|-r|--profile|--profile=*)
      echo "compact builds are for development and tests only" >&2
      exit 2 ;;
  esac
done

toolchain=${ROLL_COMPACT_TOOLCHAIN:-nightly}
if ! command -v rustup >/dev/null; then
  export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
fi
launcher="$(dirname "$0")/dev-rolld.py"
if [[ $automatic == 1 && ${ROLL_DEV_COMPACT:-1} == 0 ]]; then
  exec python3 "$launcher" --local "$@"
fi
# A probe must never download a whole toolchain into a stable-only checkout.
if ! RUSTUP_AUTO_INSTALL=0 rustup which --toolchain "$toolchain" rustc >/dev/null 2>&1; then
  if [[ $automatic == 1 && -z ${ROLL_COMPACT_TOOLCHAIN:-} ]]; then
    exec python3 "$launcher" --local "$@"
  fi
  echo "Install the compact toolchain with rustup toolchain install $toolchain --profile minimal" >&2
  exit 1
fi

# Cargo emits separate .rmeta files for pipelining. Don't store their contents
# again inside each .rlib. Hash long generic symbol names in the object files.
export CARGO_UNSTABLE_EMBED_METADATA=false
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4} RUST_TEST_THREADS=${RUST_TEST_THREADS:-4}
flags="-Zunstable-options -Csymbol-mangling-version=hashed -Cstrip=symbols"
if [[ -n ${CARGO_ENCODED_RUSTFLAGS:-} ]]; then
  export CARGO_ENCODED_RUSTFLAGS+=$'\x1f'"${flags// /$'\x1f'}"
else
  export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }$flags"
fi
if [[ $1 == run || $1 == warm ]]; then
  # A branch switch can replace files with identical mtimes and sizes.
  export CARGO_UNSTABLE_CHECKSUM_FRESHNESS=true
  # CARGO_INCREMENTAL overrides even package-specific settings. Keep the
  # default off and let the shared builder opt in only the expensive links.
  unset CARGO_INCREMENTAL
  export CARGO_PROFILE_DEV_INCREMENTAL=false
  exec rustup run "$toolchain" python3 "$launcher" --shared "$@"
fi
exec rustup run "$toolchain" cargo "$1" --locked "${@:2}"
