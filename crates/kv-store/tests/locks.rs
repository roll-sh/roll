//! Two, three and four sessions against each other: the outcomes are those of a real MySQL 8.4.13
//! (locks/recorded.txt, made by locks/record.py from locks/scenarios.txt).
//!
//! The table is `t (id PRIMARY KEY, k, u, v, KEY (k), UNIQUE (u))`, kept here the way an engine
//! would keep it.

mod common;
use bytes::Bytes;
use common::*;
use kv_store::*;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::*};
use std::time::Duration;
use tokio::sync::mpsc;

/// Scenarios whose outcome differs, and why.
const DIFFERENT: &[(&str, &str)] = &[
    ("replace takes the row exclusively", "InnoDB deletes and inserts the unique index's entry, and locks its next neighbour for it; less is locked here"),
    ("read committed through an index: a row that was waited for and doesn't match", "InnoDB keeps a row that it had to wait for; here it's let go of like any other"),
    ("read committed through an index: the entry of a skipped row", "InnoDB keeps the entry; here it's let go of, as nothing of it was given"),
    ("read committed through an index: the entry of a skipped row is in the way of its deletion", "the same: who has the row waits for the one that skipped it, there"),
    ("backwards: the row below the range", "InnoDB locks it, unless it looks for equal keys and finds none; here only the gap is (tests/db.rs, `backwards_nothing_below_the_range_is_locked`)"),
];
/// Scenarios in which InnoDB lets either of two equals win.
const EITHER: &[&str] = &["three inserts of one key, the first rolls back: a deadlock of the two shared locks"];

#[derive(Clone, Copy, PartialEq)]
enum Index {
    Pk,
    K,
    U,
}

fn num(n: u32) -> [u8; 4] {
    n.to_be_bytes()
}

impl Index {
    fn of(name: &str) -> Self {
        match name {
            "pk" => Index::Pk,
            "k" => Index::K,
            "u" => Index::U,
            _ => panic!("no index {name}"),
        }
    }

    fn tag(self) -> u8 {
        self as u8 + 1
    }

    fn span(self) -> Span {
        Span::prefix(vec![self.tag()])
    }

    /// The first key of `n` and what follows it.
    fn from(self, n: u32) -> Bytes {
        [&[self.tag()][..], &num(n)].concat().into()
    }

    /// The end of the keys of `n`.
    fn past(self, n: u32) -> Bytes {
        if self == Index::K { self.from(n + 1) } else { after(&self.from(n)) }
    }

    /// `20`, `..`, `10..20`, `10<..<20`
    fn range(self, r: &str) -> KeyRange {
        let Some((lo, hi)) = r.split_once("..") else {
            let n = r.parse().unwrap();
            return KeyRange::new(self.from(n), self.past(n));
        };
        let from = match lo.strip_suffix('<') {
            _ if lo.is_empty() => self.span().start,
            Some(n) => self.past(n.parse().unwrap()),
            None => self.from(lo.parse().unwrap()),
        };
        let to = match hi.strip_prefix('<') {
            _ if hi.is_empty() => self.span().end,
            Some(n) => self.from(n.parse().unwrap()),
            None => self.past(hi.parse().unwrap()),
        };
        KeyRange::new(from, to)
    }
}

/// id, k, u, v
type Row = [u32; 4];

fn pack(r: Row) -> Bytes {
    r.iter().flat_map(|n| num(*n)).collect::<Vec<_>>().into()
}

fn unpack(b: &[u8]) -> Row {
    std::array::from_fn(|i| u32::from_be_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()))
}

fn k_key(r: Row) -> Bytes {
    [&[Index::K.tag()][..], &num(r[1]), &num(r[0])].concat().into()
}

enum Fail {
    Duplicate,
    Store(Error),
}

impl From<Error> for Fail {
    fn from(e: Error) -> Self {
        Fail::Store(e)
    }
}

struct Session {
    db: Db,
    tx: Option<Tx>,
    save: Option<Savepoint>,
    lock_wait: Duration,
}

