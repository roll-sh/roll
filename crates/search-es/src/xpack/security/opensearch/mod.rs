//! OpenSearch 3.9's Security plugin on roll's security model (the opensearch dialect): internal
//! users, roles, role mappings and action groups (`_plugins/_security/api/*`, [`api`]), the
//! account and authinfo APIs, and the authentication and authorization of an opensearch-dialect
//! cluster's requests.
//!
//! **Storage.** The plugin's four configuration types are families of the cluster's security
//! state ([`crate::xpack::store`], home index `.opendistro_security`), one object per entry, in
//! the plugin's own shape. The plugin's defaults ([`config.json`](config.json), captured from
//! `GET` on OpenSearch 3.9.0) are the static and reserved roles and action groups, the owner
//! `admin` and the mapping of its backend role to `all_access`; a stored entry overrides a
//! default of its name and `{"_deleted": true}` hides one. The demo users of OpenSearch's
//! distribution (with their published passwords) are left out.
//!
//! **Authentication.** A Basic user is an internal user whose password checks against its hash
//! (roll's PBKDF2 for passwords set through the API, bcrypt for `hash`es given by clients, which
//! is OpenSearch's format). `admin` is the cluster's owner: the node authenticates it with the
//! cluster's own credentials, so it has no password here.
//!
//! **Authorization** goes through the one evaluator ([`super::Effective`]): a user's roles are
//! its `opendistro_security_roles` and the roles whose mapping names the user or one of its
//! backend roles ([`mapped_roles`]), and each role becomes the role descriptor
//! [`super::privileges::Permission`] reads ([`descriptor`]): action groups expanded to the
//! action patterns they stand for, `index_patterns` and `dls` with the user's variables
//! substituted, `fls` as `field_security`, `masked_fields` as they are. What differs from
//! Elasticsearch is the plugin's: its 403 message, the actions it checks as cluster actions
//! ([`is_cluster_action`]), no narrowing of wildcards to the permitted indices
//! (`do_not_fail_on_forbidden` is off by default), and the REST API's own access check
//! ([`api`]).

pub mod api;
mod password;
mod patch;
pub mod tenants;

use super::privileges::Permission;
use super::{AuthKind, Principal};
use crate::cluster::Cluster;
use crate::error::EsError;
use crate::json::{Map, Value};
use crate::meta::ClusterState;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

/// The plugin's configuration index.
pub const INDEX: &str = ".opendistro_security";
/// The cluster's owner (the plugin's `admin`).
pub const OWNER: &str = "admin";
/// The names of the internal users (and their roles) roll's control plane makes for keys and
/// links: an OpenSearch-flavor cluster's API keys ([`super::revoke_roll_key`] revokes one under
/// either dialect).
pub const KEY_USER_PREFIXES: [&str; 3] = ["roll-key-", "roll-link-", REMOTE_LINK_PREFIX];
/// The internal users roll's control plane makes on a remote cluster for a cross-cluster link
/// (docs/search/architecture.md, "Cross-cluster search"): one per link, holding the link's
/// ceiling as its one role.
pub const REMOTE_LINK_PREFIX: &str = "roll-remote-";
/// The attribute of a link's user naming the cluster it was made on (its catalog id): it
/// authenticates only there, only on a link's request ([`authenticate_link`]), never with Basic
/// auth of its own.
pub const REMOTE_LINK_ATTRIBUTE: &str = "roll_remote_link";
/// The key of a stored entry that hides a default of its name.
const DELETED: &str = "_deleted";
/// `plugins.security.compliance.salt`'s default (masked fields' BLAKE2b salt).
const DEFAULT_SALT: &str = "e1ukloTsQlOgPquJ";

/// The plugin's configuration types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Users,
    Roles,
    Mappings,
    Groups,
    Tenants,
}

impl Kind {
    /// The security state family the entries are stored in.
    pub fn family(self) -> &'static str {
        match self {
            Kind::Users => "opendistro_security.internalusers",
            Kind::Roles => "opendistro_security.roles",
            Kind::Mappings => "opendistro_security.rolesmapping",
            Kind::Groups => "opendistro_security.actiongroups",
            Kind::Tenants => "opendistro_security.tenants",
        }
    }

    /// How the plugin names an entry in messages (`user 'x' not found.`).
    pub fn noun(self) -> &'static str {
        match self {
            Kind::Users => "user",
            Kind::Roles => "role",
            Kind::Mappings => "rolesmapping",
            Kind::Groups => "actiongroup",
            Kind::Tenants => "tenant",
        }
    }

    /// The `restapi:admin/…` permission that opens the type's API.
    pub fn endpoint(self) -> &'static str {
        match self {
            Kind::Users => "internalusers",
            Kind::Roles => "roles",
            Kind::Mappings => "rolesmapping",
            Kind::Groups => "actiongroups",
            Kind::Tenants => "tenants",
        }
    }

    fn defaults(self) -> &'static BTreeMap<String, Value> {
        static C: OnceLock<BTreeMap<String, BTreeMap<String, Value>>> = OnceLock::new();
        let all = C.get_or_init(|| {
            let Ok(Some(Value::Obj(m))) = crate::json::parse(include_bytes!("config.json")) else { return BTreeMap::new() };
            m.into_iter().map(|(k, v)| (k, v.as_object().map(|o| o.iter().map(|(n, e)| (n.clone(), e.clone())).collect()).unwrap_or_default())).collect()
        });
        static EMPTY: BTreeMap<String, Value> = BTreeMap::new();
        all.get(self.endpoint()).unwrap_or(&EMPTY)
    }
}

