//! Compactions of a table that is written, flushed and loaded meanwhile: what comes counts as
//! what was there.

use super::*;
use crate::compaction::CompactionParams;
use crate::failpoint::{Held, hold};
use crate::options::{GcPolicy, TombstoneGcMode};
use crate::sstable::SsTable;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

/// Seconds.
const T0: i64 = 1_000_000;

/// A table whose deletions may go at once, with the turns of its compactions. Its name is its own:
/// what holds a compaction goes by it.
fn setup(name: &str) -> (Arc<Table>, Arc<Semaphore>) {
    let env = env_with(crate::test_objects(name), TestClock::new(T0 * 1000).clock(), 4 << 20);
    let opts = TableOptions {
        gc: GcPolicy { mode: TombstoneGcMode::Timeout, gc_grace_seconds: 0 },
        compaction: CompactionParams::new("TimeWindowCompactionStrategy", &[("compaction_window_unit", "MINUTES"), ("compaction_window_size", "1")]),
        ..Default::default()
    };
    let turns = env.compactions.clone();
    (Table::standalone(TableId(9), name, env, opts), turns)
}

fn deletion(ts: i64) -> DeletionTime {
    DeletionTime::new(ts, T0 - 100)
}

fn row_deletion(c: u32, ts: i64) -> Row {
    Row::new(ck(c)).with_deletion(RowDeletion::regular(deletion(ts)))
}

async fn flushed(t: &Table, u: PartitionUpdate) -> Arc<SsTable> {
    t.apply(u).await.unwrap();
    t.flush().await.unwrap();
    t.state().sstables.last().unwrap().clone()
}

async fn load(t: &Arc<Table>, u: PartitionUpdate) {
    let mut w = t.ingest_writer(1).unwrap();
    w.write_update(u).unwrap();
    let sst = t.ingest_upload(w).await.unwrap().unwrap();
    t.take_in(&[sst], false);
}

/// How a row comes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Comes {
    Not,
    Written,
    Flushed,
    Loaded,
}

const ALL: [Comes; 4] = [Comes::Not, Comes::Written, Comes::Flushed, Comes::Loaded];

impl Comes {
    /// A row dated 5, of a partition with a deletion dated 10.
    async fn come(self, t: &Arc<Table>) {
        let u = PartitionUpdate::new(key(1)).with_row(row(1, 5, "dated before"));
        match self {
            Comes::Not => {}
            Comes::Written => t.apply(u).await.unwrap(),
            Comes::Flushed => {
                flushed(t, u).await;
            }
            Comes::Loaded => load(t, u).await,
        }
    }

    /// The deletion went if nothing needs it, and covers the row that came otherwise: now, and
    /// once everything is merged, when neither is left.
    async fn check(self, t: &Table) {
        assert!(!shown(t).await.contains_key(&(1, 1)), "{self:?}: deleted");
        let deletions: u64 = t.state().sstables.iter().map(|s| s.stats().tombstones).sum();
        assert_eq!(deletions > 0, self != Comes::Not, "{self:?}: {deletions} deletions");
        t.flush().await.unwrap();
        t.compact_major().await.unwrap();
        assert!(!shown(t).await.contains_key(&(1, 1)), "{self:?}: deleted once all is merged");
        assert!(t.state().sstables.iter().all(|s| s.stats().tombstones == 0), "{self:?}: nothing is kept for good");
        assert!(read(t, key(2), T0).await.is_some(), "{self:?}: the other row");
    }
}

