#!/usr/bin/env bash
# The chat sanitizer's outputs through real renderers and linkifiers (docs/search/rag.md,
# "Tests"): a manual check, not part of `pnpm test:search` (it installs node packages). Needs node
# 18+ and npm; set CARGO_TARGET_DIR as you build. N (default 70000) random compositions, SEED (1).
#   tests/search/chat-renderers/run.sh
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
cd "$here/../../.."
work="${CARGO_TARGET_DIR:-target}/chat-renderers"
mkdir -p "$work"
work="$(cd "$work" && pwd)"
npm ci --silent --no-audit --no-fund --ignore-scripts --prefix "$here"
node "$here/gen.mjs" crates/search-es/tests/fixtures/chat-markup.json "$work/inputs.json"
# A test that didn't run leaves no outputs: never check a previous run's.
rm -f "$work/outputs.json"
ROLL_SANITIZE_IN="$work/inputs.json" ROLL_SANITIZE_OUT="$work/outputs.json" \
  cargo test -q -p search-es --lib xpack::chat::answer::tests::sanitize_inputs_for_renderers -- --ignored --exact
[ -s "$work/outputs.json" ] || { echo "sanitize_inputs_for_renderers didn't run: no outputs" >&2; exit 1; }
node "$here/check.mjs" "$work/inputs.json" "$work/outputs.json"
