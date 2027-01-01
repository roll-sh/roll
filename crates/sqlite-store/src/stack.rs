//! What a database's pages are made of at a moment, the newest first: commits still in memory and
//! layers (the `runs`), over the `parts`, layers that divide the pages among them. A read at a version asks
//! from the top until something answers.
//!
//! A stack never changes; a merge makes another. Only its newest [`Mem`] grows, and a reader sees the
//! entries up to its own version there. So readers keep what they need by holding the stack.

use crate::frame::{Change, Frame};
use crate::layer::{Layer, Meta};
use crate::{Error, Result, Version};
use tenant_log::Newer;
use bytes::Bytes;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone)]
pub(crate) enum Run {
    Mem(Arc<Mem>),
    Layer(Arc<Layer>),
}

#[derive(Clone, Default)]
pub(crate) struct Stack {
    pub runs: Vec<Run>,
    /// By page; none covers a page of another.
    pub parts: Vec<Arc<Layer>>,
    /// The version the parts are of, and the database's size in pages there.
    pub base: Version,
    pub base_count: u32,
}

/// Commits that are only in the log.
#[derive(Default)]
pub(crate) struct Mem(RwLock<Commits>);

#[derive(Default)]
struct Commits {
    pages: HashMap<u32, Vec<(Version, Change)>>,
    /// Commits that made the database shorter, and its size after them.
    shrinks: Vec<(Version, u32)>,
    size: MemSize,
}

/// How much is in a [`Mem`], and the last commit in it.
#[derive(Clone, Copy, Default)]
pub(crate) struct MemSize {
    pub commits: u64,
    pub bytes: usize,
    pub last: Version,
    pub count: u32,
}

/// Where a page is.
pub(crate) enum Found {
    /// Nobody wrote it (or not since the database was shorter).
    Zero,
    Image(Bytes),
    In { layer: Arc<Layer>, block: u32, slot: usize },
    /// This layer's index must be read first.
    Unknown(Arc<Layer>),
}

impl Mem {
    pub fn size(&self) -> MemSize {
        self.0.read().size
    }

    /// What it takes to keep these.
    pub fn takes(pages: &[(u32, Change)]) -> usize {
        pages.iter().map(|(_, Change::Full(b) | Change::Delta(b))| b.len() + 64).sum()
    }

    /// `was`: the database's size before the commit. `pages` are at most `count`.
    pub fn commit(&self, version: Version, was: u32, count: u32, pages: Vec<(u32, Change)>) {
        let m = &mut *self.0.write();
        m.size.bytes += Self::takes(&pages);
        for (page, change) in pages {
            m.pages.entry(page).or_default().push((version, change));
        }
        if count < was {
            m.shrinks.push((version, count));
        }
        m.size.commits += 1;
        (m.size.last, m.size.count) = (version, count);
    }

    /// The pages it has something of, unordered.
    pub fn pages(&self) -> Vec<u32> {
        self.0.read().pages.keys().copied().collect()
    }

    /// The smallest the database was here if it shrank.
    pub fn floor(&self) -> u32 {
        self.0.read().shrinks.iter().map(|s| s.1).min().unwrap_or(u32::MAX)
    }

    /// What it knows of the page at version `at`. `None`: ask below, and lay `deltas` (newest
    /// first) over the answer.
    fn find(&self, page: u32, at: Version, deltas: &mut Vec<Bytes>) -> Option<Found> {
        let m = self.0.read();
        let changes = m.pages.get(&page).map_or(&[][..], Vec::as_slice);
        let changes = &changes[..changes.partition_point(|c| c.0 <= at)];
        let since = changes.last().map_or(0, |c| c.0);
        // A page the database grew over again is written whole, so no delta reaches back over this.
        if m.shrinks.iter().any(|(v, count)| *v > since && *v <= at && *count < page) {
            return Some(Found::Zero);
        }
        for (_, change) in changes.iter().rev() {
            match change {
                Change::Full(image) => return Some(Found::Image(image.clone())),
                Change::Delta(d) => deltas.push(d.clone()),
            }
        }
        None
    }

    fn changed_since(&self, page: u32, at: Version) -> bool {
        let m = self.0.read();
        m.size.last > at
            && (m.pages.get(&page).and_then(|c| c.last()).is_some_and(|c| c.0 > at) || m.shrinks.iter().any(|(v, count)| *v > at && *count < page))
    }
}

impl Run {
    pub fn mem(&self) -> Option<&Arc<Mem>> {
        match self {
            Run::Mem(m) => Some(m),
            Run::Layer(_) => None,
        }
    }

    pub fn layer(&self) -> Option<&Arc<Layer>> {
        match self {
            Run::Layer(l) => Some(l),
            Run::Mem(_) => None,
        }
    }

