#!/bin/sh
# The gate an agent runs before it offers a change (tests/difftest/STATUS.md, "Verification
# train"): the tests that catch most of what the full train catches, on the agent's own
# incremental build, in about 20 minutes. Green here, the change goes to the batch train as a
# cand/<agent> branch (tools/batch-train.sh); agents don't run the full train themselves.
#
#   QC_PREFIX=a242 crates/pg-engine/tools/heavy.sh crates/pg-engine/tools/quick-check.sh
#
# One line per step ("qc <step> ok|FAIL <seconds>s <detail>"); the first failure stops it with a
# non-zero exit, and its log is $QC_DIR/<step>.log. Steps:
#   diff     what changed against the merge base with $QC_BASE (commits, staged, unstaged and
#            untracked files), and the test binaries that cover it (tests_for below)
#   build    those test binaries and the reference harnesses (profile $QC_PROFILE), in one
#            cargo: the lib and the lib's unit tests (the engine a second time) compile side by
#            side; the reference suites start as soon as their three harnesses are linked
#   clippy   `--all-targets` (so also the examples), alongside the build: fails on a warning in
#            a changed file that the base doesn't have (the batch train keeps each head's
#            warnings; without them, a warning on a line the diff touched)
#   tests    golden, wire, wire_waits, the binaries the diff maps to, and the lib's unit tests when
#            a changed source file has some
#   crash    when storage, WAL or commit paths changed: crash_random seeds 1-3 x 2 rounds, then
#            two power cut cases (power_cut_at_every_point, and the disk full at every point
#            before the cut, power_cut_after_a_full_disk_at_every_point; built `--features
#            powerloss`); with
#            QC_PGO also tools/crash-binary.py against <QC_PGO>/roll-engine (seed 1, 7 rounds:
#            SIGKILLs of the shipped binary under concurrent writes, ~1-2 min)
#   checked  with QC_CHECKED=1: the tests step's binaries again, built `--profile verify-checked`
#            (debug assertions and overflow checks, as the train's checked stage). Use it when the
#            change touches code with debug_assert!/assert!s, arithmetic that may overflow, or
#            catalog row counts and sizes (the train's checked stage rejected a candidate quick-check
#            had passed); it costs a second engine build (~15-25 min cold, incremental after)
#   regress  the full regression suite on the reference: 0 newly differing units
#   iso      isolation: at least 1,647 of 1,648 permutations
#   dump     pg_dump_tap: at least 14,609 passed, 0 failed
# regress, iso and dump run one after another alongside the crate tests (they wait on the
# reference more than on CPU). Test binaries run directly (cargo would hold the build lock). A
# reference suite whose engine did not start (its port taken for a moment, os error 98) runs again
# on a fresh port (tools/ref-suites.sh): its line says so, and $QC_DIR/infra has each such run.
#
# Environment:
#   QC_PREFIX  your containers' prefix (tools/ref-containers.sh makes them here when missing)
#   QC_PORTS   preferred ports: regress engine, isolation engine, pg_dump engine, isolation
#              reference. Each comes from tools/ports.sh: a preferred one is kept when it is below
#              the kernel's ephemeral range (32768-60999) and free, others are replaced (the agents'
#              blocks sit in that range, where a client socket can take a port: os error 98).
#              Unset: the last run's ($QC_DIR/ports), else any free ones. The "ports" line says
#              which ports it used.
#   QC_DIR     scratch (default ~/.cache/qc-$QC_PREFIX); QC_BASE (default origin's branch)
#   QC_PROFILE cargo profile (default verify: release without LTO, as the train builds)
#   QC_SKIP    steps to skip, comma-separated (regress,iso,dump without containers; clippy; crash)
#   PG_ENGINE_SLOT_FD  (set by ~/.cache/pg-engine-slot.sh) the build slot this run holds: given
#              back (`flock -u`) once the run's last build has ended. The tests and the
#              reference suites, most of a run with a warm build, then hold no build slot
#   QC_TRAIN_WAIT=0  don't wait for the batch train. Otherwise nothing here runs a test while a
#              train does (its stages run the same tests on the same CPUs, and a test that fails
#              under that load costs the train a pass): before the reference suites, the tests,
#              the crash step and the checked step, and between the suites, it waits with
#              tools/train-wait.sh, which gives this job's heavy slot back meanwhile. A wait of a
#              minute or more is a line of its own ("qc train ok <seconds>s ..."). Its builds go
#              on: compiling beside a train's test stages is allowed
#   QC_TESTS   more test binaries (names under tests/, space-separated); QC_ALL=1 runs all of them
#   QC_DRY=1   print the diff step's choice of tests and stop
#   QC_PGO     a tools/dist-pgo.sh output dir: the shipped build's check (HANDOFF "The shipped
#              build"). regress, iso and dump run against <dir>/roll-engine itself, and the crash
#              step runs whatever changed, its crash_random binaries built `--profile dist` with
#              the shipped flags and <dir>/roll-engine.profdata (as verification-train.sh's
#              TRAIN_PGO_PROFDATA): two fat-LTO builds, about an hour more; then crash-binary.py
#              kills <dir>/roll-engine itself. pg_engine has one crate id in roll-engine and in
#              test builds (Cargo.toml's build-dependencies note), so the profile applies to
#              crash_random: the crash line's staleness (tools/pgo-stale.py) says how much does
#              not, and the step fails when more than 1% of the hot counts are "under another
#              crate id" (a dev-dependency's features changed cargo's metadata hash again; it was
#              95.5% before agent 307). The power cut build has its own crate id (the powerloss
#              feature): it checks the dist profile with the shipped flags, not the PGO layout
set -u
export PATH="$HOME/.cargo/bin:$PATH"
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$ROOT" || exit 1
TOOLS=$ROOT/crates/pg-engine/tools
P=${QC_PREFIX:-}
D=${QC_DIR:-$HOME/.cache/qc-${P:-$(id -un)}}
PROF=${QC_PROFILE:-verify}
SKIP=",${QC_SKIP:-},"
mkdir -p "$D"
now() { date +%s; }
skip() { case $SKIP in *",$1,"*) return 0 ;; esac; return 1; }
# The path of a built test binary ("lib", a tests/ name, or crash_random@power). (The first: a
# binary the diff maps to and the crash step builds too, crash_random, is listed twice.)
bin() { awk -v n="$1" '$1 == n {print $2; exit}' "$D/bins"; }
# Run one: as cargo does, from the package's directory.
run() { b=$(bin "$1"); shift; [ -n "$b" ] || { echo "no binary built"; return 1; }; (cd "$ROOT/crates/pg-engine" && "$b" "$@"); }

