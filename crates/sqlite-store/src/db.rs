//! An open database: its readers, its one writer, and what is known of its pages.

use crate::fetch::{Got, WHOLE};
use crate::frame::{self, Encoder, Spilled};
use crate::layer::{Index, Layer, children, is_inner, unpack};
use crate::merge;
use crate::stack::{Found, Mem, Run, Stack, State, Warm, replay};
use crate::{Error, MAX_PAGES, PAGE, Pages, Result, Store, Version};
use budget::{Hold, Who};
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use futures::future::try_join_all;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::Tenant;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

/// A database closes without writing a layer while its log holds no more bytes than this.
const ASLEEP: u64 = 64 << 10;

/// A wake-up fetches the inner pages of the b-trees with the indexes, up to this much in all.
const EAGER: u64 = 8 << 20;
/// How many pages from the start of a wake-up are remembered for the next one, and in how many blocks.
const FIRST_PAGES: usize = 256;
const WARM_BLOCKS: usize = 64;
/// How far a scan is read ahead at first and at most, in pages. It grows fourfold each time the
/// reader has used half of it.
const AHEAD: usize = 16;
const FAR_AHEAD: usize = 2048;
/// Pages of one request ahead (2 MiB of images), so that several are on their way to a fast reader.
const PART: usize = 512;
/// Scans followed at a time in one version, and inner pages remembered to find their way.
const WALKS: usize = 8;
const INNER: usize = 16;

/// An open database. Clones are the same one. Dropping the last without [`Db::close`] is a crash:
/// nothing acknowledged is lost, the next open replays the log.
#[derive(Clone)]
pub struct Db(Arc<Handle>);

struct Handle {
    core: Arc<Core>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.core.forget();
        self.core.tasks.lock().abort_all();
    }
}

pub(crate) struct Core {
    pub id: String,
    pub store: Arc<Store>,
    /// Its number in the page cache.
    uid: u64,
    /// What the manifest covered when it was opened.
    found: Version,
    /// What its commits in memory take, and for whom that's counted.
    pub room: Mutex<Hold>,
    pub who: Mutex<Who>,
    /// `None` once closed.
    tenant: tokio::sync::RwLock<Option<Tenant>>,
    pub inner: Mutex<Inner>,
    turn: Arc<Semaphore>,
    publishing: tokio::sync::Mutex<()>,
    #[cfg(debug_assertions)]
    names: Mutex<Names>,
    /// Held by whoever replaces layers: not by a flush that only adds one.
    pub layers: tokio::sync::Mutex<()>,
    lost: watch::Sender<Option<Error>>,
    pub closing: watch::Sender<bool>,
    /// It's closing and nobody has time for a merge.
    pub hurry: AtomicBool,
    tasks: Mutex<JoinSet<()>>,
    pub flushing: AtomicBool,
    pub merging: AtomicBool,
    /// Until when no layers are rewritten because that failed, and how many times in a row it had.
    pub rest: Mutex<Option<(Instant, u32)>>,
    /// The log or the stack got shorter, or the work on them ended.
    pub relief: Notify,
    /// The close writes the manifest itself, once.
    last: AtomicBool,
    /// Pages that may be on their way ahead of this database's scans, a share of the node's.
    ahead: Arc<Semaphore>,
    /// The first pages read since the open, and whether that's all that are wanted.
    first: Mutex<Vec<u32>>,
    first_full: AtomicBool,
    stored: Mutex<Option<(u64, u64)>>,
}

pub(crate) struct Inner {
    /// Its first run is always the [`Mem`] that commits go to.
    pub stack: Arc<Stack>,
    pub head: Version,
    count: u32,
    durable: Version,
    durable_count: u32,
    /// Commits that aren't durable yet, and the database's size after them.
    waiting: VecDeque<(Version, u32)>,
    /// Layers of a commit that isn't in the log yet: the manifest names them first, so that they
    /// aren't taken for garbage while only the log does.
    pending: Vec<String>,
    /// The manifest may name some of those, also once nobody needs them: the client went away before its commit.
    pub named: bool,
    /// What the manifest covers.
    pub published: Version,
}

impl Inner {
    /// The manifest is to say something else of the layers there are.
    pub fn unstored(&self) -> bool {
        self.stack.covered() > self.published || self.named && self.pending.is_empty()
    }
}

/// What the states of an open database name, for [`Core::agrees`].
#[cfg(debug_assertions)]
struct Names {
    covered: Version,
    /// By the last one, whether or not its answer was heard.
    named: HashSet<String>,
    /// By one before that, and not any more.
    gone: HashSet<String>,
}

/// Why pages are read.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum How {
    Asked,
    Ahead,
    /// For a merge, which leaves the caches as they are.
    Merge,
}

/// Going back to an earlier moment replays so many bytes of the log at most, about. Of small changes all over a database each needs the page as
/// it was, and a log like that of 128 MB took 46 s over 300 MB of data, with 30 ms for a request.
const REPLAYED: u64 = 128 << 20;

impl Db {
    pub(crate) async fn open(store: Arc<Store>, id: &str, claim: bool) -> Result<Db> {
        // What the first reads need is on its way while the log still takes the database over.
        let mut early = None;
        let mut opened = store.log.open_claiming(id, claim, |state| early = Some((state.clone(), begin(&store, state)))).await?;
        let Begun { stack, tasks, ready } = match early {
            Some((state, begun)) if state == opened.state => begun?,
            // Its last owner stored another one at that very moment.
            _ => begin(&store, &opened.state)?,
        };

        opened.tenant.replays_at_most(REPLAYED);
        let head = stack.covered();
        let count = stack.runs.first().and_then(Run::layer).map_or(stack.base_count, |l| l.meta.ceil);
        // (Until whoever opens it says whose it is.)
        let who = Who::new(id, id);
        let core = Arc::new(Core {
            id: id.into(),
            uid: store.next.fetch_add(1, Relaxed),
            found: opened.state.covered,
            room: Mutex::new(store.unflushed.nothing(&who)),
            who: Mutex::new(who),
            tenant: tokio::sync::RwLock::new(Some(opened.tenant)),
            inner: Mutex::new(Inner {
                stack: Arc::new(stack),
                head,
                count,
                durable: head,
                durable_count: count,
                waiting: VecDeque::new(),
                pending: Vec::new(),
                named: false,
                published: opened.state.covered,
            }),
            turn: Arc::new(Semaphore::new(1)),
            publishing: Default::default(),
            #[cfg(debug_assertions)]
            names: Mutex::new(Names { covered: opened.state.covered, named: opened.state.refs.iter().cloned().collect(), gone: HashSet::new() }),
            layers: Default::default(),
            lost: watch::Sender::new(None),
            closing: watch::Sender::new(false),
            hurry: false.into(),
            tasks: Mutex::new(tasks),
            flushing: false.into(),
            merging: false.into(),
            rest: Mutex::default(),
            relief: Notify::new(),
            last: false.into(),
            ahead: Arc::new(Semaphore::new(store.ahead_pages / 4)),
            first: Mutex::default(),
            first_full: false.into(),
            stored: Mutex::default(),
            store,
        });
        // (If this ends before it's open, dropping it ends what runs for it.)
        let db = Db(Arc::new(Handle { core: core.clone() }));
        let watched = core.clone();
        core.spawn(async move { watched.watch().await });
        core.replay(&mut opened.replay, &opened.state.refs).await?;
        // Not before: who needs room writes out any of these, and a state from the middle of a replay would let go of layers that only
        // the rest of the log names.
        core.store.open.lock().insert(core.uid, Arc::downgrade(&core));
        let _ = ready.send(core);
        Ok(db)
    }

