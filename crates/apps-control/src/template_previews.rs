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
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// `template_preview:<service>/<env>`: a template's preview environment made for the previews of
/// that name that link it (none: made by whoever made it, roll previews among the project's
/// services, and theirs to delete).
const MADE: &str = "template_preview:";

impl Apps {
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

    /// Room in `project` for `more` template previews, or the refusal naming the cap: each is a
    /// database or broker of its own (up to 1 CPU and 1 GiB while awake, and its volume on the
    /// node's disk). A cap of 0 makes none.
    pub(crate) async fn template_preview_room(self: &Arc<Self>, project: &str, more: usize) -> Result<()> {
        if more == 0 {
            return Ok(());
        }
        let cap = self.cfg.template_previews;
        let p = project.to_string();
        let open = self
            .db(move |s| {
                let mut n = 0;
                for t in s.services(Some(&p))?.into_iter().filter(|t| t.template.is_some()) {
                    n += s.environments(&t.id)?.iter().filter(|e| e.ephemeral).count();
                }
                Ok(n)
            })
            .await?;
        match open + more <= cap {
            true => Ok(()),
            false => Err(Error::Refused(Code::LimitReached, format!("a preview's database: the project has {open} template previews open, and this node allows {cap} (each runs a database of its own, up to 1 CPU and 1 GiB while awake, and its volume): close a preview first"))),
        }
    }

