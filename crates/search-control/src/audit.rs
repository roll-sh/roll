//! Who did what to a cluster through roll (docs/search/README.md, "Audit log").
//!
//! The cluster's own audit log ([`search_server::audit`]) hears of what comes over its
//! Elasticsearch endpoint. This is the other way in: `/v1/search/clusters/{id}/…`.
//!
//! - **Every route that changes something** is an entry in that cluster's log once it has
//!   answered ([`ROUTES`] names each one's action): who ([`Via::actor`]: the signed-in person,
//!   the token, the operator, or roll itself), from which address (the one rolld's gate decided,
//!   `roll_auth::ClientIp`), the route's pattern, what it was about by name (the route's own
//!   parameters, the settings changed, a console request's method and path), and how it ended.
//!   Never a query string, a body, a header or a credential. It is written after the handler
//!   returned, so after whatever it committed, and no setting of the cluster turns it off.
//! - **What goes on to the cluster's own API** ([`relayed`]: the console, the per-index routes)
//!   is the caller's request, not roll's: it carries who and from where into the cluster's own
//!   entries ([`attach`]), and the cluster's IP allowlist decides it as it decides a request
//!   from that address to the endpoint ([`Via::admitted`]). A refusal is an entry too: the
//!   caller is signed in and may see the cluster, so it can't be used to fill the log from
//!   outside. Refused reads are coalesced: the first from one caller, token, address and route
//!   is an entry at once, and the rest in the [`REFUSED_WINDOW`] after it are one entry at its
//!   end with their count (`"repeated"`; written at a stop too), so a dashboard tab or a script
//!   polling from outside the list costs an entry a minute in each log, not one a request.
//!   Managing the cluster (its settings, the allowlist itself, keys, deleting it) isn't
//!   filtered: somebody the list locks out can still change the list.
//! - **roll's own work** is exempt from the allowlist, two ways ([`Via::of`]):
//!   - in process: jobs, sampling, migrations' copies, calls with nobody's address, and
//!     rolld's own calls, which carry [`InProcess`] (secrets' link providers and syncs,
//!     `rolld::secrets::Api`; a forward carries it as [`crate::cluster::INTERNAL_CLIENT`]).
//!     These are named [`SYSTEM`];
//!   - for now, the operator's token from a loopback peer with no grant or person: rolld calling
//!     itself over HTTP, as roll previews do until their search calls go in process (#1668) and
//!     roll apps' preview branches until apps sends them with `.in_process(…)`. These are named
//!     [`OPERATOR`], with no address; the rule goes once both carry [`InProcess`].
//!
//!   A call rolld makes in process for somebody (an inference endpoint keyed by a roll secret)
//!   goes through rolld's gate as them, with their address, so it's theirs and the allowlist
//!   decides it.
//! - **A deleted cluster's entry** goes with its kept storage (back with a restore, gone with its
//!   purge), written at once so a purge can't come before it, and every entry is also a line of
//!   the operator's log (`search audit`), which is what outlives the cluster's data. Other
//!   entries are written with the node's next audit batch (`AuditConfig::flush_every`), loaded
//!   cluster or not.
//!
//! - **roll's own audit log** (roll-access, `source: "product"`, and its SIEM sinks) gets the
//!   same entry as a [`roll_auth::ProductEvent`]: product `search`, the action, the cluster's id
//!   as the resource, the route's pattern, the outcome and the detail. Who did it is the gate's
//!   to say ([`roll_auth::Audit`]), never search's; where no gate is wired it's a no-op.

use crate::store::SearchCluster;
use axum::http::{Extensions, Method};
use parking_lot::Mutex;
use search_es::EsRequest;
use search_es::xpack::security::audit::{ACTOR_HEADER, CLIENT_ADDRESS_HEADER, ControlEvent, Outcome};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// roll itself: nobody asked.
pub const SYSTEM: &str = search_es::xpack::security::audit::SYSTEM_ACTOR;
/// The operator's token, or an open daemon's request.
pub const OPERATOR: &str = "operator";

/// The part of a path parameter an entry keeps.
const MAX_PARAM: usize = 256;

/// How long refused reads from one caller, token, address and route are coalesced into one
/// entry (`SearchConfig::refused_window`).
pub const REFUSED_WINDOW: Duration = Duration::from_secs(60);

