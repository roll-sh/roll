//! A repo's codebase index kept in object storage, so that its next owner takes it over and reads
//! only what landed since, instead of every file again (docs/code/cluster.md, "The index's copy").
//!
//! As the clone packs are: a copy is a generation of parts, written once under a name of its own, and
//! `current` names the one that counts, moved by a compare-and-swap once they're all there. Only a
//! repo's owner writes one, and only in a cluster: a single node keeps its disk.

use super::index::rested;
use crate::db::now_ms;
use crate::model::RepoRow;
use crate::Code;
use anyhow::{Context as _, ensure};
use code_index::{FORMAT, Index, RepoIndex};
use code_store::ChangesetId;
use parking_lot::Mutex;
use pg_storage::Objects;
use roll_crypto::sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How much of the index's file one part holds, and what it may take packed.
const PART: u64 = 8 << 20;
const PACKED_MOST: u64 = PART + (64 << 10);
/// How hard parts are packed: zstd's own default.
const PACK: i32 = 3;
/// An index bigger than this isn't kept.
const MOST: u64 = 2 << 30;
const CURRENT_MOST: u64 = 64 << 10;
/// Bytes a second to and from storage at most.
const RATE: u64 = 20 << 20;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
/// An index all of whose files were read longer ago than this is built again, beside the one that
/// goes on answering.
const BUILT_MS: i64 = 30 * DAY_MS;
/// A copy no `current` names goes after this: whoever still reads it is done by then.
const OLD_MS: i64 = 2 * HOUR_MS;
/// After a copy failed.
const AGAIN: Duration = Duration::from_secs(600);
/// A copy that keeps failing says so this often.
const SAY: Duration = Duration::from_secs(3600);
/// How long a repo's deletion waits for the copy under way to stop.
const STOP: Duration = Duration::from_secs(10);

/// When a repo's index is copied, and when a copy is taken over.
#[derive(Clone, Debug)]
pub struct IndexCopies {
    /// A node copies nothing before it has run this long, and then looks for what's due this often.
    pub first: Duration,
    pub look: Duration,
    /// The first copy: of an index with this many files, or whose build took this long.
    pub files: u64,
    pub took: Duration,
    /// The next ones: at most this often, once this many files changed (or one, a day later).
    pub every_ms: i64,
    pub changed: u64,
    /// A copy isn't taken over when more files changed since than this many percent of all it holds:
    /// building is quicker.
    pub behind: u64,
}

impl Default for IndexCopies {
    fn default() -> Self {
        IndexCopies {
            first: Duration::from_secs(600),
            look: Duration::from_secs(60),
            files: 1_000,
            took: Duration::from_secs(20),
            every_ms: HOUR_MS,
            changed: 200,
            behind: 25,
        }
    }
}

/// What `current` holds.
#[derive(Debug, Serialize, Deserialize)]
struct Current {
    id: String,
    made_ms: i64,
    /// The head the index is at.
    head: String,
    files: u64,
    /// The file's size.
    bytes: u64,
    parts: Vec<Part>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Part {
    /// Its size as it's stored (packed), and its SHA-256.
    bytes: u64,
    sha256: String,
}

impl Current {
    /// Whether it says something this node would have written: nothing's size is taken from it unasked.
    fn check(&self) -> anyhow::Result<()> {
        ensure!((1..=MOST).contains(&self.bytes), "its size is over the limit");
        ensure!(self.parts.len() as u64 == self.bytes.div_ceil(PART), "it has another number of parts than its size takes");
        ensure!(self.parts.iter().all(|p| (1..=PACKED_MOST).contains(&p.bytes)), "a part is over the limit");
        ensure!(made(&self.id).is_some() && self.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'), "its name isn't one");
        ensure!(self.head.strip_prefix("cs_").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())), "its head isn't one");
        Ok(())
    }

    /// How much of the file part `n` holds.
    fn part(&self, n: usize) -> usize {
        (self.bytes - n as u64 * PART).min(PART) as usize
    }
}

/// When a generation was begun: its name starts with it.
fn made(id: &str) -> Option<i64> {
    id.split_once('_')?.0.parse().ok()
}

