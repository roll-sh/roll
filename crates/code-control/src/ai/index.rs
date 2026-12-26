//! Keeping each repo's codebase index at its default branch's head, and searching it.
//!
//! Landings on a default branch mark the repo dirty; one task brings dirty repos up to date,
//! one at a time, from the diff between the indexed head and the current one. A repo that was
//! never indexed is built on first use (a deep review, a search), file by file.

use crate::model::RepoRow;
use crate::{Code, Error, Result, cs_id};
use anyhow::Context as _;
use async_trait::async_trait;
use code_index::{CatchUp, Look, Posting, Query, RepoIndex, Update};
use code_store::{ChangesetId, Oid, Store};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

/// Files an index is given in one step at most, and their bytes together.
const BATCH: usize = 25;
const BATCH_BYTES: usize = 512 << 10;
/// Files a first build reads from object storage together at most, and their bytes together.
const READS: usize = 16;
const READ_BYTES: u64 = 4 << 20;
/// Trigrams (16 bytes each) a first build keeps before it writes them, and per transaction.
const POSTINGS: usize = 2_000_000;
const POST: usize = 20_000;
/// After each step of its writing an index rests this many times as long as the step took: a build takes a
/// third of one processor at most.
pub(super) const REST: u32 = 2;
/// Code searches at once on a node: each has a thread of its own.
pub(crate) const SEARCHES: usize = 4;
/// How long a search looks before it answers with what it has, and where to go on.
const SEARCH_TIME: Duration = Duration::from_secs(2);
/// How long a request waits for an index built before to catch up, whatever it waits for a first
/// build: mostly a file or two.
const CATCH_UP: Duration = Duration::from_secs(1);
/// How long a build that failed waits before the next may start: doubled each time it fails
/// again, up to `RETRY_MAX`.
const RETRY: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(30 * 60);
/// Files a first build indexes at most (the rest of a huge repo isn't searchable).
const MAX_BUILD_FILES: usize = 200_000;

/// Files to index: each path with its blob and size, or nothing for one that's gone.
type Files = Vec<(String, Option<(Oid, u64)>)>;

/// Reads the files a search finds no text of in the index: those that aren't as the index has them,
/// and at the index's head those there was no room for.
struct StoreSource {
    store: Arc<Store>,
    repo: String,
    changed: HashMap<String, (Oid, u64)>,
    head: Option<ChangesetId>,
}

impl StoreSource {
    async fn one(&self, path: &str) -> anyhow::Result<Vec<u8>> {
        if let Some((oid, size)) = self.changed.get(path) {
            return Ok(self.store.read_blob(&self.repo, oid, *size).await?.to_vec());
        }
        let head = self.head.as_ref().ok_or_else(|| anyhow::anyhow!("no index to read a file of"))?;
        Ok(self.store.read_file(&self.repo, head, path).await?.map_or_else(Vec::new, |f| f.data.to_vec()))
    }
}

#[async_trait]
impl code_index::Source for StoreSource {
    async fn read(&self, paths: &[&str]) -> anyhow::Result<Vec<Vec<u8>>> {
        let mut reads = Vec::with_capacity(paths.len());
        for path in paths {
            reads.push(self.one(path));
        }
        futures::future::try_join_all(reads).await
    }
}

/// What an index is about to be given. It's written on a blocking thread (finding symbols and
/// SQLite take a while), a little at a time with a rest after each: the node's own threads go on
/// answering requests.
struct Writer {
    idx: Arc<RepoIndex>,
    batch: Vec<Update>,
    bytes: usize,
    /// A first build's trigrams, written sorted, many files' together.
    postings: Option<Vec<Posting>>,
    /// The head an update goes on from.
    from: Option<String>,
    /// What it has written so far, when it's more than one step: seen once it's all there.
    so_far: Option<CatchUp>,
}

impl Writer {
    /// Without a head to go on from it's a first build.
    fn new(idx: Arc<RepoIndex>, from: Option<String>) -> Writer {
        Writer { idx, batch: Vec::new(), bytes: 0, postings: from.is_none().then(Vec::new), from, so_far: None }
    }

