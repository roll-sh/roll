//! Remote clusters that are other roll search clusters: Elasticsearch 9's API key based remote
//! cluster security between two clusters of one owner (docs/search/README.md, "Cross-cluster
//! search").
//!
//! A remote whose seeds or proxy address name a roll search cluster ([`Links::target`]: its
//! name, or its endpoint under the node's domain) is a **link**. Only a cluster of the same
//! owner may be named ([`Links::may_link`]): `PUT _cluster/settings` refuses any other name,
//! a missing one alike, and every request checks again, since names are global and a deleted
//! cluster's name can be taken. The remote's credentials (`cluster.remote.<alias>.credentials`,
//! a `cross_cluster` API key of the remote) are a secure setting roll's control plane keeps
//! sealed and never returns.
//!
//! A link's requests run on the remote cluster's owner node through roll's own in-process call
//! or signed fleet forward ([`Links::send`]), never over the public endpoint, so IP allowlists
//! don't apply to them. Each carries the key and the local user's `remote_indices` privileges
//! for the alias ([`REMOTE_ACCESS_HEADER`]); the remote authorizes with the key's access
//! intersected with them, as Elasticsearch's remote cluster does.
//!
//! Searches run with `ccs_minimize_roundtrips` semantics: each remote runs its part as one
//! search and the local cluster merges the answers ([`search`]).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;

use super::{Remote, split_expression};
use crate::error::{EsError, EsResult};
use crate::json::{Map, Number, Value};
use crate::meta::settings::Settings;
use crate::obj;
use crate::rest::{Ctx, EsRequest, EsResponse};
use crate::search::{SearchOutcome, SearchRequest};
use crate::search_source::{Sort, SortOrder};
use crate::xcontent::filter::glob_match;

/// The header a link's request carries to the remote cluster: who asks (`cluster`) and the
/// role descriptor sets of the local user's `remote_indices` privileges for the alias
/// (`roles`, each a `{name: descriptor}` map; the remote intersects them with the
/// `cross_cluster` key's access). Only roll's own callers can set it: the node drops it from
/// every request that didn't come from roll itself.
pub const REMOTE_ACCESS_HEADER: &str = "x-roll-remote-access";

/// The most of [`REMOTE_ACCESS_HEADER`] a remote reads.
pub const MAX_REMOTE_ACCESS: usize = 64 << 10;

/// The most failed shards one remote's answer stands for in a merged search.
const MAX_REMOTE_SHARD_FAILURES: i64 = 10_000;

/// The header asking a linked cluster's search for its aggregations partially reduced
/// ([`search_aggs::wire`]), for the coordinating cluster's final reduce. Honored only on a
/// link's own request ([`is_link_call`]): a client can't ask for internal state.
pub const PARTIAL_AGGS_HEADER: &str = "x-roll-partial-aggs";

/// The answer field that carries them (base64).
pub const PARTIAL_AGGS_FIELD: &str = "__roll_partial_aggs";

/// The header turning a link's `_search/scroll` into a keep-alive call: this cluster's part of a
/// scroll over linked clusters is kept alive, nothing is fetched (`remote::contexts`). Honored
/// only on a link's own request ([`is_link_call`]).
pub const SCROLL_KEEP_ALIVE_HEADER: &str = "x-roll-scroll-keep-alive";

/// Whether the request is a linked remote cluster's (a `cross_cluster` key with the remote
/// access header, which only roll's own calls carry).
pub fn is_link_call(ctx: &Ctx) -> bool {
    match &crate::xpack::security::principal(ctx).kind {
        crate::xpack::security::AuthKind::ApiKey(a) => a.remote.is_some(),
        crate::xpack::security::AuthKind::OpenSearch(id) => id.link.is_some(),
        _ => false,
    }
}

/// Whether a link's search asks for its aggregations partially reduced.
pub fn wants_partial(ctx: &Ctx) -> bool {
    ctx.request.header(PARTIAL_AGGS_HEADER).is_some() && is_link_call(ctx)
}

/// Adds a link search's partially reduced aggregations to its answer.
pub fn attach_partial(v: &mut Value, aggs: &search_aggs::Aggs) -> EsResult<()> {
    use base64::Engine as _;
    let bytes = search_aggs::wire::encode(aggs).map_err(crate::search::aggs::agg_error)?;
    if let Value::Obj(m) = v {
        m.insert(PARTIAL_AGGS_FIELD.into(), Value::Str(base64::engine::general_purpose::STANDARD.encode(bytes)));
    }
    Ok(())
}

/// How many times its encoded size a remote's aggregation state is held on the request breaker
/// before it's decoded (postcard is compact; the decoded tree's vectors and strings aren't).
const DECODED_PER_ENCODED_BYTE: u64 = 16;

/// A remote's partially reduced aggregations from its answer, held on the request breaker
/// (`held`) before decoding: the outer error is the breaker's, which fails the search; the inner
/// one says they're missing or unreadable (a node of another roll release, nesting past
/// `search_aggs::wire::MAX_NESTING`), which fails the remote's part.
fn partial_of(alias: &str, v: &Value, held: &mut crate::breaker::Reservation) -> EsResult<Result<search_aggs::Aggs, EsError>> {
    use base64::Engine as _;
    let bad = |why: String| EsError::illegal_state(format!("remote cluster [{alias}] answered no aggregations roll can merge: {why}"));
    let Some(encoded) = v.get(PARTIAL_AGGS_FIELD).and_then(Value::as_str) else { return Ok(Err(bad("they're missing".into()))) };
    let reserved = encoded.len() as u64 * DECODED_PER_ENCODED_BYTE;
    held.add(reserved, "<remote_cluster_response>")?;
    let bytes = match base64::engine::general_purpose::STANDARD.decode(encoded) {
        Ok(b) => b,
        Err(e) => return Ok(Err(bad(e.to_string()))),
    };
    let mut aggs = match search_aggs::wire::decode(&bytes, Some(crate::search::aggs::date_factory())) {
        Ok(a) => a,
        Err(e) => return Ok(Err(bad(e.reason))),
    };
    // A tree bigger than estimated holds the rest too.
    let size = aggs.ram_bytes() as u64;
    if size > reserved {
        held.add(size - reserved, "<remote_cluster_response>")?;
    }
    // Its top hits name their indices `alias:index`, as its search hits do.
    let _ = aggs.visit_top_hits_mut(&mut |t: &mut search_aggs::internal::TopHits| -> Result<(), ()> {
        for h in t.hits.iter_mut() {
            if let search_aggs::Json::Obj(fields) = &mut h.json
                && let Some((_, search_aggs::Json::Str(i))) = fields.iter_mut().find(|(k, _)| k == "_index")
                && !i.contains(':')
            {
                *i = format!("{alias}:{i}");
            }
        }
        Ok(())
    });
    Ok(Ok(aggs))
}

