#!/bin/bash
# Today's allocator (a, and once more as a2: that is the noise) and with a thread's number (b), in turns.
set -u; cargo test --profile fleet --no-run -p redis-server --test alloc_a --test alloc_a2 --test alloc_b -p code-store --test throughput_a --test throughput_a2 --test throughput_b > build.txt 2>&1 || { grep -A12 '^error' build.txt | head -60; exit 1; }
b() { grep "tests/$1.rs" build.txt | grep -o '(.*)' | tr -d '()' | head -1; }; R=${ROUNDS:-10}; : > runs.txt
A=("$PWD/$(b alloc_a)" "$PWD/$(b alloc_a2)" "$PWD/$(b alloc_b)"); T=("$PWD/$(b throughput_a)" "$PWD/$(b throughput_a2)" "$PWD/$(b throughput_b)")
for r in $(seq $R); do for k in 0 1 2; do i=$(( (k + r) % 3 )); (cd crates/redis-server; ${A[$i]} --nocapture | grep '^RUN' >> ../../runs.txt); (cd crates/code-store; CODE_THROUGHPUT_N=${LANDS:-3000} ${T[$i]} --nocapture | grep '^RUN' >> ../../runs.txt); done; done
python3 - <<'PY'
import collections,statistics as s
d=collections.defaultdict(list)
for l in open('runs.txt'): _,v,k,x=l.split(); d[k,v].append(float(x))
for k in ('set','get','lands','call_per_s'):
    a=d[k,'a']; m=s.median(a)
    for v in ('a','a2','b'):
        x=d[k,v]; print('%-10s %-2s median %12.0f  %+6.2f%%  min %12.0f max %12.0f  n=%d'%(k,v,s.median(x),100*(s.median(x)/m-1),min(x),max(x),len(x)))
    r=[y/x-1 for x,y in zip(a,d[k,'b'])]; q=[y/x-1 for x,y in zip(a,d[k,'a2'])]
    print('%-10s in pairs: b %+.2f%% (a2 %+.2f%%)'%(k,100*s.median(r),100*s.median(q)))
PY