/// An entry by name: the stored one, else the default (none when a stored tombstone hides it).
pub fn entry(st: &ClusterState, kind: Kind, name: &str) -> Option<Value> {
    match st.metadata.xpack.get(kind.family(), name) {
        Some(v) if v.get(DELETED).is_some() => None,
        Some(v) => Some(v.clone()),
        None => kind.defaults().get(name).cloned(),
    }
}

/// Every entry: the defaults not overridden, then the stored ones.
pub fn entries(st: &ClusterState, kind: Kind) -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = kind.defaults().iter().filter(|(n, _)| st.metadata.xpack.get(kind.family(), n).is_none()).map(|(n, v)| (n.clone(), v.clone())).collect();
    out.extend(st.metadata.xpack.iter(kind.family()).filter(|(_, v)| v.get(DELETED).is_none()).map(|(n, v)| (n.clone(), v.clone())));
    out
}

/// Whether a default entry of this name exists (deleting it leaves a tombstone).
fn has_default(kind: Kind, name: &str) -> bool {
    kind.defaults().contains_key(name)
}

/// The tombstone that hides a default entry.
fn tombstone() -> Value {
    let mut m = Map::new();
    m.insert(DELETED.into(), true.into());
    Value::Obj(m)
}

/// An entry's `reserved`, `static` or `hidden` flag.
pub fn flag(v: &Value, name: &str) -> bool {
    v.get(name).and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn strs(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Arr(a)) => a.iter().map(Value::to_es_string).collect(),
        _ => Vec::new(),
    }
}

/// What an OpenSearch user is besides its name and roles.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Identity {
    pub backend_roles: Vec<String>,
    pub attributes: Map,
    /// The cluster's owner: skips authorization, like the plugin's super admin.
    pub owner: bool,
    /// A reserved internal user (`is_reserved` of the account API).
    pub reserved: bool,
    /// A linked cluster's user (a link's request, [`authenticate_link`]).
    pub link: Option<Box<Linked>>,
    /// The Dashboards tenant the request asked for (its `securitytenant` header).
    pub requested_tenant: Option<String>,
    /// The tenant index (and what it names) a tenant's request runs on, whatever its roles
    /// say ([`tenants::intercept`]), for every action when `tenant_write`, else reading.
    pub tenant_indices: Vec<String>,
    pub tenant_write: bool,
}

/// What a linked cluster's user is besides the user sent ([`Identity::link`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Linked {
    /// The roles of the link's own user, which limit everything the user's roles allow.
    pub ceiling: Vec<String>,
    /// Who the user's scrolls and points in time belong to here: the link's user, the linking
    /// cluster and the owner it named, never a user of this cluster of the same name.
    pub owner: String,
}

/// The principal of an internal user.
fn principal_of(st: &ClusterState, name: &str, user: &Value, owner: bool) -> Principal {
    let backend_roles = strs(user.get("backend_roles"));
    let roles = mapped_roles(st, name, &backend_roles, &strs(user.get("opendistro_security_roles")));
    Principal {
        username: name.to_string(),
        roles,
        full_name: Value::Null,
        email: Value::Null,
        metadata: Value::object(),
        realm_name: std::borrow::Cow::Borrowed("internal"),
        realm_type: "internal",
        authenticating: None,
        mapped_from: None,
        kind: AuthKind::OpenSearch(Box::new(Identity {
            backend_roles,
            attributes: user.get("attributes").and_then(Value::as_object).cloned().unwrap_or_default(),
            owner,
            reserved: flag(user, "reserved"),
            link: None,
            ..Identity::default()
        })),
    }
}

/// The cluster's owner, `admin`.
pub fn owner(st: &ClusterState) -> Principal {
    let user = entry(st, Kind::Users, OWNER).or_else(|| Kind::Users.defaults().get(OWNER).cloned()).unwrap_or_else(Value::object);
    principal_of(st, OWNER, &user, true)
}

