//! Views (docs/apps/README.md, "Views"): roll previews' flows runs on copies of a preview's data.
//! A view is named in its `pv-` environment and runs an earlier deployment's image again, as a
//! no-traffic deployment of its own ([`Apps::view_deployment`]), with some of the environment's
//! variables given values of its own (sealed as a view's are, never listed). It's shut in
//! whatever the environment's egress (`template`: `roll` with no host listed, no
//! `ROLL_PREVIEW_KEY`, a network of its own with only its links' relays,
//! [`crate::view_network_name`], and none of the service's names), reached only at its own URL or by roll previews' browser
//! ([`Apps::reachable_view`]), and never switched to: nothing makes it the active deployment.
//! Its instances are the environment's, metered with its own. It goes when it's deleted, with its
//! environment or service, or a day after anyone last asked for it (the prune's).

use crate::model::DeployStatus;
use crate::{Apps, Code, Error, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// The most views an environment has at once: roll previews runs six flows runs side by side.
pub const MAX_PER_ENV: usize = 8;
/// What roll previews gives a preview's services to call each other with: never a view's.
pub const PREVIEW_KEY: &str = "ROLL_PREVIEW_KEY";

/// The variables a view leaves out of what the environment has (`vars`, after its own values
/// went over them): each a link gave that it gives no value of its own (`own`; `linked`: what
/// resolved as a link's, and every name the service's links give, which roll previews writes into
/// a preview's environment as its own variables), and any other that names a link's relay
/// (`roll-link-<port>:`) but roll's own. Fail closed: what's left out makes no relay on its
/// network, so nothing of the preview's own data is reached through it.
pub(crate) fn unreached(linked: &BTreeSet<String>, sources: &HashMap<String, &'static str>, vars: &[(String, String)], own: &BTreeMap<String, String>) -> BTreeSet<String> {
    vars.iter()
        .filter(|(k, v)| !own.contains_key(k) && (linked.contains(k) || (sources.get(k) != Some(&"roll") && !crate::runtime::links::ports(&[(k.clone(), v.clone())]).is_empty())))
        .map(|(k, _)| k.clone())
        .collect()
}

/// Only a preview's environment, and a name of `[a-z0-9-]{1,40}`.
fn check(env: &str, name: &str) -> Result<()> {
    if !env.starts_with("pv-") {
        return Err(Error::BadRequest("views are a preview's (a pv- environment roll previews makes)".into()));
    }
    if name.is_empty() || name.len() > 40 || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err(Error::BadRequest("a view's name is 1–40 of a-z, 0-9 and -".into()));
    }
    Ok(())
}

impl Apps {
    /// The names a view of `service` treats as a link's ([`unreached`]): what resolved as one, and
    /// every variable its links give.
    pub(crate) async fn view_linked(self: &Arc<Self>, service: &str, resolved: &BTreeSet<String>) -> Result<BTreeSet<String>> {
        let mut linked = resolved.clone();
        linked.extend(self.links(service).await?.into_iter().flat_map(|l| l.vars));
        Ok(linked)
    }

    /// `PUT …/environments/{env}/views/{name}` `{deployment, variables}`: the view, made (true)
    /// or already there with the same body (false). The same name with another body is a 409.
    pub async fn put_view(self: &Arc<Self>, service: &str, env: &str, name: &str, body: Value, actor: Option<String>) -> Result<(Value, bool)> {
        check(env, name)?;
        let Value::Object(o) = body else { return Err(Error::BadRequest("expected {deployment, variables}".into())) };
        crate::only_fields(&o, &["deployment", "variables"])?;
        let Some(dep) = o.get("deployment").and_then(Value::as_str).map(str::to_string) else { return Err(Error::BadRequest("deployment is the id of the deployment it runs".into())) };
        let vars: BTreeMap<String, String> = serde_json::from_value(o.get("variables").cloned().unwrap_or(Value::Null)).map_err(|_| Error::BadRequest("variables is {NAME: value}".into()))?;
        if vars.contains_key(PREVIEW_KEY) {
            return Err(Error::BadRequest(format!("{PREVIEW_KEY} is never a view's: it's shut in")));
        }
        // Shut in or not at all: a runtime that can't close a network never runs one.
        if !self.deps.runtime.closes_egress() {
            return Err(Error::Conflict("this node's runtime can't shut a view in (it needs Docker with roll's egress)".into()));
        }
        let (sid, e, n) = (service.to_string(), env.to_string(), name.to_string());
        if let Some(had) = self.db(move |s| s.view(&sid, &e, &n)).await? {
            return Ok((self.same_view(service, env, had, &dep, &vars).await?, false));
        }
        // The environment's own deployments only: another view's values aren't the environment's.
        let of = dep.clone();
        if self.db(move |s| s.deploy_overrides(&of)).await?.is_some() {
            return Err(Error::BadRequest(format!("{dep} is a view: a view runs one of the environment's own deployments")));
        }
        let d = self.view_deployment(service, env, &dep, actor, &vars).await?;
        let (sid, e, n, v) = (service.to_string(), env.to_string(), name.to_string(), vars.clone());
        let (row, made) = self.db(move |s| s.create_view(&sid, &e, &n, d, &v, MAX_PER_ENV)).await?;
        if !made {
            return Ok((self.same_view(service, env, row, &dep, &vars).await?, false));
        }
        self.kick(service, env);
        self.changed(service);
        Ok((self.view_answer(service, env, &row).await?, true))
    }

