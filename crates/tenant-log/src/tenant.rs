//! An open tenant and the writes of its manifest (the crate's documentation, "Who may commit").

use crate::manifest::{self, Manifest, Piece, Run, Unnamed, now_ms};
use crate::segment::{Batch, Note};
use crate::tuning::{Moment, tuning};
use crate::writer::{Log, Status};
use crate::{Error, Lsn, Result, State};
use parking_lot::Mutex;
use pg_storage::ObjectVersion;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use tokio::sync::watch;

/// One open of a tenant, for its handle and for the commits that are on their way.
pub(crate) struct Shared {
    pub log: Arc<Log>,
    pub id: Arc<str>,
    /// Which open of this process it is.
    pub handle: u64,
    pub status: watch::Receiver<Status>,
    pub held: tokio::sync::Mutex<Held>,
    pub spare: Spare,
    /// [`Tenant::keeps`](crate::Tenant::keeps), in ms.
    pub keeps: AtomicI64,
    /// [`Tenant::replays_at_most`](crate::Tenant::replays_at_most).
    pub replays: AtomicU64,
}

/// Keys given out for objects of a tenant that no stored manifest has named yet. What is left of
/// them at the end, however that comes, is garbage.
pub(crate) struct Spare {
    pub log: Arc<Log>,
    pub id: Arc<str>,
    pub keys: Arc<Mutex<Unnamed>>,
}

impl Spare {
    pub fn new(log: &Arc<Log>, id: &str) -> Self {
        Self { log: log.clone(), id: id.into(), keys: Default::default() }
    }

    /// A key for an object of the product's.
    pub fn add(&self, key: String) {
        self.log.sizes.lock().insert(key.clone(), 0);
        self.keys.lock().insert(key, Moment::now());
    }

    /// The stored manifest names these.
    pub fn named(&self, named: impl IntoIterator<Item = String>) {
        let mut keys = self.keys.lock();
        if !keys.is_empty() {
            let mut sizes = self.log.sizes.lock();
            for k in named.into_iter().filter(|k| keys.remove(k).is_some()) {
                sizes.remove(&k);
            }
        }
    }
}

impl Drop for Spare {
    fn drop(&mut self) {
        let keys: Vec<String> = std::mem::take(&mut *self.keys.lock()).into_keys().collect();
        let mut sizes = self.log.sizes.lock();
        for k in &keys {
            sizes.remove(k);
        }
        drop(sizes);
        if !keys.is_empty() {
            drop(self.log.note(Note { tenant: self.id.to_string(), ms: now_ms(), keys, search: false }));
        }
    }
}

/// The manifest as this open knows it.
pub(crate) struct Held {
    pub m: Manifest,
    pub version: ObjectVersion,
    /// It has written, with an epoch of its own.
    pub claimed: bool,
    /// Commits that went into the manifest.
    pub swaps: u32,
    /// What it called its writes since one was known to be stored, and up to which frame they had all.
    pub tried: Vec<(u64, Lsn)>,
}

impl Held {
    /// Whether `m` is what this open knows, or wrote.
    fn wrote(&self, m: &Manifest) -> bool {
        m.wrote == self.m.wrote || self.tried.iter().any(|t| t.0 == m.wrote)
    }
}

/// What a write of the manifest is for.
pub(crate) enum Step {
    /// These frames are to be durable.
    Commit(Vec<Batch>),
    /// A state of the product's, and those of its objects that frames after it name. None: only to leave the log,
    /// or name it from a later segment on.
    Advance(Option<(State, Vec<String>)>),
    Close(Option<State>),
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.log.evict(&self.id, Some(self.handle));
    }
}

impl Shared {
    fn fenced(&self) -> Error {
        self.log.evict(&self.id, Some(self.handle));
        Error::Fenced(self.id.to_string())
    }

