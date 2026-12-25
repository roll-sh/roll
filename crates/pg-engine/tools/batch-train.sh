#!/bin/sh
# ONE verification train for many agents' changes (tests/difftest/STATUS.md, "Verification
# train"). The coordinator starts it; agents hand in candidates and never run the full train.
#
#   crates/pg-engine/tools/batch-train.sh cand/a238 cand/a240 cand/a241
#
# A candidate is a branch (on origin, else local) whose commits since its merge base with origin's
# branch are one agent's change, rebased by that agent and green on tools/quick-check.sh. The
# script returns at once: the train runs detached in a systemd user unit (a session restart
# doesn't stop it), one batch at a time (a mkdir lock; a second batch waits for it), under
# `sg docker`, and writes <run>/result when done:
#   1. a worktree at origin's head ($BT_HOME/wt); each candidate's commits cherry-picked in the
#      given order (one that conflicts is left out and reported)
#   2. tools/verification-train.sh once on the combination
#   3. green: the combination pushed with tools/push.sh (a guarded fast-forward), and its clippy
#      warnings kept for quick-check ($BT_HOME/clippy/<head>.txt)
#   4. red: the failing stages (and only the failing tests) run again on the whole combination
#      (a failure that doesn't come back is a flake: everything lands); otherwise on prefixes of
#      it, halving, to find the first candidate at fault; that one is left out, the rest run the
#      failing stages again and land when green (repeated for a second culprit)
#      Before the halving, when the failing tests point at ONE candidate (its changed paths map
#      to a failing test binary by quick-check's path map, or to the crash step for a failing
#      crash or power stage; QC_MAP=1), the failing stages run on the combination without that
#      one: green, it is the one at fault and the rest lands, in one pass where the halving and
#      the pass after it take log2(n) + 1; red, the halving goes on as if it had not been tried.
#      "suspect <candidate> ..." in the result says which and how it went.
# <run>/result: for each red pass "train <head> + <candidates> (pass N): failing <stages>" and the
# failing stages' status lines and first failing tests with their messages (why: N newly
# differing units and which, the tests' names and panics, "engine did not start"); "infra (pass
# N): ..." for each reference suite run again because its engine did not start (a port taken for
# a moment: infrastructure, retried within the pass, not a failure); "flake <stage> <test>: <message>
# (<k> in the ledger)" for each test that failed and then passed on the same combination;
# "candidate <branch> landed|conflict|empty|failed <stage> <detail>|held"; then "pushed <sha>" or
# "pushed nothing", then "exit 0" (something landed or nothing to land) or "exit 1".
# Every pass keeps its logs in <run>/pass.<N>/ (status, stage logs, *.fails, the reports and
# engine logs of regress, isolation and pg_dump_tap).
#
# The flake ledger, $BT_HOME/flakes.tsv: one line per flake ("<date>\t<head>\t<stage>\t<test>\t
# <message>"), so a test that flakes again and again shows. When a flake brings one test to
# BT_FLAKE_LIMIT (default 3) uncommented lines, the batch lands nothing ("candidate ... held") until
# someone has looked at it: fix the test or the bug, then comment its lines out with "#".
#
# Environment: BT_HOME (default ~/.cache/pg-engine-train: worktree, lock, runs, train directory,
# flake ledger), BT_PREFIX (containers, default bt; made with tools/ref-containers.sh), BT_PORTS
# (preferred ports: regress, isolation, pg_dump, isolation reference; default none: the train takes
# free ones below the ephemeral range, tools/ports.sh), BT_CPUS (default the build CPUs
# 0-5,18-23), BT_DRY=1 (train and judge, push nothing), BT_KEEP_TARGET=1 (keep the worktree's
# whole build for the next batch), BT_KEEP_DEPS=0 (delete the whole build after a batch, as
# before agent 363), BT_DEPS_MAX_MB (default 4096), BT_TRAIN_SCRIPT (another train script, to
# test this one).
#
# After a batch the build of what the repository holds goes (pg-engine in every profile, and the
# crates it takes by path: pg-icu, pg-snowball, vendor/crossbeam-skiplist; `cargo clean -p`), so
# every batch compiles those afresh, without incremental caches. The dependencies the lock file
# pins (the registry's and git's, ~265 units a profile) stay in $BT_HOME/wt/target for the next
# batch: cargo builds one again when its version, features, flags or the compiler change. They
# were 8.8 minutes of a train at heavy.sh's 2 jobs (20261217-201145: the engine's lib started
# 528 s in). When the kept build passes BT_DEPS_MAX_MB (old versions beside new ones) or the
# clean fails, all of it goes (and when the machine's cleanup of idle target directories took
# it, the next batch builds everything, as before). ICU4C (crates/pg-icu builds it from source:
# 5.7 minutes for each of the train's three profiles, which found no CACHEDIR.TAG in a target
# heavy.sh made and so cached nothing across them) is built once under
# $BT_HOME/icu4c/<hash of pg-icu's build.rs>, the newest kept.
#
# The train's own caps, $BT_HOME/caps: lines "jobs N" (each cargo's build jobs, TRAIN_JOBS),
# "threads N" (each test binary's threads, TRAIN_THREADS) and "pool N" (test binaries at once in
# tests and in checked, TRAIN_POOL), read before each pass. A line that is missing leaves
# heavy.sh's cap (its $LOCK.jobs, for every agent's heavy job) and one binary at a time.
# Two more lines: "crash N" (the threads each crash stage runs its 30 seeds on, TRAIN_CRASH_JOBS;
# missing: one seed after another) and "refs 1" (regress, isolation and pg_dump_tap one after
# another, TRAIN_REF_POOL; missing: side by side).
#
# Two tiers since 2026-12-18 (the user; tools/train-tiers.sh has the stage lists). The train a
# batch passes to land is the GATE: one build of the engine with the lib's unit tests, clippy,
# every crate test binary and the regression suite. The rest (the assertions build's tests, the
# crash and power stages, isolation, pg_dump_tap) is tools/full-suite.sh's, which this script
# starts after a landing: it runs on origin's head, off the landing path, and takes a candidate
# that broke it back out with a revert. BT_STAGES=<stages> (say every stage) is the gate of one
# batch instead; BT_FULL=0 starts no full suite. Each landing leaves $BT_HOME/landed/<head>:
# "base <origin before>" and a line "<candidate> <its commits as landed>" each, which the full
# suite reads to tell candidates apart.
# "wide 1": the tests stage's test binaries may also run on the measurement lanes' CPUs
# (BT_WIDE_CPUS, default 6-17,24-35: tools/lane.sh's three lanes), when no measurement is marked
# as running as the stage starts (TRAIN_WIDE_CPUS, tools/verification-train.sh). The train's own
# CPUs are the ones every agent's builds use, and its tests waited for a CPU nearly half the
# time there; a measurement cannot begin while a train runs, and the one a train did not wait
# out (BT_MEASURE_WAIT) keeps the stage where it was. A trial (2026-12-19): the pass's
# cpus.log says what each stage ran on.
# Three gates with it: tests 179, 205 and 209 s where nine without took 214 to 286, on 11 CPUs
# with a task waiting 6 to 15% of the time (8.4 and 46% before). "widepool N": the pool of a
# stage that does run there too (TRAIN_WIDE_POOL); "pool" stays the full suite's and that of a
# stage a measurement keeps on the train's CPUs.
# More caps lines: "nice N" (the train's priority, tools/heavy.sh's HEAVY_NICE; 19 without) and
# "groups 1": the regress stage runs each `test:` line's files side by side on both servers, as
# pg_regress runs its schedule (PGREGRESS_GROUPS, tests/harness/regress.rs): 102 s for 297
# on 2026-12-19, and the one place the engine is seen under concurrent sessions' DDL. Two
# runs in a row matched the schedule's order unit for unit before it was switched on; a unit
# that differs only so is a finding (it goes the way of any failing unit: the batch's second
# pass, and a flake's line in the result and the ledger when it does not come back).
# "incremental 1": the gate builds as an agent's quick-check does, on the build the last gate
# left in $BT_HOME/wt/target (TRAIN_INCREMENTAL): 1 to 3 minutes where a build from nothing is
# 11 to 12. That build then stays between batches (up to BT_GATE_MAX_MB, 25000; a unit,
# pg-engine-gate-keepalive, touches it every 110 s so the machine's cleanup of idle targets
# leaves it; BT_KEEPALIVE=0: no unit); a gate that finds none builds from nothing once. A build
# from nothing is then proved by the full suite, minutes after the landing.
# And "weight N": the CPU weight of the train's unit (systemd's CPUWeight, 100 without). On this
# machine the CPU controller shares a busy CPU between the user's units by weight, whatever the
# processes' nice values inside them, so `nice` alone does not put a gate ahead of 30 other
# units' work; "fullweight N" is the full suite's (tools/full-suite.sh).
set -u
BRANCH=docs/postgres-architecture-strategy
H=${BT_HOME:-$HOME/.cache/pg-engine-train}
P=${BT_PREFIX:-bt}
PORTS=${BT_PORTS:-}
CPUS=${BT_CPUS:-0-5,18-23}
SELF=$(cd "$(dirname "$0")" && pwd)/batch-train.sh
REPO=$(cd "$(dirname "$0")/../../.." && pwd)
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/usr/bin:/bin"
. "$(dirname "$SELF")/train-tiers.sh"
GATE=${BT_STAGES:-$TIER_GATE}
[ $# -gt 0 ] || { echo "usage: batch-train.sh <candidate branch>..." >&2; exit 2; }

# No measurement during a batch train (the user's rule): agents' measurements wait for a train
# (tools/train-wait.sh --measure), but a train began beside one already running (2026-12-19:
# two trains started 2 minutes into a lane's pair). A marked running measurement is waited
# for before the train touches anything, BT_MEASURE_WAIT seconds at most (600): then the train
# starts beside it and says so. While it waits, $H/yielding names this process: a wrapper
# inside its own marked measurement is not held by a train that waits for it (train-wait.sh).
# A measurement that waits is let in first the same way, within the same limit: trains one
# after another left a waiting one no moment to start in (its wait reads the units every 40 s),
# and on 2026-12-20 two had waited 45 and 25 minutes. Not while the full suite runs a head:
# the measurement waits for that too, and the train would wait for nothing.
# The wait is made before the train's unit exists (below, "start"): a unit that only waited was a
# batch train to everything that asks systemd for one (agents' harnesses, train-wait.sh's other
# callers), so a pair admitted to its lane as a train started would not run beside "a train"
# that was waiting for that pair, ten minutes each time (2026-12-20). A run started without
# the launcher (BT_RUN given) waits where it did, in its own process.
TW="$(dirname "$SELF")/train-wait.sh"
measured() { "$TW" --running 2>/dev/null || { "$TW" --waiters 2>/dev/null && ! TRAIN_WAIT_FULL="$H/full/running" "$TW" --full 2>/dev/null; }; }
log() { echo "$(date +%T) $*"; }
yield_to_measurements() {
  if measured; then
    # (The mark only where the wait is made inside the train's unit: it tells train-wait.sh
    # that this unit, though active, has not begun. Before the unit there is nothing to
    # excuse, and a mark would excuse another train that runs meanwhile.)
    [ -z "${BT_RUN:-}" ] || echo "$$ $(sed 's/.*) //' "/proc/$$/stat" | cut -d' ' -f20)" >"$H/yielding"
    t0=$(date +%s)
    if "$TW" --running 2>/dev/null; then log "a measurement runs: the train waits for it, ${BT_MEASURE_WAIT:-600} s at most"
    else log "a measurement waits: the train lets it start and waits for it, ${BT_MEASURE_WAIT:-600} s at most"; fi
    while measured; do
      [ $(( $(date +%s) - t0 )) -lt "${BT_MEASURE_WAIT:-600}" ] || { log "a measurement still runs after ${BT_MEASURE_WAIT:-600} s: the train starts beside it"; break; }
      sleep "${BT_MEASURE_STEP:-10}"
    done
    rm -f "$H/yielding"
  fi
}

# --- start: detach ---------------------------------------------------------------------------
if [ -z "${BT_RUN:-}" ]; then
  mkdir -p "$H/runs"
  RUN=$H/runs/$(date +%Y%m%d-%H%M%S)
  mkdir "$RUN" || exit 1
  echo "$*" >"$RUN/candidates"
  UNIT=pg-engine-batch-train-$(basename "$RUN")
  yield_to_measurements >>"$RUN/log" 2>&1
  systemd-run --user --unit="$UNIT" --collect --quiet -p LimitNOFILE=524288 -p WorkingDirectory="$REPO" \
    --setenv=BT_MEASURE_WAITED=1 \
    --setenv=PATH="$PATH" --setenv=HOME="$HOME" --setenv=BT_RUN="$RUN" --setenv=BT_HOME="$H" \
    --setenv=BT_PREFIX="$P" --setenv=BT_PORTS="$PORTS" --setenv=BT_CPUS="$CPUS" \
    --setenv=BT_DRY="${BT_DRY:-}" --setenv=BT_KEEP_TARGET="${BT_KEEP_TARGET:-}" \
    --setenv=BT_KEEP_DEPS="${BT_KEEP_DEPS:-}" --setenv=BT_DEPS_MAX_MB="${BT_DEPS_MAX_MB:-}" \
    --setenv=BT_TRAIN_SCRIPT="${BT_TRAIN_SCRIPT:-}" ${HEAVY_LOCK:+--setenv=HEAVY_LOCK="$HEAVY_LOCK"} \
    --setenv=BT_STAGES="${BT_STAGES:-}" --setenv=BT_FULL="${BT_FULL:-}" --setenv=BT_KEEPALIVE="${BT_KEEPALIVE:-}" \
    --setenv=BT_GATE_MAX_MB="${BT_GATE_MAX_MB:-}" ${HEAVY_NICE:+--setenv=HEAVY_NICE="$HEAVY_NICE"} \
    /usr/bin/sg docker -c "exec $SELF $* >>$RUN/log 2>&1" || exit 1
  echo "batch train $UNIT: $RUN (result in $RUN/result; progress in $RUN/log)"
  exit 0
fi

# --- detached --------------------------------------------------------------------------------
RUN=$BT_RUN
log() { echo "$(date +%T) $*"; }
res() { echo "$*" >>"$RUN/result.part"; }
LOCK=$H/lock
until mkdir "$LOCK" 2>/dev/null; do
  if [ -f "$LOCK/pid" ] && ! kill -0 "$(cat "$LOCK/pid")" 2>/dev/null; then rm -rf "$LOCK"; continue; fi
  [ -f "$RUN/waiting" ] || { log "waiting for the batch train lock ($(cat "$LOCK/run" 2>/dev/null))"; : >"$RUN/waiting"; }
  sleep 60
done
echo $$ >"$LOCK/pid"; echo "$RUN" >"$LOCK/run"
WT=$H/wt TD=$H/train
# What stays of the build after a batch (header; tools/build-prune.sh).
# A caps line's number (header), read when asked.
capv() { awk -v k="$1" '$1 == k && $2 ~ /^[1-9][0-9]*$/ {print $2; exit}' "$H/caps" 2>/dev/null; }
# The unit that keeps the gate's build from the machine's cleanup (header, "incremental 1").
keepalive() {
  [ "${BT_KEEPALIVE:-1}" != 0 ] || return 0
  systemctl --user is-active -q pg-engine-gate-keepalive 2>/dev/null && return 0
  systemd-run --user --unit=pg-engine-gate-keepalive --collect --quiet \
    sh -c 'while [ -d "$0" ]; do touch "$0/.keepalive"; sleep 110; done' "$WT/target" 2>/dev/null || true
}
prune() {
  [ -n "${BT_KEEP_TARGET:-}" ] && return
  # (The newest ICU4C build stays.)
  ls -dt "$H"/icu4c/*/ 2>/dev/null | tail -n +2 | while read -r d; do rm -rf "$d"; done
  [ -d "$WT/target" ] || return 0
  if [ "$(capv incremental)" = 1 ]; then
    # The gate's build stays for the next gate, without the caches of builds no longer made.
    "$(dirname "$SELF")/build-prune.sh" --stale 6 "$WT/target" >>"$RUN/log" 2>&1
    if [ "$(du -sm "$WT/target" | cut -f1)" -le "${BT_GATE_MAX_MB:-25000}" ]; then keepalive; return; fi
  fi
  if [ "${BT_KEEP_DEPS:-1}" != 0 ]; then
    BUILD_PRUNE_ROOT="$WT" BUILD_PRUNE_MAX_MB="${BT_DEPS_MAX_MB:-4096}" "$(dirname "$SELF")/build-prune.sh" "$WT/target" >>"$RUN/log" 2>&1
  else
    rm -rf "$WT/target"
  fi
}
trap 'prune; rm -rf "$LOCK"' EXIT
: >"$RUN/result.part"
RP=$(echo "$PORTS" | cut -d, -f1-3); IREF=$(echo "$PORTS" | cut -s -d, -f4)
LEDGER=$H/flakes.tsv LIMIT=${BT_FLAKE_LIMIT:-3} PASS=0 HELD=
# A green batch the push guard refused waits in the worktree for the coordinator's push with a
# review (push.sh's header: it pushes the worktree's HEAD), and this batch would check origin
# out over it: on 2026-12-18 cand/a352-40's green head was gone when the reviewed push ran from
# the worktree, which "pushed" nothing, and since then the coordinator held the next waiter back
# by hand. $H/unpushed names such a head ("<head> <origin's head then> <run>", written below).
# This batch waits for it, BT_HELD_WAIT seconds at most (1800): until origin has moved (the
# push, or anything else) or the file is removed (the head is given up). Then it goes on.
if [ -s "$H/unpushed" ] && [ -d "$WT" ]; then
  read -r UH UO UR <"$H/unpushed"
  t0=$(date +%s)
  while [ -s "$H/unpushed" ]; do
    git -C "$WT" fetch -q origin "$BRANCH" 2>/dev/null
    [ "$(git -C "$WT" rev-parse "origin/$BRANCH" 2>/dev/null)" = "$UO" ] || { log "unpushed $UH (batch $UR): origin has moved, going on"; break; }
    [ $(( $(date +%s) - t0 )) -lt "${BT_HELD_WAIT:-1800}" ] || { log "unpushed $UH (batch $UR): not pushed in ${BT_HELD_WAIT:-1800} s, going on without it"; break; }
    [ -f "$RUN/unpushed-waiting" ] || { log "waiting for the push with a review of $UH (batch $UR: green, refused by the push guard); rm $H/unpushed gives it up"; : >"$RUN/unpushed-waiting"; }
    sleep "${BT_HELD_STEP:-20}"
  done
  rm -f "$H/unpushed"
fi
# (The measurements: waited for before the unit was there, when this run was started as one.)
[ -n "${BT_MEASURE_WAITED:-}" ] || yield_to_measurements
git -C "$REPO" fetch -q origin || { res "exit 1 fetch failed"; mv "$RUN/result.part" "$RUN/result"; exit 1; }
[ -d "$WT" ] || git -C "$REPO" worktree add -q --detach "$WT" "origin/$BRANCH"
ORIGIN=$(git -C "$WT" rev-parse "origin/$BRANCH")
log "origin $ORIGIN; candidates: $*"

# The commits of a candidate, oldest first.
commits() {
  ref=$1
  git -C "$WT" fetch -q origin "+refs/heads/$ref:refs/remotes/origin/$ref" 2>/dev/null && ref=origin/$ref
  git -C "$WT" rev-parse -q --verify "$ref^{commit}" >/dev/null || return 1
  git -C "$WT" rev-list --reverse --no-merges "$(git -C "$WT" merge-base "$ref" "$ORIGIN")..$ref"
}
# Check out origin's head plus the given candidates; prints the ones that applied.
apply() {
  TC=$WT/crates/pg-engine/tools/test-containers.py
  git -C "$WT" cherry-pick --abort 2>/dev/null
  git -C "$WT" checkout -q --detach -f "$ORIGIN" && git -C "$WT" clean -qfd
  for c in "$@"; do
    cs=$(commits "$c") || { echo "candidate $c failed missing-branch" >>"$RUN/apply.log"; continue; }
    [ -n "$cs" ] || { echo "candidate $c empty" >>"$RUN/apply.log"; continue; }
    before=$(git -C "$WT" rev-parse HEAD)
    if git -C "$WT" -c user.name="pg-engine batch train" -c user.email=batch-train@localhost \
      cherry-pick --allow-empty --keep-redundant-commits $cs >>"$RUN/apply.log" 2>&1; then
      # (Before anything is built: a tool that takes the host's processes or full privileges.)
      if [ -f "$TC" ] && ! python3 "$TC" >>"$RUN/apply.log" 2>&1; then
        git -C "$WT" checkout -q --detach -f "$before"
        echo "candidate $c failed containers tools/test-containers.py refuses it" >>"$RUN/apply.log"
        continue
      fi
      echo "$c"
    else
      git -C "$WT" cherry-pick --abort
      echo "candidate $c conflict $(git -C "$WT" diff --name-only --diff-filter=U | tr '\n' ' ')" >>"$RUN/apply.log"
    fi
  done
}
# Run the train on the worktree as it is: train <stages> [test binaries]; status in $TD/status,
# and the pass's logs kept in $RUN/pass.<N> ($PD).
train() {
  PD=$RUN/pass.$PASS
  log "train pass $PASS: stages ${1:-$GATE}${2:+, tests $2}"
  echo "=== pass $PASS" >>"$RUN/train.log"
  cap() { awk -v k="$1" '$1 == k && $2 ~ /^[1-9][0-9]*$/ {print $2; exit}' "$H/caps" 2>/dev/null; }
  J=$(cap jobs) T=$(cap threads) PL=$(cap pool)
  [ -n "$J$T$PL" ] && log "caps: ${J:+jobs $J }${T:+threads $T }${PL:+pool $PL}"
  CJ=$(cap crash) RF=$(cap refs)
  [ -n "$CJ$RF" ] && log "caps: ${CJ:+crash $CJ }${RF:+refs $RF}"
  CW=$(cap weight)
  if [ -n "$CW" ] && systemctl --user set-property --runtime "pg-engine-batch-train-$(basename "$RUN")" CPUWeight="$CW" 2>/dev/null; then log "caps: weight $CW"; fi
  NI=$(cap nice) INC=$(cap incremental)
  [ -n "$NI$INC" ] && log "caps: ${NI:+nice $NI }${INC:+incremental $INC}"
  # ("groups 1": regress in pg_regress's order, header. A unit that differs in a pass and not
  # in the pass after it is a flake like a test's: in the result and the ledger, the batch
  # held at the limit.)
  GR=$(cap groups)
  [ -n "$GR" ] && log "caps: groups $GR"
  # ("wide 1": the tests' processes on the measurement lanes' CPUs too, header.)
  WD=$(cap wide)
  [ -n "$WD" ] && log "caps: wide $WD (${BT_WIDE_CPUS:-6-17,24-35})"
  # ("widepool N": the pool of a stage that does run there, header.)
  WP=$(cap widepool)
  [ -n "$WP" ] && log "caps: widepool $WP"
  [ -z "$NI" ] || export HEAVY_NICE="$NI"
  [ "$INC" = 1 ] && keepalive
  ICU=$H/icu4c/$(sha256sum "$WT/crates/pg-icu/build.rs" | cut -c1-16)
  mkdir -p "$ICU"
  # (No heavy slot: agents' parked jobs hold them while a train runs, heavy.sh's header.)
  HEAVY_NO_SLOT=1 taskset -c "$CPUS" "$WT/crates/pg-engine/tools/heavy.sh" env TRAIN_DIR="$TD" TRAIN_PREFIX="$P" PG_ICU_CACHE="$ICU" \
    ${J:+TRAIN_JOBS="$J"} ${T:+TRAIN_THREADS="$T"} ${PL:+TRAIN_POOL="$PL"} \
    ${CJ:+TRAIN_CRASH_JOBS="$CJ"} ${RF:+TRAIN_REF_POOL="$RF"} ${INC:+TRAIN_INCREMENTAL="$INC"} ${GR:+TRAIN_REGRESS_GROUPS=1} \
    ${WD:+TRAIN_WIDE_CPUS="${BT_WIDE_CPUS:-6-17,24-35}"} \
    ${WP:+TRAIN_WIDE_POOL="$WP"} \
    ${RP:+TRAIN_PORTS="$RP"} ${IREF:+TRAIN_ISO_REF="127.0.0.1:$IREF"} TRAIN_NO_CHECKOUT=1 CARGO_TARGET_DIR="$WT/target" \
    TRAIN_STAGES="${1:-$GATE}" TRAIN_TESTS="${2:-}" \
    "${BT_TRAIN_SCRIPT:-$WT/crates/pg-engine/tools/verification-train.sh}" >>"$RUN/train.log" 2>&1
  mkdir -p "$PD"
  (cd "$TD" && for f in status ports infra ./*.log ./*.fails tests pgr/report iso/report pgdump/report \
    pgr/out/engine.log iso/out/engine.log pgdump/engine.log pgdump/tap-engine.log pgdump/tap-*.out; do
    [ -e "$f" ] && mkdir -p "$PD/$(dirname "$f")" && cp -rp "$f" "$PD/$(dirname "$f")/"; done)
  [ -s "$TD/infra" ] && sed "s/^/infra (pass $PASS): /" "$TD/infra" >>"$RUN/result.part"
  PASS=$((PASS + 1))
  log "train: $(awk '$1 != "head" && $1 != "done" && $2 != 0 {printf "%s ", $1}' "$TD/status")"
}
# Why the last pass failed, into the result: its failing stages' status lines and each stage's
# first failing tests.
why() {
  awk '$2 ~ /^[0-9]+$/ && $2 != 0 && $1 != "head" && $1 != "done" && $1 != "engine-bin" {print "  " $0}' "$TD/status" >>"$RUN/result.part"
  grep -q '^done ' "$TD/status" || res "  (the train did not finish: $RUN/train.log)"
  for f in "$TD"/*.fails; do
    [ -s "$f" ] && head -5 "$f" | sed "s/^/    $(basename "$f" .fails): /; s/\t/: /" >>"$RUN/result.part"
  done
}
# The status name of a .fails file's stage.
stage_of() { case $1 in iso) echo isolation ;; *) echo "$1" ;; esac; }
# Tests that failed in pass $1 and passed in pass $2 (the stages run again there): flakes. Each
# goes to the ledger and the result; one at the limit holds the batch ($HELD).
flakes() {
  a=$RUN/pass.$1 b=$RUN/pass.$2 head=$(git -C "$WT" rev-parse --short=9 HEAD)
  for st in $(awk '$2 ~ /^[0-9]+$/ && $2 != 0 && $1 != "head" && $1 != "done" && $1 != "engine-bin" {print $1}' "$a/status"); do
    line=$(awk -v s="$st" '$1 == s' "$b/status")
    [ -n "$line" ] || continue
    f=$(echo "$st" | sed 's/^isolation$/iso/')
    if [ -s "$a/$f.fails" ]; then cat "$a/$f.fails"; else printf '%s\t%s\n' "$st" "$(awk -v s="$st" '$1 == s' "$a/status" | cut -d' ' -f2-)"; fi |
    while IFS=$(printf '\t') read -r name msg; do
      case $name in "(engine did not start)") continue ;; esac
      if [ -s "$b/$f.fails" ]; then cut -f1 "$b/$f.fails" | grep -qxF "$name" && continue
      elif [ "$(echo "$line" | cut -d' ' -f2)" != 0 ]; then continue; fi
      printf '%s\t%s\t%s\t%s\t%s\n' "$(date -u +%Y-%m-%dT%H:%MZ)" "$head" "$st" "$name" "$msg" >>"$LEDGER"
      k=$(grep -v '^#' "$LEDGER" | awk -F'\t' -v s="$st" -v t="$name" '$3 == s && $4 == t' | wc -l)
      res "flake $st $name: $msg ($k in the ledger)"
      [ "$k" -lt "$LIMIT" ] || { res "flake limit: $st $name failed and passed again $k times ($LEDGER): look at it, then comment its lines out with #"; : >"$RUN/held"; }
    done
  done
}
# The failing stages of the last train, as TRAIN_STAGES names ("" when green), and the failing
# tests as TRAIN_TESTS entries (<binary>::<test>, or a whole binary that died; train-why.py retry).
failing() {
  f=$(awk '$2 ~ /^[0-9]+$/ && $2 != 0 && $1 != "head" && $1 != "done" && $1 != "engine-bin" {print $1}' "$TD/status" |
    sed 's/^power-cut$/power/; s/^crash-power.*/power/; s/^crash-binary$/crash/; s/^isolation$/iso/' | sort -u | paste -sd, -)
  grep -q '^done ' "$TD/status" || f="${f:+$f,}unfinished"
  echo "$f"
}
fail_bins() { python3 -I "$(dirname "$SELF")/train-why.py" retry "$TD/status"; }
# The one candidate of "$@" the failing stages $S and tests $B point at (header, 4), if one.
suspect() {
  want=$(echo "$B" | tr ' ' '\n' | sed 's/::.*//' | sort -u)
  case ",$S," in *,crash,*|*,power,*) want="$want CRASH" ;; esac
  [ -n "$(echo $want)" ] || return 0
  hit=
  for c in "$@"; do
    ref=$c; git -C "$WT" rev-parse -q --verify "origin/$c^{commit}" >/dev/null 2>&1 && ref=origin/$c
    files=$(git -C "$WT" diff --name-only "$(git -C "$WT" merge-base "$ref" "$ORIGIN")" "$ref")
    map=$(QC_MAP=1 QC_DIR="$RUN/qc-map" "$(dirname "$SELF")/quick-check.sh" $files 2>/dev/null | tr '\n' ' ')
    for w in $want; do
      case " $map " in *" $w "*|*" ALL "*) hit="$hit $c"; break ;; esac
    done
  done
  set -- $hit
  [ $# = 1 ] && echo "$1"
  return 0
}
green() { [ -z "$(failing)" ]; }

