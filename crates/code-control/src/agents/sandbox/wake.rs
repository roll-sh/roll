//! Sandboxes run only while their agents work (docs/code/agents.md, "Sleep and wake"): billing is
//! per running hour, so a sandbox nobody uses goes to sleep, and the next command wakes it.
//!
//! - **Sleep.** At each look the owner's reconciler asks [`Code::goes_to_sleep`] about a running
//!   sandbox. Its machine is busy while a thread on it is starting or running in the mirror (a
//!   thread only waiting on its user isn't: it was asked to wait; nor is one that's stuck, having
//!   shown nothing for `stuck_stop`: its owner is told), and while it hosts an org's pool
//!   with a pool turn running on any home (`bots::pool::hosts_live_pool`). Activity the relay sees go by
//!   (a command for it, as it goes out and as its reply comes; terminal output; a command run on it
//!   from outside, for as long as it goes on: `runs.rs`) is noted in
//!   memory ([`Agents::touch`]) and folded into the durable `last_active_at` at each look; a
//!   wake sets it too, and so does coming up (its status becoming `running`), so the window starts
//!   once it's up however long it took to start (a wake's command still waits for its daemon
//!   then). Once nothing happened for
//!   `idle_stop` (or its own `idle_minutes`), the sandbox's desired state becomes `asleep` and the reconciler stops it, which
//!   ends its metering. A reconciler that just started on this node (a restart, a lease move)
//!   doesn't know what the last one saw since the last durable write, so nothing sleeps sooner
//!   than one window after it started.
//! - **Wake.** A command to a sandbox machine ([`Code::machine_command`]: the `/commands` route,
//!   the MCP tools through it, and new projects) that is asleep, stopped by its owner or on its way
//!   down sets it running (`starting` on the stream), kicks the reconciler and holds the command
//!   until a link newer than the one the stop left behind attaches, at most `wake_timeout`. Then
//!   the command goes out once, like any other: the daemon replies only after it has sent every
//!   record up to its newest `seq`, its replay included, so a client that has the reply finds the
//!   machine's records. A command that times out answers `machine_offline` saying the sandbox is
//!   still waking; sending it again with the same id is safe. A deleted or deleting sandbox never
//!   wakes.
//! - **The race.** A command notes itself before it reads the desired state, and the reconciler
//!   puts a sandbox to sleep only if `last_active_at` hasn't moved, then reads the notes again
//!   (and undoes it if one came in): either the command sees it asleep and wakes it, or the
//!   reconciler sees the command. The wake takes the sandbox's lock, so a stop in progress
//!   finishes before it, and the link that stop leaves behind is never used.
//!
//! [`Agents::touch`]: crate::agents::Agents

use super::Desired;
use super::store::{self, SandboxRow};
use crate::Code;
use crate::agents::error;
use crate::agents::store::{self as mirror, MachineRow};
use agent_proto::automation::{Notice, NoticeLevel};
use agent_proto::{CodeGrant, Command, ErrorCode, MachineLifetime, Reply, SandboxStatus};
use std::time::Duration;

/// How long an HTTP request waits for its sandbox to wake: with what it does then, less than the
/// proxy in front of roll waits for an answer (about 120 s on roll cloud).
const REQUEST_WAKE: Duration = Duration::from_secs(75);

impl Code {
    /// How long a sandbox stays up with nothing going on: its lifetime's when it goes then, else its
    /// own, else the server's (zero: for good).
    pub(crate) fn sandbox_idle(&self, s: &SandboxRow) -> std::time::Duration {
        self.idle_with(s, mirror::machine(self.db.sql(), &s.machine_id).ok().flatten().and_then(|m| m.temporary).map(|t| t.lifetime))
    }

    /// [`Self::sandbox_idle`] for who has read its machine's `lifetime`.
    pub(crate) fn idle_with(&self, s: &SandboxRow, lifetime: Option<MachineLifetime>) -> std::time::Duration {
        if let Some(MachineLifetime::IdleMinutes(m)) = lifetime {
            return self.config.sandboxes.minute * m;
        }
        s.idle_minutes.map_or(self.config.sandboxes.idle_stop, |m| std::time::Duration::from_secs(u64::from(m) * 60))
    }

    /// Whether the machine's sandbox is up, or on its way there.
    pub(crate) fn sandbox_up(&self, machine_id: &str) -> bool {
        match store::by_machine(self.db.sql(), machine_id) {
            Ok(s) => s.is_none_or(|s| s.desired == Desired::Running && s.status != SandboxStatus::Failed),
            Err(e) => {
                tracing::warn!(machine = %machine_id, error = %e, "reading a machine's sandbox");
                true
            }
        }
    }

