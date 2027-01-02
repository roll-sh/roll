#!/usr/bin/env bash
# roll search test suite: build, clippy and the tests of every search-* crate plus rolld and the
# CLI, the dashboard's search helpers (vitest), then (unless --unit) the Docker-backed compatibility checks:
#   - Elastic's YAML REST suites against search-dev (scripts/search-yaml-suites.sh roll), the
#     OpenSearch suite against its opensearch dialect (roll-os), the SQL plugin's PPL suite
#     (roll-os-sql) and Elasticsearch's module and
#     x-pack suites (roll-extended, one minimum per suite), each held to a minimum pass count
#     from docs/search/compatibility.md;
#   - the gcs and azure snapshot repositories against their emulators
#     (scripts/search-repo-emulators.sh: fake-gcs-server, Azurite);
#   - the differential suite against a real Elasticsearch, when present
#     (crates/search-server/tests/differential.rs);
#   - the client matrix of unmodified official clients, when present (tests/search/clients/run.sh).
#   - the tools matrix: Kibana, OpenSearch Dashboards, Grafana and the log shippers, pinned and
#     unmodified, when present (tests/search/tools/run.sh).
#
# Only runs when something search-related changed since the last green run. `--force` runs
# regardless; `--unit` skips the Docker checks. Set ROLL_E2E_S3_BUCKET (+ ROLL_E2E_S3_ENDPOINT,
# AWS_* credentials) to run the storage and control-plane tests against S3 instead of a local
# directory, and ROLL_CODE_TEST_DATABASE (a Postgres URL) to run the catalog on Postgres.
#
#   --docker  search-control's suites (its unit tests, tests/cluster.rs and tests/control.rs) again
#             on Postgres 18, as a fleet's catalog is: a container of its own, on 127.0.0.1 only,
#             removed afterwards, with ROLL_CODE_TEST_DATABASE set for that run alone. It has a
#             stamp of its own (search-control, code-sql and roll-keyring), so it runs when one of
#             those changed even if the rest is green, and with `--unit` too. Run it after
#             touching search-control's SQL, code-sql or roll-keyring.
# ROLL_PORT / ROLL_JOBS are passed to the YAML runner (search-dev ports and processes).
#
# Pass thresholds: docs/search/compatibility.md lines of the form
#   <!-- test-search: roll >= 1234 -->
#   <!-- test-search: roll-os >= 567 -->
#   <!-- test-search: roll-os-sql >= 204 -->      (the OpenSearch SQL plugin's PPL suite)
#   <!-- test-search: lang-painless >= 89 -->      (an extended suite, crates/search-yaml/suites/extended.txt)
# (a missing line means no minimum; the counts are printed either way).
set -euo pipefail
cd "$(dirname "$0")/.."

CRATES=()
for d in crates/search-*/ crates/roll-otlp/ crates/roll-net/ crates/thread-time/; do
  CRATES+=(-p "$(basename "$d")")
done
PATHS=(crates/search-* crates/roll-otlp crates/roll-net crates/thread-heap crates/thread-time crates/snowball crates/pg-storage crates/roll-cluster crates/code-sql crates/rolld crates/roll-cli
       Cargo.toml Cargo.lock scripts/test-search.sh scripts/search-yaml-suites.sh scripts/search-repo-emulators.sh scripts/search-connectors-e2e.sh
       docs/search/compatibility.md .github/workflows/search.yml tests/search
       apps/dashboard/src/lib/search-console.ts apps/dashboard/src/lib/search-docs.ts
       apps/dashboard/src/lib/search-console.test.ts apps/dashboard/src/lib/search-docs.test.ts
       apps/dashboard/src/lib/search-playground.ts apps/dashboard/src/lib/search-playground.test.ts
       apps/dashboard/src/lib/search-chat.ts apps/dashboard/src/lib/search-chat.test.ts
       apps/dashboard/src/components/search/playground-chat.tsx apps/dashboard/src/components/search/playground-chat.test.tsx)
STAMP=target/.test-search.hash
# What the Postgres run (--docker) covers: the catalog's SQL and what it's written through.
PG_PATHS=(crates/search-control crates/code-sql crates/roll-keyring Cargo.toml Cargo.lock scripts/test-search.sh scripts/lib/gate.sh)
# Pinned by digest (tag@multi-arch index digest), as scripts/test-code.sh's.
POSTGRES_IMAGE=postgres:18-alpine@sha256:123b17998ccaf47e53b502e8c6a1e79afd8f579c6f3eec83c563da026f957395

