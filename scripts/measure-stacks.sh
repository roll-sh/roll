#!/bin/bash
# measure-stacks.sh debug|fleet: what each place that asks for stack really takes, and which cases go past half of it.
set -u; W=$PWD; O=$W/stacks; mkdir -p $O/tight; R=; [ $1 = fleet ] && R="--profile fleet"
# recount: debug, and the catalog counts a table's rows again at every load. Only the table.
[ $1 = recount ] && { sed -i 's/^const RECOUNT: Duration = .*/const RECOUNT: Duration = Duration::ZERO;/' crates/mysql-engine/src/catalog/store.rs; grep -n "^const RECOUNT" crates/mysql-engine/src/catalog/store.rs; }
cargo test $R --no-run -p mysql-parser -p mysql-types -p mysql-engine > $O/build.txt 2>&1 || { grep -A12 '^error' $O/build.txt | head -60; exit 1; }
b() { grep "tests/$1.rs" $O/build.txt | grep "$1-" | grep -o '(.*)' | tr -d '()' | head -1; }
export DEEP=$W/$(b deep) O; cd crates/mysql-engine
echo "== table, $1, $(uname -m)"
(ROLL_STACK=table timeout 1500 $DEEP --skip nothing_doubles --nocapture > $O/t-deep.txt 2>&1; echo "deep $?") & (cd ../mysql-parser; ROLL_STACK=table timeout 1200 $W/$(b hostile) depth_is height_counts damaged --nocapture > $O/t-hostile.txt 2>&1; echo "hostile $?") & (ROLL_STACK=table timeout 1200 $W/$(b programs) --nocapture > $O/t-programs.txt 2>&1; echo "programs $?"; ROLL_STACK=table timeout 900 $W/$(b engine) --skip many --skip memory --nocapture > $O/t-engine.txt 2>&1; echo "engine $?") & wait
grep -aho 'ST crates.*' $O/t-*.txt | awk '{k=$2" "$3; if ($4>m[k]) m[k]=$4} END {for (k in m) print "TABLE", k, m[k]}' | sort
[ $1 = recount ] && { ROLL_STACK=tight timeout 900 $W/$(b programs) 2>&1 | grep -a 'test result\|overflow'; exit 0; }
echo "== tight, each case alone"
LIST=1 $DEEP --skip nothing_doubles --nocapture 2>/dev/null | grep -ao 'CASE .*' | cut -c6- | sort -u > $O/cases.txt; wc -l < $O/cases.txt
one() { f=$O/tight/$(echo "$1" | md5sum | cut -c1-12).txt; ONLY="$1" ROLL_STACK=tight timeout 300 $DEEP --skip nothing_doubles --nocapture > $f 2>&1; r=$?; [ $r = 0 ] && rm $f || echo "ENDED $r $1 $f"; }; export -f one
tr '\n' '\0' < $O/cases.txt | xargs -0 -n1 -P4 bash -c 'one "$1"' _ > $O/ended.txt; wc -l < $O/ended.txt; cut -c1-120 $O/ended.txt | head -70
[ -s $O/ended.txt ] && python3 $W/scripts/stack-frames.py $DEEP $(awk '{print $NF}' $O/ended.txt)
(cd ../mysql-parser; ROLL_STACK=tight timeout 900 $W/$(b hostile) depth_is height_counts damaged 2>&1 | grep -a "test result\|SIG\|overflow"; ROLL_STACK=tight timeout 900 $W/$(b programs) 2>&1 | grep -a "test result\|overflow"); exit 0
