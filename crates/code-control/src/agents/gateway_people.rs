//! The owner's people on its gateway, as the relay holds them to their rights now
//! (docs/code/gateway.md, "Members' limits" and "Leaving"):
//!
//! - **Caps** ([`hold`]): a place held while the gateway's machine makes a key or starts a sign-in
//!   for someone who doesn't manage it, counted with what they hold in the same write, so requests
//!   side by side never pass [`gateway_limits::PERSON_KEYS`] or [`gateway_limits::PERSON_ACCOUNTS`]
//!   together.
//! - **Members' limits** ([`apply_member_limits`]): each member's own keys take the plan's
//!   `member_limits` (a daily budget across that person's keys on the host) at creation, when a
//!   manager changes them and when the host reconnects. A guest has their own limits.
//! - **Makers** ([`maker_in`]): on every request a public key's maker must still belong to the
//!   org or be its owner. A guest key's maker must also still manage the gateway.
//! - **Leaving** ([`Code::gateway_person_left`]): a person out of the org has their keys revoked
//!   and the accounts they connected paused on the host, now or as it next connects
//!   (`agent_gateway_departed`); they may still pause or remove those accounts themselves.

use super::gateway::{RELAY, pending_revocations, plan, send_revoke};
use super::store::{self, MachineRow};
use crate::{Code, Result};
use agent_proto::{AccountState, Command, GatewayRole, KeyLimits, Reply};
use code_sql::params;
use std::sync::Arc;

pub const SCHEMA: &str = r#"
-- Places held while the gateway's machine makes a key (`key`) or starts a sign-in (`signin`) for
-- someone who doesn't manage it, counted with what they hold so requests side by side never pass
-- their cap together (`gateway_people.rs`).
CREATE TABLE IF NOT EXISTS agent_gateway_holds (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    person_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    -- The host's sign-in id, once it answered.
    signin TEXT,
    -- Unix ms: it counts until then.
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS agent_gateway_holds_person ON agent_gateway_holds (owner_id, person_id, kind);
-- People out of the owner's org whose accounts on its gateway aren't paused yet (its machine was
-- away): settled as it next connects.
CREATE TABLE IF NOT EXISTS agent_gateway_departed (
    owner_id TEXT NOT NULL,
    person_id TEXT NOT NULL,
    since INTEGER NOT NULL,
    PRIMARY KEY (owner_id, person_id)
);
"#;

fn now() -> i64 {
    code_sql::now_ms()
}

/// How long a place is held before the host answers (longer than a command waits).
const HOLD_MS: i64 = 5 * 60_000;
/// The longest a started sign-in's place is held (a sign-in waits at most 15 minutes).
const SIGNIN_HOLD_MS: i64 = 30 * 60_000;

#[derive(Clone, Copy)]
pub(super) enum Hold {
    Key,
    Signin,
}

impl Hold {
    fn kind(self) -> &'static str {
        match self {
            Hold::Key => "key",
            Hold::Signin => "signin",
        }
    }
}

/// Holds a place for `person` when what they hold (`held`) and their live holds stay under `cap`;
/// else `full`. In a write of its own, or the caller's (`c`). The hold's id.
pub(super) fn hold_on(c: &code_sql::Conn<'_>, owner_id: &str, person: &str, kind: Hold, held: usize, cap: usize, full: impl Fn() -> crate::Error) -> Result<String> {
    c.execute("DELETE FROM agent_gateway_holds WHERE expires_at <= ?", [now()])?;
    let holding: i64 = c.query_row(
        "SELECT count(*) FROM agent_gateway_holds WHERE owner_id = ? AND person_id = ? AND kind = ?",
        params![owner_id, person, kind.kind()],
        |r| r.get(0),
    )?;
    if held.saturating_add(usize::try_from(holding).unwrap_or(usize::MAX)) >= cap {
        return Err(full());
    }
    let id = format!("gwh_{}", super::api::random_hex(8));
    c.execute(
        "INSERT INTO agent_gateway_holds (id, owner_id, person_id, kind, expires_at) VALUES (?, ?, ?, ?, ?)",
        params![id, owner_id, person, kind.kind(), now() + HOLD_MS],
    )?;
    Ok(id)
}

pub(super) fn hold(code: &Code, owner_id: &str, person: &str, kind: Hold, held: usize, cap: usize, full: impl Fn() -> crate::Error) -> Result<String> {
    code.db.sql().write(|c| hold_on(c, owner_id, person, kind, held, cap, &full))
}

pub(super) fn release_on(c: &code_sql::Conn<'_>, hold: &str) -> Result<()> {
    c.execute("DELETE FROM agent_gateway_holds WHERE id = ?", [hold])?;
    Ok(())
}

/// The place is given back (the host refused, or nothing came of it).
pub(super) fn release(code: &Code, hold: &str) {
    if let Err(e) = code.db.sql().write(|c| release_on(c, hold)) {
        tracing::warn!(hold = %hold, error = %e, "giving back a gateway hold");
    }
}

