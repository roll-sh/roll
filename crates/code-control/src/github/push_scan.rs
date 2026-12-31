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
//!   commit it shares with the default branch, [`Code::merge_base`]: after merging the default
//!   branch, what it merged), so the check stays failing while the branch still adds a value (a
//!   later clean push doesn't hide it). A branch too far from it to find its merge base
//!   ([`MergeBase::TooFar`]) is named as unread; one sharing no history with it at all
//!   ([`MergeBase::Unrelated`]) has everything its tree holds read as its own (a diff against the
//!   empty tree, within the same bounds), and the check says so.
//! - **Bounded**: [`LARGE`]'s commits and bytes, files up to
//!   [`FILE`], lines up to [`LINE`], [`CANDIDATES`] candidates (asked about [`ASKED`] at a time). A line that the default branch
//!   has in the same file is none of the push's. What isn't read is named in the check run, whose title says it's incomplete, and
//!   the check fails: never passed unread.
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
/// So many commits are walked to find a push's.
const WALKED: usize = 200_000;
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
    /// Those that wait in it or are being read, by repo and commit.
    within: parking_lot::Mutex<HashSet<String>>,
}

impl Default for Line {
    fn default() -> Line {
        Line { one: tokio::sync::Semaphore::new(1), within: Default::default() }
    }
}

/// What came of asking for a push's scan.
pub(crate) enum Scanned {
    /// Nothing to report.
    Nothing,
    Done(Outcome),
    /// It's in the node's [`Line`]: the delivery comes again for what it finds.
    Later,
}

/// When a delivery whose push is in the [`Line`] comes again, unless that's over earlier.
pub(crate) fn later() -> i64 {
    code_store::now_ms() + 60_000
}

/// A finished scan, kept per commit (`secret-scan-out:`) so a retry of its report doesn't read
/// and ask again.
#[derive(Serialize, Deserialize)]
pub(crate) struct Outcome {
    pub failed: bool,
    pub title: String,
    pub summary: String,
}