/// On a request rolld makes in process for roll's own work (`rolld::secrets::Api`): named
/// [`SYSTEM`], whatever else it carries (`Operator`, which rolld's products need), and not asked
/// by the allowlist. Extensions never come from the wire; a forward to the cluster's owner
/// carries it as [`crate::cluster::INTERNAL_CLIENT`], signed.
#[derive(Clone, Copy, Debug)]
pub struct InProcess;

/// Refused reads being coalesced ([`REFUSED_WINDOW`]): for each, the first one's caller and
/// request, and how many came after it.
#[derive(Default)]
pub(crate) struct Refusals(Mutex<HashMap<RefusalKey, Waiting>>);

/// A cluster's id, a caller ([`Via::actor`]), their token, their address and the route's pattern.
type RefusalKey = (String, String, Option<String>, Option<IpAddr>, String);

/// A refused read's window: who, about what, and how many more came in it.
struct Waiting {
    via: Via,
    cluster: SearchCluster,
    method: String,
    path: String,
    status: u16,
    repeated: u64,
}

/// A request about one cluster: who makes it, from where, and what it turned out to do.
#[derive(Debug)]
pub struct Via {
    /// roll's id of the person (`usr_…`) or the token (`tok_…`), [`OPERATOR`] or [`SYSTEM`].
    pub actor: String,
    /// A person's handle, a token's name.
    pub actor_name: Option<String>,
    /// The token a person's request came with (`tok_…`), when it wasn't their session.
    pub token: Option<String>,
    /// The address rolld's gate decided the request came from. `None`: roll's own call in
    /// process, which no allowlist filters.
    pub address: Option<IpAddr>,
    /// The request's way into roll's own audit log (roll-access): who it is is the gate's.
    audit: roll_auth::Audit,
    /// Whether its calls to the cluster are the caller's own ([`relayed`]).
    relayed: bool,
    /// What the handler said it did, when the route alone doesn't say ([`note`]).
    noted: Mutex<Vec<(&'static str, Option<Value>)>>,
    /// Another node ran it (and recorded it).
    elsewhere: AtomicBool,
}

tokio::task_local! {
    static VIA: Arc<Via>;
}

impl Via {
    /// Who a request is from, by what rolld's gate left on it. A session names its person, a
    /// token itself; the operator's token and an open daemon are the operator; a request with
    /// neither an identity nor an address is roll's own.
    pub fn of(ext: &Extensions, relayed: bool) -> Via {
        let address = ext.get::<roll_auth::ClientIp>().map(|c| search_server::allow::canonical(c.0));
        let grant = roll_auth::Grant::on(ext);
        // rolld's own call in process, here or on the node that forwarded it.
        let own = ext.get::<InProcess>().is_some() || ext.get::<roll_cluster::Forwarded>().is_some_and(|f| f.client.as_deref() == Some(crate::cluster::INTERNAL_CLIENT));
        // A second way in, for now: the operator's own token from this machine (no grant, no
        // person, a loopback peer) is rolld calling itself over HTTP, as roll previews do, and no
        // list filters it either. It goes once previews call in process with `InProcess`: a
        // same-host proxy would make every caller look local (the residual risk; the operator's
        // token can rewrite the list anyway).
        let loopback_own = roll_auth::Operator::on(ext) && grant.is_none() && ext.get::<roll_auth::SignedIn>().is_none() && address.is_some_and(|a| a.is_loopback());
        let address = address.filter(|_| !loopback_own);
        let (actor, actor_name, token) = match (ext.get::<roll_auth::SignedIn>(), grant) {
            (Some(s), g) => (s.user.clone(), Some(s.handle.clone()), g.filter(|g| g.kind != roll_auth::GrantKind::Session).map(|g| g.id.to_string())),
            (None, Some(g)) => (g.id.to_string(), Some(g.name.to_string()), None),
            (None, None) if own => (SYSTEM.to_string(), None, None),
            (None, None) if roll_auth::Operator::on(ext) || address.is_some() => (OPERATOR.to_string(), None, None),
            (None, None) => (SYSTEM.to_string(), None, None),
        };
        Via { actor, actor_name, token, address, audit: roll_auth::Audit::on(ext), relayed, noted: Mutex::new(Vec::new()), elsewhere: AtomicBool::new(false) }
    }

