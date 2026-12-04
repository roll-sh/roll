//! OpenSearch Dashboards multitenancy, as the Security plugin of OpenSearch 3.9 does it
//! (`PrivilegesInterceptorImpl`; every case checked against the image,
//! `tests/fixtures/rest/os_security_tenants*.json`).
//!
//! Dashboards sends its saved-object requests to its index (`.kibana`) as the signed-in user,
//! with the tenant chosen in a `securitytenant` header (`security_tenant` also counts): none or
//! empty for the global tenant, `__user__` (or the user's own name) for the user's private
//! tenant, else a tenant's name. The request's tenant is decided once ([`intercept`]), unless
//! the dashboards server user sent it:
//!
//! - the user's roles must grant the tenant (`tenant_permissions`, their patterns with the user's
//!   variables substituted: read, or write for anything but [`READ_ONLY`]; holders of
//!   `kibana_user` have the global tenant, writable, unless a role names it), and a tenant other
//!   than the private one must exist;
//! - the global tenant is `.kibana` itself, under the usual index privileges;
//! - any other tenant is its index, `.kibana_<hash>_<name>` (Java's `String.hashCode` of the
//!   tenant, its name lowercased with all but `[a-z0-9]` removed), used without index
//!   privileges of its own; a write to a tenant whose index doesn't exist yet makes `<index>_1`
//!   with the alias `<index>` first.
//!
//! A request whose path names `.kibana` is decided as a whole, before authorization. Each
//! `.kibana` item of a bulk, a multi-get, a multi-search or a reindex is decided where its
//! handler has read it ([`item`]), as the plugin decides each item's shard request: it goes to
//! the tenant's index, stays on `.kibana`, or gets the plugin's 403 for its own action.
//!
//! Tenant names never reach other indices: a name only ever becomes the one sanitized index
//! name of a tenant the roles grant. Two rules are roll's own, so a private tenant stays its
//! user's alone:
//!
//! - index privileges never reach a private tenant's index ([`Guard`]): any name shaped like a
//!   tenant's index (and its versions) that isn't a shared tenant's or the caller's own, whether
//!   its user exists or not. The plugin lets `kibana_user`'s `.kibana_*` read, write and make
//!   every user's, so a user could read another's saved objects, or make a future user's private
//!   index and read what lands in it. Wildcards skip these indices; a name given outright is a
//!   403. Only the dashboards server user and the security admin are exempt;
//! - a private tenant whose index would be another user's or a shared tenant's (the same name, or
//!   a Java hash collision with the same sanitized name) is refused, as is a shared tenant whose
//!   index would be a user's private one; the plugin hands both the same index.

use super::{Identity, Kind, entries, entry, expand, flag, strs, wildcard};
use crate::error::EsResult;
use crate::json::{Map, Value};
use crate::rest::Ctx;
use crate::xpack::security::Principal;
use crate::xpack::security::privileges;

/// The tenant every user's private tenant is asked for by.
pub const PRIVATE: &str = "__user__";
/// What `tenantinfo` calls a private tenant's index.
const PRIVATE_INFO: &str = "__private__";

/// What a read-only tenant allows (`PrivilegesInterceptorImpl.READ_ONLY_ALLOWED_ACTIONS`).
const READ_ONLY: &[&str] = &[
    "indices:admin/get",
    "indices:data/read/get",
    "indices:data/read/search",
    "indices:data/read/msearch",
    "indices:data/read/mget",
    "indices:data/read/mget[shard]",
];

/// The tenant a request asks for: its `securitytenant` header, else `security_tenant`.
pub fn requested(req: &crate::rest::EsRequest) -> Option<String> {
    req.header("securitytenant").or_else(|| req.header("security_tenant")).map(str::to_string)
}

/// The security configuration's `kibana` block (`config.dynamic.kibana`).
pub struct Config {
    pub enabled: bool,
    pub private: bool,
    pub index: String,
    pub server: String,
}

