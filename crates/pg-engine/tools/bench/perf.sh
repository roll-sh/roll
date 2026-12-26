#!/bin/sh
# Profile a running engine, in a container of its own (run.sh starts it so), with perf on the host (eperf).
#
#   tools/bench/perf.sh record <container> <secs> [out]   # samples with call graphs, into $BENCH_DATA/perf
#   tools/bench/perf.sh stat <container> <secs>           # user instructions and cycles
#   tools/bench/perf.sh report [out] [args...]            # perf report --stdio
#
# BENCH_DATA is under ~/.cache. Build the engine with CARGO_PROFILE_RELEASE_DEBUG=line-tables-only and frame
# pointers (RUSTFLAGS=-Cforce-frame-pointers=yes) for readable stacks.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
if [ -z "${BENCH_SG:-}" ] && ! docker info >/dev/null 2>&1; then
  q=""; for a in "$0" "$@"; do q="$q '$(printf '%s' "$a" | sed "s/'/'\\\\''/g")'"; done
  BENCH_SG=1 exec sg docker -c "BENCH_SG=1 sh $q"
fi
. "$HERE/count.sh"
DATA=${BENCH_DATA:-$HOME/.cache/a36}
mkdir -p "$DATA/perf"
[ $# -ge 1 ] || { sed -n '2,6p' "$0"; exit 2; }
cmd=$1; shift
case $cmd in
record) pid=$(engine_pid "$1"); "$EPERF" record "$pid" "$2" "$DATA/perf/${3:-perf.data}" ;;
stat) pid=$(engine_pid "$1"); "$EPERF" stat "$pid" "$2" ;;
report)
  out=${1:-perf.data}; shift || true
  "$EPERF" report "$DATA/perf/$out" "$@"
  ;;
*) echo "unknown command $cmd" >&2; exit 2 ;;
esac