CANDS=$(apply "$@")
log "applied: $(echo $CANDS)"
FINAL=
if [ -n "$CANDS" ]; then
  train
  if green; then
    FINAL=$CANDS
  else
    S=$(failing); B=$(fail_bins)
    res "train $ORIGIN + all (pass 0): failing $S${B:+ ($B)}"; why
    case ",$S," in *,build,*|*,unfinished,*) S=$(echo ",$GATE," | sed 's/,build,/,/; s/^,//; s/,$//') B= ;; esac
    # A failure that doesn't come back is a flake.
    train "build,$S" "$B"
    flakes 0 1
    if green; then
      res "flakes: $S passed on the same combination again"
      FINAL=$CANDS
    else
      S=$(failing); B=$(fail_bins)
      REST=$CANDS
      SUS=$(suspect $REST)
      if [ -n "$SUS" ] && [ "$(echo $REST | wc -w)" -gt 1 ]; then
        TRY=$(for c in $REST; do [ "$c" = "$SUS" ] || echo "$c"; done)
        apply $TRY >/dev/null
        train "build,$S" "$B"
        if green; then
          res "suspect $SUS: the failing tests point at it, and without it $S passes (pass $((PASS - 1)))"
          res "candidate $SUS failed $S${B:+ ($B)}"
          FINAL=$TRY
        else
          res "suspect $SUS: the failing tests point at it, but without it $(failing) still fails (pass $((PASS - 1))): halving"
        fi
      fi
      [ -n "$FINAL" ] ||
      for round in 1 2; do
        set -- $REST
        lo=0 hi=$#
        # The first prefix that fails names the candidate at fault.
        while [ $((hi - lo)) -gt 1 ]; do
          mid=$(( (lo + hi) / 2 ))
          apply $(echo $REST | cut -d' ' -f1-$mid) >/dev/null
          train "build,$S" "$B"
          if green; then lo=$mid; else hi=$mid; res "train $ORIGIN + $(echo $REST | cut -d' ' -f1-$mid) (pass $((PASS - 1))): failing $(failing)"; why; fi
        done
        BAD=$(echo $REST | cut -d' ' -f$hi)
        res "candidate $BAD failed $S${B:+ ($B)}"
        REST=$(for c in $REST; do [ "$c" = "$BAD" ] || echo "$c"; done)
        [ -n "$REST" ] || break
        apply $REST >/dev/null
        train "build,$S" "$B"
        if green; then FINAL=$REST; break; fi
        S=$(failing); B=$(fail_bins)
        res "train $ORIGIN + $(echo $REST) (pass $((PASS - 1))): failing $S${B:+ ($B)}"; why
        case ",$S," in *,build,*|*,unfinished,*) S=$(echo ",$GATE," | sed 's/,build,/,/; s/^,//; s/,$//') B= ;; esac
      done
    fi
  fi