force=0 unit_only=0 docker=0
for a in "$@"; do
  case "$a" in
    --force) force=1 ;;
    --unit) unit_only=1 ;;
    --docker) docker=1 ;;
    *) echo "unknown argument $a" >&2; exit 2 ;;
  esac
done

if command -v sha256sum >/dev/null; then SHA=(sha256sum); else SHA=(shasum -a 256); fi
# Optional paths (compatibility.md, the workflow) may not exist yet: find then exits non-zero,
# which pipefail would turn into a silent exit.
hash=$({ find "${PATHS[@]}" -type f -not -path '*/target/*' 2>/dev/null || true; } | LC_ALL=C sort | xargs "${SHA[@]}" | "${SHA[@]}" | cut -d' ' -f1)

# search-control's suites on Postgres (--docker). The runner and the stamps are the local gates'
# (scripts/lib/gate.sh), over this script's own package set: the test binaries are the ones
# `cargo test "${CRATES[@]}"` builds below, so nothing builds twice.
pg=""
if [[ $docker == 1 ]]; then
  # shellcheck source=scripts/lib/gate.sh
  source scripts/lib/gate.sh
  gate_force=$force
  PKGS=("${CRATES[@]}")
  pg_hash=$(hash_of "${PG_PATHS[@]}")
  trap '[[ -z $pg ]] || docker rm -fv "$pg" >/dev/null 2>&1 || true' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
fi
postgres_suite() {
  if ! stale "$TARGET/.test-search-pg.hash" "$pg_hash"; then
    echo "search: --docker: nothing the Postgres run covers changed since its last green run; skipping it (--force to run anyway)"
    return 0
  fi
  if ! docker info >/dev/null 2>&1; then
    echo "search: --docker needs Docker running" >&2
    exit 1
  fi
  # A fresh database each run: every test makes its own schema, and nothing is left behind.
  pg=roll-search-test-pg-$$
  docker run -d --rm --init --name "$pg" --shm-size=1g -p 127.0.0.1::5432 -e POSTGRES_USER=roll -e POSTGRES_PASSWORD=roll -e POSTGRES_DB=roll \
    "$POSTGRES_IMAGE" -c max_connections=3000 -c fsync=off -c synchronous_commit=off -c full_page_writes=off >/dev/null
  local port
  port=$(docker port "$pg" 5432/tcp | head -1 | sed 's/.*://')
  for _ in $(seq 60); do docker exec "$pg" pg_isready -U roll -h 127.0.0.1 >/dev/null 2>&1 && break; sleep 1; done
  docker exec "$pg" pg_isready -U roll -h 127.0.0.1 >/dev/null 2>&1 || { echo "search: --docker: Postgres didn't start" >&2; exit 1; }
  # Which test binaries run: search-control's alone (the package set's other crates keep no catalog).
  test_args() { [[ $1 == search-control ]]; }
  ROLL_CODE_TEST_DATABASE="postgres://roll:roll@127.0.0.1:$port/roll?sslmode=disable" RUST_CLIPPY=0 rust_tests search-pg --lib --test cluster --test control
  docker rm -fv "$pg" >/dev/null
  pg=""
  echo "$pg_hash" > "$TARGET/.test-search-pg.hash"
}

if [[ $force == 0 && -f $STAMP && "$(cat "$STAMP")" == "$hash" ]]; then
  if [[ $docker == 1 ]]; then
    postgres_suite
    echo "search: the rest: no changes since the last green run; skipping (--force to run anyway)"
    exit 0
  fi
  echo "search: no changes since the last green run; skipping (--force to run anyway)"
  exit 0
fi

cargo build "${CRATES[@]}" -p rolld -p roll-cli
cargo clippy "${CRATES[@]}" -p rolld -p roll-cli --all-targets -- -D warnings
cargo test "${CRATES[@]}"
if [[ $docker == 1 ]]; then
  postgres_suite
fi
# rolld's own tests check the flags (clap only reports a clash between flattened groups at run
# time), run rolld with every product, and classify every route; `roll search` end to end.
# Other products' CLI and daemon tests belong to their own gates.
cargo test -p rolld --bins --test node --test auth
cargo test -p roll-cli --bins --test search

