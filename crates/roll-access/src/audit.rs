//! People's and products' rows in the audit log (docs/permissions.md, "Audit").
//!
//! - **A person's state-changing request** (`source: "session"`): one row, allowed or refused.
//!   Their memberships decide a member product's routes ([`crate::evaluate`]'s session path), and
//!   that decision is the row; everything else a person's session reaches (an admin's requests,
//!   roll code, a route the gate refuses them) is only watched here ([`witness`]): who, the route,
//!   what the catalogue says it's about, how it ended. Never a body, a query or a header.
//! - **A product's own event** (`source: "product"`, [`Products`]): what it did for a request, by
//!   whoever the gate says the request is.
//!
//! Reads aren't rows (a dashboard page is dozens of them), and neither are accounts' routes
//! (roll-accounts records its own, docs/accounts.md "Audit"), a successful change to tokens and
//! access (`api::audit_changes` has it as `source: "access"`), nor the MCP envelope (each tool
//! call is a row).

use crate::evaluate::{client_ip, client_name, describe, percent_decode, target};
use crate::store::AuditEvent;
use crate::{Access, catalog, new_id, redact};
use axum::extract::{MatchedPath, OriginalUri, RawPathParams, Request};
use axum::http::{Method, header};
use axum::middleware::Next;
use axum::response::Response;
use roll_auth::{Actor, EventOutcome, ProductEvent, SignedIn};
use roll_net::said::method_name;
use serde_json::{Map, Value, json};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

/// A row for this node's batching writer ([`crate::store::Store::queue_audit`]); when its queue is
/// full, the request writes its own row and waits for it ([`crate::store::Store::audit`]: for room
/// in the queue, if the database refuses it too). Nothing is dropped, and what a node holds stays
/// bounded: past the queue, requests wait.
pub(crate) fn write(access: &Arc<Access>, e: AuditEvent) {
    if let Some(e) = access.store.queue_audit(e) {
        match tokio::runtime::Handle::try_current() {
            Ok(rt) if rt.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => steps::aside(|| access.store.audit(&e)),
            Ok(rt) => {
                let access = access.clone();
                drop(rt.spawn_blocking(move || access.store.audit(&e)));
            }
            Err(_) => access.store.audit(&e),
        }
    }
}

/// How a forward to another node names the person whose request the first node logs: the next
/// node's gate sees it signed ([`roll_cluster::Forwarded::decided`]) and writes no second row. No
/// grant's id starts so.
pub(crate) fn hop(user: &str) -> String {
    format!("{}{user}", roll_auth::ActAsPerson::HOP)
}

/// The person a session's row is by.
#[derive(Clone, Debug)]
pub(crate) struct By {
    pub user: String,
    pub handle: Option<String>,
    /// The session's public id (`ses_…`); none when roll acts for them without one.
    pub session: Option<String>,
}

impl By {
    /// Whose row `req` is, when it's one: a request that changes something, not yet logged by the
    /// node that sent it here.
    pub(crate) fn of(req: &Request, person: &SignedIn) -> Option<By> {
        if matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) {
            return None;
        }
        let logged = hop(&person.user);
        if req.extensions().get::<roll_cluster::Forwarded>().is_some_and(|f| f.decided.as_deref() == Some(logged.as_str())) {
            return None;
        }
        Some(By { user: person.user.clone(), handle: Some(person.handle.clone()).filter(|h| !h.is_empty()), session: Some(person.session.clone()).filter(|s| s.starts_with("ses_")) })
    }
}

/// One request of a person's, as its row.
pub(crate) struct SessionRow<'a> {
    pub by: &'a By,
    pub method: &'a str,
    pub route: &'a str,
    pub product: Option<&'a str>,
    pub action: Option<&'a str>,
    pub resource: Option<String>,
    pub decision: &'a str,
    pub status: u16,
    /// What a token's row holds for the same request (a pinned tool's name), already safe to keep.
    pub args: Option<&'a Value>,
    pub ip: Option<IpAddr>,
    pub started: Instant,
    pub client: Option<&'a str>,
}

