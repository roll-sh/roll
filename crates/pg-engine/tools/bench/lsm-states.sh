#!/bin/bash
# Read costs in LSM states a freshly loaded database is not in (HANDOFF "Reads on a database that
# is not freshly compacted"; BENCH has the table). Every other read benchmark runs right after a
# load, with nothing above the last level; a database that has taken a write since its last full
# compaction has a memtable, a frozen one or L0 files above it, and every read passes them.
#
#   lsm-states.sh load <tpch|oltp> <bin dir>
#   lsm-states.sh run  <tpch|oltp> <bin dir> <label> <out file> <state>...
#   lsm-states.sh table <out file>...
#
# <bin dir> holds `roll-engine` and the `bench` example of one build (tools/dist.sh --example
# bench). `load` makes the data set's directory once (LS_W/data-<set>), closed cleanly with
# nothing in L0. `run` takes a copy of it per state, puts it into the state, and appends one
# line per read to <out file>: user instructions and cycles of the server's cgroup (perf stat
# over the read's window), the result's hash. Run it under tools/lane.sh, one arm and a few
# states a hold. `table` prints the states side by side (several labels: one block each, and
# each label's state a as its 100%).
#
# States (the writes change no value: every state returns state a's rows):
#   a  the load as it is: nothing above the last level
#   b  one small L0 file of another table (2,000 rows made, a clean restart)
#   c  one small L0 file of the read's own table, outside what the reads touch (2,000 rows at the
#      table's start written again, a clean restart)
#   d  three L0 files (b's, c's, another table's: three restarts)
#   e  the active memtable not empty (b's and c's writes, no restart)
#   f  frozen memtables waiting for their flush (b's and c's writes into memtables of 256 KiB,
#      their flush held back: roll-engine's hidden --memtable-kb and --flush-delay-ms)
#   g  a merged L0 file (b's write, then c's again and again into memtables of 256 KiB, each
#      flushed by itself, until a flush brings the L0 merge: one L0 file, the memtable empty)
#
# Reads. tpch (SF 1, lane c): the 22 queries, each run once to warm and once measured; the keyed
# fetch in agent 311's forms (batch: 80 rows of one sorted batch of keys a lookup; single: one
# row by its primary key a lookup; _io: the same entries counted from the index alone), three
# runs a window. oltp (pgbench's tables at scale LS_SCALE, lane a): a point select by primary key
# over the simple and the extended protocol, a 100-row and a 1,000-row range read, LS_CLIENTS
# clients for LS_SECS seconds each, instructions a read; all of them over the table's upper half
# (state c's rows are its first 2,000).
#
# Environment: LS_W (work directory, default ~/.cache/lsm-states), LS_NAME (prefix of its
# containers and its perf image, default lsm), LS_PORT (the server's port: tools/ports.sh),
# LANE (a|b|c: default c for tpch, a for oltp), LS_SCALE (10), LS_CLIENTS (4), LS_SECS (3),
# LS_QS (the tpch queries, default all 22), LS_KEYED (the keyed forms, default all four; "-" none).
# Containers: <name>-srv (removed after each state), <name>-cli and <name>-perf (kept, label
# keep=true: remove them by name when done).
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
W=${LS_W:-$HOME/.cache/lsm-states}
N=${LS_NAME:-lsm}
PGIMG=postgres@sha256:77f585114c32fbca283dc835b0596f4e52b51b4c6662d7810b2f4084f60a1873
DEB=debian@sha256:62bd423aeee912639ca8ee681c2b762cb3e25137e0a92b20be455898a9f034ad
SCALE=${LS_SCALE:-10}
ROWS=$((SCALE * 100000))