/// Everything kept of a repo's index: never under `code/<repo id>/`, so the bucket can have a rule of
/// its own for it.
pub(crate) fn prefix(repo: &str) -> String {
    format!("code/index/{repo}")
}

fn root(repo: &str) -> String {
    format!("{}/v{FORMAT}", prefix(repo))
}

/// What a node knows of its repos' copies.
pub(crate) struct Copies {
    repos: Mutex<HashMap<String, Kept>>,
    /// The repo whose index is being copied.
    going: tokio::sync::watch::Sender<Option<String>>,
    /// Repos being deleted: nothing is copied or taken over.
    deleting: Mutex<HashMap<String, usize>>,
    /// One takeover at a time: the room left on the disk is looked at first.
    takes: tokio::sync::Semaphore,
}

#[derive(Clone, Debug, Default)]
struct Kept {
    /// The copy this index was taken from, or that was last made of it.
    copy: Option<(String, i64)>,
    /// Files changed since.
    changed: u64,
    /// Its build took long.
    slow: bool,
    /// One that turned out to be damaged.
    refused: Option<String>,
    next: Option<Instant>,
    said: Option<Instant>,
}

impl Kept {
    fn due(&self, rules: &IndexCopies, now: i64) -> bool {
        if self.changed == 0 || self.next.is_some_and(|n| Instant::now() < n) {
            return false;
        }
        match &self.copy {
            None => true,
            Some((_, made)) => now >= made + rules.every_ms && (self.changed >= rules.changed || now >= made + DAY_MS),
        }
    }
}

impl Default for Copies {
    fn default() -> Self {
        Copies {
            repos: Mutex::default(),
            going: tokio::sync::watch::Sender::new(None),
            deleting: Mutex::default(),
            takes: tokio::sync::Semaphore::new(1),
        }
    }
}

impl Copies {
    /// An index was built (from `files` files), or brought up to date by as many.
    pub(super) fn wrote(&self, repo: &str, files: usize, built_in: Option<Duration>, rules: &IndexCopies) {
        let mut repos = self.repos.lock();
        let kept = repos.entry(repo.to_string()).or_default();
        kept.changed += files as u64;
        if let Some(took) = built_in {
            (kept.copy, kept.next, kept.slow) = (None, None, took >= rules.took);
        }
    }

    pub(crate) fn forget(&self, repo: &str) {
        self.repos.lock().remove(repo);
    }

    /// The index turned out to be damaged: so may be the copy it came from, or that was made of it.
    pub(super) fn refuse(&self, repo: &str) {
        let mut repos = self.repos.lock();
        let kept = repos.entry(repo.to_string()).or_default();
        let refused = kept.copy.take().map(|c| c.0).or(kept.refused.take());
        *kept = Kept { refused, said: kept.said, ..Kept::default() };
    }

    fn deleting(&self, repo: &str) -> bool {
        self.deleting.lock().contains_key(repo)
    }

    /// Marks a repo as being deleted, and waits for its copy under way to stop. The mark goes with
    /// what's returned.
    pub(crate) async fn delete(self: &Arc<Self>, repo: &str) -> Deleting {
        *self.deleting.lock().entry(repo.to_string()).or_default() += 1;
        let mark = Deleting { copies: self.clone(), repo: repo.to_string() };
        let mut going = self.going.subscribe();
        let _ = tokio::time::timeout(STOP, going.wait_for(|g| g.as_deref() != Some(repo))).await;
        mark
    }
}

pub(crate) struct Deleting {
    copies: Arc<Copies>,
    repo: String,
}

impl Drop for Deleting {
    fn drop(&mut self) {
        let mut all = self.copies.deleting.lock();
        if let Some(n) = all.get_mut(&self.repo) {
            *n -= 1;
            if *n == 0 {
                all.remove(&self.repo);
            }
        }
    }
}

/// Says which repo's index is being copied, until it's dropped.
struct Going<'a>(&'a Copies);

impl Drop for Going<'_> {
    fn drop(&mut self) {
        self.0.going.send_replace(None);
    }
}

