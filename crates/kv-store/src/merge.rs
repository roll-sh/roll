//! Reading several sorted sources as one: a [`Head`] in each, and [`Merge`] over them.
//!
//! A head holds a chunk of rows at a time (a block, or a batch from memory), and a key's versions
//! are always in one chunk. So stepping is plain code, and only getting the next chunk waits
//! ([`Merge::fill`]).

use crate::codec::Value;
use crate::mem::{Mem, Row};
use crate::table::{Block, Index, Table, partition};
use anyhow::Result;
use bytes::Bytes;
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

/// Versions of a transaction's own changes: this and the change's number. Everybody who has such a
/// source sees all of it.
pub const OWN: u64 = 1 << 62;
/// The snapshot that sees every commit.
pub const NEWEST: u64 = OWN - 1;
/// The version of an entry that was undone.
const UNDONE: u64 = u64::MAX;

fn sees(snapshot: u64, version: u64) -> bool {
    version <= snapshot || (version >= OWN && version != UNDONE)
}

/// Sorted tables that don't overlap.
pub type Run = Arc<Vec<Arc<Table>>>;

/// A dropped range: rows in it older than `version` are gone for those who see that commit.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dropped {
    #[serde(with = "crate::codec::b64")]
    pub from: Bytes,
    #[serde(with = "crate::codec::b64")]
    pub to: Bytes,
    pub version: u64,
}

pub fn hidden(drops: &[Dropped], key: &[u8], version: u64, snapshot: u64) -> bool {
    drops.iter().any(|d| version < d.version && d.version <= snapshot && d.from <= key && key < &d.to[..])
}

/// Gives the next rows of a range (from, to, backward, about how many).
type Fetch = Box<dyn Fn(&Bytes, &Bytes, bool, usize) -> Vec<Row> + Send + Sync>;

pub enum Head {
    Rows(RowsHead),
    Run(RunHead),
}

pub struct RowsHead {
    fetch: Fetch,
    from: Bytes,
    to: Bytes,
    backward: bool,
    batch: usize,
    rows: Vec<Row>,
    at: usize,
    done: bool,
}

pub struct RunHead {
    run: Run,
    from: Bytes,
    to: Bytes,
    backward: bool,
    /// The tables not opened yet.
    tables: Range<usize>,
    table: Option<(Arc<Table>, Arc<Index>)>,
    /// The blocks of `table` not read yet.
    blocks: Range<usize>,
    ahead: VecDeque<Arc<Block>>,
    block: Option<Arc<Block>>,
    /// The rows of `block` not passed yet.
    rows: Range<usize>,
    /// Blocks to read at once when one isn't in memory.
    window: usize,
    /// It grows to so much.
    most: usize,
    keep: bool,
    /// Of a transaction's own: versions are its changes' numbers. The numbers undone since.
    own: Option<Arc<Vec<(u64, u64)>>>,
}

const MAX_WINDOW: usize = 128;

impl Head {
    pub fn rows(fetch: Fetch, from: &Bytes, to: &Bytes, backward: bool, batch: usize) -> Self {
        Head::Rows(RowsHead { fetch, from: from.clone(), to: to.clone(), backward, batch, rows: Vec::new(), at: 0, done: false })
    }

    pub fn mem(mem: Arc<Mem>, from: &Bytes, to: &Bytes, backward: bool, batch: usize) -> Self {
        Self::rows(Box::new(move |f, t, b, n| mem.batch(f, t, b, n)), from, to, backward, batch)
    }

    /// `window`: how many blocks to read first; it doubles from there.
    pub fn run(run: Run, from: &Bytes, to: &Bytes, backward: bool, window: usize) -> Self {
        let lo = partition(run.len(), |i| run[i].meta.last < *from);
        let hi = partition(run.len(), |i| run[i].meta.first < *to).max(lo);
        Head::Run(RunHead {
            run,
            from: from.clone(),
            to: to.clone(),
            backward,
            tables: lo..hi,
            table: None,
            blocks: 0..0,
            ahead: VecDeque::new(),
            block: None,
            rows: 0..0,
            window: window.clamp(1, MAX_WINDOW),
            most: MAX_WINDOW,
            keep: true,
            own: None,
        })
    }

    /// Everything of it is read once, `window` blocks at a time, and none of it stays in the cache.
    pub fn for_all_of_it(mut self, window: usize) -> Self {
        if let Head::Run(r) = &mut self {
            (r.window, r.most, r.keep) = (window, window, false);
        }
        self
    }

    /// A run a transaction spilled, without the changes numbered in `undone`.
    pub fn own_run(run: Run, undone: Arc<Vec<(u64, u64)>>, from: &Bytes, to: &Bytes, backward: bool, window: usize) -> Self {
        let mut h = Self::run(run, from, to, backward, window);
        if let Head::Run(r) = &mut h {
            r.own = Some(undone);
        }
        h
    }

