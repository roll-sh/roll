//! One log a node for many tenants, with object storage as the source of truth
//! (docs/databases/README.md, "tenant-log").
//!
//! ```text
//! dblog/seg/<node>.<random>/<seq>.zst   segments: frames of many tenants, or a fence
//! dblog/idx/<node>.<random>/<seq>.zst   what 256 segments hold, by tenant
//! dblog/t/<tenant>/manifest.json        state, frames after it, history, owner
//! dblog/t/<tenant>/o/…                  the product's own immutable objects
//! dblog/t/<tenant>/h/…                  the log's own: frames and states kept for the tenant
//! dblog/t/<tenant>/b/<child>            a branch was made from it
//! ```
//!
//! # Who may commit
//!
//! Every process writes a log of its own, numbered create-only objects without gaps: segment `s`
//! may be started before `s - 1` is stored (four at a time), but a frame is acknowledged only when
//! every segment up to its own is resolved, in order, and every frame of its tenant before it is
//! stored. An upload whose answer is lost is sent again with the same bytes under the same number
//! until storage says whose they are, so it can't be stored twice or be taken for lost. For the same
//! reason one that takes long may be sent a second time at once: whichever arrives first counts.
//!
//! A new owner B of a tenant
//! 1. swaps the manifest (compare-and-swap): the epoch goes up, B's log is named beside the logs of
//!    the owners before whose frames the manifest doesn't list yet. From here on no manifest write
//!    of an earlier owner A succeeds.
//! 2. creates a **fence**, an object that names the tenant and B's epoch, at the first free number
//!    `k` of A's log.
//! 3. reads the tenant's frames of A's epoch before `k`.
//!
//! *Nothing A acknowledged is lost, and A acknowledges nothing more.* When the fence is created,
//! `k` is free and everything before it exists. A resolves its segments in order, so what it
//! acknowledged is before `k`, where B reads it. To go on A has to resolve `k`: it finds the fence
//! and drops the tenant. What A had in flight behind `k` may be stored, but is after the fence, so
//! neither B nor any later reader counts it, and A never acknowledges it.
//!
//! *The other tenants of A's log notice nothing.* A stores the frames it meant for `k`, without the
//! lost tenant's, under its next number. A reader puts frames in order by their number (they
//! are numbered by tenant) and stops at a gap: a frame after one wasn't acknowledged. This is why
//! a takeover costs one object, however many tenants the old owner has; and takeovers of many
//! tenants of one log at a time share their fences and what they read of it.
//!
//! *A fence keeps its meaning.* The first one in a log that names the tenant with a later epoch than
//! a run of frames ends that run, for every reader, always the same. If B dies before it wrote a
//! manifest that lists the frames, the next owner finds the same ones.
//!
//! A tenant opened twice in one process doesn't need the fence: the process forgets the first
//! handle and what it hadn't uploaded, and waits for what it had.
//!
//! # Branches
//!
//! A branch reads its parent's manifest and the segments its owner wrote since. What was
//! acknowledged before the call is in one of them, whatever the owner does meanwhile: advance (the
//! segments stay for the quarantine) or lose the tenant (the new owner replays the same frames).
//! Only an owner that closes the tenant takes it out of its log's index, so a manifest that was
//! closed meanwhile is read again. The branch's frames out of shared segments are copied into its
//! manifest (or an object if there are many); everything else it shares with its parent by key.
//!
//! # What is kept, and for whom
//!
//! Segments are shared, so nothing long-lived may point into them. When a tenant advances or closes,
//! its frames in segments are dropped, or, for its history or because its state doesn't cover them
//! yet, copied to storage of its own: into the manifest up to 32 KiB, into an object beyond. So a
//! segment is needed only by tenants that are open (or crashed) and have frames in it their state
//! doesn't cover. What a tenant's retention costs is in its own objects; what a long-open tenant
//! that never advances holds is the segments its frames are in, not the log.
//!
//! [`Log::collect_garbage`] deletes what no manifest names. It must have been unneeded in two passes
//! at least [`LogConfig::quarantine`] apart, and a key a manifest named once is kept for as long
//! after it was dropped ([`manifest::Dropped`]): a branch copies keys out of a manifest it read
//! before, and gives up if it takes longer than half of that. An object a product uploads must be
//! in a state it stores within the quarantine, and a key that left its state never comes back.
//!
//! # What it costs while nothing happens
//!
//! Nothing: there is no task, timer or request unless frames wait to be stored. A tenant that isn't
//! open has no trace in memory.

