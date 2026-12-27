//! Joins: by looking up each left row's matches, and by a hash table of the right side.

use super::spill::{Parts, Run, RunReader};
use super::work::{Budget, Charge, row_size};
use super::{BATCH, BATCH_BYTES, Block, Cursor, Cx, key_part};
use crate::plan::{Expr, HashKey, Join, Node, Op};
use mysql_types::{Result, Row, Value};
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;

pub struct Loop {
    left: Cursor,
    rows: VecDeque<Row>,
    /// The left row, its matches, and whether there was one.
    at: Option<(Row, Cursor, bool)>,
}

/// What a join gives for a left row once its matches are known, besides them.
fn alone(kind: Join, matched: bool) -> bool {
    match kind {
        Join::Inner => false,
        Join::Left | Join::Anti => !matched,
        Join::Semi => matched,
    }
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
                    if alone(kind, false) {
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
                        match kind {
                            Join::Inner | Join::Left => out.push(r),
                            Join::Semi | Join::Anti => break,
                        }
                    }
                    *matched && matches!(kind, Join::Semi | Join::Anti)
                }
                None => true,
            };
            if ended {
                // The left row's slots of the right side are NULL still.
                if alone(kind, *matched) {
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
    table: HashMap<Vec<u8>, Vec<Row>>,
    charge: Charge,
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
    table: HashMap<Vec<u8>, Vec<Row>>,
    charge: Charge,
    parts: Option<Parts>,
    level: u32,
}

impl Build {
    async fn push(&mut self, key: Vec<u8>, row: Row) -> Result<()> {
        if let Some(p) = &mut self.parts {
            return p.push(&key, &[&[Value::bytes(key.clone())], &row]).await;
        }
        self.charge.add(row_size(&row) + key.len() + 48)?;
        self.table.entry(key).or_default().push(row);
        if self.charge.is_full() && self.level < DEEPEST {
            let mut parts = Parts::new(&self.charge.budget, self.level);
            for (key, rows) in std::mem::take(&mut self.table) {
                let head = [Value::bytes(key.clone())];
                for r in rows {
                    parts.push(&key, &[&head, &r]).await?;
                }
            }
            self.charge.clear();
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
        let mut b = Build { table: HashMap::new(), charge: cx.charge(), parts: None, level: 0 };
        while let Some(rows) = right.next(cx, block).await? {
            cx.killer.check()?;
            for r in rows {
                if let Some(key) = hash_of(cx, block, keys, Side::Right, &r).await? {
                    b.push(key, r).await?;
                }
            }
        }
        let mut h = Hash {
            budget: cx.budget.clone(), probe: Probe::Input(left), rows: VecDeque::new(), at: None, table: HashMap::new(), charge: cx.charge(),
            slots, level: 0, split: None, pieces: Vec::new(),
        };
        h.take(b).await?;
        Ok(h)
    }

    async fn take(&mut self, b: Build) -> Result<()> {
        (self.table, self.charge, self.level) = (b.table, b.charge, b.level);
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
                self.table.clear();
                self.charge.clear();
                let Some((level, right, left)) = self.pieces.pop() else { return Ok(false) };
                let mut b = Build { table: HashMap::new(), charge: Charge::new(&self.budget), parts: None, level };
                if let Some(right) = right {
                    let mut right = right.read();
                    while let Some(row) = right.next().await? {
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
                if alone(kind, false) {
                    out.append(&mut lonely);
                }
                continue;
            };
            // One key may have very many rows.
            let found = self.table.get(key).map_or(&[][..], |v| v);
            let some = &found[*from..found.len().min(*from + BATCH)];
            *from += some.len();
            let mut ended = *from == found.len();
            for right in some {
                let mut row = left.clone();
                for s in &self.slots {
                    row[s.clone()].clone_from_slice(&right[s.clone()]);
                }
                if !block.all_hold(cx, on, &row).await? {
                    continue;
                }
                *matched = true;
                if matches!(kind, Join::Semi | Join::Anti) {
                    ended = true;
                    break;
                }
                bytes += row_size(&row);
                out.push(row);
            }
            if ended {
                if alone(kind, *matched) {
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
        key_part(&v, &e.ty, &k.by, cx.env, &mut out)?;
    }
    Ok(Some(out))
}
