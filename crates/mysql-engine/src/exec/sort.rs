//! ORDER BY: in memory, or as sorted runs on disk that are merged.

use crate::api::Killer;
use super::BATCH;
use super::near::Near;
use super::spill::{Run, RunReader, Writer, failed};
use super::work::{Budget, Charge, in_blocks, passing};
use crate::plan::Order;
use mysql_types::compare::order;
use mysql_types::{Error, Result, Row, Value};
use std::cmp::Ordering;
use std::sync::Arc;

/// Runs merged at once: more are merged to one before they are too many.
const RUNS: usize = 32;

pub fn compare(a: &[Value], b: &[Value], by: &[Order]) -> Ordering {
    let mut each = by.iter().zip(a.iter().zip(b)).map(|(o, (a, b))| {
        let c = order(a, b, &o.expr.ty);
        if o.desc { c.reverse() } else { c }
    });
    each.find(|c| c.is_ne()).unwrap_or(Ordering::Equal)
}

/// Many are sorted where they hold up nobody.
async fn sorted<T: Send + 'static>(mut rows: Vec<T>, by: &[Order], killer: &Killer, compare: fn(&T, &T, &[Order]) -> Ordering) -> Result<Vec<T>> {
    if rows.len() <= 8 * BATCH {
        rows.sort_by(|a, b| compare(a, b, by));
        return Ok(rows);
    }
    let by = by.to_vec();
    aside(killer, move || {
        rows.sort_by(|a, b| compare(a, b, &by));
        rows
    }).await
}

/// `work` that takes long, where it holds up nobody.
pub(super) async fn aside<T: Send + 'static>(killer: &Killer, work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    // (It computes there as well as here.)
    let place = match killer.runs() {
        Some(runs) => Some(killer.guard(std::pin::pin!(runs.beside())).await?),
        None => None,
    };
    let work = move || match place {
        Some(place) => place.run(work),
        None => work(),
    };
    tokio::task::spawn_blocking(work).await.map_err(|e| Error::new(1105, format!("Unknown error: a sort broke off: {e}")))
}

pub struct Sorter {
    /// No more rows than this are wanted.
    keep: usize,
    /// Behind their keys.
    rows: Vec<(Row, Row)>,
    near: Near,
    charge: Charge,
    runs: Vec<Run>,
    /// The last of as many rows as are wanted: whoever comes and isn't before it is none of them.
    last: Option<Row>,
}

/// So many bytes are cut to the rows that are wanted, however few they are.
const MANY: usize = 1 << 20;

impl Sorter {
    pub fn new(keep: usize, budget: &Arc<Budget>) -> Sorter {
        Sorter { keep, rows: Vec::new(), near: Near::default(), charge: Charge::new(budget), runs: Vec::new(), last: None }
    }

    pub async fn push(&mut self, mut key: Row, mut row: Row, by: &[Order]) -> Result<()> {
        if self.last.as_ref().is_some_and(|l| compare(&key, l, by).is_ge()) {
            return Ok(());
        }
        // (Not `keep`, which copies each short text: where most of a table is sorted that takes longer than the sort.)
        self.charge.keep_in_blocks(&mut key)?;
        self.charge.keep_in_blocks(&mut row)?;
        self.rows.push((key, row));
        self.near.pushed(&mut self.rows, &mut self.charge)?;
        // Twice what is wanted and some: sorting then costs a few comparisons for each row.
        let twice = self.keep.saturating_mul(2);
        if self.rows.len() > twice.saturating_add(4 * BATCH) || self.rows.len() > twice && self.charge.bytes() > MANY {
            self.cut(by).await?;
        }
        if self.charge.is_full() {
            self.cut(by).await?;
            if self.charge.is_full() {
                self.write_run().await?;
                if self.runs.len() == RUNS {
                    let mut all = Merge::new(std::mem::take(&mut self.runs)).await?;
                    let mut one = Writer::new(&self.charge.budget).await?;
                    let mut left = self.keep;
                    while left > 0 && let Some((key, row, _counted)) = all.next(by).await? {
                        one.push(&[&key]).await?;
                        one.push(&[&row]).await?;
                        left -= 1;
                    }
                    self.runs.push(one.finish().await?);
                }
            }
        }
        Ok(())
    }

    /// In order, and no more than are wanted. Equal ones stay as they came.
    async fn cut(&mut self, by: &[Order]) -> Result<()> {
        let all = self.rows.len() <= self.keep;
        if all {
            self.near.look(&mut self.rows, &mut self.charge)?;
        }
        self.rows = sorted(std::mem::take(&mut self.rows), by, &self.charge.budget.killer, |(a, _), (b, _), by| compare(a, b, by)).await?;
        let over = self.rows.len().min(self.keep);
        for (k, r) in self.rows.drain(over..) {
            self.charge.give(in_blocks(&k) + in_blocks(&r));
        }
        if self.rows.len() == self.keep && let Some((key, _)) = self.rows.last() {
            // (Its texts aren't parts of the row, which may be long.)
            self.last = Some(key.iter().cloned().map(Value::own).collect());
        }
        if !all {
            self.rows = self.near.look_again(std::mem::take(&mut self.rows), &mut self.charge).await?;
        }
        Ok(())
    }