/// A started sign-in keeps its place until it could no longer make an account: the account it
/// makes counts on the host from then, and the place a little after (never too few).
pub(super) fn hold_signin(code: &Code, hold: &str, signin: &str, expires_at: u64) {
    let until = i64::try_from(expires_at).unwrap_or(i64::MAX).clamp(now(), now() + SIGNIN_HOLD_MS);
    let kept = code.db.sql().write(|c| -> code_sql::Result<()> {
        c.execute("UPDATE agent_gateway_holds SET signin = ?, expires_at = ? WHERE id = ?", params![signin, until, hold])?;
        Ok(())
    });
    if let Err(e) = kept {
        tracing::warn!(hold = %hold, error = %e, "keeping a sign-in's hold");
    }
}

/// A sign-in cancelled: its place goes.
pub(super) fn release_signin(code: &Code, owner_id: &str, signin: &str) {
    let gone = code.db.sql().write(|c| -> code_sql::Result<()> {
        c.execute("DELETE FROM agent_gateway_holds WHERE owner_id = ? AND kind = 'signin' AND signin = ?", params![owner_id, signin])?;
        Ok(())
    });
    if let Err(e) = gone {
        tracing::warn!(signin = %signin, error = %e, "giving back a sign-in's hold");
    }
}

/// A member can use their own key. Sharing with a guest also requires management rights,
/// including after the claim. Keys from before makers were recorded belong to the admins.
pub(crate) fn maker_in(code: &Code, owner_id: &str, maker: Option<&str>, guest: bool) -> Result<bool> {
    let Some(maker) = maker else { return Ok(!guest) };
    Ok(match role_now(code, owner_id, maker)? {
        Some(GatewayRole::Admin | GatewayRole::Owner) => true,
        Some(GatewayRole::Member) => !guest,
        None => false,
    })
}

/// `person`'s place in the owner now: `None` when they're out of it.
pub(crate) fn role_now(code: &Code, owner_id: &str, person: &str) -> Result<Option<GatewayRole>> {
    if person == owner_id {
        return Ok(Some(GatewayRole::Owner));
    }
    if person == "admin" {
        return Ok(Some(GatewayRole::Admin));
    }
    Ok(code.orgs_of_owner(person)?.get(owner_id).map(|o| if o.manages { GatewayRole::Admin } else { GatewayRole::Member }))
}

/// The limits a key `person` makes now gets: theirs when they manage the gateway (`asked`), else
/// the members' limits, the daily budget being theirs across their keys.
pub(super) fn key_limits(plan: &agent_proto::GatewayPlan, manages: bool, asked: KeyLimits) -> KeyLimits {
    if manages { asked } else { plan.member_limits.for_member() }
}

/// Change a member's own keys that differ from the members' limits, as the host last reported
/// them. Best effort. The host can catch up when it next connects.
pub(crate) async fn apply_member_limits(code: &Code, owner_id: &str, host: &MachineRow, by: &str) {
    let Ok(Some(p)) = plan(code.db.sql(), owner_id) else { return };
    if p.host.0 != host.id {
        return;
    }
    // The bots' keys too: the members' models, and a member's day for the turns they ask.
    crate::bots::gateway::sync_limits(code, owner_id, host).await;
    super::gateway_share::sync_limits(code, owner_id, host, &p).await;
    let wanted = p.member_limits.for_member();
    let clients = host.info.as_ref().and_then(|i| i.settings.as_ref()).and_then(|s| s.gateway.as_deref()).map(|g| g.clients.clone()).unwrap_or_default();
    // A guest of a demoted manager is paused. Applying the members' defaults could erase
    // the guest's end date or replace a narrower model list when access resumes.
    let guests = match code.db.sql().query("SELECT client_id FROM agent_gateway_links WHERE owner_id = ? AND client_id IS NOT NULL", [owner_id], |r| r.get::<_, String>(0)) {
        Ok(ids) => ids.into_iter().collect::<std::collections::HashSet<_>>(),
        Err(e) => return tracing::warn!(error = %e, "reading guest keys for the members' limits"),
    };
    for c in clients.into_iter().filter(|c| c.public && c.limits != wanted && !guests.contains(&c.id)) {
        let Some(maker) = c.created_by.as_deref() else { continue };
        match role_now(code, owner_id, maker) {
            Ok(Some(GatewayRole::Member)) => {}
            // Theirs to set, or revoked as they left.
            Ok(_) => continue,
            Err(e) => {
                tracing::warn!(client = %c.id, error = %e, "reading a gateway key's maker's orgs");
                continue;
            }
        }
        let set = Command::GatewayClientLimits { client: c.id.clone(), name: None, limits: wanted.clone() };
        match code.machine_command(host, format!("gw-limits-{}-{}", c.id, super::api::random_hex(6)), by.to_string(), set, None).await {
            Reply::Ok => {}
            other => tracing::info!(client = %c.id, reply = ?other, "a member's key takes the members' limits as the gateway's machine next connects"),
        }
    }
}

