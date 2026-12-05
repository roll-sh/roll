#!/bin/bash
# Range reads and point selects over newer versions in an L0 file and in the memtable (agent 327's
# harness, kept by agent 352; HANDOFF "Range reads through a unique index compare less" and the
# rounds before it measured with it).
#
#   l0probe.sh <bin dir> <label> <out file>     (under tools/lane.sh, lane b by default)
#   l0probe.sh table <out file>
#
# <bin dir> holds `roll-engine`. A fresh cluster, `pgbench -i -s L0P_SCALE`, CHECKPOINT; then the
# server is closed and the bench database's manifest read: while L0 holds a file, the server is
# started, given a small write and closed again (a close that finds L0 at its trigger merges it
# into the last level), at most 6 times, else the run fails. Three phases, each read under perf
# stat over the server's cgroup on its CPUs (user instructions and cycles a read):
#   none   nothing above the last level (the manifest is checked: L0 empty, else the run fails)
#   l0_30  30 of every 1,000 rows of the 1,000-row ranges and 3 of every 100 of the 100-row ones
#          updated (evenly spread, none the range's first row; L0P_HEAD=1: the first on the first
#          row), ~45 MB of another table's rows inserted (the memtable rotated), CHECKPOINT: the
#          newer versions in an L0 file over the ranges (the manifest is checked: L0 not empty)
#   l0mem  30 / 3 other rows of each range updated and left in the memtable
# Reads (L0P_READS): point (a point select by primary key, prepared), range100 (64 fixed 100-row
# ranges, aid 1 + 50000 j), range1k (64 fixed 1,000-row ranges, aid 25001 + 50000 j); 8 clients,
# L0P_SECS seconds each, after a 1-second warm-up of the same read.
# Before the phases, the first point selects after the server's start are a cell of their own,
# `none point_cold` (L0P_SECS seconds, no warm-up): they read blocks from the files into the
# cache, decompressing them (ZSTD ~7% of their profile, none in any later read), so they ran
# ~7% above the warm point select and wandered run to run. Then L0P_WARM seconds (10) of point
# selects, unmeasured, before `none`'s reads: every cell after it reads a warm cache. The
# pgbench tables (and `fill`) have autovacuum off: it ran inside a read's window now and then.
#
# Lines in <out file>: `S <label> <phase> <manifest>` before a phase's reads, `R <label> <phase>
# <read> instr=… cycles=… reads=… <manifest>` a read (the manifest as the read ended), `H <label>
# <phase> sums=…` (abalance summed and counted over the ranges: equal between arms), `E …` after.
# A phase whose manifest is not what it says fails the run (exit 1): no cell is written from a
# state other than its own. `table` prints the labels side by side (the first as 100%).
#
# L0P_PROF=<period>: each read also under perf record (instructions:u, one sample a <period>
# instructions), kept as <W>/prof/<label>-<phase>-<read>.sym (by symbol) and .off (by symbol and
# offset: map the offsets with objdump of the binary).
#
# Environment: L0P_W (work directory, default ~/.cache/l0probe), L0P_NAME (prefix of its
# containers and perf image, default l0probe), L0P_PORT (the server's port: tools/ports.sh),
# LANE (a|b|c, default b), L0P_SCALE (32), L0P_SECS (3), L0P_WARM (10). Containers: <name>-srv
# (removed at the end), <name>-cli and <name>-perf (kept, label keep=true: remove them by name
# when done).
set -uo pipefail
W=${L0P_W:-$HOME/.cache/l0probe}
N=${L0P_NAME:-l0probe}
PGIMG=postgres@sha256:77f585114c32fbca283dc835b0596f4e52b51b4c6662d7810b2f4084f60a1873
DEB=debian@sha256:62bd423aeee912639ca8ee681c2b762cb3e25137e0a92b20be455898a9f034ad
SCALE=${L0P_SCALE:-32}