/// How long a request waits for a linked remote cluster by default (a sleeping one wakes for
/// it): Elasticsearch's `cluster.remote.initial_connect_timeout`.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(30);

/// What a node gives its clusters to reach linked remotes (roll search's control plane).
#[async_trait]
pub trait Links: Send + Sync {
    /// The roll search cluster `address` (a seed or proxy address) names, when it names one:
    /// a cluster name, or the cluster's endpoint under the node's domain. `None`: a transport
    /// address, which roll can't connect to.
    fn target(&self, address: &str) -> Option<String>;
    /// Whether cluster `local` may name cluster `target` as a remote: both are one person's,
    /// or both the operator's. `false` for a cluster that doesn't exist alike.
    async fn may_link(&self, local: &str, target: &str) -> bool;
    /// Whether `local` holds credentials for its remote `alias`.
    async fn has_credentials(&self, local: &str, alias: &str) -> bool;
    /// Sends `req` to `target` as `local`'s remote `alias`, authenticated with that remote's
    /// credentials, on the target's owner. An error means the remote can't be reached (no
    /// credentials, the target gone or no longer `local`'s owner's); any answer the remote
    /// gives is `Ok`.
    async fn send(&self, local: &str, alias: &str, target: &str, req: EsRequest) -> Result<EsResponse, EsError>;
    /// Whether `local` may read, now, the index `index_uuid` of the cluster with identity
    /// `leader` that it follows through its remote `alias` (cross-cluster replication): the
    /// link still holds and still points at that very cluster, and the leader's grant stands
    /// and hasn't expired. The answer names the leader's current name: objects are keyed by
    /// name, and a name can be freed and taken again. Without a control plane nothing is
    /// granted.
    async fn follow_check(&self, _local: &str, _alias: &str, _leader: &str, _index_uuid: &str) -> FollowCheck {
        FollowCheck::Denied("this node keeps no cross-cluster replication grants".into())
    }
}

/// What [`Links::follow_check`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowCheck {
    /// Granted: the leader cluster's current name.
    Granted { leader: String },
    /// The leader cluster is gone (deleted).
    Gone,
    /// Not (or no longer) allowed, and why: the link is gone or points elsewhere, the grant
    /// was revoked or expired.
    Denied(String),
    /// It couldn't be told (the catalog can't be reached): the follower reads nothing now and
    /// asks again.
    Unknown(String),
}

impl std::fmt::Debug for dyn Links {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Links")
    }
}

impl Remote {
    /// The roll cluster this remote links to, when its address names one.
    pub fn link(&self, links: &dyn Links) -> Option<String> {
        if self.proxy { self.proxy_address.as_deref().and_then(|a| links.target(a)) } else { self.seeds.iter().find_map(|s| links.target(s)) }
    }
}

/// The alias the linking cluster reaches this one by, on a linked cluster's request: what its
/// remote-access header says (the authenticated channel only; `None` for any other request,
/// for a linking cluster that names none, and for a name that could not be an alias). It
/// decides how the request's own `_index` reads on this cluster's shards, nothing else.
pub fn reached_as(ctx: &Ctx) -> Option<std::sync::Arc<str>> {
    let access = ctx.request.header(REMOTE_ACCESS_HEADER).filter(|a| a.len() <= MAX_REMOTE_ACCESS)?;
    let access = crate::json::parse(access.as_bytes()).ok().flatten()?;
    let alias = access.get("alias").and_then(Value::as_str)?;
    let plain = !alias.is_empty() && alias.len() <= 255 && alias.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    plain.then(|| std::sync::Arc::from(alias))
}

/// Whether remote `r` is a link of `cluster` (its address names a roll search cluster).
pub fn is_link(cluster: &crate::cluster::Cluster, r: &Remote) -> bool {
    cluster.config.links.as_deref().is_some_and(|l| r.link(l).is_some())
}

/// Whether expression `e` names only linked remote clusters (`alias:index` whose alias pattern
/// matches at least one remote, every one of them a link): such an expression is authorized on
/// the remotes. One that also matches a remote that isn't a link (a loopback reads this
/// cluster's own indices) stays the local authorization's, whole: [`split`] never searches part
/// of an expression the local check skipped.
pub fn names_link(ctx: &Ctx, e: &str) -> bool {
    split_expression(e).is_some_and(|(pattern, _)| link_pattern(ctx, pattern))
}

/// Whether the cluster alias `pattern` matches configured remotes that are all links (and at
/// least one): what [`names_link`] asks of an expression, and the gate of an exclusion's
/// (`-far:secret`, whose alias a plain split reads as `-far`).
pub fn link_pattern(ctx: &Ctx, pattern: &str) -> bool {
    let Some(links) = ctx.cluster.config.links.as_deref() else { return false };
    let configured = crate::remote::remotes_in(ctx.cluster.dialect, &ctx.state());
    let mut matched = configured.iter().filter(|r| glob_match(pattern, &r.alias)).peekable();
    matched.peek().is_some() && matched.all(|r| r.link(links).is_some())
}

/// How the cluster names itself to [`Links`]: its catalog id when roll gave it one (a stale
/// instance of a deleted cluster whose name was taken again then reaches nothing), else its name.
pub fn local_ref(cluster: &crate::cluster::Cluster) -> &str {
    cluster.config.catalog_id.as_deref().unwrap_or(&cluster.name)
}

/// How long a request waits for a linked remote (`cluster.remote.initial_connect_timeout`).
pub fn wait(cluster: &crate::cluster::Cluster) -> Duration {
    cluster
        .config
        .node_setting("cluster.remote.initial_connect_timeout")
        .and_then(|v| crate::units::TimeValue::parse(v, "cluster.remote.initial_connect_timeout").ok())
        .map(|t| t.as_millis())
        .filter(|ms| *ms > 0)
        .map_or(DEFAULT_WAIT, |ms| Duration::from_millis(ms as u64))
}

