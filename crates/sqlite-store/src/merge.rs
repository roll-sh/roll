//! Making layers: gathering commits into one (a flush), merging small ones into larger (which keeps
//! the stack short), and folding them into the parts (which keeps the storage near the database's
//! size). All of it writes new objects and then changes the stack; readers go on with theirs.
//!
//! A read costs one block however many layers there are, so merging needn't be eager. Layers are
//! put in tiers by size, each four times the last, and four of a tier become one of the next: a page
//! is rewritten about log4(database / flush) times. When the sparse layers hold a quarter as many
//! pages as the parts, they are folded in: a part with a tenth of its pages changed is written anew,
//! the others' few changes stay in one sparse layer.

use crate::db::{Core, How};
use crate::fetch::{at, blocking};
use crate::layer::{Builder, Layer, Piece};
use crate::stack::{MemSize, Run, Stack};
use crate::{Error, Pages, Result, Version};
use base64::Engine;
use bytes::Bytes;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;
use tenant_log::apart;
use tokio::io::{AsyncWriteExt, DuplexStream};
use tokio::task::JoinSet;
use tokio::time::Instant;

/// A flush merges and folds along with it while that rewrites at most this many pages (64 MiB).
const SMALL: u64 = 16 << 10;
/// A layer up to this size is kept in the manifest.
const INLINE: usize = 32 << 10;
/// How many layers one merge reads. It holds the blocks of [`CHUNK`] pages at a time, whatever their
/// number: this bounds one merge's work, not its memory.
const FAN_IN: usize = 256;
/// Pages read and written at a time.
const CHUNK: usize = 1024;
/// An object longer than this is uploaded while it's being made.
const STREAM: usize = 8 << 20;
/// A part holds this many pages (256 MiB), or more in a database that would have over 64 of them.
const PART: u32 = 64 << 10;

/// Writers wait while more than so many times `flush_bytes` of commits wait for a flush to take them. (And by all that is in memory:
/// `room.rs`.)
const WAITING: usize = 4;

/// An open keeps so many times `flush_bytes` of commits in memory: as much as an owner leaves whose flushes keep up as far as its
/// writers wait for them, which is those, what was being gathered, and the last commit. So whoever takes over from it waits for no
/// layer, nor fails where storage takes none.
pub(crate) const LEFT: usize = WAITING + 2;

/// Between a flush that failed and the next.
const PAUSE: Duration = Duration::from_millis(500);

/// Start what is due after a commit. Cheap when nothing is. Not at an open: a database that is only
/// read a little would start the same merge again and again.
pub(crate) fn tend(core: &Arc<Core>) {
    if flush_due(core) {
        gather(core, false);
    }
    if !resting(core) && merge_due(&core.inner.lock().stack).is_some() && !core.merging.swap(true, SeqCst) {
        let c = core.clone();
        core.spawn(async move {
            let done = merge(&c).await;
            c.merging.store(false, SeqCst);
            match done {
                Ok(()) => tend(&c),
                Err(Error::Closed) => {}
                Err(e) => tracing::warn!("merging a database's layers: {e}"),
            }
            c.relief.notify_waiters();
        });
    }
}

/// Write out what there is, be it little: others need the memory.
pub(crate) fn write_out_soon(core: &Arc<Core>) {
    gather(core, true);
}

fn gather(core: &Arc<Core>, all: bool) {
    if !core.flushing.swap(true, SeqCst) {
        let c = core.clone();
        core.spawn(async move {
            let mut done = if all { flush(&c, true).await } else { Ok(true) };
            let mut wrote = all && matches!(done, Ok(true));
            while matches!(done, Ok(true)) && flush_due(&c) {
                done = flush(&c, false).await;
                wrote |= matches!(done, Ok(true));
            }
            if matches!(&done, Err(e) if !matches!(e, Error::Closed)) {
                // Writers that wait would begin the next one at once, again and again.
                let mut closing = c.closing.subscribe();
                _ = tokio::time::timeout(PAUSE, closing.wait_for(|c| *c)).await;
            }
            c.flushing.store(false, SeqCst);
            match done {
                Ok(_) => {
                    // Whoever looked for what the node has much of passed this one over, and it may have got more meanwhile.
                    if wrote {
                        c.filled();
                    }
                    // Something became due between the last look and the flag.
                    tend(&c);
                }
                // The next commit tries again: the log has it all.
                Err(e) => tracing::warn!("gathering a database's commits: {e}"),
            }
            c.relief.notify_waiters();
        });
    }
}

