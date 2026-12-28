#!/bin/bash
# What each place that asks for stack takes in one test, with the catalog's recount at every load.
set -u; T=reads_of_programs_lock_as_the_statement_around_them; W=$PWD
sed -i 's/^const RECOUNT: Duration = .*/const RECOUNT: Duration = Duration::ZERO;/' crates/mysql-engine/src/catalog/store.rs; grep -n "^const RECOUNT" crates/mysql-engine/src/catalog/store.rs
cargo test --no-run -p mysql-engine --test engine > build.txt 2>&1 || { grep -A12 '^error' build.txt; exit 1; }
B=$W/$(grep "tests/engine.rs" build.txt | grep -o '(.*)' | tr -d '()'); cd crates/mysql-engine
ROLL_STACK=table timeout 3000 $B --exact $T --nocapture > $W/one.txt 2>&1; echo "== table, $(uname -m), ended with $?"; grep -a "test result\|panicked" -A2 $W/one.txt | head -5
grep -aho 'ST crates.*' $W/one.txt | awk '{k=$2" "$3; if ($4>m[k]) m[k]=$4} END {for (k in m) print "TABLE", k, m[k]}' | sort -k4 -n | tail -25
for i in 1 2 3; do ROLL_STACK=tight timeout 900 $B --exact $T 2>&1 | grep -a "test result\|overflow"; done
