//! The machines a repo has, kept to what its jobs need. One task a repo, on the node that owns
//! it, for as long as the repo has jobs waiting or machines up; asleep machines need nobody.
//!
//! Every change of a machine's state is written before it's acted on, so a node that dies in
//! between leaves a row its successor (or [`Code::sweep_ci_machines`]) goes on from: nothing is made
//! that no row stands for.

use super::store::{self, Machine, State};
use super::{Down, GB_PER_VCPU, HostedConfig, JobEvent, Live, Pool};
use crate::agents::sandbox::{BackendError, BackendState, ROLL_ACCOUNT, SandboxBackend, SandboxSpec, Size, Tier};
use crate::ci_runners::share::{self, Asks, Held, Turn};
use crate::{Code, hash_token};
use agent_proto::ci::LinkFrame;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const LOOK_EVERY: Duration = Duration::from_secs(1);
/// Machines one look makes or wakes at most: the service takes so many calls a second.
const GROW: usize = 8;
/// The same while roll's machines are full.
const GROW_FULL: usize = 4;
/// How long one with nothing to do stays up then, at most.
const IDLE_FULL: Duration = Duration::from_secs(2);
/// A machine's disk: images, packages and the layers of its jobs (it only holds what's written).
const DISK_GB: u32 = 100;
/// How long machines that were up may take to link to a node that just took their repo over.
const ADOPT: Duration = Duration::from_secs(60);
/// After the machines service failed to give one, how long jobs that would need another run
/// elsewhere at once.
const DOWN: Duration = Duration::from_secs(20);
/// Between two looks at one repo's machines at least: a burst of jobs is one look.
const SETTLE: Duration = Duration::from_millis(100);
/// A create whose answer was lost shows up at the service within this.
const LOST: Duration = Duration::from_secs(90);
const SWEEP: &str = "ci-machines-sweep";
const SWEEP_EVERY: Duration = Duration::from_secs(300);

/// What one look decided to do.
enum Act {
    Make(Machine, String),
    Wake(Machine),
    Sleep(Machine),
    Delete(Machine),
}

/// What an environment's waiting jobs need beyond the room there is and the machines coming.
#[derive(Clone, Copy, Default)]
struct Need {
    vcpus: f64,
    memory_mb: i64,
    /// The largest one waiting.
    vcpus_each: f64,
    memory_each: i64,
}

impl Need {
    /// The vCPUs that cover it, counting memory at [`GB_PER_VCPU`].
    fn total(&self) -> f64 {
        self.vcpus.max(self.memory_mb as f64 / f64::from(GB_PER_VCPU * 1024))
    }

    fn each(&self) -> f64 {
        self.vcpus_each.max(self.memory_each as f64 / f64::from(GB_PER_VCPU * 1024))
    }

    fn less(&mut self, vcpus: u32, memory_mb: u32) {
        self.vcpus -= f64::from(vcpus);
        self.memory_mb -= i64::from(memory_mb);
    }
}

impl Pool {
    /// Those waiting for a machine with `environment` run elsewhere.
    fn turn_away(&mut self, environment: &str) {
        let (away, stay) = std::mem::take(&mut self.wants).into_iter().partition::<Vec<_>, _>(|w| w.asks.environment == environment);
        self.wants = stay.into();
        for w in away {
            let _ = w.reply.send(None);
        }
    }

    fn needs(&self) -> HashMap<String, Need> {
        let mut all: HashMap<String, Need> = HashMap::new();
        for w in self.wants.iter().map(|w| &w.asks) {
            let n = all.entry(w.environment.clone()).or_default();
            n.vcpus += w.cpus;
            n.memory_mb += i64::from(w.memory_mb);
            n.vcpus_each = n.vcpus_each.max(w.cpus);
            n.memory_each = n.memory_each.max(i64::from(w.memory_mb));
        }
        all
    }
}

impl Live {
    fn lose(&mut self, why: &'static str) {
        for j in self.jobs.values() {
            let _ = j.events.send(JobEvent::Lost(why));
        }
    }
}

