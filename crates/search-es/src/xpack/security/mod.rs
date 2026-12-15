//! Security: the native realm (users, roles, role mappings), API keys, OAuth2 tokens, service
//! accounts, user profiles, application privileges, and the authentication and authorization
//! of every request.
//!
//! **Authentication** ([`authenticate`]) runs before a request is parsed, like Elasticsearch's
//! security REST filter. A request is authenticated by, in order:
//!
//! - the node: what `search-server` already verified is on the request in process
//!   ([`crate::rest::Verified`], never a header a client could send): the cluster's own
//!   credentials run as the cluster's owner (`elastic`, a superuser), a derived browser key as its
//!   parent's API key, narrowed ([`derived`]); a request without an `Authorization` header in
//!   dev mode (no node authentication) is the owner too;
//! - `Basic` credentials of a native user ([`users`]), a file-realm user (node setting
//!   `roll.security.file_users`, `name:password:role|role,...`: the test clusters' superuser),
//!   or a reserved user (`elastic` and friends);
//! - `ApiKey` credentials ([`api_keys`]), `Bearer` access tokens and service account tokens
//!   ([`tokens`]).
//!
//! Secrets are never stored: passwords as PBKDF2-HMAC-SHA512 (`{PBKDF2}10000$salt$hash`, one of
//! Elasticsearch's hash formats), API keys and tokens (128 bits of randomness or more) as salted
//! SHA-256. A verified password is cached per cluster by the SHA-256 of the credentials and the
//! stored hash, so only the first request of a user pays for PBKDF2.
//!
//! **Authorization** ([`authorize`]) checks the request's transport action
//! ([`privileges::action_of`]) against the principal's roles: superusers (and the cluster owner)
//! skip it, so requests without credentials cost one header lookup. API keys are limited by
//! their owner's roles at creation (`limited_by`), as in Elasticsearch.

pub mod actions;
pub mod api_keys;
pub mod browser;
pub mod derived;
pub mod audit;
pub mod dls;
pub mod jwt;
pub mod mapping;
pub mod opensearch;
pub mod patterns;
pub mod privileges;
pub mod query;
pub mod realms;
pub mod tokens;
pub mod users;

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::Value;
use crate::obj;
use crate::rest::Ctx;
use privileges::{Permission, Scope};
use roll_crypto::sha2::{Digest, Sha256};
use std::sync::OnceLock;

/// Narrows a request the node authenticated as the owner to these index names and patterns
/// (comma-separated; `-` exclusions are ignored): roll search's per-index control-plane routes
/// (`/v1/search/clusters/{id}/indices/{index}/…`) send it, so a caller scoped to an index by
/// roll's permissions reaches no other index through the request (a bulk line's `_index`, an
/// expression). It can only take privileges away, so a client sending it gains nothing.
pub const INDEX_SCOPE_HEADER: &str = "x-roll-index-scope";

/// The id of the API key [`Principal::owner_scoped`] stands for: no key document has it.
pub const INDEX_SCOPE_KEY: &str = "roll-index-scope";

/// Elasticsearch's run-as header: the request runs as this user once the authenticating
/// user's `run_as` privilege allows it (`xpack.security.authc.run_as.enabled`).
pub const RUN_AS_HEADER: &str = "es-security-runas-user";

/// How a principal authenticated.
#[derive(Clone, Debug, PartialEq)]
pub enum AuthKind {
    Realm,
    ApiKey(Box<ApiKeyAuth>),
    Token,
    /// `file`: the token is one of `config/service_tokens`'s, not the security index's.
    ServiceAccount { token: String, file: bool },
    /// An OpenSearch Security user (the opensearch dialect): its backend roles and attributes.
    OpenSearch(Box<opensearch::Identity>),
}

/// What an API key authentication carries.
#[derive(Clone, Debug, PartialEq)]
pub struct ApiKeyAuth {
    pub id: String,
    pub name: Value,
    pub role_descriptors: Value,
    pub limited_by: Value,
    pub cross_cluster: bool,
    /// A linked remote cluster's request (`cross_cluster` key, [`api_keys::authenticate_link`]):
    /// who it was sent for.
    pub remote: Option<Box<RemoteUser>>,
    /// A key derived from this one ([`derived`]): what narrows it.
    pub derived: Option<Box<derived::DerivedAuth>>,
}

/// The user a linked remote cluster's request was sent for.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteUser {
    /// The role descriptor sets of the user's `remote_indices` privileges for the remote, each
    /// limiting the key's access further.
    pub roles: Vec<Value>,
    /// How errors name the user (`user [u] with assigned roles [r]`).
    pub who: String,
    /// Who the user is on the linking cluster (its cluster and
    /// [`crate::search::contexts::owner_of`] there): the scrolls and points in time it opens
    /// here are its own, not every user's of the link.
    pub owner: String,
}

/// An authenticated user.
#[derive(Clone, Debug, PartialEq)]
pub struct Principal {
    pub username: String,
    pub roles: Vec<String>,
    pub full_name: Value,
    pub email: Value,
    pub metadata: Value,
    pub realm_name: std::borrow::Cow<'static, str>,
    pub realm_type: &'static str,
    pub kind: AuthKind,
    /// The user that authenticated, when this principal is the user it runs as
    /// ([`RUN_AS_HEADER`]): its realm is the `authentication_realm`, this one's the
    /// `lookup_realm`.
    pub authenticating: Option<Box<Principal>>,
    /// What a configured realm (`jwt`) mapped the roles from, kept with a background job so each
    /// of its runs maps them again ([`crate::xpack::internal::principal_problem`]).
    pub mapped_from: Option<Box<MappedFrom>>,
}

/// A configured realm's user as role mappings saw it ([`mapping::User`]), without its username
/// and realm (the principal's own).
#[derive(Clone, Debug, PartialEq)]
pub struct MappedFrom {
    pub groups: Vec<String>,
    pub dn: Option<String>,
    pub metadata: Value,
}

impl Principal {
    /// The cluster's owner: the reserved `elastic` superuser.
    pub fn owner() -> Principal {
        Principal {
            username: "elastic".into(),
            roles: vec!["superuser".into()],
            full_name: Value::Null,
            email: Value::Null,
            metadata: obj! { "_reserved" => true },
            realm_name: std::borrow::Cow::Borrowed("reserved"),
            realm_type: "reserved",
            authenticating: None,
            mapped_from: None,
            kind: AuthKind::Realm,
        }
    }

    /// The owner narrowed to `scope` ([`INDEX_SCOPE_HEADER`]): as an API key of the owner whose
    /// one role grants every index privilege on those names and nothing else.
    pub fn owner_scoped(scope: &str) -> Principal {
        let names: Vec<Value> = scope.split(',').map(str::trim).filter(|n| !n.is_empty() && !n.starts_with('-')).map(Value::from).collect();
        let limited_by = users::reserved_roles().get("superuser").cloned().map(|d| obj! { "superuser" => d }).unwrap_or(Value::Null);
        Principal {
            kind: AuthKind::ApiKey(Box::new(ApiKeyAuth {
                id: INDEX_SCOPE_KEY.into(),
                name: Value::from(INDEX_SCOPE_KEY),
                role_descriptors: obj! { "index_scope" => obj! { "cluster" => Value::Arr(Vec::new()), "indices" => Value::Arr(vec![obj! { "names" => Value::Arr(names), "privileges" => Value::Arr(vec![Value::from("all")]) }]) } },
                limited_by,
                cross_cluster: false,
                remote: None,
                derived: None,
            })),
            ..Principal::owner()
        }
    }

    /// The OpenSearch Security user this principal is (the opensearch dialect).
    pub fn os(&self) -> Option<&opensearch::Identity> {
        match &self.kind {
            AuthKind::OpenSearch(id) => Some(id),
            _ => None,
        }
    }

    /// Whether the principal holds every privilege (superuser role, not narrowed by an API key).
    pub fn is_superuser(&self) -> bool {
        match &self.kind {
            AuthKind::ApiKey(a) => {
                a.role_descriptors.as_object().is_none_or(|m| m.is_empty()) && self.roles.iter().any(|r| r == "superuser")
            }
            AuthKind::OpenSearch(id) => id.owner,
            _ => self.roles.iter().any(|r| r == "superuser"),
        }
    }

    /// `GET _security/_authenticate`.
    pub fn to_value(&self) -> Value {
        let mut m = crate::json::Map::new();
        m.insert("username".into(), self.username.clone().into());
        let roles = if matches!(self.kind, AuthKind::ApiKey(_)) { Vec::new() } else { self.roles.clone() };
        m.insert("roles".into(), Value::Arr(roles.into_iter().map(Value::from).collect()));
        m.insert("full_name".into(), self.full_name.clone());
        m.insert("email".into(), self.email.clone());
        if matches!(self.kind, AuthKind::Token) {
            m.insert("token".into(), obj! { "managed_by" => "elasticsearch" });
        }
        m.insert("metadata".into(), self.metadata.clone());
        m.insert("enabled".into(), true.into());
        let (name, ty) = match &self.kind {
            AuthKind::ApiKey(_) => ("_es_api_key", "_es_api_key"),
            AuthKind::ServiceAccount { .. } => ("_service_account", "_service_account"),
            _ => (&*self.realm_name, self.realm_type),
        };
        let (auth_name, auth_ty) = self.authenticating.as_ref().map_or((name, ty), |a| (&*a.realm_name, a.realm_type));
        m.insert("authentication_realm".into(), obj! { "name" => auth_name, "type" => auth_ty });
        m.insert("lookup_realm".into(), obj! { "name" => name, "type" => ty });
        let auth_type = match &self.kind {
            AuthKind::Realm | AuthKind::OpenSearch(_) => "realm",
            AuthKind::ApiKey(_) => "api_key",
            AuthKind::Token => "token",
            AuthKind::ServiceAccount { .. } => "token",
        };
        m.insert("authentication_type".into(), auth_type.into());
        match &self.kind {
            AuthKind::ApiKey(a) => {
                m.insert("api_key".into(), obj! { "managed_by" => "elasticsearch", "name" => a.name.clone(), "id" => a.id.clone() });
            }
            AuthKind::ServiceAccount { token, file } => {
                m.insert("token".into(), obj! { "name" => token.clone(), "type" => if *file { "_service_account_file" } else { "_service_account_index" } });
            }
            _ => {}
        }
        Value::Obj(m)
    }

    /// The `user` object Elasticsearch embeds in tokens and profiles.
    pub fn user_value(&self) -> Value {
        obj! {
            "username" => self.username.clone(),
            "roles" => Value::Arr(self.roles.iter().map(Value::from).collect()),
            "full_name" => self.full_name.clone(),
            "email" => self.email.clone(),
            "metadata" => self.metadata.clone(),
            "enabled" => true,
            "authentication_realm" => self.authenticating.as_ref().map_or_else(|| obj! { "name" => &*self.realm_name, "type" => self.realm_type }, |a| obj! { "name" => &*a.realm_name, "type" => a.realm_type }),
            "lookup_realm" => obj! { "name" => &*self.realm_name, "type" => self.realm_type },
            "authentication_type" => "realm",
        }
    }
}

/// The families that hold a cluster's principals and their secrets: users and their passwords,
/// API keys, access and refresh tokens, service tokens, roles, mappings, profiles, and OpenSearch
/// Security's configuration (internal users, roles, mappings).
const SECURITY_FAMILIES: [&str; 2] = ["security.", "opendistro_security."];

/// A point-in-time branch's stored state (`branch`, as its parent was at that point) with its
/// parent's security as it is now (`current`, the parent's latest stored state): every key
/// revoked, token invalidated, user deleted or password changed since that point stays so on
/// the branch, which only takes the data back in time. Both are the JSON documents a cluster
/// saves; the answer is one too.
pub fn adopt_current_security(branch: &[u8], current: &[u8], dialect: crate::cluster::Dialect, now_ms: i64) -> anyhow::Result<Vec<u8>> {
    let read = |b: &[u8]| -> anyhow::Result<crate::meta::ClusterState> {
        let v = crate::json::parse(b).map_err(|e| anyhow::anyhow!("corrupt cluster state: {e}"))?.unwrap_or(Value::Null);
        crate::meta::ClusterState::from_json_in(&v, dialect).map_err(|e| anyhow::anyhow!("corrupt cluster state: {}", e.reason()))
    };
    let mut st = read(branch)?;
    let now = read(current)?;
    let is_security = |f: &str| SECURITY_FAMILIES.iter().any(|p| f.starts_with(p));
    let mut families: Vec<String> = st.metadata.xpack.family_names().chain(now.metadata.xpack.family_names()).filter(|f| is_security(f)).cloned().collect();
    families.sort();
    families.dedup();
    for f in &families {
        crate::xpack::store::clear(&mut st, f);
        for (id, v) in now.metadata.xpack.iter(f) {
            crate::xpack::store::put(&mut st, f, id, v.clone(), now_ms).map_err(|e| anyhow::anyhow!("{}", e.reason()))?;
        }
    }
    Ok(st.to_json().to_json().into_bytes())
}

/// The cluster id a browser key of a stored state (a deleted cluster's) was made for, from its
/// `metadata.roll_browser.cluster` (`None`: no such key, or not a browser key).
pub fn stored_browser_key_cluster(state: &[u8], dialect: crate::cluster::Dialect, key_id: &str) -> Option<String> {
    let v = crate::json::parse(state).ok()??;
    let st = crate::meta::ClusterState::from_json_in(&v, dialect).ok()?;
    let meta = st.metadata.xpack.get(api_keys::KEYS, key_id)?.get("metadata")?.get(browser::METADATA)?.get("cluster")?.as_str()?.to_string();
    Some(meta)
}

/// Who owns what a request stores for later (async search results): the API key it
/// authenticated with, else its user and realm (the run-as user when there is one), as
/// Elasticsearch's `Authentication.canAccessResourcesOf` tells owners apart; a derived key is
/// its own owner, never its parent or another key derived from it.
pub fn resource_owner(ctx: &Ctx) -> String {
    let p = principal(ctx);
    match &p.kind {
        AuthKind::ApiKey(a) => match &a.derived {
            Some(d) => format!("api_key:{}:derived:{}", a.id, d.id),
            None => format!("api_key:{}", a.id),
        },
        _ => format!("user:{}:{}:{}", p.realm_type, p.realm_name, p.username),
    }
}

/// Whether the request's principal holds the cluster privilege that grants `action`.
pub fn allows_cluster_action(ctx: &Ctx, action: &str) -> bool {
    let p = principal(ctx);
    p.is_superuser() || effective(&file_roles(ctx.cluster), &ctx.state(), p).allows_cluster(action)
}

/// The principal of a request (authenticated by [`authenticate`]; the owner if it wasn't).
pub fn principal<'a>(ctx: &'a Ctx) -> &'a Principal {
    static OWNER: OnceLock<Principal> = OnceLock::new();
    ctx.principal.get().unwrap_or_else(|| OWNER.get_or_init(Principal::owner))
}

const WWW_AUTHENTICATE: [&str; 3] = ["Basic realm=\"security\", charset=\"UTF-8\"", "Bearer realm=\"security\"", "ApiKey"];

/// A 401 with Elasticsearch's `WWW-Authenticate` challenges.
pub fn unauthorized(reason: impl Into<String>) -> EsError {
    EsError::security(401, reason).with_header_values("WWW-Authenticate", WWW_AUTHENTICATE.iter().map(|s| s.to_string()).collect())
}

/// The 401 for credentials of an unknown kind of principal ("anonymous access is not allowed").
pub fn unauthorized_credentials(detail: impl Into<String>) -> EsError {
    EsError::security(401, "unable to authenticate with provided credentials and anonymous access is not allowed for this request")
        .with_meta("additional_unsuccessful_credentials", detail.into())
        .with_header_values("WWW-Authenticate", WWW_AUTHENTICATE.iter().map(|s| s.to_string()).collect())
}

/// Authenticates the request and records its principal.
pub fn authenticate(ctx: &Ctx) -> EsResult<()> {
    let req = ctx.request;
    // A linked remote cluster's request: the node keeps the header only on roll's own calls.
    if let Some(access) = req.header(crate::remote::links::REMOTE_ACCESS_HEADER) {
        // OpenSearch: the link's own internal user ([`opensearch::authenticate_link`]).
        if ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch {
            let p = req.header("authorization").and_then(|h| authenticate_native_link(ctx.cluster, h, access)).ok_or_else(opensearch::unauthorized)?;
            let _ = ctx.principal.set(p);
            return Ok(());
        }
        // Cross-cluster keys are Elasticsearch's ([`es_credentials`]).
        if !es_credentials(ctx.cluster) {
            return Err(opensearch::unauthorized());
        }
        let key = req.header("authorization").and_then(|h| {
            let h = h.trim();
            let (scheme, value) = h.split_once(' ')?;
            scheme.eq_ignore_ascii_case("apikey").then(|| value.trim())
        });
        let Some(key) = key else { return Err(unauthorized("a remote cluster's request needs its cross-cluster API key")) };
        let _ = ctx.principal.set(api_keys::authenticate_link(ctx.cluster, key, access)?);
        return Ok(());
    }
    let p = match &req.verified {
        Some(crate::rest::Verified::Derived(k)) => Some(derived::verified(ctx.cluster, k)?),
        Some(crate::rest::Verified::ClusterUser(_)) => req.header(INDEX_SCOPE_HEADER).map(|s| Principal::owner_scoped(&scope_names(ctx, s))),
        None => match req.header("authorization") {
            Some(h) => Some(authenticate_header(ctx.cluster, h, req.header(jwt::CLIENT_AUTH_HEADER), &req.uri)?),
            None => None,
        },
    };
    let p = match req.header(RUN_AS_HEADER) {
        Some(target) if ctx.cluster.dialect == crate::cluster::Dialect::Elasticsearch && run_as_enabled(ctx.cluster) => {
            Some(run_as(ctx, p.unwrap_or_else(Principal::owner), target)?)
        }
        _ => p,
    };
    if let Some(p) = p {
        let _ = ctx.principal.set(p);
    }
    Ok(())
}

fn run_as_enabled(cluster: &Cluster) -> bool {
    cluster.config.node_setting("xpack.security.authc.run_as.enabled").is_none_or(|v| v != "false")
}

/// The user `authn` runs the request as (`AuthenticatorChain.lookupRunAsUser`, then
/// `AuthorizationService.authorizeRunAs`): a user the realms know, enabled, that a `run_as`
/// pattern of `authn`'s roles names. API keys and service accounts can't run as anyone; their
/// header is ignored, as Elasticsearch does.
fn run_as(ctx: &Ctx, authn: Principal, target: &str) -> EsResult<Principal> {
    if !matches!(authn.kind, AuthKind::Realm | AuthKind::Token) {
        return Ok(authn);
    }
    let allowed = || effective(&file_roles(ctx.cluster), &ctx.state(), &authn).allows_run_as(target);
    match users::lookup_user(ctx.cluster, target).filter(|_| allowed()) {
        Some(mut user) => {
            user.kind = authn.kind.clone();
            user.authenticating = Some(Box::new(authn));
            Ok(user)
        }
        None => {
            let action = privileges::action_of(ctx.api.name()).1;
            audit::run_as_denied(ctx, &authn, target, &action);
            Err(run_as_denied(&authn, &action, target))
        }
    }
}

/// Elasticsearch's 403 for a user its `run_as` privilege doesn't allow (or that doesn't exist).
pub(crate) fn run_as_denied(authn: &Principal, action: &str, target: &str) -> EsError {
    EsError::security(403, format!("action [{action}] is unauthorized for {}, because user [{}] is unauthorized to run as [{target}]", who(authn), authn.username))
}

/// Authenticates an `Authorization` header value (`uri`: for error messages).
/// `client_auth`: the `ES-Client-Authentication` header, for the `jwt` realms ([`jwt`]).
pub fn authenticate_header(cluster: &Cluster, header: &str, client_auth: Option<&str>, uri: &str) -> EsResult<Principal> {
    let h = header.trim();
    let scheme_end = h.find(' ').unwrap_or(h.len());
    let (scheme, value) = (&h[..scheme_end], h[scheme_end..].trim());
    if value.is_empty() {
        return Ok(Principal::owner());
    }
    if scheme.eq_ignore_ascii_case("basic") {
        let decoded = b64_decode(value).map_err(|e| {
            if cluster.dialect == crate::cluster::Dialect::OpenSearch {
                return opensearch::unauthorized();
            }
            unauthorized("invalid basic authentication header encoding").caused_by(EsError::illegal_argument(e))
        })?;
        let text = String::from_utf8_lossy(&decoded).into_owned();
        let Some((user, password)) = text.split_once(':') else {
            return Err(unauthorized("invalid basic authentication header value"));
        };
        if cluster.dialect == crate::cluster::Dialect::OpenSearch {
            return opensearch::authenticate_password(cluster, user, password, false).ok_or_else(opensearch::unauthorized);
        }
        return users::authenticate_password(cluster, user, password).ok_or_else(|| unauthorized(format!("unable to authenticate user [{user}] for REST request [{uri}]")));
    }
    if scheme.eq_ignore_ascii_case("apikey") || scheme.eq_ignore_ascii_case("bearer") {
        if !es_credentials(cluster) {
            return Err(opensearch::unauthorized());
        }
        if scheme.eq_ignore_ascii_case("bearer") {
            if let Some(jwt) = jwt::authenticate(cluster, value, client_auth, uri) {
                return jwt;
            }
            return tokens::authenticate_bearer(cluster, value);
        }
        if derived::is_derived(value) {
            return derived::authenticate(cluster, value);
        }
        return api_keys::authenticate(cluster, value);
    }
    // Other schemes present no credentials Elasticsearch's realms understand.
    Ok(Principal::owner())
}