/// The request's principal: the authenticated user, the owner when nobody authenticated, and
/// a user without roles for any other principal (roll's per-index scope of the owner).
pub fn principal(ctx: &crate::rest::Ctx) -> Principal {
    match ctx.principal.get() {
        None => owner(&ctx.state()),
        Some(p) if p.os().is_some() => p.clone(),
        Some(p) => Principal { roles: Vec::new(), kind: AuthKind::OpenSearch(Box::default()), ..p.clone() },
    }
}

/// Authenticates `user:password`. `admin` is the owner, whom the node authenticates with the
/// cluster's credentials: here (no node in front: dev mode) any password, and never for a node
/// asking about credentials it couldn't verify (`native`).
pub fn authenticate_password(cluster: &Cluster, user: &str, password: &str, native: bool) -> Option<Principal> {
    let st = cluster.state();
    if user == OWNER {
        return (!native).then(|| owner(&st));
    }
    let u = entry(&st, Kind::Users, user).filter(|u| !expired(u) && !is_link_user(u))?;
    let hash = u.get("hash").and_then(Value::as_str).filter(|h| !h.is_empty())?;
    super::users::check_password_with(cluster, user, password, hash, verify_hash).then(|| principal_of(&st, user, &u, false))
}

/// The hash an internal user's password is checked against.
pub(super) fn stored_password(cluster: &Cluster, user: &str) -> Option<String> {
    entry(&cluster.state(), Kind::Users, user)?.get("hash").and_then(Value::as_str).filter(|h| !h.is_empty()).map(str::to_string)
}

/// Whether an internal user is a link's ([`REMOTE_LINK_ATTRIBUTE`]): it never signs in or is run
/// as, as Elasticsearch never takes a `cross_cluster` key from a REST client.
fn is_link_user(u: &Value) -> bool {
    u.pointer(&["attributes", REMOTE_LINK_ATTRIBUTE]).is_some()
}

/// Authenticates a linked cluster's request (`user:password` of a link's user of this cluster,
/// `access` its remote access header) as the user it was sent for, as OpenSearch's remote
/// cluster takes the user the coordinating cluster sends: that user's name, backend roles,
/// security roles and attributes as sent, its roles those plus what this cluster's mappings give
/// it, each as this cluster defines it, all limited by the link user's own roles (the link's
/// ceiling). Never the owner: the sent user is authorized like any other, `admin` too. `None`:
/// not a link's user of this very cluster (a branch or restore holds a copy that isn't), a wrong
/// password, or an access header that isn't one.
pub fn authenticate_link(cluster: &Cluster, user: &str, password: &str, access: &str) -> Option<Principal> {
    if !user.starts_with(REMOTE_LINK_PREFIX) || access.len() > crate::remote::links::MAX_REMOTE_ACCESS {
        return None;
    }
    let st = cluster.state();
    let u = entry(&st, Kind::Users, user).filter(|u| !expired(u))?;
    let made_on = u.pointer(&["attributes", REMOTE_LINK_ATTRIBUTE]).map(Value::to_es_string)?;
    if Some(made_on.as_str()) != cluster.config.catalog_id.as_deref() {
        return None;
    }
    let hash = u.get("hash").and_then(Value::as_str).filter(|h| !h.is_empty())?;
    if !super::users::check_password_with(cluster, user, password, hash, verify_hash) {
        return None;
    }
    let access = crate::json::parse(access.as_bytes()).ok().flatten()?;
    let sent = access.get("os")?;
    let name = sent.get("user").and_then(Value::as_str).filter(|n| !n.is_empty())?.to_string();
    let texts = |k: &str| -> Option<Vec<String>> {
        match sent.get(k) {
            None => Some(Vec::new()),
            Some(Value::Arr(a)) => a.iter().map(|v| v.as_str().map(str::to_owned)).collect(),
            Some(_) => None,
        }
    };
    let (backend_roles, security_roles) = (texts("backend_roles")?, texts("security_roles")?);
    let attributes = match sent.get("attributes") {
        None => Map::new(),
        Some(Value::Obj(m)) if m.values().all(|v| matches!(v, Value::Str(_))) => m.clone(),
        Some(_) => return None,
    };
    // Its own roles only: a mapping of this cluster (`users: ["*"]`) never widens a link.
    let ceiling = strs(u.get("opendistro_security_roles"));
    let from = access.get("cluster").and_then(Value::as_str).unwrap_or_default();
    let owner = format!("{user}:{from}/{}", access.get("owner").and_then(Value::as_str).unwrap_or(&name));
    Some(Principal {
        username: name.clone(),
        roles: mapped_roles(&st, &name, &backend_roles, &security_roles),
        full_name: Value::Null,
        email: Value::Null,
        metadata: Value::object(),
        realm_name: std::borrow::Cow::Borrowed("internal"),
        realm_type: "internal",
        authenticating: None,
        mapped_from: None,
        kind: AuthKind::OpenSearch(Box::new(Identity { backend_roles, attributes, link: Some(Box::new(Linked { ceiling, owner })), ..Identity::default() })),
    })
}

