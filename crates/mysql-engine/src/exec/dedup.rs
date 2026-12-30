//! Rows each once: DISTINCT, and UNION. What doesn't fit in memory is split by its hash and gone
//! through piece by piece after the rest.

use super::many::{Held, Pace};
use super::spill::{Parts, Run, RunReader};
use super::work::{Budget, Charge, row_size};
use super::{BATCH, BATCH_BYTES};
use mysql_types::{Result, Row, Value};
use std::sync::Arc;

pub struct Dedup {
    budget: Arc<Budget>,
    seen: Held<()>,
    level: u32,
    /// Keys that weren't seen go there from when memory is full: whether they are new is found later.
    later: Option<Parts>,
    /// Pieces to go through, with how often they were split.
    pieces: Vec<(u32, Run)>,
    piece: Option<RunReader>,
}

impl Dedup {
    pub fn new(budget: &Arc<Budget>) -> Dedup {
        Dedup { budget: budget.clone(), seen: Held::new(Charge::new(budget)), level: 0, later: None, pieces: Vec::new(), piece: None }
    }

    /// The row back when it's a new one. `None`: it was there, or will come out of [`Dedup::rest`].
    pub async fn offer(&mut self, key: Vec<u8>, row: Row) -> Result<Option<Row>> {
        if self.seen.contains(&key) {
            return Ok(None);
        }
        if let Some(later) = &mut self.later {
            later.push(&key, &[&[Value::bytes(key.clone())], &row]).await?;
            return Ok(None);
        }
        self.seen.charge.add(key.len() + 48)?;
        self.seen.insert(key, ());
        if self.seen.charge.is_full() {
            self.later = Some(Parts::new(&self.budget, self.level));
        }
        Ok(Some(row))
    }

    /// After the last row was offered: the new ones among those that had to wait. `None` when that is all.
    pub async fn rest(&mut self) -> Result<Option<Vec<Row>>> {
        let mut out = Vec::new();
        let (mut bytes, mut pace) = (0, Pace::default());
        while out.len() < BATCH && bytes < BATCH_BYTES {
            let Some(piece) = &mut self.piece else {
                if let Some(parts) = self.later.take() {
                    let level = self.level + 1;
                    self.pieces.extend(parts.finish().await?.into_iter().flatten().map(|r| (level, r)));
                }
                self.seen.empty().await;
                let Some((level, run)) = self.pieces.pop() else { break };
                (self.level, self.piece) = (level, Some(run.read()));
                continue;
            };
            let Some(mut row) = piece.next().await? else {
                self.piece = None;
                continue;
            };
            pace.row().await;
            let Value::Bytes(key) = row.remove(0) else { unreachable!("a waiting row begins with its key") };
            if let Some(row) = self.offer(key.to_vec(), row).await? {
                bytes += row_size(&row);
                out.push(row);
            }
        }
        Ok((!out.is_empty()).then_some(out))
    }
}