    async fn write_run(&mut self) -> Result<()> {
        let mut w = Writer::new(&self.charge.budget).await?;
        for (k, r) in self.rows.drain(..) {
            w.push(&[&k]).await?;
            w.push(&[&r]).await?;
            // (The next may be a large document, which is made once more for the file.)
            self.charge.give(in_blocks(&k) + in_blocks(&r));
        }
        self.near = Near::default();
        self.runs.push(w.finish().await?);
        self.charge.clear();
        Ok(())
    }

    pub async fn finish(mut self, by: &[Order]) -> Result<Sorted> {
        self.cut(by).await?;
        if self.runs.is_empty() {
            return Ok(Sorted::Here(self.rows.into_iter(), self.charge));
        }
        self.write_run().await?;
        Ok(Sorted::Merge(Merge::new(self.runs).await?, self.keep, Vec::new()))
    }
}

pub enum Sorted {
    Here(std::vec::IntoIter<(Row, Row)>, #[allow(dead_code)] Charge),
    /// How many are still wanted, and what counts the large ones that were given last.
    Merge(Merge, usize, Vec<Counted>),
}

impl Sorted {
    pub async fn batch(&mut self, by: &[Order]) -> Result<Option<Vec<Row>>> {
        Ok(self.pairs(by).await?.map(|rows| rows.into_iter().map(|(_, r)| r).collect()))
    }

    /// The next rows with their keys.
    pub async fn pairs(&mut self, by: &[Order]) -> Result<Option<Vec<(Row, Row)>>> {
        let mut out = Vec::new();
        match self {
            Sorted::Here(rows, _) => out.extend(rows.by_ref().take(BATCH)),
            Sorted::Merge(m, left, counted) => {
                // Whoever asks for more has done with what they got.
                counted.clear();
                let mut bytes = 0;
                while out.len() < BATCH && bytes < super::BATCH_BYTES && *left > 0 {
                    let Some((key, row, its)) = m.next(by).await? else { break };
                    counted.push(its);
                    *left -= 1;
                    bytes += passing(&row);
                    out.push((key, row));
                }
            }
        }
        Ok((!out.is_empty()).then_some(out))
    }
}

/// What counts a key and its row, where they are large.
type Counted = [Option<Charge>; 2];

/// Runs in the order they were made, each with the key it is at. In a run each key is followed by its row, which is read
/// when it is its turn: so one large row is in memory, and not one of each run.
pub struct Merge {
    runs: Vec<(RunReader, Row, Option<Charge>)>,
    /// The run whose row was given last. Its next key isn't read yet: the row would count no longer.
    given: Option<usize>,
}

impl Merge {
    async fn new(runs: Vec<Run>) -> Result<Merge> {
        let mut out = Vec::with_capacity(runs.len());
        for r in runs {
            let mut reader = r.read();
            if let Some(key) = reader.next().await? {
                let counted = reader.handed();
                out.push((reader, key, counted));
            }
        }
        Ok(Merge { runs: out, given: None })
    }

    async fn next(&mut self, by: &[Order]) -> Result<Option<(Row, Row, Counted)>> {
        if let Some(n) = self.given.take() {
            let (reader, key, counted) = &mut self.runs[n];
            match reader.next().await? {
                Some(next) => (*key, *counted) = (next, reader.handed()),
                None => drop(self.runs.remove(n)),
            }
        }
        let mut least = 0;
        for n in 1..self.runs.len() {
            if compare(&self.runs[n].1, &self.runs[least].1, by).is_lt() {
                least = n;
            }
        }
        let Some((reader, key, counted)) = self.runs.get_mut(least) else { return Ok(None) };
        let row = reader.next().await?.ok_or_else(|| failed("a key without its row"))?;
        self.given = Some(least);
        Ok(Some((std::mem::take(key), row, [counted.take(), reader.handed()])))
    }
}

#[cfg(test)]
mod tests {
    use super::super::work::{Work, WorkOptions};
    use super::*;
    use crate::plan::{Expr, ExprKind};
    use mysql_types::{Coercibility, Collation, Kind, Type, codec};
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    /// A block, and how many there are.
    struct Counts(Vec<u8>, Arc<AtomicUsize>);

    impl AsRef<[u8]> for Counts {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }

    impl Drop for Counts {
        fn drop(&mut self) {
            self.1.fetch_sub(1, Relaxed);
        }
    }

