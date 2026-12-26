#!/bin/sh
# The verification train's full suite (tests/difftest/STATUS.md, "Verification train") on one
# checkout. tools/batch-train.sh runs it for every candidate at once; agents run
# tools/quick-check.sh and don't start it themselves. By hand, as one heavy job:
#
#   tools/heavy-bg.sh ~/.cache/aNNN/train.log env TRAIN_DIR=~/.cache/aNNN/train TRAIN_PREFIX=aNNN \
#     tools/verification-train.sh
#
# (under `sg docker`). Each build is made once and its test binaries run directly by every stage
# that needs them, side by side from the end of the build (each lane's stages in order):
#   build    side by side: `--profile verify` (release without LTO) every test binary;
#            crash_random again with `--features powerloss` (`--profile verify-power`: verify in
#            a directory of its own, or cargo would hold it behind the verify build's lock);
#            `--profile verify-checked` (debug assertions and overflow checks at release speed;
#            it replaced the debug build); clippy
#   lane 1   tests: every crate test binary (verify)
#   lane 2   checked: every crate test binary (verify-checked)
#   lane 3   regress: the full regression suite on a private reference (0 newly differing);
#            iso: isolation (1,647 / 1,648); dump: pg_dump_tap (14,609 passed): the three side
#            by side, each with its own directory, engine port and containers (TRAIN_REF_POOL=1:
#            one after another, as until agent 363, when the lane ended a train's test phase:
#            15.1 minutes against regress's 11.9, 20261218-063403)
#   lane 4   crash: crash_random seeds 1-30 x 4 rounds (crash-binary after it, TRAIN_ENGINE_BIN)
#   lane 5   crash-power: seeds 1-30 x 4 with CRASH_POWER=1 (HANDOFF "Crash recovery", power loss)
#   lane 6   crash-power-async: the same with CRASH_ASYNC=1
#   lane 7   power-cut: the power_cut tests
# (Lanes 4 to 7 ran after lane 1's tests until agent 363: 24 minutes at the end of a train, with
# nothing else of it running. Each crash run has a directory of its own and its kills come at
# seeded points of its own steps, so they share nothing with the other lanes but the CPUs and
# the disk. power-cut ran after crash in lane 4 at first, and ended a train's tests 3 minutes
# after every other lane, 20261218-003103.)
# Results in $TRAIN_DIR/status, one line a stage as it ends: "<stage> <exit> <detail> <time>" (then
# "done 0"); the detail of a failed stage says why (the failing tests, the newly differing units,
# "engine did not start", a panic's message). Logs in $TRAIN_DIR/<stage>.log, the tests' per
# binary in $TRAIN_DIR/tests/; each failing test, one "<name>\t<message>" line, in
# $TRAIN_DIR/<stage>.fails (tools/train-why.py; the batch train's flake ledger reads them). A
# train clears the last one's logs first. A reference suite whose engine did not start (a port
# taken for a moment) runs again on a fresh port within the train (tools/ref-suites.sh): a line
# per such run in $TRAIN_DIR/infra.
# Containers: the train makes or starts them with tools/ref-containers.sh (<prefix>-rref, -iref
# on $TRAIN_ISO_REF's port, -psql, -dclient; $TRAIN_DIR/pgr/src-repo).
#
#   TRAIN_PORTS    preferred engine ports for regress, isolation, pg_dump; TRAIN_ISO_REF the
#                  isolation reference's (127.0.0.1:<port>). From tools/ports.sh (below the
#                  ephemeral range, free, held while the train runs): a preferred port that isn't
#                  is replaced; unset, the last train's ($TRAIN_DIR/ports) or any. $TRAIN_DIR/ports
#                  has the ones used.
#   TRAIN_STAGES   the stages to run (default all: build,clippy,tests,checked,crash,power,regress,iso,dump);
#                  build always runs for what the others need
#   TRAIN_TESTS    what tests and checked run (default every test binary; space-separated): a
#                  binary (lib for the library's unit tests, else a tests/*.rs target) or one test
#                  in it as the status lines name it, <binary>::<test> (lib::server::tests::x
#                  builds --lib and runs server::tests::x --exact; wire::protocol_cases builds
#                  --test wire and runs protocol_cases --exact)
#   TRAIN_PLAN=1   print the cargo targets and each binary's tests for TRAIN_TESTS, run nothing
#   TRAIN_JOBS     each cargo's build jobs (default heavy.sh's cap, CARGO_BUILD_JOBS; three
#                  cargos build at once: verify, verify-checked and clippy)
#   TRAIN_THREADS  each test binary's threads (default heavy.sh's cap, else 6: two crate-test
#                  lanes on 12 CPUs)
#   TRAIN_CRASH_JOBS  the threads each crash stage runs its 30 seeds on (crash_random's CRASH_JOBS;
#                  default 1: one seed after another). The stages wait on fsyncs, not on CPUs
#   TRAIN_INCREMENTAL=1  build as an agent's quick-check does (the verify profiles as Cargo.toml
#                  has them: incremental, 256 codegen units) on what the target directory
#                  holds: the batch train's gate, minutes instead of a build from nothing
#   TRAIN_MEASURE_YIELD=1  (the full suite) no crash or power stage starts while a measurement
#                  runs on a lane (tools/train-wait.sh --measuring; tools/lane.sh marks them)
#   TRAIN_REF_POOL 1: regress, isolation and pg_dump_tap one after another (default: at once)
#   TRAIN_SHARDS   test binaries run as several processes, each with its share of the tests
#                  ("name:n ...", default "parallel_scan:2"): a binary whose tests run one at a
#                  time whatever its threads (parallel_scan's read process-wide counters) was
#                  the whole of tests and of checked once four binaries ran at once (322 s of
#                  323 in the gate, 811 of 813 and 1,465 of 1,466 in the full suite,
#                  2026-12-19). The shares by measured times, tools/test-shard.py and
#                  tools/test-weights.tsv; logs tests/<stage>-<binary>.<i>.log. A run of named
#                  tests (TRAIN_TESTS, a second pass's) is one process as before, and a binary
#                  that cannot list its tests fails as "<binary>:list".
#   TRAIN_WIDE_CPUS  CPUs the test binaries of tests and checked may use beside the train's own
#                  ("6-17,24-35": the measurement lanes', tools/lane.sh), when no measurement
#                  is marked as running as the stage starts (tools/train-wait.sh --running;
#                  none begins while a batch train runs: tools/lane.sh waits for it). The
#                  gate's tests were short of CPUs on the train's 12: 8.4 used, a task of
#                  theirs waiting for one 46% of the time (gate 20261219-215619). Builds,
#                  clippy and the reference suites stay on the train's CPUs. What a stage
#                  ran on: $TRAIN_DIR/cpus.log.
#   TRAIN_WIDE_POOL  TRAIN_POOL for a stage that does run on those CPUs too (not for one a
#                  measurement keeps on the train's own, nor for a train without
#                  TRAIN_WIDE_CPUS): on them the stage was its work over the pool's five
#                  (176, 202, 206 s of 179, 205, 209), with 11 of 36 CPUs in use.
#   TRAIN_POOL     the test binaries tests and checked each run at once (default 1: one after
#                  another, as cargo test does). More: the longest first (golden, parallel_scan,
#                  ...), each with TRAIN_THREADS threads, so a lane has up to TRAIN_POOL x
#                  TRAIN_THREADS of them; the status line, logs and .fails are the same
#   TRAIN_NO_CHECKOUT=1  test the checkout as it is; otherwise it checks out origin's head when
#                  the checkout has no uncommitted changes
#   TRAIN_ENGINE_BIN=<roll-engine>  regress, isolation and pg_dump_tap against that binary (a PGO
#                  build, HANDOFF "Profile-guided build"), and with the crash stage
#                  tools/crash-binary.py SIGKILLs that binary under concurrent writes (seeds 1-3,
#                  7 rounds each: status line crash-binary, log crash-binary.log; ~4 min);
#                  TRAIN_PGO_PROFDATA=<.profdata> builds crash_random for crash and power with
#                  `--profile dist`, -Cprofile-use of it and tools/dist-flags.sh's flags (as the
#                  shipped binary is built)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TOOLS=$ROOT/crates/pg-engine/tools
cd "$ROOT" || exit 1
ALL=$(ls crates/pg-engine/tests/*.rs | sed 's,.*/,,; s,\.rs$,,')
SEL=${TRAIN_TESTS:-lib $ALL}
BINS=$(for s in $SEL; do echo "${s%%::*}"; done | awk '!seen[$0]++')
TARGETS=$(for s in $BINS; do [ "$s" = lib ] && echo --lib || echo "--test $s"; done)
# The tests TRAIN_TESTS names in binary $1 (none: all of it).
filters() {
  for s in $SEL; do [ "$s" = "$1" ] && return; done
  for s in $SEL; do case $s in "$1"::*) echo "${s#*::}" ;; esac; done
}
if [ -n "${TRAIN_PLAN:-}" ]; then
  echo "build:" $TARGETS
  for s in $BINS; do f=$(filters "$s"); echo "run: $s" ${f:+--exact $f}; done
  exit 0