# The reference suites, in their own process group (re-run of this script with QC_REF_CHAIN=1):
# one status line each to $D/ref.status.
# Wait while a batch train runs (QC_TRAIN_WAIT above), one reading when none does.
train_gap() {
  [ "${QC_TRAIN_WAIT:-1}" = 0 ] && return 0
  tw=$(now)
  TRAIN_WAIT_READINGS=${TRAIN_WAIT_READINGS:-1} "$TOOLS/train-wait.sh"
  [ $(( $(now) - tw )) -lt 60 ] || echo "qc train ok $(( $(now) - tw ))s waited for the batch train before $1"
}
if [ "${QC_REF_CHAIN:-}" = 1 ]; then
  . "$TOOLS/ref-suites.sh"
  set -- $(echo "$QC_PORTS" | tr , ' ')
  # (The main run parks the job's slot; this one only waits.)
  unset HEAVY_SLOT_FILE
  for suite in regress iso dump; do
    skip $suite && continue
    train_gap "$suite" >>"$D/train-waits"
    case $suite in regress) port=$1 ;; iso) port=$2 ;; dump) port=$3 ;; esac
    if ref_suite $suite "$port" "$4"; then echo "$suite ok $REF_SECS $REF_DETAIL"
    elif [ $suite = regress ]; then
      # (The report and the engine's log, with the differing units' errors, kept past the
      # next run, which reuses $D/pgr: a once-only difference was otherwise gone by the time
      # anyone looked, agent 311's temp:21 among them.)
      K=$D/kept/regress-$(date +%Y%m%d-%H%M%S)
      mkdir -p "$K" && cp -rp "$D/pgr/report" "$K/" 2>/dev/null; cp -p "$D/pgr/out/engine.log" "$K/" 2>/dev/null
      echo "$suite FAIL $REF_SECS exit $REF_RC, $REF_DETAIL (report: $K/report/REPORT.md, engine log: $K/engine.log)"
    else echo "$suite FAIL $REF_SECS exit $REF_RC, $REF_DETAIL"; fi >>"$D/ref.status"
  done
  echo done >>"$D/ref.status"
  exit 0
fi

