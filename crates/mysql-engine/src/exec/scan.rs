//! Reading a table by one of its indexes.

use super::work::{Charge, passing};
use super::{BATCH, Block, Cx};
use crate::error::from_store;
use crate::plan::{self, Access, ExprKind, Scan, Wait};
use crate::rows::{Rows, Wanted};
use bytes::Bytes;
use kv_store::{Cursor, Direction, Isolation, KeyRange, LockCursor, LockMode, LockScan, OnLocked, ScanOptions};
use mysql_types::codec::{KeyPart, encode_beginning, encode_key};
use mysql_types::{Env, Error, Kind, Result, Row, Text, Type, Value, Zone, cast};
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::ops::Bound;
use std::sync::Arc;

/// Rows looked up at once.
const BATCH_KEYS: usize = 1024;

pub struct ScanCursor {
    scan: Arc<Scan>,
    rows: Rows,
    wanted: Wanted,
    base: Row,
    /// What is still to be read, in the order it is given.
    ranges: VecDeque<KeyRange>,
    open: Option<Open>,
    lock: Option<plan::Lock>,
    /// The other partitions, one after the other.
    others: Option<Others>,
    /// The rows given last, if they are many bytes.
    flight: Option<Charge>,
    /// Entries whose rows weren't fetched yet, from this one on.
    rest: Option<(kv_store::Batch, usize)>,
    /// So many rows are asked for at most.
    pub(super) enough: usize,
}

/// A batch of more bytes is counted.
const LONG: usize = 256 << 10;

/// The same ranges as in the first partition, for each of these.
struct Others {
    first: Vec<u8>,
    ranges: Vec<KeyRange>,
    heads: VecDeque<Vec<u8>>,
}

enum Open {
    Plain(Cursor),
    Locked(LockCursor),
}

impl ScanCursor {
    pub async fn open(scan: Arc<Scan>, base: &Row, cx: &mut Cx<'_>, block: &mut Block) -> Result<ScanCursor> {
        let rows = Rows::new(scan.table.clone())?;
        let base = base.clone();
        let e = &rows.indexes[scan.index];
        // What the entries begin with: the index, and of a partitioned table then the partition.
        let mut heads = vec![e.span.start.to_vec()];
        if let Some(w) = &scan.partitions {
            let mut given = Vec::new();
            for x in w.values() {
                given.push(block.value(cx, x, &base).await?);
            }
            let ids = w.ids(Some(given), &rows.types, cx.env);
            // All of them, one after the other, are the index.
            let whole = ids.len() == w.chosen.placed.count() && matches!(scan.access, Access::Full);
            if !whole {
                heads = ids.iter().map(|id| crate::partitions::prefix(scan.table.id, scan.table.indexes[scan.index].id, *id)).collect();
            }
        }
        let Some(head) = heads.first().cloned() else {
            return Ok(ScanCursor { wanted: rows.wanted(&scan.columns), flight: None, rest: None, scan, rows, base, ranges: VecDeque::new(), others: None, open: None, lock: None, enough: usize::MAX });
        };
        let parts = &e.parts[scan.partitions.is_some() as usize..];
        let mut ranges = Vec::new();
        match &scan.access {
            Access::Full => ranges.push(KeyRange::from(kv_store::Span::prefix(head.clone()))),
            Access::Found(search) => {
                let found = block.search(cx, search, &base).await?;
                ranges.extend(found.order.iter().map(|k| KeyRange::point(k.to_vec())));
            }
            Access::Points(points) => {
                for p in points {
                    let values = block.values(cx, p, &base).await?;
                    if let Some(k) = prefix(&head, parts, &values, p, &[], cx.env)? {
                        // A whole unique key is one entry's key: what is behind it is another's.
                        ranges.push(KeyRange::point(k));
                    }
                }
            }
            Access::Ranges(list) => {
                for r in list {
                    let values = block.values(cx, &r.prefix, &base).await?;
                    let Some(k) = prefix(&head, parts, &values, &r.prefix, &r.null_safe, cx.env)? else { continue };
                    if let (Some(like), Some((_, part))) = (&r.like, parts.get(r.prefix.len())) {
                        let ExprKind::Call { function, args } = &like.kind else { unreachable!("a LIKE") };
                        // Not the column, which is what is looked for.
                        let mut given = vec![Value::Null];
                        given.extend(block.values(cx, &args[1..], &base).await?);
                        if let Some(text) = function.0.begins(&given, cx.env)? {
                            ranges.push(beginning(k, part, &text).into());
                        }
                        continue;
                    }
                    let mut bounds = [None, None];
                    for (out, b) in bounds.iter_mut().zip([&r.low, &r.high]) {
                        if let Bound::Included(x) | Bound::Excluded(x) = b {
                            let v = block.value(cx, x, &base).await?;
                            let v = if matches!(x.kind, ExprKind::Const(_)) { v } else { number_in(v, &x.ty, parts.get(r.prefix.len()).map(|(_, p)| p)) };
                            *out = Some((v, &x.ty, matches!(b, Bound::Included(_))));
                        }
                    }
                    let [low, high] = bounds;
                    ranges.extend(range(k, parts.get(r.prefix.len()).map(|(_, p)| p), low, high, cx.env)?);
                }
            }
        }
        // `IN (1, 1)` and texts that are equal in the collation are one range.
        if !matches!(scan.access, Access::Found(_)) {
            ranges.sort_by(|a, b| a.from.cmp(&b.from));
            ranges.dedup();
        }
        let others = (heads.len() > 1).then(|| Others { first: head, ranges: ranges.clone(), heads: heads.split_off(1).into() });
        if scan.reverse {
            ranges.reverse();
        }
        let lock = scan.lock.or(cx.lock_reads.then_some(plan::Lock { exclusive: false, wait: Wait::Yes }));
        Ok(ScanCursor { wanted: rows.wanted(&scan.columns), scan, rows, base, ranges: ranges.into(), others, open: None, lock, flight: None, rest: None, enough: usize::MAX })
    }

