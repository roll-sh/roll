//! What GitHub has for roll's machines: a runner scale set per organisation and size, each
//! listened to on the node that holds the organisation's lease. A listener learns how many
//! jobs there are and which started and ended; [`grow`] has a machine for each.
//!
//! Losing the lease, or a node, loses nothing: GitHub keeps the messages and the count, and the next
//! node's listener is told both.

use super::store::{self, On};
use super::{Actions, SIZES};
use crate::Code;
use crate::ci_runners::share::{self, Asks, Turn};
use async_trait::async_trait;
use gh_scaleset::{Client, ConfigUrl, Handler, JobCompleted, JobStarted, Listener, RegistrationBucket, ScaleSetSpec, Secret, Statistics};
use reqwest::StatusCode;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// GitHub's own group every repository of the organisation is in, unless its admins changed it.
const DEFAULT_GROUP: i64 = 1;
/// Jobs of one size and organisation at once, whatever its plan says.
const MOST: u32 = 5_000;
/// Machines asked for in one go: the next look asks for more.
const AT_ONCE: u32 = 64;
/// The same while roll's machines are full.
const AT_ONCE_FULL: u32 = 4;
/// How often they're looked for when GitHub says nothing new.
const LOOK: Duration = Duration::from_secs(10);
/// A set GitHub refused is tried again after this.
const AGAIN: Duration = Duration::from_secs(60);

/// An organisation listened to here.
pub struct Listening {
    pub(super) installation: u64,
    pub(super) owner_id: String,
    pub(super) client: Arc<Client>,
    /// GitHub holds registrations back now: a machine is only made once its runner is registered.
    pub(super) slow: AtomicBool,
    stop: CancellationToken,
}

/// One size of it.
pub struct Set {
    pub(super) org: Arc<Listening>,
    pub(super) label: &'static str,
    pub(super) vcpus: u32,
    /// GitHub's id of it.
    pub(super) id: i64,
    wanted: AtomicU32,
    pub(super) more: Notify,
    /// It stands among those who wait for room ([`share`]).
    pub(super) queued: AtomicBool,
}

impl Set {
    /// Its name there.
    pub(super) fn who(&self) -> String {
        format!("gh:{}:{}", self.org.installation, self.label)
    }
}

struct Heard {
    code: Weak<Code>,
    set: Arc<Set>,
}

#[async_trait]
impl Handler for Heard {
    async fn desired(&self, assigned: u32, _: &Statistics) -> u32 {
        let wanted = assigned.min(MOST);
        self.set.wanted.store(wanted, Ordering::Relaxed);
        self.set.more.notify_one();
        wanted
    }

    async fn started(&self, job: &JobStarted) {
        if let Some(code) = self.code.upgrade() {
            code.action_started(&self.set.org, job).await;
        }
    }

    async fn completed(&self, job: &JobCompleted) {
        // One no runner took is counted by `desired`.
        if let Some(code) = self.code.upgrade().filter(|_| !job.runner_name.is_empty()) {
            code.action_completed(self.set.org.installation, job).await;
        }
    }
}

/// An organisation's lease.
fn lease(installation: u64) -> String {
    format!("ci:actions:{installation}")
}

impl Code {
    /// GitHub Actions on this node: the image its machines boot, the organisations whose lease
    /// it holds, and (on one node of a cluster) the sweep.
    pub(crate) fn start_actions(self: &Arc<Self>) {
        let Some((a, cfg)) = self.actions() else { return };
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let (backend, tick, weak) = (a.backend.clone(), cfg.tick, Arc::downgrade(self));
        rt.spawn(crate::ci_runners::hosted::fleet::keep_image(weak.clone(), backend));
        rt.spawn(async move {
            let mut swept = None::<Instant>;
            loop {
                let Some(code) = weak.upgrade() else { return };
                if code.actions_missing().is_none() {
                    if let Err(e) = code.look_at_actions().await {
                        tracing::warn!(error = %e, "looking at GitHub Actions' organisations");
                    }
                    if swept.is_none_or(|at| at.elapsed() >= tick.max(Duration::from_secs(1)) * 12) {
                        swept = Some(Instant::now());
                        code.sweep_actions().await;
                    }
                }
                drop(code);
                tokio::time::sleep(tick).await;
            }
        });
    }

