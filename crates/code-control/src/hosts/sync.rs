//! A host-connected repo on its owner: the import when it's connected, the events its webhooks
//! deliver ([`handle`]), and the reconcile that compares the host with roll (a backstop for
//! missed deliveries, and the only way roll hears from a host without hooks). All of it goes
//! through [`super::ingest`] as a [`HostSide`].

use super::ingest::{self, Endpoint, Side};
use super::{Remote, forge_error, mirror, remote_of, update_remote};
use crate::model::RepoRow;
use crate::{Code, Error, Result};
use code_forge::event::{CommentDraft, RepositoryChange};
use code_forge::{ChangeDraft, ChangeState as MrState, Event, Forge, HookSpec, HostKind, PageRequest, PushDraft, Thread, WorkItemDraft};
use std::sync::Arc;

/// How far back a repo never reconciled looks for merge requests and issues.
const FIRST_LOOK: i64 = 3 * 24 * 3600;
/// What was updated this long before the last look counts again (clocks, in-flight updates).
const MARGIN: i64 = 5 * 60;

/// A host-connected repo's side, for [`ingest`].
pub(crate) struct HostSide {
    pub forge: Arc<dyn Forge>,
    pub remote: Remote,
    pub git: code_git::Client,
    /// The account roll's credentials act as on the host, once known ([`super::trust::account`]),
    /// and the host's stable id for it where it has one.
    pub account: Option<String>,
    pub account_id: Option<String>,
    /// What the host said when it was last asked who the token is: learned (an account, or a
    /// note that it can't say), so it isn't asked again.
    pub learned: Option<std::result::Result<(), String>>,
}

impl HostSide {
    pub(crate) fn of(code: &Code, r: &RepoRow) -> Result<HostSide> {
        let remote = remote_of(r).ok_or_else(|| Error::Invalid("the repository isn't connected to a host".into()))?;
        let forge = code.repo_forge(r, &remote)?;
        let (_, git) = code.host_clients()?;
        // Where git goes is the host's answer, so the tenant's: never a private address written
        // as a literal (the guarded resolver never sees one).
        code.check_host_url(&remote.clone_url)?;
        let conn = match remote.connection.as_deref() {
            Some(id) => super::connections::get(code, id)?,
            None => None,
        };
        let learned = conn.as_ref().filter(|c| c.learned_at.is_some()).map(|c| match &c.account_note {
            Some(note) => Err(note.clone()),
            None => Ok(()),
        });
        // Which product the host is (Gitea or Forgejo) is the connection's: the repo's link says it too.
        let product = conn.as_ref().and_then(|c| c.product.clone());
        if product.is_some() && product != remote.product {
            update_remote(code, &r.id, |rm| rm.product = product.clone())?;
        }
        Ok(HostSide { forge, remote, git, account: conn.as_ref().and_then(|c| c.account.clone()), account_id: conn.and_then(|c| c.account_id), learned })
    }

    /// The host said who roll's account is.
    pub(crate) fn knows(&mut self, me: &code_forge::Me) {
        self.account = Some(me.name.clone());
        self.account_id = me.id.clone();
    }
}

#[async_trait::async_trait]
impl Side for HostSide {
    fn kind(&self) -> HostKind {
        self.remote.kind
    }

    fn git(&self) -> &code_git::Client {
        &self.git
    }

    async fn endpoint(&self) -> Result<Endpoint> {
        let creds = self.forge.git_credentials(&self.remote.repo_path()).await.map_err(forge_error)?;
        Ok(Endpoint { url: self.remote.clone_url.clone(), creds: creds.map(super::git_creds) })
    }

    fn remote_head(&self) -> Option<String> {
        self.remote.remote_head.clone()
    }

    fn observed(&self, code: &Code, repo_id: &str, sha: Option<String>) {
        mirror::observed(code, repo_id, sha);
    }

    /// roll's own account opened it (an agent's fallback, chat ops): nobody the host vouches for.
    fn opener(&self, d: &ChangeDraft) -> Option<Option<String>> {
        d.author.clone().map(|a| (!super::trust::is_ours(self, &a, None)).then_some(a))
    }