impl Session {
    async fn run(&mut self, op: &str) -> String {
        let w: Vec<&str> = op.split_whitespace().collect();
        let begin = |isolation| self.db.begin(TxOptions { isolation, lock_wait: self.lock_wait, ..Default::default() }).unwrap();
        match w[0] {
            "begin" => {
                let tx = begin(match w.get(1) {
                    None | Some(&"rr") => Isolation::RepeatableRead,
                    Some(&"rc") => Isolation::ReadCommitted,
                    Some(&"ru") => Isolation::ReadUncommitted,
                    Some(&"ser") => Isolation::Serializable,
                    _ => panic!("{op}"),
                });
                self.tx = Some(tx);
                return "ok".into();
            }
            "snapshot" => {
                let tx = begin(Isolation::RepeatableRead);
                tx.take_snapshot().unwrap();
                self.tx = Some(tx);
                return "ok".into();
            }
            "commit" | "rollback" => {
                if let Some(tx) = self.tx.take()
                    && w[0] == "commit"
                {
                    tx.commit().await.unwrap();
                }
                return "ok".into();
            }
            "save" => {
                self.save = Some(self.tx.as_ref().unwrap().savepoint());
                return "ok".into();
            }
            "back" => {
                self.tx.as_ref().unwrap().rollback_to(self.save.unwrap()).unwrap();
                return "ok".into();
            }
            "timeout" => {
                self.lock_wait = Duration::from_secs(w[1].parse().unwrap());
                return "ok".into();
            }
            _ => {}
        }
        let mut alone = None;
        let tx = match &self.tx {
            Some(tx) => tx,
            None => alone.insert(begin(Isolation::RepeatableRead)),
        };
        let start = tx.statement();
        let done = statement(tx, &w, self.tx.is_some()).await;
        match done {
            Ok(rows) => {
                if let Some(tx) = alone {
                    tx.commit().await.unwrap();
                }
                rows.iter().fold("ok".into(), |s, r| format!("{s} {}:{}", r[0], r[3]))
            }
            Err(e) => {
                let code = match e {
                    Fail::Duplicate => 1062,
                    Fail::Store(Error::LockWaitTimeout) => 1205,
                    Fail::Store(Error::Deadlock) => 1213,
                    Fail::Store(Error::NoWait) => 3572,
                    Fail::Store(e) => panic!("{op}: {e}"),
                };
                if code == 1213 {
                    self.tx = None;
                } else {
                    tx.rollback_to(start).unwrap();
                }
                format!("error {code}")
            }
        }
    }
}