    /// A template service's preview environment made its own: passwords made for it (sealed),
    /// unless it has some of the template's already, and asleep when nothing uses it (no instance
    /// kept up). True when its variables were made now.
    pub(crate) async fn template_preview_own(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow) -> Result<bool> {
        let Some(t) = svc.template.as_deref().and_then(|t| Template::parse(t).ok()).filter(|_| env.ephemeral) else { return Ok(false) };
        let (sid, e) = (svc.id.clone(), env.name.clone());
        let mut run = env.run.clone();
        run.insert("min_instances".into(), json!(0));
        let made = self
            .db(move |s| {
                if run != s.environment(&sid, &e)?.run {
                    s.set_env_run(&sid, &e, &run)?;
                }
                let have = s.variables(&sid, &e)?;
                if t.server_held().iter().any(|k| have.contains_key(*k)) {
                    return Ok(false);
                }
                let set: BTreeMap<String, String> = t.variables().into_iter().map(|(k, v)| (k.to_string(), v)).collect();
                let seal: BTreeSet<String> = set.keys().cloned().collect();
                s.change_variables(&sid, &e, &set, &[], &seal)?;
                Ok(true)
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
        let mut said = Vec::new();
        for (t, tpl) in self.linked_templates(svc).await.unwrap_or_default() {
            if let Err(e) = self.template_preview(svc, env, &t).await {
                tracing::warn!(service = %svc.id, env = %env.name, template = %t.id, error = %e, "apps: a preview's template database wasn't made");
                said.push(format!("{} ({}) has no {} environment of its own: {e}", t.name, tpl.name(), env.name));
            }
        }
        said
    }

    async fn template_preview(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow, t: &ServiceRow) -> Result<()> {
        let (tid, e) = (t.id.clone(), env.name.clone());
        let existing = self.db(move |s| Ok(s.environment(&tid, &e).ok())).await?;
        let (row, fresh) = match existing {
            Some(r) if !r.ephemeral => return Ok(()),
            Some(r) => (r, false),
            None => {
                self.template_preview_room(&t.project, 1).await?;
                let pname = {
                    let (this, p) = (self.clone(), t.project.clone());
                    tokio::task::spawn_blocking(move || this.project_name(&p)).await.map_err(|e| Error::Internal(e.to_string()))??
                };
                let row = self.ensure_environment(t, &env.name, Some(None), Some(true), &pname).await?;
                let (k, by) = (format!("{MADE}{}/{}", t.id, env.name), svc.id.clone());
                self.db(move |s| s.set_state(&k, &by)).await?;
                self.audit("environment.preview", &t.id, &env.name, None, json!({ "for": svc.id })).await;
                (row, true)
            }
        };
        // On the preview's network: a closed preview's services reach each other on its closed one.
        let made = self.state_of(&t.id, &env.name).await;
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
        Ok(())
    }

    /// The template's image deployed into its preview `row`, as a deploy of an image service is
    /// queued (`Apps::deploy_as`, which makes a missing environment through `put_environment`,
    /// which makes template previews: queued here, not through it).
    async fn deploy_template_preview(self: &Arc<Self>, t: &ServiceRow, row: &EnvRow, message: &str, key: Option<String>) -> Result<()> {
        self.refuse_capped(&t.id)?;
        let Source::Image { image } = &t.source else { return Err(Error::Conflict(format!("{} doesn't run an image", t.name))) };
        let d = NewDeployment { trigger: Trigger::Api, revision: None, message: message.to_string(), image: Some(image.clone()), plan: None, rollback_of: None, run: t.for_env(row)?.run, upload: None, status: DeployStatus::Queued, actor: None, no_traffic: false, no_cache: false, git: None };
        let (tid, e) = (t.id.clone(), row.name.clone());
        let (dep, _) = self.db(move |s| s.queue_deployment(&tid, &e, d, "", key.as_deref(), false)).await?;
        self.changed(&t.id);
        self.deploy_log(&dep.id).line(format!("queued ({})", dep.trigger.as_str()));
        self.kick(&t.id, &row.name);
        Ok(())
    }

    /// Whether `env` of `service` is a template's preview, whose volume is never backed up (it
    /// goes with the preview).
    pub(crate) async fn never_backed_up(self: &Arc<Self>, service: &str, env: &str) -> bool {
        let (sid, e) = (service.to_string(), env.to_string());
        self.db(move |s| Ok(s.service(&sid)?.template.is_some() && s.environment(&sid, &e)?.ephemeral)).await.unwrap_or(false)
    }

    /// Whether `env` of `service` was made for the previews that link it.
    async fn state_of(self: &Arc<Self>, service: &str, env: &str) -> bool {
        let k = format!("{MADE}{service}/{env}");
        self.db(move |s| s.get_state(&k)).await.ok().flatten().is_some()
    }

    /// A preview environment put to sleep: the template previews it links of its name too (a
    /// private caller wakes them again).
    pub(crate) async fn sleep_template_previews(self: &Arc<Self>, svc: &ServiceRow, env: &str) {
        for (t, _) in self.linked_templates(svc).await.unwrap_or_default() {
            let (tid, e) = (t.id.clone(), env.to_string());
            if self.db(move |s| s.environment(&tid, &e)).await.is_ok_and(|r| r.ephemeral) {
                self.live(&t.id, env).sleep().await;
            }
        }
    }

    /// Whether the project's preview `env` runs code from outside the repo: any of its services'
    /// environments of that name says so (roll previews' `access.untrusted`, on each).
    pub(crate) async fn preview_untrusted(self: &Arc<Self>, project: &str, env: &str) -> Result<bool> {
        let (p, e) = (project.to_string(), env.to_string());
        self.db(move |s| {
            for svc in s.services(Some(&p))? {
                if s.environment(&svc.id, &e).is_ok_and(|r| r.ephemeral) && s.access(&svc.id, &e)?.is_some_and(|a| a.untrusted) {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await
    }

    /// The template previews made for previews that no longer link them (the preview closed,
    /// the linking service deleted, moved or unlinked): deleted, on the template's owner, by the
    /// pass every 10 s.
    pub(crate) async fn template_previews_pass(self: &Arc<Self>) {
        let Ok(rows) = self.db(|s| s.states_from(MADE)).await else { return };
        for (k, _) in rows {
            let Some((service, env)) = k.strip_prefix(MADE).and_then(|r| r.split_once('/')).map(|(s, e)| (s.to_string(), e.to_string())) else { continue };
            if !self.owns(&service) {
                continue;
            }
            let (sid, e) = (service.clone(), env.clone());
            let used = self
                .db(move |s| {
                    let (Ok(t), Ok(_)) = (s.service(&sid), s.environment(&sid, &e)) else { return Ok(None) };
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
            let _ = self.db(move |s| s.take_state(&k)).await;
        }
    }
}
