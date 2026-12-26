//! What a tenant is: its state, the frames after it, and the history a branch can go back to.

use crate::segment::{self, Span, pack, pack_json, unpack, unpack_json};
use crate::{At, Error, Lsn, Result, State};
use anyhow::{Context, ensure};
use base64::Engine;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{StreamExt, TryStreamExt};
use pg_storage::{ObjectVersion, Objects};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Frames up to this size (packed) are kept in the manifest itself.
const INLINE: usize = 32 << 10;
/// An object of a tenant's own frames holds about this much of them, unpacked.
const OBJECT: usize = 4 << 20;
/// A state stays in the history once this many bytes of frames lie between it and the one before:
/// the most a restore replays, up to a 64th of a long history.
const BASE_GAP: u64 = 32 << 20;
/// A state up to this size stays in the manifest when it becomes history.
const INLINE_STATE: usize = 2 << 10;
/// So many pieces of one level are folded into one of the next, the older half of them.
const FOLD: usize = 256;
/// So many dropped keys are moved out of the manifest.
const DROPPED: usize = 256;
/// Requests at once when frames are read.
pub const READ_AHEAD: usize = 16;

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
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
    format!("{TENANTS}{id}/h/{:x}-{:016x}.{ext}", now_ms(), rand::random::<u64>())
}

/// `child` was made from `parent`: who may share the parent's objects.
pub fn child_key(parent: &str, child: &str) -> String {
    format!("{TENANTS}{parent}/b/{}", child.replace('/', "~"))
}

/// One owner's frames in a log, not all known to the manifest: those of its epoch after `after`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub log: String,
    pub after: u64,
    pub epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// In the manifest (packed, base64).
    Inline { data: String, raw: u64 },
    /// An object of the tenant's own.
    Object { key: String, raw: u64 },
    /// A segment, shared with other tenants. Only while the tenant is open, or crashed.
    Segment { log: String, seq: u64, at: Span },
    /// An object that lists pieces of the level below (0: objects of frames).
    Index { key: String, level: u32 },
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
    /// `raw`, unless more than `limit` is held already.
    pub fn new(raw: &Bytes, held: &Arc<AtomicUsize>, limit: usize) -> Option<Arc<Self>> {
        if held.fetch_add(raw.len(), Relaxed) + raw.len() > limit {
            held.fetch_sub(raw.len(), Relaxed);
            return None;
        }
        Some(Arc::new(Self { raw: raw.clone(), held: held.clone() }))
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.held.fetch_sub(self.raw.len(), Relaxed);
    }
}

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} bytes", self.raw.len())
    }
}

impl Piece {
    fn segment(&self) -> bool {
        matches!(self.place, Place::Segment { .. })
    }

    fn key(&self) -> Option<&String> {
        match &self.place {
            Place::Object { key, .. } | Place::Index { key, .. } => Some(key),
            _ => None,
        }
    }

    /// Its frames, as they are in a segment.
    pub async fn read(&self, objects: &Objects) -> anyhow::Result<Bytes> {
        let raw = match &self.place {
            _ if self.kept.is_some() => self.kept.as_ref().unwrap().raw.clone(),
            Place::Inline { data, raw } => unpack(&base64::engine::general_purpose::STANDARD.decode(data)?, *raw)?.into(),
            Place::Object { key, raw } => unpack(&objects.get(key).await?.with_context(|| format!("{key} is missing"))?, *raw)?.into(),
            Place::Segment { log, seq, at } => {
                let key = segment::segment_key(log, *seq);
                let packed = objects.get_range(&key, at.offset..at.offset + at.packed).await?.with_context(|| format!("{key} is missing"))?;
                at.cut(&packed)?
            }
            Place::Index { key, .. } => anyhow::bail!("{key} holds no frames"),
        };
        Ok(raw)
    }