    /// All of a memtable that doesn't change any more.
    pub fn whole_mem(mem: &Arc<Mem>) -> Self {
        let to = mem.last_key().map_or_else(Bytes::new, |k| crate::after(&k));
        Self::mem(mem.clone(), &Bytes::new(), &to, false, 1024)
    }

    /// For compaction: leaves the cache alone, and reads `window` blocks at a time.
    pub fn whole_run(run: Run, window: usize) -> Self {
        let from = run.first().map_or_else(Bytes::new, |t| t.meta.first.clone());
        let to = run.last().map_or_else(Bytes::new, |t| crate::after(&t.meta.last));
        Self::run(run, &from, &to, false, window).for_all_of_it(window)
    }

    /// It has no row at hand, and may have more.
    fn wants(&self) -> bool {
        match self {
            Head::Rows(h) => h.at >= h.rows.len() && !h.done,
            Head::Run(h) => h.rows.is_empty() && !(h.blocks.is_empty() && h.tables.is_empty()),
        }
    }

    fn key(&self) -> Option<&[u8]> {
        match self {
            Head::Rows(h) => h.rows.get(h.at).map(|r| &r.0[..]),
            Head::Run(h) => Some(h.block.as_ref()?.key(h.row()?)),
        }
    }

    fn version(&self) -> u64 {
        match self {
            Head::Rows(h) => h.rows[h.at].1,
            Head::Run(h) => {
                let (Some(b), Some(i), Some((t, _))) = (&h.block, h.row(), &h.table) else { return UNDONE };
                let v = t.meta.version.unwrap_or(b.entries[i].version);
                match &h.own {
                    None => v,
                    Some(undone) if undone.iter().any(|(a, b)| *a <= v && v <= *b) => UNDONE,
                    Some(_) => OWN + v,
                }
            }
        }
    }

    fn value(&self) -> Result<Value> {
        match self {
            Head::Rows(h) => Ok(h.rows[h.at].2.clone()),
            Head::Run(h) => match (&h.block, h.row()) {
                (Some(b), Some(i)) => b.value(i),
                _ => Ok(Value::Delete),
            },
        }
    }

    fn step(&mut self) {
        match self {
            Head::Rows(h) => h.at += 1,
            Head::Run(h) if h.backward => h.rows.end -= 1,
            Head::Run(h) => h.rows.start += 1,
        }
    }

    async fn fill(&mut self) -> Result<()> {
        match self {
            Head::Rows(h) => {
                h.rows = (h.fetch)(&h.from, &h.to, h.backward, h.batch);
                h.at = 0;
                h.batch = (h.batch * 2).min(1024);
                match h.rows.last() {
                    None => h.done = true,
                    Some(l) if h.backward => h.to = l.0.clone(),
                    Some(l) => h.from = crate::after(&l.0),
                }
                Ok(())
            }
            Head::Run(h) => h.fill().await,
        }
    }
}

impl RunHead {
    fn row(&self) -> Option<usize> {
        (!self.rows.is_empty()).then(|| if self.backward { self.rows.end - 1 } else { self.rows.start })
    }

    async fn fill(&mut self) -> Result<()> {
        while self.rows.is_empty() {
            if self.blocks.is_empty() {
                self.block = None;
                self.ahead.clear();
                if self.tables.is_empty() {
                    return Ok(());
                }
                let t = self.run[if self.backward { self.tables.end - 1 } else { self.tables.start }].clone();
                let index = t.index().await?;
                let from = index.block_of(&self.from).unwrap_or(index.blocks.len());
                let to = index.block_of(&self.to).map_or(index.blocks.len(), |i| i + 1);
                // Only now: a cursor that was dropped while it waited goes on where it was.
                if self.backward { self.tables.end -= 1 } else { self.tables.start += 1 }
                self.table = Some((t, index));
                self.blocks = from..to.max(from);
                continue;
            }
            let (table, index) = self.table.as_ref().expect("blocks are of a table");
            let i = if self.backward { self.blocks.end - 1 } else { self.blocks.start };
            let block = match self.ahead.pop_front() {
                Some(b) => b,
                None => match table.block_cached(index, i) {
                    Some(b) => b,
                    None if self.window == 1 && self.keep => {
                        let b = table.block(index, i).await?;
                        self.window = 2;
                        b
                    }
                    None => {
                        let (from, to) = if self.backward {
                            ((i + 1).saturating_sub(self.window).max(self.blocks.start), i + 1)
                        } else {
                            (i, (i + self.window).min(self.blocks.end))
                        };
                        // A long scan doesn't push out what others use.
                        let mut got = table.blocks(index, from, to, self.keep && self.window <= 16).await?;
                        if self.backward {
                            got.reverse();
                        }
                        self.window = (self.window * 2).min(self.most);
                        self.ahead = got.into();
                        self.ahead.pop_front().expect("at least one was asked for")
                    }
                },
            };
            if self.backward { self.blocks.end -= 1 } else { self.blocks.start += 1 }
            let lo = block.lower_bound(&self.from);
            self.rows = lo..block.lower_bound(&self.to).max(lo);
            self.block = Some(block);
        }
        Ok(())
    }
}