impl Config {
    /// The configuration is the plugin's defaults (changing it is refused).
    pub fn get() -> &'static Config {
        static C: std::sync::OnceLock<Config> = std::sync::OnceLock::new();
        C.get_or_init(|| {
            let k = super::api::dashboards_config();
            let b = |key: &str| k.get(key).and_then(Value::as_bool).unwrap_or(true);
            let s = |key: &str, d: &str| k.get(key).and_then(Value::as_str).unwrap_or(d).to_string();
            Config { enabled: b("multitenancy_enabled"), private: b("private_tenant_enabled"), index: s("index", ".kibana"), server: s("server_username", "kibanaserver") }
        })
    }
}

/// Java's `String.hashCode`.
pub fn java_hash(s: &str) -> i32 {
    s.encode_utf16().fold(0i32, |h, u| h.wrapping_mul(31).wrapping_add(u as i32))
}

/// A tenant's index: `<index>_<hash>_<name lowercased, only [a-z0-9]>`.
pub fn index_name(index: &str, tenant: &str) -> String {
    let clean: String = tenant.to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).collect();
    format!("{index}_{}_{clean}", java_hash(tenant))
}

/// The configured tenants (hidden ones aside).
fn configured(st: &crate::meta::ClusterState) -> Vec<String> {
    entries(st, Kind::Tenants).into_iter().filter(|(_, v)| !flag(v, "hidden")).map(|(n, _)| n).collect()
}

/// What `p`'s roles give on tenant `t`: `None` nothing, `Some(true)` write, `Some(false)` read.
/// A holder of the `kibana_user` role has the global tenant, writable, unless a role's tenant
/// pattern names it (as the plugin gives it).
pub fn access(st: &crate::meta::ClusterState, p: &Principal, t: &str) -> Option<bool> {
    let id = p.os().cloned().unwrap_or_default();
    let mut out: Option<bool> = None;
    for r in p.roles.iter().filter_map(|r| entry(st, Kind::Roles, r)) {
        for tp in r.get("tenant_permissions").and_then(Value::as_array).into_iter().flatten() {
            // `${user_name}` and the user's other variables, as in index patterns.
            if !strs(tp.get("tenant_patterns")).iter().any(|pat| wildcard(&super::substitute(pat, p, &id), t)) {
                continue;
            }
            let write = expand(st, &strs(tp.get("allowed_actions"))).iter().any(|a| a.ends_with("/write") || a == "*:*");
            out = Some(out.unwrap_or(false) || write);
        }
    }
    if out.is_none() && t == "global_tenant" && p.roles.iter().any(|r| r == "kibana_user") {
        return Some(true);
    }
    out
}

/// The tenants `p` may use, `true` where it may write, in the order the plugin prints them
/// (a Java `HashMap`'s: the tenants its roles grant, then its private tenant).
pub fn of(st: &crate::meta::ClusterState, p: &Principal) -> Value {
    let mut names = configured(st);
    names.sort();
    let mut granted: Vec<(String, bool)> = names.into_iter().filter_map(|t| access(st, p, &t).map(|w| (t, w))).collect();
    granted.retain(|(t, _)| *t != p.username);
    granted.push((p.username.clone(), true));
    let mut out = Map::new();
    for i in hashmap_order(granted.iter().map(|(t, _)| t.as_str())) {
        out.insert(granted[i].0.clone(), granted[i].1.into());
    }
    Value::Obj(out)
}

/// The iteration order of a Java `HashMap` filled with `keys` in this order: by bucket of the
/// final table, then insertion.
fn hashmap_order<'a>(keys: impl Iterator<Item = &'a str>) -> Vec<usize> {
    let hashes: Vec<u32> = keys.map(|k| java_hash(k) as u32).collect();
    let mut cap = 16usize;
    while hashes.len() > cap * 3 / 4 {
        cap *= 2;
    }
    let mut order: Vec<usize> = (0..hashes.len()).collect();
    order.sort_by_key(|&i| (((hashes[i] ^ (hashes[i] >> 16)) as usize) & (cap - 1), i));
    order
}