/// What a link's request says of its user ([`authenticate_link`]'s `access`): `os` beside the
/// header's `cluster` and `who`.
pub fn link_identity(st: &ClusterState, p: &Principal) -> Value {
    let id = p.os().cloned().unwrap_or_default();
    // The internal user's own roles (OpenSearch's security roles travel with the user).
    let security_roles = entry(st, Kind::Users, &p.username).map(|u| strs(u.get("opendistro_security_roles"))).unwrap_or_default();
    crate::obj! {
        "user" => p.username.clone(),
        "backend_roles" => Value::Arr(id.backend_roles.iter().cloned().map(Value::from).collect()),
        "security_roles" => Value::Arr(security_roles.iter().cloned().map(Value::from).collect()),
        "attributes" => Value::Obj(id.attributes.clone()),
    }
}

/// The internal user `name` without its credentials.
pub fn lookup_user(cluster: &Cluster, name: &str) -> Option<Principal> {
    let st = cluster.state();
    if name == OWNER {
        return Some(owner(&st));
    }
    entry(&st, Kind::Users, name).filter(|u| !expired(u) && !is_link_user(u)).map(|u| principal_of(&st, name, &u, false))
}

/// The attribute roll keeps an internal user's expiry in (unix ms; roll search's keys route
/// makes users that expire, as API keys do).
pub const EXPIRES_ATTRIBUTE: &str = "roll_expires_at";

/// Whether an internal user's [`EXPIRES_ATTRIBUTE`] has passed: it can no longer sign in or be
/// run as.
fn expired(u: &Value) -> bool {
    u.pointer(&["attributes", EXPIRES_ATTRIBUTE]).and_then(|v| v.to_es_string().parse::<i64>().ok()).is_some_and(|at| crate::time::now_millis() >= at)
}

/// bcrypt costs above this never verify (a hash a client gave can't make a login take minutes).
const MAX_BCRYPT_COST: u32 = 14;

/// Checks a password against a stored hash: roll's `{PBKDF2}`, or bcrypt (`$2a$`, `$2b$`, `$2y$`).
pub(super) fn verify_hash(password: &str, stored: &str) -> bool {
    if stored.starts_with("{PBKDF2}") {
        return super::verify_password(password, stored);
    }
    let cost = stored.strip_prefix("$2").and_then(|r| r.get(2..4)).and_then(|c| c.parse::<u32>().ok());
    match cost {
        Some(c) if c <= MAX_BCRYPT_COST => bcrypt::verify(password, stored).unwrap_or(false),
        _ => false,
    }
}