    async fn add(&mut self, path: String, content: Option<Vec<u8>>) -> anyhow::Result<()> {
        self.bytes += content.as_ref().map_or(0, Vec::len);
        self.batch.push(Update { path, content });
        if self.batch.len() >= BATCH || self.bytes >= BATCH_BYTES {
            self.write().await?;
        }
        if self.postings.as_ref().is_some_and(|p| p.len() >= POSTINGS) {
            self.post().await?;
        }
        Ok(())
    }

    /// The rest, and the head the index is at now.
    async fn finish(mut self, head: String) -> anyhow::Result<()> {
        if self.postings.is_some() {
            self.write().await?;
            self.post().await?;
            for nth in 0.. {
                let idx = self.idx.clone();
                if !rested(move || idx.by_name(nth)).await? {
                    break;
                }
            }
        }
        tokio::task::spawn_blocking(move || match (self.so_far, self.from) {
            (Some(so_far), _) => so_far.finish(&head, &self.batch),
            (None, Some(from)) => self.idx.catch_up(&from)?.finish(&head, &self.batch),
            (None, None) => {
                self.idx.set_built(crate::db::now_ms())?;
                self.idx.apply(&head, &self.batch)
            }
        })
        .await?
    }

    async fn write(&mut self) -> anyhow::Result<()> {
        let (idx, batch, first, so_far) = (self.idx.clone(), std::mem::take(&mut self.batch), self.postings.take(), self.so_far.take());
        let from = self.from.clone().unwrap_or_default();
        self.bytes = 0;
        (self.postings, self.so_far) = rested(move || match first {
            Some(mut postings) => idx.add(&batch, &mut postings).map(|()| (Some(postings), None)),
            None => {
                let so_far = so_far.map_or_else(|| idx.catch_up(&from), Ok)?;
                Ok((None, Some(so_far.write(&batch)?)))
            }
        })
        .await?;
        Ok(())
    }

    async fn post(&mut self) -> anyhow::Result<()> {
        let mut postings = self.postings.replace(Vec::new()).unwrap_or_default();
        let postings = Arc::new(
            rested(move || {
                postings.sort_unstable();
                Ok(postings)
            })
            .await?,
        );
        for from in (0..postings.len()).step_by(POST) {
            let (idx, postings) = (self.idx.clone(), postings.clone());
            rested(move || idx.post(&postings[from..postings.len().min(from + POST)])).await?;
        }
        Ok(())
    }
}

/// Runs a step of an index's writing on a blocking thread, then rests.
pub(super) async fn rested<T: Send + 'static>(step: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> anyhow::Result<T> {
    let (done, took) = tokio::task::spawn_blocking(move || {
        let t = std::time::Instant::now();
        (step(), t.elapsed())
    })
    .await?;
    tokio::time::sleep(took * REST).await;
    done
}

/// Runs `work` on a blocking thread, for work that computes between its reads. It stops, the next
/// time it waits for one, once nobody waits for its answer.
async fn off_the_runtime<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> anyhow::Result<T> {
    let (mut tx, rx) = tokio::sync::oneshot::channel();
    let rt = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        rt.block_on(async move {
            let done = tokio::select! {
                v = work => Some(v),
                _ = tx.closed() => None,
            };
            if let Some(v) = done {
                let _ = tx.send(v);
            }
        })
    });
    Ok(rx.await?)
}

/// Runs `work` in a task of its own: if it panics, it has failed, and whoever waits goes on.
pub(super) async fn caught(work: impl Future<Output = anyhow::Result<()>> + Send + 'static) -> anyhow::Result<()> {
    tokio::spawn(work).await?
}

/// Whether an index's work under way worked, once it's done.
pub(crate) type Done = tokio::sync::watch::Receiver<Option<bool>>;

/// Did it work, by `until`? Without a wait it isn't waited for at all.
async fn worked(done: &mut Done, until: tokio::time::Instant) -> bool {
    if until <= tokio::time::Instant::now() {
        return *done.borrow() == Some(true);
    }
    matches!(tokio::time::timeout_at(until, done.wait_for(Option::is_some)).await, Ok(Ok(d)) if *d == Some(true))
}

