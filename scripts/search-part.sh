#!/usr/bin/env bash
# One part of scripts/test-search.sh, with its own functions and its own minimums. (A branch for measuring only.)
set -euo pipefail
cd "$(dirname "$0")/.."
CRATES=(); for d in crates/search-*/; do CRATES+=(-p "$(basename "$d")"); done
source <(sed -n '/^# Minimum pass count for a suite/,/^if \[\[ \$unit_only == 0 \]\]/p' scripts/test-search.sh | sed '$d')
case $1 in
  clippy) cargo build "${CRATES[@]}" -p rolld -p roll-cli; cargo clippy "${CRATES[@]}" -p rolld -p roll-cli --all-targets -- -D warnings ;;
  crates) cargo test --no-fail-fast "${CRATES[@]}" -p thread-heap ;;
  rolld) cargo test --no-fail-fast -p rolld --bins --test node --test auth; cargo test --no-fail-fast -p roll-cli --bins --test search ;;
  web) $(sed -n '/^pnpm --filter dashboard exec vitest/,/tsx$/p' scripts/test-search.sh | tr -d '\\\n') ;;
  roll) yaml_suite roll target/search-yaml/roll.json ;;
  roll-os) yaml_suite roll-os target/search-yaml/roll-opensearch.json ;;
  roll-os-sql) yaml_suite roll-os-sql target/search-yaml/roll-opensearch-sql.json ;;
  extended) extended_suites; [[ ! -f target/search-yaml/roll-extended.tsv ]] || cat target/search-yaml/roll-extended.tsv ;;
  connectors) scripts/search-connectors-e2e.sh ;;
  emulators) scripts/search-repo-emulators.sh ;;
  differential) ROLL_E2E=1 cargo test -p search-server --test differential -- --nocapture ;;
  clients) tests/search/clients/run.sh ;;
  tools) tests/search/tools/run.sh ;;
esac
echo "part $1: green"
