//! Remote clusters (`cluster.remote.<alias>.*`) and cross-cluster search.
//!
//! roll nodes don't speak Elasticsearch's transport protocol. A remote reaches either another
//! roll search cluster of the same owner, a **link** ([`links`]: its seeds or proxy address
//! name that cluster, it holds a `cross_cluster` API key of it), or the node itself: a remote
//! whose seeds (sniff mode) or proxy address name the node's own transport address is a
//! loopback, as in Elasticsearch's own test setups, and searches its `alias:index` expressions
//! against the local indices, with hits and errors naming the indices `alias:index`. Any other
//! remote is unavailable: skipped when `skip_unavailable` (the default) and an error otherwise.
//!
//! Cross-cluster searches are counted for `_cluster/stats`' `ccs._search` (totals, `took`
//! maximum, average and 90th percentile per cluster and overall, remotes per search).

use std::collections::BTreeMap;

use parking_lot::Mutex;

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::meta::ClusterState;
use crate::obj;

pub mod contexts;
pub mod links;
pub(crate) mod lookups;

/// A configured remote cluster.
#[derive(Clone, Debug, PartialEq)]
pub struct Remote {
    pub alias: String,
    pub proxy: bool,
    pub seeds: Vec<String>,
    pub proxy_address: Option<String>,
    pub skip_unavailable: bool,
}

/// The remote clusters the cluster settings configure (transient over persistent), by alias.
pub fn remotes(st: &ClusterState) -> Vec<Remote> {
    remotes_in(crate::cluster::Dialect::Elasticsearch, st)
}

/// [`remotes`] as a dialect reads them: `skip_unavailable` defaults to `true` in Elasticsearch
/// (since 8.15) and to `false` in OpenSearch.
pub fn remotes_in(dialect: crate::cluster::Dialect, st: &ClusterState) -> Vec<Remote> {
    let skip_default = dialect == crate::cluster::Dialect::Elasticsearch;
    let mut merged = st.metadata.persistent.by_prefix("cluster.remote.");
    for (k, v) in st.metadata.transient.by_prefix("cluster.remote.").iter() {
        merged.insert(k.clone(), v.clone());
    }
    let mut aliases: Vec<String> = merged.keys().filter_map(|k| k.split_once('.').map(|(a, _)| a.to_string())).collect();
    aliases.dedup();
    let mut out = Vec::new();
    for alias in aliases {
        let get = |k: &str| merged.get(&format!("{alias}.{k}")).map(str::to_string);
        let proxy = get("mode").is_some_and(|m| m.eq_ignore_ascii_case("proxy"));
        let seeds = merged.get_list(&format!("{alias}.seeds")).unwrap_or_default();
        let proxy_address = get("proxy_address").filter(|a| !a.is_empty());
        // A remote without seeds (or proxy address) isn't configured (`RemoteClusterAware`).
        if if proxy { proxy_address.is_none() } else { seeds.is_empty() } {
            continue;
        }
        let skip_unavailable = get("skip_unavailable").map_or(skip_default, |v| v != "false");
        out.push(Remote { alias, proxy, seeds, proxy_address, skip_unavailable });
    }
    out
}

impl Remote {
    /// Whether this remote is the node itself.
    pub fn is_loopback(&self, cluster: &Cluster) -> bool {
        let me = cluster.node.transport_address.as_str();
        if self.proxy { self.proxy_address.as_deref() == Some(me) } else { self.seeds.iter().any(|s| s == me) }
    }

    fn mode(&self) -> &'static str {
        if self.proxy { "proxy" } else { "sniff" }
    }
}

