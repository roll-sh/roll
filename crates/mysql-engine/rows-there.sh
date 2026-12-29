# rows-there.sh <case>: this program under each rule and the base's, in turns.
set -e; W=$PWD; P=/tmp/part.rs; cp crates/mysql-engine/rv_rows.part $P
make() { { sed '/^#\[tokio::test/,$d' crates/mysql-engine/tests/waiting.rs; cat $P; } > crates/mysql-engine/tests/rv_rows.rs; cargo test --release --locked -p mysql-engine --test rv_rows --no-run; cp $(ls -t target/release/deps/rv_rows-* | grep -v '\.d$' | head -1) $1; rm target/release/deps/rv_rows-*; }
make /tmp/after; git fetch -q --depth 1 origin a1fb88394a91b51deaa60f545f220010a476e1e7; rm crates/mysql-engine/tests/rv_rows.rs; git checkout -q -f FETCH_HEAD; make /tmp/base; sha256sum /tmp/after /tmp/base; nproc
cd crates/mysql-engine; for i in 1 2 3; do for q in all one; do [ $i$q = 3one ] && continue; for r in base l2 l1 l05 all1; do b=/tmp/after; [ $r = base ] && b=/tmp/base; t=; [ $q = one ] && t='taskset -c 0'
RV_RULE=$r RV_ROWS="$1 20" timeout 170 $t $b --exact rows --nocapture > /tmp/out 2>&1 || echo "ROW $r-$q $1 rc=$?"; grep -a '^LOOK\|panicked' /tmp/out | sed "s/^LOOK/ROW $r-$q/" || true; done; done; done