    /// For whom what it takes of the node's memory is counted from now on.
    pub fn counts_for(&self, who: Who) {
        self.0.core.counts_for(who);
    }

    pub fn id(&self) -> &str {
        &self.0.core.id
    }

    /// The newest durable state. Never waits, and holds nobody up while it lives.
    pub fn snapshot(&self) -> Result<Snapshot> {
        let core = &self.0.core;
        core.usable()?;
        let i = core.inner.lock();
        Ok(Snapshot::new(core, &i.stack, i.durable, i.durable_count))
    }

    /// The newest commit's state, durable or not: what the next writer starts from. Never waits. As with
    /// [`Writer::read`], a client hears of it only after [`Db::durable`].
    pub fn newest(&self) -> Result<Snapshot> {
        let core = &self.0.core;
        core.usable()?;
        let i = core.inner.lock();
        Ok(Snapshot::new(core, &i.stack, i.head, i.count))
    }

    /// Become the one writer, after those who asked earlier. `base`: the version the transaction
    /// has read already ([`crate::Error::Stale`] if there is a newer one), `None` to start from
    /// the newest. [`crate::Error::Busy`] after `wait`.
    pub async fn write(&self, base: Option<Version>, wait: Duration) -> Result<Writer> {
        let core = &self.0.core;
        let deadline = Instant::now() + wait;
        core.usable()?;
        let turn = timeout_at(deadline, core.turn.clone().acquire_owned()).await.map_err(|_| Error::Busy)?.map_err(|_| Error::Closed)?;
        // Commits that outrun the merges would fill the memory.
        loop {
            let relief = core.relief.notified();
            core.usable()?;
            if !merge::pressed(core) {
                break;
            }
            merge::tend(core);
            timeout_at(deadline, relief).await.map_err(|_| Error::Busy)?;
        }
        let room = core.a_little(deadline).await?;
        let i = core.inner.lock();
        if base.is_some_and(|b| b != i.head) {
            return Err(Error::Stale);
        }
        let snapshot = Snapshot::new(core, &i.stack, i.head, i.count);
        drop(i);
        Ok(Writer { snapshot, pages: HashMap::new(), spilled: Stack::default(), spill_at: core.store.cfg.spill_bytes, room: Some(room), wait, _turn: turn, db: self.clone() })
    }

    /// Returns once `version` and all before it are in object storage: the acknowledgement.
    pub async fn durable(&self, version: Version) -> Result<()> {
        self.0.core.durable(version).await
    }

    /// Resolves when the database can't go on here (taken over, or a write of unknown fate):
    /// drop it and tell its clients to try again.
    pub async fn lost(&self) {
        let _ = self.0.core.lost.subscribe().wait_for(Option::is_some).await;
    }

    /// Resolves when no layers are being written or merged. Wait for it before closing a database that
    /// nobody uses: a large import that is closed at once stays in many layers, and the next wake-up
    /// has to read an index of each. Requests that come meanwhile are served as ever.
    pub async fn settled(&self) {
        let core = &self.0.core;
        merge::tend(core);
        loop {
            let ended = core.relief.notified();
            if core.usable().is_err() || !core.flushing.load(SeqCst) && !core.merging.load(SeqCst) {
                return;
            }
            ended.await;
        }
    }

    /// Store what the log holds of it and forget it. Waits for the writer, and for a merge that is
    /// at work; snapshots stay good.
    pub async fn close(&self) -> Result<()> {
        self.close_in(false).await
    }

    /// As [`Db::close`], for a node that goes down: a merge at work is given up.
    pub async fn close_soon(&self) -> Result<()> {
        self.close_in(true).await
    }

    /// Bytes in object storage once it was closed: of its own making, and all it needs, history
    /// included ([`tenant_log::Log::stored_bytes`], without asking).
    pub fn stored_bytes(&self) -> Option<(u64, u64)> {
        *self.0.core.stored.lock()
    }

    /// What it needs of its own making by now, with so much history, though it's open ([`tenant_log::Tenant::stores_now`]).
    pub fn own_now(&self, history: Duration) -> Option<u64> {
        self.0.core.tenant.try_read().ok()?.as_ref()?.stores_now(history)
    }

    /// How far back it is to go at most: what [`Db::stored_bytes`] counts ([`tenant_log::Tenant::keeps`]).
    pub fn keeps(&self, history: Duration) {
        if let Some(t) = self.0.core.tenant.try_read().ok().as_ref().and_then(|t| t.as_ref()) {
            t.keeps(history);
        }
    }

    async fn close_in(&self, hurry: bool) -> Result<()> {
        let core = &self.0.core;
        core.hurry.fetch_or(hurry, Relaxed);
        core.closing.send_replace(true);
        core.relief.notify_waiters();
        let _turn = core.turn.acquire().await.map_err(|_| Error::Closed)?;
        core.turn.close();
        let mut tasks = std::mem::take(&mut *core.tasks.lock());
        while tasks.join_next().await.is_some() {}
        if let Some(e) = core.lost.borrow().clone() {
            return Err(e);
        }
        core.last.store(true, Relaxed);
        // The next wake-up replays a little from the manifest, which has it: no write now, and one
        // layer for many wake-ups.
        let rests = core.rests().await?;
        let named = core.inner.lock().named;
        while !rests && merge::flush(core, true).await? {}
        core.forget();
        let stack = core.inner.lock().stack.clone();
        // One that nobody wrote stays as it is, with what is known of its wake-ups.
        let used = !rests && (named || !core.first.lock().is_empty() || stack.covered() > core.found);
        let tenant = core.tenant.write().await.take().ok_or(Error::Closed)?;
        let state = used.then(|| core.state(&stack, Vec::new()));
        #[cfg(debug_assertions)]
        core.agrees(state.as_ref().map(|s| (s, &*stack)), true);
        *core.stored.lock() = Some(tenant.close_with(state).await?);
        Ok(())
    }
}

