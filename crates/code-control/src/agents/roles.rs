//! Machines' roles and temporary machines (docs/code/agents.md, "Roles").
//!
//! A role is a label the owner sets on a machine with its name (`PATCH …/machines/{machine}`).
//! Three drive defaults, read here every time they're used, never cached: `management` (a bot's
//! home when it follows the role), `development` (an automation's "any connected machine") and
//! `gateway` (it follows the gateway: `gateway.rs` moves it). With several machines in a role,
//! [`pick`] takes the least busy awake one.
//!
//! A temporary machine has a lifetime. The expiry sweep runs on every node and acts where the
//! `machine-expiry` singleton is; each owner's machines are handled on the node holding the owner's
//! agents (`agents:<owner id>`), under [`Code::while_owner`], and a node that doesn't hold it asks
//! the one that does (`kick_owner`, whose `resume_repo` runs [`Code::expire_machines`]). Every
//! step is claimed in one write before it acts (`store::claim_expiry`): a warning ahead ([`warn_ms`]),
//! once per end; a wait (it hosts the gateway, threads are running on it, or it has work that isn't
//! pushed: `sandbox/unpushed.rs`), once per reason;
//! the expiry, once, and handed out again until the machine is gone, so a restart between the
//! claim and the act repeats the act. Expiring is revoking the machine: a sandbox's reconciler
//! then deletes the sandbox (as Remove does), and a computer is only unlinked, its disk untouched.

use super::sandbox::unpushed::{Unpushed, is_reason};
use super::store::{self, Claim, MachineRow};
use crate::Code;
use agent_proto::automation::{Notice, NoticeLevel};
use agent_proto::{Entity, GatewayPlan, MachineLifetime, MachineRole, StreamEvent};
use code_sql::{Conn, OptionalExtension};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

const HOUR_MS: i64 = 3_600_000;

/// How long before its end a temporary machine's owner is told: a day, or an hour when it lives
/// less than two; never for one that goes when it's idle or is made for an hour or two (a one-time
/// run's), which would tell them about every one.
pub(crate) fn warn_ms(l: MachineLifetime) -> Option<i64> {
    match l {
        MachineLifetime::IdleMinutes(_) | MachineLifetime::IdleHours(..=2) => None,
        MachineLifetime::IdleHours(48..) => Some(24 * HOUR_MS),
        _ => Some(HOUR_MS),
    }
}

/// How often the sweep looks.
pub(crate) const EXPIRY_EVERY: Duration = Duration::from_secs(60);
/// The cluster-wide worker that finds owners with machines to expire.
const SWEEP: &str = "machine-expiry";