T0=$(now)
line() { echo "qc $1 $2 $(( $(now) - $3 ))s ${4:-}"; }
KILLGRPS= KEEP=
cleanup() { for g in $KILLGRPS; do kill -TERM "-$g" 2>/dev/null; done; KILLGRPS=; [ -z "$KEEP" ] || kill "$KEEP" 2>/dev/null; KEEP=; }
# The machine's cleanup takes a target directory nothing has written for 10 minutes when the
# disk is nearly full (cleanup-builds.timer), and a run's tests and reference suites write
# nothing there for longer: a file touched every 110 s while this script lives.
TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
keepalive() {
  ( while kill -0 $$ 2>/dev/null; do touch "$TARGET/.keepalive" 2>/dev/null; sleep 110; done ) </dev/null >/dev/null 2>&1 &
  KEEP=$!
}
# This run's builds in the background, and whether one still runs (not: has ended and is yet to
# be waited for).
COMPILES=
alive() { if [ -r /proc/self/stat ]; then [ -r "/proc/$1/stat" ] && ! grep -q ') Z ' "/proc/$1/stat"; else kill -0 "$1" 2>/dev/null; fi; }
# Give the build slot back once no build of this run is left (PG_ENGINE_SLOT_FD above).
slot_back() {
  [ -n "${PG_ENGINE_SLOT_FD:-}" ] || return 0
  for p in $COMPILES; do alive "$p" && return 0; done
  flock -u "$PG_ENGINE_SLOT_FD" 2>/dev/null && echo "qc slot ok $(( $(now) - T0 ))s build slot${PG_ENGINE_SLOT_N:+ $PG_ENGINE_SLOT_N} given back: no build left"
  PG_ENGINE_SLOT_FD=
}
fail() { line "$1" FAIL "$2" "${3:-} (log: $D/$1.log)"; cleanup; exit 1; }
trap 'cleanup; exit 130' INT TERM