/// A database that is being opened.
struct Begun {
    stack: Stack,
    tasks: JoinSet<()>,
    ready: oneshot::Sender<Arc<Core>>,
}

fn begin(store: &Arc<Store>, state: &tenant_log::State) -> Result<Begun> {
    let of = State::read(&state.state)?;
    let stack = of.stack()?;
    if stack.covered() != state.covered {
        return Err(Error::Corrupt("the database's state is of another version than its manifest".into()));
    }
    let mut tasks = JoinSet::new();
    let (ready, core) = oneshot::channel();
    tasks.spawn(prime(store.clone(), stack.clone(), of.warm, core));
    Ok(Begun { stack, tasks, ready })
}

/// Fetch the layers' indexes and the blocks the last wake-up read first, all at once.
async fn prime(store: Arc<Store>, stack: Stack, warm: Vec<Warm>, core: oneshot::Receiver<Arc<Core>>) {
    let layers: Vec<Arc<Layer>> = stack.layers().cloned().collect();
    let mut by_size: Vec<&Arc<Layer>> = layers.iter().collect();
    by_size.sort_by_key(|l| l.meta.size - l.meta.inner);
    let store = &store;
    let mut left = EAGER;
    let mut indexes = Vec::new();
    // Where in each object the bytes begin that come with its index.
    let mut tails: Vec<(&Arc<Layer>, u64)> = Vec::new();
    for l in by_size {
        let inner = left.checked_sub(l.meta.size - l.meta.inner);
        left = inner.unwrap_or(0);
        tails.push((l, if l.meta.size <= WHOLE { 0 } else if inner.is_some() { l.meta.inner } else { l.meta.index }));
        indexes.push(async move { _ = store.fetch.index(l, inner.is_some()).await });
    }
    let mut of: Vec<(&Arc<Layer>, Vec<Warm>)> = Vec::new();
    for w in warm {
        let Some(l) = layers.get(w.0 as usize) else { continue };
        match of.iter_mut().find(|(o, _)| Arc::ptr_eq(o, l)) {
            Some((_, blocks)) => blocks.push(w),
            None => of.push((l, vec![w])),
        }
    }
    let tails = &tails;
    let blocks = of.into_iter().map(|(l, blocks)| async move {
        let tail = tails.iter().find(|t| Arc::ptr_eq(t.0, l)).map_or(u64::MAX, |t| t.1);
        let (with_index, apart): (Vec<Warm>, Vec<Warm>) = blocks.into_iter().partition(|w| w.2 >= tail);
        let ranges = |of: &[Warm]| of.iter().map(|w| w.2..w.2 + u64::from(w.3)).collect::<Vec<_>>();
        let mut got = store.fetch.ranges(l, &ranges(&apart), true).await?;
        let index = store.fetch.index(l, true).await?;
        got.extend(store.fetch.ranges(l, &ranges(&with_index), true).await?);
        apart.iter().chain(&with_index).zip(got).map(|(w, got)| Block::new(l, index, w.1, got)).collect::<Result<Vec<_>>>()
    });
    // A failure here is met again, and answered, by the read that needs it.
    let (_, blocks) = tokio::join!(
        futures::stream::iter(indexes).buffer_unordered(64).collect::<()>(),
        futures::future::join_all(blocks)
    );
    let Ok(core) = core.await else { return };
    let (stack, head) = {
        let i = core.inner.lock();
        (i.stack.clone(), i.head)
    };
    let pages = blocks.iter().flatten().flatten().flat_map(|b| b.current(&stack, head)).collect();
    core.keep(head, pages, false);
}

/// A block as it was read. The bytes' [`Got`] lives until its pages are in the cache.
struct Block {
    layer: Arc<Layer>,
    number: u32,
    pages: Vec<u32>,
    raw: Vec<u8>,
    got: Got,
}

impl Block {
    fn new(layer: &Arc<Layer>, index: &Index, number: u32, got: Got) -> Result<Self> {
        let pages: Vec<u32> = index.pages_of(number).collect();
        let raw = unpack(&got.data, pages.len(), &layer.meta)?;
        Ok(Self { layer: layer.clone(), number, pages, raw, got })
    }

    fn image(&self, slot: usize) -> &[u8] {
        &self.raw[slot * PAGE..][..PAGE]
    }

    /// Its pages that are the database's at version `at`, as they are here.
    fn current(&self, stack: &Stack, at: Version) -> Pages {
        let mut deltas = Vec::new();
        let mut out = Vec::new();
        for (slot, page) in self.pages.iter().enumerate() {
            deltas.clear();
            let found = stack.find(*page, at, &mut deltas);
            let here = matches!(found, Found::In { layer, block, .. } if block == self.number && Arc::ptr_eq(&layer, &self.layer));
            if here && deltas.is_empty() {
                out.push((*page, Bytes::copy_from_slice(self.image(slot))));
            }
        }
        out
    }
}

impl Core {
    pub fn usable(&self) -> Result<()> {
        if let Some(e) = &*self.lost.borrow() {
            return Err(e.clone());
        }
        if *self.closing.borrow() { Err(Error::Closed) } else { Ok(()) }
    }

    /// Run something for as long as the database is open.
    pub fn spawn(&self, f: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self.tasks.lock();
        while tasks.try_join_next().is_some() {}
        if !*self.closing.borrow() {
            tasks.spawn(f);
        }
    }

    /// Nothing goes on here after `e`: what was written last may or may not be stored.
    fn fail(&self, e: Error) -> Error {
        self.lost.send_if_modified(|lost| {
            let first = lost.is_none();
            if first {
                *lost = Some(e.clone());
            }
            first
        });
        self.relief.notify_waiters();
        e
    }

    fn in_memory(&self) -> usize {
        self.inner.lock().stack.in_memory()
    }

