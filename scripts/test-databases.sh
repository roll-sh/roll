#!/usr/bin/env bash
# roll sqlite's and roll mysql's local gates (`pnpm test:sqlite`, `pnpm test:mysql`;
# docs/databases/README.md): clippy and every test of the product's crates and of the two both stand
# on (tenant-log, tenant-control), with what rolld, the permissions and the CLI know of it.
# roll mysql's deepest statements run a second time with hardly any stack.
#
# It runs only when something it covers changed since its last green run; `--force` runs it anyway.
# With ROLL_CODE_TEST_DATABASE set (a throwaway Postgres), the catalogs are tested on that.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib/gate.sh

product=${1:-}
case "$product" in
  sqlite) CRATES=(budget steps kept-formats tenant-log tenant-control sqlite-store sqlite-worker sqlite-server sqlite-control) ;;
  mysql) CRATES=(budget steps thread-heap kept-formats tenant-log tenant-control kv-store mysql-parser mysql-types mysql-proto mysql-engine mysql-server mysql-control) ;;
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
       crates/roll-access/src/catalog.rs docs/"$product" Cargo.toml Cargo.lock scripts/test-databases.sh scripts/kept-formats.mjs scripts/lib/gate.sh)
hash=$(hash_of "${PATHS[@]}")
if ! stale "$TARGET/.test-$product.hash" "$hash"; then
  echo "$product: unchanged since its last green run; skipping it (--force to run anyway)"
  exit 0
fi

# What is stored stays readable: the recorded files are as main has them, and nothing is written that main doesn't read.
node scripts/kept-formats.mjs