/// Whether `name` is shaped like a tenant's index: `<index>_<int>_<[a-z0-9]*>`, or a version of
/// one (`_<digits>` after it); the tenant index (alias) it belongs to.
fn tenant_shaped<'a>(index: &str, name: &'a str) -> Option<&'a str> {
    let name = name.strip_suffix("::failures").or_else(|| name.strip_suffix("::data")).unwrap_or(name);
    let rest = name.strip_prefix(index)?.strip_prefix('_')?;
    let (hash, tail) = rest.split_once('_')?;
    let digits = hash.strip_prefix('-').unwrap_or(hash);
    if digits.is_empty() || digits.len() > 10 || !digits.bytes().all(|b| b.is_ascii_digit()) || hash.parse::<i32>().is_err() {
        return None;
    }
    let clean = match tail.split_once('_') {
        None => tail,
        Some((c, v)) if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => c,
        Some(_) => return None,
    };
    if !clean.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
        return None;
    }
    Some(&name[..index.len() + 1 + hash.len() + 1 + clean.len()])
}

/// Whether `name` is a version of the dashboards index `index` (`.kibana_1`, as Dashboards'
/// migrations name them): the dashboards index too, whether it carries the alias or not.
fn dashboards_version(index: &str, name: &str) -> bool {
    name.strip_prefix(index).and_then(|r| r.strip_prefix('_')).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `name` is the dashboards index, one of its versions, or a tenant's index (or a version
/// of one): made without any index template, whoever makes it, so no template's aliases,
/// settings or pipelines reach the saved objects in it.
pub fn dashboards_family(name: &str) -> bool {
    let cfg = Config::get();
    cfg.enabled && (name == cfg.index || dashboards_version(&cfg.index, name) || tenant_shaped(&cfg.index, name).is_some())
}

/// The cluster state family that records each private tenant index's user (by the index's
/// alias), set when the index is made or first used through its user's private tenant.
pub const OWNERS: &str = "roll.tenant_owner";

/// The user a private tenant index (alias) was recorded for.
pub fn owner_of<'a>(st: &'a crate::meta::ClusterState, alias: &str) -> Option<&'a str> {
    st.metadata.xpack.get(OWNERS, alias).and_then(|v| v.get("user")).and_then(Value::as_str)
}

/// What a principal's index privileges may not reach, decided on resolved names (see the module
/// docs): private tenant indices and aliases over them, and the dashboards index (and aliases
/// over it) beyond what the principal's global tenant allows.
#[derive(Clone, Debug)]
pub struct Guard {
    index: String,
    /// The caller's own private tenant index (alias), when recorded as the caller's.
    own: Option<String>,
    shared: std::collections::HashSet<String>,
    /// Aliases over hidden private tenant indices.
    hidden_aliases: std::collections::HashSet<String>,
    /// The dashboards index, the indices behind it when it is an alias, and their aliases.
    dashboards: std::collections::HashSet<String>,
    /// The principal's global tenant.
    global: Option<bool>,
}

impl Guard {
    /// `None` for the dashboards server user, the security admin (the owner, `all_access`,
    /// `security_rest_api_access`), who manage tenants, and a linked cluster's user, whom dot
    /// indices are off limits to anyway. Built once per authorization from the configured
    /// tenants and the indices' aliases, never from the users.
    pub fn of(st: &crate::meta::ClusterState, p: &Principal, id: &Identity) -> Option<Guard> {
        let cfg = Config::get();
        if !cfg.enabled || id.owner || id.link.is_some() || p.username == cfg.server || p.roles.iter().any(|r| r == "all_access" || r == "security_rest_api_access") {
            return None;
        }
        let own_alias = index_name(&cfg.index, &p.username);
        let mut g = Guard {
            index: cfg.index.clone(),
            own: (owner_of(st, &own_alias) == Some(p.username.as_str())).then_some(own_alias),
            shared: entries(st, Kind::Tenants).into_iter().map(|(t, _)| index_name(&cfg.index, &t)).collect(),
            hidden_aliases: Default::default(),
            dashboards: std::iter::once(cfg.index.clone()).collect(),
            global: access(st, p, "global_tenant"),
        };
        for (name, idx) in &st.metadata.indices {
            let dashboards = *name == cfg.index || idx.aliases.contains_key(&cfg.index) || dashboards_version(&cfg.index, name);
            let hidden = g.shaped_hidden(name);
            if dashboards || hidden {
                let to = if dashboards { &mut g.dashboards } else { &mut g.hidden_aliases };
                to.insert(name.clone());
                to.extend(idx.aliases.keys().cloned());
            }
        }
        Some(g)
    }