/// Threads busy (starting, running or waiting on a person) on each of an owner's machines, from
/// the mirror.
fn busy_threads_on(c: &Conn<'_>, owner_id: &str, machine: Option<&str>) -> code_sql::Result<HashMap<String, usize>> {
    let busy = ["starting", "running", "waiting"];
    let like: Vec<String> = busy.iter().map(|s| format!("%\"status\":\"{s}\"%")).collect();
    let rows: Vec<(String, String)> = c.query(
        "SELECT machine_id, json FROM agent_entities WHERE owner_id = ?1 AND kind = 'thread' AND (CAST(?2 AS TEXT) IS NULL OR machine_id = ?2) AND (json LIKE ?3 OR json LIKE ?4 OR json LIKE ?5)",
        code_sql::params![owner_id, machine, like[0], like[1], like[2]],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut n = HashMap::new();
    for (m, json) in rows {
        if let Ok(Entity::Thread(t)) = serde_json::from_str::<Entity>(&json)
            && t.status.is_busy()
        {
            *n.entry(m).or_insert(0) += 1;
        }
    }
    Ok(n)
}

/// The machine `role` stands for now, read fresh: of the owner's live machines with it, the
/// least busy awake one (fewest busy threads, then the oldest); else one asleep (a sandbox wakes
/// for a command); else any (offline: work waits for it). `None` when no machine has the role.
pub(crate) fn pick(code: &Code, owner_id: &str, role: &MachineRole) -> code_sql::Result<Option<MachineRow>> {
    let db = code.db.sql();
    let with: Vec<MachineRow> = store::machines(db, owner_id)?.into_iter().filter(|m| m.appearance.role.as_ref() == Some(role)).collect();
    if with.len() <= 1 {
        return Ok(with.into_iter().next());
    }
    let busy = db.read(|c| busy_threads_on(c, owner_id, None))?;
    let awake = with.iter().filter(|m| code.agents.online(&m.id)).min_by_key(|m| busy.get(&m.id).copied().unwrap_or(0));
    Ok(awake.or_else(|| with.iter().find(|m| m.sandbox.is_some())).or_else(|| with.first()).cloned())
}

const HOSTS_GATEWAY: &str = "it hosts the model gateway";

/// Why a temporary machine past its end waits instead of going (read inside the claim's write).
fn blocked(c: &Conn<'_>, m: &MachineRow) -> code_sql::Result<Option<String>> {
    let hosts = c
        .query_row("SELECT json FROM agent_gateway_plans WHERE owner_id = ?", [&m.owner_id], |r| r.get::<_, String>(0))
        .optional()?
        .and_then(|p| serde_json::from_str::<GatewayPlan>(&p).ok())
        .is_some_and(|p| p.host.0 == m.id);
    if hosts {
        return Ok(Some(HOSTS_GATEWAY.into()));
    }
    let n = busy_threads_on(c, &m.owner_id, Some(&m.id))?.get(&m.id).copied().unwrap_or(0);
    Ok((n > 0).then(|| if n == 1 { "a thread is running on it".to_string() } else { format!("{n} threads are running on it") }))
}

/// A lifetime in words: "24 hours after it was last used", "on 2026-12-24 at 18:00 UTC".
pub(crate) fn lifetime_words(l: MachineLifetime) -> String {
    match l {
        MachineLifetime::IdleMinutes(m) => format!("after {m} idle minutes"),
        MachineLifetime::IdleHours(1) => "an hour after it was last used".into(),
        MachineLifetime::IdleHours(h) => format!("{h} hours after it was last used"),
        MachineLifetime::At(at) => {
            let t = chrono::DateTime::from_timestamp_millis(at.min(i64::MAX as u64) as i64).unwrap_or_default();
            format!("on {}", t.format("%Y-%m-%d at %H:%M UTC"))
        }
    }
}

impl Code {
    /// The gateway's role follows the gateway: `host` has it now, and any other machine of the
    /// owner that had it doesn't (a set-up gateway's host, a moved one's new machine).
    pub(crate) async fn follow_gateway(&self, owner_id: &str, host: &str) {
        let hub = self.agents.hub(owner_id);
        let _order = hub.order.lock().await;
        match store::move_role(self.db.sql(), owner_id, &MachineRole::Gateway, host) {
            Ok(changed) => changed.iter().for_each(|m| self.publish_machine(m)),
            Err(e) => tracing::warn!(machine = %host, error = %e, "moving the gateway's role"),
        }
    }

    /// How often temporary machines are looked at (tests shorten it), starting the sweep.
    pub fn set_expiry_every(&self, d: Duration) {
        self.agents.expiry_ms.store(d.as_millis().max(1) as u64, Ordering::Relaxed);
        self.start_machine_expiry();
    }

    fn expiry_every(&self) -> Duration {
        match self.agents.expiry_ms.load(Ordering::Relaxed) {
            0 => EXPIRY_EVERY,
            ms => Duration::from_millis(ms),
        }
    }

    /// Start the expiry sweep on this node (idempotent; it acts only where the `machine-expiry`
    /// singleton is). rolld starts it at boot, so lifetimes run across restarts.
    pub fn start_machine_expiry(&self) {
        let (Some(me), Ok(rt)) = (self.me.upgrade(), tokio::runtime::Handle::try_current()) else { return };
        if self.agents.expiring.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(&me);
        drop(me);
        rt.spawn(async move {
            loop {
                let Some(code) = weak.upgrade() else { return };
                let every = code.expiry_every();
                let c = code.clone();
                if tokio::task::spawn_blocking(move || c.singleton(SWEEP)).await.unwrap_or(false) {
                    match store::owners_with_lifetimes(code.db.sql()) {
                        Ok(owners) => {
                            for owner in owners {
                                let key = format!("{}{owner}", crate::cluster::AGENTS_KEY);
                                if code.owns_repo(&key) {
                                    code.expire_machines(&owner).await;
                                } else {
                                    code.kick_owner(&key);
                                }
                            }
                        }
                        Err(e) => tracing::warn!(error = %e, "machine expiry: reading owners"),
                    }
                    code.cut_old_output().await;
                }
                drop(code);
                tokio::time::sleep(every).await;
            }
        });
    }

    /// Cuts the mirror's old step output ([`store::cut_old_output`]) for all owners: it only
    /// touches the database, so any one node may. A backlog goes over several looks.
    async fn cut_old_output(&self) {
        for _ in 0..50 {
            let db = self.db.sql().clone();
            match tokio::task::spawn_blocking(move || store::cut_old_output(&db, code_sql::now_ms())).await {
                Ok(Ok(true)) => tokio::time::sleep(Duration::from_millis(50)).await,
                Ok(Ok(false)) | Err(_) => return,
                Ok(Err(e)) => return tracing::warn!(error = %e, "cutting old step output"),
            }
        }
    }

    /// One look at the owner's temporary machines, on the node holding its agents.
    pub(crate) async fn expire_machines(&self, owner_id: &str) {
        let key = format!("{}{owner_id}", crate::cluster::AGENTS_KEY);
        let _ = self.while_owner(&key, self.expire_owner(owner_id, &key)).await;
    }

    async fn expire_owner(&self, owner_id: &str, key: &str) {
        let machines = match store::temporary_machines(self.db.sql(), owner_id) {
            Ok(m) => m,
            Err(e) => return tracing::warn!(owner = %owner_id, error = %e, "machine expiry: reading machines"),
        };
        for m in machines {
            // The next holder looks at the rest.
            if self.cluster().is_some_and(|c| c.guard(key).is_none()) {
                return;
            }
            let now = code_sql::now_ms();
            // One that goes when it's idle: not while it's up, whenever it was last used.
            if m.temporary.as_ref().is_some_and(|t| matches!(t.lifetime, MachineLifetime::IdleMinutes(_)) && t.expired_at.is_none()) && self.sandbox_up(&m.id) {
                continue;
            }
            // Past its end with nothing going on: first, is there work on it that's nowhere else?
            // What's in its way now holds for this look, even if it ends before the claim.
            let mut waits = None;
            if m.temporary.as_ref().is_some_and(|t| now >= t.ends()) {
                waits = match self.db.sql().read(|c| blocked(c, &m)) {
                    Ok(None) => match self.unpushed(&m, now) {
                        Unpushed::Looking => continue,
                        Unpushed::Nothing => None,
                        Unpushed::Waits(why) => Some(why),
                    },
                    Ok(why) => why,
                    Err(e) => {
                        tracing::warn!(machine = %m.id, error = %e, "machine expiry: reading what it does");
                        continue;
                    }
                };
            }
            let claim = match store::claim_expiry(self.db.sql(), &m.id, now, &warn_ms, &|c, m| Ok(blocked(c, m)?.or_else(|| waits.clone()))) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(machine = %m.id, error = %e, "machine expiry: claiming");
                    continue;
                }
            };
            match claim {
                Claim::Nothing => {}
                Claim::Warn(m) => self.expiry_notice(&m, "warn"),
                Claim::Wait(m) => {
                    // The notice first: a stream shows why it waits no later than the record does.
                    self.expiry_notice(&m, "wait");
                    self.publish_locked(&m).await;
                }
                Claim::Expire(m) => match super::api::revoke(self, owner_id, &m.id).await {
                    Ok(true) => {
                        tracing::info!(machine = %m.id, sandbox = m.sandbox.is_some(), "a temporary machine's lifetime ended");
                        self.agents.unpushed.forget(&m.id);
                        self.expiry_notice(&m, "gone");
                    }
                    Ok(false) => {}
                    Err(e) => tracing::warn!(machine = %m.id, error = %e, "machine expiry: removing"),
                },
            }
        }
    }

    async fn publish_locked(&self, m: &MachineRow) {
        let hub = self.agents.hub(&m.owner_id);
        let _order = hub.order.lock().await;
        self.publish_machine(m);
    }

    /// The owner's notice for a step of a machine's expiry (kept, and on the stream). Its id is
    /// the step's, so a repeated step never tells twice.
    fn expiry_notice(&self, m: &MachineRow, step: &str) {
        let Some(t) = &m.temporary else { return };
        let ahead = warn_ms(t.lifetime);
        if ahead.is_none() && step != "wait" {
            return;
        }
        let ends = t.ends();
        let sandbox = m.sandbox.is_some();
        let what = if sandbox { "deleted, and billing for it stops" } else { "unlinked from roll (nothing on the computer is touched)" };
        let (title, body, level) = match step {
            "warn" => (
                format!("{} goes in {}", m.name, if ahead > Some(HOUR_MS) { "a day" } else { "an hour" }),
                format!(
                    "It's temporary: it's {what} {}.{} Keep it from its card or its settings.",
                    lifetime_words(t.lifetime),
                    if sandbox { " It stays if there's work on it that isn't pushed." } else { "" }
                ),
                NoticeLevel::Warning,
            ),
            "wait" => (
                format!("{} is past its lifetime", m.name),
                format!(
                    "It wasn't {}: {}. {}",
                    if sandbox { "deleted" } else { "unlinked" },
                    t.waiting.as_deref().unwrap_or("it's in use"),
                    if t.waiting.as_deref().is_some_and(is_reason) { "It sleeps until you push the work, keep the sandbox or remove it from its settings." } else { "It waits until that's over. Keep it, or remove it from its settings." }
                ),
                NoticeLevel::Warning,
            ),
            _ => (format!("{} was {}", m.name, if sandbox { "deleted" } else { "unlinked" }), format!("Its lifetime ended ({}).", lifetime_words(t.lifetime)), NoticeLevel::Info),
        };
        let owner = store::owner_name(self.db.sql(), &m.owner_id).ok().flatten().unwrap_or_default();
        let link = (step != "gone").then(|| format!("/dashboard/agents/settings/m:{}?owner={owner}", m.id));
        let id = match step {
            "wait" => format!("ntc_exp_{}_{ends}_wait_{}", m.id, match t.waiting.as_deref() {
                Some(HOSTS_GATEWAY) => "gateway",
                Some(w) if is_reason(w) => "work",
                _ => "threads",
            }),
            s => format!("ntc_exp_{}_{ends}_{s}", m.id),
        };
        let notice = Notice { id, title, body, level, link, automation: None, run: None, about: None, at: code_sql::now_ms().max(0) as u64 };
        self.agents.tell(&m.owner_id, self.db.sql(), notice);
    }
}

