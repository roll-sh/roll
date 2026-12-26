#!/usr/bin/env bash
# roll sqlite's and roll mysql's local gates (`pnpm test:sqlite`, `pnpm test:mysql`;
# docs/databases/README.md): clippy and every test of the product's crates and of the two both stand
# on (tenant-log, tenant-control), with what rolld, the permissions and the CLI know of it.
#
# It runs only when something it covers changed since its last green run; `--force` runs it anyway.
# With ROLL_CODE_TEST_DATABASE set (a throwaway Postgres), the catalogs are tested on that.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib/gate.sh

product=${1:-}
case "$product" in
  sqlite) CRATES=(tenant-log tenant-control sqlite-store sqlite-worker sqlite-server sqlite-control) ;;
  mysql) CRATES=(tenant-log tenant-control kv-store mysql-parser mysql-types mysql-proto mysql-engine mysql-server mysql-control) ;;
  *) echo "usage: scripts/test-databases.sh sqlite|mysql [--force]" >&2; exit 2 ;;
esac
shift
for a in "$@"; do
  case "$a" in
    --force) gate_force=1 ;;
    *) echo "$product: unknown argument $a" >&2; exit 2 ;;
  esac
done

PATHS=("${CRATES[@]/#/crates/}" crates/pg-storage crates/code-sql crates/roll-cluster crates/rolld/src/databases.rs crates/roll-cli/src/databases.rs
       crates/roll-access/src/catalog.rs docs/"$product" Cargo.toml Cargo.lock scripts/test-databases.sh scripts/lib/gate.sh)
hash=$(hash_of "${PATHS[@]}")
if ! stale "$TARGET/.test-$product.hash" "$hash"; then
  echo "$product: unchanged since its last green run; skipping it (--force to run anyway)"
  exit 0
fi

# Every test binary of the product's crates, and the CLI's own tests of its commands.
test_args() {
  [[ " ${CRATES[*]} " == *" $1 "* ]] && return 0
  [[ $1:$2:$3 == roll-cli:roll:bin ]] && { ARGS=(databases::); return 0; }
  return 1
}
# libSQL's own JavaScript client and Drizzle against roll sqlite's server, at these versions.
if [[ $product == sqlite && -z ${ROLL_TEST_LIBSQL:-} ]]; then
  dir=$TARGET/libsql-client
  packages=(@libsql/client@0.18.0 drizzle-orm@0.45.4)
  if [[ "$(cat "$dir/.versions" 2>/dev/null)" != "${packages[*]}" ]] && command -v npm >/dev/null; then
    mkdir -p "$dir"
    npm install --prefix "$dir" --no-save --no-audit --no-fund --ignore-scripts "${packages[@]}" >/dev/null && echo "${packages[*]}" > "$dir/.versions"
  fi
  if [[ -f $dir/.versions ]] && command -v node >/dev/null; then
    ROLL_TEST_LIBSQL=$(cd "$dir" && pwd)
    export ROLL_TEST_LIBSQL
  else
    skipped="sqlite: NOT TESTED: libSQL's JavaScript client and Drizzle against the server (needs node and npm, and the npm registry)"
    echo "$skipped" >&2
  fi
fi
targets=(--lib --bin roll)
for c in "${CRATES[@]}"; do
  for t in crates/"$c"/tests/*.rs; do
    [[ -f $t ]] && targets+=(--test "$(basename "$t" .rs)")
  done
done
rust_tests "$product" "${targets[@]}"
if [[ -n ${skipped:-} ]]; then
  # Not a whole green run: the next one tries again.
  echo "$skipped" >&2
else
  echo "$hash" > "$TARGET/.test-$product.hash"
fi
