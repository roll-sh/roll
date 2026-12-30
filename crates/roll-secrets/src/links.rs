//! Links (docs/secrets.md, "Links"): a secret whose value comes from a roll resource in the same
//! project. roll-secrets knows no product: each kind is a [`LinkProvider`] that rolld registers
//! (`crates/rolld/src/secrets.rs`), calling the product's own API.

use crate::Value;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use std::collections::BTreeMap;
use std::sync::Arc;

/// The shortest a dynamic credential lives: one that ends before a process has started serving
/// isn't worth issuing, and renewals stay calm.
pub const TTL_MIN: u64 = 15;

/// The option a leak's rotation sets on the link it asks a provider to issue with
/// ([`Link::leak`]). Never a stored link's: [`Links::check`] refuses it as an unknown option.
pub const LEAK: &str = "leak";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Read from the product on every resolve.
    Live,
    /// Issued once by the product, stored, rotated on demand or on a schedule.
    Managed,
    /// Issued per resolve with a TTL, as a lease.
    Dynamic,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Live => "live",
            Mode::Managed => "managed",
            Mode::Dynamic => "dynamic",
        }
    }
}

/// A secret's link, as stored and as the API shows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub kind: String,
    pub r#ref: String,
    pub field: String,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub options: Map<String, Json>,
}