/// roll's own revocation of a key the cluster's other flavor made (`DELETE …/keys/{key}` after
/// a switch of flavor): with it, `DELETE _security/api_key` (`ids`) removes the internal users
/// and roles roll made for OpenSearch keys and links ([`opensearch::KEY_USER_PREFIXES`]), and
/// `DELETE _plugins/_security/api/internalusers/{id}` invalidates Elasticsearch API key `id` and
/// touches no user. The node drops it from every request but roll's own (`search-server`'s
/// REST port, the control plane's console), so a revoked key stays revoked across a switch back.
pub const DORMANT_KEY_HEADER: &str = "x-roll-dormant-key";

/// Whether the cluster takes Elasticsearch's own credentials: API keys (cross-cluster ones
/// too), access tokens and service account tokens. OpenSearch has none of them, so an
/// Elasticsearch-flavor cluster's, kept in its state across a switch of flavor, never sign in
/// to it (a switch back finds them as they were; `DELETE …/keys/{key}` revokes one meanwhile).
fn es_credentials(cluster: &Cluster) -> bool {
    cluster.dialect == crate::cluster::Dialect::Elasticsearch
}

/// Authenticates credentials a node could not verify against the cluster's own credentials
/// (`search-server` asks before it lets a tenant's native user, API key or token in): native
/// and file-realm users with their passwords, reserved users with a password of their own, API
/// keys, access tokens and service account tokens. Unlike [`authenticate_header`] it never
/// falls back to the owner: no credentials, unknown schemes and a reserved user without a
/// password of its own (which a dev cluster accepts with any password) are `None`.
/// `client_auth`: the `ES-Client-Authentication` header, for the `jwt` realms ([`jwt`]).
pub fn authenticate_native(cluster: &Cluster, header: &str, client_auth: Option<&str>) -> Option<Principal> {
    let h = header.trim();
    let (scheme, value) = h.split_once(' ')?;
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if scheme.eq_ignore_ascii_case("basic") {
        let decoded = b64_decode(value).ok()?;
        let text = String::from_utf8(decoded).ok()?;
        let (user, password) = text.split_once(':')?;
        if cluster.dialect == crate::cluster::Dialect::OpenSearch {
            return opensearch::authenticate_password(cluster, user, password, true);
        }
        if users::is_reserved(user) && !users::has_own_password(cluster, user) {
            return None;
        }
        return users::authenticate_password(cluster, user, password);
    }
    if scheme.eq_ignore_ascii_case("apikey") && es_credentials(cluster) {
        if derived::is_derived(value) {
            return derived::authenticate(cluster, value).ok();
        }
        return api_keys::authenticate(cluster, value).ok();
    }
    if scheme.eq_ignore_ascii_case("bearer") && es_credentials(cluster) {
        if let Some(jwt) = jwt::authenticate(cluster, value, client_auth, "") {
            return jwt.ok();
        }
        return tokens::authenticate_bearer(cluster, value).ok();
    }
    None
}

/// [`authenticate_native`] for a linked remote cluster's request (`access`: its remote access
/// header): a `cross_cluster` key of this cluster only.
pub fn authenticate_native_link(cluster: &Cluster, header: &str, access: &str) -> Option<Principal> {
    let (scheme, value) = header.trim().split_once(' ')?;
    // OpenSearch: a link's own internal user, for the user it was sent for.
    if cluster.dialect == crate::cluster::Dialect::OpenSearch {
        if !scheme.eq_ignore_ascii_case("basic") {
            return None;
        }
        let text = String::from_utf8(b64_decode(value.trim()).ok()?).ok()?;
        let (user, password) = text.split_once(':')?;
        return opensearch::authenticate_link(cluster, user, password, access);
    }
    if !scheme.eq_ignore_ascii_case("apikey") || !es_credentials(cluster) {
        return None;
    }
    api_keys::authenticate_link(cluster, value.trim(), access).ok()
}

/// The permissions a principal's roles grant (an API key's: its own descriptors, limited by
/// its owner's).
pub struct Effective {
    pub own: Vec<Permission>,
    pub limited_by: Option<Vec<Permission>>,
    /// Further sets that each limit what's allowed (a linked remote's request: the user's
    /// `remote_indices` descriptors, beyond the key's own and the first set in `limited_by`).
    pub also: Vec<Vec<Permission>>,
    /// Backing indices by name, with their data streams: a backing index is authorized by
    /// what its data stream is (`IndicesPermission`'s `IndexResource`). Failure store indices
    /// are not: they need the failure store's own privileges.
    pub parents: std::collections::HashMap<String, String>,
    /// Aliases over watch records (`.watcher-history-*`), with those indices: a grant of the
    /// alias reaches them only when one reaches the indices too ([`privileges::grant_names`]).
    pub history_aliases: std::collections::HashMap<String, Vec<String>>,
    /// Failure store indices by their data streams: reached only with the failure store's own
    /// privileges ([`Effective::allows_index`]).
    pub failure_parents: std::collections::HashMap<String, String>,
    /// The cluster's dialect ([`Effective::restricted`]).
    pub dialect: crate::cluster::Dialect,
    /// A linked OpenSearch cluster's user: the names it never reaches, whatever a role's or the
    /// ceiling's patterns say ([`off_limits_to_links`]). `None` for everyone else.
    pub off_limits: Option<std::collections::HashSet<String>>,
    /// The private Dashboards tenant indices an OpenSearch user's index privileges never reach
    /// ([`opensearch::tenants::Guard`]); wildcards skip them ([`os_check`]).
    pub private_guard: Option<opensearch::tenants::Guard>,
}

/// What a linked cluster's user never reaches here: dot-prefixed, hidden and restricted indices,
/// hidden or system data streams, and every alias over any of them. A data stream's backing
/// index (`.ds-…`) is reached through its data stream, so only a reachable one's are.
fn off_limits_to_links(st: &crate::meta::ClusterState) -> std::collections::HashSet<String> {
    let mut off = std::collections::HashSet::new();
    for (name, idx) in st.metadata.indices.iter() {
        if name.starts_with('.') || idx.is_hidden() || privileges::is_restricted(name) {
            off.insert(name.clone());
            off.extend(idx.aliases.keys().cloned());
        }
    }
    for ds in st.metadata.data_streams.values() {
        if ds.hidden || ds.system || ds.name.starts_with('.') {
            off.insert(ds.name.clone());
        }
    }
    off
}

impl Effective {
    /// `action` on the failure store of data stream `name` ([`Permission::grants_failure_store`]).
    /// Rolling one over is also the data stream's own `indices:admin/rollover` (`manage` on the
    /// data stream may, as on Elasticsearch 9.5).
    fn failure_store(&self, action: &str, name: &str) -> bool {
        const ROLLOVER: &str = "indices:admin/rollover";
        self.allows(|p| p.grants_failure_store(action, name, self.restricted(name))) || (action == ROLLOVER && self.allows(|p| p.allows_index(ROLLOVER, name, self.restricted(name))))
    }

    /// Whether every index action allowed on `wider` is allowed on `narrower` too: an alias or a
    /// resize target can't give more than the index it's made from (Elasticsearch's
    /// `validateIndexPermissionsAreSubset`, which compares the actions' automata). Compared by
    /// action, never by privilege name, so a role granting raw actions (`indices:data/read/search`)
    /// or OpenSearch action groups is held to it too ([`privileges::PROBE_ACTIONS`]). A data
    /// stream's failure store is compared too: an alias over one reaches it as `<alias>::failures`,
    /// so it can't give more there either (a `read_failure_store` the data stream lacks).
    /// `stream`: whether `narrower` is a data stream in the state the change applies to.
    pub fn no_wider(&self, wider: &str, narrower: &str, stream: bool) -> bool {
        let subset = |w: &str, n: &str| privileges::PROBE_ACTIONS.iter().all(|a| !self.allows_index(a, w) || self.allows_index(a, n));
        subset(wider, narrower) && (!stream || subset(&format!("{wider}::failures"), &format!("{narrower}::failures")))
    }

    /// Whether `index` is restricted ([`privileges::is_restricted`]: a role must allow restricted
    /// indices to reach it): on Elasticsearch `.tasks` too, the task results of every principal,
    /// a hidden system index there ([`crate::api::tasks::hide_results_index`]). OpenSearch keeps
    /// it as an ordinary index, which its roles name (`kibana_server`, `kibana_user`); its
    /// restricted indices are the ones its security plugin keeps as system indices (alerting's
    /// and notifications', [`privileges::is_restricted`]).
    pub fn restricted(&self, index: &str) -> bool {
        privileges::is_restricted(index)
            || (self.dialect == crate::cluster::Dialect::Elasticsearch && index == crate::api::tasks::RESULTS_INDEX)
            // A restricted data stream's failure store indices, named directly (or as a wildcard
            // resolves `*::failures`), are as restricted as the data stream.
            || self.failure_parents.get(index).is_some_and(|ds| self.restricted(ds))
    }

    fn allows(&self, f: impl Fn(&Permission) -> bool) -> bool {
        let own = self.own.iter().any(&f);
        let limited = match &self.limited_by {
            Some(l) => own && l.iter().any(&f),
            None => own,
        };
        limited && self.also.iter().all(|set| set.iter().any(&f))
    }

    pub fn allows_cluster(&self, action: &str) -> bool {
        self.allows(|p| p.allows_cluster(action))
    }

    /// Whether `index` is off limits to the principal ([`Effective::off_limits`]): a name in the
    /// set, or a dot-prefixed name that isn't a reachable data stream's backing index.
    fn off_limits(&self, index: &str) -> bool {
        if self.private_guard.as_ref().is_some_and(|g| g.hides(index)) {
            return true;
        }
        let Some(off) = &self.off_limits else { return false };
        // A data stream's `::failures` or `::data` selector is the data stream's.
        let index = index.strip_suffix("::failures").or_else(|| index.strip_suffix("::data")).unwrap_or(index);
        off.contains(index) || (index.starts_with('.') && self.parents.get(index).or_else(|| self.failure_parents.get(index)).is_none_or(|ds| off.contains(ds)))
    }

    pub fn allows_index(&self, action: &str, index: &str) -> bool {
        if self.off_limits(index) || self.private_guard.as_ref().is_some_and(|g| g.gates(action, index)) {
            return false;
        }
        // A data stream's failure store (`logs::failures`, or one of its `.fs-` indices) by the
        // failure store privileges alone, as Elasticsearch authorizes it: `read` on the data
        // stream doesn't reach it.
        if let Some(stream) = index.strip_suffix("::failures") {
            return self.failure_store(action, stream);
        }
        let index = index.strip_suffix("::data").unwrap_or(index);
        if let Some(stream) = self.failure_parents.get(index) {
            return self.failure_store(action, stream) || self.failure_store(action, index);
        }
        let restricted = self.restricted(index);
        let parent = self.parents.get(index);
        // Through an alias over watch records: the records themselves too.
        if let Some(behind) = self.history_aliases.get(index)
            && !behind.iter().all(|i| self.allows(|p| p.allows_index(action, i, self.restricted(i))))
        {
            return false;
        }
        self.allows(|p| p.allows_index(action, index, restricted) || parent.is_some_and(|ds| p.allows_index(action, ds, self.restricted(ds))))
    }

    /// Whether `action` is allowed on the whole of `index`: [`Effective::allows_index`], and in
    /// every set that must allow it (the principal's own, each one it is limited by) the entries
    /// granting it put no document or field level security on it (one entry without a `query`
    /// lifts the others' queries, one without `field_security` their field lists, as for a
    /// read: [`dls::ReadSecurity`]; masked fields never lift). What copies an index whole asks
    /// this (cross-cluster replication's follow): a copy is every document and every field.
    pub fn allows_whole_index(&self, action: &str, index: &str) -> bool {
        if !self.allows_index(action, index) {
            return false;
        }
        let restricted = self.restricted(index);
        // Field security that grants every field hides nothing (what Kibana writes by default).
        let hides_fields = |fs: &Value| {
            let list = |k: &str| fs.get(k).and_then(Value::as_array).map(|a| a.iter().map(Value::to_es_string).collect::<Vec<_>>()).unwrap_or_default();
            !(list("grant").iter().any(|g| g == "*") && list("except").is_empty())
        };
        let whole = |set: &[Permission]| {
            let granting: Vec<&privileges::IndexGrant> =
                set.iter().flat_map(|p| p.indices.iter()).filter(|g| (!restricted || g.allow_restricted) && privileges::grant_names(g, index) && g.grants(action)).collect();
            granting.iter().any(|g| g.query.is_none()) && granting.iter().any(|g| g.field_security.as_ref().is_none_or(|fs| !hides_fields(fs))) && granting.iter().all(|g| g.masked.is_empty())
        };
        whole(&self.own) && self.limited_by.as_deref().is_none_or(whole) && self.also.iter().all(|set| whole(set))
    }

    /// Whether some role grants `action` on some index (`IndicesPermission.check(action)`):
    /// how Elasticsearch authorizes the request of a composite action, whose items are then
    /// authorized one by one.
    pub fn allows_index_action(&self, action: &str) -> bool {
        self.allows(|p| p.indices.iter().any(|g| g.grants(action)))
    }

    /// Whether a `run_as` pattern names `user` (`RunAsPermission`).
    pub fn allows_run_as(&self, user: &str) -> bool {
        self.allows(|p| p.run_as.iter().any(|r| privileges::glob(r, user)))
    }

    pub fn has_cluster_privilege(&self, privilege: &str) -> bool {
        self.allows(|p| p.has_cluster_privilege(privilege))
    }

    pub fn has_index_privilege(&self, privilege: &str, index: &str) -> bool {
        if self.off_limits(index) {
            return false;
        }
        if let Some(behind) = self.history_aliases.get(index)
            && !behind.iter().all(|i| self.allows(|p| p.has_index_privilege(privilege, i)))
        {
            return false;
        }
        self.allows(|p| p.has_index_privilege(privilege, index))
    }

    /// `ApplicationPermission.grants`: a requested privilege is the actions of the application's
    /// privilege of that name (or itself, when it is an action), granted when the actions the
    /// role's privileges stand for cover them, on resources covering the requested ones.
    pub fn has_application_privilege(&self, st: &crate::meta::ClusterState, app: &str, privilege: &str, resource: &str) -> bool {
        let actions_of = |name: &str| -> Vec<String> {
            match st.metadata.xpack.get(users::PRIVILEGES, &users::privilege_key(app, name)) {
                Some(d) => d.get("actions").and_then(Value::as_array).map(|a| a.iter().map(Value::to_es_string).collect()).unwrap_or_default(),
                None if name.contains('/') || name.contains(':') || name.contains('*') => vec![name.to_string()],
                None => Vec::new(),
            }
        };
        let wanted = actions_of(privilege);
        self.allows(|p| {
            p.applications.iter().any(|(a, privs, res)| {
                let by_name = privs.iter().any(|x| x == privilege || x == "*" || privileges::glob(x, privilege));
                let by_actions = !wanted.is_empty() && {
                    let granted: Vec<String> = privs.iter().flat_map(|x| if x == "*" { vec!["*".to_string()] } else { actions_of(x) }).collect();
                    wanted.iter().all(|w| granted.iter().any(|g| privileges::glob(g, w)))
                };
                privileges::glob(a, app) && (by_name || by_actions) && res.iter().any(|r| privileges::glob(r, resource))
            })
        })
    }
}

/// Role descriptors by name, as `GET _security/role` shows them: native roles, then the reserved
/// ones (file-realm roles are not listed, as in Elasticsearch).
pub fn role_descriptor(st: &crate::meta::ClusterState, name: &str) -> Option<Value> {
    if let Some(r) = st.metadata.xpack.get(users::ROLES, name) {
        return Some(r.clone());
    }
    users::reserved_roles().get(name).cloned()
}

/// The file realm's roles (`roles.yml`), from the node setting `roll.security.file_roles`: the
/// path of a JSON object of role descriptors by name (the test clusters' roles files, converted
/// from YAML). Parsed once per loaded cluster; an unreadable file means no file roles.
pub type FileRoles = std::sync::Arc<std::collections::BTreeMap<String, Value>>;

pub fn file_roles(cluster: &Cluster) -> FileRoles {
    cluster
        .xpack
        .file_roles
        .get_or_init(|| {
            let roles = cluster
                .config
                .node_setting("roll.security.file_roles")
                .and_then(|path| std::fs::read(path).ok())
                .and_then(|bytes| crate::json::parse(&bytes).ok().flatten())
                .and_then(|v| match v {
                    Value::Obj(m) => Some(m.into_iter().collect()),
                    _ => None,
                })
                .unwrap_or_default();
            std::sync::Arc::new(roles)
        })
        .clone()
}

/// The descriptor a role name resolves to when authorizing, in Elasticsearch's
/// `CompositeRolesStore` order: reserved roles, then file roles, then native roles.
pub fn resolve_role(file: &FileRoles, st: &crate::meta::ClusterState, name: &str) -> Option<Value> {
    if let Some(r) = users::reserved_roles().get(name) {
        return Some(r.clone());
    }
    if let Some(r) = file.get(name) {
        return Some(r.clone());
    }
    st.metadata.xpack.get(users::ROLES, name).cloned()
}

fn permissions_of_roles(file: &FileRoles, st: &crate::meta::ClusterState, roles: &[String]) -> Vec<Permission> {
    roles.iter().filter_map(|r| resolve_role(file, st, r)).map(|d| Permission::of_descriptor(&d)).collect()
}

fn permissions_of_descriptors(d: &Value) -> Vec<Permission> {
    d.as_object().map(|m| m.values().map(Permission::of_descriptor).collect()).unwrap_or_default()
}

/// The effective permissions of a principal.
pub fn effective(file: &FileRoles, st: &crate::meta::ClusterState, p: &Principal) -> Effective {
    let mut also = Vec::new();
    let (own, limited_by) = match &p.kind {
        AuthKind::ApiKey(a) if a.remote.is_some() => {
            // A linked remote's request: the key's access, limited by every set it was sent
            // with (none: nothing).
            let mut sets = a.remote.iter().flat_map(|r| r.roles.iter()).map(permissions_of_descriptors);
            let first = sets.next().unwrap_or_default();
            also.extend(sets);
            (permissions_of_descriptors(&a.role_descriptors), Some(first))
        }
        AuthKind::ApiKey(a) => {
            let (role_descriptors, limited_by) = (&a.role_descriptors, &a.limited_by);
            let limited = permissions_of_descriptors(limited_by);
            // A derived key: one more set every permission must pass.
            if let Some(d) = &a.derived {
                also.push(permissions_of_descriptors(&d.narrowing));
            }
            if role_descriptors.as_object().is_none_or(|m| m.is_empty()) {
                (limited, None)
            } else {
                (permissions_of_descriptors(role_descriptors), Some(limited))
            }
        }
        AuthKind::ServiceAccount { .. } => {
            let d = tokens::service_account_descriptor(&p.username).unwrap_or(Value::Null);
            (vec![Permission::of_descriptor(&d)], None)
        }
        // A link's user: what this cluster gives the user sent, within the link's ceiling.
        AuthKind::OpenSearch(id) => (opensearch::permissions(st, p, id), id.link.as_ref().map(|l| opensearch::role_permissions(st, &l.ceiling, p, id))),
        _ => (permissions_of_roles(file, st, &p.roles), None),
    };
    let parents = st.metadata.data_streams.values().flat_map(|d| d.indices.iter().map(|i| (i.clone(), d.name.clone()))).collect();
    let mut history_aliases: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for (name, idx) in st.metadata.indices.iter().filter(|(n, _)| privileges::is_watch_history(n)) {
        for alias in idx.aliases.keys() {
            history_aliases.entry(alias.clone()).or_default().push(name.clone());
        }
    }
    let off_limits = matches!(&p.kind, AuthKind::OpenSearch(id) if id.link.is_some()).then(|| off_limits_to_links(st));
    let failure_parents = st.metadata.data_streams.values().flat_map(|d| d.failure_indices.iter().map(|i| (i.clone(), d.name.clone()))).collect();
    let private_guard = match &p.kind {
        AuthKind::OpenSearch(id) => opensearch::tenants::Guard::of(st, p, id),
        _ => None,
    };
    Effective { own, limited_by, also, parents, history_aliases, failure_parents, dialect: st.metadata.dialect, off_limits, private_guard }
}