/// `GET _remote/info`. A link is connected when it holds credentials and still names a
/// cluster it may link to (asking doesn't wake it); its credentials show redacted.
pub async fn remote_info(cluster: &Cluster, st: &ClusterState) -> Value {
    let mut m = Map::new();
    for r in remotes_in(cluster.dialect, st) {
        let mut credentials = false;
        let connected = match (cluster.config.links.as_deref(), cluster.config.links.as_deref().and_then(|l| r.link(l))) {
            (Some(l), Some(target)) => {
                credentials = l.has_credentials(links::local_ref(cluster), &r.alias).await;
                credentials && l.may_link(links::local_ref(cluster), &target).await
            }
            _ => r.is_loopback(cluster),
        };
        let mut e = Map::new();
        e.insert("connected".into(), Value::Bool(connected));
        e.insert("mode".into(), r.mode().into());
        if r.proxy {
            e.insert("proxy_address".into(), r.proxy_address.clone().unwrap_or_default().into());
            e.insert("server_name".into(), "".into());
            e.insert("num_proxy_sockets_connected".into(), Value::from(if connected { 18i64 } else { 0 }));
            e.insert("max_proxy_socket_connections".into(), Value::from(18i64));
        } else {
            e.insert("seeds".into(), Value::Arr(r.seeds.iter().cloned().map(Value::Str).collect()));
            e.insert("num_nodes_connected".into(), Value::from(i64::from(connected)));
            e.insert("max_connections_per_cluster".into(), Value::from(3i64));
        }
        e.insert("initial_connect_timeout".into(), "30s".into());
        e.insert("skip_unavailable".into(), Value::Bool(r.skip_unavailable));
        if credentials {
            e.insert("cluster_credentials".into(), "::es_redacted::".into());
        }
        m.insert(r.alias.clone(), Value::Obj(e));
    }
    Value::Obj(m)
}

/// An index expression split into its cluster part: `alias:expr` (the alias may be a pattern)
/// or a local expression.
pub fn split_expression(e: &str) -> Option<(&str, &str)> {
    if e.starts_with('<') {
        return None;
    }
    // `index::selector` is a local expression.
    let base = match e.rfind("::") {
        Some(i) => &e[..i],
        None => e,
    };
    let i = base.find(':')?;
    Some((&e[..i], &e[i + 1..]))
}

/// One index expression of a search as the search reads it: [`plan`], [`links::split`] and the
/// authorization of the search (which authorizes [`plan`]'s answer) never read one differently.
#[derive(Debug, PartialEq)]
pub enum Expr<'a> {
    /// A local expression (exclusions included).
    Local(&'a str),
    /// `<pattern>:<index>`: `index` on every remote whose alias `pattern` matches.
    Remote(&'a str, &'a str),
    /// Elasticsearch's `-<pattern>:<index>` (`RemoteClusterAware.groupClusterIndices`): `*`
    /// leaves the remotes `pattern` matches out of the search, any other `index` is excluded
    /// there. OpenSearch has no remote exclusions: there `-x:y` is a remote expression of an
    /// alias `-x`, which OpenSearch accepts (or, matching none, an unknown remote).
    Exclude(&'a str, &'a str),
}

pub fn read_expression(dialect: crate::cluster::Dialect, e: &str) -> Expr<'_> {
    if dialect == crate::cluster::Dialect::Elasticsearch
        && let Some((pattern, index)) = e.strip_prefix('-').and_then(split_expression)
    {
        return Expr::Exclude(pattern, index);
    }
    match split_expression(e) {
        Some((pattern, index)) => Expr::Remote(pattern, index),
        None => Expr::Local(e),
    }
}

/// The remotes `pattern` matches; naming none without a wildcard is an unknown remote.
fn matching<'r>(configured: &'r [Remote], pattern: &str) -> EsResult<Vec<&'r Remote>> {
    let matched: Vec<&Remote> = configured.iter().filter(|r| crate::xcontent::filter::glob_match(pattern, &r.alias)).collect();
    if matched.is_empty() && !pattern.contains('*') {
        return Err(EsError::new(404, "no_such_remote_cluster_exception", format!("no such remote cluster: [{pattern}]")));
    }
    Ok(matched)
}

