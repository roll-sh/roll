# Counting an engine's work over a window (sourced: l0probe.sh, lsm-states.sh, perf.sh, repl/lib.sh), with eperf.
#
#   engine_pid <container>       the engine's process id on this host (it is its container's first process)
#   count_open <pid> <file> <seconds> [<period>]
#       counts the process's user instructions and cycles from now on into <file>.stat; with <period> also samples it
#       into <file>.data (one per <period> cycles). Returns once it does.
#   count_close <file>           waits for the end: INSTR and CYC. To be called when what was to be counted is over:
#       fails if that took longer than the seconds.
EPERF=${EPERF:-$HERE/eperf}

engine_pid() {
  _p=$(docker inspect -f '{{.State.Pid}}' "$1") || return 1
  case $(cat "/proc/$_p/comm" 2>/dev/null) in
    roll-engine) echo "$_p" ;;
    *) echo "the first process of container $1 isn't an engine" >&2; return 1 ;;
  esac
}

# _counting <an eperf's output>: until it counts (10 s at most).
_counting() {
  _n=0
  until grep -q '^# counting' "$1" 2>/dev/null; do
    _n=$((_n + 1))
    [ $_n -lt 200 ] || { echo "perf doesn't count:" >&2; cat "$1" >&2; return 1; }
    sleep 0.05
  done
}

count_open() {
  rm -f "$2.stat" "$2.rec" "$2.data"
  "$EPERF" stat "$1" "$3" > "$2.stat" 2>&1 &
  COUNT_PID=$!
  COUNT_REC=
  if [ -n "${4:-}" ]; then
    "$EPERF" record "$1" "$3" "$2.data" "$4" > "$2.rec" 2>&1 &
    COUNT_REC=$!
    _counting "$2.rec" || return 1
  fi
  _counting "$2.stat"
}

count_close() {
  _late=
  # (Its counts are written: the window is over.)
  ! grep -q 'instructions:u' "$1.stat" || _late=1
  wait "$COUNT_PID" || { cat "$1.stat" >&2; return 1; }
  [ -z "$COUNT_REC" ] || wait "$COUNT_REC" || { cat "$1.rec" >&2; return 1; }
  [ -z "$_late" ] || { echo "what was counted took longer than the window: more seconds" >&2; return 1; }
  # shellcheck disable=SC2034
  INSTR=$(awk -F, '$3 == "instructions:u" {print $1}' "$1.stat") CYC=$(awk -F, '$3 == "cycles:u" {print $1}' "$1.stat")
}