    fn shaped_hidden(&self, name: &str) -> bool {
        tenant_shaped(&self.index, name).is_some_and(|base| Some(base) != self.own.as_deref() && !self.shared.contains(base))
    }

    /// Whether `name` is a private tenant's index (or an alias over one) other than the
    /// caller's own: never reached by index privileges.
    pub fn hides(&self, name: &str) -> bool {
        self.shaped_hidden(name) || self.hidden_aliases.contains(name.strip_suffix("::data").unwrap_or(name))
    }

    /// Whether `action` on `name` (the dashboards index, or an alias over it) needs more of the
    /// global tenant than the principal has.
    pub fn gates(&self, action: &str, name: &str) -> bool {
        let name = name.strip_suffix("::data").unwrap_or(name);
        (self.dashboards.contains(name) || dashboards_version(&self.index, name)) && !allows(self.global, action)
    }
}

/// `GET _plugins/_security/tenantinfo`'s map: every index or alias named like a tenant's index,
/// with its tenant (`__private__` for a user's), by name.
pub fn info(st: &crate::meta::ClusterState) -> Value {
    let cfg = Config::get();
    let tenants: Vec<String> = entries(st, Kind::Tenants).into_iter().map(|(n, _)| n).collect();
    let mut names: Vec<&str> = st.metadata.indices.keys().map(String::as_str).collect();
    names.extend(st.metadata.indices.values().flat_map(|i| i.aliases.keys().map(String::as_str)));
    names.extend(st.metadata.data_streams.keys().map(String::as_str));
    names.sort_unstable();
    names.dedup();
    let mut out = Map::new();
    for n in names {
        // `String.split("_")`: trailing empty parts dropped.
        let mut parts: Vec<&str> = n.split('_').collect();
        while parts.last() == Some(&"") {
            parts.pop();
        }
        let [base, hash, clean] = parts[..] else { continue };
        if base != cfg.index {
            continue;
        }
        let Some(hash) = crate::xpack::esql::json_extract::parse_int(hash) else { continue };
        let tenant = tenants.iter().find(|t| java_hash(t) == hash && index_name(&cfg.index, t).ends_with(&format!("_{clean}")));
        out.insert(n.to_string(), Value::from(tenant.map_or(PRIVATE_INFO, String::as_str)));
    }
    Value::Obj(out)
}

/// A request's tenant, decided once ([`intercept`]) and read by each of its items ([`item`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Tenant {
    /// The global tenant (`.kibana` itself): the user's grant on it.
    Global { access: Option<bool> },
    /// A shared or private tenant: its index's alias, the user's grant, whether the alias exists
    /// (a write makes `<alias>_1` otherwise), and whether it's refused outright (a collision, or
    /// a private index recorded for another user).
    Named { alias: String, access: Option<bool>, exists: bool, refused: bool },
}

