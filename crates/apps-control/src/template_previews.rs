//! A template's database in a preview (docs/apps/README.md, "Templates in previews"; Railway's PR
//! environments duplicate database templates, Render's preview environments make the blueprint's
//! private services). A preview environment (an ephemeral one) of a template service is the
//! template's own: an empty volume and passwords made for it (sealed, in roll apps' rows, never
//! the base's), asleep when nothing uses it, never backed up. A preview of a service that links a
//! template gets one when the template has none of that name, deleted once no preview of that
//! name links it. Its data from the base is a volume restore `from` the base (the restore's
//! checks), never into a preview of code from outside the repo.

use crate::model::{DeployStatus, LinkKind, Source, Trigger};
use crate::store::{EnvRow, NewDeployment, ServiceRow};
use crate::template::Template;
use crate::{Apps, Audit, Code, Error, Result};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

/// `template_preview:<service>/<env>`: a template's preview environment made for the previews of
/// that name that link it, its `created_at` the value (none: made by whoever made it, roll
/// previews among the project's services, and theirs to delete). Written in the write that makes
/// the environment, and gone with it (`Store::delete_environment` drops its state).
pub(crate) const MADE: &str = "template_preview:";
/// `preview_trust:<service>/<env>`: whether the preview's code is the repo's own, as roll previews
/// (the operator) said it (`access.untrusted`: `1` untrusted, `0` not), kept apart from `access`
/// so `access: null` (a public preview) never clears it. None: untrusted.
pub(crate) const TRUST: &str = "preview_trust:";
/// Work on a template preview its service's owner does (on a fleet the request that asks may run
/// elsewhere): `template_preview_kick:` deploys its queued deployment, `template_preview_sleep:`
/// puts it to sleep. Taken by the owner's pass every 10 s, gone with the environment.
const KICK: &str = "template_preview_kick:";
const SLEEP: &str = "template_preview_sleep:";
/// `preview_seeded:<service>/<env>`: a `pv-` environment's volume holds another environment's
/// data (a restore `from` it): deleted if the preview stops being the repo's own code. Work kept
/// for the owner when asked elsewhere: `preview_drop:`.
pub(crate) const SEEDED: &str = "preview_seeded:";
const DROP: &str = "preview_drop:";
/// `preview_reset:<service>/<env>`: a template preview a data reset empties (`Apps::reset_preview_data`),
/// kept for its owner when the reset ran on another node's.
const RESET: &str = "preview_reset:";

/// `preview_reset_made:<service>/<env>`: a template preview a data reset made again, its
/// `created_at` the value; gone with the environment. Until a deployment of the project's other
/// services in that environment takes its new passwords, nothing has written into it: a reset
/// keeps it ([`crate::store::Store::reset_plan_one`]).
pub(crate) const RESET_MADE: &str = "preview_reset_made:";

/// The audit's why for a template preview a data reset deleted.
const RESET_WHY: &str = "its preview's data was reset: made again empty";

/// The refusal past a project's cap of template previews.
pub(crate) fn template_cap_refusal(open: usize, cap: usize) -> Error {
    match cap {
        0 => Error::Refused(Code::LimitReached, "a preview's database: this node makes no template previews (ROLL_APPS_TEMPLATE_PREVIEWS=0)".into()),
        _ => Error::Refused(Code::LimitReached, format!("a preview's database: the project has {open} template previews open, and this node allows {cap} (each runs a database of its own, up to 1 CPU and 1 GiB while awake, and its volume): close a preview first")),
    }
}

/// `template_preview_left_out:<service>/<env>`: a template preview made while the deployment's
/// preview databases were at the node's cap (`ROLL_APPS_TEMPLATE_PREVIEWS_NODE`; every project's
/// counted: a volume's node isn't in the catalog). It runs nothing, as with
/// `ROLL_APPS_TEMPLATE_PREVIEWS=0`: no passwords, no volume, not counted, and the previews that
/// link it come up without it (one owner's previews never stop another project's whole). Written
/// in the write that makes it ([`crate::store::Store::put_environment_capped`]); gone with it.
pub(crate) const LEFT_OUT: &str = "template_preview_left_out:";

/// Why a template preview runs nothing: this node makes none.
const OFF_WHY: &str = "this node makes no template previews (ROLL_APPS_TEMPLATE_PREVIEWS=0)";
/// Why a template preview runs nothing: made at the node's cap.
const AT_CAP_WHY: &str = "the node's preview databases were at their cap when it was made (ROLL_APPS_TEMPLATE_PREVIEWS_NODE)";
/// How a left-out one is tried again.
pub(crate) const RETRIED: &str = "the preview's next deploy tries again once there's room, as does a data reset";

/// The audit's why for a deleted template service's preview databases.
const DELETED_WHY: &str = "its template service was deleted: a preview's database is made again, empty, by its preview";

/// Why nothing is restored into `env`, a preview's environment whose code may be from outside the
/// repo.
fn untrusted_restore(env: &str) -> String {
    format!("{env} may run code from outside the repo: nothing is restored into it (its code would read the data)")
}