/// The gateway's machine connected: what the people who left need of it (their accounts paused,
/// their keys revoked), then the members' limits on their keys.
pub(crate) async fn host_hello(code: &Code, owner_id: &str, host: &MachineRow) {
    settle_departed(code, owner_id).await;
    apply_member_limits(code, owner_id, host, RELAY).await;
}

/// For each person out of the owner's org: their keys revoked on the host, and every account they
/// connected paused; then they're settled. One back in the org meanwhile is settled as they are.
async fn settle_departed(code: &Code, owner_id: &str) {
    let db = code.db.sql();
    let people: Vec<String> = match db.query("SELECT person_id FROM agent_gateway_departed WHERE owner_id = ?", [owner_id], |r| r.get(0)) {
        Ok(p) => p,
        Err(e) => return tracing::warn!(owner = %owner_id, error = %e, "reading who left the gateway"),
    };
    if people.is_empty() {
        return;
    }
    let host = match plan(db, owner_id) {
        Ok(Some(p)) => match store::machine(db, &p.host.0) {
            Ok(Some(h)) if h.owner_id == owner_id && !h.revoked => h,
            _ => return,
        },
        _ => return,
    };
    for client in pending_revocations(db, owner_id).unwrap_or_default() {
        send_revoke(code, owner_id, &host, &client, RELAY).await;
    }
    let status = match code.machine_command(&host, format!("gw-left-{}", super::api::random_hex(8)), RELAY.into(), Command::GatewayStatus {}, None).await {
        Reply::GatewayStatus(s) => s,
        other => return tracing::info!(owner = %owner_id, reply = ?other, "the accounts of people who left the gateway are paused as its machine next connects"),
    };
    for person in people {
        let settled = match role_now(code, owner_id, &person) {
            Ok(Some(_)) => true,
            Ok(None) => {
                let mut all = true;
                for a in status.accounts.iter().filter(|a| a.added_by.as_deref() == Some(person.as_str()) && a.state != AccountState::Paused) {
                    let pause = Command::GatewayAccountPause { account: a.id.clone(), paused: true };
                    match code.machine_command(&host, format!("gw-left-{}-{}", a.id, super::api::random_hex(6)), RELAY.into(), pause, None).await {
                        Reply::Ok => tracing::info!(account = %a.id, "an account of someone who left the org was paused"),
                        other => {
                            tracing::info!(account = %a.id, reply = ?other, "an account of someone who left is paused as the gateway's machine next connects");
                            all = false;
                        }
                    }
                }
                all
            }
            Err(e) => {
                tracing::warn!(owner = %owner_id, error = %e, "reading whether someone is still in the org");
                false
            }
        };
        if settled {
            let done = db.write(|c| -> code_sql::Result<()> {
                c.execute("DELETE FROM agent_gateway_departed WHERE owner_id = ? AND person_id = ?", params![owner_id, person])?;
                Ok(())
            });
            if let Err(e) = done {
                tracing::warn!(owner = %owner_id, error = %e, "noting someone who left settled");
            }
        }
    }
}

impl Code {
    /// `person` (a roll code owner, `own_…`) may have left the org whose roll code owner is
    /// `org` (rolld, on `org.lost`, `org.remove` and `org.leave`): when they're out of it now and
    /// it has a gateway, their keys stop at once and are revoked on the host, and the accounts
    /// they connected are paused there, now or as the host next connects. A demotion changes
    /// nothing here (their keys take the members' limits as the host next connects). An error is
    /// for the event to be tried again.
    pub fn gateway_person_left(self: &Arc<Self>, org: &str, person: &str) -> Result<()> {
        // Their own gateway, used in the org, stops with them.
        super::gateway_share::person_left(self, org, person)?;
        if role_now(self, org, person)?.is_some() || plan(self.db.sql(), org)?.is_none() {
            return Ok(());
        }
        self.db.sql().write(|c| -> Result<()> {
            c.execute(
                "INSERT INTO agent_gateway_departed (owner_id, person_id, since) VALUES (?, ?, ?) ON CONFLICT (owner_id, person_id) DO UPDATE SET since = excluded.since",
                params![org, person, now()],
            )?;
            c.execute(
                "UPDATE agent_gateway_keys SET revoked_at = coalesce(revoked_at, ?), revoke_pending = 1 WHERE owner_id = ? AND created_by = ? AND public = 1 AND revoked_at IS NULL",
                params![now(), org, person],
            )?;
            c.execute("DELETE FROM agent_gateway_holds WHERE owner_id = ? AND person_id = ?", params![org, person])?;
            c.execute("DELETE FROM agent_gateway_links WHERE owner_id = ? AND created_by = ?", params![org, person])?;
            // The org's bots' keys for the turns they asked.
            crate::bots::gateway::revoke_on(c, crate::bots::gateway::Keys::Person { owner: org, person })?;
            Ok(())
        })?;
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let (code, org) = (self.clone(), org.to_string());
            rt.spawn(async move { settle_departed(&code, &org).await });
        }
        Ok(())
    }
}
