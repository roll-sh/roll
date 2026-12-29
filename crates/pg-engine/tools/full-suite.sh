#!/bin/sh
# The verification train's second tier (tools/train-tiers.sh's TIER_FULL: the assertions build's
# tests, the crash and power stages, isolation, pg_dump_tap), off the landing path: on origin's
# head, after tools/batch-train.sh's gate has landed candidates there (tests/difftest/STATUS.md,
# "Verification train").
#
#   crates/pg-engine/tools/full-suite.sh --start   # batch-train.sh does, after a landing
#
# returns at once: the suite runs detached in a systemd user unit (pg-engine-full-suite-<time>,
# under `sg docker`), one at a time (a mkdir lock; a second start only leaves word that origin
# may have moved), at nice 19, below the gate's caps line. It runs the full tier on origin's
# head, built from nothing in a worktree, target and containers of its own ($BT_HOME/full/wt,
# <FS_PREFIX>-...), and again while origin's head is one it has not judged. For each head:
#   green   the head is the last green one ($BT_HOME/full/green)
#   red     the failing stages (and only the failing tests) run again on the same head: passing
#           then, flakes (the batch train's ledger, $BT_HOME/flakes.tsv), and the head is green.
#           Red twice: the candidate at fault among those landed since the last green head (the
#           landings' records, $BT_HOME/landed/; a commit landed otherwise is one of its own):
#           when the failing tests point at one (batch-train.sh's "suspect": quick-check's path
#           map), that one, else the first whose prefix fails, by halving. That candidate's
#           commits are reverted in one commit on the head, and the failing stages run on
#           exactly that tree, twice.
#   revert  green both times, and no failing test in the flake ledger: the revert is pushed to
#           the branch with tools/push.sh. Its removal guard refuses any revert by design, so
#           the push carries a review written here (PUSH_REMOVAL_REVIEW: the remote, the head
#           and each file's blobs, the reason the two green runs). When origin moved meanwhile
#           the revert is made again on the new head (the suite runs there next anyway).
#           A line "revert ask" in $BT_HOME/caps: pushed as branch revert/<candidate>-<head>
#           instead, for someone to look at.
#   needs a look   otherwise (a failing test the ledger knows, no green head recorded, nothing
#           landed since it, a revert that does not apply or does not make it green twice):
#           nothing is pushed, and the head is not judged again.
# $BT_HOME/full/result (the latest) and reports/<head>.txt say which: "full <head> green",
# "... green (flakes)", "... red: reverted <candidate> (agents ...) as <commit>", "... red: needs
# a look: <why>", then the failing stages' status lines and first failing tests, and what each
# pass found. Every pass keeps its logs in $BT_HOME/full/runs/<time>-<head>/pass.<N>/.
#
# Random queries: after the first pass of a head whose build is good, two generators run queries
# no head has run (their seeds are the time) on PostgreSQL 18.6 and on the checked build, whose own
# assertions count too: tools/random-joins.py FS_RANDOM_QUERIES (5000; 0: nothing here runs) joins
# and half as many of its wide shapes, tools/random-queries.py 2 minutes of its own and one of the
# areas `pulled` and `selfjoins` alone, and tools/random-serializable.py 90 seconds: SERIALIZABLE
# transactions whose committed results must have a serial order (18.6 is asked about a find only);
# then tools/random-sessions.py 90 seconds of index scans and concurrent builds beside writers.
# Eleven minutes in all. Queries that differ are bugs old or new, a different set each time: no candidate is at fault
# for them, nothing is reverted and the head stays as green as its stages. The first line says
# "...; random joins: <n> differ (seeds <a>-<b>)" (or wide joins, random queries, pulled-up queries, random sessions), the report what
# each gave and how to run them again, and every run is a line of $BT_HOME/random-joins.tsv (when,
# head, seeds, what it said, which).
#
# Definitions of the build before: with them runs tools/across-builds.py, a minute: views, checks, policies and bodies made by one build
# (the maker, $BT_HOME/full/maker) and used by the head's. It is reported as the random queries are; a text that prints better now differs too.
# The maker is the build of the last sync to main, which real databases were upgraded by: whoever syncs puts it there (maker.head: its
# commit) and makes maker.synced. Until then it is the last green head's, put there here.
#
# Measurements (the lanes): a crash or power stage and a measurement never overlap. Before each
# such stage the train waits for marked measurements to end (TRAIN_MEASURE_YIELD; tools/lane.sh
# marks them through tools/train-wait.sh --measure, which also keeps a measurement from starting
# while this suite runs a head: $BT_HOME/full/running), and before each head it lets waiting
# measurements go first, FS_YIELD_MAX seconds at most (600): it had stood 30 minutes a head
# for a measurement that the gates, one after another, kept out. Also while a batch train
# runs: that ends within minutes, and the measurement starts then, with the suite still
# holding back. (It did not wait beside a train until 2026-12-20, when a head ended in a
# gate's last seconds, the next began at once, and two measurements had waited 45 and 25
# minutes through two heads.)
#
# Environment: BT_HOME (default ~/.cache/pg-engine-train; its caps file's jobs, threads, pool,
# crash and refs lines apply), FS_PREFIX (containers, default btf), FS_CPUS (default the build
# CPUs 0-5,18-23), FS_DRY=1 (judge, push nothing), FS_TRAIN_SCRIPT (another train script, to
# test this one), FS_RANDOM_TOOL, FS_RANDOM_QUERIES_TOOL (another random-joins.py, random-queries.py, the same), FS_SERIALIZABLE_TOOL (another random-serializable.py), FS_RANDOM_SESSIONS_TOOL (another random-sessions.py), FS_ACROSS_TOOL (another across-builds.py), FS_MIN_FREE_MB (default 76800: no head starts with less free disk).
set -u
BRANCH=docs/postgres-architecture-strategy
H=${BT_HOME:-$HOME/.cache/pg-engine-train}
F=$H/full
P=${FS_PREFIX:-btf}
CPUS=${FS_CPUS:-0-5,18-23}
SELF=$(cd "$(dirname "$0")" && pwd)/full-suite.sh
TOOLS=$(dirname "$SELF")
REPO=$(cd "$TOOLS/../../.." && pwd)
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/usr/bin:/bin"
. "$TOOLS/train-tiers.sh"
mkdir -p "$F/reports" "$F/runs"