/// `PUT _cluster/settings`: a remote's seeds and proxy address may name a roll search cluster
/// only when it is one the cluster may link to. A missing cluster and another owner's answer
/// the same, so the answer tells nothing a 404 wouldn't.
pub async fn check_settings(cluster: &crate::cluster::Cluster, updates: &[&Settings]) -> EsResult<()> {
    let Some(links) = cluster.config.links.clone() else { return Ok(()) };
    for s in updates {
        for (k, _) in s.iter() {
            let Some(rest) = k.strip_prefix("cluster.remote.") else { continue };
            let (alias, addresses) = if let Some(a) = rest.strip_suffix(".seeds") {
                (a, s.get_list(k).unwrap_or_default())
            } else if let Some(a) = rest.strip_suffix(".proxy_address") {
                (a, s.get(k).map(|v| vec![v.to_string()]).unwrap_or_default())
            } else {
                continue;
            };
            for address in addresses {
                let Some(target) = links.target(&address) else { continue };
                if target == cluster.name || !links.may_link(local_ref(cluster), &target).await {
                    return Err(refused(alias, &target));
                }
            }
        }
    }
    Ok(())
}

/// The answer for a remote naming a cluster this one may not link to.
pub fn refused(alias: &str, target: &str) -> EsError {
    EsError::illegal_argument(format!(
        "remote cluster [{alias}]: no search cluster [{target}] to link to (a remote cluster must be another cluster of this cluster's owner)"
    ))
}

/// The role descriptors of the request's principal's `remote_indices` privileges for remote
/// `alias`, as sets the remote intersects (an API key's own and its owner's are two sets):
/// [`REMOTE_ACCESS_HEADER`]'s `roles`.
pub fn remote_roles(ctx: &Ctx, alias: &str) -> Vec<Value> {
    use crate::xpack::security::{self, privileges::Permission};
    let p = security::principal(ctx);
    if p.is_superuser() {
        // `ReservedRolesStore`'s superuser: every remote index, restricted ones read-only, and
        // its `remote_cluster` privileges.
        return vec![obj! { "superuser" => obj! { "cluster" => crate::arr!["monitor_enrich", "monitor_stats"], "indices" => Value::Arr(vec![
            obj! { "names" => crate::arr!["*"], "privileges" => crate::arr!["all"], "allow_restricted_indices" => false },
            obj! { "names" => crate::arr!["*"], "privileges" => crate::arr!["monitor", "read", "read_cross_cluster", "view_index_metadata"], "allow_restricted_indices" => true },
        ]) } }];
    }
    let eff = security::effective(&security::file_roles(ctx.cluster), &ctx.state(), p);
    let names_alias = |e: &Value| {
        let clusters: Vec<String> = match e.get("clusters") {
            Some(Value::Arr(a)) => a.iter().map(Value::to_es_string).collect(),
            Some(Value::Str(s)) => vec![s.clone()],
            _ => Vec::new(),
        };
        clusters.iter().any(|c| glob_match(c, alias))
    };
    let set = |perms: &[Permission]| -> Value {
        let mut m = Map::new();
        for (i, perm) in perms.iter().enumerate() {
            // `remote_cluster` privileges naming the alias are the remote's cluster privileges
            // (`monitor_enrich` for ES|QL's ENRICH, `monitor_stats`).
            let cluster: Vec<Value> = perm.remote_cluster.iter().filter(|e| names_alias(e)).flat_map(|e| e.get("privileges").and_then(Value::as_array).cloned().unwrap_or_default()).map(|p| Value::Str(p.to_es_string().to_ascii_lowercase())).collect();
            let indices: Vec<Value> = perm
                .remote_indices
                .iter()
                .filter(|e| names_alias(e))
                .map(|e| {
                    let mut e = e.clone();
                    if let Some(m) = e.as_object_mut() {
                        m.shift_remove("clusters");
                    }
                    e
                })
                .collect();
            m.insert(format!("r{i}"), obj! { "cluster" => Value::Arr(cluster), "indices" => Value::Arr(indices) });
        }
        Value::Obj(m)
    };
    let mut sets = vec![set(&eff.own)];
    sets.extend(eff.limited_by.iter().map(|l| set(l)));
    sets.extend(eff.also.iter().map(|l| set(l)));
    sets
}

/// The request to send remote `alias` for `method uri`: as the local principal (its
/// [`remote_roles`]), with the client's `X-Opaque-Id` and trace headers.
pub fn request(ctx: &Ctx, alias: &str, method: &str, uri: &str, body: Option<Value>) -> EsRequest {
    let mut req = match body {
        Some(b) => EsRequest::json(method, uri, b.to_json().into_bytes()),
        None => EsRequest::new(method, uri),
    };
    let p = crate::xpack::security::principal(ctx);
    let who = match &p.kind {
        crate::xpack::security::AuthKind::ApiKey(a) => format!("API key id [{}] of user [{}]", a.id, p.username),
        _ => {
            let mut roles = p.roles.clone();
            roles.sort();
            format!("user [{}] with assigned roles [{}]", p.username, roles.join(","))
        }
    };
    let owner = crate::search::contexts::owner_of(ctx);
    // (`alias`: what this cluster calls the remote, for the remote's reading of `_index`.)
    let mut access = obj! { "cluster" => ctx.cluster.name.clone(), "who" => who, "owner" => owner, "alias" => alias };
    if let Some(m) = access.as_object_mut() {
        match ctx.cluster.dialect {
            // The user, as OpenSearch's coordinating cluster sends it: the remote maps it.
            crate::cluster::Dialect::OpenSearch => m.insert("os".into(), crate::xpack::security::opensearch::link_identity(&ctx.state(), &crate::xpack::security::opensearch::principal(ctx))),
            crate::cluster::Dialect::Elasticsearch => m.insert("roles".into(), Value::Arr(remote_roles(ctx, alias))),
        };
    }
    req.headers.push((REMOTE_ACCESS_HEADER.into(), access.to_json()));
    for h in ["x-opaque-id", "traceparent"] {
        if let Some(v) = ctx.request.header(h) {
            req.headers.push((h.into(), v.to_string()));
        }
    }
    req
}