    pub async fn frames(&self, objects: &Objects) -> anyhow::Result<Vec<crate::Frame>> {
        segment::frames(self.read(objects).await?, self.first, self.last)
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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stored {
    Inline(State),
    Key(String),
}

/// Keys the tenant needed until `ms`. Garbage collection keeps them for the quarantine from then
/// on: a branch being made, or a reader of an older state, may still want them.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Dropped {
    pub ms: i64,
    pub keys: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    /// Makes two manifests different whatever they hold: a conditional write that finds its own
    /// bytes stored takes them for its own.
    pub made: u64,
    pub created_ms: i64,
    /// Goes up with every owner.
    pub epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_ms: Option<i64>,
    pub retention_ms: i64,
    /// The owner now, last, and those before it whose frames `pieces` doesn't have yet. None: closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<Run>,
    pub state: State,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dropped: Vec<Dropped>,
}

pub async fn put_json(objects: &Objects, key: &str, v: &impl Serialize) -> anyhow::Result<()> {
    objects.put(key, pack_json(v)?).await
}

pub async fn get_json<T: for<'a> Deserialize<'a>>(objects: &Objects, key: &str) -> anyhow::Result<T> {
    unpack_json(&objects.get(key).await?.with_context(|| format!("{key} is missing"))?).with_context(|| format!("{key} is unreadable"))
}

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
    let m = serde_json::from_slice(&raw).with_context(|| format!("the manifest of {id} is unreadable"))?;
    Ok(Some((m, version)))
}

impl Manifest {
    pub fn new(state: State, state_ms: i64, retention_ms: i64) -> Self {
        let now = now_ms();
        Self {
            made: rand::random(),
            created_ms: now,
            // Also above every epoch of a tenant of this name before it.
            epoch: now as u64,
            deleted_ms: None,
            retention_ms,
            runs: Vec::new(),
            state,
            state_ms,
            keep: false,
            pieces: Vec::new(),
            bases: Vec::new(),
            dropped: Vec::new(),
        }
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

    fn drop_keys(&mut self, keys: Vec<String>) {
        if !keys.is_empty() {
            self.dropped.push(Dropped { ms: now_ms(), keys });
        }
    }

    /// The product has a new state: the one before becomes history, or goes.
    pub async fn advance(&mut self, objects: &Objects, id: &str, state: State) -> anyhow::Result<()> {
        ensure!(state.covered >= self.state.covered, "{id}: a state up to {} after one up to {}", state.covered, self.state.covered);
        ensure!(state.covered <= self.end(), "{id}: a state up to {}, but the log ends at {}", state.covered, self.end());
        let state_ms = self.pieces.iter().find(|p| p.first <= state.covered && state.covered <= p.last && state.covered > self.state.covered).map_or(self.state_ms, |p| p.ms);
        let old = std::mem::replace(&mut self.state, state);
        let old_ms = std::mem::replace(&mut self.state_ms, state_ms);
        let keep = std::mem::take(&mut self.keep);
        let between = |pieces: &[Piece], a: Lsn, b: Lsn| pieces.iter().filter(|p| p.last > a && p.first <= b).map(|p| p.bytes).sum::<u64>();
        let far = match self.bases.last() {
            Some(b) => between(&self.pieces, b.covered, old.covered) >= BASE_GAP.max(between(&self.pieces, 0, old.covered) / 64),
            None => true,
        };
        if self.retention_ms > 0 && old.covered < self.state.covered && (far || keep) {
            let covered = old.covered;
            let state = match pack_json(&old)? {
                z if z.len() > INLINE_STATE => {
                    let key = own_key(id, "base");
                    objects.put(&key, z).await?;
                    Stored::Key(key)
                }
                _ => Stored::Inline(old),
            };
            self.bases.push(Base { covered, ms: old_ms, state });
        } else {
            let still: HashSet<&String> = self.state.refs.iter().collect();
            let gone = old.refs.into_iter().filter(|k| !still.contains(k)).collect();
            self.drop_keys(gone);
        }
        self.trim(now_ms());
        self.settle(objects, id, self.state.covered).await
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
                Stored::Inline(s) => keys.extend(s.refs),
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
        self.drop_keys(keys);
        gone > 0 || self.pieces.len() < before
    }

    /// Move the frames that are in segments, up to frame `upto`, to storage of the tenant's own:
    /// nobody else's segment lives on for them.
    pub async fn settle(&mut self, objects: &Objects, id: &str, upto: Lsn) -> anyhow::Result<()> {
        let Some(first) = self.pieces.iter().position(Piece::segment) else { return self.fold(objects, id).await };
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
            if buf.len() >= OBJECT {
                let (o, buf) = open.take().unwrap();
                out.push(store(objects, id, o, buf).await?);
            }
        }
        drop(read);
        if let Some((o, buf)) = open {
            out.push(store(objects, id, o, buf).await?);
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
                Place::Segment { .. } => false,
            };
            let Some(first) = self.pieces.iter().position(of_level) else {
                if self.pieces.iter().any(|p| matches!(p.place, Place::Index { level: l, .. } if l > level)) {
                    continue;
                }
                break;
            };
            if self.pieces.iter().filter(|p| of_level(p)).count() < FOLD {
                continue;
            }
            let of = &self.pieces[first..first + FOLD / 2];
            let key = own_key(id, "index");
            put_json(objects, &key, &of).await?;
            let last = of.last().unwrap();
            let folded = Piece { first: of[0].first, last: last.last, ms: last.ms, bytes: of.iter().map(|p| p.bytes).sum(), place: Place::Index { key, level: level + 1 }, kept: None };
            self.pieces.splice(first..first + FOLD / 2, [folded]);
        }
        if self.dropped.iter().map(|d| d.keys.len()).sum::<usize>() > DROPPED {
            let ms = self.dropped.iter().map(|d| d.ms).max().unwrap_or(0);
            // Lists of them written before stay beside the new one.
            let (lists, keys): (Vec<_>, Vec<_>) = self.dropped.drain(..).partition(|d| d.keys.len() == 1 && d.keys[0].ends_with(".keys"));
            let key = own_key(id, "keys");
            put_json(objects, &key, &keys.into_iter().flat_map(|d| d.keys).collect::<Vec<_>>()).await?;
            self.dropped = lists;
            self.dropped.push(Dropped { ms, keys: vec![key] });
        }
        Ok(())
    }

    /// The state to start from and the frames after it that lead to `at`.
    pub async fn at(&self, objects: &Objects, id: &str, at: At) -> Result<(State, i64, Vec<Piece>)> {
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
            None => (self.state.clone(), self.state_ms),
            Some(Base { state: Stored::Inline(s), ms, .. }) => (s.clone(), *ms),
            Some(Base { state: Stored::Key(k), ms, .. }) => (get_json(objects, k).await?, *ms),
        };
        let mut pieces: Vec<Piece> = self.pieces.iter().filter(|p| p.last > state.covered).cloned().collect();
        match at {
            At::Now => {}
            At::Lsn(l) => {
                pieces.retain(|p| p.first <= l && l > state.covered);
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
                        pieces = expand(objects, vec![p], state.covered).await?;
                        continue;
                    }
                    pieces.clear();
                    let upto = p.frames(objects).await?.iter().take_while(|f| f.at_ms <= t).last().map(|f| (f.lsn, f.at_ms));
                    if let Some((last, ms)) = upto.filter(|(l, _)| *l > state.covered) {
                        whole.push(Piece { last, ms, ..p });
                    }
                }
                whole.append(&mut pieces);
                pieces = whole;
            }
        }
        Ok((state, ms, pieces))
    }

    /// Every key it names. Those that hold keys themselves are for the caller to follow.
    pub fn keys(&self) -> Vec<String> {
        let mut keys = self.state.refs.clone();
        keys.extend(self.pieces.iter().filter_map(Piece::key).cloned());
        for b in &self.bases {
            match &b.state {
                Stored::Inline(s) => keys.extend(s.refs.iter().cloned()),
                Stored::Key(k) => keys.push(k.clone()),
            }
        }
        keys
    }
}

