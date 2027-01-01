//! What a tenant is: its state, the frames after it, and the history a branch can go back to.

use crate::count::Sizes;
use crate::segment::{self, Span, pack, pack_json, unpack, unpack_json};
use crate::tuning::{HashMap, HashSet, Moment, tuning};
use crate::{At, Error, Lsn, Newer, Result, State};
use anyhow::{Context, ensure};
use base64::Engine;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{StreamExt, TryStreamExt};
use parking_lot::Mutex;
use pg_storage::{ObjectVersion, Objects};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

/// So many owners back a manifest tells what was the last write of each.
pub const PAST: usize = 8;
/// Requests at once when frames are read.
pub const READ_AHEAD: usize = 16;

pub fn now_ms() -> i64 {
    (tuning().clock)()
}

pub const TENANTS: &str = "dblog/t/";

/// `<product>/<database id>`: nothing else, so that no tenant's keys are inside another's.
pub fn check_id(id: &str) -> Result<()> {
    let part = |p: &str| !p.is_empty() && p.len() <= 128 && !p.starts_with('.') && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    match id.split_once('/') {
        Some((product, db)) if part(product) && part(db) => Ok(()),
        _ => Err(Error::Storage(anyhow::anyhow!("{id:?} is not <product>/<database id>"))),
    }
}

pub fn manifest_key(id: &str) -> String {
    format!("{TENANTS}{id}/manifest.json")
}

/// A key of the log's own for `id`. The extension says what it holds, garbage collection goes by it.
pub fn own_key(id: &str, ext: &str) -> String {
    format!("{TENANTS}{id}/h/{:x}-{:016x}.{ext}", now_ms(), (tuning().random)())
}

/// When the object of this key was about to be written, by its name.
pub fn made_ms(key: &str) -> Option<i64> {
    let (_, dir, name) = parse_key(key)?;
    let mut parts = name.rsplitn(4, '-');
    // `<kind>-<ms>-<random>-<n>`, or the log's own `<ms>-<random>.<extension>`.
    let ms = if dir == "h" { name.split('-').next()? } else { parts.nth(2)? };
    i64::from_str_radix(ms, 16).ok()
}

/// `child` was made from `parent`: who may share the parent's objects.
pub fn child_key(parent: &str, child: &str) -> String {
    format!("{TENANTS}{parent}/b/{child}")
}

/// Whose a key under [`TENANTS`] is, the directory it's in there (`o`, `h`, `b`, or none for the
/// manifest) and the rest.
pub fn parse_key(key: &str) -> Option<(&str, &str, &str)> {
    let key = key.strip_prefix(TENANTS)?;
    let (i, _) = key.match_indices('/').nth(1)?;
    let (id, rest) = (&key[..i], &key[i + 1..]);
    let (dir, rest) = rest.split_once('/').unwrap_or(("", rest));
    Some((id, dir, rest))
}

/// Whether tenant `id` made the object itself: what it has of a parent's isn't its own ([`Manifest::weight`]).
pub fn is_own(key: &str, id: &str) -> bool {
    parse_key(key).is_some_and(|k| k.0 == id)
}

/// One owner's frames in a log, not all known to the manifest: those of its epoch after `after`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub log: String,
    pub after: u64,
    pub epoch: u64,
}

/// Bytes in object storage: those of the tenant's own making, and all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Weight(pub u64, pub u64);

impl Weight {
    /// Of one object that `id` needs.
    fn of(id: &str, key: &str, bytes: u64) -> Self {
        Self(if parse_key(key).is_some_and(|k| k.0 == id) { bytes } else { 0 }, bytes)
    }
}

impl std::ops::AddAssign for Weight {
    fn add_assign(&mut self, o: Self) {
        (self.0, self.1) = (self.0 + o.0, self.1 + o.1);
    }
}