impl Code {
    /// Have a repo's machines looked at now, by the task that tends them (started here if there's
    /// none).
    pub(crate) fn tend_ci(self: &Arc<Self>, repo_id: &str) {
        if self.ci_hosted.backend.is_none() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let mut tended = self.ci_hosted.tended.lock();
        if let Some(n) = tended.get(repo_id) {
            n.notify_one();
            return;
        }
        let look = Arc::new(Notify::new());
        look.notify_one();
        tended.insert(repo_id.to_string(), look.clone());
        drop(tended);
        let (weak, repo) = (Arc::downgrade(self), repo_id.to_string());
        rt.spawn(async move {
            let since = Instant::now();
            loop {
                let _ = tokio::time::timeout(LOOK_EVERY, look.notified()).await;
                let Some(code) = weak.upgrade() else { return };
                let c = code.clone();
                let r = repo.clone();
                let acts = match tokio::task::spawn_blocking(move || c.ci_look(&r, since)).await {
                    Ok(Ok(a)) => a,
                    Ok(Err(e)) => {
                        tracing::warn!(repo = %repo, error = %e, "looking at a repo's CI machines");
                        Some(Vec::new())
                    }
                    Err(_) => Some(Vec::new()),
                };
                match acts {
                    Some(acts) => {
                        for a in acts {
                            if let Some(one) = Acting::on(&code, a.machine()) {
                                tokio::spawn(code.clone().ci_act(a, one));
                            }
                        }
                        drop(code);
                        tokio::time::sleep(SETTLE).await;
                    }
                    None => {
                        // Nothing to tend. A kick that came since the look keeps it going.
                        let mut tended = code.ci_hosted.tended.lock();
                        let idle = code.ci_hosted.pools.lock().get(&repo).is_none_or(|p| p.wants.is_empty() && p.machines.is_empty());
                        if idle {
                            tended.remove(&repo);
                            code.ci_hosted.pools.lock().remove(&repo);
                            return;
                        }
                    }
                }
            }
        });
    }

