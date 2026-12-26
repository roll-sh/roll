//! Keeping each repo's codebase index at its default branch's head, and searching it.
//!
//! Landings on a default branch mark the repo dirty; one task brings dirty repos up to date,
//! one at a time, from the diff between the indexed head and the current one. A repo that was
//! never indexed is built on first use (a deep review, a search), file by file.

use crate::model::RepoRow;
use crate::{Code, Error, Result, cs_id};
use async_trait::async_trait;
use code_index::{Posting, Query, RepoIndex, Update};
use code_store::{ChangesetId, FileStatus, Oid, Store};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Files written per index transaction at most, and their bytes together.
const BATCH: usize = 25;
const BATCH_BYTES: usize = 512 << 10;
/// Trigrams (16 bytes each) a first build keeps before it writes them, and per transaction.
const POSTINGS: usize = 2_000_000;
const POST: usize = 20_000;
/// After each step of its writing an index rests this many times as long as the step took: a build takes a
/// third of one processor at most.
const REST: u32 = 2;
/// Code searches at once on a node: each has a thread of its own.
pub(crate) const SEARCHES: usize = 4;
/// How long a request waits for an index built before to catch up, whatever it waits for a first
/// build: mostly a file or two.
const CATCH_UP: Duration = Duration::from_secs(1);
/// How long a build that failed waits before the next may start: doubled each time it fails
/// again, up to `RETRY_MAX`.
const RETRY: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(30 * 60);
/// Files a first build indexes at most (the rest of a huge repo isn't searchable).
const MAX_BUILD_FILES: usize = 200_000;

struct StoreSource {
    store: Arc<Store>,
    repo: String,
    at: ChangesetId,
}

#[async_trait]
impl code_index::Source for StoreSource {
    async fn read(&self, path: &str) -> Option<Vec<u8>> {
        // A file at hand is read without waiting: a search nobody waits for any more ends here.
        tokio::task::yield_now().await;
        self.store.read_file(&self.repo, &self.at, path).await.ok().flatten().map(|f| f.data.to_vec())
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
}

impl Writer {
    fn new(idx: Arc<RepoIndex>, first: bool) -> Writer {
        Writer { idx, batch: Vec::new(), bytes: 0, postings: first.then(Vec::new) }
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
        tokio::task::spawn_blocking(move || self.idx.apply(Some(&head), &self.batch)).await?
    }

    async fn write(&mut self) -> anyhow::Result<()> {
        let (idx, batch, first) = (self.idx.clone(), std::mem::take(&mut self.batch), self.postings.take());
        self.bytes = 0;
        self.postings = rested(move || match first {
            Some(mut postings) => idx.add(&batch, &mut postings).map(|()| Some(postings)),
            None => idx.apply(None, &batch).map(|()| None),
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
async fn rested<T: Send + 'static>(step: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> anyhow::Result<T> {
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
        let repo = repo.to_string();
        tokio::task::spawn_blocking(move || f(&index.repo(&repo)?)).await?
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
                if built && let Err(e) = self.index_repo(&r).await {
                    tracing::warn!(repo = %r.full_name(), error = %e, "updating the codebase index");
                }
            }
        }
    }

