//! Fetching a remote's history in bounded steps, for imports. One pack of a whole history can
//! be far over [`Limits`] (roll's own monorepo unpacks to 2.7 GiB), and holding it all at once
//! would cost a node that much memory. So:
//!
//! 1. The commits alone (`filter tree:0`): ids and parents, a small fraction of a history.
//! 2. The commits the caller doesn't have yet, parents first, in batches: each batch `want`s its
//!    commits and `have`s the parents it has outside itself, so the server sends only what the
//!    batch adds. A batch is sized from the last one's bytes per commit to stay near a target,
//!    and halved when it's over [`Limits`] anyway.
//! 3. Last, whatever the refs name that isn't there yet (annotated tags and what they point at).
//!
//! The caller stores each batch before asking for the next, and says what it has with `has`,
//! so a history fetched again after a restart goes on from what's stored. A server without
//! partial fetches (`filter`) gets one fetch of everything, bounded by [`Limits`] as before.

use crate::backend::{Credentials, Filter, RefList};
use crate::client::{Client, fetch_supports, too_large};
use crate::object::{Kind, Object, ObjectId, parse_commit};
use anyhow::Context;
use std::collections::{HashMap, HashSet};

/// The most commits one batch asks for (its want lines).
const MAX_STEP: usize = 1000;
/// The first batch's commits, before anything says how big a commit is.
const FIRST_STEP: usize = 16;
/// Times one batch is asked for again after its connection dropped (8 s, then 32 s, later).
const NETWORK_RETRIES: u32 = 2;

/// A remote's history, fetched batch by batch with [`History::next`].
pub struct History {
    client: Client,
    url: String,
    auth: Option<Credentials>,
    caps: Vec<String>,
    /// The remote's refs when the fetch began.
    pub refs: RefList,
    /// What the history is of, and what the caller said it has.
    tips: Vec<ObjectId>,
    haves: Vec<ObjectId>,
    /// Commits still to fetch, parents first, with their parents.
    todo: Vec<(ObjectId, Vec<ObjectId>)>,
    next: usize,
    /// Commits the next batch asks for.
    step: usize,
    /// Unpacked bytes a batch aims for.
    target: u64,
    total: Option<usize>,
    done: usize,
    /// The refs' own objects are fetched (or the one fetch of everything, without `filter`).
    finished: bool,
}

/// What one step fetched: store it before asking for the next.
pub struct Batch {
    pub objects: Vec<Object>,
    /// Commits in it.
    pub commits: usize,
}

impl Client {
    /// Starts fetching the history of `wants` (every branch and tag when empty) that isn't
    /// reachable from `haves`, in batches of about `target` unpacked bytes. `has` says which
    /// objects the caller already holds: commits it has are skipped, so a fetch begun again goes
    /// on from where the last one stopped.
    pub async fn history(
        &self,
        url: &str,
        auth: Option<&Credentials>,
        wants: &[ObjectId],
        haves: &[ObjectId],
        target: u64,
        has: impl Fn(&ObjectId) -> bool,
    ) -> anyhow::Result<History> {
        let caps = self.caps(url, auth).await?;
        let refs = self.refs(url, auth).await?;
        let mut h = History {
            client: self.clone(),
            url: url.to_string(),
            auth: auth.cloned(),
            caps,
            refs,
            tips: Vec::new(),
            haves: haves.to_vec(),
            todo: Vec::new(),
            next: 0,
            step: FIRST_STEP,
            target: target.max(1),
            total: None,
            done: 0,
            finished: false,
        };
        let mut tips: Vec<ObjectId> = if wants.is_empty() { h.refs.refs.iter().map(|r| r.oid).collect() } else { wants.to_vec() };
        tips.sort();
        tips.dedup();
        tips.retain(|t| !has(t) && !haves.contains(t));
        h.tips = tips.clone();
        if tips.is_empty() {
            h.total = Some(0);
            h.finished = true;
            return Ok(h);
        }
        if !fetch_supports(&h.caps, "filter") {
            return Ok(h);
        }
        let (listed, _) = h
            .client
            .fetch_pack(&h.url, h.auth.as_ref(), &h.caps, &tips, haves, None, Some(Filter::TreeNone))
            .await
            .context("listing the history's commits")?;
        let mut parents = HashMap::new();
        for o in listed {
            if o.kind == Kind::Commit {
                let c = parse_commit(&o.data).with_context(|| format!("commit {}", o.id))?;
                parents.insert(o.id, c.parents);
            }
        }
        let total = parents.len();
        parents.retain(|id, _| !has(id));
        h.done = total - parents.len();
        h.total = Some(total);
        h.todo = parents_first(parents);
        Ok(h)
    }
}

impl History {
    /// Commits fetched so far, with those the caller had before it began.
    pub fn done(&self) -> usize {
        self.done
    }

    /// Commits in the history, once known.
    pub fn total(&self) -> Option<usize> {
        self.total
    }