mod count;
mod gc;
mod manifest;
mod reader;
mod segment;
mod tuning;
mod writer;

use bytes::Bytes;
use manifest::{Manifest, Run, now_ms};
use pg_storage::ObjectVersion;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use tokio::time::Instant;

#[doc(hidden)]
pub use tuning::Tuning;
pub use writer::Log;

/// A position in a tenant's own stream of frames: 1 for its first, no gaps. 0: before any.
pub type Lsn = u64;

/// The biggest frame.
pub const MAX_FRAME: usize = 1 << 30;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Another node opened the tenant since: drop it here at once, acknowledge nothing more.
    #[error("another node took {0} over")]
    Fenced(String),
    #[error("{0} doesn't exist")]
    NotFound(String),
    #[error("{0} exists already")]
    Exists(String),
    /// The moment asked for is older than the history kept, or in the future.
    #[error("{0}")]
    OutOfHistory(String),
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Debug)]
pub struct LogConfig {
    /// The least time between the starts of two uploads while commits keep coming.
    pub min_gap: Duration,
    /// Upload before the gap is over once this much waits. Also what a segment holds, about.
    pub flush_bytes: usize,
    /// Appends wait while more than this isn't stored (object storage is slow).
    pub max_pending_bytes: usize,
    /// How long an object nobody references is kept before it's deleted.
    pub quarantine: Duration,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self { min_gap: Duration::from_millis(50), flush_bytes: 4 << 20, max_pending_bytes: 64 << 20, quarantine: Duration::from_secs(86_400) }
    }
}

/// A tenant's state as its product last stored it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The product's own description (its layers or SSTs, format version, …).
    pub state: serde_json::Value,
    /// Every frame up to here is in `state`.
    pub covered: Lsn,
    /// The keys of all objects `state` needs, a parent's included.
    pub refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub lsn: Lsn,
    /// When it was appended (Unix ms): what a restore to a moment goes by.
    pub at_ms: i64,
    pub payload: Bytes,
}

/// A moment in a tenant's history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum At {
    Now,
    Lsn(Lsn),
    /// The last frame at or before this (Unix ms).
    Ms(i64),
}

/// Requests made to object storage, for metering and the budget's tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub puts: u64,
    pub gets: u64,
    pub deletes: u64,
    pub lists: u64,
    pub bytes_put: u64,
    pub bytes_got: u64,
}

/// What [`Log::open`] found: the stored state, and the frames after it, in order.
pub struct Opened {
    pub tenant: Tenant,
    pub state: State,
    pub replay: futures::stream::BoxStream<'static, Result<Frame>>,
}

impl Log {
    /// Make a tenant. `id` is `<product>/<database id>`. [`Error::Exists`] if there is one, or was
    /// one until a while ago.
    pub async fn create(&self, id: &str, state: State, retention: Duration) -> Result<()> {
        manifest::check_id(id)?;
        let m = Manifest::new(state, now_ms(), retention.as_millis() as i64);
        match self.objects().put_new(&manifest::manifest_key(id), m.json()?).await? {
            Some(_) => Ok(()),
            None => Err(Error::Exists(id.into())),
        }
    }

    /// Take the tenant over: every other node's writes to it fail from here on. If it's open in
    /// this process, that handle is fenced as well.
    pub async fn open(self: &Arc<Self>, id: &str) -> Result<Opened> {
        self.open_with(id, |_| {}).await
    }

