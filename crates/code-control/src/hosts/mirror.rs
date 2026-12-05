//! roll → a host: the default branch, pushed as one fast-forward that carries every landing
//! since the last push. `code_forge::Mirror` decides when; [`run`] does the pushing, for every
//! host (GitHub's App through its own [`Target`]).

use super::ingest::Endpoint;
use super::{MirrorView, remote_of, update_remote};
use crate::Code;
use crate::db::now;
use code_forge::{BlockedKind, HostKind, Mirror, MirrorAction, MirrorConfig, PushFailure};
use code_git::{Object, ObjectId, RefUpdate};
use code_store::Oid;
use futures::StreamExt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};

pub(crate) enum Cmd {
    /// The host's default branch was seen at this sha (`None`: it's gone).
    Observed(Option<String>),
}

/// What the mirror needs of a connected repo's host.
#[async_trait::async_trait]
pub(crate) trait Target: Send + Sync + 'static {
    fn kind(&self) -> HostKind;
    fn config(&self) -> MirrorConfig;
    fn git(&self) -> code_git::Client;
    /// The link's remote head and whether it's connected; `None`: the repo has no link.
    fn link(&self, code: &Code, repo: &str) -> Option<(Option<String>, bool)>;
    /// Where to push, with fresh credentials; `Err` (why) while it can't.
    async fn endpoint(&self, code: &Code, repo: &str) -> Result<Endpoint, String>;
    /// Read-modify-write the link's mirror view and remote head (`f` gets whether it's still
    /// connected).
    fn update(&self, code: &Code, repo: &str, f: &mut (dyn FnMut(&mut MirrorView, &mut Option<String>, bool) + Send));
}