usage() { sed -n '6,8p' "$0" >&2; exit 2; }
[ $# -ge 2 ] || usage

if [ "$1" = table ]; then
  exec python3 -I - "$2" <<'EOF'
import sys, collections
cells = collections.OrderedDict(); labels = []
for line in open(sys.argv[1]):
    p = line.split()
    if not p or p[0] != 'R':
        continue
    label, phase, read = p[1], p[2], p[3]
    kv = dict(x.split('=', 1) for x in p[4:] if '=' in x)
    if label not in labels:
        labels.append(label)
    cells.setdefault((phase, read), {})[label] = int(kv['instr'])
base = labels[0]
print('| phase | read | ' + ' | '.join(labels) + ' |')
print('|---|---|' + '---:|' * len(labels))
for (phase, read), v in cells.items():
    b = v.get(base)
    out = []
    for l in labels:
        x = v.get(l)
        out.append('-' if x is None else (f'{x:,}' if l == base or not b else f'{x:,} ({(x / b - 1) * 100:+.2f}%)'))
    print(f'| {phase} | {read} | ' + ' | '.join(out) + ' |')
EOF
fi

[ $# -ge 3 ] || usage
BIN=$(cd "$1" && pwd) || exit 1; LABEL=$2; OUT=$3
LANE=${LANE:-b}
case $LANE in
  a) SCPU=6,7,24,25; CCPU=8,9,26,27 ;;
  b) SCPU=10,11,28,29; CCPU=12,13,30,31 ;;
  c) SCPU=14,15,32,33; CCPU=16,17,34,35 ;;
  *) usage ;;
esac
PORT=${L0P_PORT:?L0P_PORT: the port of the server (tools/ports.sh take)}
[ -x "$BIN/roll-engine" ] || { echo "no roll-engine in $BIN" >&2; exit 1; }
mkdir -p "$W/perf" "$W/prof" "$W/logs" "$W/sql"
SRV=$N-srv; CLI=$N-cli; PERF=$N-perf
D=$W/data-$N