/// Tells the thread that copies the file that nobody waits for it any more.
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// A generation being written: it goes again, however its writing ends, unless it was named `current`.
struct Unfinished {
    objects: Objects,
    path: Option<String>,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        let Some(path) = self.path.take() else { return };
        let objects = self.objects.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                if let Err(e) = objects.delete_prefix(&path).await {
                    tracing::warn!(path, error = format!("{e:#}"), "removing an unfinished copy of a codebase index");
                }
            });
        }
    }
}

/// Waits until `bytes` since `started` are no more than [`RATE`].
async fn paced(started: Instant, bytes: u64) {
    tokio::time::sleep_until((started + Duration::from_secs_f64(bytes as f64 / RATE as f64)).into()).await;
}

impl Code {
    /// Copies what's due, one repo at a time.
    pub(crate) async fn run_index_copies(self: Arc<Self>) {
        let rules = self.config.review.index_copies.clone();
        tokio::time::sleep(rules.first).await;
        loop {
            let now = now_ms();
            let due: Vec<String> = self.ai.copies.repos.lock().iter().filter(|(_, k)| k.due(&rules, now)).map(|(id, _)| id.clone()).collect();
            for id in due {
                let (code, repo) = (self.clone(), id.clone());
                let copied = super::index::caught(async move { code.while_owner_yielding(&repo, code.copy_index(&repo)).await.unwrap_or(Ok(())) }).await;
                if let Err(e) = copied {
                    self.index_copy_failed(&id, &e);
                }
            }
            tokio::time::sleep(rules.look).await;
        }
    }

    fn index_copy_failed(&self, repo: &str, e: &anyhow::Error) {
        let now = Instant::now();
        let mut repos = self.ai.copies.repos.lock();
        let Some(kept) = repos.get_mut(repo) else { return };
        kept.next = Some(now + AGAIN);
        if kept.said.is_none_or(|said| now >= said + SAY) {
            kept.said = Some(now);
            tracing::warn!(repo, error = format!("{e:#}"), "copying a codebase index to storage: tried again every ten minutes, said once an hour");
        }
    }

    /// Whether this node may still write a repo's index, here or in storage.
    fn may_index(&self, repo: &str) -> anyhow::Result<()> {
        ensure!(!self.ai.copies.deleting(repo), "the repository is being deleted");
        ensure!(self.owns_repo(repo), "the repository moved");
        ensure!(self.db.repo_by_id(repo)?.is_some(), "the repository was deleted");
        Ok(())
    }

    fn indexes(&self) -> anyhow::Result<Arc<Index>> {
        self.ai.index.clone().context("code search is off on this server")
    }

    /// The copy that counts, and its version for the next one to replace.
    async fn current_index(&self, repo: &str) -> anyhow::Result<Option<(Current, pg_storage::ObjectVersion)>> {
        let key = format!("{}/current", root(repo));
        match self.objects.size(&key).await? {
            None => return Ok(None),
            Some(size) => ensure!(size <= CURRENT_MOST, "what says which copy counts is over the limit"),
        }
        let Some((bytes, version)) = self.objects.get_versioned(&key).await? else { return Ok(None) };
        let current: Current = serde_json::from_slice(&bytes)?;
        current.check()?;
        Ok(Some((current, version)))
    }

    /// Whether a repo's index was copied lately: its next owner takes it over before anyone asks.
    pub(crate) async fn index_kept(&self, repo: &str) -> bool {
        self.cluster().is_some() && matches!(self.current_index(repo).await, Ok(Some((c, _))) if c.made_ms > now_ms() - 2 * DAY_MS)
    }

    // ── writing ──