    pub fn is(&self, other: &Run) -> bool {
        match (self, other) {
            (Run::Mem(a), Run::Mem(b)) => Arc::ptr_eq(a, b),
            (Run::Layer(a), Run::Layer(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Stack {
    /// Where `page` is at version `at`; `deltas` (newest first) go over it.
    pub fn find(&self, page: u32, at: Version, deltas: &mut Vec<Bytes>) -> Found {
        for run in &self.runs {
            match run {
                Run::Mem(m) => {
                    if let Some(found) = m.find(page, at, deltas) {
                        return found;
                    }
                }
                // A big commit that this reader doesn't see yet.
                Run::Layer(l) if l.meta.to > at => {}
                Run::Layer(l) if page > l.meta.ceil => return Found::Zero,
                Run::Layer(l) => {
                    if let Some(found) = find_in(l, page) {
                        return found;
                    }
                    if page > l.meta.floor {
                        return Found::Zero;
                    }
                }
            }
        }
        self.part(page).and_then(|l| find_in(l, page)).unwrap_or(Found::Zero)
    }

    /// Put a commit's own layers (the newest first) on top.
    pub fn commit(&mut self, layers: &[Arc<Layer>], version: Version, was: u32, count: u32) {
        let runs = layers.iter().enumerate().map(|(i, l)| {
            // What the shorter database lost is below all of the commit.
            let floor = if i + 1 == layers.len() && count < was { count } else { u32::MAX };
            Run::Layer(l.committed(version, count, floor))
        });
        self.runs.splice(0..0, runs.collect::<Vec<_>>());
    }

    fn part(&self, page: u32) -> Option<&Arc<Layer>> {
        self.parts.get(self.parts.partition_point(|l| l.meta.hi < page))
    }

    /// Whether the page's image at version `at` is still its newest. May say no without need.
    pub fn is_newest(&self, page: u32, at: Version) -> bool {
        for run in &self.runs {
            match run {
                Run::Mem(m) => {
                    if m.changed_since(page, at) {
                        return false;
                    }
                }
                Run::Layer(l) => return l.meta.to <= at,
            }
        }
        self.base <= at
    }

    pub fn layers(&self) -> impl Iterator<Item = &Arc<Layer>> {
        self.runs.iter().filter_map(Run::layer).chain(&self.parts)
    }

    /// Bytes of commits that are only in memory and the log.
    pub fn in_memory(&self) -> usize {
        self.runs.iter().filter_map(Run::mem).map(|m| m.size().bytes).sum()
    }

    /// What of it object storage has without the log: all from the bottom up to the first commits
    /// that are only in the log.
    pub fn stored(&self) -> &[Run] {
        let first = self.runs.iter().rposition(|r| r.mem().is_some()).map_or(0, |i| i + 1);
        &self.runs[first..]
    }

    /// The version `stored` reaches.
    pub fn covered(&self) -> Version {
        self.stored().first().and_then(Run::layer).map_or(self.base, |l| l.meta.to)
    }
}

fn find_in(l: &Arc<Layer>, page: u32) -> Option<Found> {
    if page < l.meta.lo || page > l.meta.hi {
        return None;
    }
    let Some(index) = l.index.get() else { return Some(Found::Unknown(l.clone())) };
    index.find(page).map(|(block, slot)| Found::In { layer: l.clone(), block, slot })
}

/// The database as its manifest holds it.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct State {
    /// This format's number.
    pub v: u32,
    #[serde(default)]
    pub base: Version,
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub runs: Vec<Meta>,
    #[serde(default)]
    pub parts: Vec<Meta>,
    /// What the last wake-up read first.
    #[serde(default)]
    pub warm: Vec<Warm>,
}

/// The layer (counted over `runs`, then `parts`), the block, and where that starts in the object and
/// how long it is.
pub(crate) type Warm = (u32, u32, u64, u32);

pub(crate) const FORMAT: u32 = 1;

impl State {
    pub fn read(v: &serde_json::Value) -> Result<Self> {
        // Before anything else in it: of a newer one that may be anything.
        let format = v.get("v").and_then(serde_json::Value::as_u64).map(|v| u32::try_from(v).unwrap_or(u32::MAX));
        Newer::check("the database's state", format, FORMAT).map_err(anyhow::Error::from)?;
        let state: State = serde_json::from_value(v.clone()).map_err(|e| Error::Corrupt(format!("the database's state: {e}")))?;
        if state.v != FORMAT {
            return Err(Error::Corrupt(format!("the database's state has format {}, this version reads {FORMAT}", state.v)));
        }
        Ok(state)
    }

    pub fn stack(&self) -> Result<Stack> {
        let layers = |m: &[Meta]| m.iter().map(|m| Layer::new(m.clone())).collect::<Result<Vec<_>>>();
        Ok(Stack {
            runs: layers(&self.runs)?.into_iter().map(Run::Layer).collect(),
            parts: layers(&self.parts)?,
            base: self.base,
            base_count: self.count,
        })
    }
}

/// Lay a commit read back from the log on top of the stack.
pub(crate) fn replay(stack: &mut Stack, version: Version, was: u32, frame: Frame) -> Result<u32> {
    match frame {
        Frame::Pages { count, pages } => {
            if stack.runs.first().is_none_or(|r| r.mem().is_none()) {
                stack.runs.insert(0, Run::Mem(Arc::default()));
            }
            stack.runs[0].mem().expect("just made sure").commit(version, was, count, pages);
            Ok(count)
        }
        Frame::Layers(s) => {
            let layers = s.layers.into_iter().map(Layer::new).collect::<Result<Vec<_>>>()?;
            stack.commit(&layers, version, was, s.count);
            Ok(s.count)
        }
    }
}