/// Percent-encodes index expressions for a path segment (`,` stays the list separator).
pub fn path_segment(exprs: &[String]) -> String {
    let mut out = String::new();
    for (i, e) in exprs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        for b in e.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' | b'~' => out.push(b as char),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
    }
    if out.is_empty() { "_all".into() } else { out }
}

fn encode_query(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' | b'~' | b',' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A request roll itself sends remote `alias` (no client behind it: a follower index asking its
/// leader's owner to say what it adopted). It carries every remote index privilege, so what it
/// may do is exactly what the link's key may: the key is the ceiling, as for a superuser's
/// request.
pub fn system_request(cluster: &crate::cluster::Cluster, method: &str, uri: &str) -> EsRequest {
    let mut req = EsRequest::new(method, uri);
    let roles = obj! { "roll" => obj! { "cluster" => crate::arr!["monitor_enrich", "monitor_stats"], "indices" => Value::Arr(vec![
        obj! { "names" => crate::arr!["*"], "privileges" => crate::arr!["all"], "allow_restricted_indices" => false },
    ]) } };
    let access = obj! { "cluster" => cluster.name.clone(), "who" => "roll (cross-cluster replication)", "owner" => Value::Null, "roles" => Value::Arr(vec![roles]) };
    req.headers.push((REMOTE_ACCESS_HEADER.into(), access.to_json()));
    req
}

/// The client's query string without `drop`'s parameters (`?…`, or empty).
pub fn query_string(ctx: &Ctx, drop: &[&str], add: &[(&str, &str)]) -> String {
    let mut parts: Vec<String> = ctx.query_pairs().iter().filter(|(k, _)| !drop.contains(&k.as_str())).map(|(k, v)| format!("{}={}", encode_query(k), encode_query(v))).collect();
    parts.extend(add.iter().map(|(k, v)| format!("{k}={}", encode_query(v))));
    if parts.is_empty() { String::new() } else { format!("?{}", parts.join("&")) }
}

/// An error a remote answered, as it rendered it.
pub fn error_of(status: u16, body: &Value) -> EsError {
    fn parse(status: u16, e: &Value) -> EsError {
        let kind = e.get("type").map(Value::to_es_string).unwrap_or_else(|| "exception".into());
        let mut out = match e.get("reason") {
            Some(Value::Null) | None => EsError::new(status, kind, "").with_null_reason(),
            Some(r) => EsError::new(status, kind, r.to_es_string()),
        };
        if let Some(m) = e.as_object() {
            for (k, v) in m {
                match k.as_str() {
                    "type" | "reason" | "root_cause" | "caused_by" | "suppressed" | "stack_trace" | "header" => {}
                    _ => out = out.with_meta(k.clone(), v.clone()),
                }
            }
        }
        if let Some(c) = e.get("caused_by") {
            out = out.caused_by(parse(status, c));
        }
        if let Some(Value::Arr(roots)) = e.get("root_cause") {
            out = out.with_root_causes(roots.iter().map(|r| parse(status, r)).collect());
        }
        out
    }
    match body.get("error") {
        Some(e @ Value::Obj(_)) => parse(status, e),
        Some(Value::Str(s)) => EsError::new(status, "exception", s.clone()),
        _ => EsError::new(status, "exception", format!("remote cluster answered {status}")),
    }
}

/// The remote leg of one request: the remote's answer, or why it couldn't be reached.
pub enum Answer {
    Ok(Value),
    /// The remote answered with an error.
    Failed(EsError),
    /// The remote couldn't be reached (gone, no credentials, timed out).
    Unavailable(EsError),
}

/// Sends `req` to linked remote `r` (`target`) and waits at most `wait` for its answer: run on
/// a task of its own, so legs to several remotes and the local part run at once.
pub fn spawn(links: Arc<dyn Links>, local: String, r: &Remote, target: String, req: EsRequest, wait: Duration) -> tokio::task::JoinHandle<Answer> {
    let alias = r.alias.clone();
    tokio::spawn(async move {
        match tokio::time::timeout(wait, links.send(&local, &alias, &target, req)).await {
            Err(_) => Answer::Unavailable(EsError::new(500, "connect_transport_exception", format!("Unable to connect to [{alias}]: no answer within [{}ms]", wait.as_millis()))),
            Ok(Err(e)) => Answer::Unavailable(e),
            Ok(Ok(resp)) => {
                let v = crate::json::parse(&resp.body).ok().flatten().unwrap_or(Value::Null);
                if resp.status < 300 { Answer::Ok(v) } else { Answer::Failed(error_of(resp.status, &v)) }
            }
        }
    })
}

/// Why the request's principal may not reach remote `r`, as Elasticsearch's querying cluster
/// refuses it: none of its `remote_indices` privileges names the remote.
pub fn refusal(ctx: &Ctx, r: &Remote) -> Option<EsError> {
    // OpenSearch: the remote decides who reads what; a link's own request reaches no further
    // (its ceiling holds on this cluster only).
    // So does a principal that isn't an OpenSearch user (the per-index scope of the owner, a
    // key): the remote maps users, and it would get a name it never had (as Elasticsearch
    // refuses a key with no `remote_indices`).
    if ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch {
        let p = crate::xpack::security::opensearch::principal(ctx);
        let id = p.os().cloned().unwrap_or_default();
        let action = crate::xpack::security::privileges::action_of(ctx.api.name()).1;
        let not_a_user = ctx.principal.get().is_some_and(|raw| raw.os().is_none());
        return (id.link.is_some() || not_a_user).then(|| crate::xpack::security::opensearch::denied(&p, &id, &action));
    }
    let p = crate::xpack::security::principal(ctx);
    if p.is_superuser() || !remote_roles(ctx, &r.alias).iter().any(|set| set.as_object().is_none_or(|m| m.values().all(|d| d.get("indices").and_then(Value::as_array).is_none_or(|a| a.is_empty())))) {
        return None;
    }
    Some(EsError::security(
        403,
        format!(
            "action [{}] towards remote cluster [{}] is unauthorized for {} because no remote indices privileges apply for the target cluster",
            crate::xpack::security::privileges::action_of(ctx.api.name()).1,
            r.alias,
            crate::xpack::security::who(p)
        ),
    ))
}

/// [`spawn`] for the request's principal, unless [`refusal`] refuses it.
pub fn leg(ctx: &Ctx, r: &Remote, target: String, req: EsRequest) -> tokio::task::JoinHandle<Answer> {
    let links = ctx.cluster.config.links.clone().expect("a link has links");
    if let Some(e) = refusal(ctx, r) {
        return tokio::spawn(async move { Answer::Failed(e) });
    }
    spawn(links, local_ref(ctx.cluster).to_string(), r, target, req, wait(ctx.cluster))
}

/// Awaits a leg; a task that panicked counts as an unreachable remote.
pub async fn join(alias: &str, h: tokio::task::JoinHandle<Answer>) -> Answer {
    h.await.unwrap_or_else(|_| Answer::Unavailable(EsError::new(500, "connect_transport_exception", format!("Unable to connect to [{alias}]"))))
}

/// How an expression list splits over the cluster's linked remotes.
pub struct Split {
    /// Expressions for the local cluster (also those for remotes that aren't links: loopbacks
    /// and unreachable ones, which the local search plans as before).
    pub local: Vec<String>,
    /// Each linked remote the expressions name: the remote, the roll cluster it links to, and
    /// its expressions.
    pub legs: Vec<(Remote, String, Vec<String>)>,
    /// A cluster wildcard was used.
    pub wildcards: bool,
}

/// Splits `expressions` over the local cluster and the linked remotes they name; `None` when
/// they name none (or the cluster has no links).
pub fn split(ctx: &Ctx, expressions: &[String]) -> EsResult<Option<Split>> {
    let Some(links) = ctx.cluster.config.links.as_deref() else { return Ok(None) };
    if !expressions.iter().any(|e| split_expression(e).is_some()) {
        return Ok(None);
    }
    let configured = crate::remote::remotes_in(ctx.cluster.dialect, &ctx.state());
    let linked: Vec<(&Remote, String)> = configured.iter().filter_map(|r| r.link(links).map(|t| (r, t))).collect();
    if linked.is_empty() {
        return Ok(None);
    }
    let mut local = Vec::new();
    let mut legs: BTreeMap<String, (Remote, String, Vec<String>)> = BTreeMap::new();
    let mut wildcards = false;
    let mut removed: Vec<String> = Vec::new();
    for e in expressions {
        // Elasticsearch's exclusions apply to the legs named before them; the local plan
        // (`remote::plan`) applies them to its own remotes and checks them.
        if let super::Expr::Exclude(pattern, index) = super::read_expression(ctx.cluster.dialect, e) {
            for r in configured.iter().filter(|r| glob_match(pattern, &r.alias)) {
                if index == "*" {
                    removed.push(r.alias.clone());
                } else if let Some(leg) = legs.get_mut(&r.alias) {
                    leg.2.push(format!("-{index}"));
                }
            }
            local.push(e.clone());
            continue;
        }
        let Some((pattern, index)) = split_expression(e) else {
            local.push(e.clone());
            continue;
        };
        wildcards |= pattern.contains('*');
        // Only an expression naming links alone is searched on them (`names_link`, which the
        // local authorization skips); loopbacks, unreachable remotes, unknown aliases and a
        // pattern matching links and others alike are the local search's, as before links.
        if !names_link(ctx, e) {
            local.push(e.clone());
            continue;
        }
        for r in configured.iter().filter(|r| glob_match(pattern, &r.alias)) {
            if let Some((l, t)) = linked.iter().find(|(l, _)| l.alias == r.alias) {
                legs.entry(l.alias.clone()).or_insert_with(|| ((*l).clone(), t.clone(), Vec::new())).2.push(index.to_string());
            }
        }
    }
    legs.retain(|alias, _| !removed.contains(alias));
    if legs.is_empty() {
        return Ok(None);
    }
    Ok(Some(Split { local, legs: legs.into_values().collect(), wildcards }))
}

/// Prefixes the index names in a remote's answer with its alias (`hits`, failures).
pub(crate) fn prefix_index(v: &mut Value, alias: &str) {
    if let Some(Value::Str(i)) = v.as_object_mut().and_then(|m| m.get_mut("_index"))
        && !i.contains(':')
    {
        *i = format!("{alias}:{i}");
    }
}

fn prefix_failure(v: &mut Value, alias: &str) {
    if let Some(Value::Str(i)) = v.as_object_mut().and_then(|m| m.get_mut("index"))
        && !i.contains(':')
    {
        *i = format!("{alias}:{i}");
    }
}

/// One cluster's figures for `_clusters.details`.
struct ClusterPart {
    name: String,
    indices: String,
    status: &'static str,
    took: i64,
    timed_out: bool,
    shards: Option<(i64, i64, i64, i64)>,
    failures: Vec<Value>,
}

impl ClusterPart {
    fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("status".into(), self.status.into());
        m.insert("indices".into(), self.indices.clone().into());
        if self.status != "skipped" {
            m.insert("took".into(), Value::from(self.took));
        }
        m.insert("timed_out".into(), Value::Bool(self.timed_out));
        if let Some((total, successful, skipped, failed)) = self.shards {
            m.insert("_shards".into(), obj! { "total" => total, "successful" => successful, "skipped" => skipped, "failed" => failed });
        }
        if !self.failures.is_empty() {
            m.insert("failures".into(), Value::Arr(self.failures.clone()));
        }
        Value::Obj(m)
    }
}