    /// 2,000 rows of a number and a text of 8,000 bytes, five to a block, as a scan gives them; of each block the first
    /// `of_each`. Sorted by `key`, and `keep` of them kept: how many of their texts were copied, and how many blocks are there
    /// yet.
    async fn sorts(of_each: usize, keep: usize, key: fn(usize) -> i64) -> (usize, usize) {
        let dir = tempfile::tempdir().unwrap();
        let budget = Budget::new(Work::new(WorkOptions::new(dir.path())).unwrap(), None);
        let types = [Type::int(Kind::Int, false), Type::varchar(8000, Collation::DEFAULT)];
        let by = [Order { expr: Expr { kind: ExprKind::Slot(0), ty: types[0].clone(), nullable: false, strength: Coercibility::Numeric }, desc: false }];
        let blocks = Arc::new(AtomicUsize::new(0));
        let mut sorter = Sorter::new(keep, &budget);
        let mut places = Vec::new();
        for b in 0..400 {
            let (mut all, mut ends) = (Vec::new(), vec![0]);
            for n in 0..5 {
                codec::encode(&[Value::Int((b * 5 + n) as i64), Value::str(&"x".repeat(8000))], &types, &mut all);
                ends.push(all.len());
            }
            blocks.fetch_add(1, Relaxed);
            let block = bytes::Bytes::from_owner(Counts(all, blocks.clone()));
            places.push(block.as_ptr_range());
            for n in 0..of_each {
                let mut out = Vec::new();
                codec::decode(&block.slice(ends[n]..ends[n + 1]), &types, &[0, 1], &mut out).unwrap();
                let row: Row = out.into_iter().map(Option::unwrap).collect();
                sorter.push(vec![Value::Int(key(b * 5 + n))], row, &by).await.unwrap();
            }
        }
        let mut sorted = sorter.finish(&by).await.unwrap();
        let Sorted::Here(kept, counted) = &sorted else { panic!("they fit into memory") };
        let (held, counted, texts) = (blocks.load(Relaxed) * 40_000, counted.bytes(), kept.as_slice().iter().map(|(k, r)| in_blocks(k) + in_blocks(r)).sum::<usize>());
        assert!(counted >= held && counted < texts + texts / 4 + 40_000, "{held} held, {counted} counted for {texts}");
        let (mut rows, mut last) = (Vec::new(), i64::MIN);
        while let Some(some) = sorted.batch(&by).await.unwrap() {
            for r in &some {
                let Value::Int(id) = r[0] else { panic!("{:?}", r[0]) };
                assert!(key(id as usize) >= std::mem::replace(&mut last, key(id as usize)));
                assert_eq!(r[1], Value::str(&"x".repeat(8000)));
            }
            rows.extend(some);
        }
        assert_eq!(rows.len(), keep.min(400 * of_each));
        // (Only where all blocks are there yet: a copy may lie where one was.)
        let copied = rows.iter().filter(|r| !places.iter().any(|p| p.contains(&r[1].as_bytes().unwrap().as_ptr()))).count();
        (copied, blocks.load(Relaxed))
    }

    /// What a sort computes on another thread is its statement's working time too. (Nothing else is counted here: nobody polls it as a
    /// statement.)
    #[tokio::test]
    async fn a_sort_on_another_thread_is_working_time() {
        let told = Arc::new(AtomicUsize::new(0));
        let (killer, mine) = (Killer::default(), told.clone());
        let runs = budget::cores::Cores::new(1).runs(&budget::Who::new("a", "a"));
        runs.tell(&(Arc::new(move |t: std::time::Duration| _ = mine.fetch_add(t.as_micros() as usize, Relaxed)) as budget::cores::Tells));
        killer.computes(runs);
        // (Enough for a clock that goes in steps of 10 ms.)
        let slow = |a: &usize, b: &usize, _: &[Order]| {
            (0..30_000).for_each(|n| _ = std::hint::black_box(n));
            a.cmp(b)
        };
        let rows = sorted((0..=8 * BATCH).rev().collect(), &[], &killer, slow).await.unwrap();
        assert!(rows.is_sorted());
        // The rest is told when its connection goes.
        drop(killer);
        assert!(told.load(Relaxed) > 0, "nobody hears of it");
    }

    #[tokio::test]
    async fn texts_are_copied_where_few_of_a_block_are_kept() {
        // Each row is before all that came: none is dropped before it's taken in, and the 200 that stay are neighbours.
        let (copied, blocks) = sorts(5, 200, |id| -(id as i64)).await;
        assert!(copied < 10 && blocks <= 42, "{copied} copied, {blocks} blocks");
        // All of a table.
        let (copied, blocks) = sorts(5, usize::MAX, |id| (id * 7919 % 2000) as i64).await;
        assert!(copied < 100 && blocks <= 400, "{copied} copied, {blocks} blocks");
        // One of each block, as with a condition.
        let blocks = sorts(1, usize::MAX, |id| -(id as i64)).await.1;
        assert!(blocks < 10, "{blocks} blocks");
        // All come, and one of each block stays. (A copy may lie beside a block, and both pass for one that is kept.)
        let blocks = sorts(5, 400, |id| (id % 5 * 10_000 + id) as i64).await.1;
        assert!(blocks < 10, "{blocks} blocks");
    }
}