    fn pause(&self, code: &Code, repo_id: &str, why: String) -> Result<()> {
        tracing::warn!(repo = %repo_id, "{why}");
        update_remote(code, repo_id, |rm| {
            rm.mirror.state = "paused".into();
            rm.mirror.error = Some(why.clone());
        })?;
        Ok(())
    }
}

fn set_import(code: &Code, repo_id: &str, state: &str, commits: usize, total: Option<usize>, error: Option<&str>) {
    crate::github::set_import(code, repo_id, state, commits, total, error)
}

// ── import ──

pub(crate) fn start_import(code: &Arc<Code>, repo_id: &str) {
    if !code.owns_repo(repo_id) || tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    if !code.hosts.imports.lock().insert(repo_id.to_string()) {
        return;
    }
    let task = tokio::spawn({
        let (code, repo_id) = (code.clone(), repo_id.to_string());
        async move {
            set_import(&code, &repo_id, "importing", 0, None, None);
            let result = code.while_owner_yielding(&repo_id, import(&code, &repo_id)).await;
            code.hosts.imports.lock().remove(&repo_id);
            match result {
                // The repo moved to another node, which imports it again.
                None => {}
                // Deliveries that came during the import, then the next look: a while away when the
                // import listed everything, at once when it left listings to the reconcile.
                Some(Ok(listed)) => {
                    mirror::start(&code, &repo_id);
                    super::inbox::process_due(&code, &repo_id).await;
                    start_reconcile(&code, &repo_id, !listed);
                }
                Some(Err(e)) => {
                    // The whole chain: "reading fetched pack" alone says nothing of why.
                    let e = format!("{e:#}");
                    tracing::warn!(repo = %repo_id, error = %e, "importing from the host failed");
                    let commits = code.db.repo_by_id(&repo_id).ok().flatten().and_then(|r| r.import).and_then(|i| i["commits"].as_u64()).unwrap_or(0);
                    set_import(&code, &repo_id, "error", commits as usize, None, Some(&e));
                }
            }
        }
    });
    code.track(repo_id, task.abort_handle());
}

/// The history, then merge requests and issues: whether it listed them all (else the reconcile
/// goes on from where it stopped).
async fn import(code: &Arc<Code>, repo_id: &str) -> Result<bool> {
    let r = code.repo_by_id(repo_id)?;
    let side = HostSide::of(code, &r)?;
    let started = crate::db::now();
    let (refs, total) = ingest::import_history(code, &side, &r, |done, total| set_import(code, repo_id, "importing", done, total, None)).await?;
    // A plain remote's default branch is its `HEAD`'s (when the repo was made empty-handed).
    if let Some(head) = refs.head.as_deref().and_then(|h| h.strip_prefix("refs/heads/"))
        && head != r.default_branch
        && side.forge.features() == code_forge::Features::default()
        && refs.get(&format!("refs/heads/{head}")).is_some()
    {
        let mut row = r.clone();
        row.default_branch = head.to_string();
        code.db.update_repo_settings(&row)?;
        code.schedule_checkout(repo_id);
    }
    let r = code.repo_by_id(repo_id)?;
    let remote_head = refs.get(&code_store::full_ref(&r.default_branch)).map(|rf| rf.oid.to_hex());
    update_remote(code, repo_id, |rm| rm.remote_head = remote_head.clone())?;
    // The hook first: what happens on the host from here on is delivered, and kept until the
    // import is done ([`super::inbox`] leaves it pending till then).
    let mut side = HostSide::of(code, &r)?;
    hook(code, &r, &side).await;
    if let super::trust::Account::Known(me) = super::trust::account(code, &side).await? {
        side.knows(&me);
    }
    // Merge requests and issues under the repo's lock, so a delivery about one waits for them.
    let lock = code.hosts.lock(repo_id);
    let _one = lock.lock().await;
    set_import(code, repo_id, "done", total, Some(total), None);
    let mut look = Look::default();
    listings(code, &side, &r, None, started, &mut look).await?;
    if look.cut || look.failed > 0 {
        return Ok(false);
    }
    crate::github::set_mark(code, &mark_key(repo_id), &started.to_string())?;
    Ok(true)
}