    async fn copy_index(&self, repo: &str) -> anyhow::Result<()> {
        let rules = &self.config.review.index_copies;
        let Some(r) = self.db.repo_by_id(repo)? else {
            self.ai.copies.forget(repo);
            return Ok(());
        };
        self.ai.copies.going.send_replace(Some(repo.to_string()));
        let _going = Going(&self.ai.copies);
        self.may_index(repo)?;
        let ((files, bytes), built) = self.with_index(repo, |idx| Ok((idx.size()?, idx.built()?))).await?;
        let kept = self.ai.copies.repos.lock().get(repo).cloned().unwrap_or_default();
        if kept.copy.is_none() && files < rules.files && !kept.slow {
            // Built again as quickly. Looked at once more when it changes.
            if let Some(k) = self.ai.copies.repos.lock().get_mut(repo) {
                k.changed = k.changed.saturating_sub(kept.changed);
            }
            return Ok(());
        }
        if built.is_some_and(|b| b < now_ms() - BUILT_MS) {
            self.build_again(&r).await?;
        }
        if bytes > MOST {
            tracing::info!(repo = %r.full_name(), mb = bytes >> 20, "a codebase index is too big to be copied to storage");
            if let Some(k) = self.ai.copies.repos.lock().get_mut(repo) {
                k.next = Some(Instant::now() + Duration::from_secs(86_400));
            }
            return Ok(());
        }
        // `None`: what's there can't be read, so nothing is known of it but its version.
        let old = self.current_index(repo).await;
        let before = match &old {
            Ok(old) => old.as_ref().map(|o| o.1.clone()),
            Err(_) => self.objects.version(&format!("{}/current", root(repo))).await?,
        };
        let old = old.ok().flatten().map(|o| o.0);
        let made = self.write_index(&r, files, before).await?;
        if let Some(k) = self.ai.copies.repos.lock().get_mut(repo) {
            (k.copy, k.next, k.said) = (Some((made.id.clone(), made.made_ms)), None, None);
            k.changed = k.changed.saturating_sub(kept.changed);
        }
        self.clear_index_copies(repo, &made, old.as_ref()).await
    }

    async fn write_index(&self, r: &RepoRow, files: u64, before: Option<pg_storage::ObjectVersion>) -> anyhow::Result<Current> {
        let (index, me, repo) = (self.indexes()?, self.me.upgrade().context("the server is stopping")?, r.id.clone());
        let started = Instant::now();
        let made_ms = now_ms();
        let stop = Stop(Arc::default());
        let stopped = stop.0.clone();
        let copied = tokio::task::spawn_blocking(move || {
            let (_, bytes) = index.repo(&repo)?.size()?;
            ensure!(index.room() >= 2 * bytes, "there's no room for it on this server's disk");
            index.copy(&repo, |took| {
                ensure!(!stopped.load(Ordering::Relaxed), "the copy was stopped");
                ensure!(!me.ai.copies.deleting(&repo), "the repository is being deleted");
                std::thread::sleep(took * super::index::REST);
                Ok(())
            })
        })
        .await??
        .context("the index isn't built")?;
        drop(stop);
        let bytes = tokio::fs::metadata(copied.file.path()).await?.len();
        ensure!((1..=MOST).contains(&bytes), "its size is over the limit");
        let id = crate::new_id(&made_ms.to_string());
        let mut made = Current { id, made_ms, head: copied.head.clone(), files, bytes, parts: Vec::new() };
        let path = format!("{}/{}", root(&r.id), made.id);
        let mut unfinished = Unfinished { objects: self.objects.clone(), path: Some(path.clone()) };
        let (sending, mut sent) = (Instant::now(), 0);
        for n in 0..bytes.div_ceil(PART) as usize {
            self.may_index(&r.id)?;
            let (file, len) = (copied.file.path().to_path_buf(), made.part(n));
            let (packed, sha256) = rested(move || {
                let mut f = std::fs::File::open(&file)?;
                f.seek(SeekFrom::Start(n as u64 * PART))?;
                let mut part = vec![0; len];
                f.read_exact(&mut part)?;
                let packed = zstd::bulk::compress(&part, PACK)?;
                let sha256 = hex::encode(Sha256::digest(&packed));
                Ok((packed, sha256))
            })
            .await?;
            made.parts.push(Part { bytes: packed.len() as u64, sha256 });
            sent += packed.len() as u64;
            self.objects.put(&format!("{path}/{n}"), packed.into()).await?;
            paced(sending, sent).await;
        }
        made.check()?;
        self.may_index(&r.id)?;
        // From here on it may be the one that counts, also when the answer never comes.
        unfinished.path = None;
        let named = self.objects.put_if(&format!("{}/current", root(&r.id)), serde_json::to_vec(&made)?.into(), before.as_ref()).await?;
        if named.is_none() {
            unfinished.path = Some(path);
            anyhow::bail!("another server copied it meanwhile");
        }
        tracing::info!(repo = %r.full_name(), files, mb = bytes >> 20, packed_mb = sent >> 20, seconds = started.elapsed().as_secs(), "copied a codebase index to storage");
        Ok(made)
    }