    /// Lay what the log has after the stored state over it. Of much, as when an earlier moment is opened, only so much is in memory at a
    /// time: the rest goes to layers on the way. `refs`: what that state names.
    async fn replay(self: &Arc<Self>, frames: &mut BoxStream<'static, tenant_log::Result<tenant_log::Frame>>, refs: &[String]) -> Result<()> {
        let mut wrote = false;
        while let Some(f) = frames.next().await {
            let f = f?;
            let frame = frame::decode(&f.payload)?;
            {
                let i = &mut *self.inner.lock();
                if f.lsn != i.head + 1 {
                    return Err(Error::Corrupt(format!("the log goes on with commit {} after {}", f.lsn, i.head)));
                }
                let count = replay(Arc::make_mut(&mut i.stack), f.lsn, i.count, frame)?;
                (i.head, i.count, i.durable, i.durable_count) = (f.lsn, count, f.lsn, count);
                self.count(i.stack.in_memory(), None);
            }
            // (Each time only what lies below the next large commit's layers.)
            while self.in_memory() > merge::LEFT * self.store.cfg.flush_bytes {
                merge::write_out(self).await?;
                wrote = true;
            }
        }
        {
            let i = &mut *self.inner.lock();
            let stack = Arc::make_mut(&mut i.stack);
            if stack.runs.first().is_none_or(|r| r.mem().is_none()) {
                stack.runs.insert(0, Run::Mem(Arc::default()));
            }
            // Its last owner died in the middle of a large commit, or its client went away and nothing was stored since.
            let has: HashSet<&String> = stack.layers().map(|l| &l.meta.key).collect();
            i.named = refs.iter().any(|k| !has.contains(k));
        }
        if wrote {
            // Once, and not before: which of the names in the stored state are a commit's layers is known when all of them are replayed.
            self.publish(&Stack::clone).await?;
        }
        Ok(())
    }

    async fn watch(&self) {
        let mut closing = self.closing.subscribe();
        let tenant = self.tenant.read().await;
        let Some(t) = tenant.as_ref() else { return };
        tokio::select! {
            _ = t.fenced() => { self.fail(Error::Fenced); }
            _ = closing.wait_for(|c| *c) => {}
        }
    }

    /// Keep nothing in memory for it from now on.
    fn forget(&self) {
        {
            // Whoever holds this may be putting pages in the cache.
            let _i = self.inner.lock();
            self.closing.send_replace(true);
        }
        self.relief.notify_waiters();
        self.store.pages.truncate(self.uid, 0);
        self.store.open.lock().remove(&self.uid);
    }

    pub async fn durable(&self, version: Version) -> Result<()> {
        {
            let i = self.inner.lock();
            if version <= i.durable {
                return Ok(());
            }
            if version > i.head {
                return Err(Error::Invalid(format!("there is no version {version}")));
            }
        }
        let tenant = self.tenant.read().await;
        tenant.as_ref().ok_or(Error::Closed)?.durable(version).await.map_err(|e| self.fail(e.into()))?;
        let mut i = self.inner.lock();
        while let Some((v, count)) = i.waiting.front().copied().filter(|w| w.0 <= version) {
            (i.durable, i.durable_count) = (v, count);
            i.waiting.pop_front();
        }
        Ok(())
    }

    pub async fn new_key(&self) -> Result<String> {
        Ok(self.tenant.read().await.as_ref().ok_or(Error::Closed)?.new_key("layer"))
    }

    /// Whether everything is in the stored manifest, and little enough of it is still to go to a layer.
    async fn rests(&self) -> Result<bool> {
        let head = self.inner.lock().head;
        self.durable(head).await?;
        let tenant = self.tenant.read().await;
        let tenant = tenant.as_ref().ok_or(Error::Closed)?;
        let i = self.inner.lock();
        Ok(tenant.rests() && tenant.backlog().0 <= ASLEEP && i.pending.is_empty() && !i.named && i.stack.covered() <= i.published)
    }

    /// Change the stack, in the manifest first. `edit` is asked twice: commits go on meanwhile. An error ends the open
    /// database, except [`Error::Closed`]. What was committed stays in the log, and that decides what its clients hear.
    pub async fn publish(&self, edit: &(dyn Fn(&Stack) -> Stack + Send + Sync)) -> Result<()> {
        let _one = self.publishing.lock().await;
        // The one before may have ended this: what is here now may name what was let go of.
        self.usable_for_writer()?;
        let (next, pending) = {
            let mut i = self.inner.lock();
            // (Before it's stored: this may end halfway.)
            i.named |= !i.pending.is_empty();
            (edit(&i.stack), i.pending.clone())
        };
        let named = !pending.is_empty();
        let covered = next.covered();
        self.durable(covered).await?;
        if !self.last.load(Relaxed) {
            let state = self.state(&next, pending);
            // The log names layers that this state isn't made of yet.
            let made_of: HashSet<&String> = next.stored().iter().filter_map(Run::layer).chain(&next.parts).map(|l| &l.meta.key).collect();
            let ahead = state.refs.iter().filter(|k| !made_of.contains(k)).cloned().collect();
            #[cfg(debug_assertions)]
            self.agrees(Some((&state, &next)), false);
            let tenant = self.tenant.read().await;
            let tenant = tenant.as_ref().ok_or(Error::Closed)?;
            let advanced = tenant.advance_ahead(state, ahead).await;
            // It may be stored, and only the answer lost. Then what it let go of may be deleted at any moment, and the
            // next state would name it again: go on from what is stored, not from here.
            advanced.map_err(|e| self.fail(e.into()))?;
        }
        let mut i = self.inner.lock();
        i.stack = Arc::new(edit(&i.stack));
        (i.published, i.named) = (covered, named);
        self.count(i.stack.in_memory(), None);
        drop(i);
        self.relief.notify_waiters();
        Ok(())
    }