/// Read APIs whose wildcard index expressions Elasticsearch expands to the indices the user
/// may read (`IndicesAndAliasesResolver`) instead of failing on the others.
/// And every other API whose request is `IndicesRequest.Replaceable` there: the by-query APIs,
/// whose scan resolves the request's own `expand_wildcards` (hidden indices too), and the index
/// admin and monitoring APIs a monitoring agent or index tool calls over `*`. They answer for the
/// indices authorized; an index named explicitly that isn't is still a 403.
const NARROWED: &[&str] = &[
    "search",
    "count",
    "field_caps",
    "async_search.submit",
    "eql.search",
    "search_template",
    "open_point_in_time",
    "knn_search",
    "indices.get",
    "cat.indices",
    "update_by_query",
    "delete_by_query",
    "indices.get_settings",
    "indices.get_mapping",
    "indices.get_field_mapping",
    "indices.stats",
    "indices.refresh",
    "indices.flush",
    "indices.forcemerge",
    "indices.segments",
    "indices.recovery",
    "indices.clear_cache",
    "indices.get_alias",
    "indices.exists_alias",
    "indices.validate_query",
    "cat.shards",
    "cat.aliases",
    "cat.recovery",
    "cat.count",
    // `RankEvalRequest` is replaceable: its searches run on the indices it was narrowed to.
    "rank_eval",
];

/// The read APIs the OpenSearch plugin checks over every index their wildcards reach, refusing
/// the request when one isn't permitted ([`check_all`]; `do_not_fail_on_forbidden` is off by
/// default). The rest of [`NARROWED`] takes the generic check for OpenSearch principals, as it
/// did, but for `_cat/shards` and `_cat/aliases`, which list hidden indices by default:
/// narrowed, so they neither refuse a data user nor list what the check never saw.
const OS_WHOLE: &[&str] = &["search", "count", "field_caps", "async_search.submit", "eql.search", "search_template", "open_point_in_time", "knn_search", "indices.get", "cat.indices", "rank_eval"];

/// Whether `api` narrows its wildcards for principal `p` ([`NARROWED`], [`OS_WHOLE`]).
fn narrows(p: &Principal, api: &str) -> bool {
    NARROWED.contains(&api) && (p.os().is_none() || matches!(api, "cat.shards" | "cat.aliases"))
}

/// The indices options [`narrow`] expands an API's wildcards with (before its parameters).
fn narrow_defaults(api: &str) -> crate::meta::resolve::IndicesOptions {
    use crate::meta::resolve::IndicesOptions;
    match api {
        "indices.get" => IndicesOptions::STRICT_EXPAND_OPEN,
        "cat.indices" => IndicesOptions::STRICT_EXPAND,
        "cat.shards" => IndicesOptions::STRICT_EXPAND_HIDDEN,
        // `GetAliasesRequest`: open and closed indices, `_cat/aliases` hidden ones too.
        "indices.get_alias" | "indices.exists_alias" => IndicesOptions { expand_closed: true, ..IndicesOptions::STRICT_EXPAND_OPEN },
        "cat.aliases" => IndicesOptions { expand_closed: true, expand_hidden: true, ..IndicesOptions::STRICT_EXPAND_OPEN },
        _ => IndicesOptions::LENIENT_EXPAND_OPEN,
    }
}

/// Data stream APIs that list what their wildcards match: they list the data streams the
/// principal may see ([`retain_authorized`]); names given explicitly must be authorized.
const DATA_STREAM_LISTS: &[&str] = &["indices.get_data_stream", "indices.data_streams_stats"];

/// Keeps the names (data streams) the request's principal may act on with its action.
pub fn retain_authorized(ctx: &Ctx, names: &mut Vec<String>) {
    let visible = authorized_names(ctx);
    names.retain(|n| visible(n));
}

/// Whether the request's principal may act on a name (index, alias, data stream) with the
/// request's action: what a listing whose wildcards Elasticsearch expands to authorized names
/// shows.
pub fn authorized_names(ctx: &Ctx) -> impl Fn(&str) -> bool {
    let check = ctx.principal.get().filter(|p| !p.is_superuser()).map(|p| (effective(&file_roles(ctx.cluster), &ctx.state(), p), privileges::action_of(ctx.api.name()).1));
    move |n| check.as_ref().is_none_or(|(eff, action)| eff.allows_index(action, n))
}

/// Whether the request's principal may read (search) a name: an index, alias or pattern, or a
/// search application's name (its alias).
pub fn may_read(ctx: &Ctx) -> impl Fn(&str) -> bool {
    let check = ctx.principal.get().filter(|p| !p.is_superuser()).map(|p| effective(&file_roles(ctx.cluster), &ctx.state(), p));
    move |n| check.as_ref().is_none_or(|eff| eff.allows_index("indices:data/read/search", n))
}

tokio::task_local! {
    /// The workflow of the REST request being dispatched: its internal calls run in it too, as
    /// Elasticsearch keeps the workflow in the thread context.
    static WORKFLOW: Option<&'static str>;
}

/// `Workflow`s: the workflow a REST API starts (`WorkflowResolver`).
fn workflow_of(api: &str) -> Option<&'static str> {
    match api {
        // roll's chat answers run a search application's search too (docs/search/rag.md): a
        // key restricted to the workflow runs the profiles over its application
        // (`crate::xpack::chat::run` refuses it a profile over an index). A page's analytics
        // events about its application's searches (roll's: a browser key with `limits.events`,
        // `browser::Policy::events`) belong to the same flow.
        "search_application.search" | "search_application.post_behavioral_analytics_event" | "roll.chat.answer" | "roll.chat.completions" | "roll.chat.models" => Some("search_application_query"),
        _ => None,
    }
}

/// Runs `f` (the dispatch of `ctx`'s request) in its workflow: the enclosing request's when this
/// is an internal call, else the one its API starts.
pub fn in_workflow<F: std::future::Future>(ctx: &Ctx<'_>, f: F) -> impl std::future::Future<Output = F::Output> {
    let w = WORKFLOW.try_with(|w| *w).unwrap_or_else(|_| workflow_of(ctx.api.name()));
    WORKFLOW.scope(w, f)
}

/// Whether the request's principal is an API key restricted to workflows
/// (`restriction.workflows`), by its own role descriptors or a derived key's narrowing.
pub fn workflow_restricted(ctx: &Ctx) -> bool {
    let Some(AuthKind::ApiKey(a)) = ctx.principal.get().map(|p| &p.kind) else { return false };
    let restricted = |v: &Value| v.as_object().is_some_and(|m| m.values().any(|d| d.pointer(&["restriction", "workflows"]).is_some()));
    restricted(&a.role_descriptors) || a.derived.as_ref().is_some_and(|d| restricted(&d.narrowing))
}

/// An API key whose role descriptors restrict it to workflows (`restriction.workflows`) may
/// only run requests in one of them (`RoleRestriction`), whatever the request.
fn check_workflow(ctx: &Ctx, p: &Principal) -> EsResult<()> {
    let AuthKind::ApiKey(a) = &p.kind else { return Ok(()) };
    let Some(descriptors) = a.role_descriptors.as_object() else { return Ok(()) };
    let current = WORKFLOW.try_with(|w| *w).unwrap_or_else(|_| workflow_of(ctx.api.name()));
    for d in descriptors.values() {
        let Some(allowed) = d.pointer(&["restriction", "workflows"]).and_then(Value::as_array) else { continue };
        if !current.is_some_and(|w| allowed.iter().any(|x| x.as_str() == Some(w))) {
            let action = privileges::action_of(ctx.api.name()).1;
            audit::access_denied(p, &action, None);
            return Err(EsError::security(403, format!("action [{action}] is unauthorized for {}", who(p)))
                .caused_by(EsError::new(403, "role_restriction_exception", "access restricted by workflow")));
        }
    }
    Ok(())
}

/// Checks the request's action against its principal's roles, then the indices its queries
/// read besides its targets ([`check_lookups`]). `Ok(Some(index))` asks the caller to run the
/// request on `index` instead: its wildcards expanded to authorized indices.
pub fn authorize(ctx: &Ctx) -> EsResult<Option<String>> {
    let r = authorize_action(ctx)?;
    check_lookups(ctx, None)?;
    browser::check(ctx)?;
    Ok(r)
}

/// Documents and indices a query reads besides its targets (a terms lookup, a stored shape or
/// percolated document, more_like_this documents, a lookup runtime field) are read as the
/// user, as Elasticsearch's lookups authorize them: those of the request's body, or of
/// `rendered` (a search template's output, checked once rendered).
pub fn check_lookups(ctx: &Ctx, rendered: Option<&Value>) -> EsResult<()> {
    let Some(p) = ctx.principal.get() else { return Ok(()) };
    if p.is_superuser() {
        return Ok(());
    }
    let reads = match rendered {
        Some(v) => {
            let mut out = Vec::new();
            lookup_walk(v, None, &mut out);
            out
        }
        None => lookup_reads(ctx),
    };
    if reads.is_empty() {
        return Ok(());
    }
    let st = ctx.state();
    let eff = effective(&file_roles(ctx.cluster), &st, p);
    let mut denied_lookups: Vec<(&'static str, String)> = Vec::new();
    for (a, i) in reads {
        denied_lookups.extend(denied_lookup(&eff, &st, ctx.now_ms, a, &i)?.into_iter().map(|n| (a, n)));
    }
    if let Some((a, _)) = denied_lookups.first() {
        let on: Vec<String> = denied_lookups.iter().filter(|(x, _)| x == a).map(|(_, i)| i.clone()).collect();
        return Err(denied(p, a, Some(&on)));
    }
    Ok(())
}

/// The names a lookup of `expr` by `action` may not read, as the principal of `eff`: the name
/// the request's own indices are authorized as ([`try_authz_name`]: date math resolved, a
/// failure store kept as `<stream>::failures`, which needs the failure store's own privileges),
/// a wildcard (or `_all`) resolved against `st` as a lookup resolves it, never as a name a
/// grant's pattern could match. An expression that doesn't resolve fails the check, never
/// passes it.
pub(crate) fn denied_lookup(eff: &Effective, st: &crate::meta::ClusterState, now_ms: i64, action: &str, expr: &str) -> EsResult<Vec<String>> {
    use crate::meta::resolve::{IndicesOptions, is_wildcard, resolve};
    let name = try_authz_name(expr, now_ms)?;
    let (base, selector) = match name.strip_suffix("::failures") {
        Some(stream) => (stream.to_string(), "::failures"),
        None => (name, ""),
    };
    let names = match is_wildcard(&base) || base == "_all" {
        true => resolve(st, std::slice::from_ref(&base), &IndicesOptions::STRICT_EXPAND_OPEN, now_ms)?,
        false => vec![base],
    };
    Ok(names.into_iter().map(|n| format!("{n}{selector}")).filter(|n| !eff.allows_index(action, n)).collect())
}

/// A write an ingest pipeline moved to `index` (`_index`, `reroute`): authorized there as the
/// bulk item it is, as Elasticsearch and OpenSearch authorize each item at the index it finally
/// goes to ([`check_writes`]): its creation (`creates`: nothing is there yet) before the index is
/// created, the shard action, and the write's own action, an index or a create (`op`).
///
/// It was the bare `indices:data/write/index` alone, which `create_doc` holds: a caller who
/// may only add documents to the destination overwrote the ones there (an index item needs
/// `…/index:op_type/index`), and a raw `indices:data/write/index` wrote without
/// `indices:data/write/bulk[s]`, which it can't do when it names the index itself.
pub fn check_moved_write(ctx: &Ctx, index: &str, creates: bool, op: WriteOp, id: &str, routing: Option<&str>) -> EsResult<()> {
    let mut item = WriteItem::new(&ctx.state(), index.to_string(), op, id, routing);
    item.creates = creates;
    match authorize_writes(ctx, std::slice::from_ref(&item)).pop().flatten() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn authorize_action(ctx: &Ctx) -> EsResult<Option<String>> {
    let Some(p) = ctx.principal.get() else { return Ok(None) };
    check_workflow(ctx, p)?;
    if p.is_superuser() {
        return Ok(None);
    }
    // A browser key with `limits.events` posts its page's events without a cluster privilege:
    // the handler holds them to what the key reaches, counts them and stores none.
    if ctx.api.name() == "search_application.post_behavioral_analytics_event" && browser::policy(ctx).is_some_and(|b| b.events) {
        return Ok(None);
    }
    // A follower asking this cluster to authorize a follow: roll's own call over a link (the
    // header counts only there), which the handler decides from the key's `replication` access
    // to the index it names (`crate::xpack::ccr::authorize_leader`).
    if ctx.api.name() == "cluster.state" && ctx.request.header(crate::xpack::ccr::AUTHORIZE_HEADER).is_some() && crate::remote::links::is_link_call(ctx) {
        return Ok(None);
    }
    let (scope, mut action) = privileges::action_of(ctx.api.name());
    // The plugin's own action for a multi-search template (a cluster action, which
    // `cluster_composite_ops` doesn't grant).
    if p.os().is_some() && ctx.api.name() == "msearch_template" {
        action = "indices:data/read/msearch/template".to_string();
    }
    let st = ctx.state();
    let eff = effective(&file_roles(ctx.cluster), &st, p);
    // A user changes its own password when a native or reserved realm authenticated it (not a
    // token or an API key: `RBACEngine.checkChangePasswordAction`); any other needs the action.
    if ctx.api.name() == "security.change_password" {
        const CHANGE: &str = "cluster:admin/xpack/security/user/change_password";
        let own = ctx.path_param("username").is_none_or(|u| u == p.username);
        if own && p.kind == AuthKind::Realm && matches!(p.realm_type, "native" | "reserved") || eff.allows_cluster(CHANGE) {
            return Ok(None);
        }
        return Err(denied(p, CHANGE, None));
    }
    // An async search's status: its cluster action, or a role that lets its holder submit an
    // async search on some index (`read`, `all`, or the submit action itself), as Elasticsearch
    // 9.5.5 lets in. Whose status the caller then reads is the handler's
    // (`async_results::get_for_status`). An OpenSearch-flavor cluster has no such API.
    if ctx.api.name() == "async_search.status" {
        const STATUS: &str = crate::xpack::async_results::STATUS_ACTION;
        const SUBMIT: &str = "indices:data/read/async_search/submit";
        return if eff.allows_cluster(STATUS) || eff.allows_index_action(SUBMIT) { Ok(None) } else { Err(denied(p, STATUS, None)) };
    }
    if p.os().is_some() {
        // A scroll's next page and its clearing are the plugin's cluster actions
        // (`isClusterPerm`): a role's index permissions don't grant them. A linked cluster's
        // user is held to its link's ceiling instead (its scrolls are its link's own).
        if p.os().is_some_and(|id| id.link.is_none())
            && let Some(scroll) = match ctx.api.name() {
            "scroll" => Some("indices:data/read/scroll"),
            "clear_scroll" => Some("indices:data/read/scroll/clear"),
            _ => None,
        } {
            return if eff.allows_cluster(scroll) { Ok(None) } else { Err(denied(p, scroll, None)) };
        }
        // The plugin checks composite requests, scrolls and reindex as cluster actions (their
        // items are then checked on their indices), and expands no wildcards to the permitted
        // indices.
        if opensearch::is_cluster_action(&action) && !ctx.api.name().starts_with("plugins_security.") {
            if !eff.allows_cluster(&action) {
                return Err(denied(p, &action, None));
            }
            if scope != Scope::Cluster {
                return Ok(None);
            }
        }
        // A single document write: its action on its index (the request's own, checked
        // first), then `indices:admin/create` when it creates the index.
        if matches!(ctx.api.name(), "index" | "create" | "delete" | "update") {
            let name = crate::meta::resolve::resolve_date_math(ctx.path_param("index").unwrap_or_default(), ctx.now_ms)?;
            let action = if ctx.api.name() == "create" { "indices:data/write/index" } else { action.as_str() };
            if !eff.allows_index(action, &name) {
                return Err(denied(p, action, None));
            }
            // It runs as a one-item bulk request, a cluster permission there (3.9, observed).
            if !eff.allows_cluster(BULK) {
                return Err(denied(p, BULK, None));
            }
            let creates = ctx.api.name() != "delete" && crate::write::resolve_existing(&st, &name).is_none() && matches!(crate::write::write_index_name(&st, &name), Ok(None));
            return if creates && !eff.allows_index("indices:admin/create", &name) { Err(denied(p, "indices:admin/create", None)) } else { Ok(None) };
        }
        // The rest of the narrowing APIs check every name too, but skip other users' private
        // tenant indices (and a dashboards index the principal's global tenant doesn't reach)
        // that a wildcard reaches, as the search family does.
        if scope == Scope::Index && (OS_WHOLE.contains(&ctx.api.name()) || (NARROWED.contains(&ctx.api.name()) && eff.private_guard.is_some() && !narrows(p, ctx.api.name()))) {
            let defaults = narrow_defaults(ctx.api.name());
            let opts = ctx.indices_options(defaults).unwrap_or(defaults);
            return os_check(ctx, p, &eff, &action, crate::api::index_expressions(ctx), &opts).map(|n| n.map(|v| v.join(",")));
        }
    }
    match scope {
        Scope::Any => Ok(None),
        Scope::Cluster => {
            if eff.allows_cluster(&action) {
                return Ok(None);
            }
            // `global.application.manage`: the privileges of the applications it names
            // (`ManageApplicationPrivileges`), every application the request names matching.
            if action.starts_with("cluster:admin/xpack/security/privilege/") && !action.contains("/builtin/") {
                let apps = users::privilege_request_applications(ctx);
                let manages = |perm: &Permission| {
                    let patterns = perm.global.as_ref().map(users::managed_applications).unwrap_or_default();
                    !apps.is_empty() && apps.iter().all(|a| patterns.iter().any(|p| privileges::glob(p, a)))
                };
                if eff.allows(manages) {
                    return Ok(None);
                }
            }
            // Users may manage their own API keys (`ManageOwnApiKeyClusterPrivilege`).
            if action.starts_with("cluster:admin/xpack/security/api_key/") && eff.has_cluster_privilege("manage_own_api_key") && api_keys::own_keys_request(ctx, p) {
                return Ok(None);
            }
            Err(denied(p, &action, None))
        }
        // A search on a point in time names no index: it reads the point in time's, which the
        // caller must be allowed to search (Elasticsearch authorizes it against them).
        Scope::Index if ctx.api.name() == "search" && pit_of(ctx).is_some() => {
            // `SearchRequest.validate` runs first: a point in time names its own indices.
            crate::search::check_pit_without_indices(ctx, true)?;
            authorize_pit(ctx, p, &eff, &action, &pit_of(ctx).unwrap_or_default())
        }
        // ES|QL views and federation datasets: a role must grant the action on some name; then
        // each concrete name is checked as given, and the handler narrows wildcards to the
        // caller's (`esql::requested_views`, `datasources::get_dataset`), as Elasticsearch
        // resolves them. Making a dataset also needs the cluster's leave to use its data source.
        Scope::Index if NAMED_APIS.contains(&ctx.api.name()) => {
            let exprs = target_expressions(ctx);
            if !eff.allows_index_action(&action) {
                return Err(denied(p, &action, Some(&exprs)));
            }
            // An empty name in a list is Elasticsearch's 400 for a caller the action is granted
            // to somewhere (a caller it isn't got the 403 above, its empty names left out).
            if !matches!(ctx.api.name(), "esql.put_view" | "esql.put_dataset") {
                crate::xpack::esql::view_expressions(ctx)?;
            }
            // One made is the name exactly as given; a get or delete checks its concrete names.
            let made = matches!(ctx.api.name(), "esql.put_view" | "esql.put_dataset");
            let names: Vec<&str> = if made { exprs.iter().map(String::as_str).collect() } else { crate::xpack::esql::view_names(&exprs).collect() };
            let denied_on: Vec<String> = names.into_iter().filter(|n| !eff.allows_index(&action, n)).map(str::to_string).collect();
            if !denied_on.is_empty() {
                return Err(denied(p, &action, Some(&denied_on)));
            }
            if ctx.api.name() == "esql.put_dataset" && !eff.allows_cluster(AUTHORIZE_DATASOURCE) {
                audit::access_denied(p, AUTHORIZE_DATASOURCE, None);
                // Elasticsearch's own check inside the put: it names the user, not the roles.
                return Err(EsError::security(403, format!("action [{AUTHORIZE_DATASOURCE}] is unauthorized for user [{}]", p.username)));
            }
            Ok(None)
        }
        Scope::Index if narrows(p, ctx.api.name()) => narrow(ctx, p, &eff, &action),
        // Composite requests: their items are authorized as they run (`authorize_writes`,
        // `authorize_gets`, each search of an msearch).
        Scope::Index if COMPOSITE.contains(&ctx.api.name()) => {
            if eff.allows_index_action(&action) { Ok(None) } else { Err(denied(p, &action, None)) }
        }
        // A single document write runs as a one-item bulk request: its action by name, then
        // the item's checks.
        Scope::Index if matches!(ctx.api.name(), "index" | "create" | "delete") => {
            let name = crate::meta::resolve::resolve_date_math(ctx.path_param("index").unwrap_or_default(), ctx.now_ms)?;
            if !eff.allows_index_action(&action) {
                return Err(denied(p, &action, Some(std::slice::from_ref(&name))));
            }
            // The bulk it runs as, by name, before its item: a raw `…/write/delete` with
            // `…/write/bulk[s]` deletes nothing (9.5.5, observed for all three).
            if !eff.allows_index_action(BULK) {
                return Err(denied(p, BULK, None));
            }
            let op = match ctx.api.name() {
                "delete" => WriteOp::Delete,
                "create" => WriteOp::Create,
                _ if ctx.query("op_type") == Some("create") || (ctx.path_param("id").is_none() && ctx.query("op_type").is_none()) => WriteOp::Create,
                _ => WriteOp::Index,
            };
            let st = ctx.state();
            let item = WriteItem::new(&st, name, op, ctx.path_param("id").unwrap_or_default(), ctx.query("routing"));
            match check_writes(p, &eff, std::slice::from_ref(&item)).pop().flatten() {
                Some(e) => Err(e),
                None => Ok(None),
            }
        }
        // Its wildcards list what the principal may see (`authorized_names`); a role must grant
        // the action on some index.
        Scope::Index if ctx.api.name() == "indices.resolve_index" && !eff.allows_index_action(&action) => {
            Err(denied(p, &action, Some(&target_expressions(ctx))))
        }
        Scope::Index if DATA_STREAM_LISTS.contains(&ctx.api.name()) || ctx.api.name() == "indices.resolve_index" => {
            let explicit = target_expressions(ctx).into_iter().filter(|e| !e.contains('*') && e != "_all" && !e.starts_with('-'));
            let denied_on: Vec<String> = explicit.map(|e| authz_name(&e, ctx.now_ms)).filter(|n| !eff.allows_index(&action, n)).collect();
            if denied_on.is_empty() { Ok(None) } else { Err(denied(p, &action, Some(&denied_on))) }
        }
        Scope::Index => {
            let targets = request_indices(ctx);
            let denied_on: Vec<String> = targets.into_iter().filter(|i| !eff.allows_index(&action, i)).collect();
            if !denied_on.is_empty() {
                return Err(denied(p, &action, Some(&denied_on)));
            }
            // An update writes through a one-item bulk request too: the bulk by name, after its
            // own action (9.5.5, observed).
            if ctx.api.name() == "update" && !eff.allows_index_action(BULK) {
                return Err(denied(p, BULK, None));
            }
            Ok(None)
        }
    }
}

/// The bulk request every write runs as: Elasticsearch authorizes it by name (some role grants
/// it on some index), OpenSearch as a cluster permission.
const BULK: &str = "indices:data/write/bulk";

/// The `indices:admin/refresh` a `refresh=true` by-query request runs as its caller once its
/// documents are written (Elasticsearch's `AbstractAsyncBulkByScrollAction` refreshes with the
/// caller's client, the OpenSearch plugin denies it then too: after the writes): on the
/// request's indices, or on `written` (a reindex: the indices it wrote to).
pub fn check_refresh(ctx: &Ctx, written: Option<&[String]>) -> EsResult<()> {
    const REFRESH: &str = "indices:admin/refresh";
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser()) else { return Ok(()) };
    let eff = effective(&file_roles(ctx.cluster), &ctx.state(), p);
    let indices = match written {
        Some(w) => w.to_vec(),
        None => request_indices(ctx),
    };
    // Elasticsearch's 403 names the indices; the plugin's names none.
    let denied_on: Vec<String> = indices.into_iter().filter(|i| !eff.allows_index(REFRESH, i)).collect();
    if denied_on.is_empty() { Ok(()) } else { Err(denied(p, REFRESH, Some(&denied_on))) }
}

/// APIs Elasticsearch authorizes by action name only (`RBACEngine.shouldAuthorizeIndexActionNameOnly`):
/// the request when any role grants its action on some index, its items one by one. A
/// reindex's items are its source's search and each write to its destination
/// (`by_query::reindex`), both as the caller. `_aliases`'s items are its actions, each
/// authorized on the indices it resolves to and its alias names (`aliases::authorize`): its
/// path names no index, and asking for the action on every index would refuse a user limited to
/// some, naming the others.
const COMPOSITE: &[&str] = &["bulk", "mget", "mtermvectors", "msearch", "msearch_template", "reindex", "indices.update_aliases"];

/// What a bulk item (or a single document request) writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOp {
    Index,
    Create,
    Update,
    Delete,
}