/// What roll's hooks ask hosts for, as a version: a hook made with an older list is brought up to
/// date by the next reconcile (Bitbucket's approvals and resolved comments came with 2).
const HOOK_VERSION: &str = "2";

/// Make sure roll's webhook is on the repository, where the host has them and roll has a public
/// address; without one roll polls ([`super::Options::poll_every`]).
pub(crate) async fn hook(code: &Code, r: &RepoRow, side: &HostSide) {
    if !side.forge.features().hooks {
        return;
    }
    let made = async {
        let secret = super::connections::hook_secret(code, &r.id)?;
        let url = format!("{}/v1/code/hosts/hooks/{}", code.config.api_url.trim_end_matches('/'), r.id);
        side.forge.ensure_hook(&side.remote.repo_path(), &HookSpec { url, secret: code_forge::Secret::new(secret) }).await.map_err(forge_error)
    };
    match made.await {
        Ok(id) => {
            let _ = update_remote(code, &r.id, |rm| rm.hook_id = Some(id.clone()));
            let _ = crate::github::set_mark(code, &format!("host-hook:{}", r.id), HOOK_VERSION);
        }
        Err(e) => tracing::warn!(repo = %r.full_name(), error = %e, "making roll's webhook on the host; polling instead"),
    }
}

/// A merge request into a change: re-read from the host when the delivery's draft is partial (a
/// short or missing head sha).
/// Its verdicts are read with it, by the caller (`Some(number)`): each person's verdict comes with
/// the merge request (Gitea sends nothing when a review is dismissed), only once roll knows its
/// own account, so its own approval never counts.
async fn change(code: &Code, side: &HostSide, r: &RepoRow, mut d: ChangeDraft) -> Result<Option<u64>> {
    // A delivery's partial draft is read in full: a short or missing head sha, or one that doesn't
    // say who opened a merge request roll doesn't have yet (GitLab names the author only when they
    // are the one acting), so the change is never made without its author; or one that doesn't say
    // which branch it's into, which decides whether roll may land it ([`ingest::into_branch`]).
    if (d.head_sha.len() != 40 && d.head_sha.len() != 64)
        || d.base_ref.trim().is_empty()
        || (d.author.is_none() && d.state == MrState::Open && ingest::change_by_number(code, &r.id, d.number)?.is_none())
    {
        d = side.forge.change(&side.remote.repo_path(), d.number).await.map_err(forge_error)?;
    }
    ingest::upsert_change(code, side, r, &d).await?;
    Ok((d.state == MrState::Open && side.account.is_some()).then_some(d.number))
}

/// A listed merge request, when roll has something to do with it: one roll never had and the
/// host closed, and one already in sync, are nothing (one into another branch is a change like
/// any other, [`ingest::upsert_change`]). Whether it acted.
async fn listed_change(code: &Code, side: &HostSide, r: &RepoRow, d: ChangeDraft) -> Result<bool> {
    let known = ingest::change_by_number(code, &r.id, d.number)?.is_some();
    if (!known && d.state != MrState::Open) || (known && ingest::change_in_sync(code, side, r, &d)?) {
        return Ok(false);
    }
    if let Some(number) = change(code, side, r, d).await? {
        super::reviews::read_verdicts(code, side, r, number, &[]).await?;
    }
    Ok(true)
}

/// An issue, unless its work item already says the same (no `work` event for nothing).
fn listed_issue(code: &Code, kind: HostKind, r: &RepoRow, d: &WorkItemDraft) -> Result<bool> {
    if ingest::issue_in_sync(code, r, d)? {
        return Ok(false);
    }
    ingest::upsert_issue(code, kind, r, d, false)?;
    Ok(true)
}

/// A push on the host, brought into roll, then (on a roll secrets project) read for its values
/// as GitHub's are ([`crate::github::push_scan`], reported as a commit status).
async fn push(code: &Code, side: &HostSide, r: &RepoRow, p: &PushDraft) -> Result<()> {
    // A delivery doesn't always say which branch is the default: roll knows.
    let is_default = p.branch() == Some(r.default_branch.as_str());
    ingest::apply_push(code, side, r, p, is_default).await?;
    super::outbox::queue_push_scan(code, r, p).await
}

