#!/usr/bin/env bash
# A crate (pg-storage) or a family (pg). Let Cargo expand the package glob
# against workspace members so new services don't need a second package list.
set -euo pipefail
cd "$(dirname "$0")/.."
mode=$1
shift
if [[ ! ${1:-} =~ ^[a-zA-Z0-9_][a-zA-Z0-9_-]*$ ]]; then
  echo "usage: pnpm dev:$mode <crate or family> [cargo flags or test filter]" >&2
  exit 2
fi
package=$1
shift
targets=(--bins)
if [[ -f crates/$package/src/lib.rs || ! -f crates/$package/Cargo.toml ]]; then
  targets+=(--lib)
fi
if [[ ! -f crates/$package/Cargo.toml ]]; then
  package="$package-*"
fi
case "$mode" in
  check) exec cargo check --locked -p "$package" "$@" ;;
  test) exec cargo test --locked -p "$package" "${targets[@]}" "$@" ;;
esac
