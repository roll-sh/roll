#!/bin/sh
# The guard before a heavy step of an agent's job: return once no batch train is running
# (tests/difftest/STATUS.md, "Verification train": agents start no build or test run while the
# coordinator's train has the build CPUs).
#
#   tools/train-wait.sh        before one compile or test step
#   tools/train-wait.sh -q     before a job of several steps (quick-check): a train that is
#                              queued counts too (an active coord-queue-* unit)
#
# It returns after TRAIN_WAIT_READINGS readings (default 3) TRAIN_WAIT_SECONDS apart (default 40)
# found none. Inside a tools/heavy.sh job it gives the job's slot back when it finds a train
# (heavy.sh --park) and takes a slot again before it returns: a job parked here for a train
# holds nothing another job, or the train, could want. Free disk and the build slots
# (~/.cache/pg-engine-slot.sh) are the caller's to check, after this.
# TRAIN_WAIT_BUSY: a command that succeeds while a train runs, in place of the units (tests).
#
# Measurements (tools/lane.sh calls this before it takes its lane):
#   tools/train-wait.sh --measure     return once neither a batch train nor the full suite
#                                     (tools/full-suite.sh) runs: their load voids a measurement.
#                                     The caller ($PPID) is then marked as measuring until it
#                                     exits, and a crash or power stage of the full suite waits
#                                     for it; while it waits here it is marked as waiting, and
#                                     the full suite lets it go first before its next run
#                                     A caller inside a marked measurement (a wrapper that asked
#                                     here itself and then runs tools/lane.sh, which asks again)
#                                     doesn't wait for the full suite a second time: a head that
#                                     began in between waits for the wrapper's mark before its
#                                     crash and power stages, and the second call waited for the
#                                     head (2026-12-19: head ded6d24d73 and two measurements stood
#                                     so for 68 minutes). It still waits for a batch train.
#   tools/train-wait.sh --measuring   (the full suite's) return once no marked measurement runs.
#                                     After TRAIN_WAIT_LONG seconds of it (default 1800), and
#                                     every 10 minutes from then on, a line says so, with each
#                                     marked process, how long it has been marked and its
#                                     command; the same line is in <full>/held (beside
#                                     $TRAIN_WAIT_FULL) until the wait ends, for whoever
#                                     watches the suite: a head held that long is a
#                                     measurement that hangs, or one waiting for the suite.
#   tools/train-wait.sh --waiters     exit 0 while a measurement waits
#   tools/train-wait.sh --full        exit 0 while the full suite runs a head
#   tools/train-wait.sh --running     exit 0 while a marked measurement runs (the batch train's:
#                                     it waits for one before it starts, tools/batch-train.sh,
#                                     and says so in $TRAIN_WAIT_YIELD, default
#                                     ~/.cache/pg-engine-train/yielding; a caller inside a marked
#                                     measurement doesn't wait for a train that waits for it)
# Marks: one file per process in $PG_ENGINE_MEASURE_DIR (default ~/.cache/pg-engine-measure),
# "<pid> <start time>": a dead process's mark counts for nothing. The full suite is running
# while the process named in $TRAIN_WAIT_FULL (default ~/.cache/pg-engine-train/full/running)
# lives.
set -u
TOOLS=$(cd "$(dirname "$0")" && pwd)
MD=${PG_ENGINE_MEASURE_DIR:-$HOME/.cache/pg-engine-measure}
# "pid start-time" of a live process (/proc/<pid>/stat field 22: a reused pid is another).
# (One that has ended and waits to be reaped, state Z, is not live.)
ident() { [ -r "/proc/$1/stat" ] && sed 's/.*) //' "/proc/$1/stat" | awk -v p="$1" '$1 != "Z" {print p, $20}'; }
# Whether a mark of kind $1 (running, waiting) names a live process; dead ones' files go.
marked() {
  for f in "$MD/$1".*; do
    [ -f "$f" ] || continue
    o=$(cat "$f" 2>/dev/null)
    [ -n "$o" ] && [ "$(ident "${o%% *}")" = "$o" ] && return 0
    rm -f "$f"
  done
  return 1
}
full_running() { o=$(cat "${TRAIN_WAIT_FULL:-$HOME/.cache/pg-engine-train/full/running}" 2>/dev/null) && [ -n "$o" ] && [ "$(ident "${o%% *}")" = "$o" ]; }
# A batch train that has not begun: it waits for the running measurements (batch-train.sh).
train_yielding() { o=$(cat "${TRAIN_WAIT_YIELD:-$HOME/.cache/pg-engine-train/yielding}" 2>/dev/null) && [ -n "$o" ] && [ "$(ident "${o%% *}")" = "$o" ]; }
case ${1:-} in
  --waiters) marked waiting; exit ;;
  --full) full_running; exit ;;
  --running) marked running; exit ;;
  --measuring)
    n=0 t0=$(date +%s) said=0
    HELD=$(dirname "${TRAIN_WAIT_FULL:-$HOME/.cache/pg-engine-train/full/running}")/held
    while marked running; do
      [ $((n % 15)) = 0 ] && echo "train-wait: a measurement is running ($MD): waiting"
      w=$(( $(date +%s) - t0 ))
      if [ "$w" -ge "${TRAIN_WAIT_LONG:-1800}" ] && { [ "$said" = 0 ] || [ $((w - said)) -ge 600 ]; }; then
        said=$w
        who=
        for f in "$MD"/running.*; do
          [ -f "$f" ] || continue
          p=$(cut -d' ' -f1 "$f" 2>/dev/null)
          who="$who pid $p, marked $(( ($(date +%s) - $(stat -c %Y "$f" 2>/dev/null || date +%s)) / 60 )) min ago: $(tr '\0' ' ' <"/proc/$p/cmdline" 2>/dev/null | cut -c1-120);"
        done
        l="train-wait: the full suite has waited $((w / 60)) min for a marked measurement to end ($(date '+%H:%M')):$who"
        echo "$l"; echo "$l" >"$HELD" 2>/dev/null
      fi
      n=$((n + 1)); sleep "${TRAIN_WAIT_SECONDS:-20}"
    done
    [ "$said" = 0 ] || rm -f "$HELD"
    exit 0 ;;
  --measure)
    mkdir -p "$MD"
    # (The caller and its ancestors: one of them marked as measuring already?)
    p=$PPID ADMITTED=
    while [ -n "$p" ] && [ "$p" -gt 1 ]; do
      o=$(cat "$MD/running.$p" 2>/dev/null)
      if [ -n "$o" ] && [ "$(ident "$p")" = "$o" ]; then ADMITTED=1; break; fi
      p=$(sed 's/.*) //' "/proc/$p/stat" 2>/dev/null | awk '{print $2}')
    done
    if [ -z "$ADMITTED" ]; then
      ident $$ >"$MD/waiting.$$"
      trap 'rm -f "$MD/waiting.$$"' EXIT INT TERM
    fi
    MEASURE=1 ;;
