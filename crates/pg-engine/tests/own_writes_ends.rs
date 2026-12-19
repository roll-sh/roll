//! A transaction's reads of ranges it has written in. A scan copies the transaction's
//! writes in its range when it is made, so the scan node reads a range holding many of them
//! in parts (`ScanNode::seek`, `TxnState::own_cut`: 64 writes, then 256, 1,024, ...), each
//! the next only when it is reached: the first or last entry of an index the transaction is
//! filling costs a part's writes, not all of them. Whatever the transaction has done
//! (hundreds of rows inserted, deletes, key changes, savepoints rolled back, a buffer
//! spilled to disk), min, max, ORDER BY .. LIMIT, a whole ordered read either way and a
//! cursor read in steps while the transaction writes on give what the rows give. A build
//! with debug assertions also compares each range's parts with its whole scan.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::collections::BTreeMap;
use std::time::Duration;

fn open(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 16 << 20,
        memtable_bytes: 8 << 20,
        sync: false,
        idle_close: Duration::from_secs(600),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: vec![("autovacuum_naptime".into(), "2147483".into())],
    })
    .unwrap()
}

/// The last result's rows.
fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    match s.query(sql) {
        Ok(r) => r.last().map(|q| q.rows.iter().map(|row| format!("{row:?}")).collect()).unwrap_or_default(),
        Err(e) => panic!("{sql}: {}", e.message),
    }
}

/// xorshift: the same history for a seed on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn int(v: Option<i64>) -> String {
    v.map_or("Null".to_string(), |v| format!("Int4({v})"))
}

/// The ends as the queries give them, against the model's rows (id -> v, v NULL for some).
fn check(s: &mut Session, model: &BTreeMap<i64, Option<i64>>, at: &str) {
    let (lo, hi) = (model.keys().next().copied(), model.keys().next_back().copied());
    assert_eq!(rows(s, "SELECT min(id), max(id) FROM t"), [format!("[{}, {}]", int(lo), int(hi))], "{at}: min and max of the primary key");
    let one = |v: Option<i64>| v.map(|v| vec![format!("[Int4({v})]")]).unwrap_or_default();
    assert_eq!(rows(s, "SELECT id FROM t ORDER BY id LIMIT 1"), one(lo), "{at}: the first row");
    assert_eq!(rows(s, "SELECT id FROM t ORDER BY id DESC LIMIT 1"), one(hi), "{at}: the last row");
    // (The secondary index's ends: NULLs are neither.)
    let vs = || model.values().flatten().copied();
    assert_eq!(rows(s, "SELECT min(v), max(v) FROM t"), [format!("[{}, {}]", int(vs().min()), int(vs().max()))], "{at}: min and max of v");
    assert_eq!(rows(s, "SELECT count(*) FROM t"), [format!("[Int8({})]", model.len())], "{at}: the rows");
}

/// Every row in key order and backwards, through the primary key's index (all of a range's
/// parts), and a few rows from the middle.
fn check_all(s: &mut Session, model: &BTreeMap<i64, Option<i64>>, at: &str) {
    s.query("SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_sort = off").unwrap();
    let ids: Vec<String> = model.keys().map(|id| format!("[Int4({id})]")).collect();
    assert_eq!(rows(s, "SELECT id FROM t ORDER BY id"), ids, "{at}: every row in key order");
    let back: Vec<String> = ids.iter().rev().cloned().collect();
    assert_eq!(rows(s, "SELECT id FROM t ORDER BY id DESC"), back, "{at}: every row backwards");
    if let Some(mid) = model.keys().nth(model.len() / 2) {
        let want: Vec<String> = model.range(mid..).take(5).map(|(id, _)| format!("[Int4({id})]")).collect();
        assert_eq!(rows(s, &format!("SELECT id FROM t WHERE id >= {mid} ORDER BY id LIMIT 5")), want, "{at}: five rows from {mid}");
        let want: Vec<String> = model.range(..=mid).rev().take(5).map(|(id, _)| format!("[Int4({id})]")).collect();
        assert_eq!(rows(s, &format!("SELECT id FROM t WHERE id <= {mid} ORDER BY id DESC LIMIT 5")), want, "{at}: five rows back from {mid}");
    }
    s.query("RESET enable_seqscan; RESET enable_bitmapscan; RESET enable_sort").unwrap();
    // (The table's rows themselves, a sequential scan's range.)
    let mut all = rows(s, "SELECT id FROM t");
    all.sort();
    let mut want = ids;
    want.sort();
    assert_eq!(all, want, "{at}: every row of the table");
}

