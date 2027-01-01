//! Rows on disk: runs that are written once and read from the start, lists that begin in memory,
//! and runs by the hash of a key.
//!
//! ```text
//! run   row row row …       row   length u32 · values       value   tag · bytes
//! ```
//!
//! Only the process that wrote a file reads it, so the form is nobody else's.

use super::BATCH;
use super::work::{Budget, Charge, DiskCharge, leave_little};
use bytes::Bytes;
use mysql_types::json::{pack_datetime, unpack_datetime};
use mysql_types::{Decimal, Error, Json, Result, Row, Text, Time, Value};
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::FileExt;
use std::sync::Arc;

/// Bytes read and written at once.
pub const CHUNK: usize = 128 << 10;

/// The files a hash is split into.
pub const FAN: usize = 16;

/// The large ones of a run being written, and where in what is beside them each has its place: they aren't copied.
type Apart = Vec<(usize, Bytes)>;

fn put_large(v: &Value, out: &mut Vec<u8>, apart: &mut Apart) {
    let (tag, b): (u8, Bytes) = match v {
        Value::Bytes(b) if b.len() >= CHUNK => (8, b.clone().into()),
        Value::Json(j) if j.heap_size() >= CHUNK => {
            let mut b = Vec::new();
            j.encode(&mut b);
            (9, b.into())
        }
        v => return put(v, out),
    };
    out.push(tag);
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    apart.push((out.len(), b));
}

fn put(v: &Value, out: &mut Vec<u8>) {
    let mut sized = |tag: u8, b: &[u8]| {
        out.push(tag);
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
    };
    match v {
        Value::Null => out.push(0),
        Value::Int(n) => {
            out.push(1);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Value::UInt(n) => {
            out.push(2);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Value::Real(r) => {
            out.push(3);
            out.extend_from_slice(&r.to_bits().to_le_bytes());
        }
        // Its text has its scale.
        Value::Decimal(d) => sized(4, d.to_string().as_bytes()),
        Value::DateTime(d) => {
            out.push(5);
            out.extend_from_slice(&pack_datetime(d).to_le_bytes());
        }
        Value::Timestamp(t) => {
            out.push(6);
            out.extend_from_slice(&t.to_le_bytes());
        }
        Value::Time(t) => {
            out.push(7);
            out.extend_from_slice(&t.0.to_le_bytes());
        }
        Value::Bytes(b) => sized(8, b),
        Value::Json(j) => {
            let mut b = Vec::new();
            j.encode(&mut b);
            sized(9, &b);
        }
    }
}

/// `whole`: a row that `b` is of, when it is large: a large value is a part of it then, and not a copy.
fn take(b: &mut &[u8], whole: Option<&Bytes>) -> Option<Value> {
    fn cut<'b>(b: &mut &'b [u8], n: usize) -> Option<&'b [u8]> {
        let (a, rest) = b.split_at_checked(n)?;
        *b = rest;
        Some(a)
    }
    let tag = cut(b, 1)?[0];
    if tag == 0 {
        return Some(Value::Null);
    }
    if matches!(tag, 4 | 8 | 9) {
        let n = u32::from_le_bytes(cut(b, 4)?.try_into().ok()?) as usize;
        let x = cut(b, n)?;
        return Some(match tag {
            4 => Value::Decimal(Decimal::parse(x)?.0),
            8 => match whole {
                Some(w) => Value::Bytes(Text::part_of(w, w.slice_ref(x))),
                _ => Value::bytes(x.to_vec()),
            },
            _ => Value::Json(Arc::new(Json::decode(x)?.try_into().ok()?)),
        });
    }
    let x: [u8; 8] = cut(b, 8)?.try_into().ok()?;
    Some(match tag {
        1 => Value::Int(i64::from_le_bytes(x)),
        2 => Value::UInt(u64::from_le_bytes(x)),
        3 => Value::Real(f64::from_bits(u64::from_le_bytes(x))),
        5 => Value::DateTime(unpack_datetime(u64::from_le_bytes(x))),
        6 => Value::Timestamp(i64::from_le_bytes(x)),
        7 => Value::Time(Time(i64::from_le_bytes(x))),
        _ => return None,
    })
}

pub(super) fn failed(e: impl std::fmt::Display) -> Error {
    Error::new(3, format!("Error writing or reading temporary rows: {e}"))
}