/// How a cross-cluster search's expressions split over clusters.
pub struct Plan {
    /// Local expressions (`None`: the search names only remote clusters).
    pub local: Option<Vec<String>>,
    /// Loopback remotes and the expressions to search there.
    pub remote: Vec<(String, Vec<String>)>,
    /// Linked remotes the expressions name. Their expressions are in no group here: a search
    /// splits them off before it plans ([`links::search`]); anything else that plans refuses
    /// them.
    pub linked: Vec<String>,
    /// Remotes skipped because they can't be reached.
    pub skipped: Vec<String>,
    /// The search used a cluster wildcard.
    pub wildcards: bool,
}

/// Splits `expressions` over the local cluster and the remotes they name ([`read_expression`]);
/// `None` when they name no remote cluster. Unknown aliases and unreachable remotes that may
/// not be skipped fail like Elasticsearch's; so do Elasticsearch's exclusions of a remote the
/// expressions before them don't name, and of every cluster.
pub fn plan(cluster: &Cluster, st: &ClusterState, expressions: &[String]) -> EsResult<Option<Plan>> {
    if !expressions.iter().any(|e| split_expression(e.trim_start_matches('-')).is_some()) {
        return Ok(None);
    }
    let configured = remotes_in(cluster.dialect, st);
    let mut local: Vec<String> = Vec::new();
    let mut remote: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut skipped: Vec<String> = Vec::new();
    // Links the expressions name: `links::search` searches them, before this plan.
    let mut linked: Vec<String> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    let mut wildcards = false;
    for e in expressions {
        match read_expression(cluster.dialect, e) {
            Expr::Local(_) => local.push(e.clone()),
            Expr::Remote(pattern, index) => {
                wildcards |= pattern.contains('*');
                for r in matching(&configured, pattern)? {
                    if links::is_link(cluster, r) {
                        if !linked.contains(&r.alias) {
                            linked.push(r.alias.clone());
                        }
                    } else if r.is_loopback(cluster) {
                        remote.entry(r.alias.clone()).or_default().push(index.to_string());
                    } else if r.skip_unavailable {
                        if !skipped.contains(&r.alias) {
                            skipped.push(r.alias.clone());
                        }
                    } else {
                        return Err(EsError::new(500, "connect_transport_exception", format!("[{}] unable to connect to remote cluster", r.alias)));
                    }
                }
            }
            Expr::Exclude(pattern, index) => {
                let mut not_included: Vec<&str> = Vec::new();
                for r in matching(&configured, pattern)? {
                    // A link's legs were split off already (`links::split` applies exclusions to them).
                    let named = remote.contains_key(&r.alias) || skipped.contains(&r.alias) || linked.contains(&r.alias) || links::is_link(cluster, r);
                    if index != "*" {
                        // An index exclusion of a remote not named (yet) excludes nothing.
                        if let Some(exprs) = remote.get_mut(&r.alias) {
                            exprs.push(format!("-{index}"));
                        }
                    } else if named {
                        removed.push(r.alias.clone());
                    } else {
                        not_included.push(&r.alias);
                    }
                }
                let note = "in the list of clusters to be included (note: the \"include\" expression must precede the \"exclude\" expression)";
                match not_included.as_slice() {
                    [] => {}
                    [one] => return Err(EsError::illegal_argument(format!("Attempt to exclude cluster [{one}] failed as it is not included {note}"))),
                    many => return Err(EsError::illegal_argument(format!("Attempt to exclude clusters [{}] failed as they are not included {note}", many.join(", ")))),
                }
            }
        }
    }
    if !removed.is_empty() {
        remote.retain(|a, _| !removed.contains(a));
        skipped.retain(|a| !removed.contains(a));
        linked.retain(|a| !removed.contains(a));
        if local.is_empty() && remote.is_empty() && skipped.is_empty() && linked.is_empty() {
            return Err(EsError::illegal_argument(format!(
                "The '-' exclusions in the index expression list excludes all indexes. Nothing to search. Input: [{}]",
                expressions.join(",")
            )));
        }
    }
    Ok(Some(Plan { local: (!local.is_empty()).then_some(local), remote: remote.into_iter().collect(), linked, skipped, wildcards }))
}