// ── listings ──

/// One listing walked across looks: the `since` it began with, where it is, and when it began
/// (what the reconcile's mark moves to once every listing is through).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Walk {
    since: Option<String>,
    cursor: Option<String>,
    began: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Listing {
    Changes,
    Issues,
}

impl Listing {
    fn key(self, repo_id: &str) -> String {
        match self {
            Listing::Changes => format!("host-walk:{repo_id}:changes"),
            Listing::Issues => format!("host-walk:{repo_id}:issues"),
        }
    }
}

/// What one look did, and what it couldn't.
#[derive(Default)]
struct Look {
    changes: usize,
    issues: usize,
    items: usize,
    bytes: usize,
    failed: usize,
    /// A listing ran past the look's budget: it goes on next time.
    cut: bool,
    /// The oldest start of a listing this look finished.
    began: Option<i64>,
}

fn draft_bytes(title: &str, body: &str, labels: &[String]) -> usize {
    title.len() + body.len() + labels.iter().map(String::len).sum::<usize>()
}

/// Merge requests and issues: each listing resumes where an earlier look stopped, else starts
/// at `since`. Page by page, each handled as it comes, within the look's budget of items and of
/// bytes read ([`super::Options::list_max_items`], `list_max_bytes`); a listing cut there keeps
/// its cursor for the next look, and the repo's link says it's catching up. A failed item is
/// counted, never passed over: the reconcile's mark stays where it was.
async fn listings(code: &Code, side: &HostSide, r: &RepoRow, since: Option<String>, started: i64, look: &mut Look) -> Result<()> {
    let opts = code.hosts.opts();
    let path = side.remote.repo_path();
    let features = side.forge.features();
    for listing in [Listing::Changes, Listing::Issues] {
        if (listing == Listing::Changes && !features.changes) || (listing == Listing::Issues && !features.issues) {
            continue;
        }
        let key = listing.key(&r.id);
        let mut walk = crate::github::mark(code, &key)?.and_then(|v| serde_json::from_str::<Walk>(&v).ok()).unwrap_or(Walk { since: since.clone(), cursor: None, began: started });
        loop {
            let left = opts.list_max_items.saturating_sub(look.items);
            if left == 0 || look.bytes >= opts.list_max_bytes {
                look.cut = true;
                crate::github::set_mark(code, &key, &serde_json::to_string(&walk).unwrap_or_default())?;
                break;
            }
            let page = PageRequest { cursor: walk.cursor.clone(), limit: left.min(code_forge::MAX_PAGE), search: None };
            let next = match listing {
                Listing::Changes => {
                    let p = side.forge.changes(&path, walk.since.as_deref(), page).await.map_err(forge_error)?;
                    for d in p.items.into_iter().take(code_forge::MAX_PAGE) {
                        look.items += 1;
                        look.bytes += draft_bytes(&d.title, &d.body, &d.labels);
                        match listed_change(code, side, r, d).await {
                            Ok(acted) => look.changes += acted as usize,
                            Err(e) => {
                                look.failed += 1;
                                tracing::warn!(repo = %r.full_name(), error = %e, "a merge request from the host; the next look tries again");
                            }
                        }
                    }
                    p.next
                }
                Listing::Issues => {
                    let p = side.forge.issues(&path, walk.since.as_deref(), page).await.map_err(forge_error)?;
                    for d in p.items.into_iter().take(code_forge::MAX_PAGE) {
                        look.items += 1;
                        look.bytes += draft_bytes(&d.title, &d.body, &d.labels);
                        match listed_issue(code, side.kind(), r, &d) {
                            Ok(acted) => look.issues += acted as usize,
                            Err(e) => {
                                look.failed += 1;
                                tracing::warn!(repo = %r.full_name(), error = %e, "an issue from the host; the next look tries again");
                            }
                        }
                    }
                    p.next
                }
            };
            match next {
                Some(n) => walk.cursor = Some(n),
                None => {
                    crate::github::clear_mark(code, &key)?;
                    look.began = Some(look.began.map_or(walk.began, |b| b.min(walk.began)));
                    break;
                }
            }
        }
    }
    let note = look.cut.then(|| format!("catching up: roll reads {} merge requests and issues a look and goes on with the rest", opts.list_max_items));
    if look.cut {
        tracing::warn!(repo = %r.full_name(), items = look.items, bytes = look.bytes, "a look at the host's merge requests and issues stopped at its budget; the next one goes on");
    }
    update_remote(code, &r.id, |rm| rm.catching_up = note.clone())?;
    Ok(())
}