usage() { sed -n '2,12p' "$0" >&2; exit 2; }
[ $# -ge 1 ] || usage
what=$1; shift

if [ "$what" = table ]; then
  exec python3 -I - "$@" <<'EOF'
import sys, collections
vals = collections.OrderedDict()   # (label, read) -> {state: (instr, hash)}
states, reads, sums = [], [], {}
for path in sys.argv[1:]:
    for line in open(path):
        p = line.split()
        if len(p) < 5 or p[0] not in 'RH':
            continue
        label, state, read = p[1], p[2], p[3]
        kv = dict(x.split('=', 1) for x in p[4:] if '=' in x)
        if p[0] == 'H':   # (a check of the rows read, no read of the table's)
            sums.setdefault(label, {})[state] = kv['hash']
            continue
        vals.setdefault((label, read), {})[state] = (float(kv['instr']), kv.get('hash', ''))
        if state not in states: states.append(state)
        if read not in reads: reads.append(read)
states.sort()
labels = list(dict.fromkeys(l for l, _ in vals))
def fmt(v):
    return f'{v / 1e9:.3f} G' if v >= 1e8 else f'{v / 1e3:.1f} k'
for label in labels:
    print(f'\n{label}: user instructions a read; states b-g against a\n')
    print('| read | a | ' + ' | '.join(s for s in states if s != 'a') + ' |')
    print('|---|---:|' + '---:|' * (len(states) - 1))
    tot = collections.defaultdict(float)
    nq = 0
    for read in reads:
        row = vals.get((label, read), {})
        if 'a' not in row:
            continue
        a, ha = row['a']
        cells = []
        for s in states:
            if s == 'a': continue
            if s not in row: cells.append('-'); continue
            v, h = row[s]
            cells.append(f'{(v / a - 1) * 100:+.1f}%' + ('' if h == ha else ' HASH'))
        if read.startswith('q') and read[1:].isdigit() and all(s in row for s in states):
            for s in states: tot[s] += row[s][0]
            nq += 1
        print(f'| {read} | {fmt(a)} | ' + ' | '.join(cells) + ' |')
    if len(set(sums.get(label, {}).values())) > 1:
        print(f'\nROWS DIFFER between states: {sums[label]}')
    if tot:
        a = tot['a']
        print(f'| the {nq} queries | {fmt(a)} | ' + ' | '.join(f'{(tot[s] / a - 1) * 100:+.1f}%' for s in states if s != 'a') + ' |')
EOF
fi

[ $# -ge 2 ] || usage
SET=$1; BIN=$(cd "$2" && pwd) || exit 1; shift 2
case $SET in tpch) LANE=${LANE:-c}; DB=bench ;; oltp) LANE=${LANE:-a}; DB=bench ;; *) usage ;; esac
case $LANE in
  a) SCPU=6,7,24,25; CCPU=8,9,26,27 ;;
  b) SCPU=10,11,28,29; CCPU=12,13,30,31 ;;
  c) SCPU=14,15,32,33; CCPU=16,17,34,35 ;;
  *) usage ;;
esac
PORT=${LS_PORT:?LS_PORT: the port of the server (tools/ports.sh take)}
[ -x "$BIN/roll-engine" ] && [ -x "$BIN/bench" ] || { echo "no roll-engine and bench in $BIN" >&2; exit 1; }
mkdir -p "$W/perf" "$W/logs" "$W/sql"
SRV=$N-srv; CLI=$N-cli; PERF=$N-perf
P=$W/data-$SET