/// Decides the request's tenant (see the module docs). Runs after authentication, before
/// authorization, on opensearch-dialect clusters. A request whose path names `.kibana` is
/// decided here as a whole; a bulk's, multi-get's, multi-search's or reindex's items later.
pub async fn intercept(ctx: &mut Ctx<'_>) -> EsResult<()> {
    let requested = requested(ctx.request);
    if let Some(p) = ctx.principal.get_mut()
        && let crate::xpack::security::AuthKind::OpenSearch(id) = &mut p.kind
    {
        id.requested_tenant = requested.clone();
    }
    let cfg = Config::get();
    let api = ctx.api.name();
    let composite = matches!(api, "bulk" | "mget" | "msearch" | "msearch_template" | "reindex");
    let path = !composite && ctx.path_param("index").and_then(|n| named(n, ctx.now_ms)).as_deref() == Some(cfg.index.as_str());
    if !cfg.enabled || !(composite || path) {
        return Ok(());
    }
    let mut p = super::principal(ctx);
    if let crate::xpack::security::AuthKind::OpenSearch(id) = &mut p.kind {
        id.requested_tenant = requested.clone();
    }
    let Some(id) = p.os().cloned() else { return Ok(()) };
    if id.link.is_some() || p.username == cfg.server {
        return Ok(());
    }
    let st = ctx.state();
    // The user's own name is its private tenant too (the plugin's tenant map holds it).
    let private = requested.as_deref().is_some_and(|t| t == PRIVATE || t == p.username);
    let tenant = match requested.as_deref() {
        None | Some("") => Tenant::Global { access: access(&st, &p, "global_tenant") },
        Some(t) => {
            let name = if private { p.username.clone() } else { t.to_string() };
            let access = if private { Some(true) } else { configured(&st).contains(&name).then(|| access(&st, &p, &name)).flatten() };
            let alias = index_name(&cfg.index, &name);
            let recorded = owner_of(&st, &alias);
            let refused = (private && !cfg.private)
                || collides(&st, &cfg.index, &alias, private.then_some(p.username.as_str()))
                || (private && recorded.is_some_and(|u| u != p.username))
                // A shared tenant never takes a private one's index.
                || (!private && recorded.is_some());
            let exists = st.metadata.indices.contains_key(&alias) || st.metadata.indices.values().any(|i| i.aliases.contains_key(&alias));
            Tenant::Named { alias, access, exists, refused }
        }
    };
    // What a tenant's requests may use whatever their roles say: the tenant's index and what it
    // names, for what the tenant allows.
    if let Tenant::Named { alias, access: Some(write), refused: false, .. } = &tenant
        && let Some(p) = ctx.principal.get_mut()
        && let crate::xpack::security::AuthKind::OpenSearch(id) = &mut p.kind
    {
        let mut names = vec![alias.clone(), format!("{alias}_1")];
        names.extend(st.metadata.indices.iter().filter(|(n, i)| *n == alias || i.aliases.contains_key(alias)).map(|(n, _)| n.clone()));
        id.tenant_indices = names;
        id.tenant_write = *write;
    }
    // A private tenant's index is recorded as its user's (made now, or first used now).
    if private
        && let Tenant::Named { alias, refused: false, .. } = &tenant
        && owner_of(&st, alias).is_none()
    {
        let (alias, user, now) = (alias.clone(), p.username.clone(), ctx.now_ms);
        ctx.cluster.update(move |st| crate::xpack::store::put(st, OWNERS, &alias, crate::obj! { "user" => user }, now).map(|_| ())).await?;
    }
    let _ = ctx.tenant.set(tenant.clone());
    if composite {
        return Ok(());
    }
    let (_, action) = privileges::action_of(api);
    let denied = || super::denied(&p, &id, &action);
    let (alias, exists) = match tenant {
        Tenant::Global { access } => return if allows(access, &action) { Ok(()) } else { Err(denied()) },
        Tenant::Named { refused: true, .. } => return Err(denied()),
        Tenant::Named { access, .. } if !allows(access, &action) => return Err(denied()),
        Tenant::Named { alias, exists, .. } => (alias, exists),
    };
    let first = format!("{alias}_1");
    let target = if api == "indices.create" && !exists { first.clone() } else { alias.clone() };
    if !exists && matches!(api, "index" | "create" | "update") {
        make(ctx, &alias).await?;
    }
    // A single document's write runs as a bulk, which is the user's own cluster privilege
    // (checked after the tenant's index is made, as the plugin checks it).
    if matches!(api, "index" | "create" | "update" | "delete") && !p.is_superuser() {
        const BULK: &str = "indices:data/write/bulk";
        let eff = crate::xpack::security::effective(&crate::xpack::security::file_roles(ctx.cluster), &st, &p);
        if !eff.allows_cluster(BULK) {
            return Err(super::denied(&p, &id, BULK));
        }
    }
    for (n, v) in ctx.route.params.iter_mut() {
        if *n == "index" {
            *v = target.clone();
        }
    }
    // A created index is the tenant's first, under its alias.
    if api == "indices.create" && target != alias {
        let mut body = crate::json::parse(&ctx.body).ok().flatten().and_then(|v| v.as_object().cloned()).unwrap_or_default();
        let mut aliases = body.get("aliases").and_then(Value::as_object).cloned().unwrap_or_default();
        aliases.insert(alias.clone(), Value::object());
        body.insert("aliases".into(), Value::Obj(aliases));
        ctx.body = Value::Obj(body).to_json().into();
        ctx.body_type = Some(crate::xcontent::XContentType::Json);
    }
    Ok(())
}

