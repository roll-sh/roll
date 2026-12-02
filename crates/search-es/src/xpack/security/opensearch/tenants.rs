//! OpenSearch Dashboards multitenancy, as the Security plugin of OpenSearch 3.9 does it
//! (`PrivilegesInterceptorImpl`; every case checked against the image,
//! `tests/fixtures/rest/os_security_tenants.json`).
//!
//! Dashboards sends its saved-object requests to its index (`.kibana`) as the signed-in user,
//! with the tenant chosen in a `securitytenant` header (`security_tenant` also counts): none or
//! empty for the global tenant, `__user__` for the user's private tenant, else a tenant's name.
//! A request whose only target is that index (a bulk's or multi-get's every item; each search
//! of a multi-search on its own) is then the tenant's, unless the dashboards server user sent it:
//!
//! - the user's roles must grant the tenant (`tenant_permissions`: read, or write for anything
//!   but [`READ_ONLY`]), and a tenant other than the private one must exist;
//! - the global tenant goes on to the usual index privileges on `.kibana`;
//! - any other tenant's request is rewritten to the tenant's index, `.kibana_<hash>_<name>`
//!   (Java's `String.hashCode` of the tenant, its name lowercased with all but `[a-z0-9]`
//!   removed), and runs there without index privileges of its own; a write to a tenant whose
//!   index doesn't exist yet creates `<index>_1` with the alias `<index>` first.
//!
//! Tenant names never reach other indices: a name only ever becomes the one sanitized index
//! name of a tenant the roles grant. One rule is roll's own: a private tenant whose index would
//! be another user's or a shared tenant's (the same name, or a Java hash collision with the
//! same sanitized name) is refused, as is a shared tenant whose index would be a user's private
//! one, so a private tenant stays its user's alone.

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
pub fn access(st: &crate::meta::ClusterState, p: &Principal, t: &str) -> Option<bool> {
    let mut out: Option<bool> = None;
    for r in p.roles.iter().filter_map(|r| entry(st, Kind::Roles, r)) {
        for tp in r.get("tenant_permissions").and_then(Value::as_array).into_iter().flatten() {
            if !strs(tp.get("tenant_patterns")).iter().any(|pat| wildcard(pat, t)) {
                continue;
            }
            let write = expand(st, &strs(tp.get("allowed_actions"))).iter().any(|a| a.ends_with("/write") || a == "*:*");
            out = Some(out.unwrap_or(false) || write);
        }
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
        let Some(hash) = parse_java_int(hash) else { continue };
        let tenant = tenants.iter().find(|t| java_hash(t) == hash && index_name(&cfg.index, t).ends_with(&format!("_{clean}")));
        out.insert(n.to_string(), Value::from(tenant.map_or(PRIVATE_INFO, String::as_str)));
    }
    Value::Obj(out)
}

/// `Integer.parseInt`.
fn parse_java_int(s: &str) -> Option<i32> {
    let digits = s.strip_prefix(['-', '+']).unwrap_or(s);
    if digits.is_empty() || !digits.chars().all(|c| search_painless::java_digit(c as i32, 10) >= 0) {
        return None;
    }
    let ascii: String = digits.chars().map(|c| char::from(b'0' + search_painless::java_digit(c as i32, 10) as u8)).collect();
    format!("{}{ascii}", if s.starts_with('-') { "-" } else { "" }).parse().ok()
}

/// Where the request goes: the dashboards index's places in it.
enum Plan {
    /// The path's `index`.
    Path,
    /// A bulk's items (and its path's `index`, when given).
    Bulk,
    /// A multi-get's documents (and its path's `index`).
    Mget,
    /// The searches of a multi-search that read the dashboards index (header lines by number).
    Msearch(Vec<usize>),
}

/// How the request targets the dashboards index `index` (`None`: it doesn't, or not alone).
fn plan(ctx: &Ctx, index: &str) -> Option<Plan> {
    let path = ctx.path_param("index");
    let json_body = matches!(ctx.body_type, None | Some(crate::xcontent::XContentType::Json));
    let composite = matches!(ctx.api.name(), "bulk" | "mget" | "msearch");
    // Most requests name no dashboards index at all: they're not read further.
    if path != Some(index) && !(composite && json_body && ctx.body.windows(index.len() + 2).any(|w| w[0] == b'"' && w[w.len() - 1] == b'"' && &w[1..w.len() - 1] == index.as_bytes())) {
        return None;
    }
    match ctx.api.name() {
        "bulk" => {
            let items = json_body.then(|| bulk_items(&ctx.body))??;
            let all = !items.is_empty() && items.iter().all(|(_, i)| i.as_deref().or(path) == Some(index));
            all.then_some(Plan::Bulk)
        }
        "mget" => {
            let body = crate::json::parse(&ctx.body).ok().flatten().filter(|_| json_body)?;
            let docs = body.get("docs").and_then(Value::as_array);
            let ok = match docs {
                Some(d) => !d.is_empty() && d.iter().all(|x| x.get("_index").and_then(Value::as_str).or(path) == Some(index)),
                None => path == Some(index),
            };
            ok.then_some(Plan::Mget)
        }
        "msearch" => {
            let lines = json_body.then(|| msearch_headers(&ctx.body))??;
            let hits: Vec<usize> = lines.iter().enumerate().filter(|(_, (_, idx))| idx.as_deref().or(path) == Some(index)).map(|(n, _)| n).collect();
            (!hits.is_empty()).then_some(Plan::Msearch(hits))
        }
        _ => (path == Some(index)).then_some(Plan::Path),
    }
}

