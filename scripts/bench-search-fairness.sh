#!/usr/bin/env bash
# Several tenants on one node (docs/benchmarks/search.md, "Several tenants"): one
# `search-dev --tenants N` (rolld's node limits) pinned like the size ceiling's, driven by
# scripts/bench-search-fairness.py.
#
#   scripts/bench-search-fairness.sh <search-dev binary> <work dir>
#
# Env: SERVER_CPUS (14-17,32-35), CLIENT_CPUS (10-13,28-31), MEM (8G), RUN (tenants: the output
# directory under <work dir>/out), LOCKS (files to flock for the run), EXTRA (more search-dev
# arguments), and bench-search-fairness.py's env (TENANTS, WORKERS, ALL_S, FLOOD_S, ...).
# <work dir>/data is deleted at the end.
set -uo pipefail
BIN=$(realpath "$1")
WORK=$(realpath "$2")
PY="python3 -I $(realpath "$(dirname "$0")")/bench-search-fairness.py"
DATA=$WORK/data
OUT=$WORK/out/${RUN:-tenants}
SCPU=${SERVER_CPUS:-14-17,32-35}
UNIT=bench-search-fairness-server
mkdir -p "$OUT"
exec > >(tee -a "$OUT/ctl.log") 2>&1
fd=7
for l in ${LOCKS:-}; do eval "exec $fd>$l"; flock $fd; fd=$((fd + 1)); done
echo "start $(date +%T) load $(cut -d' ' -f1-3 /proc/loadavg) free $(df -BG --output=avail "$WORK" | tail -1 | tr -dc 0-9) GB"
rm -rf "$DATA"; mkdir -p "$DATA"
trap 'systemctl --user stop $UNIT 2>/dev/null; rm -rf "$DATA"' EXIT
systemd-run --user --unit=$UNIT --collect -p MemoryMax="${MEM:-8G}" -p MemorySwapMax=0 -p LimitNOFILE=524288 \
  -E RUST_LOG="${RUST_LOG:-info}" taskset -c "$SCPU" "$BIN" --listen 127.0.0.1:59323 --data-dir "$DATA" \
  --tenants "${TENANTS:-4}" --stats-file "$OUT/node-stats.jsonl" ${EXTRA:-}
until curl -s -o /dev/null 127.0.0.1:59323/; do sleep 0.2; done
PID=$(systemctl --user show -p MainPID --value $UNIT)
CG=/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value $UNIT)
taskset -c "${CLIENT_CPUS:-10-13,28-31}" $PY "$OUT" "$PID" "$CG" "$SCPU" "$OUT/node-stats.jsonl"
rc=$?
echo "memory.peak $(cat "$CG/memory.peak" 2>/dev/null)"
echo "done rc=$rc $(date +%T)" | tee "$OUT/result"