/// Makes the tenant index `alias` (`<alias>_1` under the alias) unless it's there: one shard,
/// no index template applied (a template's aliases, settings or pipelines are anyone's who may
/// put a template).
async fn make(ctx: &Ctx<'_>, alias: &str) -> EsResult<()> {
    let first = format!("{alias}_1");
    let (alias, now) = (alias.to_string(), ctx.now_ms);
    ctx.cluster
        .update(move |st| {
            if st.metadata.indices.contains_key(&first) || st.has_alias(&alias) {
                return Ok(());
            }
            let mut req = crate::api::indices::CreateRequest { no_templates: true, ..Default::default() };
            req.settings.set("index.number_of_shards", "1");
            req.settings.set("index.auto_expand_replicas", "0-1");
            req.aliases.push((alias.clone(), crate::meta::AliasMeta::default()));
            crate::api::indices::create_index(st, &first, &first, req, now).map(|_| ())
        })
        .await
}

/// Where a `.kibana` item of a bulk, multi-get, multi-search or reindex goes, as the plugin
/// decides each item's shard request: the tenant's index, `.kibana` itself for the global
/// tenant, or the plugin's 403 for `action` (the item's own: `indices:data/write/bulk[s]`,
/// `indices:data/read/mget[shard]`, `indices:data/read/search`). Any other name is itself.
/// Reads only; a write goes through [`item`], which makes the tenant's index first.
pub fn item_name(ctx: &Ctx<'_>, name: &str, action: &str) -> EsResult<String> {
    let Some(tenant) = ctx.tenant.get() else { return Ok(name.to_string()) };
    if named(name, ctx.now_ms).as_deref() != Some(Config::get().index.as_str()) {
        return Ok(name.to_string());
    }
    let p = super::principal(ctx);
    let denied = || super::denied(&p, p.os().unwrap_or(&Identity::default()), action);
    match tenant {
        Tenant::Global { access } => if allows(*access, action) { Ok(name.to_string()) } else { Err(denied()) },
        Tenant::Named { alias, access, refused, .. } => if !*refused && allows(*access, action) { Ok(alias.clone()) } else { Err(denied()) },
    }
}

/// [`item_name`] for an item that writes: the tenant's index is made first.
pub async fn item(ctx: &Ctx<'_>, name: &str, action: &str) -> EsResult<String> {
    let out = item_name(ctx, name, action)?;
    if let Some(Tenant::Named { alias, exists: false, .. }) = ctx.tenant.get()
        && out == *alias
    {
        make(ctx, alias).await?;
    }
    Ok(out)
}