    /// Like [`Log::open`]. `found` gets the stored state as soon as it's read, one round trip before
    /// this returns: a product starts to fetch what it will need, and answers nothing from it until
    /// the tenant is open.
    pub async fn open_with(self: &Arc<Self>, id: &str, found: impl FnOnce(&State)) -> Result<Opened> {
        let turn = self.turn(id);
        let _turn = turn.lock.lock().await;
        let mut found = Some(found);
        let mut tries = 0;
        let (claim, mut m, version) = loop {
            let (mut m, version) = manifest::read(self.objects(), id).await?;
            if let Some(found) = found.take() {
                found(&m.state);
            }
            m.epoch += 1;
            m.made = rand::random();
            // Before the swap: a fence of the next owner finds the tenant here.
            let (claim, after) = self.claim(id, m.epoch);
            m.runs.push(Run { log: self.name().into(), after, epoch: m.epoch });
            match self.objects().put_if(&manifest::manifest_key(id), m.json()?, Some(&version)).await {
                Ok(Some(version)) => break (claim, m, version),
                // Someone wrote it meanwhile.
                Ok(None) if tries < 100 => {}
                Err(_) if tries < 5 => tokio::time::sleep(Duration::from_millis(50 << tries)).await,
                Ok(None) => return Err(Error::Storage(anyhow::anyhow!("{id} is being opened over and over"))),
                Err(e) => return Err(e.into()),
            }
            tries += 1;
        };
        let mine = m.runs.pop().expect("just added");
        for run in std::mem::take(&mut m.runs) {
            let new = if run.log == self.name() {
                self.resolved(mine.after).await;
                self.reader(&run.log).read(id, &run).await?
            } else {
                self.reader(&run.log).seal(id, &run, m.epoch).await?
            };
            let end = m.end();
            reader::join(&mut m.pieces, end, new)?;
        }
        m.runs.push(mine);
        self.opened(&claim, &m)?;
        let state = m.state.clone();
        let pieces = m.pieces.iter().filter(|p| p.last > state.covered).cloned().collect();
        let replay = manifest::replay(self.objects().clone(), pieces, state.covered);
        let tenant = Tenant { claim, held: tokio::sync::Mutex::new(Held { m, version }), keys: AtomicU64::new(1) };
        Ok(Opened { tenant, state, replay })
    }

    /// A tenant's manifest with every frame acknowledged before this call, without taking it over.
    async fn look(&self, id: &str) -> Result<Manifest> {
        for _ in 0..20 {
            let (mut m, version) = manifest::read(self.objects(), id).await?;
            let runs = std::mem::take(&mut m.runs);
            let Some(last) = runs.last().cloned() else { return Ok(m) };
            let (mut remote, mut read) = (false, Ok(()));
            for run in runs {
                let end = m.end();
                let new = match self.fresh(id, run.epoch).filter(|_| run.log == self.name()) {
                    // It's open here. What it has stored since the manifest, unless that was
                    // written just now.
                    Some(fresh) if fresh.first().is_none_or(|p| p.first <= end + 1) => fresh,
                    _ => {
                        remote = true;
                        match self.reader(&run.log).read(id, &run).await {
                            Ok(new) => new,
                            Err(e) => {
                                read = Err(e);
                                break;
                            }
                        }
                    }
                };
                reader::join(&mut m.pieces, end, new)?;
            }
            // Closed meanwhile, its frames aren't found by way of the log's index any more.
            if self.objects().version(&manifest::manifest_key(id)).await?.as_ref() != Some(&version) {
                let (now, _) = manifest::read(self.objects(), id).await?;
                if !remote || !now.runs.iter().any(|r| r.epoch == last.epoch) {
                    continue;
                }
            }
            read?;
            return Ok(m);
        }
        Err(Error::Storage(anyhow::anyhow!("{id} changes faster than it can be read")))
    }

    /// A new tenant with `from`'s state at `at`: only a manifest is written (and a note beside
    /// `from`'s; frames of the log beyond 32 KiB go into an object). `from` may be open,
    /// here or elsewhere; what it has acknowledged before the call is in the branch ([`At::Now`]).
    pub async fn branch(&self, from: &str, to: &str, at: At, retention: Duration) -> Result<()> {
        manifest::check_id(to)?;
        let began = Instant::now();
        let parent = self.look(from).await?;
        let (state, state_ms, pieces) = parent.at(self.objects(), from, at).await?;
        let mut m = Manifest::new(state, state_ms, retention.as_millis() as i64);
        m.pieces = pieces;
        m.settle(self.objects(), to, Lsn::MAX).await?;
        self.objects().put(&manifest::child_key(from, to), Bytes::new()).await?;
        let key = manifest::manifest_key(to);
        if self.objects().put_new(&key, m.json()?).await?.is_none() {
            return Err(Error::Exists(to.into()));
        }
        let quarantine = self.config().quarantine;
        if !quarantine.is_zero() && began.elapsed() > quarantine / 2 {
            // What it shares may be gone by now.
            self.objects().delete(&key).await?;
            return Err(Error::Storage(anyhow::anyhow!("branching {from} took too long")));
        }
        Ok(())
    }