/// A shard failure of a whole cluster (`ShardSearchFailure` with no shard).
fn cluster_failure(e: &EsError) -> Value {
    obj! { "shard" => -1, "index" => Value::Null, "reason" => e.to_value(false) }
}

/// A search over linked remote clusters (and the local cluster, when the expressions name
/// local indices too): `None` when the request names no linked remote. Each remote runs its
/// part as one search (`ccs_minimize_roundtrips`) for `from + size` hits, the local part runs
/// here meanwhile, and the answers merge as `SearchResponseMerger` merges them: hits by score
/// or sort values, totals summed, shards and failures added up, aggregations reduced, and a
/// `_clusters` section. A remote that can't be reached or fails is skipped when its
/// `skip_unavailable` says so (the default) and fails the search otherwise.
pub async fn search(ctx: &Ctx<'_>, req: &SearchRequest, body: Option<&Value>) -> EsResult<Option<SearchOutcome>> {
    // A point in time over linked clusters names each cluster's own.
    if let Some(pit) = &req.source.pit
        && super::contexts::is_ccs(&pit.id)
    {
        return Box::pin(super::contexts::pit_search(ctx, req, body)).await.map(Some);
    }
    let Some(split) = split(ctx, &req.indices)? else { return Ok(None) };
    if req.scroll.is_some() {
        return Box::pin(super::contexts::start_scroll(ctx, req, body, split)).await.map(Some);
    }
    let started = Instant::now();
    let from = req.source.from.unwrap_or(0).max(0) as i64;
    let size = req.source.size.unwrap_or(10).max(0) as i64;
    // Each cluster holds its own indices to `index.max_result_window`; the merged page must fit
    // the request's own window too.
    let window = check_window(from + size)?;
    let has_aggs = has_aggs(req);
    // The documents the queries name are this cluster's, read here as the request's reader.
    let resolved = super::lookups::resolved(ctx, body)?;
    let remote_body = part_body(resolved.as_ref().or(body), window);
    let qs = query_string(ctx, PART_DROP, &[]);
    let mut legs = Vec::new();
    for (r, target, exprs) in &split.legs {
        let uri = format!("/{}/_search{qs}", path_segment(exprs));
        let mut rq = request(ctx, &r.alias, "POST", &uri, Some(remote_body.clone()));
        if has_aggs {
            rq.headers.push((PARTIAL_AGGS_HEADER.into(), "1".into()));
        }
        legs.push(Leg { remote: r.clone(), indices: exprs.join(","), handle: leg(ctx, r, target.clone(), rq) });
    }
    // The local part, while the remotes run theirs.
    let local = if split.local.is_empty() {
        None
    } else {
        let mut lreq = req.clone();
        lreq.indices = split.local.clone();
        lreq.source.from = Some(0);
        lreq.source.size = Some(window as i32);
        lreq.partial_aggs = has_aggs;
        Some(crate::search::run(ctx, lreq)?)
    };
    let mut m = Box::pin(merge(ctx, req, &req.source.sort, None, local, &split.local.join(","), legs, split.wildcards, started)).await?;
    m.out.hits = m.hits.into_iter().skip(from as usize).take(size as usize).map(|(_, h)| h).collect();
    Ok(Some(m.out))
}