impl WriteOp {
    /// The action Elasticsearch authorizes the item as (`BulkShardRequest` items).
    fn action(self) -> &'static str {
        match self {
            WriteOp::Index => "indices:data/write/index:op_type/index",
            WriteOp::Create => "indices:data/write/index:op_type/create",
            WriteOp::Update => "indices:data/write/update",
            WriteOp::Delete => "indices:data/write/delete",
        }
    }

    /// The item's action without Elasticsearch's `:op_type/…` suffix (OpenSearch's name).
    fn base_action(self) -> &'static str {
        match self {
            WriteOp::Index | WriteOp::Create => "indices:data/write/index",
            WriteOp::Update => "indices:data/write/update",
            WriteOp::Delete => "indices:data/write/delete",
        }
    }
}

/// One write of a bulk request, as its authorization sees it.
#[derive(Clone, Debug)]
pub struct WriteItem {
    /// The item's index, alias or data stream (date math resolved).
    pub name: String,
    pub op: WriteOp,
    /// Whether nothing by that name exists, so the write would create the index.
    pub creates: bool,
    /// The shard it lands on: the writes of one shard are one shard request.
    pub shard: (String, u32),
}

impl WriteItem {
    pub fn new(st: &crate::meta::ClusterState, name: String, op: WriteOp, id: &str, routing: Option<&str>) -> WriteItem {
        let (creates, shard) = match crate::write::resolve_existing(st, &name) {
            Some(idx) => (false, (idx.name.clone(), crate::meta::routing::shard_for(&idx, id, routing))),
            None => (op != WriteOp::Delete && matches!(crate::write::write_index_name(st, &name), Ok(None)), (name.clone(), 0)),
        };
        WriteItem { name, op, creates, shard }
    }
}

/// The `indices:admin/mapping/auto_put` check of a write that updates its index's mapping
/// (`IndicesPermission`): granted by a privilege that grants the action, or, on an index that
/// isn't a data stream's, by `index`, `create`, `create_doc` or `write`, with Elasticsearch's
/// deprecation warning.
pub fn check_mapping_update(ctx: &Ctx, idx: &crate::meta::IndexMeta) -> EsResult<()> {
    const AUTO_PUT: &str = "indices:admin/mapping/auto_put";
    const BWC: &[&str] = &["index", "create", "create_doc", "write"];
    fn bwc<'a>(perm: &'a Permission, index: &str, restricted: bool) -> Option<&'a privileges::IndexGrant> {
        perm.indices.iter().find(|g| {
            (!restricted || g.allow_restricted) && privileges::grant_names(g, index) && g.privileges.iter().any(|x| BWC.contains(&x.as_str()))
        })
    }
    // OpenSearch updates mappings for a write as the node, without checking the user.
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser() && p.os().is_none()) else { return Ok(()) };
    let st = ctx.state();
    let eff = effective(&file_roles(ctx.cluster), &st, p);
    let in_data_stream = st.metadata.data_stream_of(&idx.name).is_some();
    // The concrete index, else an alias the write may have gone through: one that points at
    // this index only, or has it as its write index (`getPutMappingIndexOrAlias`).
    let aliases = st.aliases();
    let through: Vec<&str> = aliases
        .iter()
        .filter(|(_, members)| members.iter().any(|(i, a)| i.name == idx.name && (members.len() == 1 || a.is_write_index == Some(true))))
        .map(|(n, _)| *n)
        .collect();
    for name in std::iter::once(idx.name.as_str()).chain(through) {
        if eff.allows_index(AUTO_PUT, name) {
            return Ok(());
        }
        if in_data_stream {
            continue;
        }
        let restricted = eff.restricted(name);
        if eff.allows(|perm| perm.allows_index(AUTO_PUT, name, restricted) || bwc(perm, name, restricted).is_some()) {
            let grant = eff.own.iter().chain(eff.limited_by.iter().flatten()).chain(eff.also.iter().flatten()).find_map(|perm| (!perm.allows_index(AUTO_PUT, name, restricted)).then(|| bwc(perm, name, restricted)).flatten());
            // One warning for each privilege of the grant that allowed it, not for the others
            // beside it (`read` in `["read", "index"]`).
            for privilege in grant.iter().flat_map(|g| &g.privileges).filter(|x| BWC.contains(&x.as_str())) {
                ctx.warn(format!(
                    "the index privilege [{privilege}] allowed the update mapping action [{AUTO_PUT}] on index [{name}], this privilege will not permit mapping updates in the next major release - users who require access to update mappings must be granted explicit privileges",
                ));
            }
            return Ok(());
        }
    }
    Err(denied(p, AUTO_PUT, None))
}

/// Whether a composite request's items are authorized one by one (a principal that doesn't
/// skip authorization).
pub fn checks_items(ctx: &Ctx) -> bool {
    ctx.principal.get().is_some_and(|p| !p.is_superuser())
}

/// The action a read of documents by id asks its restrictions for ([`dls`]'s action rule): the
/// one the read was authorized as (a multi get's and multi term vectors' items as their shard
/// requests; the get an update or a query's lookup makes). OpenSearch Security's document and
/// field level security are read restrictions whatever the action, as [`update_restricted`]
/// asks them.
pub fn read_restricted_as(ctx: &Ctx) -> &'static str {
    if ctx.principal.get().is_some_and(|p| p.os().is_some()) {
        return dls::READ;
    }
    match ctx.api.name() {
        "mget" => "indices:data/read/mget[shard]",
        "termvectors" => "indices:data/read/tv",
        "mtermvectors" => "indices:data/read/mtv[shard]",
        "explain" => "indices:data/read/explain",
        _ => "indices:data/read/get",
    }
}

/// A change to an index itself (its mapping, its settings) isn't made by a caller that reaches
/// the index only through filtered aliases ([`dls`]'s alias rule): the alias shows it some of
/// the index's documents, and the index's mapping and settings are every document's (a
/// runtime field or a default pipeline of its choosing would be the other tenants' too).
/// `exprs` resolve as the request's do; what they don't resolve to is the handler's to report.
pub fn check_index_change(ctx: &Ctx, exprs: &[String], opts: &crate::meta::resolve::IndicesOptions) -> EsResult<()> {
    let Some(sec) = dls::ReadSecurity::of(ctx) else { return Ok(()) };
    let action = privileges::action_of(ctx.api.name()).1;
    let Ok(names) = crate::meta::resolve::resolve(&ctx.state(), exprs, opts, ctx.now_ms) else { return Ok(()) };
    match names.iter().find(|n| sec.alias_bounds(&action, n)) {
        Some(n) => Err(EsError::security(403, format!("action [{action}] changes index [{n}] itself, which this request reaches only through a filtered alias: it needs the action on the index by its name"))),
        None => Ok(()),
    }
}

/// The reads a document restriction is asked for ([`read_restricted_as`]).
const RESTRICTED_READS: [&str; 6] = [dls::READ, "indices:data/read/get", "indices:data/read/mget[shard]", "indices:data/read/tv", "indices:data/read/mtv[shard]", "indices:data/read/explain"];

/// What keeps a caller under a document restriction from deciding what its restriction
/// matches: captured before a cluster update, asked inside it on the mapping the update would
/// leave ([`RuntimeGuard::check_update`]) or the index it made ([`RuntimeGuard::check_created`]).
///
/// A restriction (a role's query, a filtered alias that bounds the caller) reads the mapping's
/// runtime fields that no indexed field sits under
/// ([`crate::search::runtime::RuntimeScope::of_restriction`]), so whoever defines a runtime
/// field, or puts an indexed field under one's name, decides what a restriction on it
/// matches. It reads a field by the name its query gives, and a name that isn't a field's own
/// path (a pass-through leaf's bare name, a field alias) reads another field once one is
/// mapped over it, by a mapping update or by a write's dynamic mapping
/// ([`RuntimeGuard::check_dynamic`]). It reads a field as the field is mapped: its analyzers,
/// what it indexes of a value, what is copied into it. And its query reads index settings
/// ([`RESTRICTION_SETTINGS`]). A caller whose own reads of the index are under a restriction
/// changes none of these: its mapping changes only add fields ([`changed`]).
/// Which fields its restriction reads isn't asked: a script, another runtime field's script
/// or a pattern reaches fields its text doesn't name. A caller that reads every document is
/// asked nothing. Elasticsearch has no such rule (a role that holds `manage` beside its query
/// redefines the field and reads every document); it is of a kind with the alias and resize
/// interceptors for callers under document level security ([`AliasAuth`]).
pub struct RuntimeGuard(Option<dls::ReadSecurity>);

/// The index settings that decide what a restriction matches. A query reads two when it is
/// built: the fields a `query_string`, `simple_query_string`, `multi_match` or
/// `more_like_this` with no fields of its own reads, and whether `query_string` takes a term
/// a field can't parse for no match. The two pipelines rewrite every later document before it
/// is indexed, the fields a restriction reads among them. With them, every key under
/// [`RESTRICTION_ANALYSIS`]: a restriction's `match` analyzes its text with the index's
/// analyzers, so a stop word, a synonym or another tokenizer decides what it finds.
pub const RESTRICTION_SETTINGS: [&str; 4] = ["index.query.default_field", "index.query_string.lenient", "index.default_pipeline", "index.final_pipeline"];

/// The prefix of the analysis settings ([`RESTRICTION_SETTINGS`]).
pub const RESTRICTION_ANALYSIS: &str = "index.analysis.";

/// What a mapping change does to what a restriction reads ([`moved`], [`changed`]).
enum Moved {
    /// A runtime field (by the name a search sees) that has an indexed field under its name
    /// and had none.
    UnderRuntime(String),
    /// A name an indexed field answered to, which another field answers to now.
    Name(String),
    /// A pass-through container, new or of a raised priority, that outranks the one a name
    /// is read through: its next leaf of that name takes the name.
    Outranks(String, String),
    /// A field that was mapped and is mapped another way now.
    Changed(String),
    /// A new field that copies its values into a field that was mapped.
    CopiesInto(String, String),
    /// A new dynamic template whose fields copy their values somewhere.
    CopyingTemplate(String),
}

impl Moved {
    fn what(&self, verb: &str) -> String {
        match self {
            Moved::UnderRuntime(n) => format!("{verb} a field under runtime field [{n}]"),
            Moved::Name(n) => format!("{verb} a field over the name [{n}], which another field answers to"),
            Moved::Outranks(c, x) => format!("{verb} pass-through object [{c}] with a higher priority than [{x}], whose fields names are read through"),
            Moved::Changed(p) => format!("{verb} field [{p}] another way than it is mapped (a caller under a restriction only adds fields)"),
            Moved::CopiesInto(f, t) => format!("{verb} field [{f}], which copies into field [{t}]"),
            Moved::CopyingTemplate(n) => format!("{verb} dynamic template [{n}], whose fields copy their values into another"),
        }
    }
}

impl RuntimeGuard {
    pub fn of(ctx: &Ctx) -> RuntimeGuard {
        RuntimeGuard(dls::ReadSecurity::of(ctx))
    }

    /// Whether the caller's reads of `index` (by any read action) are under a restriction.
    fn restricted(&self, index: &str) -> bool {
        self.0.as_ref().is_some_and(|sec| RESTRICTED_READS.iter().any(|a| sec.hides_documents(a, index)))
    }

    /// Whether the caller is under any restriction at all (`false`: every check answers yes).
    pub fn active(&self) -> bool {
        self.0.is_some()
    }

    fn refused(index: &str, what: &str) -> EsError {
        EsError::security(
            403,
            format!("this request {what} on index [{index}], whose documents the caller reads under a document restriction (a role's query, a filtered alias): what a restriction reads (a runtime field, the field a name answers to, a setting its query reads) is changed by a caller that reads every document"),
        )
    }

    /// The first setting of `settings` (in name order, with the `index.` prefix) that is one
    /// of [`RESTRICTION_SETTINGS`] or under [`RESTRICTION_ANALYSIS`], set or reset, with or
    /// without the prefix.
    fn restriction_setting(settings: &crate::meta::settings::Settings) -> Option<String> {
        settings
            .keys()
            .map(|k| if k.starts_with("index.") { k.clone() } else { format!("index.{k}") })
            .filter(|k| RESTRICTION_SETTINGS.contains(&k.as_str()) || k.starts_with(RESTRICTION_ANALYSIS))
            .min()
    }

    /// A settings update of `index`: a caller whose reads of it are restricted sets none of
    /// the settings that decide what its restriction matches ([`RESTRICTION_SETTINGS`], the
    /// analysis settings). A role's `must_not` over a `query_string` with no fields would
    /// otherwise show every document once `index.query.default_field` names a field no
    /// document holds, and a `match` once its word is a stop word of the search analyzer.
    pub fn check_settings(&self, index: &str, update: &crate::meta::settings::Settings) -> EsResult<()> {
        match Self::restriction_setting(update).filter(|_| self.restricted(index)) {
            Some(k) => Err(Self::refused(index, &format!("sets [{k}]"))),
            None => Ok(()),
        }
    }

    /// What the settings of a create's or a rollover's own body say that decides what a
    /// restriction matches (`None`: nothing), for [`Self::check_created`].
    pub fn body_setting(settings: &crate::meta::settings::Settings) -> Option<String> {
        Self::restriction_setting(settings).map(|k| format!("creates the index with [{k}] set"))
    }

    /// What a create's or a rollover's own body says that a caller under a restriction may
    /// not ([`Self::body_runtime`], [`Self::body_setting`]), for [`Self::check_created`].
    pub fn body_refused(mappings: Option<&crate::json::Map>, settings: &crate::meta::settings::Settings) -> Option<String> {
        Self::body_runtime(mappings).map(str::to_string).or_else(|| Self::body_setting(settings))
    }

    /// A write's dynamic mapping update of `idx`, `merged` the mapping it would leave, asked
    /// inside the cluster update that merges it ([`crate::write::apply_dynamic_update`]). A
    /// writer whose reads of the index are under a restriction maps nothing that moves what a
    /// name reads ([`moved`]): a pass-through object's new leaf of a higher priority than the
    /// leaf its bare name reads takes the name, for every reader of the index, and a
    /// restriction on the name then reads a field only the writer's documents hold. The write
    /// is refused and maps nothing. A leaf that takes no name is the writer's to map, and a
    /// writer that reads every document maps as on Elasticsearch.
    pub fn check_dynamic(&self, cluster: &Cluster, st: &crate::meta::ClusterState, idx: &crate::meta::IndexMeta, merged: &crate::mapping::Mapping) -> EsResult<()> {
        if !self.restricted(&idx.name) {
            return Ok(());
        }
        // A dynamic update only adds fields, and none at a path that names a field already:
        // without a runtime field or a pass-through leaf no name can move.
        if idx.mapping.runtime.is_empty() && idx.mapping.passthrough_leaves().is_empty() {
            return Ok(());
        }
        match moved(cluster, st, idx, Some(&idx.mapping), &std::sync::Arc::new(merged.clone()))? {
            Some(m) => Err(Self::refused(&idx.name, &m.what("writes"))),
            None => Ok(()),
        }
    }

    /// A mapping update of `idx` as it was sent, before it is parsed (what its body says is
    /// refused whether or not the mapping it describes is a valid one). Refused for a
    /// restricted caller when the body
    /// - has a `runtime` section at all (a new field, a redefinition, a removal: a removed
    ///   field is unmapped, and a negated clause on it shows every document);
    /// - sets a dynamic template that maps runtime fields (a write would then make the
    ///   caller's script the field);
    /// - maps a property, sub-property or multi-field whose path is a runtime field's name.
    pub fn check_body(&self, idx: &crate::meta::IndexMeta, body: &crate::json::Map) -> EsResult<()> {
        if !self.restricted(&idx.name) {
            return Ok(());
        }
        let runtime = runtime_names(&idx.mapping);
        // A body may still wrap the mapping in its `_doc` type.
        for root in [Some(body), body.get("_doc").and_then(Value::as_object)].into_iter().flatten() {
            if root.contains_key("runtime") {
                return Err(Self::refused(&idx.name, "changes the index's runtime fields"));
            }
            if runtime_template(root) {
                return Err(Self::refused(&idx.name, "sets a dynamic template that maps runtime fields"));
            }
            if let Some(f) = root.get("properties").and_then(|p| mapped_under(p, "", &runtime)) {
                return Err(Self::refused(&idx.name, &format!("maps a field under runtime field [{f}]")));
            }
        }
        Ok(())
    }

