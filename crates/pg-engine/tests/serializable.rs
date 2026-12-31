//! SERIALIZABLE transactions of concurrent sessions have a serial order: the two moments between
//! which a transaction isn't quite in the predicate lock manager or not quite out of it, held
//! open one at a time, and a short stress whose results are checked, not its timing (the long
//! form, against PostgreSQL too: `tools/serializable-stress.py`).

use pg_engine::engine::{Engine, EngineOptions, held_for_test, hold_for_test};
use pg_engine::session::Session;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn engine(dir: &std::path::Path) -> Arc<Engine> {
    Engine::open(EngineOptions { data_dir: dir.to_path_buf(), sync: false, max_prepared_transactions: 20, ..Default::default() }).unwrap()
}

fn connect(e: &Arc<Engine>, pid: i32) -> Session {
    e.connect(pid, "postgres", "postgres", "t").unwrap()
}

/// The last statement's first column, or its SQLSTATE.
fn ask(s: &mut Session, sql: &str) -> Result<Vec<i64>, String> {
    let r = s.query(sql).map_err(|e| e.code.to_string())?;
    Ok(r.last().map_or_else(Vec::new, |r| r.rows.iter().map(|r| r[0].as_i64().unwrap_or_else(|| panic!("{sql}: {:?}", r[0]))).collect()))
}

/// A session on a thread of its own, told what to run.
struct Actor {
    tell: Sender<String>,
    told: Receiver<Result<Vec<i64>, String>>,
}

impl Actor {
    fn new(e: &Arc<Engine>, pid: i32) -> Actor {
        let (tell, orders) = channel::<String>();
        let (answer, told) = channel();
        let e = e.clone();
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(move || {
                let mut s = connect(&e, pid);
                for sql in orders {
                    if answer.send(ask(&mut s, &sql)).is_err() {
                        return;
                    }
                }
            })
            .unwrap();
        Actor { tell, told }
    }

    fn start(&self, sql: &str) {
        self.tell.send(sql.to_owned()).unwrap();
    }

    fn answer(&self) -> Result<Vec<i64>, String> {
        self.told.recv_timeout(Duration::from_secs(55)).expect("an answer")
    }

    fn ask(&self, sql: &str) -> Result<Vec<i64>, String> {
        self.start(sql);
        self.answer()
    }
}

/// Tests that hold a point of the engine: one at a time (`hold_for_test` is the process's), and by
/// sessions of numbers no other test here has (one's commit was held in the place of theirs).
static HOLDING: Mutex<()> = Mutex::new(());

/// Lets the held thread go, whatever happens.
struct Held;

impl Held {
    fn at(point: &str) -> Held {
        hold_for_test(Some(point));
        Held
    }