/// A merged page's window (`from + size`): a 400 past `i32::MAX` instead of wrapping.
pub(crate) fn check_window(window: i64) -> EsResult<i64> {
    if window > i32::MAX as i64 {
        return Err(EsError::illegal_argument(format!("Result window is too large, from + size must be less than or equal to: [{}] but was [{window}]", i32::MAX)));
    }
    Ok(window)
}

/// Whether a search has aggregations: every cluster reduces them partially and the final
/// reduce runs on the coordinating cluster.
pub(crate) fn has_aggs(req: &SearchRequest) -> bool {
    req.source.aggs.as_ref().is_some_and(|a| !a.is_empty())
}

/// The URL parameters a remote's part leaves out: the coordinating cluster renders the answer.
pub(crate) const PART_DROP: &[&str] = &["from", "size", "typed_keys", "rest_total_hits_as_int", "ccs_minimize_roundtrips", "filter_path", "pretty", "human", "error_trace", "format", "scroll", "index", "min_score"];

/// The body a remote's part runs: the client's, for the first `window` hits.
pub(crate) fn part_body(body: Option<&Value>, window: i64) -> Value {
    let mut m = match body {
        Some(Value::Obj(m)) => m.clone(),
        _ => Map::new(),
    };
    m.insert("from".into(), Value::from(0i64));
    m.insert("size".into(), Value::from(window));
    Value::Obj(m)
}

/// A remote's part of a search over linked clusters, running.
pub(crate) struct Leg {
    pub remote: Remote,
    /// Its expressions (`_clusters.details.<alias>.indices`).
    pub indices: String,
    pub handle: tokio::task::JoinHandle<Answer>,
}

/// Several clusters' parts merged ([`merge`]).
pub(crate) struct Merged {
    /// The answer, without its hits.
    pub out: SearchOutcome,
    /// Every part's hits, best first, by part (0: the local one, then the legs in order).
    pub hits: Vec<(usize, Value)>,
    /// Each leg's answer when it gave one (its hits taken out).
    pub answers: Vec<Option<Value>>,
}