# --- start: detach ---------------------------------------------------------------------------
if [ "${1:-}" = --start ]; then
  # (One that is running goes on while origin moves; this in case it is just about to end.)
  : >"$F/again"
  if [ -n "$(systemctl --user list-units --no-legend --state=active 'pg-engine-full-suite-*' 2>/dev/null)" ]; then
    echo "full suite: one is running ($F/log)"
    exit 0
  fi
  UNIT=pg-engine-full-suite-$(date +%Y%m%d-%H%M%S)
  systemd-run --user --unit="$UNIT" --collect --quiet -p LimitNOFILE=524288 -p WorkingDirectory="$REPO" \
    --setenv=PATH="$PATH" --setenv=HOME="$HOME" --setenv=BT_HOME="$H" --setenv=FS_PREFIX="$P" --setenv=FS_CPUS="$CPUS" \
    --setenv=FS_UNIT="$UNIT" \
    --setenv=FS_DRY="${FS_DRY:-}" --setenv=FS_TRAIN_SCRIPT="${FS_TRAIN_SCRIPT:-}" ${HEAVY_LOCK:+--setenv=HEAVY_LOCK="$HEAVY_LOCK"} \
    /usr/bin/sg docker -c "exec $SELF >>$F/log 2>&1" || exit 1
  echo "full suite $UNIT: $F/result (progress in $F/log)"
  exit 0
fi

# --- detached --------------------------------------------------------------------------------
log() { echo "$(date +%T) $*"; }
LOCK=$F/lock
if ! mkdir "$LOCK" 2>/dev/null; then
  # (This process's own lock: the script has changed and took over from its older text, below.)
  if [ "$(cat "$LOCK/pid" 2>/dev/null)" = "$$" ]; then :
  elif [ -f "$LOCK/pid" ] && ! kill -0 "$(cat "$LOCK/pid")" 2>/dev/null; then rm -rf "$LOCK"; mkdir "$LOCK" || exit 1
  else : >"$F/again"; log "another full suite holds the lock ($(cat "$LOCK/pid" 2>/dev/null)): left word"; exit 0; fi