    /// The same update once parsed: `merged` is the mapping it would leave. Refused for a
    /// restricted caller when the runtime section or a runtime dynamic template changed
    /// after all, when it leaves an indexed field under a runtime field's name that had
    /// none, or when a name an indexed field answered to reads another field after it. Both
    /// are decided on the field tables the two mappings make ([`moved`]), by the
    /// restriction's own rule, so they hold for fields no property path spells: a field
    /// alias, a sub-field a type makes (`pattern_text`'s `template_id`), a `flattened`
    /// field's key, and a pass-through leaf's bare name, which a field or an alias of that
    /// path, or a leaf of a higher priority, takes over. And the update only adds fields
    /// ([`changed`]): it changes no field that was mapped, copies nothing into one, and maps
    /// no pass-through object over the one a name is read through.
    pub fn check_update(&self, cluster: &Cluster, st: &crate::meta::ClusterState, idx: &crate::meta::IndexMeta, merged: &crate::mapping::Mapping) -> EsResult<()> {
        if !self.restricted(&idx.name) {
            return Ok(());
        }
        if merged.runtime != idx.mapping.runtime {
            return Err(Self::refused(&idx.name, "changes the index's runtime fields"));
        }
        let runtime_templates = |m: &crate::mapping::Mapping| m.dynamic_templates.iter().flatten().filter(|t| t.runtime).cloned().collect::<Vec<_>>();
        if runtime_templates(merged) != runtime_templates(&idx.mapping) {
            return Err(Self::refused(&idx.name, "sets a dynamic template that maps runtime fields"));
        }
        if *merged == *idx.mapping {
            return Ok(());
        }
        match changed(cluster, st, idx, &idx.mapping, &std::sync::Arc::new(merged.clone()))? {
            Some(m) => Err(Self::refused(&idx.name, &m.what("maps"))),
            None => Ok(()),
        }
    }

    /// What the mappings of a create's or a rollover's own body say of runtime fields (`None`:
    /// nothing): a `runtime` section with a field in it, or a dynamic template that maps
    /// runtime fields. Read from the body as sent, before it is merged with any template.
    pub fn body_runtime(mappings: Option<&crate::json::Map>) -> Option<&'static str> {
        let mappings = mappings?;
        // A body may still wrap the mapping in its `_doc` type.
        for root in [Some(mappings), mappings.get("_doc").and_then(Value::as_object)].into_iter().flatten() {
            if root.get("runtime").and_then(Value::as_object).is_some_and(|r| !r.is_empty()) {
                return Some("creates the index with runtime fields");
            }
            if runtime_template(root) {
                return Some("creates the index with a dynamic template that maps runtime fields");
            }
        }
        None
    }

    /// An index the request made (a create, a rollover from `from`), with `body` what its own
    /// mappings say of runtime fields or its own settings of what decides a restriction's
    /// matches ([`Self::body_refused`]), `own_mappings` the mappings it sent, and `templates`
    /// the mapping the same request makes without them (`None`: that index couldn't be made).
    /// For a caller whose reads of the new index are restricted:
    /// - its own body defines no runtime field or runtime dynamic template, and sets none
    ///   of [`RESTRICTION_SETTINGS`] or the analysis settings;
    /// - its own mappings are to the templates' what a mapping update is to an index's
    ///   ([`Self::check_update`], [`changed`]): they leave no indexed field under a runtime
    ///   field's name, move no name a template's field answers to, map no pass-through object
    ///   over the one such a name is read through, map no field of the templates another
    ///   way, and copy nothing into one. What the body maps beside the templates' fields is
    ///   the caller's.
    ///
    /// Without `templates`, the first rule and the name's are asked of the index as made
    /// alone ([`moved`], [`contested`]).
    ///
    /// The reads of a rollover's new index are those of the index it rolls over from: a role
    /// that names only the alias (or the data stream) has no entry for the new index's name
    /// until the alias moves, so `from` is asked too.
    ///
    /// What an index or component template alone gives the index isn't the caller's: writing
    /// one with runtime fields is refused for a restricted caller ([`Self::check_template`]),
    /// so a template's are an unrestricted administrator's, as on Elasticsearch.
    #[allow(clippy::too_many_arguments)]
    pub fn check_created(
        &self,
        cluster: &Cluster,
        st: &crate::meta::ClusterState,
        from: Option<&str>,
        idx: &crate::meta::IndexMeta,
        body: Option<&str>,
        own_mappings: Option<&crate::json::Map>,
        templates: Option<&std::sync::Arc<crate::mapping::Mapping>>,
    ) -> EsResult<()> {
        if !self.restricted(&idx.name) && !from.is_some_and(|f| self.restricted(f)) {
            return Ok(());
        }
        if let Some(what) = body {
            return Err(Self::refused(&idx.name, what));
        }
        let Some(own) = own_mappings else { return Ok(()) };
        if let Some(templates) = templates {
            return match changed(cluster, st, idx, templates, &idx.mapping)? {
                Some(m) => Err(Self::refused(&idx.name, &m.what("creates the index with"))),
                None => Ok(()),
            };
        }
        if let Some(m) = moved(cluster, st, idx, None, &idx.mapping)? {
            return Err(Self::refused(&idx.name, &m.what("creates the index with")));
        }
        match contested(&idx.mapping, own) {
            Some(n) => Err(Self::refused(&idx.name, &Moved::Name(n).what("creates the index with"))),
            None => Ok(()),
        }
    }

    /// A data stream's own mappings (`PUT _data_stream/<name>/_mappings`), which every later
    /// backing index takes on top of its template's: `body` as sent, `effective` the mapping
    /// a new backing index gets without and with it, `write` the stream's write index.
    /// Decided as a mapping update of the stream is, for a caller whose reads of the stream
    /// are restricted.
    pub fn check_stream(&self, cluster: &Cluster, st: &crate::meta::ClusterState, stream: &str, write: &crate::meta::IndexMeta, body: &crate::json::Map, effective: (&crate::mapping::Mapping, &crate::mapping::Mapping)) -> EsResult<()> {
        let (before, after) = effective;
        if !self.restricted(stream) && !self.restricted(&write.name) {
            return Ok(());
        }
        // A body may still wrap the mapping in its `_doc` type.
        for root in [Some(body), body.get("_doc").and_then(Value::as_object)].into_iter().flatten() {
            if root.contains_key("runtime") {
                return Err(Self::refused(stream, "changes the data stream's runtime fields"));
            }
            if runtime_template(root) {
                return Err(Self::refused(stream, "sets a dynamic template that maps runtime fields"));
            }
        }
        if after.runtime != before.runtime {
            return Err(Self::refused(stream, "changes the data stream's runtime fields"));
        }
        match changed(cluster, st, write, &std::sync::Arc::new(before.clone()), &std::sync::Arc::new(after.clone()))? {
            Some(m) => Err(Self::refused(stream, &m.what("maps"))),
            None => Ok(()),
        }
    }

    /// An index, component or legacy template being written, `mappings` its own: a caller
    /// with a role query on any index writes none that defines a runtime field or a dynamic
    /// template mapping runtime fields. A template's runtime fields are every later index's
    /// they match, written by others too, and the caller's restriction on those would read
    /// its script. The cluster privilege to write templates doesn't change that; a caller
    /// with no role query writes them as before. Nor does it write one that sets a setting
    /// that decides what a restriction matches ([`RESTRICTION_SETTINGS`], the analysis
    /// settings), by the same reasoning.
    pub fn check_template(ctx: &Ctx, name: &str, mappings: Option<&crate::json::Map>, settings: Option<&crate::meta::settings::Settings>) -> EsResult<()> {
        let Some(what) = Self::body_runtime(mappings).map(str::to_string).or_else(|| settings.and_then(Self::body_setting)) else { return Ok(()) };
        if !dls::ReadSecurity::of(ctx).is_some_and(|sec| sec.restricts_documents_somewhere()) {
            return Ok(());
        }
        let what = what.replace("creates the index with", "defines").replace("] set", "]");
        Err(EsError::security(
            403,
            format!("template [{name}] {what}, and the caller reads documents under a document restriction (a role's query): what a restriction reads (a runtime field, a setting that decides what it matches) is a template's to define for a caller that reads every document"),
        ))
    }
}

/// The gate of a client's write ([`crate::write::MappingGate`]): its principal's
/// authorization to update the mapping, and, for a writer under a document restriction, what
/// its document's dynamic update may map ([`RuntimeGuard::check_dynamic`]). Every write a
/// client makes carries one: a document, a bulk item, an update, a by-query's or a reindex's
/// write, a pipeline's result, into an index or a data stream.
pub struct WriteGate<'a, 'c> {
    ctx: &'a Ctx<'c>,
    /// Whether the mapping update itself is authorized here (an update's isn't asked).
    auto_put: bool,
}

impl<'a, 'c> WriteGate<'a, 'c> {
    /// An index request's gate.
    pub fn of(ctx: &'a Ctx<'c>) -> Self {
        WriteGate { ctx, auto_put: true }
    }

    /// The gate of an update's write: the updated document's dynamic update is checked, the
    /// `auto_put` authorization isn't (it wasn't for an update before either).
    pub fn of_update(ctx: &'a Ctx<'c>) -> Self {
        WriteGate { ctx, auto_put: false }
    }
}

impl crate::write::MappingGate for WriteGate<'_, '_> {
    fn authorize(&self, idx: &crate::meta::IndexMeta) -> EsResult<()> {
        match self.auto_put {
            true => check_mapping_update(self.ctx, idx),
            false => Ok(()),
        }
    }

    fn merged(&self, st: &crate::meta::ClusterState, cur: &crate::meta::IndexMeta, merged: &crate::mapping::Mapping) -> EsResult<()> {
        RuntimeGuard::of(self.ctx).check_dynamic(self.ctx.cluster, st, cur, merged)
    }
}

/// Whether a mapping body sets a dynamic template that maps runtime fields.
fn runtime_template(root: &crate::json::Map) -> bool {
    let templates = root.get("dynamic_templates").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    templates.iter().filter_map(Value::as_object).flat_map(|named| named.values()).any(|t| t.get("runtime").is_some())
}

/// What the mapping `after` changes in what a restriction reads, against `before` (`None`:
/// no earlier mapping). Both are the restriction's own rules, asked of the field tables the
/// two mappings make on `idx`:
///
/// - the first runtime field of `after` (by the names a search sees) that has an indexed
///   field under its name there and had none in `before` (with no `before`, any counts): a
///   property or multi-field of that path, a field alias, a sub-field a type makes, a
///   `flattened` field's key ([`crate::search::runtime::RuntimeScope::of_restriction`]). A
///   pass-through leaf isn't one: its bare name stays the runtime field's;
/// - the first name that an indexed field answered to in `before` without being that
///   field's own path (a pass-through leaf's bare name, a field alias) and that reads
///   another field in `after`: a field or an alias mapped at that path, a pass-through leaf
///   of a higher priority.
fn moved(
    cluster: &Cluster,
    st: &crate::meta::ClusterState,
    idx: &crate::meta::IndexMeta,
    before: Option<&std::sync::Arc<crate::mapping::Mapping>>,
    after: &std::sync::Arc<crate::mapping::Mapping>,
) -> EsResult<Option<Moved>> {
    let runtime = runtime_names(after);
    if runtime.is_empty() && before.is_none() {
        return Ok(None);
    }
    let table = |mapping: &std::sync::Arc<crate::mapping::Mapping>| -> EsResult<crate::engine::fields::FieldTable> {
        let analysis = std::sync::Arc::new(cluster.index_analysis(st, idx)?);
        crate::engine::fields::FieldTable::build(mapping.clone(), analysis, &idx.mapping_ctx(), &crate::engine::fields::Numbers::default(), &crate::engine::similarities(idx))
    };
    let under = |t: &crate::engine::fields::FieldTable, n: &str| t.get(n).is_some() || t.keyed(n).is_some();
    let after = table(after)?;
    let before = before.map(table).transpose()?;
    if let Some(n) = runtime.into_iter().find(|n| under(&after, n) && !before.as_ref().is_some_and(|b| under(b, n))) {
        return Ok(Some(Moved::UnderRuntime(n)));
    }
    let Some(before) = before else { return Ok(None) };
    let read = |t: &crate::engine::fields::FieldTable, n: &str| t.get(n).map(|f| f.name.clone());
    let mut names: Vec<&String> = before.aliases.keys().filter(|n| !before.fields.contains_key(*n)).collect();
    names.sort();
    Ok(names.into_iter().find(|n| read(&before, n).is_some_and(|was| read(&after, n).as_deref() != Some(was.as_str()))).map(|n| Moved::Name(n.clone())))
}

/// What the mapping `after` changes in what a restriction reads, against `before`, beyond
/// adding fields: a caller under a restriction only adds. In order:
///
/// - what [`moved`] finds: an indexed field under a runtime field's name, a name that reads
///   another field;
/// - a pass-through container, new or of a raised priority, that outranks the container a
///   bare name is read through in `before`. It needs no leaf yet: the next document that
///   carries one (the caller's own write, or anyone's) gives it the name;
/// - a field of `before` mapped another way: its analyzers (a restriction's `match` reads
///   the search analyzer), what it indexes of a value (`ignore_above`, `null_value`, a
///   normalizer), its multi-fields, what it copies. Any parameter, so one made updatable
///   later is covered;
/// - a new field that copies its values into a field of `before`, and a new dynamic
///   template whose fields copy theirs anywhere: later documents then index another field's
///   values into the one a restriction reads.
fn changed(
    cluster: &Cluster,
    st: &crate::meta::ClusterState,
    idx: &crate::meta::IndexMeta,
    before: &std::sync::Arc<crate::mapping::Mapping>,
    after: &std::sync::Arc<crate::mapping::Mapping>,
) -> EsResult<Option<Moved>> {
    use crate::mapping::{Mapper, MapperRef, ObjectMapper};
    if let Some(m) = moved(cluster, st, idx, Some(before), after)? {
        return Ok(Some(m));
    }
    // The container each bare name is read through in `before`: the leaf of the highest
    // priority, unless a field or an alias of that path, or a runtime field, has the name.
    let mut through: std::collections::BTreeMap<String, (i64, String)> = Default::default();
    for (priority, bare, full) in before.passthrough_leaves() {
        if before.runtime_answers(&bare) || matches!(before.lookup(&bare), Some(MapperRef::Field(_) | MapperRef::Alias(_))) {
            continue;
        }
        let container = full.strip_suffix(bare.as_str()).map(|c| c.trim_end_matches('.').to_string()).unwrap_or_default();
        let best = through.entry(bare).or_insert((priority, container.clone()));
        if priority > best.0 {
            *best = (priority, container);
        }
    }
    if !through.is_empty() {
        let was = before.passthrough_containers();
        let mut now = after.passthrough_containers();
        now.sort_by(|a, b| a.1.cmp(&b.1));
        for (priority, path) in now {
            if was.contains(&(priority, path.clone())) {
                continue;
            }
            if let Some((_, (_, under))) = through.iter().find(|(_, (p, c))| *c != path && priority > *p) {
                return Ok(Some(Moved::Outranks(path, under.clone())));
            }
        }
    }
    fn first_changed(before: &ObjectMapper, after: &ObjectMapper, prefix: &str) -> Option<String> {
        for (k, was) in &before.children {
            let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            match (was, after.children.get(k)) {
                (Mapper::Object(o), Some(Mapper::Object(o2))) => {
                    if let Some(p) = crate::stack::maybe_grow(|| first_changed(o, o2, &path)) {
                        return Some(p);
                    }
                }
                (Mapper::Field(f), Some(Mapper::Field(g))) if f == g => {}
                (Mapper::Alias(a), Some(Mapper::Alias(b))) if a == b => {}
                _ => return Some(path),
            }
        }
        None
    }
    if let Some(path) = first_changed(&before.root, &after.root, "") {
        return Ok(Some(Moved::Changed(path)));
    }
    for (path, m) in after.field_paths() {
        let MapperRef::Field(f) = m else { continue };
        if f.copy_to.is_empty() || before.lookup(&path).is_some() {
            continue;
        }
        if let Some(target) = f.copy_to.iter().find(|t| matches!(before.lookup(t), Some(MapperRef::Field(_)))) {
            return Ok(Some(Moved::CopiesInto(path, target.clone())));
        }
    }
    let templates = |m: &crate::mapping::Mapping| m.dynamic_templates.clone().unwrap_or_default();
    let had = templates(before);
    if let Some(t) = templates(after).into_iter().find(|t| t.mapping.contains_key("copy_to") && !had.contains(t)) {
        return Ok(Some(Moved::CopyingTemplate(t.name)));
    }
    Ok(None)
}

/// The first field the request's own mappings (`own`, as sent) map into a contest for a name
/// in `mapping`, the index as made: a pass-through leaf's bare name that more than one field
/// would answer to (another leaf, a field or a field alias of that path), where the body maps
/// one of them. Which one wins is the mapping's rule, and the caller's own body then decides
/// what the name reads beside a template's fields. A name a runtime field answers to is in no
/// contest: it is the runtime field's.
fn contested(mapping: &crate::mapping::Mapping, own: &crate::json::Map) -> Option<String> {
    let mut by_name: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (_, bare, full) in mapping.passthrough_leaves() {
        if !mapping.runtime_answers(&bare) {
            by_name.entry(bare).or_default().push(full);
        }
    }
    let mut paths = Vec::new();
    for (bare, mut leaves) in by_name {
        if matches!(mapping.lookup(&bare), Some(crate::mapping::MapperRef::Field(_) | crate::mapping::MapperRef::Alias(_))) {
            leaves.push(bare);
        }
        if leaves.len() > 1 {
            paths.extend(leaves);
        }
    }
    if paths.is_empty() {
        return None;
    }
    // A body may still wrap the mapping in its `_doc` type.
    [Some(own), own.get("_doc").and_then(Value::as_object)].into_iter().flatten().find_map(|root| root.get("properties").and_then(|p| mapped_under(p, "", &paths)))
}

/// The first field `properties` maps (a property, a sub-property or a multi-field, by its
/// full path) whose path is one of `names`.
fn mapped_under(properties: &Value, prefix: &str, names: &[String]) -> Option<String> {
    for (name, def) in properties.as_object()? {
        let path = format!("{prefix}{name}");
        if names.contains(&path) {
            return Some(path);
        }
        let below = format!("{path}.");
        for key in ["properties", "fields"] {
            if let Some(found) = def.get(key).and_then(|p| mapped_under(p, &below, names)) {
                return Some(found);
            }
        }
    }
    None
}

/// The names a search sees for `mapping`'s runtime fields: each one's, and a composite's
/// sub-fields'.
fn runtime_names(mapping: &crate::mapping::Mapping) -> Vec<String> {
    let mut names = Vec::new();
    for (key, rf) in &mapping.runtime {
        names.push(key.clone());
        if let Some(subs) = rf.params.get("fields").and_then(Value::as_object).filter(|_| rf.ty == "composite") {
            names.extend(subs.keys().map(|sub| format!("{key}.{sub}")));
        }
    }
    names
}

/// Whether the caller's document or field level security (or OpenSearch's field masking)
/// restricts `index` for `action`, where an update would read and rewrite what it can't see:
/// the action itself on Elasticsearch (`IndicesAccessControl` of the update or shard request),
/// the reads on OpenSearch (the plugin's DLS and FLS are read restrictions).
fn update_restricted(ctx: &Ctx, p: &Principal, action: &str, index: &str) -> bool {
    let action = if p.os().is_some() { dls::READ } else { action };
    dls::ReadSecurity::of(ctx).is_some_and(|s| s.restricts(action, index))
}

/// An update an index's document or field level security restricts for the caller isn't run:
/// it would read the whole document and write it back (Elasticsearch's
/// `UpdateRequestInterceptor`, 400; OpenSearch's DLS/FLS valve, 500). `index` is the index the
/// update writes to.
pub fn check_update(ctx: &Ctx, index: &str) -> EsResult<()> {
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser()) else { return Ok(()) };
    if !update_restricted(ctx, p, "indices:data/write/update", index) {
        return Ok(());
    }
    Err(update_refusal(p, "Can't execute an update request if field or document level security is enabled"))
}

fn update_refusal(p: &Principal, es_reason: &str) -> EsError {
    if p.os().is_some() {
        return EsError::security(500, "Update is not supported when FLS or DLS or Fieldmasking is activated");
    }
    EsError::security(400, es_reason)
}

/// [`check_update`] for a bulk request's update items, added to `out` (the items' errors so far):
/// Elasticsearch fails each such update item (`BulkShardRequestInterceptor`, its error repeated
/// as suppressed); OpenSearch fails every item of the shard request holding one.
fn refuse_updates(ctx: &Ctx, p: &Principal, items: &[WriteItem], out: &mut [Option<EsError>]) {
    const SHARD: &str = "indices:data/write/bulk[s]";
    const REASON: &str = "Can't execute a bulk item request with update requests embedded if field or document level security is enabled";
    let refused: Vec<usize> = (0..items.len()).filter(|&i| out[i].is_none() && items[i].op == WriteOp::Update && update_restricted(ctx, p, SHARD, &items[i].shard.0)).collect();
    if refused.is_empty() {
        return;
    }
    let e = update_refusal(p, REASON);
    if p.os().is_some() {
        for i in 0..items.len() {
            if out[i].is_none() && refused.iter().any(|&r| items[r].shard == items[i].shard) {
                out[i] = Some(e.clone());
            }
        }
        return;
    }
    for i in refused {
        out[i] = Some(e.clone().with_suppressed(vec![e.clone()]));
    }
}