/// APIs that read a loopback remote's expressions as the local request they are. Each is one
/// request over the indices its path names and answers no index name, so `loop:items` is
/// `items`: the request is rewritten before it is authorized, and from there it is the local
/// request, checked and answered as one (its action on the local names, the reader's document
/// and field level security, a key's or a route's bounds). Elasticsearch 9.5.5 answers them
/// over a loopback the same way. Search's own family (`_search`, `_count`, a scroll, a point
/// in time) isn't here: it shows `alias:index` in its hits, so it plans the loopback's shards
/// itself ([`crate::search::reader_targets`]).
const AS_LOCAL: &[&str] = &["terms_enum", "search_mvt", "graph.explore"];

/// Of [`AS_LOCAL`], the APIs that cross a link too: `_terms_enum` asks each linked remote
/// itself, and a vector tile's own search crosses as any search does. For them a link's
/// expressions stay as written beside the loopback's made local, to be authorized on the
/// remote; `_graph/explore` crosses none.
const CROSS_LINKS: &[&str] = &["terms_enum", "search_mvt"];

/// The index expressions of a request of [`AS_LOCAL`] as this node reads them, when that
/// differs from how they are written (`None`: the request stays as written): its loopback
/// remotes' expressions as local ones, and those of unreachable remotes that are skipped left
/// out, as a search plans them (all of them skipped: no index at all). It runs before the
/// request is authorized, so it answers nothing itself: expressions that don't plan (an
/// unknown alias, an exclusion of a remote not named) stay as written, for the gate to refuse
/// first and the handler to report to a caller it let through. A link's expressions beside
/// the loopback's stay as written for an API that crosses links ([`CROSS_LINKS`]); for one that
/// doesn't, or when one pattern names a link and a loopback at once, the whole request stays
/// as written and is refused once authorized ([`refuse_link_beside_loopback`]). So does a
/// linked cluster's own request (it names no further remote, a loopback included).
pub fn loopback_as_local(ctx: &crate::rest::Ctx) -> Option<String> {
    if !AS_LOCAL.contains(&ctx.api.name()) || ctx.request.header(links::REMOTE_ACCESS_HEADER).is_some() {
        return None;
    }
    let index = ctx.path_param("index")?;
    let exprs = crate::meta::resolve::split_expressions(index);
    let st = ctx.state();
    // (Only a request that names a remote, and plans: an unknown alias, an exclusion of a
    // remote not named and an unreachable remote that may not be skipped stay as written.)
    plan(ctx.cluster, &st, &exprs).ok()??;
    let crosses = CROSS_LINKS.contains(&ctx.api.name());
    let configured = remotes_in(ctx.cluster.dialect, &st);
    // What a remote expression's alias pattern names, as `plan` reads it: this node (made
    // local; the unreachable remotes the pattern also matches are skipped, as the plan skips
    // them), only links (left as written, for an API that crosses them), only unreachable
    // remotes the plan skips (left out), or a link beside anything else and nothing at all
    // (the request stays as written, whole).
    enum Names {
        Loopback,
        Links,
        Skipped,
        Other,
    }
    let names = |pattern: &str| {
        let matched: Vec<&Remote> = configured.iter().filter(|r| crate::xcontent::filter::glob_match(pattern, &r.alias)).collect();
        let links = matched.iter().filter(|r| links::is_link(ctx.cluster, r)).count();
        if matched.is_empty() || (links > 0 && links < matched.len()) {
            Names::Other
        } else if links > 0 {
            Names::Links
        } else if matched.iter().any(|r| r.is_loopback(ctx.cluster)) {
            Names::Loopback
        } else {
            Names::Skipped
        }
    };
    let mut out: Vec<String> = Vec::new();
    for e in &exprs {
        let rewritten = match read_expression(ctx.cluster.dialect, e) {
            Expr::Local(_) => e.clone(),
            Expr::Remote(pattern, index) => match names(pattern) {
                // (`loop:` is every index there, as `far:` is on a link: never an empty name.)
                Names::Loopback if index.is_empty() => "_all".to_string(),
                Names::Loopback => index.to_string(),
                Names::Links if crosses => e.clone(),
                Names::Skipped => continue,
                _ => return None,
            },
            // An exclusion of an index there excludes the local name; one of the remote
            // itself isn't an expression of this node's. A link's exclusions are its own.
            Expr::Exclude(pattern, index) => match names(pattern) {
                Names::Loopback if index != "*" => format!("-{index}"),
                Names::Links if crosses => e.clone(),
                Names::Skipped => continue,
                _ => return None,
            },
        };
        if !out.contains(&rewritten) {
            out.push(rewritten);
        }
    }
    // Every expression named a remote that is skipped: nothing is read, as a search of them
    // reads nothing (an empty answer over no shards; `_graph/explore` refuses a request that
    // names no index, with its 404). Never an empty list, which would read as every index;
    // `-*` is how the gate writes "no index" too.
    if out.is_empty() {
        return Some("-*".to_string());
    }
    (out != exprs).then(|| out.join(","))
}