    /// The oldest moment [`Log::branch`] can go back to (Unix ms).
    pub async fn oldest_ms(&self, id: &str) -> Result<i64> {
        Ok(manifest::read(self.objects(), id).await?.0.oldest_ms())
    }

    /// History past it goes when the tenant next stores a state, closes, or garbage is collected.
    pub async fn set_retention(&self, id: &str, retention: Duration) -> Result<()> {
        self.edit(id, |m| m.retention_ms = retention.as_millis() as i64).await
    }

    /// Bytes stored for the tenant that no other tenant's manifest shares, and all it needs.
    pub async fn stored_bytes(&self, id: &str) -> Result<(u64, u64)> {
        gc::stored_bytes(self.objects(), id).await
    }

    /// Its objects go with a later [`Log::collect_garbage`], those a branch needs stay.
    pub async fn delete(&self, id: &str) -> Result<()> {
        self.edit(id, |m| {
            let mut dropped = std::mem::take(&mut m.dropped);
            dropped.push(manifest::Dropped { ms: now_ms(), keys: m.keys() });
            // The owner finds a later epoch, as if it had been taken over.
            let epoch = m.epoch + 1;
            *m = Manifest { epoch, deleted_ms: Some(now_ms()), dropped, ..Manifest::new(State::default(), 0, 0) };
        })
        .await?;
        self.evict(id, u64::MAX);
        Ok(())
    }

    /// Change a manifest whoever owns the tenant.
    async fn edit(&self, id: &str, change: impl Fn(&mut Manifest)) -> Result<()> {
        for _ in 0..100 {
            let (mut m, version) = manifest::read(self.objects(), id).await?;
            change(&mut m);
            m.made = rand::random();
            if self.objects().put_if(&manifest::manifest_key(id), m.json()?, Some(&version)).await?.is_some() {
                return Ok(());
            }
        }
        Err(Error::Storage(anyhow::anyhow!("the manifest of {id} changes too fast")))
    }

    /// Delete what no manifest references. One node at a time; the products call it only after
    /// writes, never on a timer over idle tenants. Returns how many objects went. A pass lists
    /// everything and reads every manifest: about $0.45 for a million tenants.
    pub async fn collect_garbage(&self) -> Result<u64> {
        gc::collect(self.objects(), self.config().quarantine).await
    }
}

struct Held {
    m: Manifest,
    /// The stored manifest's.
    version: ObjectVersion,
}

/// An open tenant. Dropping it without [`Tenant::close`] is a crash: the log is replayed.
pub struct Tenant {
    claim: writer::Claim,
    held: tokio::sync::Mutex<Held>,
    keys: AtomicU64,
}

impl Tenant {
    pub fn id(&self) -> &str {
        self.claim.id()
    }

    /// Queue a frame made of `parts`, in order. Doesn't wait; the caller serializes its appends.
    pub fn append(&self, parts: &[&[u8]]) -> Result<Lsn> {
        self.claim.append(parts)
    }

    /// Returns once every frame up to `lsn` is in object storage: only then acknowledge it.
    pub async fn durable(&self, lsn: Lsn) -> Result<()> {
        self.claim.durable(lsn).await
    }

    /// Wait while the log is over `max_pending_bytes`.
    pub async fn ready(&self) -> Result<()> {
        self.claim.ready().await
    }

    /// Resolves when another node took the tenant over (or it was deleted, or opened again, here).
    /// This node finds out when it next writes something.
    pub async fn fenced(&self) {
        self.claim.fenced().await
    }

    /// Where a new object of this tenant goes: a key never used before.
    pub fn new_key(&self, kind: &str) -> String {
        let kind: String = kind.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
        format!("{}{}/o/{kind}-{:x}-{:x}", manifest::TENANTS, self.id(), self.claim.epoch(), self.keys.fetch_add(1, Relaxed))
    }

    /// The product stored its frames up to `state.covered` in objects of its own: from now on they
    /// are replayed from there. The objects must be in object storage already.
    pub async fn advance(&self, state: State) -> Result<()> {
        self.advance_to(state, false).await
    }

    /// Like [`Tenant::advance`], for a state with `refs` that frames after it name. As long as such a
    /// frame can be replayed, so can this state, and what it refers to stays: the history always
    /// keeps it, where it otherwise leaves out states that are close together.
    /// A state that replaces it at the same position has to refer to the same objects.
    pub async fn advance_kept(&self, state: State) -> Result<()> {
        self.advance_to(state, true).await
    }