    /// The same caller again, with nothing noted (a coalesced refusal's entry).
    fn again(&self) -> Via {
        Via {
            actor: self.actor.clone(),
            actor_name: self.actor_name.clone(),
            token: self.token.clone(),
            address: self.address,
            audit: self.audit.clone(),
            relayed: self.relayed,
            noted: Mutex::new(Vec::new()),
            elsewhere: AtomicBool::new(false),
        }
    }

    /// Whether the cluster's IP allowlist lets this request through to the cluster's API: as it
    /// would a request from the same address to the endpoint. Managing the cluster and roll's own
    /// calls aren't asked.
    pub fn admitted(&self, c: &SearchCluster) -> bool {
        match (self.relayed, self.address) {
            (true, Some(ip)) => crate::control::allowlist_of(&c.ip_allowlist).admits(search_server::Origin::Client(ip)),
            _ => true,
        }
    }

    /// [`note`], on this request: a second note of one action adds to the first.
    pub fn note(&self, action: &'static str, detail: Option<Value>) {
        let mut noted = self.noted.lock();
        match noted.iter_mut().find(|(a, _)| *a == action) {
            Some((_, Some(Value::Object(had)))) => {
                if let Some(Value::Object(more)) = detail {
                    had.extend(more);
                }
            }
            Some((_, had)) => *had = had.take().or(detail),
            None => noted.push((action, detail)),
        }
    }
}

/// Runs a handler as `via`'s request: its calls to the cluster ([`attach`]) and what it notes
/// ([`note`]) are this request's.
pub async fn scope<F: std::future::Future>(via: Arc<Via>, f: F) -> F::Output {
    VIA.scope(via, f).await
}

fn current() -> Option<Arc<Via>> {
    VIA.try_with(Arc::clone).ok()
}

/// The running request's handler says what it did, when one route does several things (a
/// `PATCH` that set the IP allowlist) or the route's pattern doesn't name what it was about (a
/// console request's method and path). `detail` holds names, never a value that is a secret.
pub fn note(action: &'static str, detail: Option<Value>) {
    if let Some(v) = current() {
        v.note(action, detail);
    }
}

/// The address the running request came from, for a call that hands it on to another node.
pub fn address() -> Option<IpAddr> {
    current().and_then(|v| v.address)
}

/// Whether the running request is roll's own ([`SYSTEM`]), for a call that hands it on.
pub fn is_roll() -> bool {
    current().is_some_and(|v| v.actor == SYSTEM)
}

/// The running request was answered by the cluster's owner, another node: its entry is there.
pub fn ran_elsewhere() {
    if let Some(v) = current() {
        v.elsewhere.store(true, Ordering::Relaxed);
    }
}

/// Says who a request of the control plane to a cluster is made for, in the headers only the
/// node's own callers set: the running request's caller and address, or roll itself. Whatever
/// the request already said (a console request's headers are its caller's) is dropped first.
pub fn attach(req: &mut EsRequest) {
    req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(ACTOR_HEADER) && !k.eq_ignore_ascii_case(CLIENT_ADDRESS_HEADER));
    match current() {
        Some(v) => {
            req.headers.push((ACTOR_HEADER.into(), v.actor.clone()));
            if let Some(ip) = v.address {
                req.headers.push((CLIENT_ADDRESS_HEADER.into(), ip.to_string()));
            }
        }
        None => req.headers.push((ACTOR_HEADER.into(), SYSTEM.into())),
    }
}

/// What a route under `/v1/search/clusters/{id}` does, for the audit log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Does {
    /// It changes something: the action's name.
    Action(&'static str),
    /// A `POST` that only reads (a search, a dry run).
    Reads,
}

use Does::{Action, Reads};

