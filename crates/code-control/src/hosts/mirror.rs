//! roll → a host: the default branch, pushed as one fast-forward that carries every landing
//! since the last push. `code_forge::Mirror` decides when; [`run`] does the pushing, for every
//! host (GitHub's App through its own [`Target`]).
//!
//! It never pushes over commits roll doesn't have. Whatever the link says about the host is from
//! before (a restart, another node, another default branch), so the first push of a run waits for a
//! look at the host's branch, and `Mirror::poll` answers a push only once roll's head is read to
//! contain the host's commit. The link keeps the host's commit only once roll's head contains it,
//! so whoever starts from it next (an older rolld too) names one the host refuses to replace when
//! it has moved on.

use super::ingest::Endpoint;
use super::{MirrorView, remote_of, update_remote};
use crate::Code;
use crate::db::now;
use crate::model::RepoRow;
use code_forge::mirror::Unknown;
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
    /// The host's commit the repo's link keeps; `None`: the repo has no link.
    fn remote_head(&self, r: &RepoRow) -> Option<Option<String>>;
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

/// "Is `a` an ancestor of `d`?" over roll's history, by git commit id. A read that failed and a
/// commit roll doesn't have are no answer, never a "no".
fn ancestry<'a>(code: &'a Code, repo: &'a str) -> impl Fn(&str, &str) -> Result<bool, Unknown> + 'a {
    move |a, d| {
        let unread = |e: anyhow::Error| {
            tracing::warn!(repo = %repo, error = %format!("{e:#}"), "reading history for the mirror; trying again");
            Unknown::Unread
        };
        let cs = |s: &str| {
            let oid = ObjectId::from_hex(s.as_bytes()).ok_or(Unknown::Missing)?;
            code.store.changeset_of_git(repo, &Oid(oid.0)).map_err(unread)?.ok_or(Unknown::Missing)
        };
        code.store.is_ancestor(repo, &cs(a)?, &cs(d)?).map_err(unread)
    }
}

/// What a run starts from.
struct Start {
    default_ref: String,
    /// roll's head of it, as a git commit id.
    head: Option<String>,
    /// The host's commit the link keeps.
    host: Option<String>,
}

/// `Ok(None)`: the repo is gone, or has no link. `Err`: it couldn't be read.
fn start_of(code: &Code, target: &dyn Target, repo: &str) -> anyhow::Result<Option<Start>> {
    let Some(r) = code.db.repo_by_id(repo)? else { return Ok(None) };
    let Some(host) = target.remote_head(&r) else { return Ok(None) };
    let head = match code.head(&r)? {
        Some(h) => Some(code.store.derive_git(repo, &h)?.0.hex()),
        None => None,
    };
    Ok(Some(Start { default_ref: code_store::full_ref(&r.default_branch), head, host }))
}

/// Where the host's `ref_name` is right now (`None`: it isn't there).
async fn look(code: &Code, target: &dyn Target, git: &code_git::Client, repo: &str, ref_name: &str) -> Result<Option<String>, String> {
    let ep = target.endpoint(code, repo).await?;
    let refs = git.ls_refs(&ep.url, ep.creds.as_ref()).await.map_err(|e| e.to_string())?;
    Ok(refs.get(ref_name).map(|r| r.oid.to_hex()))
}

pub(crate) enum PushError {
    /// Not a fast-forward: where the host's ref is now (`None`: it isn't there).
    Rejected(Option<String>),
    Transient(String),
}