    /// Store the frames that wait, in the manifest, until it names the log and they can go there.
    pub async fn commit(self: Arc<Self>) {
        // Those appended at this very moment come along.
        tokio::task::yield_now().await;
        // Another open of the tenant here waits for what is on its way.
        let turn = self.log.turn(&self.id);
        let _turn = turn.lock.lock().await;
        let mut held = self.held.lock().await;
        while let Some(batches) = self.log.waiting(&self.id, self.handle) {
            let step = Step::Commit(batches);
            while let Err(e) = self.write(&mut held, &step).await {
                if matches!(e, Error::Fenced(_)) {
                    return;
                }
                tracing::warn!(error = %e, tenant = &*self.id, "a commit wasn't stored, trying again");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            held.swaps += 1;
            let Step::Commit(batches) = step else { unreachable!() };
            self.log.committed(&self.id, self.handle, batches, &held.m);
        }
    }

    /// The manifest names the log from long ago, and whoever takes the tenant over would read all of
    /// it since: maybe for days, if it's only read from. Write it anew.
    pub async fn renew(self: Arc<Self>) {
        let turn = self.log.turn(&self.id);
        let _turn = turn.lock.lock().await;
        let mut held = self.held.lock().await;
        if self.log.has(&self.id, self.handle)
            && let Err(e) = self.write(&mut held, &Step::Advance(None)).await
        {
            // The next index asks again.
            tracing::debug!(error = %e, tenant = &*self.id, "a manifest wasn't written anew");
        }
    }

    /// Change the stored manifest, if nobody took the tenant over.
    ///
    /// The write is conditional on the version this open last saw. If it fails, the mark its last
    /// owner left tells why: this write's own (it went through, only the answer was lost), that of
    /// an earlier one of this open, or the one this open started from (someone changed the
    /// retention, dropped old history or made a branch: nothing the owner has to know). From those
    /// it goes on. Any other mark is another owner's.
    pub async fn write(&self, held: &mut Held, step: &Step) -> Result<()> {
        let (key, mark) = (manifest::manifest_key(&self.id), (tuning().random)());
        let quarantine = self.log.config().quarantine;
        let limit = if quarantine.is_zero() { Duration::MAX } else { quarantine / 4 };
        let (mut tries, asked) = (0, Moment::now());
        'again: loop {
            // What it notes and names is good for a while only (`Log::naming`, `gc`).
            let began = Moment::now();
            let mut m = held.m.clone();
            if !held.claimed {
                m.next_owner();
            }
            (m.stored, m.fresh) = (self.spare.keys.clone(), self.log.sizes.clone());
            let built = self.build(&mut m, held.swaps, step).await;
            if let Err(e) = built {
                // Long after a takeover this node knows nothing of, what it goes by may be gone.
                let gives_up = matches!(e, Error::Fenced(_));
                let now = match manifest::read_any(self.log.objects(), &self.id).await {
                    Ok(now) => now.map(|n| n.0),
                    Err(_) if gives_up => return Err(self.fenced()),
                    // Somebody has it whose manifest this release doesn't know.
                    Err(e) if e.is_newer() => return Err(self.lost(held, None)),
                    Err(e) => return Err(e),
                };
                return Err(match now.as_ref().is_some_and(|m| held.wrote(m)) {
                    true if gives_up => self.fenced(),
                    true => e,
                    false => self.lost(held, now.as_ref()),
                });
            }
            (m.wrote, m.made) = (mark, (tuning().random)());
            // The same mark again may have fewer: then less is known of it.
            match held.tried.iter_mut().find(|t| t.0 == mark) {
                Some(t) => t.1 = t.1.min(m.end()),
                None => held.tried.push((mark, m.end())),
            }
            let keys = std::mem::take(&mut m.dropped);
            // History begins: someone has to see to its end if the tenant sleeps on.
            if !keys.is_empty() || held.m.bases.is_empty() && !m.bases.is_empty() {
                let noted = self.log.note(Note { tenant: self.id.to_string(), ms: now_ms(), keys, search: false });
                noted.await.map_err(|_| crate::passing(format!("the log of {} is lost", self.log.name())))?;
            }
            loop {
                if !self.log.has(&self.id, self.handle) {
                    return Err(self.fenced());
                }
                if began.elapsed() > limit {
                    continue 'again;
                }
                let data = m.json()?;
                // (Each time it's sent: the machine may have been suspended since.)
                let send = async || {
                    anyhow::ensure!(began.elapsed() <= limit, "it was too late to send it");
                    self.log.objects().put_if(&key, data.clone(), Some(&held.version)).await
                };
                let put = self.log.twice(data.len(), send);
                let failed = match put.await {
                    Ok(Some(version)) => {
                        self.stored(held, m, version);
                        return Ok(());
                    }
                    Ok(None) => match manifest::read_any(self.log.objects(), &self.id).await {
                        Ok(Some((now, version))) if now.deleted_ms.is_none() && now.wrote == mark => {
                            self.stored(held, now, version);
                            return Ok(());
                        }
                        Ok(Some((now, version))) if now.deleted_ms.is_none() && held.wrote(&now) => {
                            held.claimed |= now.wrote != held.m.wrote;
                            // What this open found in the log of an owner that died is only here yet.
                            let found = std::mem::replace(&mut held.m, now).pieces;
                            held.m.extend(found);
                            held.version = version;
                            continue 'again;
                        }
                        Ok(now) => {
                            let now = now.map(|n| n.0);
                            let e = self.lost(held, now.as_ref());
                            // Closed, and opened elsewhere since.
                            let closed = matches!(step, Step::Close(_)) && now.is_some_and(|m| m.past.contains(&mark));
                            return if closed { Ok(()) } else { Err(e) };
                        }
                        // A newer release has the tenant: it is over here, and asking again wouldn't change that. Whether this write
                        // is stored can't be told.
                        Err(e) if e.is_newer() => return Err(self.lost(held, None)),
                        Err(e) => e,
                    },
                    Err(e) => e.into(),
                };
                if !quarantine.is_zero() && asked.elapsed() > quarantine / 2 {
                    tracing::error!(error = %failed, tenant = &*self.id, "gave up storing a manifest, and with it the open tenant");
                    return Err(self.fenced());
                }
                // A commit has nobody to tell: it's stored, or the tenant is lost.
                if tries >= 5 && !matches!(step, Step::Commit(_)) {
                    return Err(failed);
                }
                tokio::time::sleep(Duration::from_millis(50 << tries.min(6))).await;
                tries += 1;
            }
        }
    }