impl std::iter::Sum for Weight {
    fn sum<I: Iterator<Item = Self>>(all: I) -> Self {
        all.fold(Self::default(), |mut a, b| {
            a += b;
            a
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// In the manifest (packed, base64).
    Inline { data: String, raw: u64 },
    /// An object of the tenant's own.
    Object {
        key: String,
        raw: u64,
        #[serde(default)]
        size: u64,
    },
    /// A segment, shared with other tenants. Only while the tenant is open, or crashed.
    Segment { log: String, seq: u64, at: Span },
    /// Nowhere yet: what a commit adds, until it's settled.
    #[serde(skip)]
    Memory,
    /// An object that lists pieces of the level below (0: objects of frames).
    Index {
        key: String,
        level: u32,
        /// The list and all objects it leads to, as its maker's.
        #[serde(default)]
        weight: Weight,
    },
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Place::Inline { raw, .. } => write!(f, "the manifest ({raw} bytes)"),
            Place::Object { key, .. } | Place::Index { key, .. } => write!(f, "{key}"),
            Place::Segment { log, seq, .. } => write!(f, "{}", segment::segment_key(log, *seq)),
            Place::Memory => write!(f, "memory"),
        }
    }
}

/// Consecutive frames.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Piece {
    pub first: Lsn,
    /// What is stored may go on after it (a branch ends in the middle).
    pub last: Lsn,
    /// No frame up to `last` is newer.
    pub ms: i64,
    pub bytes: u64,
    pub place: Place,
    /// The frames, while there is room for them: spares reading them back at a close.
    #[serde(skip)]
    pub kept: Option<Arc<Kept>>,
}

pub struct Kept {
    pub raw: Bytes,
    held: Arc<AtomicUsize>,
}

impl Kept {
    /// What one takes beside its frames, about.
    const BESIDE: usize = 128;

    /// Of a piece that is in memory anyway.
    fn whole(raw: Bytes) -> Arc<Self> {
        Arc::new(Self { held: Arc::new(AtomicUsize::new(raw.len() + Self::BESIDE)), raw })
    }

    /// A copy of `raw`, whose own memory may be larger, unless that made more than `limit`.
    pub fn new(raw: &Bytes, held: &Arc<AtomicUsize>, limit: usize) -> Option<Arc<Self>> {
        let size = raw.len() + Self::BESIDE;
        if held.fetch_add(size, Relaxed) + size > limit {
            held.fetch_sub(size, Relaxed);
            return None;
        }
        Some(Arc::new(Self { raw: Bytes::copy_from_slice(raw), held: held.clone() }))
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.held.fetch_sub(self.raw.len() + Self::BESIDE, Relaxed);
    }
}

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} bytes", self.raw.len())
    }
}

impl Piece {
    fn loose(&self) -> bool {
        matches!(self.place, Place::Segment { .. } | Place::Memory)
    }

    /// Frames about to be stored.
    pub fn waiting(b: &segment::Batch) -> Self {
        let kept = Some(Kept::whole(b.raw.clone()));
        Self { first: b.first, last: b.last, ms: b.ms, bytes: b.raw.len() as u64, place: Place::Memory, kept }
    }

    fn key(&self) -> Option<&String> {
        match &self.place {
            Place::Object { key, .. } | Place::Index { key, .. } => Some(key),
            _ => None,
        }
    }

    fn weight(&self, id: &str) -> Weight {
        match &self.place {
            Place::Object { key, size, .. } => Weight::of(id, key, *size),
            // What someone else's leads to is theirs, or older.
            Place::Index { key, weight, .. } => Weight(if parse_key(key).is_some_and(|k| k.0 == id) { weight.0 } else { 0 }, weight.1),
            Place::Segment { at, .. } => {
                let part = at.packed * at.len / at.raw.max(1);
                Weight(part, part)
            }
            Place::Inline { .. } | Place::Memory => Weight::default(),
        }
    }

    /// Its frames, as they are in a segment.
    pub async fn read(&self, objects: &Objects) -> anyhow::Result<Bytes> {
        let raw = match &self.place {
            _ if self.kept.is_some() => self.kept.as_ref().unwrap().raw.clone(),
            Place::Inline { data, raw } => unpack(&base64::engine::general_purpose::STANDARD.decode(data)?, *raw)?.into(),
            Place::Object { key, raw, .. } => unpack(&objects.get(key).await?.with_context(|| format!("{key} is missing"))?, *raw)?.into(),
            Place::Segment { log, seq, at } => {
                let key = segment::segment_key(log, *seq);
                let packed = objects.get_range(&key, at.offset..at.offset + at.packed).await?.with_context(|| format!("{key} is missing"))?;
                at.cut(&packed)?
            }
            Place::Index { .. } | Place::Memory => anyhow::bail!("a piece of the log holds no frames"),
        };
        Ok(raw)
    }