async fn run(code: Arc<Code>, target: Arc<dyn Target>, repo_id: String, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    // From before the first read, so no landing falls between the two.
    let mut landed = code.store.subscribe(&repo_id);
    let anc = ancestry(&code, &repo_id);
    let git = target.git();
    let config = target.config();
    let mut status = Status::default();
    let mut unread = 0u32;
    // Every pass starts from what's stored: the first, and one after the default branch was renamed.
    let mut renamed = false;
    'start: loop {
        // The repo moved to another node: its mirror runs there now.
        if !code.owns_repo(&repo_id) || rx.is_closed() {
            return;
        }
        let start = match start_of(&code, &*target, &repo_id) {
            Ok(Some(s)) => s,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(repo = %repo_id, error = %format!("{e:#}"), "starting the mirror; trying again");
                tokio::time::sleep(config.backoff_initial.saturating_mul(1 << unread.min(20)).min(config.backoff_max)).await;
                unread += 1;
                continue;
            }
        };
        unread = 0;
        let default_ref = start.default_ref;
        // What the link says about the host is from before. With something to push, the host is asked
        // first, so nothing is said or pushed on an old word.
        let mut looked = !renamed && start.head == start.host;
        let mut kept = start.host.clone();
        let mut m = Mirror::new(config.clone(), start.host);
        // Whatever landed while nobody was pushing (during the import, or before a restart).
        if let Some(head) = start.head {
            m.landed(head, Instant::now());
        }
        loop {
            if !code.owns_repo(&repo_id) {
                return;
            }
            if !looked && m.status(Instant::now()).retry_in.is_none_or(|d| d.is_zero()) {
                match look(&code, &*target, &git, &repo_id, &default_ref).await {
                    Ok(host) => {
                        m.remote_observed(host.as_deref(), &anc);
                        looked = true;
                    }
                    Err(e) => {
                        tracing::warn!(repo = %repo_id, error = %e, "looking at {} before mirroring", target.kind().display());
                        m.push_failed(PushFailure::Transient(e), Instant::now(), &anc);
                    }
                }
            }
            let action = match looked {
                true => m.poll(Instant::now(), &anc),
                false => MirrorAction::Wait(m.status(Instant::now()).retry_in.unwrap_or_default()),
            };
            // The host's commit goes in the link only once roll's head contains it.
            let mirrored = m.status(Instant::now()).mirrored;
            if looked && mirrored != kept {
                target.update(&code, &repo_id, &mut |_, head, _| *head = mirrored.clone());
                kept = mirrored;
            }
            let wait = match action {
                MirrorAction::Idle | MirrorAction::Blocked(_) => None,
                MirrorAction::Wait(d) => Some(d),
                MirrorAction::Push { from, to } => {
                    // The default branch may have been renamed: `from` is about the old one.
                    let pushed = match code.db.repo_by_id(&repo_id) {
                        Ok(None) => return,
                        Ok(Some(r)) if code_store::full_ref(&r.default_branch) != default_ref => {
                            renamed = true;
                            continue 'start;
                        }
                        Ok(Some(_)) => match target.endpoint(&code, &repo_id).await {
                            Ok(ep) => push(&code, &git, &ep, &repo_id, &default_ref, from.as_deref(), &to).await,
                            Err(e) => Err(PushError::Transient(e)),
                        },
                        Err(e) => Err(PushError::Transient(e.to_string())),
                    };
                    match pushed {
                        Ok(()) => {
                            m.push_succeeded(&to, Instant::now());
                            let t = now();
                            target.update(&code, &repo_id, &mut |view, head, _| {
                                *head = Some(to.clone());
                                view.last_push_at = Some(t);
                            });
                            kept = Some(to);
                        }
                        Err(PushError::Rejected(remote)) => m.push_failed(PushFailure::Rejected { remote }, Instant::now(), &anc),
                        Err(PushError::Transient(e)) => {
                            tracing::warn!(repo = %repo_id, error = %e, "mirroring to {}", target.kind().display());
                            m.push_failed(PushFailure::Transient(e), Instant::now(), &anc)
                        }
                    }
                    status.write(&code, &*target, &repo_id, &m, looked, false);
                    continue;
                }
            };
            status.write(&code, &*target, &repo_id, &m, looked, false);
            tokio::select! {
                ev = landed.recv() => match ev {
                    Ok(l) if l.ref_name == default_ref => {
                        m.landed(l.git_commit.hex(), Instant::now());
                        m.resolve(&anc);
                    }
                    // Another branch: after a rename it's the default one, and mirrored from here.
                    Ok(l) => match code.db.repo_by_id(&repo_id) {
                        Ok(Some(r)) if code_store::full_ref(&r.default_branch) == l.ref_name => {
                            renamed = true;
                            continue 'start;
                        }
                        Ok(_) => {}
                        Err(_) => continue 'start,
                    },
                    // Landings were missed: roll's head is read again.
                    Err(broadcast::error::RecvError::Lagged(_)) => match start_of(&code, &*target, &repo_id) {
                        Ok(Some(s)) if s.default_ref == default_ref => {
                            if let Some(head) = s.head {
                                m.landed(head, Instant::now());
                                m.resolve(&anc);
                            }
                        }
                        Ok(Some(_)) => {
                            renamed = true;
                            continue 'start;
                        }
                        Ok(None) => return,
                        Err(_) => continue 'start,
                    },
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                cmd = rx.recv() => match cmd {
                    // What was seen is where the host has the branch that's the default one now:
                    // after a rename that says nothing about the one this run is on.
                    Some(Cmd::Observed(sha)) => match code.db.repo_by_id(&repo_id) {
                        Ok(Some(r)) if code_store::full_ref(&r.default_branch) == default_ref => m.remote_observed(sha.as_deref(), &anc),
                        Ok(None) => return,
                        // Another one, or nobody can say: the host is asked from the start.
                        Ok(Some(_)) | Err(_) => {
                            renamed = true;
                            continue 'start;
                        }
                    },
                    None => break,
                },
                _ = tokio::time::sleep(wait.unwrap_or(Duration::from_secs(3600)).min(Duration::from_secs(if code.cluster().is_some() { 1 } else { 3600 }))) => {}
            }
        }
        if code.owns_repo(&repo_id) {
            status.write(&code, &*target, &repo_id, &m, looked, true);
        }
        return;
    }
}