/// Whether rewriting layers failed lately. Storage that takes small objects and refuses large ones would
/// be sent the same hundreds of MB after each commit. (No timer: a commit after the pause tries again.)
fn resting(core: &Core) -> bool {
    core.rest.lock().is_some_and(|(until, _)| Instant::now() < until)
}

/// Whether writers should wait for the flushes and merges behind them.
pub(crate) fn pressed(core: &Core) -> bool {
    let stack = core.inner.lock().stack.clone();
    let waiting: usize = stack.runs[1..].iter().filter_map(Run::mem).map(|m| m.size().bytes).sum();
    waiting > WAITING * core.store.cfg.flush_bytes || stack.runs.len() > 4 * FAN_IN && core.merging.load(SeqCst)
}

/// Whether that's enough for a layer.
fn gathered(core: &Core, size: MemSize) -> bool {
    let cfg = &core.store.cfg;
    size.bytes as u64 >= apart(&core.id, cfg.flush_bytes as u64) || size.commits >= apart(&core.id, cfg.flush_commits)
}

fn flush_due(core: &Core) -> bool {
    let i = core.inner.lock();
    let active = i.stack.runs[0].mem().expect("commits go to the first run").size();
    gathered(core, active) || i.stack.runs[1..].iter().any(|r| r.mem().is_some()) || i.unstored()
}

/// A merge of the stored layers that is due: which, and whether into the parts.
fn merge_due(stack: &Stack) -> Option<(Range<usize>, bool)> {
    let sizes: Vec<u32> = stack.stored().iter().filter_map(Run::layer).map(|l| l.meta.pages).collect();
    plan(&sizes, parts_pages(stack))
}

fn parts_pages(stack: &Stack) -> u64 {
    stack.parts.iter().map(|l| u64::from(l.meta.pages)).sum()
}

/// What to merge of layers with this many pages, the newest first, over parts with `base` pages.
fn plan(sizes: &[u32], base: u64) -> Option<(Range<usize>, bool)> {
    let sparse: u64 = sizes.iter().map(|s| u64::from(*s)).sum();
    if sizes.len() <= FAN_IN && !sizes.is_empty() && sparse * 4 >= base {
        return Some((0..sizes.len(), true));
    }
    let tier = |pages: u32| (pages.max(64) / 64).ilog2() / 2;
    for t in 0..16 {
        let end = sizes.iter().position(|s| tier(*s) > t).unwrap_or(sizes.len());
        if sizes[..end].iter().filter(|s| tier(**s) == t).count() >= 4 {
            return Some((end.saturating_sub(FAN_IN)..end, false));
        }
    }
    (sizes.len() > FAN_IN).then(|| (sizes.len() - FAN_IN..sizes.len(), false))
}

/// Write the oldest commits that are only in the log to a layer; with `all`, those being gathered
/// still too. False when there was nothing to do.
pub(crate) async fn flush(core: &Arc<Core>, all: bool) -> Result<bool> {
    // Without this, a merge is at work below: then only add a layer.
    let alone = core.layers.try_lock().ok();
    let stack = {
        let mut i = core.inner.lock();
        let size = i.stack.runs[0].mem().expect("commits go to the first run").size();
        if size.commits > 0 && (all || gathered(core, size)) {
            let mut stack = Stack::clone(&i.stack);
            stack.runs.insert(0, Run::Mem(Arc::default()));
            i.stack = Arc::new(stack);
        }
        i.stack.clone()
    };
    let Some(last) = stack.runs.iter().rposition(|r| r.mem().is_some()).filter(|i| *i > 0) else {
        // A commit that brought its own layers is only to be named, and one that never came no longer.
        let due = core.inner.lock().unstored();
        if due {
            core.publish(&Stack::clone).await?;
        }
        return Ok(due);
    };
    let mut first = last;
    while first > 1 && stack.runs[first - 1].mem().is_some() {
        first -= 1;
    }
    let mut take = first..last + 1;
    let mut fold = false;
    if alone.is_some() && !resting(core) {
        let pages: usize = stack.runs[take.clone()].iter().filter_map(Run::mem).map(|m| m.pages().len()).sum();
        let below: Vec<&Arc<Layer>> = stack.runs[last + 1..].iter().filter_map(Run::layer).collect();
        let sizes: Vec<u32> = [pages as u32].into_iter().chain(below.iter().map(|l| l.meta.pages)).collect();
        let base = parts_pages(&stack);
        // One in the manifest is written again with every manifest anyway.
        take.end += below.iter().take_while(|l| l.meta.data.is_some()).count();
        if let Some((of, into_parts)) = plan(&sizes, base).filter(|p| p.0.start == 0) {
            let rewritten = sizes[of.clone()].iter().map(|s| u64::from(*s)).sum::<u64>() + if into_parts { base } else { 0 };
            if rewritten <= SMALL {
                (take.end, fold) = (take.end.max(last + of.end), into_parts);
            }
        }
    }
    replace(core, &stack, take, fold, false).await?;
    Ok(true)
}