fi
D=${TRAIN_DIR:?TRAIN_DIR: a scratch directory on disk}
P=${TRAIN_PREFIX:?TRAIN_PREFIX: the prefix of your containers}
STAGES=",${TRAIN_STAGES:-build,clippy,tests,checked,crash,power,regress,iso,dump},"
THREADS=${TRAIN_THREADS:-${RUST_TEST_THREADS:-6}}
POOL=${TRAIN_POOL:-1}
SHARDS=${TRAIN_SHARDS-parallel_scan:2}
mkdir -p "$D"
# One test binary of tests or checked (crate_tests below runs this script again for each, through
# xargs): TRAIN_ONE="<stage> <the stage's built binaries>", $1 the binary. Run from the package's
# directory, as cargo does; what failed, if anything, to $D/tests/<stage>-<binary>.bad and .fails.
if [ -n "${TRAIN_ONE:-}" ]; then
  set -- $TRAIN_ONE "$1"; stage=$1 s=${3%%%*} o=
  # ("<binary>%<i>/<n>": shard i of n, TRAIN_SHARDS; its files are <stage>-<binary>.<i>.*)
  case $3 in *%*) sh=${3#*%}; o=.${sh%/*} ;; esac
  b=$(awk -v n="$s" '$1 == n {print $2}' "$2")
  [ -n "$b" ] || { echo " $s:not-built" >"$D/tests/$stage-$s$o.bad"; exit 0; }
  f=$(filters "$s")
  if [ -n "$o" ]; then
    l=$(cd crates/pg-engine && "$b" --list 2>/dev/null)
    f=$(echo "$l" | python3 -I "$TOOLS/test-shard.py" "$s" "${sh%/*}" "${sh#*/}" "$TOOLS/test-weights.tsv") || l=
    # (No list, or no split of it: the binary's failure, never a shard that passes with nothing
    # run. The second pass then runs the binary whole.)
    case $l in *': test'*) ;; *) echo " $s:list" >"$D/tests/$stage-$s$o.bad"; exit 0 ;; esac
    f=$(echo $f)
    # (A shard without a test: nothing to run.)
    [ -n "$f" ] || exit 0
  fi
  (cd crates/pg-engine && RUST_TEST_THREADS=$THREADS "$b" ${f:+--exact $f}) >"$D/tests/$stage-$s$o.log" 2>&1 || {
    python3 -I "$TOOLS/train-why.py" libtest "$s" "$D/tests/$stage-$s$o.log" "$D/tests/$stage-$s$o.fails"
    echo " $(grep -E '^test .* FAILED$' "$D/tests/$stage-$s$o.log" | awk -v s="$s" '{printf "%s::%s ", s, $2}')$(grep -q '^test .* FAILED$' "$D/tests/$stage-$s$o.log" || echo "$s:exit")" >"$D/tests/$stage-$s$o.bad"
  }
  exit 0