/// Push `to` over `from` (the host's expected value) with every object the host doesn't have. The
/// host drops whatever `from` has and `to` doesn't, so the default branch goes through [`run`]
/// only, with what `Mirror::poll` answered.
pub(crate) async fn push(code: &Code, git: &code_git::Client, ep: &Endpoint, repo: &str, ref_name: &str, from: Option<&str>, to: &str) -> Result<(), PushError> {
    let t = |e: &dyn std::fmt::Display| PushError::Transient(e.to_string());
    let new = ObjectId::from_hex(to.as_bytes()).ok_or_else(|| PushError::Transient(format!("bad commit {to}")))?;
    let old = from.and_then(|f| ObjectId::from_hex(f.as_bytes()));
    let haves: Vec<Oid> = old.iter().map(|o| Oid(o.0)).filter(|o| code.store.changeset_of_git(repo, o).ok().flatten().is_some()).collect();
    let list = code.store.objects_for_fetch(repo, &[Oid(new.0)], &haves, &()).await.map_err(|e| t(&e))?;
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
        // Where the host really is, so the mirror can tell a lost response from a real fork. A
        // look that failed says nothing (never that the ref is gone).
        let refs = git.ls_refs(&ep.url, ep.creds.as_ref()).await.map_err(|e| t(&e))?;
        return Err(PushError::Rejected(refs.get(ref_name).map(|r| r.oid.to_hex())));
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
    /// `looked`: the host was asked since the run started (else what `m` says of it is from before).
    fn write(&mut self, code: &Code, target: &dyn Target, repo: &str, m: &Mirror, looked: bool, force: bool) {
        let s = m.status(Instant::now());
        let behind = match (&s.head, &s.mirrored) {
            (Some(h), _) if s.mirrored.as_ref() == Some(h) => 0,
            (Some(h), mirrored) => {
                let generation = |sha: &str| {
                    ObjectId::from_hex(sha.as_bytes())
                        .and_then(|o| code.store.changeset_of_git(repo, &Oid(o.0)).ok().flatten())
                        .and_then(|cs| code.store.meta(repo, &cs).ok().flatten())
                        .map(|meta| meta.generation)
                };
                let head = generation(h).unwrap_or(0);
                let host = mirrored.as_deref().or(s.blocked.as_ref().map(|b| b.remote.as_str()));
                match host.and_then(generation) {
                    Some(g) => head.saturating_sub(g),
                    None => head + 1,
                }
            }
            (None, _) => 0,
        };
        let host = target.kind().display();
        let mut unsure = !looked;
        let (state, error) = if let Some(b) = &s.blocked {
            match b.kind {
                BlockedKind::RemoteAhead | BlockedKind::Missing => ("paused", Some(format!("{host} has commits roll hasn't ingested yet"))),
                BlockedKind::Diverged => ("paused", Some(format!("{host} and roll diverged"))),
                BlockedKind::Unread => {
                    unsure = true;
                    ("error", Some("roll couldn't read its own history just now; it tries again by itself".into()))
                }
            }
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
        let mut held = false;
        target.update(code, repo, &mut |mirror, _, connected| {
            held = false;
            // A disconnected repo keeps the state the disconnect set; a mirror task still winding
            // down mustn't report it as ok.
            if !connected {
                return;
            }
            mirror.behind = view.behind;
            // A pause holds until roll knows it's over, not until roll can't tell.
            if unsure && mirror.state == "paused" && mirror.error.is_some() {
                held = true;
                return;
            }
            // A block the webhook side explained (which files overlap) keeps its explanation.
            let explained = view.state == "paused" && mirror.state == "paused" && mirror.error.is_some();
            if !explained {
                mirror.error = view.error.clone();
            }
            mirror.state = view.state.clone();
        });
        // What the pause held back wasn't said: it is once roll knows.
        if !held {
            self.last = Some(view);
        }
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

    fn remote_head(&self, r: &RepoRow) -> Option<Option<String>> {
        remote_of(r).map(|rm| rm.remote_head)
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