/// What the gate can't refuse for an API of [`AS_LOCAL`], refused here after the request was
/// authorized (so a caller the gate refuses gets the gate's answer), whatever its roles say:
/// nothing downstream is left to decide it.
///
/// A linked cluster's own request names no remote, this node's loopback included: it reads by
/// the names its link sends, under the link's ceiling (a descriptor on `*` would match the
/// literal `loop:secret` by name).
///
/// A request that still names a loopback beside a linked remote reads neither (one that
/// crosses no link, or a pattern naming both at once: [`loopback_as_local`] left it as
/// written): part of a request is never answered for the whole.
pub fn refuse_link_beside_loopback(ctx: &crate::rest::Ctx) -> EsResult<()> {
    if !AS_LOCAL.contains(&ctx.api.name()) {
        return Ok(());
    }
    let Some(index) = ctx.path_param("index") else { return Ok(()) };
    let exprs = crate::meta::resolve::split_expressions(index);
    if ctx.request.header(links::REMOTE_ACCESS_HEADER).is_some() {
        let remote: Vec<String> = exprs.iter().filter(|e| !matches!(read_expression(ctx.cluster.dialect, e), Expr::Local(_))).cloned().collect();
        if !remote.is_empty() {
            return Err(crate::xpack::security::deny_request(ctx, Some(&remote)));
        }
    }
    let st = ctx.state();
    match plan(ctx.cluster, &st, &exprs) {
        Ok(Some(plan)) if !plan.remote.is_empty() => crate::meta::resolve::reject_remote(&plan.linked_expressions(&exprs)),
        _ => Ok(()),
    }
}

impl Plan {
    /// The expressions of `exprs` that name a linked remote of this plan, as written.
    pub fn linked_expressions(&self, exprs: &[String]) -> Vec<String> {
        exprs
            .iter()
            .filter(|e| split_expression(e).is_some_and(|(pattern, _)| self.linked.iter().any(|a| crate::xcontent::filter::glob_match(pattern, a))))
            .cloned()
            .collect()
    }
}

/// A `took` series (`ccs._search.took` and per cluster): max, average, 90th percentile.
#[derive(Default, Debug)]
struct Took {
    values: Vec<u64>,
}

impl Took {
    fn add(&mut self, ms: u64) {
        // Elasticsearch keeps an HDR histogram; a bounded sample keeps memory flat.
        if self.values.len() < 10_000 {
            self.values.push(ms);
        }
    }

    fn to_value(&self) -> Value {
        if self.values.is_empty() {
            return obj! { "max" => 0, "avg" => 0, "p90" => 0 };
        }
        let mut v = self.values.clone();
        v.sort_unstable();
        let max = *v.last().unwrap_or(&0);
        let avg = v.iter().sum::<u64>() / v.len() as u64;
        let p90 = v[((v.len() as f64 * 0.9).ceil() as usize).clamp(1, v.len()) - 1];
        obj! { "max" => max as i64, "avg" => avg as i64, "p90" => p90 as i64 }
    }
}

#[derive(Default, Debug)]
struct ClusterUsage {
    total: u64,
    skipped: u64,
    took: Took,
}