    /// Listen to the organisations that are this node's, and to no others.
    async fn look_at_actions(self: &Arc<Self>) -> crate::Result<()> {
        let Some((a, _)) = self.actions() else { return Ok(()) };
        let code = self.clone();
        // Reads, and leases: off the async threads.
        let mine: Vec<On> = tokio::task::spawn_blocking(move || Ok::<_, crate::Error>(store::all_on(code.db.sql())?.into_iter().filter(|on| code.singleton(&lease(on.installation))).collect()))
            .await
            .map_err(|e| crate::Error::Internal(e.into()))??;
        let mut gone = Vec::new();
        {
            let mut listening = a.listening.lock();
            listening.retain(|id, l| {
                let keep = mine.iter().any(|on| on.installation == *id && on.owner_id == l.owner_id && on.account.is_some() && !on.going);
                if !keep {
                    l.stop.cancel();
                }
                keep
            });
            for on in &mine {
                match &on.account {
                    Some(account) if !on.going => {
                        if !listening.contains_key(&on.installation)
                            && let Some(l) = self.listen_to(a, on, account)
                        {
                            listening.insert(on.installation, l);
                        }
                    }
                    _ => gone.push(on.clone()),
                }
            }
        }
        for on in gone {
            self.leave(a, on).await;
        }
        Ok(())
    }

    fn client_of(self: &Arc<Self>, a: &Actions, installation: u64, account: &str) -> Result<Arc<Client>, gh_scaleset::Error> {
        let Some(hub) = self.github_hub().cloned() else { return Err(gh_scaleset::Error::InstallationToken("no GitHub App".into())) };
        let url = ConfigUrl::with_api(&format!("{}/{account}", hub.config.web_base.trim_end_matches('/')), hub.config.api_base.trim_end_matches('/'))?;
        let tokens = move || {
            let hub = hub.clone();
            async move { hub.client.installation_token(installation).await.map(|t| Secret::new(t.token)).map_err(|e| -> gh_scaleset::BoxError { e.to_string().into() }) }
        };
        Ok(Arc::new(Client::new(a.transport.clone(), url, tokens, Arc::new(RegistrationBucket::default()))))
    }

    fn listen_to(self: &Arc<Self>, a: &Actions, on: &On, account: &str) -> Option<Arc<Listening>> {
        let client = match self.client_of(a, on.installation, account) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(account, error = %e, "GitHub Actions: this organisation can't be listened to");
                return None;
            }
        };
        let org = Arc::new(Listening { installation: on.installation, owner_id: on.owner_id.clone(), client, slow: AtomicBool::new(false), stop: CancellationToken::new() });
        for (label, vcpus) in SIZES {
            tokio::spawn(listen(Arc::downgrade(self), org.clone(), label, vcpus));
        }
        Some(org)
    }

    /// Take back what an organisation had: its sets at GitHub, and the machines no job took. Jobs
    /// going end where they are.
    async fn leave(self: &Arc<Self>, a: &Actions, on: On) {
        // The App is gone from an organisation whose sets GitHub then dropped itself.
        if let Some(account) = &on.account {
            let Ok(client) = self.client_of(a, on.installation, account) else { return };
            for (label, _) in SIZES {
                let deleted = async {
                    match client.scale_set(DEFAULT_GROUP, label).await? {
                        Some(s) => client.delete_scale_set(s.id).await.map(|_| ()),
                        None => Ok(()),
                    }
                };
                if let Err(e) = deleted.await {
                    // Tried again at the next look, unless it never will be better.
                    if e.is_transient() {
                        return tracing::warn!(account, label, error = %e, "GitHub Actions: taking a scale set back");
                    }
                    tracing::warn!(account, label, error = %e, "GitHub Actions: a scale set is left at GitHub");
                }
            }
        }
        for r in store::of_installation(self.db.sql(), on.installation).unwrap_or_default() {
            if r.state == store::State::Making {
                self.finish_action(&r.id, code_sql::now_ms()).await;
            }
        }
        if let Err(e) = store::gone(self.db.sql(), on.installation) {
            tracing::warn!(installation = on.installation, error = %e, "GitHub Actions: forgetting an organisation");
        }
    }
}

/// One set, for as long as its organisation is this node's.
async fn listen(code: Weak<Code>, org: Arc<Listening>, label: &'static str, vcpus: u32) {
    let me = format!("roll-{}", crate::new_id("lst"));
    while !org.stop.is_cancelled() {
        let ended = async {
            let spec = ScaleSetSpec { name: label.into(), runner_group_id: Some(DEFAULT_GROUP), labels: vec![label.into()], disable_update: true };
            let id = match org.client.scale_set(DEFAULT_GROUP, label).await? {
                Some(s) => s.id,
                None => org.client.create_scale_set(&spec).await?.id,
            };
            say(&code, &org, None).await;
            let set = Arc::new(Set { org: org.clone(), label, vcpus, id, wanted: AtomicU32::new(0), more: Notify::new(), queued: AtomicBool::new(false) });
            let stop = org.stop.child_token();
            let growing = tokio::spawn(grow(code.clone(), set.clone(), stop.clone()));
            let listener = Listener::new(org.client.clone(), id, me.as_str(), MOST);
            let ended = listener.run(&Heard { code: code.clone(), set }, &org.stop).await;
            stop.cancel();
            let _ = growing.await;
            ended
        };
        match ended.await {
            Ok(()) => return,
            Err(e) => {
                tracing::warn!(installation = org.installation, label, error = %e, "GitHub Actions: a scale set isn't listened to");
                say(&code, &org, Some(words(&e))).await;
            }
        }
        if org.stop.run_until_cancelled(tokio::time::sleep(AGAIN)).await.is_none() {
            return;
        }
    }
}