// ── events ──

/// A verified delivery's events, on the repo's owner, holding the repo's lock, once its import
/// is done ([`super::inbox`] keeps deliveries until then).
pub(crate) async fn handle(code: &Arc<Code>, r: &RepoRow, events: Vec<Event>) -> Result<()> {
    let mut side = HostSide::of(code, r)?;
    // Someone's words (a comment, a verdict, a resolve) are read only once roll knows which
    // account on the host is its own: else its own approval would count as a person's. Not known
    // yet: the delivery is tried again later. A host that can't say: they aren't read at all.
    let words = |e: &Event| matches!(e, Event::Comment(_) | Event::Review(_) | Event::Resolved { .. });
    let mut read_words = true;
    if side.account.is_none() && events.iter().any(|e| words(e) || matches!(e, Event::Change(_))) {
        match super::trust::account(code, &side).await? {
            super::trust::Account::Known(me) => side.knows(&me),
            super::trust::Account::Later(why) if events.iter().any(words) => {
                return Err(Error::Internal(anyhow::anyhow!("the host didn't say which account is roll's yet ({why}); the delivery is tried again")));
            }
            super::trust::Account::Later(_) => {}
            super::trust::Account::Never(why) => {
                if events.iter().any(words) {
                    tracing::info!(repo = %r.full_name(), "not reading comments and verdicts from the host: {why}");
                }
                read_words = false;
            }
        }
    }
    // A review event is only a reason to read the merge request's verdicts (once a delivery, after
    // its other events): what it says of the verdict is never applied, only the head it names.
    let mut reads: Vec<(u64, Vec<super::reviews::Hint>)> = Vec::new();
    for event in events {
        if !read_words && words(&event) {
            continue;
        }
        match event {
            Event::Ping | Event::Ignored(_) => {}
            Event::Comment(cm) => comment(code, &side, r, cm).await?,
            Event::Review(d) => {
                let hint = super::reviews::Hint {
                    author: d.author.clone().unwrap_or_default(),
                    author_id: d.author_id.clone(),
                    head: d.head.clone(),
                    asked_for_changes: d.verdict == code_forge::Verdict::RequestChanges,
                };
                match reads.iter_mut().find(|(n, _)| *n == d.change) {
                    Some((_, hints)) => hints.push(hint),
                    None => reads.push((d.change, vec![hint])),
                }
            }
            Event::Resolved { thread, resolved, by, .. } => super::reviews::resolved(code, &side, r, &thread, resolved, by.as_deref()).await?,
            Event::Push(p) => push(code, &side, r, &p).await?,
            Event::Change(d) => {
                if let Some(number) = change(code, &side, r, d).await?
                    && !reads.iter().any(|(n, _)| *n == number)
                {
                    reads.push((number, Vec::new()));
                }
            }
            Event::Issue(d) => {
                listed_issue(code, side.kind(), r, &d)?;
            }
            Event::Repository(c) => {
                super::trust::forget(code, &r.id);
                repository_changed(code, r, c)?
            }
        }
    }
    for (number, hints) in reads {
        super::reviews::read_verdicts(code, &side, r, number, &hints).await?;
    }
    Ok(())
}