    pub async fn frames(&self, objects: &Objects) -> anyhow::Result<Vec<crate::Frame>> {
        segment::frames(self.read(objects).await?, self.first, self.last).with_context(|| format!("frames {} to {} in {}", self.first, self.last, self.place))
    }
}

/// `pieces` with those that only list others replaced by what they list, as far as it's after `after`.
pub fn expand<'a>(objects: &'a Objects, pieces: Vec<Piece>, after: Lsn) -> BoxFuture<'a, anyhow::Result<Vec<Piece>>> {
    Box::pin(async move {
        let mut out = Vec::new();
        for p in pieces.into_iter().filter(|p| p.last > after) {
            let Place::Index { key, .. } = &p.place else {
                out.push(p);
                continue;
            };
            let mut inner: Vec<Piece> = get_json(objects, key).await?;
            inner.retain(|i| i.first <= p.last);
            if let Some(i) = inner.last_mut() {
                i.last = i.last.min(p.last);
            }
            out.extend(expand(objects, inner, after).await?);
        }
        Ok(out)
    })
}

/// An earlier state, where a restore can start.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Base {
    pub covered: Lsn,
    pub ms: i64,
    pub state: Stored,
    /// Which state it was ([`Manifest::number`]).
    #[serde(default)]
    pub number: u64,
    /// The object that holds it, and those it needs that no later state does.
    #[serde(default)]
    pub only: Weight,
}