/// [`item_name`] of every name of a search's list.
pub fn item_names(ctx: &Ctx<'_>, names: &[String], action: &str) -> EsResult<Vec<String>> {
    names.iter().map(|n| item_name(ctx, n, action)).collect()
}

/// `name` as the request means it: date math resolved (`<.kibana>` is `.kibana`).
fn named(name: &str, now_ms: i64) -> Option<String> {
    if name.starts_with('<') { crate::meta::resolve::resolve_date_math(name, now_ms).ok() } else { Some(name.to_string()) }
}

fn allows(grant: Option<bool>, action: &str) -> bool {
    grant.is_some_and(|write| write || READ_ONLY.contains(&action))
}

/// Whether tenant index `alias` is also another's: a user's private one (other than `own`'s),
/// or, for a private tenant, a shared tenant's.
fn collides(st: &crate::meta::ClusterState, index: &str, alias: &str, own: Option<&str>) -> bool {
    let users = entries(st, Kind::Users).into_iter().map(|(n, _)| n).chain(std::iter::once(super::OWNER.to_string()));
    let user_clash = users.filter(|u| Some(u.as_str()) != own).any(|u| index_name(index, &u) == alias);
    let tenant_clash = own.is_some() && entries(st, Kind::Tenants).iter().any(|(t, _)| index_name(index, t) == alias);
    user_clash || tenant_clash
}

/// The grant a tenant's request carries ([`Identity::tenant_indices`]): the tenant's index and
/// what it names, for every action of a writable tenant or the read-only ones (`None`: no
/// tenant request).
pub fn grant(id: &Identity) -> Option<Value> {
    if id.tenant_indices.is_empty() {
        return None;
    }
    let names = Value::Arr(id.tenant_indices.iter().map(Value::from).collect());
    let privileges: Vec<Value> = if id.tenant_write { vec!["indices:*".into()] } else { READ_ONLY.iter().map(|a| Value::from(*a)).collect() };
    let mut g = Map::new();
    g.insert("names".into(), names);
    g.insert("privileges".into(), Value::Arr(privileges));
    g.insert("allow_restricted_indices".into(), true.into());
    Some(crate::obj! { "cluster" => Value::Arr(Vec::new()), "indices" => Value::Arr(vec![Value::Obj(g)]) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_names_and_hashmap_order() {
        // As OpenSearch 3.9 names them.
        assert_eq!(index_name(".kibana", "esm-t1"), ".kibana_-1293924021_esmt1");
        assert_eq!(index_name(".kibana", "esm-T3 x"), ".kibana_2078581381_esmt3x");
        assert_eq!(index_name(".kibana", "admin_tenant"), ".kibana_-152937574_admintenant");
        // Names that would escape the pattern are only ever sanitized.
        assert_eq!(index_name(".kibana", "../*,_all"), format!(".kibana_{}_all", java_hash("../*,_all")));
        let keys = ["esm-T3 x", "global_tenant", "admin_tenant", "admin", "esm-t1", "esm-t2"];
        let mut shuffled = keys;
        shuffled.reverse();
        let order: Vec<&str> = hashmap_order(shuffled.iter().copied()).into_iter().map(|i| shuffled[i]).collect();
        assert_eq!(order, keys);
    }

    #[test]
    fn tenant_shaped_names() {
        fn base(n: &str) -> Option<&str> {
            tenant_shaped(".kibana", n)
        }
        assert_eq!(base(".kibana_96737_ann"), Some(".kibana_96737_ann"));
        assert_eq!(base(".kibana_96737_ann_1"), Some(".kibana_96737_ann"));
        assert_eq!(base(".kibana_-1048842402_newbie_12::data"), Some(".kibana_-1048842402_newbie"));
        // Dashboards' own indices and the global tenant's migrations aren't tenants'.
        for n in [".kibana", ".kibana_1", ".kibana_task_manager_1", ".kibana_squat", ".kibana_1_A", ".kibana_99999999999_x", ".kibana_1_x_y"] {
            assert_eq!(base(n), None, "{n}");
        }
    }
}