/// The bulk request a delete or update by query sends as its caller once its scan found
/// something to write, authorized as `_bulk` itself is: on Elasticsearch by the action's name
/// (some role grants `indices:data/write/bulk` on some index, as `index`, `delete`, `write` and
/// `all` do and a raw `…/write/update` or `…/write/delete` doesn't), on OpenSearch as a cluster
/// permission (`cluster_composite_ops`). A 403 naming the bulk otherwise, as both answer (9.5.5
/// and 3.9, observed). Its items are authorized one by one after it ([`authorize_writes`]).
pub fn authorize_bulk_request(ctx: &Ctx) -> EsResult<()> {
    authorize_by_name(ctx, BULK)
}

/// `slices=auto` on a by-query request or a reindex: the request counts its source's shards as
/// its caller (`BulkByScrollParallelizationHelper`: a `_search_shards` of the indices it
/// names), before it searches them. On Elasticsearch `indices:admin/shards/search_shards` on
/// one of them is enough (`read`, `view_index_metadata`, `manage` and `all` hold it; a raw
/// `indices:data/read/search` doesn't), and the 403 names every index when none has it; on
/// OpenSearch every index needs it (`indices_all` holds it, `read` and `crud` don't). 9.5.5 and
/// 3.9, observed. A number of slices asks for nothing.
pub fn authorize_search_shards(ctx: &Ctx, exprs: &[String]) -> EsResult<()> {
    const ACTION: &str = "indices:admin/shards/search_shards";
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser()) else { return Ok(()) };
    let st = ctx.state();
    let eff = effective(&file_roles(ctx.cluster), &st, p);
    let mut names: Vec<String> = Vec::new();
    for expr in exprs {
        let name = try_authz_name(expr, ctx.now_ms)?;
        if crate::meta::resolve::is_wildcard(&name) || name == "_all" {
            names.extend(crate::meta::resolve::resolve(&st, std::slice::from_ref(&name), &crate::meta::resolve::IndicesOptions::LENIENT_EXPAND_OPEN, ctx.now_ms)?);
        } else {
            names.push(name);
        }
    }
    names.sort();
    names.dedup();
    let held = names.iter().filter(|n| eff.allows_index(ACTION, n)).count();
    let allowed = if p.os().is_some() { held == names.len() } else { held > 0 || names.is_empty() };
    if allowed { Ok(()) } else { Err(denied(p, ACTION, Some(&names))) }
}

/// The scroll a delete or update by query reads its next batch with, as its caller: on
/// Elasticsearch by the action's name (some role grants `indices:data/read/scroll` on some
/// index: `read` and `all` do, a raw `indices:data/read/search` doesn't), on OpenSearch as a
/// cluster permission (`cluster_composite_ops_ro`). A 403 naming the scroll otherwise, once the
/// first batch is written, as both answer (9.5.5 and 3.9, observed).
pub fn authorize_scroll(ctx: &Ctx) -> EsResult<()> {
    authorize_by_name(ctx, SCROLL)
}

const SCROLL: &str = "indices:data/read/scroll";

/// A scroll's next page (`GET`/`POST _search/scroll`), as Elasticsearch 9.5.5 authorizes it
/// (`RBACEngine.authorizeIndexAction` for a scroll, observed): the caller's roles as they are
/// now must grant `indices:data/read/scroll` by name on some index, whatever indices the scroll
/// reads. So a role taken away since the scroll was opened ends it at the next page (403, the
/// scroll left where it was: the page comes once the role is back), `read` on another index
/// continues it, and a raw `indices:data/read/search` alone opens a scroll it can't continue.
/// An API key needs it in its own descriptors and its owner's roles. Whose scroll it is comes
/// after ([`crate::search::contexts::owner_of`]: anyone else's is the 404 of no such context).
/// An OpenSearch-flavor cluster's check is the plugin's cluster permission (`authorize_action`).
pub fn authorize_scroll_page(ctx: &Ctx) -> EsResult<()> {
    match ctx.principal.get() {
        Some(p) if p.os().is_none() => authorize_scroll(ctx),
        _ => Ok(()),
    }
}

const SQL: &str = "indices:data/read/sql";
const SEARCH: &str = "indices:data/read/search";

/// What a SQL cursor keeps of the reader it was opened for (`{"indices", "security"}`): the
/// indices `table` (its query's `FROM`) names that the caller may search, and a digest of the
/// caller's document and field level security on them ([`dls::ReadSecurity::fingerprint`]).
/// Every page is held to both ([`authorize_sql_page`], [`sql_page_reads`]).
pub fn sql_reads(ctx: &Ctx, table: &str) -> Value {
    let st = ctx.state();
    let exprs = crate::meta::resolve::split_expressions(table);
    let names = crate::meta::resolve::resolve(&st, &exprs, &crate::meta::resolve::IndicesOptions::LENIENT_EXPAND_OPEN, ctx.now_ms).unwrap_or_default();
    let reads = may_read(ctx);
    let indices: Vec<String> = names.into_iter().filter(|n| reads(n)).collect();
    let security = read_digest(ctx, &indices);
    obj! { "indices" => Value::Arr(indices.into_iter().map(Value::from).collect()), "security" => security }
}

/// A digest of the caller's document and field level security for a search of `indices`, as it
/// is now. The same for two callers no restriction applies to.
fn read_digest(ctx: &Ctx, indices: &[String]) -> String {
    use roll_crypto::sha2::Digest;
    let Some(rs) = dls::ReadSecurity::of(ctx) else { return String::new() };
    let prints: Vec<String> = indices.iter().map(|i| rs.fingerprint(SEARCH, i)).collect();
    if prints.iter().all(String::is_empty) {
        // Nothing restricts any of them.
        return String::new();
    }
    // Each index with its restriction, lengths first: no two lists read as one text.
    let text: String = indices.iter().zip(&prints).map(|(i, f)| format!("{}:{}:{i}{f};", i.len(), f.len())).collect();
    roll_crypto::sha2::Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// A SQL cursor's next page, as Elasticsearch 9.5.5 authorizes it (observed): the caller's
/// roles as they are now must grant `indices:data/read/sql` by name on some index, for anyone's
/// cursor, before the cursor is looked at. An OpenSearch-flavor cluster has no such cursors.
pub fn authorize_sql_page(ctx: &Ctx) -> EsResult<()> {
    match ctx.principal.get() {
        Some(p) if p.os().is_none() => authorize_by_name(ctx, SQL),
        _ => Ok(()),
    }
}

/// The rest of a SQL cursor's page, against what the cursor kept ([`sql_reads`]):
/// - the caller's roles as they are now must grant `indices:data/read/search` on every index
///   the query read (403 naming the search and no index, as Elasticsearch's next page, which is
///   a search of them, answers);
/// - `Ok(false)` when the caller's document or field level security on them isn't what it was
///   at open. Elasticsearch searches again under the security of now; the rows roll keeps were
///   read under the security of then and can't be filtered again, so the cursor ends there
///   with no rows (what Elasticsearch answers when the new role query hides the rest).
pub fn sql_page_reads(ctx: &Ctx, reads: &Value) -> EsResult<bool> {
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser() && p.os().is_none()) else { return Ok(true) };
    let indices: Vec<String> = reads.get("indices").and_then(Value::as_array).map(|a| a.iter().map(Value::to_es_string).collect()).unwrap_or_default();
    let eff = effective(&file_roles(ctx.cluster), &ctx.state(), p);
    if indices.iter().any(|i| !eff.allows_index(SEARCH, i)) {
        return Err(denied(p, SEARCH, None));
    }
    Ok(reads.get("security").and_then(Value::as_str).unwrap_or_default() == read_digest(ctx, &indices))
}

/// The answer to a `_search/scroll` whose id doesn't parse. Elasticsearch's authorization reads
/// the id (does it name local indices?), and its failure there is the request's denial for
/// anyone, the superuser too: a 403 naming the scroll action, the parse error its cause.
/// Without a principal, and on OpenSearch, the parse error itself (400).
pub fn unparsed_scroll_id(ctx: &Ctx, cause: EsError) -> EsError {
    match ctx.principal.get() {
        Some(p) if p.os().is_none() => denied(p, SCROLL, None).caused_by(cause),
        _ => cause,
    }
}

/// `DELETE _search/scroll/_all` (the path's, the body's, or among a list's ids): the cluster
/// action `cluster:admin/indices/scroll/clear_all` on Elasticsearch (`manage`, `all`), where a
/// clear by id needs no privilege. An OpenSearch-flavor cluster's is `authorize_action`'s.
pub fn authorize_clear_all_scrolls(ctx: &Ctx) -> EsResult<()> {
    const CLEAR_ALL: &str = "cluster:admin/indices/scroll/clear_all";
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser() && p.os().is_none()) else { return Ok(()) };
    if effective(&file_roles(ctx.cluster), &ctx.state(), p).allows_cluster(CLEAR_ALL) { Ok(()) } else { Err(denied(p, CLEAR_ALL, None)) }
}

/// An action a by-query request performs as its caller that names no index: granted on some
/// index (Elasticsearch), or a cluster permission (OpenSearch).
fn authorize_by_name(ctx: &Ctx, action: &str) -> EsResult<()> {
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser()) else { return Ok(()) };
    let eff = effective(&file_roles(ctx.cluster), &ctx.state(), p);
    let allowed = if p.os().is_some() { eff.allows_cluster(action) } else { eff.allows_index_action(action) };
    if allowed { Ok(()) } else { Err(denied(p, action, None)) }
}

/// Elasticsearch's checks of the writes of a request whose own action was authorized by name
/// (`TransportBulkAction`, `AuthorizationService.authorizeBulkItems`), in its order:
/// `indices:admin/auto_create` on an index a write creates; `indices:data/write/bulk[s]` on
/// every name written to a shard, where one denied name fails all of the shard's writes; then
/// each write's own action on its name. The error of each denied item, `None` for the others.
pub fn authorize_writes(ctx: &Ctx, items: &[WriteItem]) -> Vec<Option<EsError>> {
    BatchWrites::of(ctx).check(ctx, items)
}

/// The caller's permissions for [`authorize_writes`], computed once for writes sent together
/// (a reindex batch: one bulk request in Elasticsearch) instead of once per write.
pub struct BatchWrites<'a>(Option<(&'a Principal, Effective)>);

impl<'a> BatchWrites<'a> {
    pub fn of(ctx: &'a Ctx) -> BatchWrites<'a> {
        BatchWrites(ctx.principal.get().filter(|p| !p.is_superuser()).map(|p| (p, effective(&file_roles(ctx.cluster), &ctx.state(), p))))
    }

    /// [`authorize_writes`] of `items`.
    pub fn check(&self, ctx: &Ctx, items: &[WriteItem]) -> Vec<Option<EsError>> {
        match &self.0 {
            Some((p, eff)) => {
                let mut out = check_writes(p, eff, items);
                refuse_updates(ctx, p, items, &mut out);
                out
            }
            None => vec![None; items.len()],
        }
    }
}

fn check_writes(p: &Principal, eff: &Effective, items: &[WriteItem]) -> Vec<Option<EsError>> {
    const AUTO_CREATE: &str = "indices:admin/auto_create";
    const SHARD: &str = "indices:data/write/bulk[s]";
    // OpenSearch: an index a write creates needs `indices:admin/create`. Then a shard's writes
    // are one request, authorized as one: the shard action and the action of each kind of item
    // in it. Every item of the request fails on any of them missing, all named in one 403 (the
    // shard action, then the items' as they come), so an index item beside a delete the caller
    // may not make isn't written either (3.9, observed for `_bulk` and for a by-query's writes).
    if let Some(id) = p.os() {
        let mut out: Vec<Option<EsError>> = items
            .iter()
            .map(|it| {
                (it.creates && !eff.allows_index("indices:admin/create", &it.name)).then(|| {
                    audit::access_denied(p, "indices:admin/create", Some(std::slice::from_ref(&it.name)));
                    opensearch::denied(p, id, "indices:admin/create")
                })
            })
            .collect();
        let mut requests: Vec<(&(String, u32), Vec<&'static str>)> = Vec::new();
        for it in items.iter().zip(&out).filter(|(_, denied)| denied.is_none()).map(|(it, _)| it) {
            let actions = match requests.iter_mut().find(|(s, _)| *s == &it.shard) {
                Some((_, a)) => a,
                None => {
                    requests.push((&it.shard, vec![SHARD]));
                    &mut requests.last_mut().expect("pushed").1
                }
            };
            if !actions.contains(&it.op.base_action()) {
                actions.push(it.op.base_action());
            }
        }
        for (i, it) in items.iter().enumerate() {
            let Some((_, actions)) = requests.iter().find(|(s, _)| out[i].is_none() && *s == &it.shard) else { continue };
            let missing: Vec<&str> = actions.iter().copied().filter(|a| !eff.allows_index(a, &it.name)).collect();
            if !missing.is_empty() {
                audit::access_denied(p, &missing.join(", "), Some(std::slice::from_ref(&it.name)));
                out[i] = Some(opensearch::denied(p, id, &missing.join(", ")));
            }
        }
        return out;
    }
    let mut out: Vec<Option<EsError>> = items
        .iter()
        .map(|it| (it.creates && !eff.allows_index(AUTO_CREATE, &it.name)).then(|| denied(p, AUTO_CREATE, Some(std::slice::from_ref(&it.name)))))
        .collect();
    for (shard, denied_on) in denied_shards(eff, SHARD, items.iter().enumerate().filter(|(i, _)| out[*i].is_none()).map(|(i, it)| (i, &it.shard, &it.name))) {
        for (i, it) in items.iter().enumerate() {
            if out[i].is_none() && it.shard == *shard {
                out[i] = Some(denied(p, SHARD, Some(&denied_on)));
            }
        }
    }
    for (i, it) in items.iter().enumerate() {
        if out[i].is_none() && !eff.allows_index(it.op.action(), &it.name) {
            out[i] = Some(denied(p, it.op.action(), Some(std::slice::from_ref(&it.name))));
        }
    }
    out
}

/// The shards one of whose names `action` is denied on, with those names (sorted): a shard
/// request names every index, alias or data stream its items were sent to.
fn denied_shards<'a>(eff: &Effective, action: &str, items: impl Iterator<Item = (usize, &'a (String, u32), &'a String)>) -> Vec<(&'a (String, u32), Vec<String>)> {
    let mut shards: Vec<(&(String, u32), Vec<String>)> = Vec::new();
    for (_, shard, name) in items {
        let names = match shards.iter_mut().find(|(s, _)| *s == shard) {
            Some((_, n)) => n,
            None => {
                shards.push((shard, Vec::new()));
                &mut shards.last_mut().expect("pushed").1
            }
        };
        if !eff.allows_index(action, name) && !names.contains(name) {
            names.push(name.clone());
        }
    }
    shards.retain(|(_, n)| !n.is_empty());
    shards.iter_mut().for_each(|(_, n)| n.sort());
    shards
}

/// The `indices:data/read/mget[shard]` checks of a multi get's documents (`(name, shard)`,
/// names as requested): one denied name fails every document of its shard.
pub fn authorize_gets(ctx: &Ctx, docs: &[(String, (String, u32))]) -> Vec<Option<EsError>> {
    authorize_shard_reads(ctx, "indices:data/read/mget[shard]", docs)
}

/// The `indices:data/read/mtv[shard]` checks of a multi term vectors request's documents
/// (`TransportShardMultiTermsVectorAction`), as [`authorize_gets`]: term vectors are a
/// document's indexed terms, read from its index.
pub fn authorize_term_vectors(ctx: &Ctx, docs: &[(String, (String, u32))]) -> Vec<Option<EsError>> {
    authorize_shard_reads(ctx, "indices:data/read/mtv[shard]", docs)
}

/// The `action` checks of the per-shard requests a composite read sends: one denied name
/// fails every document of its shard. A name is authorized as it resolves ([`authz_name`]: date
/// math and `::failures` resolved, an alias as itself).
fn authorize_shard_reads(ctx: &Ctx, action: &str, docs: &[(String, (String, u32))]) -> Vec<Option<EsError>> {
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser()) else { return vec![None; docs.len()] };
    let eff = effective(&file_roles(ctx.cluster), &ctx.state(), p);
    let mut out = vec![None; docs.len()];
    let named: Vec<String> = docs.iter().map(|(n, _)| authz_name(n, ctx.now_ms)).collect();
    for (shard, denied_on) in denied_shards(&eff, action, docs.iter().zip(&named).enumerate().map(|(i, ((_, s), n))| (i, s, n))) {
        for (i, (_, s)) in docs.iter().enumerate() {
            if s == shard {
                out[i] = Some(denied(p, action, Some(&denied_on)));
            }
        }
    }
    out
}

/// One search of a multi search, authorized as a search request ([`narrow`]): its indices,
/// wildcards expanded to the ones the principal may read (`None`: unchanged).
pub fn authorize_search(ctx: &Ctx, exprs: &[String], opts: &crate::meta::resolve::IndicesOptions) -> EsResult<Option<Vec<String>>> {
    const SEARCH: &str = "indices:data/read/search";
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser()) else { return Ok(None) };
    let eff = effective(&file_roles(ctx.cluster), &ctx.state(), p);
    if p.os().is_some() {
        return os_check(ctx, p, &eff, SEARCH, exprs.to_vec(), opts);
    }
    narrow_exprs(ctx, p, &eff, SEARCH, exprs.to_vec(), opts, opts.ignore_unavailable)
}

/// OpenSearch's check of an index request (`do_not_fail_on_forbidden` off): every index its
/// expressions resolve to (or every index when it names none) must be permitted; nothing is
/// narrowed to the permitted ones.
///
/// Remote expressions (`<alias>:<index>`) are read exactly as the search reads them
/// ([`crate::remote::plan`]), and each group it searches is authorized on its own: the local
/// expressions, and each loopback's (this cluster's own indices, so as local names; a linked
/// cluster's user may not name one at all: it would read past the link's ceiling). A linked
/// remote's are the remote's to authorize, as OpenSearch's are (`crate::remote::links`), and
/// unreachable remotes read nothing here. Planning and resolving fail closed: an error is the
/// request's, never an empty list that authorizes nothing.
fn check_all(ctx: &Ctx, p: &Principal, eff: &Effective, action: &str, exprs: Vec<String>, opts: &crate::meta::resolve::IndicesOptions) -> EsResult<()> {
    let st = ctx.state();
    let named = !exprs.is_empty();
    let groups: Vec<Vec<String>> = match crate::remote::plan(ctx.cluster, &st, &exprs)? {
        None => vec![exprs],
        Some(plan) => {
            if p.os().is_some_and(|id| id.link.is_some()) && !plan.remote.is_empty() {
                let aliases: Vec<String> = plan.remote.iter().map(|(a, _)| format!("{a}:")).collect();
                return Err(denied(p, action, Some(&aliases)));
            }
            plan.local.into_iter().chain(plan.remote.into_iter().map(|(_, e)| e)).collect()
        }
    };
    if named && groups.is_empty() {
        return Ok(());
    }
    let mut names: Vec<String> = Vec::new();
    for exprs in groups {
        names.extend(group_names(ctx, &st, &exprs, opts)?);
    }
    // OpenSearch's 403 names no index (its audit entry does).
    if names.iter().all(|n| eff.allows_index(action, n)) { Ok(()) } else { Err(denied(p, action, Some(&names))) }
}

/// The indices one group of expressions reads ([`check_all`]); naming none (or only
/// exclusions), every index, as its wildcard resolves (dot-prefixed ones too).
/// OpenSearch's check of every index a request names, its wildcards expanded ([`check_all`]:
/// nothing narrowed, as the plugin's `do_not_fail_on_forbidden` is off), except that the private
/// Dashboards tenant indices of others ([`Effective::private_guard`]) a wildcard or an empty
/// expression reaches are skipped, as Elasticsearch narrows wildcards: the names to run on
/// instead, when any were skipped. A name given outright is checked as given.
fn os_check(ctx: &Ctx, p: &Principal, eff: &Effective, action: &str, exprs: Vec<String>, opts: &crate::meta::resolve::IndicesOptions) -> EsResult<Option<Vec<String>>> {
    let wildcard = |e: &str| e.contains('*') || e == "_all";
    let st = ctx.state();
    let Some(guard) = &eff.private_guard else { return check_all(ctx, p, eff, action, exprs, opts).map(|_| None) };
    if (!exprs.is_empty() && !exprs.iter().any(|e| wildcard(e))) || crate::remote::plan(ctx.cluster, &st, &exprs)?.is_some() {
        return check_all(ctx, p, eff, action, exprs, opts).map(|_| None);
    }
    let named: Vec<String> = exprs.iter().filter(|e| !e.starts_with('-') && !wildcard(e)).map(|e| authz_name(e, ctx.now_ms)).collect();
    let all = group_names(ctx, &st, &exprs, opts)?;
    let mut seen = std::collections::HashSet::new();
    let (mut skipped, mut gated) = (false, false);
    let mut kept: Vec<String> = Vec::with_capacity(all.len());
    for n in all {
        if named.contains(&n) {
            if seen.insert(n.clone()) {
                kept.push(n);
            }
        } else if guard.hides(&n) {
            skipped = true;
        } else if guard.gates(action, &n) {
            (skipped, gated) = (true, true);
        } else if seen.insert(n.clone()) {
            kept.push(n);
        }
    }
    // A wildcard that reaches nothing but a dashboards index the global tenant doesn't allow
    // is that index, refused as it is when named (the plugin intercepts such a request).
    if (gated && kept.is_empty()) || !kept.iter().all(|n| eff.allows_index(action, n)) {
        return Err(denied(p, action, Some(&kept)));
    }
    if !skipped {
        return Ok(None);
    }
    Ok(Some(if kept.is_empty() { vec!["-*".to_string()] } else { kept }))
}