# --- diff ----------------------------------------------------------------------------------
t=$(now)
BASE=$(git merge-base "${QC_BASE:-origin/docs/postgres-architecture-strategy}" HEAD) || fail diff "$t" "no merge base"
{ git diff --name-only "$BASE"; git ls-files --others --exclude-standard; } | sort -u >"$D/changed"
# Test binaries per changed path, beside the core set (golden, wire, wire_waits: what the train's
# crate tests caught, STATUS.md "Verification train"). CRASH adds the crash stage.
tests_for() {
  case $1 in
    crates/pg-engine/Cargo.toml|Cargo.toml|Cargo.lock) echo ALL CRASH ;;
    # ICU4C's build and binding (collations): beside golden, the locale tests.
    crates/pg-icu/*) echo locale ;;
    # The memtable's skiplist: the store's tests and the lib's (storage::tests).
    vendor/crossbeam-skiplist/*) echo crash_bulk storage_linked_gc crash_ctids storage_format storage_read_once lib ;;
    # A shared test module: the test files that include it by #[path], else every one.
    crates/pg-engine/tests/common/*)
      u=$(grep -l "#\[path = \"common/${1##*/}\"\]" crates/pg-engine/tests/*.rs 2>/dev/null | sed 's,.*/,,; s,\.rs$,,')
      echo "${u:-ALL}" ;;
    crates/pg-engine/tests/data/protocol_cases*) echo wire ;;
    crates/pg-engine/tests/sql/*|crates/pg-engine/tests/data/*) echo golden ;;
    crates/pg-engine/tests/*.rs) basename "$1" .rs ;;
    crates/pg-engine/src/storage/*|crates/pg-engine/src/txn/*|crates/pg-engine/src/engine.rs)
      echo CRASH crash_bulk crash_ctids crash_async_commit crash_unlogged storage_format \
        storage_linked_gc storage_read_once storage_upgrade_batches toast_storage compact_locks \
        drop_storage index_key_format twophase txn_spill app_concurrency disk_full ;;
    crates/pg-engine/src/catalog/btsim*|crates/pg-engine/src/catalog/heapsim*|crates/pg-engine/src/exec/sizing*|crates/pg-engine/src/catalog/relsize.rs)
      echo models_kept big_tables heap_order_scan kept_plans ;;
    crates/pg-engine/src/catalog/*) echo catalog_format catalog_storage catalog_lazy_snapshot ddl_scaling poisoned_caches models_kept session_state ;;
    crates/pg-engine/src/sql/paths*|crates/pg-engine/src/sql/costs.rs|crates/pg-engine/src/sql/plan.rs|crates/pg-engine/src/sql/joins.rs|crates/pg-engine/src/session/litplan.rs|crates/pg-engine/src/session/prepared.rs)
      echo kept_plans models_kept parallel_scan heap_order_scan big_tables query_spill session_state ;;
    # (System catalogs' estimates, `explain::sys_rel_size`: session_state's catalog_estimates_follow_ddl.)
    crates/pg-engine/src/sql/explain.rs) echo session_state ;;
    crates/pg-engine/src/exec/parscan.rs|crates/pg-engine/src/exec/parallel_part.rs|crates/pg-engine/src/exec/partial.rs) echo parallel_scan ;;
    crates/pg-engine/src/exec/spill.rs|crates/pg-engine/src/exec/hashspill.rs|crates/pg-engine/src/exec/extsort.rs|crates/pg-engine/src/exec/workmem.rs|crates/pg-engine/src/exec/tuplestore.rs)
      echo query_spill txn_spill memory_load ;;
    crates/pg-engine/src/exec/vector.rs|crates/pg-engine/src/ext/vector*) echo pgvector_equality pgvector_hnsw pgvector_ivfflat ;;
    crates/pg-engine/src/exec/*) echo parallel_scan query_spill big_tables heap_order_scan stored_filters pk_clustered ;;
    crates/pg-engine/src/sql/deparse*|crates/pg-engine/src/sql/ruleutils*) echo deparse_identity ;;
    crates/pg-engine/src/sql/parse.rs|crates/pg-engine/src/stack.rs|crates/pg-engine/src/plpgsql/*) echo deep_input ;;
    crates/pg-engine/src/repl/*) echo logical_apply ;;
    crates/pg-engine/src/remote/*|crates/pg-engine/src/ext/fdw.rs|crates/pg-engine/src/ext/postgres_fdw*|crates/pg-engine/src/ext/dblink.rs)
      echo fdw_loopback fdw_traffic outbound ;;
    crates/pg-engine/src/log/*|crates/pg-engine/src/log.rs|crates/pg-engine/src/session/serverlog.rs)
      echo server_log lifecycle_log log_collector connection_log autovacuum_log ;;
    crates/pg-engine/src/autovacuum.rs|crates/pg-engine/src/session/ddl/vacuum*) echo autovacuum autovacuum_log vacuum_toast_measure ;;
    crates/pg-engine/src/server.rs|crates/pg-engine/src/hba.rs|crates/pg-engine/src/auth.rs|crates/pg-engine/src/session/state.rs|crates/pg-engine/src/configuration.rs)
      echo backend_lifecycle backend_status hba connection_log session_state standalone_defaults app_concurrency ;;
    crates/pg-engine/src/server_files.rs|crates/pg-engine/src/server_programs.rs) echo server_files ;;
    crates/pg-engine/src/types/xml*) echo xml_memory ;;
    crates/pg-engine/src/types/collation*|crates/pg-engine/src/types/text.rs) echo locale ;;
  esac
}
# QC_MAP=1 quick-check.sh <path>...: the test binaries (and CRASH, ALL) the paths map to, one a
# line, and nothing else done: tools/batch-train.sh asks which candidate a failing test points at.
if [ -n "${QC_MAP:-}" ]; then
  for f in "$@"; do tests_for "$f"; done | tr ' ' '\n' | grep . | sort -u
  exit 0
fi
SEL="golden wire wire_waits ${QC_TESTS:-}"
[ -n "${QC_ALL:-}" ] && SEL="$SEL ALL"
ENGINE=0
while read -r f; do
  # (The vendored skiplist is the memtable's: an engine change. vendor/kafka-protocol isn't the engine's.)
  case $f in crates/pg-engine/*|crates/pg-icu/*|crates/pg-snowball/*|Cargo.toml|Cargo.lock|vendor/crossbeam-skiplist/*) ENGINE=1 ;; esac
  SEL="$SEL $(tests_for "$f")"
  # The lib's unit tests cost a second build of the engine (cfg(test)): only for a changed file
  # that has some.
  case $f in crates/pg-engine/src/*.rs) grep -q '#\[test\]' "$f" 2>/dev/null && SEL="$SEL lib" ;; esac
done <"$D/changed"
if [ $ENGINE = 0 ]; then
  line diff ok "$t" "$(wc -l <"$D/changed") files changed, none in crates/pg-engine: nothing to check"
  exit 0
fi
# (No tool takes the host's processes or full privileges; the batch train asks the same first.)
[ ! -f "$TOOLS/test-containers.py" ] || python3 "$TOOLS/test-containers.py" >"$D/diff.log" 2>&1 || fail diff "$t" "tools/test-containers.py"
CRASH=0
case " $SEL " in *" CRASH "*) skip crash || CRASH=1 ;; esac
PGOCFG= CR=crash_random
if [ -n "${QC_PGO:-}" ]; then
  QC_PGO=$(realpath "$QC_PGO")
  [ -x "$QC_PGO/roll-engine" ] && [ -f "$QC_PGO/roll-engine.profdata" ] || fail diff "$t" "QC_PGO: no roll-engine and roll-engine.profdata in $QC_PGO"
  export PGREGRESS_ENGINE_BIN=$QC_PGO/roll-engine PGISOLATION_ENGINE_BIN=$QC_PGO/roll-engine PGDUMP_ENGINE_BIN=$QC_PGO/roll-engine
  skip crash || CRASH=1
  . "$TOOLS/dist-flags.sh"
  PGOCFG="build.rustflags=['-Cprofile-use=$QC_PGO/roll-engine.profdata','-Cllvm-args=-pgo-warn-missing-function'${DIST_RUSTFLAGS:+,'$DIST_RUSTFLAGS'}]"
  CR=crash_random@pgo
fi
# The crash step's builds: the run's profile, or with QC_PGO the shipped build's (the second in a
# process group of its own, for cleanup).
crash_build() { if [ -n "$PGOCFG" ]; then exec "$@" --profile dist --config "$PGOCFG"; else exec "$@" --profile "$PROF"; fi; }
case " $SEL " in *" ALL "*)
  SEL="lib $(ls crates/pg-engine/tests/*.rs | sed 's,.*/,,; s,\.rs$,,' | grep -v -x -e pg_regress -e pg_isolation -e pg_dump -e pg_contrib)" ;;