    /// Bring a repo's index to its default head (building it the first time).
    pub async fn index_repo(&self, r: &RepoRow) -> anyhow::Result<()> {
        if self.ai.index.is_none() {
            return Ok(());
        }
        let lock = self.ai.index_locks.lock().entry(r.id.clone()).or_default().clone();
        let _one = lock.lock().await;
        let Some(head) = self.head(r).map_err(|e| anyhow::anyhow!(e.to_string()))? else { return Ok(()) };
        let target = cs_id(&head);
        let (idx, cur) = self.with_index(&r.id, |idx| Ok((idx.clone(), idx.head()?))).await?;
        if cur.as_deref() == Some(target.as_str()) {
            return Ok(());
        }
        let from = match cur.as_deref() {
            Some(c) => self.store.resolve(&r.id, c)?,
            None => None,
        };
        match from {
            Some(from) => {
                let diffs = self.store.compare(&r.id, &from, &head)?;
                let mut out = Writer::new(idx, false);
                for d in diffs {
                    let content = match d.status {
                        FileStatus::Deleted => None,
                        _ => self.store.read_file(&r.id, &head, d.path.as_str()).await?.map(|f| f.data.to_vec()),
                    };
                    out.add(d.path.to_string(), content).await?;
                }
                out.finish(target).await?;
            }
            None => {
                let _first = self.ai.first_builds.acquire().await?;
                let (store, repo, i) = (self.store.clone(), r.id.clone(), idx.clone());
                let files = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<(String, Oid, u64)>> {
                    i.clear()?;
                    let mut out = Vec::new();
                    crate::reads::walk(&store, &repo, &head, MAX_BUILD_FILES * 2, |e| {
                        if e.kind == code_store::EntryKind::File && out.len() < MAX_BUILD_FILES && e.size.unwrap_or(0) <= code_index::MAX_FILE_BYTES as u64 {
                            out.push((e.path.clone(), e.oid, e.size.unwrap_or(0)));
                        }
                    })?;
                    Ok(out)
                })
                .await??;
                let mut out = Writer::new(idx, true);
                for (path, oid, size) in files {
                    // It moved to another node, which builds its own.
                    if !self.owns_repo(&r.id) {
                        return Ok(());
                    }
                    let content = self.store.read_blob(&r.id, &oid, size).await?.to_vec();
                    out.add(path, Some(content)).await?;
                }
                out.finish(target).await?;
            }
        }
        Ok(())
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
            let done = me.index_repo(&r).await;
            let worked = done.is_ok();
            match done {
                Ok(()) => drop(me.ai.build_failed.lock().remove(&r.id)),
                Err(e) => {
                    let mut failed = me.ai.build_failed.lock();
                    let times = failed.get(&r.id).map_or(0, |f| f.0);
                    let wait = (RETRY * (1 << times.min(6))).min(RETRY_MAX);
                    failed.insert(r.id.clone(), (times + 1, std::time::Instant::now() + wait));
                    tracing::warn!(repo = %r.full_name(), error = %e, wait = ?wait, "building the codebase index");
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
        self.search_code_with(r, q, regex, case_sensitive, path, limit, rev, 0).await
    }

    /// `search_code` keeping `context` lines (at most 3) around each match (`before`, `after`).
    #[allow(clippy::too_many_arguments)]
    pub async fn search_code_with(&self, r: &RepoRow, q: &str, regex: bool, case_sensitive: bool, path: Option<&str>, limit: usize, rev: Option<&str>, context: usize) -> Result<Value> {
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
        let (r, q, path) = (r.clone(), q.to_string(), path.map(str::to_string));
        off_the_runtime(async move {
            let _turn = turn;
            me.search_files(&r, &q, regex, case_sensitive, path.as_deref(), limit, context, head, at).await
        })
        .await
        .map_err(Error::Internal)?
    }

    /// The search itself, on a blocking thread: at `head` (the default branch's, indexed) or `at`
    /// another revision.
    #[allow(clippy::too_many_arguments)]
    async fn search_files(
        &self,
        r: &RepoRow,
        q: &str,
        regex: bool,
        case_sensitive: bool,
        path: Option<&str>,
        limit: usize,
        context: usize,
        head: Option<ChangesetId>,
        at: Option<ChangesetId>,
    ) -> Result<Value> {
        if let Some(at) = at.filter(|a| Some(*a) != head) {
            return self.search_overlay(r, q, regex, case_sensitive, path, limit, context, head, at).await;
        }
        let head = head.ok_or_else(|| Error::NotFound("nothing has landed yet".into()))?;
        let index = self.ai.index.as_ref().ok_or_else(|| Error::Unprocessable("code search is off on this server".into()))?;
        let idx = index.repo(&r.id).map_err(Error::Internal)?;
        let source = StoreSource { store: self.store.clone(), repo: r.id.clone(), at: head };
        let glob = path.map(str::to_string);
        let filter = move |p: &str| glob.as_deref().is_none_or(|g| code_review::glob::matches(g, p));
        let res = idx.search(&query(q, regex, case_sensitive, limit, context), &source, &filter).await.map_err(search_error)?;
        let mut v = serde_json::to_value(res).unwrap_or_default();
        v["rev"] = json!(cs_id(&head));
        v["overlay"] = Value::Null;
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

    #[allow(clippy::too_many_arguments)]
    async fn search_overlay(
        &self,
        r: &RepoRow,
        q: &str,
        regex: bool,
        case_sensitive: bool,
        path: Option<&str>,
        limit: usize,
        context: usize,
        base: Option<ChangesetId>,
        at: ChangesetId,
    ) -> Result<Value> {
        let glob = path.map(str::to_string);
        let glob_ok = move |p: &str| glob.as_deref().is_none_or(|g| code_review::glob::matches(g, p));
        let query = query(q, regex, case_sensitive, limit, context);
        let matcher = code_index::Matcher::new(&query).map_err(search_error)?;
        // Files that differ from the indexed head (all of them when nothing is indexed).
        let (differ, scan): (std::collections::HashSet<String>, Vec<String>) = match base {
            Some(base) => {
                let diffs = self.store.compare(&r.id, &base, &at)?;
                let differ = diffs.iter().map(|d| d.path.to_string()).collect();
                let scan = diffs.iter().filter(|d| d.status != FileStatus::Deleted).map(|d| d.path.to_string()).filter(|p| glob_ok(p)).collect();
                (differ, scan)
            }
            None => {
                let (store, repo) = (self.store.clone(), r.id.clone());
                let paths = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<String>> {
                    let mut out = Vec::new();
                    crate::reads::walk(&store, &repo, &at, MAX_BUILD_FILES, |e| {
                        if e.kind == code_store::EntryKind::File && e.size.unwrap_or(0) <= code_index::MAX_FILE_BYTES as u64 {
                            out.push(e.path.clone());
                        }
                    })?;
                    Ok(out)
                })
                .await
                .map_err(|e| Error::Internal(e.into()))??;
                (Default::default(), paths.into_iter().filter(|p| glob_ok(p)).collect())
            }
        };
        let source = StoreSource { store: self.store.clone(), repo: r.id.clone(), at };
        let mut out = code_index::SearchResult::default();
        let overlay_files = scan.len();
        matcher.scan(&scan, &source, limit, &mut out).await;
        if let (Some(base), false) = (base, out.truncated) {
            let index = self.ai.index.as_ref().ok_or_else(|| Error::Unprocessable("code search is off on this server".into()))?;
            let idx = index.repo(&r.id).map_err(Error::Internal)?;
            let base_source = StoreSource { store: self.store.clone(), repo: r.id.clone(), at: base };
            let rest = query_with_limit(&query, limit.saturating_sub(out.matches.len()).max(1));
            let filter = move |p: &str| glob_ok(p) && !differ.contains(p);
            let res = idx.search(&rest, &base_source, &filter).await.map_err(search_error)?;
            let room = limit.clamp(1, 1000).saturating_sub(out.matches.len());
            out.truncated |= res.truncated || res.matches.len() > room;
            out.files_scanned += res.files_scanned;
            out.matches.extend(res.matches.into_iter().take(room));
        }
        out.matches.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
        out.head = base.map(|b| cs_id(&b));
        let mut v = serde_json::to_value(out).unwrap_or_default();
        v["rev"] = json!(cs_id(&at));
        v["overlay"] = json!({ "base": base.map(|b| cs_id(&b)), "files": overlay_files });
        Ok(v)
    }
}

/// A symbol's definitions at most (`definitions_truncated` past it).
const MAX_SYMBOL_DEFS: usize = 50;
/// The files using a symbol at most (`references_truncated` past it), most uses first.
const MAX_SYMBOL_REFS: usize = 100;

fn query(q: &str, regex: bool, case_sensitive: bool, limit: usize, context: usize) -> Query {
    Query { text: q.to_string(), regex, case_sensitive, limit: limit.clamp(1, 500), context: context.min(3) }
}

fn query_with_limit(q: &Query, limit: usize) -> Query {
    Query { limit, ..q.clone() }
}

fn search_error(e: anyhow::Error) -> Error {
    if e.to_string().starts_with("bad regex") { Error::Invalid(e.to_string()) } else { Error::Internal(e) }
}