/// A comment on the host. On lines, or in a thread roll keeps, it goes in the thread
/// ([`super::reviews::comment`]). In a merge request's conversation, `@roll …` from someone the
/// host vouches can push runs and is answered there; comments on issues are ignored, as on
/// GitHub. roll's own, coming back, are never anything.
async fn comment(code: &Arc<Code>, side: &HostSide, r: &RepoRow, cm: CommentDraft) -> Result<()> {
    let Thread::Change(number) = cm.on else { return Ok(()) };
    let Some(author) = cm.author.as_deref().map(str::trim).filter(|a| !a.is_empty()) else { return Ok(()) };
    if super::trust::is_ours(side, author, cm.author_id.as_deref()) || code_forge::body::said_by_roll(&cm.body) {
        return Ok(());
    }
    // An edit changes the words roll keeps, and never runs anything (as on GitHub).
    if cm.edited {
        return super::reviews::edited(code, side, r, &cm);
    }
    if super::reviews::comment(code, side, r, &cm, author).await? {
        return Ok(());
    }
    if code_review::commands::parse(&cm.body).is_none() || !super::trust::first_command(code, &r.id, &cm.id)? {
        return Ok(());
    }
    let by = crate::review::Reviewer::user(author);
    let vouched = super::trust::inside(code, side, &r.id, Some(author), cm.author_id.as_deref(), cm.outside);
    let who = super::commands::Who::on_host(side, author, cm.author_id.as_deref());
    if let Some(reply) = super::commands::conversation(code, r, side.kind().as_str(), number, &by, &who, &cm.body, vouched).await? {
        super::outbox::queue_answer(code, &r.id, number, &reply)?;
    }
    Ok(())
}

fn repository_changed(code: &Arc<Code>, r: &RepoRow, c: RepositoryChange) -> Result<()> {
    update_remote(code, &r.id, |rm| match &c {
        RepositoryChange::Renamed { path } => {
            rm.path = path.clone();
        }
        RepositoryChange::Visibility { private } => rm.private = Some(*private),
        // roll's default branch is roll's: the mirror keeps pushing it.
        RepositoryChange::DefaultBranch { .. } => {}
        RepositoryChange::Deleted => {
            rm.connected = false;
            rm.mirror.state = "paused".into();
            rm.mirror.error = Some("the repository was deleted on the host".into());
        }
    })?;
    if matches!(c, RepositoryChange::Deleted) {
        super::forget(code, &r.id);
    }
    Ok(())
}

/// How many open merge requests' verdicts one reconcile reads again (and as many again of those
/// whose approvals from the host decide, on Gitea).
const VERDICTS_A_LOOK: usize = 50;

/// Each person's verdict on open merge requests, read again from the host in rotation: what no
/// webhook announces (a dismissal on Gitea, a review deleted on any host) or a delivery that never
/// arrived. Every open merge request in turn, by change id, [`VERDICTS_A_LOOK`] a look, going on
/// where the last look stopped (a cursor in memory: a restart starts over), so each is read again
/// at least every ceil(N / 50) looks with N open merge requests. On Gitea and Forgejo, whose
/// dismissals send no webhook, the merge requests holding an approval from the host that decides
/// (a writer's, not dismissed) are read first, in a rotation of their own: a dismissal there stops
/// deciding in roll within one look while at most 50 hold one, within ceil(A / 50) looks with A of
/// them (docs/code/hosts/gitea.md). Only
/// once roll knows its own account, so its own approval never counts.
async fn verdicts_again(code: &Arc<Code>, side: &HostSide, r: &RepoRow) {
    if side.account.is_none() {
        return;
    }
    let mut read = std::collections::HashSet::new();
    if side.kind() == HostKind::Gitea {
        let approved = "AND EXISTS (SELECT 1 FROM reviews v WHERE v.change_id = changes.id AND v.source = 'gitea' AND v.verdict = 'approve' \
                        AND v.dismissed_at IS NULL AND v.outside = 0)";
        read = rotate(code, side, r, &format!("{}#approved", r.id), approved, &read).await.into_iter().collect();
    }
    rotate(code, side, r, &r.id, "", &read).await;
}