impl Link {
    /// What two links compare by in the grid: equal links give equal values.
    pub fn fingerprint(&self) -> String {
        format!("link:{}:{}:{}", self.kind, self.r#ref, self.field)
    }

    /// The branch whose own password a live link reads, when it isn't the main one.
    pub(crate) fn branch(&self) -> Option<&str> {
        self.options.get("branch").and_then(Json::as_str).filter(|b| *b != "main")
    }

    pub fn option_u64(&self, name: &str) -> Option<u64> {
        self.options.get(name).and_then(Json::as_u64)
    }

    /// Minutes a dynamic credential lives (default 60, at most 7 days).
    pub fn ttl_minutes(&self) -> u64 {
        self.option_u64("ttl_minutes").unwrap_or(60).clamp(TTL_MIN, 7 * 24 * 60)
    }

    /// Minutes the previous managed credential keeps working after a rotation (default 60).
    pub fn grace_minutes(&self) -> u64 {
        self.option_u64("grace_minutes").unwrap_or(60).min(7 * 24 * 60)
    }

    /// Whether this is the link a leak's rotation asks a provider to issue with ([`LEAK`]), not a
    /// link a person set: the old credential is compromised, so a provider may end it before the
    /// new one exists. A configured `grace_minutes` of 0 never means that.
    pub fn leak(&self) -> bool {
        self.options.get(LEAK) == Some(&Json::Bool(true))
    }

    /// Days between rotations of a managed credential (ten years at most).
    pub fn rotate_days(&self) -> Option<u64> {
        self.option_u64("rotate_days").filter(|d| *d > 0).map(|d| d.min(3650))
    }

    /// When a due scheduled rotation may run (`rotate_window`, UTC); none: as soon as it's due.
    pub fn rotate_window(&self) -> Option<crate::window::Window> {
        self.options.get("rotate_window").and_then(Json::as_str).and_then(|w| crate::window::Window::parse(w).ok())
    }

    /// When the next scheduled rotation runs: `rotate_days` after `issued_at`, or with a window,
    /// its first opening once due (an overdue one: its next opening from `now`).
    pub fn next_rotation(&self, issued_at: i64, now: i64) -> Option<i64> {
        let due = issued_at + self.rotate_days()? as i64 * 86_400_000;
        Some(self.rotate_window().map_or(due, |w| w.next_open(due.max(now))))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Field {
    pub field: &'static str,
    pub label: &'static str,
    pub modes: &'static [Mode],
    /// Whether the value is a credential (masked) or plain connection detail.
    pub secret: bool,
    /// The key the dashboard suggests (`DATABASE_URL`, `AWS_ACCESS_KEY_ID`).
    pub suggest: &'static str,
    /// Issued fields that come from one credential share its name (`key`: an access key's id
    /// and secret). Secrets of one folder linked to the same resource and credential share one
    /// issue: rotating one rotates them all, in one change. Another folder gets its own
    /// ([`crate::Secrets::shared_within`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<&'static str>,
}

/// A credential a provider issued: its parts by field (`access_key_id`, `secret_access_key`),
/// and what it needs to revoke it later (an access key's id, a role's name; never a secret).
#[derive(Debug)]
pub struct Issued {
    pub parts: BTreeMap<String, Value>,
    pub handle: Json,
    /// When the vendor ends the credential by itself (unix ms): a GitLab token's `expires_at`, an
    /// Entra password's `endDateTime`. The key's `expires_at`, so health's `expiring` and
    /// `expired` see it. `None`: it lives until it's revoked (or roll's lease is its end).
    pub expires_at: Option<i64>,
}

/// What `handle` names as `field`: which credential of `of` (a kind and its resource) is to be ended. An
/// error if it names none, never "done": the credential may still work, and nobody would look for it again.
pub fn named<'a>(handle: &'a Json, field: &str, of: &str) -> Result<&'a str> {
    handle[field].as_str().filter(|n| !n.is_empty()).ok_or_else(|| Error::Internal(format!("what roll kept of a credential of {of} doesn't say which it is: end it at the product")))
}

/// A decoy credential a product made ([`LinkProvider::plant_decoy`]).
pub struct Planted {
    /// Shaped like the resource's own credential (a connection string).
    pub value: Value,
    /// What the product names it by when it's used ([`crate::Secrets::decoy_used`]) and how it's
    /// removed ([`LinkProvider::remove_decoy`]).
    pub handle: String,
}

/// One kind of linkable resource. Calls block (they run on the store's blocking threads).
/// A rotation of a resource's own credential that failed ([`LinkProvider::rotate_source`]).
#[derive(Debug)]
pub struct SourceFailed {
    pub error: Error,
    /// The credential may have changed anyway: the product answered after it swapped it (a 5xx,
    /// a redeploy that failed and kept the new one). Every reader moves on to what the product
    /// holds now, and the rotation is recorded, before the error is returned.
    pub changed: bool,
}

/// Failed before the product changed anything.
impl From<Error> for SourceFailed {
    fn from(error: Error) -> SourceFailed {
        SourceFailed { error, changed: false }
    }
}

/// What live reads asked their products during one resolve or digest, by what was asked: reading
/// a resource's every field (a Postgres project's `url`, `host`, `user`…) asks its product once.
/// Kept for that read only, so a later one sees a rotation. Answers hold credentials: never
/// printed (no `Debug`), dropped with the read.
#[derive(Default)]
pub struct ReadMemo(std::collections::HashMap<String, Json>);

impl ReadMemo {
    /// `key`'s answer: the one asked before in this read, or `ask`'s (kept only when it succeeds).
    pub fn get(&mut self, key: String, ask: impl FnOnce() -> Result<Json>) -> Result<Json> {
        if let Some(j) = self.0.get(&key) {
            return Ok(j.clone());
        }
        let j = ask()?;
        self.0.insert(key, j.clone());
        Ok(j)
    }
}

pub trait LinkProvider: Send + Sync {
    fn kind(&self) -> &str;
    fn fields(&self) -> &[Field];
    /// The fields a project usually links for one of these resources, and how (a credential of
    /// its own, managed, wherever the product issues one): what `…/suggestions` offers.
    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[]
    }
    /// The fields as offered for one resource: suggested key names can depend on it (a search
    /// cluster's flavor names `OPENSEARCH_URL` rather than `ELASTICSEARCH_URL`).
    fn fields_for(&self, r#ref: &str) -> Vec<Field> {
        let _ = r#ref;
        self.fields().to_vec()
    }
    /// [`LinkProvider::suggested`] for one resource.
    fn suggested_for(&self, r#ref: &str) -> Vec<(&'static str, Mode)> {
        let _ = r#ref;
        self.suggested().to_vec()
    }
    /// A resource's display name, if the product knows it.
    fn name(&self, r#ref: &str) -> Option<String> {
        let _ = r#ref;
        None
    }
    /// The project and the principal that registered `ref`, when it's one of a project's own records
    /// in roll secrets (a rotator, a SaaS rotator, an outside database, a directory): roll calls it
    /// only while they may still manage that project (`Secrets::provider_for`).
    fn maker(&self, r#ref: &str) -> Option<(String, String)> {
        let _ = r#ref;
        None
    }
    /// Another of the project's records `ref` acts through, as (kind, ref): a Cognito rotator's AWS
    /// role. `Secrets::provider_for` asks that one's maker too.
    fn through(&self, r#ref: &str) -> Option<(String, String)> {
        let _ = r#ref;
        None
    }
    /// The current value of a `live` field.
    fn read(&self, r#ref: &str, field: &str, link: &Link) -> Result<Value>;
    /// [`LinkProvider::read`] as one of a resolve's or a digest's reads: a provider that reads
    /// several fields from one answer of its product keeps that answer in `memo`.
    fn read_in(&self, r#ref: &str, field: &str, link: &Link, memo: &mut ReadMemo) -> Result<Value> {
        let _ = memo;
        self.read(r#ref, field, link)
    }
    /// A new credential for a `managed` or `dynamic` field's credential, labelled `label` in
    /// the product. `ttl_minutes` is set for a dynamic one (the product may enforce it too).
    fn issue(&self, r#ref: &str, credential: &str, link: &Link, label: &str, ttl_minutes: Option<u64>) -> Result<Issued> {
        let _ = (r#ref, label, link, ttl_minutes);
        Err(Error::BadRequest(format!("{} can't issue {credential} credentials", self.kind())))
    }
    /// A `dynamic` field's credential for the lease `lease` (its id, chosen before the issue): a
    /// product that makes objects per lease names and labels them after it, so leftovers can be
    /// found. Others get [`LinkProvider::issue`].
    fn issue_lease(&self, r#ref: &str, credential: &str, link: &Link, label: &str, ttl_minutes: u64, lease: &str) -> Result<Issued> {
        let _ = lease;
        self.issue(r#ref, credential, link, label, Some(ttl_minutes))
    }
    fn revoke(&self, r#ref: &str, handle: &Json) -> Result<()> {
        let _ = (r#ref, handle);
        Ok(())
    }
    /// As [`LinkProvider::revoke`], saying whether the credential had ended already with what it
    /// lived on (`Ok(true)`: a Postgres role whose project or branch was deleted), so the lease
    /// ends and says so rather than being retried for good. Whatever `revoke` says by default.
    fn revoke_or_gone(&self, r#ref: &str, handle: &Json) -> Result<bool> {
        self.revoke(r#ref, handle).map(|()| false)
    }
    /// Whether revoking ends `link`'s credential at the product. `false`: it works until its own
    /// expiry (a bound Kubernetes token for an existing service account), and revoking only ends
    /// the lease, as its audit row says.
    fn revocable(&self, link: &Link) -> bool {
        let _ = link;
        true
    }
    /// Each credential issued ends the one before it at the product (a self-rotating vendor's
    /// key): the newest is the only one that keeps working, so a rotation that lost a race to
    /// another is stored anyway, never revoked.
    fn supersedes(&self, link: &Link) -> bool {
        let _ = link;
        false
    }
    /// The write storing what [`LinkProvider::issue`] answered with `handle` committed or
    /// failed: what the issue held until then (a self-rotating vendor's claim on its
    /// registration) can go.
    fn settled(&self, r#ref: &str, handle: &Json) {
        let _ = (r#ref, handle);
    }
    /// Keep a dynamic credential working until `until` (unix ms): a lease was renewed. Only a
    /// product that enforces an expiry of its own needs this (a Postgres role's `VALID UNTIL`);
    /// for the rest, roll's lease is the expiry.
    fn renew(&self, r#ref: &str, handle: &Json, until: i64) -> Result<()> {
        let _ = (r#ref, handle, until);
        Ok(())
    }
    /// Rotate the resource's own credential (a database password), which `link`'s `live` fields
    /// then read. `caller` asked for it, and roll secrets checked only that they're an admin of
    /// the folder: the product's route is asked as them, so it decides whether they may (an
    /// admin of a folder isn't thereby anyone on the product). `Ok(None)`: this kind has nothing
    /// to rotate. `Ok(Some(notes))`: rotated, with what the caller should know (who still holds
    /// the old one, what was redeployed), names only, never a value. An error says whether the
    /// credential may have changed anyway ([`SourceFailed::changed`]).
    fn rotate_source(&self, r#ref: &str, link: &Link, caller: &crate::Caller) -> std::result::Result<Option<Vec<String>>, SourceFailed> {
        let _ = (r#ref, link, caller);
        Ok(None)
    }
    /// One managed credential per resource in the whole project (the resource's own state, such
    /// as which of two roles is in use, can't be shared between environments).
    fn exclusive(&self) -> bool {
        false
    }
    /// [`LinkProvider::exclusive`] for one resource (a vendor that keeps one secret per app).
    fn exclusive_for(&self, r#ref: &str) -> bool {
        let _ = r#ref;
        self.exclusive()
    }
    /// A decoy credential for the resource (docs/secrets.md, "Decoys"): it reads like the
    /// resource's own, the product refuses it as it refuses a wrong one, and tells roll secrets
    /// of each use ([`crate::Secrets::decoy_used`] with this kind and the handle).
    fn plant_decoy(&self, r#ref: &str) -> Result<Planted> {
        let _ = r#ref;
        Err(Error::BadRequest(format!("{} resources can't hold a decoy", self.kind())))
    }
    /// Remove what [`LinkProvider::plant_decoy`] made. Gone already is fine.
    fn remove_decoy(&self, handle: &str) -> Result<()> {
        let _ = handle;
        Ok(())
    }
    /// Refuse a link this kind can't serve as asked (its options, its mode, its resource's
    /// policy), when it's written rather than at its first issue.
    fn check(&self, link: &Link) -> Result<()> {
        let _ = link;
        Ok(())
    }
    /// What linking `link` in environment `env` asks of the writer, beyond writing the key: a CA's
    /// link mints logins or names that reach every environment's servers, so it asks what signing
    /// with the CA directly does. `None`: nothing more. An environment the resource doesn't link
    /// in is a 400. Asked when the link is written (and of any change that keeps it: the row's
    /// writer vouches for it), and of that writer again at every dynamic issue
    /// (`Secrets::maker_reaches`).
    fn link_needs(&self, link: &Link, env: &str) -> Result<Option<LinkNeeds>> {
        let _ = (link, env);
        Ok(None)
    }
    /// What `link` hands out of a resource another of roll's products owns (a Postgres project's
    /// owner URL, a bucket's admin key), as roll-access names that resource: linking it asks the
    /// writer these actions on it (their grant, as the product's own request would be decided),
    /// and whoever wrote the link again, as they are now, at every live read, dynamic issue and
    /// managed rotation (`Secrets::linker_reaches`). Being on the project's canvas proves nothing
    /// about who may read a resource's credentials. `None`: the resource is roll secrets' own
    /// registration (its maker is asked instead, [`LinkProvider::maker`]).
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks> {
        let _ = link;
        None
    }
}

/// What [`LinkProvider::link_asks`] answers: `actions` on `product`'s resource of `kind` (as
/// roll-access's rules name them: `postgres` and `postgres-project`), by the link's ref.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceAsks {
    pub product: &'static str,
    pub kind: &'static str,
    pub actions: Vec<roll_auth::scope::Action>,
}

impl ResourceAsks {
    /// The actions, as a person reads them (`reveal and admin`).
    pub fn says(&self) -> String {
        self.actions.iter().map(|a| a.as_str()).collect::<Vec<_>>().join(" and ")
    }
}

/// What [`LinkProvider::link_needs`] answers: these actions on the whole project, or only on the
/// link's environment (one its admin named on the resource).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkNeeds {
    pub actions: &'static [crate::access::Action],
    pub in_env: bool,
}

/// [`LinkProvider::link_needs`] for a resource with its own `environments` list (an SSH or a TLS
/// CA): none, the whole project; else only those, each by its own writers. `what` names it.
pub(crate) fn needs_in(environments: &[String], env: &str, actions: &'static [crate::access::Action], what: &str) -> Result<Option<LinkNeeds>> {
    if environments.is_empty() {
        return Ok(Some(LinkNeeds { actions, in_env: false }));
    }
    if !environments.iter().any(|e| e == env) {
        return Err(Error::BadRequest(format!("{what} links only in {}: its admin adds {env} to its environments", environments.join(", "))));
    }
    Ok(Some(LinkNeeds { actions, in_env: true }))
}

/// A resource's `environments` list checked: environment slugs, 50 at most.
pub(crate) fn check_environments(environments: &[String]) -> Result<()> {
    if environments.len() > 50 {
        return Err(Error::BadRequest("environments names 50 at most".into()));
    }
    environments.iter().try_for_each(|e| crate::names::slug(e))
}

/// The providers rolld registered, by kind.
#[derive(Clone, Default)]
pub struct Links(BTreeMap<String, Arc<dyn LinkProvider>>);

impl std::fmt::Debug for Links {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
    }
}

impl Links {
    pub fn register(&mut self, p: Arc<dyn LinkProvider>) {
        self.0.insert(p.kind().to_string(), p);
    }

    pub fn get(&self, kind: &str) -> Result<&Arc<dyn LinkProvider>> {
        self.0.get(kind).ok_or_else(|| Error::BadRequest(format!("{kind} resources can't be linked on this server")))
    }

    /// The field's description, if the provider has it.
    pub fn field(&self, l: &Link) -> Option<&Field> {
        self.0.get(&l.kind)?.fields().iter().find(|f| f.field == l.field)
    }

    /// The credential a managed or dynamic link draws from (`None` for live links).
    pub fn credential(&self, l: &Link) -> Option<&'static str> {
        if l.mode == Mode::Live {
            return None;
        }
        self.field(l).map(|f| f.credential.unwrap_or(f.field))
    }

    pub fn kinds(&self) -> impl Iterator<Item = &Arc<dyn LinkProvider>> {
        self.0.values()
    }

    /// A link the provider can serve: a known kind, field and mode.
    pub fn check(&self, l: &Link) -> Result<()> {
        let p = self.get(&l.kind)?;
        let f = p
            .fields()
            .iter()
            .find(|f| f.field == l.field)
            .ok_or_else(|| Error::BadRequest(format!("{} has no field {:?}: one of {}", l.kind, l.field, p.fields().iter().map(|f| f.field).collect::<Vec<_>>().join(", "))))?;
        if !f.modes.contains(&l.mode) {
            return Err(Error::BadRequest(format!("{} {} is {}, not {}", l.kind, l.field, f.modes.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(" or "), l.mode.as_str())));
        }
        for k in l.options.keys() {
            if !["ttl_minutes", "grace_minutes", "rotate_days", "rotate_window", "branch", "permission", "names", "principals", "source_address", "force_command", "roles", "cluster", "repositories", "permissions", "namespace", "service_account", "audiences", "role_rules", "cluster_wide"].contains(&k.as_str()) {
                return Err(Error::BadRequest(format!("unknown link option {k}")));
            }
        }
        if let Some(w) = l.options.get("rotate_window") {
            let w = w.as_str().ok_or_else(|| Error::BadRequest("rotate_window is a string like \"sun 02:00-04:00\"".into()))?;
            crate::window::Window::parse(w).map_err(Error::BadRequest)?;
            if l.mode != Mode::Managed || l.rotate_days().is_none() {
                return Err(Error::BadRequest("rotate_window goes with a managed link's rotate_days".into()));
            }
        }
        p.check(l)
    }
}

/// A linkable resource of a project and its fields (`GET …/links`).
#[derive(Debug, Serialize)]
pub struct Target {
    pub kind: String,
    pub r#ref: String,
    pub name: String,
    pub fields: Vec<Field>,
}

impl crate::Secrets {
    /// The project's resources a provider can link, with their fields.
    pub fn link_targets(&self, project: &str, caller: &crate::Caller) -> Result<Vec<Target>> {
        caller.need(crate::Action::Read, &crate::Scope::whole(project))?;
        self.project(project)?;
        let members = self.members(project)?;
        let p = self.workspace.get(roll_workspace::Scope::All, project).map_err(|e| Error::Internal(e.to_string()))?;
        let mut out: Vec<Target> = p
            .resources
            .into_iter()
            .filter(|r| members.contains(&(r.kind.as_str().to_string(), r.r#ref.clone())))
            .filter_map(|r| {
                let provider = self.links.0.get(r.kind.as_str())?;
                Some(Target { kind: r.kind.as_str().into(), name: provider.name(&r.r#ref).unwrap_or_else(|| r.r#ref.clone()), fields: provider.fields_for(&r.r#ref), r#ref: r.r#ref })
            })
            .collect();
        if let Some(provider) = self.links.0.get(crate::aws::KIND) {
            out.extend(self.aws_role_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::aws::KIND.into(), r#ref: id.clone(), name, fields: provider.fields_for(&id) }));
        }
        if let Some(provider) = self.links.0.get(crate::iam::KIND) {
            out.extend(self.aws_user_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::iam::KIND.into(), r#ref: id.clone(), name, fields: provider.fields_for(&id) }));
        }
        if let Some(provider) = self.links.0.get(crate::rotators::KIND) {
            out.extend(self.rotator_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::rotators::KIND.into(), r#ref: id.clone(), name, fields: provider.fields_for(&id) }));
        }
        if let Some(provider) = self.links.0.get(crate::saas::KIND) {
            out.extend(self.saas_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::saas::KIND.into(), fields: provider.fields_for(&id), r#ref: id, name }));
        }
        if let Some(provider) = self.links.0.get(crate::public_certs::KIND) {
            out.extend(self.public_cert_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::public_certs::KIND.into(), fields: provider.fields_for(&id), r#ref: id, name }));
        }
        if let Some(provider) = self.links.0.get(crate::outside::KIND) {
            out.extend(self.outside_db_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::outside::KIND.into(), r#ref: id.clone(), name, fields: provider.fields_for(&id) }));
        }
        if let Some(provider) = self.links.0.get(crate::directories::KIND) {
            out.extend(self.directory_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::directories::KIND.into(), r#ref: id.clone(), name, fields: provider.fields_for(&id) }));
        }
        if let Some(provider) = self.links.0.get(crate::kubernetes::KIND) {
            out.extend(self.kubernetes_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::kubernetes::KIND.into(), r#ref: id, name, fields: provider.fields().to_vec() }));
        }
        if let Some(provider) = self.links.0.get(crate::snowflake::KIND) {
            out.extend(self.snowflake_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::snowflake::KIND.into(), fields: provider.fields_for(&id), r#ref: id, name }));
        }
        if let Some(provider) = self.links.0.get(crate::atlas::KIND) {
            out.extend(self.atlas_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::atlas::KIND.into(), r#ref: id.clone(), name, fields: provider.fields_for(&id) }));
        }
        for (kind, id, name) in self.cloud_refs(project)? {
            if let Some(provider) = self.links.0.get(kind.as_str()) {
                out.push(Target { kind, r#ref: id.clone(), name, fields: provider.fields_for(&id) });
            }
        }
        if let Some(provider) = self.links.0.get(crate::pki::KIND) {
            out.extend(self.ca_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::pki::KIND.into(), r#ref: id.clone(), name, fields: provider.fields_for(&id) }));
        }
        if let Some(provider) = self.links.0.get(crate::github_app::KIND) {
            out.extend(self.github_app_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::github_app::KIND.into(), r#ref: id, name, fields: provider.fields().to_vec() }));
        }
        if let Some(provider) = self.links.0.get(crate::ssh::KIND) {
            out.extend(self.ssh_ca_refs(project)?.into_iter().map(|(id, name)| Target { kind: crate::ssh::KIND.into(), r#ref: id.clone(), name, fields: provider.fields_for(&id) }));
        }
        Ok(out)
    }
}