    /// One look at a repo's machines: what to do, or `None` when there's nothing to tend.
    fn ci_look(&self, repo_id: &str, since: Instant) -> crate::Result<Option<Vec<Act>>> {
        let Some(cfg) = &self.config.ci_hosted else { return Ok(None) };
        if !self.owns_repo(repo_id) {
            // Another node's now: its runs start over there, and its machines link there.
            if let Some(mut pool) = self.ci_hosted.pools.lock().remove(repo_id) {
                for live in pool.machines.values_mut() {
                    live.lose("the repo moved to another server of roll's while it ran");
                    if let Some((_, l)) = &live.link {
                        let _ = l.send(Down::Close(4410, "the repo moved to another server"));
                    }
                }
            }
            return Ok(None);
        }
        let rows = store::of_repo(self.db.sql(), repo_id)?;
        let up: i64 = rows.iter().filter(|m| m.state == State::Up).map(|m| i64::from(m.vcpus)).sum();
        let full = up > 0 && share::full(self.db.sql())?;
        // What this repo's machines give back to those who wait with less.
        let mut give = match rows.iter().find(|m| m.state == State::Up) {
            Some(m) if full => share::owed(self.db.sql(), &m.account, up)?,
            _ => 0,
        };
        let idle = if full { cfg.idle.min(IDLE_FULL) } else { cfg.idle };
        let now = code_sql::now_ms();
        let aged = |m: &Machine, than: Duration| now - m.state_at > than.as_millis() as i64;
        let mut acts = Vec::new();
        let (mut awake, mut coming) = (false, false);
        let mut asleep: Vec<&Machine> = Vec::new();
        let mut needs;
        {
            let mut pools = self.ci_hosted.pools.lock();
            let pool = pools.entry(repo_id.to_string()).or_default();
            // Machines whose row went, and links down for a whole lease: their jobs are lost.
            let lease = self.config.ci_runners.lease;
            pool.machines.retain(|id, live| {
                let why = match rows.iter().find(|m| m.id == *id) {
                    None => "its machine was let go while it ran",
                    Some(m) if m.state == State::Going => "its machine was let go while it ran",
                    Some(_) if live.link.is_none() && live.dropped.elapsed() > lease => "its machine went away while it ran",
                    Some(_) => return true,
                };
                live.lose(why);
                if let Some((_, l)) = &live.link {
                    let _ = l.send(Down::Close(4401, "this machine was let go"));
                }
                false
            });
            // Those with the least to finish, and none that hasn't run anything yet.
            let mut by_jobs: Vec<&mut Live> = pool.machines.values_mut().collect();
            by_jobs.sort_by_key(|l| (!l.yields, l.jobs.len()));
            for live in by_jobs {
                let vcpus = live.vcpus as i64;
                live.yields = give > 0 && live.ran > 0 && vcpus <= 2 * give;
                if live.yields {
                    give -= vcpus;
                }
            }
            pool.fill();
            needs = pool.needs();
            for m in &rows {
                let live = pool.machines.get_mut(&m.id);
                match (m.state, live) {
                    (State::Going, _) => acts.push(Act::Delete(m.clone())),
                    (State::Asleep, _) if aged(m, cfg.forget) => acts.push(Act::Delete(m.clone())),
                    (State::Asleep, _) if self.ci_hosted.acting.lock().contains(&m.id) => awake = true,
                    (State::Asleep, _) => asleep.push(m),
                    (State::Making, None) if aged(m, cfg.make_wait) => acts.push(Act::Delete(m.clone())),
                    (State::Waking, None) if aged(m, cfg.wake_wait) => acts.push(Act::Delete(m.clone())),
                    (State::Making | State::Waking, None) => {
                        (awake, coming) = (true, true);
                        if let Some(n) = needs.get_mut(&m.environment) {
                            n.less(m.vcpus, m.memory_mb);
                        }
                    }
                    // Up, as it was on the node that had the repo before, and it never came here.
                    (State::Up, None) if since.elapsed() > ADOPT && aged(m, cfg.wake_wait) => acts.push(Act::Delete(m.clone())),
                    (State::Up, None) => awake = true,
                    (_, Some(live)) => {
                        awake = true;
                        let old = now - m.created_at > cfg.max_age.as_millis() as i64 || m.jobs + live.ran >= cfg.max_jobs;
                        live.closing |= old;
                        let wanted = pool.wants.iter().any(|w| w.asks.environment == live.environment);
                        if live.jobs.is_empty() && live.link.is_some() && !live.resting && (old || live.yields || (!wanted && live.idle.elapsed() >= idle)) {
                            acts.push(if old { Act::Delete(m.clone()) } else { Act::Sleep(m.clone()) });
                        }
                    }
                }
            }
        }
        let tries = self.ci_grow(cfg, repo_id, &mut needs, asleep)?;
        // One asked for isn't had yet: refused, it keeps its place.
        coming |= !tries.is_empty();
        acts.extend(tries);
        // Nothing it waits for any more: the next in turn goes.
        if !coming && needs.values().all(|n| n.total() <= 1e-9) {
            let queued = self.ci_hosted.pools.lock().get_mut(repo_id).is_some_and(|p| std::mem::take(&mut p.queued));
            if queued {
                share::done(self.db.sql(), repo_id)?;
            }
        }
        if acts.is_empty() && !awake && needs.is_empty() { Ok(None) } else { Ok(Some(acts)) }
    }