    fn wait(&self) {
        let until = Instant::now() + Duration::from_secs(50);
        while held_for_test() == 0 {
            assert!(Instant::now() < until, "nobody came to the point");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        hold_for_test(None);
    }
}

const BATCH: &str = "CREATE TABLE batch (b int); INSERT INTO batch VALUES (1); CREATE TABLE receipt (b int); INSERT INTO receipt VALUES (1), (1)";
const BEGIN: &str = "BEGIN ISOLATION LEVEL SERIALIZABLE";
const REPORT: &str = "SELECT count(*) FROM receipt WHERE b = 1";

/// A report on the closed batch 1, by `s` with its snapshot taken: its total, if it committed.
fn report(s: &Actor) -> Option<i64> {
    let (total, ended) = (s.ask(REPORT), s.ask("COMMIT"));
    match (total, ended) {
        (Ok(t), Ok(_)) => Some(t[0]),
        (Err(e), _) | (_, Err(e)) => {
            assert_eq!(e, "40001");
            None
        }
    }
}

/// The open batch 1 with two receipts; the writer has read it and put in a third.
fn open_batch(e: &Arc<Engine>) -> [Actor; 3] {
    let all = [901, 902, 903].map(|pid| Actor::new(e, pid));
    all[0].ask(BATCH).unwrap();
    all[0].ask(&format!("{BEGIN}; SELECT b FROM batch; INSERT INTO receipt VALUES (1)")).unwrap();
    all
}

/// A report is about to be registered with its snapshot, and the last writer that put a receipt in
/// the closed batch ends meanwhile. (With the snapshot taken before that moment the report missed
/// the receipt, and nobody was left to tell it.)
#[test]
fn a_writer_that_ends_as_a_snapshot_is_registered() {
    let _one = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
    for mode in ["", " READ ONLY"] {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let [writer, closer, reporter] = open_batch(&e);
        closer.ask(&format!("{BEGIN}; UPDATE batch SET b = 2; COMMIT")).unwrap();
        let held = Held::at("serializable snapshot 903");
        reporter.start(&format!("{BEGIN}{mode}; SELECT b FROM batch"));
        held.wait();
        writer.ask("COMMIT").unwrap();
        drop(held);
        assert_eq!(reporter.answer(), Ok(vec![2]));
        let first = report(&reporter);
        let then = closer.ask(REPORT).unwrap()[0];
        assert!(first.is_none_or(|t| t == then), "a report{mode} said {first:?}, the batch has {then}");
    }
}

/// The closer's commit is visible, and it isn't out of the predicate lock manager yet: a report
/// begins that sees it, then the writer that read the batch open commits. The report's snapshot
/// isn't safe.
#[test]
fn a_report_that_begins_as_the_close_becomes_visible() {
    let _one = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
    for mode in ["", " READ ONLY"] {
        for closer_ends_first in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let e = engine(dir.path());
            let [writer, closer, reporter] = open_batch(&e);
            closer.ask(&format!("{BEGIN}; UPDATE batch SET b = 2")).unwrap();
            let held = Held::at("serializable commit 902");
            closer.start("COMMIT");
            held.wait();
            assert_eq!(reporter.ask(&format!("{BEGIN}{mode}; SELECT b FROM batch")), Ok(vec![2]));
            let wrote = writer.ask("COMMIT");
            assert!(wrote.is_ok() || wrote == Err("40001".into()));
            let first = match closer_ends_first {
                true => {
                    drop(held);
                    closer.answer().unwrap();
                    report(&reporter)
                }
                false => {
                    let first = report(&reporter);
                    drop(held);
                    closer.answer().unwrap();
                    first
                }
            };
            let then = writer.ask(REPORT).unwrap()[0];
            assert!(first.is_none_or(|t| t == then), "a report{mode} said {first:?}, the batch has {then}");
        }
    }
}

/// The open transaction's snapshot, exported: its name (`%08X-%08X-1`), read as numbers.
fn export(s: &Actor) -> String {
    let parts = "WITH s AS MATERIALIZED (SELECT pg_export_snapshot() AS p) SELECT ('x' || split_part(p, '-', n))::bit(32)::int FROM s, generate_series(1, 2) n ORDER BY n";
    let n = s.ask(parts).unwrap();
    format!("{:08X}-{:08X}-1", n[0] as u32, n[1] as u32)
}

/// A transaction imports another's snapshot, and that one ends before SSI knows of the first: the
/// import fails (or it would read at a snapshot whose concurrent writers may be forgotten).
#[test]
fn an_exporter_that_ends_as_its_snapshot_is_imported() {
    let _one = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path());
    let [exporter, writer, importer] = [901, 902, 903].map(|pid| Actor::new(&e, pid));
    exporter.ask("CREATE TABLE x (i int)").unwrap();
    exporter.ask(BEGIN).unwrap();
    let name = export(&exporter);
    importer.ask(BEGIN).unwrap();
    let held = Held::at("serializable snapshot 903");
    importer.start(&format!("SET TRANSACTION SNAPSHOT '{name}'"));
    held.wait();
    exporter.ask("COMMIT").unwrap();
    writer.ask(&format!("{BEGIN}; INSERT INTO x VALUES (1); COMMIT")).unwrap();
    drop(held);
    assert_eq!(importer.answer(), Err("55000".into()));
}