/// The keys an object of the log's own names, by what its key says it is.
pub async fn keys_in(objects: &Objects, key: &str) -> anyhow::Result<Vec<String>> {
    Ok(match key.rsplit_once('.').map(|k| k.1) {
        _ if !key.contains("/h/") => Vec::new(),
        Some("base") => get_json::<State>(objects, key).await?.refs,
        Some("index") => get_json::<Vec<Piece>>(objects, key).await?.iter().filter_map(Piece::key).cloned().collect(),
        Some("keys") => get_json(objects, key).await?,
        _ => Vec::new(),
    })
}

/// The bytes of `p`'s frames in `raw`, which may hold more after them.
fn whole_len(raw: &Bytes, p: &Piece) -> anyhow::Result<usize> {
    Ok(segment::frames(raw.clone(), p.first, p.last)?.iter().map(|f| 12 + f.payload.len()).sum())
}

async fn store(objects: &Objects, id: &str, mut p: Piece, raw: Vec<u8>) -> anyhow::Result<Piece> {
    let len = raw.len() as u64;
    let packed = if raw.len() > 256 << 10 { tokio::task::spawn_blocking(move || pack(&raw)).await?? } else { pack(&raw)? };
    p.place = if packed.len() <= INLINE {
        Place::Inline { data: base64::engine::general_purpose::STANDARD.encode(&packed), raw: len }
    } else {
        let key = own_key(id, "frames");
        objects.put(&key, packed.into()).await?;
        Place::Object { key, raw: len }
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