/// A state, with the size of each object in `refs` and the number of the first state that had it. (A
/// key that left the state doesn't come back, so each object is counted once: with the last that has it.)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Known {
    #[serde(flatten)]
    pub state: State,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sizes: Vec<(u64, u64)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stored {
    Inline(Known),
    Key(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    /// [`KNOWS`]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u32>,
    /// Makes two manifests different whatever they hold: a conditional write that finds its own
    /// bytes stored takes them for its own.
    pub made: u64,
    /// Chosen by the owner for each of its writes, and left alone by whoever else changes something
    /// here. An owner whose write fails finds out by it what happened (`Shared::write`).
    pub wrote: u64,
    /// The last marks of the owners before this one, the newest last. By them an owner whose write
    /// got no answer learns whether the next one built on it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub past: Vec<u64>,
    pub created_ms: i64,
    /// Goes up with every owner that writes.
    pub epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_ms: Option<i64>,
    pub retention_ms: i64,
    /// What it was branched from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Something was branched from it: see its notes of that ([`child_key`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub branched: bool,
    /// Where there may be frames that `pieces` doesn't have. None: nowhere, and no piece is in a
    /// segment. So it is with a tenant that sleeps, and one whose owner commits by writing this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Run>,
    pub state: State,
    /// Those of [`Known`], for `state`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sizes: Vec<(u64, u64)>,
    /// States so far.
    #[serde(default)]
    pub number: u64,
    /// No frame in `state` is newer.
    pub state_ms: i64,
    /// `state` becomes history whatever lies between it and the one before
    /// ([`crate::Tenant::advance_kept`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// Every frame after the oldest base (or the state), in order; those in segments come last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pieces: Vec<Piece>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bases: Vec<Base>,
    /// Keys the changes since it was read let go of.
    #[serde(skip)]
    pub dropped: Vec<String>,
    /// Where the keys of objects go that these changes store, before they are.
    #[serde(skip)]
    pub stored: Arc<Mutex<Unnamed>>,
    /// Where the sizes of objects are that no manifest names yet.
    #[serde(skip)]
    pub fresh: Arc<Sizes>,
}

/// The version of all that the log stores, except fences, which never change ([`crate::segment`]). A manifest has one number for
/// itself and whatever it leads to: segments, indexes, lists and bases. So who doesn't know it refuses before it takes the tenant over,
/// and not in the middle. An index and the book of the garbage collection have it too, as they are read without a manifest.
///
/// Whoever writes a newer log raises it in the manifest of every tenant whose frames are in there, and of every tenant that lets go of
/// keys which are noted there: one that only stored a state has a note and no frame, and so may one that is deleted
/// ([`crate::Log::delete`] makes a new manifest). A note doesn't only say what may go. It also says since when, and the later of two
/// notes counts. A collection that can't read the later one would delete a key too early, and only that manifest stops it. And
/// whoever changes the manifest of a tenant that somebody else owns leaves the number as it is.
///
/// Nothing writes a number yet: none is 1. A release that raises this reads the new version, and a later one writes it
/// (docs/databases/README.md, "What a release may write").
pub const KNOWS: u32 = 1;

/// What has that version.
pub trait Versioned: for<'a> Deserialize<'a> {
    fn version(&self) -> Option<u32>;
}

/// `json`, if this release knows its version. A newer one is told from one that is damaged also if nothing else in it can be read.
pub fn known<T: Versioned>(what: impl FnOnce() -> String, json: &[u8]) -> anyhow::Result<T> {
    #[derive(Deserialize)]
    struct Only {
        #[serde(default)]
        v: Option<u32>,
    }
    let read = serde_json::from_slice::<T>(json);
    let v = match &read {
        Ok(t) => t.version(),
        Err(_) => serde_json::from_slice::<Only>(json).ok().and_then(|o| o.v),
    };
    if v.is_some_and(|v| v > KNOWS) {
        Newer::check(what(), v, KNOWS)?;
    }
    Ok(read?)
}

/// The manifest of `id`, whose bytes these are.
pub fn parse(id: &str, raw: &[u8]) -> anyhow::Result<Manifest> {
    known(|| format!("the manifest of {id}"), raw)
}

impl Versioned for Manifest {
    fn version(&self) -> Option<u32> {
        self.v
    }
}

pub async fn put_json(objects: &Objects, key: &str, v: &impl Serialize) -> anyhow::Result<()> {
    objects.put(key, pack_json(v)?).await
}

pub async fn get_json<T: for<'a> Deserialize<'a>>(objects: &Objects, key: &str) -> anyhow::Result<T> {
    unpack_json(&objects.get(key).await?.with_context(|| format!("{key} is missing"))?).with_context(|| format!("{key} is unreadable"))
}

/// Keys of objects that no stored manifest names yet, and when each was given out: before its object was stored.
pub type Unnamed = HashMap<String, Moment>;

/// The manifest of a tenant that exists.
pub async fn read(objects: &Objects, id: &str) -> Result<(Manifest, ObjectVersion)> {
    match read_any(objects, id).await? {
        Some((m, v)) if m.deleted_ms.is_none() => Ok((m, v)),
        _ => Err(Error::NotFound(id.into())),
    }
}

/// Also what is left of a deleted one.
pub async fn read_any(objects: &Objects, id: &str) -> Result<Option<(Manifest, ObjectVersion)>> {
    check_id(id)?;
    let Some((raw, version)) = objects.get_versioned(&manifest_key(id)).await? else { return Ok(None) };
    let m = parse(id, &raw).with_context(|| format!("the manifest of {id} can't be read"))?;
    Ok(Some((m, version)))
}

impl Manifest {
    pub fn new(Known { state, sizes }: Known, state_ms: i64, retention_ms: i64) -> Self {
        let now = now_ms();
        Self {
            v: None,
            made: (tuning().random)(),
            wrote: (tuning().random)(),
            past: Vec::new(),
            created_ms: now,
            // Also above every epoch of a tenant of this name before it.
            epoch: now as u64,
            deleted_ms: None,
            retention_ms,
            parent: None,
            branched: false,
            run: None,
            state,
            sizes: sizes.into_iter().map(|(bytes, _)| (bytes, 0)).collect(),
            number: 0,
            state_ms,
            keep: false,
            pieces: Vec::new(),
            bases: Vec::new(),
            dropped: Vec::new(),
            stored: Default::default(),
            fresh: Default::default(),
        }
    }

    /// Someone else goes on from here.
    pub fn next_owner(&mut self) {
        self.past.push(self.wrote);
        self.past.drain(..self.past.len().saturating_sub(PAST));
        self.epoch += 1;
    }

    pub fn json(&self) -> anyhow::Result<Bytes> {
        Ok(serde_json::to_vec(self)?.into())
    }

    /// The last frame.
    pub fn end(&self) -> Lsn {
        self.pieces.last().map_or(0, |p| p.last).max(self.state.covered)
    }

    pub fn end_ms(&self) -> i64 {
        self.pieces.last().map_or(0, |p| p.ms).max(self.state_ms)
    }

    pub fn oldest_ms(&self) -> i64 {
        self.bases.first().map_or(self.state_ms, |b| b.ms)
    }

    /// Bytes of frames that aren't in storage of the tenant's own.
    pub fn loose(&self) -> u64 {
        self.pieces.iter().filter(|p| p.loose()).map(|p| p.bytes).sum()
    }

    /// Add what was stored since, as far as it isn't here yet.
    pub fn extend(&mut self, new: Vec<Piece>) {
        let end = self.end();
        self.pieces.extend(new.into_iter().filter(|p| p.last > end));
    }

    /// When its oldest history isn't needed any more.
    pub fn expires_ms(&self) -> Option<i64> {
        self.bases.first()?;
        Some(self.bases.get(1).map_or(self.state_ms, |b| b.ms).saturating_add(self.retention_ms))
    }

    /// An object that `state` would name first and that may be gone: its key was given out more than `limit` ago, or how
    /// long ago can't be told, as the clock was set back by as much. Only of this open's own. Whatever else is new here was
    /// named by a commit in the log, and the next open would find the same.
    pub fn too_late<'a>(&self, state: &'a State, limit: Duration) -> Option<&'a String> {
        let (now, unnamed) = (Moment::now(), self.stored.lock());
        let old = |at: &Moment| at.until(now).max(now.until(*at)) > limit;
        let mut old = state.refs.iter().filter(|k| unnamed.get(*k).is_some_and(old)).peekable();
        old.peek()?;
        let had: HashSet<&String> = self.state.refs.iter().collect();
        old.find(|k| !had.contains(k))
    }

    /// The product has a new state: the one before becomes history, or goes.
    pub async fn advance(&mut self, objects: &Objects, id: &str, state: State) -> anyhow::Result<()> {
        ensure!(state.covered >= self.state.covered, "{id}: a state up to {} after one up to {}", state.covered, self.state.covered);
        ensure!(state.covered <= self.end(), "{id}: a state up to {}, but the log ends at {}", state.covered, self.end());
        let state_ms = self.pieces.iter().find(|p| p.first <= state.covered && state.covered <= p.last && state.covered > self.state.covered).map_or(self.state_ms, |p| p.ms);
        let old = std::mem::replace(&mut self.state, state);
        self.number += 1;
        // Each object keeps its size; those that are new were stored by way of this process.
        let mut had: HashMap<&String, (u64, u64)> = old.refs.iter().zip(self.sizes.iter().copied()).collect();
        let sizes: Vec<_> = {
            let new = self.fresh.lock();
            self.state.refs.iter().map(|k| had.remove(k).unwrap_or_else(|| (new.get(k).copied().unwrap_or(0), self.number))).collect()
        };
        let gone: Vec<(Weight, u64)> = had.iter().map(|(k, (bytes, since))| (Weight::of(id, k, *bytes), *since)).collect();
        let old_sizes = std::mem::replace(&mut self.sizes, sizes);
        let old_ms = std::mem::replace(&mut self.state_ms, state_ms);
        let keep = self.keep;
        // Another state at the same position is as needed as the one before.
        self.keep &= old.covered == self.state.covered;
        let between = |pieces: &[Piece], a: Lsn, b: Lsn| pieces.iter().filter(|p| p.last > a && p.first <= b).map(|p| p.bytes).sum::<u64>();
        let far = match self.bases.last() {
            Some(b) => between(&self.pieces, b.covered, old.covered) >= tuning().base_gap.max(between(&self.pieces, 0, old.covered) / 64),
            None => true,
        };
        if self.retention_ms > 0 && old.covered < self.state.covered && (far || keep) {
            let covered = old.covered;
            let mut only: Weight = gone.into_iter().map(|g| g.0).sum();
            let old = Known { state: old, sizes: old_sizes };
            let state = match pack_json(&old)? {
                z if z.len() > tuning().inline_state => {
                    let key = own_key(id, "base");
                    only += Weight::of(id, &key, z.len() as u64);
                    self.stored.lock().insert(key.clone(), Moment::now());
                    objects.put(&key, z).await?;
                    Stored::Key(key)
                }
                _ => Stored::Inline(old),
            };
            self.bases.push(Base { covered, ms: old_ms, state, number: self.number - 1, only });
        } else {
            // What the last state in the history needs too stays for that.
            if let Some(b) = self.bases.last_mut() {
                b.only += gone.into_iter().filter(|g| g.1 <= b.number).map(|g| g.0).sum();
            }
            let still: HashSet<&String> = self.state.refs.iter().collect();
            self.dropped.extend(old.refs.into_iter().filter(|k| !still.contains(k)));
        }
        self.trim(now_ms());
        Ok(())
    }

    /// Let go of the history no moment of the retention needs. Whether there was any.
    pub fn trim(&mut self, now: i64) -> bool {
        let since = now - self.retention_ms;
        // A base is needed until the state after it is old enough itself.
        let next = |m: &Self, i: usize| m.bases.get(i + 1).map_or(m.state_ms, |b| b.ms);
        let gone = (0..self.bases.len()).take_while(|i| self.retention_ms == 0 || next(self, *i) <= since).count();
        let mut keys = Vec::new();
        for b in self.bases.drain(..gone) {
            match b.state {
                Stored::Inline(s) => keys.extend(s.state.refs),
                Stored::Key(k) => keys.push(k),
            }
        }
        let from = self.bases.first().map_or(self.state.covered, |b| b.covered);
        let before = self.pieces.len();
        self.pieces.retain(|p| {
            if p.last <= from {
                keys.extend(p.key().cloned());
            }
            p.last > from
        });
        let still: HashSet<&String> = self.state.refs.iter().collect();
        keys.retain(|k| !still.contains(k));
        self.dropped.extend(keys);
        gone > 0 || self.pieces.len() < before
    }

    /// Move the frames that are in segments or only in memory, up to frame `upto`, to storage of the
    /// tenant's own: nobody else's segment lives on for them.
    pub async fn settle(&mut self, objects: &Objects, id: &str, upto: Lsn) -> anyhow::Result<()> {
        let Some(first) = self.pieces.iter().position(Piece::loose) else { return self.fold(objects, id).await };
        let end = first + self.pieces[first..].iter().take_while(|p| p.last <= upto).count();
        if end == first {
            return self.fold(objects, id).await;
        }
        // A little that is in the manifest already is packed again with what follows it.
        let start = if first > 0 && matches!(self.pieces[first - 1].place, Place::Inline { .. }) { first - 1 } else { first };
        let mut out: Vec<Piece> = Vec::new();
        let mut open: Option<(Piece, Vec<u8>)> = None;
        let from = self.pieces[start..end].to_vec();
        let mut read = futures::stream::iter(from.into_iter().map(|p| async move { anyhow::Ok((p.read(objects).await?, p)) })).buffered(READ_AHEAD);
        while let Some(r) = read.next().await {
            let (raw, p) = r?;
            let whole = whole_len(&raw, &p)?;
            let (o, buf) = open.get_or_insert_with(|| (Piece { bytes: 0, kept: None, ..p.clone() }, Vec::new()));
            buf.extend_from_slice(&raw[..whole]);
            (o.last, o.ms, o.bytes) = (p.last, p.ms, o.bytes + whole as u64);
            if buf.len() >= tuning().object {
                let (o, buf) = open.take().unwrap();
                out.push(store(objects, id, o, buf, &self.stored).await?);
            }
        }
        drop(read);
        if let Some((o, buf)) = open {
            out.push(store(objects, id, o, buf, &self.stored).await?);
        }
        self.pieces.splice(start..end, out);
        self.fold(objects, id).await
    }

    /// Keep the manifest short however long the history: many pieces become one that lists them.
    async fn fold(&mut self, objects: &Objects, id: &str) -> anyhow::Result<()> {
        for level in 0.. {
            let of_level = |p: &Piece| match p.place {
                Place::Inline { .. } | Place::Object { .. } => level == 0,
                Place::Index { level: l, .. } => l == level,
                Place::Segment { .. } | Place::Memory => false,
            };
            let Some(first) = self.pieces.iter().position(of_level) else {
                if self.pieces.iter().any(|p| matches!(p.place, Place::Index { level: l, .. } if l > level)) {
                    continue;
                }
                break;
            };
            if self.pieces.iter().filter(|p| of_level(p)).count() < tuning().fold {
                continue;
            }
            let of = &self.pieces[first..first + tuning().fold / 2];
            let key = own_key(id, "index");
            self.stored.lock().insert(key.clone(), Moment::now());
            let list = pack_json(&of)?;
            let mut weight: Weight = of.iter().map(|p| p.weight(id)).sum();
            weight += Weight::of(id, &key, list.len() as u64);
            objects.put(&key, list).await?;
            let last = of.last().unwrap();
            let folded = Piece { first: of[0].first, last: last.last, ms: last.ms, bytes: of.iter().map(|p| p.bytes).sum(), place: Place::Index { key, level: level + 1, weight }, kept: None };
            self.pieces.splice(first..first + tuning().fold / 2, [folded]);
        }
        Ok(())
    }

    /// The state to start from and the frames after it that lead to `at`.
    pub async fn at(&self, objects: &Objects, id: &str, at: At) -> Result<(Known, i64, Vec<Piece>)> {
        let too_old = || Error::OutOfHistory(format!("the history of {id} doesn't go back that far"));
        let base = match at {
            At::Now => None,
            At::Lsn(l) if l > self.end() => return Err(Error::OutOfHistory(format!("{id} hasn't got to {l} yet: it is at {}", self.end()))),
            At::Ms(t) if t > now_ms() => return Err(Error::OutOfHistory("that moment is in the future".into())),
            At::Lsn(l) if self.state.covered <= l => None,
            At::Ms(t) if self.state_ms <= t => None,
            At::Lsn(l) => Some(self.bases.iter().rfind(|b| b.covered <= l).ok_or_else(too_old)?),
            At::Ms(t) => Some(self.bases.iter().rfind(|b| b.ms <= t).ok_or_else(too_old)?),
        };
        let (state, ms) = match base {
            None => (Known { state: self.state.clone(), sizes: self.sizes.clone() }, self.state_ms),
            Some(Base { state: Stored::Inline(s), ms, .. }) => (s.clone(), *ms),
            Some(Base { state: Stored::Key(k), ms, .. }) => (get_json(objects, k).await?, *ms),
        };
        let covered = state.state.covered;
        let mut pieces: Vec<Piece> = self.pieces.iter().filter(|p| p.last > covered).cloned().collect();
        match at {
            At::Now => {}
            At::Lsn(l) => {
                pieces.retain(|p| p.first <= l && l > covered);
                if let Some(p) = pieces.last_mut() {
                    p.last = p.last.min(l);
                }
            }
            At::Ms(t) => {
                // Where the first newer frame is, only its piece's frames tell.
                let mut whole = Vec::new();
                while let Some(i) = pieces.iter().position(|p| p.ms > t) {
                    whole.extend(pieces.drain(..i));
                    let p = pieces.remove(0);
                    if matches!(p.place, Place::Index { .. }) {
                        pieces = expand(objects, vec![p], covered).await?;
                        continue;
                    }
                    pieces.clear();
                    let upto = p.frames(objects).await?.iter().take_while(|f| f.at_ms <= t).last().map(|f| (f.lsn, f.at_ms));
                    if let Some((last, ms)) = upto.filter(|(l, _)| *l > covered) {
                        whole.push(Piece { last, ms, ..p });
                    }
                }
                whole.append(&mut pieces);
                pieces = whole;
            }
        }
        Ok((state, ms, pieces))
    }

    /// What it needs in object storage: of the tenant's own making, and all.
    pub fn weight(&self, id: &str) -> anyhow::Result<Weight> {
        let itself = self.json()?.len() as u64;
        let state = self.state.refs.iter().zip(&self.sizes).map(|(k, s)| Weight::of(id, k, s.0));
        Ok(state.chain(self.bases.iter().map(|b| b.only)).chain(self.pieces.iter().map(|p| p.weight(id))).chain([Weight(itself, itself)]).sum())
    }

    /// Every key it names. Those that hold keys themselves are for the caller to follow.
    pub fn keys(&self) -> Vec<String> {
        let mut keys = self.state.refs.clone();
        keys.extend(self.pieces.iter().filter_map(Piece::key).cloned());
        for b in &self.bases {
            match &b.state {
                Stored::Inline(s) => keys.extend(s.state.refs.iter().cloned()),
                Stored::Key(k) => keys.push(k.clone()),
            }
        }
        keys
    }
}

