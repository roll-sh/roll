//! ORDER BY: in memory, or as sorted runs on disk that are merged.

use crate::api::Killer;
use super::BATCH;
use super::spill::{Run, RunReader, Writer};
use super::work::{Budget, Charge, row_size};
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
    // (It computes there as well as here.)
    let place = match killer.runs() {
        Some(runs) => Some(killer.guard(std::pin::pin!(runs.beside())).await?),
        None => None,
    };
    let sort = move || {
        rows.sort_by(|a, b| compare(a, b, &by));
        rows
    };
    let sort = move || match place {
        Some(place) => place.run(sort),
        None => sort(),
    };
    tokio::task::spawn_blocking(sort).await.map_err(|e| Error::new(1105, format!("Unknown error: a sort broke off: {e}")))
}

pub struct Sorter {
    /// No more rows than this are wanted.
    keep: usize,
    /// Behind their keys.
    rows: Vec<(Row, Row)>,
    charge: Charge,
    runs: Vec<Run>,
    /// The last of as many rows as are wanted: whoever comes and isn't before it is none of them.
    last: Option<Row>,
}

/// So many bytes are cut to the rows that are wanted, however few they are.
const MANY: usize = 1 << 20;

impl Sorter {
    pub fn new(keep: usize, budget: &Arc<Budget>) -> Sorter {
        Sorter { keep, rows: Vec::new(), charge: Charge::new(budget), runs: Vec::new(), last: None }
    }

    pub async fn push(&mut self, key: Row, row: Row, by: &[Order]) -> Result<()> {
        if self.last.as_ref().is_some_and(|l| compare(&key, l, by).is_ge()) {
            return Ok(());
        }
        self.charge.add(row_size(&key) + row_size(&row))?;
        self.rows.push((key, row));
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
                    let mut all = Merge::new(std::mem::take(&mut self.runs), by.len()).await?;
                    let mut one = Writer::new(&self.charge.budget).await?;
                    let mut left = self.keep;
                    while left > 0 && let Some((key, row)) = all.next(by).await? {
                        one.push(&[&key, &row]).await?;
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
        self.rows = sorted(std::mem::take(&mut self.rows), by, &self.charge.budget.killer, |(a, _), (b, _), by| compare(a, b, by)).await?;
        let over = self.rows.len().min(self.keep);
        for (k, r) in self.rows.drain(over..) {
            self.charge.give(row_size(&k) + row_size(&r));
        }
        if self.rows.len() == self.keep && let Some((key, _)) = self.rows.last() {
            // (Its texts aren't parts of the row, which may be long.)
            self.last = Some(key.iter().cloned().map(Value::own).collect());
        }
        Ok(())
    }

    async fn write_run(&mut self) -> Result<()> {
        let mut w = Writer::new(&self.charge.budget).await?;
        for (k, r) in self.rows.drain(..) {
            w.push(&[&k, &r]).await?;
        }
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
        Ok(Sorted::Merge(Merge::new(self.runs, by.len()).await?, self.keep))
    }
}

pub enum Sorted {
    Here(std::vec::IntoIter<(Row, Row)>, #[allow(dead_code)] Charge),
    /// How many are still wanted.
    Merge(Merge, usize),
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
            Sorted::Merge(m, left) => {
                let mut bytes = 0;
                while out.len() < BATCH && bytes < super::BATCH_BYTES && *left > 0 {
                    let Some((key, row)) = m.next(by).await? else { break };
                    *left -= 1;
                    bytes += row_size(&row);
                    out.push((key, row));
                }
            }
        }
        Ok((!out.is_empty()).then_some(out))
    }
}

/// Runs in the order they were made, each with the row it is at.
pub struct Merge {
    runs: Vec<(RunReader, Row)>,
    keys: usize,
}

impl Merge {
    async fn new(runs: Vec<Run>, keys: usize) -> Result<Merge> {
        let mut out = Vec::with_capacity(runs.len());
        for r in runs {
            let mut reader = r.read();
            if let Some(row) = reader.next().await? {
                out.push((reader, row));
            }
        }
        Ok(Merge { runs: out, keys })
    }

    async fn next(&mut self, by: &[Order]) -> Result<Option<(Row, Row)>> {
        let mut least = 0;
        for n in 1..self.runs.len() {
            if compare(&self.runs[n].1, &self.runs[least].1, by).is_lt() {
                least = n;
            }
        }
        let Some((reader, at)) = self.runs.get_mut(least) else { return Ok(None) };
        let mut key = match reader.next().await? {
            Some(row) => std::mem::replace(at, row),
            None => self.runs.remove(least).1,
        };
        let row = key.split_off(self.keys);
        Ok(Some((key, row)))
    }
}