/// A report on another's snapshot, imported once the writer that made that one unsafe has ended:
/// nobody is open that could tell it. (`open_batch`'s sessions are those others here hold: its closer
/// was held in the place of theirs.)
#[test]
fn a_report_on_an_imported_snapshot() {
    let _one = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
    for mode in ["", " READ ONLY"] {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let [writer, closer, exporter] = open_batch(&e);
        closer.ask(&format!("{BEGIN}; UPDATE batch SET b = 2; COMMIT")).unwrap();
        assert_eq!(exporter.ask(&format!("{BEGIN}{mode}; SELECT b FROM batch")), Ok(vec![2]));
        let name = export(&exporter);
        let import = format!("SET TRANSACTION SNAPSHOT '{name}'");
        assert_eq!(closer.ask(&format!("{BEGIN} READ ONLY DEFERRABLE; {import}")), Err("0A000".into()));
        closer.ask("ROLLBACK").unwrap();
        writer.ask("COMMIT").unwrap();
        assert_eq!(closer.ask(&format!("{BEGIN} READ ONLY; SET TRANSACTION SNAPSHOT '{name}'; SELECT b FROM batch")), Ok(vec![2]));
        assert_eq!(report(&closer), None, "exported by a transaction{mode}");
    }
}

/// TRUNCATE and DROP TABLE take away what a concurrent transaction has written: one that read the
/// table before that is refused, however the other found its rows, and one that didn't isn't.
/// (PostgreSQL 18.6 refuses it only beside three rows of a page found by a bitmap scan, or a
/// sequential scan: `UPDATE`'s own locks go as it changes the rows.)
#[test]
fn what_a_truncate_takes_away() {
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path());
    let [reader, writer] = [1, 2].map(|pid| Actor::new(&e, pid));
    reader.ask("SET enable_seqscan = off").unwrap();
    writer.ask("SET enable_seqscan = off").unwrap();
    for change in ["INSERT INTO w VALUES (30, 0)", "UPDATE w SET v = 1 WHERE k = 1", "UPDATE w SET k = k + 100 WHERE k <= 4", "DELETE FROM w WHERE k = 1"] {
        for (read, refused) in [("SELECT count(*) FROM w WHERE k <= 40", true), ("SELECT 1", false)] {
            for end in ["TRUNCATE w", "DROP TABLE w"] {
                writer.ask("DROP TABLE IF EXISTS w; CREATE TABLE w (k int, v int); INSERT INTO w SELECT i, 0 FROM generate_series(1, 20) i; CREATE INDEX ON w (k)").unwrap();
                reader.ask(&format!("{BEGIN}; {read}")).unwrap();
                writer.ask(&format!("{BEGIN}; {change}; COMMIT")).unwrap();
                let ended = reader.ask(&format!("{end}; COMMIT"));
                reader.ask("ROLLBACK").unwrap();
                assert_eq!(ended.err().as_deref(), refused.then_some("40001"), "{read}; beside {change}; {end}");
            }
        }
    }
}