/// Write the oldest commits that are only in the log to a layer, for an open that isn't over: no manifest says so yet.
pub(crate) async fn write_out(core: &Arc<Core>) -> Result<()> {
    let stack = core.inner.lock().stack.clone();
    let Some(last) = stack.runs.iter().rposition(|r| r.mem().is_some()) else { return Ok(()) };
    let mut first = last;
    while first > 0 && stack.runs[first - 1].mem().is_some() {
        first -= 1;
    }
    let small = stack.runs[last + 1..].iter().take_while(|r| r.layer().is_some_and(|l| l.meta.data.is_some())).count();
    let edit = written(core, &stack, first..last + 1 + small, false, false).await?;
    let mut i = core.inner.lock();
    i.stack = Arc::new(edit(&stack));
    core.count(i.stack.in_memory(), None);
    Ok(())
}

async fn merge(core: &Arc<Core>) -> Result<()> {
    let _layers = core.layers.lock().await;
    let _node = core.store.merges.acquire().await.map_err(|_| Error::Closed)?;
    let stack = core.inner.lock().stack.clone();
    let Some((of, fold)) = merge_due(&stack) else { return Ok(()) };
    let start = stack.runs.len() - stack.stored().len();
    replace(core, &stack, start + of.start..start + of.end, fold, true).await
}

/// Write the runs `take` anew as one layer, or `fold` them (then they are all there are down to the
/// parts) into the parts, and put that in their place.
async fn replace(core: &Arc<Core>, stack: &Stack, take: Range<usize>, fold: bool, may_stop: bool) -> Result<()> {
    let rewrites = fold || stack.runs[take.clone()].iter().filter_map(Run::layer).any(|l| l.meta.data.is_none());
    let done = write_anew(core, stack, take, fold, may_stop).await;
    if rewrites && !matches!(done, Err(Error::Closed)) {
        let mut rest = core.rest.lock();
        // A second, then twice as long after each failure, up to about eight minutes.
        *rest = done.is_err().then(|| rest.map_or(0, |(_, n)| (n + 1).min(9))).map(|n| (Instant::now() + Duration::from_secs(1 << n), n));
    }
    done
}

async fn write_anew(core: &Arc<Core>, stack: &Stack, take: Range<usize>, fold: bool, may_stop: bool) -> Result<()> {
    let edit = written(core, stack, take, fold, may_stop).await?;
    core.publish(&edit).await
}

/// Write them, and answer with what puts that in their place.
async fn written(core: &Arc<Core>, stack: &Stack, take: Range<usize>, fold: bool, may_stop: bool) -> Result<impl Fn(&Stack) -> Stack + Send + Sync + use<>> {
    let taken = stack.runs[take.clone()].to_vec();
    let below = Stack { runs: stack.runs[take.start..].to_vec(), ..stack.clone() };
    let (to, count) = match &taken[0] {
        Run::Mem(m) => (m.size().last, m.size().count),
        Run::Layer(l) => (l.meta.to, l.meta.ceil),
    };
    let floor = taken.iter().map(|r| r.mem().map_or_else(|| r.layer().map_or(u32::MAX, |l| l.meta.floor), |m| m.floor())).min().unwrap_or(u32::MAX);
    for l in taken.iter().filter_map(Run::layer) {
        core.store.fetch.index(l, false).await?;
    }
    let runs = taken.clone();
    let pages = blocking(move || changed(&runs, count)).await?;

    let w = Writing { core, below: &below, at: to, may_stop };
    let (new, parts) = if fold {
        let (rest, parts) = w.fold(&pages, count, floor).await?;
        let layer = if rest.is_empty() { None } else { Some(w.layer(&rest, true).await?.committed(to, count, u32::MAX)) };
        (layer, Some(parts))
    } else {
        (Some(w.layer(&pages, true).await?.committed(to, count, floor)), None)
    };
    Ok(move |s: &Stack| {
        let mut s = s.clone();
        let Some(i) = s.runs.iter().position(|r| r.is(&taken[0])) else { return s };
        s.runs.splice(i..i + taken.len(), new.clone().map(Run::Layer));
        if let Some(parts) = &parts {
            (s.parts, s.base, s.base_count) = (parts.clone(), to, count);
        }
        s
    })
}