    /// Someone else has the tenant, and wrote `now`. Every owner leaves the last mark of the one before
    /// it: if one of this open's is there, that write is stored; and if none is, and there haven't been
    /// more owners since than are remembered, none is.
    fn lost(&self, held: &Held, now: Option<&Manifest>) -> Error {
        let had = now.and_then(|m| held.tried.iter().filter(|t| m.past.contains(&t.0)).map(|t| t.1).max());
        let mine = held.m.epoch + !held.claimed as u64;
        if had.is_some() || now.is_some_and(|m| m.epoch <= mine + manifest::PAST as u64) {
            self.log.known(&self.id, self.handle, had);
        }
        self.fenced()
    }

    fn stored(&self, held: &mut Held, m: Manifest, version: ObjectVersion) {
        self.spare.named(m.keys());
        self.log.wrote(&self.id, self.handle, &m);
        (held.m, held.version, held.claimed) = (m, version, true);
        held.tried.clear();
    }

    /// `state` is `m`'s from now on. Not if it names a new object that was stored long ago: nobody named it since, so a
    /// collector may have deleted it (this machine was suspended, say). Then the tenant is given up here. Its frames are
    /// where they were, and the next open writes them out anew.
    async fn advance(&self, m: &mut Manifest, state: &State, ahead: &[String]) -> Result<()> {
        let quarantine = self.log.config().quarantine;
        if !quarantine.is_zero()
            && let Some(key) = m.too_late(state, quarantine / 2)
        {
            tracing::error!(key, tenant = &*self.id, "a state comes too long after an object that it names, and the open tenant is given up");
            return Err(Error::Fenced(self.id.to_string()));
        }
        Ok(m.advance(self.log.objects(), &self.id, state.clone(), ahead, self.replays.load(Relaxed)).await?)
    }

    /// The manifest after `step`. With every frame it has in storage of the tenant's own it names no
    /// log: nothing is left to do when the tenant sleeps, or for its next owner to look for.
    async fn build(&self, m: &mut Manifest, swaps: u32, step: &Step) -> Result<()> {
        let (log, id) = (&self.log, &*self.id);
        let named = |(log, after): (Arc<str>, u64)| Some(Run { log: log.to_string(), after, epoch: 0 });
        let mut run = None;
        match step {
            Step::Commit(batches) => {
                m.extend(log.fresh(id, self.handle)?.0);
                if batches[0].first != m.end() + 1 {
                    tracing::error!(tenant = id, end = m.end(), next = batches[0].first, "frames are missing before a commit");
                    return Err(self.fenced());
                }
                let much = m.loose() + batches.iter().map(|b| b.raw.len() as u64).sum::<u64>() > log.config().flush_bytes as u64;
                if much || swaps >= tuning().swaps {
                    run = named(log.naming(id, self.handle, m.epoch)?);
                }
                if !much {
                    m.pieces.extend(batches.iter().map(Piece::waiting));
                    m.settle(log.objects(), id, Lsn::MAX).await?;
                }
            }
            Step::Advance(state) => {
                // (A new state comes often enough. A renewal has a lot to write out, and whoever commits meanwhile would wait for it.)
                let quiet = if state.is_some() { Duration::ZERO } else { tuning().quiet };
                if !log.leave(id, self.handle, quiet)? {
                    // Later segments than this one say that the tenant is in the log.
                    let after = log.naming(id, self.handle, m.epoch)?;
                    log.resolved(log.started()).await;
                    let (fresh, gap) = log.fresh(id, self.handle)?;
                    m.extend(fresh);
                    // A frame before one of those is on its way again: all are looked for where they were.
                    run = if gap { m.run.clone() } else { named(after) };
                } else {
                    m.extend(log.fresh(id, self.handle)?.0);
                }
                if let Some((state, ahead)) = state {
                    self.advance(m, state, ahead).await?;
                }
                // Without a new state it's about what whoever takes the tenant over has to read: all there is gets out of the log.
                m.settle(log.objects(), id, if run.is_some() && state.is_some() { m.state.covered } else { Lsn::MAX }).await?;
            }
            Step::Close(state) => {
                log.leave(id, self.handle, Duration::ZERO)?;
                m.extend(log.fresh(id, self.handle)?.0);
                if let Some(state) = state {
                    self.advance(m, state, &[]).await?;
                }
                m.trim(now_ms());
                m.settle(log.objects(), id, Lsn::MAX).await?;
            }
        }
        m.run = run.map(|r| Run { epoch: m.epoch, ..r });
        if m.run.is_none() && m.loose() > 0 {
            return Err(Error::Storage(anyhow::anyhow!("{id} would have frames in a log that it doesn't name")));
        }
        Ok(())
    }
}