/// Two transactions see that a box is empty and both put a row there, through a GiST index whose
/// root covers no such place: the first insertion makes it cover the place, so the second changes
/// no page above its leaf, and has to meet who searched there all the same. (PostgreSQL 18.6 lets
/// some of them commit: HANDOFF, "Predicate locks beside DDL, page splits and a restart".)
#[test]
fn a_place_the_first_insertion_opened() {
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path());
    let [a, b] = [1, 2].map(|pid| Actor::new(&e, pid));
    let insert = "INSERT INTO g VALUES (2, point(2, 0))";
    for off in ["enable_bitmapscan", "enable_indexscan"] {
        a.ask("DROP TABLE IF EXISTS g; CREATE TABLE g (k int, p point); INSERT INTO g SELECT i, point(i, 0) FROM generate_series(1000, 1399) i; CREATE INDEX ON g USING gist (p)").unwrap();
        a.ask(&format!("{insert}; {insert}; {insert}; DELETE FROM g WHERE k = 2")).unwrap();
        a.ask("VACUUM g").unwrap();
        a.ask("INSERT INTO g SELECT i, point(i, 0) FROM generate_series(1400, 1800) i").unwrap();
        for s in [&a, &b] {
            s.ask(&format!("RESET ALL; SET enable_seqscan = off; SET {off} = off")).unwrap();
            assert_eq!(s.ask(&format!("{BEGIN}; SELECT count(*) FROM g WHERE p <@ box '((2,-1),(2,1))'")), Ok(vec![0]));
        }
        let ended: Vec<bool> = [&a, &b].map(|s| s.ask(insert)).iter().zip([&a, &b]).map(|(wrote, s)| wrote.is_ok() && s.ask("COMMIT").is_ok()).collect();
        assert_eq!(ended.iter().filter(|c| **c).count(), 1, "{off} = off");
        for s in [&a, &b] {
            let _ = s.ask("ROLLBACK");
        }
    }
}

/// Two transactions each search one end of a GiST index and add a row at a place neither searched:
/// both commit, whichever scan reads the index. Where each adds one in the other's box, one doesn't.
#[test]
fn searches_of_a_gist_index_lock_what_they_read() {
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path());
    let [a, b] = [1, 2].map(|pid| Actor::new(&e, pid));
    a.ask("CREATE TABLE g (p point); INSERT INTO g SELECT point(i, i % 7) FROM generate_series(1, 3000) i; CREATE INDEX ON g USING gist (p); ANALYZE g").unwrap();
    for off in ["enable_bitmapscan", "enable_indexscan"] {
        for (places, committed) in [([1500, 1510], 2), ([2905, 105], 1)] {
            for (s, low) in [(&a, 100), (&b, 2900)] {
                s.ask(&format!("RESET ALL; SET enable_seqscan = off; SET {off} = off")).unwrap();
                s.ask(&format!("{BEGIN}; SELECT count(*) FROM g WHERE p <@ box '(({low},0),({},9))'", low + 10)).unwrap();
            }
            let wrote = [(&a, places[0]), (&b, places[1])].map(|(s, x)| s.ask(&format!("INSERT INTO g VALUES (point({x}, 3.5))")).is_ok());
            let ended = [(&a, wrote[0]), (&b, wrote[1])].map(|(s, wrote)| wrote && s.ask("COMMIT").is_ok());
            assert_eq!(ended.iter().filter(|c| **c).count(), committed, "{off} = off, rows at {places:?}");
            for s in [&a, &b] {
                let _ = s.ask("ROLLBACK");
            }
        }
    }
}

/// The 32nd lock on a relation's rows or pages makes them one on all of it (MaxPredicateChildLocks).
#[test]
fn many_locks_on_a_relation_become_one() {
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path());
    let s = Actor::new(&e, 1);
    s.ask("CREATE TABLE m (k int, f text); INSERT INTO m SELECT i, repeat('x', 900) FROM generate_series(1, 20000) i; CREATE INDEX mi ON m (k); ANALYZE m").unwrap();
    s.ask("SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
    for (rows, locks) in [(31, 31), (32, 1)] {
        s.ask(BEGIN).unwrap();
        for i in 0..rows {
            s.ask(&format!("SELECT length(f) FROM m WHERE k = {}", i * 400 + 1)).unwrap();
        }
        for rel in ["m", "mi"] {
            assert_eq!(s.ask(&format!("SELECT count(*) FROM pg_locks WHERE mode = 'SIReadLock' AND relation = '{rel}'::regclass")), Ok(vec![locks]), "{rel} after {rows} rows");
        }
        s.ask("ROLLBACK").unwrap();
    }
}