/// The pages the runs have something of, in order.
fn changed(runs: &[Run], count: u32) -> Vec<u32> {
    let mut pages = Vec::new();
    for r in runs {
        match r {
            Run::Mem(m) => pages.extend(m.pages()),
            Run::Layer(l) => pages.extend(l.index.get().into_iter().flat_map(|i| i.pages_in(1..count.saturating_add(1)))),
        }
    }
    pages.retain(|p| *p <= count);
    pages.sort_unstable();
    pages.dedup();
    pages
}

/// The pages a part spans so that it stays within one range of the partition.
fn span(l: &Layer) -> u32 {
    let differ = (l.meta.lo - 1) ^ (l.meta.hi.max(1) - 1);
    if differ == 0 { 1 } else { 1 << (32 - differ.leading_zeros()) }
}

struct Writing<'a> {
    core: &'a Arc<Core>,
    /// What is merged, and all below it.
    below: &'a Stack,
    at: Version,
    /// Give up when the database must close soon.
    may_stop: bool,
}

impl Writing<'_> {
    /// Lay `changed` over the parts. Answers with the pages that stay in a sparse layer, and the parts.
    async fn fold(&self, changed: &[u32], count: u32, floor: u32) -> Result<(Vec<u32>, Vec<Arc<Layer>>)> {
        let old = &self.below.parts;
        let span = old.iter().map(|l| span(l)).chain([PART, (count / 64).next_power_of_two()]).max().expect("two at least");
        let ranges = count.max(old.last().map_or(0, |l| l.meta.hi)).div_ceil(span);
        let (mut rest, mut parts) = (Vec::new(), Vec::new());
        let slice = |from: u32, to: u32| &changed[changed.partition_point(|p| *p < from)..changed.partition_point(|p| *p < to)];
        for r in 0..ranges {
            let (from, to) = (r * span + 1, (r + 1) * span + 1);
            let old = &old[old.partition_point(|l| l.meta.lo < from)..old.partition_point(|l| l.meta.lo < to)];
            let new = slice(from, to);
            let cut = old.last().is_some_and(|l| l.meta.hi > floor.min(count));
            if new.is_empty() && !cut {
                parts.extend_from_slice(old);
                continue;
            }
            let pages: usize = old.iter().map(|l| l.meta.pages as usize).sum();
            if old.len() == 1 && !cut && new.len() * 10 < pages {
                parts.extend_from_slice(old);
                rest.extend_from_slice(new);
                continue;
            }
            let mut all = new.to_vec();
            for l in old {
                all.extend(self.core.store.fetch.index(l, false).await?.pages_in(from..to));
            }
            all.retain(|p| *p <= count);
            all.sort_unstable();
            all.dedup();
            let layer = self.layer(&all, ranges == 1).await?;
            if layer.meta.pages > 0 {
                parts.push(layer);
            }
        }
        Ok((rest, parts))
    }

    /// Write `pages` as they are at `at`, those that exist.
    async fn layer(&self, pages: &[u32], inline: bool) -> Result<Arc<Layer>> {
        let mut out = Object::new(self.core).await?;
        let mut builder = Builder::new();
        for chunk in pages.chunks(CHUNK) {
            if self.may_stop && self.core.hurry.load(SeqCst) {
                return Err(Error::Closed);
            }
            let (images, hit) = self.core.images(self.below, self.at, chunk, How::Merge).await?;
            let chunk: Pages = chunk.iter().zip(images).filter_map(|(p, i)| Some((*p, i?))).collect();
            let (b, piece) = blocking(move || {
                chunk.iter().for_each(|(p, i)| builder.add(*p, i));
                let piece = builder.take();
                (builder, piece)
            })
            .await?;
            builder = b;
            // What was at hand in the old layers stays at hand in the new one.
            out.write(piece, hit).await?;
        }
        out.finish(builder, inline).await
    }
}

/// A layer of a transaction's own.
pub(crate) async fn write_pages(core: &Arc<Core>, pages: Pages) -> Result<Arc<Layer>> {
    let mut out = Object::new(core).await?;
    let (builder, piece) = blocking(move || {
        let mut builder = Builder::new();
        pages.iter().for_each(|(p, i)| builder.add(*p, i));
        let piece = builder.take();
        (builder, piece)
    })
    .await?;
    out.write(piece, true).await?;
    out.finish(builder, false).await
}