    /// What the manifest says of `stack`. `refs`: layers that it isn't made of yet. **It names every layer it's made of and every one
    /// that a commit after it names; and never one that a state before it let go of**, stored or not, as that may be deleted. Every
    /// state of an open database comes from here.
    fn state(&self, stack: &Stack, mut refs: Vec<String>) -> tenant_log::State {
        refs.extend(stack.layers().filter(|l| l.meta.data.is_none()).map(|l| l.meta.key.clone()));
        let stored = Stack { runs: stack.stored().to_vec(), parts: stack.parts.clone(), ..Default::default() };
        let layers: Vec<&Arc<Layer>> = stored.layers().collect();
        let mut warm = Vec::new();
        for page in self.first.lock().iter() {
            let Found::In { layer, block, .. } = stored.find(*page, Version::MAX, &mut Vec::new()) else { continue };
            let Some(number) = layers.iter().position(|l| Arc::ptr_eq(l, &layer)) else { continue };
            let Some(index) = layer.index.get().filter(|_| layer.meta.data.is_none()) else { continue };
            let e = index.extent(block);
            let entry = (number as u32, block, e.start, (e.end - e.start) as u32);
            if warm.len() < WARM_BLOCKS && !warm.contains(&entry) {
                warm.push(entry);
            }
        }
        let state = State {
            v: crate::stack::FORMAT,
            base: stack.base,
            count: stack.base_count,
            runs: stored.runs.iter().filter_map(Run::layer).map(|l| l.meta.clone()).collect(),
            parts: stored.parts.iter().map(|l| l.meta.clone()).collect(),
            warm,
        };
        tenant_log::State { state: serde_json::to_value(state).expect("plain data"), covered: stack.covered(), refs }
    }

    /// Whether what is stored from now on, `state` of a stack or else the one before, is as [`Core::state`] says. If not the process ends:
    /// most states are stored by tasks whose panic nobody would hear of. (rv-kv's, from kv-store.)
    #[cfg(debug_assertions)]
    fn agrees(&self, state: Option<(&tenant_log::State, &Stack)>, last: bool) {
        let missing = |of: &mut dyn Iterator<Item = &Arc<Layer>>, named: &HashSet<String>| -> Vec<String> {
            of.filter(|l| l.meta.data.is_none() && !named.contains(&l.meta.key)).map(|l| l.meta.key.clone()).collect()
        };
        let mut n = self.names.lock();
        if let Some((s, stack)) = state {
            let new: HashSet<String> = s.refs.iter().cloned().collect();
            let back: Vec<_> = new.intersection(&n.gone).collect();
            if !back.is_empty() {
                self.disagrees(&format!("a state up to {} names again what one before it let go of: {back:?}", s.covered));
            }
            let own = missing(&mut stack.stored().iter().filter_map(Run::layer).chain(&stack.parts), &new);
            if !own.is_empty() {
                self.disagrees(&format!("a state up to {} doesn't name what it's made of: {own:?}", s.covered));
            }
            let old = std::mem::replace(&mut n.named, new);
            let gone: Vec<String> = old.difference(&n.named).cloned().collect();
            n.gone.extend(gone);
            n.covered = s.covered;
        }
        // By what was committed, not by what is said to be pending.
        let now = self.inner.lock().stack.clone();
        let mut later = now.runs.iter().filter_map(Run::layer).filter(|l| l.meta.to > n.covered).peekable();
        // (The history has to keep the names for a commit after it, which a close can't say: `advance_ahead`.)
        if last && state.is_some() && later.peek().is_some() {
            self.disagrees(&format!("a close stores a state up to {}, with a large commit after it", n.covered));
        }
        let missing = missing(&mut later, &n.named);
        if !missing.is_empty() {
            self.disagrees(&format!("the state up to {} doesn't name what a commit after it does: {missing:?}", n.covered));
        }
    }

    #[cfg(debug_assertions)]
    fn disagrees(&self, how: &str) -> ! {
        // (Not `eprintln`: a test would keep that to itself.)
        let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("{}: {how}\n", self.id).as_bytes());
        std::process::abort()
    }

    fn cached(&self, page: u32, at: Version) -> Option<Bytes> {
        let (from, image) = self.store.pages.get(self.uid, page)?;
        (from <= at).then_some(image)
    }

    /// Cache images read at version `at`, those that are still the newest.
    fn keep(&self, at: Version, pages: Pages, asked: bool) {
        let i = self.inner.lock();
        if *self.closing.borrow() {
            return;
        }
        for (page, image) in pages {
            if i.stack.is_newest(page, at) {
                self.store.pages.put(self.uid, page, at, image, asked);
            }
        }
    }

    /// The pages of `stack` at version `at`: `None` for one that nobody wrote. And whether all
    /// were on this node already. Doesn't ask the memory cache.
    pub async fn images(&self, stack: &Stack, at: Version, pages: &[u32], how: How) -> Result<(Vec<Option<Bytes>>, bool)> {
        let found = loop {
            let mut unknown: Vec<Arc<Layer>> = Vec::new();
            let mut found = Vec::with_capacity(pages.len());
            for page in pages {
                let mut deltas = Vec::new();
                match stack.find(*page, at, &mut deltas) {
                    Found::Unknown(l) if unknown.iter().any(|u| Arc::ptr_eq(u, &l)) => {}
                    Found::Unknown(l) => unknown.push(l),
                    f => found.push((f, deltas)),
                }
            }
            if unknown.is_empty() {
                break found;
            }
            try_join_all(unknown.iter().map(|l| self.store.fetch.index(l, how != How::Merge))).await?;
        };

        let mut wanted: Vec<(Arc<Layer>, Vec<u32>)> = Vec::new();
        let mut place: HashMap<(u128, u32), usize> = HashMap::new();
        for (f, _) in &found {
            let Found::In { layer, block, .. } = f else { continue };
            if place.insert((layer.hash, *block), 0).is_some() {
                continue;
            }
            match wanted.iter_mut().find(|(l, _)| l.hash == layer.hash) {
                Some((_, blocks)) => blocks.push(*block),
                None => wanted.push((layer.clone(), vec![*block])),
            }
        }
        let read = wanted.iter().map(|(layer, blocks)| async move {
            let index = self.store.fetch.index(layer, false).await?;
            let ranges: Vec<_> = blocks.iter().map(|b| index.extent(*b)).collect();
            let got = self.store.fetch.ranges(layer, &ranges, how != How::Merge).await?;
            blocks.iter().zip(got).map(|(b, got)| Block::new(layer, index, *b, got)).collect::<Result<Vec<_>>>()
        });
        let blocks: Vec<Block> = try_join_all(read).await?.into_iter().flatten().collect();
        for (i, b) in blocks.iter().enumerate() {
            place.insert((b.layer.hash, b.number), i);
        }

        let mut out = Vec::with_capacity(pages.len());
        for (f, deltas) in found {
            let base = match &f {
                Found::Image(image) if deltas.is_empty() => Some(image.clone()),
                Found::Zero if deltas.is_empty() => None,
                f => {
                    let mut image = match f {
                        Found::Image(image) => image.to_vec(),
                        Found::In { layer, block, slot } => blocks[place[&(layer.hash, *block)]].image(*slot).to_vec(),
                        Found::Zero | Found::Unknown(_) => vec![0; PAGE],
                    };
                    for d in deltas.iter().rev() {
                        frame::apply(&mut image, d)?;
                    }
                    Some(Bytes::from(image))
                }
            };
            out.push(base);
        }
        let hit = blocks.iter().all(|b| b.got.hit);
        if how != How::Merge {
            let beside = blocks.iter().flat_map(|b| b.current(stack, at)).collect();
            self.keep(at, beside, false);
            // Copies: an image from the log would keep its whole commit in memory.
            let asked = pages.iter().zip(&out).filter_map(|(p, i)| Some((*p, Bytes::copy_from_slice(i.as_ref()?)))).collect();
            self.keep(at, asked, how == How::Asked);
        }
        Ok((out, hit))
    }

    /// Leave to have so many more pages on their way ahead of scans.
    fn room_ahead(&self, pages: usize) -> Option<[OwnedSemaphorePermit; 2]> {
        let of = |s: &Arc<Semaphore>| s.clone().try_acquire_many_owned(pages as u32).ok();
        Some([of(&self.ahead)?, of(&self.store.ahead)?])
    }

    /// Remember what a wake-up reads first.
    fn note(&self, page: u32) {
        if self.first_full.load(Relaxed) {
            return;
        }
        let mut first = self.first.lock();
        if !first.contains(&page) {
            first.push(page);
            self.first_full.store(first.len() >= FIRST_PAGES, Relaxed);
        }
    }
}