#[derive(Default, Debug)]
struct Usage {
    total: u64,
    success: u64,
    skipped: u64,
    took: Took,
    took_mrt_true: Took,
    took_mrt_false: Took,
    remotes_max: u64,
    remotes_sum: u64,
    features: BTreeMap<String, u64>,
    clusters: BTreeMap<String, ClusterUsage>,
}

/// `CCSUsageTelemetry`: what cross-cluster searches did.
#[derive(Default, Debug)]
pub struct CcsStats {
    usage: Mutex<Usage>,
}

impl CcsStats {
    /// Records one cross-cluster search over `clusters` (`(local)` for the local one) that took
    /// `took_ms`; `minimize_roundtrips` is `ccs_minimize_roundtrips` (on by default).
    pub fn record(&self, plan: &Plan, took_ms: u64, ok: bool, minimize_roundtrips: bool) {
        let mut u = self.usage.lock();
        u.total += 1;
        if ok {
            u.success += 1;
        }
        if !plan.skipped.is_empty() {
            u.skipped += 1;
        }
        u.took.add(took_ms);
        if minimize_roundtrips {
            u.took_mrt_true.add(took_ms);
            *u.features.entry("mrt_on".into()).or_insert(0) += 1;
        } else {
            u.took_mrt_false.add(took_ms);
        }
        if plan.wildcards {
            *u.features.entry("wildcards".into()).or_insert(0) += 1;
        }
        let remotes = (plan.remote.len() + plan.skipped.len()) as u64;
        u.remotes_max = u.remotes_max.max(remotes);
        u.remotes_sum += remotes;
        let mut names: Vec<&str> = plan.remote.iter().map(|(a, _)| a.as_str()).collect();
        if plan.local.is_some() {
            names.push("(local)");
        }
        for n in names {
            let c = u.clusters.entry(n.to_string()).or_default();
            c.total += 1;
            c.took.add(took_ms);
        }
        for s in &plan.skipped {
            u.clusters.entry(s.clone()).or_default().skipped += 1;
        }
    }

    /// Records one search over linked remotes: each cluster's name (`(local)` for the local
    /// one) and whether it was skipped.
    pub fn record_parts<'a>(&self, parts: impl Iterator<Item = (&'a str, bool)>, wildcards: bool, took_ms: u64, ok: bool, minimize_roundtrips: bool) {
        let parts: Vec<(&str, bool)> = parts.collect();
        let mut u = self.usage.lock();
        u.total += 1;
        if ok {
            u.success += 1;
        }
        if parts.iter().any(|(_, skipped)| *skipped) {
            u.skipped += 1;
        }
        u.took.add(took_ms);
        if minimize_roundtrips {
            u.took_mrt_true.add(took_ms);
            *u.features.entry("mrt_on".into()).or_insert(0) += 1;
        } else {
            u.took_mrt_false.add(took_ms);
        }
        if wildcards {
            *u.features.entry("wildcards".into()).or_insert(0) += 1;
        }
        let remotes = parts.iter().filter(|(n, _)| *n != "(local)").count() as u64;
        u.remotes_max = u.remotes_max.max(remotes);
        u.remotes_sum += remotes;
        for (name, skipped) in parts {
            let c = u.clusters.entry(name.to_string()).or_default();
            if skipped {
                c.skipped += 1;
            } else {
                c.total += 1;
                c.took.add(took_ms);
            }
        }
    }

    /// `ccs._search`.
    pub fn to_value(&self) -> Value {
        let u = self.usage.lock();
        let mut clusters = Map::new();
        for (name, c) in &u.clusters {
            clusters.insert(name.clone(), obj! { "total" => c.total as i64, "skipped" => c.skipped as i64, "took" => c.took.to_value() });
        }
        let mut features = Map::new();
        for (k, v) in &u.features {
            features.insert(k.clone(), Value::from(*v as i64));
        }
        obj! {
            "total" => u.total as i64,
            "success" => u.success as i64,
            "skipped" => u.skipped as i64,
            "took" => u.took.to_value(),
            "took_mrt_true" => u.took_mrt_true.to_value(),
            "took_mrt_false" => u.took_mrt_false.to_value(),
            "remotes_per_search_max" => u.remotes_max as i64,
            "remotes_per_search_avg" => if u.total == 0 { 0.0 } else { u.remotes_sum as f64 / u.total as f64 },
            "failure_reasons" => obj! {},
            "features" => Value::Obj(features),
            "clients" => obj! {},
            "clusters" => Value::Obj(clusters),
        }
    }
}

