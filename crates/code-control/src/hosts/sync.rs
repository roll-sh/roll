//! A host-connected repo on its owner: the import when it's connected, the events its webhooks
//! deliver ([`handle`]), and the reconcile that compares the host with roll (a backstop for
//! missed deliveries, and the only way roll hears from a host without hooks). All of it goes
//! through [`super::ingest`] as a [`HostSide`].

use super::ingest::{self, Endpoint, Side};
use super::{Remote, forge_error, mirror, remote_of, update_remote};
use crate::model::RepoRow;
use crate::{Code, Error, Result};
use code_forge::event::RepositoryChange;
use code_forge::{ChangeDraft, ChangeState as MrState, DraftState, Event, Forge, HookSpec, HostKind, PageRequest};
use std::sync::Arc;

/// Most pages one listing reads (a host that keeps handing out cursors can't keep roll reading).
const MAX_PAGES: usize = 1000;
/// How far back a repo never reconciled looks for merge requests and issues.
const FIRST_LOOK: i64 = 3 * 24 * 3600;
/// What was updated this long before the last look counts again (clocks, in-flight updates).
const MARGIN: i64 = 5 * 60;

/// A host-connected repo's side, for [`ingest`].
pub(crate) struct HostSide {
    pub forge: Arc<dyn Forge>,
    pub remote: Remote,
    pub git: code_git::Client,
}

impl HostSide {
    pub(crate) fn of(code: &Code, r: &RepoRow) -> Result<HostSide> {
        let remote = remote_of(r).ok_or_else(|| Error::Invalid("the repository isn't connected to a host".into()))?;
        let forge = code.repo_forge(r, &remote)?;
        let (_, git) = code.host_clients()?;
        // Where git goes is the host's answer, so the tenant's: never a private address written
        // as a literal (the guarded resolver never sees one).
        code.check_host_url(&remote.clone_url)?;
        Ok(HostSide { forge, remote, git })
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
            let result = code.while_owner(&repo_id, import(&code, &repo_id)).await;
            code.hosts.imports.lock().remove(&repo_id);
            match result {
                // The repo moved to another node, which imports it again.
                None => {}
                Some(Ok(())) => {
                    mirror::start(&code, &repo_id);
                    // The import read everything; the next look is a while away.
                    start_reconcile(&code, &repo_id, false);
                }
                Some(Err(e)) => {
                    tracing::warn!(repo = %repo_id, error = %e, "importing from the host failed");
                    let commits = code.db.repo_by_id(&repo_id).ok().flatten().and_then(|r| r.import).and_then(|i| i["commits"].as_u64()).unwrap_or(0);
                    set_import(&code, &repo_id, "error", commits as usize, None, Some(&e.to_string()));
                }
            }
        }
    });
    code.track(repo_id, task.abort_handle());
}

async fn import(code: &Arc<Code>, repo_id: &str) -> Result<()> {
    let r = code.repo_by_id(repo_id)?;
    let side = HostSide::of(code, &r)?;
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
    }
    let r = code.repo_by_id(repo_id)?;
    let remote_head = refs.get(&code_store::full_ref(&r.default_branch)).map(|rf| rf.oid.to_hex());
    update_remote(code, repo_id, |rm| rm.remote_head = remote_head.clone())?;
    // The hook first: what happens on the host from here on is delivered (and handled once the
    // import is done; the reconcile after it catches anything in between).
    let side = HostSide::of(code, &r)?;
    hook(code, &r, &side).await;
    set_import(code, repo_id, "done", total, Some(total), None);
    // Open issues become work items, open merge requests changes.
    let path = side.remote.repo_path();
    let features = side.forge.features();
    if features.issues {
        for d in list(|page| side.forge.issues(&path, None, page)).await? {
            if d.state == DraftState::Open {
                ingest::upsert_issue(code, side.kind(), &r, &d, false)?;
            }
        }
    }
    if features.changes {
        for d in list(|page| side.forge.changes(&path, None, page)).await? {
            if d.state != MrState::Open {
                continue;
            }
            if let Err(e) = change(code, &side, &r, d).await {
                tracing::warn!(repo = %r.full_name(), error = %e, "importing a merge request");
            }
        }
    }
    Ok(())
}

/// Every page of a listing, up to [`MAX_PAGES`].
async fn list<T, F, Fut>(mut page: F) -> Result<Vec<T>>
where
    F: FnMut(PageRequest) -> Fut,
    Fut: std::future::Future<Output = code_forge::Result<code_forge::Page<T>>>,
{
    let mut out = Vec::new();
    let mut cursor = None;
    for _ in 0..MAX_PAGES {
        let p = page(PageRequest { cursor: cursor.take(), limit: code_forge::MAX_PAGE, search: None }).await.map_err(forge_error)?;
        out.extend(p.items.into_iter().take(code_forge::MAX_PAGE));
        match p.next {
            Some(n) => cursor = Some(n),
            None => break,
        }
    }
    Ok(out)
}

/// Make sure roll's webhook is on the repository, where the host has them and roll has a public
/// address; without one roll polls ([`super::Options::poll_every`]).
async fn hook(code: &Code, r: &RepoRow, side: &HostSide) {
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
        }
        Err(e) => tracing::warn!(repo = %r.full_name(), error = %e, "making roll's webhook on the host; polling instead"),
    }
}

