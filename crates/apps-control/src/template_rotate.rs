//! A template's password rotated in place (docs/apps/README.md, "Rotating a template's password";
//! RDS's and Atlas' rotation, Render's credentials): `POST …/environments/{env}/template/rotate`.
//! The image reads its `*_PASSWORD` variables on its first start only, so a new value alone
//! changes what links hand out, not the server. A rotation changes the server first, in the
//! running instance, with the new password in the command's environment (never its command line):
//!
//! - **MySQL** holds two passwords for one user (dual passwords): the link's user gets the new one
//!   beside the old (`RETAIN CURRENT PASSWORD`), and the old one is discarded later.
//! - **MongoDB and RabbitMQ** hold one, so a second user is made like the first (its roles, or its
//!   tags and permissions), `app` and `app_2` taking turns, and the first is dropped later. A
//!   service made before it had an app user gets one (MongoDB's `readWrite` on the app's database,
//!   RabbitMQ's every permission on the vhost and no tags) and keeps its administrator, which links
//!   stop getting.
//!
//! Then the new password (and user) is stored, sealed, where the service's variables are (its
//! roll secrets folder once they moved), and every service that links it in the environment is
//! redeployed and followed. The old password is revoked by [`Apps::revoke_pass`] once nothing
//! made before the rotation runs in any of them ([`Apps::holding_in`]), so no instance loses its
//! database midway. One rotation waits at a time: a second is a 409 until the first's old password
//! is revoked. What's left to do is a [`Pending`] in the store, so a restart finishes it.
//!
//! The same key is claimed by whatever else changes the server's users ([`Busy`]: the app user
//! made after a deploy, the server set to the variables after a volume restore), so none of them
//! runs beside a rotation.