# The clients' container (psql, pgbench) on the lane's client CPUs, and perf's.
helpers() {
  docker start $CLI >/dev/null 2>&1 || docker run -d --label keep=true --name $CLI --cpuset-cpus $CCPU --network host --user 1000:1000 \
    -v "$W:$W" -e PGPASSWORD=pw --entrypoint sleep "$PGIMG" infinity >/dev/null || exit 1
  docker update --cpuset-cpus $CCPU $CLI >/dev/null
  if ! docker image inspect $N-perf-img:1 >/dev/null 2>&1; then
    printf '%s\n' 'FROM debian:trixie-slim' \
      'RUN apt-get update && apt-get install -y --no-install-recommends linux-perf libcap2-bin procps && rm -rf /var/lib/apt/lists/* && setcap cap_perfmon,cap_sys_admin,cap_sys_ptrace,cap_ipc_lock,cap_syslog,cap_dac_override,cap_dac_read_search+ep $(readlink -f $(command -v perf))' \
      | docker build -q -t $N-perf-img:1 - >/dev/null || exit 1
  fi
  docker start $PERF >/dev/null 2>&1 || docker run -d --label keep=true --name $PERF --privileged --pid=host --cgroupns host --user 1000:1000 \
    -v "$W/perf:/p" --entrypoint sleep $N-perf-img:1 infinity >/dev/null || exit 1
}
psqlc() { docker exec $CLI psql -X -q -At -v ON_ERROR_STOP=1 -h 127.0.0.1 -p $PORT -U postgres -d "${PSQL_DB:-$DB}" -c "$1"; }
ready() { docker exec $CLI psql -X -q -At -h 127.0.0.1 -p $PORT -U postgres -d postgres -c 'select 1' >/dev/null 2>&1; }
# srv_start <data dir> [roll-engine option ...]: the server on it (an empty directory: a new cluster).
srv_start() {
  local data=$1 i=0; shift
  docker rm -f -v $SRV >/dev/null 2>&1
  ss -ltn | grep -q ":$PORT " && { echo "port $PORT busy" >&2; return 1; }
  docker run -d --name $SRV --cpuset-cpus $SCPU --memory 8g --memory-swap 8g --network host --user 1000:1000 \
    -v "$BIN:$BIN:ro" -v "$data:$data" -v /usr/share/zoneinfo:/usr/share/zoneinfo:ro -e TMPDIR="$data" -e RUST_LOG=warn "$DEB" \
    "$BIN/roll-engine" --data "$data" --listen 127.0.0.1:$PORT --password pw --cache-mb 2048 "$@" >/dev/null || return 1
  until ready; do sleep 0.3; i=$((i + 1)); [ $i -lt 400 ] || { echo "server not up" >&2; return 1; }; done
  CGN=system.slice/docker-$(docker inspect -f '{{.Id}}' $SRV).scope
}
srv_stop() {
  docker inspect $SRV >/dev/null 2>&1 || return 0
  docker stop -t 120 $SRV >/dev/null 2>&1
  docker logs $SRV > "$W/logs/$SRV.log" 2>&1
  docker rm -f -v $SRV >/dev/null 2>&1
}
# The files above the last level and in it, as the manifest of the biggest database (the
# benchmark's) has them.
manifest() {
  python3 -I - "$1" <<'EOF'
import json, sys, glob, os
best = None
for m in glob.glob(sys.argv[1] + '/base/*/MANIFEST'):
    d = json.load(open(m))
    size = sum(x['size'] for x in d.get('l0', []) + d.get('l1', []))
    if best is None or size > best[0]: best = (size, d, os.path.dirname(m))
_, d, db = best
# (A WAL file a memtable: more than one, frozen memtables not written yet.)
wal = len(glob.glob(db + '/*.wal'))
print('l0=%d %s l1=%d wal=%d' % (len(d.get('l0', [])), '[' + ','.join('%dkB/%d' % (x['size'] >> 10, x['entries']) for x in d.get('l0', [])) + ']', len(d.get('l1', [])), wal))
EOF
}
perf_start() { # perf stat over the server's cgroup on its CPUs until perf_stop
  rm -f "$W/perf/$N.stat" "$W/perf/$N.pid"
  docker exec -d $PERF sh -c "perf stat -a -C $SCPU -x, -e instructions:u,cycles:u -G $CGN,$CGN -o /p/$N.stat & echo \$! > /p/$N.pid; wait"
  local i=0; until [ -s "$W/perf/$N.pid" ] || [ $i -ge 100 ]; do sleep 0.05; i=$((i + 1)); done; sleep 0.3
}
perf_stop() {
  local p; p=$(cat "$W/perf/$N.pid"); case $p in ''|*[!0-9]*) echo "no perf pid" >&2; return 1 ;; esac
  docker exec $PERF kill -INT "$p"
  local i=0; until grep -q cycles "$W/perf/$N.stat" 2>/dev/null || [ $i -ge 100 ]; do sleep 0.05; i=$((i + 1)); done
  INSTR=$(awk -F, '$3 == "instructions:u" {print $1}' "$W/perf/$N.stat"); CYC=$(awk -F, '$3 == "cycles:u" {print $1}' "$W/perf/$N.stat")
}

