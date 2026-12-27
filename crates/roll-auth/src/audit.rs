//! Products' own events in roll's audit log (docs/permissions.md, "Audit"): what a product did
//! for a request, in words the gate can't know (`cluster.delete`, `ip_allow.set`), written to the
//! same log, filters and SIEM sinks as every token's request.
//!
//! A handler takes [`Audit::on`] its request's extensions and calls [`Audit::record`]:
//!
//! ```ignore
//! async fn delete_cluster(ext: Extensions, Path(id): Path<String>) -> Result<StatusCode> {
//!     let audit = roll_auth::Audit::on(&ext);
//!     clusters.delete(&id).await?;
//!     audit.record(roll_auth::ProductEvent::new("search", "cluster.delete").resource(&id));
//!     Ok(StatusCode::NO_CONTENT)
//! }
//! ```
//!
//! Who did it is never the product's to say: [`Actor`] is read from what the gate left in the
//! request (the grant, the person, the client's address), so an event can't be attributed to
//! anyone else. Where no log is wired (a product's own tests, a router without roll's gate),
//! recording does nothing.

use crate::{Approved, ClientIp, Grant, GrantKind, Operator, SignedIn};
use axum::extract::MatchedPath;
use axum::http::{Extensions, Method};
use serde_json::Value;
use std::net::IpAddr;
use std::sync::Arc;

/// How what a [`ProductEvent`] tells of ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EventOutcome {
    /// It happened.
    #[default]
    Done,
    /// The product refused it (a rule of its own: a cap, a state it can't be done in).
    Refused,
    /// It was tried and failed.
    Failed,
}

/// One thing a product did, for the audit log. Never a secret: `detail` holds names, ids, counts
/// and what changed in words (`{"added": 2, "removed": 1}`), never a value, password, key or token.
#[derive(Clone, Debug, PartialEq)]
pub struct ProductEvent {
    /// The product, as [`crate::scope::PRODUCTS`] names it.
    pub product: &'static str,
    /// What happened, as `<thing>.<verb>`: `cluster.delete`, `ip_allow.set`, `password.rotate`.
    pub action: String,
    /// The resource it's about, by the product's id (what `?resource=` finds).
    pub resource: Option<String>,
    /// The route pattern, when it isn't the request's own (never a path).
    pub route: Option<String>,
    pub outcome: EventOutcome,
    /// What else matters, at most [`ProductEvent::MAX_DETAIL`] bytes as JSON (more is dropped
    /// whole, and the row says so).
    pub detail: Option<Value>,
}

impl ProductEvent {
    /// The most a `detail` may be, as JSON.
    pub const MAX_DETAIL: usize = 4096;

    pub fn new(product: &'static str, action: impl Into<String>) -> ProductEvent {
        ProductEvent { product, action: action.into(), resource: None, route: None, outcome: EventOutcome::Done, detail: None }
    }

    pub fn resource(mut self, id: impl Into<String>) -> ProductEvent {
        self.resource = Some(id.into());
        self
    }

    pub fn route(mut self, pattern: impl Into<String>) -> ProductEvent {
        self.route = Some(pattern.into());
        self
    }

    pub fn detail(mut self, detail: Value) -> ProductEvent {
        self.detail = Some(detail);
        self
    }

    pub fn refused(mut self) -> ProductEvent {
        self.outcome = EventOutcome::Refused;
        self
    }

    pub fn failed(mut self) -> ProductEvent {
        self.outcome = EventOutcome::Failed;
        self
    }
}

/// Who a request is, as the gate left it in the request's extensions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Actor {
    /// The token or connection that made it (`tok_…`) and its name. None for a person's session
    /// and for the operator's token.
    pub grant: Option<(Arc<str>, Arc<str>)>,
    /// The person (`usr_…`): signed in, or whose own token it is.
    pub user: Option<String>,
    pub handle: Option<String>,
    /// Their session's public id (`ses_…`), when a session made it. Never its cookie.
    pub session: Option<String>,
    /// The operator's token made it (or an open daemon took it): no grant and no person.
    pub operator: bool,
    pub ip: Option<IpAddr>,
    /// The approval that let it run (`apr_…`).
    pub approval: Option<Arc<str>>,
    /// The request's method and route pattern, as the gate saw them.
    pub method: Option<Method>,
    pub route: Option<String>,
    /// The MCP connection a tool call came on ([`McpConnection`]).
    pub connection: Option<Arc<str>>,
}

