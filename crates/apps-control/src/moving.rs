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
//! (admin on apps in the target project) moves it, either side cancels. An offer checks the old
//! owner's side only (the target's isn't the offerer's to read); accepting checks both, then
//! claims the transfer and moves the service in one write ([`crate::store::Store::accept_transfer`]):
//! what tied it to its old owner and every credential they know goes there, and it lands paused,
//! so none of its code runs with the new project's secrets until its new owner resumes it. What
//! follows the write (its instances stopped and its open streams ended, tokens that name it
//! revoked, its canvas card) can run again ([`Apps::settle_transfers`]): a repeated accept or its
//! owner's next resume finishes what a crash left, one try at a time ([`Apps::transfer_lock`]),
//! and no environment is resumed until all of it is done.

use crate::model::LinkKind;
use crate::store::{Accept, Offered, ServiceRow, Transfer};
use crate::{Apps, Audit, Code, Error, Result};
use serde_json::{Value, json};
use std::sync::Arc;

/// How long an offered transfer waits for its target's answer.
pub const TRANSFER_DAYS: i64 = 7;

/// Refuses taking `svc` out of a project a guardrail names (docs/permissions.md, "Guardrails"),
/// from where it is now: rolld's gate asked before the request ran, and the write that moves it
/// takes it only from the project read here.
fn fixed_in(fixed: &roll_auth::Fixed, svc: &ServiceRow, target: &str) -> Result<()> {
    match fixed.out_of("apps", &svc.id, std::slice::from_ref(&svc.project), &[target.to_string()]) {
        Some(s) => Err(Error::Forbidden(s.refusal(&svc.name))),
        None => Ok(()),
    }
}