/// An object on its way to storage: in one request, or in parts once it gets long.
struct Object<'a> {
    core: &'a Core,
    key: String,
    hash: u128,
    waiting: Vec<u8>,
    upload: Option<(DuplexStream, JoinSet<Result<()>>)>,
}

impl<'a> Object<'a> {
    async fn new(core: &'a Core) -> Result<Self> {
        let key = core.new_key().await?;
        Ok(Self { hash: xxhash_rust::xxh3::xxh3_128(key.as_bytes()), key, core, waiting: Vec::new(), upload: None })
    }

    /// `keep`: in the disk cache too.
    async fn write(&mut self, piece: Piece, keep: bool) -> Result<()> {
        let bytes = Bytes::from(piece.bytes);
        if keep {
            let ends = piece.blocks.iter().skip(1).copied().chain([piece.start + bytes.len() as u64]);
            let cut = |(start, end): (&u64, u64)| (at(self.hash, *start), bytes.slice((start - piece.start) as usize..(end - piece.start) as usize));
            self.core.store.fetch.store(piece.blocks.iter().zip(ends).map(cut).collect());
        }
        self.waiting.extend_from_slice(&bytes);
        if self.waiting.len() > STREAM {
            self.send().await?;
        }
        Ok(())
    }

    /// Hand what waits to the upload, starting it if need be.
    async fn send(&mut self) -> Result<()> {
        let (pipe, task) = self.upload.get_or_insert_with(|| {
            let (ours, theirs) = tokio::io::duplex(1 << 20);
            let (objects, key) = (self.core.store.fetch.objects.clone(), self.key.clone());
            let mut task = JoinSet::new();
            task.spawn(async move { Ok(objects.upload(&key, theirs).await.map(|_| ())?) });
            (ours, task)
        });
        if pipe.write_all(&std::mem::take(&mut self.waiting)).await.is_err() {
            // The upload gave up first, and knows why.
            return Err(done(task).await.err().unwrap_or_else(|| anyhow::anyhow!("an upload ended early").into()));
        }
        Ok(())
    }

    async fn finish(mut self, builder: Builder, inline: bool) -> Result<Arc<Layer>> {
        let mut built = blocking(move || builder.finish()).await?;
        built.meta.key = self.key.clone();
        // The index is no block, but wanted as much.
        built.rest.blocks.push(built.meta.index);
        self.write(built.rest, true).await?;
        if inline && self.upload.is_none() && self.waiting.len() <= INLINE {
            built.meta.data = Some(base64::engine::general_purpose::STANDARD.encode(&self.waiting));
        } else if self.upload.is_none() {
            self.core.store.fetch.objects.put(&self.key, std::mem::take(&mut self.waiting).into()).await?;
        } else {
            self.send().await?;
            let (mut pipe, mut task) = self.upload.take().expect("it was started");
            pipe.shutdown().await.map_err(anyhow::Error::from)?;
            drop(pipe);
            done(&mut task).await?;
        }
        Layer::built(built.meta, built.index)
    }
}

async fn done(upload: &mut JoinSet<Result<()>>) -> Result<()> {
    upload.join_next().await.expect("one task").map_err(anyhow::Error::from)?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Commits of `n` pages each, folded and merged as planned.
    #[test]
    fn stacks_stay_short_and_pages_are_rewritten_seldom() {
        let base = 1_000_000u64;
        let (mut sizes, mut written, mut folds) = (Vec::<u32>::new(), 0u64, 0);
        for _ in 0..2000 {
            sizes.insert(0, 900);
            while let Some((of, fold)) = plan(&sizes, base) {
                let sum: u32 = sizes[of.clone()].iter().sum();
                written += u64::from(sum);
                sizes.splice(of, (!fold).then_some(sum));
                folds += u32::from(fold);
            }
            assert!(sizes.len() <= 20, "{sizes:?}");
        }
        assert_eq!(folds, 7, "each quarter of the database");
        assert!(written < 6 * 2000 * 900, "{written}");
        assert_eq!(plan(&[], 0), None);
        assert_eq!(plan(&[1], 0), Some((0..1, true)), "the first pages are the first part");
        assert_eq!(plan(&[500; 600], 1 << 21), Some((344..600, false)), "a big commit's layers, some at a time");
    }
}