fn group_names(ctx: &Ctx, st: &crate::meta::ClusterState, exprs: &[String], opts: &crate::meta::resolve::IndicesOptions) -> EsResult<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    if exprs.iter().all(|e| e.starts_with('-')) {
        let list: Vec<String> = std::iter::once("*".to_string()).chain(exprs.iter().cloned()).collect();
        names.extend(crate::meta::resolve::resolve(st, &list, opts, ctx.now_ms)?);
    }
    for e in exprs.iter().filter(|e| !e.starts_with('-')) {
        if e.contains('*') || e == "_all" {
            let mut list = vec![e.clone()];
            list.extend(exprs.iter().filter(|x| x.starts_with('-')).cloned());
            names.extend(crate::meta::resolve::resolve(st, &list, opts, ctx.now_ms)?);
        } else {
            names.push(authz_name(e, ctx.now_ms));
        }
    }
    Ok(names)
}

/// Wildcards (and no index at all) expand to the matching indices the principal may access;
/// names given explicitly must be authorized, unless `ignore_unavailable` drops the ones that
/// aren't (`IndexAbstractionResolver`). `-*` (no index) when nothing is left, as
/// Elasticsearch's resolver does.
/// An `_msearch` item on point in time `id`, authorized as `_search` authorizes one
/// ([`authorize_pit`]): its indices are the point in time's, never narrowed to the caller's.
pub fn authorize_search_pit(ctx: &Ctx, id: &str) -> EsResult<()> {
    const SEARCH: &str = "indices:data/read/search";
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser()) else { return Ok(()) };
    let eff = effective(&file_roles(ctx.cluster), &ctx.state(), p);
    authorize_pit(ctx, p, &eff, SEARCH, id).map(|_| ())
}

/// The point in time a search body names.
fn pit_of(ctx: &Ctx) -> Option<String> {
    ctx.body().ok().flatten()?.pointer(&["pit", "id"]).map(Value::to_es_string)
}

/// A search on point in time `id`: allowed when the caller may search every index it holds, on
/// every search (a role that lost an index loses it here too). One over linked clusters is
/// checked here for its local part; each remote part is authorized on its own cluster with the
/// caller's `remote_indices`. An id that names nothing of the caller's is the search's own 404.
fn authorize_pit(ctx: &Ctx, p: &Principal, eff: &Effective, action: &str, id: &str) -> EsResult<Option<String>> {
    let owner = crate::search::contexts::owner_of(ctx);
    let local = if crate::remote::contexts::is_ccs(id) {
        match ctx.cluster.ccs_contexts.local_pit(id, &owner) {
            Some(local) => local,
            None => return Ok(None),
        }
    } else {
        id.to_string()
    };
    let Some(mut names) = ctx.cluster.contexts.with(&local, &owner, None, |c| c.targets.iter().map(|t| t.idx.name.clone()).collect::<Vec<String>>()) else { return Ok(None) };
    names.sort();
    names.dedup();
    let denied_on: Vec<String> = names.into_iter().filter(|n| !eff.allows_index(action, n)).collect();
    if denied_on.is_empty() { Ok(None) } else { Err(denied(p, action, Some(&denied_on))) }
}

fn narrow(ctx: &Ctx, p: &Principal, eff: &Effective, action: &str) -> EsResult<Option<String>> {
    use crate::meta::resolve::IndicesOptions;
    let defaults = narrow_defaults(ctx.api.name());
    let opts = ctx.indices_options(defaults).unwrap_or(defaults);
    // `ignore_unavailable` as the API takes it (only EQL's default is lenient).
    let own = if ctx.api.name() == "eql.search" { IndicesOptions::LENIENT_EXPAND_OPEN } else { IndicesOptions::STRICT_EXPAND_OPEN };
    let ignore_unavailable = ctx.indices_options(own).map(|o| o.ignore_unavailable).unwrap_or(false);
    Ok(narrow_exprs(ctx, p, eff, action, crate::api::index_expressions(ctx), &opts, ignore_unavailable)?.map(|v| v.join(",")))
}

fn narrow_exprs(
    ctx: &Ctx,
    p: &Principal,
    eff: &Effective,
    action: &str,
    exprs: Vec<String>,
    opts: &crate::meta::resolve::IndicesOptions,
    ignore_unavailable: bool,
) -> EsResult<Option<Vec<String>>> {
    // ES|QL and SQL resolve the indices their queries name strictly (`IndexResolver`): the
    // reads they make for their client (`internal::as_caller`) skip missing indices, never
    // ones the client may not read.
    let ignore_unavailable = ignore_unavailable && crate::xpack::internal::caller().is_none();
    // Remote expressions stay as written, in their order (Elasticsearch's exclusions apply to
    // the remotes named before them): a linked remote's are authorized there, with the
    // principal's `remote_indices` privileges (`crate::remote::links`), and a loopback's where
    // the search plans it, on the state it plans with ([`authorize_loopback`]): a remote that
    // becomes a loopback after this check is still checked.
    if exprs.is_empty() {
        let st = ctx.state();
        return narrow_local(ctx, &st, p, eff, action, exprs, opts, ignore_unavailable);
    }
    let (local, remote): (Vec<String>, Vec<String>) = exprs.into_iter().partition(|e| matches!(crate::remote::read_expression(ctx.cluster.dialect, e), crate::remote::Expr::Local(_)));
    if local.is_empty() {
        return Ok(None);
    }
    let st = ctx.state();
    Ok(narrow_local(ctx, &st, p, eff, action, local, opts, ignore_unavailable)?.map(|mut v| {
        v.extend(remote);
        v
    }))
}

/// A loopback remote's expressions (`alias`'s group in [`crate::remote::plan`]), authorized
/// where the search plans them, on the state `st` it plans with: they read this cluster's own
/// indices, so as local names (never as the literal `alias:index` a pattern like `lo*` would
/// match), as `action` (the request's own). Elasticsearch's principals get them narrowed to
/// what they may read, as [`narrow`] narrows a request; OpenSearch's must be allowed every index they name ([`check_all`]), and a
/// linked cluster's user may name none (it would read past the link's ceiling).
pub fn authorize_loopback(ctx: &Ctx, st: &crate::meta::ClusterState, alias: &str, action: &str, exprs: Vec<String>, opts: &crate::meta::resolve::IndicesOptions) -> EsResult<Vec<String>> {
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser()) else { return Ok(exprs) };
    let eff = effective(&file_roles(ctx.cluster), st, p);
    if let Some(id) = p.os() {
        if id.link.is_some() {
            return Err(denied(p, action, Some(&[format!("{alias}:")])));
        }
        let names = group_names(ctx, st, &exprs, opts)?;
        return if names.iter().all(|n| eff.allows_index(action, n)) { Ok(exprs) } else { Err(denied(p, action, Some(&names))) };
    }
    let ignore_unavailable = opts.ignore_unavailable && crate::xpack::internal::caller().is_none();
    Ok(narrow_local(ctx, st, p, &eff, action, exprs.clone(), opts, ignore_unavailable)?.unwrap_or(exprs))
}

/// [`narrow_exprs`] on local expressions (a loopback's group, as local names), resolved on `st`.
#[allow(clippy::too_many_arguments)]
fn narrow_local(
    ctx: &Ctx,
    st: &crate::meta::ClusterState,
    p: &Principal,
    eff: &Effective,
    action: &str,
    mut exprs: Vec<String>,
    opts: &crate::meta::resolve::IndicesOptions,
    ignore_unavailable: bool,
) -> EsResult<Option<Vec<String>>> {
    let wildcard = |e: &str| e.contains('*') || e == "_all";
    if !exprs.is_empty() && !exprs.iter().any(|e| wildcard(e)) {
        // An exclusion only removes: it's never authorized (a name the caller can't read may be
        // excluded, as Elasticsearch allows).
        let mut names: Vec<String> = exprs.iter().filter(|e| !e.starts_with('-')).map(|e| authz_name(e, ctx.now_ms)).collect();
        names.sort();
        names.dedup();
        let denied_on: Vec<String> = names.into_iter().filter(|i| !eff.allows_index(action, i)).collect();
        if denied_on.is_empty() {
            return Ok(None);
        }
        if !ignore_unavailable {
            return Err(denied(p, action, Some(&denied_on)));
        }
    }
    if exprs.is_empty() {
        exprs.push("*".into());
    }
    let mut out: Vec<String> = Vec::new();
    let mut denied_on = Vec::new();
    for e in &exprs {
        if e.starts_with('-') {
            continue;
        }
        if wildcard(e) {
            let mut list = vec![e.clone()];
            list.extend(exprs.iter().filter(|x| x.starts_with('-')).cloned());
            for n in crate::meta::resolve::resolve(st, &list, opts, ctx.now_ms).unwrap_or_default() {
                if eff.allows_index(action, &n) && !out.contains(&n) {
                    out.push(n);
                }
            }
        } else if eff.allows_index(action, &authz_name(e, ctx.now_ms)) {
            out.push(e.clone());
        } else if !ignore_unavailable {
            denied_on.push(authz_name(e, ctx.now_ms));
        }
    }
    if !denied_on.is_empty() {
        return Err(denied(p, action, Some(&denied_on)));
    }
    Ok(Some(if out.is_empty() { vec!["-*".to_string()] } else { out }))
}

/// The name an index expression is authorized as, by every index check (the request's own
/// indices, its items, its lookups), through the one resolution they share
/// ([`crate::meta::resolve::authorization_name`]: date math resolved, `<…>::failures` included):
/// its `-` dropped, and a `::failures` selector kept as a suffix, which
/// [`Effective::allows_index`] authorizes with the failure store's own privileges. `Err`: text
/// that doesn't parse (a lookup fails on it).
pub fn try_authz_name(expr: &str, now_ms: i64) -> EsResult<String> {
    use crate::meta::resolve::{Selector, authorization_name};
    let expr = expr.strip_prefix('-').unwrap_or(expr);
    Ok(match authorization_name(expr, now_ms)? {
        (name, Selector::Failures) => format!("{name}::failures"),
        (name, Selector::Data) => name,
    })
}

/// [`try_authz_name`] for the request's own names: text that doesn't parse is checked as written,
/// and the request fails on it later, the same way, before it reads anything.
pub fn authz_name(expr: &str, now_ms: i64) -> String {
    try_authz_name(expr, now_ms).unwrap_or_else(|_| expr.strip_prefix('-').unwrap_or(expr).to_string())
}

/// What an alias change is authorized with: the caller's permissions, captured before the
/// cluster update, so the checks run inside it on the state the change applies to (wildcards and
/// existing aliases resolved there, never on an earlier state).
///
/// An alias action is authorized on what it resolved to (indices concrete or data streams, alias
/// names with their date math resolved), as Elasticsearch authorizes `_aliases`, `PUT _alias`
/// and the aliases of a create, resize or rollover: `indices:admin/aliases` on the indices and on
/// the alias names, so a body's `index` can't point an alias at an index the request's path never
/// named. Adding one is refused, as `IndicesAliasesRequestInterceptor` refuses it, when document
/// or field level security applies to one of the indices for the caller, or when the alias would
/// give more than the index it points at (`manage` on an index without `read` mustn't read it
/// through an alias that `read` reaches).
pub struct AliasAuth {
    who: Option<(Principal, Effective)>,
    dls: Option<dls::ReadSecurity>,
}

impl AliasAuth {
    const ACTION: &str = "indices:admin/aliases";

    pub fn of(ctx: &Ctx) -> AliasAuth {
        let who = ctx.principal.get().filter(|p| !p.is_superuser()).map(|p| (p.clone(), effective(&file_roles(ctx.cluster), &ctx.state(), p)));
        let dls = who.as_ref().and_then(|_| dls::ReadSecurity::of(ctx));
        AliasAuth { who, dls }
    }

    /// Whether the caller's alias changes are limited at all (not a superuser, not unsecured).
    pub fn limited(&self) -> bool {
        self.who.is_some()
    }

    /// Whether the caller may change aliases on `name` (an index, a data stream or an alias).
    pub fn allows(&self, name: &str) -> bool {
        self.who.as_ref().is_none_or(|(_, eff)| eff.allows_index(Self::ACTION, name))
    }

    /// `st`: the state the change applies to (which of `indices` are data streams).
    pub fn check(&self, st: &crate::meta::ClusterState, adding: bool, indices: &[String], aliases: &[String]) -> EsResult<()> {
        let Some((p, eff)) = &self.who else { return Ok(()) };
        let denied_on: Vec<String> = indices.iter().filter(|n| !eff.allows_index(Self::ACTION, n)).cloned().collect();
        if !denied_on.is_empty() {
            return Err(denied(p, Self::ACTION, Some(&denied_on)));
        }
        // An alias name is refused without naming it, as Elasticsearch refuses a create's.
        if aliases.iter().any(|a| !eff.allows_index(Self::ACTION, a)) {
            let by = privileges::granted_by(Self::ACTION, false).join(",");
            return Err(EsError::security(403, format!("action [{}] is unauthorized for {}, this action is granted by the index privileges [{by}]", Self::ACTION, who(p))));
        }
        if !adding || aliases.is_empty() {
            return Ok(());
        }
        if let Some(r) = &self.dls
            && indices.iter().any(|i| r.restricts("indices:data/read/search", i))
        {
            // `IndicesAliasesRequestInterceptor`: a bad request (400), not a denial.
            return Err(EsError::security(400, "Alias requests are not allowed for users who have field or document level security enabled on one of the indices"));
        }
        if indices.iter().any(|i| aliases.iter().any(|a| !eff.no_wider(a, i, st.metadata.data_streams.contains_key(i)))) {
            return Err(EsError::security(403, "Adding an alias is not allowed when the alias has more permissions than any of the indices"));
        }
        Ok(())
    }

    /// The aliases a request makes `index` with (a create, a resize, a rollover), as adding them.
    pub fn check_new(&self, st: &crate::meta::ClusterState, index: &str, aliases: &[String]) -> EsResult<()> {
        if aliases.is_empty() { Ok(()) } else { self.check(st, true, &[index.to_string()], aliases) }
    }

    /// Removing indices through `_aliases` (`remove_index`): `indices:admin/delete` on each.
    pub fn check_index_removal(&self, indices: &[String]) -> EsResult<()> {
        let Some((p, eff)) = &self.who else { return Ok(()) };
        const ACTION: &str = "indices:admin/delete";
        let denied_on: Vec<String> = indices.iter().filter(|n| !eff.allows_index(ACTION, n)).cloned().collect();
        if denied_on.is_empty() { Ok(()) } else { Err(denied(p, ACTION, Some(&denied_on))) }
    }
}

/// A resize (`_shrink`, `_split`, `_clone`) from `source` into `target`, as
/// `ResizeRequestInterceptor` checks it: no resize from a source under document or field level
/// security for the caller, nor into a target the caller holds more on than the source (the copy
/// would read what the source hides). The target itself needs no privilege, as on Elasticsearch
/// (an index no role names reads nothing); aliases the body gives it are [`AliasAuth`]'s.
pub fn check_resize(ctx: &Ctx, source: &str, target: &str) -> EsResult<()> {
    let Some(p) = ctx.principal.get().filter(|p| !p.is_superuser()) else { return Ok(()) };
    let st = ctx.state();
    let eff = effective(&file_roles(ctx.cluster), &st, p);
    if dls::ReadSecurity::of(ctx).is_some_and(|r| r.restricts("indices:data/read/search", source)) {
        return Err(EsError::security(403, "Resize requests are not allowed for users when field or document level security is enabled on the source index"));
    }
    if !eff.no_wider(target, source, st.metadata.data_streams.contains_key(source)) {
        return Err(EsError::security(403, "Resizing an index is not allowed when the target index has more permissions than the source index"));
    }
    Ok(())
}

/// The properties `set_security_user` records.
pub const INGEST_USER_PROPERTIES: &[&str] = &["username", "roles", "full_name", "email", "metadata", "api_key", "realm", "authentication_type"];

/// The writing user as `set_security_user` records it, limited to `properties`: absent values
/// (no roles, no full name, empty metadata) are left out; an API key's user is its owner, with
/// the owner's realm and the key's name, id and metadata.
pub fn ingest_user(cluster: &Cluster, p: &Principal, properties: &[String]) -> crate::json::Map {
    let st = cluster.state();
    let key = match &p.kind {
        AuthKind::ApiKey(a) => st.metadata.xpack.get(api_keys::KEYS, &a.id).cloned().map(|k| (a.clone(), k)),
        _ => None,
    };
    let mut out = crate::json::Map::new();
    for prop in properties {
        let v = match prop.as_str() {
            "username" => Some(Value::from(p.username.clone())),
            "roles" => (!p.roles.is_empty()).then(|| Value::Arr(p.roles.iter().map(Value::from).collect())),
            "full_name" => (!p.full_name.is_null()).then(|| p.full_name.clone()),
            "email" => (!p.email.is_null()).then(|| p.email.clone()),
            "metadata" => p.metadata.as_object().filter(|m| !m.is_empty()).map(|_| p.metadata.clone()),
            "api_key" => key.as_ref().map(|(a, k)| {
                let mut m = crate::json::Map::new();
                m.insert("name".into(), a.name.clone());
                m.insert("id".into(), Value::from(a.id.clone()));
                if let Some(md) = k.get("metadata").filter(|v| v.as_object().is_some_and(|m| !m.is_empty())) {
                    m.insert("metadata".into(), md.clone());
                }
                Value::Obj(crate::json::java_hash_map(m, 16))
            }),
            "realm" => Some(match &key {
                Some((_, k)) => obj! { "name" => k.get("realm").cloned().unwrap_or(Value::Null), "type" => k.get("realm_type").cloned().unwrap_or(Value::Null) },
                None => obj! { "name" => &*p.realm_name, "type" => p.realm_type },
            }),
            "authentication_type" => Some(Value::from(match p.kind {
                AuthKind::Realm | AuthKind::OpenSearch(_) => "REALM",
                AuthKind::ApiKey(_) => "API_KEY",
                AuthKind::Token | AuthKind::ServiceAccount { .. } => "TOKEN",
            })),
            _ => None,
        };
        if let Some(v) = v {
            out.insert(prop.clone(), v);
        }
    }
    out
}

/// Who a 403 names: the user and its roles, or the API key.
pub(crate) fn who(p: &Principal) -> String {
    match &p.kind {
        AuthKind::ApiKey(a) => format!("API key id [{}] of user [{}]", a.id, p.username),
        AuthKind::ServiceAccount { .. } => format!("service account [{}]", p.username),
        _ => {
            let mut roles = p.roles.clone();
            roles.sort();
            let run_as = p.authenticating.as_ref().map(|_| format!(" run as [{}]", p.username)).unwrap_or_default();
            let user = p.authenticating.as_ref().map_or(p.username.as_str(), |a| a.username.as_str());
            format!("user [{user}]{run_as} with effective roles [{}]", roles.join(","))
        }
    }
}

/// Whether the request's principal may run cluster action `action`, else Elasticsearch's 403.
pub fn check_cluster_action(ctx: &Ctx, action: &str) -> EsResult<()> {
    check_cluster_action_of(ctx.cluster, principal(ctx), action)
}

/// [`check_cluster_action`] for principal `p` (work a request hands on, such as an ES|QL query's
/// resource loading).
pub fn check_cluster_action_of(cluster: &crate::Cluster, p: &Principal, action: &str) -> EsResult<()> {
    if p.is_superuser() || effective(&file_roles(cluster), &cluster.state(), p).allows_cluster(action) {
        return Ok(());
    }
    Err(denied(p, action, None))
}