/// A database at one version. Cheap to make and to clone; drop it when the transaction ends (it
/// keeps the version's pages, and what it needs is stored for a day at least, not for ever).
#[derive(Clone)]
pub struct Snapshot {
    core: Arc<Core>,
    stack: Arc<Stack>,
    version: Version,
    count: u32,
    ahead: Arc<Mutex<Ahead>>,
}

impl Snapshot {
    fn new(core: &Arc<Core>, stack: &Arc<Stack>, version: Version, count: u32) -> Self {
        Self { core: core.clone(), stack: stack.clone(), version, count, ahead: Arc::default() }
    }

    pub fn version(&self) -> Version {
        self.version
    }

    /// The database's size in pages at this version.
    pub fn pages(&self) -> u32 {
        self.count
    }

    /// The images of `pages`, in that order. A number past [`Snapshot::pages`] is
    /// [`crate::Error::Invalid`]. Ask for all you know you need at once: they are fetched together.
    pub async fn read(&self, pages: &[u32]) -> Result<Vec<Bytes>> {
        if let Some(p) = pages.iter().find(|p| **p == 0 || **p > self.count) {
            return Err(Error::Invalid(format!("page {p} of a database of {}", self.count)));
        }
        let mut out: Vec<Option<Bytes>> = pages.iter().map(|p| self.core.cached(*p, self.version)).collect();
        let missing: Vec<u32> = pages.iter().zip(&out).filter(|(_, i)| i.is_none()).map(|(p, _)| *p).collect();
        self.follow(pages, !missing.is_empty());
        if !missing.is_empty() {
            let (images, _) = self.core.images(&self.stack, self.version, &missing, How::Asked).await?;
            let mut images = images.into_iter();
            for slot in out.iter_mut().filter(|slot| slot.is_none()) {
                *slot = Some(images.next().flatten().unwrap_or_else(|| Bytes::from_static(&[0; PAGE])));
            }
        }
        let out: Vec<Bytes> = out.into_iter().flatten().collect();
        for (page, image) in pages.iter().zip(&out) {
            self.core.note(*page);
            if is_inner(*page, image) {
                self.ahead.lock().saw(*page, image);
            }
        }
        Ok(out)
    }

    /// Whoever scans asks for the next page only once it has the last: fetch what will come.
    fn follow(&self, pages: &[u32], missed: bool) {
        let mut ahead = self.ahead.lock();
        if let Some(walk) = ahead.step(pages, missed) {
            self.lead(walk);
        }
    }

    /// Fetch ahead of a scan, if it has come near the end of what was fetched.
    fn lead(&self, walk: &mut Walk) {
        let next = walk.at + 1;
        if walk.fetched <= next {
            walk.fetched = next;
        }
        if walk.fetched - next >= walk.depth / 2 && walk.depth > 0 {
            return;
        }
        walk.depth = if walk.depth == 0 { AHEAD } else { (walk.depth * 4).min(FAR_AHEAD) };
        // (Where little memory is, less.)
        let part = PART.min(self.core.store.ahead_pages / 8);
        while walk.fetched < next + walk.depth {
            let pages = walk.way.range(walk.fetched..(next + walk.depth).min(walk.fetched + part), self.count);
            // A busy node or database reads less far ahead: the scan asks again as it goes on.
            let Some(room) = self.core.room_ahead(pages.len()).filter(|_| !pages.is_empty()) else { break };
            walk.fetched += pages.len();
            let missing: Vec<u32> = pages.into_iter().filter(|p| self.core.store.pages.get(self.core.uid, *p).is_none()).collect();
            if missing.is_empty() {
                continue;
            }
            let s = self.clone();
            self.core.spawn(async move {
                // The read that needs one of them meets the error again.
                let _ = s.core.images(&s.stack, s.version, &missing, How::Ahead).await;
                drop(room);
            });
        }
        // Where the way goes on after this inner page's children, the ones beside it say.
        if let Way::Children { pages, after, reading } = &mut walk.way
            && pages.len() < next + 2 * walk.depth
            && !after.is_empty()
            && !*reading
        {
            *reading = true;
            let inner: Vec<u32> = after.drain(..(walk.depth / 256 + 1).min(after.len())).collect();
            let (s, number) = (self.clone(), walk.number);
            self.core.spawn(async move {
                let Ok((images, _)) = s.core.images(&s.stack, s.version, &inner, How::Ahead).await else { return };
                let mut ahead = s.ahead.lock();
                let Some(walk) = ahead.walks.iter_mut().find(|w| w.number == number) else { return };
                if let Way::Children { pages, reading, .. } = &mut walk.way {
                    pages.extend(inner.iter().zip(&images).filter_map(|(p, i)| Some(children(*p, i.as_ref()?))).flatten());
                    *reading = false;
                    s.lead(walk);
                }
            });
        }
    }
}

/// Notices scans. SQLite asks for one page after the other, but a b-tree's inner page says which
/// leaves come next.
#[derive(Default)]
struct Ahead {
    /// The inner pages read last, the newest first.
    inner: VecDeque<(u32, Bytes)>,
    /// What may be scans, that which was read last first.
    walks: VecDeque<Walk>,
    number: u64,
}