    /// Wake or make what the waiting jobs need, within what the owner may have and, while roll's
    /// machines are full, when it's the owner's turn.
    fn ci_grow(&self, cfg: &HostedConfig, repo_id: &str, needs: &mut HashMap<String, Need>, mut asleep: Vec<&Machine>) -> crate::Result<Vec<Act>> {
        let mut acts = Vec::new();
        {
            let mut pools = self.ci_hosted.pools.lock();
            let Some(pool) = pools.get_mut(repo_id) else { return Ok(acts) };
            if needs.values().all(|n| n.total() <= 1e-9) {
                pool.held = None;
                return Ok(acts);
            }
            if pool.again.is_some_and(|at| Instant::now() < at) {
                return Ok(acts);
            }
        }
        let Some(repo) = self.db.repo_by_id(repo_id)? else { return Ok(acts) };
        let limit = self.ci_vcpu_limit(&repo.owner_id);
        let account = self.sandbox_account(&repo.owner_id, None).unwrap_or_else(|_| repo.owner_id.clone());
        if self.ci_hosted.down.lock().is_some_and(|until| Instant::now() < until) {
            if let Some(pool) = self.ci_hosted.pools.lock().get_mut(repo_id) {
                for environment in needs.iter().filter(|(_, n)| n.total() > 1e-9).map(|(e, _)| e) {
                    pool.turn_away(environment);
                }
            }
            return Ok(acts);
        }
        // What the plan has left, so that a full one costs a read and no write.
        let mut left = match limit {
            Some(l) => i64::from(l) - self.db.sql().read(|c| share::running(c, &account))?,
            None => i64::MAX,
        };
        let full = share::full(self.db.sql())?;
        let most = if full { GROW_FULL } else { GROW };
        let (mut held, mut again) = (None, None);
        // Newest first: the warmest.
        asleep.sort_by_key(|m| std::cmp::Reverse(m.state_at));
        'all: for (environment, need) in needs {
            while need.total() > 1e-9 && acts.len() < most {
                let each = need.each();
                let all = need.total().ceil() as u32;
                let asks = |vcpus: u32| Asks { who: repo_id, account: &account, vcpus, needs: all, limit };
                if let Some(i) = asleep.iter().position(|m| m.environment == *environment && m.account == account && f64::from(m.vcpus) + 1e-9 >= each && i64::from(m.vcpus) <= left) {
                    let m = asleep.remove(i);
                    match store::wake(self.db.sql(), m, &asks(m.vcpus))? {
                        Some(Turn::Yes) => {
                            need.less(m.vcpus, m.memory_mb);
                            left = left.saturating_sub(i64::from(m.vcpus));
                            acts.push(Act::Wake(m.clone()));
                            continue;
                        }
                        Some(Turn::Wait(after)) => {
                            (held, again) = (Some(Held::Room), Some(Instant::now() + after));
                            break 'all;
                        }
                        Some(Turn::Plan) | None => {}
                    }
                }
                // The smallest size that covers what's waiting, or the largest there is; a
                // smaller one when the plan has room for no more, and the smallest while the servers
                // are full: there's sooner room for it, and turns go round.
                let fit: Vec<u32> = cfg.sizes.iter().copied().filter(|v| f64::from(*v) + 1e-9 >= each).collect();
                let want = fit.iter().copied().find(|v| full || f64::from(*v) + 1e-9 >= need.total()).or(fit.last().copied());
                let mut made = false;
                for vcpus in fit.iter().rev().copied().filter(|v| want.is_some_and(|w| *v <= w) && i64::from(*v) <= left) {
                    let token = format!("rlcm_{}", crate::chatops::random_hex(24));
                    let now = code_sql::now_ms();
                    let m = Machine {
                        id: crate::new_id("cim"),
                        repo_id: repo_id.to_string(),
                        environment: environment.clone(),
                        owner_id: repo.owner_id.clone(),
                        account: account.clone(),
                        vcpus,
                        memory_mb: vcpus * GB_PER_VCPU * 1024,
                        token_hash: hash_token(&token),
                        backend_id: None,
                        state: State::Making,
                        state_at: now,
                        created_at: now,
                        jobs: 0,
                    };
                    match store::insert(self.db.sql(), &m, &asks(vcpus))? {
                        Turn::Yes => {
                            need.less(m.vcpus, m.memory_mb);
                            left = left.saturating_sub(i64::from(m.vcpus));
                            acts.push(Act::Make(m, token));
                            made = true;
                            break;
                        }
                        Turn::Wait(after) => {
                            (held, again) = (Some(Held::Room), Some(Instant::now() + after));
                            break 'all;
                        }
                        Turn::Plan => {}
                    }
                }
                // The plan is full: these wait for the owner's own machines to have room.
                if !made {
                    held = Some(Held::Plan);
                    break;
                }
            }
        }
        if let Some(pool) = self.ci_hosted.pools.lock().get_mut(repo_id) {
            // Trying again isn't having one: while they're full, that's why its jobs wait.
            (pool.held, pool.again) = (held.or(full.then_some(Held::Room)), again);
            pool.queued |= full || held == Some(Held::Room);
        }
        Ok(acts)
    }

    async fn ci_act(self: Arc<Self>, act: Act, one: Acting) {
        let (Some(backend), Some(cfg)) = (self.ci_hosted.backend.clone(), self.config.ci_hosted.clone()) else { return };
        let db = self.db.sql();
        let repo = act.machine().repo_id.clone();
        match act {
            Act::Make(m, token) => {
                let env = BTreeMap::from([("ROLL_API_URL".to_string(), cfg.api.clone()), ("ROLL_CI_MACHINE".into(), m.id.clone()), ("ROLL_CI_RUNNER_TOKEN".into(), token)]);
                let spec = SandboxSpec {
                    id: m.id.clone(),
                    name: m.id.clone(),
                    size: Size { name: format!("ci-{}", m.vcpus), cpu: m.vcpus, memory_gb: m.memory_mb / 1024, disk_gb: DISK_GB, tier: Tier::Vm, cost: None },
                    env,
                    // roll's own: a check's price is roll CI's, never also a machine's.
                    account: ROLL_ACCOUNT.into(),
                    copy_of: None,
                    unset: Vec::new(),
                };
                match backend.create_missing(&spec).await {
                    Ok(id) => match store::made(db, &m.id, &id) {
                        Ok(true) => self.ci_got(&repo),
                        // Let go of while it was being made.
                        _ => {
                            let _ = backend.delete(&id).await;
                        }
                    },
                    Err(e) if e.no_room() => {
                        // Refused, so nothing was made: its jobs wait for their next turn.
                        let _ = store::delete(db, &m.id);
                        self.ci_full(&repo);
                    }
                    Err(e) => {
                        self.ci_no_machine(&m, &format!("making one: {e}"));
                        // Refused: there's none. An answer that was lost may have made one.
                        if !matches!(e, BackendError::Transient(_)) {
                            let _ = store::delete(db, &m.id);
                        }
                    }
                }
            }
            Act::Wake(m) => {
                match &m.backend_id {
                    Some(id) => match backend.start(id).await {
                        Ok(()) if self.ci_woke(&*backend, id, &m, cfg.wake_wait).await => self.ci_got(&repo),
                        // Its wake would stand until there's room, whoever's turn it is by then.
                        Ok(()) => {
                            self.ci_full(&repo);
                            let to = match backend.sleep(id).await {
                                Ok(()) => State::Asleep,
                                // It may have come up this moment.
                                Err(e) => {
                                    tracing::info!(machine = %m.id, error = %e, "taking a CI machine's wake back");
                                    State::Going
                                }
                            };
                            let _ = store::turn(db, &m.id, &[State::Waking], to);
                        }
                        Err(e) if e.no_room() => {
                            let _ = store::turn(db, &m.id, &[State::Waking], State::Asleep);
                            self.ci_full(&repo);
                        }
                        Err(e) => self.ci_no_machine(&m, &format!("waking one: {e}")),
                    },
                    None => self.ci_no_machine(&m, "waking one: it was never made"),
                }
            }
            Act::Sleep(m) => {
                // It takes no job from here on: one that comes now waits for it, or for another.
                let ran = match self.ci_hosted.pools.lock().get_mut(&m.repo_id).and_then(|p| p.machines.get_mut(&m.id)) {
                    Some(l) if l.jobs.is_empty() => {
                        l.resting = true;
                        l.ran
                    }
                    _ => return,
                };
                let slept = store::sleep(db, &m.id, ran);
                {
                    let mut pools = self.ci_hosted.pools.lock();
                    let Some(pool) = pools.get_mut(&m.repo_id) else { return };
                    if !matches!(slept, Ok(true)) {
                        if let Some(l) = pool.machines.get_mut(&m.id) {
                            l.resting = false;
                        }
                        return;
                    }
                    if let Some(l) = pool.machines.remove(&m.id) {
                        l.say(LinkFrame::Rest);
                    }
                }
                if let Some(id) = &m.backend_id
                    && let Err(e) = backend.sleep(id).await
                {
                    tracing::warn!(machine = %m.id, error = %e, "putting a CI machine to sleep; deleting it");
                    let _ = store::turn(db, &m.id, &[State::Asleep], State::Going);
                    self.ci_delete(&*backend, &m).await;
                }
            }
            Act::Delete(m) => {
                if store::turn(db, &m.id, &[State::Making, State::Waking, State::Up, State::Asleep, State::Going], State::Going).unwrap_or(false) {
                    self.ci_delete(&*backend, &m).await;
                }
            }
        }
        drop(one);
        self.tend_ci(&repo);
    }

    /// Whether a machine asked to wake has room to: most are on their link within a second or two,
    /// and the service says of the others that no server could take them.
    async fn ci_woke(&self, backend: &dyn SandboxBackend, backend_id: &str, m: &Machine, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        let mut every = Duration::from_millis(250);
        while Instant::now() < until {
            tokio::time::sleep(every).await;
            if !matches!(store::get(self.db.sql(), &m.id), Ok(Some(Machine { state: State::Waking, .. }))) {
                return true;
            }
            if every >= Duration::from_secs(1) && matches!(backend.status(backend_id).await, Ok(BackendState::Waiting { full: true, .. })) {
                return false;
            }
            every = (every * 2).min(Duration::from_secs(2));
        }
        // Not said to wait: it's slow, and let go of if it takes much longer.
        true
    }

    fn ci_got(&self, repo_id: &str) {
        // Only one that waited is known there.
        if self.ci_hosted.pools.lock().get(repo_id).is_some_and(|p| p.queued)
            && let Err(e) = share::got(self.db.sql(), repo_id)
        {
            tracing::warn!(repo = repo_id, error = %e, "a repo got a CI machine");
        }
    }

    /// The servers have no room for another of `repo_id`'s machines.
    fn ci_full(&self, repo_id: &str) {
        if let Some(pool) = self.ci_hosted.pools.lock().get_mut(repo_id) {
            (pool.queued, pool.held) = (true, Some(Held::Room));
        }
        if let Err(e) = share::refused(self.db.sql(), repo_id) {
            tracing::warn!(repo = repo_id, error = %e, "roll's CI machines are full");
        }
    }

    /// A machine that couldn't be made or woken: it's let go, and the jobs that wait for one like it
    /// run elsewhere rather than wait for the next try.
    fn ci_no_machine(&self, m: &Machine, why: &str) {
        tracing::warn!(machine = %m.id, repo = %m.repo_id, why, "a CI machine couldn't be had");
        let _ = store::turn(self.db.sql(), &m.id, &[State::Making, State::Waking], State::Going);
        *self.ci_hosted.down.lock() = Some(Instant::now() + DOWN);
        if let Some(pool) = self.ci_hosted.pools.lock().get_mut(&m.repo_id) {
            pool.turn_away(&m.environment);
        }
    }

    /// Delete it at the machines service, then its row: a failure keeps the row, tried again.
    async fn ci_delete(&self, backend: &dyn SandboxBackend, m: &Machine) {
        let there = match &m.backend_id {
            Some(id) => Ok(Some(id.clone())),
            // Its create may have been answered after all, or its answer lost.
            None => match store::get(self.db.sql(), &m.id) {
                Ok(Some(Machine { backend_id: Some(id), .. })) => Ok(Some(id)),
                _ => backend.find(&m.id).await,
            },
        };
        let gone = match there {
            Ok(Some(id)) => backend.delete(&id).await,
            Ok(None) if code_sql::now_ms() - m.created_at < LOST.as_millis() as i64 => return tokio::time::sleep(Duration::from_secs(10)).await,
            Ok(None) => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = gone {
            tracing::warn!(machine = %m.id, error = %e, "deleting a CI machine");
            tokio::time::sleep(Duration::from_secs(10)).await;
            return;
        }
        let _ = store::delete(self.db.sql(), &m.id);
    }

    /// Delete the machines nobody tends: asleep for long, let go of, or of a repo that's gone.
    async fn sweep_ci_machines(&self, backend: &dyn SandboxBackend, cfg: &HostedConfig) {
        let db = self.db.sql();
        if let Err(e) = share::tidy(db) {
            tracing::warn!(error = %e, "forgetting who waited for CI machines");
        }
        let all = match store::stale(db, code_sql::now_ms() - cfg.forget.as_millis() as i64, 200) {
            Ok(all) => all,
            Err(e) => return tracing::warn!(error = %e, "reading CI machines to delete"),
        };
        for m in all {
            if store::turn(db, &m.id, &[State::Asleep, State::Going, State::Up, State::Making, State::Waking], State::Going).unwrap_or(false) {
                self.ci_delete(backend, &m).await;
            }
        }
    }

    /// roll's machines for checks on this node: which image they boot, kept current and warm on
    /// the servers, and (on one node of a cluster) the sweep.
    pub(crate) fn start_ci_machines(self: &Arc<Self>) {
        let (Some(backend), Some(cfg)) = (self.ci_hosted.backend.clone(), self.config.ci_hosted.clone()) else { return };
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let weak = Arc::downgrade(self);
        rt.spawn(keep_image(weak.clone(), backend.clone()));
        rt.spawn(async move {
            let mut swept = None::<Instant>;
            loop {
                let Some(code) = weak.upgrade() else { return };
                if swept.is_none_or(|at| at.elapsed() >= SWEEP_EVERY) {
                    swept = Some(Instant::now());
                    let c = code.clone();
                    if tokio::task::spawn_blocking(move || c.singleton(SWEEP)).await.unwrap_or(false) {
                        code.sweep_ci_machines(&*backend, &cfg).await;
                    }
                }
                drop(code);
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }
}

/// Which image `backend`'s machines boot, kept current, and warm on the servers.
pub(crate) async fn keep_image(code: std::sync::Weak<Code>, backend: Arc<dyn SandboxBackend>) {
    let mut warm = true;
    while code.strong_count() > 0 {
        match backend.refresh_image().await {
            Ok(moved) => warm |= moved,
            Err(e) => tracing::warn!(error = %e, "reading the published CI image; keeping this one"),
        }
        if warm {
            match backend.warm_images().await {
                Ok(()) => warm = false,
                Err(e) => tracing::warn!(error = %e, "warming the CI image"),
            }
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/// Something being done to a machine: nothing else is, until it's dropped.
struct Acting {
    code: Arc<Code>,
    machine: String,
}

impl Acting {
    fn on(code: &Arc<Code>, m: &Machine) -> Option<Acting> {
        code.ci_hosted.acting.lock().insert(m.id.clone()).then(|| Acting { code: code.clone(), machine: m.id.clone() })
    }
}

impl Drop for Acting {
    fn drop(&mut self) {
        self.code.ci_hosted.acting.lock().remove(&self.machine);
    }
}

impl Act {
    fn machine(&self) -> &Machine {
        match self {
            Act::Make(m, _) | Act::Wake(m) | Act::Sleep(m) | Act::Delete(m) => m,
        }
    }
}