/// The plugin's wildcard matching of names in mappings: `*`, `?`, or a `/regex/`.
fn wildcard(pattern: &str, s: &str) -> bool {
    if pattern.len() > 1 && pattern.starts_with('/') && pattern.ends_with('/') {
        return regex::Regex::new(&format!("^(?:{})$", &pattern[1..pattern.len() - 1])).is_ok_and(|r| r.is_match(s));
    }
    // Greedy, backtracking only to the last `*`: O(pattern × name) whatever the pattern (a
    // recursive match is exponential in its stars, and mappings and names are tenants').
    let (p, s) = (pattern.as_bytes(), s.as_bytes());
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if p.get(pi) == Some(&b'*') {
            star = Some(pi);
            pi += 1;
            mark = si;
        } else if p.get(pi).is_some_and(|&c| c == b'?' || c == s[si]) {
            pi += 1;
            si += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

/// A user's roles (`ConfigModel.mapSecurityRoles`): its own `opendistro_security_roles`, and every
/// role whose mapping names the user, one of its backend roles, or all of its `and_backend_roles`.
/// Mappings by host never match (roll doesn't see the client's address). Sorted.
pub fn mapped_roles(st: &ClusterState, user: &str, backend: &[String], direct: &[String]) -> Vec<String> {
    let mut out: BTreeSet<String> = direct.iter().cloned().collect();
    for (role, m) in entries(st, Kind::Mappings) {
        let any = |key: &str, values: &[String]| strs(m.get(key)).iter().any(|p| values.iter().any(|v| wildcard(p, v)));
        let and = strs(m.get("and_backend_roles"));
        let all = !and.is_empty() && and.iter().all(|p| backend.iter().any(|b| wildcard(p, b)));
        if any("users", &[user.to_string()]) || any("backend_roles", backend) || all {
            out.insert(role);
        }
    }
    out.into_iter().collect()
}

/// The action patterns `names` stand for: action groups expanded (recursively, each once), `*` as
/// a pattern over every action, other patterns as they are. A name that is neither a group nor
/// an action pattern grants nothing (and never one of Elasticsearch's named privileges).
pub fn expand(st: &ClusterState, names: &[String]) -> Vec<String> {
    fn go(st: &ClusterState, names: &[String], seen: &mut BTreeSet<String>, out: &mut Vec<String>) {
        for n in names {
            if let Some(g) = entry(st, Kind::Groups, n) {
                if seen.insert(n.clone()) {
                    go(st, &strs(g.get("allowed_actions")), seen, out);
                }
            } else if n == "*" {
                out.push("*:*".into());
            } else if n.contains(':') && !out.contains(n) {
                out.push(n.clone());
            }
        }
    }
    let mut out = Vec::new();
    go(st, names, &mut BTreeSet::new(), &mut out);
    out
}

/// The user variables of index patterns and DLS queries (`${user.name}`, `${user_name}`,
/// `${user.roles}`: backend roles, `${user.securityRoles}`, `${attr.internal.<name>}`).
pub(crate) fn substitute(s: &str, p: &Principal, id: &Identity) -> String {
    substitute_with(s, p, id, |v| v.to_string())
}

/// [`substitute`] into a DLS query's JSON text: each value escaped as JSON string content, so a
/// value (an attribute a linked cluster sent, a user name) stays a string and never adds query.
///
/// `${user.roles}` and `${user.securityRoles}` outside a JSON string are a list's items, as
/// OpenSearch Security writes them (`{"terms": {"tenant": [${user.roles}]}}`, checked on
/// 3.9.0): each role a quoted, escaped string of its own, comma separated, so a role is one
/// value and never more of the query. Inside a string they stay one string's content.
fn substitute_json(s: &str, p: &Principal, id: &Identity) -> String {
    let listed = |roles: &[String]| roles.iter().map(|r| Value::from(r.as_str()).to_json()).collect::<Vec<_>>().join(",");
    let s = &outside_strings(s, &[("${user.roles}", listed(&id.backend_roles)), ("${user.securityRoles}", listed(&p.roles))]);
    substitute_with(s, p, id, |v| {
        let quoted = Value::from(v).to_json();
        quoted.strip_prefix('"').and_then(|q| q.strip_suffix('"')).unwrap_or(&quoted).to_string()
    })
}

/// `s` (JSON text) with each `(variable, replacement)` put in where the variable stands
/// outside a JSON string; inside one it is left as it is.
fn outside_strings(s: &str, vars: &[(&str, String)]) -> String {
    if !vars.iter().any(|(var, _)| s.contains(var)) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let (mut in_string, mut escaped, mut i) = (false, false, 0);
    while i < s.len() {
        let rest = &s[i..];
        if !in_string && let Some((var, with)) = vars.iter().find(|(var, _)| rest.starts_with(var)) {
            out.push_str(with);
            i += var.len();
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        match c {
            _ if escaped => escaped = false,
            '\\' if in_string => escaped = true,
            '"' => in_string = !in_string,
            _ => {}
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn substitute_with(s: &str, p: &Principal, id: &Identity, value: impl Fn(&str) -> String) -> String {
    if !s.contains("${") {
        return s.to_string();
    }
    let mut out = s.replace("${user.name}", &value(&p.username)).replace("${user_name}", &value(&p.username));
    out = out.replace("${user.roles}", &value(&id.backend_roles.join(","))).replace("${user.securityRoles}", &value(&p.roles.join(",")));
    for (k, v) in &id.attributes {
        out = out.replace(&format!("${{attr.internal.{k}}}"), &value(&v.to_es_string()));
    }
    out
}

/// The role descriptor (Elasticsearch's shape, as [`Permission::of_descriptor`] reads it) an
/// OpenSearch role stands for, for principal `p`.
pub fn descriptor(st: &ClusterState, role: &Value, p: &Principal, id: &Identity) -> Value {
    let arr = |v: Vec<String>| Value::Arr(v.into_iter().map(Value::from).collect());
    let mut indices = Vec::new();
    for e in role.get("index_permissions").and_then(Value::as_array).into_iter().flatten() {
        let names: Vec<String> = strs(e.get("index_patterns")).iter().map(|n| substitute(n, p, id)).collect();
        let privileges = expand(st, &strs(e.get("allowed_actions")));
        if names.is_empty() || privileges.is_empty() {
            continue;
        }
        let mut g = Map::new();
        g.insert("names".into(), arr(names));
        g.insert("privileges".into(), arr(privileges));
        g.insert("allow_restricted_indices".into(), false.into());
        if let Some(q) = e.get("dls").and_then(Value::as_str).filter(|q| !q.trim().is_empty()) {
            g.insert("query".into(), Value::from(substitute_json(q, p, id)));
        }
        let fls = strs(e.get("fls"));
        if !fls.is_empty() {
            let (except, grant): (Vec<String>, Vec<String>) = fls.into_iter().partition(|f| f.starts_with('~'));
            let except: Vec<String> = except.into_iter().map(|f| f[1..].to_string()).collect();
            let grant = if grant.is_empty() { vec!["*".to_string()] } else { grant };
            let mut fs = Map::new();
            fs.insert("grant".into(), arr(grant));
            fs.insert("except".into(), arr(except));
            g.insert("field_security".into(), Value::Obj(fs));
        }
        let masked = strs(e.get("masked_fields"));
        if !masked.is_empty() {
            g.insert("masked_fields".into(), arr(masked));
        }
        indices.push(Value::Obj(g));
    }
    let mut d = Map::new();
    d.insert("cluster".into(), arr(expand(st, &strs(role.get("cluster_permissions")))));
    d.insert("indices".into(), Value::Arr(indices));
    Value::Obj(d)
}

/// The permissions of an OpenSearch principal's roles (roles that don't exist grant nothing).
pub fn permissions(st: &ClusterState, p: &Principal, id: &Identity) -> Vec<Permission> {
    let mut out = role_permissions(st, &p.roles, p, id);
    out.extend(tenants::grant(id).map(|d| Permission::of_opensearch(&d)));
    out
}

/// The permissions of roles `roles` for `p` (its variables substituted).
pub fn role_permissions(st: &ClusterState, roles: &[String], p: &Principal, id: &Identity) -> Vec<Permission> {
    roles.iter().filter_map(|r| entry(st, Kind::Roles, r)).map(|r| Permission::of_opensearch(&descriptor(st, &r, p, id))).collect()
}

/// Actions the plugin checks against cluster permissions (`PrivilegesEvaluator.isClusterPerm`)
/// besides `cluster:*` ones: the composite requests (their items are then checked on their
/// indices), scrolls, reindex and template rendering.
pub fn is_cluster_action(action: &str) -> bool {
    action.starts_with("cluster:")
        || action.starts_with("indices:admin/template/")
        || action.starts_with("indices:admin/index_template/")
        || action.starts_with("indices:data/read/scroll")
        || action.starts_with("indices:data/read/msearch")
        || matches!(action, "indices:data/write/bulk" | "indices:data/read/mget" | "indices:data/read/mtv" | "indices:data/write/reindex" | "indices:data/read/search/template/render")
}

/// How the plugin names a user in messages.
pub fn user_string(p: &Principal, id: &Identity) -> String {
    let tenant = id.requested_tenant.as_deref().unwrap_or("null");
    format!("User [name={}, backend_roles=[{}], requestedTenant={tenant}]", p.username, id.backend_roles.join(", "))
}

/// The plugin's 403 for an action no role permits.
pub fn denied(p: &Principal, id: &Identity, action: &str) -> EsError {
    EsError::security(403, format!("no permissions for [{action}] and {}", user_string(p, id)))
}

/// The plugin's 401: a plain `Unauthorized` with its Basic challenge.
pub fn unauthorized() -> EsError {
    EsError::new(401, "security_exception", "Unauthorized")
        .with_hidden("plain_body", Value::from("Unauthorized"))
        .with_header("WWW-Authenticate", "Basic realm=\"OpenSearch Security\"")
}

/// The salt of masked fields' hashes (`plugins.security.compliance.salt`, its first 16 bytes).
pub fn masking_salt(cluster: &Cluster) -> [u8; 16] {
    let s = cluster.config.node_setting("plugins.security.compliance.salt").unwrap_or(DEFAULT_SALT);
    let mut out = [0u8; 16];
    for (o, b) in out.iter_mut().zip(s.as_bytes()) {
        *o = *b;
    }
    out
}

/// Masks a value of a masked field (`MaskedField`): `field` hashes it (BLAKE2b-256 with the
/// salt, hex), `field::/regex/::replacement[::/regex/::replacement…]` rewrites it, and
/// `field::SHA-256` / `field::SHA-512` hash it with that digest.
///
/// A rule that can't be run ([`mask_error`]) never leaves the value as stored: it hashes it,
/// as the plain rule does. The role API refuses such a rule; this is for one stored before it
/// did, or put in the state some other way.
pub fn mask(rule: &str, salt: &[u8; 16], value: &str) -> String {
    let parts: Vec<&str> = rule.split("::").collect();
    match parts.len() {
        1 => salted_hash(salt, value),
        2 => {
            use roll_crypto::sha2::Digest;
            match parts[1].to_ascii_uppercase().as_str() {
                "SHA-512" => hex(&roll_crypto::sha2::Sha512::digest(value.as_bytes())),
                "SHA-384" => hex(&roll_crypto::sha2::Sha384::digest(value.as_bytes())),
                _ => hex(&roll_crypto::sha2::Sha256::digest(value.as_bytes())),
            }
        }
        _ => match replacements(&parts[1..]) {
            Ok(pairs) => pairs.iter().fold(value.to_string(), |out, (re, with)| re.replace_all(&out, regex::NoExpand(with)).into_owned()),
            Err(_) => salted_hash(salt, value),
        },
    }
}

/// The plain rule's hash: unkeyed BLAKE2b-256 with the salt, hex.
fn salted_hash(salt: &[u8; 16], value: &str) -> String {
    use blake2::digest::core_api::{Buffer, OutputSizeUser, UpdateCore, VariableOutputCore};
    // Unkeyed BLAKE2b with a salt (the `Mac` wrapper with an empty key isn't that).
    let mut core = blake2::Blake2bVarCore::new_with_params(salt, &[], 0, 32);
    let mut buf = Buffer::<blake2::Blake2bVarCore>::default();
    buf.digest_blocks(value.as_bytes(), |blocks| core.update_blocks(blocks));
    let mut out = blake2::digest::generic_array::GenericArray::<u8, <blake2::Blake2bVarCore as OutputSizeUser>::OutputSize>::default();
    core.finalize_variable_core(&mut buf, &mut out);
    hex(&out[..32])
}

/// A regex rule's `/regex/`, `replacement` pairs, compiled: every one of them, or why the rule
/// can't be run. The patterns are the `regex` crate's, which has no look-around, no
/// backreferences and no atomic groups, where the plugin's are Java's.
fn replacements<'a>(parts: &[&'a str]) -> Result<Vec<(regex::Regex, &'a str)>, String> {
    if !parts.len().is_multiple_of(2) {
        return Err("each pattern needs a replacement (field::/pattern/::replacement, any number of pairs)".into());
    }
    parts
        .chunks(2)
        .map(|pair| {
            let re = pair[0].strip_prefix('/').and_then(|r| r.strip_suffix('/')).unwrap_or(pair[0]);
            match regex::Regex::new(re) {
                Ok(r) => Ok((r, pair[1])),
                // The parser's own words for what it met, without its drawing of the pattern.
                Err(e) => {
                    let text = e.to_string();
                    let why = text.lines().rev().find_map(|l| l.trim().strip_prefix("error: ")).unwrap_or(text.trim()).to_string();
                    Err(format!("pattern [{re}] is not supported: {why}"))
                }
            }
        })
        .collect()
}

/// Why a masked field rule can't be run, for the role API to refuse it: `None` for a rule
/// [`mask`] applies as written.
pub fn mask_error(rule: &str) -> Option<String> {
    let parts: Vec<&str> = rule.split("::").collect();
    if parts.len() < 3 {
        return None;
    }
    replacements(&parts[1..]).err()
}

/// The field pattern of a masked field rule.
pub fn mask_field(rule: &str) -> &str {
    rule.split("::").next().unwrap_or(rule)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_like_the_plugin() {
        // Captured from OpenSearch 3.9.0 with `plugins.security.compliance.salt: AZ#MSCQo*@XNyrSc`.
        let mut salt = [0u8; 16];
        salt.copy_from_slice(b"AZ#MSCQo*@XNyrSc");
        assert_eq!(mask("mask", &salt, "m1"), "b2b87666b901e048518156988ae0b8cacae0aa1a24db57ee7d2e634be375dc93");
        assert_eq!(mask("f::/[0-9]/::X", &salt, "a1b2"), "aXbX");
        assert_eq!(mask_field("f::/[0-9]/::X"), "f");
        // A rule that can't be run hashes, as the plain rule does: never the value as stored.
        for rule in ["f::/.(?=.{4})/::*", r"f::/(a)\1/::X", "f::/[0-9]/::X::/(?<=a)b/::Y", "f::/a/::b::/c/"] {
            assert_eq!(mask(rule, &salt, "a1b2"), mask("f", &salt, "a1b2"), "{rule}");
            assert!(mask_error(rule).is_some(), "{rule}");
        }
        assert!(mask_error("f::/.(?=.{4})/::*").unwrap().contains("look-around"));
        assert!(["f", "f::SHA-512", "f::/[0-9]/::X", "f::/a/::b::/c+/::"].iter().all(|r| mask_error(r).is_none()));
    }

    #[test]
    fn wildcards() {
        assert!(wildcard("esm-*", "esm-u1") && wildcard("b?", "b1") && !wildcard("b?", "b12"));
        assert!(wildcard("/b[0-9]+/", "b12") && !wildcard("/b[0-9]+/", "c1"));
        assert!(wildcard("*", "") && wildcard("a*b?c*", "axxbycz") && !wildcard("a*b?c*", "axxbc") && wildcard("**a", "ba"));
        // Linear in the name whatever the stars: a mapping can't stall a request (or the node)
        // on a long name. A recursive match is a polynomial of the stars' degree here.
        assert!(!wildcard("*a*a*a*a*a*a*a*b", &"a".repeat(64)));
        search_test_support::assert_linear("a seven-star wildcard", 200_000, |n| "a".repeat(n), |name| {
            assert!(!wildcard("*a*a*a*a*a*a*a*b", &name));
        });
    }

    /// The configuration API opens only to roles that name its permission: a role with every
    /// cluster permission (`*`) doesn't administer security, as on OpenSearch.
    #[tokio::test]
    async fn the_rest_api_needs_explicit_permissions() {
        use base64::Engine;
        let mut cfg = crate::cluster::ClusterConfig::new("os");
        cfg.dialect = crate::cluster::Dialect::OpenSearch;
        let c = Cluster::open(cfg, std::sync::Arc::new(crate::cluster::MemoryStore::new())).await.unwrap();
        let call = |method: &str, uri: &str, body: &str, auth: Option<&str>| {
            let mut req = if body.is_empty() { crate::rest::EsRequest::new(method, uri) } else { crate::rest::EsRequest::json(method, uri, body.to_string()) };
            if let Some(a) = auth {
                req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(a))));
            }
            crate::rest::handle(&c, req)
        };
        let api = "/_plugins/_security/api";
        let role = r#"{"cluster_permissions":["*"],"index_permissions":[{"index_patterns":["*"],"allowed_actions":["*"]}]}"#;
        assert_eq!(call("PUT", &format!("{api}/roles/ops"), role, None).await.status, 201);
        assert_eq!(call("PUT", &format!("{api}/internalusers/opsuser"), r#"{"password":"correcthorsebattery","opendistro_security_roles":["ops"]}"#, None).await.status, 201);
        let ops = Some("opsuser:correcthorsebattery");
        assert_eq!(call("GET", "/_cluster/health", "", ops).await.status, 200, "the role grants cluster actions");
        assert_eq!(call("GET", &format!("{api}/internalusers"), "", ops).await.status, 403);
        let admin = r#"{"password":"correcthorsebattery","opendistro_security_roles":["ops"],"backend_roles":["admin"]}"#;
        assert_eq!(call("PUT", &format!("{api}/internalusers/opsuser"), admin, ops).await.status, 403, "made itself an admin");
    }

    #[test]
    fn groups_expand_to_actions() {
        let st = ClusterState::default();
        let read = expand(&st, &["read".into()]);
        assert!(read.contains(&"indices:data/read*".to_string()));
        let crud = expand(&st, &["crud".into(), "monitor".into(), "*".into()]);
        assert!(crud.contains(&"indices:data/write*".to_string()) && crud.contains(&"*:*".to_string()));
        assert!(!crud.contains(&"monitor".to_string()), "an unknown name grants nothing");
        assert!(super::super::privileges::index_grants("*:*", "indices:data/read/search"));
    }

    /// A request that names no index is checked on every index it reads, dot-prefixed ones
    /// too: a user permitted on every other index doesn't read one it isn't permitted on.
    #[tokio::test]
    async fn no_index_means_every_index_it_reads() {
        use base64::Engine;
        let mut cfg = crate::cluster::ClusterConfig::new("os");
        cfg.dialect = crate::cluster::Dialect::OpenSearch;
        let c = Cluster::open(cfg, std::sync::Arc::new(crate::cluster::MemoryStore::new())).await.unwrap();
        let call = |method: &str, uri: &str, body: &str, auth: Option<&str>| {
            let mut req = if body.is_empty() { crate::rest::EsRequest::new(method, uri) } else { crate::rest::EsRequest::json(method, uri, body.to_string()) };
            if let Some(a) = auth {
                req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(a))));
            }
            crate::rest::handle(&c, req)
        };
        for index in ["logs-1", ".reports"] {
            assert_eq!(call("PUT", &format!("/{index}/_doc/1?refresh=true"), r#"{"f":"x"}"#, None).await.status, 201);
        }
        let api = "/_plugins/_security/api";
        let role = r#"{"index_permissions":[{"index_patterns":["logs-*"],"allowed_actions":["read"]}]}"#;
        assert_eq!(call("PUT", &format!("{api}/roles/logs_reader"), role, None).await.status, 201);
        assert_eq!(call("PUT", &format!("{api}/internalusers/reader"), r#"{"password":"correcthorsebattery","opendistro_security_roles":["logs_reader"]}"#, None).await.status, 201);
        let reader = Some("reader:correcthorsebattery");
        let r = call("GET", "/logs-1/_search", "", reader).await;
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        for uri in ["/_search", "/*/_search", "/_all/_search"] {
            let r = call("GET", uri, "", reader).await;
            let body = String::from_utf8_lossy(&r.body).into_owned();
            assert!(!body.contains(".reports"), "{uri} read .reports: {} {body}", r.status);
        }
    }

    #[test]
    fn bcrypt_hashes_verify() {
        let h = bcrypt::hash("s3krit-password", 4).unwrap();
        assert!(verify_hash("s3krit-password", &h) && !verify_hash("other", &h));
        assert!(!verify_hash("x", "$2y$31$abcdefghijklmnopqrstuuabcdefghijklmnopqrstuvwxyz01234"));
    }
}