esac
UNITS='pg-engine-batch-train*'
[ "${1:-}" = -q ] && UNITS="$UNITS coord-queue-*"
N=${TRAIN_WAIT_READINGS:-3} SECS=${TRAIN_WAIT_SECONDS:-40}
busy() {
  [ -n "${MEASURE:-}" ] && [ -z "${ADMITTED:-}" ] && full_running && return 0
  # (A batch train that has not begun and waits for the measurements, running and waiting
  # (batch-train.sh): not busy for one, whether it asks from inside a marked measurement or
  # waits here; else the train would wait for a measurement that waits for the train.)
  [ -n "${MEASURE:-}" ] && train_yielding && return 1
  if [ -n "${TRAIN_WAIT_BUSY:-}" ]; then sh -c "$TRAIN_WAIT_BUSY"; return; fi
  [ -n "$(systemctl --user list-units --no-legend --state=active $UNITS 2>/dev/null)" ]
}
q=0
while [ "$q" -lt "$N" ]; do
  if busy; then
    # A train: wait for it without this job's heavy slot.
    [ -s "${HEAVY_SLOT_FILE:-/nonexistent}" ] && exec sh "$TOOLS/heavy.sh" --park sh "$0" "$@"
    q=0
  else
    q=$((q + 1))
  fi
  [ "$q" -lt "$N" ] && sleep "$SECS"
done
# The caller measures from here on, until it exits.
[ -z "${MEASURE:-}" ] || ident "$PPID" >"$MD/running.$PPID"
exit 0
