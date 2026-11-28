//! Moving a service to another project (Render's, Vercel's and Heroku's transfers; docs/apps/
//! README.md, "Moving a service"): `POST /v1/apps/services/{id}/move {project}`, to another
//! project of the same owner. What only means something in its old project is refused first,
//! named: links either way (their credentials were made for this project's consumer), routes
//! either way (by name in the old project), `roll://` references (the old project's secrets), a
//! private network and running sandboxes (on the old project's network). Then, in one write, what
//! it used so far stays the old project's (as when a service is deleted), it joins the new
//! project, and its canvas card moves; every live environment then redeploys its live deployment
//! (a rollback to itself) onto the new project's network and rules (its signing rule, egress,
//! spend limits), and the old project's networks it was the last on go.
//!
//! Moving one to another owner's project (Heroku's `apps:transfer`, Vercel's and Railway's
//! transfers; README, "Moving to another owner") takes the receiving side's consent: `POST
//! …/services/{id}/transfer {project}` offers it for a week, `POST /v1/apps/transfers/{tid}/accept`
//! (admin on apps in the target project) moves it, either side cancels. Accepting checks again
//! what an offer checked, then claims the transfer and moves the service in one write; links
//! either way and `roll://` references are dropped there, not refused, and named, its project
//! secrets are named and never copied, and its custom domains go back to pending for the new owner
//! to verify again.

use crate::model::LinkKind;
use crate::store::{ServiceRow, Transfer};
use crate::{Apps, Error, Result};
use serde_json::{Value, json};
use std::sync::Arc;

/// How long an offered transfer waits for its target's answer.
pub const TRANSFER_DAYS: i64 = 7;