async fn statement(tx: &Tx, w: &[&str], in_transaction: bool) -> Result<Vec<Row>, Fail> {
    let arg = |name: &str| w.iter().position(|x| *x == name).map(|i| w.get(i + 1).copied().unwrap_or_default());
    let pk = Index::Pk.span();
    if let "insert" | "upsert" | "replace" = w[0] {
        let id: u32 = w[1].parse().unwrap();
        let set = |c: &str| w.iter().find_map(|x| x.strip_prefix(c)).map_or(id, |n| n.parse().unwrap());
        let row = [id, set("k="), set("u="), 0];
        let mode = if w[0] == "insert" { LockMode::Shared } else { LockMode::Exclusive };
        match tx.insert(&pk, Index::Pk.from(id), pack(row), DuplicateLock { mode, gap: false }).await? {
            Inserted::Yes => {}
            Inserted::Duplicate(_) if w[0] == "insert" => return Err(Fail::Duplicate),
            Inserted::Duplicate(old) => {
                let mut old = unpack(&old);
                old[3] = if w[0] == "upsert" { old[3] + 1 } else { 0 };
                tx.update(Index::Pk.from(id), pack(old)).await?;
                return Ok(Vec::new());
            }
        }
        tx.insert(&Index::K.span(), k_key(row), Bytes::new(), DuplicateLock { mode, gap: true }).await?;
        return match tx.insert(&Index::U.span(), Index::U.from(row[2]), num(id).to_vec().into(), DuplicateLock { mode, gap: true }).await? {
            Inserted::Yes => Ok(Vec::new()),
            Inserted::Duplicate(_) => Err(Fail::Duplicate),
        };
    }
    let index = Index::of(w[1]);
    let range = index.range(w[2]);
    // By a constant there is nothing to order: MySQL reads one key forwards.
    let direction = if w.contains(&"desc") && w[2].contains("..") { Direction::Backward } else { Direction::Forward };
    let limit = arg("limit").map_or(usize::MAX, |n| n.parse().unwrap());
    let wanted = arg("if").map(|v| v.strip_prefix("v=").unwrap().parse::<u32>().unwrap());
    let changes = w[0] != "read";
    let mode = if changes || w.contains(&"x") {
        Some(LockMode::Exclusive)
    } else if w.contains(&"s") || (in_transaction && tx.isolation() == Isolation::Serializable) {
        Some(LockMode::Shared)
    } else {
        None
    };
    let id_of = |key: &[u8], value: &[u8]| match index {
        Index::Pk => key[1..5].to_vec(),
        Index::K => key[5..9].to_vec(),
        Index::U => value.to_vec(),
    };
    let row_key = |id: &[u8]| -> Bytes { [&[Index::Pk.tag()][..], id].concat().into() };
    let mut out = Vec::new();
    let Some(mode) = mode else {
        for (k, v) in rows(tx, range, ScanOptions { direction, ..Default::default() }).await {
            let v = if index == Index::Pk { v } else { tx.get(&row_key(&id_of(&k, &v))).await?.unwrap() };
            out.push(unpack(&v));
        }
        out.truncate(limit);
        return Ok(out);
    };
    let on_locked = match () {
        _ if w.contains(&"nowait") => OnLocked::NoWait,
        _ if w.contains(&"skip") => OnLocked::SkipLocked,
        _ => OnLocked::Wait,
    };
    let semi_consistent = changes && matches!(tx.isolation(), Isolation::ReadCommitted | Isolation::ReadUncommitted);
    let mut cursor = tx.scan_locked(LockScan { index: index.span(), range, direction, mode, on_locked, semi_consistent })?;
    while out.len() < limit
        && let Some(mut found) = cursor.next().await?
    {
        let matches = |r: &Row| wanted.is_none_or(|v| r[3] == v);
        let row = if index == Index::Pk {
            if !found.locked && matches(&unpack(&found.value)) {
                let Some(now) = cursor.lock_current().await? else { continue };
                found = now;
            }
            unpack(&found.value)
        } else {
            let Some(v) = cursor.lock_row(&pk, &row_key(&id_of(&found.key, &found.value))).await? else { continue };
            unpack(&v)
        };
        if !matches(&row) {
            cursor.release_current();
            continue;
        }
        let key = Index::Pk.from(row[0]);
        match w[0] {
            "update" => tx.update(key, pack([row[0], row[1], row[2], row[3] + 1])).await?,
            "delete" => {
                tx.delete(key).await?;
                tx.delete(k_key(row)).await?;
                tx.delete(Index::U.from(row[2])).await?;
            }
            _ => {}
        }
        out.push(row);
    }
    if changes {
        out.clear();
    }
    Ok(out)
}

/// Run a scenario, and write down what the recorder writes.
async fn play(steps: &[String]) -> Vec<Vec<String>> {
    let (_bucket, _store, db) = database(StoreOptions::default()).await;
    let mut first = Session { db: db.clone(), tx: None, save: None, lock_wait: Duration::from_secs(50) };
    for id in [10, 20, 30] {
        assert_eq!(first.run(&format!("insert {id}")).await, "ok");
    }
    let (said, mut hear) = mpsc::unbounded_channel::<(String, String)>();
    let mut sessions: BTreeMap<String, mpsc::UnboundedSender<String>> = BTreeMap::new();
    let mut out = Vec::new();
    for step in steps {
        let (who, op) = step.split_once(' ').unwrap();
        let session = sessions.entry(who.into()).or_insert_with(|| {
            let (send, mut ops) = mpsc::unbounded_channel::<String>();
            let (who, said, db) = (who.to_string(), said.clone(), db.clone());
            tokio::spawn(async move {
                let mut s = Session { db, tx: None, save: None, lock_wait: Duration::from_secs(50) };
                while let Some(op) = ops.recv().await {
                    let r = s.run(&op).await;
                    let _ = said.send((who.clone(), r));
                }
            });
            send
        });
        session.send(op.into()).unwrap();
        // The clock stands still: this is over when nobody has anything left to do, but wait.
        let waits_a_second = steps.iter().any(|s| s.contains("timeout"));
        tokio::time::sleep(if waits_a_second { Duration::from_millis(1500) } else { Duration::from_millis(20) }).await;
        let mut lines = Vec::new();
        while let Ok((who, r)) = hear.try_recv() {
            lines.push(format!("{who} {r}"));
        }
        if !lines.iter().any(|l| l.split(' ').next() == Some(who)) {
            lines.push(format!("{who} waits"));
        }
        lines.sort();
        out.push(lines);
    }
    out
}

