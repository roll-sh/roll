//! Sequences under random transactions of several sessions, against a model: a sequence is a
//! file of values, a restart or an ALTER makes a new file that is its transaction's own until
//! the commit, and no file hands out a value twice. Savepoints, PREPARE TRANSACTION, session
//! caches, SET LOGGED / UNLOGGED, a TRUNCATE trigger that draws and clean restarts of the
//! engine take part. One statement runs at a time, so a seed always runs the same way; one that
//! waits for a lock (the lock manager says so) stays pending until the others let it go on.
//! `SEQUENCE_MODEL_SEEDS=from..to` runs more seeds.

use pg_engine::engine::{Engine, EngineOptions};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, mpsc};
use std::time::Duration;

type Reply = Result<Vec<i64>, String>;

/// A session on a thread of its own.
struct Conn {
    pid: i32,
    sql: mpsc::Sender<String>,
    reply: mpsc::Receiver<Reply>,
    thread: std::thread::JoinHandle<()>,
}

impl Conn {
    fn new(e: &Arc<Engine>, pid: i32) -> Conn {
        let (sql, statements) = mpsc::channel::<String>();
        let (replies, reply) = mpsc::channel();
        let e = e.clone();
        let thread = std::thread::Builder::new().stack_size(32 << 20).spawn(move || {
            let mut s = e.connect(pid, "postgres", "postgres", "t").unwrap();
            for q in statements {
                let r = s.query(&q).map_err(|e| format!("{:?}", e.message));
                let _ = replies.send(r.map(|r| {
                    r.last().map_or(Vec::new(), |r| r.rows.iter().filter_map(|r| r.first()?.as_i64()).collect())
                }));
            }
        });
        Conn { pid, sql, reply, thread: thread.unwrap() }
    }

    fn run(&self, q: &str) -> Reply {
        self.sql.send(q.into()).unwrap();
        self.reply.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| panic!("no answer: {q}"))
    }

    fn close(self) {
        drop(self.sql);
        self.thread.join().unwrap();
    }
}

#[derive(Clone, Copy, Debug)]
enum Does {
    Draw,
    Set(i64),
    Restart,
    /// A new file whose values go on.
    Copy,
    Other,
}

/// A transaction: by savepoint level, the files it gave sequences.
#[derive(Default)]
struct Tx {
    levels: Vec<BTreeMap<usize, usize>>,
    failed: bool,
}

const SEQS: [&str; 3] = ["s", "k", "t_id_seq"];

struct Model {
    files: Vec<HashSet<i64>>,
    /// The file each goes on from, for a copy.
    copied: BTreeMap<usize, usize>,
    committed: [usize; 3],
    tx: Vec<Option<Tx>>,
    prepared: Vec<(String, Tx)>,
    log: Vec<String>,
}

impl Model {
    fn file(&self, i: usize, q: usize) -> usize {
        let own = self.tx[i].as_ref().and_then(|t| t.levels.iter().rev().find_map(|l| l.get(&q)));
        *own.unwrap_or(&self.committed[q])
    }

    fn new_file(&mut self, i: usize, q: usize, used: HashSet<i64>) {
        self.files.push(used);
        let f = self.files.len() - 1;
        match &mut self.tx[i] {
            Some(t) => drop(t.levels.last_mut().unwrap().insert(q, f)),
            None => self.committed[q] = f,
        }
    }

    fn answered(&mut self, i: usize, q: usize, does: Does, sql: &str, r: Reply) {
        self.log.push(format!("s{i}: {sql} => {r:?}"));
        let Ok(rows) = r else {
            if let Some(t) = &mut self.tx[i] {
                t.failed = true;
            }
            return;
        };
        match does {
            Does::Restart => self.new_file(i, q, HashSet::new()),
            Does::Copy => {
                let from = self.file(i, q);
                let used = self.files[from].clone();
                self.copied.insert(self.files.len(), from);
                self.new_file(i, q, used);
            }
            Does::Set(v) => {
                let f = self.file(i, q);
                self.files[f].insert(v);
            }
            Does::Draw | Does::Other => {}
        }
        if let Does::Draw | Does::Restart = does {
            let f = self.file(i, q);
            for v in rows {
                assert!(self.files[f].insert(v), "{} gave {v} again\n{}", SEQS[q], self.log[self.log.len().saturating_sub(50)..].join("\n"));
            }
        }
    }