/// Every route under `/v1/search/clusters/{id}` that isn't a `GET`: its method, its pattern past
/// the cluster, and what it does. A test reads `api.rs` and fails on a route without a row.
pub const ROUTES: &[(&str, &str, Does)] = &[
    ("PATCH", "", Action("cluster.settings.set")),
    ("DELETE", "", Action("cluster.delete")),
    ("POST", "/branches", Action("cluster.branch.create")),
    ("POST", "/password", Action("cluster.password.rotate")),
    ("POST", "/unload", Action("cluster.unload")),
    ("POST", "/restore", Action("cluster.restore")),
    ("POST", "/reset", Action("cluster.reset")),
    ("POST", "/request", Action("cluster.console.request")),
    ("POST", "/keys", Action("cluster.key.create")),
    ("DELETE", "/keys/{key}", Action("cluster.key.delete")),
    ("PUT", "/repositories/{name}", Action("cluster.repository.put")),
    ("POST", "/migrate/inspect", Reads),
    ("POST", "/migrate", Action("cluster.migrate.start")),
    ("POST", "/browser-keys", Action("cluster.browser_key.create")),
    ("DELETE", "/browser-keys/{key}", Action("cluster.browser_key.revoke")),
    ("POST", "/browser-keys/{key}/rotate", Action("cluster.browser_key.rotate")),
    ("POST", "/browser-keys/from-parent", Action("cluster.browser_key.copy")),
    ("POST", "/browser-keys/from-parent/prune", Action("cluster.browser_key.prune")),
    ("POST", "/alerts", Action("cluster.alert.create")),
    ("DELETE", "/alerts/{rule}", Action("cluster.alert.delete")),
    ("POST", "/alerts/{rule}/test", Action("cluster.alert.test")),
    ("PUT", "/remotes/{alias}", Action("cluster.remote.link")),
    ("DELETE", "/remotes/{alias}", Action("cluster.remote.unlink")),
    ("PUT", "/indices/{index}", Action("cluster.index.create")),
    ("DELETE", "/indices/{index}", Action("cluster.index.delete")),
    ("PUT", "/indices/{index}/mapping", Action("cluster.index.mapping.set")),
    ("PUT", "/indices/{index}/settings", Action("cluster.index.settings.set")),
    ("POST", "/indices/{index}/explain/{doc}", Reads),
    ("PUT", "/synonyms/{set}", Action("cluster.synonyms.put")),
    ("DELETE", "/synonyms/{set}", Action("cluster.synonyms.delete")),
    ("PUT", "/synonyms/{set}/{rule}", Action("cluster.synonyms.rule.put")),
    ("DELETE", "/synonyms/{set}/{rule}", Action("cluster.synonyms.rule.delete")),
    ("PUT", "/judgments/{name}", Action("cluster.judgments.put")),
    ("DELETE", "/judgments/{name}", Action("cluster.judgments.delete")),
    ("POST", "/judgments/{name}/_from_clicks", Action("cluster.judgments.from_clicks")),
    ("PUT", "/query_rules/{ruleset}", Action("cluster.query_rules.put")),
    ("DELETE", "/query_rules/{ruleset}", Action("cluster.query_rules.delete")),
    ("POST", "/query_rules/{ruleset}/test", Reads),
    ("POST", "/indices/{index}/refresh", Action("cluster.index.refresh")),
    ("POST", "/indices/{index}/analyze", Reads),
    ("POST", "/indices/{index}/search", Reads),
    ("POST", "/esql", Reads),
    ("POST", "/indices/{index}/esql", Reads),
    ("POST", "/indices/{index}/docs", Action("cluster.doc.create")),
    ("PUT", "/indices/{index}/docs/{doc}", Action("cluster.doc.put")),
    ("DELETE", "/indices/{index}/docs/{doc}", Action("cluster.doc.delete")),
    ("POST", "/indices/{index}/bulk", Action("cluster.index.bulk")),
    ("POST", "/indices/{index}/delete_by_query", Action("cluster.index.delete_by_query")),
    ("POST", "/indices/{index}/update_by_query", Action("cluster.index.update_by_query")),
    ("POST", "/indices/{index}/evaluate", Reads),
    ("POST", "/indices/{index}/suggestions/rebuild", Action("cluster.suggestions.rebuild")),
    ("POST", "/saved-searches", Action("cluster.saved_search.create")),
    ("PUT", "/saved-searches/{search}", Action("cluster.saved_search.update")),
    ("DELETE", "/saved-searches/{search}", Action("cluster.saved_search.delete")),
    ("POST", "/site-verifications", Action("cluster.site_verification.start")),
    ("DELETE", "/site-verifications/{site}", Action("cluster.site_verification.delete")),
    ("POST", "/site-verifications/{site}/check", Action("cluster.site_verification.check")),
    ("POST", "/crawl-test", Reads),
    ("POST", "/chat/{profile}", Reads),
];

/// The action of a route that changes something and has no row in [`ROUTES`] (a debug build
/// panics instead): its entry still names the route's pattern.
pub const UNKNOWN: &str = "cluster.unknown";

