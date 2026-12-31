//! Reading another owner's log: which of its segments hold a tenant's frames, and where it ends for
//! that tenant (the crate's documentation, "Who may commit").

use crate::manifest::{Piece, Place, READ_AHEAD, Run};
use crate::segment::{self, Entry, Fence, Header};
use crate::tuning::{HashMap, HashSet, tuning};
use crate::{Error, Lsn, Result};
use anyhow::Context;
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use parking_lot::Mutex;
use pg_storage::Objects;
use std::collections::BTreeMap;
use std::sync::Arc;

/// One log as far as it has been read. The opens and branches that need it at a time share it, so a
/// node that takes ten thousand tenants of a dead one over reads that log once.
pub struct LogReader {
    objects: Objects,
    log: String,
    view: tokio::sync::Mutex<View>,
    /// Whose frames are looked for: of the others in the log's indexes nothing is kept.
    wanted: Mutex<HashSet<String>>,
    /// Takeovers that wait for a fence: the next one put names them all.
    fences: Mutex<Vec<Fence>>,
}

#[derive(Default)]
struct View {
    /// Up to here the segments are described by index objects.
    indexed: u64,
    blocks: HashMap<u64, Arc<Block>>,
    /// The segments after `max(indexed, from)`.
    tail: BTreeMap<u64, Arc<Segment>>,
    from: Option<u64>,
    /// [`LogReader::whole`] said so since the last change.
    whole: bool,
}

struct Block {
    /// Whose entries and fences these are.
    of: Arc<HashSet<String>>,
    entries: HashMap<String, Vec<(u64, Entry)>>,
    fences: Vec<(u64, Fence)>,
}

struct Segment {
    header: Header,
    /// All of it, when it's small.
    data: Option<Bytes>,
}

/// Where a tenant's part of a log ends.
enum End {
    /// Before this segment, for good.
    Fenced(u64),
    /// Its writer may still put something here.
    Open(u64),
}

impl LogReader {
    pub fn new(objects: Objects, log: &str) -> Self {
        Self { objects, log: log.into(), view: Default::default(), wanted: Default::default(), fences: Default::default() }
    }

    /// Every frame of `run` that was acknowledged before this call.
    pub async fn read(&self, tenant: &str, run: &Run) -> Result<Vec<Piece>> {
        self.wanted.lock().insert(tenant.into());
        let mut v = self.view.lock().await;
        loop {
            self.refresh(&mut v, tenant, run.after).await?;
            if self.whole(&mut v).await? {
                break;
            }
        }
        let (End::Fenced(end) | End::Open(end)) = self.end(&v, tenant, run);
        self.pieces(&v, tenant, run, end)
    }

    /// Every frame of `run` there will ever be: its writer finds the tenant fenced in its log
    /// before it can acknowledge another. `epoch` is the new owner's.
    pub async fn seal(&self, tenant: &str, run: &Run, epoch: u64) -> Result<Vec<Piece>> {
        let me = Fence { tenant: tenant.into(), epoch };
        self.fences.lock().push(me.clone());
        self.wanted.lock().insert(tenant.into());
        let mut v = self.view.lock().await;
        let mut fresh = false;
        loop {
            // What another takeover just read will do, if it goes back far enough.
            if fresh || v.from.is_some_and(|f| f <= v.indexed.max(run.after)) {
                self.load_blocks(&mut v, tenant, run.after).await?;
                match self.end(&v, tenant, run) {
                    End::Fenced(end) if self.whole(&mut v).await? => return self.pieces(&v, tenant, run, end),
                    End::Fenced(_) => {}
                    End::Open(hole) if fresh => {
                        let mut fences = std::mem::take(&mut *self.fences.lock());
                        if !fences.contains(&me) {
                            fences.push(me.clone());
                        }
                        let data = segment::encode_fence(fences.clone())?;
                        let put = self.objects.put_new(&segment::segment_key(&self.log, hole), data).await;
                        if let Ok(Some(_)) = put {
                            v.tail.insert(hole, Arc::new(Segment { header: Header { fences, ..Default::default() }, data: None }));
                            continue;
                        }
                        // Its writer was first, or the answer is lost: look again.
                        self.fences.lock().extend(fences);
                        put?;
                    }
                    End::Open(_) => {}
                }
            }
            self.refresh(&mut v, tenant, run.after).await?;
            fresh = true;
        }
    }

    /// Whether the view has all there was when it was read, and a fence put since is where the log ended. This
    /// node may have stood still in between, for longer than the quarantine and without any clock of its own
    /// saying so. But of what a manifest leads to nothing is deleted before there is an index that covers it,
    /// and that stays as long as the manifest does (`gc`). So if there is none by now that the view doesn't
    /// have, no number it found free was ever used.
    async fn whole(&self, v: &mut View) -> Result<bool> {
        if !v.whole {
            let known = segment::index_key(&self.log, v.indexed.max(v.from.unwrap_or(0) / tuning().block * tuning().block));
            v.whole = self.objects.list_after(&segment::index_prefix(&self.log), &known).await?.is_empty();
        }
        Ok(v.whole)
    }