/// On a request roll's MCP server makes for a tool call: the connection the call came on
/// (`conn_…`, docs/mcp.md "Sessions"), so a product's event for it is that session's row too. An
/// opaque label, never a credential.
#[derive(Clone, Debug)]
pub struct McpConnection(pub Arc<str>);

impl Actor {
    pub fn of(ext: &Extensions) -> Actor {
        let grant = Grant::on(ext);
        let signed_in = ext.get::<SignedIn>();
        // A session's grant is the person's memberships (its id is the session's), not a token.
        let token = grant.filter(|g| g.kind != GrantKind::Session);
        let session = match (token, grant, signed_in) {
            // A person's own token: its `SignedIn` names the token where a session goes.
            (Some(_), _, _) => None,
            (None, Some(g), _) => Some(g.id.to_string()),
            (None, None, Some(s)) => Some(s.session.clone()),
            (None, None, None) => None,
        }
        .filter(|s| s.starts_with("ses_"));
        Actor {
            grant: token.map(|g| (g.id.clone(), g.name.clone())),
            user: signed_in.map(|s| s.user.clone()).or_else(|| grant.and_then(|g| g.user.as_deref().map(str::to_string))),
            handle: signed_in.map(|s| s.handle.clone()).filter(|h| !h.is_empty()),
            session,
            operator: grant.is_none() && signed_in.is_none() && Operator::on(ext),
            ip: ext.get::<ClientIp>().map(|c| c.0),
            approval: Approved::on(ext).map(|a| a.id.clone()),
            method: ext.get::<AuditTo>().and_then(|t| t.method.clone()),
            route: ext.get::<MatchedPath>().map(|m| m.as_str().to_string()),
            connection: ext.get::<McpConnection>().map(|c| c.0.clone()),
        }
    }
}

/// Where products' events go (rolld: roll-access's audit log, `source: "product"`). `record`
/// returns at once: it queues the row, and never waits on the database.
pub trait AuditLog: Send + Sync + 'static {
    fn record(&self, by: &Actor, e: ProductEvent);
}

/// In every request the gate saw: the log its product's events go to. Set by the gate
/// ([`crate::Gate::set_audit`]); a product's own tests put a log of theirs there
/// (`.layer(Extension(AuditTo::new(log)))`) to read what a handler recorded.
#[derive(Clone)]
pub struct AuditTo {
    pub log: Arc<dyn AuditLog>,
    /// The request's method, for the row.
    pub method: Option<Method>,
}

impl AuditTo {
    pub fn new(log: Arc<dyn AuditLog>) -> AuditTo {
        AuditTo { log, method: None }
    }
}

/// The id (`aud_…`) the request's own audit row will have, in its extensions: put there by
/// whoever writes that row (rolld's gate, for a token's request and a person's that changes
/// something; roll's MCP server, for a call of the operator's) before the route runs, so what a
/// product keeps about the request (the MCP gateway's recordings) can name its row. Absent where
/// no row is written for the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditRow(pub String);

/// How a request ended, when its HTTP status doesn't say (an upstream MCP server's tool answered an
/// error, in an answer that is a 200): a short code of roll's own, put on the **response's**
/// extensions by the route. The gate keeps it in the request's audit row (`outcome`). Never what
/// somebody else wrote: not an upstream's code, nor its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome(pub String);

impl Outcome {
    /// The most a code may be, in bytes.
    pub const MAX: usize = 64;

    /// The code, when it is one: `a-z` and `_`.
    pub fn code(&self) -> Option<&str> {
        let ok = !self.0.is_empty() && self.0.len() <= Outcome::MAX && self.0.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
        ok.then_some(self.0.as_str())
    }
}

/// A grant's request to roll's MCP server whose own row (`POST /v1/mcp`) the gate would write, in
/// its extensions with that row's id. When the request is one tool call, the MCP server takes it
/// ([`EnvelopeRow::take`]) and the gate writes no row of its own: the call's requests through the
/// gate each write theirs, naming the tool, so a call is one row, not two. A call that sent none (an
/// unknown tool, a refusal on the connection, a search of the tools) is written by the MCP server
/// under this id, naming the tool. Nothing already written changes (docs/permissions.md, "Audit").
#[derive(Clone, Debug)]
pub struct EnvelopeRow(std::sync::Arc<EnvelopeState>);