helpers() {
  docker start $CLI >/dev/null 2>&1 || docker run -d --label keep=true --name $CLI --cpuset-cpus $CCPU --network host --user 1000:1000 \
    -v "$W:$W" -e PGPASSWORD=pw --entrypoint sleep "$PGIMG" infinity >/dev/null || exit 1
  docker update --cpuset-cpus $CCPU $CLI >/dev/null
  if ! docker image inspect $N-perf-img:1 >/dev/null 2>&1; then
    printf '%s\n' 'FROM debian:trixie-slim' \
      'RUN apt-get update && apt-get install -y --no-install-recommends linux-perf libcap2-bin procps && rm -rf /var/lib/apt/lists/* && setcap cap_perfmon,cap_sys_admin,cap_sys_ptrace,cap_ipc_lock,cap_syslog,cap_dac_override,cap_dac_read_search+ep $(readlink -f $(command -v perf))' \
      | docker build -q -t $N-perf-img:1 - >/dev/null || exit 1
  fi
  # (Made afresh each run: perf reads the server's binary at its own path, mounted here.)
  docker rm -f $PERF >/dev/null 2>&1
  docker run -d --label keep=true --name $PERF --privileged --pid=host --cgroupns host --user 1000:1000 \
    -v "$W:$W" -v "$BIN:$BIN:ro" --entrypoint sleep $N-perf-img:1 infinity >/dev/null || exit 1
}
psqlc() { docker exec $CLI psql -X -q -At -v ON_ERROR_STOP=1 -h 127.0.0.1 -p $PORT -U postgres -d "${PSQL_DB:-bench}" -c "$1"; }
ready() { docker exec $CLI psql -X -q -At -h 127.0.0.1 -p $PORT -U postgres -d postgres -c 'select 1' >/dev/null 2>&1; }
srv_start() {
  local i=0
  docker rm -f -v $SRV >/dev/null 2>&1
  ss -ltn | grep -q ":$PORT " && { echo "port $PORT busy" >&2; return 1; }
  docker run -d --name $SRV --cpuset-cpus $SCPU --memory 8g --memory-swap 8g --network host --user 1000:1000 \
    -v "$BIN:$BIN:ro" -v "$D:$D" -v /usr/share/zoneinfo:/usr/share/zoneinfo:ro -e TMPDIR="$D" -e RUST_LOG=warn "$DEB" \
    "$BIN/roll-engine" --data "$D" --listen 127.0.0.1:$PORT --password pw >/dev/null || return 1
  until ready; do sleep 0.3; i=$((i + 1)); [ $i -lt 400 ] || { echo "server not up" >&2; return 1; }; done
  CGN=system.slice/docker-$(docker inspect -f '{{.Id}}' $SRV).scope
  SPID=$(docker inspect -f '{{.State.Pid}}' $SRV)
}
srv_stop() {
  docker inspect $SRV >/dev/null 2>&1 || return 0
  docker stop -t 120 $SRV >/dev/null 2>&1
  docker logs $SRV >> "$W/logs/$SRV.log" 2>&1
  docker rm -f -v $SRV >/dev/null 2>&1
}
# The bench database's manifest (the biggest store): its L0 files, L1 files and memtable logs.
manifest() {
  python3 -I - "$D" <<'EOF'
import json, sys, glob, os, time
best = None
# (A manifest the server is writing at that moment: read again.)
for attempt in range(5):
    try:
        for m in glob.glob(sys.argv[1] + '/base/*/MANIFEST'):
            d = json.load(open(m))
            size = sum(x['size'] for x in d.get('l0', []) + d.get('l1', []))
            if best is None or size > best[0]: best = (size, d, os.path.dirname(m))
        break
    except Exception:
        best = None; time.sleep(0.2)
if best is None:
    print('l0=? l1=? wal=?'); sys.exit()
_, d, db = best
print('l0=%d %s l1=%d wal=%d' % (len(d.get('l0', [])), '[' + ','.join('%dkB/%d' % (x['size'] >> 10, x['entries']) for x in d.get('l0', [])) + ']', len(d.get('l1', [])), len(glob.glob(db + '/*.wal'))))
EOF
}
l0() { manifest | sed -n 's/^l0=\([0-9]*\) .*/\1/p'; }
perf_start() {
  rm -f "$W/perf/$N.stat" "$W/perf/$N.pid" "$W/perf/$N.rpid"
  docker exec -d $PERF sh -c "perf stat -a -C $SCPU -x, -e instructions:u,cycles:u -G $CGN,$CGN -o $W/perf/$N.stat & echo \$! > $W/perf/$N.pid; wait"
  if [ -n "${L0P_PROF:-}" ]; then
    docker exec -d $PERF sh -c "perf record -q -e instructions:u -c $L0P_PROF -p $SPID -o $W/perf/$N.data & echo \$! > $W/perf/$N.rpid; wait"
  fi
  local i=0; until [ -s "$W/perf/$N.pid" ] && { [ -z "${L0P_PROF:-}" ] || [ -s "$W/perf/$N.rpid" ]; } || [ $i -ge 100 ]; do sleep 0.05; i=$((i + 1)); done; sleep 0.3
}
perf_stop() { # perf_stop <prof name>
  local p; p=$(cat "$W/perf/$N.pid"); case $p in ''|*[!0-9]*) echo "no perf pid" >&2; return 1 ;; esac
  docker exec $PERF kill -INT "$p"
  if [ -n "${L0P_PROF:-}" ]; then
    local r; r=$(cat "$W/perf/$N.rpid"); case $r in ''|*[!0-9]*) echo "no perf record pid" >&2; return 1 ;; esac
    docker exec $PERF kill -INT "$r"
    local j=0; while docker exec $PERF kill -0 "$r" 2>/dev/null && [ $j -lt 200 ]; do sleep 0.1; j=$((j + 1)); done
    docker exec $PERF sh -c "perf report -f -i $W/perf/$N.data --no-children --sort sym -g none --stdio -F period,sym 2>/dev/null | grep -v '^#' | grep -v '^\$'" | sort -rn > "$W/prof/$1.sym"
    docker exec $PERF sh -c "perf script -f -i $W/perf/$N.data -F ip,sym,symoff 2>/dev/null" | awk '{print $2}' | sort | uniq -c | sort -rn > "$W/prof/$1.off"
    docker exec $PERF rm -f "$W/perf/$N.data"
  fi
  local i=0; until grep -q cycles "$W/perf/$N.stat" 2>/dev/null || [ $i -ge 100 ]; do sleep 0.05; i=$((i + 1)); done
  INSTR=$(awk -F, '$3 == "instructions:u" {print $1}' "$W/perf/$N.stat"); CYC=$(awk -F, '$3 == "cycles:u" {print $1}' "$W/perf/$N.stat")
}

