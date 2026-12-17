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
set -u
TOOLS=$(cd "$(dirname "$0")" && pwd)
UNITS='pg-engine-batch-train*'
[ "${1:-}" = -q ] && UNITS="$UNITS coord-queue-*"
N=${TRAIN_WAIT_READINGS:-3} SECS=${TRAIN_WAIT_SECONDS:-40}
busy() {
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
exit 0