/// Why an environment of a template runs nothing ([`Apps::template_env_off`]).
pub(crate) enum Off {
    /// A preview's database left out: this node makes none, or it was made at the node's cap.
    LeftOut(&'static str),
    /// It has no root password (the variable named): its image would start without
    /// authentication, or not at all.
    NoPassword(&'static str),
}

impl Off {
    /// Why, for a skipped deployment's message and a refusal.
    pub(crate) fn why(&self) -> String {
        match self {
            Off::LeftOut(why) => format!("a preview's database left out ({why}); {RETRIED}"),
            Off::NoPassword(var) => format!("it has no {var} (a database never runs without its passwords): set it in the environment's variables"),
        }
    }
}

/// Whether `row`'s volume is never backed up, and has no backups to restore: a template's preview
/// (it goes with the preview), or a preview's environment ever seeded from another environment
/// (its files would be that environment's data, kept under the preview's name).
pub(crate) fn never_backed_up(s: &crate::store::Store, svc: &ServiceRow, row: &EnvRow) -> Result<bool> {
    Ok((row.ephemeral && svc.template.is_some()) || (row.name.starts_with("pv-") && s.get_state(&format!("{SEEDED}{}/{}", svc.id, row.name))?.is_some()))
}

/// Whether template preview `row` is the incarnation a data reset made (or kept): a reset takes
/// the mark off one it's about to delete before it sets the seed due, so a seed due from it never
/// counts the one it deletes.
pub(crate) fn reset_made(s: &crate::store::Store, row: &EnvRow) -> Result<bool> {
    Ok(s.get_state(&format!("{RESET_MADE}{}/{}", row.service, row.name))? == Some(row.created_at.to_string()))
}

/// What a data reset does with each template preview a preview links
/// ([`Apps::empty_template_previews`]).
pub(crate) struct ResetPlan {
    /// Deleted and made again empty.
    drop: Vec<ServiceRow>,
    /// Made empty by a reset just before, and unused since: kept as it is.
    kept: Vec<String>,
}

impl Apps {
    /// Which template previews a data reset of `env` empties: each ephemeral one of its name that
    /// `svc` links, but one a reset just made that nothing used ([`crate::store::Store::reset_plan_one`]). Those it will delete stop counting as a reset's
    /// (their mark goes) before the seed is set due.
    pub(crate) async fn reset_plan(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow) -> Result<ResetPlan> {
        let mut plan = ResetPlan { drop: Vec::new(), kept: Vec::new() };
        if svc.template.is_some() {
            return Ok(plan);
        }
        for (t, _) in self.linked_templates(svc).await? {
            let (tid, e) = (t.id.clone(), env.name.clone());
            // Read and decided in one write: nothing makes or uses it in between.
            let kept = self.db(move |s| s.reset_plan_one(&tid, &e)).await?;
            match kept {
                Some(true) => plan.kept.push(t.name),
                Some(false) => plan.drop.push(t),
                None => {}
            }
        }
        Ok(plan)
    }

    /// Why `row` of `svc` is a template's preview left out: this node makes none
    /// (`ROLL_APPS_TEMPLATE_PREVIEWS=0`), or it was made at the node's cap ([`LEFT_OUT`]). It has
    /// no passwords and no volume. None: it isn't one.
    pub(crate) async fn template_left_out(self: &Arc<Self>, svc: &ServiceRow, row: &EnvRow) -> Result<Option<&'static str>> {
        if svc.template.is_none() || !row.ephemeral {
            return Ok(None);
        }
        if self.cfg.template_previews == 0 {
            return Ok(Some(OFF_WHY));
        }
        let k = format!("{LEFT_OUT}{}/{}", svc.id, row.name);
        Ok(self.db(move |s| s.get_state(&k)).await?.map(|_| AT_CAP_WHY))
    }

    /// Why nothing of `row` of `svc`, an environment of a template, may run: a preview's left
    /// out ([`Apps::template_left_out`]), or any environment without its root password (a
    /// lasting one is given its passwords as it's made, [`Apps::template_env_own`]; a preview's,
    /// [`Apps::template_preview_own`]). None: it runs.
    pub(crate) async fn template_env_off(self: &Arc<Self>, svc: &ServiceRow, row: &EnvRow) -> Result<Option<Off>> {
        let Some(t) = svc.template.as_deref().and_then(|t| Template::parse(t).ok()) else { return Ok(None) };
        if let Some(why) = self.template_left_out(svc, row).await? {
            return Ok(Some(Off::LeftOut(why)));
        }
        let (sid, e, var) = (svc.id.clone(), row.name.clone(), t.root_password());
        Ok((!self.db(move |s| s.holds_variable(&sid, &e, var)).await?).then_some(Off::NoPassword(var)))
    }

    /// The one refusal of anything that would start or fill an environment of a template that
    /// runs nothing ([`Apps::template_env_off`]: a promote, a redeploy, a rollback, a restart, a
    /// wake, a restore): it would run a database without its passwords. A deploy is answered
    /// `inactive` instead (`Apps::deploy_as`). Fails closed: a read that fails refuses (only a
    /// service or environment that isn't there passes, for the caller's own 404).
    pub(crate) async fn refuse_template_env_off(self: &Arc<Self>, service: &str, env: &str) -> Result<()> {
        let (sid, e) = (service.to_string(), env.to_string());
        let (svc, row) = match self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await {
            Ok(both) => both,
            Err(Error::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        match self.template_env_off(&svc, &row).await? {
            Some(off) => Err(Error::Conflict(format!("nothing of {env} of {} runs: {}", svc.name, off.why()))),
            None => Ok(()),
        }
    }

    /// A lasting environment of a template, new (not production, which gets them with the
    /// service): its passwords made, sealed, before anything deploys it, as production's are. Never
    /// over any it has (one moved to roll secrets included).
    pub(crate) async fn template_env_own(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow) -> Result<()> {
        let Some(t) = svc.template.as_deref().and_then(|t| Template::parse(t).ok()).filter(|_| !env.ephemeral) else { return Ok(()) };
        let (sid, e) = (svc.id.clone(), env.name.clone());
        let set: BTreeMap<String, String> = t.variables().into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        if self.db(move |s| s.seed_variables(&sid, &e, t.server_held(), &set)).await? {
            self.logs.sink(format!("env:{}/{}", svc.id, env.name), crate::logs::Stream::System).line(format!("{}: its own passwords (sealed), as production's", t.name()));
            self.settings_changed();
        }
        Ok(())
    }

    /// The templates `svc` links whose environment `env` is a preview's left out
    /// ([`Apps::template_left_out`]; with none made at all on a node that makes none), each with
    /// why: a preview's seed doesn't run without them.
    pub(crate) async fn left_out_templates(self: &Arc<Self>, svc: &ServiceRow, env: &str) -> Vec<(String, &'static str)> {
        let mut out = Vec::new();
        for (t, _) in self.linked_templates(svc).await.unwrap_or_default() {
            let (tid, e) = (t.id.clone(), env.to_string());
            match self.db(move |s| s.environment_if(&tid, &e)).await {
                Ok(Some(r)) => {
                    if let Ok(Some(why)) = self.template_left_out(&t, &r).await {
                        out.push((t.name, why));
                    }
                }
                Ok(None) if self.cfg.template_previews == 0 => out.push((t.name, OFF_WHY)),
                _ => {}
            }
        }
        out
    }

    /// A template service being deleted: each of its preview databases (its ephemeral
    /// environments) deleted now, instances then volume, not kept for a restore: previews make
    /// them again, empty, and one kept would hold a place in the caps while the service is
    /// deleted, and for good once restored. One that can't go now keeps its mark: the pass
    /// leaves a deleted service's alone, so a restore finds it as before and the purge removes it.
    pub(crate) async fn drop_template_previews(self: &Arc<Self>, service: &str) {
        let sid = service.to_string();
        let envs = match self.db(move |s| s.environments(&sid)).await {
            Ok(envs) => envs,
            Err(err) => {
                tracing::warn!(service, error = %err, "apps: a deleted template's preview databases weren't read; they stay until its purge");
                return;
            }
        };
        for env in envs.into_iter().filter(|e| e.ephemeral) {
            if let Err(err) = self.drop_preview_env(service, &env.name, DELETED_WHY).await {
                tracing::warn!(service, env = %env.name, error = %err, "apps: a deleted template's preview database stays until its purge");
            }
        }
    }

    /// The one rule for a restore into a preview's environment (`pv-`), whatever its source (its
    /// own backups included: one taken while it held another environment's data is that data):
    /// refused while the preview may run code from outside the repo.
    pub(crate) async fn refuse_untrusted_restore(self: &Arc<Self>, project: &str, env: &str) -> Result<()> {
        if env.starts_with("pv-") && self.preview_untrusted(project, env).await? {
            return Err(Error::Forbidden(untrusted_restore(env)));
        }
        Ok(())
    }

    /// Why a volume restore into `row` of `svc` is refused, whatever the backup, as the
    /// environment shows it: a preview's environment with a volume only, by the restore's own
    /// two checks ([`Apps::refuse_untrusted_restore`], [`Apps::template_env_off`]). A read that
    /// fails says nothing; the restore itself still fails closed.
    pub(crate) async fn restore_refused(self: &Arc<Self>, svc: &ServiceRow, row: &EnvRow) -> Option<String> {
        if !row.name.starts_with("pv-") || svc.run.volume.is_none() {
            return None;
        }
        if self.preview_untrusted(&svc.project, &row.name).await.ok()? {
            return Some(untrusted_restore(&row.name));
        }
        self.template_env_off(svc, row).await.ok()?.map(|off| format!("{} runs nothing: {}", row.name, off.why()))
    }

    /// The lock a restore into `env` of `service` holds from recording its seed to its check after
    /// the write, and a trust drop takes before deleting the environment: one waits for the other.
    /// Held until the guard drops; the map forgets it then unless another is waiting.
    pub(crate) async fn seed_lock(&self, service: &str, env: &str) -> SeedHeld<'_> {
        let key = format!("{service}/{env}");
        let lock = self.seed_locks.lock().entry(key.clone()).or_default().clone();
        SeedHeld { apps: self, key, held: Some(lock.lock_owned().await) }
    }

    /// A seeded preview environment deleted (its trust dropped), after any restore into it ends.
    pub(crate) async fn drop_seeded_env(self: &Arc<Self>, service: &str, env: &str) -> Result<()> {
        self.drop_preview_env(service, env, "seeded while its preview was the repo's own code; it isn't any more").await
    }

    /// A template's preview environment deleted (instances, then the volume: the delete's own
    /// order), after any restore into it ends.
    async fn drop_preview_env(self: &Arc<Self>, service: &str, env: &str, why: &str) -> Result<()> {
        let _held = self.seed_lock(service, env).await;
        let audit = Audit::service("environment.removed", service, env, None, json!({ "why": why }));
        // (Boxed: a delete's future inside its callers' would be past the compiler's depth.)
        let gone: std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> = Box::pin(self.delete_environment(service, env, Some(audit)));
        match gone.await {
            Ok(()) => {}
            // Gone already: that delete removed its volume, or an environment made again of its
            // name will (`ensure_environment_as`).
            Err(Error::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        }
        // Not done until its volume is gone: one that stays holds what was seeded (the
        // environment made again would be refused over it anyway). The PUT is tried again.
        if let Err(err) = self.deps.runtime.remove_volume(&crate::volume_name(service, env)).await {
            tracing::warn!(service, env, error = %format!("{err:#}"), "apps: a trust drop's volume stays");
            return Err(Error::Conflict(format!("{env}'s seeded volume couldn't be removed yet ({err:#}); try again")));
        }
        Ok(())
    }

    /// The template services of `svc`'s project it links (another service's URLs).
    pub(crate) async fn linked_templates(self: &Arc<Self>, svc: &ServiceRow) -> Result<Vec<(ServiceRow, Template)>> {
        let (sid, p) = (svc.id.clone(), svc.project.clone());
        self.db(move |s| {
            let mut out = Vec::new();
            for (kind, r, ..) in s.links_minted(&sid)? {
                let Ok(t) = s.service(&r) else { continue };
                if kind != LinkKind::Service || t.project != p {
                    continue;
                }
                if let Some(tpl) = t.template.as_deref().and_then(|n| Template::parse(n).ok()) {
                    out.push((t, tpl));
                }
            }
            Ok(out)
        })
        .await
    }

    /// Room in `project` for `more` template previews, or the refusal naming the project's cap
    /// (the project's own doing): each is a database or broker of its own (up to 1 CPU and 1 GiB
    /// while awake, and its volume on the node's disk). A read before anything is made, so a
    /// preview of a service that links some is refused whole; the write that makes each one counts
    /// again ([`Store::put_environment_capped`]). With a project cap of 0 none is made, and at the
    /// node's cap each is left out ([`LEFT_OUT`]): a linking preview comes up without them.
    pub(crate) async fn template_preview_room(self: &Arc<Self>, project: &str, more: usize) -> Result<()> {
        let cap = self.cfg.template_previews;
        if more == 0 || cap == 0 {
            return Ok(());
        }
        let p = project.to_string();
        let open = self.db(move |s| s.template_previews_open(&p)).await?;
        match open + more <= cap {
            true => Ok(()),
            false => Err(template_cap_refusal(open, cap)),
        }
    }

    /// `GET /v1/apps/health`'s `template_previews`: how many are open across every project, and
    /// this node's cap on them.
    pub(crate) async fn template_previews_health(self: &Arc<Self>) -> Result<serde_json::Value> {
        let open = self.db(|s| s.template_previews_open_all()).await?;
        Ok(json!({ "open": open, "cap": self.cfg.template_previews_node }))
    }

    /// A template service's preview environment made its own: passwords made for it (sealed),
    /// unless it has some of the template's already, and asleep when nothing uses it (no instance
    /// kept up). True when its variables were made now.
    /// With a cap of 0 none runs: it gets none, so links leave it out.
    pub(crate) async fn template_preview_own(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow) -> Result<bool> {
        let Some(t) = svc.template.as_deref().and_then(|t| Template::parse(t).ok()).filter(|_| env.ephemeral) else { return Ok(false) };
        if self.template_left_out(svc, env).await?.is_some() {
            return Ok(false);
        }
        let (sid, e) = (svc.id.clone(), env.name.clone());
        let made = self
            .db(move |s| {
                let mut run = s.environment(&sid, &e)?.run;
                if run.get("min_instances") != Some(&json!(0)) {
                    run.insert("min_instances".into(), json!(0));
                    s.set_env_run(&sid, &e, &run)?;
                }
                let set: BTreeMap<String, String> = t.variables().into_iter().map(|(k, v)| (k.to_string(), v)).collect();
                s.seed_variables(&sid, &e, t.server_held(), &set)
            })
            .await?;
        if made {
            self.logs.sink(format!("env:{}/{}", svc.id, env.name), crate::logs::Stream::System).line(format!("a preview's {}: its own passwords (sealed) and an empty volume, asleep when nothing uses it, never backed up", t.name()));
            self.settings_changed();
        }
        Ok(made)
    }

    /// For `svc`'s preview environment `env`: each template it links gets an environment of that
    /// name (made and deployed when it has none, given its own passwords when it has none of
    /// them), on the same network. A template's environment of that name that isn't a preview is
    /// left as it is (its own data, as before). What couldn't be done is a line each, for the
    /// caller's log.
    pub(crate) async fn template_previews(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow) -> Vec<String> {
        if !env.ephemeral || svc.template.is_some() {
            return Vec::new();
        }
        if self.cfg.template_previews == 0 {
            let names: Vec<String> = self.linked_templates(svc).await.unwrap_or_default().into_iter().map(|(t, _)| t.name).collect();
            return match names.is_empty() {
                true => Vec::new(),
                false => vec![format!("{} get no {} environment: this node makes no template previews (ROLL_APPS_TEMPLATE_PREVIEWS=0), so their variables are left out", names.join(", "), env.name)],
            };
        }
        let mut said = Vec::new();
        for (t, tpl) in self.linked_templates(svc).await.unwrap_or_default() {
            match self.template_preview(svc, env, &t).await {
                Ok(Made::Up) => {}
                Ok(Made::TakenBackIn) => said.push(format!("{}'s {} environment, left out at the node's cap, is made now that there's room (its passwords reach this preview's deployments from now on)", t.name, env.name)),
                Ok(Made::LeftOut(why)) => said.push(format!("{} gets no {} environment: {why}, so its variables are left out; {RETRIED}", t.name, env.name)),
                Err(e) => {
                    tracing::warn!(service = %svc.id, env = %env.name, template = %t.id, error = %e, "apps: a preview's template database wasn't made");
                    said.push(format!("{} ({}) has no {} environment of its own: {e}", t.name, tpl.name(), env.name));
                }
            }
        }
        // None left out now: a seed skipped for one runs after the next deploy that goes live.
        if self.left_out_templates(svc, &env.name).await.is_empty() {
            self.seed_due_after_left_out(svc, env).await;
        }
        said
    }

    /// `t`'s preview for `svc`'s preview `env`, made, given its passwords and deployed as needed.
    /// One left out at the node's cap is taken back in when there's room now, counted in the
    /// write that takes it back ([`crate::store::Store::take_left_out_if_room`]).
    async fn template_preview(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow, t: &ServiceRow) -> Result<Made> {
        let (tid, e) = (t.id.clone(), env.name.clone());
        let existing = self.db(move |s| s.environment_if(&tid, &e)).await?;
        let mut back = false;
        let (row, fresh) = match existing {
            Some(r) if !r.ephemeral => return Ok(Made::Up),
            Some(r) if self.template_left_out(t, &r).await? == Some(AT_CAP_WHY) => {
                let cap = crate::store::PreviewCap { project: t.project.clone(), cap: self.cfg.template_previews, node: self.cfg.template_previews_node, mark: false };
                let (tid, e) = (t.id.clone(), env.name.clone());
                back = self.db(move |s| s.take_left_out_if_room(&tid, &e, &cap)).await?;
                (r, false)
            }
            Some(r) => (r, false),
            None => {
                let pname = {
                    let (this, p) = (self.clone(), t.project.clone());
                    tokio::task::spawn_blocking(move || this.project_name(&p)).await.map_err(|e| Error::Internal(e.to_string()))??
                };
                // Counted against the cap, and marked ours, in the write that makes it.
                let row = self.ensure_environment_as(t, &env.name, Some(None), Some(true), &pname, true).await?;
                self.audit("environment.preview", &t.id, &env.name, None, json!({ "for": svc.id })).await;
                (row, true)
            }
        };
        if let Some(why) = self.template_left_out(t, &row).await? {
            return Ok(Made::LeftOut(why));
        }
        // On the preview's network: a closed preview's services reach each other on its closed one.
        let made = self.made_here(&row).await;
        if (fresh || made) && (row.egress != env.egress || row.egress_by != env.egress_by) {
            let (tid, e, eg, by) = (t.id.clone(), env.name.clone(), env.egress.clone(), env.egress_by.clone());
            self.db(move |s| s.set_egress(&tid, &e, &eg, by.as_deref())).await?;
            self.settings_changed();
        }
        let seeded = self.template_preview_own(t, &row).await?;
        // Made here and never live (its first deploy failed): again, unless one is under way.
        let (tid, e) = (t.id.clone(), env.name.clone());
        let retry = made && row.active.is_none() && !self.db(move |s| Ok(s.pending_deployments(&tid)?.iter().any(|d| d.environment == e))).await?;
        if fresh || seeded || retry {
            // A new one's first deploy keyed by its making: a second preview's service asking at
            // once gets the same deployment.
            let key = fresh.then(|| format!("template-preview-{}", row.created_at));
            self.deploy_template_preview(t, &row, &format!("a preview's database, for {}", svc.name), key).await?;
        }
        Ok(if back { Made::TakenBackIn } else { Made::Up })
    }

    /// The template's image deployed into its preview `row`, as a deploy of an image service is
    /// queued (`Apps::deploy_as`, which makes a missing environment through `put_environment`,
    /// which makes template previews: queued here, not through it).
    async fn deploy_template_preview(self: &Arc<Self>, t: &ServiceRow, row: &EnvRow, message: &str, key: Option<String>) -> Result<()> {
        self.refuse_capped(&t.id)?;
        let Source::Image { image } = &t.source else { return Err(Error::Conflict(format!("{} doesn't run an image", t.name))) };
        let d = NewDeployment { trigger: Trigger::Api, revision: None, message: message.to_string(), image: Some(image.clone()), plan: None, rollback_of: None, run: t.for_env(row)?.run, upload: None, status: DeployStatus::Queued, actor: None, no_traffic: false, no_cache: false, git: None, expect_vars: None };
        let (tid, e) = (t.id.clone(), row.name.clone());
        let (dep, _) = self.db(move |s| s.queue_deployment(&tid, &e, d, "", key.as_deref(), false)).await?;
        self.changed(&t.id);
        self.deploy_log(&dep.id).line(format!("queued ({})", dep.trigger.as_str()));
        self.on_owner(KICK, &t.id, &row.name).await
    }

    /// Whether `row` is the template preview made here for the previews that link it (this
    /// environment, by its making: not another one of its name since).
    async fn made_here(self: &Arc<Self>, row: &EnvRow) -> bool {
        let k = format!("{MADE}{}/{}", row.service, row.name);
        row.ephemeral && self.db(move |s| s.get_state(&k)).await.ok().flatten().is_some_and(|v| v == row.created_at.to_string())
    }

    /// `work` (a [`KICK`] or [`SLEEP`]) on `env` of `service`: now when this node owns the service,
    /// else kept for its owner's pass.
    async fn on_owner(self: &Arc<Self>, work: &'static str, service: &str, env: &str) -> Result<()> {
        if self.owns(service) {
            let _ = self.template_preview_work(work, service, env).await;
            return Ok(());
        }
        let k = format!("{work}{service}/{env}");
        self.db(move |s| s.set_state(&k, "")).await
    }

    /// The work done: false when a delete failed (its key stays, for the next pass to try again).
    async fn template_preview_work(self: &Arc<Self>, work: &'static str, service: &str, env: &str) -> bool {
        match work {
            KICK => self.kick(service, env),
            SLEEP => self.live(service, env).sleep().await,
            RESET => {
                if let Err(err) = self.drop_preview_env(service, env, RESET_WHY).await {
                    tracing::warn!(service, env, error = %err, "apps: a template preview a data reset empties couldn't be deleted; tried again");
                    return false;
                }
            }
            _ => {
                if let Err(err) = self.drop_seeded_env(service, env).await {
                    tracing::warn!(service, env, error = %err, "apps: a seeded preview environment of an untrusted preview couldn't be deleted; tried again");
                    return false;
                }
            }
        }
        true
    }

    /// A restore into `env` of `service` is about to write its volume: in a preview, kept so it
    /// goes if the preview stops being the repo's own code ([`Apps::drop_seeded`]).
    pub(crate) async fn preview_seeded(self: &Arc<Self>, service: &str, env: &str) -> Result<()> {
        if !env.starts_with("pv-") {
            return Ok(());
        }
        let k = format!("{SEEDED}{service}/{env}");
        self.db(move |s| s.set_state(&k, "")).await
    }

    /// The preview `env` of `project` was just said to run code from outside the repo: every one
    /// of its environments holding another environment's data (seeded while it was trusted) is
    /// deleted before this answers, so the untrusted code never runs beside it. The previews that
    /// link a template make theirs again, empty. One whose owner is another node is deleted there
    /// (its pass, 10 s): a 409 until then.
    pub(crate) async fn drop_seeded(self: &Arc<Self>, project: &str, env: &str) -> Result<()> {
        let (p, e) = (project.to_string(), env.to_string());
        let seeded: Vec<String> = self
            .db(move |s| {
                let mut out = Vec::new();
                for svc in s.services(Some(&p))? {
                    if s.get_state(&format!("{SEEDED}{}/{e}", svc.id))?.is_some() {
                        out.push(svc.id);
                    }
                }
                Ok(out)
            })
            .await?;
        let mut elsewhere = Vec::new();
        for id in seeded {
            match self.owns(&id) {
                true => self.drop_seeded_env(&id, env).await?,
                false => {
                    let k = format!("{DROP}{id}/{env}");
                    self.db(move |s| s.set_state(&k, "")).await?;
                    elsewhere.push(id);
                }
            }
        }
        match elsewhere.is_empty() {
            true => Ok(()),
            // roll previews' next try (15 s on) passes once the owner's pass (10 s) deleted it.
            false => Err(Error::Conflict(format!("{env} holds data seeded while it was the repo's own code: it's being deleted on its owner; ask again in a few seconds"))),
        }
    }

    /// `service` moved to another project: each of its preview environments seeded with another
    /// environment's data goes. That data was for its old project's preview of that name; the new
    /// project's is another one, whose trust it was never checked against (a preview's data is
    /// made again). One that can't go now, or whose owner is another node, is left to the pass
    /// ([`DROP`], tried until it goes). The names, none of them to be moved onto the new project.
    /// `envs`: its environments as read before the move. When which were seeded can't be read,
    /// every `pv-` one goes (a preview's data is made again; a seeded one never moves).
    pub(crate) async fn drop_moved_seeded(self: &Arc<Self>, service: &str, envs: &[EnvRow]) -> Vec<String> {
        let (sid, names): (String, Vec<String>) = (service.to_string(), envs.iter().filter(|e| e.name.starts_with("pv-")).map(|e| e.name.clone()).collect());
        let all = names.clone();
        let seeded = match self.db(move |s| names.into_iter().filter_map(|e| s.get_state(&format!("{SEEDED}{sid}/{e}")).map(|v| v.map(|_| e)).transpose()).collect::<Result<Vec<_>>>()).await {
            Ok(seeded) => seeded,
            Err(err) => {
                tracing::warn!(service, error = %err, "apps: a moved service's seeded preview environments weren't read: every preview environment of it goes");
                all
            }
        };
        for env in &seeded {
            let gone = self.owns(service) && {
                let drop: std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> = Box::pin(self.drop_preview_env(service, env, "seeded for a preview of the project it moved out of"));
                drop.await.is_ok()
            };
            if !gone {
                let k = format!("{DROP}{service}/{env}");
                if let Err(err) = self.db(move |s| s.set_state(&k, "")).await {
                    tracing::warn!(service, env, error = %err, "apps: a moved service's seeded preview environment stays");
                }
            }
        }
        seeded
    }

    /// A preview's data reset ([`Apps::reset_preview_data`]): each template preview `plan` drops
    /// deleted, its volume with it behind the delete's own instance teardown, then made again as a
    /// new preview's are ([`Apps::template_previews`]: an empty volume, new sealed passwords,
    /// deployed) and marked a reset's ([`RESET_MADE`]). The names emptied (those `plan` keeps
    /// too: empty already), and what couldn't be made again, a line each. One whose owner is
    /// another node is deleted there (its pass, 10 s): a 409 until then, and asking again finishes it.
    pub(crate) async fn empty_template_previews(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow, plan: ResetPlan) -> Result<(Vec<String>, Vec<String>)> {
        let (mut emptied, mut elsewhere, mut made) = (plan.kept, Vec::new(), Vec::new());
        for t in plan.drop {
            match self.owns(&t.id) {
                true => {
                    let drop: std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> = Box::pin(self.drop_preview_env(&t.id, &env.name, RESET_WHY));
                    drop.await?;
                    made.push(t.id.clone());
                    emptied.push(t.name);
                }
                false => {
                    let k = format!("{RESET}{}/{}", t.id, env.name);
                    self.db(move |s| s.set_state(&k, "")).await?;
                    elsewhere.push(t.name);
                }
            }
        }
        if !elsewhere.is_empty() {
            return Err(Error::Conflict(format!("{} of {}: being emptied on its owner; ask again in a few seconds", elsewhere.join(", "), env.name)));
        }
        let said = match made.is_empty() {
            true => Vec::new(),
            false => self.template_previews(svc, env).await,
        };
        // Each made again: a reset's, until a deployment takes its passwords.
        for tid in made {
            let e = env.name.clone();
            self.db(move |s| match s.environment_if(&tid, &e)?.filter(|r| r.ephemeral) {
                Some(r) => s.set_state(&format!("{RESET_MADE}{tid}/{e}"), &r.created_at.to_string()),
                None => Ok(()),
            })
            .await?;
        }
        Ok((emptied, said))
    }

    /// A preview environment put to sleep: the template previews it links of its name too (a
    /// private caller wakes them again).
    pub(crate) async fn sleep_template_previews(self: &Arc<Self>, svc: &ServiceRow, env: &str) {
        for (t, _) in self.linked_templates(svc).await.unwrap_or_default() {
            let (tid, e) = (t.id.clone(), env.to_string());
            if self.db(move |s| s.environment(&tid, &e)).await.is_ok_and(|r| r.ephemeral)
                && let Err(err) = self.on_owner(SLEEP, &t.id, env).await
            {
                tracing::warn!(service = %t.id, env, error = %err, "apps: a preview's database wasn't put to sleep with it");
            }
        }
    }

    /// Whether the project's preview `env` may run code from outside the repo. Fails closed: it's
    /// the repo's own only when roll previews (the operator) said so on one of its services
    /// (`access.untrusted: false`, kept as [`TRUST`]) and none of them says otherwise or runs
    /// closed (a fork's egress). A public preview (`access: null`) that never said is untrusted.
    pub(crate) async fn preview_untrusted(self: &Arc<Self>, project: &str, env: &str) -> Result<bool> {
        let (p, e) = (project.to_string(), env.to_string());
        self.db(move |s| {
            let mut trusted = false;
            // Ephemeral or not: one a person kept still speaks for its preview.
            for svc in s.services(Some(&p))? {
                let Ok(row) = s.environment(&svc.id, &e) else { continue };
                if row.egress.closed() {
                    return Ok(true);
                }
                match s.get_state(&format!("{TRUST}{}/{e}", svc.id))?.as_deref() {
                    Some("0") => trusted = true,
                    Some(_) => return Ok(true),
                    None => {}
                }
            }
            Ok(!trusted)
        })
        .await
    }

    /// The template previews made for previews that no longer link them (the preview closed,
    /// the linking service deleted, moved or unlinked): deleted, on the template's owner, by the
    /// pass every 10 s.
    /// Also the work kept for this node as the owner ([`KICK`], [`SLEEP`]).
    pub(crate) async fn template_previews_pass(self: &Arc<Self>) {
        for work in [KICK, SLEEP, DROP, RESET] {
            let Ok(rows) = self.db(move |s| s.states_from(work)).await else { continue };
            for (k, _) in rows {
                let Some((service, env)) = k.strip_prefix(work).and_then(|r| r.split_once('/')) else { continue };
                // A delete that failed keeps its key: it fails closed meanwhile (the preview's PUT
                // answers 409 while its seed is there).
                if self.owns(service) && self.template_preview_work(work, service, env).await {
                    let k = k.clone();
                    let _ = self.db(move |s| s.take_state(&k)).await;
                }
            }
        }
        let Ok(rows) = self.db(|s| s.states_from(MADE)).await else { return };
        for (k, made) in rows {
            let Some((service, env)) = k.strip_prefix(MADE).and_then(|r| r.split_once('/')).map(|(s, e)| (s.to_string(), e.to_string())) else { continue };
            if !self.owns(&service) {
                continue;
            }
            let (sid, e, stamp) = (service.clone(), env.clone(), made.clone());
            let used = self
                .db(move |s| {
                    let t = match s.service_any(&sid) {
                        // Deleted: its mark stays (a restore finds it as before; the purge removes
                        // it), never dropped with the environment still there.
                        Ok((_, Some(_))) => return Ok(Some(true)),
                        Ok((t, None)) => t,
                        // Purged: gone with it.
                        Err(Error::NotFound(_)) => return Ok(None),
                        Err(e) => return Err(e),
                    };
                    // Only the environment it was made as, still a preview: a person who kept it
                    // (`ephemeral: false`), or another made of its name since, isn't this one.
                    if !s.environment(&sid, &e).is_ok_and(|r| r.ephemeral && r.created_at.to_string() == stamp) {
                        return Ok(None);
                    }
                    for id in s.linking(LinkKind::Service, &sid)? {
                        if s.service(&id).is_ok_and(|o| o.project == t.project) && s.environment(&id, &e).is_ok_and(|r| r.ephemeral) {
                            return Ok(Some(true));
                        }
                    }
                    Ok(Some(false))
                })
                .await;
            match used {
                Ok(Some(true)) | Err(_) => continue,
                Ok(None) => {}
                Ok(Some(false)) => {
                    let audit = Audit::service("environment.removed", &service, &env, None, json!({ "why": "no preview links it" }));
                    match self.delete_environment(&service, &env, Some(audit)).await {
                        Ok(()) | Err(Error::NotFound(_)) => {}
                        Err(err) => {
                            tracing::warn!(service, env, error = %err, "apps: a template's preview no preview links couldn't be deleted; tried again");
                            continue;
                        }
                    }
                }
            }
            // This key only: a newer one (another made of its name since) stays.
            let _ = self.db(move |s| s.take_state_if(&k, &made)).await;
        }
    }
}

/// What [`Apps::template_preview`] left a preview's database as.
enum Made {
    /// Made, or there already: it runs (a lasting environment of the name included).
    Up,
    /// Left out at the node's cap until now, made now that there's room.
    TakenBackIn,
    /// Left out (why): nothing of it runs.
    LeftOut(&'static str),
}

/// [`Apps::seed_lock`] held: dropped, the map forgets the lock unless another caller has it
/// (waiting, or about to: they cloned it under the map's lock, so the count says so).
pub(crate) struct SeedHeld<'a> {
    apps: &'a Apps,
    key: String,
    held: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for SeedHeld<'_> {
    fn drop(&mut self) {
        let mut map = self.apps.seed_locks.lock();
        if let Some(held) = self.held.take() {
            // The map's and this guard's.
            let alone = Arc::strong_count(tokio::sync::OwnedMutexGuard::mutex(&held)) == 2;
            drop(held);
            if alone {
                map.remove(&self.key);
            }
        }
    }
}