# Every test binary of the product's crates, and the CLI's own tests of its commands.
test_args() {
  [[ " ${CRATES[*]} " == *" $1 "* ]] && return 0
  [[ $1:$2:$3 == roll-cli:roll:bin ]] && { ARGS=(databases::); return 0; }
  return 1
}
# Programs of other people against roll sqlite's server, each at the version named here: libSQL's own
# JavaScript client with Drizzle, Prisma, libSQL's Go client, and two of Python's. What can't be had is said, not passed.
if [[ $product == sqlite ]]; then
  # What's installed in a directory is kept while its versions stay the same.
  packages() {
    local dir=$1
    shift
    [[ "$(cat "$dir/.versions" 2>/dev/null)" == "$*" ]] && return 0
    command -v npm >/dev/null && command -v node >/dev/null || return 1
    mkdir -p "$dir"
    npm install --prefix "$dir" --no-save --no-audit --no-fund --ignore-scripts "$@" >/dev/null && echo "$*" > "$dir/.versions"
  }
  missing=()
  if [[ -z ${ROLL_TEST_LIBSQL:-} ]]; then
    if packages "$TARGET/libsql-client" @libsql/client@0.18.0 drizzle-orm@0.45.4; then
      ROLL_TEST_LIBSQL=$(cd "$TARGET/libsql-client" && pwd)
      export ROLL_TEST_LIBSQL
    else
      missing+=("libSQL's JavaScript client and Drizzle (needs node, npm and its registry)")
    fi
  fi
  if [[ -z ${ROLL_TEST_PRISMA:-} ]]; then
    dir=$TARGET/prisma-client
    if packages "$dir" prisma@7.10.1 @prisma/client@7.10.1 @prisma/adapter-libsql@7.10.1 && cp crates/sqlite-server/tests/js/prisma/* "$dir" &&
      (cd "$dir" && export CHECKPOINT_DISABLE=1 && npx --no-install prisma generate >/dev/null &&
        npx --no-install prisma migrate diff --from-empty --to-schema schema.prisma --script > migration.sql && [[ -s migration.sql ]]); then
      ROLL_TEST_PRISMA=$(cd "$dir" && pwd)
      export ROLL_TEST_PRISMA
    else
      missing+=("Prisma (needs node, npm and its registry)")
    fi
  fi
  if [[ -z ${ROLL_TEST_GO:-} ]]; then
    mkdir -p "$TARGET/go-client"
    dir=$(cd "$TARGET/go-client" && pwd)
    if command -v go >/dev/null && (cd crates/sqlite-server/tests/go && go build -o "$dir/app" .); then
      export ROLL_TEST_GO=$dir/app
    else
      missing+=("libSQL's Go client (needs go and its module proxy)")
    fi
  fi
  if [[ -z ${ROLL_TEST_PYTHON:-} ]]; then
    dir=$TARGET/python-clients
    wanted=(libsql==0.1.11 turso_serverless==0.1.0)
    if [[ "$(cat "$dir/.versions" 2>/dev/null)" != "${wanted[*]}" ]] && python3 -m venv --clear "$dir" >/dev/null &&
      "$dir/bin/pip" install -q --disable-pip-version-check --no-deps --only-binary :all: "${wanted[@]}"; then
      echo "${wanted[*]}" > "$dir/.versions"
    fi
    if [[ "$(cat "$dir/.versions" 2>/dev/null)" == "${wanted[*]}" ]]; then
      ROLL_TEST_PYTHON=$(cd "$dir" && pwd)/bin/python
      export ROLL_TEST_PYTHON
    else
      missing+=("Python's clients (needs python3 with venv, and PyPI)")
    fi
  fi
  if ((${#missing[@]})); then
    skipped=$(printf 'sqlite: NOT TESTED against the server: %s\n' "${missing[@]}")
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
if [[ $product == mysql ]]; then
  # That a measure can't go to another thread is an example that must not compile.
  cargo test -p thread-heap --doc
  # A stack that ends ends rolld. Once more what nests, where every look at what is left of the stack gives half of
  # what it asks for: a way that takes more ends here every time, not only on a thread of just the wrong size.
  # (Never give the tests larger stacks, RUST_MIN_STACK: that hides it.)
  unset RUST_MIN_STACK
  # (A stack for every row and value takes its time: without the tests that go over many of them, or measure time.)
  slow=(a_few_rows_in_order a_statement_that_needs_too_much an_index_has_its_languages_order functions_take_from_their_statement every_plan_gives
        like_reads_the_range ordinary_statements_need_little windows_over_more_rows small_memory_changes between_bounds_that_are_no_dates
        a_query_ends_when_its_time_is_over definitions_change_under an_index_finds_numbers
        an_empty_queue_locks numbers_of_another_type long_calls_leave_the_threads nothing_stays_of_a_statement_that_has_ended)
  test_args() {
    [[ " ${CRATES[*]} " == *" $1 "* ]] || return 1
    [[ $2 == engine || $2 == programs ]] && ARGS=("${slow[@]/#/--skip=}")
    # Its others are about length, noise and time.
    [[ $2 == hostile ]] && ARGS=(depth_is_an_error height_counts damaged_statements)
    return 0
  }
  ROLL_STACK=tight RUST_CLIPPY=0 rust_tests mysql-stack --test hostile --test engine --test programs
fi
if [[ $product == mysql ]]; then
  # Each of these counts as passed above, or as no test at all.
  untested=("the random queries beside MySQL's own server (mysql-engine's random, ROLL_RANDOM_URL)"
            "what only a release build has: doubling, rv_fourth, rv_node, rv_online and rv_queue of mysql-engine")
  [[ -n ${ROLL_MYSQL_CLIENT:-} ]] || untested+=("MySQL's own command line client (mysql-server's clients, ROLL_MYSQL_CLIENT)")
  printf 'mysql: NOT TESTED here: %s\n' "${untested[@]}" >&2
fi
if [[ -n ${skipped:-} ]]; then
  # Not a whole green run: the next one tries again.
  echo "$skipped" >&2
else
  echo "$hash" > "$TARGET/.test-$product.hash"
fi