    pub fn is_single(&self) -> bool {
        self.scan.single
    }

    /// The next rows, at least one; `None` at the end.
    pub async fn next(&mut self, cx: &mut Cx<'_>, block: &mut Block) -> Result<Option<Vec<Row>>> {
        loop {
            cx.killer.check()?;
            // Whoever asks for more has done with what they got.
            if let Some(c) = &mut self.flight {
                c.clear();
            }
            let out = match &mut self.open {
                None => {
                    let Some(range) = self.next_range() else { return Ok(None) };
                    self.open = Some(self.begin(range, cx)?);
                    continue;
                }
                Some(Open::Plain(c)) => {
                    let (batch, from) = match self.rest.take() {
                        Some(rest) => rest,
                        None => (cx.killer.guard(std::pin::pin!(c.next_batch())).await?.map_err(from_store)?, 0),
                    };
                    if batch.is_empty() {
                        self.open = None;
                        continue;
                    }
                    self.plain(batch, from, cx, block).await?
                }
                Some(Open::Locked(_)) => self.locked(cx, block).await?,
            };
            if !out.is_empty() {
                // Most are small. One of long rows counts until the next is asked for.
                let bytes: usize = out.iter().map(|r| passing(r)).sum();
                if bytes > LONG {
                    self.flight.get_or_insert_with(|| cx.charge()).add(bytes)?;
                }
                return Ok(Some(out));
            }
        }
    }

    /// Each entry is a row of the result, whatever is in it: there are as many rows as entries.
    pub fn is_counted(&self, cx: &Cx<'_>) -> bool {
        self.lock.is_none() && self.scan.filter.is_empty() && !self.looks_through(cx)
    }

    /// How many entries are left. Their values aren't read.
    pub async fn count(&mut self, cx: &mut Cx<'_>) -> Result<u64> {
        let mut n = 0;
        while let Some(range) = self.next_range() {
            let mut c = cx.tx.scan(range, ScanOptions { direction: Direction::Forward, limit_hint: 0, keys_only: true }).map_err(from_store)?;
            loop {
                cx.step().await?;
                let batch = cx.killer.guard(std::pin::pin!(c.next_batch())).await?.map_err(from_store)?;
                if batch.is_empty() {
                    break;
                }
                n += batch.len() as u64;
            }
        }
        Ok(n)
    }

    /// Of this partition, or else of the next one.
    fn next_range(&mut self) -> Option<KeyRange> {
        if let (true, Some(o)) = (self.ranges.is_empty(), &mut self.others) {
            let next = o.heads.pop_front()?;
            self.ranges = o.ranges.iter().map(|r| under(r, &o.first, &next)).collect();
        }
        self.ranges.pop_front()
    }