impl Apps {
    /// What keeps `service` in its project: each named, or none. `transfer`: to another owner,
    /// where links and `roll://` references are dropped rather than refused.
    async fn move_blockers(self: &Arc<Self>, service: &ServiceRow, target: &str, transfer: bool) -> Result<Vec<String>> {
        let (sid, project) = (service.id.clone(), service.project.clone());
        let (own_links, others, envs) = self.db(move |s| Ok((s.links(&sid)?, s.services(Some(&project))?, s.environments(&sid)?))).await?;
        let mut why = Vec::new();
        for (kind, r, _) in own_links.iter().filter(|_| !transfer) {
            why.push(format!("its link to {} {r}", kind.as_str()));
        }
        for o in others.iter().filter(|o| o.id != service.id) {
            let oid = o.id.clone();
            let (links, oenvs) = self.db(move |s| Ok((s.links(&oid)?, s.environments(&oid)?))).await?;
            if !transfer && links.iter().any(|(k, r, _)| *k == LinkKind::Service && r == &service.id) {
                why.push(format!("{}'s link to it", o.name));
            }
            if oenvs.iter().any(|e| e.routes.iter().any(|r| r.service == service.name)) {
                why.push(format!("{}'s route to it", o.name));
            }
        }
        for e in &envs {
            if !e.routes.is_empty() {
                why.push(format!("its {} routes to other services", e.name));
            }
            let (sid, en) = (service.id.clone(), e.name.clone());
            let (vars, peering, sandboxes) = self.db(move |s| Ok((s.variables(&sid, &en)?, s.peering(&sid, &en)?, s.sandboxes(Some(&sid), Some(&en), None)?))).await?;
            let refs: Vec<&String> = vars.iter().filter(|(_, v)| crate::model::secret_ref_env(v).is_some()).map(|(k, _)| k).collect();
            if !refs.is_empty() && !transfer {
                why.push(format!("its {} variables {} (roll:// references to this project's secrets)", e.name, refs.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", ")));
            }
            if peering.is_some() {
                why.push(format!("its {} private network", e.name));
            }
            if !sandboxes.is_empty() {
                why.push(format!("{} running sandboxes in {}", sandboxes.len(), e.name));
            }
        }
        let sid = service.id.clone();
        if !transfer && self.db(move |s| s.git_login(&sid)).await?.is_some_and(|l| l.secret.as_deref().is_some_and(|s| s.starts_with("roll://"))) {
            why.push("its Git login's roll:// secret".into());
        }
        // Routes in the target project that name a service of its name would start sending to it.
        let (t, n) = (target.to_string(), service.name.clone());
        let routed: Vec<String> = self
            .db(move |s| {
                let mut out = Vec::new();
                for o in s.services(Some(&t))? {
                    if s.environments(&o.id)?.iter().any(|e| e.routes.iter().any(|r| r.service == n)) {
                        out.push(o.name);
                    }
                }
                Ok(out)
            })
            .await?;
        why.extend(routed.into_iter().map(|o| format!("{o}'s route there to a service named {}", service.name)));
        Ok(why)
    }

    /// The service's project and `target`, as the workspace has them.
    fn both_projects(&self, svc: &ServiceRow, target: &str) -> Result<(Arc<roll_workspace::Workspace>, roll_workspace::Project, roll_workspace::Project)> {
        let Some(ws) = self.deps.workspace.clone() else { return Err(Error::Conflict("this node has no projects to move a service between".into())) };
        match (ws.get(roll_workspace::Scope::All, &svc.project), ws.get(roll_workspace::Scope::All, target)) {
            (Ok(f), Ok(t)) => Ok((ws, f, t)),
            (_, Err(roll_workspace::Error::NotFound(_))) => Err(Error::NotFound(format!("no project {target}"))),
            (Err(e), _) | (_, Err(e)) => Err(Error::Internal(e.to_string())),
        }
    }

    /// Whether every grant (a scoped token's, a person's session's) allows admin on apps in
    /// `project`, as making a service there takes: a rule on a service's id alone would match it in
    /// any project.
    fn admin_there(grants: [Option<&roll_auth::Grant>; 2], project: &str) -> bool {
        let there = roll_auth::scope::Resource { product: "apps".into(), id: None, project: Some(project.to_string()), ..Default::default() };
        grants.into_iter().flatten().all(|g| g.allows(&there, roll_auth::scope::Action::Admin) == roll_auth::scope::Outcome::Allow)
    }

    /// The project secrets its environments get now, by name.
    async fn project_secrets(self: &Arc<Self>, svc: &ServiceRow, envs: &[crate::store::EnvRow]) -> std::collections::BTreeSet<String> {
        let mut secrets = std::collections::BTreeSet::new();
        for e in envs {
            if let Ok(vars) = self.deps.secrets.resolve(&svc.project, &e.name, &svc.id).await {
                secrets.extend(vars.into_iter().map(|v| v.name));
            }
        }
        secrets
    }

    /// An incident its checks opened ends on the old project's status page.
    async fn end_incidents(self: &Arc<Self>, svc: &ServiceRow, envs: &[crate::store::EnvRow]) {
        for e in envs {
            for c in &e.checks {
                if self.check_states_of(&svc.id, &e.name, std::slice::from_ref(c)).first().is_some_and(|st| st.up == Some(false)) {
                    self.status_incident(&svc.id, crate::status_page::check_key(&svc.id, &e.name, &c.name), false).await;
                }
            }
        }
    }

    /// After the move's write: its card and home go to `target` (`away`: off the old owner's
    /// canvas too), and each live environment redeploys onto the new project's network and rules,
    /// its live deployment again, never holding later pushes (the old project's networks go when
    /// nothing runs on them, by the network sweep, never under instances still serving).
    async fn settle_move(self: &Arc<Self>, ws: &roll_workspace::Workspace, svc: &ServiceRow, envs: &[crate::store::EnvRow], target: &str, away: bool) -> (Vec<Value>, Vec<Value>) {
        // Where it was on the old canvas.
        let at = ws.get(roll_workspace::Scope::All, &svc.project).ok().and_then(|p| p.resources.into_iter().find(|r| r.kind == roll_workspace::Kind::Service && r.r#ref == svc.id)).map_or((0.0, 0.0), |r| (r.x, r.y));
        if let Err(e) = ws.place(roll_workspace::Scope::All, target, roll_workspace::Kind::Service, &svc.id, at.0, at.1) {
            tracing::warn!(service = %svc.id, error = %e, "apps: a moved service's canvas card didn't move");
        }
        if away && let Err(e) = ws.remove(roll_workspace::Scope::All, &svc.project, roll_workspace::Kind::Service, &svc.id) {
            tracing::debug!(service = %svc.id, error = %e, "apps: a transferred service had no card on its old canvas");
        }
        // What it was made through is the project it's in now.
        if roll_auth::roles::decisions::HOMES
            && let Err(e) = ws.set_home(&roll_workspace::Actor::operator(), target, roll_workspace::Kind::Service, &svc.id, false)
        {
            tracing::warn!(service = %svc.id, error = %e, "apps: a moved service's home didn't move");
        }
        self.changed(&svc.id);
        let mut redeployed = Vec::new();
        let mut failed = Vec::new();
        for e in envs.iter().filter(|e| e.active.is_some()) {
            let active = e.active.clone().unwrap_or_default();
            match self.rollback(&svc.id, &e.name, &active, Some("roll".into()), true, true).await {
                Ok(d) => {
                    let (sid, en, did) = (svc.id.clone(), e.name.clone(), d.id.clone());
                    let _ = self.db(move |s| s.clear_hold_if(&sid, &en, &did)).await;
                    redeployed.push(json!({ "environment": e.name, "deployment": d.id }));
                }
                Err(err) => failed.push(json!({ "environment": e.name, "error": err.to_string() })),
            }
        }
        (redeployed, failed)
    }

    /// `POST /v1/apps/services/{id}/move {project, secrets?}`. `grants`: a scoped token's and a
    /// person's session's, each of which must allow admin on the target project's apps (what
    /// making a service there takes), not only on this service wherever it is.
    pub async fn move_service(self: &Arc<Self>, id: &str, body: Value, grants: [Option<&roll_auth::Grant>; 2], actor: Option<String>) -> Result<Value> {
        let target = body["project"].as_str().filter(|p| !p.is_empty()).ok_or_else(|| Error::BadRequest("project is the project to move it to".into()))?.to_string();
        let sid = id.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        if svc.project == target {
            return Err(Error::Conflict(format!("{} is already in that project", svc.name)));
        }
        let (ws, from, to) = self.both_projects(&svc, &target)?;
        if from.owner != to.owner {
            return Err(Error::Forbidden("a service moves only to another project of the same owner: offer it to another owner's (POST …/transfer)".into()));
        }
        if !Self::admin_there(grants, &target) {
            return Err(Error::Forbidden(format!("moving it needs admin on apps in {}", to.name)));
        }
        let blockers = self.move_blockers(&svc, &target, false).await?;
        if !blockers.is_empty() {
            return Err(Error::Conflict(format!("{} can't move while it has {}: remove them, move it, then set them up in {}", svc.name, blockers.join("; "), to.name)));
        }
        // Its environments' secrets are its project's: after the move they're the target's.
        // Named first, and moved only when the caller says so.
        let sid = svc.id.clone();
        let envs = self.db(move |s| s.environments(&sid)).await?;
        let secrets = self.project_secrets(&svc, &envs).await;
        if !secrets.is_empty() && body["secrets"] != "switch" {
            return Err(Error::Conflict(format!(
                "its environments get {}'s secrets {}: after the move they get {}'s of those names, or none (move with {{\"secrets\": \"switch\"}} to go ahead)",
                from.name,
                secrets.into_iter().collect::<Vec<_>>().join(", "),
                to.name
            )));
        }
        self.end_incidents(&svc, &envs).await;
        let (sid, old, new, name) = (svc.id.clone(), svc.project.clone(), target.clone(), svc.name.clone());
        self.db(move |s| s.move_service(&sid, &old, &new, &name)).await?;
        let (redeployed, failed) = self.settle_move(&ws, &svc, &envs, &target, false).await;
        self.audit("service.moved", &svc.id, "", actor, json!({ "from": svc.project, "to": target })).await;
        Ok(json!({ "id": svc.id, "project": target, "redeployed": redeployed, "failed": failed }))
    }

    /// `POST /v1/apps/services/{id}/transfer {project}`: offer it to a project of another owner,
    /// for [`TRANSFER_DAYS`]. What would hold it at the accept holds it here first, named.
    pub async fn offer_transfer(self: &Arc<Self>, id: &str, body: Value, actor: Option<String>) -> Result<Transfer> {
        let target = body["project"].as_str().filter(|p| !p.is_empty()).ok_or_else(|| Error::BadRequest("project is the project to offer it to".into()))?.to_string();
        let sid = id.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let (_, from, to) = self.both_projects(&svc, &target)?;
        if from.owner == to.owner {
            return Err(Error::Conflict(format!("{} has the same owner as {}: move it instead (POST …/move)", to.name, from.name)));
        }
        let blockers = self.move_blockers(&svc, &target, true).await?;
        if !blockers.is_empty() {
            return Err(Error::Conflict(format!("{} can't be offered while it has {}: remove them first", svc.name, blockers.join("; "))));
        }
        let now = self.db(|s| s.now()).await?;
        let t = Transfer {
            id: crate::model::new_id("trf"),
            service: svc.id.clone(),
            service_name: svc.name.clone(),
            from_project: svc.project.clone(),
            to_project: target,
            by: actor.clone(),
            created_at: now,
            expires_at: now + TRANSFER_DAYS * 86_400_000,
            state: "pending".into(),
            decided_by: None,
            decided_at: None,
        };
        let row = t.clone();
        self.db(move |s| s.offer_transfer(&row)).await?;
        self.audit("service.transfer_offered", &svc.id, "", actor, json!({ "transfer": t.id, "to": t.to_project })).await;
        Ok(t)
    }

    /// `GET …/services/{id}/transfers` (`service`), or a project's either way (`project`).
    pub async fn transfers(self: &Arc<Self>, service: Option<&str>, project: Option<&str>) -> Result<Vec<Transfer>> {
        let (s, p) = (service.map(str::to_string), project.map(str::to_string));
        self.db(move |st| {
            if let Some(s) = &s {
                st.service(s)?;
            }
            st.transfers(s.as_deref(), p.as_deref())
        })
        .await
    }

    /// `POST /v1/apps/transfers/{tid}/cancel`: either side, while it's pending.
    pub async fn cancel_transfer(self: &Arc<Self>, tid: &str, actor: Option<String>) -> Result<Transfer> {
        let (t, by) = (tid.to_string(), actor.clone());
        let t = self.db(move |s| s.cancel_transfer(&t, by.as_deref())).await?;
        self.audit("service.transfer_cancelled", &t.service, "", actor, json!({ "transfer": t.id, "to": t.to_project })).await;
        Ok(t)
    }

    /// `POST /v1/apps/transfers/{tid}/accept`, on the service's owner. `grants`: a scoped token's
    /// and a person's session's, each of which must allow admin on apps in the project it's
    /// offered to (rolld's gate checks it by the transfer too; a rule on the service alone, its
    /// old owner's, never reaches it). Everything the offer checked is checked again; then one
    /// write claims it and moves the service ([`crate::store::Store::accept_transfer`]).
    pub async fn accept_transfer(self: &Arc<Self>, tid: &str, grants: [Option<&roll_auth::Grant>; 2], actor: Option<String>) -> Result<Value> {
        let t = tid.to_string();
        let t = self.db(move |s| s.transfer(&t)).await?;
        if t.state != "pending" {
            return Err(Error::Conflict(format!("that transfer is {}", t.state)));
        }
        if !Self::admin_there(grants, &t.to_project) {
            return Err(Error::Forbidden("accepting it needs admin on apps in the project it's offered to".into()));
        }
        let sid = t.service.clone();
        let svc = match self.db(move |s| s.service(&sid)).await {
            Err(Error::NotFound(_)) => return Err(Error::Conflict(format!("{} was deleted since it was offered", t.service_name))),
            r => r?,
        };
        if svc.project != t.from_project {
            return Err(Error::Conflict(format!("{} moved since it was offered", svc.name)));
        }
        let (ws, from, to) = self.both_projects(&svc, &t.to_project)?;
        if from.owner == to.owner {
            return Err(Error::Conflict(format!("{} has the same owner as {} now: move it instead", to.name, from.name)));
        }
        let blockers = self.move_blockers(&svc, &t.to_project, true).await?;
        if !blockers.is_empty() {
            return Err(Error::Conflict(format!("{} can't move while it has {}: its owner removes them first", svc.name, blockers.join("; "))));
        }
        let sid = svc.id.clone();
        let envs = self.db(move |s| s.environments(&sid)).await?;
        let secrets = self.project_secrets(&svc, &envs).await;
        self.end_incidents(&svc, &envs).await;
        let (tid2, by, sid, old, new, name) = (t.id.clone(), actor.clone(), svc.id.clone(), svc.project.clone(), t.to_project.clone(), svc.name.clone());
        let gone = self.db(move |s| s.accept_transfer(&tid2, by.as_deref(), &sid, &old, &new, &name)).await?;
        // The links' own credentials, revoked now the write is in; each environment's branch of a
        // database it linked goes too.
        let mut dropped = Vec::new();
        for (holder, kind, r, minted) in &gone.links {
            if holder == &svc.id {
                dropped.push(format!("its link to {} {r}", kind.as_str()));
                for e in &envs {
                    self.drop_branches(&svc.id, &e.name, Some((*kind, r.clone()))).await;
                }
            } else {
                dropped.push(format!("{holder}'s link to it"));
                self.changed(holder);
            }
            if let Some(m) = minted {
                self.revoke_link(holder, *kind, r, &m.kept).await;
            }
        }
        dropped.extend(gone.logins.iter().cloned());
        dropped.extend(gone.hooks.iter().map(|e| format!("its {e} deploy hook")));
        dropped.extend(gone.bypass.iter().map(|e| format!("its {e} protection bypass token")));
        if let Some(repo) = &gone.repo {
            dropped.push(format!("its source, the roll code repo {repo} (it deploys with roll up until it's given one)"));
        }
        let mut left_out: Vec<String> = gone.references.iter().map(|(e, n)| format!("{e} variable {n} (a roll:// reference)")).collect();
        if !secrets.is_empty() {
            left_out.push(format!("{}'s secrets {} (it gets {}'s of those names, or none)", from.name, secrets.into_iter().collect::<Vec<_>>().join(", "), to.name));
        }
        self.settings_changed();
        let (redeployed, failed) = self.settle_move(&ws, &svc, &envs, &t.to_project, true).await;
        // Both sides: the old project's trail, and the service's (its new owner's).
        let data = json!({ "transfer": t.id, "service": svc.id, "from": svc.project, "to": t.to_project, "dropped": dropped, "left_out": left_out });
        let mut out_of = data.clone();
        out_of["project"] = json!(svc.project);
        self.audit("service.transferred_out", "", "", actor.clone(), out_of).await;
        self.audit("service.transferred", &svc.id, "", actor, data).await;
        Ok(json!({ "id": svc.id, "project": t.to_project, "transfer": t.id, "dropped": dropped, "left_out": left_out, "domains": gone.domains, "redeployed": redeployed, "failed": failed }))
    }
}