fn history(seed: u64, spill: bool) {
    let dir = tempfile::tempdir().unwrap();
    // (A buffer that spills after a few dozen writes: the reads then go through the scan.)
    let engine = if spill { pg_engine::storage::with_txn_spill_bytes(6 << 10, || open(dir.path())) } else { open(dir.path()) };
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut model: BTreeMap<i64, Option<i64>> = BTreeMap::new();
    s.query("CREATE TABLE t (id int PRIMARY KEY, v int); CREATE INDEX t_v ON t (v)").unwrap();
    // Committed rows under the transaction's: some of them it deletes or moves.
    for id in (100..300).step_by(7) {
        let v = (id % 5 != 0).then_some(id * 3 % 101);
        s.query(&format!("INSERT INTO t VALUES ({id}, {})", v.map_or("NULL".into(), |v| v.to_string()))).unwrap();
        model.insert(id, v);
    }
    check(&mut s, &model, "committed");
    s.query("BEGIN").unwrap();
    // Hundreds of rows of the transaction's own above and among the committed ones: the
    // ranges read below hold more of its writes than a part does, and than three do.
    let bulk = 300 + rng.next(500) as i64;
    s.query(&format!("INSERT INTO t SELECT g, g % 37 FROM generate_series(1000, {}) g", 1000 + bulk)).unwrap();
    s.query("INSERT INTO t SELECT g, NULL FROM generate_series(101, 299) g WHERE g % 7 <> 2").unwrap();
    for g in 1000..=1000 + bulk {
        model.insert(g, Some(g % 37));
    }
    for g in (101..300).filter(|g| g % 7 != 2) {
        model.insert(g, None);
    }
    check(&mut s, &model, "after the transaction's own rows");
    check_all(&mut s, &model, "after the transaction's own rows");
    // A statement that writes into the range it is reading, past where it has read: the
    // parts it opens later are still its snapshot's, without the rows it has written since
    // (agent 362's review). Read through the index, forwards and backwards; then keys moved
    // forward in the range.
    s.query("SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_sort = off").unwrap();
    s.query("INSERT INTO t SELECT id + 100000, v FROM t WHERE id >= 0 ORDER BY id").unwrap();
    for (id, v) in model.clone() {
        model.insert(id + 100_000, v);
    }
    check_all(&mut s, &model, "after a statement inserted above the rows it read");
    s.query("INSERT INTO t SELECT id - 300000, v FROM t WHERE id < 100000 ORDER BY id DESC").unwrap();
    for (id, v) in model.clone().range(..100_000) {
        model.insert(id - 300_000, *v);
    }
    check_all(&mut s, &model, "after a statement inserted below the rows it read, backwards");
    s.query("SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_sort = off").unwrap();
    s.query("UPDATE t SET id = id + 50000 WHERE id >= 100000").unwrap();
    for (id, v) in model.clone().range(100_000..) {
        model.remove(id);
        model.insert(id + 50_000, *v);
    }
    s.query("RESET enable_seqscan; RESET enable_bitmapscan; RESET enable_sort").unwrap();
    check(&mut s, &model, "after keys moved forward");
    check_all(&mut s, &model, "after keys moved forward");
    let mut saved: Vec<BTreeMap<i64, Option<i64>>> = Vec::new();
    for step in 0..260 {
        let at = format!("seed {seed} spill {spill} step {step}");
        // (An end's row more often than another: the ends are what is read.)
        let pick = |rng: &mut Rng, model: &BTreeMap<i64, Option<i64>>| -> Option<i64> {
            match rng.next(3) {
                0 => model.keys().next().copied(),
                1 => model.keys().next_back().copied(),
                _ => model.keys().nth(rng.next(model.len().max(1) as u64) as usize).copied(),
            }
        };
        match rng.next(12) {
            0..=4 => {
                let id = rng.next(400) as i64;
                if !model.contains_key(&id) {
                    let v = (rng.next(6) != 0).then(|| rng.next(500) as i64);
                    s.query(&format!("INSERT INTO t VALUES ({id}, {})", v.map_or("NULL".into(), |v| v.to_string()))).unwrap();
                    model.insert(id, v);
                }
            }
            5 | 6 => {
                if let Some(id) = pick(&mut rng, &model) {
                    s.query(&format!("DELETE FROM t WHERE id = {id}")).unwrap();
                    model.remove(&id);
                }
            }
            7 => {
                if let Some(id) = pick(&mut rng, &model) {
                    let v = rng.next(500) as i64;
                    s.query(&format!("UPDATE t SET v = {v} WHERE id = {id}")).unwrap();
                    model.insert(id, Some(v));
                }
            }
            8 => {
                // An end's row moved to another key: an entry deleted and one written.
                let to = rng.next(400) as i64;
                if let Some(id) = pick(&mut rng, &model).filter(|_| !model.contains_key(&to)) {
                    s.query(&format!("UPDATE t SET id = {to} WHERE id = {id}")).unwrap();
                    let v = model.remove(&id).unwrap();
                    model.insert(to, v);
                }
            }
            9 => {
                s.query(&format!("SAVEPOINT s{}", saved.len())).unwrap();
                saved.push(model.clone());
            }
            10 => {
                if let Some(was) = saved.last() {
                    s.query(&format!("ROLLBACK TO SAVEPOINT s{}", saved.len() - 1)).unwrap();
                    model = was.clone();
                }
            }
            _ => {
                // A range deleted in one statement.
                let lo = rng.next(400) as i64;
                s.query(&format!("DELETE FROM t WHERE id BETWEEN {lo} AND {}", lo + 9)).unwrap();
                model.retain(|id, _| !(lo..=lo + 9).contains(id));
            }
        }
        check(&mut s, &model, &at);
        // A cursor's snapshot is older than what the transaction writes next: it reads the
        // ends as they were (its record of the writes since: one new below the first row,
        // one above the last, the first row deleted, the last one's key moved).
        if step % 9 == 4 && model.len() > 2 {
            s.query("DECLARE c CURSOR FOR SELECT min(id), max(id) FROM t; DECLARE d CURSOR FOR SELECT id FROM t ORDER BY id DESC LIMIT 1").unwrap();
            let (lo, hi) = (*model.keys().next().unwrap(), *model.keys().next_back().unwrap());
            let (below, above, moved) = (lo - 1 - rng.next(5) as i64, hi + 1 + rng.next(5) as i64, hi + 50);
            s.query(&format!(
                "INSERT INTO t VALUES ({below}, 1), ({above}, 2); DELETE FROM t WHERE id = {lo}; UPDATE t SET id = {moved} WHERE id = {hi}"
            ))
            .unwrap();
            model.insert(below, Some(1));
            model.insert(above, Some(2));
            model.remove(&lo);
            let v = model.remove(&hi).unwrap();
            model.insert(moved, v);
            assert_eq!(rows(&mut s, "FETCH c"), [format!("[Int4({lo}), Int4({hi})]")], "{at}: a cursor's ends, as of its snapshot");
            assert_eq!(rows(&mut s, "FETCH d"), [format!("[Int4({hi})]")], "{at}: a cursor's last row, as of its snapshot");
            s.query("CLOSE c; CLOSE d").unwrap();
            check(&mut s, &model, &format!("{at}, after the cursor"));
        }
        // A cursor read in steps while the transaction writes on: the parts it reads later
        // are its snapshot's, without the rows written since (new ones among those still to
        // come, and one of those deleted).
        if step % 40 == 17 {
            s.query("SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_sort = off").unwrap();
            s.query("DECLARE e CURSOR FOR SELECT id FROM t ORDER BY id; DECLARE f CURSOR FOR SELECT id FROM t ORDER BY id DESC").unwrap();
            let was: Vec<String> = model.keys().map(|id| format!("[Int4({id})]")).collect();
            let mut fwd = rows(&mut s, "FETCH 70 FROM e");
            let mut bwd = rows(&mut s, "FETCH 70 FROM f");
            let keys: Vec<i64> = model.keys().copied().collect();
            let gone = keys[keys.len() / 2];
            s.query(&format!("DELETE FROM t WHERE id = {gone}; INSERT INTO t SELECT g, 5 FROM generate_series(5000, 5120) g ON CONFLICT DO NOTHING")).unwrap();
            model.remove(&gone);
            for g in 5000..=5120 {
                model.entry(g).or_insert(Some(5));
            }
            fwd.extend(rows(&mut s, "FETCH ALL FROM e"));
            bwd.extend(rows(&mut s, "FETCH ALL FROM f"));
            assert_eq!(fwd, was, "{at}: a cursor read in steps, as of its snapshot");
            bwd.reverse();
            assert_eq!(bwd, was, "{at}: a cursor read backwards in steps, as of its snapshot");
            s.query("CLOSE e; CLOSE f; RESET enable_seqscan; RESET enable_bitmapscan; RESET enable_sort").unwrap();
            check_all(&mut s, &model, &format!("{at}, after the stepped cursors"));
        }
        if step % 50 == 49 {
            check_all(&mut s, &model, &at);
        }
    }
    check_all(&mut s, &model, &format!("seed {seed} spill {spill} at the end"));
    s.query("COMMIT").unwrap();
    check(&mut s, &model, &format!("seed {seed} spill {spill} committed"));
    check_all(&mut s, &model, &format!("seed {seed} spill {spill} committed"));
}