impl super::Agents {
    /// A notice about one of the owner's machines: kept, and on the stream.
    pub(super) fn tell(&self, owner_id: &str, db: &code_sql::Db, notice: Notice) {
        if let Err(e) = super::automations::store::keep_notice(db, owner_id, &notice) {
            tracing::warn!(owner = %owner_id, notice = %notice.id, error = %e, "keeping a machine's notice");
        }
        let _ = self.hub(owner_id).events.send(Arc::new(StreamEvent::Notice { notice }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_lifetime_is_told_a_day_ahead_and_a_one_time_one_never() {
        assert_eq!(warn_ms(MachineLifetime::IdleMinutes(30)), None);
        let ahead = |h| warn_ms(MachineLifetime::IdleHours(h)).map(|ms| ms / HOUR_MS);
        assert_eq!((ahead(1), ahead(24), ahead(168)), (None, Some(1), Some(24)));
        assert_eq!(warn_ms(MachineLifetime::At(1)), Some(HOUR_MS));
    }

    #[test]
    fn lifetimes_in_words() {
        assert_eq!(lifetime_words(MachineLifetime::IdleHours(24)), "24 hours after it was last used");
        assert_eq!(lifetime_words(MachineLifetime::At(1_798_135_200_000)), "on 2026-12-24 at 18:00 UTC");
    }
}