/// File work, away from the threads that serve connections.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(failed)?.map_err(failed)
}

/// A run being written.
pub struct Writer {
    file: Arc<File>,
    disk: DiskCharge,
    buffer: Vec<u8>,
    written: u64,
}

impl Writer {
    pub async fn new(budget: &Arc<Budget>) -> Result<Writer> {
        let dir = budget.work.options.dir.clone();
        let file = blocking(move || tempfile::tempfile_in(dir)).await?;
        Ok(Writer { file: Arc::new(file), disk: DiskCharge::new(budget), buffer: Vec::new(), written: 0 })
    }

    /// A row in parts, one after the other.
    pub async fn push(&mut self, parts: &[&[Value]]) -> Result<()> {
        let (from, mut apart) = (self.buffer.len(), Apart::new());
        // A large document is made once more, for the file.
        let large = |v: &&Value| matches!(v, Value::Json(j) if j.heap_size() >= CHUNK);
        let made: usize = parts.iter().copied().flatten().filter(large).map(Value::heap_size).sum();
        let mut held = Charge::new(&self.disk.budget);
        if made > 0 {
            held.add(made)?;
        }
        self.buffer.extend_from_slice(&[0; 4]);
        parts.iter().copied().flatten().for_each(|v| put_large(v, &mut self.buffer, &mut apart));
        let n = self.buffer.len() - from - 4 + apart.iter().map(|a| a.1.len()).sum::<usize>();
        let n = u32::try_from(n).map_err(|_| failed("a row of 4 GB"))?;
        self.buffer[from..from + 4].copy_from_slice(&n.to_le_bytes());
        if self.buffer.len() >= CHUNK || !apart.is_empty() { self.flush(apart).await } else { Ok(()) }
    }

    async fn flush(&mut self, apart: Apart) -> Result<()> {
        let bytes = std::mem::take(&mut self.buffer);
        let n = (bytes.len() + apart.iter().map(|a| a.1.len()).sum::<usize>()) as u64;
        self.disk.add(n)?;
        let (file, mut at) = (self.file.clone(), self.written);
        self.written += n;
        self.buffer = blocking(move || {
            let mut write = |b: &[u8]| file.write_all_at(b, at).inspect(|()| at += b.len() as u64);
            let mut from = 0;
            for (to, large) in apart {
                write(&bytes[from..to])?;
                write(&large)?;
                from = to;
            }
            write(&bytes[from..])?;
            let mut empty = bytes;
            empty.clear();
            Ok(empty)
        }).await?;
        Ok(())
    }

    pub async fn finish(mut self) -> Result<Run> {
        self.flush(Apart::new()).await?;
        Ok(Run(Arc::new(Written { file: self.file, len: self.written, disk: self.disk })))
    }
}

struct Written {
    file: Arc<File>,
    len: u64,
    disk: DiskCharge,
}

/// Rows on disk, until nobody has them any more.
#[derive(Clone)]
pub struct Run(Arc<Written>);

impl Run {
    pub fn read(&self) -> RunReader {
        RunReader { run: self.clone(), at: 0, buffer: Vec::new(), used: 0, held: None }
    }
}

pub struct RunReader {
    run: Run,
    at: u64,
    buffer: Vec<u8>,
    used: usize,
    /// The large rows it gave last.
    held: Option<Charge>,
}

impl RunReader {
    /// What counts the row it gave last, if that is large: whoever keeps the row longer keeps this too.
    pub fn handed(&mut self) -> Option<Charge> {
        self.held.take()
    }

    /// The next row; `None` at the end. Whoever asks for it has done with the one before.
    pub async fn next(&mut self) -> Result<Option<Row>> {
        self.held = None;
        self.another().await
    }

    /// The next beside those before.
    async fn another(&mut self) -> Result<Option<Row>> {
        if self.buffer.len() - self.used < 4 && !self.fill(4).await? {
            return Ok(None);
        }
        let head: [u8; 4] = self.buffer[self.used..self.used + 4].try_into().expect("four bytes");
        let n = u32::from_le_bytes(head) as usize + 4;
        if n > CHUNK {
            return self.large(n).await.map(Some);
        }
        if self.buffer.len() - self.used < n && !self.fill(n).await? {
            return Err(failed("a row is cut off"));
        }
        let mut b = &self.buffer[self.used + 4..self.used + n];
        let mut row = Vec::new();
        while !b.is_empty() {
            row.push(take(&mut b, None).ok_or_else(|| failed("a value can't be read"))?);
        }
        self.used += n;
        Ok(Some(row))
    }