#[test]
fn ends_follow_the_transactions_own_writes() {
    for seed in 1..=6 {
        history(seed, false);
    }
}

#[test]
fn ends_follow_the_writes_of_a_spilled_transaction() {
    for seed in 7..=8 {
        history(seed, true);
    }
}

/// Committed rows the transaction deletes by the hundred: each delete is a write of its own
/// over a stored row, and a part's cut falls on such keys. The rows on either side of a cut
/// stay deleted (a cut at a deleted row's key and a zero byte gave that row's stored version
/// again: a count of 0 came out 2, golden a148_delete_cursor).
#[test]
fn rows_deleted_in_the_transaction_stay_deleted_at_a_cut() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE t (id int PRIMARY KEY, v int); CREATE INDEX t_v ON t (v); INSERT INTO t SELECT g, g % 50 FROM generate_series(1, 2400) g").unwrap();
    let mut model: BTreeMap<i64, Option<i64>> = (1..=2400).map(|g| (g, Some(g % 50))).collect();
    s.query("BEGIN").unwrap();
    for (lo, hi) in [(1, 499), (700, 1100), (2000, 2400)] {
        s.query(&format!("DELETE FROM t WHERE id BETWEEN {lo} AND {hi}")).unwrap();
        model.retain(|id, _| !(lo..=hi).contains(id));
        let at = format!("after deleting {lo}..{hi}");
        assert_eq!(rows(&mut s, &format!("SELECT count(*) FROM t WHERE id BETWEEN {lo} AND {hi}")), ["[Int8(0)]"], "{at}: the deleted range");
        check(&mut s, &model, &at);
        check_all(&mut s, &model, &at);
    }
    // (And rows updated in place: a write over a stored row that is not a delete.)
    s.query("UPDATE t SET v = v + 1000 WHERE id BETWEEN 500 AND 699").unwrap();
    for id in 500..=699 {
        model.insert(id, Some(id % 50 + 1000));
    }
    check(&mut s, &model, "after the update");
    check_all(&mut s, &model, "after the update");
    assert_eq!(rows(&mut s, "SELECT count(*), min(v), max(v) FROM t WHERE v >= 1000"), ["[Int8(200), Int4(1000), Int4(1049)]"]);
    s.query("ROLLBACK").unwrap();
    let model: BTreeMap<i64, Option<i64>> = (1..=2400).map(|g| (g, Some(g % 50))).collect();
    check_all(&mut s, &model, "rolled back");
}