/// Reads that follow one another.
struct Walk {
    number: u64,
    way: Way,
    /// How far along its way it is, how many pages it was asked for there at once, and in how many
    /// steps it came.
    at: usize,
    asked: usize,
    steps: u32,
    /// How far along its way pages were fetched ahead, and how far that should be. 0: not a scan yet.
    fetched: usize,
    depth: usize,
}

enum Way {
    /// The leaves of a b-tree, and the inner pages whose children come after these.
    Children { pages: Vec<u32>, after: VecDeque<u32>, reading: bool },
    /// One after the other from this page on: a long value, or a table written in one go.
    File(u32),
}

impl Way {
    fn range(&self, of: std::ops::Range<usize>, count: u32) -> Vec<u32> {
        match self {
            Way::Children { pages, .. } => pages[of.start.min(pages.len())..of.end.min(pages.len())].iter().copied().filter(|p| (1..=count).contains(p)).collect(),
            Way::File(first) => (u64::from(*first) + of.start as u64..u64::from(*first) + of.end as u64).take_while(|p| *p <= count.into()).map(|p| p as u32).collect(),
        }
    }

    fn find(&self, page: u32, within: std::ops::RangeInclusive<usize>) -> Option<usize> {
        match self {
            Way::Children { pages, .. } => {
                let (from, to) = (*within.start(), (within.end() + 1).min(pages.len()));
                pages.get(from..to)?.iter().position(|p| *p == page).map(|i| from + i)
            }
            Way::File(first) => page.checked_sub(*first).map(|i| i as usize).filter(|i| within.contains(i)),
        }
    }
}

impl Ahead {
    fn saw(&mut self, page: u32, image: &Bytes) {
        if self.inner.front().is_none_or(|(p, _)| *p != page) {
            self.inner.retain(|(p, _)| *p != page);
            self.inner.push_front((page, image.clone()));
            self.inner.truncate(INNER);
        }
    }

    /// Somebody reads `asked`, wanting the first now and guessing the others; `missed`: not all were
    /// in memory. Answers with the scan that this is a step of.
    fn step(&mut self, asked: &[u32], missed: bool) -> Option<&mut Walk> {
        let page = *asked.first()?;
        // A tree knows the way better than the file, where another table's pages may lie between.
        let mut new = None;
        let found = self.find(page, true).or_else(|| {
            new = missed.then(|| self.way_from(page));
            if matches!(new, Some((Way::Children { .. }, _))) { None } else { self.find(page, false) }
        });
        let Some((i, at)) = found else {
            if let Some((way, at)) = new {
                self.number += 1;
                self.walks.push_front(Walk { number: self.number, way, at, asked: asked.len(), steps: 0, fetched: 0, depth: 0 });
                self.walks.truncate(WALKS);
            }
            return None;
        };
        if at == self.walks[i].at {
            return None;
        }
        let mut w = self.walks.remove(i).expect("just found");
        (w.at, w.asked, w.steps) = (at, asked.len(), w.steps + 1);
        // Two leaves of one inner page are a scan. Two pages near each other in the file aren't yet.
        let enough = if matches!(w.way, Way::File(_)) { 2 } else { 1 };
        let scan = w.depth > 0 || w.steps >= if missed { enough } else { 4 };
        w.trim();
        self.walks.push_front(w);
        self.walks.front_mut().filter(|_| scan)
    }

    /// The walk that `page` is on, not far from where that has come, and where on it.
    fn find(&self, page: u32, tree: bool) -> Option<(usize, usize)> {
        self.walks.iter().enumerate().filter(|(_, w)| matches!(w.way, Way::File(_)) != tree).find_map(|(i, w)| {
            // Whoever got several pages at once goes on after those.
            let slack = if tree { 1 } else { 31 };
            Some((i, w.way.find(page, w.at..=(w.at + w.asked).max(w.fetched) + slack)?))
        })
    }

    /// Where somebody who begins with `page` would go on, and where on that way it is.
    fn way_from(&self, page: u32) -> (Way, usize) {
        let above = |page: u32| {
            self.inner.iter().find_map(|(n, image)| {
                let pages = children(*n, image);
                let at = pages.iter().position(|c| *c == page)?;
                Some((*n, pages, at))
            })
        };
        let Some((parent, pages, at)) = above(page) else { return (Way::File(page), 0) };
        let after = above(parent).map_or_else(VecDeque::new, |(_, beside, i)| beside[i + 1..].iter().copied().collect());
        (Way::Children { pages, after, reading: false }, at)
    }
}

impl Walk {
    /// Forget the pages long passed.
    fn trim(&mut self) {
        if let Way::Children { pages, .. } = &mut self.way
            && self.at > 4 * FAR_AHEAD
        {
            pages.drain(..self.at);
            self.fetched = self.fetched.saturating_sub(self.at);
            self.at = 0;
        }
    }
}

/// The one write transaction. Dropping it is the rollback.
pub struct Writer {
    snapshot: Snapshot,
    /// Its changes that are in memory, over those in layers of its own.
    pages: HashMap<u32, Bytes>,
    spilled: Stack,
    spill_at: usize,
    /// What it waited for, of what commits in memory may take (`room.rs`), and how long it waits for more.
    room: Option<Hold>,
    wait: Duration,
    _turn: OwnedSemaphorePermit,
    db: Db,
}

impl Writer {
    /// What the transaction started from (without its own writes).
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// As [`Snapshot::read`], with what was [`Writer::put`] so far. Pages the transaction added
    /// can be read once put.
    pub async fn read(&self, pages: &[u32]) -> Result<Vec<Bytes>> {
        let mut out: Vec<Option<Bytes>> = pages.iter().map(|p| self.pages.get(p).cloned()).collect();
        if !self.spilled.runs.is_empty() {
            let missing: Vec<usize> = (0..pages.len()).filter(|i| out[*i].is_none()).collect();
            let asked: Vec<u32> = missing.iter().map(|i| pages[*i]).collect();
            let (images, _) = self.snapshot.core.images(&self.spilled, 0, &asked, How::Merge).await?;
            for (i, image) in missing.into_iter().zip(images) {
                out[i] = image;
            }
        }
        let missing: Vec<usize> = (0..pages.len()).filter(|i| out[*i].is_none()).collect();
        let asked: Vec<u32> = missing.iter().map(|i| pages[*i]).collect();
        for (i, image) in missing.into_iter().zip(self.snapshot.read(&asked).await?) {
            out[i] = Some(image);
        }
        Ok(out.into_iter().flatten().collect())
    }

