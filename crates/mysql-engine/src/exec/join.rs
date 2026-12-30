//! Joins: by looking up each left row's matches, and by a hash table of the right side.

use super::many::{Held, Pace};
use super::spill::{Parts, Run, RunReader};
use super::work::{Budget, Charge, row_size};
use super::{BATCH, BATCH_BYTES, Block, Cursor, Cx, key_part};
use crate::plan::{Expr, HashKey, Join, Node, Op};
use mysql_types::{Result, Row, Value};
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

pub struct Loop {
    left: Cursor,
    rows: VecDeque<Row>,
    /// The left row, its matches, and whether there was one.
    at: Option<(Row, Cursor, bool)>,
}

impl Loop {
    pub(super) fn new(left: Cursor) -> Loop {
        Loop { left, rows: VecDeque::new(), at: None }
    }

    pub(super) async fn next(&mut self, right: &Arc<Node>, kind: Join, first: &[Expr], on: &[Expr], cx: &mut Cx<'_>, block: &mut Block) -> Result<Option<Vec<Row>>> {
        let mut out = Vec::new();
        let mut bytes = 0;
        loop {
            cx.killer.check()?;
            let Some((left, cursor, matched)) = &mut self.at else {
                if self.rows.is_empty() {
                    match self.left.next(cx, block).await? {
                        Some(rows) => self.rows.extend(rows),
                        None => return Ok((!out.is_empty()).then_some(out)),
                    }
                }
                let left = self.rows.pop_front().expect("a batch isn't empty");
                if !block.all_hold(cx, first, &left).await? {
                    if kind == Join::Left {
                        bytes += row_size(&left);
                        out.push(left);
                        if out.len() >= BATCH || bytes >= BATCH_BYTES {
                            return Ok(Some(out));
                        }
                    }
                    continue;
                }
                let cursor = Cursor::new(right.clone(), left.clone());
                self.at = Some((left, cursor, false));
                continue;
            };
            let before = out.len();
            let ended = match cursor.next(cx, block).await? {
                Some(rows) => {
                    for r in rows {
                        if !block.all_hold(cx, on, &r).await? {
                            continue;
                        }
                        *matched = true;
                        out.push(r);
                    }
                    false
                }
                None => true,
            };
            if ended {
                // The left row's slots of the right side are NULL still.
                if kind == Join::Left && !*matched {
                    out.push(std::mem::take(left));
                }
                self.at = None;
            }
            bytes += out[before..].iter().map(|r| row_size(r)).sum::<usize>();
            if out.len() >= BATCH || bytes >= BATCH_BYTES {
                return Ok(Some(out));
            }
        }
    }
}

/// Where left rows come from: the query, and then the pieces that had to wait on disk.
enum Probe {
    Input(Cursor),
    Piece(RunReader),
    /// The next piece is to be begun.
    None,
}

/// The right side in a table by its key. When it's too large for memory, both sides are split by
/// the hash of their keys and joined piece by piece.
pub struct Hash {
    budget: Arc<Budget>,
    probe: Probe,
    /// Left rows, with their keys, that are to be looked up.
    rows: VecDeque<(Vec<u8>, Row)>,
    /// The one that is being: how many right rows of its key it was put beside, and whether one matched.
    at: Option<(Vec<u8>, Row, usize, bool)>,
    table: Held<Vec<Row>>,
    /// The slots the right side fills.
    slots: Vec<Range<usize>>,
    level: u32,
    /// Of a split right side: its pieces, and the left's as they are written.
    split: Option<(Vec<Option<Run>>, Parts)>,
    pieces: Vec<(u32, Option<Run>, Run)>,
}

/// Splitting more often than this helps no more: rows of one key are in one piece whatever is done.
const DEEPEST: u32 = 5;

/// Right rows on their way into the table, or onto disk.
struct Build {
    table: Held<Vec<Row>>,
    parts: Option<Parts>,
    level: u32,
}

impl Build {
    async fn push(&mut self, key: Vec<u8>, mut row: Row) -> Result<()> {
        if let Some(p) = &mut self.parts {
            return p.push(&key, &[&[Value::bytes(key.clone())], &row]).await;
        }
        self.table.charge.keep(&mut row)?;
        self.table.charge.add(key.len() + 48)?;
        self.table.or_default(key).push(row);
        if self.table.charge.is_full() && self.level < DEEPEST {
            let (mut parts, mut pace) = (Parts::new(&self.table.charge.budget, self.level), Pace::default());
            for (key, rows) in self.table.take() {
                let head = [Value::bytes(key.clone())];
                for r in rows {
                    pace.row().await;
                    parts.push(&key, &[&head, &r]).await?;
                }
            }
            self.table.charge.clear();
            self.parts = Some(parts);
        }
        Ok(())
    }
}

/// A row on disk begins with its key.
fn keyed(mut row: Row) -> (Vec<u8>, Row) {
    let Value::Bytes(key) = row.remove(0) else { unreachable!("a waiting row begins with its key") };
    (key.to_vec(), row)
}

impl Hash {
    /// Reads the right side whole.
    pub(super) async fn new(left: Cursor, mut right: Cursor, keys: &[HashKey], cx: &mut Cx<'_>, block: &mut Block) -> Result<Hash> {
        let mut slots = Vec::new();
        filled(&right.node, &mut slots);
        let mut b = Build { table: Held::new(cx.charge()), parts: None, level: 0 };
        while let Some(rows) = right.next(cx, block).await? {
            cx.killer.check()?;
            for r in rows {
                if let Some(key) = hash_of(cx, block, keys, Side::Right, &r).await? {
                    b.push(key, r).await?;
                }
            }
        }
        let mut h = Hash {
            budget: cx.budget.clone(), probe: Probe::Input(left), rows: VecDeque::new(), at: None, table: Held::new(cx.charge()),
            slots, level: 0, split: None, pieces: Vec::new(),
        };
        h.take(b).await?;
        Ok(h)
    }