/// Waits until `held` was reached `n` times.
async fn reached(held: &Held, n: usize) {
    while held.count() < n {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// Waits until `task` decided what to compact (it has the table's lock from then on).
async fn decided<T>(t: &Table, task: &JoinHandle<T>) {
    while t.compaction_lock.try_lock().is_ok() && !task.is_finished() {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn a_merge_asks_the_table_as_it_is() {
    for comes in ALL {
        let name = format!("mg-merge-{comes:?}");
        let (t, _) = setup(&name);
        // The deletion's table has a newer row too, so it's merged, not dropped whole.
        let a = flushed(&t, PartitionUpdate::new(key(1)).with_row(row_deletion(1, 10)).with_row(row(2, 100, "newer"))).await;
        let b = flushed(&t, PartitionUpdate::new(key(2)).with_row(row(1, 101, "other"))).await;
        let held = hold(&format!("merge:{name}"));
        let t2 = t.clone();
        let merge = tokio::spawn(async move { t2.compact_these(vec![a, b], 0, u64::MAX).await });
        reached(&held, 1).await;
        comes.come(&t).await;
        held.let_all();
        merge.await.unwrap().unwrap();
        comes.check(&t).await;
    }
}

#[tokio::test]
async fn expired_tables_are_chosen_when_it_is_their_turn() {
    for comes in ALL {
        let (t, turns) = setup(&format!("mg-turn-{comes:?}"));
        flushed(&t, PartitionUpdate::new(key(1)).with_row(row_deletion(1, 10))).await;
        flushed(&t, PartitionUpdate::new(key(2)).with_row(row(1, 100, "other"))).await;
        let others = turns.clone().acquire_many_owned(turns.available_permits() as u32).await.unwrap();
        let t2 = t.clone();
        let task = tokio::spawn(async move { t2.compact().await });
        decided(&t, &task).await;
        assert!(!task.is_finished());
        comes.come(&t).await;
        drop(others);
        assert!(task.await.unwrap().unwrap());
        comes.check(&t).await;
    }
}

#[tokio::test]
async fn expired_tables_are_chosen_again_at_the_end() {
    for with_others in [true, false] {
        for comes in ALL {
            let name = format!("mg-end-{with_others}-{comes:?}");
            let (t, _) = setup(&name);
            let mut inputs = vec![flushed(&t, PartitionUpdate::new(key(1)).with_row(row_deletion(1, 10))).await];
            let others = [
                flushed(&t, PartitionUpdate::new(key(2)).with_row(row(1, 100, "other"))).await,
                flushed(&t, PartitionUpdate::new(key(2)).with_row(row(2, 101, "another"))).await,
            ];
            if with_others {
                inputs.extend(others);
            }
            let held = hold(&format!("swap:{name}"));
            let t2 = t.clone();
            let merge = tokio::spawn(async move { t2.compact_these(inputs, 0, u64::MAX).await });
            reached(&held, 1).await;
            comes.come(&t).await;
            held.let_all();
            merge.await.unwrap().unwrap();
            comes.check(&t).await;
        }
    }
}

/// Everything a read shows: a row's value by its partition and place.
type Shown = BTreeMap<(u32, u32), String>;

const PARTITIONS: u32 = 3;
const ROWS: u32 = 4;

async fn shown(t: &Table) -> Shown {
    let mut all = Shown::new();
    for k in 0..PARTITIONS {
        let Some(p) = read(t, key(k), T0).await else { continue };
        for (c, r) in clusterings(&p).into_iter().zip(&p.rows) {
            all.insert((k, c), value(r, 1).unwrap());
        }
    }
    all
}

/// Writes, deletions, flushes and loads by chance, and what they say of each row.
struct Writes {
    rng: StdRng,
    written: u32,
    /// A row's newest version and newest deletion.
    rows: BTreeMap<(u32, u32), ((i64, String), i64)>,
    /// The rows something came for since this was cleared.
    touched: Vec<(u32, u32)>,
}

impl Writes {
    fn update(&mut self) -> PartitionUpdate {
        let k = self.rng.gen_range(0..PARTITIONS);
        let ts = self.rng.gen_range(1..40i64);
        let c = self.rng.gen_range(0..ROWS);
        let (from, to, u) = match self.rng.gen_range(0..10) {
            0 => (0, ROWS, PartitionUpdate::new(key(k)).with_deletion(deletion(ts))),
            1 => {
                let range = RangeTombstone::new(Bound::inclusive_start(ck(c)), Bound::inclusive_end(ck(ROWS - 1)), deletion(ts));
                (c, ROWS, PartitionUpdate::new(key(k)).with_range_tombstone(range))
            }
            2..=4 => (c, c + 1, PartitionUpdate::new(key(k)).with_row(row_deletion(c, ts))),
            _ => {
                self.written += 1;
                let v = format!("{:06}", self.written);
                let (newest, _) = self.rows.entry((k, c)).or_default();
                *newest = newest.clone().max((ts, v.clone()));
                self.touched.push((k, c));
                return PartitionUpdate::new(key(k)).with_row(row(c, ts, &v));
            }
        };
        for c in from..to {
            let (_, deleted) = self.rows.entry((k, c)).or_default();
            *deleted = ts.max(*deleted);
            self.touched.push((k, c));
        }
        u
    }

    async fn some(&mut self, t: &Arc<Table>) {
        for _ in 0..self.rng.gen_range(0..6) {
            match self.rng.gen_range(0..8) {
                0..=4 => t.apply(self.update()).await.unwrap(),
                5 | 6 => t.flush().await.unwrap(),
                _ => load(t, self.update()).await,
            }
        }
    }
}

/// What reads show before a compaction decides on a partition, they show after it: whatever was
/// written, flushed or loaded while it waited for its turn, began, or ended.
#[tokio::test]
async fn reads_show_the_same_after_a_compaction() {
    for seed in 0..40u64 {
        let name = format!("mg-random-{seed}-");
        let (t, turns) = setup(&name);
        let (merging, ending) = (hold(&format!("merge:{name}")), hold(&format!("swap:{name}")));
        let (mut merged, mut ended) = (0, 0);
        let mut w = Writes { rng: StdRng::seed_from_u64(seed), written: 0, rows: BTreeMap::new(), touched: Vec::new() };
        for round in 0..12 {
            w.some(&t).await;
            w.some(&t).await;
            let wait = w.rng.gen_bool(0.5);
            let others = if wait { Some(turns.clone().acquire_many_owned(turns.available_permits() as u32).await.unwrap()) } else { None };
            let t2 = t.clone();
            let which = w.rng.gen_range(0..4);
            let inputs: Vec<Arc<SsTable>> = t.state().sstables.iter().filter(|_| w.rng.gen_bool(0.6)).cloned().collect();
            let task = tokio::spawn(async move {
                match which {
                    0 => t2.compact_major().await,
                    1 | 2 => t2.compact_these(inputs, 0, u64::MAX).await,
                    _ => t2.compact().await.map(drop),
                }
            });
            if let Some(others) = others {
                decided(&t, &task).await;
                w.some(&t).await;
                drop(others);
            }
            let mut before = None;
            loop {
                while merging.count() == merged && ending.count() == ended && !task.is_finished() {
                    tokio::time::sleep(Duration::from_micros(200)).await;
                }
                let held = if merging.count() > merged {
                    merged += 1;
                    &merging
                } else if ending.count() > ended {
                    ended += 1;
                    &ending
                } else {
                    break;
                };
                w.some(&t).await;
                // From here on partitions are decided on: what comes later may stay or not.
                if before.is_none() {
                    before = Some(shown(&t).await);
                    w.touched.clear();
                }
                held.let_one();
            }
            task.await.unwrap().unwrap();
            let after = shown(&t).await;
            let at = format!("seed {seed}, round {round}, compaction {which}");
            if let Some(before) = before {
                for k in 0..PARTITIONS {
                    for c in (0..ROWS).filter(|c| !w.touched.contains(&(k, *c))) {
                        assert_eq!(after.get(&(k, c)), before.get(&(k, c)), "{at}: row {c} of partition {k}");
                    }
                }
            }
            for (at_row, ((ts, v), deleted)) in &w.rows {
                if ts > deleted {
                    assert_eq!(after.get(at_row), Some(v), "{at}: the newest version of {at_row:?}");
                }
            }
        }
    }
}