    /// Hand in changed pages before the commit, so that a transaction may be larger than memory.
    /// A page put again replaces the earlier one.
    pub async fn put(&mut self, pages: Pages) -> Result<()> {
        for (page, image) in pages {
            if page == 0 || image.len() != PAGE {
                return Err(Error::Invalid(format!("page {page} with {} bytes", image.len())));
            }
            if page > MAX_PAGES {
                return Err(Error::TooBig);
            }
            self.pages.insert(page, image);
            if self.pages.len() * PAGE >= self.spill_at {
                self.spill().await?;
            }
        }
        Ok(())
    }

    /// Write the changes to a layer of the transaction's own.
    async fn spill(&mut self) -> Result<()> {
        let core = &self.snapshot.core;
        core.usable_for_writer()?;
        let mut pages: Pages = self.pages.iter().map(|(p, i)| (*p, i.clone())).collect();
        pages.sort_unstable_by_key(|p| p.0);
        let layer = merge::write_pages(core, pages).await?;
        self.spilled.runs.insert(0, Run::Layer(layer));
        self.pages.clear();
        // Fewer, larger layers for a transaction that turns out large.
        self.spill_at = (self.spill_at * 2).min(core.store.cfg.spill_bytes * 8);
        Ok(())
    }

    /// The transaction's last pages and the database's new size in pages. When this returns the
    /// next writer goes on from [`Commit::version`]; the client hears of it after [`Db::durable`].
    pub async fn commit(mut self, pages: Pages, count: u32) -> Result<Commit> {
        if count > MAX_PAGES {
            return Err(Error::TooBig);
        }
        if let Some((p, _)) = pages.iter().find(|p| p.0 > count) {
            return Err(Error::Invalid(format!("page {p} of a database of {count}")));
        }
        self.put(pages).await?;
        // Pages handed in earlier, which the transaction then cut off.
        self.pages.retain(|p, _| *p <= count);
        let core = self.snapshot.core.clone();
        let was = self.snapshot.count;
        let mut naming = None;
        let mut changed: Pages = Vec::new();
        let frame = if self.spilled.runs.is_empty() {
            changed = self.pages.drain().map(|(p, i)| (p, Bytes::copy_from_slice(&i))).collect();
            changed.sort_unstable_by_key(|p| p.0);
            let mut e = Encoder::new(count);
            for (page, image) in &changed {
                // The writer is alone, so what is cached is what this commit changes.
                let old = (*page <= was).then(|| core.store.pages.get(core.uid, *page)).flatten();
                e.page(*page, old.as_ref().map(|o| &o.1[..]), image);
            }
            e.finish()
        } else {
            if !self.pages.is_empty() {
                self.spill().await?;
            }
            let layers: Vec<_> = self.spilled.layers().map(|l| l.meta.clone()).collect();
            core.inner.lock().pending = layers.iter().map(|m| m.key.clone()).collect();
            naming = Some(Pending { core: core.clone(), committed: false });
            core.publish(&Stack::clone).await?;
            frame::encode_layers(&Spilled { count, layers })
        };
        let decoded = frame::decode(&frame)?;
        let mut room = self.room.take();
        if let (frame::Frame::Pages { pages, .. }, Some(has)) = (&decoded, room.take()) {
            room = Some(core.enough(has, Mem::takes(pages), Instant::now() + self.wait).await?);
        }
        let tenant = core.tenant.read().await;
        let tenant = tenant.as_ref().ok_or(Error::Closed)?;
        tenant.ready().await.map_err(|e| core.fail(e.into()))?;
        core.usable_for_writer()?;
        #[cfg(debug_assertions)]
        {
            let named = core.names.lock();
            if let Some(l) = self.spilled.layers().find(|l| !named.named.contains(&l.meta.key)) {
                core.disagrees(&format!("a commit names {}, and the state up to {} doesn't", l.meta.key, named.covered));
            }
        }

        let mut i = core.inner.lock();
        let version = tenant.append(&[&frame]).map_err(|e| core.fail(e.into()))?;
        if version != i.head + 1 {
            return Err(core.fail(Error::Corrupt(format!("commit {version} came after {}", i.head))));
        }
        match decoded {
            frame::Frame::Pages { pages, .. } => {
                if count < was {
                    core.store.pages.truncate(core.uid, count);
                }
                i.stack.runs[0].mem().expect("commits go to the first run").commit(version, was, count, pages);
                for (page, image) in changed {
                    core.store.pages.put(core.uid, page, version, image, true);
                }
            }
            frame::Frame::Layers(_) => {
                let mut stack = Stack::clone(&i.stack);
                if stack.runs[0].mem().is_some_and(|m| m.size().commits == 0) {
                    stack.runs.remove(0);
                }
                // The layers themselves, not the frame's: their indexes are known.
                let layers: Vec<_> = self.spilled.layers().cloned().collect();
                stack.commit(&layers, version, was, count);
                stack.runs.insert(0, Run::Mem(Arc::new(Mem::default())));
                i.stack = Arc::new(stack);
                i.pending.clear();
                naming.iter_mut().for_each(|p| p.committed = true);
                core.store.pages.truncate(core.uid, 0);
            }
        }
        (i.head, i.count) = (version, count);
        i.waiting.push_back((version, count));
        core.count(i.stack.in_memory(), room);
        drop(i);
        core.filled();
        merge::tend(&self.db.0.core);
        Ok(Commit { version, bytes: frame.len() })
    }
}

/// A commit's own layers are named in the manifest before it's in the log. If it never gets there, because the client went
/// away, nobody needs them: they are named no longer, and the database can rest.
struct Pending {
    core: Arc<Core>,
    committed: bool,
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        self.core.inner.lock().pending.clear();
        // (Otherwise the close sees to it, or whoever opens it next.)
        if self.core.usable().is_ok() && tokio::runtime::Handle::try_current().is_ok() {
            merge::tend(&self.core);
        }
    }
}

impl Core {
    /// The writer may finish while the database is closing.
    fn usable_for_writer(&self) -> Result<()> {
        self.lost.borrow().clone().map_or(Ok(()), Err)
    }
}

/// A commit in the log, not yet necessarily in object storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Commit {
    pub version: Version,
    /// Bytes it added to the log.
    pub bytes: usize,
}
