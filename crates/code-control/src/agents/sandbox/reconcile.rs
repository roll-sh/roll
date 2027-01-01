//! An owner's reconciler: makes each sandbox what the owner asked for, records what the backend
//! says into the sandbox and its machine, and meters its time at the rates then (at each look:
//! every `reconcile_every`, and at once when kicked).
//!
//! One reconciler per owner, on the node holding `agents:<owner id>`: kicked by the owner's
//! requests (which are routed there), started by taking the lease over (`cluster.rs`) or, on a
//! single node, by [`Code::start_sandboxes`]. Every look runs under [`Code::while_owner`], so a
//! node that lost the lease stops at its next await; backend calls are idempotent and a create is
//! found again by roll's id, so a look cut short anywhere is safe to repeat. The lease isn't let
//! go as idle while the owner has sandboxes (`Code::repo_busy`).

use super::store::{self, Observed, SandboxRow};
use super::{BackendError, BackendState, Desired, EnvChange, PlanLimit, Reconciler, SandboxBackend, SandboxSpec, Seen};
use crate::Code;
use agent_proto::{MachineId, SandboxStatus, StreamEvent};
use roll_cluster::Guard;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

/// The sealed secrets are bound to the sandbox they're for.
pub(crate) fn seal_scope(sandbox_id: &str) -> String {
    format!("sandbox:{sandbox_id}")
}

/// What a sandbox starts with of the values copied into it from roll secrets.
enum Copied {
    /// Nothing copied, already taken out, or (made before their source was kept) the copier
    /// still may: as it was made.
    Keep,
    /// The values as their copier reads them now: the variables it was made with
    /// (`secrets_from.keys`) set, and any gone from the environment since, or that don't resolve
    /// for its copier, unset; and which didn't resolve and why (names only), for its status.
    Fresh(EnvChange, Option<String>),
    /// The copier may no longer reveal them (why, without a value): those variables unset, or
    /// `None` for a sandbox made before roll kept which they are.
    TakeOut(String, Option<EnvChange>),
    /// roll secrets didn't say: don't start it this look.
    Unsure(String),
}

/// The change that makes a sandbox's copied variables what their copier read now: only the ones
/// it was made with, each one line of at most 4096 characters (as at create); any other is unset.
/// And of the ones it was made with, those that didn't resolve (a key it never copied isn't
/// named, nor does it stop the sandbox), as its status says them.
fn fresh(keys: &[String], read: crate::Reread) -> (EnvChange, Option<String>) {
    let unresolved: Vec<String> = read.unresolved.iter().filter(|(k, _)| keys.contains(k)).map(|(k, why)| format!("{k} ({why})")).collect();
    let unresolved = (!unresolved.is_empty()).then(|| format!("left unset, as they don't resolve for whoever copied them: {}", unresolved.join("; ")));
    let mut set = BTreeMap::new();
    for (k, v) in read.values {
        // A name an older roll let in that makes programs load code is taken out (`unset`).
        if !keys.contains(&k) || agent_proto::sandbox_env_injects(&k) {
            continue;
        }
        if v.chars().count() > 4096 || v.contains(['\n', '\r', '\0']) {
            tracing::warn!(key = %k, "a sandbox's copied variable is no longer one line of at most 4096 characters: left out");
            continue;
        }
        set.insert(k, v);
    }
    let unset = keys.iter().filter(|k| !set.contains_key(*k)).cloned().collect();
    (EnvChange { set, unset }, unresolved)
}

/// A sandbox's error at a look, and the plan limit behind it when it was one. `message` is what
/// its owner reads; `detail`, the backend's own words, only goes to the log.
struct Fault {
    message: String,
    limit: Option<PlanLimit>,
    detail: Option<String>,
}

impl From<String> for Fault {
    fn from(message: String) -> Fault {
        Fault { message, limit: None, detail: None }
    }
}

impl From<BackendError> for Fault {
    fn from(e: BackendError) -> Fault {
        match e {
            // A plan's limit is roll's own (its words name the limit, never a backend).
            BackendError::Limited(limit, message) => Fault { message, limit: Some(limit), detail: None },
            BackendError::Ours(message) => message.into(),
            BackendError::Transient(why) => Fault { message: super::TRANSIENT.into(), limit: None, detail: Some(why) },
            BackendError::NoRoom(why) => Fault { message: super::NO_ROOM.into(), limit: None, detail: Some(why) },
            BackendError::Permanent(why) => Fault { message: super::REFUSED.into(), limit: None, detail: Some(why) },
        }
    }
}

impl From<PlanLimit> for Fault {
    fn from(limit: PlanLimit) -> Fault {
        Fault { message: limit.describe(), limit: Some(limit), detail: None }
    }
}

impl Fault {
    /// Its limit is `account`'s plan (when the limit doesn't say).
    fn on(mut self, account: Option<&str>) -> Fault {
        if let (Some(l), Some(a)) = (&mut self.limit, account) {
            l.account.get_or_insert_with(|| a.to_string());
        }
        self
    }
}

/// What a backend state means for the sandbox: its status and error. A state in transition
/// keeps what it was.
fn observed(s: &SandboxRow, state: BackendState) -> (SandboxStatus, Option<Fault>) {
    match state {
        BackendState::Creating => (SandboxStatus::Creating, None),
        BackendState::Running => (SandboxStatus::Running, None),
        BackendState::Stopped | BackendState::Sleeping => (SandboxStatus::Stopped, None),
        BackendState::Busy => (s.status, s.error.clone().map(|message| Fault { message, limit: s.plan_limit.clone(), detail: None })),
        BackendState::Waiting { full: true, why } => (SandboxStatus::Starting, Some(BackendError::NoRoom(why).into())),
        BackendState::Waiting { full: false, why } => (SandboxStatus::Starting, Some(BackendError::Transient(why).into())),
        BackendState::Failed(why) => (SandboxStatus::Failed, Some(Fault { message: super::FAILED.into(), limit: None, detail: Some(why) })),
        BackendState::Gone => (SandboxStatus::Failed, Some(Fault { message: super::FAILED.into(), limit: None, detail: Some("the backend no longer has it".into()) })),
    }
}

