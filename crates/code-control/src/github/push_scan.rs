//! Pushes to a connected repo checked for roll secrets' values (docs/secrets.md, "On GitHub.com:
//! roll code's GitHub App"). A host runs no pre-receive hook of roll's, so nothing blocks the
//! push: after it, its added lines are matched as roll secrets' scanner matches them, a value
//! found is a leak (`secret.leaked`, rotated under the project's `leaks.rotate`), and the commit
//! gets a `roll secrets` check run that fails (GitHub's, here), or a commit status where another
//! host has them ([`crate::hosts::outbox`]), which branch protection can require. [`scan`] is the
//! host-neutral part.
//!
//! - **Queued, not run, by the push.** [`queue`] adds a `push_scan` delivery to the one queue
//!   (`review_deliveries`, target `gh_<repo>`) once the push's commits are in roll, so the scan
//!   and its check run happen on the repo's owner, retried until GitHub answers.
//! - **What it reads.** The commits the push brought (reachable from `after`, not from `before`
//!   or, for a branch other than the default, the default branch), each one's lines new against
//!   every parent; and for such a branch, everything it adds since its merge base (the newest
//!   commit it shares with the default branch, found with the new ones by [`new_commits`]: after merging the default
//!   branch, what it merged), so the check stays failing while the branch still adds a value (a
//!   later clean push doesn't hide it). A branch too far from it to find its merge base
//!   ([`MergeBase::TooFar`]) is named as unread; one sharing no history with it at all
//!   ([`MergeBase::Unrelated`]) has everything its tree holds read as its own (a diff against the
//!   empty tree, within the same bounds), and the check says so.
//! - **Bounded**: [`LARGE`]'s commits and bytes, files up to
//!   [`FILE`], lines up to [`LINE`], [`CANDIDATES`] candidates (asked about [`ASKED`] at a time). A line that the default branch
//!   has in the same file is none of the push's. What isn't read is named in the check run, whose title says it's incomplete, and
//!   the check fails: never passed unread. One past [`SMALL`]'s is read in the node's [`Line`]; one that fails there waits longer
//!   each time.
//! - **Only the repo's own pushes**: a branch of the installed repo itself. A fork's pull request
//!   is GitHub's `pull_request`, never a push here; tags and roll's own mirror pushes (landings,
//!   which roll's blockers checked) aren't read.
//! - **Never a value**: the check names `file:line KEY (environment)`; candidates go to roll
//!   secrets in process and nowhere else.
//! - **roll's own tokens, on every repo.** A push to a repo no roll secrets project stands for is
//!   read too, the same way and within the same bounds, but only for roll's own tokens (`rlt_…`,
//!   `SECRET_PREFIXES`): each live one is revoked through roll's access service, as a landing's is
//!   ([`crate::leaks`]). It gets no check run: there's no project's value to fail it on.

use super::outbox::{self, Job};
use super::{Hub, link_of, mark, set_mark};
use crate::model::RepoRow;
use crate::review::MergeBase;
use crate::{Code, Error, Result};
use code_forge::PushDraft;
use code_sql::params;
use code_github::model::{CheckConclusion, CheckOutput, CheckRunRequest, CheckStatus as GhStatus};
use code_store::{ChangesetId, Mode, Oid};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet};

/// The check run's name.
pub(crate) const CHECK: &str = "roll secrets";
/// How much of a push is read.
#[derive(Clone, Copy)]
struct Limits {
    commits: usize,
    bytes: u64,
    /// Said of what's past them.
    says: &'static str,
}

/// What a delivery reads by itself. A push with more waits for the node's one [`Line`].
const SMALL: Limits = Limits { commits: 1000, bytes: 256 << 20, says: "256 MiB" };
/// The most that's read of any: a branch of months, new to roll.
const LARGE: Limits = Limits { commits: 10_000, bytes: 1 << 30, says: "1 GiB" };
/// So many commits are walked to find which of a push's the default branch has. Where that's further ahead, its first-parent line says
/// (a few questions, however long it is): what it has by merges only is then read with the push.
const WALKED: usize = 5_000;
/// The largest file and the longest line.
const FILE: u64 = 64 << 20;
const LINE: usize = 8 << 20;
/// The most candidates it keeps, and asks about at a time (one scan of roll secrets: `SCAN_MAX`).
const CANDIDATES: usize = 100_000;
const ASKED: usize = 20_000;
const CANDIDATE_BYTES: usize = 32 << 20;
/// Places kept per candidate, values listed in the check, and what wasn't read.
const PLACES: usize = 20;
const SHOWN: usize = 50;
const UNREAD_SHOWN: usize = 20;