fi
echo $$ >"$LOCK/pid"
# The suite is one process from head to head for as long as origin keeps moving, hours of it,
# and went on as the script it was started as: on 2026-12-19 a unit started at 01:27 knew
# nothing of what landed after (a caps line of cand/a363-22 would have done nothing until it
# was stopped by hand). Before each head it compares this file with what it read, and a
# changed one takes over: the same process, the same lock.
SUM=$(sha256sum "$SELF" 2>/dev/null | cut -c1-16)
WT=$F/wt TD=$F/train
LEDGER=$H/flakes.tsv
trap 'rm -f "$F/running"; rm -rf "$LOCK"' EXIT
ident() { echo "$1 $(sed 's/.*) //' "/proc/$1/stat" | cut -d' ' -f20)"; }
G="-c user.name=pg-engine-full-suite -c user.email=full-suite@localhost"
rep() { echo "$*" >>"$RD/report"; }
# git fetch, again when it fails (another fetch of this repository holds a ref's lock for a
# moment: the gate's): FS_FETCH_TRIES times (6), FS_FETCH_WAIT seconds apart (10). A suite that
# gave up at the first failure left the landed head unjudged until the next landing.
fetch() {
  n=1
  until git "$@"; do
    [ "$n" -lt "${FS_FETCH_TRIES:-6}" ] || return 1
    log "fetch failed ($n): again in ${FS_FETCH_WAIT:-10} s"
    n=$((n + 1)); sleep "${FS_FETCH_WAIT:-10}"
  done
}
cap() { awk -v k="$1" '$1 == k && $2 ~ /^[1-9][0-9]*$/ {print $2; exit}' "$H/caps" 2>/dev/null; }
# A head's build is three engine builds side by side (verify, verify-power, verify-checked), 16
# to 26 minutes of a head's 29 to 36 when each starts from the dependencies (2026-12-19, five
# heads). With "fullincremental 1" in the caps file they are incremental, as the gate's are
# ("incremental 1": its build 1 to 4 minutes warm for 17 cold), and the build stays between
# heads: the caches no build has written for 6 hours go (build-prune.sh --stale). It goes down
# to the dependencies, as before, once it is over FS_KEEP_MAX_MB (30000, everything in the
# target directory) or the disk has under FS_KEEP_MIN_FREE_MB (61440) free at a head's end.
# The machine's cleanup of builds deletes a directory nothing has written to for 10 minutes
# when the disk is short: a unit of the suite's own, pg-engine-full-keepalive, writes to it
# while a head runs and for FS_KEEP_SECONDS (3600) after the last one (the time of
# full/kept, and full/running's process); then it ends and the cleanup may take the build.
# FS_KEEPALIVE=0: no unit.
keepalive() {
  touch "$F/kept"
  [ "${FS_KEEPALIVE:-1}" != 0 ] || return 0
  systemctl --user is-active -q pg-engine-full-keepalive 2>/dev/null && return 0
  systemd-run --user --unit=pg-engine-full-keepalive --collect --quiet \
    sh -c 'while [ -d "$0" ]; do
      p=$(cut -d" " -f1 "$1/running" 2>/dev/null)
      [ -n "$p" ] && kill -0 "$p" 2>/dev/null || [ $(( $(date +%s) - $(stat -c %Y "$1/kept" 2>/dev/null || echo 0) )) -lt "$2" ] || break
      touch "$0/.keepalive"; sleep 110
    done' "$WT/target" "$F" "${FS_KEEP_SECONDS:-3600}" 2>/dev/null || true
}
# After a head: what stays of its build.
keep() {
  if [ "$(cap fullincremental)" = 1 ]; then
    BUILD_PRUNE_ROOT="$WT" "$TOOLS/build-prune.sh" --stale 6 "$WT/target" 2>&1 | tail -1
    mb=$(du -sm "$WT/target" 2>/dev/null | cut -f1) free=$(df -Pm "$WT" | awk 'NR==2 {print $4}')
    if [ "${mb:-0}" -gt "${FS_KEEP_MAX_MB:-30000}" ]; then
      log "the kept build is $mb MB, over ${FS_KEEP_MAX_MB:-30000}: down to the dependencies"
    elif [ "${free:-0}" -lt "${FS_KEEP_MIN_FREE_MB:-61440}" ]; then
      log "$free MB free, under ${FS_KEEP_MIN_FREE_MB:-61440}: the build goes down to the dependencies"
    else
      log "build kept ($mb MB)"
      keepalive; return 0
    fi
  fi
  BUILD_PRUNE_ROOT="$WT" "$TOOLS/build-prune.sh" "$WT/target" 2>&1 | tail -1
}