/// Scan a push to repo `r` (once per pushed commit): nothing to report when roll secrets doesn't
/// scan the repo's pushes (its roll tokens are still revoked: [`roll_tokens`]), or the commit isn't
/// in roll any more. `principal` is who asks roll secrets (one per installation or connection and
/// repo, so one repo's pushes never spend another's limits).
pub(crate) async fn scan(code: &Code, r: &RepoRow, r#ref: &str, before: Option<&str>, after: &str, principal: String, pusher: Option<&str>) -> Result<Scanned> {
    if let Some(kept) = mark(code, &out_key(r, after))?.and_then(|v| serde_json::from_str::<Option<Outcome>>(&v).ok()) {
        return Ok(kept.map_or(Scanned::Nothing, Scanned::Done));
    }
    let key = format!("{}:{after}", r.id);
    if code.large_pushes.within.lock().contains(&key) {
        return Ok(Scanned::Later);
    }
    let push = crate::PushScan { principal, pusher: pusher.map(str::to_string), r#ref: r#ref.chars().take(256).collect() };
    if let Some(done) = read_and_ask(code, r, r#ref, before, after, &push, SMALL).await? {
        return Ok(done.map_or(Scanned::Nothing, Scanned::Done));
    }
    let Some(code) = code.me.upgrade() else { return Ok(Scanned::Later) };
    if !code.large_pushes.within.lock().insert(key.clone()) {
        return Ok(Scanned::Later);
    }
    let (r, r#ref, before, after) = (r.clone(), r#ref.to_string(), before.map(str::to_string), after.to_string());
    tokio::spawn(async move {
        let _over = Over(code.clone(), key);
        let Ok(_one) = code.large_pushes.one.acquire().await else { return };
        if !code.owns_repo(&r.id) {
            return;
        }
        let read = read_and_ask(&code, &r, &r#ref, before.as_deref(), &after, &push, LARGE).await;
        // (That there's nothing to report is kept too: the delivery that comes for it is to find that.)
        let kept = read.and_then(|o| if let Some(None) = o { set_mark(&code, &out_key(&r, &after), "null") } else { Ok(()) });
        if let Err(e) = kept.and_then(|()| due_now(&code, &r.id)) {
            tracing::warn!(repo = %r.id, commit = %after, error = %e, "reading a large push: its delivery comes again");
        }
    });
    Ok(Scanned::Later)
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

fn out_key(r: &RepoRow, after: &str) -> String {
    format!("secret-scan-out:{}:{after}", r.id)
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
    set_mark(code, &out_key(r, after), &serde_json::to_string(&o).unwrap_or_default())?;
    Ok(Some(Some(o)))
}

/// The `push_scan` delivery, on the repo's owner: scan the push (once), then its check run.
pub(super) async fn run(code: &Code, hub: &Hub, repo_id: &str, r#ref: &str, before: Option<&str>, after: &str, pusher: Option<&str>) -> Result<()> {
    let Some(r) = code.db.repo_by_id(repo_id)? else { return Ok(()) };
    let Some(link) = link_of(&r).filter(|l| l.connected) else { return Ok(()) };
    let outcome = match scan(code, &r, r#ref, before, after, format!("github:{}", link.installation_id), pusher).await? {
        Scanned::Nothing => return Ok(()),
        Scanned::Done(o) => o,
        Scanned::Later => return Err(Error::Internal(Later(later()).into())),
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
    let default = r#ref == code_store::full_ref(&r.default_branch);
    let before = before.and_then(oid).and_then(|o| code.store.changeset_of_git(repo, &o).ok().flatten());
    let main = if default { None } else { code.head(r)? };
    let stops: Vec<ChangesetId> = before.into_iter().chain(main).collect();
    // What the default branch has in the same file is no line of this push's, whichever commits it came there by (a branch that
    // was squashed there has its old commits still).
    let on_main = |path: &str| -> Result<Option<Oid>> {
        let Some(main) = &main else { return Ok(None) };
        Ok(code.store.entry(repo, main, path)?.filter(|e| e.file_mode().is_some()).map(|e| e.oid))
    };
    let mut read = Read::new(limits);
    // (How many there are first: a large push is known by that before anything of it is read.)
    let (store, id) = (code.store.clone(), repo.to_string());
    let (commits, more) = tokio::task::spawn_blocking(move || new_commits(&store, &id, head, &stops, limits.commits)).await.map_err(|e| Error::Internal(e.into()))??;
    if more && limits.commits < LARGE.commits {
        return Ok(None);
    }
    // The branch's own first: what the check is about, so a later clean push doesn't hide a value
    // it still holds. That's everything since its merge base; for one sharing no history with the
    // default branch, everything its tree holds. One too far from the default branch to find where
    // it left has no known "since": said, never read as all.
    let base = if default { None } else { Some(code.merge_base_of(r, &head)?) };
    let own = match base {
        Some(MergeBase::TooFar) => {
            read.unread(format!("the branch since it left the default branch: roll can't find where within {} commits", code.config.merge_base_walk));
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

/// The commits reachable from `head` and from none of `stops`, newest first: at most
/// `most` (true when there were more, or too many to walk).
fn new_commits(store: &code_store::Store, repo: &str, head: ChangesetId, stops: &[ChangesetId], most: usize) -> anyhow::Result<(Vec<ChangesetId>, bool)> {
    // By generation, which is higher than each parent's: whatever leads to a commit was looked at before it, so it's known by then
    // whether a stop does. Over once only such are left.
    let (mut queue, mut known, mut out) = (BinaryHeap::new(), HashMap::new(), Vec::new());
    let mut new = 0;
    for (c, stop) in stops.iter().map(|s| (*s, true)).chain([(head, false)]) {
        if let Some(m) = store.meta(repo, &c)? {
            reach(&mut queue, &mut known, &mut new, m.generation, c, stop);
        }
    }
    let mut walked = 0;
    while let Some((_, c)) = queue.pop() {
        let stop = known[&c];
        if !stop {
            if out.len() >= most {
                return Ok((out, true));
            }
            new -= 1;
            out.push(c);
        }
        walked += 1;
        if walked > WALKED {
            return Ok((out, true));
        }
        if let Some(m) = store.meta(repo, &c)? {
            for p in &m.cs.parents {
                if let Some(pm) = store.meta(repo, p)? {
                    reach(&mut queue, &mut known, &mut new, pm.generation, *p, stop);
                }
            }
        }
        if new == 0 {
            break;
        }
    }
    Ok((out, false))
}

/// A way to `c` was found, from a stop or not. `new`: how many wait in `queue` that no stop is known to lead to.
fn reach(queue: &mut BinaryHeap<(u64, ChangesetId)>, known: &mut HashMap<ChangesetId, bool>, new: &mut usize, generation: u64, c: ChangesetId, stop: bool) {
    match known.get(&c).copied() {
        None => {
            known.insert(c, stop);
            queue.push((generation, c));
            *new += usize::from(!stop);
        }
        Some(false) if stop => {
            known.insert(c, true);
            *new -= 1;
        }
        _ => {}
    }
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