/// One rotation's next [`VERDICTS_A_LOOK`] open merge requests matching `filter` (SQL on
/// `changes`), read again from `cursor`'s place, but those already `read` this look: the numbers
/// it read.
async fn rotate(code: &Arc<Code>, side: &HostSide, r: &RepoRow, cursor: &str, filter: &str, read: &std::collections::HashSet<u64>) -> Vec<u64> {
    let after = code.hosts.verdict_cursor.lock().get(cursor).cloned().unwrap_or_default();
    let found = code.db.sql().query(
        &format!(
            "SELECT id, github_pr FROM changes WHERE repo_id = ? AND state NOT IN ('landed', 'closed') AND github_pr IS NOT NULL AND id > ? {filter} \
             ORDER BY id LIMIT ?"
        ),
        code_sql::params![r.id, after, VERDICTS_A_LOOK as i64 + 1],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
    );
    let mut page = match found {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(repo = %r.full_name(), error = %e, "listing open merge requests to read their verdicts");
            return Vec::new();
        }
    };
    // One more than a look reads says whether the rotation goes on: without it, a list of exactly
    // 50 (or a multiple) would end with an empty look, and the bound would double.
    let more = page.len() > VERDICTS_A_LOOK;
    page.truncate(VERDICTS_A_LOOK);
    let next = if more { page.last().map(|(id, _)| id.clone()).unwrap_or_default() } else { String::new() };
    code.hosts.verdict_cursor.lock().insert(cursor.to_string(), next);
    let mut done = Vec::new();
    for (_, number) in page {
        let number = number as u64;
        if read.contains(&number) {
            continue;
        }
        done.push(number);
        if let Err(e) = super::reviews::read_verdicts(code, side, r, number, &[]).await {
            tracing::warn!(repo = %r.full_name(), number, error = %e, "reading a merge request's reviews; the next look tries again");
        }
    }
    done
}

// ── reconciling ──

fn mark_key(repo_id: &str) -> String {
    format!("host-reconciled:{repo_id}")
}

/// What one look ingested.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Reconciled {
    pub branches: usize,
    pub changes: usize,
    pub issues: usize,
    /// A listing stopped at the look's budget: the next look goes on, soon.
    pub cut: bool,
}

/// Start a connected repo's reconcile loop on its owner (idempotent): at once when `now`
/// (taking the repo, or an import that left listings to it), else first after a period.
pub(crate) fn start_reconcile(code: &Arc<Code>, repo_id: &str, now: bool) {
    if !code.owns_repo(repo_id) || tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    if !now && matches!(crate::github::mark(code, &mark_key(repo_id)), Ok(None)) {
        let _ = crate::github::set_mark(code, &mark_key(repo_id), &(crate::db::now() - MARGIN).to_string());
    }
    if !code.hosts.reconcilers.lock().insert(repo_id.to_string()) {
        return;
    }
    let (me, id) = (Arc::downgrade(code), repo_id.to_string());
    let task = tokio::spawn(async move {
        let every = |code: &Code| {
            let o = code.hosts.opts();
            let hooked = code.db.repo_by_id(&id).ok().flatten().and_then(|r| remote_of(&r)).is_some_and(|rm| rm.hook_id.is_some());
            if hooked { o.reconcile_every } else { o.poll_every }.max(std::time::Duration::from_millis(100))
        };
        if !now {
            let Some(code) = me.upgrade() else { return };
            let wait = every(&code);
            drop(code);
            tokio::time::sleep(wait).await;
        }
        loop {
            let Some(code) = me.upgrade() else { return };
            if !code.hosts.reconcilers.lock().contains(&id) || !code.owns_repo(&id) {
                break;
            }
            let mut wait = every(&code);
            match code.while_owner_briefly(&id, reconcile(&code, &id)).await {
                None => break,
                // More to read: soon, not a period later.
                Some(Ok(done)) if done.cut => wait = wait.min(CUT_AGAIN),
                Some(Ok(_)) => {}
                Some(Err(e)) => tracing::warn!(repo = %id, error = %e, "reconciling with the host; trying again later"),
            }
            drop(code);
            tokio::time::sleep(wait).await;
        }
        if let Some(code) = me.upgrade() {
            code.hosts.reconcilers.lock().remove(&id);
        }
    });
    code.track(repo_id, task.abort_handle());
}