esac
SEL=$(for s in $SEL; do case $s in lib) echo lib ;; *) [ -f "crates/pg-engine/tests/$s.rs" ] && echo "$s" ;; esac; done | sort -u)
ARGS=$(for s in $SEL; do [ "$s" = lib ] && echo --lib || echo "--test $s"; done)
line diff ok "$t" "$(wc -l <"$D/changed") files against ${BASE%"${BASE#?????????}"}; tests: $(echo $SEL)$([ $CRASH = 1 ] && echo ', crash')${QC_PGO:+; PGO: $QC_PGO/roll-engine ($(sha256sum "$QC_PGO/roll-engine" | cut -c1-16))}"
[ -n "${QC_DRY:-}" ] && exit 0
keepalive

# --- containers, clippy and the build, side by side ----------------------------------------
REF=1
if skip regress && skip iso && skip dump; then REF=0; fi
if [ $REF = 1 ]; then
  [ -n "$P" ] || fail diff "$T0" "QC_PREFIX needed, or QC_SKIP=regress,iso,dump"
  t=$(now)
  # Held for this run (tools/ports.sh); the isolation reference keeps the port it runs on when
  # that one is safe.
  pick() { "$TOOLS/ports.sh" take $$ 1 "$@" 2>>"$D/ports.log"; }
  set -- $(echo "${QC_PORTS:-$(cat "$D/ports" 2>/dev/null)}" | tr , ' ') '' '' '' ''
  IRUN=$("$TOOLS/ref-containers.sh" port "$P" 2>/dev/null)
  PORTS="$(pick $1),$(pick $2),$(pick $3),$(pick ${IRUN:+=$IRUN} $4)"
  case ",$PORTS," in *,,*) fail ports "$t" "no free ports ($D/ports.log)" ;; esac
  [ -z "${QC_PORTS:-}" ] || [ "$QC_PORTS" = "$PORTS" ] || REPLACED=" (QC_PORTS $QC_PORTS: ports in the ephemeral range or in use replaced)"
  QC_PORTS=$PORTS; echo "$QC_PORTS" >"$D/ports"
  line ports ok "$t" "regress $(echo "$QC_PORTS" | cut -d, -f1), isolation $(echo "$QC_PORTS" | cut -d, -f2), pg_dump $(echo "$QC_PORTS" | cut -d, -f3), isolation reference $(echo "$QC_PORTS" | cut -d, -f4)${REPLACED:-}"
  : >"$D/infra"
  "$TOOLS/ref-containers.sh" up "$P" "$D" "$(echo "$QC_PORTS" | cut -d, -f4)" >"$D/containers.log" 2>&1 &
  CONT=$!
fi
if ! skip clippy; then
  tc=$(now)
  setsid sh -c 'cargo clippy -p pg-engine --all-targets --message-format=short >"$0/clippy.log" 2>&1; rc=$?; date +%s >"$0/clippy.end"; exit $rc' "$D" &
  CLIPPY=$!; KILLGRPS="$KILLGRPS $CLIPPY"; COMPILES="$COMPILES $CLIPPY"