/// A merge request into a change: re-read from the host when the delivery's draft is partial (a
/// short or missing head sha).
async fn change(code: &Code, side: &HostSide, r: &RepoRow, mut d: ChangeDraft) -> Result<()> {
    if d.head_sha.len() != 40 && d.head_sha.len() != 64 {
        d = side.forge.change(&side.remote.repo_path(), d.number).await.map_err(forge_error)?;
    }
    ingest::upsert_change(code, side, r, &d).await
}

// ── events ──

/// A verified delivery's events, on the repo's owner (holding the repo's lock).
pub(crate) async fn handle(code: &Arc<Code>, r: &RepoRow, events: Vec<Event>) -> Result<()> {
    if r.import.as_ref().and_then(|i| i["state"].as_str()) != Some("done") {
        // The import reads everything; the reconcile after it catches up with the rest.
        return Ok(());
    }
    let side = HostSide::of(code, r)?;
    for event in events {
        match event {
            Event::Ping | Event::Ignored(_) | Event::Comment(_) => {}
            Event::Push(p) => {
                // A delivery doesn't always say which branch is the default: roll knows.
                let is_default = p.branch() == Some(r.default_branch.as_str());
                ingest::apply_push(code, &side, r, &p, is_default).await?;
            }
            Event::Change(d) => change(code, &side, r, d).await?,
            Event::Issue(d) => ingest::upsert_issue(code, side.kind(), r, &d, false)?,
            Event::Repository(c) => repository_changed(code, r, c)?,
        }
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
}

/// Start a connected repo's reconcile loop on its owner (idempotent): at once when `now`
/// (taking the repo), else first after a period (right after its import).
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
            match code.while_owner(&id, reconcile(&code, &id)).await {
                None => break,
                Some(Ok(_)) => {}
                Some(Err(e)) => tracing::warn!(repo = %id, error = %e, "reconciling with the host; trying again later"),
            }
            let wait = every(&code);
            drop(code);
            tokio::time::sleep(wait).await;
        }
        if let Some(code) = me.upgrade() {
            code.hosts.reconcilers.lock().remove(&id);
        }
    });
    code.track(repo_id, task.abort_handle());
}

/// One look: the repository itself (a rename or a deletion some hosts never deliver), its
/// branches, then merge requests and issues updated since the last look started.
pub(crate) async fn reconcile(code: &Arc<Code>, repo_id: &str) -> Result<Reconciled> {
    let mut done = Reconciled::default();
    let r = code.repo_by_id(repo_id)?;
    let Some(remote) = remote_of(&r).filter(|rm| rm.connected) else { return Ok(done) };
    if r.import.as_ref().and_then(|i| i["state"].as_str()) != Some("done") {
        return Ok(done);
    }
    let lock = code.hosts.lock(repo_id);
    let _one = lock.lock().await;
    // The cursor is when this look started, not the newest update seen: not every host can
    // list "updated since" (Azure's merge requests), and clocks differ.
    let started = crate::db::now();
    let since = crate::github::mark(code, &mark_key(repo_id))?.and_then(|v| v.parse::<i64>().ok()).unwrap_or(started - FIRST_LOOK);
    let since = chrono::DateTime::from_timestamp((since - MARGIN).max(0), 0).map(|t| t.to_rfc3339()).unwrap_or_default();

    let forge = code.repo_forge(&r, &remote)?;
    // Find it by the host's id: its path may have moved.
    if remote.kind != HostKind::Git
        && let Some(id) = &remote.id
    {
        match forge.repository(&code_forge::RepoPath(id.clone())).await {
            Ok(now) if now.path.as_str() != remote.path || Some(now.private) != remote.private || now.clone_url != remote.clone_url => {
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
            Err(e) => return Err(forge_error(e)),
        }
    }
    let r = code.repo_by_id(repo_id)?;
    let side = HostSide::of(code, &r)?;
    done.branches = ingest::reconcile_refs(code, &side, &r).await?;
    let r = code.repo_by_id(repo_id)?;
    let path = side.remote.repo_path();
    let features = side.forge.features();
    if features.changes {
        for d in list(|page| side.forge.changes(&path, Some(&since), page)).await? {
            if d.base_ref != r.default_branch || ingest::change_in_sync(code, &r, &d)? {
                continue;
            }
            match change(code, &side, &r, d).await {
                Ok(()) => done.changes += 1,
                Err(e) => tracing::warn!(repo = %r.full_name(), error = %e, "reconciling a merge request with its host"),
            }
        }
    }
    if features.issues {
        for d in list(|page| side.forge.issues(&path, Some(&since), page)).await? {
            ingest::upsert_issue(code, side.kind(), &r, &d, false)?;
            done.issues += 1;
        }
    }
    crate::github::set_mark(code, &mark_key(repo_id), &started.to_string())?;
    if done != Reconciled::default() {
        tracing::info!(repo = %r.full_name(), branches = done.branches, changes = done.changes, issues = done.issues, "caught up with the host");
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