    /// Removes the copies nobody takes over any more: all but the one just made and the one before,
    /// once they're old enough that nobody reads them, and older formats' a day after this one's.
    async fn clear_index_copies(&self, repo: &str, made_now: &Current, before: Option<&Current>) -> anyhow::Result<()> {
        let prefix = prefix(repo);
        for (key, _) in self.objects.list(&prefix).await? {
            let Some((format, rest)) = key.strip_prefix(&format!("{prefix}/v")).and_then(|k| k.split_once('/')) else { continue };
            let Ok(format) = format.parse::<i64>() else { continue };
            let old = if format == FORMAT {
                let id = rest.split('/').next().unwrap_or_default();
                id != made_now.id && before.is_none_or(|b| b.id != id) && made(id).is_some_and(|at| at < made_now.made_ms - OLD_MS)
            } else {
                format < FORMAT && before.is_some_and(|b| b.made_ms < made_now.made_ms - DAY_MS)
            };
            if old {
                self.objects.delete(&key).await?;
            }
        }
        Ok(())
    }

    /// Reads every file again for a new index beside the repo's, which goes on answering until the new
    /// one is at the same head and takes its place.
    async fn build_again(&self, r: &RepoRow) -> anyhow::Result<()> {
        let index = self.indexes()?;
        let i = (index.clone(), r.id.clone());
        let new = tokio::task::spawn_blocking(move || i.0.open_beside(i.0.beside(&i.1)?)).await??;
        self.bring_index(r, &new).await?;
        // What landed meanwhile, before searches wait for it.
        self.bring_index(r, &new).await?;
        let lock = self.index_lock(&r.id);
        let _one = lock.lock().await;
        self.bring_index(r, &new).await?;
        self.may_index(&r.id)?;
        ensure!(new.head()?.is_some(), "it wasn't built to its end");
        let repo = r.id.clone();
        tokio::task::spawn_blocking(move || index.put(&repo, new)).await??;
        Ok(())
    }

    // ── taking over ──

    /// A repo's index from its copy in storage, when there's one that's quicker to bring to `head`
    /// than building it. The caller holds the repo's index lock.
    pub(super) async fn take_index(&self, r: &RepoRow, head: &ChangesetId) -> Option<Arc<RepoIndex>> {
        self.cluster()?;
        match self.fetch_index(r, head).await {
            Ok(idx) => idx,
            Err(e) => {
                tracing::warn!(repo = %r.full_name(), error = format!("{e:#}"), "taking a codebase index over from storage: it's built instead");
                None
            }
        }
    }