/// After a push's commits are in roll (its handler did its work): its scan, for roll secrets'
/// values when the repo is on a project, for roll's own tokens on any. A deletion or a tag queues
/// nothing, nor a push when neither roll secrets nor roll's access service is on this server.
pub(super) async fn queue(code: &Code, r: &RepoRow, p: &PushDraft) -> Result<()> {
    let (Some(_), Some(after)) = (p.branch(), &p.after) else { return Ok(()) };
    if code.secret_env.get().is_none() && code.leak_handler.get().is_none() {
        return Ok(());
    }
    let job = Job::PushScan { r#ref: p.ref_name.clone(), before: p.before.clone(), after: after.clone(), pusher: p.sender.clone() };
    code.db.write(|c| outbox::queue_job(c, &r.id, &job))?;
    code.kick_deliveries();
    Ok(())
}

/// A node's line for large pushes: one is read at a time, apart from the deliveries, which are for many repos and have a time to
/// be over in. Small ones never stand in it.
pub(crate) struct Line {
    one: tokio::sync::Semaphore,
    /// Those that wait in it or are being read, by [`out_key`].
    within: parking_lot::Mutex<HashSet<String>>,
    /// Those that couldn't be read or asked about: how often in a row, and when they may stand in it again.
    failed: parking_lot::Mutex<HashMap<String, (u32, i64)>>,
}

/// How long one that failed waits before it's read again: twice as long each time, up to the last.
const AGAIN_MS: i64 = 60_000;
const AGAIN_MAX_MS: i64 = 6 * 3_600_000;

impl Line {
    /// When `key` may be read again, if it failed and that's still to come.
    fn waits(&self, key: &str, now: i64) -> Option<i64> {
        self.failed.lock().get(key).map(|f| f.1).filter(|at| *at > now)
    }

    /// `key` failed: when it's read again.
    fn fails(&self, key: &str, now: i64) -> i64 {
        let mut failed = self.failed.lock();
        // (One whose delivery is gone never comes back for its place.)
        failed.retain(|_, f| f.1 > now - 2 * AGAIN_MAX_MS);
        let f = failed.entry(key.to_string()).or_default();
        *f = (f.0 + 1, now + (AGAIN_MS << f.0.min(16)).min(AGAIN_MAX_MS));
        f.1
    }
}

impl Default for Line {
    fn default() -> Line {
        Line { one: tokio::sync::Semaphore::new(1), within: Default::default(), failed: Default::default() }
    }
}

/// What came of asking for a push's scan.
pub(crate) enum Scanned {
    /// Nothing to report.
    Nothing,
    Done(Outcome),
    /// It's in the node's [`Line`], or failed there: the delivery comes again at this time (or as it's read, if that's earlier).
    Later(i64),
}

/// A finished scan, kept per commit ([`out_key`]) so a retry of its report doesn't read
/// and ask again.
#[derive(Serialize, Deserialize)]
pub(crate) struct Outcome {
    pub failed: bool,
    pub title: String,
    pub summary: String,
}

/// Scan a push to repo `r` (once per pushed commit, and once more for the default branch's): nothing to report when roll secrets doesn't
/// scan the repo's pushes (its roll tokens are still revoked: [`roll_tokens`]), or the commit isn't
/// in roll any more. `principal` is who asks roll secrets (one per installation or connection and
/// repo, so one repo's pushes never spend another's limits).
pub(crate) async fn scan(code: &Code, r: &RepoRow, r#ref: &str, before: Option<&str>, after: &str, principal: String, pusher: Option<&str>) -> Result<Scanned> {
    let default = is_default(r, r#ref);
    let scanned = scan_one(code, r, r#ref, before, after, principal, pusher).await?;
    // A commit has one check: a default branch's push and another branch's may both be of it, and it fails if either does.
    if matches!(&scanned, Scanned::Done(o) if !o.failed)
        && let Some(Some(other)) = kept(code, &out_key(r, !default, after))?
        && other.failed
    {
        return Ok(Scanned::Done(other));
    }
    Ok(scanned)
}

async fn scan_one(code: &Code, r: &RepoRow, r#ref: &str, before: Option<&str>, after: &str, principal: String, pusher: Option<&str>) -> Result<Scanned> {
    let key = out_key(r, is_default(r, r#ref), after);
    match kept(code, &key)? {
        Some(Some(o)) => return Ok(Scanned::Done(o)),
        // (Told once: the repo may be on a project when it's pushed again.)
        Some(None) => {
            super::clear_mark(code, &key)?;
            return Ok(Scanned::Nothing);
        }
        None => {}
    }
    let now = code_store::now_ms();
    if let Some(at) = code.large_pushes.waits(&key, now) {
        return Ok(Scanned::Later(at));
    }
    let later = Scanned::Later(now + 60_000);
    if code.large_pushes.within.lock().contains(&key) {
        return Ok(later);
    }
    let push = crate::PushScan { principal, pusher: pusher.map(str::to_string), r#ref: r#ref.chars().take(256).collect() };
    if let Some(done) = read_and_ask(code, r, r#ref, before, after, &push, SMALL).await? {
        return Ok(done.map_or(Scanned::Nothing, Scanned::Done));
    }
    let Some(code) = code.me.upgrade() else { return Ok(later) };
    if !code.large_pushes.within.lock().insert(key.clone()) {
        return Ok(later);
    }
    let (r, r#ref, before, after) = (r.clone(), r#ref.to_string(), before.map(str::to_string), after.to_string());
    tokio::spawn(async move {
        let over = Over(code.clone(), key);
        let Ok(_one) = code.large_pushes.one.acquire().await else { return };
        if !code.owns_repo(&r.id) {
            return;
        }
        let read = read_and_ask(&code, &r, &r#ref, before.as_deref(), &after, &push, LARGE).await;
        // (That there's nothing to report is kept too: the delivery that comes for it is to find that.)
        let kept = read.and_then(|o| if let Some(None) = o { set_mark(&code, &over.1, "null") } else { Ok(()) });
        match kept.and_then(|()| due_now(&code, &r.id)) {
            Ok(()) => drop(code.large_pushes.failed.lock().remove(&over.1)),
            Err(e) => {
                let at = code.large_pushes.fails(&over.1, code_store::now_ms());
                tracing::warn!(repo = %r.id, commit = %after, error = %e, again_in_s = (at - code_store::now_ms()) / 1000, "reading a large push failed: it's read again later");
            }
        }
    });
    Ok(later)
}

/// Repo `repo`'s deliveries that wait for a scan in the [`Line`] come now.
fn due_now(code: &Code, repo: &str) -> Result<()> {
    code.db.sql().execute(
        "UPDATE review_deliveries SET next_at = ? WHERE app_id IN (?, ?) AND event IN ('github.push_scan', 'host.push_scan') AND state = 'pending' AND attempts > 0",
        params![crate::db::now_ms(), format!("{}{repo}", outbox::PREFIX), format!("{}{repo}", crate::hosts::outbox::PREFIX)],
    )?;
    Ok(())
}

/// The delivery comes again at this time: [`Scanned::Later`].
#[derive(Debug, thiserror::Error)]
#[error("the push is large: it's read apart, one at a time on a node, and reported after that")]
pub(crate) struct Later(pub(crate) i64);

/// A push is out of the [`Line`] when this is dropped, however that came.
struct Over(std::sync::Arc<Code>, String);

impl Drop for Over {
    fn drop(&mut self) {
        self.0.large_pushes.within.lock().remove(&self.1);
        self.0.kick_deliveries();
    }
}

fn is_default(r: &RepoRow, r#ref: &str) -> bool {
    r#ref == code_store::full_ref(&r.default_branch)
}

/// What came of a pushed commit's scan is kept here, and it stands in the [`Line`] by this. A push to the default branch is read against
/// what that had before, another branch's against the default branch: each has its own, also where they're of one commit.
fn out_key(r: &RepoRow, default: bool, after: &str) -> String {
    format!("secret-scan-out:{}:{after}:{}", r.id, if default { "default" } else { "branch" })
}

/// `Some(None)`: there was nothing to report.
fn kept(code: &Code, key: &str) -> Result<Option<Option<Outcome>>> {
    Ok(mark(code, key)?.and_then(|v| serde_json::from_str(&v).ok()))
}

/// Read a push within `limits` and ask about it: `None` when it has more than that (and `limits`
/// aren't the largest); `Some(None)`: there's nothing to report.
async fn read_and_ask(code: &Code, r: &RepoRow, r#ref: &str, before: Option<&str>, after: &str, push: &crate::PushScan, limits: Limits) -> Result<Option<Option<Outcome>>> {
    let secrets = code.secret_env.get().cloned();
    let scans = match &secrets {
        Some(s) => s.scans_pushes(&r.full_name()).await.map_err(Error::Internal)?,
        None => false,
    };
    let Some(secrets) = secrets.filter(|_| scans) else {
        return Ok(roll_tokens(code, r, r#ref, before, after, limits).await?.then_some(None));
    };
    let Some(head) = oid(after).and_then(|o| code.store.changeset_of_git(&r.id, &o).ok().flatten()) else {
        // The push's handler brought it in before queueing this: it's gone since (the repo was
        // imported again), and a newer push has its own scan.
        tracing::warn!(repo = %r.full_name(), commit = %after, "a pushed commit to scan isn't in roll");
        return Ok(Some(None));
    };
    let Some(read) = read(code, r, r#ref, before, head, limits).await? else { return Ok(None) };
    let o = ask(&*secrets, &r.full_name(), push, read).await?;
    set_mark(code, &out_key(r, is_default(r, r#ref), after), &serde_json::to_string(&o).unwrap_or_default())?;
    Ok(Some(Some(o)))
}

/// The `push_scan` delivery, on the repo's owner: scan the push (once), then its check run.
pub(super) async fn run(code: &Code, hub: &Hub, repo_id: &str, r#ref: &str, before: Option<&str>, after: &str, pusher: Option<&str>) -> Result<()> {
    let Some(r) = code.db.repo_by_id(repo_id)? else { return Ok(()) };
    let Some(link) = link_of(&r).filter(|l| l.connected) else { return Ok(()) };
    let outcome = match scan(code, &r, r#ref, before, after, format!("github:{}", link.installation_id), pusher).await? {
        Scanned::Nothing => return Ok(()),
        Scanned::Done(o) => o,
        Scanned::Later(at) => return Err(Error::Internal(Later(at).into())),
    };
    let conclusion = if outcome.failed { CheckConclusion::Failure } else { CheckConclusion::Success };
    let output = Some(CheckOutput { title: outcome.title, summary: outcome.summary, text: None });
    let gh = |e: code_github::Error| Error::Internal(e.into());
    let run_key = format!("secret-scan:{repo_id}:{after}");
    match mark(code, &run_key)?.and_then(|v| v.parse::<u64>().ok()) {
        Some(id) => {
            let req = CheckRunRequest { status: Some(GhStatus::Completed), conclusion: Some(conclusion), output, ..Default::default() };
            hub.client.update_check_run(link.installation_id, &link.owner, &link.repo, id, &req).await.map_err(gh)?;
        }
        None => {
            let req = CheckRunRequest {
                name: Some(CHECK.into()),
                head_sha: Some(after.to_string()),
                status: Some(GhStatus::Completed),
                conclusion: Some(conclusion),
                details_url: Some(code.web_url(&r)),
                output,
                ..Default::default()
            };
            let run = hub.client.create_check_run(link.installation_id, &link.owner, &link.repo, &req).await.map_err(gh)?;
            set_mark(code, &run_key, &run.id.to_string())?;
        }
    }
    Ok(())
}

/// A push to a repo no roll secrets project stands for: what it adds read for roll's own tokens,
/// each live one revoked as a landing's is ([`crate::leaks`]; roll secrets' scan does it for a
/// project's repos). Named as the landing scan names a repo: a private one by its id only.
/// (`false`: it has more than `limits`.)
async fn roll_tokens(code: &Code, r: &RepoRow, r#ref: &str, before: Option<&str>, after: &str, limits: Limits) -> Result<bool> {
    let Some(handler) = code.leak_handler.get().cloned() else { return Ok(true) };
    let Some(head) = oid(after).and_then(|o| code.store.changeset_of_git(&r.id, &o).ok().flatten()) else { return Ok(true) };
    let Some(read) = read(code, r, r#ref, before, head, limits).await? else { return Ok(false) };
    let found: Vec<String> = read.index.into_keys().filter(|c| roll_auth::credentials::SECRET_PREFIXES.iter().any(|p| c.contains(p))).collect();
    if found.is_empty() {
        return Ok(true);
    }
    let at = match r.visibility {
        crate::model::Visibility::Public => format!("{} at {}", r.full_name(), &after[..12.min(after.len())]),
        _ => format!("a private repository ({})", r.id),
    };
    let revoked = tokio::task::spawn_blocking(move || handler(found.join("\n"), at)).await.unwrap_or(0);
    if revoked > 0 {
        tracing::warn!(repo = %r.id, revoked, "roll tokens pushed to a repo were revoked");
    }
    Ok(true)
}

fn oid(hex: &str) -> Option<Oid> {
    code_git::ObjectId::from_hex(hex.as_bytes()).map(|o| Oid(o.0))
}

/// Where a candidate is: a file's line, in a commit (its short id) or in the branch since its
/// merge base.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    file: String,
    line: usize,
    commit: Option<String>,
}

/// What a push's scan read: each candidate once with its first places, how many commits, and
/// what it didn't read.
struct Read {
    index: HashMap<String, usize>,
    places: Vec<Vec<Place>>,
    commits: usize,
    branch: bool,
    /// A branch with no history in common with the default branch: everything its tree holds was
    /// read as its own.
    orphan: bool,
    bytes: u64,
    kept: usize,
    unread: Vec<String>,
    limits: Limits,
    /// It has more than [`SMALL`]: it's read in the [`Line`], from the start.
    more: bool,
    /// A budget ran out: nothing more is read.
    full: bool,
}

impl Read {
    fn new(limits: Limits) -> Read {
        Read { index: HashMap::new(), places: Vec::new(), commits: 0, branch: false, orphan: false, bytes: 0, kept: 0, unread: Vec::new(), limits, more: false, full: false }
    }

    /// `limits` are reached: whether they're the largest, and what's left is unread.
    fn ends(&mut self) -> bool {
        self.full = true;
        self.more = self.limits.commits < LARGE.commits;
        !self.more
    }

    fn add(&mut self, c: String, at: &Place) -> bool {
        let n = self.index.len();
        let len = c.len();
        let i = match self.index.get(&c) {
            Some(i) => *i,
            None if n >= CANDIDATES || self.kept + len > CANDIDATE_BYTES => return false,
            None => {
                self.index.insert(c, n);
                self.kept += len;
                self.places.push(Vec::new());
                n
            }
        };
        if self.places[i].len() < PLACES {
            self.places[i].push(at.clone());
        }
        true
    }

    fn unread(&mut self, what: String) {
        self.unread.push(what);
    }

    /// The lines of blob `new` at `file` that no blob of `old` has (its parents' versions), cut
    /// into candidates.
    async fn file(&mut self, code: &Code, repo: &str, file: &str, new: Oid, old: &[Oid], commit: Option<&str>) -> Result<()> {
        if self.full {
            return Ok(());
        }
        let place = |what: &str| match commit {
            Some(c) => format!("{file} in {c}: {what}"),
            None => format!("{file}: {what}"),
        };
        let size = |o: &Oid| code.store.blob_size(repo, o).ok().flatten().unwrap_or(u64::MAX);
        let n = size(&new);
        if n > FILE {
            self.unread(place("over 64 MiB"));
            return Ok(());
        }
        // Old versions too large to hold count as empty: their lines are read as added.
        let old: Vec<Oid> = old.iter().copied().filter(|o| size(o) <= FILE).collect();
        self.bytes += n + old.iter().map(size).sum::<u64>();
        if self.bytes > self.limits.bytes {
            if self.ends() {
                self.unread(place(&format!("and everything after it: past {} read", self.limits.says)));
            }
            return Ok(());
        }
        let Some(data) = code.store.get_blob(repo, &new).await? else { return Ok(()) };
        if data.contains(&0) {
            return Ok(());
        }
        let mut olds = Vec::new();
        for o in &old {
            if let Some(b) = code.store.get_blob(repo, o).await? {
                olds.push(b);
            }
        }
        let had: HashSet<&[u8]> = olds.iter().flat_map(|b| b.split(|c| *c == b'\n')).collect();
        for (i, line) in data.split(|c| *c == b'\n').enumerate() {
            if line.len() > LINE {
                self.unread(place(&format!("line {} is over 8 MiB", i + 1)));
                continue;
            }
            if had.contains(line) {
                continue;
            }
            let mut found = HashSet::new();
            crate::secret_leaks::candidates(&String::from_utf8_lossy(line), &mut found);
            let at = Place { file: file.to_string(), line: i + 1, commit: commit.map(str::to_string) };
            for c in found {
                if !self.add(c, &at) {
                    self.full = true;
                    self.unread(place(&format!("line {} and everything after it: past {CANDIDATES} candidates", i + 1)));
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// Read what the push to `r#ref` (now at `head`) adds (see the module doc), one file of one commit at a time: only the candidates
/// are kept. `None`: it has more than `limits`, and those aren't the largest.
async fn read(code: &Code, r: &RepoRow, r#ref: &str, before: Option<&str>, head: ChangesetId, limits: Limits) -> Result<Option<Read>> {
    let repo = r.id.as_str();
    let default = is_default(r, r#ref);
    let before = before.and_then(oid).and_then(|o| code.store.changeset_of_git(repo, &o).ok().flatten());
    let main = if default { None } else { code.head(r)? };
    // What the default branch has in the same file is no line of this push's, whichever commits it came there by (a branch that
    // was squashed there has its old commits still).
    let on_main = |path: &str| -> Result<Option<Oid>> {
        let Some(main) = &main else { return Ok(None) };
        Ok(code.store.entry(repo, main, path)?.filter(|e| e.file_mode().is_some()).map(|e| e.oid))
    };
    let mut read = Read::new(limits);
    // (How many there are first: a large push is known by that before anything of it is read.)
    let (store, id) = (code.store.clone(), repo.to_string());
    let New { commits, more, base } = tokio::task::spawn_blocking(move || new_commits(&store, &id, head, main, before, limits.commits, WALKED)).await.map_err(|e| Error::Internal(e.into()))??;
    if more && limits.commits < LARGE.commits {
        return Ok(None);
    }
    // The branch's own first: what the check is about, so a later clean push doesn't hide a value
    // it still holds. That's everything since its merge base; for one sharing no history with the
    // default branch, everything its tree holds. One too far from the default branch to find where
    // it left has no known "since": said, never read as all.
    let own = match (!default).then_some(base) {
        Some(MergeBase::TooFar) => {
            read.unread(format!("the branch since it left the default branch: roll can't find where within {} commits", LARGE.commits));
            None
        }
        Some(MergeBase::Unrelated) => {
            read.orphan = true;
            Some(code.store.compare_to_empty(repo, &head)?)
        }
        Some(MergeBase::At(mb)) if mb != head => Some(code.store.compare(repo, &mb, &head)?),
        _ => None,
    };
    if let Some(own) = own {
        read.branch = true;
        for d in own {
            if let (Some(new), Some(mode)) = (d.new_oid, d.new_mode)
                && mode != Mode::Gitlink
            {
                read.file(code, repo, d.path.as_str(), new, &d.old_oid.into_iter().collect::<Vec<_>>(), None).await?;
            }
        }
    }
    if more {
        read.unread(format!("commits past the newest {} this push brought", commits.len()));
    }
    for cs in commits {
        if read.full {
            break;
        }
        read.commits += 1;
        let Some(meta) = code.store.meta(repo, &cs)? else { continue };
        let short = code.store.derive_git(repo, &cs)?.0.hex()[..7].to_string();
        let others: Vec<ChangesetId> = meta.cs.parents.iter().skip(1).copied().collect();
        'files: for d in code.store.diff(repo, &cs)? {
            let (Some(new), Some(mode)) = (d.new_oid, d.new_mode) else { continue };
            if mode == Mode::Gitlink {
                continue;
            }
            // A merge's lines count when they're new against every parent: a side's were read in
            // that side's commits.
            let mut old: Vec<Oid> = d.old_oid.into_iter().collect();
            for p in &others {
                match code.store.entry(repo, p, d.path.as_str())? {
                    Some(e) if e.oid == new => continue 'files,
                    Some(e) if e.file_mode().is_some() => old.push(e.oid),
                    _ => {}
                }
            }
            match on_main(d.path.as_str())? {
                Some(m) if m == new => continue,
                Some(m) if !old.contains(&m) => old.push(m),
                _ => {}
            }
            read.file(code, repo, d.path.as_str(), new, &old, Some(&short)).await?;
        }
    }
    Ok((!read.more).then_some(read))
}

/// What a push brought: its new commits, newest first, whether there are more than were asked for, and where its branch left the
/// default branch.
struct New {
    commits: Vec<ChangesetId>,
    more: bool,
    base: MergeBase,
}

/// The commits reachable from `head`, but not from `main` (the default branch's head; `None` for a push to that) nor from `before`:
/// at most `most`. `walked`: [`WALKED`].
fn new_commits(store: &code_store::Store, repo: &str, head: ChangesetId, main: Option<ChangesetId>, before: Option<ChangesetId>, most: usize, walked: usize) -> anyhow::Result<New> {
    // The branch's own first: what `from` hasn't.
    let from = main.or(before);
    let generation = |c: &ChangesetId| -> anyhow::Result<u64> { Ok(store.meta(repo, c)?.map_or(0, |m| m.generation)) };
    let met = match &from {
        // (At least so many are walked as one is ahead of the other.)
        Some(f) if !store.is_fp_ancestor(repo, &head, f)? && generation(f)?.saturating_sub(generation(&head)?) <= walked as u64 => {
            Some(store.meet(repo, f, &head, LARGE.commits, walked + LARGE.commits)?)
        }
        _ => None,
    };
    let whole = met.as_ref().is_some_and(|m| !m.too_far);
    let has = |c: &ChangesetId| -> anyhow::Result<bool> {
        let Some(f) = &from else { return Ok(false) };
        Ok(met.as_ref().is_some_and(|m| m.a_has(c) == Some(true)) || !whole && store.is_fp_ancestor(repo, c, f)?)
    };
    let (mut own, mut left, mut over) = (Vec::new(), None, false);
    let (mut queue, mut seen) = (BinaryHeap::from([(generation(&head)?, head)]), HashSet::from([head]));
    let mut ahead = code_store::Ahead::default();
    while let Some((g, c)) = queue.pop() {
        if has(&c)? {
            // (The newest that it has: they come by generation.)
            left.get_or_insert(c);
            continue;
        }
        if own.len() >= LARGE.commits {
            over = true;
            break;
        }
        own.push((g, c));
        for p in store.parents_ahead(repo, &c, &mut ahead)? {
            if seen.insert(p) {
                queue.push((generation(&p)?, p));
            }
        }
    }
    let base = match met.as_ref().filter(|_| whole).map_or(left, |m| m.base) {
        _ if main.is_none() => MergeBase::Unrelated,
        _ if over => MergeBase::TooFar,
        Some(c) => MergeBase::At(c),
        None => MergeBase::Unrelated,
    };
    // Of those, what the branch had before the push isn't new either.
    let mut known = HashSet::new();
    if let (Some(b), Some((oldest, _))) = (before.filter(|_| main.is_some()), own.last().copied()) {
        let mut queue = vec![b];
        while let Some(c) = queue.pop() {
            if known.len() > LARGE.commits + walked {
                break;
            }
            if generation(&c)? >= oldest && !has(&c)? && known.insert(c) {
                queue.extend(store.parents_ahead(repo, &c, &mut ahead)?);
            }
        }
    }
    let mut commits: Vec<ChangesetId> = own.into_iter().map(|(_, c)| c).filter(|c| !known.contains(c)).collect();
    let more = commits.len() > most || over && (main.is_none() || before.is_none());
    commits.truncate(most);
    Ok(New { commits, more, base })
}

/// Ask roll secrets about what was read and say what it found: where, the key and the
/// environment, never the value.
async fn ask(secrets: &dyn crate::SecretEnv, repo: &str, push: &crate::PushScan, mut read: Read) -> Result<Outcome> {
    let mut candidates = vec![String::new(); read.index.len()];
    for (c, i) in read.index.drain() {
        candidates[i] = c;
    }
    let mut found = Vec::new();
    for (n, some) in candidates.chunks(ASKED).enumerate() {
        let some = secrets.scan_push(repo, push, some.to_vec()).await.map_err(Error::Internal)?;
        found.extend(some.into_iter().map(|l| crate::FoundLeak { index: n * ASKED + l.index, ..l }));
    }
    let mut hits: BTreeSet<(Place, String, String)> = BTreeSet::new();
    for l in &found {
        for p in read.places.get(l.index).into_iter().flatten() {
            hits.insert((p.clone(), l.key.clone(), l.environment.clone()));
        }
    }
    let lines: Vec<String> = hits
        .iter()
        .map(|(p, key, env)| {
            let at = p.commit.as_deref().map(|c| format!(" in {c}")).unwrap_or_default();
            format!("- `{}:{}` {key} ({env}){at}", p.file, p.line)
        })
        .collect();
    let mut list = lines.iter().take(SHOWN).cloned().collect::<Vec<_>>().join("\n");
    if lines.len() > SHOWN {
        list.push_str(&format!("\n- and {} more", lines.len() - SHOWN));
    }
    let mut unread = read.unread.iter().take(UNREAD_SHOWN).map(|u| format!("- {u}")).collect::<Vec<_>>().join("\n");
    if read.unread.len() > UNREAD_SHOWN {
        unread.push_str(&format!("\n- and {} more", read.unread.len() - UNREAD_SHOWN));
    }
    let s = if read.commits == 1 { "" } else { "s" };
    let what = match (read.commits, read.branch, read.orphan) {
        (n, true, true) => format!("{n} new commit{s} and everything the branch holds (it shares no history with the default branch)"),
        (n, true, false) => format!("{n} new commit{s} and the branch since it left the default branch"),
        (n, false, _) => format!("{n} new commit{s}"),
    };
    Ok(if !lines.is_empty() {
        let keys: BTreeSet<&str> = hits.iter().map(|(_, k, _)| k.as_str()).collect();
        let mut summary = format!(
            "This push adds {} roll secrets holds. It's on GitHub now: roll secrets has it as leaked (`secret.leaked`), and rotates it where the project rotates leaked keys (`leaks.rotate`). Rotate what it didn't, remove it from the branch and read it from the environment.\n\n{list}",
            if keys.len() == 1 { "a value".to_string() } else { format!("{} values", keys.len()) }
        );
        if !unread.is_empty() {
            summary.push_str(&format!("\n\nNot read:\n{unread}"));
        }
        let mut title = if keys.len() == 1 { format!("Adds the value of {}", keys.iter().next().copied().unwrap_or_default()) } else { format!("Adds the values of {} keys", keys.len()) };
        if !unread.is_empty() {
            title.push_str(" (incomplete: not all of this push was read)");
        }
        Outcome { failed: true, title, summary }
    } else if !unread.is_empty() {
        Outcome {
            failed: true,
            title: "Incomplete: not all of this push was read, and nothing found in the rest".into(),
            summary: format!("Read {what}: none of it adds a value roll secrets holds, but this wasn't read, so the check doesn't pass it:\n{unread}"),
        }
    } else {
        Outcome { failed: false, title: "Adds no value of roll secrets".into(), summary: format!("Read {what}: none of it adds a value roll secrets holds.") }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A large push that fails again and again is read ever later, so its place is the others' meanwhile.
    #[test]
    fn a_large_push_that_fails_is_read_ever_later() {
        let line = Line::default();
        let waits: Vec<i64> = (0..12).map(|_| line.fails("r:c", 0) / 60_000).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 360, 360, 360]);
        assert_eq!((line.waits("r:c", 0), line.waits("r:c", AGAIN_MAX_MS), line.waits("r:other", 0)), (Some(AGAIN_MAX_MS), None, None));
    }

    /// A push's new commits are those that neither the default branch nor the branch before it had. Where the default branch is too far
    /// ahead to walk, what it has by a merge alone is read with them: more, never less.
    #[test]
    fn which_commits_are_a_pushs() {
        let dir = tempfile::tempdir().unwrap();
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
        let store = code_store::Store::open(dir.path(), objects).unwrap();
        store.create_repo("r").unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let commit = |what: &str, parents: &[ChangesetId]| {
            let who = code_store::Signature::new("Ada", "ada@example.com", 1_790_000_000, 0);
            let edits = vec![(code_store::RepoPath::new(what).unwrap(), code_store::Edit::Write { content: bytes::Bytes::from(what.to_string()), mode: Mode::Regular })];
            let new = code_store::NewChangeset { base: parents.first().copied(), other_parents: parents.iter().skip(1).copied().collect(), author: who, committer: None, message: what.to_string(), edits };
            rt.block_on(store.create_changeset("r", new)).unwrap()
        };
        // The default branch took `side` by a merge, `m3`; `b1` and `b2` were made on `side`.
        let m1 = commit("m1", &[]);
        let side = commit("side", &[m1]);
        let m2 = commit("m2", &[m1]);
        let m3 = commit("m3", &[m2, side]);
        let main = (4..40).fold(m3, |at, n| commit(&format!("m{n}"), &[at]));
        let b1 = commit("b1", &[side]);
        let b2 = commit("b2", &[b1]);
        let took_main = commit("b3", &[b2, main]);
        let alone = commit("alone", &[]);
        let new = |head, main, before, most, walked| {
            let n = new_commits(&store, "r", head, main, before, most, walked).unwrap();
            (n.commits, n.more, n.base)
        };
        use MergeBase::{At, Unrelated};
        for walked in [1000, 1] {
            assert_eq!(new(took_main, Some(main), Some(b2), 9, walked), (vec![took_main], false, At(main)), "main came in with it");
            assert_eq!(new(main, Some(main), None, 9, walked), (vec![], false, At(main)), "a branch at main's head");
            assert_eq!(new(m2, Some(main), None, 9, walked), (vec![], false, At(m2)), "a branch at an older one of main's");
            assert_eq!(new(alone, Some(main), None, 9, walked), (vec![alone], false, Unrelated));
            assert_eq!(new(b1, Some(main), Some(b2), 9, walked), (vec![], false, if walked == 1 { At(m1) } else { At(side) }), "set back to what it had");
            assert_eq!(new(m3, None, Some(m2), 9, walked).0.first(), Some(&m3), "the default branch's own push");
        }
        assert_eq!(new(b2, Some(main), None, 9, 1000), (vec![b2, b1], false, At(side)));
        assert_eq!(new(b2, Some(main), None, 9, 1), (vec![b2, b1, side], false, At(m1)), "`side` too: main has it by its merge only");
        assert_eq!(new(b2, Some(main), Some(b1), 9, 1), (vec![b2], false, At(m1)), "but not what the branch had before");
        assert_eq!(new(b2, Some(main), None, 1, 1000), (vec![b2], true, At(side)), "more than were asked for");
        assert_eq!(new(m3, None, Some(m2), 9, 1000).0, [m3, side]);
        assert!(new(main, None, None, 9, 1000).1, "a first push of many");
    }
}