/// A bulk body's action lines: (line number, `_index` when given); `None` when a line isn't
/// readable (the handler reports it).
fn bulk_items(body: &[u8]) -> Option<Vec<(usize, Option<String>)>> {
    let mut out = Vec::new();
    let mut lines = body.split(|b| *b == b'\n').enumerate();
    while let Some((n, line)) = lines.next() {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let action = crate::json::parse(line).ok().flatten()?;
        let (op, meta) = action.as_object()?.iter().next()?;
        out.push((n, meta.get("_index").and_then(Value::as_str).map(str::to_string)));
        if op != "delete" {
            lines.next();
        }
    }
    Some(out)
}

/// A multi-search body's header lines: (line number, `index` when it names exactly one).
fn msearch_headers(body: &[u8]) -> Option<Vec<(usize, Option<String>)>> {
    let mut out = Vec::new();
    let mut lines = body.split(|b| *b == b'\n').enumerate();
    while let Some((n, line)) = lines.next() {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let h = crate::json::parse(line).ok().flatten()?;
        let index = match h.get("index") {
            None => None,
            Some(Value::Str(s)) => Some(s.clone()),
            Some(Value::Arr(a)) if a.len() == 1 => a[0].as_str().map(str::to_string),
            // Several indices: never the dashboards index alone.
            Some(_) => Some(String::new()),
        };
        out.push((n, index));
        lines.next();
    }
    Some(out)
}

/// Rewrites `lines` of an NDJSON body, each through `f` (a JSON object line).
fn rewrite_lines(body: &[u8], lines: &[usize], f: impl Fn(&mut Map)) -> bytes::Bytes {
    let mut out = Vec::with_capacity(body.len() + 64 * lines.len());
    for (n, line) in body.split(|b| *b == b'\n').enumerate() {
        if n > 0 {
            out.push(b'\n');
        }
        match lines.contains(&n).then(|| crate::json::parse(line).ok().flatten()).flatten() {
            Some(Value::Obj(mut m)) => {
                f(&mut m);
                out.extend_from_slice(Value::Obj(m).to_json().as_bytes());
            }
            _ => out.extend_from_slice(line),
        }
    }
    out.into()
}