/// Merges the local part (`local`, over `local_indices`) and the legs' answers as
/// `SearchResponseMerger` does: hits by score or `sort`'s values, totals summed, shards and
/// failures added up, aggregations reduced, and a `_clusters` section. A leg that can't be
/// reached or fails is skipped when its `skip_unavailable` says so and fails the search
/// otherwise. `tiebreaker`: the position of a point in time's `_shard_doc` sort value, which
/// each hit's part is folded into ([`super::contexts::tag_shard_doc`]).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn merge(ctx: &Ctx<'_>, req: &SearchRequest, sort: &[Sort], tiebreaker: Option<usize>, local: Option<SearchOutcome>, local_indices: &str, legs: Vec<Leg>, wildcards: bool, started: Instant) -> EsResult<Merged> {
    let has_aggs = has_aggs(req);
    let no_local = local.is_none();
    let mut answers: Vec<Option<Value>> = Vec::with_capacity(legs.len());
    let mut parts: Vec<ClusterPart> = Vec::new();
    let mut out = match local {
        Some(mut o) => {
            match o.clusters.take() {
                // Loopback or unreachable non-link remotes in the local part: their details.
                Some(c) => {
                    for (name, d) in c.get("details").and_then(Value::as_object).cloned().unwrap_or_default() {
                        let s = |k: &str| d.pointer(&["_shards", k]).and_then(Value::as_i64).unwrap_or(0);
                        parts.push(ClusterPart {
                            name,
                            indices: d.get("indices").map(Value::to_es_string).unwrap_or_default(),
                            status: match d.get("status").and_then(Value::as_str) {
                                Some("skipped") => "skipped",
                                Some("partial") => "partial",
                                Some("failed") => "failed",
                                _ => "successful",
                            },
                            took: d.get("took").and_then(Value::as_i64).unwrap_or(o.took_ms as i64),
                            timed_out: d.get("timed_out").and_then(Value::as_bool).unwrap_or(false),
                            shards: d.get("_shards").map(|_| (s("total"), s("successful"), s("skipped"), s("failed"))),
                            failures: d.get("failures").and_then(Value::as_array).cloned().unwrap_or_default(),
                        });
                    }
                }
                None => {
                    let failed = o.failures.len() as i64;
                    let total = o.shards_total as i64;
                    parts.push(ClusterPart {
                        name: "(local)".into(),
                        indices: local_indices.to_string(),
                        status: if failed > 0 { "partial" } else { "successful" },
                        took: o.took_ms as i64,
                        timed_out: o.timed_out,
                        shards: Some((total, total - failed, o.shards_skipped as i64, failed)),
                        failures: Vec::new(),
                    });
                }
            }
            o
        }
        None => crate::opensearch::can_match::all_skipped(0),
    };
    if no_local {
        out.total = Some((0, search_index::collector::top_docs::TotalRelation::EqualTo));
        out.max_score = None;
    }
    let mut aggs: Vec<search_aggs::Aggs> = out.partial_aggs.take().into_iter().collect();
    let mut suggests: Vec<Value> = out.suggest.take().into_iter().collect();
    let tag = |part: usize, mut h: Value| {
        if let Some(p) = tiebreaker {
            super::contexts::tag_shard_doc(&mut h, p, part);
        }
        (part, h)
    };
    let mut hits: Vec<(usize, Value)> = std::mem::take(&mut out.hits).into_iter().map(|h| tag(0, h)).collect();
    // Remotes' answers (and the aggregation state they carry) are held on the request breaker
    // until the merged page is built.
    let mut held = crate::breaker::Reservation::new(ctx.cluster.breakers.request(ctx.cluster, &ctx.state()));
    let index_sorts: Vec<usize> = req.source.sort.iter().enumerate().filter(|(_, s)| matches!(s, Sort::Field { field, .. } if field == "_index")).map(|(i, _)| i).collect();
    for (i, Leg { remote: r, indices, handle: h }) in legs.into_iter().enumerate() {
        let alias = r.alias.clone();
        let answer = join(&alias, h).await;
        let (v, partial, e) = match answer {
            Answer::Ok(v) if has_aggs => match partial_of(&alias, &v, &mut held)? {
                Ok(p) => (v, Some(p), None),
                Err(e) => (Value::Null, None, Some(e)),
            },
            Answer::Ok(v) => (v, None, None),
            Answer::Failed(e) | Answer::Unavailable(e) => (Value::Null, None, Some(e)),
        };
        if let Some(e) = e {
            if !r.skip_unavailable {
                return Err(e);
            }
            parts.push(ClusterPart { name: alias, indices, status: "skipped", took: 0, timed_out: false, shards: None, failures: vec![cluster_failure(&e)] });
            answers.push(None);
            continue;
        }
        held.add(crate::breaker::estimate_search_response(&v), "<remote_cluster_response>")?;
        let mut v = v;
        let leg_hits = v.as_object_mut().and_then(|m| m.get_mut("hits")).and_then(Value::as_object_mut).and_then(|h| h.shift_remove("hits"));
        let num = |p: &[&str]| v.pointer(p).and_then(Value::as_i64).unwrap_or(0);
        let (total, successful, skipped, failed) = (num(&["_shards", "total"]), num(&["_shards", "successful"]), num(&["_shards", "skipped"]), num(&["_shards", "failed"]));
        out.shards_total += total as usize;
        out.shards_skipped += skipped as usize;
        let mut failures: Vec<Value> = v.pointer(&["_shards", "failures"]).and_then(Value::as_array).cloned().unwrap_or_default();
        for f in &mut failures {
            prefix_failure(f, &alias);
        }
        // Grouped failures stand for every failed shard: as many entries as failed shards, bound
        // by the shards the remote says it searched and a fixed cap (never by its count alone).
        let failed = failed.clamp(0, total.clamp(0, MAX_REMOTE_SHARD_FAILURES));
        let mut counted = failures.clone();
        while (counted.len() as i64) < failed {
            match failures.last() {
                Some(f) => counted.push(f.clone()),
                None => counted.push(obj! { "shard" => -1, "index" => Value::Null, "reason" => obj! { "type" => "exception", "reason" => "shard failure" } }),
            }
        }
        out.failures.extend(counted);
        let timed_out = v.get("timed_out").and_then(Value::as_bool).unwrap_or(false);
        out.timed_out |= timed_out;
        if let Some(t) = v.get("terminated_early").and_then(Value::as_bool) {
            out.terminated_early = Some(out.terminated_early.unwrap_or(false) || t);
        }
        if let Some(t) = v.pointer(&["hits", "total"]) {
            let (value, gte) = match t {
                Value::Obj(_) => (t.get("value").and_then(Value::as_i64).unwrap_or(0), t.get("relation").and_then(Value::as_str) == Some("gte")),
                _ => (t.as_i64().unwrap_or(0), false),
            };
            use search_index::collector::top_docs::TotalRelation;
            let (cur, rel) = out.total.unwrap_or((0, TotalRelation::EqualTo));
            out.total = Some((cur + value.max(0) as u64, if gte || rel != TotalRelation::EqualTo { TotalRelation::GreaterThanOrEqualTo } else { TotalRelation::EqualTo }));
        }
        if let Some(s) = v.pointer(&["hits", "max_score"]).and_then(Value::as_f64) {
            out.max_score = Some(out.max_score.map_or(s as f32, |m| if m.is_nan() { s as f32 } else { m.max(s as f32) }));
        }
        let leg_hits = match leg_hits {
            Some(Value::Arr(a)) => a,
            _ => Vec::new(),
        };
        for mut h in leg_hits {
            prefix_index(&mut h, &alias);
            // A sort on `_index` sorts by the name the hit has here.
            for p in index_sorts.iter() {
                if let Some(Value::Str(s)) = h.as_object_mut().and_then(|m| m.get_mut("sort")).and_then(|s| match s {
                    Value::Arr(a) => a.get_mut(*p),
                    _ => None,
                }) && !s.contains(':')
                {
                    *s = format!("{alias}:{s}");
                }
            }
            hits.push(tag(i + 1, h));
        }
        aggs.extend(partial);
        if let Some(s) = v.get("suggest") {
            suggests.push(s.clone());
        }
        if let Some(Value::Arr(shards)) = v.pointer(&["profile", "shards"]) {
            let mut p = out.profile.take().unwrap_or_else(|| obj! { "shards" => Value::Arr(Vec::new()) });
            if let Some(Value::Arr(list)) = p.as_object_mut().and_then(|m| m.get_mut("shards")) {
                for s in shards {
                    let mut s = s.clone();
                    if let Some(Value::Str(id)) = s.as_object_mut().and_then(|m| m.get_mut("id"))
                        && let Some(rest) = id.strip_prefix('[')
                        && let Some((node, after)) = rest.split_once("][")
                    {
                        *id = format!("[{node}][{alias}:{after}");
                    }
                    list.push(s);
                }
            }
            out.profile = Some(p);
        }
        parts.push(ClusterPart {
            name: alias,
            indices,
            status: if failed > 0 { "partial" } else { "successful" },
            took: v.get("took").and_then(Value::as_i64).unwrap_or(0),
            timed_out,
            shards: Some((total, successful, skipped, failed)),
            failures: Vec::new(),
        });
        answers.push(Some(v));
    }
    // Hits: best first, as the request sorts them; ties keep the clusters' order.
    sort_hits(&mut hits, sort);
    if let Some(c) = &req.source.collapse {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        hits.retain(|(_, h)| seen.insert(h.pointer(&["fields", c.field.as_str()]).and_then(Value::as_array).and_then(|a| a.first()).map_or_else(|| "null".into(), key_of)));
    }
    out.ranked = Vec::new();
    let merged = aggs.len();
    out.aggs = match crate::search::reduce_clusters(ctx, req, aggs)? {
        // `InternalAggregations` reduced across clusters come out of a `HashMap`.
        Some(Value::Obj(m)) if merged > 1 && !req.typed_keys => Some(Value::Obj(crate::json::java_hash_map(m, 16))),
        a => a,
    };
    out.suggest = match suggests.len() {
        0 => None,
        1 => suggests.pop(),
        _ => return Err(EsError::illegal_argument("roll can't merge suggestions across clusters yet: run the suggester on one cluster")),
    };
    out.took_ms = started.elapsed().as_millis() as u64;
    // As Elasticsearch counts them: one per cluster that answered, plus the final one when the
    // local cluster took part or several did.
    let answered = parts.iter().filter(|p| p.status != "skipped").count();
    out.reduce_phases = Some(match answered {
        0 => 0,
        1 if no_local => 1,
        n => n + 1,
    });
    ctx.cluster.ccs.record_parts(parts.iter().map(|p| (p.name.as_str(), p.status == "skipped")), wildcards, out.took_ms, out.failures.is_empty(), ctx.query("ccs_minimize_roundtrips").is_none_or(|v| v != "false"));
    out.clusters = Some(crate::remote::clusters_for(ctx.cluster.dialect, clusters_section(&parts)));
    Ok(Merged { out, hits, answers })
}