/// What the committed transactions of the stress did: who read which rows of which group, who added
/// a row to one, who took one out.
#[derive(Default)]
struct History {
    reads: Vec<(i64, i64, HashSet<i64>)>,
    added: HashMap<i64, HashMap<i64, i64>>,
    left: HashMap<i64, HashMap<i64, i64>>,
}

impl History {
    /// The transactions on a cycle: "saw its change" puts a writer before a reader, "didn't see it"
    /// the reader before the writer. Empty: there is a serial order.
    fn cyclic(&self) -> Vec<i64> {
        let mut after: HashMap<i64, HashSet<i64>> = HashMap::new();
        let mut edge = |a: i64, b: i64| {
            if a != b && a != 0 && b != 0 {
                after.entry(a).or_default().insert(b);
            }
        };
        for (me, g, seen) in &self.reads {
            for (row, w) in self.added.get(g).into_iter().flatten() {
                if seen.contains(row) { edge(*w, *me) } else { edge(*me, *w) }
            }
            for (row, w) in self.left.get(g).into_iter().flatten() {
                if seen.contains(row) { edge(*me, *w) } else { edge(*w, *me) }
            }
            for row in seen {
                assert!(self.added[g].contains_key(row), "{me} saw row {row} of group {g}, which nobody committed");
            }
        }
        // (What nothing comes before goes, until nothing does.)
        let mut left: HashSet<i64> = after.iter().flat_map(|(a, b)| b.iter().chain([a])).copied().collect();
        loop {
            let led: HashSet<i64> = after.iter().filter(|(a, _)| left.contains(a)).flat_map(|(_, b)| b).copied().collect();
            let n = left.len();
            left.retain(|t| led.contains(t));
            if left.len() == n {
                let mut v: Vec<i64> = left.into_iter().collect();
                v.sort_unstable();
                return v;
            }
        }
    }
}

/// A generator of its own (xorshift): the statements follow the seed, the timing doesn't.
struct Rand(u64);

impl Rand {
    fn below(&mut self, n: u64) -> i64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n) as i64
    }
}

const GROUPS: i64 = 4;
const SEEDED: i64 = 40;

