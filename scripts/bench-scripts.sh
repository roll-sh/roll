#!/bin/bash
# examples/score_bench of search-painless in the fleet's profile: the parent (a, and once more as a2: that is the noise) and
# the commit (b), in turns; fast paths as they are, and the interpreter for every script (vm). Then the instructions of each.
set -u; W=$PWD; fail=0; grep -m1 "model name" /proc/cpuinfo || lscpu | grep "Model name"
for d in a b; do (cd $d; sed -i 's/let n = 1_000_000;/let n: i64 = std::env::var("DOCS").unwrap().parse().unwrap();/' crates/search-painless/examples/score_bench.rs; grep -c DOCS crates/search-painless/examples/score_bench.rs
  python3 $W/m/scripts/exact-clock.py crates/search-painless/examples/score_bench.rs || exit 1
  cargo build --profile fleet -p search-painless --example score_bench 2>&1 | grep -A12 "^error\|Finished"; cp $(find target/fleet/examples -name score_bench -type f) $W/bench_$d); done
ls bench_a bench_b || exit 1
: > runs.txt; V=(a a2 b); began=$SECONDS
for r in $(seq ${ROUNDS:-20}); do for k in 0 1 2; do v=${V[$(( (k + r) % 3 ))]}; B=./bench_${v%2}
  DOCS=200000 $B | sed "s/^/RUN $v fast /" >> runs.txt; PAINLESS_NOFAST=1 DOCS=200000 $B | sed "s/^/RUN $v vm /" >> runs.txt; done; echo "round $r: $((SECONDS - began)) s"; done
python3 - <<'PY'
import collections,re,statistics as s
d=collections.defaultdict(list)
for l in open('runs.txt'):
    m=re.match(r'RUN (\S+) (\S+)\s+([\d.]+) ns/doc\s+(\S+)\s+(\S+)\s+(.*?)\s+\(\S+\)$',l)
    if not m: print('unread',l); continue
    v,mode,ns,path,ctx,src=m.groups(); d[(mode,path,ctx,src),v].append(float(ns))
keys=[]; [keys.append(k) for k,_ in d if k not in keys]
al=collections.defaultdict(list)
print('%-5s %-4s %9s %7s %7s'%('mode','path','a ns','a2 %','b %'))
for k in keys:
    a=d[k,'a']; m=s.median(a)
    p=lambda v: 100*(s.median(y/x for x,y in zip(a,d[k,v]))-1)
    al[k[0],k[1]].append((p('a2'),p('b'))); print('TABLE %-5s %-4s %9.3f %+7.2f %+7.2f  %s %s'%(k[0],k[1],m,p('a2'),p('b'),k[2],k[3][:90]))
for k,x in al.items(): print('ALL %-5s %-4s n=%d  median a2 %+.2f%% b %+.2f%%   mean a2 %+.2f%% b %+.2f%%   worst a2 %+.2f%% b %+.2f%%'%(*k,len(x),s.median(i[0] for i in x),s.median(i[1] for i in x),s.mean(i[0] for i in x),s.mean(i[1] for i in x),max(i[0] for i in x),max(i[1] for i in x)))
tot=lambda v,mode: [sum(d[k,v][i] for k in keys if k[0]==mode) for i in range(len(d[keys[0],v]))]
for mode in ('fast','vm'):
    a,a2,b=(tot(v,mode) for v in ('a','a2','b')); f=lambda y: 100*(s.median(q/p for p,q in zip(a,y))-1)
    print('SUM %-5s of all scripts %.0f ns  in pairs: a2 %+.2f%% b %+.2f%%   of the best rounds: a2 %+.2f%% b %+.2f%%'%(mode,s.median(a),f(a2),f(b),100*(min(a2)/min(a)-1),100*(min(b)/min(a)-1)))
PY
[ $? = 0 ] || fail=1
for m in fast vm; do for v in a b; do ( [ $m = vm ] && export PAINLESS_NOFAST=1; DOCS=5000 valgrind --tool=cachegrind --cache-sim=no --cachegrind-out-file=/dev/null ./bench_$v 2>&1 >/dev/null | grep "I *refs" | sed "s/^/INSTR $m $v /" ) & done; wait; done
exit $fail