#[derive(Debug)]
struct EnvelopeState {
    id: String,
    taken: std::sync::atomic::AtomicBool,
    sent: std::sync::atomic::AtomicUsize,
}

impl EnvelopeRow {
    pub fn new(id: String) -> EnvelopeRow {
        EnvelopeRow(std::sync::Arc::new(EnvelopeState { id, taken: Default::default(), sent: Default::default() }))
    }
    /// The row's id.
    pub fn id(&self) -> &str {
        &self.0.id
    }
    /// The MCP server writes the row (or the call's own rows stand for it).
    pub fn take(&self) {
        self.0.taken.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn taken(&self) -> bool {
        self.0.taken.load(std::sync::atomic::Ordering::SeqCst)
    }
    /// The call sent a request through the gate, which writes that request's row.
    pub fn sent(&self) {
        self.0.sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    /// How many it sent.
    pub fn sends(&self) -> usize {
        self.0.sent.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A request's way into the audit log: who it is, and where events go. Taken from the request's
/// extensions at the start of a handler and kept for as long as the handler runs (it's `Clone`,
/// `Send` and `'static`: a task the handler spawns may record too).
#[derive(Clone)]
pub struct Audit {
    log: Option<Arc<dyn AuditLog>>,
    by: Actor,
}

impl Audit {
    pub fn on(ext: &Extensions) -> Audit {
        Audit { log: ext.get::<AuditTo>().map(|t| t.log.clone()), by: Actor::of(ext) }
    }

    /// Put `e` in the audit log, by this request's caller. Nothing where no log is wired.
    pub fn record(&self, e: ProductEvent) {
        if let Some(log) = &self.log {
            log.record(&self.by, e);
        }
    }

    /// Who the request is.
    pub fn by(&self) -> &Actor {
        &self.by
    }
}

impl std::fmt::Debug for Audit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Audit").field("by", &self.by).field("wired", &self.log.is_some()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::Scope;

    fn grant(kind: GrantKind, id: &str, user: Option<&str>) -> Grant {
        Grant { id: id.into(), name: "ci".into(), kind, scope: Arc::new(Scope(Vec::new())), user: user.map(Into::into), ask_otherwise: false, consented: false }
    }

    fn person(session: &str) -> SignedIn {
        SignedIn { user: "usr_1".into(), handle: "ada".into(), admin: false, code_owner: None, fresh_until: 0, session: session.into() }
    }

    /// Who an event is by comes from what the gate left: a token is a grant (its person's, when
    /// it has one, and never a session), a session is its person, the operator's token neither.
    #[test]
    fn an_actor_is_who_the_gate_says() {
        let mut ext = Extensions::new();
        ext.insert(Operator);
        assert!(Actor::of(&ext).operator);

        // A person's own token: the gate's `SignedIn` carries the token's id where a session's goes.
        ext.insert(grant(GrantKind::Token, "tok_1", Some("usr_1")));
        ext.insert(person("tok_1"));
        let a = Actor::of(&ext);
        assert_eq!((a.grant.as_ref().map(|g| &*g.0), a.user.as_deref(), a.session.as_deref(), a.operator), (Some("tok_1"), Some("usr_1"), None, false));

        // A member's session, judged as a grant of their memberships.
        let mut ext = Extensions::new();
        ext.insert(grant(GrantKind::Session, "ses_9", Some("usr_1")));
        ext.insert(person("ses_9"));
        let a = Actor::of(&ext);
        assert_eq!((a.grant, a.user.as_deref(), a.handle.as_deref(), a.session.as_deref()), (None, Some("usr_1"), Some("ada"), Some("ses_9")));

        // An admin's session acts as the operator, and is still that person.
        let mut ext = Extensions::new();
        ext.insert(Operator);
        ext.insert(person("ses_2"));
        let a = Actor::of(&ext);
        assert_eq!((a.operator, a.user.as_deref(), a.session.as_deref()), (false, Some("usr_1"), Some("ses_2")));
    }
}