    /// Whether a running sandbox goes to sleep now (and, if so, it's `asleep` already). Records
    /// the activity seen since the last look either way.
    pub(super) async fn goes_to_sleep(&self, s: &SandboxRow) -> bool {
        let window = self.sandbox_idle(s);
        // (roll's own look at it puts it back to sleep when it's done, and counts as nobody's use of it.)
        if window.is_zero() || self.agents.unpushed.has(&s.machine_id) {
            return false;
        }
        let Some(since) = self.sandboxes.reconcilers.lock().get(&s.owner_id).map(|r| r.since) else { return false };
        let db = self.db.sql();
        let now = code_sql::now_ms();
        // Offline, the mirror's statuses are the daemon's last word, not work going on. An org's
        // pool on it is in use while a pool turn runs anywhere (docs/code/bots.md §6.3).
        let running = self.agents.online(&s.machine_id) && mirror::machine_busy(db, &s.machine_id).unwrap_or(true);
        let quiet = now - [self.agents.worked(&s.machine_id), self.agents.touched(&s.machine_id)].into_iter().flatten().fold(since, i64::max);
        let stuck_stop = self.config.sandboxes.stuck_stop.as_millis() as i64;
        let stuck = running && stuck_stop > 0 && quiet >= stuck_stop;
        let busy = (running && !stuck)
            || crate::bots::pool::hosts_live_pool(self, &s.machine_id).unwrap_or(true);
        let durable = s.last_active_at.unwrap_or(s.created_at);
        let last = if busy { now } else { durable.max(self.agents.touched(&s.machine_id).unwrap_or(0)) };
        if last > durable
            && let Err(e) = store::active(db, &s.id, last)
        {
            tracing::warn!(sandbox = %s.id, error = %e, "recording a sandbox's activity");
        }
        if now - last.max(since) < window.as_millis() as i64 {
            return false;
        }
        match store::sleep(db, &s.id, last) {
            Ok(true) => {}
            Ok(false) => return false,
            Err(e) => {
                tracing::warn!(sandbox = %s.id, error = %e, "putting a sandbox to sleep");
                return false;
            }
        }
        // A command that came in meanwhile keeps it up.
        if self.agents.touched(&s.machine_id).is_some_and(|t| t > last) {
            if let Err(e) = store::unsleep(db, &s.id) {
                tracing::warn!(sandbox = %s.id, error = %e, "keeping a sandbox up");
            }
            return false;
        }
        tracing::info!(sandbox = %s.id, idle_s = (now - last) / 1000, stuck, "a sandbox goes to sleep");
        if stuck {
            self.stuck_notice(s, quiet, now);
        }
        // One that goes when it's idle: the expiry sweep looks for work on it, then deletes it.
        if let Err(e) = mirror::idled(db, &s.machine_id) {
            tracing::warn!(sandbox = %s.id, error = %e, "ending an idle sandbox's lifetime");
        }
        true
    }

    /// Tell its owner that it sleeps with a thread that never ended.
    fn stuck_notice(&self, s: &SandboxRow, quiet: i64, now: i64) {
        let db = self.db.sql();
        let Some(m) = mirror::machine(db, &s.machine_id).ok().flatten() else { return };
        let owner = mirror::owner_name(db, &s.owner_id).ok().flatten().unwrap_or_default();
        let hours = (quiet / 3_600_000).max(1);
        let notice = Notice {
            id: format!("ntc_stuck_{}_{now}", s.id),
            title: format!("{} went to sleep with a thread that wasn't done", m.name),
            body: format!("Its agent showed nothing for {}, so it looked stuck and the sandbox no longer costs running time. Nothing is lost: a message to the thread wakes it.", if hours == 1 { "an hour".to_string() } else { format!("{hours} hours") }),
            level: NoticeLevel::Warning,
            link: Some(format!("/dashboard/agents/settings/m:{}?owner={owner}", m.id)),
            automation: None,
            run: None,
            about: None,
            at: now.max(0) as u64,
        };
        self.agents.tell(&s.owner_id, db, notice);
    }

    /// Send a command to one of the owner's machines and wait for its reply, waking it first if
    /// it's a sandbox that isn't running.
    pub(crate) async fn machine_command(&self, m: &MachineRow, id: String, by: String, command: Command, grant: Option<CodeGrant>) -> Reply {
        self.machine_command_capped(m, id, by, command, grant, None).await
    }

    /// [`Self::machine_command`] for an agent sender's command, with the most it may run a turn
    /// at (`RelayFrame::Command`'s `ceiling`, `agents::policy::full_access`).
    pub(crate) async fn machine_command_capped(&self, m: &MachineRow, id: String, by: String, command: Command, grant: Option<CodeGrant>, ceiling: Option<agent_proto::RuntimeMode>) -> Reply {
        if m.sandbox.is_some()
            && self.sandboxes.backend.is_some()
            && let Some(reply) = self.wake(m, self.config.sandboxes.wake_timeout).await
        {
            return reply;
        }
        self.agents.reconnected(&m.id, &m.owner_id).await;
        self.agents.command_capped(&m.id, id, by, command, grant, ceiling, self.agents.command_timeout()).await
    }