/// One statement whose row trigger reads the index's end at each row: the statement's own
/// earlier rows are read through its snapshot's record of what it has written since.
#[test]
fn a_statements_rows_see_its_earlier_rows_ends() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE t (id int PRIMARY KEY, v int); CREATE TABLE seen (n serial, lo int, hi int); \
         INSERT INTO t VALUES (500, 1), (700, 2); \
         CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS $$ \
           BEGIN INSERT INTO seen (lo, hi) SELECT min(id), max(id) FROM t; RETURN NEW; END $$; \
         CREATE TRIGGER note BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION note()",
    )
    .unwrap();
    // (Descending below the committed rows, then ascending above them: both ends move.)
    s.query("INSERT INTO t SELECT 400 - g, g FROM generate_series(1, 150) g").unwrap();
    s.query("INSERT INTO t SELECT 800 + g, g FROM generate_series(1, 150) g").unwrap();
    let seen = rows(&mut s, "SELECT lo, hi FROM seen ORDER BY n");
    let mut want = Vec::new();
    for g in 1..=150 {
        want.push(format!("[Int4({}), Int4(700)]", if g == 1 { 500 } else { 400 - (g - 1) }));
    }
    for g in 1..=150 {
        want.push(format!("[Int4(250), Int4({})]", if g == 1 { 700 } else { 800 + g - 1 }));
    }
    assert_eq!(seen, want);
}