    fn end(&mut self, t: Tx, kept: bool) {
        for l in t.levels.into_iter().filter(|_| kept) {
            for (q, f) in l {
                // (What others drew of the file this is a copy of counts too, though the lock
                // lets no one draw between the copy and the commit. Without it those values
                // would come again.)
                let mut from = f;
                while let Some(&older) = self.copied.get(&from) {
                    from = older;
                    if from == self.committed[q] {
                        let used = self.files[from].clone();
                        self.files[f].extend(used);
                    }
                }
                self.committed[q] = f;
            }
        }
    }
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

fn open(dir: &std::path::Path) -> Arc<Engine> {
    Engine::open(EngineOptions { data_dir: dir.into(), max_prepared_transactions: 10, sync: false, ..Default::default() }).unwrap()
}

fn run_seed(seed: u64) {
    const N: usize = 3;
    let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let dir = tempfile::tempdir().unwrap();
    let mut e = open(dir.path());
    let connect = |e: &Arc<Engine>| -> Vec<Conn> { (0..=N).map(|i| Conn::new(e, 100 + i as i32)).collect() };
    // (The last watches the locks.)
    let mut c = connect(&e);
    let (ck, ct) = (2 + r.below(4), 1 + r.below(4));
    c[0].run(&format!("CREATE SEQUENCE s; CREATE SEQUENCE k CACHE {ck}; CREATE TABLE t (id int GENERATED BY DEFAULT AS IDENTITY (CACHE {ct}), w int);
        CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN PERFORM nextval('t_id_seq'); RETURN NULL; END$$;
        CREATE TRIGGER g AFTER TRUNCATE ON t FOR EACH STATEMENT EXECUTE FUNCTION f()")).unwrap();
    let mut m = Model { files: vec![HashSet::new(); 3], copied: BTreeMap::new(), committed: [0, 1, 2], tx: (0..N).map(|_| None).collect(), prepared: Vec::new(), log: vec![format!("seed {seed}")] };
    let mut pending: Option<(usize, usize, Does, String)> = None;
    let blocked = |c: &[Conn], i: usize| c[N].run(&format!("SELECT cardinality(pg_blocking_pids({}))", c[i].pid)).unwrap() != [0];
    // The answer, or None once it is found waiting for a lock.
    let answer = |c: &[Conn], i: usize| loop {
        match c[i].reply.recv_timeout(Duration::from_millis(2)) {
            Ok(r) => return Some(r),
            Err(_) if blocked(c, i) => return None,
            Err(_) => {}
        }
    };
    for step in 0..200 {
        if let Some((i, q, does, sql)) = pending.take() {
            match answer(&c, i) {
                Some(a) => m.answered(i, q, does, &sql, a),
                None => pending = Some((i, q, does, sql)),
            }
        }
        let waits = pending.as_ref().map(|p| p.0);
        if !m.prepared.is_empty() && r.below(if waits.is_some() { 3 } else { 12 }) == 0 {
            let at = r.below(m.prepared.len() as u64) as usize;
            let (gid, t) = m.prepared.remove(at);
            let end = ["COMMIT", "ROLLBACK"][r.below(2) as usize];
            // (Neither may fail: what can't be committed fails at PREPARE.)
            c[N].run(&format!("{end} PREPARED '{gid}'")).unwrap_or_else(|e| panic!("{end} PREPARED: {e}\n{}", m.log.join("\n")));
            m.log.push(format!("{end} PREPARED {gid}"));
            m.end(t, end == "COMMIT");
            continue;
        }
        if waits.is_none() && r.below(40) == 0 {
            m.log.push("-- engine restarted".into());
            c.into_iter().for_each(Conn::close);
            e.shutdown();
            drop(e);
            e = open(dir.path());
            c = connect(&e);
            m.tx.iter_mut().for_each(|t| *t = None);
            continue;
        }
        let i = r.below(N as u64) as usize;
        let p = r.below(100);
        // (While one waits the others only end what they hold.)
        if waits == Some(i) || waits.is_some() && m.tx[i].is_none() {
            continue;
        }
        // (Mostly the seed's own sequence, so that the sessions meet.)
        let q = if r.below(4) > 0 { seed as usize % 3 } else { r.below(3) as usize };
        let failed = m.tx[i].as_ref().is_some_and(|t| t.failed);
        let depth = m.tx[i].as_ref().map_or(0, |t| t.levels.len());
        if depth == 0 && p < 30 {
            c[i].run(["BEGIN", "BEGIN ISOLATION LEVEL REPEATABLE READ"][p.is_multiple_of(4) as usize]).unwrap();
            m.log.push(format!("s{i}: BEGIN"));
            m.tx[i] = Some(Tx { levels: vec![BTreeMap::new()], failed: false });
        } else if depth > 1 && (p < 12 || failed && p < 60) {
            let l = 1 + r.below(depth as u64 - 1) as usize;
            let t = m.tx[i].as_mut().unwrap();
            if failed || p < 8 {
                c[i].run(&format!("ROLLBACK TO p{l}")).unwrap();
                t.levels.truncate(l);
                t.levels.push(BTreeMap::new());
                t.failed = false;
                m.log.push(format!("s{i}: ROLLBACK TO p{l}"));
            } else {
                c[i].run(&format!("RELEASE p{l}")).unwrap();
                for level in t.levels.split_off(l) {
                    t.levels[l - 1].extend(level);
                }
                m.log.push(format!("s{i}: RELEASE p{l}"));
            }
        } else if depth > 0 && (failed || waits.is_some() || p < 30) {
            let mut t = m.tx[i].take().unwrap();
            let end = match p % 5 {
                0 if !failed => format!("PREPARE TRANSACTION 'p{seed}_{step}'"),
                0..=2 => "COMMIT".into(),
                _ => "ROLLBACK".into(),
            };
            let ok = c[i].run(&end).is_ok();
            m.log.push(format!("s{i}: {end} => {ok}"));
            t.failed |= !ok;
            if end.starts_with('P') && ok {
                m.prepared.push((format!("p{seed}_{step}"), t));
            } else {
                let kept = end == "COMMIT" && !t.failed;
                m.end(t, kept);
            }
        } else if depth > 0 && p < 40 {
            c[i].run(&format!("SAVEPOINT p{depth}")).unwrap();
            m.log.push(format!("s{i}: SAVEPOINT p{depth}"));
            m.tx[i].as_mut().unwrap().levels.push(BTreeMap::new());
        } else {
            let name = SEQS[q];
            let (does, sql) = match p {
                0..=66 if q == 2 && p.is_multiple_of(2) => (Does::Draw, format!("INSERT INTO t (w) SELECT 1 FROM generate_series(1, {}) RETURNING id", 1 + r.below(6))),
                0..=66 => (Does::Draw, format!("SELECT nextval('{name}') FROM generate_series(1, {})", 1 + r.below(6))),
                67..=71 => {
                    let v = m.files.iter().flatten().max().unwrap_or(&0) + 20 + r.below(40) as i64;
                    (Does::Set(v), format!("SELECT setval('{name}', {v})"))
                }
                72..=82 if q == 2 => (Does::Restart, "TRUNCATE t RESTART IDENTITY; SELECT currval('t_id_seq')".into()),
                72..=78 => (Does::Restart, format!("ALTER SEQUENCE {name} RESTART WITH {}", 1 + r.below(2) * 6)),
                79..=88 => (Does::Copy, format!("ALTER SEQUENCE {name} SET {}", ["LOGGED", "UNLOGGED"][r.below(2) as usize])),
                89..=96 => (Does::Copy, format!("ALTER SEQUENCE {name} {}", ["MAXVALUE 1000000", "NO CYCLE", "START 3", "CACHE 4", "CACHE 1"][r.below(5) as usize])),
                // (A transaction that did DDL keeps the catalog it started from.)
                _ => (Does::Other, format!("CREATE TABLE z{step} (i int)")),
            };
            // (An identity column's sequence follows its table's persistence.)
            let (does, sql) = match (does, q) {
                (Does::Copy, 2) if sql.contains("LOGGED") => (Does::Copy, "ALTER TABLE t SET UNLOGGED; ALTER TABLE t SET LOGGED".into()),
                x => (x.0, sql),
            };
            c[i].sql.send(sql.clone()).unwrap();
            match answer(&c, i) {
                Some(a) => m.answered(i, q, does, &sql, a),
                None => {
                    m.log.push(format!("s{i}: {sql} => waits"));
                    pending = Some((i, q, does, sql));
                }
            }
        }
    }
    // (Whoever still waits goes on once the others are gone.)
    let waits = pending.map(|p| p.0);
    let (last, rest): (Vec<_>, Vec<_>) = c.into_iter().enumerate().partition(|(i, _)| Some(*i) == waits);
    for (gid, _) in m.prepared {
        rest[rest.len() - 1].1.run(&format!("ROLLBACK PREPARED '{gid}'")).unwrap();
    }
    rest.into_iter().chain(last).for_each(|(_, c)| c.close());
    e.shutdown();
}

#[test]
fn no_file_of_a_sequence_gives_a_value_twice() {
    // (These catch each of: a new file without the lock, one a savepoint's rollback keeps, and
    // cached values not told by file. 0..60 miss the second.)
    let seeds = std::env::var("SEQUENCE_MODEL_SEEDS").unwrap_or_else(|_| "60..120".into());
    let (from, to) = seeds.split_once("..").unwrap();
    let next = std::sync::atomic::AtomicU64::new(from.parse().unwrap());
    let to: u64 = to.parse().unwrap();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= to {
                        break;
                    }
                    run_seed(seed);
                }
            });
        }
    });
}