use crate::model::{InstanceState, LinkKind};
use crate::rotate::Redeployed;
use crate::template::{Template, sql_quoted};
use crate::{Apps, Audit, Code, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

/// How long a rotation stopped between the server and the store waits before the pass finishes
/// or undoes it (a rotation still going is never that slow to store).
const STALE_MS: i64 = 10 * 60_000;

/// What a rotation left to do, kept in `state` (no secret: the new password's hash only).
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pending {
    /// The user links hand out from it on.
    user: String,
    /// The user dropped once nothing holds the old password (a swap); none for MySQL, whose old
    /// password is discarded, nor for MongoDB's first app user (root stays).
    drop: Option<String>,
    /// The new password was stored (false: the rotation is between the server and the store).
    stored: bool,
    /// Deployments made up to then may hold the old password (the database's clock).
    at: i64,
    /// SHA-256 of the new password: whether it was stored, when a rotation stopped midway.
    hash: String,
    /// Failed revocations, and when the next try is due.
    #[serde(default)]
    tries: u32,
    #[serde(default)]
    next: i64,
}

const KEY: &str = "template-rotation:";

/// The server's users being changed by something other than a rotation, under the rotation's key
/// ([`KEY`]): `what` it is, from `at`. One a process left behind goes after [`STALE_MS`].
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Busy {
    busy: String,
    at: i64,
}

/// A template's volume restored, its server still to be set to the variables
/// ([`Apps::template_converge`]): the environment the backup came from, and failed tries.
const CONVERGE: &str = "template-converge:";
/// Failed tries after which a converge stops (it's in the environment's log): the source's
/// administrator password it holds goes with it.
const CONVERGE_TRIES: u32 = 8;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Converge {
    /// Its own: two restores from one source are two records.
    #[serde(default)]
    id: String,
    from: String,
    /// Another environment's backup: that environment's administrator and password when the
    /// restorer was checked, sealed ([`source_aad`]); never resolved again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(default)]
    tries: u32,
    #[serde(default)]
    next: i64,
}

fn source_aad(service: &str, env: &str, id: &str) -> String {
    format!("template-converge:{service}/{env}:{id}")
}

fn key(service: &str, env: &str) -> String {
    format!("{KEY}{service}/{env}")
}

/// How long the `tries`th failed try waits for the next: twice as long each time, an hour at most.
fn backoff(tries: u32) -> i64 {
    (10_000i64 << tries.min(9)).min(3_600_000)
}

fn hash(password: &str) -> String {
    use roll_crypto::sha2::Digest;
    hex::encode(roll_crypto::sha2::Sha256::digest(password.as_bytes()))
}

/// What a rotation did.
#[derive(Clone, Debug, Serialize)]
pub struct TemplateRotation {
    pub template: &'static str,
    /// The user links get now (MySQL's and RabbitMQ's alternate with each rotation but MySQL's).
    pub user: String,
    /// The linked services' redeploys, followed until they settled.
    pub deployments: Vec<LinkedRedeploy>,
    /// Linked services that weren't redeployed, and why: they run with the old password, which is
    /// revoked only after their next deploy.
    pub waiting: Vec<String>,
    /// Every redeploy is live (false: one is still going, waits for an approval, or failed).
    pub live: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct LinkedRedeploy {
    pub service: String,
    #[serde(flatten)]
    pub deployment: Redeployed,
}

impl Apps {
    /// `POST …/environments/{env}/template/rotate`, on a task of its own: the request waits for
    /// it, but a client that goes away doesn't stop it between the server and the store.
    pub async fn rotate_template(self: &Arc<Self>, service: &str, env: &str, who: crate::integrations::Asker<'_>, actor: Option<String>) -> Result<TemplateRotation> {
        let (this, service, env) = (self.clone(), service.to_string(), env.to_string());
        let (operator, user, grant, mcp) = (who.operator, who.user.cloned(), who.grant.cloned(), who.mcp);
        tokio::spawn(async move {
            let who = crate::integrations::Asker { operator, user: user.as_ref(), grant: grant.as_ref(), mcp };
            this.rotate_template_in(&service, &env, who, actor).await
        })
        .await
        .map_err(|e| Error::Internal(format!("the rotation stopped: {e}")))?
    }

    async fn rotate_template_in(self: &Arc<Self>, service: &str, env: &str, who: crate::integrations::Asker<'_>, actor: Option<String>) -> Result<TemplateRotation> {
        let (svc, row) = self.service_env(service, env).await?;
        let t = svc.template.as_deref().and_then(|t| Template::parse(t).ok()).ok_or_else(|| Error::BadRequest(format!("{} isn't made from a template: its passwords are the app's", svc.name)))?;
        if row.active.is_none() {
            return Err(Error::Refused(Code::NotDeployed, format!("nothing is deployed in {env} yet")));
        }
        let inst = self.running_instance(service, env).ok_or_else(|| Error::Conflict(format!("no instance of {} is running in {env}: its password is changed in the server, so it has to be up", svc.name)))?;
        let (own, ..) = self.own_values(&svc, Some(&row)).await.map_err(|e| Error::Internal(format!("{}'s variables: {e:#}", svc.name)))?;
        let (user_var, password_var) = t.link_user();
        let get = |k: &str| own.get(k).filter(|v| !v.is_empty()).cloned();
        let admin = t.admin().0.and_then(get);
        // The first app user (a service made before it had one): made, and the administrator stays.
        let first = !t.dual() && (get(user_var).is_none() || get(password_var).is_none());
        let (old_user, old_password) = match first {
            true => (None, None),
            false => {
                let u = get(user_var).ok_or_else(|| Error::Conflict(format!("{user_var} isn't set on {}", svc.name)))?;
                (Some(u), Some(get(password_var).ok_or_else(|| Error::Conflict(format!("{password_var} isn't set on {}", svc.name)))?))
            }
        };
        if let Some(u) = old_user.as_deref().filter(|u| !Template::user_ok(u)) {
            return Err(Error::Conflict(format!("{user_var} is {u:?}: a rotation takes a user of letters, digits, _, - and . only")));
        }
        let user = match (&old_user, t.dual()) {
            (Some(u), true) => u.clone(),
            (Some(u), false) => Template::next_user(u),
            (None, _) => Template::first_app_user(admin.as_deref()).to_string(),
        };
        if admin.is_some() && admin == Some(user.clone()) {
            return Err(Error::Conflict(format!("{user_var} names {}'s administrator: links get a user of their own", svc.name)));
        }
        let drop = old_user.clone().filter(|_| !t.dual());
        // The services that link it here, each redeployed as the caller may: checked before
        // anything changes.
        let targets = self.linked_here(&svc.project, service, env).await?;
        if let Some(g) = who.grant {
            let action = if env == crate::model::PRODUCTION { roll_auth::scope::Action::Deploy } else { roll_auth::scope::Action::Write };
            for (id, name, ephemeral, _) in &targets {
                if g.allows(&crate::gate_resource(&svc.project, Some(id.as_str()), env, *ephemeral, self.env_protected(id, env)), action) != roll_auth::scope::Outcome::Allow {
                    return Err(Error::Forbidden(format!("rotating {}'s password redeploys {name}, which needs {} on it in {env}: nothing was rotated", svc.name, action.as_str())));
                }
            }
        }
        let password = crate::model::random(32);
        let at = self.db(|s| s.now()).await?;
        let pending = Pending { user: user.clone(), drop: drop.clone(), stored: false, at, hash: hash(&password), tries: 0, next: 0 };
        let (k, v) = (key(service, env), serde_json::to_string(&pending).expect("serializes"));
        if !self.db(move |s| s.claim_state(&k, &v)).await? {
            return Err(Error::Conflict(self.rotation_waits(&svc, env).await));
        }
        let unclaim = || async {
            let k = key(service, env);
            let _ = self.db(move |s| s.take_state(&k)).await;
        };
        // The server first: both passwords work until the old one is revoked.
        let (db, vhost) = (get("MONGO_INITDB_DATABASE").unwrap_or_else(|| "app".into()), get("RABBITMQ_DEFAULT_VHOST").unwrap_or_else(|| "/".into()));
        let sent = if t == Template::Mysql { sql_quoted(&password) } else { password.clone() };
        let env_of = |extra: &[(&'static str, String)]| -> Vec<(&'static str, String)> {
            let mut e = vec![("ROLL_USER", user.clone()), ("ROLL_PASSWORD", sent.clone()), ("ROLL_OLD_USER", old_user.clone().unwrap_or_default()), ("ROLL_DB", db.clone()), ("ROLL_VHOST", vhost.clone())];
            e.extend(extra.iter().cloned());
            e
        };
        if let Err(e) = self.run_in(&inst, t.grant(), &env_of(&[]), &[&password]).await {
            unclaim().await;
            return Err(Error::Conflict(format!("{}'s server didn't take the new password, so nothing changed: {e}", svc.name)));
        }
        // Then the variables, where the service keeps them; audited with that write.
        let mut set = BTreeMap::new();
        set.insert(password_var.to_string(), password.clone());
        if old_user.as_deref() != Some(user.as_str()) {
            set.insert(user_var.to_string(), user.clone());
        }
        let names: Vec<String> = targets.iter().map(|(_, n, _, _)| n.clone()).collect();
        let entry = Audit::service("template.rotated", service, env, actor.clone(), json!({ "template": t.name(), "user": user, "linked": names }));
        let stored = self.audit_change(entry, self.store_rotated(&svc, env, set, who)).await;
        if let Err(e) = stored {
            // Undone at the server: MySQL's old password alone again, a swap's new user dropped.
            let undo = env_of(&[("ROLL_OLD_PASSWORD", old_password.as_deref().map(sql_quoted).unwrap_or_default()), ("ROLL_DROP_USER", user.clone())]);
            let undone = match first {
                // (A first app user stays: harmless, and the next try updates it.)
                true => Ok(()),
                false => self.run_in(&inst, t.undo(), &undo, &[&password]).await,
            };
            unclaim().await;
            return Err(match undone {
                Ok(()) => e,
                Err(u) => Error::Conflict(format!("{e}; and the server still has the new password beside the old one ({u})")),
            });
        }
        // Stored: deployments made from now on read the new one. Nothing to revoke for a first app
        // user.
        let at = self.db(|s| s.now()).await?;
        let k = key(service, env);
        let done = drop.is_none() && !t.dual();
        let value = serde_json::to_string(&Pending { stored: true, at, ..pending }).expect("serializes");
        self.db(move |s| if done { s.take_state(&k).map(|_| ()) } else { s.set_state(&k, &value) }).await?;
        self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System).line(match done {
            true => format!("links get the app user {user} from their next deploy (the administrator stays, for backups and you)"),
            false => format!("password rotated: links get {user}'s new one from their next deploy; the old one works until nothing that linked it before runs"),
        });
        self.settings_changed();
        self.changed(service);
        while self.db(|s| s.now()).await? <= at {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        // The linked services, redeployed with it and followed.
        let message = format!("Rotate {}'s password", svc.name);
        let (mut made, mut waiting) = (Vec::new(), Vec::new());
        for (id, name, _, active) in &targets {
            if !active {
                waiting.push(format!("{name}: nothing deployed in {env}"));
                continue;
            }
            match self.redeploy(id, env, json!({ "message": message }), actor.clone(), None).await {
                Ok(d) => made.push((id.clone(), env.to_string(), d.id)),
                Err(e) => waiting.push(format!("{name}: {e}")),
            }
        }
        let settled = self.follow_all(&made).await?;
        let live = settled.iter().all(|(_, d)| d.status == crate::model::DeployStatus::Active);
        let deployments = settled.into_iter().map(|(service, deployment)| LinkedRedeploy { service, deployment }).collect();
        Ok(TemplateRotation { template: t.name(), user, deployments, waiting, live })
    }

    /// The services of `project` that link `service`, with their `env`: (id, name, ephemeral,
    /// something deployed there). Those without the environment aren't listed.
    async fn linked_here(self: &Arc<Self>, project: &str, service: &str, env: &str) -> Result<Vec<(String, String, bool, bool)>> {
        let (sid, p, e) = (service.to_string(), project.to_string(), env.to_string());
        self.db(move |s| {
            let mut out = Vec::new();
            for id in s.linking(LinkKind::Service, &sid)? {
                let Ok(other) = s.service(&id) else { continue };
                if other.project != p {
                    continue;
                }
                if let Ok(row) = s.environment(&id, &e) {
                    out.push((id, other.name, row.ephemeral, row.active.is_some()));
                }
            }
            Ok(out)
        })
        .await
    }

    /// The template's new values stored where its variables are: its roll secrets folder (as the
    /// caller) once they moved there, else roll apps' own rows; sealed either way. A folder that
    /// asks for a change request keeps the request, and roll apps' rows (which win over it) take
    /// the values now.
    async fn store_rotated(self: &Arc<Self>, svc: &crate::store::ServiceRow, env: &str, set: BTreeMap<String, String>, who: crate::integrations::Asker<'_>) -> Result<()> {
        let names: Vec<String> = set.keys().cloned().collect();
        let v = self.change_variables(&svc.id, env, json!({ "set": set, "seal": names }), Some(who), false).await?;
        if v.get("request").is_some() {
            let (sid, e, seal) = (svc.id.clone(), env.to_string(), names.into_iter().collect::<BTreeSet<_>>());
            self.db(move |s| s.change_variables_made(&sid, &e, &set, &[], &seal, &BTreeMap::new())).await?;
        }
        Ok(())
    }

    /// The template's instance running in `env` on this node (the service's owner).
    fn running_instance(self: &Arc<Self>, service: &str, env: &str) -> Option<String> {
        self.live(service, env).instances().into_iter().find(|i| i.state() == InstanceState::Running).map(|i| i.name.clone())
    }

    /// `command` in instance `name` with `env` in its environment; its stderr (300 characters,
    /// never one of `secrets`) as the error when it fails.
    async fn run_in(self: &Arc<Self>, name: &str, command: &str, env: &[(&'static str, String)], secrets: &[&str]) -> std::result::Result<(), String> {
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        match self.deps.runtime.exec_output_env(name, command, &env, Duration::from_secs(120), 4096).await {
            Ok(o) if o.code == Some(0) => Ok(()),
            Ok(o) => {
                let mut why = String::from_utf8_lossy(&o.stderr).into_owned();
                // Each as given and as MySQL's commands quote it (a quote or backslash doubled).
                for secret in secrets.iter().filter(|s| !s.is_empty()) {
                    why = why.replace(&crate::template::sql_quoted(secret), "…").replace(secret, "…");
                }
                let why: String = why.trim().chars().take(300).collect();
                Err(format!("{}: {why}", o.code.map_or("timed out".to_string(), |c| format!("exit {c}"))))
            }
            Err(e) => Err(format!("{e:#}")),
        }
    }

    /// The 409 for a rotation while the last one's old password still waits: which linked
    /// services still run with it.
    async fn rotation_waits(self: &Arc<Self>, svc: &crate::store::ServiceRow, env: &str) -> String {
        let k = key(&svc.id, env);
        let v = self.db(move |s| s.get_state(&k)).await.ok().flatten().unwrap_or_default();
        if let Ok(b) = serde_json::from_str::<Busy>(&v) {
            return format!("{}'s users are being changed in {env} now ({}): try again in a minute", svc.name, b.busy);
        }
        let p: Option<Pending> = serde_json::from_str(&v).ok();
        let Some(p) = p.filter(|p| p.stored) else { return format!("{}'s password is being rotated in {env} now", svc.name) };
        let holding = self.template_holders(&svc.project, &svc.id, env, p.at).await.unwrap_or_default();
        match holding.is_empty() {
            true => format!("{}'s last rotation in {env} is revoking its old password now: try again in a minute", svc.name),
            false => format!("{}'s last rotation in {env} keeps its old password until {} {} redeployed (deployments from before it still run): redeploy them, then rotate", svc.name, holding.join(", "), if holding.len() == 1 { "is" } else { "are" }),
        }
    }

    /// The services linking `service` that may still run in `env` with the password current
    /// before `at`.
    async fn template_holders(self: &Arc<Self>, project: &str, service: &str, env: &str, at: i64) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for (id, name, _, _) in self.linked_here(project, service, env).await? {
            if !self.holding_in(&id, 0, at, BTreeMap::new(), Some(env.to_string())).await?.is_empty() {
                out.push(name);
            }
        }
        Ok(out)
    }

    /// Each template rotation's old password revoked once nothing that linked it before runs, on
    /// the template's owner (where its instance runs); a rotation that stopped between the server
    /// and the store finished or undone. From [`Apps::revoke_pass`].
    pub(crate) async fn template_revoke_pass(self: &Arc<Self>, now: i64) {
        self.template_converge_pass(now).await;
        let Ok(rows) = self.db(|s| s.states_from(KEY)).await else { return };
        for (k, v) in rows {
            let Some((service, env)) = k.strip_prefix(KEY).and_then(|r| r.split_once('/')) else { continue };
            if let Ok(b) = serde_json::from_str::<Busy>(&v) {
                // Left by a process that stopped midway: the next deploy (or restore) runs it again.
                if now - b.at > STALE_MS && self.owns(service) {
                    let _ = self.db(move |s| s.take_state_if(&k, &v)).await;
                }
                continue;
            }
            let Ok(p) = serde_json::from_str::<Pending>(&v) else { continue };
            if !self.owns(service) || p.next > now || (!p.stored && now - p.at < STALE_MS) {
                continue;
            }
            // (A deleted service's rows go with it.)
            if let Err(e) = self.template_revoke(service, env, p, now).await.or_else(|e| if matches!(e, Error::NotFound(_)) { Ok(()) } else { Err(e) }) {
                tracing::warn!(service, env, error = %e, "apps: a template rotation's old password wasn't revoked; tried again");
            }
        }
    }

    async fn template_revoke(self: &Arc<Self>, service: &str, env: &str, p: Pending, now: i64) -> Result<()> {
        let (svc, row) = self.service_env(service, env).await?;
        let Some(t) = svc.template.as_deref().and_then(|t| Template::parse(t).ok()) else { return Ok(()) };
        let Some(inst) = self.running_instance(service, env) else { return Ok(()) };
        let log = self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System);
        let (user_var, password_var) = t.link_user();
        let (own, ..) = self.own_values(&svc, Some(&row)).await.map_err(|e| Error::Internal(format!("{e:#}")))?;
        let k = key(service, env);
        if !p.stored {
            // Stopped between the server and the store: stored after all (its hash is what the
            // variables hold), or undone at the server.
            let current = own.get(password_var).cloned().unwrap_or_default();
            if hash(&current) == p.hash {
                let (value, k) = (serde_json::to_string(&Pending { stored: true, at: now, ..p }).expect("serializes"), k.clone());
                return self.db(move |s| s.set_state(&k, &value)).await;
            }
            let quoted = sql_quoted(&current);
            let undo = [("ROLL_USER", own.get(user_var).cloned().unwrap_or_default()), ("ROLL_OLD_PASSWORD", quoted), ("ROLL_DROP_USER", p.user.clone()), ("ROLL_DB", own.get("MONGO_INITDB_DATABASE").cloned().unwrap_or_else(|| "app".into()))];
            // (A swap whose new user is the variables' still is a first app user: kept.)
            if (t.dual() || own.get(user_var) != Some(&p.user))
                && let Err(e) = self.run_in(&inst, t.undo(), &undo, &[&current]).await
            {
                return self.try_later(&k, p, now, &log, "the rotation that stopped midway couldn't be undone yet", e).await;
            }
            self.db(move |s| s.take_state(&k)).await?;
            log.line("a password rotation that stopped before its new password was stored was undone: the old one is the only one");
            return Ok(());
        }
        let holding = self.template_holders(&svc.project, service, env, p.at).await?;
        if !holding.is_empty() {
            return Ok(());
        }
        let revoke = [("ROLL_USER", p.user.clone()), ("ROLL_DROP_USER", p.drop.clone().unwrap_or_default()), ("ROLL_DB", own.get("MONGO_INITDB_DATABASE").cloned().unwrap_or_else(|| "app".into()))];
        match self.run_in(&inst, t.revoke(), &revoke, &[]).await {
            Ok(()) => {
                self.db(move |s| s.take_state(&k)).await?;
                log.line(match &p.drop {
                    Some(u) => format!("the rotated password's old user {u} was dropped: nothing that linked it before runs"),
                    None => "the rotated password's old one was discarded: nothing that linked it before runs".to_string(),
                });
                self.changed(service);
                Ok(())
            }
            Err(e) => self.try_later(&k, p, now, &log, "the rotated password's old one couldn't be revoked yet (it still works)", e).await,
        }
    }

    /// `p` tried again, waiting twice as long each time (an hour at most); said in the log once.
    async fn try_later(self: &Arc<Self>, k: &str, p: Pending, now: i64, log: &crate::logs::LogSink, what: &str, e: String) -> Result<()> {
        let tries = p.tries + 1;
        if p.tries == 0 {
            log.line(format!("{what}: {e}; tried again, less and less often"));
        }
        let value = serde_json::to_string(&Pending { tries, next: now + backoff(tries), ..p }).expect("serializes");
        let k = k.to_string();
        self.db(move |s| s.set_state(&k, &value)).await?;
        Err(Error::Conflict(e))
    }

    /// The server's users claimed for `what` (a [`Busy`] under the rotation's key): none while a
    /// rotation (or another change) owns them. The claim's value, to give it back with
    /// [`Apps::unclaim_users`].
    async fn claim_users(self: &Arc<Self>, service: &str, env: &str, what: &str) -> Option<String> {
        let at = self.db(|s| s.now()).await.ok()?;
        let (k, v) = (key(service, env), serde_json::to_string(&Busy { busy: what.to_string(), at }).expect("serializes"));
        let v2 = v.clone();
        self.db(move |s| s.claim_state(&k, &v2)).await.ok().filter(|won| *won).map(|_| v)
    }

    async fn unclaim_users(self: &Arc<Self>, service: &str, env: &str, claim: String) {
        let k = key(service, env);
        let _ = self.db(move |s| s.take_state_if(&k, &claim)).await;
    }

    /// After a MongoDB or RabbitMQ environment's deployment went live: its app user made as its
    /// variables say (a new service's first deploy) or given its password again, so the
    /// variables and the server agree. A service made before it had one gets one, and links get
    /// it from their next deploy. Not on the first start itself (an init script): the image's
    /// init phase listens on 127.0.0.1 only, and one longer than the start check's grace for that
    /// (10 s) fails the start.
    /// Under the users' claim: a rotation that starts meanwhile is a 409, and one going on owns the
    /// users (this waits for the next deploy).
    pub(crate) async fn template_app_user(self: &Arc<Self>, service: &str, env: &str) {
        let Ok((svc, row)) = self.service_env(service, env).await else { return };
        let Some(t) = svc.template.as_deref().and_then(|t| Template::parse(t).ok()).filter(|t| !t.dual()) else { return };
        let Some(inst) = self.running_instance(service, env) else { return };
        let Some(claim) = self.claim_users(service, env, "its app user").await else { return };
        self.app_user_in(&svc, &row, t, &inst).await;
        self.unclaim_users(service, env, claim).await;
    }

    async fn app_user_in(self: &Arc<Self>, svc: &crate::store::ServiceRow, row: &crate::store::EnvRow, t: Template, inst: &str) {
        let (service, env) = (svc.id.as_str(), row.name.as_str());
        let Ok((own, ..)) = self.own_values(svc, Some(row)).await else { return };
        let get = |k: &str| own.get(k).filter(|v| !v.is_empty()).cloned();
        let log = self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System);
        let (user_var, password_var) = t.link_user();
        let admin = t.admin().0.and_then(get);
        let (db, vhost) = (get("MONGO_INITDB_DATABASE").unwrap_or_else(|| "app".into()), get("RABBITMQ_DEFAULT_VHOST").unwrap_or_else(|| "/".into()));
        match (get(user_var), get(password_var)) {
            // (Never the administrator: its tags and roles would go.)
            (Some(user), _) if admin.as_ref() == Some(&user) => log.line(format!("{user_var} names the administrator: links get it until it names a user of their own")),
            (Some(user), Some(password)) => {
                let vars = [("ROLL_USER", user), ("ROLL_PASSWORD", password.clone()), ("ROLL_OLD_USER", String::new()), ("ROLL_DB", db), ("ROLL_VHOST", vhost)];
                if let Err(e) = self.run_in(inst, t.grant(), &vars, &[&password]).await {
                    log.line(format!("the app user links get couldn't be checked in the server: {e}"));
                }
            }
            _ => {
                let (user, password) = (Template::first_app_user(admin.as_deref()).to_string(), crate::model::random(32));
                let env_vars = [("ROLL_USER", user.clone()), ("ROLL_PASSWORD", password.clone()), ("ROLL_OLD_USER", String::new()), ("ROLL_DB", db), ("ROLL_VHOST", vhost)];
                if let Err(e) = self.run_in(inst, t.grant(), &env_vars, &[&password]).await {
                    log.line(format!("links still get the administrator: the app user couldn't be made ({e}); tried again at the next deploy"));
                    return;
                }
                // roll apps' own sealed rows (they win over a folder's): no person is here to
                // write a folder as.
                let set: BTreeMap<String, String> = [(user_var.to_string(), user.clone()), (password_var.to_string(), password)].into();
                let seal: BTreeSet<String> = set.keys().cloned().collect();
                let (sid, e) = (service.to_string(), env.to_string());
                match self.db(move |s| s.change_variables_made(&sid, &e, &set, &[], &seal, &BTreeMap::new())).await {
                    Ok(()) => {
                        self.audit("template.app_user", service, env, None, json!({ "user": user })).await;
                        log.line(match t {
                            Template::Rabbitmq => format!("made the app user {user} links get (every permission on the vhost, no tags): they get it from their next deploy, and the administrator stays for backups and you"),
                            _ => format!("made the app user {user} links get (readWrite on the app's database): they get it from their next deploy, and root stays for backups and you"),
                        });
                        self.changed(service);
                    }
                    Err(e) => log.line(format!("links still get the administrator: the app user's password couldn't be stored ({e}); tried again at the next deploy")),
                }
            }
        }
    }

    /// After a MySQL or MongoDB environment's deployment went live: the data tab's reader
    /// ([`Template::reader`]) made, or given its password again, so a database made before it had
    /// one gets it at its next deploy. Its password is a variable of roll apps' own (sealed), made
    /// here the first time; set anew, the next deploy gives the server it. Not under the users'
    /// claim: no rotation touches it.
    pub(crate) async fn template_reader(self: &Arc<Self>, service: &str, env: &str) {
        let Ok((svc, row)) = self.service_env(service, env).await else { return };
        let Some(t) = svc.template.as_deref().and_then(|t| Template::parse(t).ok()) else { return };
        let Some(inst) = self.running_instance(service, env) else { return };
        if let Err(e) = self.reader_in(&svc, &row, t, &inst).await {
            self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System).line(format!("the data tab's read-only account couldn't be set in the server ({e}); tried again at the next deploy, and the data tab answers 409 until it is"));
        }
    }

    async fn reader_in(self: &Arc<Self>, svc: &crate::store::ServiceRow, row: &crate::store::EnvRow, t: Template, inst: &str) -> Result<()> {
        let (Some(var), Some(command)) = (t.reader_password(), t.reader()) else { return Ok(()) };
        let (service, env) = (svc.id.as_str(), row.name.as_str());
        let (own, ..) = self.own_values(svc, Some(row)).await.map_err(|e| Error::Internal(format!("{}'s variables: {e:#}", svc.name)))?;
        let (password, made) = match own.get(var).filter(|v| !v.is_empty()) {
            Some(p) => (p.clone(), false),
            None => (crate::model::random(32), true),
        };
        let vars = [("ROLL_READ_PASSWORD", password.clone()), ("ROLL_READ_QUOTED", sql_quoted(&password)), ("ROLL_DB", "admin".to_string())];
        self.run_in(inst, command, &vars, &[&password]).await.map_err(Error::Conflict)?;
        if made {
            let set: BTreeMap<String, String> = [(var.to_string(), password)].into();
            let seal: BTreeSet<String> = set.keys().cloned().collect();
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.change_variables_made(&sid, &e, &set, &[], &seal, &BTreeMap::new())).await?;
            self.audit("template.reader", service, env, None, json!({ "user": crate::template::READER })).await;
            self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System).line(format!("made {}, the read-only account the data tab reads as ({var}, sealed)", crate::template::READER));
            self.changed(service);
        }
        Ok(())
    }

    /// A template's volume restored (`from`: the environment whose backup it was): its server is
    /// set to the variables ([`Template::converge`]) once an instance runs on the restored files,
    /// by [`Apps::revoke_pass`]. Kept in the store, so a restart still does it. Called while the
    /// environment is held asleep: any instance running after is the restored server's.
    ///
    /// Another environment's backup: its administrator's user and password are read by
    /// [`Apps::template_restore_record`] before the volume is touched, by the restore whose caller
    /// was checked for reveal there, and kept sealed in the record. A shell in this environment
    /// never makes roll read the source's values again.
    pub(crate) async fn template_restored(self: &Arc<Self>, service: &str, env: &str, record: String) -> Result<()> {
        let k = format!("{CONVERGE}{service}/{env}");
        self.db(move |s| s.set_state(&k, &record)).await
    }

    /// The converge record [`Apps::template_restored`] stores, made before a restore touches the
    /// volume: a source whose values can't be read fails the restore with the volume as it was.
    pub(crate) async fn template_restore_record(self: &Arc<Self>, service: &str, env: &str, from: &str) -> Result<String> {
        let id = crate::model::new_id("cvg");
        let source = match from == env {
            true => None,
            false => {
                let (svc, src) = self.service_env(service, from).await?;
                let t = svc.template.as_deref().and_then(|t| Template::parse(t).ok()).ok_or_else(|| Error::Internal(format!("{service} isn't a template")))?;
                let (theirs, ..) = self.own_values(&svc, Some(&src)).await.map_err(|e| Error::Internal(format!("{from}'s variables: {e:#}")))?;
                let (admin_var, root_var) = t.admin();
                let g = |k: &str| theirs.get(k).cloned().unwrap_or_default();
                let pair = zeroize::Zeroizing::new(serde_json::to_string(&(admin_var.map_or("root".to_string(), g), g(root_var))).expect("serializes"));
                let aad = source_aad(service, env, &id);
                Some(self.db(move |s| Ok(s.seal_value(&aad, &pair))).await?)
            }
        };
        Ok(serde_json::to_string(&Converge { id, from: from.to_string(), source, tries: 0, next: 0 }).expect("serializes"))
    }

    async fn template_converge_pass(self: &Arc<Self>, now: i64) {
        let Ok(rows) = self.db(|s| s.states_from(CONVERGE)).await else { return };
        for (k, v) in rows {
            let Some((service, env)) = k.strip_prefix(CONVERGE).and_then(|r| r.split_once('/')) else { continue };
            let Ok(c) = serde_json::from_str::<Converge>(&v) else { continue };
            if !self.owns(service) || c.next > now {
                continue;
            }
            match self.template_converge(service, env, &c).await {
                Ok(false) => {}
                Ok(true) => {
                    let _ = self.db(move |s| s.take_state_if(&k, &v)).await;
                }
                Err(Error::NotFound(_)) => {
                    let _ = self.db(move |s| s.take_state(&k)).await;
                }
                Err(e) if c.tries + 1 >= CONVERGE_TRIES => {
                    self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System).line(format!("after the volume's restore, the server's users still couldn't be set to the variables after {CONVERGE_TRIES} tries: {e}; roll stopped trying, and no longer keeps {}'s administrator password for it: restore again, or set them in a shell", c.from));
                    tracing::warn!(service, env, error = %e, "apps: a restored template's users weren't set to its variables; given up");
                    let _ = self.db(move |s| s.take_state_if(&k, &v)).await;
                }
                Err(e) => {
                    let tries = c.tries + 1;
                    if c.tries == 0 {
                        self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System).line(format!("after the volume's restore, the server's users couldn't be set to the variables yet: {e}; links may not sign in until they are; tried again, less and less often"));
                    }
                    tracing::warn!(service, env, error = %e, "apps: a restored template's users weren't set to its variables; tried again");
                    let value = serde_json::to_string(&Converge { tries, next: now + backoff(tries), ..c }).expect("serializes");
                    let _ = self.db(move |s| s.swap_state(&k, &v, &value)).await;
                }
            }
        }
    }

    /// The restored server's administrator and link user given the variables' passwords: false
    /// while there's nothing to run it in yet, or the users are claimed. A rotation whose old
    /// password still waits keeps it beside (MySQL) or keeps its old user (MongoDB, RabbitMQ: its
    /// revoke drops it later).
    async fn template_converge(self: &Arc<Self>, service: &str, env: &str, c: &Converge) -> Result<bool> {
        let from = c.from.as_str();
        let (svc, row) = self.service_env(service, env).await?;
        let Some(t) = svc.template.as_deref().and_then(|t| Template::parse(t).ok()) else { return Ok(true) };
        let Some(inst) = self.running_instance(service, env) else { return Ok(false) };
        let k = key(service, env);
        let current = self.db(move |s| s.get_state(&k)).await?;
        let pending = current.as_deref().and_then(|v| serde_json::from_str::<Pending>(v).ok()).filter(|p| p.stored);
        let claim = match (&current, &pending) {
            (None, _) => match self.claim_users(service, env, "setting its users to the variables after a restore").await {
                Some(c) => Some(c),
                None => return Ok(false),
            },
            (Some(_), Some(_)) => None,
            // A rotation between the server and the store, or another change: after it.
            (Some(_), None) => return Ok(false),
        };
        let source = match &c.source {
            Some(sealed) => {
                let (aad, sealed) = (source_aad(service, env, &c.id), sealed.clone());
                let pair = zeroize::Zeroizing::new(self.db(move |s| s.open_value(&aad, &sealed)).await?);
                Some(serde_json::from_str::<(String, String)>(&pair).map_err(|_| Error::Internal("a converge's source doesn't read".into()))?)
            }
            None => None,
        };
        let done = self.converge_in(&svc, &row, t, &inst, source, pending.as_ref()).await;
        if let Some(c) = claim {
            self.unclaim_users(service, env, c).await;
        }
        done?;
        // The restored files hold the backup's users: the reader as this environment's
        // variables say, as the others.
        if let Err(e) = self.reader_in(&svc, &row, t, &inst).await {
            self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System).line(format!("after the volume's restore, the data tab's read-only account couldn't be set in the server ({e}); tried again at the next deploy"));
        }
        self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System).line("the restored server's users were set to the variables: links sign in as before");
        self.audit("template.converged", service, env, None, json!({ "from": from })).await;
        Ok(true)
    }

    async fn converge_in(self: &Arc<Self>, svc: &crate::store::ServiceRow, row: &crate::store::EnvRow, t: Template, inst: &str, source: Option<(String, String)>, pending: Option<&Pending>) -> Result<()> {
        let internal = |e: anyhow::Error| Error::Internal(format!("{}'s variables: {e:#}", svc.name));
        let (own, ..) = self.own_values(svc, Some(row)).await.map_err(internal)?;
        let get = |k: &str| own.get(k).filter(|v| !v.is_empty()).cloned();
        let (admin_var, root_var) = t.admin();
        let root_user = admin_var.map_or(Some("root".to_string()), get).ok_or_else(|| Error::Conflict(format!("{} isn't set on {}", admin_var.unwrap_or_default(), svc.name)))?;
        let root = get(root_var).ok_or_else(|| Error::Conflict(format!("{root_var} isn't set on {}", svc.name)))?;
        // The backup's environment's administrator, to sign in with when the files are its (kept
        // from the restore).
        let (source_user, source_root) = source.unwrap_or_default();
        let (user_var, password_var) = t.link_user();
        let (mut user, mut password) = (get(user_var).unwrap_or_default(), get(password_var).unwrap_or_default());
        if user.is_empty() || password.is_empty() || user == root_user || (!user.is_empty() && !Template::user_ok(&user)) {
            // (No user of the links' own yet, or one a command can't name: the administrator alone.)
            (user, password) = (String::new(), String::new());
        }
        let mysql = t == Template::Mysql;
        let q = |v: &str| if mysql { sql_quoted(v) } else { v.to_string() };
        let vars = [
            ("ROLL_ROOT_USER", root_user),
            ("ROLL_ROOT_PASSWORD", root.clone()),
            ("ROLL_ROOT_QUOTED", q(&root)),
            ("ROLL_SOURCE_ROOT_USER", source_user),
            ("ROLL_SOURCE_ROOT_PASSWORD", source_root.clone()),
            ("ROLL_USER", user),
            ("ROLL_PASSWORD", q(&password)),
            ("ROLL_PASSWORD_RAW", password.clone()),
            ("ROLL_KEEP_OLD", if pending.is_some() { "1".into() } else { String::new() }),
            ("ROLL_OLD_USER", pending.and_then(|p| p.drop.clone()).unwrap_or_default()),
            ("ROLL_DB", get("MONGO_INITDB_DATABASE").unwrap_or_else(|| "app".into())),
            ("ROLL_VHOST", get("RABBITMQ_DEFAULT_VHOST").unwrap_or_else(|| "/".into())),
        ];
        self.run_in(inst, t.converge(), &vars, &[root.as_str(), source_root.as_str(), password.as_str()]).await.map_err(Error::Conflict)
    }
}