helpers
trap 'srv_stop; rm -rf "$D"' EXIT
printf '%s\n' '\set aid random(1, '$((SCALE * 100000))')' 'SELECT abalance FROM pgbench_accounts WHERE aid = :aid;' > "$W/sql/point.sql"
printf '%s\n' '\set j random(0, 63)' '\set aid 1 + 50000 * :j' 'SELECT abalance FROM pgbench_accounts WHERE aid BETWEEN :aid AND :aid + 99;' > "$W/sql/range100.sql"
printf '%s\n' '\set j random(0, 63)' '\set aid 25001 + 50000 * :j' 'SELECT abalance FROM pgbench_accounts WHERE aid BETWEEN :aid AND :aid + 999;' > "$W/sql/range1k.sql"

# The load, then nothing above the last level.
srv_stop; rm -rf "$D"; mkdir -p "$D"
srv_start || exit 1
PSQL_DB=postgres psqlc 'CREATE DATABASE bench' || exit 1
docker exec $CLI pgbench -h 127.0.0.1 -p $PORT -U postgres -i -I dtGvp -s $SCALE bench > "$W/logs/init-$N.log" 2>&1 || { tail -3 "$W/logs/init-$N.log"; exit 1; }
# (No autovacuum: after a phase's updates it ran inside the next reads' window now and then,
# `catalog::heapsim::Heap::prune_with` / `vacuum_frz` in the server's profile, and the L0 point
# select read ~34.8 k or ~38 k instructions run to run.)
psqlc "ALTER TABLE pgbench_accounts SET (autovacuum_enabled = off); ALTER TABLE pgbench_branches SET (autovacuum_enabled = off); ALTER TABLE pgbench_tellers SET (autovacuum_enabled = off); ALTER TABLE pgbench_history SET (autovacuum_enabled = off)" || exit 1
psqlc CHECKPOINT || exit 1
srv_stop
i=0
until [ "$(l0)" = 0 ]; do
  i=$((i + 1)); [ $i -le 6 ] || { echo "$LABEL: L0 not empty after the load: $(manifest)" | tee -a "$OUT" >&2; exit 1; }
  srv_start || exit 1
  psqlc "CREATE TABLE l0p_fill_$i AS SELECT g AS a FROM generate_series(1, 10) g; DROP TABLE l0p_fill_$i" || exit 1
  srv_stop
done
srv_start || exit 1

run() { # run <read> <seconds>: pgbench of the read, its output on stdout
  docker exec $CLI pgbench -h 127.0.0.1 -p $PORT -U postgres -n -f "$W/sql/$1.sql" -M prepared -c 8 -j 4 -T "$2" bench 2>&1
}
cell() { # cell <phase> <read> <cell name>: the read measured, one R line
  local n
  perf_start
  run "$2" ${L0P_SECS:-3} > "$W/logs/pgbench-$N.log"
  perf_stop "$LABEL-$1-$3" || exit 1
  n=$(grep -o 'actually processed: [0-9]*' "$W/logs/pgbench-$N.log" | grep -o '[0-9]*$')
  [ -n "$n" ] && [ "$n" -gt 0 ] || { echo "pgbench $2 failed" >&2; tail -3 "$W/logs/pgbench-$N.log" >&2; exit 1; }
  echo "R $LABEL $1 $3 instr=$((INSTR / n)) cycles=$((CYC / n)) reads=$n $(manifest)" >> "$OUT"
}

