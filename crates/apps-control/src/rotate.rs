//! Rotating a link's own credential (Heroku's `pg:credentials:rotate`, Render's; docs/apps/README.md,
//! "Credentials per link"): `POST …/links/{kind}/{ref}/rotate` makes a new one through
//! [`crate::integrations::Resources::link`], as a link does, and stores it in place of the old one
//! (a compare-and-swap) in the same transaction that records the old one's revocation. Then it
//! redeploys the environments that use the link and follows them until they're live.
//!
//! A Postgres link's credential is the database's own role, read at each deploy: its password is
//! replaced at the database ([`crate::integrations::Resources::rotate`]), which Postgres can't
//! keep two of, so the old one stops working for new logins at once. Its "revocation" ends the
//! sessions that logged in with it. Only a link no other service shares rotates this way, and
//! every environment that uses it is redeployed (one named alone is refused when others run). A
//! redeploy that fails puts the old password back only when nothing read the new one: no other
//! redeploy of the rotation's, nor a deploy someone made since, may go live with it, and no
//! template was built since.
//!
//! The old credential is revoked by [`Apps::revoke_pass`], never by the request: only once no
//! deployment that may hold it runs, is live, or is still to go live (its instances drained), and
//! no template or instance read the variables while it was current (a sleeping environment's
//! template made again for its old deployment, `renew_intercept`). A redeploy that fails puts the
//! old one back and leaves it working; the new one waits for its own revocation in its place.
//! Both are rows in the store, so a restart midway revokes them later and never one still in use.
//! A revocation that fails is tried again, waiting twice as long each time (an hour at most),
//! until it works: never dropped. One failing an hour is `link.revoke_failed`, once.
//!
//! The rotation runs on a task of its own that the request waits on, so a client that goes away
//! never stops it between the swap and the redeploys' rollback; `audit.link.rotated` is written as
//! soon as the swap commits.
//!
//! A managed link whose keys are in an environment's roll secrets folder
//! (docs/apps/links-in-secrets.md) rotates there instead: roll secrets issues that environment's
//! new credential as the caller and keeps the previous one through the key's grace
//! ([`GRACE_MINUTES`]). [`Apps::revoke_pass`] ends it sooner, through roll secrets'
//! `retire_previous_now` as whoever rotated it, once no deployment of that environment made
//! before the rotation runs: a [`Retire`] row. The link's own credential, shared by every
//! environment, is handed over the same way once every environment has its own
//! (`Store::retire_link_minted`). Neither hold is open-ended: at the grace's end it goes whatever
//! runs, and the environment's view says so a day before ([`Apps::credentials_ending`]).

use crate::model::{DeployStatus, LinkKind};
use crate::store::Revocation;
use crate::{Apps, Audit, Error, Result};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// How long a rotation follows its redeploys before it answers that they're still going.
const FOLLOW: Duration = Duration::from_secs(15 * 60);

/// The grace a credential handed over to roll secrets keeps after a rotation (roll secrets'
/// longest, 7 days): ended sooner once nothing holds it, never later.
pub const GRACE_MINUTES: i64 = 7 * 24 * 60;
const GRACE_MS: i64 = GRACE_MINUTES * 60_000;

/// How long before a credential's end an environment's view says a deployment still holds it.
const ENDING_SAID_MS: i64 = 24 * 3_600_000;

/// A previous version of an environment's managed link key in the service's roll secrets
/// folder, retired once nothing made before its rotation runs there: what a revocation row keeps
/// in place of a credential's handles.
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct Retire {
    pub env: String,
    pub key: String,
    pub version: i64,
    /// Who rotated it, as roll secrets names a maker: the retirement acts as them.
    pub by: String,
}

impl Retire {
    fn kept(&self) -> String {
        json!({ "retire": self }).to_string()
    }

    fn of(kept: &str) -> Option<Retire> {
        serde_json::from_value(serde_json::from_str::<Value>(kept).ok()?.get("retire")?.clone()).ok()
    }
}