/// What the owner reads about it, kept while it lasts.
async fn say(code: &Weak<Code>, org: &Listening, what: Option<String>) {
    let (Some(code), id) = (code.upgrade(), org.installation) else { return };
    let _ = tokio::task::spawn_blocking(move || store::problem(code.db.sql(), id, what.as_deref())).await;
}

fn words(e: &gh_scaleset::Error) -> String {
    match e.status() {
        Some(StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) => {
            "GitHub doesn't let roll add runners here. An owner of the organisation has to accept the \"Self-hosted runners\" permission of roll's GitHub App.".into()
        }
        Some(StatusCode::CONFLICT) => "Something else is using this organisation's runners named roll.".into(),
        _ => format!("GitHub refused: {e}"),
    }
}

/// Have a machine for each job GitHub has for `set`.
async fn grow(code: Weak<Code>, set: Arc<Set>, stop: CancellationToken) {
    let mut after = LOOK;
    loop {
        let look = async {
            tokio::select! {
                _ = set.more.notified() => {}
                _ = tokio::time::sleep(after) => {}
            }
        };
        if stop.run_until_cancelled(look).await.is_none() {
            return;
        }
        let Some(me) = code.upgrade() else { return };
        after = LOOK;
        let wanted = set.wanted.load(Ordering::Relaxed);
        if wanted == 0 && !set.queued.load(Ordering::Relaxed) {
            continue;
        }
        let (c, s) = (me.clone(), set.clone());
        let rows = tokio::task::spawn_blocking(move || c.machines_for(&s, wanted)).await;
        let rows = match rows {
            Ok(Ok((rows, next))) => {
                after = next;
                rows
            }
            Ok(Err(e)) => {
                tracing::warn!(installation = set.org.installation, label = set.label, error = %e, "GitHub Actions: looking for machines");
                continue;
            }
            Err(_) => continue,
        };
        // Counted from the row on, so nobody waits for one to be up.
        for (id, token) in rows {
            tokio::spawn(me.clone().make_action_machine(set.clone(), id, token));
        }
    }
}

/// A machine's row and its token, which one that was booted already doesn't have.
type NewMachine = (String, Option<String>);

impl Code {
    /// Rows for the machines `set` lacks: as many as its plan has room for and, while roll's
    /// machines are full, as it's its account's turn for. The other jobs wait at GitHub, and are looked
    /// at again after the time given.
    fn machines_for(&self, set: &Set, wanted: u32) -> crate::Result<(Vec<NewMachine>, Duration)> {
        let db = self.db.sql();
        let have = store::count(db, set.org.installation, set.label)?;
        let mut rows = Vec::new();
        if have >= wanted || self.ci_refused(&set.org.owner_id).is_some() {
            // Nothing it waits for any more: the next in turn goes. One still being made may be
            // refused, and keeps its place until then.
            let had = wanted == 0 || !set.queued.load(Ordering::Relaxed) || !store::any_making(db, set.org.installation, set.label)?;
            if had && set.queued.swap(false, Ordering::Relaxed) {
                share::done(db, &set.who())?;
            }
            return Ok((rows, LOOK));
        }
        let limit = self.ci_vcpu_limit(&set.org.owner_id);
        let account = self.sandbox_account(&set.org.owner_id, None).map_err(crate::Error::Unavailable)?;
        let (short, who) = (wanted - have, set.who());
        let full = share::full(db)?;
        if full {
            set.queued.store(true, Ordering::Relaxed);
        }
        let most = if full { AT_ONCE_FULL } else { AT_ONCE };
        for n in 0..short.min(most) {
            let (row, token) = super::machines::new_row(set.org.installation, &set.org.owner_id, &account, set.label, set.vcpus, store::State::Making);
            let asks = Asks { who: &who, account: &account, vcpus: set.vcpus, needs: (short - n).saturating_mul(set.vcpus), limit };
            match store::insert(db, &row, &asks)? {
                Ok((id, true)) => rows.push((id, None)),
                Ok((id, false)) => rows.push((id, Some(token))),
                Err(Turn::Wait(after)) => {
                    set.queued.store(true, Ordering::Relaxed);
                    return Ok((rows, after));
                }
                Err(_) => return Ok((rows, LOOK)),
            }
        }
        // More of them at the next look.
        Ok((rows, if short > most { Duration::from_millis(if full { 500 } else { 10 }) } else { LOOK }))
    }

    /// How many sets are listened to here, for tests.
    #[doc(hidden)]
    pub fn actions_listening(&self) -> usize {
        self.actions().map_or(0, |(a, _)| a.listening.lock().len())
    }
}