if [ "$what" = load ]; then
  helpers
  trap 'srv_stop' EXIT
  rm -rf "$P"; mkdir -p "$P"
  srv_start "$P" || exit 1
  if [ $SET = tpch ]; then
    b() { taskset -c $CCPU "$BIN/bench" --target wire --label load --port $PORT --db bench --password pw "$@"; }
    b createdb > "$W/logs/load-$SET.log" 2>&1 && b tpch-load --sf 1 >> "$W/logs/load-$SET.log" 2>&1 || { tail -3 "$W/logs/load-$SET.log"; exit 1; }
  else
    PSQL_DB=postgres psqlc 'CREATE DATABASE bench' || exit 1
    docker exec $CLI pgbench -h 127.0.0.1 -p $PORT -U postgres -i -I dtGvp -s $SCALE bench > "$W/logs/load-$SET.log" 2>&1 || { tail -3 "$W/logs/load-$SET.log"; exit 1; }
  fi
  srv_stop
  # Nothing above the last level: a restart with a small write adds an L0 file, and a close
  # that finds L0 at its trigger merges all of it into the last level.
  i=0
  until manifest "$P" | grep -q '^l0=0 '; do
    i=$((i + 1)); [ $i -le 6 ] || { echo "L0 not empty: $(manifest "$P")" >&2; exit 1; }
    srv_start "$P" || exit 1
    psqlc "CREATE TABLE lsm_fill_$i AS SELECT g AS a FROM generate_series(1, 10) g; DROP TABLE lsm_fill_$i" || exit 1
    srv_stop
  done
  echo "loaded $SET: $(manifest "$P") $(du -sm "$P" | cut -f1) MB"
  exit 0
fi