    async fn advance_to(&self, state: State, keep: bool) -> Result<()> {
        self.durable(state.covered).await?;
        let mut held = self.held.lock().await;
        let (mut m, fresh) = self.current(&held)?;
        if let Err(e) = m.advance(self.log().objects(), self.id(), state).await {
            return Err(self.failed(e).await);
        }
        m.keep |= keep;
        self.write(&mut held, m).await?;
        self.claim.written(fresh, held.m.state.covered);
        Ok(())
    }

    /// The log after `covered`, as far as it's stored: how much a wake-up would replay, in bytes and
    /// in pieces to fetch.
    pub fn backlog(&self) -> (u64, usize) {
        self.claim.backlog()
    }

    /// Wait for everything appended, write the manifest and forget the tenant.
    pub async fn close(self) -> Result<()> {
        self.close_with(None).await
    }

    /// Like [`Tenant::advance`] and then [`Tenant::close`], in one write of the manifest.
    pub async fn close_with(self, state: Option<State>) -> Result<()> {
        self.durable(self.claim.appended()?).await?;
        let mut held = self.held.lock().await;
        let (mut m, _) = self.current(&held)?;
        if let Some(state) = state
            && let Err(e) = m.advance(self.log().objects(), self.id(), state).await
        {
            return Err(self.failed(e).await);
        }
        m.runs.clear();
        m.trim(now_ms());
        if let Err(e) = m.settle(self.log().objects(), self.id(), Lsn::MAX).await {
            return Err(self.failed(e).await);
        }
        self.write(&mut held, m).await?;
        self.claim.closed();
        Ok(())
    }

    fn log(&self) -> &Arc<Log> {
        self.claim.log()
    }

    /// The manifest with every frame stored until now, and how many pieces that added.
    fn current(&self, held: &Held) -> Result<(Manifest, usize)> {
        let (fresh, after) = self.claim.fresh()?;
        let (mut m, n) = (held.m.clone(), fresh.len());
        m.pieces.extend(fresh);
        // What may be deleted already must not be kept again under a later date.
        let quarantine = self.log().config().quarantine.as_millis() as i64;
        m.dropped.retain(|d| d.ms > now_ms() - quarantine);
        m.runs = vec![Run { log: self.log().name().into(), after, epoch: self.claim.epoch() }];
        Ok((m, n))
    }

    /// Why its frames couldn't be read back: long after a takeover this node knows nothing of, the
    /// new owner has them elsewhere and their segments are gone.
    async fn failed(&self, e: anyhow::Error) -> Error {
        match manifest::read_any(self.log().objects(), self.id()).await {
            Ok(now) if now.as_ref().is_none_or(|(m, _)| m.epoch != self.claim.epoch()) => {
                self.claim.lost();
                Error::Fenced(self.id().into())
            }
            _ => e.into(),
        }
    }

    /// Store `m` if this node still owns the tenant.
    async fn write(&self, held: &mut Held, mut m: Manifest) -> Result<()> {
        let key = manifest::manifest_key(self.id());
        let mut tries = 0;
        loop {
            m.made = rand::random();
            match self.log().objects().put_if(&key, m.json()?, Some(&held.version)).await {
                Ok(Some(version)) => {
                    *held = Held { m, version };
                    return Ok(());
                }
                // Someone else wrote it. Either a new owner, or it's still this one's: its retention
                // was changed, or an earlier write of this went through without an answer.
                Ok(None) => match manifest::read_any(self.log().objects(), self.id()).await? {
                    Some((now, version)) if now.epoch == m.epoch && now.deleted_ms.is_none() => {
                        m.retention_ms = now.retention_ms;
                        held.m.retention_ms = now.retention_ms;
                        held.version = version;
                    }
                    _ => {
                        self.claim.lost();
                        return Err(Error::Fenced(self.id().into()));
                    }
                },
                Err(e) if tries >= 5 => return Err(e.into()),
                Err(_) => tokio::time::sleep(Duration::from_millis(50 << tries)).await,
            }
            tries += 1;
        }
    }
}

impl std::fmt::Debug for Tenant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tenant({}, epoch {})", self.id(), self.claim.epoch())
    }
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} at {:?}", self.tenant, self.state)
    }
}
