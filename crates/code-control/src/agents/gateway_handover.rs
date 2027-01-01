//! A person's model gateway handed to an organization they run (docs/code/gateway.md, "To an
//! organization"): `POST …/gateway/move {to, org}`, `to` being one of the organization's machines.
//! It goes as any move does ([`Carry`]: sealed by the old machine to the new one, only ciphertext
//! through roll), and then it's the organization's, not the person's:
//!
//! - its plan, its address and the keys made for that address go with it, so a tool set up with one
//!   keeps working;
//! - the organization's sandboxes that used it through a share stay on it, as its own members;
//! - the person's own machines and every other organization it was shared with stop using it, now or
//!   as they next connect;
//! - an account stays its person's in it: leaving the organization pauses it there
//!   (`gateway_people.rs`).

use super::api::{live_machine, manageable};
use super::gateway::{self, Carry};
use super::{gateway_share, store};
use crate::model::{Owner, OwnerKind};
use crate::{Caller, Code, Error, Result};
use agent_proto::{GatewayMember, GatewayMoved, GatewayPlan, MachineId, TunnelTarget};
use code_sql::params;
use serde_json::json;
use std::sync::Arc;

pub(super) async fn to_org(code: &Arc<Code>, caller: &Caller, ext: &axum::http::Extensions, o: &Owner, org: &str, to: &str) -> Result<GatewayMoved> {
    if o.kind != OwnerKind::User {
        return Err(Error::Invalid(format!("{} is an organization: only a person's model access moves to another space", o.name)));
    }
    let org = manageable(code, caller, org)?;
    if org.kind != OwnerKind::Org || !gateway_share::runs(code, &o.id, &org.id)? {
        return Err(Error::Forbidden(format!("only someone who runs {} can move their model access to it", org.name)));
    }
    gateway_share::reaches(ext, &org)?;
    let db = code.db.sql();
    let p = gateway::plan(db, &o.id)?.ok_or_else(gateway::no_plan)?;
    let has_own = || Error::Conflict(format!("{} has model access of its own: remove it there first", org.name));
    if gateway::plan(db, &org.id)?.is_some() {
        return Err(has_own());
    }
    let to = live_machine(code, &org, to)?;
    let from = gateway::moving_from(db, &o.id, &p)?;
    let carry = Carry::new(code, &org, &from, &to, caller, ext);
    let imported = carry.take().await?;

    let by = carry.by.clone();
    let switched = db.write(|c| -> Result<(GatewayPlan, Vec<String>)> {
        let Some(mut p) = gateway::plan_on(c, &o.id)? else { return Err(gateway::no_plan()) };
        if p.host.0 != from.id {
            return Err(Error::Conflict("the gateway moved meanwhile".into()));
        }
        if gateway::plan_on(c, &org.id)?.is_some() {
            return Err(has_own());
        }
        let members: Vec<String> = p.members.iter().map(|m| m.machine.0.clone()).collect();
        let (stay, mut told) = gateway_share::handed_over_on(c, &o.id, &org.id, &members, &by)?;
        told.extend([o.id.clone(), org.id.clone()]);
        told.sort();
        told.dedup();
        // Each joins as it's told, or as it next connects (`gateway::member_hello`).
        p.members = stay
            .into_iter()
            .map(|m| GatewayMember { machine: MachineId(m), url: String::new(), relay: false, providers: vec![], client: None, joined_at: 0, error: None })
            .collect();
        p.host = MachineId(to.id.clone());
        p.urls.clear();
        // The notice names the machine requests go out from: choosing it is reading it.
        p.acknowledged_at = gateway::now();
        p.updated_at = gateway::now();
        // The address and its keys are the organization's from here. The rest named what the old
        // machine made for the person's machines, bots and shares.
        c.execute("DELETE FROM agent_gateway_slugs WHERE owner_id = ?", [&org.id])?;
        c.execute("UPDATE agent_gateway_slugs SET owner_id = ? WHERE owner_id = ?", params![org.id, o.id])?;
        c.execute("UPDATE agent_gateway_keys SET owner_id = ? WHERE owner_id = ? AND public = 1 AND org_id IS NULL AND revoked_at IS NULL", params![org.id, o.id])?;
        c.execute("DELETE FROM agent_gateway_keys WHERE owner_id = ?", [&o.id])?;
        c.execute("UPDATE agent_gateway_links SET owner_id = ? WHERE owner_id = ?", params![org.id, o.id])?;
        c.execute("DELETE FROM bot_gateway_clients WHERE coalesce(gateway_id, owner_id) = ?", [&o.id])?;
        c.execute("DELETE FROM agent_gateway_plans WHERE owner_id = ?", [&o.id])?;
        gateway::save_on(c, &org.id, &p)?;
        gateway::unretire_on(c, &to.id)?;
        crate::bots::audit(c, &org.id, None, &by, "gateway.moved_here", &json!({ "from": o.id, "host": to.id }))?;
        Ok((p, told))
    });
    let (plan, told) = match switched {
        Ok(s) => s,
        Err(e) => {
            carry.undo(true).await;
            return Err(e);
        }
    };
    // Another person's gateway the organization used until now.
    gateway_share::end_for_own(code, &org.id, &by)?;
    code.agents.tunnels.close_owner(code, &o.id, TunnelTarget::Gateway, None, "the gateway moved to an organization");
    code.gateway_looked_at(&o.id);
    for owner in told {
        let code = code.clone();
        tokio::spawn(async move { gateway_share::kick(&code, &owner).await });
    }
    for m in p.members.iter().filter(|m| m.relay && code.agents.online(&m.machine.0)) {
        if let Some(row) = store::machine(db, &m.machine.0)?.filter(|r| r.owner_id == o.id && !r.revoked) {
            gateway::close_forward(code, &row, &by, &carry.move_id).await;
        }
    }
    let wiped = gateway::forget_old(code, o, &from, &carry).await?;
    let plan = gateway::plan(db, &org.id)?.unwrap_or(plan);
    Ok(GatewayMoved { plan: gateway::with_url(code, plan), left: imported.left, wiped })
}