/// Whether an object can name others: some of the log's own do.
pub fn lists(key: &str) -> bool {
    parse_key(key).is_some_and(|k| k.1 == "h" && (k.2.ends_with(".base") || k.2.ends_with(".index")))
}

/// The keys an object of the log's own names, by what its key says it is.
pub fn keys_in(key: &str, raw: &[u8]) -> anyhow::Result<Vec<String>> {
    Ok(match key.rsplit_once('.').map(|k| k.1) {
        Some("base") => unpack_json::<State>(raw)?.refs,
        Some("index") => unpack_json::<Vec<Piece>>(raw)?.iter().filter_map(Piece::key).cloned().collect(),
        _ => Vec::new(),
    })
}

/// The bytes of `p`'s frames in `raw`, which may hold more after them.
fn whole_len(raw: &Bytes, p: &Piece) -> anyhow::Result<usize> {
    Ok(segment::frames(raw.clone(), p.first, p.last)?.iter().map(|f| 12 + f.payload.len()).sum())
}

async fn store(objects: &Objects, id: &str, mut p: Piece, raw: Vec<u8>, stored: &Mutex<Unnamed>) -> anyhow::Result<Piece> {
    let len = raw.len() as u64;
    let packed = if raw.len() > 256 << 10 { tokio::task::spawn_blocking(move || pack(&raw)).await?? } else { pack(&raw)? };
    p.place = if packed.len() <= tuning().inline {
        Place::Inline { data: base64::engine::general_purpose::STANDARD.encode(&packed), raw: len }
    } else {
        let key = own_key(id, "frames");
        stored.lock().insert(key.clone(), Moment::now());
        let size = packed.len() as u64;
        objects.put(&key, packed.into()).await?;
        Place::Object { key, raw: len, size }
    };
    Ok(p)
}

/// The frames of `pieces` after `after`, in order and without a gap.
pub fn replay(objects: Objects, pieces: Vec<Piece>, after: Lsn) -> futures::stream::BoxStream<'static, Result<crate::Frame>> {
    let mut next = after + 1;
    futures::stream::once(async move {
        let pieces = expand(&objects, pieces, after).await?;
        let read = futures::stream::iter(pieces).map(move |p| {
            let objects = objects.clone();
            async move { p.frames(&objects).await }
        });
        anyhow::Ok(read.buffered(READ_AHEAD).map_ok(move |f| futures::stream::iter(f.into_iter().filter(move |f| f.lsn > after).map(anyhow::Ok))).try_flatten())
    })
    .try_flatten()
    .map(move |f| {
        let f = f?;
        if f.lsn != next {
            return Err(Error::Storage(anyhow::anyhow!("the log goes from frame {} to {}", next - 1, f.lsn)));
        }
        next += 1;
        Ok(f)
    })
    .boxed()
}