    /// Read what was added to the log.
    async fn refresh(&self, v: &mut View, tenant: &str, after: u64) -> Result<()> {
        // Nor is it with a fence that is put after this.
        v.whole = false;
        let from = v.from.map_or(after, |f| f.min(after));
        let known = segment::index_key(&self.log, v.indexed.max(from / tuning().block * tuning().block));
        let blocks = self.objects.list_after(&segment::index_prefix(&self.log), &known).await?;
        v.indexed = blocks.iter().filter_map(|(k, _)| segment::seq_of(k)).max().unwrap_or(0).max(v.indexed);
        let base = v.indexed.max(from);
        v.tail = v.tail.split_off(&(base + 1));
        let listed = self.objects.list_after(&segment::segment_prefix(&self.log), &segment::segment_key(&self.log, base)).await?;
        let new: Vec<u64> = listed.iter().filter_map(|(k, _)| segment::seq_of(k)).filter(|s| *s > base && !v.tail.contains_key(s)).collect();
        let read = futures::stream::iter(new.into_iter().map(|seq| async move { {
            let (header, data) = segment::read_header(&self.objects, &segment::segment_key(&self.log, seq)).await?;
            anyhow::Ok((seq, Arc::new(Segment { header, data })))
        } }));
        let read: Vec<_> = read.buffer_unordered(4 * READ_AHEAD).try_collect().await?;
        v.tail.extend(read);
        v.from = Some(from);
        self.load_blocks(v, tenant, after).await
    }

    async fn load_blocks(&self, v: &mut View, tenant: &str, after: u64) -> Result<()> {
        let missing = (after / tuning().block + 1..=v.indexed / tuning().block).map(|b| b * tuning().block).filter(|b| !v.blocks.get(b).is_some_and(|b| b.of.contains(tenant)));
        let of = Arc::new(self.wanted.lock().clone());
        let read = futures::stream::iter(missing.collect::<Vec<_>>().into_iter().map(|end| (end, of.clone())).map(|(end, of)| async move {
            let key = segment::index_key(&self.log, end);
            let index = segment::unpack_index(&self.objects.get(&key).await?.with_context(|| format!("{key} is missing"))?).with_context(|| format!("{key} can't be read"))?;
            let fences = index.fences.into_iter().filter(|f| of.contains(&f.1.tenant)).collect();
            let block_of = of.clone();
            let mut block = Block { of, entries: HashMap::default(), fences };
            for (seq, e) in index.entries.into_iter().filter(|e| block_of.contains(&e.1.tenant)) {
                block.entries.entry(e.tenant.clone()).or_default().push((seq, e));
            }
            anyhow::Ok((end, Arc::new(block)))
        }));
        let read: Vec<_> = read.buffer_unordered(8).try_collect().await?;
        v.blocks.extend(read);
        Ok(())
    }

    fn end(&self, v: &View, tenant: &str, run: &Run) -> End {
        let ends = |f: &Fence| f.tenant == tenant && f.epoch > run.epoch;
        let indexed = (run.after / tuning().block + 1..=v.indexed / tuning().block).filter_map(|b| v.blocks.get(&(b * tuning().block)));
        if let Some(seq) = indexed.flat_map(|b| &b.fences).filter(|(s, f)| *s > run.after && ends(f)).map(|(s, _)| *s).min() {
            return End::Fenced(seq);
        }
        let mut next = v.indexed.max(run.after) + 1;
        for (seq, s) in v.tail.range(next..) {
            if *seq != next {
                break;
            }
            if s.header.fences.iter().any(ends) {
                return End::Fenced(next);
            }
            next += 1;
        }
        End::Open(next)
    }

    /// The tenant's frames in the segments of `run` before `end`.
    fn pieces(&self, v: &View, tenant: &str, run: &Run, end: u64) -> Result<Vec<Piece>> {
        let blocks = (run.after / tuning().block + 1..=v.indexed / tuning().block).filter_map(|b| v.blocks.get(&(b * tuning().block)));
        let indexed = blocks.filter_map(|b| b.entries.get(tenant)).flatten().map(|(s, e)| (*s, e, None));
        let tail = v.tail.iter().flat_map(|(s, seg)| seg.header.entries.iter().filter(|e| e.tenant == tenant).map(|e| (*s, e, seg.data.as_ref())));
        let mut pieces = Vec::new();
        for (seq, e, data) in indexed.chain(tail) {
            if e.epoch != run.epoch || seq <= run.after || seq >= end || e.last < e.first {
                continue;
            }
            let kept = match data {
                Some(d) => {
                    let packed = d.get(e.at.offset as usize..(e.at.offset.saturating_add(e.at.packed)) as usize).context("a segment is cut off")?;
                    crate::manifest::Kept::new(&e.at.cut(packed)?, &Default::default(), usize::MAX)
                }
                None => None,
            };
            let place = Place::Segment { log: self.log.clone(), seq, at: e.at };
            pieces.push(Piece { first: e.first, last: e.last, ms: e.ms, bytes: e.at.len, place, kept });
        }
        pieces.sort_by_key(|p| p.first);
        Ok(pieces)
    }
}

/// `new` after `pieces`, which end at `end`, as far as there is no gap: a frame after one was never
/// acknowledged (its log's writer stores the missing one again before it acknowledges either).
pub fn join(pieces: &mut Vec<Piece>, mut end: Lsn, new: Vec<Piece>) -> Result<()> {
    for p in new {
        if p.last <= end {
            continue;
        }
        if p.first > end + 1 {
            break;
        }
        if p.first <= end {
            return Err(Error::Storage(anyhow::anyhow!("the log holds frame {} twice", p.first)));
        }
        end = p.last;
        pieces.push(p);
    }
    Ok(())
}