/// An index scope's names as a role grants them: as given, unless it excludes some
/// (`logs-*,-logs-secret`), which a role's names can't say. Then each wildcard becomes the names
/// it matches now, at the name level (indices, aliases, data streams and their aliases, as
/// Elasticsearch's index abstractions are), explicit names stay as written, and each exclusion
/// takes out what it matches of the names before it. An alias is never replaced by the indices
/// behind it: a grant on an alias reaches them only through it (its filter included).
fn scope_names(ctx: &Ctx, scope: &str) -> String {
    let exprs = crate::meta::resolve::split_expressions(scope);
    if !exprs.iter().any(|e| e.starts_with('-')) {
        return scope.to_string();
    }
    let st = ctx.state();
    let md = &st.metadata;
    let mut all: Vec<&str> = md.indices.keys().map(String::as_str).collect();
    all.extend(md.indices.values().flat_map(|i| i.aliases.keys().map(String::as_str)));
    all.extend(md.data_streams.keys().map(String::as_str));
    all.extend(md.data_stream_aliases.keys().map(String::as_str));
    all.sort_unstable();
    all.dedup();
    let mut names: Vec<String> = Vec::new();
    for e in &exprs {
        match e.strip_prefix('-') {
            Some(x) => names.retain(|n| !(n == x || (crate::meta::resolve::is_wildcard(x) && crate::xcontent::filter::glob_match(x, n)))),
            None if crate::meta::resolve::is_wildcard(e) => names.extend(all.iter().filter(|n| crate::xcontent::filter::glob_match(e, n) && !names.iter().any(|m| m == **n)).map(|n| n.to_string()).collect::<Vec<_>>()),
            None if !names.contains(e) => names.push(e.clone()),
            None => {}
        }
    }
    // Nothing left: a name nothing has, so the scope still reaches none.
    if names.is_empty() { "\u{0}".to_string() } else { names.join(",") }
}

/// Whether the request runs as roll's own index-scoped principal ([`Principal::owner_scoped`]).
pub fn is_index_scoped(ctx: &Ctx) -> bool {
    principal(ctx).is_index_scoped()
}

impl Principal {
    /// Whether it is roll's own index-scoped principal ([`Principal::owner_scoped`]).
    pub fn is_index_scoped(&self) -> bool {
        matches!(&self.kind, AuthKind::ApiKey(a) if a.id == INDEX_SCOPE_KEY)
    }
}

/// Refuses unless the request's principal may run `action` on index `index` (a name, as given).
pub fn check_index_action(ctx: &Ctx, action: &str, index: &str) -> EsResult<()> {
    if allows_indices(ctx, action, std::slice::from_ref(&index.to_string())) {
        return Ok(());
    }
    Err(denied(principal(ctx), action, Some(&[index.to_string()])))
}

/// Whether the request's principal may run `action` on every index of `indices` (names).
pub fn allows_indices(ctx: &Ctx, action: &str, indices: &[String]) -> bool {
    allows_indices_of(ctx.cluster, principal(ctx), action, indices)
}

/// [`allows_indices`] for principal `p`.
/// Whether the caller may act with `action` on each name asked about, its roles read once: how a
/// handler narrows a wildcard it expands itself (ES|QL views) to what the caller may use.
pub fn index_filter(ctx: &Ctx, action: &str) -> impl Fn(&str) -> bool + use<> {
    let p = principal(ctx);
    let eff = (!p.is_superuser()).then(|| effective(&file_roles(ctx.cluster), &ctx.state(), p));
    let action = action.to_string();
    move |name| eff.as_ref().is_none_or(|e| e.allows_index(&action, name))
}

pub fn allows_indices_of(cluster: &crate::Cluster, p: &Principal, action: &str, indices: &[String]) -> bool {
    if p.is_superuser() {
        return true;
    }
    let eff = effective(&file_roles(cluster), &cluster.state(), p);
    indices.iter().all(|i| eff.allows_index(action, i))
}

/// Elasticsearch's 403 for an action the principal's roles don't grant.
fn denied(p: &Principal, action: &str, indices: Option<&[String]>) -> EsError {
    audit::access_denied(p, action, indices);
    if let Some(id) = p.os() {
        return opensearch::denied(p, id, action);
    }
    // A linked remote cluster's request: Elasticsearch names the user it was sent for and the key.
    let (towards, who) = match &p.kind {
        AuthKind::ApiKey(a) if a.remote.is_some() => {
            (" towards remote cluster", format!("{} authenticated by API key id [{}] of user [{}]", a.remote.as_ref().map_or("", |r| r.who.as_str()), a.id, p.username))
        }
        _ => ("", who(p)),
    };
    let on = indices.map(|i| format!(" on indices [{}]", i.join(","))).unwrap_or_default();
    // The privileges that grant the action, by what the action is: an index action refused by
    // its name alone (a composite request's, a by-query's bulk and scroll) lists the index
    // privileges too, as Elasticsearch does.
    let by_cluster = if indices.is_none() { privileges::granted_by(action, true) } else { Vec::new() };
    let (kind, by) = if by_cluster.is_empty() { ("index", privileges::granted_by(action, false)) } else { ("cluster", by_cluster) };
    let grant = if by.is_empty() { String::new() } else { format!(", this action is granted by the {kind} privileges [{}]", by.join(",")) };
    EsError::security(403, format!("action [{action}]{towards} is unauthorized for {who}{on}{grant}"))
}

/// The indices a request names, for audit entries: [`request_indices`] for APIs that target
/// indices, none for the others.
pub(crate) fn request_index_names(ctx: &Ctx) -> Vec<String> {
    match privileges::action_of(ctx.api.name()).0 {
        Scope::Index if !target_expressions(ctx).is_empty() => request_indices(ctx),
        _ => Vec::new(),
    }
}

/// The indices a request targets: its `{index}` path part (resolved; names that don't exist
/// yet as given), `_index` of bulk/mget/msearch bodies, or every index when it names none.
fn request_indices(ctx: &Ctx) -> Vec<String> {
    let st = ctx.state();
    let mut exprs: Vec<String> = target_expressions(ctx);
    let api = ctx.api.name();
    if NAMED_APIS.contains(&api) {
        return exprs;
    }
    // A search application is authorized as an index of its name.
    if api == "search_application.search" {
        exprs.extend(ctx.path_param("name").map(str::to_string));
    }
    // Wildcards as the API expands them: its handler's defaults, then the request's parameters
    // (`expand_wildcards=all` reaches hidden indices). Naming none, the API acts on `_all` as its
    // handler expands it, dot-prefixed indices that aren't hidden included, as Elasticsearch
    // resolves it (and [`check_all`]): `PUT /_settings` reaches closed ones too.
    let opts = handler_expansion(ctx);
    if exprs.is_empty() {
        return crate::meta::resolve::resolve(&st, &["_all".to_string()], &opts, ctx.now_ms).unwrap_or_default();
    }
    let mut out = Vec::new();
    for e in exprs {
        if e.contains('*') || e == "_all" {
            match crate::meta::resolve::resolve(&st, std::slice::from_ref(&e), &opts, ctx.now_ms) {
                Ok(names) => out.extend(names),
                // Fails closed: a remote's expression (which never resolves here) is checked as
                // the name it is, never dropped from what's authorized. A local one that doesn't
                // resolve fails the request itself the same way.
                Err(_) if crate::remote::split_expression(e.trim_start_matches('-')).is_some() => out.push(e.trim_start_matches('-').to_string()),
                Err(_) => {}
            }
        } else {
            out.push(authz_name(&e, ctx.now_ms));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// How an index API that isn't narrowed expands its wildcards, as its handler does: the
/// indices it authorizes are every index the API then acts on. An API that expanded more than
/// this (closed or hidden indices) would act on indices nothing authorized: `_open` reaches
/// closed ones by default, `PUT _settings`, `PUT _mapping` and index deletes open and closed
/// ones, and ILM's index APIs every index whatever the request says. Only the expansion is the
/// handler's; resolution stays lenient (a strict handler fails on its own).
fn handler_expansion(ctx: &Ctx) -> crate::meta::resolve::IndicesOptions {
    use crate::meta::resolve::IndicesOptions;
    let lenient = IndicesOptions::LENIENT_EXPAND_OPEN;
    let defaults = match ctx.api.name() {
        // `/{index}/_settings/index.uuid?expand_wildcards=open,closed,hidden` (`ilm::resolve`).
        "ilm.remove_policy" | "ilm.retry" | "ilm.explain_lifecycle" => return IndicesOptions { expand_closed: true, expand_hidden: true, ..lenient },
        "indices.open" => IndicesOptions { expand_open: false, expand_closed: true, ..lenient },
        "indices.put_settings" | "indices.put_mapping" | "indices.delete" | "indices.shard_stores" | "indices.delete_alias" => IndicesOptions { expand_closed: true, ..lenient },
        _ => lenient,
    };
    ctx.indices_options(defaults).unwrap_or(defaults)
}

/// The expressions naming a request's targets: its `{index}`, the `{name}` of the data
/// stream APIs, or the `{alias}` (or data stream) a rollover rolls over.
fn target_expressions(ctx: &Ctx) -> Vec<String> {
    match ctx.api.name() {
        api if DATA_STREAM_APIS.contains(&api) => ctx.param("name").map(crate::meta::resolve::split_expressions).unwrap_or_default(),
        "indices.rollover" => ctx.path_param("alias").map(|a| vec![a.to_string()]).unwrap_or_default(),
        // An ES|QL view is named by itself, never resolved as an index.
        "esql.put_view" | "esql.put_dataset" => vec![ctx.path_param("name").unwrap_or_default().to_string()],
        api if NAMED_APIS.contains(&api) => crate::xpack::esql::split_view_names(ctx).into_iter().filter(|n| !n.is_empty()).collect(),
        "indices.resolve_index" => ctx.param("name").map(crate::meta::resolve::split_expressions).unwrap_or_default(),
        _ => crate::api::index_expressions(ctx),
    }
}

/// The ES|QL view and dataset APIs: their `{name}` list names views or datasets, authorized as
/// indices of those names ([`crate::xpack::esql::view_expressions`]).
const NAMED_APIS: &[&str] = &["esql.put_view", "esql.get_view", "esql.delete_view", "esql.put_dataset", "esql.get_dataset", "esql.delete_dataset"];

/// The cluster action Elasticsearch checks inside a dataset's put, for its data source
/// (`manage` grants it).
const AUTHORIZE_DATASOURCE: &str = "cluster:admin/esql/dataset/authorize_datasource";

/// Data stream APIs whose `{name}` is the data streams they act on.
const DATA_STREAM_APIS: &[&str] = &[
    "indices.create_data_stream",
    "indices.delete_data_stream",
    "indices.get_data_stream",
    "indices.data_streams_stats",
    "indices.migrate_to_data_stream",
    "indices.promote_data_stream",
    "indices.get_data_lifecycle",
    "indices.put_data_lifecycle",
    "indices.delete_data_lifecycle",
    "indices.get_data_stream_options",
    "indices.put_data_stream_options",
    "indices.delete_data_stream_options",
    "indices.get_data_stream_settings",
    "indices.put_data_stream_settings",
    "indices.get_data_stream_mappings",
    "indices.put_data_stream_mappings",
];

/// APIs whose bodies are queries (and runtime mappings), scanned by [`lookup_reads`]. Search
/// templates are checked once rendered ([`check_lookups`]), and so is each of `_rank_eval`'s
/// requests as it runs (its lookups fail the one request, as Elasticsearch's do).
const QUERY_APIS: &[&str] = &[
    "search", "msearch", "count", "delete_by_query", "update_by_query", "explain", "indices.validate_query", "async_search.submit", "field_caps",
    "knn_search", "open_point_in_time", "eql.search", "terms_enum", "termvectors", "mtermvectors", "reindex", "esql.query",
    "esql.async_query", "sql.query", "graph.explore", "search_mvt", "fleet.search", "fleet.msearch", "transform.preview_transform",
    "rollup.rollup_search",
];

/// NDJSON bodies: every line is a header or a query.
const NDJSON_QUERY_APIS: &[&str] = &["msearch", "fleet.msearch"];

/// The indices a request's queries read besides its targets, with the action each read is
/// authorized as (see [`lookup_walk`]). The body is read as the API reads it: any content type,
/// pretty-printed or not, `?source=`; NDJSON line by line.
fn lookup_reads(ctx: &Ctx) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    // Only bodies that hold queries: documents being written may hold any keys.
    if !QUERY_APIS.contains(&ctx.api.name()) {
        return out;
    }
    if NDJSON_QUERY_APIS.contains(&ctx.api.name()) {
        for line in ctx.body.split(|b| *b == b'\n') {
            if let Ok(Some(v)) = crate::json::parse(line) {
                lookup_walk(&v, None, &mut out);
            }
        }
    } else if let Ok(Some(v)) = ctx.body() {
        lookup_walk(&v, None, &mut out);
    }
    out
}

/// Finds the reads of other indices in a query body: `indices:data/read/get` for a terms
/// lookup's document (`index` with `id` and `path`, or OpenSearch's `query`), an
/// `indexed_shape` (index `shapes` unless named), `percolate`'s stored document and
/// `more_like_this`'s `like` / `unlike` documents; `indices:data/read/search` for a `lookup`
/// runtime field's `target_index`. Documents (`document`, `documents`) and script `params` are
/// data, not queries, and aren't searched.
fn lookup_walk(v: &Value, parent: Option<&str>, out: &mut Vec<(&'static str, String)>) {
    const GET: &str = "indices:data/read/get";
    const SEARCH: &str = "indices:data/read/search";
    match v {
        Value::Obj(m) => {
            // A name as the readers take it: any scalar (`"index": 123` is the index `123`).
            let s = |k: &str| m.get(k).filter(|v| !matches!(v, Value::Obj(_) | Value::Arr(_) | Value::Null)).map(Value::to_es_string);
            if parent == Some("indexed_shape") {
                out.push((GET, s("index").unwrap_or_else(|| "shapes".to_string())));
            } else if let Some(i) = s("index") {
                let lookup = m.contains_key("path") && (m.contains_key("id") || m.contains_key("query"));
                if lookup || parent == Some("percolate") {
                    out.push((GET, i));
                }
            }
            if matches!(parent, Some("like" | "unlike")) && let Some(i) = s("_index") {
                out.push((crate::search::LOOKUP_TERM_VECTORS, i));
            }
            if s("type").as_deref() == Some("lookup") && let Some(i) = s("target_index") {
                out.push((SEARCH, i));
            }
            for (k, c) in m {
                if !matches!(k.as_str(), "document" | "documents" | "params") {
                    lookup_walk(c, Some(k.as_str()), out);
                }
            }
        }
        // `like: [{...}, "text"]`: the array's documents keep their parent's key.
        Value::Arr(a) => a.iter().for_each(|c| lookup_walk(c, parent, out)),
        _ => {}
    }
}

// --- hashing ---------------------------------------------------------------------------------

const PBKDF2_ROUNDS: u32 = 10_000;

/// Hashes a password (`{PBKDF2}rounds$salt$hash`, base64).
pub fn hash_password(password: &str) -> String {
    use base64::Engine;
    let salt: [u8; 32] = roll_crypto::random_array();
    let mut out = [0u8; 32];
    roll_crypto::kdf::pbkdf2(roll_crypto::kdf::Prf::Sha512, password.as_bytes(), &salt, PBKDF2_ROUNDS, &mut out);
    let b64 = base64::engine::general_purpose::STANDARD;
    format!("{{PBKDF2}}{PBKDF2_ROUNDS}${}${}", b64.encode(salt), b64.encode(out))
}

/// Checks a password against [`hash_password`]'s output, in constant time.
pub fn verify_password(password: &str, stored: &str) -> bool {
    use base64::Engine;
    // `{PBKDF2_STRETCH}`: PBKDF2 over the hex SHA-512 of the password (Elasticsearch's
    // `Hasher.PBKDF2_STRETCH`, the format `elasticsearch-service-tokens` writes).
    if let Some(rest) = stored.strip_prefix("{PBKDF2_STRETCH}") {
        let stretched: String = roll_crypto::sha2::Sha512::digest(password.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        return verify_password(&stretched, &format!("{{PBKDF2}}{rest}"));
    }
    let Some(rest) = stored.strip_prefix("{PBKDF2}") else { return false };
    let mut parts = rest.split('$');
    let (Some(rounds), Some(salt), Some(hash)) = (parts.next(), parts.next(), parts.next()) else { return false };
    let b64 = base64::engine::general_purpose::STANDARD;
    let (Ok(rounds), Ok(salt), Ok(hash)) = (rounds.parse::<u32>(), b64.decode(salt), b64.decode(hash)) else { return false };
    if rounds == 0 || rounds > 1_000_000 || hash.len() > 64 {
        return false;
    }
    let mut out = vec![0u8; hash.len()];
    roll_crypto::kdf::pbkdf2(roll_crypto::kdf::Prf::Sha512, password.as_bytes(), &salt, rounds, &mut out);
    ct_eq(&out, &hash)
}

/// Salted SHA-256 for high-entropy secrets (API keys, tokens): `{ssha256}salt$hash`.
pub fn hash_secret(secret: &str) -> String {
    use base64::Engine;
    let salt: [u8; 16] = roll_crypto::random_array();
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut h = Sha256::new();
    h.update(salt);
    h.update(secret.as_bytes());
    format!("{{ssha256}}{}${}", b64.encode(salt), b64.encode(h.finalize()))
}

pub fn verify_secret(secret: &str, stored: &str) -> bool {
    use base64::Engine;
    let Some((salt, hash)) = stored.strip_prefix("{ssha256}").and_then(|r| r.split_once('$')) else { return false };
    let b64 = base64::engine::general_purpose::STANDARD;
    let (Ok(salt), Ok(hash)) = (b64.decode(salt), b64.decode(hash)) else { return false };
    let mut h = Sha256::new();
    h.update(&salt);
    h.update(secret.as_bytes());
    ct_eq(&h.finalize(), &hash)
}

/// Constant-time equality (no early exit on the first difference).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut d = 0u8;
    for (x, y) in a.iter().zip(b) {
        d |= x ^ y;
    }
    d == 0
}

/// SHA-256 of the parts (cache keys, token lookup keys).
pub fn digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finalize().into()
}

/// Standard base64, padded or not (Java's decoder accepts both).
pub fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
    STANDARD.decode(s).or_else(|_| STANDARD_NO_PAD.decode(s)).map_err(|e| e.to_string())
}

/// Random URL-safe base64 (no padding) of `n` bytes.
pub fn random_b64url(n: usize) -> String {
    use base64::Engine;
    let mut bytes = vec![0u8; n];
    roll_crypto::random(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hashes_verify() {
        let h = hash_password("s3krit-password");
        assert!(h.starts_with("{PBKDF2}10000$"));
        assert!(verify_password("s3krit-password", &h));
        assert!(!verify_password("s3krit-passwore", &h));
        assert!(!verify_password("x", "garbage"));
        let s = hash_secret("abc");
        assert!(verify_secret("abc", &s));
        assert!(!verify_secret("abd", &s));
        assert_ne!(hash_secret("abc"), s);
    }

    #[test]
    fn owner_renders_like_elastic() {
        let v = Principal::owner().to_value();
        assert_eq!(
            v.to_json(),
            r#"{"username":"elastic","roles":["superuser"],"full_name":null,"email":null,"metadata":{"_reserved":true},"enabled":true,"authentication_realm":{"name":"reserved","type":"reserved"},"lookup_realm":{"name":"reserved","type":"reserved"},"authentication_type":"realm"}"#
        );
    }

    #[test]
    fn denied_messages() {
        let mut p = Principal::owner();
        p.username = "u".into();
        p.roles = vec!["b".into(), "a".into()];
        assert_eq!(
            denied(&p, "cluster:monitor/health", None).reason(),
            "action [cluster:monitor/health] is unauthorized for user [u] with effective roles [a,b], this action is granted by the cluster privileges [monitor,manage,all]"
        );
        assert_eq!(
            denied(&p, "indices:data/read/search", Some(&["i".to_string()])).reason(),
            "action [indices:data/read/search] is unauthorized for user [u] with effective roles [a,b] on indices [i], this action is granted by the index privileges [read,all]"
        );
        // An index action refused by its name alone: the index privileges that grant it.
        assert_eq!(
            denied(&p, "indices:data/write/bulk", None).reason(),
            "action [indices:data/write/bulk] is unauthorized for user [u] with effective roles [a,b], this action is granted by the index privileges [create_doc,create,delete,index,write,all]"
        );
        assert_eq!(denied(&p, "indices:data/read/scroll", None).reason(), "action [indices:data/read/scroll] is unauthorized for user [u] with effective roles [a,b], this action is granted by the index privileges [read,all]");
    }

    #[test]
    fn stretched_pbkdf2_hashes_verify() {
        // Written by Elasticsearch 9.5.5's `elasticsearch-service-tokens create` for a throwaway
        // token (its secret, then the line's hash).
        let hash = "{PBKDF2_STRETCH}10000$pYweGDxXLFcgVUhzYP0n9rGPq5egVtLKX/fmaJSVizA=$EZRawrdH5+cv0zjyNSVWzsE+XrQa2bzeW2Pp7G5Wl0k=";
        assert!(verify_password("weWE6egxQm6d0os3l6Ce6A", hash));
        assert!(!verify_password("weWE6egxQm6d0os3l6Ce6B", hash));
    }

}