[ "$what" = run ] && [ $# -ge 3 ] || usage
LABEL=$1; OUT=$2; shift 2
[ -d "$P" ] || { echo "no $P: lsm-states.sh load $SET <bin dir> first" >&2; exit 1; }
helpers
R=$W/run-$SET-$N
trap 'srv_stop; rm -rf "$R"' EXIT

if [ $SET = tpch ]; then
  SAME="UPDATE lineitem SET l_quantity = l_quantity WHERE l_orderkey"
else
  SAME="UPDATE pgbench_accounts SET abalance = abalance WHERE aid"
  LO=$((ROWS / 2)); HI=$((ROWS - 1000))
  printf '%s\n' "\\set aid random($LO, $HI)" 'SELECT abalance FROM pgbench_accounts WHERE aid = :aid;' > "$W/sql/point.sql"
  printf '%s\n' "\\set aid random($LO, $HI)" 'SELECT abalance FROM pgbench_accounts WHERE aid BETWEEN :aid AND :aid + 99;' > "$W/sql/range100.sql"
  printf '%s\n' "\\set aid random($LO, $HI)" 'SELECT abalance FROM pgbench_accounts WHERE aid BETWEEN :aid AND :aid + 999;' > "$W/sql/range1k.sql"
fi
# The writes, in commits of a few hundred rows (a commit of a quarter of a memtable or more is
# written as a file of its own, not through the memtable: SMALL's memtables take these).
other() {
  local sql="CREATE TABLE lsm_other_$1 (a int, b text);" i
  for i in 0 1 2 3; do sql="$sql INSERT INTO lsm_other_$1 SELECT g, md5(g::text) FROM generate_series($((i * 500 + 1)), $((i * 500 + 500))) g;"; done
  echo "$sql" | docker exec -i $CLI psql -X -q -At -v ON_ERROR_STOP=1 -h 127.0.0.1 -p $PORT -U postgres -d $DB > /dev/null || exit 1
}
same1() { psqlc "$SAME BETWEEN $(($1 * 250 + 1)) AND $(($1 * 250 + 250))" || exit 1; }
same() { local i; for i in 0 1 2 3 4 5 6 7; do same1 $i; done; }
restart() { srv_stop; srv_start "$R" "$@" || exit 1; }
SMALL="--memtable-kb 256"
l0() { manifest "$R" | sed -n 's/^l0=\([0-9]*\) .*/\1/p'; }

declare -A K
KSET="SET enable_seqscan=off; SET enable_bitmapscan=off; SET enable_hashjoin=off; SET enable_mergejoin=off; SET max_parallel_workers_per_gather=0;"
K[batch]="SELECT sum(ps_supplycost) FROM supplier JOIN partsupp ON ps_suppkey = s_suppkey WHERE s_suppkey <= 500"
K[batch_io]="SELECT count(*) FROM supplier JOIN partsupp ON ps_suppkey = s_suppkey WHERE s_suppkey <= 500"
K[single]="SELECT sum(ps_supplycost) FROM lineitem JOIN partsupp ON ps_partkey = l_partkey AND ps_suppkey = l_suppkey WHERE l_orderkey BETWEEN 100000 AND 140000"
K[single_io]="SELECT count(*) FROM lineitem JOIN partsupp ON ps_partkey = l_partkey AND ps_suppkey = l_suppkey WHERE l_orderkey BETWEEN 100000 AND 140000"
KREPS=3

for state in "$@"; do
  rm -rf "$R"; cp -a "$P" "$R"
  case $state in
    a) srv_start "$R" || exit 1 ;;
    b) srv_start "$R" || exit 1; other 1; restart ;;
    c) srv_start "$R" || exit 1; same; restart ;;
    d) srv_start "$R" || exit 1; other 1; restart; same; restart; other 2; restart ;;
    e) srv_start "$R" || exit 1; other 1; same ;;
    f) srv_start "$R" $SMALL --flush-delay-ms 86400000 || exit 1; other 1; same ;;
    g) # (Writes until a flush has brought the merge: L0 at two files or more, then at one.
       # Each commit waits for the flush and merge its memtable's rotation started, so the
       # active memtable is empty when the merge is seen; no restart, whose close writes the
       # memtable and the size records as more L0 files.)
       srv_start "$R" $SMALL || exit 1; other 1
       seen=0; i=0
       until [ $seen = 2 ] && [ "$(l0)" = 1 ]; do
         same1 $((i % 8)); i=$((i + 1)); sleep 1
         [ "$(l0)" -ge 2 ] && seen=2
         [ $i -lt 200 ] || { echo "state g: no merge after $i commits: $(manifest "$R")" >&2; exit 1; }
       done ;;
    *) echo "state $state?" >&2; exit 2 ;;
  esac
  echo "S $LABEL $state $SET $(manifest "$R") $(date -u +%FT%TZ)" >> "$OUT"
  if [ $SET = tpch ]; then
    b() { taskset -c $CCPU "$BIN/bench" --target wire --label "$LABEL" --port $PORT --db bench --password pw "$@"; }
    for q in ${LS_QS:-q01 q02 q03 q04 q05 q06 q07 q08 q09 q10 q11 q12 q13 q14 q15 q16 q17 q18 q19 q20 q21 q22}; do
      b tpch --reps 1 --only $q > /dev/null 2>&1
      perf_start
      res=$(b tpch --reps 1 --only $q)
      perf_stop || exit 1
      f() { echo "$res" | tr '\t' '\n' | grep "^$1=" | head -1; }
      echo "R $LABEL $state $q instr=$INSTR cycles=$CYC $(f rows) $(f hash)" >> "$OUT"
    done
    for k in ${LS_KEYED:-batch batch_io single single_io}; do
      [ "$k" = - ] && break
      sql="$KSET"; for _ in $(seq $KREPS); do sql="$sql ${K[$k]};"; done
      psqlc "$sql" > /dev/null || exit 1
      perf_start
      h=$(psqlc "$sql" | md5sum | cut -c1-16)
      perf_stop || exit 1
      echo "R $LABEL $state keyed_$k instr=$((INSTR / KREPS)) cycles=$((CYC / KREPS)) hash=$h" >> "$OUT"
    done
  else
    for r in point_simple:point:simple point:point:prepared range100:range100:prepared range1k:range1k:prepared; do
      IFS=: read -r name file mode <<< "$r"
      perf_start
      docker exec $CLI pgbench -h 127.0.0.1 -p $PORT -U postgres -n -f "$W/sql/$file.sql" -M $mode -c ${LS_CLIENTS:-4} -j ${LS_CLIENTS:-4} -T ${LS_SECS:-3} bench > "$W/logs/pgbench-$N.log" 2>&1
      perf_stop || exit 1
      n=$(grep -o 'actually processed: [0-9]*' "$W/logs/pgbench-$N.log" | grep -o '[0-9]*$')
      [ -n "$n" ] && [ "$n" -gt 0 ] || { echo "pgbench $name failed" >&2; tail -3 "$W/logs/pgbench-$N.log" >&2; exit 1; }
      echo "R $LABEL $state $name instr=$((INSTR / n)) cycles=$((CYC / n)) reads=$n" >> "$OUT"
    done
    h=$(psqlc "SELECT sum(abalance), count(*) FROM pgbench_accounts WHERE aid BETWEEN $LO AND $HI" | md5sum | cut -c1-16)
    echo "H $LABEL $state sum hash=$h" >> "$OUT"
  fi
  echo "E $LABEL $state $SET $(manifest "$R")" >> "$OUT"
  srv_stop
done