/// What a rotation did.
#[derive(Clone, Debug, Serialize)]
pub struct Rotation {
    pub kind: LinkKind,
    pub r#ref: String,
    /// One redeploy per environment that uses the link (or the one named) and had a live
    /// deployment.
    pub deployments: Vec<Redeployed>,
    /// Environments that use the link and weren't redeployed (one was named): they run with the
    /// old credential, which is revoked only after their next deploy.
    pub waiting: Vec<String>,
    /// Every redeploy is live (false: one is still going, waits for an approval, or failed).
    pub live: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Redeployed {
    pub environment: String,
    pub id: String,
    pub status: DeployStatus,
}

/// The credential a rotation replaced, and its new one.
enum Credential {
    /// One the link made for itself and keeps (a key), and the `kept` of the new one.
    Minted { old: crate::integrations::Minted, new: String },
    /// The resource's own that the link hands out (a database's role).
    Held(crate::integrations::Rotated),
}

/// Whether roll apps runs on some node of `cluster`'s fleet (its notifier's singleton lease is
/// held: not expired or released, by a live member), for a node that doesn't run it and so can't
/// ask [`Apps::services_linking`]. A lease's record outlives it, so a fleet that dropped roll apps
/// reads `false` once the lease expires. Blocks on the cluster's backend.
pub fn runs_on(cluster: &roll_cluster::Cluster) -> Result<bool> {
    use roll_cluster::backend::Holder;
    let key = format!("singleton:{}", crate::notify::SINGLETON);
    let holder = cluster.lease_holder(&key).map_err(|e| Error::Internal(format!("reading the fleet's lease {key}: {e}")))?;
    Ok(match holder {
        Holder::Free => false,
        Holder::Me { .. } => true,
        Holder::Other { url, live, .. } => live && url.is_some(),
    })
}

/// The 409 for rotating Postgres `ref`'s role (a branch's, `branch` its name) when roll apps'
/// environments `held` (service, environment) have that branch as their own data: shared by every
/// layer that refuses it (roll secrets' rotation, rolld's guard on `app-role`), so they say the same.
pub fn held_by_environments_refusal(r#ref: &str, branch: &str, held: &[(String, String)]) -> String {
    let envs: Vec<String> = held.iter().map(|(service, env)| format!("{service}'s {env}")).collect();
    format!(
        "postgres {ref}'s branch {branch} is the data of roll apps' environments {}, whose deployments log in with its role: a new password would cut their new connections, and roll apps rotates a service's link to the database, never an environment's own branch",
        envs.join(", "),
        ref = r#ref
    )
}

/// The 409 for rotating Postgres `ref`'s role on a node without roll apps while [`runs_on`] says
/// the fleet runs it: shared as [`held_by_environments_refusal`] is.
pub fn runs_elsewhere_refusal(r#ref: &str) -> String {
    format!(
        "roll apps appears to run on other nodes of this deployment (its notifier holds a lease), and not on this one, so which of its deployments log in with postgres {ref}'s credential can't be asked here: rotate it through a node that runs roll apps (ROLL_PRODUCTS with apps); if roll apps was just turned off everywhere, this clears once that lease expires",
        ref = r#ref
    )
}

impl Apps {
    /// The services that link `kind` `ref` (ids), for another product rotating the resource's own
    /// credential: roll secrets rotates a Postgres link through `POST …/links/postgres/{ref}/rotate`
    /// of one of them (which refuses when several link it), and directly when there are none.
    pub async fn services_linking(self: &Arc<Self>, kind: &str, r#ref: &str) -> Result<Vec<String>> {
        let kind = LinkKind::parse(kind)?;
        let r = r#ref.to_string();
        self.db(move |s| s.linking(kind, &r)).await
    }

    /// The environments (service, environment) with data of their own whose branch of a `kind`
    /// resource is the resource's branch `branch_id`: roll secrets refuses to rotate a branch's
    /// role one of them holds (its deploys hand out that role's login).
    pub async fn environments_holding(self: &Arc<Self>, kind: &str, branch_id: &str) -> Result<Vec<(String, String)>> {
        let kind = LinkKind::parse(kind)?;
        let rows = self.db(move |s| s.env_branches_of(kind)).await?;
        let holds = |kept: &str| serde_json::from_str::<Value>(kept).ok().is_some_and(|k| k["id"].as_str() == Some(branch_id));
        Ok(rows.into_iter().filter(|(_, _, kept)| holds(kept)).map(|(service, env, _)| (service, env)).collect())
    }