impl Apps {
    /// What keeps `service` in its project, each named: on its own side (`own`), and in the
    /// `target` project when one is given (`there`). `transfer`: to another owner, where links
    /// and `roll://` references are dropped rather than refused, and open previews hold it.
    async fn move_blockers(self: &Arc<Self>, service: &ServiceRow, target: Option<&str>, transfer: bool) -> Result<Holds> {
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
        // A preview's environment is its pull request's, in its old owner's repo: it doesn't travel.
        let previews = envs.iter().filter(|e| e.ephemeral).count();
        if transfer && previews > 0 {
            why.push(format!("{previews} open preview environment{} (close them first)", if previews == 1 { "" } else { "s" }));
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
        let mut there = Vec::new();
        if let Some(target) = target {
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
            there.extend(routed.into_iter().map(|o| format!("{o}'s route there to a service named {}", service.name)));
        }
        Ok(Holds { own: why, there })
    }

    /// The live tokens that name `service` by its id ([`crate::integrations::ServiceGrants`]).
    async fn tokens_naming(self: &Arc<Self>, service: &str) -> Result<Vec<String>> {
        let Some(g) = self.service_grants.get().cloned() else { return Ok(Vec::new()) };
        let sid = service.to_string();
        tokio::task::spawn_blocking(move || g.naming(&sid)).await.map_err(|e| Error::Internal(e.to_string()))?.map_err(|e| Error::Internal(format!("reading the tokens that name it: {}", crate::outward(&e))))
    }

    /// The service's project and `target`, as the workspace has them.
    fn both_projects(&self, svc: &ServiceRow, target: &str) -> Result<(Arc<roll_workspace::Workspace>, roll_workspace::Project, roll_workspace::Project)> {
        let Some(ws) = self.deps.workspace.clone() else { return Err(Error::Conflict("this node has no projects to move a service between".into())) };
        match (ws.get(roll_workspace::Scope::All, &svc.project), ws.get(roll_workspace::Scope::All, target)) {
            (Ok(f), Ok(t)) => Ok((ws, f, t)),
            (_, Err(roll_workspace::Error::NotFound(_))) => Err(Error::NotFound(format!("no project {target}"))),
            (Err(e), _) | (_, Err(e)) => Err(crate::workspace_failed(e)),
        }
    }

    /// Whether every grant (a scoped token's, a person's session's) allows admin on apps in
    /// `project`, as making a service there takes: a rule on a service's id alone would match it in
    /// any project.
    fn admin_there(grants: [Option<&roll_auth::Grant>; 2], project: &str) -> bool {
        let there = roll_auth::scope::Resource { product: "apps".into(), id: None, project: Some(project.to_string()), ..Default::default() };
        grants.into_iter().flatten().all(|g| g.allows(&there, roll_auth::scope::Action::Admin) == roll_auth::scope::Outcome::Allow)
    }

    /// The project secrets its environments get now, by name, and the environments whose secrets
    /// can't be read now, which may get more.
    async fn project_secrets(self: &Arc<Self>, svc: &ServiceRow, envs: &[crate::store::EnvRow]) -> (std::collections::BTreeSet<String>, Vec<String>) {
        let (mut secrets, mut unread) = (std::collections::BTreeSet::new(), Vec::new());
        for e in envs {
            match self.deps.secrets.resolve(&svc.project, &e.name, &svc.id).await {
                Ok(vars) => secrets.extend(vars.into_iter().map(|v| v.name)),
                Err(why) => {
                    tracing::warn!(service = %svc.id, env = %e.name, "apps: the secrets a move leaves behind can't be read: {why:#}");
                    unread.push(e.name.clone());
                }
            }
        }
        (secrets, unread)
    }

    /// Its card and its home go from project `from` to `target` (`away`: off the old owner's
    /// canvas too). Safe to run again: a card already there stays where it is.
    fn move_card(ws: &roll_workspace::Workspace, service: &str, from: &str, target: &str, away: bool) -> std::result::Result<(), roll_workspace::Error> {
        let card = |p: &str| ws.get(roll_workspace::Scope::All, p).ok().and_then(|p| p.resources.into_iter().find(|r| r.kind == roll_workspace::Kind::Service && r.r#ref == service));
        // Where it was on the old canvas.
        let at = card(from).map_or((0.0, 0.0), |r| (r.x, r.y));
        if card(target).is_none() {
            ws.place(roll_workspace::Scope::All, target, roll_workspace::Kind::Service, service, at.0, at.1)?;
        }
        if away && card(from).is_some() {
            ws.remove(roll_workspace::Scope::All, from, roll_workspace::Kind::Service, service)?;
        }
        // What it was made through is the project it's in now.
        if roll_auth::roles::decisions::HOMES {
            ws.set_home(&roll_workspace::Actor::operator(), target, roll_workspace::Kind::Service, service, false)?;
        }
        Ok(())
    }

    /// After a move's write: its card and home go to `target`, and each live environment
    /// redeploys onto the new project's network and rules, its live deployment again, never
    /// holding later pushes (the old project's networks go when nothing runs on them, by the
    /// network sweep, never under instances still serving).
    async fn settle_move(self: &Arc<Self>, ws: &roll_workspace::Workspace, svc: &ServiceRow, envs: &[crate::store::EnvRow], target: &str) -> (Vec<Value>, Vec<Value>) {
        if let Err(e) = Self::move_card(ws, &svc.id, &svc.project, target, false) {
            tracing::warn!(service = %svc.id, error = %e, "apps: a moved service's canvas card or home didn't move");
        }
        self.status_cache.forget();
        self.changed(&svc.id);
        let mut redeployed = Vec::new();
        let mut failed = Vec::new();
        for e in envs.iter().filter(|e| e.active.is_some()) {
            let active = e.active.clone().unwrap_or_default();
            match self.rollback(&svc.id, &e.name, &active, Some("roll".into()), true, true, None).await {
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
    /// making a service there takes), not only on this service wherever it is. `who`: the same
    /// request, as roll secrets asks it: its link keys leave the old project's folders as them
    /// ([`Apps::leave_link_keys`]), and what stays is named in `left_out`, recorded to be tried
    /// again as `maker` (the same request, as roll secrets records a maker).
    #[allow(clippy::too_many_arguments)]
    pub async fn move_service(self: &Arc<Self>, id: &str, body: Value, grants: [Option<&roll_auth::Grant>; 2], who: crate::integrations::Asker<'_>, actor: Option<String>, maker: Option<String>, fixed: &roll_auth::Fixed) -> Result<Value> {
        let target = body["project"].as_str().filter(|p| !p.is_empty()).ok_or_else(|| Error::BadRequest("project is the project to move it to".into()))?.to_string();
        let sid = id.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        if svc.project == target {
            return Err(Error::Conflict(format!("{} is already in that project", svc.name)));
        }
        fixed_in(fixed, &svc, &target)?;
        let (ws, from, to) = self.both_projects(&svc, &target)?;
        if from.owner != to.owner {
            return Err(Error::Forbidden("a service moves only to another project of the same owner: offer it to another owner's (POST …/transfer)".into()));
        }
        if !Self::admin_there(grants, &target) {
            return Err(Error::Forbidden(format!("moving it needs admin on apps in {}", to.name)));
        }
        let holds = self.move_blockers(&svc, Some(&target), false).await?;
        let blockers: Vec<String> = holds.own.into_iter().chain(holds.there).collect();
        if !blockers.is_empty() {
            return Err(Error::Refused(Code::MoveBlocked, format!("{} can't move while it has {}: remove them, move it, then set them up in {}", svc.name, blockers.join("; "), to.name)));
        }
        // Its environments' secrets are its project's: after the move they're the target's.
        // Named first, and moved only when the caller says so.
        let sid = svc.id.clone();
        let envs = self.db(move |s| s.environments(&sid)).await?;
        let (secrets, unread) = self.project_secrets(&svc, &envs).await;
        if !(secrets.is_empty() && unread.is_empty()) && body["secrets"] != "switch" {
            let names = secrets.into_iter().chain(unread.iter().map(|e| format!("those of {e}, which can't be read now"))).collect::<Vec<_>>().join(", ");
            return Err(Error::Refused(Code::SecretsSwitch, format!(
                "its environments get {}'s secrets {names}: after the move they get {}'s of those names, or none (move with {{\"secrets\": \"switch\"}} to go ahead)",
                from.name, to.name
            )));
        }
        // While the old project still stands for it: once it's moved, nothing reaches its folders
        // there through it.
        let left_out = self.leave_link_keys(&svc, who).await?;
        let (sid, old, new, name) = (svc.id.clone(), svc.project.clone(), target.clone(), svc.name.clone());
        let entry = Audit::service("service.moved", &svc.id, "", actor, json!({ "from": svc.project, "to": target, "left_out": left_out }));
        self.audited([entry], move |s| s.move_service(&sid, &old, &new, &name, maker.as_deref())).await?;
        // Its lines go to its new project's drains from here.
        self.services_moved.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.drains_wanted().await;
        let seeded = self.drop_moved_seeded(&svc.id, &envs).await;
        let envs: Vec<_> = envs.into_iter().filter(|e| !seeded.contains(&e.name)).collect();
        let (redeployed, failed) = self.settle_move(&ws, &svc, &envs, &target).await;
        self.drop_builders_if_empty(&svc.project).await;
        let mut answer = json!({ "id": svc.id, "project": target, "redeployed": redeployed, "failed": failed });
        if !left_out.is_empty() {
            answer["left_out"] = json!(left_out);
        }
        Ok(answer)
    }

    /// `POST /v1/apps/services/{id}/transfer {project}`: offer it to a project of another owner,
    /// for [`TRANSFER_DAYS`]. What holds it on its own side holds it here, named: the offerer
    /// may read that. What would hold it in the target project is the accept's to check, for
    /// someone who may read that project. `maker`: the offerer, as roll secrets records a maker:
    /// the service's link keys leave its old project's folders as them once it's accepted.
    pub async fn offer_transfer(self: &Arc<Self>, id: &str, body: Value, actor: Option<String>, maker: Option<String>) -> Result<Transfer> {
        let target = body["project"].as_str().filter(|p| !p.is_empty()).ok_or_else(|| Error::BadRequest("project is the project to offer it to".into()))?.to_string();
        let sid = id.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let (_, from, to) = self.both_projects(&svc, &target)?;
        if from.owner == to.owner {
            return Err(Error::Conflict(format!("{} has the same owner as {}: move it instead (POST …/move)", to.name, from.name)));
        }
        let mut blockers = self.move_blockers(&svc, None, true).await?.own;
        // A rule on its id matches it in any project: such a token would go with it.
        let tokens = self.tokens_naming(&svc.id).await?;
        if !tokens.is_empty() {
            blockers.push(format!("tokens that name it by its id, which would still reach it there ({}): revoke them, or narrow them to this project", tokens.join(", ")));
        }
        if !blockers.is_empty() {
            return Err(Error::Refused(Code::MoveBlocked, format!("{} can't be offered while it has {}: remove them first", svc.name, blockers.join("; "))));
        }
        let now = self.db(|s| s.now()).await?;
        let t = Transfer {
            id: crate::model::new_id("trf"),
            service: svc.id.clone(),
            service_name: svc.name.clone(),
            from_project: svc.project.clone(),
            to_project: target,
            by: actor.clone(),
            offered_by: maker,
            created_at: now,
            expires_at: now + TRANSFER_DAYS * 86_400_000,
            state: "pending".into(),
            decided_by: None,
            decided_at: None,
            settling: false,
            stopped: false,
            revoked: false,
            offered: None,
        };
        let row = t.clone();
        let entry = Audit::service("service.transfer_offered", &svc.id, "", actor, json!({ "transfer": t.id, "to": t.to_project }));
        self.audited([entry], move |s| s.offer_transfer(&row)).await?;
        Ok(t)
    }

    /// `GET …/services/{id}/transfers` (`service`), or a project's either way (`project`). A
    /// pending one says what it offers ([`Offered`]): whoever decides on it reads where its code
    /// comes from and which environments would get their project's secrets.
    pub async fn transfers(self: &Arc<Self>, service: Option<&str>, project: Option<&str>) -> Result<Vec<Transfer>> {
        let (s, p) = (service.map(str::to_string), project.map(str::to_string));
        self.db(move |st| {
            if let Some(s) = &s {
                st.service(s)?;
            }
            let mut all = st.transfers(s.as_deref(), p.as_deref())?;
            for t in all.iter_mut().filter(|t| t.state == "pending") {
                if let Ok(svc) = st.service(&t.service) {
                    t.offered = Some(Offered { source: svc.source, environments: st.environments(&t.service)?.into_iter().map(|e| e.name).collect() });
                }
            }
            Ok(all)
        })
        .await
    }

    /// `POST /v1/apps/transfers/{tid}/cancel`: either side, while it's pending.
    pub async fn cancel_transfer(self: &Arc<Self>, tid: &str, actor: Option<String>) -> Result<Transfer> {
        let i = tid.to_string();
        let now = self.db(move |s| s.transfer(&i)).await?;
        let entry = Audit::service("service.transfer_cancelled", &now.service, "", actor.clone(), json!({ "transfer": now.id, "to": now.to_project }));
        let (t, by) = (tid.to_string(), actor);
        self.audited([entry], move |s| s.cancel_transfer(&t, by.as_deref())).await
    }

    /// `POST /v1/apps/transfers/{tid}/accept`, on the service's owner. `grants`: a scoped token's
    /// and a person's session's, each of which must allow admin on apps in the project it's
    /// offered to (rolld's gate checks it by the transfer too; a rule on the service alone, its
    /// old owner's, never reaches it). Both sides are checked; then one write claims it, moves
    /// the service and pauses it ([`crate::store::Store::accept_transfer`]), and what follows is
    /// [`Apps::settle_transfers`], before the answer. One accepted whose after-steps didn't
    /// finish is finished by accepting it again, and answers what it answered; once they're
    /// done, accepting it again is a 409 as for any transfer that isn't pending. The service's
    /// link keys leave its old project's folders right after the write, as whoever offered it,
    /// else as `who`, the same request ([`Apps::leave_moved_link_keys`]).
    pub async fn accept_transfer(self: &Arc<Self>, tid: &str, grants: [Option<&roll_auth::Grant>; 2], who: crate::integrations::Asker<'_>, actor: Option<String>, fixed: &roll_auth::Fixed) -> Result<Value> {
        let t = tid.to_string();
        let t = self.db(move |s| s.transfer(&t)).await?;
        if !Self::admin_there(grants, &t.to_project) {
            return Err(Error::Forbidden("accepting it needs admin on apps in the project it's offered to".into()));
        }
        // From here to the answer nothing else finishes it or resumes one of its environments:
        // read again, as another accept may have gone first.
        let lock = self.transfer_lock(&t.service);
        let _one = lock.lock().await;
        let id = t.id.clone();
        let t = self.db(move |s| s.transfer(&id)).await?;
        if t.settling {
            self.settle_locked(&t.id).await?;
            let id = t.id.clone();
            return Ok(self.db(move |s| s.transfer_result(&id)).await?.unwrap_or_else(|| json!({ "id": t.service, "project": t.to_project, "transfer": t.id })));
        }
        if t.state != "pending" {
            return Err(Error::Refused(Code::Stale, format!("that transfer is {}", t.state)));
        }
        let sid = t.service.clone();
        let svc = match self.db(move |s| s.service(&sid)).await {
            Err(Error::NotFound(_)) => return Err(Error::Refused(Code::Stale, format!("{} was deleted since it was offered", t.service_name))),
            r => r?,
        };
        if svc.project != t.from_project {
            return Err(Error::Refused(Code::Stale, format!("{} moved since it was offered", svc.name)));
        }
        fixed_in(fixed, &svc, &t.to_project)?;
        let (_, from, to) = self.both_projects(&svc, &t.to_project)?;
        if from.owner == to.owner {
            return Err(Error::Conflict(format!("{} has the same owner as {} now: move it instead", to.name, from.name)));
        }
        // What holds it in this project is said; what holds it on its old owner's side is theirs
        // to read, so it's counted here and named when they offer it again.
        let holds = self.move_blockers(&svc, Some(&t.to_project), true).await?;
        let mut blockers = holds.there;
        if !holds.own.is_empty() {
            blockers.push(format!("{} on its owner's side since it was offered (they see what when they offer it again)", plural(holds.own.len(), "thing")));
        }
        let tokens = self.tokens_naming(&svc.id).await?.len();
        if tokens > 0 {
            blockers.push(format!("{} that name it by its id, which would still reach it here (whoever made them revokes or narrows them)", plural(tokens, "token")));
        }
        if !blockers.is_empty() {
            return Err(Error::Refused(Code::MoveBlocked, format!("{} can't move while it has {}", svc.name, blockers.join("; "))));
        }
        let sid = svc.id.clone();
        let envs = self.db(move |s| s.environments(&sid)).await?;
        let (secrets, unread) = self.project_secrets(&svc, &envs).await;
        let secrets: Vec<String> = secrets.into_iter().collect();
        let (t2, by, svc2) = (t.clone(), actor.clone(), svc.clone());
        let mut done = self.db(move |s| s.accept_transfer(&Accept { id: &t2.id, by: by.as_deref(), offered_by: t2.offered_by.as_deref(), service: &svc2.id, from: &svc2.project, to: &t2.to_project, name: &svc2.name, secrets: &secrets, unread: &unread })).await?;
        // Its link keys out of the old project's folders only now that the move is in (a write
        // refused above leaves them, and the credentials it runs on, as they were), and while that
        // project still stands for it: its home moves with its card, in the after-steps.
        let kept = self.leave_moved_link_keys(&svc.id, &svc.project, who).await;
        if !kept.is_empty() {
            let (tid, from, sid) = (t.id.clone(), svc.project.clone(), svc.id.clone());
            done.answer = self.db(move |s| s.transfer_keys_left(&tid, &sid, &from, &kept)).await?;
        }
        for holder in &done.holders {
            self.changed(holder);
        }
        // Its lines go to its new project's drains from here, never its old one's.
        self.services_moved.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.drains_wanted().await;
        // Its entries as drains read them (best effort, as drains are; the trail has them).
        let line = |text: String| crate::logs::LogLine { t: code_sql::now_ms(), stream: crate::logs::Stream::System, instance: None, deployment: None, text, level: None, trace: None };
        self.logs.to_drains(&format!("audit:{}/", svc.id), line(json!({ "event": "audit.service.transferred", "data": { "transfer": t.id, "service": svc.id, "from": svc.project, "to": t.to_project, "actor": actor } }).to_string()));
        self.settle_locked(&t.id).await?;
        Ok(done.answer)
    }

    /// What follows an accepted transfer's write, each step safe to run again, the transfer
    /// settled only once every one is done (so an error here leaves it for the next try: a
    /// repeated accept, a resume of one of its environments, or [`Apps::settle_transfers`] when
    /// its owner node resumes it):
    /// nothing of the service runs and nobody still follows it ([`Apps::stop_transferred`];
    /// once, so what its new owner starts later stays up); tokens that name it by its id, made
    /// since the accept looked, are revoked (once too: one its new owner makes later is theirs);
    /// its card and home go to the new project.
    /// One try at a time: the caller holds the service's [`Apps::transfer_lock`], and the
    /// transfer is read again here, so a try that waited for another does only what's left.
    async fn settle_locked(self: &Arc<Self>, tid: &str) -> Result<()> {
        let id = tid.to_string();
        let t = self.db(move |s| s.transfer(&id)).await?;
        if !t.settling {
            return Ok(());
        }
        let service = t.service.as_str();
        if !t.stopped {
            self.stop_transferred(service).await?;
            let id = t.id.clone();
            self.db(move |s| s.transfer_stopped(&id)).await?;
        }
        // A token made to name it after the accept looked: revoked, never left to follow it.
        if !t.revoked {
            if let Some(g) = self.service_grants.get().cloned() {
                let (sid, why) = (t.service.clone(), format!("named service {} by its id as it went to another owner ({})", t.service, t.id));
                let n = tokio::task::spawn_blocking(move || g.revoke_naming(&sid, &why)).await.map_err(|e| Error::Internal(e.to_string()))?.map_err(|e| Error::Internal(format!("revoking the tokens that name it: {}", crate::outward(&e))))?;
                if n > 0 {
                    tracing::warn!(service, transfer = %t.id, revoked = n, "apps: tokens naming a transferred service by its id were made as it was accepted: revoked");
                }
            }
            let id = t.id.clone();
            self.db(move |s| s.transfer_revoked(&id)).await?;
        }
        // Its card, unless its new owner has moved it on since.
        let sid = t.service.clone();
        let still_there = self.db(move |s| s.service_any(&sid)).await.is_ok_and(|(s, _)| s.project == t.to_project);
        if let Some(ws) = self.deps.workspace.clone().filter(|_| still_there) {
            let (sid, from, to) = (t.service.clone(), t.from_project.clone(), t.to_project.clone());
            tokio::task::spawn_blocking(move || Self::move_card(&ws, &sid, &from, &to, true))
                .await
                .map_err(|e| Error::Internal(e.to_string()))?
                .map_err(crate::workspace_failed)?;
        }
        // What this node remembered of it: hostnames, settings, the old project's status page.
        self.hosts_changed();
        self.settings_changed();
        self.status_cache.forget();
        self.changed(service);
        // Its links' credentials and its environments' branches were queued in the write: now,
        // not only at the next pass (which tries again whatever fails here).
        if let Ok(now) = self.db(|s| s.now()).await {
            self.revoke_pass(now).await;
        }
        self.retry_orphan_branches().await;
        self.drop_builders_if_empty(&t.from_project).await;
        let id = t.id.clone();
        self.db(move |s| s.settle_transfer(&id)).await?;
        Ok(())
    }

    /// The stop step of an accepted transfer: nobody who followed the service still does (log
    /// follows of every kind, its change events, shells, tunnels: opened by its old owner's
    /// people, they'd read what its new owner's instances print and who visits them); nothing
    /// queued builds or goes live behind it; nothing that ran keeps running, with the old
    /// project's secrets it held. An error (a deploy that wouldn't cancel, an instance the
    /// runtime still lists) leaves it not stopped, for the next try.
    async fn stop_transferred(self: &Arc<Self>, service: &str) -> Result<()> {
        self.end_streams_of(service);
        // What this node remembers of each environment is what the write left: paused, before
        // anything is stopped, so a request in between wakes nothing.
        let sid = service.to_string();
        let envs = self.db(move |s| s.environments(&sid)).await?;
        for e in &envs {
            if let Some(l) = self.lives.lock().get(&crate::env_key(service, &e.name)).cloned() {
                l.set_paused(e.paused);
            }
        }
        let sid = service.to_string();
        for d in self.db(move |s| s.pending_deployments(&sid)).await? {
            // One that finished in between is a 409: the read below says whether any is left.
            if let Err(e) = self.cancel(service, &d.environment, &d.id).await {
                tracing::warn!(service, deployment = %d.id, error = %e, "apps: a transferred service's deploy didn't cancel");
            }
        }
        let sid = service.to_string();
        let left = self.db(move |s| s.pending_deployments(&sid)).await?;
        if !left.is_empty() {
            return Err(Error::Unavailable(format!("{} of its deploys didn't cancel; try again in a moment", left.len())));
        }
        for e in &envs {
            let runs: Vec<String> = self.running_runs.lock().iter().filter(|(_, (s, en))| s == service && *en == e.name).map(|(id, _)| id.clone()).collect();
            for id in runs {
                if let Some(c) = self.cancels.lock().get(&id) {
                    c.cancel();
                }
            }
            self.teardown_live(service, &e.name).await;
            self.live(service, &e.name).set_paused(e.paused);
            self.set_access_cache(service, &e.name, None);
        }
        // Whatever the runtime still has of it goes, and is seen gone: a removal that failed
        // (it says nothing) never counts as stopped.
        let mut left = self.deps.runtime.list(Some(service)).await;
        for round in 0..5 {
            if left.is_empty() {
                break;
            }
            if round > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            for name in &left {
                self.deps.runtime.remove(name).await;
            }
            left = self.deps.runtime.list(Some(service)).await;
        }
        if !left.is_empty() {
            return Err(Error::Unavailable(format!("{} of what ran before it moved couldn't be removed; try again in a moment", plural(left.len(), "instance"))));
        }
        Ok(())
    }

    /// A service this node owns now: its accepted transfers whose after-steps a crash left (the
    /// write was in, the answer never went) are finished first ([`Apps::resume_service`]), so
    /// nothing that ran with its old project's secrets is kept or started again.
    pub(crate) async fn settle_transfers(self: &Arc<Self>, service: &str) {
        let lock = self.transfer_lock(service);
        let _one = lock.lock().await;
        self.settle_transfers_locked(service).await;
    }

    /// [`Apps::settle_transfers`], for a caller that holds the service's [`Apps::transfer_lock`]
    /// (an environment about to be resumed, [`Apps::pause_env`]).
    pub(crate) async fn settle_transfers_locked(self: &Arc<Self>, service: &str) {
        let sid = service.to_string();
        for t in self.db(move |s| s.unsettled_transfers(&sid)).await.unwrap_or_default() {
            if let Err(e) = self.settle_locked(&t.id).await {
                tracing::warn!(service, transfer = %t.id, error = %e, "apps: an accepted transfer's after-steps didn't finish: tried again when it's accepted again or resumed");
            }
        }
    }
}

/// What holds a service where it is ([`Apps::move_blockers`]).
struct Holds {
    /// On its own side: its project's other services, its own environments.
    own: Vec<String>,
    /// In the project it would go to.
    there: Vec<String>,
}

/// `2 tokens`, `1 token`.
fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}