impl SessionRow<'_> {
    pub(crate) fn event(self) -> AuditEvent {
        let mut args = match self.args {
            Some(Value::Object(o)) => o.clone(),
            _ => Map::new(),
        };
        if let Some(s) = &self.by.session {
            args.insert("session".into(), json!(s));
        }
        AuditEvent {
            id: new_id("aud"),
            at: code_sql::now_ms(),
            // Not a token's: who did it, where the audit page shows a token's name.
            grant_id: None,
            grant_name: self.by.handle.clone(),
            source: "session".into(),
            tool: None,
            method: method_name(self.method).into(),
            route: self.route.to_string(),
            product: self.product.map(str::to_string),
            action: self.action.map(str::to_string),
            resource: self.resource,
            decision: self.decision.to_string(),
            approval: None,
            status: self.status,
            args: (!args.is_empty()).then_some(Value::Object(args)),
            ip: self.ip.map(|i| i.to_string()),
            duration_ms: self.started.elapsed().as_millis() as i64,
            client: self.client.map(str::to_string),
            user: Some(self.by.user.clone()),
            connection: None,
            rule: None,
            outcome: None,
        }
    }
}

async fn answer(req: Request, next: Next, refused: Option<Response>) -> Response {
    match refused {
        Some(r) => r,
        None => next.run(req).await,
    }
}

/// A person's state-changing request that no membership decides (`roll_auth::Authorizer::witness`):
/// answered as given (`refused`: the gate's own answer), and one audit row once it is.
pub(crate) async fn witness(access: Arc<Access>, req: Request, next: Next, refused: Option<Response>) -> Response {
    let route = req.extensions().get::<MatchedPath>().map_or_else(|| "unmatched".to_string(), |m| m.as_str().to_string());
    // Accounts' routes are roll-accounts' events; the MCP envelope's calls are each a row; a dry
    // run changes nothing.
    let others = route == "/v1/accounts" || route.starts_with("/v1/accounts/") || route == "/v1/mcp" || route == "/v1/access/check";
    let by = match req.extensions().get::<SignedIn>() {
        Some(person) if !others => By::of(&req, person),
        _ => None,
    };
    let Some(by) = by else { return answer(req, next, refused).await };
    let started = Instant::now();
    let method = req.method().as_str().to_string();
    let ip = client_ip(&req, &access.config);
    let client = req.headers().get(header::USER_AGENT).and_then(|v| v.to_str().ok()).and_then(client_name);
    let original = req.extensions().get::<OriginalUri>().map_or_else(|| req.uri().clone(), |o| o.0.clone());
    let (mut parts, body) = req.into_parts();
    // What the route is about, as the catalogue has it for tokens: its product, the action its
    // method takes (one a body decides isn't read here: no body is; what a body only names beside
    // it, `names_own`, leaves the action as it is), and the resource its path
    // names, resolved as a token's would be so `?resource=` finds both.
    let mut about: (Option<&'static str>, Option<&'static str>, Option<String>) = (None, None, None);
    let mut logged_route = route.clone();
    if let Some(found) = catalog::find(&method, &route, original.path()) {
        let row = found.row;
        let params: Vec<(String, String)> = match found.params {
            Some(p) => {
                logged_route = row.route.to_string();
                p
            }
            None => {
                use axum::extract::FromRequestParts;
                match RawPathParams::from_request_parts(&mut parts, &()).await {
                    Ok(p) => p.iter().map(|(k, v)| (k.to_string(), percent_decode(v))).collect(),
                    Err(_) => Vec::new(),
                }
            }
        };
        let action = ((!row.needs_body() || row.names_own()) && matches!(row.act, catalog::Act::Is(_) | catalog::Act::ByMethod | catalog::Act::ProductionIf(_))).then(|| row.action_with(&method, &params, None, &parts.headers).as_str());
        let (a, path, query, headers) = (access.clone(), original.path().to_string(), original.query().map(str::to_string), parts.headers.clone());
        let resource = tokio::task::spawn_blocking(move || describe(&target(&a, row, &path, &params, query.as_deref(), &headers, None, false))).await.ok().flatten();
        about = (Some(row.product), action, resource);
    }
    // Sent on to another node, it's logged here: that node writes no row of its own.
    parts.extensions.insert(roll_cluster::Decided(hop(&by.user)));
    let decision = if refused.is_some() { "deny" } else { "allow" };
    let res = answer(Request::from_parts(parts, body), next, refused).await;
    // A change to tokens and access that worked is `api::audit_changes`' row already.
    if (logged_route == "/v1/access" || logged_route.starts_with("/v1/access/")) && res.status().is_success() {
        return res;
    }
    let row = SessionRow { by: &by, method: &method, route: &logged_route, product: about.0, action: about.1, resource: about.2, decision, status: res.status().as_u16(), args: None, ip, started, client: client.as_deref() };
    write(&access, row.event());
    res
}