/// `SearchResponse.Clusters` from each cluster's part.
fn clusters_section(parts: &[ClusterPart]) -> Value {
    let count = |s: &str| parts.iter().filter(|p| p.status == s).count() as i64;
    let mut details = Map::new();
    for p in parts {
        details.insert(p.name.clone(), p.to_value());
    }
    obj! {
        "total" => parts.len() as i64,
        "successful" => count("successful"),
        "skipped" => count("skipped"),
        "running" => 0,
        "partial" => count("partial"),
        "failed" => count("failed"),
        "details" => Value::Obj(details),
    }
}

/// A collapse key as one string, equal for keys [`cmp_sort_value`] calls equal (`1` and `1.0`).
pub fn key_of(k: &Value) -> String {
    match k {
        Value::Num(n) => match n {
            Number::Int(i) => format!("n:{i}"),
            Number::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => format!("n:{}", *f as i64),
            n => format!("f:{}", n.as_f64().to_bits()),
        },
        Value::Str(s) => format!("s:{s}"),
        other => format!("j:{}", other.to_json()),
    }
}

/// Compares two values of a hit's `sort` array: numbers as numbers, strings by their UTF-8
/// bytes (`BytesRef`), missing (`null`) values last.
pub fn cmp_sort_value(a: &Value, b: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => Ordering::Greater,
        (_, Value::Null) => Ordering::Less,
        (Value::Num(x), Value::Num(y)) => match (x, y) {
            (Number::Int(x), Number::Int(y)) => x.cmp(y),
            _ => x.as_f64().partial_cmp(&y.as_f64()).unwrap_or(Ordering::Equal),
        },
        (Value::Str(x), Value::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        _ => a.to_es_string().cmp(&b.to_es_string()),
    }
}

pub(crate) fn sort_hits(hits: &mut [(usize, Value)], sort: &[Sort]) {
    use std::cmp::Ordering;
    let by_score = sort.is_empty() || matches!(sort, [Sort::Score { order: SortOrder::Desc }]);
    if by_score {
        let score = |h: &Value| h.get("_score").and_then(Value::as_f64).unwrap_or(f64::NEG_INFINITY);
        hits.sort_by(|(ca, a), (cb, b)| score(b).partial_cmp(&score(a)).unwrap_or(Ordering::Equal).then(ca.cmp(cb)));
        return;
    }
    let desc: Vec<bool> = sort
        .iter()
        .map(|s| match s {
            Sort::Score { order } => *order == SortOrder::Desc,
            Sort::Field { field, order, .. } => order.map_or(field == "_score", |o| o == SortOrder::Desc),
            Sort::Script { order, .. } => order.is_some_and(|o| o == SortOrder::Desc),
            Sort::GeoDistance(m) => m.get("order").and_then(Value::as_str).is_some_and(|o| o.eq_ignore_ascii_case("desc")),
        })
        .collect();
    let values = |h: &Value| h.get("sort").and_then(Value::as_array).cloned().unwrap_or_default();
    hits.sort_by(|(ca, a), (cb, b)| {
        let (va, vb) = (values(a), values(b));
        for (i, d) in desc.iter().enumerate() {
            let (x, y) = (va.get(i).unwrap_or(&Value::Null), vb.get(i).unwrap_or(&Value::Null));
            // Missing values sort last in either order (`_last`).
            let o = match (x.is_null(), y.is_null()) {
                (false, false) if *d => cmp_sort_value(y, x),
                _ => cmp_sort_value(x, y),
            };
            if o != Ordering::Equal {
                return o;
            }
        }
        ca.cmp(cb)
    });
}