/// Puts the request on its tenant's index, or refuses it (see the module docs). Runs after
/// authentication, before authorization, on opensearch-dialect clusters.
pub async fn intercept(ctx: &mut Ctx<'_>) -> EsResult<()> {
    let requested = requested(ctx.request);
    if let Some(p) = ctx.principal.get_mut()
        && let crate::xpack::security::AuthKind::OpenSearch(id) = &mut p.kind
    {
        id.requested_tenant = requested.clone();
    }
    let cfg = Config::get();
    let Some(plan) = plan(ctx, &cfg.index).filter(|_| cfg.enabled) else { return Ok(()) };
    let mut p = super::principal(ctx);
    if let crate::xpack::security::AuthKind::OpenSearch(id) = &mut p.kind {
        id.requested_tenant = requested.clone();
    }
    let Some(id) = p.os().cloned() else { return Ok(()) };
    if id.link.is_some() || p.username == cfg.server {
        return Ok(());
    }
    let (_, action) = privileges::action_of(ctx.api.name());
    let denied = || super::denied(&p, &id, &action);
    let st = ctx.state();
    let tenant = match requested.as_deref() {
        None | Some("") => None,
        Some(PRIVATE) if !cfg.private => return Err(denied()),
        Some(PRIVATE) => Some(p.username.clone()),
        Some(t) => Some(t.to_string()),
    };
    let private = requested.as_deref() == Some(PRIVATE);
    // The global tenant is `global_tenant`'s grant, then the usual privileges on the index.
    let Some(tenant) = tenant else {
        return if allows(access(&st, &p, "global_tenant"), &action) { Ok(()) } else { Err(denied()) };
    };
    let grant = if private { Some(true) } else { configured(&st).contains(&tenant).then(|| access(&st, &p, &tenant)).flatten() };
    if !allows(grant, &action) {
        return Err(denied());
    }
    let alias = index_name(&cfg.index, &tenant);
    if collides(&st, &cfg.index, &alias, private.then_some(p.username.as_str())) {
        return Err(denied());
    }
    let api = ctx.api.name();
    let exists = st.metadata.indices.contains_key(&alias) || st.metadata.indices.values().any(|i| i.aliases.contains_key(&alias));
    let first = format!("{alias}_1");
    let target = if api == "indices.create" && !exists { first.clone() } else { alias.clone() };
    if !exists && matches!(api, "index" | "create" | "update" | "bulk") {
        let body = crate::obj! {
            "settings" => crate::obj! { "index" => crate::obj! { "number_of_shards" => 1, "auto_expand_replicas" => "0-1" } },
            "aliases" => crate::obj! { alias.clone() => Value::object() },
        };
        if let Err(e) = crate::xpack::internal::call_system(ctx.cluster, "PUT", &format!("/{first}"), Some(&body)).await
            && e.kind != "resource_already_exists_exception"
        {
            return Err(e);
        }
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
    rewrite(ctx, &plan, &cfg.index, &target, &alias);
    // What the request may use whatever its roles say: the tenant's index and what it names.
    let st = ctx.state();
    let mut names = vec![alias.clone(), first];
    names.extend(st.metadata.indices.iter().filter(|(n, i)| **n == alias || i.aliases.contains_key(&alias)).map(|(n, _)| n.clone()));
    if let Some(p) = ctx.principal.get_mut()
        && let crate::xpack::security::AuthKind::OpenSearch(id) = &mut p.kind
    {
        id.tenant_indices = names;
    }
    Ok(())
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

/// Puts the dashboards index `index`'s places in the request on `target` (the path) and
/// `alias` (items).
fn rewrite(ctx: &mut Ctx, plan: &Plan, index: &str, target: &str, alias: &str) {
    if ctx.path_param("index") == Some(index) {
        for (n, v) in ctx.route.params.iter_mut() {
            if *n == "index" {
                *v = target.to_string();
            }
        }
    }
    let set = |m: &mut Map, key: &str| {
        if m.get(key).and_then(Value::as_str) == Some(index) {
            m.insert(key.into(), alias.into());
        }
    };
    match plan {
        Plan::Path => {
            // A created index is the tenant's first, under its alias.
            if ctx.api.name() == "indices.create" && target != alias {
                let mut body = crate::json::parse(&ctx.body).ok().flatten().and_then(|v| v.as_object().cloned()).unwrap_or_default();
                let mut aliases = body.get("aliases").and_then(Value::as_object).cloned().unwrap_or_default();
                aliases.insert(alias.into(), Value::object());
                body.insert("aliases".into(), Value::Obj(aliases));
                ctx.body = Value::Obj(body).to_json().into();
                ctx.body_type = Some(crate::xcontent::XContentType::Json);
            }
        }
        Plan::Bulk => {
            let lines: Vec<usize> = bulk_items(&ctx.body).unwrap_or_default().into_iter().filter(|(_, i)| i.is_some()).map(|(n, _)| n).collect();
            ctx.body = rewrite_lines(&ctx.body, &lines, |m| {
                for v in m.values_mut() {
                    if let Value::Obj(meta) = v {
                        set(meta, "_index");
                    }
                }
            });
        }
        Plan::Mget => {
            if let Some(Value::Obj(mut body)) = crate::json::parse(&ctx.body).ok().flatten() {
                if let Some(Value::Arr(docs)) = body.get_mut("docs") {
                    for d in docs.iter_mut() {
                        if let Value::Obj(m) = d {
                            set(m, "_index");
                        }
                    }
                }
                ctx.body = Value::Obj(body).to_json().into();
            }
        }
        Plan::Msearch(hits) => {
            let lines: Vec<usize> = msearch_headers(&ctx.body).unwrap_or_default().into_iter().map(|(n, _)| n).enumerate().filter(|(i, _)| hits.contains(i)).map(|(_, n)| n).collect();
            ctx.body = rewrite_lines(&ctx.body, &lines, |m| match m.get("index") {
                Some(Value::Arr(a)) if a.len() == 1 && a[0].as_str() == Some(index) => {
                    m.insert("index".into(), Value::Arr(vec![alias.into()]));
                }
                _ => set(m, "index"),
            });
        }
    }
}

/// The grant a tenant's request carries ([`Identity::tenant_indices`]): every action on the
/// tenant's index and what it names (`None`: no tenant request).
pub fn grant(id: &Identity) -> Option<Value> {
    if id.tenant_indices.is_empty() {
        return None;
    }
    let names = Value::Arr(id.tenant_indices.iter().map(Value::from).collect());
    let mut g = Map::new();
    g.insert("names".into(), names);
    g.insert("privileges".into(), Value::Arr(vec!["indices:*".into()]));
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
}