/// How soon a look that stopped at its budget goes on.
const CUT_AGAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// One look: the repository itself (a rename or a deletion some hosts never deliver), its
/// branches, then merge requests and issues updated since the last look that went through
/// started. The mark moves only when every listing went through without a failure.
pub(crate) async fn reconcile(code: &Arc<Code>, repo_id: &str) -> Result<Reconciled> {
    let mut done = Reconciled::default();
    let r = code.repo_by_id(repo_id)?;
    let Some(remote) = remote_of(&r).filter(|rm| rm.connected) else { return Ok(done) };
    if r.import.as_ref().and_then(|i| i["state"].as_str()) != Some("done") {
        return Ok(done);
    }
    let lock = code.hosts.lock(repo_id);
    let _one = lock.lock().await;
    // Not every host can list "updated since" in order (Azure's merge requests can't, Gitea's
    // aren't oldest first), and clocks differ: the cursor is when a look started.
    let started = crate::db::now();
    let since = crate::github::mark(code, &mark_key(repo_id))?.and_then(|v| v.parse::<i64>().ok()).unwrap_or(started - FIRST_LOOK);
    let since = chrono::DateTime::from_timestamp((since - MARGIN).max(0), 0).map(|t| t.to_rfc3339()).unwrap_or_default();

    let forge = code.repo_forge(&r, &remote)?;
    // Find it by the host's id: its path may have moved. Whether the host took the connection's
    // token is noted on the connection (a refused one is replaced there).
    if remote.kind != HostKind::Git
        && let Some(id) = &remote.id
    {
        let asked = crate::db::now();
        let found = forge.repository(&code_forge::RepoPath(id.clone())).await;
        if let Some(conn) = &remote.connection {
            super::connections::heard(code, conn, asked, &found);
        }
        match found {
            Ok(now) if now.path.as_str() != remote.path || Some(now.private) != remote.private || now.clone_url != remote.clone_url => {
                code.check_host_url(&now.clone_url)?;
                update_remote(code, repo_id, |rm| {
                    rm.path = now.path.0.clone();
                    rm.private = Some(now.private);
                    rm.web_url = now.web_url.clone();
                    rm.clone_url = now.clone_url.clone();
                })?;
            }
            Ok(_) => {}
            Err(code_forge::ForgeError::NotFound) => {
                repository_changed(code, &r, RepositoryChange::Deleted)?;
                return Ok(done);
            }
            // A host that can't find it by id now (Bitbucket Data Center past the repositories
            // it reads for that): its webhook's renames are what moves the path.
            Err(code_forge::ForgeError::Unsupported { .. }) => {}
            Err(e) => return Err(forge_error(e)),
        }
    }
    let r = code.repo_by_id(repo_id)?;
    let mut side = HostSide::of(code, &r)?;
    if let super::trust::Account::Known(me) = super::trust::account(code, &side).await? {
        side.knows(&me);
    }
    if side.remote.hook_id.is_some() && crate::github::mark(code, &format!("host-hook:{repo_id}"))?.as_deref() != Some(HOOK_VERSION) {
        hook(code, &r, &side).await;
    }
    let mut failed = 0;
    for p in ingest::stale_refs(code, &side, &r).await? {
        match push(code, &side, &r, &p).await {
            Ok(()) => done.branches += 1,
            Err(e) => {
                failed += 1;
                tracing::warn!(repo = %r.full_name(), r#ref = %p.ref_name, error = %e, "reconciling a branch with its host");
            }
        }
    }
    let r = code.repo_by_id(repo_id)?;
    let mut look = Look::default();
    listings(code, &side, &r, Some(since), started, &mut look).await?;
    verdicts_again(code, &side, &r).await;
    (done.changes, done.issues, done.cut) = (look.changes, look.issues, look.cut);
    if failed == 0 && look.failed == 0 && !look.cut {
        crate::github::set_mark(code, &mark_key(repo_id), &look.began.unwrap_or(started).to_string())?;
    }
    if done != Reconciled::default() {
        tracing::info!(repo = %r.full_name(), branches = done.branches, changes = done.changes, issues = done.issues, cut = done.cut, "caught up with the host");
    }
    Ok(done)
}

impl Code {
    /// Tests: reconcile a host-connected repo now (on its owner).
    #[doc(hidden)]
    pub async fn host_reconcile_now(self: &Arc<Self>, repo_id: &str) -> Result<Reconciled> {
        reconcile(self, repo_id).await
    }
}