    /// The next row, of `n` bytes: they are its large values' then.
    async fn large(&mut self, n: usize) -> Result<Row> {
        let here = n.min(self.buffer.len() - self.used);
        let more = n - here;
        if more as u64 > self.run.0.len - self.at {
            return Err(failed("a row is cut off"));
        }
        self.held.get_or_insert_with(|| Charge::new(&self.run.0.disk.budget)).add(n)?;
        let mut whole = Vec::with_capacity(n);
        whole.extend_from_slice(&self.buffer[self.used..self.used + here]);
        self.used += here;
        let (file, at) = (self.run.0.file.clone(), self.at);
        self.at += more as u64;
        let whole: Bytes = blocking(move || {
            whole.resize(n, 0);
            file.read_exact_at(&mut whole[here..], at)?;
            Ok(whole)
        }).await?.into();
        let mut b = &whole[4..];
        let mut row = Vec::new();
        while !b.is_empty() {
            row.push(take(&mut b, Some(&whole)).ok_or_else(|| failed("a value can't be read"))?);
        }
        leave_little(&mut row);
        Ok(row)
    }

    /// Have `need` bytes at hand. False when the file ends before.
    async fn fill(&mut self, need: usize) -> Result<bool> {
        self.buffer.drain(..self.used);
        self.used = 0;
        let more = (need - self.buffer.len()).max(CHUNK).min((self.run.0.len - self.at) as usize);
        if self.buffer.len() + more < need {
            return Ok(false);
        }
        let (file, at, mut buffer) = (self.run.0.file.clone(), self.at, std::mem::take(&mut self.buffer));
        self.at += more as u64;
        self.buffer = blocking(move || {
            let from = buffer.len();
            buffer.resize(from + more, 0);
            file.read_exact_at(&mut buffer[from..], at)?;
            Ok(buffer)
        }).await?;
        Ok(true)
    }
}

/// Rows kept to be gone through again, in the order they came.
pub struct List {
    rows: Vec<Row>,
    /// Those on disk too.
    count: usize,
    charge: Charge,
    file: Option<Writer>,
}

impl List {
    pub fn new(budget: &Arc<Budget>) -> List {
        List { rows: Vec::new(), count: 0, charge: Charge::new(budget), file: None }
    }

    pub async fn push(&mut self, mut row: Row) -> Result<()> {
        self.charge.keep(&mut row)?;
        self.rows.push(row);
        self.count += 1;
        if self.charge.is_full() {
            if self.file.is_none() {
                self.file = Some(Writer::new(&self.charge.budget).await?);
            }
            let file = self.file.as_mut().expect("just made");
            for r in self.rows.drain(..) {
                file.push(&[&r]).await?;
            }
            self.charge.clear();
        }
        Ok(())
    }

    pub async fn finish(self) -> Result<Arc<Kept>> {
        let run = match self.file {
            Some(f) => Some(f.finish().await?),
            None => None,
        };
        Ok(Arc::new(Kept { run, rows: self.rows, count: self.count, charge: Some(self.charge) }))
    }
}

/// So many rows are let go of by turns with others.
const MANY: usize = 8 << 10;

/// A finished [`List`]: first what is on disk, then what stayed in memory.
pub struct Kept {
    run: Option<Run>,
    rows: Vec<Row>,
    count: usize,
    charge: Option<Charge>,
}

impl Kept {
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn len(&self) -> usize {
        self.count
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if self.rows.len() >= MANY && let Some(charge) = &mut self.charge {
            let mut rows = std::mem::take(&mut self.rows);
            charge.stays(std::iter::from_fn(move || (!rows.is_empty()).then(|| rows.truncate(rows.len().saturating_sub(super::BATCH)))));
        }
    }
}

/// Few rows, or such as are counted elsewhere.
impl From<Vec<Row>> for Kept {
    fn from(rows: Vec<Row>) -> Kept {
        Kept { run: None, count: rows.len(), rows, charge: None }
    }
}

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} rows", self.count)
    }
}

impl PartialEq for Kept {
    fn eq(&self, o: &Kept) -> bool {
        std::ptr::eq(self, o)
    }
}

/// Goes through a list. There may be several at once.
pub struct Reader {
    kept: Arc<Kept>,
    run: Option<RunReader>,
    at: usize,
}