    /// Fresh credentials for the next requests (a token that expires).
    pub fn set_auth(&mut self, auth: Option<Credentials>) {
        self.auth = auth;
    }

    /// The next batch, `None` when the history is all fetched. `has` is asked again at the end,
    /// for what the tips themselves need (an annotated tag, or everything without `filter`).
    pub async fn next(&mut self, has: impl Fn(&ObjectId) -> bool) -> anyhow::Result<Option<Batch>> {
        if self.next < self.todo.len() {
            return self.next_commits().await.map(Some);
        }
        if self.finished {
            return Ok(None);
        }
        self.finished = true;
        let wants: Vec<ObjectId> = self.tips.iter().copied().filter(|o| !has(o)).collect();
        if wants.is_empty() {
            return Ok(None);
        }
        let mut haves: Vec<ObjectId> = self.refs.refs.iter().flat_map(|r| [Some(r.oid), r.peeled]).flatten().filter(|o| has(o)).collect();
        haves.extend(&self.haves);
        haves.sort();
        haves.dedup();
        let whole = self.total.is_none();
        let (objects, _) = self
            .client
            .fetch_pack(&self.url, self.auth.as_ref(), &self.caps, &wants, &haves, None, None)
            .await
            .map_err(|e| if whole && too_large(&e) { e.context("the history is too large to import in one fetch, and the server can't send it in parts (no partial fetches)") } else { e })?;
        let commits = objects.iter().filter(|o| o.kind == Kind::Commit).count();
        if whole {
            self.done += commits;
            self.total = Some(self.done);
        }
        Ok(Some(Batch { objects, commits }))
    }

    async fn next_commits(&mut self) -> anyhow::Result<Batch> {
        let mut dropped = 0;
        loop {
            let end = (self.next + self.step).min(self.todo.len());
            let batch = &self.todo[self.next..end];
            let ids: HashSet<ObjectId> = batch.iter().map(|(id, _)| *id).collect();
            let mut inner = HashSet::new();
            let mut haves = Vec::new();
            for (_, ps) in batch {
                for p in ps {
                    if ids.contains(p) {
                        inner.insert(*p);
                    } else {
                        haves.push(*p);
                    }
                }
            }
            haves.sort();
            haves.dedup();
            // The batch's heads: its other commits are their ancestors.
            let wants: Vec<ObjectId> = batch.iter().map(|(id, _)| *id).filter(|id| !inner.contains(id)).collect();
            let n = batch.len();
            let first = batch[0].0;
            match self.client.fetch_pack(&self.url, self.auth.as_ref(), &self.caps, &wants, &haves, None, None).await {
                Ok((objects, _)) => {
                    let bytes: u64 = objects.iter().map(|o| o.data.len() as u64).sum();
                    let per_commit = (bytes / n as u64).max(1);
                    self.step = usize::try_from(self.target / per_commit).unwrap_or(MAX_STEP).clamp(1, (n * 4).min(MAX_STEP));
                    self.next = end;
                    self.done += n;
                    let commits = objects.iter().filter(|o| o.kind == Kind::Commit).count();
                    return Ok(Batch { objects, commits });
                }
                Err(e) if too_large(&e) && n > 1 => self.step = n / 2,
                Err(e) if too_large(&e) => {
                    let max = self.client.limits().max_unpacked_bytes;
                    return Err(e.context(format!("commit {first} is too large to import: what it adds is over the {} MiB one fetch may bring", max >> 20)));
                }
                // A connection that dropped or stalled: the same batch again, a little later.
                Err(e) if dropped < NETWORK_RETRIES && e.chain().any(|c| c.is::<reqwest::Error>()) => {
                    dropped += 1;
                    tracing::debug!(error = %format!("{e:#}"), "fetching a batch of history again");
                    tokio::time::sleep(std::time::Duration::from_secs(2 << (2 * dropped))).await;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// Commits ordered parents first; parents outside the map don't count. Ties go by id, so the
/// order (and the batches) are the same every time.
pub(crate) fn parents_first(mut parents: HashMap<ObjectId, Vec<ObjectId>>) -> Vec<(ObjectId, Vec<ObjectId>)> {
    let mut roots: Vec<ObjectId> = parents.keys().copied().collect();
    roots.sort();
    let mut out = Vec::with_capacity(parents.len());
    let mut done: HashSet<ObjectId> = HashSet::with_capacity(parents.len());
    for root in roots {
        let mut stack = vec![(root, false)];
        while let Some((id, expanded)) = stack.pop() {
            if done.contains(&id) {
                continue;
            }
            if expanded {
                done.insert(id);
                out.push(id);
                continue;
            }
            stack.push((id, true));
            for p in &parents[&id] {
                if parents.contains_key(p) && !done.contains(p) {
                    stack.push((*p, false));
                }
            }
        }
    }
    out.into_iter().map(|id| { let ps = parents.remove(&id).unwrap_or_default(); (id, ps) }).collect()
}