/// The action of a refused request that only reads.
pub const READ: &str = "cluster.read";

/// A cluster made, in the new cluster's own log (`POST /v1/search/clusters`, which names no
/// cluster in its path).
pub const CREATE: &str = "cluster.create";

/// A `PATCH` that set the IP allowlist: an entry of its own beside `cluster.settings.set`.
pub const ALLOWLIST_SET: &str = "cluster.allowlist.set";

/// Managing a cluster, and roll's own records about it: not requests to the cluster's API on
/// the caller's behalf, so its IP allowlist doesn't decide them. Each is a pattern past the
/// cluster, with everything under it.
/// Branching isn't one: a branch is a copy of the cluster's data, so the parent's list decides it.
/// Nor is a reset: it puts a copy's data in the cluster, so the cluster's list and the copy's
/// decide it.
const MANAGEMENT: &[&str] = &["/password", "/unload", "/restore", "/usage", "/metrics", "/audit", "/keys", "/browser-keys", "/remotes", "/alerts", "/site-verifications"];

/// The pattern past the cluster (`/keys/{key}` of `/v1/search/clusters/{id}/keys/{key}`).
fn tail(pattern: &str) -> Option<&str> {
    pattern.strip_prefix("/v1/search/clusters/{id}")
}

/// Whether a route's calls to the cluster are the caller's own request, which the cluster's IP
/// allowlist decides and whose entries name the caller's address: everything but managing the
/// cluster ([`MANAGEMENT`], and the cluster's own route). A route nobody listed is one.
pub fn relayed(pattern: &str) -> bool {
    match tail(pattern) {
        Some("") | None => false,
        Some(t) => !MANAGEMENT.iter().any(|m| t.strip_prefix(m).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))),
    }
}

/// What a route does ([`ROUTES`]); `None` for a read (`GET`, `HEAD`) and for a route nobody
/// listed, which the test below keeps from happening.
pub fn does(method: &Method, pattern: &str) -> Option<Does> {
    let t = tail(pattern)?;
    ROUTES.iter().find(|(m, p, _)| *m == method.as_str() && *p == t).map(|(_, _, d)| *d)
}