/// Start a repo's mirror if it isn't running (on the repo's owner only), in `mirrors`.
pub(crate) fn start_in(code: &Arc<Code>, target: Arc<dyn Target>, mirrors: &parking_lot::Mutex<std::collections::HashMap<String, mpsc::UnboundedSender<Cmd>>>, repo_id: &str) {
    if !code.owns_repo(repo_id) {
        return;
    }
    let rx = {
        let mut mirrors = mirrors.lock();
        if mirrors.get(repo_id).is_some_and(|tx| !tx.is_closed()) {
            return;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        mirrors.insert(repo_id.to_string(), tx);
        rx
    };
    let (code2, repo_id2) = (code.clone(), repo_id.to_string());
    let task = tokio::spawn(async move {
        run(code2, target, repo_id2, rx).await;
    });
    code.track(repo_id, task.abort_handle());
}

/// "Is `a` an ancestor of `d`?" over roll's history, by git commit id.
fn ancestry<'a>(code: &'a Code, repo: &'a str) -> impl Fn(&str, &str) -> bool + 'a {
    move |a, d| {
        let cs = |s: &str| ObjectId::from_hex(s.as_bytes()).and_then(|o| code.store.changeset_of_git(repo, &Oid(o.0)).ok().flatten());
        match (cs(a), cs(d)) {
            (Some(a), Some(d)) => code.store.is_ancestor(repo, &a, &d).unwrap_or(false),
            _ => false,
        }
    }
}

pub(crate) enum PushError {
    /// Not a fast-forward: where the host's ref is now, if it could be read.
    Rejected(Option<String>),
    Transient(String),
}

async fn run(code: Arc<Code>, target: Arc<dyn Target>, repo_id: String, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let Ok(r) = code.repo_by_id(&repo_id) else { return };
    let Some((remote_head, _)) = target.link(&code, &repo_id) else { return };
    let mut default_ref = code_store::full_ref(&r.default_branch);
    let mut landed = code.store.subscribe(&repo_id);
    let mut m = Mirror::new(target.config(), remote_head);
    let anc = ancestry(&code, &repo_id);
    // Whatever landed while nobody was pushing (during the import, or before a restart).
    if let Ok(Some(h)) = code.head(&r)
        && let Ok((commit, _)) = code.store.derive_git(&repo_id, &h)
    {
        m.landed(commit.hex(), Instant::now());
        m.resolve(&anc);
    }
    let git = target.git();
    let mut status = Status::default();
    loop {
        // The repo moved to another node: its mirror runs there now.
        if !code.owns_repo(&repo_id) {
            return;
        }
        let wait = match m.poll(Instant::now()) {
            MirrorAction::Idle | MirrorAction::Blocked(_) => None,
            MirrorAction::Wait(d) => Some(d),
            MirrorAction::Push { from, to } => {
                let pushed = match target.endpoint(&code, &repo_id).await {
                    Ok(ep) => push(&code, &git, &ep, &repo_id, &default_ref, from.as_deref(), &to).await,
                    Err(e) => Err(PushError::Transient(e)),
                };
                match pushed {
                    Ok(()) => {
                        m.push_succeeded(&to, Instant::now());
                        let t = now();
                        target.update(&code, &repo_id, &mut |view, head, _| {
                            *head = Some(to.clone());
                            view.last_push_at = Some(t);
                        });
                    }
                    Err(PushError::Rejected(remote)) => m.push_failed(PushFailure::Rejected { remote }, Instant::now(), &anc),
                    Err(PushError::Transient(e)) => {
                        tracing::warn!(repo = %repo_id, error = %e, "mirroring to {}", target.kind().display());
                        m.push_failed(PushFailure::Transient(e), Instant::now(), &anc)
                    }
                }
                // The default branch may have been renamed.
                if let Ok(r) = code.repo_by_id(&repo_id) {
                    default_ref = code_store::full_ref(&r.default_branch);
                }
                status.write(&code, &*target, &repo_id, &m, false);
                continue;
            }
        };
        status.write(&code, &*target, &repo_id, &m, false);
        tokio::select! {
            ev = landed.recv() => match ev {
                Ok(l) if l.ref_name == default_ref => {
                    m.landed(l.git_commit.hex(), Instant::now());
                    m.resolve(&anc);
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if let Ok(r) = code.repo_by_id(&repo_id)
                        && let Ok(Some(h)) = code.head(&r)
                        && let Ok((commit, _)) = code.store.derive_git(&repo_id, &h)
                    {
                        m.landed(commit.hex(), Instant::now());
                        m.resolve(&anc);
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            cmd = rx.recv() => match cmd {
                Some(Cmd::Observed(sha)) => {
                    m.remote_observed(sha.as_deref(), &anc);
                    target.update(&code, &repo_id, &mut |_, head, _| *head = sha.clone());
                }
                None => break,
            },
            _ = tokio::time::sleep(wait.unwrap_or(Duration::from_secs(3600)).min(Duration::from_secs(if code.cluster().is_some() { 1 } else { 3600 }))) => {}
        }
    }
    if code.owns_repo(&repo_id) {
        status.write(&code, &*target, &repo_id, &m, true);
    }
}

/// Push `to` over `from` (the host's expected value) with every object the host doesn't have.
pub(crate) async fn push(code: &Code, git: &code_git::Client, ep: &Endpoint, repo: &str, ref_name: &str, from: Option<&str>, to: &str) -> Result<(), PushError> {
    let t = |e: &dyn std::fmt::Display| PushError::Transient(e.to_string());
    let new = ObjectId::from_hex(to.as_bytes()).ok_or_else(|| PushError::Transient(format!("bad commit {to}")))?;
    let old = from.and_then(|f| ObjectId::from_hex(f.as_bytes()));
    let haves: Vec<Oid> = old.iter().map(|o| Oid(o.0)).filter(|o| code.store.changeset_of_git(repo, o).ok().flatten().is_some()).collect();
    let list = code.store.objects_for_fetch(repo, &[Oid(new.0)], &haves).map_err(|e| t(&e))?;
    let reads = futures::stream::iter(list.into_iter().map(|(oid, _)| async move {
        let obj = code.store.git_object(repo, &oid).await?;
        let (kind, data) = obj.ok_or_else(|| anyhow::anyhow!("object {oid} is missing"))?;
        anyhow::Ok(Object { id: ObjectId(oid.0), kind: git_kind(kind), data })
    }))
    .buffered(32)
    .collect::<Vec<_>>()
    .await;
    let objects: Vec<Object> = reads.into_iter().collect::<anyhow::Result<_>>().map_err(|e| t(&e))?;
    let update = RefUpdate { name: ref_name.to_string(), old: old.unwrap_or(ObjectId::ZERO), new };
    let report = git.push(&ep.url, ep.creds.as_ref(), &[update], &objects).await.map_err(|e| t(&e))?;
    if report.ok() {
        return Ok(());
    }
    let reason = report
        .refs
        .iter()
        .find_map(|s| s.result.as_ref().err().cloned())
        .or_else(|| report.unpack.as_ref().err().cloned())
        .unwrap_or_else(|| "push failed".into());
    let stale = ["non-fast-forward", "fetch first", "stale", "cannot lock ref", "failed to update ref", "already exists"];
    if stale.iter().any(|s| reason.contains(s)) {
        // Where the host really is, so the mirror can tell a lost response from a real fork.
        let remote = git.ls_refs(&ep.url, ep.creds.as_ref()).await.ok().and_then(|refs| refs.get(ref_name).map(|r| r.oid.to_hex()));
        return Err(PushError::Rejected(remote));
    }
    Err(PushError::Transient(reason))
}

fn git_kind(k: code_store::Kind) -> code_git::Kind {
    match k {
        code_store::Kind::Commit => code_git::Kind::Commit,
        code_store::Kind::Tree => code_git::Kind::Tree,
        code_store::Kind::Blob => code_git::Kind::Blob,
        code_store::Kind::Tag => code_git::Kind::Tag,
    }
}

/// Writes the link's mirror view when it changes: at once for a new state or error, at most once
/// a second for the `behind` count (landings can come by the thousand).
#[derive(Default)]
struct Status {
    last: Option<MirrorView>,
    written_at: Option<Instant>,
}

impl Status {
    fn write(&mut self, code: &Code, target: &dyn Target, repo: &str, m: &Mirror, force: bool) {
        let s = m.status(Instant::now());
        let behind = match (&s.head, &s.mirrored) {
            (Some(h), _) if s.mirrored.as_ref() == Some(h) => 0,
            (Some(h), m) => {
                let generation = |sha: &str| {
                    ObjectId::from_hex(sha.as_bytes())
                        .and_then(|o| code.store.changeset_of_git(repo, &Oid(o.0)).ok().flatten())
                        .and_then(|cs| code.store.meta(repo, &cs).ok().flatten())
                        .map(|meta| meta.generation)
                };
                let head = generation(h).unwrap_or(0);
                match m.as_deref().and_then(generation) {
                    Some(g) => head.saturating_sub(g),
                    None => head + 1,
                }
            }
            (None, _) => 0,
        };
        let host = target.kind().display();
        let (state, error) = if let Some(b) = &s.blocked {
            let why = match b.kind {
                BlockedKind::RemoteAhead => format!("{host} has commits roll hasn't ingested yet"),
                BlockedKind::Diverged => format!("{host} and roll diverged"),
            };
            ("paused", Some(why))
        } else if s.failures > 0 {
            ("error", s.last_error.clone())
        } else if behind > 0 {
            ("pending", None)
        } else {
            ("ok", None)
        };
        let view = MirrorView { state: state.into(), last_push_at: None, behind, error };
        let changed_state = self.last.as_ref().is_none_or(|l| l.state != view.state || l.error != view.error);
        let changed = self.last.as_ref() != Some(&view);
        let due = self.written_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
        if !(force || changed_state || (changed && due)) {
            return;
        }
        target.update(code, repo, &mut |mirror, _, connected| {
            // A disconnected repo keeps the state the disconnect set; a mirror task still winding
            // down mustn't report it as ok.
            if !connected {
                return;
            }
            // A block the webhook side explained (which files overlap) keeps its explanation.
            let explained = view.state == "paused" && mirror.state == "paused" && mirror.error.is_some();
            if !explained {
                mirror.error = view.error.clone();
            }
            mirror.state = view.state.clone();
            mirror.behind = view.behind;
        });
        self.last = Some(view);
        self.written_at = Some(Instant::now());
    }
}

// ── hosts other than GitHub's App ──

/// A repo connected to a host through its [`super::Remote`]: its kind, and the hosts' clients.
pub(crate) struct RemoteTarget {
    pub kind: HostKind,
    pub config: MirrorConfig,
    pub git: code_git::Client,
}

#[async_trait::async_trait]
impl Target for RemoteTarget {
    fn kind(&self) -> HostKind {
        self.kind
    }

    fn config(&self) -> MirrorConfig {
        self.config.clone()
    }

    fn git(&self) -> code_git::Client {
        self.git.clone()
    }

    fn link(&self, code: &Code, repo: &str) -> Option<(Option<String>, bool)> {
        let r = code.db.repo_by_id(repo).ok().flatten()?;
        remote_of(&r).map(|rm| (rm.remote_head, rm.connected))
    }

    async fn endpoint(&self, code: &Code, repo: &str) -> Result<Endpoint, String> {
        let r = code.repo_by_id(repo).map_err(|e| e.to_string())?;
        let rm = remote_of(&r).ok_or("not connected")?;
        if !rm.connected {
            return Err(format!("roll lost access to {}", rm.kind.display()));
        }
        code.check_host_url(&rm.clone_url).map_err(|e| e.to_string())?;
        let forge = code.repo_forge(&r, &rm).map_err(|e| e.to_string())?;
        let creds = forge.git_credentials(&rm.repo_path()).await.map_err(|e| e.to_string())?;
        Ok(Endpoint { url: rm.clone_url.clone(), creds: creds.map(super::git_creds) })
    }

    fn update(&self, code: &Code, repo: &str, f: &mut (dyn FnMut(&mut MirrorView, &mut Option<String>, bool) + Send)) {
        let _ = update_remote(code, repo, |rm| {
            let connected = rm.connected;
            f(&mut rm.mirror, &mut rm.remote_head, connected)
        });
    }
}

/// Start a host-connected repo's mirror (on its owner).
pub(crate) fn start(code: &Arc<Code>, repo_id: &str) {
    let Ok(r) = code.repo_by_id(repo_id) else { return };
    let Some(rm) = remote_of(&r) else { return };
    let Ok((_, git)) = code.host_clients() else { return };
    let target = Arc::new(RemoteTarget { kind: rm.kind, config: code.hosts.opts().mirror, git });
    start_in(code, target, &code.hosts.mirrors, repo_id);
}

/// The host's default branch was seen at `sha` (a push delivery, a reconcile).
pub(crate) fn observed(code: &Code, repo_id: &str, sha: Option<String>) {
    if let Some(tx) = code.hosts.mirrors.lock().get(repo_id) {
        let _ = tx.send(Cmd::Observed(sha));
    }
}