fi
t=$(now)
artifacts() { python3 -I -c '
import json, sys
for l in sys.stdin:
    if not l.startswith("{"): continue
    # (A line cargo is still writing, when read while it builds: next time.)
    try: m = json.loads(l)
    except ValueError: continue
    if m.get("reason") == "compiler-artifact" and m.get("executable") and m["profile"]["test"]:
        k = m["target"]["kind"][0]
        print(("lib" if k == "lib" else m["target"]["name"]) + sys.argv[1], m["executable"])
' "$1"; }
: >"$D/build.log"; : >"$D/bins"
# The reference harnesses and the tests in one cargo. In two, one after the other, the lib's unit
# tests (the engine compiled again with cfg(test), wanted whenever a changed source file has
# some) waited for the lib and the harnesses: 10 and 14 minutes of a quick-check's build at
# heavy.sh's 2 jobs, each on about one thread while its front end ran (agent 363). The reference
# suites start when their three harnesses are linked, while the rest builds.
HARN=
[ $REF = 1 ] && HARN="--test pg_regress --test pg_isolation --test pg_dump"
: >"$D/build.json"
setsid sh -c 'd=$1; shift; cargo test "$@" >"$d/build.json" 2>>"$d/build.log"; rc=$?; date +%s >"$d/build.end"; exit $rc' sh "$D" \
  --profile "$PROF" -p pg-engine --no-run --message-format=json-render-diagnostics $HARN $ARGS &
BUILD=$!; KILLGRPS="$KILLGRPS $BUILD"
# A step's start as `line` wants it, for a step that ended at $1 (a file with the time) and not
# now: a wait for the train may lie between.
ended() { echo $(( $2 + $(now) - $(cat "$1" 2>/dev/null || now) )); }
# The binaries built so far. (Moved into place: the reference suites read the list while the build
# goes on, and one just emptied had them stop with "no binary built".)
built() { artifacts "" <"$D/build.json" >"$D/bins.new" && mv "$D/bins.new" "$D/bins"; }
if [ $REF = 1 ]; then
  harnesses() { built; [ -n "$(bin pg_regress)" ] && [ -n "$(bin pg_isolation)" ] && [ -n "$(bin pg_dump)" ]; }
  until harnesses; do
    kill -0 "$BUILD" 2>/dev/null || break
    sleep 2
  done
  harnesses || fail build "$t" "$(grep -m1 -E '^error' "$D/build.log")"
  wait "$CONT"; rc=$?
  if [ $rc = 3 ]; then
    # The isolation reference's port was taken: another one.
    IR=$(pick) && QC_PORTS=$(echo "$QC_PORTS" | cut -d, -f1-3),$IR && echo "$QC_PORTS" >"$D/ports" &&
      echo "containers: $(tail -1 "$D/containers.log"); the isolation reference on port $IR" >>"$D/infra" &&
      "$TOOLS/ref-containers.sh" up "$P" "$D" "$IR" >>"$D/containers.log" 2>&1; rc=$?
  fi
  [ $rc = 0 ] || fail containers "$T0" "$(tail -1 "$D/containers.log")"
  train_gap "the reference suites"
  : >"$D/ref.status"; : >"$D/train-waits"
  export QC_REF_CHAIN=1 QC_PREFIX QC_PORTS QC_DIR="$D" QC_PROFILE="$PROF" QC_SKIP="${QC_SKIP:-}"
  setsid "$TOOLS/quick-check.sh" </dev/null >"$D/ref-chain.log" 2>&1 &
  REFPID=$!; KILLGRPS="$KILLGRPS $REFPID"
  unset QC_REF_CHAIN
fi
wait "$BUILD"; built
[ -n "$(bin wire)" ] && ! grep -q '^error' "$D/build.log" || fail build "$t" "$(grep -m1 -E '^error' "$D/build.log")"
if [ $CRASH = 1 ]; then
  ( crash_build cargo test -p pg-engine --no-run --message-format=json-render-diagnostics --test crash_random ) 2>"$D/build-crash.log" \
    | artifacts "${PGOCFG:+@pgo}" >>"$D/bins"
  cat "$D/build-crash.log" >>"$D/build.log"
  STALE=
  if [ -n "$PGOCFG" ]; then
    STALE=$(python3 -I "$TOOLS/pgo-stale.py" "$QC_PGO/roll-engine.profdata" "$D/build-crash.log" | head -1)
    RENAMED=$(echo "$STALE" | sed -n 's/.* under another crate id (\([0-9.]*\)%).*/\1/p')
    python3 -I -c 'import sys; sys.exit(float(sys.argv[1] or 100) > 1)' "$RENAMED" ||
      fail crash "$t" "crash_random's pg_engine has another crate id than roll-engine's: ${RENAMED:-?}% of the profile's hot counts miss it (a dev-dependency's features? Cargo.toml's build-dependencies note): $STALE"
    STALE="; $STALE"
  fi
  # The power cut build compiles the engine again (a feature): alongside the tests.
  ( crash_build setsid cargo test -p pg-engine --no-run --message-format=json-render-diagnostics \
    --features powerloss --test crash_random >"$D/build-power.json" 2>"$D/build-power.log" ) &
  POWERB=$!; KILLGRPS="$KILLGRPS $POWERB"; COMPILES="$COMPILES $POWERB"
fi
line build ok "$(ended "$D/build.end" "$t")" "profile $PROF, $(wc -l <"$D/bins") test binaries"
if [ -n "${QC_CHECKED:-}" ]; then
  setsid cargo test --profile verify-checked -p pg-engine --no-run --message-format=json-render-diagnostics \
    $ARGS >"$D/build-checked.json" 2>"$D/build-checked.log" &
  CHECKB=$!; KILLGRPS="$KILLGRPS $CHECKB"; COMPILES="$COMPILES $CHECKB"
fi
slot_back

if ! skip clippy; then
  wait "$CLIPPY"; rc=$?
  [ $rc = 0 ] || fail clippy "$tc" "$(grep -m1 -E '^error' "$D/clippy.log")"
  CACHE=${QC_CLIPPY_CACHE:-$HOME/.cache/pg-engine-train/clippy}
  python3 -I - "$D/clippy.log" "$D/changed" "$CACHE/$BASE.txt" "$BASE" >"$D/clippy-new.txt" <<'PY'
import os, re, subprocess, sys
log, changed, cache, base = sys.argv[1:5]
files = set(open(changed).read().split())
pat = re.compile(r'^(\S+?):(\d+):\d+: warning: (.*)$')
now = [(m[1], int(m[2]), m[3]) for m in map(pat.match, open(log, errors='replace')) if m and m[1] in files]
if os.path.exists(cache):
    # The base head's warnings (kept by the batch train): new when a file has more warnings
    # with that message than the base had.
    old = {}
    for m in map(pat.match, open(cache, errors='replace')):
        if m: old[(m[1], m[3])] = old.get((m[1], m[3]), 0) + 1
    seen = {}
    for f, n, msg in now:
        seen[(f, msg)] = seen.get((f, msg), 0) + 1
        if seen[(f, msg)] > old.get((f, msg), 0): print(f'{f}:{n}: {msg}')
else:
    # No record of the base: new when on a line the diff added or changed (or in a new file).
    touched, cur = {}, None
    diff = subprocess.run(['git', 'diff', '-U0', base, '--', *sorted(files)], capture_output=True, text=True).stdout
    for l in diff.splitlines():
        if l.startswith('+++ '): cur = l[6:] if l.startswith('+++ b/') else None
        elif l.startswith('@@') and cur:
            m = re.search(r'\+(\d+)(?:,(\d+))?', l)
            touched.setdefault(cur, set()).update(range(int(m[1]), int(m[1]) + int(m[2] or 1)))
    for f, n, msg in now:
        if n in touched.get(f, ()) or f not in touched: print(f'{f}:{n}: {msg}')
PY
  NEW=$(wc -l <"$D/clippy-new.txt")
  [ "$NEW" = 0 ] || fail clippy "$tc" "$NEW new warning(s) in changed files ($D/clippy-new.txt): $(head -1 "$D/clippy-new.txt")"
  line clippy ok "$(ended "$D/clippy.end" "$tc")" "$(grep -c ': warning: ' "$D/clippy.log") warnings, none new in changed files"
fi
slot_back

# --- crate tests and the crash stage -------------------------------------------------------
# A reference suite that failed meanwhile stops the run at once.
ref_failed() {
  [ $REF = 1 ] || return 0
  set -- $(grep -m1 '^[a-z]* FAIL ' "$D/ref.status")
  [ $# -gt 0 ] || return 0
  step=$1 secs=$3; shift 3
  echo "qc $step FAIL ${secs}s $* (log: $D/$step.log)"; cleanup; exit 1
}
train_gap "the tests"
t=$(now); : >"$D/tests.log"
for s in $SEL; do
  echo "=== $s" >>"$D/tests.log"
  run "$s" >>"$D/tests.log" 2>&1 ||
    fail tests "$t" "$s: $(sed -n "/^=== $s\$/,\$p" "$D/tests.log" | grep -E '^test .* FAILED$' | head -3 | tr '\n' ' ')"
  ref_failed
  slot_back
done
line tests ok "$t" "$(grep -o '[0-9]* passed' "$D/tests.log" | awk '{s += $1} END {print s}') passed in $(echo $SEL | wc -w) binaries"
if [ $CRASH = 1 ]; then
  train_gap "the crash step"
  t=$(now)
  CRASH_SEEDS=1,2,3 CRASH_ROUNDS=2 run $CR >"$D/crash.log" 2>&1 ||
    fail crash "$t" "seeds 1-3 x 2: $(grep -m1 'panicked' "$D/crash.log")"
  wait "$POWERB"; artifacts @power <"$D/build-power.json" >>"$D/bins"
  slot_back
  [ -n "$(bin crash_random@power)" ] || fail crash "$t" "powerloss build: $(grep -m1 -E '^error' "$D/build-power.log")"
  run crash_random@power --exact power_cut_at_every_point >>"$D/crash.log" 2>&1 ||
    fail crash "$t" "power_cut_at_every_point: $(grep 'panicked' "$D/crash.log" | tail -1)"
  run crash_random@power --exact power_cut_after_a_full_disk_at_every_point >>"$D/crash.log" 2>&1 ||
    fail crash "$t" "power_cut_after_a_full_disk_at_every_point: $(grep -A1 'panicked' "$D/crash.log" | tail -1)"
  BIN=
  if [ -n "$PGOCFG" ]; then
    python3 -I "$TOOLS/crash-binary.py" "$QC_PGO/roll-engine" --seed 1 >"$D/crash-binary.log" 2>&1 ||
      fail crash "$t" "crash-binary.py: $(grep -m1 -A1 'FAILED' "$D/crash-binary.log" | tr '\n' ' ') (log: $D/crash-binary.log)"
    BIN=", crash-binary.py seed 1 ($(tail -1 "$D/crash-binary.log" | sed 's/^crash-binary: //'))"
  fi
  line crash ok "$t" "seeds 1-3 x 2 rounds, power_cut_at_every_point, power_cut_after_a_full_disk_at_every_point${CR#crash_random}$BIN${STALE:-}"
fi
if [ -n "${QC_CHECKED:-}" ]; then
  train_gap "the checked step"
  t=$(now); : >"$D/checked.log"
  wait "$CHECKB"; artifacts @checked <"$D/build-checked.json" >>"$D/bins"
  slot_back
  for s in $SEL; do
    [ -n "$(bin "$s@checked")" ] || fail checked "$t" "verify-checked build of $s: $(grep -m1 -E '^error' "$D/build-checked.log")"
    echo "=== $s" >>"$D/checked.log"
    run "$s@checked" >>"$D/checked.log" 2>&1 ||
      fail checked "$t" "$s: $(sed -n "/^=== $s\$/,\$p" "$D/checked.log" | grep -E '^test .* FAILED$' | head -3 | tr '\n' ' ')"
    ref_failed
  done
  line checked ok "$t" "$(grep -o '[0-9]* passed' "$D/checked.log" | awk '{s += $1} END {print s}') passed in $(echo $SEL | wc -w) binaries (verify-checked)"
fi

# --- the reference suites' results, as they come -------------------------------------------
if [ $REF = 1 ]; then
  printed=0
  while :; do
    alive=1; kill -0 "$REFPID" 2>/dev/null || alive=0
    while [ "$printed" -lt "$(wc -l <"$D/ref.status")" ]; do
      printed=$((printed + 1))
      set -- $(sed -n "${printed}p" "$D/ref.status")
      [ "$1" = done ] && break 2
      step=$1 res=$2 secs=$3; shift 3
      [ "$res" = ok ] || { echo "qc $step FAIL ${secs}s $* (log: $D/$step.log)"; cleanup; exit 1; }
      echo "qc $step ok ${secs}s $*"
    done
    [ $alive = 1 ] || fail regress "$T0" "the reference suites stopped early ($D/ref-chain.log)"
    sleep 5
  done
  KILLGRPS=
fi
[ -s "$D/train-waits" ] && cat "$D/train-waits"
kill "$KEEP" 2>/dev/null
line all ok "$T0" "$(git rev-parse --short=9 HEAD)$([ -n "$(git status --porcelain --untracked-files=no)" ] && echo ' + uncommitted changes')"