/// The cluster-wide worker that sweeps the backend for strays.
const SWEEP: &str = "sandbox-sweep";
/// How often a server reads the published sandbox image again (seconds).
const IMAGE_EVERY: u64 = 60;
/// What a bot's own sandbox moves to a newer image for while it sleeps: its provider's own memory
/// off, and commands that need no one there.
const BOTS_NEED: [&str; 2] = [agent_proto::feature::BOT_NO_MEMORY, agent_proto::feature::BOT_SEALED];
/// A create that couldn't be made yet is tried again this often for this long (someone's
/// waiting for it), then at the usual pace.
const MAKE_AGAIN: std::time::Duration = std::time::Duration::from_secs(3);
const MAKE_AGAIN_FOR: std::time::Duration = std::time::Duration::from_secs(120);
/// For how long nobody else makes a sandbox whose backend was asked to, from the last sign that it's at it ([`Code::make`]).
const MAKING: std::time::Duration = std::time::Duration::from_secs(60);

impl Code {
    /// Resume the reconcilers of owners with sandboxes on a single node (in a cluster an owner's
    /// reconciler starts where its agents' lease is taken), and start the sweep for strays (on
    /// every node; it acts only where the `sandbox-sweep` singleton is).
    pub fn start_sandboxes(&self) {
        if self.sandboxes.backend.is_none() {
            return;
        }
        self.start_sweep();
        if self.cluster().is_some() {
            return;
        }
        match store::owners_with_live(self.db.sql()) {
            Ok(owners) => owners.iter().for_each(|o| self.kick_sandboxes(o)),
            Err(e) => tracing::warn!(error = %e, "resuming sandboxes"),
        }
    }

    fn start_sweep(&self) {
        let (Some(me), Ok(rt)) = (self.me.upgrade(), tokio::runtime::Handle::try_current()) else { return };
        if self.sandboxes.sweeping.swap(true, Ordering::SeqCst) {
            return;
        }
        // On every server, including nodes without the sweep lease: the image the deploy published
        // (read again every minute; a deploy needn't restart anything for a new one), then the
        // fleet warmed with it, again each time it moves. A rolling deployment mustn't wait on the
        // fleet, or on a slow first pull.
        if let Some(backend) = self.sandboxes.backend.clone() {
            let weak = Arc::downgrade(&me);
            rt.spawn(async move {
                let (mut warm, mut delay) = (true, 1);
                while weak.strong_count() > 0 {
                    if let Err(e) = backend.refresh_features().await {
                        tracing::warn!(error = %e, "asking what the sandbox servers can do; keeping what they last said");
                    }
                    match backend.refresh_image().await {
                        Ok(true) => {
                            tracing::info!(image = %backend.image().unwrap_or_default(), "the sandbox image moved to the one the deploy published");
                            (warm, delay) = (true, 1);
                        }
                        Ok(false) => {}
                        Err(e) => tracing::warn!(error = %e, image = %backend.image().unwrap_or_default(), "reading the published sandbox image; keeping this one"),
                    }
                    if warm {
                        match backend.warm_images().await {
                            Ok(()) => warm = false,
                            Err(e) => tracing::warn!(error = %e, delay, "warming sandbox images"),
                        }
                    }
                    let wait = if warm { delay } else { IMAGE_EVERY };
                    delay = (delay * 2).min(60);
                    tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                }
            });
        }
        let weak = Arc::downgrade(&me);
        drop(me);
        rt.spawn(async move {
            loop {
                let Some(code) = weak.upgrade() else { return };
                let every = code.config.sandboxes.sweep_every;
                let c = code.clone();
                if tokio::task::spawn_blocking(move || c.singleton(SWEEP)).await.unwrap_or(false) {
                    code.sweep_sandboxes().await;
                }
                drop(code);
                tokio::time::sleep(every).await;
            }
        });
    }

