#!/bin/sh
# Run heavy jobs (cargo build/test/clippy, a regress or golden run) a few at a time across all
# agents on this machine, and keep the disk from filling up.
#
#   crates/pg-engine/tools/heavy.sh cargo test -p pg-engine --test golden
#
# Several builds running at once ran a machine out of RAM; these slots cap concurrent heavy
# jobs (HEAVY_SLOTS, default 1) however many agents are reading and editing. A number in
# $LOCK.slots overrides HEAVY_SLOTS for every agent at once, and is re-read while waiting.
#
# A slot is for work, not for waiting. A job that waits for the batch train inside this script
# (a chain of steps with a guard before each) kept its slot for hours, and the train, which
# asked for a slot too, waited for jobs that waited for it (20261217-224952: all six held).
#   HEAVY_NO_SLOT=1   takes no slot (the rest applies: the worktree's lock, the disk, the caches,
#                     the caps, nice). The batch train's: one train runs at a time by its own
#                     lock, and agents start no heavy step while it does.
#   heavy.sh --park <command...>   inside a job: run the command with the job's slot given
#                     back, and take a slot again when it returns (its exit status kept).
#                     tools/train-wait.sh, the guard, waits for a train this way.
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
LOCK=${HEAVY_LOCK:-/tmp/pg-engine-heavy.lock}
slots() { cat "$LOCK.slots" 2>/dev/null || echo "${HEAVY_SLOTS:-1}"; }
# Slot 1 is $LOCK itself, so a single-slot run shares the lock with older copies of this script.
slot_path() { if [ "$1" -eq 1 ]; then echo "$LOCK"; else echo "$LOCK.$1"; fi; }
# Take a slot for the job whose heavy.sh has pid $1: $HELD.
take_slot() {
  HELD=
  while [ -z "$HELD" ]; do
    i=1
    SLOTS=$(slots)
    while [ "$i" -le "$SLOTS" ]; do
      S=$(slot_path "$i")
      if mkdir "$S" 2>/dev/null; then HELD=$S; break; fi
      # Take over a slot whose holder died (its pid read: a slot given back meanwhile has none).
      if p=$(cat "$S/pid" 2>/dev/null) && [ -n "$p" ] && ! kill -0 "$p" 2>/dev/null; then rm -rf "$S"; continue; fi
      i=$((i + 1))
    done
    [ -n "$HELD" ] || sleep "${HEAVY_POLL:-5}"
  done
  echo "$1" > "$HELD/pid"
}
if [ "${1:-}" = --park ]; then
  shift
  # (Outside a job, or in one that has no slot: nothing to give back.)
  S=$(cat "${HEAVY_SLOT_FILE:-/nonexistent}" 2>/dev/null) || S=
  [ -n "$S" ] || exec "$@"
  rm -rf "$S"; : >"$HEAVY_SLOT_FILE"
  "$@"; rc=$?
  take_slot "$HEAVY_PID"; echo "$HELD" >"$HEAVY_SLOT_FILE"
  exit $rc
fi
# Hold the worktree lock before taking a machine slot or pruning Cargo's live caches.
mkdir -p "$ROOT/target" || exit $?
exec 9>"$ROOT/target/.heavy.lock"
flock -x 9 || exit $?
# Full debuginfo makes every test binary ~400 MB and a worktree's target ~15 GB; line tables
# keep backtraces and gdb stacks readable at a fraction of that. Set it to override.
: "${CARGO_PROFILE_DEV_DEBUG:=line-tables-only}"
export CARGO_PROFILE_DEV_DEBUG
MIN_FREE_GB=${HEAVY_MIN_FREE_GB:-30}
MAX_INCREMENTAL_GB=${HEAVY_MAX_INCREMENTAL_GB:-3}
free_gb() { df -Pk "$ROOT" | awk 'NR==2 {print int($4/1048576)}'; }
# Don't start a build that could fill a shared disk; wait for space instead.
WAITED=0
while [ "$(free_gb)" -lt "$MIN_FREE_GB" ]; do
  [ $((WAITED % 300)) -eq 0 ] && echo "heavy.sh: $(free_gb)G free (< ${MIN_FREE_GB}G), waiting for disk space" >&2
  sleep 30; WAITED=$((WAITED + 30))
done
# The job's slot, by name in a file: --park gives it back and takes another.
HEAVY_SLOT_FILE=$ROOT/target/.heavy.slot.$$ HEAVY_PID=$$
export HEAVY_SLOT_FILE HEAVY_PID
: >"$HEAVY_SLOT_FILE"
trap 'S=$(cat "$HEAVY_SLOT_FILE" 2>/dev/null); [ -z "$S" ] || rm -rf "$S"; rm -f "$HEAVY_SLOT_FILE"' EXIT INT TERM
if [ -z "${HEAVY_NO_SLOT:-}" ]; then take_slot $$; echo "$HELD" >"$HEAVY_SLOT_FILE"; fi
# macOS split debuginfo leaves every build's .o files in target/debug/deps and cargo never
# removes them (1.5 million files, ~500 GB, once). Keep only recent ones.
find "$ROOT/target/debug/deps" -name '*.o' -mmin +240 -delete 2>/dev/null
# Incremental caches keep every old session's data; drop them when they grow past
# HEAVY_MAX_INCREMENTAL_GB or the disk gets low.
# `verify` (tools/quick-check.sh's profile) is incremental too: its cache of the engine alone is
# ~4 GB, so it has a cap of its own (HEAVY_MAX_VERIFY_INCREMENTAL_GB).
for prof in debug verify; do
  INC="$ROOT/target/$prof/incremental"
  INC_GB=$(du -sk "$INC" 2>/dev/null | awk '{print int($1/1048576)}')
  FREE_GB=$(free_gb)
  CAP=$MAX_INCREMENTAL_GB
  [ $prof = verify ] && CAP=${HEAVY_MAX_VERIFY_INCREMENTAL_GB:-12}
  if [ "${INC_GB:-0}" -ge "$CAP" ] || [ "${FREE_GB:-0}" -lt $((MIN_FREE_GB + 15)) ]; then
    rm -rf "$INC"
    echo "heavy.sh: incremental ${INC_GB:-0}G, ${FREE_GB}G free, cleared target/$prof/incremental" >&2
  fi
done
# The machine is shared: heavy jobs run at the lowest priority, and a number in $LOCK.jobs caps
# cargo's build jobs and each test binary's threads for every agent at once (test binaries
# otherwise start one thread per core). An explicit RUST_TEST_THREADS below the cap is kept.
JOBS=$(cat "$LOCK.jobs" 2>/dev/null)
if [ -n "$JOBS" ]; then
  CARGO_BUILD_JOBS=$JOBS
  [ "${RUST_TEST_THREADS:-$JOBS}" -gt "$JOBS" ] && RUST_TEST_THREADS=$JOBS
  : "${RUST_TEST_THREADS:=$JOBS}"
  export CARGO_BUILD_JOBS RUST_TEST_THREADS
fi
# (Without the worktree lock's descriptor: a process the job leaves running, a harness's engine
# say, held the lock after the job, and the next job of this worktree waited for it for good:
# a train's second pass stood 29 minutes on 2026-12-18. This script holds it until it ends.)
nice -n "${HEAVY_NICE:-19}" "$@" 9>&-
