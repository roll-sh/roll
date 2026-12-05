#!/usr/bin/env bash
# Searches ahead of bulk (docs/benchmarks/search.md, "Searches ahead of bulk"): runs
# scripts/bench-search-busy.py once per arm against one search-dev, pinned like the size ceiling's.
#
#   scripts/bench-search-busy.sh <search-dev binary> <work dir> <label> [ENV=value ...] [-- <label> ENV=value ...]
#
# Each arm is a label and its env (RATE, REFRESH, EXT_REFRESH_S, ...); results go to
# <work dir>/busy.jsonl. Env: SERVER_CPUS (14-17,32-35), CLIENT_CPUS (10-13,28-31), MEM (8G),
# LOCKS (files to flock for the run), EXTRA (more search-dev arguments), SERVER_ENV (the server's
# environment, space-separated K=V).
set -uo pipefail
BIN=$(realpath "$1"); WORK=$(realpath "$2"); shift 2
PY="python3 -I $(realpath "$(dirname "$0")")/bench-search-busy.py"
UNIT=bench-search-busy-server
mkdir -p "$WORK"
fd=7
for l in ${LOCKS:-}; do eval "exec $fd>$l"; flock $fd; fd=$((fd + 1)); done
rm -rf "$WORK/data"; mkdir -p "$WORK/data"
senv=(); for e in ${SERVER_ENV:-}; do senv+=(-E "$e"); done
systemd-run --user --unit=$UNIT --collect -p MemoryMax="${MEM:-8G}" -p MemorySwapMax=0 -p LimitNOFILE=524288 "${senv[@]}" \
  taskset -c "${SERVER_CPUS:-14-17,32-35}" "$BIN" --listen 127.0.0.1:59322 --data-dir "$WORK/data" ${EXTRA:-}
trap 'systemctl --user stop $UNIT 2>/dev/null; rm -rf "$WORK/data"' EXIT
until curl -s -o /dev/null 127.0.0.1:59322/; do sleep 0.2; done
while [ $# -gt 0 ]; do
  label=$1; shift; envs=()
  while [ $# -gt 0 ] && [ "$1" != -- ]; do envs+=("$1"); shift; done
  [ $# -gt 0 ] && shift
  env "${envs[@]}" taskset -c "${CLIENT_CPUS:-10-13,28-31}" $PY "$WORK/busy.jsonl" "$label" || exit 1
done