/// `_cluster/stats?include_remotes`: what each remote reports about itself (a loopback reports
/// this cluster; an unreachable one only its configuration).
pub fn remote_cluster_stats(cluster: &Cluster, st: &ClusterState, local: &Value) -> Value {
    let mut out = Map::new();
    for r in remotes(st) {
        let mut m = Map::new();
        if r.is_loopback(cluster) {
            m.insert("cluster_uuid".into(), st.metadata.cluster_uuid.clone().into());
        }
        m.insert("mode".into(), r.mode().into());
        m.insert("skip_unavailable".into(), Value::Bool(r.skip_unavailable));
        m.insert("transport.compress".into(), "indexing_data".into());
        if r.is_loopback(cluster) {
            let get = |path: &[&str]| path.iter().try_fold(local, |v, k| v.get(k)).cloned().unwrap_or(Value::from(0i64));
            m.insert("status".into(), get(&["status"]));
            m.insert("version".into(), Value::Arr(vec![crate::version::ES_VERSION.into()]));
            m.insert("nodes_count".into(), get(&["nodes", "count", "total"]));
            m.insert("shards_count".into(), get(&["indices", "shards", "total"]));
            m.insert("indices_count".into(), get(&["indices", "count"]));
            m.insert("indices_total_size_in_bytes".into(), get(&["indices", "store", "size_in_bytes"]));
            m.insert("max_heap_in_bytes".into(), get(&["nodes", "jvm", "mem", "heap_max_in_bytes"]));
            m.insert("mem_total_in_bytes".into(), get(&["nodes", "os", "mem", "total_in_bytes"]));
        }
        out.insert(r.alias.clone(), Value::Obj(m));
    }
    Value::Obj(out)
}

/// `_clusters` as the dialect answers it: OpenSearch 3.9 counts `total`, `successful` and
/// `skipped` only (no `running`, `partial`, `failed` or `details`).
pub fn clusters_for(dialect: crate::cluster::Dialect, v: Value) -> Value {
    match (dialect, v) {
        (crate::cluster::Dialect::OpenSearch, Value::Obj(mut m)) => {
            m.retain(|k, _| matches!(k.as_str(), "total" | "successful" | "skipped"));
            Value::Obj(m)
        }
        (_, v) => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions() {
        assert_eq!(split_expression("c1:idx"), Some(("c1", "idx")));
        assert_eq!(split_expression("*:*"), Some(("*", "*")));
        assert_eq!(split_expression("idx::failures"), None);
        assert_eq!(split_expression("c1:idx::data"), Some(("c1", "idx::data")));
        assert_eq!(split_expression("<logs-{now/d}>"), None);
        assert_eq!(split_expression("idx"), None);
        use crate::cluster::Dialect::{Elasticsearch, OpenSearch};
        assert_eq!(read_expression(Elasticsearch, "-*:*"), Expr::Exclude("*", "*"));
        assert_eq!(read_expression(OpenSearch, "-*:*"), Expr::Remote("-*", "*"));
        assert_eq!(read_expression(Elasticsearch, "-idx"), Expr::Local("-idx"));
    }

    #[test]
    fn took_percentiles() {
        let mut t = Took::default();
        for ms in 1..=10 {
            t.add(ms);
        }
        assert_eq!(t.to_value(), obj! { "max" => 10, "avg" => 5, "p90" => 9 });
        assert_eq!(Took::default().to_value(), obj! { "max" => 0, "avg" => 0, "p90" => 0 });
    }
}