# The dashboard's console completion, document helpers, playground requests, audit rows, and the
# Playground's Chat (its prompt, citations and code; the tab streaming an answer).
pnpm --filter dashboard exec vitest run src/lib/search-console.test.ts src/lib/search-docs.test.ts src/lib/search-playground.test.ts src/lib/search-audit.test.ts \
  src/lib/search-chat.test.ts src/components/search/playground-chat.test.tsx

# Minimum pass count for a suite from docs/search/compatibility.md (0 when not set).
threshold() {
  local f=docs/search/compatibility.md
  [[ -f $f ]] || { echo 0; return; }
  grep -oE "test-search: $1 >= [0-9]+" "$f" | head -1 | grep -oE '[0-9]+$' || echo 0
}

# Passed tests in a search-yaml JSON report.
passed() {
  python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["totals"]["passed"])' "$1"
}

yaml_suite() {
  local mode=$1 report=$2 min
  min=$(threshold "$mode")
  # The run exits non-zero whenever roll passes fewer tests than the real cluster's baseline,
  # which it will until it is complete: the gate is the minimum pass count below. A run that
  # fails before writing its report (a build error, search-dev not starting) must not be judged
  # on the previous run's report.
  rm -f "$report"
  scripts/search-yaml-suites.sh "$mode" --max-failures 1000000 || true
  [[ -f $report ]] || { echo "search: $mode produced no report ($report)" >&2; exit 1; }
  local n
  n=$(passed "$report")
  echo "search: YAML $mode: $n passed (minimum $min)"
  if (( n < min )); then
    echo "search: YAML $mode fell below its minimum: $n < $min (docs/search/compatibility.md)" >&2
    exit 1
  fi
}

# The extended suites (crates/search-yaml/suites/extended.txt), each held to its own minimum.
extended_suites() {
  local tsv=target/search-yaml/roll-extended.tsv suite tests es roll rest min failed=0
  rm -f "$tsv"
  scripts/search-yaml-suites.sh roll-extended -- --max-failures 0 || true
  [[ -f $tsv ]] || { echo "search: roll-extended produced no table ($tsv)" >&2; exit 1; }
  while read -r suite tests es roll rest; do
    [[ $suite == suite ]] && continue
    min=$(threshold "$suite")
    if (( roll < min )); then
      echo "search: YAML $suite fell below its minimum: $roll < $min (docs/search/compatibility.md)" >&2
      failed=1
    fi
  done <"$tsv"
  # A suite with a minimum must have run.
  for suite in $(grep -oE 'test-search: [a-z0-9.-]+ >=' docs/search/compatibility.md | awk '{print $2}'); do
    [[ $suite == roll || $suite == roll-os || $suite == roll-os-sql ]] && continue
    grep -q "^$suite	" "$tsv" || { echo "search: extended suite $suite has a minimum but didn't run" >&2; failed=1; }
  done
  (( failed == 0 )) || exit 1
  echo "search: extended YAML suites at or above their minimums"
}

if [[ $unit_only == 0 ]]; then
  if ! docker info >/dev/null 2>&1; then
    echo "search: Docker is not running; start it or pass --unit" >&2
    exit 1
  fi
  yaml_suite roll target/search-yaml/roll.json
  yaml_suite roll-os target/search-yaml/roll-opensearch.json
  yaml_suite roll-os-sql target/search-yaml/roll-opensearch-sql.json
  extended_suites
  # Connector syncs against real Postgres and MinIO.
  scripts/search-connectors-e2e.sh
  # The gcs and azure snapshot repositories against fake-gcs-server and Azurite.
  scripts/search-repo-emulators.sh
  if [[ -f crates/search-server/tests/differential.rs ]]; then
    ROLL_E2E=1 cargo test -p search-server --test differential
  fi
  if [[ -x tests/search/clients/run.sh ]]; then
    tests/search/clients/run.sh
  fi
  if [[ -x tests/search/tools/run.sh ]]; then
    tests/search/tools/run.sh
  fi
fi

# Only a full run counts as green.
if [[ $unit_only == 0 ]]; then
  mkdir -p target && echo "$hash" > "$STAMP"
fi
echo "search: all green"
