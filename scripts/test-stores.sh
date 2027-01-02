#!/usr/bin/env bash
# Every suite whose product keeps its records through code-sql, on one throwaway Postgres 18, as a
# fleet keeps them (on SQLite they run in each product's own gate). Then every statement written out
# in those crates is prepared on the schemas the tests made (scripts/lib/prepare-sql.py), which
# finds what only Postgres refuses where no test runs the statement.
#
#   scripts/test-stores.sh [crate…]     all of them, or only these
#
# With ROLL_CODE_TEST_DATABASE set it runs on that Postgres instead of a container of its own
# (PSQL: how to ask it, `psql <url>` by default). ROLL_TEST_JOBS: test binaries side by side.
# A suite that fails doesn't stop the others: all that failed are listed at the end.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib/gate.sh

POSTGRES_IMAGE=${ROLL_TEST_POSTGRES_IMAGE:-postgres:18-alpine}
CRATES=(roll-billing roll-notify roll-keyring tasks ci-cache pg-control nosql-control redis-control stream-broker code-preview apps-control
        roll-workspace roll-access roll-accounts roll-mcp roll-secrets roll-previews packages-control search-control
        roll-cluster code-store code-control mq-cluster tenant-control sqlite-control mysql-control)
[[ $# == 0 ]] || CRATES=("$@")
PKGS=()
for c in "${CRATES[@]}"; do PKGS+=(-p "$c"); done
[[ " ${CRATES[*]} " != *" roll-keyring "* ]] || PKGS+=(--features roll-keyring/reseal)
[[ " ${CRATES[*]} " != *" tasks "* ]] || PKGS+=(--features tasks/fleet)

# What needs Docker, AWS or an hour belongs to the product's own gate.
test_args() {
  case "$1:$2" in
    *:docker | *:throughput | *:java | *:rdkafka | *:toolkit | pg-control:e2e | mysql-control:strangers) return 1 ;;
    # (Its queues are logs of their own; only its servers are records.)
    tasks:fleet) ;;
    tasks:*) return 1 ;;
    *) [[ " ${CRATES[*]} " == *" $1 "* ]] ;;
  esac
}

if [[ -z ${ROLL_CODE_TEST_DATABASE:-} ]]; then
  docker info >/dev/null 2>&1 || { echo "stores: needs Docker running, or ROLL_CODE_TEST_DATABASE" >&2; exit 1; }
  pg=roll-stores-test-pg-$$
  trap 'docker rm -fv "$pg" >/dev/null 2>&1 || true' EXIT
  docker run -d --rm --name "$pg" --shm-size=1g -p 127.0.0.1::5432 -e POSTGRES_USER=roll -e POSTGRES_PASSWORD=roll -e POSTGRES_DB=roll \
    "$POSTGRES_IMAGE" -c max_connections=3000 -c fsync=off -c synchronous_commit=off -c full_page_writes=off >/dev/null
  port=$(docker port "$pg" 5432/tcp | head -1 | sed 's/.*://')
  for _ in $(seq 60); do docker exec "$pg" pg_isready -U roll -h 127.0.0.1 >/dev/null 2>&1 && break; sleep 1; done
  export ROLL_CODE_TEST_DATABASE="postgres://roll:roll@127.0.0.1:$port/roll?sslmode=disable"
  PSQL="docker exec -i $pg psql -U roll"
fi
export PSQL=${PSQL:-psql $ROLL_CODE_TEST_DATABASE}

red=0 began=$SECONDS
# (They wait for Postgres most of the time, so more of them run at once than where they compute.)
RUST_TEST_THREADS=${RUST_TEST_THREADS:-6} RUST_CLIPPY=0 rust_tests stores --lib --tests --no-fail-fast || red=1
echo "stores: the suites took $((SECONDS - began)) s, compiling included"
python3 scripts/lib/prepare-sql.py "${CRATES[@]}" || red=1
exit $red