impl Reader {
    pub fn new(kept: Arc<Kept>) -> Reader {
        Reader { run: kept.run.as_ref().map(Run::read), kept, at: 0 }
    }

    pub async fn next(&mut self) -> Result<Option<Row>> {
        self.run.iter_mut().for_each(|r| r.held = None);
        self.another().await
    }

    /// The same beside those it gave before.
    async fn another(&mut self) -> Result<Option<Row>> {
        if let Some(run) = &mut self.run {
            if let Some(row) = run.another().await? {
                return Ok(Some(row));
            }
            self.run = None;
        }
        let at = self.at;
        self.at += 1;
        // (Once nobody else can go through the list its rows are given away.)
        Ok(match Arc::get_mut(&mut self.kept) {
            Some(kept) => kept.rows.get_mut(at).map(std::mem::take),
            None => self.kept.rows.get(at).cloned(),
        })
    }

    /// Some rows, at least one; `None` at the end.
    pub async fn batch(&mut self) -> Result<Option<Vec<Row>>> {
        let mut out = Vec::new();
        let mut bytes = 0;
        self.run.iter_mut().for_each(|r| r.held = None);
        while out.len() < BATCH && bytes < super::BATCH_BYTES {
            let Some(row) = self.another().await? else { break };
            bytes += super::work::passing(&row);
            out.push(row);
        }
        Ok((!out.is_empty()).then_some(out))
    }
}

/// Runs by the hash of a key: rows of one key are in one run, and each run is a [`FAN`]th.
pub struct Parts {
    budget: Arc<Budget>,
    /// How often they were split already: each time by another hash.
    level: u32,
    files: Vec<Option<Writer>>,
}

impl Parts {
    pub fn new(budget: &Arc<Budget>, level: u32) -> Parts {
        Parts { budget: budget.clone(), level, files: (0..FAN).map(|_| None).collect() }
    }

    pub async fn push(&mut self, key: &[u8], parts: &[&[Value]]) -> Result<()> {
        let mut h = std::hash::DefaultHasher::new();
        (self.level, key).hash(&mut h);
        let file = &mut self.files[h.finish() as usize % FAN];
        if file.is_none() {
            *file = Some(Writer::new(&self.budget).await?);
        }
        file.as_mut().expect("just made").push(parts).await
    }

    pub async fn finish(self) -> Result<Vec<Option<Run>>> {
        let mut out = Vec::with_capacity(FAN);
        for f in self.files {
            out.push(match f {
                Some(f) => Some(f.finish().await?),
                None => None,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::work::{Work, WorkOptions};
    use super::*;
    use mysql_types::DateTime;

    #[tokio::test]
    async fn rows_come_back_from_disk_as_they_went_and_leave_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let work = Work::new(WorkOptions { statement_memory: 4 << 10, ..WorkOptions::new(dir.path()) }).unwrap();
        let row = |n: i64| -> Row {
            vec![
                Value::Null, Value::Int(-n), Value::UInt(u64::MAX), Value::Real(-0.5), Value::Decimal(Decimal::parse(b"-12.340").unwrap().0),
                Value::DateTime(DateTime::date(2024, 2, 29)), Value::Timestamp(n), Value::Time(Time(-1)), Value::str("text"),
                // Now and then one larger than what is read at once, and one that is as large by several values.
                Value::bytes(vec![7; if n % 50 == 3 { 200_000 } else { 0 }]), Value::Json(Arc::new(Json::Array(vec![Json::Int(n), Json::Null]).try_into().unwrap())),
                Value::str(&"a".repeat(if n % 50 > 47 { 70_000 } else { 1 })), Value::str(&"b".repeat(if n % 50 > 47 { 140_000 } else { 2 })), Value::Int(n),
            ]
        };
        {
            let mut list = List::new(&Budget::new(work.clone(), None));
            for n in 0..120 {
                list.push(row(n)).await.unwrap();
            }
            let kept = list.finish().await.unwrap();
            assert!(work.used().1 > 400_000);
            for _ in 0..2 {
                let mut r = Reader::new(kept.clone());
                for n in 0..120 {
                    assert_eq!(r.next().await.unwrap(), Some(row(n)));
                }
                assert_eq!(r.next().await.unwrap(), None);
            }
        }
        assert_eq!(work.used(), (0, 0));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