#[tokio::test(start_paused = true)]
async fn sessions_get_what_mysql_gives_them() {
    let recorded = include_str!("locks/recorded.txt");
    let (mut wrong, mut n) = (String::new(), 0);
    for block in recorded.split("\n\n").filter(|b| !b.trim().is_empty()) {
        let mut lines = block.lines().filter(|l| !l.starts_with("  |"));
        let name = lines.next().unwrap().trim_start_matches("# ");
        let (mut steps, mut want): (Vec<String>, Vec<Vec<String>>) = Default::default();
        for l in lines {
            match l.strip_prefix("  ") {
                Some(answer) => want.last_mut().unwrap().push(answer.trim_end().into()),
                None => {
                    steps.push(l.into());
                    want.push(Vec::new());
                }
            }
        }
        want.iter_mut().for_each(|w| w.sort());
        let got = play(&steps).await;
        n += 1;
        let swapped = || {
            let mut w = want.clone();
            for l in w.last_mut().unwrap() {
                *l = l.replace('B', "?").replace('C', "B").replace('?', "C");
            }
            w.last_mut().unwrap().sort();
            w
        };
        let same = got == want || (EITHER.contains(&name) && got == swapped());
        let differs = DIFFERENT.iter().any(|d| d.0 == name);
        if same == differs {
            wrong += &format!("\n# {name}{}\n", if differs { " (no longer different)" } else { "" });
            for ((s, w), g) in steps.iter().zip(&want).zip(&got) {
                wrong += &format!("{s}\n{}", if w == g { String::new() } else { format!("    MySQL: {w:?}\n    here:  {g:?}\n") });
            }
        }
    }
    assert!(n > 60, "only {n} scenarios were read");
    assert!(wrong.is_empty(), "{wrong}");
}

/// A transaction that is too large for memory moves its changes to disk, and lets go of their locks a part at a time. Whoever
/// asks for one of them finds it on disk, at every moment of that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_changed_row_stays_locked_while_it_goes_to_disk() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions { spill_dir: Some(dir.path().into()), tx_memory: 512 << 10, ..StoreOptions::default() };
    let (_bucket, _store, db) = database(options).await;
    let written = Arc::new(AtomicU32::new(0));
    let ask = |seed: u32| {
        let (db, written) = (db.clone(), written.clone());
        tokio::spawn(async move {
            let (mut x, mut asked) = (seed, 0);
            loop {
                let rows = written.load(Acquire);
                if rows == u32::MAX {
                    return asked;
                }
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if rows > 0 {
                    let tx = db.begin(TxOptions::default()).unwrap();
                    let n = (x >> 8) % rows;
                    let got = tx.get_locked(&index(), &key(n), LockMode::Exclusive, OnLocked::NoWait).await;
                    assert!(matches!(got, Err(Error::NoWait)), "row {n} of {rows}: {got:?}");
                    asked += 1;
                }
                tokio::task::yield_now().await;
            }
        })
    };
    let askers: Vec<_> = (1..=4).map(ask).collect();
    let tx = db.begin(TxOptions::default()).unwrap();
    for n in 0..15_000 {
        tx.update(key(n), vec![7; 20].into()).await.unwrap();
        written.store(n + 1, Release);
    }
    written.store(u32::MAX, Release);
    for a in askers {
        assert!(a.await.unwrap() > 0);
    }
    tx.rollback().await.unwrap();
    let after = db.begin(TxOptions::default()).unwrap();
    assert_eq!(after.get_locked(&index(), &key(1), LockMode::Exclusive, OnLocked::NoWait).await.unwrap(), None);
}