    /// Wake an asleep sandbox for a stream to the pool it hosts (`tunnel.rs`), waiting for its link
    /// as a command would.
    pub(crate) async fn wake_for_stream(&self, m: &MachineRow) -> Result<(), String> {
        self.wake_within(m, self.config.sandboxes.wake_timeout).await
    }

    /// [`Self::wake_for_stream`] for an HTTP request, answered before the proxy in front of roll
    /// gives up on it ([`REQUEST_WAKE`]). The sandbox goes on waking: asked again, it's likely up.
    pub(crate) async fn wake_for_request(&self, m: &MachineRow) -> Result<(), String> {
        self.wake_within(m, self.config.sandboxes.wake_timeout.min(REQUEST_WAKE)).await
    }

    async fn wake_within(&self, m: &MachineRow, within: Duration) -> Result<(), String> {
        if m.sandbox.is_some()
            && self.sandboxes.backend.is_some()
            && let Some(Reply::Error(e)) = self.wake(m, within).await
        {
            // Who waits here sends no command of its own: it just tries again.
            return Err(e.message.trim_end_matches(SEND_AGAIN).to_string());
        }
        Ok(())
    }

    /// Make sure a sandbox machine is up for a command: at once when it runs and is connected;
    /// else set it running and wait for its daemon's link. `Some` is the reply to give instead.
    async fn wake(&self, m: &MachineRow, wait: Duration) -> Option<Reply> {
        let offline = |why: &str| Some(error(ErrorCode::MachineOffline, why));
        // Noted before the desired state is read (the module doc's race).
        self.agents.touch(&m.id);
        let db = self.db.sql();
        let s = match store::by_machine(db, &m.id) {
            Ok(Some(s)) => s,
            Ok(None) => return None,
            Err(e) => {
                tracing::warn!(machine = %m.id, error = %e, "reading a machine's sandbox");
                return None;
            }
        };
        let online = self.agents.online(&m.id);
        if s.desired == Desired::Running && online {
            return None;
        }
        if let Some(why) = unwakeable(&s) {
            return if online { None } else { offline(&why) };
        }
        let stale = {
            // A look in progress (a stop) finishes first.
            let lock = self.sandboxes.lock(&s.id);
            let _one = lock.lock().await;
            let s = match store::sandbox(db, &s.id) {
                Ok(Some(s)) => s,
                Ok(None) => return offline("the sandbox was deleted"),
                Err(e) => {
                    tracing::warn!(sandbox = %s.id, error = %e, "reading a sandbox to wake");
                    return offline("the sandbox couldn't be woken; try again");
                }
            };
            if let Some(why) = unwakeable(&s) {
                return offline(&why);
            }
            if s.desired != Desired::Running || s.status == SandboxStatus::Stopped {
                let hub = self.agents.hub(&s.owner_id);
                let _order = hub.order.lock().await;
                match store::set_desired(db, &s.owner_id, &s.id, Desired::Running) {
                    Ok(Some((_, Some(machine)))) => self.publish_machine(&machine),
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(sandbox = %s.id, error = %e, "waking a sandbox");
                        return offline("the sandbox couldn't be woken; try again");
                    }
                }
                tracing::info!(sandbox = %s.id, was = s.desired.as_str(), "waking a sandbox for a command");
                self.kick_sandbox(&s.owner_id, &s.id);
            } else if s.status == SandboxStatus::Running {
                // It may have stopped outside roll since the last look.
                self.kick_sandboxes(&s.owner_id);
            }
            self.sandboxes.stopped_links.lock().remove(&s.machine_id).flatten()
        };
        if self.agents.linked(&m.id, stale, tokio::time::Instant::now() + wait).await {
            return None;
        }
        if store::sandbox(db, &s.id).ok().flatten().is_some_and(|s| s.error.as_deref() == Some(super::NO_ROOM)) {
            return offline(&format!("every server is full right now, and the sandbox starts by itself as soon as there's room{SEND_AGAIN}"));
        }
        offline(&format!("the sandbox is still waking up (it didn't connect within {} s){SEND_AGAIN}", wait.as_secs()))
    }
}

/// What a command's reply adds when the wake ran out: the same id is safe to send again.
const SEND_AGAIN: &str = "; send the command again with the same id";

/// Why a sandbox can't be woken, if it can't: it's being deleted, or it failed.
fn unwakeable(s: &SandboxRow) -> Option<String> {
    if s.deleted_at.is_some() || s.desired == Desired::Deleted {
        return Some("the sandbox is being deleted".into());
    }
    if s.status == SandboxStatus::Failed {
        return Some(match &s.error {
            Some(e) => format!("the sandbox failed: {e}"),
            None => "the sandbox failed".into(),
        });
    }
    None
}
