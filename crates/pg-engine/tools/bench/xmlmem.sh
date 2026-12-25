#!/bin/sh
# Helper for xml.sh, run by psql's \! inside the psql container, which shares the server container's processes.
#
#   xmlmem.sh reset <backend pid>   reset the server process's peak RSS, remember RSS and CPU
#   xmlmem.sh read <backend pid>    print "<peak MB over the reset> <CPU ms since the reset>"
#
# The server process is the engine (its container's first: every session a thread), or PostgreSQL's backend
# (XB_SIDE=pg).
set -eu
kb() { awk -v k="$2:" '$1 == k {print $2}' "/proc/$1/status"; }
ticks() { awk '{print $14 + $15}' "/proc/$1/stat"; }
st=${XB_STATE:-/tmp/xmlmem}
if [ "$XB_SIDE" = pg ]; then p=$2; else p=1; fi
case $1 in
reset)
  echo 5 > "/proc/$p/clear_refs"
  echo "$(kb "$p" VmRSS) $(ticks "$p")" > "$st.$2"
  ;;
read)
  read -r rss t0 < "$st.$2"
  hwm=$(kb "$p" VmHWM)
  t1=$(ticks "$p")
  tck=$(getconf CLK_TCK)
  awk -v h="$hwm" -v r="$rss" -v a="$t0" -v b="$t1" -v c="$tck" \
    'BEGIN { printf "MEM %.1f %.0f\n", (h - r) / 1024, (b - a) * 1000 / c }'
  ;;
esac