    /// `POST …/links/{kind}/{ref}/rotate`, on a task of its own: the request waits for it, but a
    /// dropped connection doesn't cancel it.
    pub async fn rotate_link(self: &Arc<Self>, service: &str, kind: &str, r#ref: &str, body: Value, who: crate::integrations::Asker<'_>, actor: Option<String>) -> Result<Rotation> {
        let (this, service, kind, r) = (self.clone(), service.to_string(), kind.to_string(), r#ref.to_string());
        let (operator, user, grant, mcp) = (who.operator, who.user.cloned(), who.grant.cloned(), who.mcp);
        tokio::spawn(async move {
            let who = crate::integrations::Asker { operator, user: user.as_ref(), grant: grant.as_ref(), mcp };
            this.rotate(&service, &kind, &r, body, who, actor).await
        })
        .await
        .map_err(|e| Error::Internal(format!("the rotation stopped: {e}")))?
    }

    async fn rotate(self: &Arc<Self>, service: &str, kind: &str, r#ref: &str, body: Value, who: crate::integrations::Asker<'_>, actor: Option<String>) -> Result<Rotation> {
        let kind = LinkKind::parse(kind)?;
        let o = body.as_object().ok_or_else(|| Error::BadRequest("the body is an object".into()))?;
        crate::only_fields(o, &["environment"])?;
        let named = match o.get("environment") {
            None | Some(Value::Null) => None,
            Some(Value::String(e)) => Some(e.clone()),
            Some(_) => return Err(Error::BadRequest("environment is a string".into())),
        };
        if kind == LinkKind::Service {
            return Err(Error::BadRequest("a service link has no credential of its own to rotate: its URLs are read at each deploy".into()));
        }
        let (sid, r) = (service.to_string(), r#ref.to_string());
        let (old, options, envs, moved) = self
            .db(move |s| {
                let (_, _, _, minted) = s.links_minted(&sid)?.into_iter().find(|(k, rr, _, _)| *k == kind && *rr == r).ok_or_else(|| Error::NotFound(format!("service {sid} has no {} link {r:?}", kind.as_str())))?;
                let options = s.link_options(&sid)?.remove(&(kind.as_str().to_string(), r.clone()));
                let mut envs = Vec::new();
                // Those whose keys roll secrets issued in the service's folder.
                let mut moved = Vec::new();
                for e in s.environments(&sid)? {
                    let uses = !e.ephemeral && !s.env_data(&sid, &e.name)?;
                    if uses && kind.issued_in_secrets() && s.link_keys(&sid, &e.name)?.remove(&(kind, r.clone())).is_some_and(|w| w.request.is_none() && !w.names.is_empty()) {
                        moved.push(e.name.clone());
                    }
                    envs.push((e, uses));
                }
                Ok((minted, options, envs, moved))
            })
            .await?;
        // A Postgres link hands out the database's own role, read at each deploy: that role's
        // password is what's rotated, at the database.
        let held = old.is_none() && kind == LinkKind::Postgres;
        // The environments roll secrets rotates the keys of, and whether the link's own
        // credential is rotated too (some environment still runs with it).
        let in_secrets: Vec<String> = moved.iter().filter(|e| named.as_ref().is_none_or(|n| n == *e)).cloned().collect();
        let old = old.filter(|_| named.as_ref().is_none_or(|n| !moved.contains(n)));
        if old.is_none() && !held && in_secrets.is_empty() {
            return Err(Error::BadRequest(format!("a {} link has no credential of its own to rotate: its variables are the resource's, read at each deploy", kind.as_str())));
        }
        if let Some(n) = &named {
            match envs.iter().find(|(e, _)| e.name == *n) {
                None => return Err(Error::NotFound(format!("no environment {n}"))),
                Some((_, false)) => return Err(Error::BadRequest(format!("{n} doesn't use the link: a preview, or an environment with data of its own"))),
                Some(_) => {}
            }
        }
        // Those that run with it: the one named, or every one that uses the link.
        let (targets, waiting): (Vec<_>, Vec<_>) = envs.into_iter().filter(|(e, uses)| *uses && e.active.is_some()).map(|(e, _)| e.name).partition(|n| named.as_ref().is_none_or(|x| x == n));
        if held {
            // The role has one password, and the old one stops working for new logins at once:
            // whatever else runs with it would lose its new connections until it's redeployed.
            let (sid, r) = (service.to_string(), r#ref.to_string());
            let others = self.db(move |s| s.others_linking(&sid, kind, &r)).await?;
            if !others.is_empty() {
                return Err(Error::BadRequest(format!(
                    "the database's credential is also {}'s (one role's password, which stops working at once): rotating it here would cut their new connections; unlink it from them first",
                    others.join(", ")
                )));
            }
            if !waiting.is_empty() {
                return Err(Error::BadRequest(format!("{} also run with the database's credential, which is one for every environment: rotate it without naming an environment", waiting.join(", "))));
            }
        }
        let options: crate::integrations::LinkOptions = options.and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_default();
        // Every environment roll secrets rotates is checked first, so a refusal changes nothing:
        // its keys there, and the caller's write on them.
        let mut in_folders = Vec::new();
        for env in &in_secrets {
            in_folders.push((env.clone(), self.key_to_rotate(service, kind, r#ref, env, who).await?));
        }
        // And that every redeploy could go live: another link that's gone would stop them all.
        self.would_deploy(service, &targets, (kind, r#ref)).await?;
        // Its entry commits with the change's first write (the swap, else roll secrets' first
        // rotation's retirement row), whatever the redeploys do next: which environments, never
        // a value; then what roll secrets didn't rotate.
        let entry = Audit::service("link.rotated", service, "", actor.clone(), json!({ "kind": kind.as_str(), "ref": r#ref, "environments": targets }));
        let change = async {
            let (cred, until) = match old {
            None if !held => (None, self.db(|s| s.now()).await?),
            Some(old) => {
                let new = self.deps.resources.link(kind, r#ref, service, &options).await.map_err(|e| Error::BadRequest(e.to_string()))?.ok_or_else(|| Error::BadRequest(format!("{} made no credential for the link", kind.as_str())))?;
                // Every deployment made up to now may hold the old one (the database's clock, as
                // deployments' own times).
                let until = self.db(|s| s.now()).await?;
                let (sid, r, was, n) = (service.to_string(), r#ref.to_string(), old.kept.clone(), new.clone());
                let swapped = self.db(move |s| s.rotate_link_minted(&sid, kind, &r, &was, &n, until)).await;
                if let Err(e) = swapped {
                    // Not kept: what was just made goes again.
                    self.end_untaken(service, kind, r#ref, &new.kept).await;
                    return Err(e);
                }
                (Some(Credential::Minted { old, new: new.kept }), until)
            }
            None => {
                let rotated = self.deps.resources.rotate(kind, r#ref).await.map_err(|e| Error::BadRequest(e.to_string()))?.ok_or_else(|| Error::BadRequest(format!("{} has no credential to rotate", kind.as_str())))?;
                // Every deployment made up to now may hold the old one; any made after reads the
                // new one.
                let until = self.db(|s| s.now()).await?;
                let (sid, r, k) = (service.to_string(), r#ref.to_string(), rotated.kept.clone());
                if let Err(e) = self.db(move |s| s.rotated_held(&sid, kind, &r, &k, until)).await {
                    // Not recorded: the old one goes back, as nothing will end its sessions.
                    if let Err(e) = self.deps.resources.unrotate(kind, r#ref, &rotated.undo).await {
                        tracing::warn!(service, kind = kind.as_str(), r#ref, error = %e, "apps: a rotation that wasn't recorded couldn't be put back");
                    }
                    return Err(e);
                }
                (Some(Credential::Held(rotated)), until)
            }
            };
            // Then roll secrets, past every check: one that fails now (roll secrets itself) leaves
            // the rest rotated, redeployed and said, and the answer names it.
            let mut until = until;
            let mut not_rotated = Vec::new();
            for (env, key) in &in_folders {
                match self.rotate_in_secrets(service, kind, r#ref, env, key, who).await {
                    Ok(at) => until = until.max(at),
                    Err(e) => not_rotated.push(format!("{env}: {e}")),
                }
            }
            Ok::<_, Error>((cred, until, not_rotated))
        };
        let (cred, until, not_rotated) = self.audit_deferred(entry, change, |r| r.as_ref().ok().map(|(_, _, n)| vec![("not_rotated", json!(n.len()))])).await?;
        self.settings_changed();
        self.changed(service);
        // The redeploys are made after `until`, so none of them counts as holding the old one.
        while self.db(|s| s.now()).await? <= until {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let message = format!("Rotate the {} link's credential ({ref})", kind.as_str());
        let mut made = Vec::new();
        let mut failed = None;
        for env in &targets {
            match self.redeploy(service, env, json!({ "message": message }), actor.clone(), None).await {
                Ok(d) => made.push((env.clone(), d.id)),
                Err(e) => {
                    failed = Some(format!("{env} wasn't redeployed: {e}"));
                    break;
                }
            }
        }
        let settled = self.follow(service, &made).await?;
        if failed.is_none() && !not_rotated.is_empty() {
            return Err(Error::Conflict(format!("the rest were rotated and redeployed, but roll secrets didn't rotate {}", not_rotated.join("; "))));
        }
        if failed.is_none() {
            failed = settled.iter().find(|d| matches!(d.status, DeployStatus::Failed | DeployStatus::Canceled)).map(|d| format!("the redeploy of {} ({}) {}", d.environment, d.id, d.status.as_str()));
        }
        if let Some(why) = failed {
            // The old one back, and the new one revoked once what went live with it is gone.
            let entry = Audit::service("link.rotated", service, "", actor, json!({ "kind": kind.as_str(), "ref": r#ref }));
            let roll_back = async { Ok::<_, Error>(match cred {
                None => (false, format!("{why}: roll secrets' new credential stays; the old one works until nothing runs with it, {} days at most", GRACE_MINUTES / 1440)),
                Some(Credential::Minted { old, new }) => {
                    let now = self.db(|s| s.now()).await?;
                    let (sid, r) = (service.to_string(), r#ref.to_string());
                    let back = self.db(move |s| s.roll_back_link_minted(&sid, kind, &r, &old, &new, (until, now))).await?;
                    (back, match back {
                        true => format!("{why}: the link keeps its old credential, which still works; the new one is revoked once nothing runs with it"),
                        false => format!("{why}, and the link changed meanwhile (rotated again or unlinked): its old credential isn't revoked while anything runs with it"),
                    })
                }
                Some(Credential::Held(rotated)) => self.roll_back_held(service, kind, r#ref, rotated, &settled, until, why).await?,
            }) };
            // Its entry kept with the roll back's first write, saying whether it went back.
            let (_, message) = self.audit_deferred(entry, roll_back, |r: &Result<(bool, String)>| Some(vec![("rolled_back", json!(r.as_ref().ok().map(|(b, _)| *b)))])).await?;
            self.settings_changed();
            self.changed(service);
            return Err(Error::Conflict(message));
        }
        let live = settled.iter().all(|d| d.status == DeployStatus::Active);
        Ok(Rotation { kind, r#ref: r#ref.to_string(), deployments: settled, waiting, live })
    }

    /// The key of `env`'s managed link keys in the service's roll secrets folder a rotation
    /// rotates (those sharing its credential rotate with it: the folder's own, as roll secrets
    /// shares an issued credential only within one folder for every kind roll apps moves),
    /// checked before anything rotates: it's there (409), and the caller may rotate it (403).
    async fn key_to_rotate(self: &Arc<Self>, service: &str, kind: LinkKind, r#ref: &str, env: &str, who: crate::integrations::Asker<'_>) -> Result<String> {
        let (sid, e, r) = (service.to_string(), env.to_string(), r#ref.to_string());
        let (svc, rec) = self.db(move |s| Ok((s.service(&sid)?, s.link_keys(&sid, &e)?.remove(&(kind, r)).unwrap_or_default()))).await?;
        let folder = crate::model::service_folder(service);
        let listed = self.deps.secrets.service_keys(&svc.project, env, service).await.map_err(|e| Error::Internal(format!("roll secrets' keys for {env} couldn't be listed: {e:#}")))?;
        let key = rec.names.iter().find(|n| listed.iter().any(|k| k.name == **n && k.managed && k.link_key_of(kind, r#ref))).cloned().ok_or_else(|| Error::Conflict(format!("{}'s {} {ref} keys aren't in its {folder} any more: move its variables again (POST …/variables/move) or unlink and link it", env, kind.as_str())))?;
        self.deps.secrets.may_rotate_key(who, &svc.project, env, service, &key).await.map_err(|e| crate::integrations::StepUp::or(e, |e| Error::Forbidden(format!("{} {ref}'s credential in {env}'s {folder} can't be rotated as you ({e:#}): nothing was rotated", kind.as_str()))))?;
        Ok(key)
    }

    /// `env`'s managed link key `key` in the service's roll secrets folder rotated there, as `who`
    /// (with every key sharing its credential), and its previous version retired once nothing
    /// made before now runs there ([`Retire`]). When it was recorded (unix ms).
    async fn rotate_in_secrets(self: &Arc<Self>, service: &str, kind: LinkKind, r#ref: &str, env: &str, key: &str, who: crate::integrations::Asker<'_>) -> Result<i64> {
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let folder = crate::model::service_folder(service);
        let rotated = self.deps.secrets.rotate_key(who, &svc.project, env, service, key).await.map_err(|e| crate::integrations::StepUp::or(e, |e| Error::Forbidden(format!("{} {ref}'s credential in {env}'s {folder} wasn't rotated: roll secrets refused it as you ({e:#})", kind.as_str()))))?;
        let retire = Retire { env: env.to_string(), key: key.to_string(), version: rotated.version, by: rotated.by };
        let (sid, r) = (service.to_string(), r#ref.to_string());
        let at = self
            .db(move |s| {
                let now = s.now()?;
                s.retire_after(&sid, kind, &r, &retire.kept(), now, now + GRACE_MS)?;
                Ok(now)
            })
            .await?;
        // Counted, never named: the log's readers may not read the environment in roll secrets.
        self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System).line(format!(
            "links: roll secrets rotated {} {ref}'s credential in {folder}; the old one ends once nothing deployed before now runs, {} days at most",
            kind.as_str(),
            GRACE_MINUTES / 1440
        ));
        Ok(at)
    }

    /// A managed link's own credential, shared by every environment, handed over to roll secrets
    /// once every environment that used it has its keys in the service's folder (an environment
    /// still waiting on a change request, or refused, keeps it): revoked once no deployment made
    /// before its environment's keys were written runs. No deadline: roll apps knows what holds
    /// it, and a held or frozen environment never loses it. Nothing to do otherwise.
    pub(crate) async fn retire_shared(self: &Arc<Self>, service: &str, kind: LinkKind, r#ref: &str) {
        let (sid, r) = (service.to_string(), r#ref.to_string());
        let ready = self
            .db(move |s| {
                let Some((_, _, _, Some(m))) = s.links_minted(&sid)?.into_iter().find(|(k, rr, _, _)| *k == kind && *rr == r) else { return Ok(None) };
                let mut envs = Vec::new();
                for e in s.environments(&sid)? {
                    if e.ephemeral || s.env_data(&sid, &e.name)? {
                        continue;
                    }
                    if !s.link_keys(&sid, &e.name)?.remove(&(kind, r.clone())).is_some_and(|w| w.request.is_none() && !w.names.is_empty()) {
                        return Ok(None);
                    }
                    envs.push(e.name);
                }
                // Each environment's deployments made since its keys were written read them
                // there; a deploy that asked for this after the fact (its own resolve) isn't
                // counted. One with no keys of its own (`data: "branch"` since) counts up to the
                // last of them.
                let now = s.now()?;
                let windows = s.link_keys_at(&sid, kind, &r)?;
                let until = windows.values().copied().max().unwrap_or(now).min(now);
                Ok(Some((m.kept, until, windows, envs)))
            })
            .await;
        let Ok(Some((kept, until, windows, envs))) = ready else { return };
        let (sid, r) = (service.to_string(), r#ref.to_string());
        match self.db(move |s| s.retire_link_minted(&sid, kind, &r, &kept, until, &windows)).await {
            Ok(true) => {
                self.settings_changed();
                for env in envs {
                    self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System).line(format!(
                        "links: every environment has its own {} {ref} credential from roll secrets now; the link's shared one is revoked once nothing deployed with it runs (a redeploy ends it)",
                        kind.as_str()
                    ));
                }
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(service, kind = kind.as_str(), r#ref, error = %e, "apps: a link's shared credential couldn't be handed over to roll secrets"),
        }
    }

    /// The link credentials `env`'s deployments still hold that end within a day whatever runs
    /// ([`crate::model::Environment::credentials_ending`]).
    pub(crate) async fn credentials_ending(self: &Arc<Self>, service: &str, env: &str) -> Vec<crate::model::CredentialEnding> {
        let sid = service.to_string();
        let Ok(rows) = self.db(move |s| s.revocations_ending(&sid, s.now()? + ENDING_SAID_MS)).await else { return Vec::new() };
        let mut out = Vec::new();
        for r in rows {
            for (_, deployment) in self.holding(&r).await.unwrap_or_default().into_iter().filter(|(e, _)| e == env) {
                out.push(crate::model::CredentialEnding { kind: r.kind, r#ref: r.r#ref.clone(), deployment, at: r.deadline.unwrap_or_default() });
            }
        }
        out
    }

    /// A rotation of the database's own credential whose redeploy failed (`why`). The role has one
    /// password, so the old one goes back only when no redeploy runs, or may still go live, with
    /// the new one: then what ends the new one's sessions waits for the deployments made since
    /// `until`. Whether it went back, and what to answer.
    #[allow(clippy::too_many_arguments)]
    async fn roll_back_held(self: &Arc<Self>, service: &str, kind: LinkKind, r#ref: &str, rotated: crate::integrations::Rotated, settled: &[Redeployed], until: i64, why: String) -> Result<(bool, String)> {
        let with_new: Vec<&str> = settled.iter().filter(|d| !matches!(d.status, DeployStatus::Failed | DeployStatus::Canceled)).map(|d| d.environment.as_str()).collect();
        let mut with_new: Vec<String> = with_new.into_iter().map(str::to_string).collect();
        if with_new.is_empty() {
            // Not the rotation's own: a deploy someone made since, or a template built since (an
            // environment woken), read the new one too.
            with_new = self.read_since(service, until).await?;
        }
        if !with_new.is_empty() {
            return Ok((false, format!("{why}: the database's new credential stays, as {} run{} with it; what still runs with the old one opens no new connection until it's redeployed", with_new.join(", "), if with_new.len() == 1 { "s" } else { "" })));
        }
        let new = match self.deps.resources.unrotate(kind, r#ref, &rotated.undo).await {
            Ok(new) => new,
            Err(e) => {
                tracing::warn!(service, kind = kind.as_str(), r#ref, error = %e, "apps: a rotation whose redeploy failed couldn't put the old credential back");
                None
            }
        };
        let Some(n) = new else {
            return Ok((false, format!("{why}, and the database's old credential couldn't be put back (rotated again meanwhile, or the database didn't answer): the new one stays, and what still runs with the old one opens no new connection until it's redeployed")));
        };
        let now = self.db(|s| s.now()).await?;
        let (sid, r, old) = (service.to_string(), r#ref.to_string(), rotated.kept);
        self.db(move |s| s.rolled_back_held(&sid, kind, &r, &old, &n, (until, now))).await?;
        Ok((true, format!("{why}: the link keeps its old credential, which works again; the new one's sessions end once nothing runs with it")))
    }

    /// The environments that use the link where something read its variables after `until`: a
    /// deployment made since that didn't fail, or a template or instance built since. What
    /// [`Apps::holds`] asks of a window, for the one that's still open.
    async fn read_since(self: &Arc<Self>, service: &str, until: i64) -> Result<Vec<String>> {
        let sid = service.to_string();
        let (uses, made) = self
            .db(move |s| {
                let now = s.now()?;
                let mut uses = Vec::new();
                for e in s.environments(&sid)? {
                    if !e.ephemeral && !s.env_data(&sid, &e.name)? {
                        uses.push(e.name);
                    }
                }
                let made: Vec<String> = s.deployments_made(&sid, until, now)?.into_iter().filter(|(_, env, st)| uses.contains(env) && !matches!(st, DeployStatus::Failed | DeployStatus::Canceled)).map(|(_, env, _)| env).collect();
                Ok((uses, made))
            })
            .await?;
        let mut out: Vec<String> = Vec::new();
        for env in uses {
            let built = self.lives.lock().get(&crate::env_key(service, &env)).is_some_and(|l| l.built_within(until, i64::MAX));
            if built || made.contains(&env) {
                out.push(env);
            }
        }
        Ok(out)
    }

    /// Follow `made` (environment, deployment) until none is queued or in progress, for
    /// [`FOLLOW`] at most: their states then.
    async fn follow(self: &Arc<Self>, service: &str, made: &[(String, String)]) -> Result<Vec<Redeployed>> {
        let made: Vec<(String, String, String)> = made.iter().map(|(env, id)| (service.to_string(), env.clone(), id.clone())).collect();
        Ok(self.follow_all(&made).await?.into_iter().map(|(_, d)| d).collect())
    }

    /// [`Apps::follow`] of deployments (service, environment, deployment) of several services.
    pub(crate) async fn follow_all(self: &Arc<Self>, made: &[(String, String, String)]) -> Result<Vec<(String, Redeployed)>> {
        let mut changes = self.subscribe_changes();
        let deadline = tokio::time::Instant::now() + FOLLOW;
        let services: HashSet<String> = made.iter().map(|(s, _, _)| s.clone()).collect();
        loop {
            let ids = made.to_vec();
            let now: Vec<(String, Redeployed)> = self
                .db(move |s| ids.iter().map(|(svc, env, id)| Ok((svc.clone(), Redeployed { environment: env.clone(), id: id.clone(), status: s.deployment(id)?.status }))).collect::<Result<Vec<_>>>())
                .await?;
            if now.iter().all(|(_, d)| !d.status.pending()) || tokio::time::Instant::now() >= deadline {
                return Ok(now);
            }
            // A change of one of the services, or a second (a missed message, another node's write).
            loop {
                match tokio::time::timeout(Duration::from_secs(1), changes.recv()).await {
                    Ok(Ok(s)) if !services.contains(&s) => continue,
                    _ => break,
                }
            }
        }
    }

    /// Revoke each link credential due for a try at `now` (the database's clock;
    /// [`Store::link_revocations`]) that nothing runs with any more, on the service's owner (what
    /// runs is known there); a deleted service's, and those nothing may run with (unlinked:
    /// [`Revocation::unheld`]; a service nobody calls has no owner), on one node. Every ten seconds
    /// from the reaper; how many it revoked.
    ///
    /// [`Store::link_revocations`]: crate::store::Store::link_revocations
    pub async fn revoke_pass(self: &Arc<Self>, now: i64) -> usize {
        let Ok(rows) = self.db(move |s| s.link_revocations(now)).await else { return 0 };
        let mut revoked = 0;
        for r in rows {
            let sid = r.service.clone();
            let gone = matches!(self.db(move |s| s.service_any(&sid)).await, Err(Error::NotFound(_)));
            if !(self.owns(&r.service) || ((gone || r.unheld()) && self.deps.cluster.singleton("apps:link-revocations"))) {
                continue;
            }
            // Past its grace it goes whatever runs: no hold is open-ended.
            let due = r.deadline.is_some_and(|d| d <= now);
            if !gone && !due && !r.unheld() {
                match self.holding(&r).await.map(|h| !h.is_empty()) {
                    Ok(false) => {}
                    Ok(true) => continue,
                    Err(e) => {
                        tracing::warn!(service = %r.service, kind = r.kind.as_str(), r#ref = %r.r#ref, error = %e, "apps: whether a link's old credential is still in use couldn't be read");
                        continue;
                    }
                }
            }
            let row = Arc::new(r);
            let claim = row.clone();
            if !self.db(move |s| s.claim_revocation(&claim, now)).await.unwrap_or(false) {
                continue;
            }
            if self.try_revocation(row, now).await {
                revoked += 1;
            }
        }
        // And templates' rotated passwords, as their own (`template_rotate.rs`).
        self.template_revoke_pass(now).await;
        // And template previews no preview links any more (`template_previews.rs`).
        self.template_previews_pass().await;
        revoked
    }

    /// One try at a claimed revocation, and what came of it recorded: whether it's revoked.
    async fn try_revocation(self: &Arc<Self>, row: Arc<Revocation>, now: i64) -> bool {
        let (service, kind, r#ref) = (row.service.as_str(), row.kind, row.r#ref.as_str());
        let tried = match &row.kept {
            None => Err(anyhow::anyhow!("no key this node has opens what was kept of it")),
            Some(kept) => match Retire::of(kept) {
                // roll secrets' to end, as whoever rotated it. Whatever it answers, its own grace
                // ends it anyway, so the row goes: a refusal (they can't reach it any more, the
                // key changed or went) is in the log.
                Some(ret) => {
                    let sid = service.to_string();
                    if let Ok(svc) = self.db(move |s| s.service(&sid)).await
                        && let Err(e) = self.deps.secrets.retire_previous(&svc.project, &ret.env, service, &ret.key, ret.version, &ret.by).await
                    {
                        tracing::info!(service, kind = kind.as_str(), r#ref, env = %ret.env, error = %e, "apps: roll secrets didn't retire a link key's previous credential early; its grace ends it");
                    }
                    Ok(())
                }
                None => self.deps.resources.unlink(kind, r#ref, kept).await,
            },
        };
        if let Err(e) = &tried {
            tracing::warn!(service, kind = kind.as_str(), r#ref, error = %e, "apps: a link's credential couldn't be revoked; tried again");
        }
        let (done, ok) = (row.clone(), tried.is_ok());
        match self.db(move |s| s.finish_revocation(&done, ok, now)).await {
            Ok(Some((tries, theirs))) => self.say_revoke_failing(&row, tries, theirs).await,
            Ok(None) => {}
            Err(e) => tracing::warn!(service, kind = kind.as_str(), r#ref, error = %e, "apps: a link revocation's try wasn't recorded"),
        }
        ok
    }

    /// Revoke now what a store call just claimed for this ([`Store::owe_revocation`]). What fails
    /// is tried again by [`Apps::revoke_pass`].
    ///
    /// [`Store::owe_revocation`]: crate::store::Store::owe_revocation
    pub(crate) async fn revoke_owed(self: &Arc<Self>, owed: Revocation) {
        let now = self.db(|s| s.now()).await.unwrap_or_else(|_| code_sql::now_ms());
        self.try_revocation(Arc::new(owed), now).await;
    }

    /// End a credential just made that its link didn't take ([`Store::owe_unless_linked`]): recorded
    /// first, then revoked as [`Apps::revoke_owed`] does. While the store can't say whether the link
    /// has it, it isn't touched: that is asked again for some minutes, by nobody's request.
    ///
    /// [`Store::owe_unless_linked`]: crate::store::Store::owe_unless_linked
    pub(crate) async fn end_untaken(self: &Arc<Self>, service: &str, kind: LinkKind, r#ref: &str, kept: &str) {
        let (sid, r, k) = (service.to_string(), r#ref.to_string(), kept.to_string());
        let owed = move |this: Arc<Self>| {
            let (sid, r, k) = (sid.clone(), r.clone(), k.clone());
            async move { this.db(move |s| s.owe_unless_linked(&sid, kind, &r, &k)).await }
        };
        match owed(self.clone()).await {
            Ok(Some(o)) => return self.revoke_owed(o).await,
            Ok(None) => return,
            Err(e) => tracing::warn!(service, kind = kind.as_str(), r#ref, error = %e, "apps: a credential its link didn't take couldn't be recorded to be revoked; tried again"),
        }
        let (this, service, r#ref) = (self.clone(), service.to_string(), r#ref.to_string());
        tokio::spawn(async move {
            for wait in [1, 5, 30, 120, 600] {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                match owed(this.clone()).await {
                    Ok(Some(o)) => return this.revoke_owed(o).await,
                    Ok(None) => return,
                    Err(_) => {}
                }
            }
            tracing::error!(service, kind = kind.as_str(), r#ref, "apps: a credential its link didn't take couldn't be recorded: it works until somebody deletes it at the product");
        });
    }

    /// A revocation failing for an hour (its `link.revoke_failed` is written): said in the log of
    /// each environment that uses the link (`theirs`: the service is still its project's), and to
    /// the operator. It's still tried, hourly.
    async fn say_revoke_failing(self: &Arc<Self>, r: &Revocation, tries: i64, theirs: bool) {
        tracing::error!(service = %r.service, kind = r.kind.as_str(), r#ref = %r.r#ref, tries, "apps: a link's old credential has failed to be revoked for an hour; still tried hourly");
        if !theirs {
            return;
        }
        let sid = r.service.clone();
        let envs = self
            .db(move |s| {
                let mut out = Vec::new();
                for e in s.environments(&sid)? {
                    if !e.ephemeral && !s.env_data(&sid, &e.name)? {
                        out.push(e.name);
                    }
                }
                Ok(out)
            })
            .await
            .unwrap_or_default();
        for env in envs {
            self.logs.sink(format!("env:{}/{env}", r.service), crate::logs::Stream::System).line(format!(
                "the {} link {}'s old credential couldn't be revoked for an hour ({tries} tries): it still works until it is; roll keeps trying hourly (revoke it at the product to end it now)",
                r.kind.as_str(),
                r.r#ref
            ));
        }
    }

    /// What may still run with `r`'s credential, by environment: a deployment made in its window
    /// in an environment that uses the link (one environment's, for a [`Retire`]) that's live
    /// there, still to go live, or still has an instance (one draining, a run, one asked for at
    /// its own URL); or a template or instance of such an environment whose variables were read
    /// in its window, whatever its deployment (an old one's template made again while it slept;
    /// no deployment named). Empty: nothing.
    async fn holding(self: &Arc<Self>, r: &Revocation) -> Result<Vec<(String, Option<String>)>> {
        self.holding_in(&r.service, r.since, r.until, r.windows.clone(), r.kept.as_deref().and_then(Retire::of).map(|x| x.env)).await
    }

    /// [`Apps::holding`] of `service` for a credential current from `since` to `until` (each
    /// environment's window ending sooner where `windows` says), in `only` or every standard
    /// environment. What its instances and templates read is known on the service's owner; another
    /// node judges by its deployments alone.
    pub(crate) async fn holding_in(self: &Arc<Self>, service: &str, since: i64, until: i64, windows: std::collections::BTreeMap<String, i64>, only: Option<String>) -> Result<Vec<(String, Option<String>)>> {
        let sid = service.to_string();
        // Each environment's window: a handed-over credential's ends at that environment's move.
        let window = move |env: &str| windows.get(env).copied().unwrap_or(until).min(until);
        let w = window.clone();
        let (uses, actives, made) = self
            .db(move |s| {
                let mut uses = HashSet::new();
                let mut actives = HashSet::new();
                let mut made: Vec<(String, String, DeployStatus)> = Vec::new();
                // Every standard environment, `data: "branch"` ones too: one switched since may
                // still run a deployment made with it (the switch doesn't redeploy).
                for e in s.environments(&sid)? {
                    if !e.ephemeral && only.as_ref().is_none_or(|o| *o == e.name) {
                        made.extend(s.deployments_made(&sid, since, w(&e.name))?.into_iter().filter(|(_, env, _)| *env == e.name));
                        uses.insert(e.name.clone());
                        actives.extend(e.active);
                    }
                }
                Ok((uses, actives, made))
            })
            .await?;
        let mut out: Vec<(String, Option<String>)> = made.iter().filter(|(id, _, st)| actives.contains(id) || st.pending() || *st == DeployStatus::Ready).map(|(id, env, _)| (env.clone(), Some(id.clone()))).collect();
        for env in &uses {
            if self.lives.lock().get(&crate::env_key(service, env)).is_some_and(|l| l.built_within(since, window(env))) {
                out.push((env.clone(), None));
            }
        }
        let names = self.deps.runtime.list(Some(service)).await;
        for (id, env, _) in &made {
            if out.iter().any(|(_, d)| d.as_ref() == Some(id)) {
                continue;
            }
            let prefix = crate::live::instance_prefix(service, env, id);
            let live = self.lives.lock().get(&crate::env_key(service, env)).cloned();
            if names.iter().any(|n| n.starts_with(&prefix)) || live.is_some_and(|l| l.serving(id).is_some() || l.draining().contains(id)) {
                out.push((env.clone(), Some(id.clone())));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};

    /// roll apps counts as running on the fleet only while a live node holds its notifier's lease:
    /// never on a lone node that has no record, and not once the holder let it go.
    #[test]
    fn runs_on_counts_only_a_held_notifier_lease() {
        let lone = Cluster::join(Box::new(Memory::solo()), ClusterConfig::for_tests("n0", "http://127.0.0.1:1", b"0123456789abcdef".to_vec())).unwrap();
        assert!(!super::runs_on(&lone).unwrap(), "a single node with no record");
        let store = MemoryStore::new();
        let join = |id: &str| Cluster::join(Box::new(Memory::new(store.clone())), ClusterConfig::for_tests(id, format!("http://{id}.test"), b"0123456789abcdef".to_vec())).unwrap();
        let (apps, other) = (join("n1"), join("n2"));
        assert!(apps.acquire(&format!("singleton:{}", crate::notify::SINGLETON)).unwrap().is_some());
        assert!(super::runs_on(&other).unwrap(), "held by a live node");
        apps.leave();
        assert!(!super::runs_on(&other).unwrap(), "released: its record stays, and doesn't count");
    }
}