    async fn fetch_index(&self, r: &RepoRow, head: &ChangesetId) -> anyhow::Result<Option<Arc<RepoIndex>>> {
        let _one = self.ai.copies.takes.acquire().await?;
        let started = Instant::now();
        let Some((current, _)) = self.current_index(&r.id).await? else { return Ok(None) };
        if self.ai.copies.repos.lock().get(&r.id).is_some_and(|k| k.refused.as_ref() == Some(&current.id)) {
            return Ok(None);
        }
        let from = self.store.resolve(&r.id, &current.head)?.context("it's at a head that isn't there")?;
        let behind = if from == *head { 0 } else { self.store.compare(&r.id, &from, head)?.len() };
        if behind as u64 * 100 > current.files.saturating_mul(self.config.review.index_copies.behind) {
            tracing::info!(repo = %r.full_name(), behind, "a codebase index's copy is far behind: it's built instead");
            return Ok(None);
        }
        let index = self.indexes()?;
        let (i, repo, bytes) = (index.clone(), r.id.clone(), current.bytes);
        let file = tokio::task::spawn_blocking(move || {
            ensure!(i.room() >= 2 * bytes, "there's no room for it on this server's disk");
            i.beside(&repo)
        })
        .await??;
        let (taking, mut taken) = (Instant::now(), 0);
        for (n, part) in current.parts.iter().enumerate() {
            self.may_index(&r.id)?;
            let key = format!("{}/{}/{n}", root(&r.id), current.id);
            let (packed, size) = self.objects.get_range_sized(&key, 0..part.bytes).await?.with_context(|| format!("part {n} isn't there"))?;
            ensure!(size == part.bytes, "part {n} has another size");
            let (to, len, sha256) = (file.path().to_path_buf(), current.part(n), part.sha256.clone());
            rested(move || {
                ensure!(hex::encode(Sha256::digest(&packed)) == sha256, "part {n} isn't what was written");
                let part = zstd::bulk::decompress(&packed, len)?;
                ensure!(part.len() == len, "part {n} has another size unpacked");
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&to)?;
                f.write_all(&part)?;
                // Now, not all of it at once later: whoever writes beside it would wait for that.
                f.sync_data()?;
                Ok(())
            })
            .await?;
            taken += part.bytes;
            paced(taking, taken).await;
        }
        self.may_index(&r.id)?;
        let (repo, at) = (r.id.clone(), current.head.clone());
        let idx = tokio::task::spawn_blocking(move || {
            index.check(&file, &at)?;
            index.put(&repo, index.open_beside(file)?)
        })
        .await??;
        let mut repos = self.ai.copies.repos.lock();
        let kept = repos.entry(r.id.clone()).or_default();
        (kept.copy, kept.changed) = (Some((current.id, current.made_ms)), 0);
        tracing::info!(repo = %r.full_name(), files = current.files, mb = current.bytes >> 20, packed_mb = taken >> 20, behind, seconds = started.elapsed().as_secs(), "took a codebase index over from storage");
        Ok(Some(idx))
    }

    /// Drops an index that turned out to be damaged: the next search, or landing, has a new one built,
    /// and never from the same copy.
    pub(super) async fn drop_damaged_index(&self, repo: &str, e: &anyhow::Error) -> anyhow::Result<()> {
        tracing::error!(repo, error = format!("{e:#}"), "a codebase index is damaged: it's built again");
        self.ai.copies.refuse(repo);
        let (index, repo) = (self.indexes()?, repo.to_string());
        tokio::task::spawn_blocking(move || index.remove(&repo)).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What's in storage decides nothing about sizes and names that this node wouldn't have written.
    #[test]
    fn what_counts_is_checked() {
        let good = || Current {
            id: "1766740000000_abc".into(),
            made_ms: 1_766_740_000_000,
            head: format!("cs_{}", "a".repeat(64)),
            files: 1,
            bytes: PART + 1,
            parts: (0..2).map(|_| Part { bytes: 10, sha256: String::new() }).collect(),
        };
        good().check().unwrap();
        assert_eq!((good().part(0), good().part(1)), (PART as usize, 1));
        let bad: [fn(&mut Current); 7] = [
            |c| c.id = "1_../../x".into(),
            |c| c.id = "x".into(),
            |c| c.head = "main".into(),
            |c| c.bytes = 0,
            |c| c.bytes = MOST + 1,
            |c| c.bytes = 3 * PART,
            |c| c.parts[1].bytes = PACKED_MOST + 1,
        ];
        for (n, change) in bad.iter().enumerate() {
            let mut c = good();
            change(&mut c);
            assert!(c.check().is_err(), "{n}");
        }
    }

    #[test]
    fn a_copy_is_made_once_enough_changed() {
        let rules = IndexCopies::default();
        let kept = |changed, copied: Option<i64>| Kept { changed, copy: copied.map(|at| (String::new(), at)), ..Kept::default() };
        assert!(kept(1, None).due(&rules, 0) && !kept(0, None).due(&rules, 0));
        for (changed, after, due) in [(200, HOUR_MS, true), (200, HOUR_MS - 1, false), (199, HOUR_MS, false), (1, DAY_MS, true), (0, DAY_MS, false)] {
            assert_eq!(kept(changed, Some(0)).due(&rules, after), due, "{changed} files, {after} ms later");
        }
        let failed = Kept { next: Some(Instant::now() + AGAIN), ..kept(1, None) };
        assert!(!failed.due(&rules, 0));
    }
}