    /// The view that's there, when it's the one asked for (the same deployment and values).
    async fn same_view(self: &Arc<Self>, service: &str, env: &str, had: crate::store::ViewRow, dep: &str, vars: &BTreeMap<String, String>) -> Result<Value> {
        let d = had.deployment.clone();
        let own = self.db(move |s| s.deploy_overrides(&d)).await?;
        if had.source != dep || own.as_ref() != Some(vars) {
            return Err(Error::Refused(Code::NameTaken, format!("view {} runs another deployment or other values: delete it first", had.name)));
        }
        self.view_answer(service, env, &had).await
    }

    /// `GET …/views/{name}`: what roll previews polls until it's ready. Asking keeps it.
    pub async fn get_view(self: &Arc<Self>, service: &str, env: &str, name: &str) -> Result<Value> {
        check(env, name)?;
        let (sid, e, n) = (service.to_string(), env.to_string(), name.to_string());
        let row = self.db(move |s| s.view(&sid, &e, &n)).await?.ok_or_else(|| Error::NotFound(format!("{env} has no view {name}")))?;
        let d = row.deployment.clone();
        self.db(move |s| s.touch_deploy_overrides(&d)).await?;
        self.view_answer(service, env, &row).await
    }

    /// `DELETE …/views/{name}`: gone with its values and its instances; one that isn't there
    /// is gone already.
    pub async fn delete_view(self: &Arc<Self>, service: &str, env: &str, name: &str) -> Result<()> {
        check(env, name)?;
        let (sid, e, n) = (service.to_string(), env.to_string(), name.to_string());
        let Some(dep) = self.db(move |s| s.delete_view(&sid, &e, &n)).await? else { return Ok(()) };
        // A deploy of it under way stops (its deployment is removed: nothing makes it ready).
        if let Some(t) = self.cancels.lock().get(&dep) {
            t.cancel();
        }
        if let Some(l) = self.lives().into_iter().find(|l| l.service == service && l.env == env) {
            l.drop_viewed(&dep).await;
        }
        self.drop_view_networks(&[dep]).await;
        self.changed(service);
        Ok(())
    }

    /// Views' own networks, once their instances are gone (the runtime keeps one something
    /// still runs on). What a crashed process left goes with the runtime's sweep of networks
    /// nothing is on.
    pub(crate) async fn drop_view_networks(&self, deployments: &[String]) {
        for d in deployments {
            self.deps.runtime.remove_network(&crate::view_network_name(d)).await;
        }
    }

    /// `{name, deployment, status, url, unreached, error?}`: `status` is `starting`, `ready` or
    /// `failed`; `unreached`, the environment's link variables the view gave no value of its own,
    /// left out of it ([`unreached`]), by name.
    async fn view_answer(self: &Arc<Self>, service: &str, env: &str, row: &crate::store::ViewRow) -> Result<Value> {
        let d = self.deployment(service, env, &row.deployment).await?;
        let status = match d.status {
            DeployStatus::Queued | DeployStatus::Building | DeployStatus::Deploying => "starting",
            DeployStatus::Ready => "ready",
            _ => "failed",
        };
        let (svc, envr) = self.service_env(service, env).await?;
        let listed = self.listed_vars(&svc, &envr, &row.deployment).await?;
        let dep = row.deployment.clone();
        let own = self.db(move |s| s.deploy_overrides(&dep)).await?.unwrap_or_default();
        let linked = self.view_linked(service, &listed.linked).await?;
        let unreached: Vec<String> = unreached(&linked, &listed.sources, &listed.vars, &own).into_iter().collect();
        let mut v = json!({ "name": row.name, "deployment": row.source, "status": status, "url": d.url, "unreached": unreached });
        if status == "failed" {
            v["error"] = json!(d.error.clone().unwrap_or_else(|| format!("its deployment is {}", d.status.as_str())));
        }
        Ok(v)
    }
}