/// At most this many names in one row ([`names`]).
pub(crate) const MAX_NAMES: usize = 50;

/// What a batch named, each once, as its one row keeps them (`args`): the first
/// [`MAX_NAMES`], and how many `more` there were.
pub(crate) fn names(row: &catalog::Row, mut all: Vec<String>) -> Value {
    let more = all.len().saturating_sub(MAX_NAMES);
    all.truncate(MAX_NAMES);
    let mut out = json!({ "names": all.into_iter().map(|r| redact::resource(Some(row), r)).collect::<Vec<_>>() });
    if more > 0 {
        out["more"] = json!(more);
    }
    out
}

/// Products' own events ([`roll_auth::Audit`]) in the audit log, `source: "product"`: rolld hands
/// this to the gate (`Gate::set_audit`), so every product's handlers reach it from their request.
pub struct Products(pub Arc<Access>);

impl roll_auth::AuditLog for Products {
    fn record(&self, by: &Actor, e: ProductEvent) {
        let mut args = Map::new();
        if let Some(s) = &by.session {
            args.insert("session".into(), json!(s));
        }
        // A detail never holds a secret; a field named like one is replaced all the same, as an
        // MCP call's arguments are, and one too large is dropped whole (never cut mid-value).
        if let Some(d) = &e.detail {
            let d = redact::value(d, e.product);
            match serde_json::to_string(&d) {
                Ok(s) if s.len() <= ProductEvent::MAX_DETAIL => drop(args.insert("detail".into(), d)),
                _ => drop(args.insert("detail_dropped".into(), json!(format!("over {} bytes", ProductEvent::MAX_DETAIL)))),
            }
        }
        // As a request's row reads: done is allowed, a refusal is a deny, a failure was allowed
        // and failed.
        let (decision, status) = match e.outcome {
            EventOutcome::Done => ("allow", 200),
            EventOutcome::Refused => ("deny", 403),
            EventOutcome::Failed => ("allow", 500),
        };
        let row = AuditEvent {
            id: new_id("aud"),
            at: code_sql::now_ms(),
            grant_id: by.grant.as_ref().map(|g| g.0.to_string()),
            // A token's name; else the person's handle, where the audit page shows who.
            grant_name: by.grant.as_ref().map(|g| g.1.to_string()).or_else(|| by.handle.clone()),
            source: "product".into(),
            tool: None,
            method: by.method.as_ref().map_or_else(|| "-".to_string(), |m| method_name(m.as_str()).to_string()),
            route: e.route.or_else(|| by.route.clone()).unwrap_or_default(),
            product: Some(e.product.to_string()),
            action: Some(e.action),
            resource: e.resource,
            decision: decision.into(),
            approval: by.approval.as_ref().map(|a| a.to_string()),
            status,
            args: (!args.is_empty()).then_some(Value::Object(args)),
            ip: by.ip.map(|i| i.to_string()),
            duration_ms: 0,
            client: None,
            user: by.user.clone(),
            connection: by.connection.as_deref().map(str::to_string),
            rule: None,
            outcome: None,
        };
        write(&self.0, row);
    }
}