/// The route's own parameters past the cluster, by name: which index, which key, which rule.
/// Names and ids only, cut to [`MAX_PARAM`].
pub fn params(pattern: &str, path: &str) -> Option<Value> {
    let mut out = serde_json::Map::new();
    for (p, v) in pattern.split('/').zip(path.split('/')) {
        let Some(name) = p.strip_prefix('{').and_then(|p| p.strip_suffix('}')) else { continue };
        if name == "id" {
            continue;
        }
        let v = urlencoding::decode(v).map(|v| v.into_owned()).unwrap_or_else(|_| v.to_string());
        let mut end = v.len().min(MAX_PARAM);
        while !v.is_char_boundary(end) {
            end -= 1;
        }
        out.insert(name.to_string(), json!(v[..end]));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Where a cluster's entries are kept now.
pub enum Kept<'a> {
    /// Under its name.
    Live(&'a SearchCluster),
    /// With a deleted cluster's storage (`stored_as`).
    Deleted(&'a SearchCluster, &'a str),
    /// Nowhere: purged with its delete. The operator's log has it.
    Gone(&'a SearchCluster),
}

/// What a finished request was, for [`record`].
pub struct Finished<'a> {
    pub method: &'a str,
    /// The route's pattern.
    pub route: &'a str,
    /// The path as sent, for the route's own parameters ([`params`]).
    pub path: &'a str,
    /// The route's action; `None` for a read, which is recorded only when it was refused.
    pub action: Option<&'static str>,
    pub outcome: Outcome,
    pub status: u16,
}

/// Records a finished request in its cluster's audit log and the operator's: one entry per
/// thing it did (what the handler [`note`]d, else the route's action). A refused read is
/// coalesced with the caller's others ([`REFUSED_WINDOW`]).
pub async fn record(control: &crate::Control, via: &Via, kept: Kept<'_>, f: Finished<'_>) {
    if via.elsewhere.load(Ordering::Relaxed) {
        return;
    }
    let noted = std::mem::take(&mut *via.noted.lock());
    let events: Vec<(&'static str, Option<Value>)> = match (f.action, noted.is_empty() || f.outcome != Outcome::Success) {
        // A request that failed did none of what it meant to: one entry, the route's.
        (Some(a), true) => vec![(a, noted.into_iter().find(|(n, _)| *n == a).and_then(|(_, d)| d))],
        (Some(_), false) => noted,
        (None, _) if f.outcome == Outcome::Refused => {
            if !first_refusal(control, via, &kept, &f) {
                return;
            }
            vec![(READ, None)]
        }
        (None, _) => return,
    };
    write(control, via, &kept, &f, events).await;
}

/// Whether a refused read is the first from its caller, token, address and route in a while, to
/// be recorded; the next ones in the window are counted, and at its end their count is an entry.
fn first_refusal(control: &crate::Control, via: &Via, kept: &Kept<'_>, f: &Finished<'_>) -> bool {
    let Kept::Live(c) = kept else { return true };
    let key = (c.id.clone(), via.actor.clone(), via.token.clone(), via.address, f.route.to_string());
    {
        let mut waiting = control.refusals.0.lock();
        if let Some(w) = waiting.get_mut(&key) {
            w.repeated += 1;
            return false;
        }
        let w = Waiting { via: via.again(), cluster: (*c).clone(), method: f.method.to_string(), path: f.path.to_string(), status: f.status, repeated: 0 };
        waiting.insert(key.clone(), w);
    }
    let me = control.me.get().cloned().unwrap_or_default();
    let window = control.cfg.refused_window;
    tokio::spawn(async move {
        tokio::time::sleep(window).await;
        if let Some(control) = me.upgrade() {
            let w = control.refusals.0.lock().remove(&key);
            if let Some(w) = w {
                write_repeated(&control, &key.4, w).await;
            }
        }
    });
    true
}

/// The entry of a window's refused reads after its first, if there were any.
async fn write_repeated(control: &crate::Control, route: &str, w: Waiting) {
    if w.repeated == 0 {
        return;
    }
    let f = Finished { method: &w.method, route, path: &w.path, action: None, outcome: Outcome::Refused, status: w.status };
    write(control, &w.via, &Kept::Live(&w.cluster), &f, vec![(READ, Some(json!({ "repeated": w.repeated })))]).await;
}

/// Writes the counts of every window still open (a stop, before the node's last audit flush).
pub(crate) async fn flush_refusals(control: &crate::Control) {
    let open: Vec<(RefusalKey, Waiting)> = control.refusals.0.lock().drain().collect();
    for (key, w) in open {
        write_repeated(control, &key.4, w).await;
    }
}

/// Writes a finished request's entries: the cluster's log, the operator's and roll's own.
async fn write(control: &crate::Control, via: &Via, kept: &Kept<'_>, f: &Finished<'_>, events: Vec<(&'static str, Option<Value>)>) {
    let named = params(f.route, f.path);
    let address = via.address.map(|a| a.to_string());
    let (c, under) = match kept {
        Kept::Live(c) => (*c, Some(c.name.as_str())),
        Kept::Deleted(c, stored_as) => (*c, Some(*stored_as)),
        Kept::Gone(c) => (*c, None),
    };
    let dialect = crate::control::dialect(&c.flavor).unwrap_or(search_es::Dialect::Elasticsearch);
    for (action, detail) in events {
        // The route's parameters and what the handler named, in one object.
        let detail = match (named.clone(), detail) {
            (Some(Value::Object(mut n)), Some(Value::Object(d))) => {
                n.extend(d);
                Some(Value::Object(n))
            }
            (n, d) => d.or(n),
        };
        // A console request answered 200 by roll whatever the cluster said: the cluster's own
        // status decides how it ended.
        let outcome = match detail.as_ref().and_then(|d| d["answered"].as_u64()) {
            Some(401 | 403) if f.outcome == Outcome::Success => Outcome::Refused,
            Some(400..) if f.outcome == Outcome::Success => Outcome::Failure,
            _ => f.outcome,
        };
        let ev = ControlEvent {
            action,
            actor: &via.actor,
            actor_name: via.actor_name.as_deref(),
            token: via.token.as_deref(),
            address: address.as_deref(),
            method: f.method,
            route: f.route,
            outcome,
            status: f.status,
            detail: detail.as_ref(),
        };
        // The operator's log: what outlives the cluster's data. Never the detail (a tenant's
        // index names and paths).
        tracing::info!(target: "roll::search::audit", cluster = %c.id, name = %c.name, action, actor = %via.actor, address = address.as_deref().unwrap_or("-"), method = f.method, route = f.route, outcome = outcome.as_str(), status = f.status, "search audit");
        if let Some(under) = under {
            control.node.audit_control(under, &c.name, dialect, Some(&c.id), &ev);
        }
        // The same entry in roll's own audit log and its sinks, a deleted cluster's included.
        let mut e = roll_auth::ProductEvent::new("search", action).resource(&c.id).route(f.route);
        if let Some(d) = detail {
            e = e.detail(d);
        }
        via.audit.record(match outcome {
            Outcome::Success => e,
            Outcome::Failure => e.failed(),
            Outcome::Refused => e.refused(),
        });
    }
    // A deleted cluster's entry is written now, before a purge can take its storage; the rest go
    // with the node's next batch, loaded cluster or not.
    if let Kept::Deleted(_, stored_as) = kept {
        control.node.audit.write_now(stored_as).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The routes `api.rs`'s router mounts under a cluster, as `(method, pattern past the
    /// cluster)`: its body with whitespace collapsed, so a call split over lines counts too.
    fn mounted() -> Vec<(String, String)> {
        let src = include_str!("api.rs");
        let start = src.find("pub fn router(").expect("api.rs's router");
        let body: String = src[start..start + src[start..].find("\n}\n").expect("its end")].split_whitespace().collect::<Vec<_>>().join(" ");
        let mut out = Vec::new();
        for call in body.split(".route(").skip(1).filter(|c| c.starts_with("\"/v1/search/clusters/{id}")) {
            let (pattern, handlers) = call[1..].split_once("\", ").expect("a route's pattern, then its handlers");
            let handlers = handlers.split(".route(").next().unwrap_or(handlers);
            for (word, method) in [("get(", "GET"), ("post(", "POST"), ("put(", "PUT"), ("patch(", "PATCH"), ("delete(", "DELETE")] {
                // `get(a).put(b)`, `axum::routing::put(a)`: the word after a `.`, a `:` or at the start.
                let named = handlers.match_indices(word).any(|(i, _)| i == 0 || matches!(handlers.as_bytes()[i - 1], b'.' | b':'));
                if named {
                    out.push((method.to_string(), tail(pattern).expect("under a cluster").to_string()));
                }
            }
        }
        out
    }

    #[test]
    fn every_route_that_isnt_a_get_says_what_it_does() {
        let mounted = mounted();
        assert!(mounted.len() > 80, "api.rs's routes weren't read: {}", mounted.len());
        for (method, t) in mounted.iter().filter(|(m, _)| m != "GET") {
            assert!(ROUTES.iter().any(|(m, p, _)| m == method && p == t), "{method} /v1/search/clusters/{{id}}{t} has no row in audit::ROUTES: name its action, or say it only reads");
        }
        for (m, p, _) in ROUTES {
            assert!(mounted.iter().any(|(mm, t)| mm == m && t == p), "audit::ROUTES names {m} …{p}, which api.rs doesn't mount");
        }
        let mut names: Vec<&str> = ROUTES.iter().filter_map(|(_, _, d)| if let Action(a) = d { Some(*a) } else { None }).collect();
        let all = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all, "two routes share an action name");
    }

    #[test]
    fn managing_a_cluster_isnt_relayed_and_the_rest_is() {
        for p in ["", "/keys", "/keys/{key}", "/browser-keys/{key}/rotate", "/audit", "/password", "/restore"] {
            assert!(!relayed(&format!("/v1/search/clusters/{{id}}{p}")), "{p}");
        }
        // `/keysmith` isn't under `/keys`; a route nobody listed is the caller's request.
        // A reset puts a copy's data in the cluster: decided as a branch is.
        for p in ["/request", "/branches", "/reset", "/indices", "/indices/{index}/search", "/esql", "/slowlog", "/analytics", "/keysmith", "/something-new"] {
            assert!(relayed(&format!("/v1/search/clusters/{{id}}{p}")), "{p}");
        }
        assert_eq!(params("/v1/search/clusters/{id}/indices/{index}/docs/{doc}", "/v1/search/clusters/srch_1/indices/logs%2Da/docs/7"), Some(json!({"index": "logs-a", "doc": "7"})));
        assert_eq!(params("/v1/search/clusters/{id}", "/v1/search/clusters/srch_1"), None);
    }
}