fi
cat "$RUN/apply.log" 2>/dev/null | grep '^candidate' >>"$RUN/result.part"
PUSHED=
if [ -n "$FINAL" ] && [ -f "$RUN/held" ]; then
  for c in $FINAL; do res "candidate $c held (flake limit)"; done
  FINAL=
fi
if [ -n "$FINAL" ]; then
  [ "$(apply $FINAL | paste -sd' ' -)" = "$(echo $FINAL)" ] || res "re-applying the green set failed"
  HEAD=$(git -C "$WT" rev-parse HEAD)
  mkdir -p "$H/clippy"
  [ -s "$TD/clippy-warnings.txt" ] && cp "$TD/clippy-warnings.txt" "$H/clippy/$HEAD.txt"
  if [ -n "${BT_DRY:-}" ]; then
    res "dry run: would push $HEAD"
  elif (cd "$WT" && crates/pg-engine/tools/push.sh) >"$RUN/push.log" 2>&1; then
    PUSHED=$HEAD
  else
    # Origin moved (run the batch again), or push.sh's guard refused lines a candidate takes
    # back: push $HEAD from the worktree by hand with PUSH_REMOVAL_REVIEW (push.sh's header).
    res "push failed for $HEAD: $(grep -v '^ *$' "$RUN/push.log" | head -3 | paste -sd' ' -)"
    # (The guard's refusal, not origin having moved: the head stays for a push with a review,
    # and the next batch waits for it, above. A branch names it too, should the worktree go.)
    NOW=$(git -C "$WT" rev-parse "origin/$BRANCH" 2>/dev/null)
    if [ -n "$NOW" ] && git -C "$WT" merge-base --is-ancestor "$NOW" "$HEAD" 2>/dev/null; then
      echo "$HEAD $NOW $(basename "$RUN")" >"$H/unpushed"
      git -C "$WT" for-each-ref --format='%(refname:short)' 'refs/heads/unpushed/*' | while read -r b; do git -C "$WT" branch -q -D "$b" 2>/dev/null; done
      git -C "$WT" branch -q -f "unpushed/$(basename "$RUN")" "$HEAD" 2>/dev/null
      res "unpushed: $HEAD stays in $WT (branch unpushed/$(basename "$RUN")); the next batch waits up to ${BT_HELD_WAIT:-1800} s for its push with a review; rm $H/unpushed gives it up"
    fi
  fi
  cat "$RUN/push.log" >>"$RUN/log"
  for c in $FINAL; do res "candidate $c $([ -n "$PUSHED" ] && echo landed || echo green-not-pushed)"; done
  # Which commits are whose (the full suite's, header): also for a head pushed by hand after
  # the guard's refusal.
  mkdir -p "$H/landed"
  {
    echo "base $ORIGIN"
    rest=$(git -C "$WT" rev-list --reverse "$ORIGIN..$HEAD")
    for c in $FINAL; do
      n=$(commits "$c" | wc -l)
      echo "$c $(echo "$rest" | head -n "$n" | paste -sd' ' -)"
      rest=$(echo "$rest" | tail -n +"$((n + 1))")
    done
  } >"$H/landed/$HEAD"
  [ -z "$PUSHED" ] || [ "${BT_FULL:-1}" = 0 ] || "$(dirname "$SELF")/full-suite.sh" --start >>"$RUN/log" 2>&1
fi
res "pushed ${PUSHED:-nothing}"
rc=1
if [ -n "$PUSHED" ] || { [ -n "$FINAL" ] && [ -n "${BT_DRY:-}" ]; } || [ -z "$CANDS" ]; then rc=0; fi
res "exit $rc"
mv "$RUN/result.part" "$RUN/result"
log "done: $(tail -2 "$RUN/result" | paste -sd' ' -)"
exit $rc
