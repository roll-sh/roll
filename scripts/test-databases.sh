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
targets=(--lib --bin roll)
for c in "${CRATES[@]}"; do
  for t in crates/"$c"/tests/*.rs; do
    [[ -f $t ]] && targets+=(--test "$(basename "$t" .rs)")
  done
done
rust_tests "$product" "${targets[@]}"
echo "$hash" > "$TARGET/.test-$product.hash"