    /// Delete what the backend holds for roll that no live sandbox stands for, so a create whose
    /// answer was lost never leaves a paid instance running with a machine token in it: one whose
    /// sandbox was deleted (a delete that came before the create showed up; its machine was
    /// revoked then), one whose sandbox failed before it was made (the create was given up), and
    /// a second one of a sandbox that has its instance. One tagged with a sandbox this server
    /// doesn't know is left alone (another deployment may share the account) and logged. How
    /// many it deleted.
    pub async fn sweep_sandboxes(&self) -> usize {
        let Some(b) = self.sandboxes.backend.clone() else { return 0 };
        let tagged = match b.tagged().await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = %e, "sandbox sweep: listing the backend");
                return 0;
            }
        };
        let mut deleted = 0;
        for t in tagged {
            let lock = self.sandboxes.lock(&t.sandbox_id);
            let _one = lock.lock().await;
            let s = match store::sandbox(self.db.sql(), &t.sandbox_id) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    tracing::warn!(sandbox = %t.sandbox_id, id = %t.backend_id, "sandbox sweep: not this server's sandbox; left alone");
                    continue;
                }
                Err(e) => {
                    tracing::warn!(sandbox = %t.sandbox_id, error = %e, "sandbox sweep: reading a sandbox");
                    continue;
                }
            };
            let why = if s.deleted_at.is_some() {
                "its sandbox was deleted"
            } else if s.backend_id.as_deref().is_some_and(|id| id != t.backend_id) {
                "its sandbox has another one"
            } else if s.backend_id.is_none() && s.status == SandboxStatus::Failed {
                "its sandbox failed before it was made"
            } else {
                continue;
            };
            match b.delete(&t.backend_id).await {
                Ok(()) => {
                    tracing::info!(sandbox = %s.id, id = %t.backend_id, why, "sandbox sweep: deleted a stray");
                    deleted += 1;
                }
                Err(e) => tracing::warn!(sandbox = %s.id, id = %t.backend_id, error = %e, "sandbox sweep: deleting a stray"),
            }
        }
        deleted
    }

    /// Stop every running sandbox holding values copied by someone `theirs` names (roll secrets'
    /// chain from a copier to a person who was just disabled, demoted or deleted). Their next
    /// start or wake asks roll secrets again, and takes the values out. Safe to run twice: how
    /// many it asked to stop.
    pub async fn stop_sandboxes_copied_by(&self, theirs: impl Fn(&str) -> Result<bool, String>) -> crate::Result<usize> {
        let mut stopped = 0;
        for s in store::running_with_copies(self.db.sql())? {
            let Some(by) = s.secrets_by.as_deref() else { continue };
            if !theirs(by).map_err(|e| crate::Error::Internal(anyhow::anyhow!(e)))? {
                continue;
            }
            let hub = self.agents.hub(&s.owner_id);
            {
                let _order = hub.order.lock().await;
                match store::set_desired(self.db.sql(), &s.owner_id, &s.id, Desired::Stopped)? {
                    Some((_, Some(m))) => self.publish_machine(&m),
                    Some(_) => {}
                    None => continue,
                }
            }
            tracing::info!(sandbox = %s.id, by, "stopping a sandbox: whoever copied roll secrets' values into it was offboarded");
            self.kick_sandboxes(&s.owner_id);
            stopped += 1;
        }
        Ok(stopped)
    }

    /// A new sandbox or a wake should not queue behind another machine's slow
    /// backend call. Keep the periodic pass for recovery and take the same lock.
    pub(super) fn kick_sandbox(&self, owner_id: &str, id: &str) {
        {
            let running = self.sandboxes.reconcilers.lock();
            let Some(rc) = running.get(owner_id) else {
                drop(running);
                return self.kick_sandboxes(owner_id);
            };
            rc.kicked.store(true, Ordering::SeqCst);
        }
        let (Some(me), Some(backend)) = (self.me.upgrade(), self.sandboxes.backend.clone()) else { return };
        let key = format!("{}{owner_id}", crate::cluster::AGENTS_KEY);
        let id = id.to_string();
        tokio::spawn(async move {
            match me.cluster() {
                None => me.reconcile_locked(&*backend, &id, None).await,
                Some(c) => {
                    if let Some(g) = c.guard(&key) {
                        c.while_guarded_briefly(&g, me.reconcile_locked(&*backend, &id, Some(&g))).await;
                    }
                }
            }
        });
    }

    /// Have the owner's reconciler look now (starting it if it isn't running here).
    pub(crate) fn kick_sandboxes(&self, owner_id: &str) {
        if self.sandboxes.backend.is_none() {
            return;
        }
        let (Some(me), Ok(rt)) = (self.me.upgrade(), tokio::runtime::Handle::try_current()) else { return };
        let mut running = self.sandboxes.reconcilers.lock();
        if let Some(rc) = running.get(owner_id) {
            rc.kicked.store(true, Ordering::SeqCst);
            rc.wake.notify_one();
            return;
        }
        let rc = Arc::new(Reconciler { wake: Notify::new(), kicked: AtomicBool::new(false), since: code_sql::now_ms() });
        running.insert(owner_id.to_string(), rc.clone());
        let owner = owner_id.to_string();
        rt.spawn(async move { me.reconcile_loop(owner, rc).await });
    }

    async fn reconcile_loop(self: Arc<Self>, owner_id: String, rc: Arc<Reconciler>) {
        let key = format!("{}{owner_id}", crate::cluster::AGENTS_KEY);
        loop {
            rc.kicked.store(false, Ordering::SeqCst);
            let live = match self.cluster() {
                None => Some(self.reconcile_owner(&owner_id, None).await),
                Some(c) => match c.guard(&key) {
                    Some(g) => c.while_guarded_briefly(&g, self.reconcile_owner(&owner_id, Some(&g))).await,
                    None => None,
                },
            };
            if live.is_none_or(|n| n == 0) {
                let mut running = self.sandboxes.reconcilers.lock();
                // A kick that came in meanwhile (a sandbox just created) gets its look.
                if live.is_some() && rc.kicked.load(Ordering::SeqCst) {
                    continue;
                }
                if running.get(&owner_id).is_some_and(|x| Arc::ptr_eq(x, &rc)) {
                    running.remove(&owner_id);
                }
                return;
            }
            let every = self.config.sandboxes.reconcile_every;
            let wait = if self.to_be_made(&owner_id) { every.min(MAKE_AGAIN) } else { every };
            tokio::select! {
                _ = rc.wake.notified() => {}
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// Whether the owner just asked for a sandbox no look could make yet (the one it's a copy of
    /// is still being saved, say).
    fn to_be_made(&self, owner_id: &str) -> bool {
        let since = code_sql::now_ms() - MAKE_AGAIN_FOR.as_millis() as i64;
        let asked = |s: &SandboxRow| s.status == SandboxStatus::Creating && s.backend_id.is_none() && s.created_at > since;
        store::live(self.db.sql(), owner_id).is_ok_and(|rows| rows.iter().any(asked))
    }

    /// One look at every sandbox of the owner: how many aren't deleted yet. It ends between two
    /// looks once `guard` says the owner is being handed off: the next holder starts a round of
    /// its own, and a whole round (a backend that's slow or refuses) can outlast the handoff,
    /// which undoes a deploy. One look can be as slow: it's left where it is when the handoff has waited for a while
    /// ([`roll_cluster::Cluster::while_guarded_briefly`]), before the next holder begins, so there are never two at one sandbox. That one
    /// reads what the backend has, as after a crash. Only making one goes on ([`Code::make`]).
    async fn reconcile_owner(&self, owner_id: &str, guard: Option<&Guard>) -> usize {
        let Some(backend) = self.sandboxes.backend.clone() else { return 0 };
        let mut rows = match store::live(self.db.sql(), owner_id) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(owner = %owner_id, error = %e, "reading sandboxes");
                return 1;
            }
        };
        rows.sort_by_key(|s| !matches!(s.status, SandboxStatus::Creating | SandboxStatus::Starting));
        for row in rows {
            if guard.is_some_and(|g| g.is_ending()) {
                break;
            }
            self.reconcile_locked(&*backend, &row.id, guard).await;
        }
        store::live_count(self.db.sql(), owner_id).map_or(1, |n| n.max(0) as usize)
    }

    /// Look at one sandbox now (a request's start, stop or delete): it, after.
    pub(crate) async fn reconcile_now(&self, owner_id: &str, id: &str) -> crate::Result<Option<SandboxRow>> {
        if let Some(backend) = self.sandboxes.backend.clone() {
            match self.cluster() {
                None => self.reconcile_locked(&*backend, id, None).await,
                // One that is being handed off is looked at by its next holder, for what was asked too.
                Some(c) => {
                    if let Some(g) = c.guard(&format!("{}{owner_id}", crate::cluster::AGENTS_KEY)) {
                        c.while_guarded_briefly(&g, self.reconcile_locked(&*backend, id, Some(&g))).await;
                    }
                }
            }
        }
        self.kick_sandboxes(owner_id);
        Ok(store::sandbox(self.db.sql(), id)?)
    }

    /// One look at a sandbox at a time (the reconciler's or a request's), on its latest record: a
    /// slow create holds up only its own sandbox. Its turn may be a while away: one that hasn't begun when the owner (`guard`) is
    /// handed off doesn't, as the next holder starts with a round.
    async fn reconcile_locked(&self, b: &dyn SandboxBackend, id: &str, guard: Option<&Guard>) {
        let turn = async {
            let ready = self.sandboxes.namespaces_ready.notified();
            if self.config.sandboxes.wait_for_namespaces && self.sandboxes.namespaces.get().is_none() {
                ready.await;
            }
            self.sandboxes.lock(id).lock_owned().await
        };
        let ending = async {
            match guard {
                Some(g) => g.ending().await,
                None => std::future::pending().await,
            }
        };
        let _one = tokio::select! {
            biased;
            () = ending => return,
            one = turn => one,
        };
        match store::sandbox(self.db.sql(), id) {
            Ok(Some(s)) if s.deleted_at.is_none() => self.reconcile_sandbox(b, s).await,
            Ok(_) => {}
            Err(e) => tracing::warn!(sandbox = %id, error = %e, "reading a sandbox"),
        }
    }

    async fn reconcile_sandbox(&self, b: &dyn SandboxBackend, mut s: SandboxRow) {
        // Its machine was removed (from the machines list, or `roll agent logout` inside it):
        // the sandbox goes with it.
        if s.desired != Desired::Deleted && store::machine_revoked(self.db.sql(), &s.machine_id).unwrap_or(false) {
            let hub = self.agents.hub(&s.owner_id);
            let _order = hub.order.lock().await;
            match store::set_desired(self.db.sql(), &s.owner_id, &s.id, Desired::Deleted) {
                Ok(Some((row, _))) => s = row,
                Ok(None) => return,
                Err(e) => return tracing::warn!(sandbox = %s.id, error = %e, "deleting a sandbox whose machine is gone"),
            }
        }
        // Made on a backend this server no longer runs (another `ROLL_SANDBOX_BACKEND` before):
        // nothing here reaches what it made, so it's failed, and deleting it forgets it. The
        // operator deletes what's left there; its id is in the log.
        let elsewhere = s.backend != b.name();
        if s.desired == Desired::Deleted {
            return self.delete_sandbox(b, &s, elsewhere).await;
        }
        if elsewhere {
            let detail = format!("made on {} ({}), and this server runs {}", s.backend, s.backend_id.as_deref().unwrap_or("-"), b.name());
            return self.note(&s, SandboxStatus::Failed, Some(Fault { message: super::FAILED.into(), limit: None, detail: Some(detail) }), None, false).await;
        }
        // The account it bills now (roll's machines): its project's namespace, else its owner's.
        let account = if b.bills_accounts() {
            match self.sandbox_account(&s.owner_id, s.project.as_deref()) {
                Ok(a) => Some(a),
                Err(e) => return self.note(&s, s.status, Some(format!("reading whose account it bills: {e}").into()), None, false).await,
            }
        } else {
            None
        };
        let backend_id = match &s.backend_id {
            Some(id) => id.clone(),
            None => match self.create_sandbox(b, &s, account.as_deref()).await {
                Some((id, made_in)) => {
                    s.account = made_in.or(s.account);
                    id
                }
                None => return,
            },
        };
        let Seen { state, image, disk } = match b.inspect(&backend_id).await {
            Ok(seen) => seen,
            Err(e) => return self.note(&s, s.status, Some(Fault::from(e).on(account.as_deref())), None, false).await,
        };
        if let Some(image) = image {
            s.observe_image(image);
        }
        if let Some(disk) = disk {
            s.size.disk_gb = disk.gb;
            s.disk_max_gb = Some(self.within_plan(&s, disk).max_gb);
        }
        // Only a confirmed cold start is safe. The public status combines sleep and stop,
        // and a busy machine may still show its previous status. One whose daemon never said hello
        // has no memory worth keeping: an image that can't start there is left for the current one
        // (machines shows a machine that exited and gave its host up as asleep).
        let cold = state == BackendState::Stopped || (state == BackendState::Sleeping && self.never_connected(&s.machine_id));
        let waiting = matches!(state, BackendState::Waiting { .. });
        let (mut status, mut error) = observed(&s, state);
        // Its project moved into another namespace (or it's from before accounts): its machine
        // moves to the account that pays now, before it's started there.
        let moved = match &account {
            Some(a) => self.keep_account(b, &s, &backend_id, a).await,
            None => None,
        };
        // A running sandbox whose machine has been idle for a window goes to sleep (not in the
        // look that finds it just come up: its window starts then).
        if s.desired == Desired::Running && s.status == SandboxStatus::Running && status == SandboxStatus::Running && self.goes_to_sleep(&s).await {
            s.desired = Desired::Asleep;
        }
        // Make it what the owner asked for: an always-on sandbox that stopped (a crash, a host
        // move) starts again; a stopped one stops, and an idle one goes to sleep (a stop, or what
        // the backend has that wakes faster).
        let acted = match (s.desired, status) {
            // A 429 held its start back: it keeps what it said until its Retry-After passes.
            (Desired::Running, SandboxStatus::Stopped) if self.held_back(&s.id) => {
                error = s.error.clone().map(|message| Fault { message, limit: s.plan_limit.clone(), detail: None });
                None
            }
            // Asked before, and no server had room: asked again until one does.
            (Desired::Running, SandboxStatus::Starting) if waiting && !self.held_back(&s.id) => Some(self.start_sandbox(b, &mut s, &backend_id, cold).await),
            (Desired::Running, SandboxStatus::Stopped) => Some(self.start_sandbox(b, &mut s, &backend_id, cold).await),
            (desired, SandboxStatus::Running | SandboxStatus::Creating | SandboxStatus::Starting) if desired.is_stopped() => {
                // The daemon on that link is on its way down: a wake waits for the next one.
                self.sandboxes.stopped_links.lock().insert(s.machine_id.clone(), self.agents.link_conn(&s.machine_id));
                Some(if desired == Desired::Asleep {
                    // Get the reconnect into the checkpoint. Older images otherwise wait for
                    // 60 s of silence on a socket whose peer disappeared while they slept.
                    if b.name() == "machines" {
                        self.agents.reconnect(&s.machine_id);
                    }
                    b.sleep(&backend_id).await
                } else {
                    b.stop(&backend_id).await
                })
            }
            _ => None,
        };
        match acted {
            Some(Ok(())) => match b.inspect(&backend_id).await {
                Ok(Seen { state, image, .. }) => {
                    if let Some(image) = image {
                        s.observe_image(image);
                    }
                    (status, error) = observed(&s, state);
                }
                Err(e) => error = Some(Fault::from(e).on(account.as_deref())),
            },
            Some(Err(e)) => {
                let fault = Fault::from(e).on(account.as_deref());
                if let Some(l) = &fault.limit {
                    self.hold_back(&s.id, l);
                }
                error = Some(fault);
            }
            None => {}
        }
        self.note(&s, status, error.or(moved), None, false).await;
        if s.desired == Desired::Asleep && status == SandboxStatus::Stopped {
            self.update_asleep(b, &mut s, &backend_id).await;
        }
    }

    /// Move an asleep sandbox to the current image when it runs its owner's model gateway, or when
    /// it's a bot's own with a daemon from before `bot.no_memory`. A wake resumes the old process
    /// from saved memory, so without this neither would ever take a newer roll. It isn't woken: the
    /// next request boots the new image. Not while its saved memory holds someone's work, nor again
    /// to an image that failed to load there (Update retries, or the next image). Runs under the
    /// sandbox's lock, so a wake comes before or after it.
    async fn update_asleep(&self, b: &dyn SandboxBackend, s: &mut SandboxRow, backend_id: &str) {
        if !s.update_available(b) || s.image_target.as_deref() == b.image().as_deref() {
            return;
        }
        let db = self.db.sql();
        let gateway = match crate::agents::gateway::plan(db, &s.owner_id) {
            Ok(p) => p.is_some_and(|p| p.host.0 == s.machine_id),
            Err(e) => return tracing::warn!(sandbox = %s.id, error = %e, "reading whether a sandbox runs the gateway"),
        };
        let (bot, older) = match self.bots_home(s) {
            Ok(found) => found,
            Err(e) => return tracing::warn!(sandbox = %s.id, error = %e, "reading whether a sandbox is a bot's own"),
        };
        if !gateway && !older {
            return;
        }
        if crate::agents::store::machine_memory_matters(db, &s.machine_id).unwrap_or(true) {
            return;
        }
        match b.update_image(backend_id, &s.spec(), false).await {
            Ok(image) => {
                tracing::info!(sandbox = %s.id, image = %image.name, gateway, bot = bot.as_ref().map(|b| b.id.as_str()), "updating an asleep sandbox");
                let detail = serde_json::json!({ "sandbox": s.id, "image": image.name, "for": BOTS_NEED });
                if let Err(e) = self.save_sandbox_image(s, image).await {
                    tracing::warn!(sandbox = %s.id, error = %e, "recording an asleep sandbox's update");
                }
                if let Some(bot) = bot
                    && let Err(e) = db.write(|c| crate::bots::audit(c, &bot.owner_id, Some(&bot.id), "roll", "sandbox.updated", &detail))
                {
                    tracing::warn!(error = %e, "auditing a bot's sandbox update");
                }
            }
            // Its memory may still be being saved: the next look tries again.
            Err(e) => tracing::info!(sandbox = %s.id, error = %e, "an asleep sandbox couldn't update yet"),
        }
    }

    /// The bot whose own sandbox `s` is, and whether it's to move: its daemon runs bots' sessions
    /// without something they count on (its last hello doesn't name [`BOTS_NEED`]) and no newer image
    /// waits there already.
    fn bots_home(&self, s: &SandboxRow) -> code_sql::Result<(Option<crate::bots::BotRow>, bool)> {
        let Some(m) = crate::agents::store::machine(self.db.sql(), &s.machine_id)? else { return Ok((None, false)) };
        let bot = crate::bots::whose_sandbox(self, &s.id, &m)?;
        let older = bot.is_some() && !s.image_pending() && m.info.as_ref().is_some_and(|i| !BOTS_NEED.iter().all(|f| i.has(f)));
        Ok((bot, older))
    }

    /// Whether a machine's daemon has never said hello (unknown is `false`).
    fn never_connected(&self, machine: &str) -> bool {
        matches!(crate::agents::store::machine(self.db.sql(), machine), Ok(Some(m)) if m.info.is_none())
    }

    /// Its machine is in `account` (where it's made on roll's machines): moved there (once roll
    /// billing has the account) when it's in another, or in one roll didn't record. What went
    /// wrong, if anything; tried again at the next look.
    async fn keep_account(&self, b: &dyn SandboxBackend, s: &SandboxRow, backend_id: &str, account: &str) -> Option<Fault> {
        if s.account.as_deref() == Some(account) {
            return None;
        }
        if let Err(e) = self.ensure_account(account).await {
            return Some(e.into());
        }
        if let Err(e) = b.move_account(backend_id, account).await {
            tracing::warn!(sandbox = %s.id, account, error = %e, "moving a sandbox's machine to the account that pays for it");
            return Some(Fault::from(e).on(Some(account)));
        }
        tracing::info!(sandbox = %s.id, from = s.account.as_deref().unwrap_or("-"), to = account, "moved a sandbox's machine to the account that pays for it");
        if let Err(e) = store::set_account(self.db.sql(), &s.id, account) {
            tracing::warn!(sandbox = %s.id, error = %e, "recording a sandbox's account");
        }
        None
    }

    /// Have the backend create it (or adopt the one a create whose answer was lost left): its id,
    /// and the account it was made in (roll's machines; `None` when it was adopted).
    async fn create_sandbox(&self, b: &dyn SandboxBackend, s: &SandboxRow, account: Option<&str>) -> Option<(String, Option<String>)> {
        // A failed create isn't tried again: the owner deletes it and makes another.
        if s.status == SandboxStatus::Failed {
            return None;
        }
        match b.find(&s.id).await {
            Ok(Some(id)) => {
                self.note(s, SandboxStatus::Creating, None, Some(&id), true).await;
                return Some((id, None));
            }
            Ok(None) => {}
            Err(e) => {
                self.note(s, s.status, Some(e.into()), None, false).await;
                return None;
            }
        }
        let timeout = self.config.sandboxes.create_timeout;
        if code_sql::now_ms() - s.created_at > timeout.as_millis() as i64 {
            let mut why = format!("It wasn't created within {} minutes", timeout.as_secs() / 60);
            if s.error.as_deref() == Some(super::NO_ROOM) {
                why = format!("{why}: every server was full. Delete it and make another");
            }
            // Held back by a plan limit all along: it says which.
            if let Some(l) = &s.plan_limit {
                why = format!("{why}: {} ({}); change the plan, then make it again", l.what(), l.limit.as_deref().unwrap_or(&l.code));
            }
            self.note(s, SandboxStatus::Failed, Some(Fault { message: why, limit: s.plan_limit.clone(), detail: None }), None, true).await;
            return None;
        }
        // A 429 held it back: it keeps what it said until its Retry-After passes.
        if self.held_back(&s.id) {
            return None;
        }
        let mut spec = match self.sandbox_spec(s) {
            Ok(spec) => spec,
            Err(why) => {
                self.note(s, SandboxStatus::Failed, Some(why.into()), None, true).await;
                return None;
            }
        };
        // The copied values aren't sealed (one sealed before they stopped being is left out too):
        // they're read now, as their copier may.
        if let Some(from) = &s.secrets_from {
            spec.env.retain(|k, _| !from.keys.contains(k));
        }
        let mut unresolved = None;
        match self.copied(s).await {
            Copied::Keep => {}
            Copied::Fresh(change, why) => {
                change.apply(&mut spec.env);
                unresolved = Some(why);
            }
            Copied::Unsure(why) => {
                self.note(s, SandboxStatus::Creating, Some(why.into()), None, false).await;
                return None;
            }
            Copied::TakeOut(why, Some(_)) => self.secrets_taken_out(s, &why),
            Copied::TakeOut(why, None) => {
                self.note(s, SandboxStatus::Failed, Some(why.into()), None, true).await;
                return None;
            }
        }
        // Never a name that makes programs load code (sealed before roll refused them).
        spec.env.retain(|k, _| !agent_proto::sandbox_env_injects(k));
        // A copy doesn't take over a copied value it may not have.
        spec.unset = s.secrets_from.iter().flat_map(|f| f.keys.iter()).filter(|k| !spec.env.contains_key(*k)).cloned().collect();
        // Roll's machines: the account's spend cap isn't reached, and roll billing has the account
        // (its quotas at machines) before its first machine is made there.
        if let Some(account) = account {
            match self.spend_capped(account) {
                Ok(None) => {}
                Ok(Some(limit)) => {
                    self.note(s, SandboxStatus::Failed, Some(limit.into()), None, true).await;
                    return None;
                }
                Err(why) => {
                    self.note(s, SandboxStatus::Creating, Some(why.into()), None, false).await;
                    return None;
                }
            }
            if let Err(why) = self.ensure_account(account).await {
                self.note(s, SandboxStatus::Creating, Some(why.into()), None, false).await;
                return None;
            }
            spec.account = account.to_string();
        }
        if let Some(source) = &s.copy_of {
            match store::sandbox(self.db.sql(), source).map(|s| s.filter(|s| s.deleted_at.is_none()).and_then(|s| s.backend_id)) {
                Ok(Some(id)) => spec.copy_of = Some(id),
                Ok(None) => {
                    self.note(s, SandboxStatus::Failed, Some("The sandbox it's a copy of is gone.".to_string().into()), None, true).await;
                    return None;
                }
                Err(e) => {
                    self.note(s, SandboxStatus::Creating, Some(format!("reading the sandbox it's a copy of: {e}").into()), None, false).await;
                    return None;
                }
            }
        }
        // A copy is made in the account of the sandbox it's of; the look moves it to its own.
        let account = account.filter(|_| spec.copy_of.is_none());
        if let Some(why) = unresolved {
            self.secrets_unset(s, why.as_deref());
        }
        let made = match self.make(spec).await {
            Ok(Some(id)) => Ok(id),
            // The holder before this one asked already: found once it's there.
            Ok(None) => return None,
            Err(e) => Err(e),
        };
        match made {
            Ok(id) => {
                tracing::info!(sandbox = %s.id, backend = %s.backend, id = %id, account = account.unwrap_or("-"), "created a sandbox");
                if let Some(account) = account
                    && let Err(e) = store::set_account(self.db.sql(), &s.id, account)
                {
                    tracing::warn!(sandbox = %s.id, error = %e, "recording a sandbox's account");
                }
                self.note(s, SandboxStatus::Creating, None, Some(&id), true).await;
                Some((id, account.map(str::to_string)))
            }
            Err(e) => {
                let transient = e.transient();
                let fault = Fault::from(e).on(account);
                if let Some(l) = &fault.limit {
                    self.hold_back(&s.id, l);
                }
                if transient {
                    self.note(s, SandboxStatus::Creating, Some(fault), None, false).await;
                } else {
                    tracing::warn!(sandbox = %s.id, error = fault.detail.as_deref().unwrap_or(&fault.message), "creating a sandbox");
                    self.note(s, SandboxStatus::Failed, Some(fault), None, true).await;
                }
                None
            }
        }
    }

    /// Have the backend make it: its id. That goes on to its end whatever becomes of the look that asked (its owner's agents may move
    /// meanwhile), and the record has the id then. `None`: somebody else asked, and the backend may be at it. A process that ends leaves
    /// it for at most [`MAKING`], after which it's found, or made again.
    async fn make(&self, spec: SandboxSpec) -> Result<Option<String>, BackendError> {
        let Some(b) = self.sandboxes.backend.clone() else { return Ok(None) };
        let db = self.db.sql().clone();
        let until = |db: &code_sql::Db| db.now_ms().map(|now| (now, now + MAKING.as_millis() as i64));
        let unread = |e: code_sql::Error| BackendError::Transient(format!("the sandbox's record: {e}"));
        let (now, by) = until(&db).map_err(unread)?;
        if !store::make(&db, &spec.id, now, by).map_err(unread)? {
            return Ok(None);
        }
        let stay = self.cluster().map(|c| c.stay());
        let job = tokio::spawn(async move {
            let _stay = stay;
            let made = {
                let mut make = std::pin::pin!(b.create_missing(&spec));
                loop {
                    tokio::select! {
                        biased;
                        made = &mut make => break made,
                        () = tokio::time::sleep(MAKING / 3) => {
                            if let Err(e) = until(&db).and_then(|(_, by)| store::making(&db, &spec.id, by)) {
                                tracing::warn!(sandbox = %spec.id, error = %e, "recording that a sandbox is being made");
                            }
                        }
                    }
                }
            };
            if let Err(e) = store::made(&db, &spec.id, made.as_ref().ok().map(String::as_str)) {
                tracing::warn!(sandbox = %spec.id, error = %e, "recording that a sandbox was made");
            }
            made
        });
        job.await.map_err(|e| BackendError::Transient(format!("making it stopped: {e}")))?.map(Some)
    }

    /// What the values copied into `s` from roll secrets are now: read again as their copier may
    /// now (removed from the project, demoted, a token revoked: taken out). For a sandbox made
    /// before their source was kept, only whether the copier still may act at all.
    async fn copied(&self, s: &SandboxRow) -> Copied {
        let Some(by) = s.secrets_by.as_deref().filter(|_| s.secrets_dropped.is_none()) else { return Copied::Keep };
        let Some(secrets) = self.secret_env.get() else { return Copied::Unsure("roll secrets isn't on this server yet".into()) };
        let refused = |e: anyhow::Error| match e.downcast::<crate::Refused>() {
            Ok(r) => Ok(format!("its copied secrets were taken out: {r}")),
            Err(e) => Err(format!("roll secrets didn't say whether its copied secrets may stay: {e:#}")),
        };
        let Some(from) = &s.secrets_from else {
            return match secrets.still_reveals(by, None).await {
                Ok(()) => Copied::Keep,
                Err(e) => refused(e).map_or_else(Copied::Unsure, |why| Copied::TakeOut(why, None)),
            };
        };
        match secrets.reveal_as(by, &from.project, &from.environment, &format!("sandbox:{}", s.id)).await {
            Ok(read) => {
                let (change, unresolved) = fresh(&from.keys, read);
                Copied::Fresh(change, unresolved)
            }
            Err(e) => refused(e).map_or_else(Copied::Unsure, |why| Copied::TakeOut(why, Some(EnvChange { set: BTreeMap::new(), unset: from.keys.clone() }))),
        }
    }

    pub(super) async fn save_sandbox_image(&self, s: &mut SandboxRow, image: super::BackendImage) -> crate::Result<()> {
        s.observe_image(image);
        let hub = self.agents.hub(&s.owner_id);
        let _order = hub.order.lock().await;
        if let Some(m) = store::set_image(self.db.sql(), s)? {
            self.publish_machine(&m);
        }
        Ok(())
    }

    /// Start it with its copied secrets as their copier reads them now, or without them once they
    /// may no longer reveal them. A sandbox whose backend can't change what it made starts as it
    /// was made while its copier may, and isn't started once they may not; nor is one that doesn't
    /// say which variables they are (made before that was kept).
    async fn start_sandbox(&self, b: &dyn SandboxBackend, s: &mut SandboxRow, backend_id: &str, cold: bool) -> Result<(), BackendError> {
        let updated = cold && s.update_available(b);
        if updated {
            let image = b.update_image(backend_id, &s.spec(), false).await?;
            self.save_sandbox_image(s, image).await.map_err(|e| BackendError::Transient(e.to_string()))?;
        }
        // A new image, or a sandbox whose backend may still hold names that make programs load
        // code (an older roll let them in): it starts without them (`EnvChange::scrub`), and is
        // marked clean only once a start took them out.
        let scrub = updated || s.env_scrub;
        let (mut change, why, unresolved) = match self.copied(s).await {
            Copied::Keep if !scrub => return b.start(backend_id).await,
            Copied::Keep => (EnvChange::default(), None, s.secrets_unset.clone()),
            Copied::Unsure(why) => return Err(BackendError::Ours(why)),
            Copied::Fresh(change, unresolved) => (change, None, unresolved),
            Copied::TakeOut(why, Some(change)) => (change, Some(why), None),
            Copied::TakeOut(why, None) => {
                return Err(BackendError::Ours(format!("{why}; it was made before roll kept which variables they are, so it isn't started: delete it and make another")));
            }
        };
        if scrub {
            change.scrub();
        }
        let spec = s.spec();
        if b.start_with(backend_id, &spec, &change).await? {
            if s.env_scrub {
                store::env_scrubbed(self.db.sql(), &s.id).map_err(|e| BackendError::Transient(e.to_string()))?;
                s.env_scrub = false;
            }
            match why {
                Some(why) => self.secrets_taken_out(s, &why),
                None => self.secrets_unset(s, unresolved.as_deref()),
            }
            return Ok(());
        }
        match why {
            None => b.start(backend_id).await,
            Some(why) => Err(BackendError::Ours(format!("{why}; they can't be taken out of this sandbox, so it isn't started: delete it and make another"))),
        }
    }

    /// Record that the sandbox's copied secrets were taken out, and why (no value in it).
    fn secrets_taken_out(&self, s: &SandboxRow, why: &str) {
        tracing::info!(sandbox = %s.id, by = s.secrets_by.as_deref().unwrap_or_default(), "{why}");
        if let Err(e) = store::secrets_dropped(self.db.sql(), &s.id, why) {
            tracing::warn!(sandbox = %s.id, error = %e, "recording that a sandbox's copied secrets were taken out");
        }
    }

    /// Record which copied variables it started without because they didn't resolve, and why (no
    /// value in it); `None` once they all do.
    fn secrets_unset(&self, s: &SandboxRow, why: Option<&str>) {
        if s.secrets_unset.as_deref() == why {
            return;
        }
        if let Some(why) = why {
            tracing::info!(sandbox = %s.id, "{why}");
        }
        if let Err(e) = store::secrets_unset(self.db.sql(), &s.id, why) {
            tracing::warn!(sandbox = %s.id, error = %e, "recording a sandbox's copied variables that don't resolve");
        }
    }

    /// What the backend gets: the env sealed at create (the machine token and the owner's; the
    /// copied values are read when it's made).
    fn sandbox_spec(&self, s: &SandboxRow) -> Result<SandboxSpec, String> {
        let sealer = self.ai.sealer.as_ref().ok_or("ROLL_SECRET_KEY isn't set on the server any more")?;
        let sealed = s.sealed.as_deref().ok_or("its secrets are gone")?;
        let text = sealer.open(&seal_scope(&s.id), sealed).map_err(|e| e.to_string())?;
        let env: BTreeMap<String, String> = serde_json::from_str(&text).map_err(|_| "its secrets can't be read".to_string())?;
        Ok(SandboxSpec { id: s.id.clone(), name: s.name.clone(), size: s.size.clone(), env, account: String::new(), copy_of: None, unset: Vec::new() })
    }

    async fn delete_sandbox(&self, b: &dyn SandboxBackend, s: &SandboxRow, elsewhere: bool) {
        if elsewhere {
            tracing::warn!(sandbox = %s.id, backend = %s.backend, id = s.backend_id.as_deref().unwrap_or("-"), "forgetting a sandbox made on a backend this server no longer runs: delete it there");
        }
        let id = match &s.backend_id {
            _ if elsewhere => None,
            Some(id) => Some(id.clone()),
            None => {
                // Asked first: what was made by then is found.
                let being_made = store::being_made(self.db.sql(), &s.id).unwrap_or(true);
                match b.find(&s.id).await {
                    // It may be there in a moment, and would stay.
                    Ok(None) if being_made => return self.note(s, SandboxStatus::Deleting, None, None, false).await,
                    Ok(found) => found,
                    Err(e) => return self.note(s, SandboxStatus::Deleting, Some(e.into()), None, false).await,
                }
            }
        };
        if let Some(id) = id
            && let Err(e) = b.delete(&id).await
        {
            return self.note(s, SandboxStatus::Deleting, Some(e.into()), None, false).await;
        }
        let hub = self.agents.hub(&s.owner_id);
        let _order = hub.order.lock().await;
        match store::deleted(self.db.sql(), &s.id, self.sandboxes.rates(&s.size), code_sql::now_ms()) {
            Ok(Some(cursor)) => {
                self.agents.kick(&s.machine_id);
                let _ = hub.events.send(Arc::new(StreamEvent::MachineRemoved { cursor, machine: MachineId(s.machine_id.clone()) }));
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(sandbox = %s.id, error = %e, "recording a deleted sandbox"),
        }
        tracing::info!(sandbox = %s.id, backend = %s.backend, "deleted a sandbox");
    }

    /// Record a look (and meter, at the rates of the look before), publishing the machine if what
    /// it shows changed. A plan limit is the account's it's in, unless it says another.
    async fn note(&self, s: &SandboxRow, status: SandboxStatus, error: Option<Fault>, backend_id: Option<&str>, unseal: bool) {
        let hub = self.agents.hub(&s.owner_id);
        let _order = hub.order.lock().await;
        let error = error.map(|f| f.on(s.account.as_deref()));
        // The backend's own words are the operator's: logged once as the owner's error changes to
        // the plain one they stand behind.
        if let Some(f) = &error
            && let Some(detail) = &f.detail
            && s.error.as_deref() != Some(f.message.as_str())
        {
            tracing::warn!(sandbox = %s.id, backend = %s.backend, error = %detail, shown = %f.message, "a sandbox's backend failed it");
        }
        let o = Observed {
            status,
            error: error.as_ref().map(|f| f.message.as_str()),
            plan_limit: error.as_ref().and_then(|f| f.limit.as_ref()),
            backend_id,
            image: s.image.as_deref(),
            image_target: s.image_target.as_deref(),
            disk_gb: s.size.disk_gb,
            disk_max_gb: s.disk_max_gb,
            unseal,
        };
        match store::observe(self.db.sql(), &s.id, &o, self.sandboxes.rates(&s.size), code_sql::now_ms()) {
            Ok(Some((_, Some(m)))) => self.publish_machine(&m),
            Ok(_) => {}
            Err(e) => tracing::warn!(sandbox = %s.id, error = %e, "recording a sandbox's state"),
        }
    }
}