pub enum Step {
    /// The key was added to `keys`; this is its value.
    Row(Value),
    /// A key nobody at this snapshot sees.
    Nothing,
    /// [`Merge::fill`] first.
    Fill,
    End,
}

pub struct Merge {
    heads: Vec<Head>,
    backward: bool,
    fills: u32,
}

impl Merge {
    pub fn new(heads: Vec<Head>, backward: bool) -> Self {
        Self { heads, backward, fills: 0 }
    }

    /// Put other heads in the place of those from the `first` on.
    pub fn replace(&mut self, first: usize, heads: Vec<Head>) {
        self.heads.truncate(first);
        self.heads.extend(heads);
    }

    pub async fn fill(&mut self) -> Result<()> {
        // With everything in memory nothing else here lets others run, and there may be many rows
        // nobody can see.
        self.fills += 1;
        if self.fills.is_multiple_of(16) {
            tokio::task::yield_now().await;
        }
        let mut wanting: Vec<&mut Head> = self.heads.iter_mut().filter(|h| h.wants()).collect();
        match wanting.len() {
            0 => Ok(()),
            1 => wanting[0].fill().await,
            _ => futures::future::try_join_all(wanting.into_iter().map(|h| h.fill())).await.map(drop),
        }
    }

    /// The head with the next key. `Err`: some head has to be filled first.
    fn least(&self) -> Result<Option<usize>, ()> {
        let mut least: Option<(usize, &[u8])> = None;
        for (i, h) in self.heads.iter().enumerate() {
            match h.key() {
                Some(k) if least.is_none_or(|(_, l)| if self.backward { k > l } else { k < l }) => least = Some((i, k)),
                Some(_) => {}
                None if h.wants() => return Err(()),
                None => {}
            }
        }
        Ok(least.map(|l| l.0))
    }

    /// Pass the next key, all its versions; `see` is given each.
    fn pass(&mut self, keys: &mut Vec<u8>, mut see: impl FnMut(&Head, &[u8])) -> Step {
        let i = match self.least() {
            Err(()) => return Step::Fill,
            Ok(None) => return Step::End,
            Ok(Some(i)) => i,
        };
        let from = keys.len();
        keys.extend_from_slice(self.heads[i].key().expect("it has the least key"));
        let key = &keys[from..];
        for h in &mut self.heads {
            while h.key() == Some(key) {
                see(h, key);
                h.step();
            }
        }
        Step::Nothing
    }

    /// The next key, with its newest value at `snapshot`.
    pub fn next(&mut self, snapshot: u64, drops: &[Dropped], keys: &mut Vec<u8>) -> Result<Step> {
        let from = keys.len();
        let mut best: Option<(u64, Result<Value>)> = None;
        let step = self.pass(keys, |h, _| {
            let v = h.version();
            if sees(snapshot, v) && best.as_ref().is_none_or(|b| v > b.0) {
                best = Some((v, h.value()));
            }
        });
        let Step::Nothing = step else { return Ok(step) };
        if let Some((v, value)) = best {
            let value = value?;
            if value != Value::Delete && (drops.is_empty() || !hidden(drops, &keys[from..], v, snapshot)) {
                return Ok(Step::Row(value));
            }
        }
        keys.truncate(from);
        Ok(Step::Nothing)
    }

    /// The next key with all its versions, newest first. False at the end.
    pub async fn next_all(&mut self, key: &mut Vec<u8>, versions: &mut Vec<(u64, Value)>) -> Result<bool> {
        loop {
            key.clear();
            versions.clear();
            let mut failed = None;
            match self.pass(key, |h, _| match h.value() {
                Ok(_) if h.version() == UNDONE => {}
                Ok(v) => versions.push((h.version(), v)),
                Err(e) => failed = Some(e),
            }) {
                Step::Fill => self.fill().await?,
                Step::End => return Ok(false),
                _ => {
                    if let Some(e) = failed {
                        return Err(e);
                    }
                    versions.sort_unstable_by_key(|v| std::cmp::Reverse(v.0));
                    return Ok(true);
                }
            }
        }
    }
}