fi
# Ports, held while this train runs (tools/ports.sh); the isolation reference keeps the port its
# container runs on when that one is safe.
pick() { "$TOOLS/ports.sh" take $$ 1 "$@"; }
set -- $(echo "${TRAIN_PORTS:-$(cut -d, -f1-3 "$D/ports" 2>/dev/null)}" | tr , ' ') '' '' ''
RPORT=$(pick $1) IPORT=$(pick $2) DPORT=$(pick $3)
IRUN=$("$TOOLS/ref-containers.sh" port "$P" 2>/dev/null)
IREF=$(pick ${IRUN:+=$IRUN} ${TRAIN_ISO_REF:+${TRAIN_ISO_REF##*:}} $(cut -d, -f4 "$D/ports" 2>/dev/null))
echo "$RPORT,$IPORT,$DPORT,$IREF" >"$D/ports"
export PATH="$HOME/.cargo/bin:$PATH"
# A fresh build each train: incremental caches would only cost time and disk.
[ -n "${TRAIN_INCREMENTAL:-}" ] ||
export CARGO_INCREMENTAL=0 CARGO_PROFILE_VERIFY_CODEGEN_UNITS=16 CARGO_PROFILE_VERIFY_CHECKED_CODEGEN_UNITS=16 \
  CARGO_PROFILE_VERIFY_POWER_CODEGEN_UNITS=16
[ -n "${TRAIN_JOBS:-}" ] && export CARGO_BUILD_JOBS="$TRAIN_JOBS"
mkdir -p "$D/bin" "$D/pgr" "$D/iso" "$D/pgdump" "$D/tests"; : >"$D/status"
# The last train's logs go: a stage this one doesn't run leaves no stale log behind.
rm -rf "$D"/*.log "$D"/*.fails "$D/infra" "$D/tests" "$D/pgr/report" "$D/iso/report" "$D/pgdump/report" \
  "$D"/pgdump/tap-*.out "$D"/pgdump/*.log "$D/pgr/out/engine.log" "$D/iso/out/engine.log"
mkdir -p "$D/tests"
echo "ports: regress $RPORT, isolation $IPORT, pg_dump $DPORT, isolation reference $IREF"
st() { echo "$1 $2 $(date +%T)" >>"$D/status"; }
want() { case $STAGES in *",$1,"*) return 0 ;; esac; return 1; }
if [ -n "${TRAIN_ENGINE_BIN:-}" ]; then
  export PGREGRESS_ENGINE_BIN=$TRAIN_ENGINE_BIN PGISOLATION_ENGINE_BIN=$TRAIN_ENGINE_BIN PGDUMP_ENGINE_BIN=$TRAIN_ENGINE_BIN
  echo "engine-bin $(sha256sum "$TRAIN_ENGINE_BIN" | cut -c1-16) $(date +%T)" >>"$D/status"
fi
if [ -z "${TRAIN_NO_CHECKOUT:-}" ] && [ -z "$(git status --porcelain --untracked-files=no)" ]; then
  git fetch -q origin && git checkout -q --detach origin/docs/postgres-architecture-strategy
fi
H=$(git rev-parse --short=9 HEAD); st head "$H"

# --- build -----------------------------------------------------------------------------------
# "name path" of each test binary a cargo build made.
artifacts() { python3 -I -c '
import json, sys
for l in sys.stdin:
    if not l.startswith("{"): continue
    m = json.loads(l)
    if m.get("reason") == "compiler-artifact" and m.get("executable") and m["profile"]["test"]:
        print("lib" if m["target"]["kind"][0] == "lib" else m["target"]["name"], m["executable"])
'; }
REFT="--test pg_regress --test pg_isolation --test pg_dump"
NEED=
want tests && NEED="$NEED $TARGETS"
{ want regress || want iso || want dump; } && NEED="$NEED $REFT"
{ want crash || want power; } && [ -z "${TRAIN_PGO_PROFDATA:-}" ] && NEED="$NEED --test crash_random"
POWER=0
want power && grep -q 'feature = "powerloss"' crates/pg-engine/tests/crash_random.rs && POWER=1
B0=$(date +%s)
if want clippy; then
  cargo clippy -p pg-engine --all-targets --message-format=short >"$D/clippy.log" 2>&1 &
  CLIPPY=$!
fi
if want checked; then
  cargo test --profile verify-checked -p pg-engine --no-run $TARGETS --message-format=json-render-diagnostics \
    2>"$D/build-checked.log" | artifacts >"$D/bins-checked" &
  CHECKED=$!
fi
if [ $POWER = 1 ] && [ -z "${TRAIN_PGO_PROFDATA:-}" ]; then
  cargo test --profile verify-power -p pg-engine --features powerloss --no-run --test crash_random \
    --message-format=json-render-diagnostics 2>"$D/build-power.log" | artifacts | sed 's/^crash_random /crash_random@power /' >"$D/bins-power" &
  POWERB=$!
fi
: >"$D/bins"; rc=0
if [ -n "$NEED" ]; then
  cargo test --profile verify -p pg-engine --no-run $NEED --message-format=json-render-diagnostics \
    2>"$D/build.log" | artifacts >"$D/bins"
  grep -q '^error' "$D/build.log" && rc=1
fi
[ -n "${TRAIN_PGO_PROFDATA:-}" ] && . "$ROOT/crates/pg-engine/tools/dist-flags.sh"
if [ -n "${TRAIN_PGO_PROFDATA:-}" ] && { want crash || want power; }; then
  cargo test --profile dist -p pg-engine --no-run --test crash_random \
    --config "build.rustflags=['-Cprofile-use=$TRAIN_PGO_PROFDATA','-Cllvm-args=-no-pgo-warn-mismatch'${DIST_RUSTFLAGS:+,'$DIST_RUSTFLAGS'}]" \
    --message-format=json-render-diagnostics 2>>"$D/build.log" | artifacts >>"$D/bins"
fi
if [ $POWER = 1 ] && [ -n "${TRAIN_PGO_PROFDATA:-}" ]; then
  cargo test --profile dist --config "build.rustflags=['-Cprofile-use=$TRAIN_PGO_PROFDATA','-Cllvm-args=-no-pgo-warn-mismatch'${DIST_RUSTFLAGS:+,'$DIST_RUSTFLAGS'}]" \
    -p pg-engine --features powerloss --no-run --test crash_random \
    --message-format=json-render-diagnostics 2>>"$D/build.log" | artifacts | sed 's/^crash_random /crash_random@power /' >>"$D/bins"
elif [ $POWER = 1 ]; then
  wait "$POWERB"
  cat "$D/build-power.log" >>"$D/build.log"; cat "$D/bins-power" >>"$D/bins"; rm -f "$D/build-power.log" "$D/bins-power"
fi
if want checked; then
  wait "$CHECKED"
  grep -q '^error' "$D/build-checked.log" && rc=1
fi
st build "$rc $(( $(date +%s) - B0 ))s"
D8=$(git rev-parse --short=8 HEAD)
DT=$(awk '$1 == "difftest" {print $2}' "$D/bins")
[ -n "$DT" ] && cp "$DT" "$D/bin/dt-$D8"
if want clippy; then
  wait "$CLIPPY"; rc=$?
  grep ': warning: ' "$D/clippy.log" >"$D/clippy-warnings.txt"
  st clippy "$rc $(wc -l <"$D/clippy-warnings.txt")w"
fi
bin() { awk -v n="$1" '$1 == n {print $2}' "$2"; }
# Run a stage's test binaries, all of them however many fail, $POOL at a time:
# "<stage> <exit> <failed binary::test ...> <seconds>s".
LONG="golden parallel_scan logical_apply wire wire_waits lib deep_input big_tables"
crate_tests() {
  stage=$1 bins=$2 t=$(date +%s) bad=
  # (TRAIN_WIDE_CPUS: the stage's processes on those CPUs too, unless a measurement runs; then
  # TRAIN_WIDE_POOL of them at once.)
  wide= pool=$POOL
  if [ -n "${TRAIN_WIDE_CPUS:-}" ]; then
    own=$(taskset -cp $$ 2>/dev/null | sed 's/.*: //')
    if [ -z "$own" ] || "$TOOLS/train-wait.sh" --running; then
      echo "$stage: CPUs ${own:-?} (a measurement runs), $pool at once $(date +%T)" >>"$D/cpus.log"
    else
      wide="taskset -c $own,$TRAIN_WIDE_CPUS"
      case ${TRAIN_WIDE_POOL:-} in ''|*[!0-9]*|0) ;; *) pool=$TRAIN_WIDE_POOL ;; esac
      echo "$stage: CPUs $own,$TRAIN_WIDE_CPUS, $pool at once $(date +%T)" >>"$D/cpus.log"
    fi
  fi
  order=$BINS
  # (A pool takes the longest first, or it ends with golden alone.)
  [ "$pool" -gt 1 ] && order=$(for s in $LONG $BINS; do for b in $BINS; do [ "$b" = "$s" ] && echo "$s"; done; done | awk '!seen[$0]++')
  # (A binary of TRAIN_SHARDS, all of its tests asked for: one entry a shard.)
  order=$(for s in $order; do
    n=$(for x in $SHARDS; do [ "${x%%:*}" = "$s" ] && echo "${x#*:}"; done | head -1)
    case $n in ''|*[!0-9]*|0|1) echo "$s"; continue ;; esac
    [ -z "$(filters "$s")" ] || { echo "$s"; continue; }
    i=1; while [ "$i" -le "$n" ]; do echo "$s%$i/$n"; i=$((i + 1)); done
  done)
  rm -f "$D/tests/$stage"-*.log
  echo $order | tr ' ' '\n' | TRAIN_ONE="$stage $bins" $wide xargs -P "$pool" -n 1 sh "$0"
  for s in $BINS; do
    for f in "$D/tests/$stage-$s.bad" "$D/tests/$stage-$s".*.bad; do
      [ -f "$f" ] || continue
      bad="$bad$(cat "$f")"
      [ -f "${f%.bad}.fails" ] && cat "${f%.bad}.fails" >>"$D/$stage.fails"
      rm -f "$f" "${f%.bad}.fails"
    done
  done
  cat "$D/tests/$stage"-*.log >"$D/$stage.log" 2>/dev/null
  st "$stage" "$([ -z "$bad" ] && echo 0 || echo 101) $(( $(date +%s) - t ))s$bad"
}
run() { b=$(bin "$1" "$D/bins"); shift; [ -n "$b" ] || { echo "not built"; return 1; }; (cd crates/pg-engine && "$b" "$@"); }

# --- lane 3: the reference suites --------------------------------------------------------------
lane3() {
  { want regress || want iso || want dump; } || return 0
  "$TOOLS/ref-containers.sh" up "$P" "$D" "$IREF" >"$D/containers.log" 2>&1
  rc=$?
  if [ $rc = 3 ] && new=$(pick); then
    # The isolation reference's port was taken: another one.
    echo "containers: $(tail -1 "$D/containers.log"); the isolation reference on port $new" >>"$D/infra"
    IREF=$new; echo "$RPORT,$IPORT,$DPORT,$IREF" >"$D/ports"
    "$TOOLS/ref-containers.sh" up "$P" "$D" "$IREF" >>"$D/containers.log" 2>&1; rc=$?
  fi
  [ $rc = 0 ] || echo "containers: $(tail -1 "$D/containers.log")" >>"$D/status"
  . "$TOOLS/ref-suites.sh"
  # A suite ($1, its status line's name $2) on engine port $3.
  suite() { ref_suite "$1" "$3" "$IREF"; st "$2" "$([ $REF_OK = 1 ] && echo 0 || echo "$REF_RC") $REF_DETAIL"; }
  if [ "${TRAIN_REF_POOL:-3}" = 1 ]; then
    if want regress; then
      [ -d "$D/pgr/src-repo" ] || echo "no $D/pgr/src-repo: the regress harness clones it" >>"$D/status"
      suite regress regress "$RPORT"
    fi
    want iso && suite iso isolation "$IPORT"
    want dump && suite dump dump "$DPORT"
    return 0
  fi
  if want iso; then suite iso isolation "$IPORT" & fi
  if want regress; then
    # (pg_dump_tap reads the PostgreSQL sources regress fetches when they are missing: after it then.)
    if [ -d "$D/pgr/src-repo" ]; then suite regress regress "$RPORT" &
    else echo "no $D/pgr/src-repo: the regress harness clones it" >>"$D/status"; suite regress regress "$RPORT"; fi
  fi
  if want dump; then suite dump dump "$DPORT" & fi
  wait
}

# --- lane 1: release tests; lanes 4 to 6: the crash stages -------------------------------------
lane1() { want tests && crate_tests tests "$D/bins"; }
# Before a crash or power stage: a measurement on a lane and such a stage never overlap.
measured() { [ -z "${TRAIN_MEASURE_YIELD:-}" ] || "$TOOLS/train-wait.sh" --measuring >>"$D/measure-waits.log" 2>&1; }
SEEDS=$(seq -s, 1 30)
lane4() {
  [ -n "${TRAIN_CRASH_JOBS:-}" ] && export CRASH_JOBS="$TRAIN_CRASH_JOBS"
  if want crash; then
    measured
    CRASH_SEEDS=$SEEDS CRASH_ROUNDS=4 run crash_random >"$D/crash.log" 2>&1; rc=$?
    st crash "$rc$([ $rc = 0 ] || echo " $(python3 -I "$TOOLS/train-why.py" panic "$D/crash.log" crash_random "$D/crash.fails")")"
  fi
  if want crash && [ -n "${TRAIN_ENGINE_BIN:-}" ]; then
    measured
    rc=0; : >"$D/crash-binary.log"
    for seed in 1 2 3; do
      python3 -I "$TOOLS/crash-binary.py" "$TRAIN_ENGINE_BIN" --seed $seed >>"$D/crash-binary.log" 2>&1 || { rc=1; break; }
    done
    st crash-binary "$rc $([ $rc = 0 ] && echo "seeds 1-3 x 7 rounds" || grep -m1 'FAILED' "$D/crash-binary.log" | cut -c1-300)"
  fi
}
lane7() {
  [ $POWER = 1 ] || return 0
  measured
  run crash_random@power power_cut >"$D/power-cut.log" 2>&1; rc=$?
  [ $rc = 0 ] || python3 -I "$TOOLS/train-why.py" libtest crash_random@power "$D/power-cut.log" "$D/power-cut.fails"
  st power-cut "$rc $(grep -o '[0-9]* passed' "$D/power-cut.log" | tail -1)$([ $rc = 0 ] || echo "; $(cut -f1 "$D/power-cut.fails" | paste -sd' ' -)")"
}
lane5() {
  [ $POWER = 1 ] || return 0
  measured
  [ -n "${TRAIN_CRASH_JOBS:-}" ] && export CRASH_JOBS="$TRAIN_CRASH_JOBS"
  CRASH_POWER=1 CRASH_SEEDS=$SEEDS CRASH_ROUNDS=4 run crash_random@power --exact random_crashes >"$D/crash-power.log" 2>&1; rc=$?
  st crash-power "$rc$([ $rc = 0 ] || echo " $(python3 -I "$TOOLS/train-why.py" panic "$D/crash-power.log" crash-power "$D/crash-power.fails")")"
}
lane6() {
  [ $POWER = 1 ] || return 0
  measured
  [ -n "${TRAIN_CRASH_JOBS:-}" ] && export CRASH_JOBS="$TRAIN_CRASH_JOBS"
  CRASH_POWER=1 CRASH_ASYNC=1 CRASH_SEEDS=$SEEDS CRASH_ROUNDS=4 run crash_random@power --exact random_crashes >"$D/crash-power-async.log" 2>&1; rc=$?
  st crash-power-async "$rc$([ $rc = 0 ] || echo " $(python3 -I "$TOOLS/train-why.py" panic "$D/crash-power-async.log" crash-power-async "$D/crash-power-async.fails")")"
}

lane3 & L3=$!
if want checked; then crate_tests checked "$D/bins-checked" & L2=$!; fi
lane4 & L4=$!
lane5 & L5=$!
lane6 & L6=$!
lane7 & L7=$!
lane1
want checked && wait "$L2"
wait "$L3" "$L4" "$L5" "$L6" "$L7"
st done 0