/// Sessions read groups of rows by several access paths, add rows, move and take out seeded ones,
/// under savepoints, by two-phase commit, READ ONLY; whatever committed has a serial order. A
/// slow machine only commits less.
#[test]
fn concurrent_transactions_have_a_serial_order() {
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path());
    let mut s = connect(&e, 100);
    let mut done = (0, 0);
    for round in 0..8u64 {
        s.query(
            "DROP TABLE IF EXISTS t; CREATE TABLE t (id bigint, g int, h int, r int4range, b int);
             CREATE INDEX ON t (g); CREATE INDEX ON t USING hash (h); CREATE INDEX ON t USING gist (r); CREATE INDEX ON t USING brin (b)",
        )
        .unwrap();
        s.query(&format!("INSERT INTO t SELECT -(g * {SEEDED} + i) - 1, g, g, int4range(g, g + 1), g FROM generate_series(0, {GROUPS} - 1) g, generate_series(0, {SEEDED} - 1) i")).unwrap();
        let seeded = |g: i64| (0..SEEDED).map(move |i| -(g * SEEDED + i) - 1);
        let history = Mutex::new(History { added: (0..GROUPS).map(|g| (g, seeded(g).map(|r| (r, 0)).collect())).collect(), ..Default::default() });
        let (ids, next_seeded, refused) = (AtomicI64::new(1), AtomicI64::new(0), AtomicI64::new(0));
        std::thread::scope(|sc| {
            for k in 0..5u64 {
                let (e, history, ids, next_seeded, refused) = (&e, &history, &ids, &next_seeded, &refused);
                sc.spawn(move || {
                    let mut s = connect(e, k as i32 + 1);
                    let mut r = Rand((round * 5 + k + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
                    let until = Instant::now() + Duration::from_millis(500);
                    while Instant::now() < until {
                        let me = ids.fetch_add(1, Ordering::Relaxed);
                        match transaction(&mut s, &mut r, me, ids, next_seeded) {
                            Ok(did) => {
                                let mut h = history.lock().unwrap();
                                h.reads.extend(did.0);
                                did.1.into_iter().for_each(|(g, row)| _ = h.added.entry(g).or_default().insert(row, me));
                                did.2.into_iter().for_each(|(g, row)| _ = h.left.entry(g).or_default().insert(row, me));
                            }
                            Err(code) => {
                                assert!(code == "40001" || code == "40P01", "{code}");
                                refused.fetch_add(1, Ordering::Relaxed);
                                s.query("ROLLBACK").unwrap();
                            }
                        }
                    }
                });
            }
        });
        let h = history.into_inner().unwrap();
        let cyclic = h.cyclic();
        assert!(cyclic.is_empty(), "round {round}: no serial order for transactions {cyclic:?}");
        done = (done.0 + h.reads.len(), done.1 + refused.into_inner());
    }
    eprintln!("{} reads of committed transactions, {} transactions refused", done.0, done.1);
}

type Did = (Vec<(i64, i64, HashSet<i64>)>, Vec<(i64, i64)>, Vec<(i64, i64)>);

/// One transaction: what it read, added and took out, once it has committed.
fn transaction(s: &mut Session, r: &mut Rand, me: i64, ids: &AtomicI64, next_seeded: &AtomicI64) -> Result<Did, String> {
    let mut did: Did = Default::default();
    let read_only = r.below(4) == 0;
    ask(s, if read_only { "BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY" } else { BEGIN })?;
    for step in 0..2 + r.below(2) {
        let g = r.below(GROUPS as u64);
        // (The first step reads, the rest do either.)
        if read_only || step == 0 || r.below(3) == 0 {
            let (scan, cond) = match r.below(6) {
                0 => ("seqscan", format!("g = {g}")),
                1 => ("indexscan", format!("g = {g}")),
                2 => ("bitmapscan", format!("g = {g}")),
                3 => ("indexscan", format!("h = {g}")),
                4 => ("indexscan", format!("r && int4range({g}, {g} + 1)")),
                _ => ("bitmapscan", format!("b BETWEEN {g} AND {g}")),
            };
            let on = |x| if x == scan { "on" } else { "off" };
            let undone = r.below(10) == 0;
            let sql = format!(
                "{}SET LOCAL enable_seqscan = {}; SET LOCAL enable_indexscan = {}; SET LOCAL enable_bitmapscan = {}; SELECT id FROM t WHERE {cond}",
                if undone { "SAVEPOINT a; " } else { "" },
                on("seqscan"),
                on("indexscan"),
                on("bitmapscan"),
            );
            did.0.push((me, g, ask(s, &sql)?.into_iter().collect()));
            if undone {
                ask(s, "ROLLBACK TO a")?;
            }
            continue;
        }
        let n = if r.below(2) == 0 { next_seeded.fetch_add(1, Ordering::Relaxed) } else { i64::MAX };
        if n >= GROUPS * SEEDED {
            let row = ids.fetch_add(1, Ordering::Relaxed);
            ask(s, &format!("INSERT INTO t VALUES ({row}, {g}, {g}, int4range({g}, {g} + 1), {g})"))?;
            did.1.push((g, row));
            continue;
        }
        // (A seeded row, tried once, the groups in turn; `row` names it wherever it is.)
        let n = n * 37 % (GROUPS * SEEDED);
        let (row, from, to) = (-n - 1, n / SEEDED, (n / SEEDED + 1 + r.below(GROUPS as u64 - 1)) % GROUPS);
        if r.below(4) == 0 {
            ask(s, &format!("DELETE FROM t WHERE g = {from} AND id = {row}"))?;
        } else {
            ask(s, &format!("UPDATE t SET g = {to}, h = {to}, r = int4range({to}, {to} + 1), b = {to} WHERE g = {from} AND id = {row}"))?;
            did.1.push((to, row));
        }
        did.2.push((from, row));
    }
    if !read_only && r.below(8) == 0 {
        ask(s, &format!("PREPARE TRANSACTION '{me}'"))?;
        std::thread::yield_now();
        ask(s, &format!("COMMIT PREPARED '{me}'"))?;
    } else {
        ask(s, "COMMIT")?;
    }
    Ok(did)
}

/// How `random_orders_have_a_serial_one` reads: the index, the condition on keys lo to hi, and
/// whether it asks for one key.
const WAYS: [(&str, &str, bool); 8] = [
    ("", "k BETWEEN {lo} AND {hi}", false),
    ("btree (k)", "k BETWEEN {lo} AND {hi}", false),
    ("btree (k)", "k = {lo}", true),
    ("hash (k)", "k = {lo}", true),
    ("gist (p)", "p <@ box '(({lo},-1),({hi},1))'", false),
    ("spgist (p)", "p <@ box '(({lo},-1),({hi},1))'", false),
    ("gin (a) WITH (fastupdate = off)", "a @> ARRAY[{lo}]", true),
    ("brin (k)", "k BETWEEN {lo} AND {hi}", false),
];

/// A table's rows: key and value by id.
type Rows = std::collections::BTreeMap<i64, (i64, i64)>;

/// A statement of it: what it does to the rows with keys lo to hi (or to row `id`, or a new one).
#[derive(Clone, Copy, Debug)]
struct Step {
    kind: &'static str,
    lo: i64,
    hi: i64,
    k: i64,
    id: i64,
}

impl Step {
    fn random(r: &mut Rand, one_key: bool) -> Step {
        let lo = r.below(8);
        let kind = ["read", "read", "read", "read", "row", "insert", "insert", "move", "bump", "delete", "move row"][r.below(11) as usize];
        Step { kind, lo, hi: if one_key { lo } else { (lo + r.below(4)).min(7) }, k: r.below(8), id: 1 + r.below(8) }
    }

    fn sql(&self, place: &str) -> String {
        let Step { lo, hi, k, id, .. } = *self;
        let place = place.replace("{lo}", &lo.to_string()).replace("{hi}", &hi.to_string());
        let to = format!("k = {k}, p = point({k}, 0), a = ARRAY[{k}]");
        match self.kind {
            "read" => format!("SELECT id * 10000 + k * 100 + v FROM o WHERE {place}"),
            "row" => format!("SELECT id * 10000 + k * 100 + v FROM o WHERE id = {id}"),
            "insert" => format!("INSERT INTO o VALUES ({id}, {k}, 0, point({k}, 0), ARRAY[{k}])"),
            "move" => format!("UPDATE o SET {to} WHERE {place}"),
            "bump" => format!("UPDATE o SET v = v + 1 WHERE {place}"),
            "delete" => format!("DELETE FROM o WHERE {place}"),
            _ => format!("UPDATE o SET {to} WHERE id = {id}"),
        }
    }

    /// The same on a model of the table: what it reads.
    fn on(&self, rows: &mut Rows) -> HashSet<i64> {
        if self.kind == "insert" {
            rows.insert(self.id, (self.k, 0));
            return HashSet::new();
        }
        let by_id = matches!(self.kind, "row" | "move row");
        let hit = |id: i64, k: i64| if by_id { id == self.id } else { (self.lo..=self.hi).contains(&k) };
        let found: Vec<(i64, (i64, i64))> = rows.iter().filter(|(id, r)| hit(**id, r.0)).map(|(id, r)| (*id, *r)).collect();
        if matches!(self.kind, "read" | "row") {
            return found.iter().map(|(id, (k, v))| id * 10000 + k * 100 + v).collect();
        }
        for (id, (k, v)) in found {
            match self.kind {
                "delete" => _ = rows.remove(&id),
                "bump" => _ = rows.insert(id, (k, v + 1)),
                _ => _ = rows.insert(id, (self.k, v)),
            }
        }
        HashSet::new()
    }
}

/// Three transactions of a few statements on eight rows, one statement at a time in a random order,
/// through each kind of index: some order of the committed ones, one after the other, gives each what
/// it read and the table as it is. (No threads: the lists are the same everywhere. The long form:
/// `tools/random-serializable.py`.)
#[test]
fn random_orders_have_a_serial_one() {
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path());
    let mut s = [1, 2, 3, 4].map(|pid| connect(&e, pid));
    for x in &mut s {
        ask(x, "SET lock_timeout = '10ms'; SET enable_seqscan = off").unwrap();
    }
    let (mut r, until, mut committed) = (Rand(0x5EED_0374), Instant::now() + Duration::from_secs(30), 0);
    for list in 0..240 {
        let (index, place, one_key) = WAYS[list % WAYS.len()];
        ask(&mut s[3], "DROP TABLE IF EXISTS o; CREATE TABLE o (id int PRIMARY KEY, k int, v int, p point, a int[])").unwrap();
        ask(&mut s[3], "INSERT INTO o SELECT i, i % 8, 0, point(i % 8, 0), ARRAY[i % 8] FROM generate_series(1, 8) i").unwrap();
        if !index.is_empty() {
            ask(&mut s[3], &format!("CREATE INDEX ON o USING {index}")).unwrap();
        }
        let plans: Vec<Vec<Step>> = (0..3).map(|_| (0..2 + r.below(4)).map(|_| Step::random(&mut r, one_key)).collect()).collect();
        let mut order: Vec<usize> = (0..3).flat_map(|i| vec![i; plans[i].len() + 2]).collect();
        (1..order.len()).rev().for_each(|i| order.swap(i, r.below(i as u64 + 1) as usize));
        let (mut at, mut ended) = ([0usize; 3], [None::<bool>; 3]);
        let (mut did, mut story): ([Vec<(Step, HashSet<i64>)>; 3], Vec<String>) = Default::default();
        for (n, i) in order.into_iter().enumerate() {
            let step = at[i];
            at[i] += 1;
            if ended[i].is_some() {
                continue;
            }
            let mut plan = plans[i].get(step.wrapping_sub(1)).copied();
            let sql = match &mut plan {
                Some(p) => {
                    if p.kind == "insert" {
                        p.id = 100 + n as i64;
                    }
                    p.sql(place)
                }
                None if step == 0 => BEGIN.into(),
                None => "COMMIT".into(),
            };
            let got = ask(&mut s[i], &sql);
            story.push(format!("{i}: {sql} -> {got:?}"));
            match got {
                Ok(rows) => match plan {
                    Some(p) => did[i].push((p, rows.into_iter().collect())),
                    None if step > 0 => ended[i] = Some(true),
                    None => {}
                },
                Err(code) => {
                    assert!(["40001", "40P01", "55P03"].contains(&code.as_str()), "{code}: {story:#?}");
                    ask(&mut s[i], "ROLLBACK").unwrap();
                    ended[i] = Some(false);
                }
            }
        }
        let table: HashSet<i64> = ask(&mut s[3], "SELECT id * 10000 + k * 100 + v FROM o").unwrap().into_iter().collect();
        let explained = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]].iter().any(|order| {
            let mut rows: Rows = (1..=8).map(|i| (i, (i % 8, 0))).collect();
            order.iter().filter(|i| ended[**i] == Some(true)).all(|i| did[*i].iter().all(|(step, got)| step.on(&mut rows) == *got))
                && rows.iter().map(|(id, (k, v))| id * 10000 + k * 100 + v).collect::<HashSet<i64>>() == table
        });
        assert!(explained, "list {list}, {index}: no serial order gives this: {story:#?}, the table {table:?}");
        committed += ended.iter().filter(|e| **e == Some(true)).count();
        if Instant::now() > until {
            break;
        }
    }
    assert!(committed > 0);
}