    /// An entry of a second index doesn't say enough: its row is looked up.
    fn looks_through(&self, cx: &Cx<'_>) -> bool {
        self.scan.index != 0 && (!self.scan.covering || cx.tx.has_writes() || cx.tx.isolation() == Isolation::ReadUncommitted)
    }

    fn begin(&self, range: KeyRange, cx: &Cx<'_>) -> Result<Open> {
        let direction = if self.scan.reverse { Direction::Backward } else { Direction::Forward };
        let Some(lock) = self.lock else {
            let options = ScanOptions { direction, limit_hint: 0, keys_only: false };
            return cx.tx.scan(range, options).map(Open::Plain).map_err(from_store);
        };
        cx.tx.scan_locked(LockScan {
            index: self.rows.indexes[self.scan.index].span.clone(),
            range,
            direction,
            mode: mode(lock),
            on_locked: on_locked(lock),
            semi_consistent: false,
        }).map(Open::Locked).map_err(from_store)
    }

    async fn plain(&mut self, batch: kv_store::Batch, from: usize, cx: &mut Cx<'_>, block: &mut Block) -> Result<Vec<Row>> {
        let mut out = Vec::with_capacity(batch.len() - from);
        let mut kept = 0;
        // The snapshot still has the entries of rows this transaction changed itself, beside their new
        // ones: then an entry counts only when it is the one its row has now.
        // And what others have written is read as it is, an entry before its row or after it.
        let uncommitted = self.scan.index != 0 && cx.tx.isolation() == Isolation::ReadUncommitted;
        let own = self.scan.index != 0 && cx.tx.has_writes() || uncommitted;
        let through = self.looks_through(cx);
        let mut found = VecDeque::new();
        // Rows are fetched by a few megabytes at a time, whatever each of them turns out to have.
        let mut fetch = 8;
        for n in from..batch.len() {
            if found.is_empty() && kept >= super::BATCH_BYTES {
                self.rest = Some((batch, n));
                break;
            }
            let (key, value) = (batch.key(n), batch.value(n));
            if through && found.is_empty() {
                let last = batch.len().min(n + fetch);
                let mut keys = Vec::with_capacity(last - n);
                for i in n..last {
                    keys.push(Bytes::from(self.rows.key_of_entry(batch.key(i), batch.value(i))?));
                }
                found = VecDeque::from(cx.killer.guard(std::pin::pin!(cx.tx.multi_get_some(&keys, super::BATCH_BYTES))).await?.map_err(from_store)?);
                let bytes: usize = found.iter().flatten().map(|r| r.len() + 64).sum();
                fetch = (super::BATCH_BYTES / (bytes / found.len() + 1)).clamp(1, (fetch * 8).min(BATCH_KEYS));
            }
            let mut row = self.base.clone();
            match found.pop_front() {
                Some(Some(stored)) if own && !self.is_entry(&stored, key, value)? => continue,
                Some(None) if own || uncommitted => continue,
                Some(Some(stored)) => self.fill(&stored, &mut row, cx)?,
                // An entry without its row: both are written in one transaction, and read in one snapshot.
                Some(None) => return Err(Error::new(1712, format!("Index {} is corrupted", self.scan.table.indexes[self.scan.index].name))),
                None => self.fill_from(key, value, &mut row, cx)?,
            }
            if let Some(slot) = self.scan.key_slot {
                row[slot] = Value::bytes(if self.scan.index == 0 { key.to_vec() } else { self.rows.key_of_entry(key, value)? });
            }
            if block.all_hold(cx, &self.scan.filter, &row).await? {
                if through {
                    kept += super::work::passing(&row);
                }
                out.push(row);
                if out.len() >= self.enough {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// The entry is the row's own.
    fn is_entry(&self, stored: &Bytes, key: &[u8], value: &[u8]) -> Result<bool> {
        let mut columns: Vec<usize> = self.rows.indexes[self.scan.index].parts.iter().map(|(at, _)| *at).collect();
        columns.sort_unstable();
        let mut row = vec![Value::Null; self.scan.table.columns.len()];
        self.rows.decode(stored, &columns, &mut row)?;
        Ok(self.rows.entry(self.scan.index, &row, &self.rows.key_of_entry(key, value)?)?.0 == key)
    }

    /// Rows one at a time: none is locked that nobody asks for.
    async fn locked(&mut self, cx: &mut Cx<'_>, block: &mut Block) -> Result<Vec<Row>> {
        let mut out = Vec::new();
        let mut bytes = 0;
        while out.len() < BATCH.min(self.enough) && bytes < super::BATCH_BYTES {
            let Some(Open::Locked(c)) = &mut self.open else { unreachable!("a locking scan") };
            let Some(entry) = cx.killer.guard(std::pin::pin!(c.next())).await?.map_err(from_store)? else {
                self.open = None;
                break;
            };
            let mut row = self.base.clone();
            let mut row_key = entry.key.clone();
            if self.scan.index == 0 {
                self.fill(&entry.value, &mut row, cx)?;
            } else {
                // The entry is locked, and then its row, whatever the index has.
                let key = self.rows.key_of_entry(&entry.key, &entry.value)?;
                let found = cx.killer.guard(std::pin::pin!(c.lock_row(&self.rows.indexes[0].span, &key))).await?;
                let Some(stored) = found.map_err(from_store)? else { continue };
                self.fill(&stored, &mut row, cx)?;
                row_key = key.into();
            }
            if let Some(slot) = self.scan.key_slot {
                row[slot] = Value::Bytes(Text::read(&row_key.clone(), row_key));
            }
            if block.all_hold(cx, &self.scan.filter, &row).await? {
                bytes += super::work::passing(&row);
                out.push(row);
            } else if let Some(Open::Locked(c)) = &mut self.open {
                c.release_current();
            }
        }
        Ok(out)
    }

    fn fill(&self, stored: &Bytes, row: &mut Row, cx: &mut Cx<'_>) -> Result<()> {
        self.rows.fill(stored, &self.wanted, &mut row[self.scan.first_slot..], &mut cx.env.work)
    }

    fn fill_from(&self, key: &[u8], value: &Bytes, row: &mut Row, cx: &mut Cx<'_>) -> Result<()> {
        let own = &mut row[self.scan.first_slot..];
        match self.scan.index {
            0 => self.rows.fill(value, &self.wanted, own, &mut cx.env.work),
            n => self.rows.decode_entry(n, key, value, &self.scan.columns, own, &mut cx.env.work),
        }
    }
}

fn mode(l: plan::Lock) -> LockMode {
    if l.exclusive { LockMode::Exclusive } else { LockMode::Shared }
}

fn on_locked(l: plan::Lock) -> OnLocked {
    match l.wait {
        Wait::Yes => OnLocked::Wait,
        Wait::No => OnLocked::NoWait,
        Wait::Skip => OnLocked::SkipLocked,
    }
}

/// Where a value lies among those a key part can have.
pub enum Place {
    At(Value),
    /// The part can't have the value itself. This is the one next to it, and whether it is above.
    Beside(Value, bool),
    /// Under all of them, above all of them.
    Under,
    Over,
}

/// A value as the part's type has it. The planner only asks where that keeps the order; what is
/// left is a value outside of the type's range.
pub fn place(v: &Value, from: &Type, to: &Type, env: &mut Env) -> Result<Place> {
    if to.is_integer() {
        let text = match v {
            Value::Bytes(b) if from.is_string() && !from.literal_bits => Some(std::str::from_utf8(b).ok().and_then(|s| s.parse::<i128>().ok())),
            _ => None,
        };
        // The nearest one, and on which side of the value it is.
        let (n, c) = match (v, text) {
            (_, Some(Some(n))) => (n, Ordering::Equal),
            (Value::Real(_), _) | (_, Some(None)) => {
                let r = cast::to_f64(v, from, env)?;
                let n = r.round() as i128;
                (n, (n as f64).total_cmp(&(r + 0.0)))
            }
            (Value::Decimal(d), _) => match d.round(0).ok().and_then(|n| Some((n, n.to_i128()?))) {
                Some((near, n)) => (n, near.cmp(d)),
                None => return Ok(if d.is_negative() { Place::Under } else { Place::Over }),
            },
            _ => (cast::to_i128(v, from, env)?, Ordering::Equal),
        };
        let (low, high) = to.int_range();
        let own = if to.unsigned { Value::UInt(n as u64) } else { Value::Int(n as i64) };
        return Ok(match c {
            _ if n < low as i128 => Place::Under,
            _ if n > high as i128 => Place::Over,
            Ordering::Equal => Place::At(own),
            c => Place::Beside(own, c.is_gt()),
        });
    }
    Ok(match to.kind {
        Kind::Float => {
            let r = cast::to_f64(v, from, env)?;
            let near = r as f32 as f64;
            match near.partial_cmp(&r) {
                _ if near.is_infinite() => if r < 0.0 { Place::Under } else { Place::Over },
                Some(Ordering::Equal) => Place::At(Value::Real(near)),
                c => Place::Beside(Value::Real(near), c == Some(Ordering::Greater)),
            }
        }
        Kind::Decimal => {
            let d = cast::to_decimal(v, from, env)?;
            let kept = d.round(to.scale).unwrap_or(d);
            // Beside a double it is compared as one.
            let c = if let Value::Real(r) = v { kept.to_f64().partial_cmp(r).unwrap_or(Ordering::Equal) } else { kept.cmp(&d) };
            match c {
                _ if !kept.fits(to.length, to.scale) => if d.is_negative() { Place::Under } else { Place::Over },
                Ordering::Equal => Place::At(Value::Decimal(kept)),
                c => Place::Beside(Value::Decimal(kept), c.is_gt()),
            }
        }
        // With all its digits, and with those the part has.
        Kind::DateTime | Kind::Timestamp | Kind::Date | Kind::Time if from.is_temporal() => {
            let kind = if to.kind == Kind::Time { Kind::Time } else { Kind::DateTime };
            let whole = cast::cast(v, from, &Type::temporal(kind, 6), env)?;
            let kept = cast::cast(&whole, &Type::temporal(kind, 6), &Type::temporal(kind, to.scale), env)?;
            let own = cast::cast(&whole, &Type::temporal(kind, 6), to, env)?;
            let c = match (&kept, &whole) {
                (Value::DateTime(a), Value::DateTime(b)) => a.cmp(b),
                (Value::Time(a), Value::Time(b)) => a.cmp(b),
                _ => Ordering::Equal,
            };
            match own {
                Value::Null => Place::Under,
                own if c.is_eq() => Place::At(own),
                own => Place::Beside(own, c.is_gt()),
            }
        }
        _ if to.is_string() => Place::At(Value::Bytes(cast::to_collation(v, from, to.collation, env)?)),
        Kind::Double => Place::At(Value::Real(cast::to_f64(v, from, env)?)),
        _ if from.kind == to.kind => Place::At(v.clone()),
        _ => match cast::cast(v, from, to, env)? {
            Value::Null => Place::Under,
            v => Place::At(v),
        },
    })
}

/// A clock that is put back goes through some local times twice: a bound of UTC is as far out as that can
/// be, and the condition stays.
fn apart(v: Value, is_low: bool, env: &Env) -> Value {
    const MOST: i64 = 3 * 3600 * 1_000_000;
    match (v, &env.zone) {
        (Value::Timestamp(t), Zone::Named(_)) => Value::Timestamp(if is_low { t - MOST } else { t + MOST }),
        (v, _) => v,
    }
}

/// The number a text of a row says, to look for: whether it says one is asked when a row is compared with it.
fn number_in(v: Value, ty: &Type, part: Option<&KeyPart>) -> Value {
    match (&v, part) {
        (Value::Bytes(b), Some(p)) if p.ty.is_numeric() && ty.is_string() && !ty.literal_bits && ty.charset().is_ascii_based() => {
            // (An integer has all its digits.)
            let exact = std::str::from_utf8(b).is_ok_and(|s| s.parse::<i128>().is_ok());
            let n = cast::parse_real(b).0;
            // (The key of `.5x` is 1: the row that has it isn't equal, but it is what refuses the text.)
            if exact { v } else { Value::Real(if p.ty.is_integer() { n.round() } else { n }) }
        }
        _ => v,
    }
}

/// Several values of a part are one double past its digits: a bound goes as far out as they can be, and the condition
/// stays (`same_order` in the planner).
fn spread(v: Value, from: &Type, to: &Type, is_low: bool) -> Value {
    match v {
        Value::Real(r) if from.is_real() && (to.kind == Kind::BigInt && r.abs() >= (1u64 << 53) as f64 || to.kind == Kind::Decimal && to.length > 15) => {
            Value::Real(if is_low { r.next_down() } else { r.next_up() })
        }
        v => v,
    }
}

/// The key of a range's equal parts; `None` when no entry can have it.
fn prefix(head: &[u8], parts: &[(usize, KeyPart)], values: &[Value], exprs: &[plan::Expr], null_safe: &[bool], env: &mut Env) -> Result<Option<Vec<u8>>> {
    let mut key = head.to_vec();
    for (n, ((v, x), (_, part))) in values.iter().zip(exprs).zip(parts).enumerate() {
        let v = match v.is_null() {
            true if null_safe.get(n) == Some(&true) => Value::Null,
            true => return Ok(None),
            false => match place(v, &x.ty, &part.ty, env)? {
                Place::At(v) => v,
                _ => return Ok(None),
            },
        };
        encode_key(&v, part, &mut key)?;
    }
    Ok(Some(key))
}

/// The entries under `prefix` whose next part, a text, begins with this one.
fn beginning(prefix: Vec<u8>, part: &KeyPart, text: &[u8]) -> kv_store::Span {
    let mut key = prefix;
    encode_beginning(text, part, &mut key);
    kv_store::Span::prefix(key)
}

/// The ranges of an index that an access reads when all it is asked for is constant; `None` when it isn't, or the table
/// is in partitions. For the planner, which wants to know how much there is.
pub fn constant_ranges(table: &Arc<crate::catalog::Table>, index: usize, access: &Access, env: &mut Env) -> Option<Vec<KeyRange>> {
    if table.partitioning.is_some() {
        return None;
    }
    let rows = Rows::new(table.clone()).ok()?;
    let e = &rows.indexes[index];
    let mut each = |list: &[plan::Expr]| list.iter().map(|x| crate::partitions::constant(x, env)).collect::<Option<Vec<Value>>>();
    let mut given: Vec<(&[plan::Expr], Vec<Value>, Option<&plan::KeyRange>)> = Vec::new();
    match access {
        Access::Points(points) => for p in points { given.push((p, each(p)?, None)) },
        Access::Ranges(list) => for r in list { given.push((&r.prefix, each(&r.prefix)?, Some(r))) },
        Access::Full | Access::Found(_) => return None,
    }
    let mut out = Vec::with_capacity(given.len());
    for (exprs, values, r) in given {
        let Some(k) = prefix(&e.span.start, &e.parts, &values, exprs, r.map_or(&[][..], |r| &r.null_safe), env).ok()? else { continue };
        let Some(r) = r else {
            out.push(kv_store::Span::prefix(k).into());
            continue;
        };
        let part = e.parts.get(r.prefix.len()).map(|(_, p)| p);
        if let (Some(like), Some(part)) = (&r.like, part) {
            let ExprKind::Call { function, args } = &like.kind else { return None };
            let mut its = vec![Value::Null];
            for a in &args[1..] {
                its.push(crate::partitions::constant(a, env)?);
            }
            if let Some(text) = function.0.begins(&its, env).ok()? {
                out.push(beginning(k, part, &text).into());
            }
            continue;
        }
        let mut bounds = [None, None];
        for (to, b) in bounds.iter_mut().zip([&r.low, &r.high]) {
            if let Bound::Included(x) | Bound::Excluded(x) = b {
                *to = Some((crate::partitions::constant(x, env)?, &x.ty, matches!(b, Bound::Included(_))));
            }
        }
        let [low, high] = bounds;
        out.extend(range(k, part, low, high, env).ok()?);
    }
    out.sort_by(|a, b| a.from.cmp(&b.from));
    out.dedup();
    Some(out)
}

/// The range of the entries that begin with `from`, for those that begin with `to`.
fn under(r: &KeyRange, from: &[u8], to: &[u8]) -> KeyRange {
    let side = |k: &Bytes| match k.strip_prefix(from) {
        Some(rest) => [to, rest].concat().into(),
        // The end of all of them.
        None => kv_store::Span::prefix(to.to_vec()).end,
    };
    KeyRange { from: side(&r.from), to: side(&r.to) }
}

/// A bound of a range: a value, its type, and whether it is in the range itself.
type Edge<'a> = Option<(Value, &'a Type, bool)>;

/// The bytes of one, and whether it is in the range; none where there's no bound.
type EdgeKey = Option<(Vec<u8>, bool)>;

/// The entries under `prefix` whose next part is within the bounds. NULL is in none.
fn range(prefix: Vec<u8>, part: Option<&KeyPart>, low: Edge<'_>, high: Edge<'_>, env: &mut Env) -> Result<Option<KeyRange>> {
    let all = kv_store::Span::prefix(prefix.clone());
    let Some(part) = part.filter(|_| low.is_some() || high.is_some()) else { return Ok(Some(all.into())) };
    // The bytes before every entry of a value, and those after them.
    let mut edge = |b: Edge<'_>, is_low: bool| -> Result<Option<EdgeKey>> {
        let Some((v, ty, included)) = b else { return Ok(Some(None)) };
        if v.is_null() {
            return Ok(None);
        }
        Ok(match place(&spread(v, ty, &part.ty, is_low), ty, &part.ty, env)? {
            Place::At(v) => {
                let v = if part.ty.kind == Kind::Timestamp { apart(v, is_low, env) } else { v };
                let mut k = prefix.clone();
                encode_key(&v, part, &mut k)?;
                Some(Some((k, included)))
            }
            // What is above the value begins with the next one, or after the one before.
            Place::Beside(v, above) => {
                let v = if part.ty.kind == Kind::Timestamp { apart(v, is_low, env) } else { v };
                let mut k = prefix.clone();
                encode_key(&v, part, &mut k)?;
                Some(Some((k, above == is_low)))
            }
            // Under all: no bound for a lower one, and nothing is left for an upper one.
            Place::Under if is_low => Some(None),
            Place::Over if !is_low => Some(None),
            _ => None,
        })
    };
    let (Some(low), Some(high)) = (edge(low, true)?, edge(high, false)?) else { return Ok(None) };
    // A descending part has its values the other way round, and its NULLs last.
    let (first, last) = if part.desc { (high, low) } else { (low, high) };
    let mut null = prefix.clone();
    encode_key(&Value::Null, part, &mut null)?;
    let after = |k: Vec<u8>| kv_store::Span::prefix(k).end;
    let from = match first {
        Some((k, true)) => k.into(),
        Some((k, false)) => after(k),
        None if part.desc => all.start.clone(),
        None => after(null.clone()),
    };
    let to = match last {
        Some((k, true)) => after(k),
        Some((k, false)) => k.into(),
        None if part.desc => null.into(),
        None => all.end.clone(),
    };
    Ok((from < to).then_some(KeyRange { from, to }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which of 1 to 5 and NULL an index of integers finds for the bounds.
    fn found(desc: bool, low: Option<(i64, bool)>, high: Option<(i64, bool)>) -> Vec<Value> {
        let part = KeyPart { ty: Type::new(Kind::TinyInt), prefix: None, desc };
        let big = Type::new(Kind::BigInt);
        let bound = |b: Option<(i64, bool)>| b.map(|(n, i)| (Value::Int(n), &big, i));
        let r = range(vec![16, 7], Some(&part), bound(low), bound(high), &mut Env::default()).unwrap();
        [Value::Null].into_iter().chain((1..=5).map(Value::Int)).filter(|v| {
            let mut k = vec![16, 7];
            encode_key(v, &part, &mut k).unwrap();
            // What follows the part in a key.
            k.extend_from_slice(b"more");
            r.as_ref().is_some_and(|r| r.from[..] <= k[..] && k[..] < r.to[..])
        }).collect()
    }

    #[test]
    fn ranges_find_their_values_and_never_null() {
        let ints = |r: std::ops::RangeInclusive<i64>| r.map(Value::Int).collect::<Vec<_>>();
        for desc in [false, true] {
            assert_eq!(found(desc, Some((2, true)), Some((4, false))), ints(2..=3));
            assert_eq!(found(desc, Some((2, false)), None), ints(3..=5));
            assert_eq!(found(desc, None, Some((2, true))), ints(1..=2));
            // Values a TINYINT hasn't got: all of them are under 300, and none is over it.
            assert_eq!(found(desc, None, Some((300, false))), ints(1..=5));
            assert_eq!(found(desc, Some((300, false)), None), vec![]);
            assert_eq!(found(desc, Some((4, false)), Some((4, false))), vec![]);
        }
    }
}