# Run the train's stages $1 (tests $2) on the worktree as it is: status in $TD/status, the
# pass's logs kept in $RD/pass.<N>.
train() {
  PD=$RD/pass.$PASS
  log "pass $PASS on $(git -C "$WT" rev-parse --short=9 HEAD): stages $1${2:+, tests $2}"
  echo "=== pass $PASS" >>"$RD/train.log"
  J=$(cap jobs) T=$(cap threads) PL=$(cap pool) CJ=$(cap crash) RF=$(cap refs)
  # (Its unit's CPU weight, batch-train.sh's header: a caps line "fullweight N".)
  CW=$(cap fullweight)
  [ -z "$CW" ] || [ -z "${FS_UNIT:-}" ] || systemctl --user set-property --runtime "$FS_UNIT" CPUWeight="$CW" 2>/dev/null
  # (Its builds incremental and kept between heads, `keep` below: a caps line "fullincremental 1".)
  INC=$(cap fullincremental)
  [ "$INC" = 1 ] && keepalive
  ICU=$H/icu4c/$(sha256sum "$WT/crates/pg-icu/build.rs" | cut -c1-16)
  mkdir -p "$ICU"
  HEAVY_NO_SLOT=1 HEAVY_NICE=19 taskset -c "$CPUS" "$WT/crates/pg-engine/tools/heavy.sh" env TRAIN_DIR="$TD" TRAIN_PREFIX="$P" \
    PG_ICU_CACHE="$ICU" ${J:+TRAIN_JOBS="$J"} ${T:+TRAIN_THREADS="$T"} ${PL:+TRAIN_POOL="$PL"} \
    ${CJ:+TRAIN_CRASH_JOBS="$CJ"} ${RF:+TRAIN_REF_POOL="$RF"} ${INC:+TRAIN_INCREMENTAL="$INC"} TRAIN_MEASURE_YIELD=1 TRAIN_NO_CHECKOUT=1 \
    CARGO_TARGET_DIR="$WT/target" TRAIN_STAGES="$1" TRAIN_TESTS="${2:-}" \
    "${FS_TRAIN_SCRIPT:-$WT/crates/pg-engine/tools/verification-train.sh}" >>"$RD/train.log" 2>&1
  mkdir -p "$PD"
  (cd "$TD" && for f in status ports infra ./*.log ./*.fails tests iso/report pgdump/report \
    iso/out/engine.log pgdump/engine.log pgdump/tap-engine.log pgdump/tap-*.out; do
    [ -e "$f" ] && mkdir -p "$PD/$(dirname "$f")" && cp -rp "$f" "$PD/$(dirname "$f")/"; done)
  PASS=$((PASS + 1))
  log "pass $((PASS - 1)): failing: $(failing)"
}
# The failing stages of the last pass as TRAIN_STAGES names ("" when green), its failing tests
# as TRAIN_TESTS entries, and every failing name as the flake ledger has them.
failing() {
  f=$(awk '$2 ~ /^[0-9]+$/ && $2 != 0 && $1 != "head" && $1 != "done" && $1 != "engine-bin" {print $1}' "$TD/status" |
    sed 's/^power-cut$/power/; s/^crash-power.*/power/; s/^crash-binary$/crash/; s/^isolation$/iso/' | sort -u | paste -sd, -)
  grep -q '^done ' "$TD/status" || f="${f:+$f,}unfinished"
  echo "$f"
}
fail_bins() { python3 -I "$TOOLS/train-why.py" retry "$TD/status"; }
green() { [ -z "$(failing)" ]; }
names() {
  for st in $(awk '$2 ~ /^[0-9]+$/ && $2 != 0 && $1 != "head" && $1 != "done" && $1 != "engine-bin" {print $1}' "$1/status"); do
    f=$(echo "$st" | sed 's/^isolation$/iso/')
    if [ -s "$1/$f.fails" ]; then cut -f1 "$1/$f.fails"; else echo "$st"; fi
  done | sort -u
}
why() {
  awk '$2 ~ /^[0-9]+$/ && $2 != 0 && $1 != "head" && $1 != "done" && $1 != "engine-bin" {print "  " $0}' "$TD/status" >>"$RD/report"
  grep -q '^done ' "$TD/status" || rep "  (the train did not finish: $RD/train.log)"
  for f in "$TD"/*.fails; do
    [ -s "$f" ] && head -5 "$f" | sed "s/^/    $(basename "$f" .fails): /; s/\t/: /" >>"$RD/report"
  done
}
# The candidates landed in ($1, $2], oldest first, one a line: "<name> <commit>...". A commit no
# landing's record names is one of its own, named by its hash.
units() {
  git -C "$WT" rev-list --reverse --no-merges "$1..$2" >"$RD/commits"
  cat "$H"/landed/* 2>/dev/null | grep -v '^base ' >"$RD/records"
  python3 -I - "$RD/commits" "$RD/records" <<'PY'
import sys
commits = open(sys.argv[1]).read().split()
whose = {}
for l in open(sys.argv[2]):
    f = l.split()
    for sha in f[1:]:
        whose[sha] = f[0]
out = []
for c in commits:
    name = whose.get(c, c[:9])
    if out and out[-1][0] == name and name in whose.values():
        out[-1][1].append(c)
    else:
        out.append((name, [c]))
for name, shas in out:
    print(name, *shas)
PY
}
# The line number in $U of the one candidate the failing stages $S and tests $B point at.
suspect() {
  want=$(echo "$B" | tr ' ' '\n' | sed 's/::.*//' | sort -u)
  case ",$S," in *,crash,*|*,power,*) want="$want CRASH" ;; esac
  [ -n "$(echo $want)" ] || return 0
  hit= n=0
  while read -r name first rest; do
    n=$((n + 1)); last=${rest##* }; last=${last:-$first}
    files=$(git -C "$WT" diff --name-only "$first^" "$last" </dev/null)
    map=$(QC_MAP=1 QC_DIR="$RD/qc-map" "$TOOLS/quick-check.sh" $files 2>/dev/null </dev/null | tr '\n' ' ')
    for w in $want; do
      case " $map " in *" $w "*|*" ALL "*) hit="$hit $n"; break ;; esac
    done
  done <"$U"
  set -- $hit
  [ $# = 1 ] && echo "$1"
  return 0
}
agents() { git -C "$WT" log --no-walk --format=%s "$@" | grep -o '(agent [0-9]*)' | tr -dc '0-9\n' | sort -un | paste -sd' ' -; }
# Check out $ON with the candidate "<name> <commit>..." reverted in one commit ($REV): 1 when
# the revert does not apply (or changes nothing).
revert_tree() {
  name=$1; shift
  git -C "$WT" revert --abort 2>/dev/null
  git -C "$WT" checkout -q --detach -f "$ON" && git -C "$WT" clean -qfd
  back=$(for c in "$@"; do echo "$c"; done | tac | paste -sd' ' -)
  # shellcheck disable=SC2086
  if git -C "$WT" $G revert --no-commit $back >>"$RD/revert.log" 2>&1 &&
    git -C "$WT" $G commit -q -m "pg-engine: revert $name: the full suite failed with it on $(echo "$HEAD_O" | cut -c1-9) ($S${B:+: $B}) and passed twice without it. Reverts $(for c in "$@"; do echo "$c" | cut -c1-10; done | paste -sd' ' -) (tools/full-suite.sh)" >>"$RD/revert.log" 2>&1; then
    REV=$(git -C "$WT" rev-parse HEAD)
    return 0
  fi
  git -C "$WT" revert --abort 2>/dev/null
  git -C "$WT" reset -q --hard "$ON"
  return 1
}
# The failing stages, twice, on the head with candidate (line $1 of $U) reverted.
try_revert() {
  # shellcheck disable=SC2046
  set -- $(sed -n "${1}p" "$U")
  ON=$HEAD_O
  if ! revert_tree "$@"; then
    WHY="the revert of $1 does not apply on $(echo "$HEAD_O" | cut -c1-9) ($RD/revert.log)"
    rep "$1 reverted: does not apply"
    return 1
  fi
  for again in first second; do
    train "build,$S" "$B"
    if ! green; then
      WHY="with $1 reverted the $again run still fails $(failing)"
      rep "$1 reverted (pass $((PASS - 1))): the $again run fails $(failing)"
      return 1
    fi
  done
  rep "$1 reverted (passes $((PASS - 2)), $((PASS - 1))): $S passes twice"
  return 0
}
# Push the revert $REV of candidate "$@" (name, commits), as the caps file says.
push_revert() {
  name=$1; shift
  who=$(agents "$@")
  if [ -n "${FS_DRY:-}" ]; then
    VERDICT="red: dry run: would revert $name (agents ${who:-?}) as $REV"
    return
  fi
  if [ "$(awk '$1 == "revert" {print $2; exit}' "$H/caps" 2>/dev/null)" = ask ]; then
    b=revert/$(echo "$name" | tr / -)-$(echo "$HEAD_O" | cut -c1-9)
    if git -C "$WT" push -q origin "$REV:refs/heads/$b" >>"$RD/push.log" 2>&1; then
      VERDICT="red: needs a look: the revert of $name (agents ${who:-?}) is on branch $b, not pushed to $BRANCH (caps: revert ask)"
    else
      VERDICT="red: needs a look: the revert of $name could not be pushed as branch $b ($RD/push.log)"
    fi
    return
  fi
  fetch -C "$WT" fetch -q origin "$BRANCH"
  now=$(git -C "$WT" rev-parse "origin/$BRANCH")
  if [ "$now" != "$HEAD_O" ]; then
    ON=$now
    if ! revert_tree "$name" "$@"; then
      VERDICT="red: needs a look: origin moved to $(echo "$now" | cut -c1-9) and the revert of $name (agents ${who:-?}) does not apply there"
      return
    fi
    rep "origin had moved to $(echo "$now" | cut -c1-9): the revert is made again there, and not run again"
  fi
  python3 -I - "$WT" "$now" "$REV" "$RD/review.json" "full suite red twice on $HEAD_O ($S${B:+: $B}); green twice with $name reverted" <<'PY'
import json, subprocess, sys
wt, remote, head, out, reason = sys.argv[1:6]
def git(*a):
    r = subprocess.run(['git', '-C', wt, *a], capture_output=True, text=True)
    return r.stdout.strip() if r.returncode == 0 else None
files = {}
for path in (git('diff', '--name-only', remote, head) or '').split('\n'):
    before = git('rev-parse', f'{remote}:{path}') if path else None
    if before:
        files[path] = {'before': before, 'after': git('rev-parse', f'{head}:{path}')}
json.dump({'remote': remote, 'head': head, 'reason': reason, 'files': files}, open(out, 'w'), indent=1)
PY
  if (cd "$WT" && PUSH_REMOVAL_REVIEW="$RD/review.json" crates/pg-engine/tools/push.sh) >"$RD/push.log" 2>&1; then
    VERDICT="red: reverted $name (agents ${who:-?}) as $REV"
  else
    VERDICT="red: needs a look: the push of the revert of $name failed: $(grep -v '^ *$' "$RD/push.log" | head -3 | paste -sd' ' -)"
  fi
}
# Tests that failed in pass $1 and passed in pass $2: into the ledger (as batch-train.sh's).
flakes() {
  a=$RD/pass.$1 b=$RD/pass.$2
  names "$a" >"$RD/names.a"; names "$b" >"$RD/names.b"
  grep -vxF -f "$RD/names.b" "$RD/names.a" | while read -r name; do
    msg=$(cat "$a"/*.fails 2>/dev/null | awk -F'\t' -v t="$name" '$1 == t {print $2; exit}')
    printf '%s\t%s\t%s\t%s\t%s\n' "$(date -u +%Y-%m-%dT%H:%MZ)" "$(echo "$HEAD_O" | cut -c1-9)" full "$name" "$msg" >>"$LEDGER"
    rep "flake $name: $msg"
  done
}

# One generator's run on the checked build of the head: random_run <name> <seeds> <how to run it again> <its command...>.
# $RANDOM_SAYS when some answers differ.
random_run() {
  what=$1 seeds=$2 again=$3; shift 3
  log "$what, seeds $seeds"
  out=$RD/$(echo "$what" | tr ' ' -).log
  HEAVY_NO_SLOT=1 nice -n 19 timeout "${FS_RANDOM_MAX:-900}" python3 -I "$@" --cpus "$CPUS" >"$out" 2>&1
  rc=$?
  d=$(sed -n 's/^seed .* \([0-9][0-9]*\) different$/\1/p' "$out" | awk '{n += $1} END {print n + 0}')
  if [ "$rc" = 0 ]; then says="0 differ"
  elif [ "$d" -gt 0 ]; then says="$d differ"
  else says="did not run ($rc: $(tail -1 "$out" | cut -c1-200))"; fi
  log "$what: $says"
  printf '%s\t%s\t%s\t%s\t%s\n' "$(date -u +%Y-%m-%dT%H:%MZ)" "$(echo "$HEAD_O" | cut -c1-9)" "$seeds" "$says" "$what" >>"$H/random-joins.tsv"
  [ "$rc" = 0 ] && return 0
  RANDOM_SAYS="$RANDOM_SAYS; $what: $says (seeds $seeds)"
  rep "$what: $says. Again, with a verify-checked roll-engine: $again"
  grep -v '^seed ' "$out" | cut -c1-2000 | head -60 | sed 's/^/    /' >>"$RD/report"
}
bin=$WT/target/verify-checked/roll-engine
# The random queries, with seeds no head has had (the time).
random_joins() {
  n=${FS_RANDOM_QUERIES:-5000} T=$WT/crates/pg-engine/tools
  [ "$n" -gt 0 ] && [ -x "$bin" ] && awk '$1 == "build" && $2 == 0 {ok = 1} END {exit !ok}' "$TD/status" || return 0
  a=$(date +%s); b=$((a + (n + 2499) / 2500 - 1)) each=$((n < 2500 ? n : 2500))
  J=${FS_RANDOM_TOOL:-$T/random-joins.py} Q=${FS_RANDOM_QUERIES_TOOL:-$T/random-queries.py}
  random_run "random joins" "$a-$b" "tools/random-joins.py <it> $a-$b --n $each" "$J" "$bin" "$a-$b" --n "$each"
  [ -e "$J" ] && random_run "wide joins" "$a" "tools/random-joins.py <it> $a --n $each --shapes wide" "$J" "$bin" "$a" --n "$each" --shapes wide
  [ -e "$Q" ] && random_run "random queries" "$a" "tools/random-queries.py <it> --seed $a --seconds 120" "$Q" "$bin" --seed "$a" --seconds 120
  # (These two are for the checked build alone: a value read from the wrong row outside is told by its type, deepen::assert_numbered.)
  [ -e "$Q" ] && random_run "pulled-up queries" "$a" "tools/random-queries.py <it> --seed $a --seconds 60 --areas pulled,selfjoins" "$Q" "$bin" --seed "$a" --seconds 60 --areas pulled,selfjoins
  SER=${FS_SERIALIZABLE_TOOL:-$T/random-serializable.py}
  [ -e "$SER" ] && random_run "random serializable" "$a" "tools/random-serializable.py <it> --seed $a --seconds 90" "$SER" "$bin" --seed "$a" --seconds 90
  R=${FS_RANDOM_SESSIONS_TOOL:-$T/random-sessions.py}
  [ -e "$R" ] && random_run "random sessions" "$a" "tools/random-sessions.py <it> --seed $a --seconds 90" "$R" "$bin" --seed "$a" --seconds 90
  AB=${FS_ACROSS_TOOL:-$T/across-builds.py} M=$F/maker
  [ -e "$AB" ] && [ -x "$M" ] && random_run "definitions of the build before" "$(cut -c1-9 "$M.head" 2>/dev/null)" "tools/across-builds.py <it> --maker $M" "$AB" "$bin" --maker "$M"
}
# The build of a green head makes the definitions that the next one uses, while no sync to main has said which does.
keep_maker() {
  [ -x "$bin" ] && [ ! -e "$F/maker.synced" ] || return 0
  cp "$bin" "$F/maker.new" && mv "$F/maker.new" "$F/maker" && echo "$HEAD_O" >"$F/maker.head"
}
# Judge origin's head $HEAD_O: $VERDICT.
judge() {
  git -C "$WT" checkout -q --detach -f "$HEAD_O" && git -C "$WT" clean -qfd
  PASS=0 WHY=
  train "$TIER_FULL"
  random_joins
  if green; then VERDICT=green; return; fi
  S=$(failing); B=$(fail_bins)
  rep "pass 0: failing $S${B:+ ($B)}"; why
  case ",$S," in *,build,*|*,unfinished,*) S=$(echo ",$TIER_FULL," | sed 's/,build,/,/; s/^,//; s/,$//') B= ;; esac
  # A failure that doesn't come back is a flake.
  train "build,$S" "$B"
  flakes 0 1
  if green; then VERDICT="green (flakes: $S passed on the same head again)"; return; fi
  S=$(failing); B=$(fail_bins)
  rep "pass 1: failing $S${B:+ ($B)}"
  case ",$S," in *,build,*|*,unfinished,*) VERDICT="red: needs a look: its build fails or the train does not finish ($RD/train.log)"; return ;; esac
  known=$(names "$RD/pass.1" | while read -r name; do
    grep -v '^#' "$LEDGER" 2>/dev/null | awk -F'\t' -v t="$name" '$4 == t {print t; exit}'; done | paste -sd' ' -)
  if [ -n "$known" ]; then VERDICT="red: needs a look: red twice, but the flake ledger knows $known: nothing reverted"; return; fi
  LAST=$(cat "$F/green" 2>/dev/null)
  if [ -z "$LAST" ] || ! git -C "$WT" merge-base --is-ancestor "$LAST" "$HEAD_O" 2>/dev/null; then
    VERDICT="red: needs a look: no green head recorded under this one ($F/green): nothing to compare with"; return
  fi
  U=$RD/units
  units "$LAST" "$HEAD_O" >"$U"
  n=$(wc -l <"$U")
  if [ "$n" = 0 ]; then VERDICT="red: needs a look: nothing landed since the last green head $(echo "$LAST" | cut -c1-9)"; return; fi
  rep "landed since the last green head $(echo "$LAST" | cut -c1-9): $(cut -d' ' -f1 "$U" | paste -sd' ' -)"
  culprit= tried=
  sus=$(suspect)
  if [ -n "$sus" ] && [ "$n" -gt 1 ]; then
    rep "suspect $(sed -n "${sus}p" "$U" | cut -d' ' -f1): the failing tests point at it"
    tried=$sus
    try_revert "$sus" && culprit=$sus
  fi
  if [ -z "$culprit" ]; then
    lo=0 hi=$n
    # The first prefix that fails names the candidate at fault.
    while [ $((hi - lo)) -gt 1 ]; do
      mid=$(( (lo + hi) / 2 ))
      tip=$(sed -n "${mid}p" "$U"); tip=${tip##* }
      git -C "$WT" checkout -q --detach -f "$tip" && git -C "$WT" clean -qfd
      train "build,$S" "$B"
      if green; then lo=$mid; else hi=$mid; fi
      rep "up to $(sed -n "${mid}p" "$U" | cut -d' ' -f1) (pass $((PASS - 1))): $(green && echo green || echo "failing $(failing)")"
    done
    # (Not the suspect's again when its revert was run above. With one candidate landed nothing
    # was: the first red head, 7e25030a67 on 2026-12-18, had one candidate, the failing tests
    # pointed at it, and its revert was never tried: "no candidate's revert makes it green".)
    if [ "$hi" != "$tried" ]; then try_revert "$hi" && culprit=$hi; fi
  fi
  if [ -z "$culprit" ]; then VERDICT="red: needs a look: ${WHY:-no candidate's revert makes it green}"; return; fi
  # shellcheck disable=SC2046
  push_revert $(sed -n "${culprit}p" "$U")
}

fetch -C "$REPO" fetch -q origin || { log "fetch failed"; exit 1; }
[ -d "$WT" ] || git -C "$REPO" worktree add -q --detach "$WT" "origin/$BRANCH"
while :; do
  rm -f "$F/again"
  if [ -n "$SUM" ] && [ "$(sha256sum "$SELF" 2>/dev/null | cut -c1-16)" != "$SUM" ] && sh -n "$SELF" 2>/dev/null; then
    log "full-suite.sh has changed: the new one goes on"
    trap - EXIT
    exec sh "$SELF"
  fi
  fetch -C "$WT" fetch -q origin "$BRANCH" || { log "fetch failed"; break; }
  HEAD_O=$(git -C "$WT" rev-parse "origin/$BRANCH")
  if [ "$HEAD_O" = "$(cat "$F/seen" 2>/dev/null)" ]; then
    [ -e "$F/again" ] && continue
    break
  fi
  # Waiting measurements first; and disk.
  y=0 Y0=$(date +%s)
  while "$TOOLS/train-wait.sh" --waiters && [ $(( $(date +%s) - Y0 )) -lt "${FS_YIELD_MAX:-600}" ]; do
    [ "$y" = 0 ] && log "a measurement waits: it goes first"
    y=1; sleep "${FS_YIELD_STEP:-20}"
  done
  while [ "$(df -B1M --output=avail "$F" | tail -1)" -lt "${FS_MIN_FREE_MB:-76800}" ]; do log "under ${FS_MIN_FREE_MB:-76800} MB free: waiting"; sleep 120; done
  RD=$F/runs/$(date +%Y%m%d-%H%M%S)-$(echo "$HEAD_O" | cut -c1-9)
  mkdir -p "$RD"; : >"$RD/report"
  ident $$ >"$F/running"
  log "full suite on $HEAD_O ($RD)"
  VERDICT= RANDOM_SAYS=
  judge
  VERDICT=$VERDICT$RANDOM_SAYS
  rm -f "$F/running"
  case $VERDICT in green*) echo "$HEAD_O" >"$F/green"; keep_maker ;; esac
  echo "$HEAD_O" >"$F/seen"
  { echo "full $HEAD_O $VERDICT"; cat "$RD/report"; echo "logs: $RD"; } >"$F/reports/$HEAD_O.txt"
  cp "$F/reports/$HEAD_O.txt" "$F/result.part" && mv "$F/result.part" "$F/result"
  log "full $HEAD_O $VERDICT"
  keep
done
