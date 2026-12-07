#!/usr/bin/env bash
# roll search's size ceiling (docs/benchmarks/search.md, "Size ceiling"): one index grown by bulk
# indexing for a capped time, with query benches at store-size checkpoints, then cold starts and
# a bench with nothing writing at the final size (scripts/bench-search-size.py).
#
#   scripts/bench-search-size.sh <search-dev binary> <work dir>
#
# The server runs in a `systemd-run --user` unit (its own cgroup: a memory limit, and the memory
# and CPU the harness reads), pinned with taskset; the clients run pinned to other CPUs.
# Env: SERVER_CPUS (14-17,32-35), CLIENT_CPUS (10-13,28-31), MEM (8G), RUN (run1: the output
# directory under <work dir>/out), LOCKS (files to flock for the run: a shared host's CPU lanes),
# EXTRA (more search-dev arguments), SKIP_INGEST=1 (only the cold starts and the quiet bench, on
# an existing data directory), SKIP_COLD=1 (no cold starts), KEEP_DATA=1 (keep <work dir>/data
# afterwards), and
# bench-search-size.py run's env (CAP_S, CHECKPOINTS_GIB, MAX_DATA_GIB, MIN_FREE_GIB, RATE, ...).
# The data directory (<work dir>/data) holds the index about 2.5 times (the local cache, and the
# objects directory with the WAL and merged-away segments garbage collection hasn't taken yet):
# the run starts only with MAX_DATA_GIB + MIN_FREE_GIB free, and deletes it at the end.
set -uo pipefail
BIN=$(realpath "$1")
WORK=$(realpath "$2")
PY="python3 -I $(realpath "$(dirname "$0")")/bench-search-size.py"
DATA=$WORK/data
OUT=$WORK/out/${RUN:-run1}
SCPU=${SERVER_CPUS:-14-17,32-35}
CCPU=${CLIENT_CPUS:-10-13,28-31}
MEM=${MEM:-8G}
UNIT=bench-search-size-server
mkdir -p "$OUT"
exec > >(tee -a "$OUT/ctl.log") 2>&1
fd=7
for l in ${LOCKS:-}; do eval "exec $fd>$l"; flock $fd; fd=$((fd + 1)); done
# Room for the data directory's cap on top of the free space the run must leave.
need=$(( ${MIN_FREE_GIB:-60} + ${MAX_DATA_GIB:-30} ))
free=$(df -BG --output=avail "$WORK" | tail -1 | tr -dc 0-9)
if [ "${SKIP_INGEST:-}" != 1 ] && [ "$free" -lt "$need" ]; then echo "only ${free} GB free, need ${need}"; exit 1; fi
echo "start $(date +%T) load $(cut -d' ' -f1-3 /proc/loadavg) free ${free} GB"
start_server() {
  systemd-run --user --unit=$UNIT --collect -p MemoryMax="$MEM" -p MemorySwapMax=0 -p LimitNOFILE=524288 \
    -E RUST_LOG="${RUST_LOG:-info}" taskset -c "$SCPU" "$BIN" --listen 127.0.0.1:59321 --data-dir "$DATA" ${EXTRA:-}
}
stop_server() {
  systemctl --user stop $UNIT
  while systemctl --user is-active -q $UNIT; do sleep 0.5; done
}
trap 'systemctl --user stop $UNIT 2>/dev/null' EXIT
if [ "${SKIP_INGEST:-}" != 1 ]; then
  rm -rf "$DATA"; mkdir -p "$DATA"
  start_server
  until curl -s -o /dev/null 127.0.0.1:59321/; do sleep 0.2; done
  PID=$(systemctl --user show -p MainPID --value $UNIT)
  CG=/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value $UNIT)
  echo "server pid $PID cgroup $CG"
  taskset -c "$CCPU" $PY run "$OUT" "$PID" "$CG" "$SCPU" "$DATA"
  echo "ingest done rc=$? $(date +%T) memory.peak $(cat "$CG/memory.peak" 2>/dev/null)"
  stop_server
fi
# Cold starts at the final size: (a) a restart on the same data directory (segments in the local
# cache, and likely still in the page cache); (b) the local cache emptied, so every segment comes
# from the object store (with no --s3-bucket, <data>/objects on the same disk: a lower bound).
for i in 1 2; do
  [ "${SKIP_COLD:-}" = 1 ] && break
  t=$(date +%s.%N); start_server
  taskset -c "$CCPU" $PY coldstart "a-restart-$i" "$t" | tee -a "$OUT/coldstart.jsonl"
  stop_server
done
for i in 1 2; do
  [ "${SKIP_COLD:-}" = 1 ] && break
  rm -rf "$DATA/cache"
  t=$(date +%s.%N); start_server
  taskset -c "$CCPU" $PY coldstart "b-empty-cache-$i" "$t" | tee -a "$OUT/coldstart.jsonl"
  stop_server
done
# The checkpoint bench again on the final index with nothing writing and no merge running.
start_server
until curl -s -o /dev/null 127.0.0.1:59321/; do sleep 0.2; done
taskset -c "$CCPU" $PY bench "$OUT" quiet
stop_server
$PY summary "$OUT" > "$OUT/summary.md"
[ "${KEEP_DATA:-}" = 1 ] || rm -rf "$DATA"
echo "done $(date +%T)" | tee "$OUT/result"