reads() { # reads <phase> <l0 test: 0 | +>
  local m; m=$(manifest)
  case ${2:-} in
    0) [ "$(l0)" = 0 ] || { echo "$LABEL $1: L0 not empty: $m" | tee -a "$OUT" >&2; exit 1; } ;;
    +) [ "$(l0)" -ge 1 ] || { echo "$LABEL $1: L0 empty: $m" | tee -a "$OUT" >&2; exit 1; } ;;
  esac
  echo "S $LABEL $1 $m" >> "$OUT"
  local r
  for r in $(echo ${L0P_READS:-point,range100,range1k} | tr , ' '); do
    run "$r" 1 > /dev/null
    cell "$1" "$r" "$r"
  done
  local s1 s2
  s1=$(psqlc "SELECT sum(abalance), count(*) FROM generate_series(0, 63) j, LATERAL (SELECT abalance FROM pgbench_accounts WHERE aid BETWEEN 25001 + 50000 * j AND 25001 + 50000 * j + 999) x")
  s2=$(psqlc "SELECT sum(abalance), count(*) FROM generate_series(0, 63) j, LATERAL (SELECT abalance FROM pgbench_accounts WHERE aid BETWEEN 1 + 50000 * j AND 1 + 50000 * j + 99) x")
  echo "H $LABEL $1 sums=$s1/$s2" >> "$OUT"
  echo "E $LABEL $1 $(manifest)" >> "$OUT"
}
# upd <file> <amount> <offset in a 1,000-row range> <offset in a 100-row range>
upd() {
  local k at
  for k in $(seq 0 29); do
    if [ "${L0P_HEAD:-0}" = 1 ]; then at=$((k * 1000 / 30 + $3)); else at=$(((2 * k + 1) * 1000 / 60 + $3)); fi
    echo "UPDATE pgbench_accounts SET abalance = abalance + $2 WHERE aid IN (SELECT 25001 + 50000 * j + $at FROM generate_series(0, 63) j);" >> $1
  done
  for k in 0 1 2; do
    if [ "${L0P_HEAD:-0}" = 1 ]; then at=$((k * 100 / 3 + $4)); else at=$(((2 * k + 1) * 100 / 6 + $4)); fi
    echo "UPDATE pgbench_accounts SET abalance = abalance + $2 WHERE aid IN (SELECT 1 + 50000 * j + $at FROM generate_series(0, 63) j);" >> $1
  done
}
cell none point point_cold
run point ${L0P_WARM:-10} > /dev/null
reads none 0
u=$W/sql/upd-$N.sql; : > $u
upd $u 1 0 0
echo "CREATE TABLE fill (id int, pad text) WITH (autovacuum_enabled = off); INSERT INTO fill SELECT g, repeat('x', 200) FROM generate_series(1, 200000) g;" >> $u
docker exec -i $CLI psql -X -q -v ON_ERROR_STOP=1 -h 127.0.0.1 -p $PORT -U postgres -d bench < $u > /dev/null || { echo "update failed" >&2; exit 1; }
psqlc CHECKPOINT || exit 1
sleep 5
reads l0_30 +
u=$W/sql/upd2-$N.sql; : > $u
upd $u 100 7 7
docker exec -i $CLI psql -X -q -v ON_ERROR_STOP=1 -h 127.0.0.1 -p $PORT -U postgres -d bench < $u > /dev/null || { echo "update failed" >&2; exit 1; }
sleep 2
reads l0mem