    async fn take(&mut self, b: Build) -> Result<()> {
        (self.table, self.level) = (b.table, b.level);
        self.split = match b.parts {
            Some(p) => Some((p.finish().await?, Parts::new(&self.budget, b.level))),
            None => None,
        };
        Ok(())
    }

    /// The next left rows to look up; false at the end. Those of a split side go to their pieces, and
    /// one that can't match anything (a NULL in its key) comes back in `lonely`.
    async fn more(&mut self, keys: &[HashKey], lonely: &mut Vec<Row>, cx: &mut Cx<'_>, block: &mut Block) -> Result<bool> {
        let mut rows = Vec::new();
        match &mut self.probe {
            Probe::Input(c) => match c.next(cx, block).await? {
                Some(batch) => {
                    for r in batch {
                        match hash_of(cx, block, keys, Side::Left, &r).await? {
                            Some(key) => rows.push((key, r)),
                            None => lonely.push(r),
                        }
                    }
                }
                None => self.probe = Probe::None,
            },
            Probe::Piece(p) => {
                let mut bytes = 0;
                while rows.len() < BATCH && bytes < BATCH_BYTES {
                    let Some(r) = p.next().await? else { break };
                    bytes += row_size(&r);
                    rows.push(keyed(r));
                }
                if rows.is_empty() {
                    self.probe = Probe::None;
                }
            }
            Probe::None => {
                if let Some((right, left)) = self.split.take() {
                    let level = self.level + 1;
                    let left = left.finish().await?;
                    // A piece without left rows gives nothing in any of our joins.
                    self.pieces.extend(right.into_iter().zip(left).filter_map(|(r, l)| Some((level, r, l?))));
                }
                self.table.empty().await;
                let Some((level, right, left)) = self.pieces.pop() else { return Ok(false) };
                let mut b = Build { table: Held::new(Charge::new(&self.budget)), parts: None, level };
                if let Some(right) = right {
                    let (mut right, mut pace) = (right.read(), Pace::default());
                    while let Some(row) = right.next().await? {
                        pace.row().await;
                        let (key, row) = keyed(row);
                        b.push(key, row).await?;
                    }
                }
                self.take(b).await?;
                self.probe = Probe::Piece(left.read());
            }
        }
        match &mut self.split {
            Some((_, parts)) => {
                for (key, r) in rows {
                    parts.push(&key, &[&[Value::bytes(key.clone())], &r]).await?;
                }
            }
            None => self.rows.extend(rows),
        }
        Ok(true)
    }

    pub(super) async fn next(&mut self, kind: Join, keys: &[HashKey], on: &[Expr], cx: &mut Cx<'_>, block: &mut Block) -> Result<Option<Vec<Row>>> {
        let mut out = Vec::new();
        let mut bytes = 0;
        loop {
            cx.killer.check()?;
            if self.at.is_none() {
                self.at = self.rows.pop_front().map(|(key, left)| (key, left, 0, false));
            }
            let Some((key, left, from, matched)) = &mut self.at else {
                if !out.is_empty() {
                    return Ok(Some(out));
                }
                let mut lonely = Vec::new();
                if !self.more(keys, &mut lonely, cx, block).await? {
                    return Ok(None);
                }
                if kind == Join::Left {
                    out.append(&mut lonely);
                }
                continue;
            };
            // One key may have very many rows.
            let found = self.table.get(key).map_or(&[][..], |v| v);
            let some = &found[*from..found.len().min(*from + BATCH)];
            *from += some.len();
            let ended = *from == found.len();
            for right in some {
                let mut row = left.clone();
                for s in &self.slots {
                    row[s.clone()].clone_from_slice(&right[s.clone()]);
                }
                if !block.all_hold(cx, on, &row).await? {
                    continue;
                }
                *matched = true;
                bytes += row_size(&row);
                out.push(row);
            }
            if ended {
                if kind == Join::Left && !*matched {
                    bytes += row_size(left);
                    out.push(std::mem::take(left));
                }
                self.at = None;
            } else {
                cx.step().await?;
            }
            if out.len() >= BATCH || bytes >= BATCH_BYTES {
                return Ok(Some(out));
            }
        }
    }
}

/// The slots a node's leaves fill.
fn filled(n: &Node, out: &mut Vec<Range<usize>>) {
    match &n.op {
        Op::Scan(s) => {
            out.push(s.first_slot..s.first_slot + s.table.columns.len());
            out.extend(s.key_slot.map(|k| k..k + 1));
        }
        Op::Rows { slots, .. } | Op::Derived { slots, .. } | Op::Working { slots, .. } => out.push(slots.clone()),
        Op::Filter { input, .. } => filled(input, out),
        Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => {
            filled(left, out);
            filled(right, out);
        }
        _ => {}
    }
}

#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
}

/// The key of a row's side; `None` when a NULL in it can't match.
async fn hash_of(cx: &mut Cx<'_>, block: &mut Block, keys: &[HashKey], side: Side, row: &[Value]) -> Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    for k in keys {
        let e = match side {
            Side::Left => &k.left,
            Side::Right => &k.right,
        };
        let v = block.value(cx, e, row).await?;
        if v.is_null() && !k.null_safe {
            return Ok(None);
        }
        match k.exact {
            true => super::exact_part(&v, &mut out),
            false => key_part(&v, &e.ty, &k.by, cx.env, &mut out)?,
        }
    }
    Ok(Some(out))
}