impl Code {
    /// Reads or writes a repo's index on a blocking thread (it's a file).
    pub(crate) async fn with_index<T: Send + 'static>(&self, repo: &str, f: impl FnOnce(&Arc<RepoIndex>) -> anyhow::Result<T> + Send + 'static) -> anyhow::Result<T> {
        let index = self.ai.index.clone().ok_or_else(|| anyhow::anyhow!("code search is off on this server"))?;
        let id = repo.to_string();
        let e = match tokio::task::spawn_blocking(move || f(&index.repo(&id)?)).await? {
            Ok(done) => return Ok(done),
            Err(e) => e,
        };
        if code_index::damaged(&e) {
            self.drop_damaged_index(repo, &e).await?;
        }
        Err(e)
    }

    /// One update of a repo's index at a time.
    pub(super) fn index_lock(&self, repo: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.ai.index_locks.lock().entry(repo.to_string()).or_default().clone()
    }

    /// The head a repo's index is at (`None`: never built).
    pub(crate) async fn index_head(&self, repo: &str) -> anyhow::Result<Option<String>> {
        self.with_index(repo, |idx| idx.head()).await
    }

    pub(crate) async fn run_indexer(self: Arc<Self>) {
        let mut landed = self.store.subscribe_all();
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                match landed.recv().await {
                    Ok(ev) => {
                        let Ok(r) = me.repo_by_id(&ev.repo) else { continue };
                        if ev.ref_name == code_store::full_ref(&r.default_branch) {
                            me.ai.index_dirty.lock().insert(ev.repo.clone());
                            me.ai.index_wake.notify_one();
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                }
            }
        });
        loop {
            self.ai.index_wake.notified().await;
            // Coalesce a burst of landings.
            tokio::time::sleep(Duration::from_millis(250)).await;
            let dirty: Vec<String> = std::mem::take(&mut *self.ai.index_dirty.lock()).into_iter().collect();
            for id in dirty {
                // A repo that moved away is indexed by its new owner.
                if !self.owns_repo(&id) {
                    continue;
                }
                let Ok(r) = self.repo_by_id(&id) else { continue };
                // Only repos that were indexed before follow along; others build on first use.
                let built = self.index_head(&r.id).await.ok().flatten().is_some();
                let (code, repo) = (self.clone(), r.clone());
                if built && let Err(e) = caught(async move { code.index_repo(&repo).await }).await {
                    tracing::warn!(repo = %r.full_name(), error = format!("{e:#}"), "updating the codebase index");
                }
            }
        }
    }

    /// Bring a repo's index to its default head (building it the first time).
    pub async fn index_repo(&self, r: &RepoRow) -> anyhow::Result<()> {
        if self.ai.index.is_none() {
            return Ok(());
        }
        let lock = self.index_lock(&r.id);
        let _one = lock.lock().await;
        let Some(head) = self.head(r).map_err(|e| anyhow::anyhow!(e.to_string()))? else { return Ok(()) };
        let (mut idx, cur) = self.with_index(&r.id, |idx| Ok((idx.clone(), idx.head()?))).await?;
        if cur.is_none()
            && let Some(taken) = self.take_index(r, &head).await
        {
            idx = taken;
        }
        let Err(e) = self.bring_index(r, &idx).await else { return Ok(()) };
        if !code_index::damaged(&e) {
            return Err(e);
        }
        self.drop_damaged_index(&r.id, &e).await?;
        let new = self.with_index(&r.id, |idx| Ok(idx.clone())).await?;
        self.bring_index(r, &new).await
    }

    /// Brings `idx`, a repo's index or one that's to be, to the repo's default head: from the
    /// difference, or from every file when it's at none. One at a time.
    pub(super) async fn bring_index(&self, r: &RepoRow, idx: &Arc<RepoIndex>) -> anyhow::Result<()> {
        let Some(head) = self.head(r).map_err(|e| anyhow::anyhow!(e.to_string()))? else { return Ok(()) };
        let (target, i) = (cs_id(&head), idx.clone());
        let cur = tokio::task::spawn_blocking(move || i.head()).await??;
        if cur.as_ref() == Some(&target) {
            return Ok(());
        }
        let from = match cur.as_deref() {
            Some(c) => self.store.resolve(&r.id, c)?,
            None => None,
        };
        let Some(from) = from else { return self.first_index(r, idx.clone(), head).await };
        let diffs = self.store.compare(&r.id, &from, &head)?;
        let ids: Vec<Oid> = diffs.iter().filter_map(|d| d.new_oid).collect();
        let sizes = self.store.blob_sizes(&r.id, &ids)?;
        let files: Vec<_> = diffs.iter().map(|d| (d.path.to_string(), d.new_oid.and_then(|o| Some((o, *sizes.get(&o)?))))).collect();
        let mut out = Writer::new(idx.clone(), cur);
        self.read_into(r, &mut out, files, || true).await?;
        out.finish(target).await?;
        self.ai.copies.wrote(&r.id, diffs.len(), None, &self.config.review.index_copies);
        Ok(())
    }

    /// A repo's first index, from every file at `head`. How it goes is in the log: it takes a while,
    /// and searches wait for it. (One that fails is logged by who asked for it.)
    async fn first_index(&self, r: &RepoRow, idx: Arc<RepoIndex>, head: ChangesetId) -> anyhow::Result<()> {
        let _first = self.ai.first_builds.acquire().await?;
        let started = std::time::Instant::now();
        let (store, repo, i) = (self.store.clone(), r.id.clone(), idx.clone());
        let files = tokio::task::spawn_blocking(move || -> anyhow::Result<Files> {
            i.clear()?;
            let mut out = Vec::new();
            crate::reads::walk(&store, &repo, &head, MAX_BUILD_FILES * 2, |e| {
                let size = e.size.unwrap_or(0);
                if e.kind == code_store::EntryKind::File && out.len() < MAX_BUILD_FILES && size <= code_index::MAX_FILE_BYTES as u64 {
                    out.push((e.path.clone(), Some((e.oid, size))));
                }
            })?;
            Ok(out)
        })
        .await??;
        let (repo, all) = (r.full_name(), files.len());
        tracing::info!(%repo, files = all, mb = files.iter().filter_map(|f| f.1).map(|b| b.1).sum::<u64>() >> 20, "building a codebase index");
        let mut out = Writer::new(idx, None);
        // One that moved to another node is that node's to build.
        let done = self.read_into(r, &mut out, files, || self.owns_repo(&r.id)).await?;
        if done < all {
            tracing::info!(%repo, done, files = all, seconds = started.elapsed().as_secs(), "a codebase index's build stopped: the repository moved");
            return Ok(());
        }
        out.finish(cs_id(&head)).await.with_context(|| format!("after all {all} files"))?;
        tracing::info!(%repo, files = all, seconds = started.elapsed().as_secs(), "built a codebase index");
        self.ai.copies.wrote(&r.id, all, Some(started.elapsed()), &self.config.review.index_copies);
        Ok(())
    }

    /// Reads files for an index and hands them to its writer, a few at once, while `go` says so. A file
    /// that's gone (`None`), or too big for an index, goes from it. How many it got to.
    async fn read_into(&self, r: &RepoRow, out: &mut Writer, files: Files, go: impl Fn() -> bool) -> anyhow::Result<usize> {
        let (all, mut done) = (files.len(), 0);
        let mut files = files.into_iter().map(|(path, blob)| (path, blob.filter(|b| b.1 <= code_index::MAX_FILE_BYTES as u64))).peekable();
        while files.peek().is_some() {
            if !go() {
                return Ok(done);
            }
            // The next few are read together, to their end before any is written: a read that waits
            // for the writing could run out of its own time.
            let (mut reads, mut bytes) = (Vec::with_capacity(READS), 0);
            let size = |f: &(String, Option<(Oid, u64)>)| f.1.map_or(0, |b| b.1);
            while let Some((path, blob)) = files.next_if(|f| reads.is_empty() || (reads.len() < READS && bytes + size(f) <= READ_BYTES)) {
                bytes += blob.map_or(0, |b| b.1);
                reads.push(self.read_for_index(&r.id, path, blob));
            }
            for (path, content) in futures::future::try_join_all(reads).await.with_context(|| format!("after {done} of {all} files"))? {
                out.add(path, content).await.with_context(|| format!("after {done} of {all} files"))?;
                done += 1;
            }
        }
        Ok(done)
    }

    async fn read_for_index(&self, repo: &str, path: String, blob: Option<(Oid, u64)>) -> anyhow::Result<(String, Option<Vec<u8>>)> {
        let content = match blob {
            Some((oid, size)) => Some(self.store.read_blob(repo, &oid, size).await?.to_vec()),
            None => None,
        };
        Ok((path, content))
    }

    /// Is the repo's index usable now, at its default head? If not, it's brought there in the
    /// background: one indexed before from the difference, one never indexed from every file.
    /// This waits up to `wait` for it (`CATCH_UP` at least for the difference), and says `false`
    /// while it's still going (or while one that failed waits to start again).
    pub(crate) async fn index_ready(&self, r: &RepoRow, wait: Duration) -> anyhow::Result<bool> {
        if self.ai.index.is_none() {
            return Ok(false);
        }
        let at = self.index_head(&r.id).await?;
        let Some(head) = self.head(r).map_err(|e| anyhow::anyhow!(e.to_string()))?.map(|h| cs_id(&h)) else { return Ok(at.is_some()) };
        if at.as_ref() == Some(&head) {
            return Ok(true);
        }
        let until = tokio::time::Instant::now() + if at.is_some() { wait.max(CATCH_UP) } else { wait };
        let Some((mut done, ours)) = self.start_index(r) else { return Ok(false) };
        if !worked(&mut done, until).await {
            return Ok(false);
        }
        // One that was under way may have begun before `head` landed. The next begins after it.
        if !ours && self.index_head(&r.id).await? != Some(head) {
            let Some((mut done, _)) = self.start_index(r) else { return Ok(false) };
            if !worked(&mut done, until).await {
                return Ok(false);
            }
        }
        Ok(self.index_head(&r.id).await?.is_some())
    }

    /// Brings a repo's index to its default head in the background: the work under way, or else a
    /// new one (and `true`). `None` while one that failed waits to start again.
    fn start_index(&self, r: &RepoRow) -> Option<(Done, bool)> {
        let mut building = self.ai.building.lock();
        if let Some(done) = building.get(&r.id) {
            return Some((done.clone(), false));
        }
        if self.ai.build_failed.lock().get(&r.id).is_some_and(|(_, next)| *next > std::time::Instant::now()) {
            return None;
        }
        let me = self.me.upgrade()?;
        let (tx, rx) = tokio::sync::watch::channel(None);
        building.insert(r.id.clone(), rx.clone());
        let r = r.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let (code, repo) = (me.clone(), r.clone());
            let done = caught(async move { code.index_repo(&repo).await }).await;
            let worked = done.is_ok();
            match done {
                Ok(()) => drop(me.ai.build_failed.lock().remove(&r.id)),
                Err(e) => {
                    let mut failed = me.ai.build_failed.lock();
                    let times = failed.get(&r.id).map_or(0, |f| f.0);
                    let wait = (RETRY * (1 << times.min(6))).min(RETRY_MAX);
                    failed.insert(r.id.clone(), (times + 1, std::time::Instant::now() + wait));
                    tracing::warn!(repo = %r.full_name(), error = format!("{e:#}"), seconds = started.elapsed().as_secs(), wait = ?wait, "building the codebase index");
                }
            }
            me.ai.building.lock().remove(&r.id);
            let _ = tx.send(Some(worked));
        });
        Some((rx, true))
    }

    /// `GET /repos/{o}/{r}/search?q=&regex=&case=&path=&limit=&rev=`: code search. The index
    /// follows the default branch; for any other revision (a change's head, a branch) the files
    /// that differ from the default head are searched directly at that revision and the index
    /// answers for the rest.
    #[allow(clippy::too_many_arguments)]
    pub async fn search_code(&self, r: &RepoRow, q: &str, regex: bool, case_sensitive: bool, path: Option<&str>, limit: usize, rev: Option<&str>) -> Result<Value> {
        self.search_code_with(r, q, regex, case_sensitive, path, limit, rev, 0, None).await
    }

    /// `search_code` keeping `context` lines (at most 3) around each match (`before`, `after`), and
    /// going on after an earlier answer (its `next`).
    #[allow(clippy::too_many_arguments)]
    pub async fn search_code_with(
        &self,
        r: &RepoRow,
        q: &str,
        regex: bool,
        case_sensitive: bool,
        path: Option<&str>,
        limit: usize,
        rev: Option<&str>,
        context: usize,
        after: Option<&str>,
    ) -> Result<Value> {
        if self.ai.index.is_none() {
            return Err(Error::Unprocessable("code search is off on this server".into()));
        }
        let q = q.trim();
        if q.is_empty() || q.len() > 500 {
            return Err(Error::Invalid("q is 1-500 characters".into()));
        }
        let at = match rev.map(str::trim).filter(|v| !v.is_empty()) {
            Some(v) => Some(self.resolve_rev(r, v)?),
            None => None,
        };
        // Nothing landed yet: a revision's files are searched directly.
        let head = self.head(r)?;
        if head.is_none() && at.is_none() {
            return Ok(json!({ "matches": [], "files_scanned": 0, "truncated": false, "head": null, "rev": null, "overlay": null }));
        }
        if head.is_some() && !self.index_ready(r, Duration::from_millis(self.config.search_index_wait_ms)).await.map_err(Error::Internal)? {
            return Err(Error::Indexing);
        }
        let turn = self.ai.searches.clone().acquire_owned().await.map_err(|e| Error::Internal(e.into()))?;
        let me = self.me.upgrade().ok_or_else(|| Error::Internal(anyhow::anyhow!("the server is stopping")))?;
        let (id, r, q) = (r.id.clone(), r.clone(), query(q, regex, case_sensitive, limit, context));
        let (path, after) = (path.map(str::to_string), after.map(str::to_string));
        let found = off_the_runtime(async move {
            let _turn = turn;
            me.search_files(&r, &q, path.as_deref(), after.as_deref(), head.is_some(), at).await
        })
        .await
        .map_err(Error::Internal)?;
        match found {
            // The next search has it built again.
            Err(Error::Internal(e)) if code_index::damaged(&e) => {
                self.drop_damaged_index(&id, &e).await.map_err(Error::Internal)?;
                Err(Error::Indexing)
            }
            found => found,
        }
    }

    /// The search itself, on a blocking thread: the index's files, and in place of those that
    /// differ at `at` (another revision) that revision's. It takes [`SEARCH_TIME`], give or take.
    async fn search_files(&self, r: &RepoRow, q: &Query, path: Option<&str>, after: Option<&str>, indexed: bool, at: Option<ChangesetId>) -> Result<Value> {
        let until = std::time::Instant::now() + SEARCH_TIME;
        let path_ok = |p: &str| path.is_none_or(|g| code_review::glob::matches(g, p));
        let index = match &self.ai.index {
            Some(index) if indexed => Some(index.snapshot(&r.id).map_err(Error::Internal)?),
            _ => None,
        };
        // The head the index is at (a landing may have moved it since it was found ready): its
        // files and their lines are that head's.
        let base = match index.as_ref().map(|i| i.head()) {
            Some(Some(head)) => Some(self.store.resolve(&r.id, head)?.ok_or(Error::Indexing)?),
            Some(None) => return Err(Error::Indexing),
            None => None,
        };
        let at = at.or(base).ok_or_else(|| Error::NotFound("nothing has landed yet".into()))?;
        // The files that aren't as the index has them (every file, when nothing is indexed), those
        // an index would hold by their size.
        let mut files: Files = Vec::new();
        match base {
            Some(base) if base != at => {
                let diffs = self.store.compare(&r.id, &base, &at)?;
                let ids: Vec<Oid> = diffs.iter().filter_map(|d| d.new_oid).collect();
                let sizes = self.store.blob_sizes(&r.id, &ids)?;
                files.extend(diffs.iter().map(|d| (d.path.to_string(), d.new_oid.and_then(|o| Some((o, *sizes.get(&o)?))))));
            }
            Some(_) => {}
            None => {
                crate::reads::walk(&self.store, &r.id, &at, MAX_BUILD_FILES, |e| {
                    if e.kind == code_store::EntryKind::File {
                        files.push((e.path.clone(), Some((e.oid, e.size.unwrap_or(0)))));
                    }
                })?;
            }
        }
        let (mut changed, mut blobs) = (BTreeMap::new(), HashMap::new());
        for (path, blob) in files {
            let blob = blob.filter(|(_, size)| *size <= code_index::MAX_FILE_BYTES as u64);
            changed.insert(path.clone(), blob.is_some());
            blobs.extend(blob.map(|b| (path, b)));
        }
        let differing = changed.iter().filter(|(p, there)| **there && path_ok(p)).count();
        let source = StoreSource { store: self.store.clone(), repo: r.id.clone(), changed: blobs, head: base };
        let look = Look { path_ok: &path_ok, changed: &changed, source: &source, after, until: Some(until) };
        let mut v = serde_json::to_value(code_index::search(index, q, look).await.map_err(search_error)?).unwrap_or_default();
        v["rev"] = json!(cs_id(&at));
        v["overlay"] = if base == Some(at) { Value::Null } else { json!({ "base": base.map(|b| cs_id(&b)), "files": differing }) };
        Ok(v)
    }

    /// `GET /symbols/{name}`: where `name` is defined and the files that use it, from the index of
    /// the default branch's head (what code search reads): each definition's path, line and kind,
    /// and each using file with its count and first lines.
    pub async fn symbol_view(&self, r: &RepoRow, name: &str) -> Result<Value> {
        if self.ai.index.is_none() {
            return Err(Error::Unprocessable("code search is off on this server".into()));
        }
        let name = name.trim();
        if name.is_empty() || name.len() > 200 || name.chars().any(char::is_whitespace) {
            return Err(Error::Invalid("a symbol is 1-200 characters, no spaces".into()));
        }
        let Some(head) = self.head(r)? else {
            return Ok(json!({ "name": name, "head": null, "definitions": [], "references": [], "definitions_truncated": false, "references_truncated": false }));
        };
        if !self.index_ready(r, Duration::from_millis(self.config.search_index_wait_ms)).await.map_err(Error::Internal)? {
            return Err(Error::Indexing);
        }
        let (n, name_) = (name.to_string(), name.to_string());
        // The head the index answers at, read with its answers (a landing can move it after `head` above).
        let (at, defs, refs) = self.with_index(&r.id, move |idx| idx.lookup(&n, MAX_SYMBOL_DEFS + 1, MAX_SYMBOL_REFS + 1)).await.map_err(Error::Internal)?;
        let (dt, rt) = (defs.len() > MAX_SYMBOL_DEFS, refs.len() > MAX_SYMBOL_REFS);
        Ok(json!({
            "name": name_,
            "head": at.unwrap_or_else(|| cs_id(&head)),
            "definitions": defs.into_iter().take(MAX_SYMBOL_DEFS).collect::<Vec<_>>(),
            "references": refs.into_iter().take(MAX_SYMBOL_REFS).collect::<Vec<_>>(),
            "definitions_truncated": dt,
            "references_truncated": rt,
        }))
    }
}

/// A symbol's definitions at most (`definitions_truncated` past it).
const MAX_SYMBOL_DEFS: usize = 50;
/// The files using a symbol at most (`references_truncated` past it), most uses first.
const MAX_SYMBOL_REFS: usize = 100;

fn query(q: &str, regex: bool, case_sensitive: bool, limit: usize, context: usize) -> Query {
    Query { text: q.to_string(), regex, case_sensitive, limit: limit.clamp(1, 500), context: context.min(3) }
}

fn search_error(e: anyhow::Error) -> Error {
    if ["bad regex", "bad after"].iter().any(|b| e.to_string().starts_with(b)) { Error::Invalid(e.to_string()) } else { Error::Internal(e) }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn work_that_panics_has_failed() {
        assert!(super::caught(async { panic!("on purpose") }).await.is_err());
        assert!(super::caught(async { Ok(()) }).await.is_ok());
    }
}
