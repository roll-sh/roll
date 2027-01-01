//! The one evaluator (docs/permissions.md, "Evaluation"). rolld's gate hands it every request
//! that bears a scoped token or an OAuth access token, on every route; it answers it or sends it
//! on as the operator's, with the [`roll_auth::Grant`] in its extensions.

use crate::body::{Json, decoded};
use crate::catalog::{self, EnvFrom, Row, Tgt};
use futures::StreamExt;
use crate::store::{Ask, AuditEvent, Grant, Part, REFRESH_PREFIX};
use crate::decide::{GateRequest, Subject};
use crate::{Access, Error, hash, new_id, redact};
use axum::body::Body;
use axum::extract::{MatchedPath, RawPathParams, Request};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use roll_auth::scope::{Action, Outcome, Resource, Resources, Scope, Target};
use serde_json::{Value, json};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

/// Bodies read to decide or ask about a request, at most.
/// Answers read to filter or redact, at most.
const MAX_ANSWER: usize = 64 << 20;
/// Names a request's approval when it's sent again.
pub const APPROVAL_HEADER: &str = "x-roll-approval";
/// After the grant id in a forward's signed decision ([`roll_cluster::Decided`]): it passed on a
/// person's approval of an `ask`, so the owner, which doesn't ask again, knows it was approved
/// rather than allowed (an older owner reads no grant there and decides again: it fails closed).
const ASKED: &str = ":asked";
/// Last in a forward's signed decision: the node that decided it decided an agent's call (a call
/// through roll's MCP server), so the owner holds it by the policy's agent rules too and tells its
/// product so ([`roll_auth::AgentCall`]). An older owner reads no grant there and decides again.
const AGENT: &str = ":agent";

/// A forward's signed decision for `grant`: whether it's this grant's, passed on an approval, and
/// was an agent's.
fn decided_for(d: Option<&str>, grant: &str) -> (bool, bool, bool) {
    let Some(d) = d else { return (false, false, false) };
    let (d, agent) = d.strip_suffix(AGENT).map_or((d, false), |d| (d, true));
    let (d, asked) = d.strip_suffix(ASKED).map_or((d, false), |d| (d, true));
    let ours = d == grant;
    (ours, ours && asked, ours && agent)
}

/// Whether a token's request that was let in passed on a person's approval of an `ask`, given here
/// or on the node that sent it on.
pub fn on_a_yes(ext: &axum::http::Extensions) -> bool {
    ext.get::<roll_cluster::Decided>().is_some_and(|d| d.0.strip_suffix(AGENT).unwrap_or(&d.0).ends_with(ASKED))
}

/// Names the workspace project a create goes in.
pub const PROJECT_HEADER: &str = "x-roll-project";

pub use roll_auth::mcp::McpCall;

/// On a request the gate let through to a route decided by `catalog::Act::Pinned` (a call of an
/// upstream MCP server's tool): the action it was decided as, and the pin's hash then. The
/// handler runs the call only while the pin it reads is still that one, so a review or a curated
/// action between the decision and the call never runs a tool at an action nobody decided.
#[derive(Clone)]
pub struct DecidedPin {
    pub action: Action,
    pub hash: String,
    /// The pin's resource argument then and the value the call was decided for
    /// (`upstreams::Pinned::resource_value`): the handler sends the upstream that value of that
    /// argument, or nothing.
    pub resource: Option<(String, String)>,
    /// The call's body as the gate parsed it, when it's JSON. The handler takes its `arguments`
    /// from here, never from a second parse of the bytes: what was decided is what's sent.
    pub body: Option<Arc<Json>>,
    /// The pin's argument constraint sets then (`upstreams::Curation::constraints`), which the
    /// call's arguments in `body` were checked against: the handler runs it only while they're
    /// still these.
    pub constraints: crate::constraints::Constraints,
}

/// What a client calls itself, fit for a log line: one line, no control characters, at most 120
/// characters. A hint, never a proof.
pub fn client_name(s: &str) -> Option<String> {
    // Format characters too (bidi overrides, zero-width ones): they'd reorder or hide the line.
    let format = |c: char| matches!(c, '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let clean: String = s.chars().filter(|c| !c.is_control() && !format(*c)).take(120).collect();
    let clean = clean.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

/// The evaluator, as rolld's gate wants it.
pub struct Evaluator(pub Arc<Access>);

impl roll_auth::Authorizer for Evaluator {
    fn claims(&self, token: &str) -> bool {
        roll_auth::is_grant_token(token) || token.starts_with(REFRESH_PREFIX)
    }

    fn handle(&self, req: Request, next: Next) -> Pin<Box<dyn Future<Output = Response> + Send + 'static>> {
        Box::pin(decide(self.0.clone(), req, next))
    }

    fn handle_session(&self, req: Request, next: Next) -> Pin<Box<dyn Future<Output = Response> + Send + 'static>> {
        Box::pin(decide_session(self.0.clone(), req, next))
    }

    fn witness(&self, req: Request, next: Next, refused: Option<Response>) -> Pin<Box<dyn Future<Output = Response> + Send + 'static>> {
        Box::pin(crate::audit::witness(self.0.clone(), req, next, refused))
    }

    fn handle_admin(&self, req: Request, next: Next) -> Pin<Box<dyn Future<Output = Response> + Send + 'static>> {
        Box::pin(crate::guardrails::admin(self.0.clone(), req, next))
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> crate::Result<T> + Send + 'static) -> crate::Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::Internal(e.to_string()))?
}

/// The client's address: the MCP call's, the one the first node saw (a signed hop), the forwarded
/// one behind the edge, or the peer.
pub fn client_ip(req: &Request, config: &crate::Config) -> Option<IpAddr> {
    if let Some(c) = req.extensions().get::<McpCall>() {
        return c.ip;
    }
    if let Some(roll_auth::ClientIp(ip)) = req.extensions().get::<roll_auth::ClientIp>() {
        return Some(*ip);
    }
    if let Some(f) = req.extensions().get::<roll_cluster::Forwarded>() {
        return f.client.as_deref().and_then(|c| c.parse().ok());
    }
    let peer = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip().to_canonical());
    if config.trust_forwarded_for {
        // Every X-Forwarded-For line, in order: a proxy may add its own line rather than append.
        let xff = req.headers().get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join(",");
        if !xff.is_empty()
            && let Some(ip) = forwarded_client(&xff, peer, &config.trusted_proxies)
        {
            return Some(ip);
        }
    }
    peer
}

/// The client an `X-Forwarded-For` names: only from a listed proxy (`peer` one of `trusted`), the
/// right-most entry that isn't a proxy; entries left of it are whatever the client sent. Nothing
/// listed, nothing counts (roll's edge hands the client's address over as the connection's own),
/// and an entry that doesn't parse (`ip:port`) stops the walk: the peer is the answer then.
pub fn forwarded_client(xff: &str, peer: Option<IpAddr>, trusted: &[ipnet::IpNet]) -> Option<IpAddr> {
    let is_trusted = |ip: &IpAddr| trusted.iter().any(|n| n.contains(&ip.to_canonical()));
    if trusted.is_empty() || !peer.is_some_and(|p| is_trusted(&p)) {
        return None;
    }
    let mut last = None;
    for hop in xff.split(',').map(str::trim).filter(|h| !h.is_empty()).rev() {
        let ip = hop.parse::<IpAddr>().ok()?.to_canonical();
        if !is_trusted(&ip) {
            return Some(ip);
        }
        last = Some(ip);
    }
    last
}

fn deny(status: StatusCode, code: &str, message: String, extra: Value) -> Response {
    let mut body = json!({ "error": message, "code": code });
    if let (Some(b), Value::Object(e)) = (body.as_object_mut(), extra) {
        b.extend(e);
    }
    (status, axum::Json(body)).into_response()
}

/// In a read region (docs/secrets/multi-region.md): a request this node can't decide without a
/// write its replica can't make (a decoy's use, a token on a new network, something unusual to
/// tell, an `ask`), or whose audit row it can't keep (no spool). The region's layer sends it to the
/// home as it came (`READ_ONLY_HEADER`), which decides it, writes and tells, as it always does.
pub(crate) fn to_home() -> Response {
    let mut r = (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({ "error": "this region can't decide this request: the home region does", "code": "read_only" }))).into_response();
    r.headers_mut().insert(roll_region::READ_ONLY_HEADER, HeaderValue::from_static("1"));
    r
}

fn invalid_token(access: &Access) -> Response {
    invalid_token_because(access, "the token isn't valid: it was revoked, expired, or never existed")
}

/// What an OAuth client gets once roll's policy (`oauth_clients`) leaves it out: its connection
/// isn't revoked (the policy may allow it again), it just doesn't work.
pub(crate) const CLIENT_NOT_ALLOWED: &str = "roll's policy doesn't let this client connect: an admin lists the clients that may (Connections, Rules for your team, Apps that may connect)";

/// 401 `client_changed`: a held connection's access token (docs/permissions.md, "When a client
/// changes"), naming the fields that changed and the approval its person decides. An MCP client
/// reads `invalid_token` in the challenge, so it refreshes, and its refresh is held too.
pub(crate) fn client_changed(access: &Access, g: &crate::store::Grant, approval: &crate::store::Approval) -> Response {
    let fields = g.client_changed.as_ref().map(|c| c.fields.clone()).unwrap_or_default();
    let url = access.approval_url(&approval.id);
    let mut r = deny(
        StatusCode::UNAUTHORIZED,
        "client_changed",
        format!("this connection is held: its client changed since its person consented ({}). They approve it to keep it, or deny it to revoke it, at {url}", fields.join(", ")),
        json!({ "approval": approval.id, "url": url, "changed": fields }),
    );
    let meta = format!("Bearer error=\"invalid_token\", resource_metadata=\"{}/.well-known/oauth-protected-resource/v1/mcp\"", access.config.api_url.trim_end_matches('/'));
    if let Ok(v) = HeaderValue::from_str(&meta) {
        r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    r
}

/// A held request decided again once a person approved it (docs/permissions.md, "Suspending a
/// grant"), through the one evaluator ([`Access::decide_as_gate`]): its person as the gate finds
/// them (disabled or gone: 401, as the gate answers), then the guardrails and its rules as they
/// are now. Allow, or Ask (the approval it waited on is that ask's), lets it through; a denial is
/// the gate's 403 now.
async fn decided_again(ctx: &Ctx, req: &GateRequest<'_>) -> Result<(), Box<Response>> {
    let access = &ctx.access;
    let subject = match (&ctx.grant.user, ctx.grant.kind == "session") {
        (Some(user), session) => {
            let Some(people) = access.people.get().cloned() else { return Err(Box::new(invalid_token(access))) };
            match people.person(user).await {
                Ok(Some(_)) => {}
                Ok(None) => return Err(Box::new(invalid_token(access))),
                Err(e) => {
                    tracing::warn!(error = %e, "looking up a held request's person");
                    return Err(Box::new(deny(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "accounts are unavailable; try again".into(), json!({}))));
                }
            }
            if session { Subject::Session(user.clone()) } else { Subject::Grant(ctx.grant.id.clone()) }
        }
        (None, _) => Subject::Grant(ctx.grant.id.clone()),
    };
    let d = access.decide_as_gate(subject, GateRequest { method: req.method, path: req.path, headers: req.headers, body: req.body, raw: req.raw, agent: req.agent }, code_sql::now_ms()).await.map_err(|e| Box::new(e.into_response()))?;
    match d.outcome {
        Outcome::Allow | Outcome::Ask => Ok(()),
        Outcome::Deny => {
            let mut extra = json!({});
            if let Some(g) = &d.guardrail {
                extra["guardrail"] = g.clone();
            }
            let why = d.why.unwrap_or_else(|| "the gate refuses it now".into());
            Err(Box::new(deny(StatusCode::FORBIDDEN, d.code.unwrap_or("forbidden"), format!("refused after its approval, as the gate decides it now: {why}"), extra)))
        }
    }
}

/// 401 `suspended` (docs/permissions.md, "Suspending a grant"). No `invalid_token` challenge:
/// signing in again wouldn't help, a person resumes it.
fn suspended(g: &crate::store::Grant) -> Response {
    let s = g.suspended.as_ref();
    deny(StatusCode::UNAUTHORIZED, "suspended", "this token is suspended: it's refused until someone resumes it (its page, or roll token resume)".into(), json!({ "suspended_at": s.map(|s| s.at), "why": s.map(|s| s.why.as_str()) }))
}

/// A held request's grant read again once its approval is decided: the gate's refusal when the
/// grant, or an ancestor it was exchanged from, is no longer honoured (suspended, revoked, expired
/// while the request waited). An approval never lets through what the gate would refuse now. A
/// person's session isn't a stored grant: its standing is its person's, read on the next request.
async fn still_honoured(ctx: &Ctx) -> Result<(), Box<Response>> {
    if ctx.grant.kind == "session" {
        return Ok(());
    }
    let (a, id) = (ctx.access.clone(), ctx.grant.id.clone());
    let now = code_sql::now_ms();
    let found = blocking(move || {
        let g = a.store.get(&id)?;
        let lineage = a.store.lineage_holds(&g, now)?;
        Ok::<_, crate::Error>((g, lineage))
    })
    .await;
    let refused = match found {
        Err(crate::Error::NotFound(_)) => Some(invalid_token(&ctx.access)),
        Err(e) => return Err(Box::new(e.into_response())),
        Ok((g, lineage)) => match ctx.access.standing(&g, now).map_err(|e| Box::new(e.into_response()))? {
            crate::Standing::Honoured | crate::Standing::ClientChanged if lineage => None,
            crate::Standing::Suspended => Some(suspended(&g)),
            crate::Standing::ClientNotAllowed => Some(invalid_token_because(&ctx.access, CLIENT_NOT_ALLOWED)),
            _ => Some(invalid_token(&ctx.access)),
        },
    };
    refused.map_or(Ok(()), |r| Err(Box::new(r)))
}

fn invalid_token_because(access: &Access, why: &str) -> Response {
    let mut r = deny(StatusCode::UNAUTHORIZED, "invalid_token", why.into(), json!({}));
    let meta = format!("Bearer error=\"invalid_token\", resource_metadata=\"{}/.well-known/oauth-protected-resource/v1/mcp\"", access.config.api_url.trim_end_matches('/'));
    if let Ok(v) = HeaderValue::from_str(&meta) {
        r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    r
}

/// A request's DPoP proof (its one `DPoP` header) for a token bound to `jkt`: for this method and
/// URL (roll's public API URL and the path), this token and that key. Its `jti` is remembered
/// later ([`remember_proof`]), once the grant's own request limit has counted it.
fn dpop_ok(access: &Access, req: &Request, token: &str, jkt: &str) -> Result<crate::dpop::Proof, &'static str> {
    let proof = crate::dpop::header(req.headers()).ok_or("a DPoP-bound token needs one DPoP proof (the DPoP header) with each request")?;
    let path = req.extensions().get::<axum::extract::OriginalUri>().map_or_else(|| req.uri().path(), |u| u.path());
    let htu = format!("{}{path}", access.config.api_url.trim_end_matches('/'));
    let now = code_sql::now_ms() / 1000;
    let p = crate::dpop::check(proof, req.method().as_str(), &htu, Some(token), now)?;
    if !roll_auth::constant_eq(p.jkt.as_bytes(), jkt.as_bytes()) {
        return Err("the DPoP proof's key isn't the one this token is bound to");
    }
    Ok(p)
}

/// A checked proof's `jti`, new for this token, remembered in its family's share of the node's
/// replay cache (the token and those exchanged from it: one tenant fills only its own share).
async fn remember_proof(access: &Arc<Access>, grant: &Grant, token: &str, p: &crate::dpop::Proof) -> Result<(), &'static str> {
    let family = match crate::store::parent_of(grant) {
        None => grant.id.clone(),
        Some(_) => {
            let (a, g) = (access.clone(), grant.clone());
            tokio::task::spawn_blocking(move || a.store.family_root(&g)).await.unwrap_or_else(|_| grant.id.clone())
        }
    };
    access.dpop_seen.first(&family, &crate::dpop::ath(token), p, code_sql::now_ms() / 1000)
}

/// A 401 for a DPoP-bound token (RFC 9449 7.1): `invalid_token` sent as Bearer, or
/// `invalid_dpop_proof`, with the algorithms a proof may use.
fn dpop_refused(access: &Access, error: &str, why: &str) -> Response {
    let mut r = deny(StatusCode::UNAUTHORIZED, error, why.into(), json!({}));
    let challenge = format!(
        "DPoP error=\"{error}\", error_description=\"{why}\", algs=\"{}\", resource_metadata=\"{}/.well-known/oauth-protected-resource/v1/mcp\"",
        crate::dpop::ALGS.join(" "),
        access.config.api_url.trim_end_matches('/')
    );
    if let Ok(v) = HeaderValue::from_str(&challenge) {
        r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    r
}

/// A create whose body names its project ([`Row::project_in_body`]): decided by that project when
/// no `X-Roll-Project` names one, and refused when the two name different projects (never one
/// silently over the other: the product makes it in the one it reads).
pub(crate) fn project_from_body(row: &Row, target: &mut Target, body: Option<&Value>) -> Result<(), String> {
    let (Some(field), Target::Create { project, .. }) = (row.project_in_body, target) else { return Ok(()) };
    let named = body.and_then(|b| b.get(field)).and_then(Value::as_str).map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
    match (project.as_deref(), named) {
        (Some(header), Some(body)) if header != body => Err(format!("X-Roll-Project names {header}, the body's {field} {body}: they must name the same project")),
        (None, Some(body)) => {
            *project = Some(body);
            Ok(())
        }
        _ => Ok(()),
    }
}

/// A row whose body names its secrets folder ([`Row::path_body`]): the folder, as roll secrets reads
/// it (absent is `/`), or why the request is refused before anyone is asked.
pub(crate) fn folder_from_body(row: &Row, target: &mut Target, body: Option<&Value>) -> Result<(), String> {
    let (Some(field), Target::One(r)) = (row.path_body, target) else { return Ok(()) };
    // A folder of the environment the body names (a share's `from`): none without one.
    if matches!(row.env, EnvFrom::Body(_)) && row.env_in_body(body).is_none() {
        return Ok(());
    }
    let named = match body.and_then(|b| catalog::body_field(b, field)) {
        None | Some(Value::Null) => "/",
        Some(Value::String(p)) => p.as_str(),
        Some(_) => return Err(format!("{field} is a folder: / or /folder/…")),
    };
    r.path = Some(catalog::secret_path(named).ok_or_else(|| format!("{field} is / or /folder/… with up to {} folders of A-Z, a-z, 0-9, _ and -", roll_secrets_ref::DEPTH_MAX))?);
    Ok(())
}

/// What a request is about, from its row and path (and the environment its body names,
/// [`Row::env_in_body`]). `person`: a person's grant decides it (their session, or a token of
/// theirs), which a canvas's project reaches only where it trusts the resource
/// ([`Access::resource_as`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn target(access: &Access, row: &Row, path: &str, params: &[(String, String)], query: Option<&str>, headers: &axum::http::HeaderMap, body_env: Option<String>, person: bool) -> Target {
    let param = |name: &str| params.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    let product = row.product.to_string();
    // Storage acts in the account a request names; a bucket there is `<account>/<bucket>` (a rule
    // names it so), and anything else in another account (lists, keys, roles) is about the product
    // as a whole. An account named ambiguously is refused before anyone asks (it's the product as a
    // whole here, so whoever asks anyway gets the strictest answer).
    let account = match storage_account(access, row, query, headers) {
        Ok(a) => a,
        Err(_) => return Target::Product { product },
    };
    if let Some(account) = account {
        return match row.target {
            Tgt::Param(names, kind) => {
                let bucket = names.iter().filter_map(|n| param(n)).collect::<Vec<_>>().join("/");
                Target::One(access.resource_as(person, row.product, kind, &format!("{account}/{bucket}")))
            }
            // Its buckets, filtered to the ones the token has there.
            Tgt::List { .. } => Target::List { product },
            _ => Target::Product { product },
        };
    }
    match row.target {
        Tgt::Param(names, kind) => {
            let id = names.iter().filter_map(|n| param(n)).collect::<Vec<_>>().join("/");
            let mut r = access.resource_as(person, row.product, kind, &id);
            match row.env {
                // The product says what the environment is (a preview's own is "preview").
                EnvFrom::Param(p) => match param(p) {
                    Some(e) => access.resolvers.put_environment(&mut r, row.product, &id, &e),
                    None => r.protected = None,
                },
                // Whether it's protected, the product says too (a preview's never is).
                EnvFrom::Fixed(e) => {
                    access.resolvers.put_environment(&mut r, row.product, &id, e);
                    r.environment = Some(e.into());
                }
                EnvFrom::Body(_) => {
                    if let Some(e) = &body_env {
                        access.resolvers.put_environment(&mut r, row.product, &id, e);
                    }
                }
                EnvFrom::None => {}
            }
            r.index = match row.index {
                Some(name) => param(name).map(|v| format!("{}{v}", row.index_prefix)),
                None => Some(row.index_prefix.to_string()).filter(|part| !part.is_empty()),
            };
            r.filters_itself = row.filters_itself;
            r.filters_index = row.filters_index;
            // Only a path under `…/secrets/{key}`: another route's `{key}` (an encryption key, a
            // decoy) is never read as a secret key.
            r.key = if row.secret_key { catalog::secret_key_in(path) } else { None };
            r.filters_keys = row.filters_keys;
            if let Some(name) = row.path_query {
                let path = query.and_then(|qs| url::form_urlencoded::parse(qs.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned()));
                // As roll secrets spells it (`/api/` is `/api`), so a rule and an approval name it one way.
                let path = path.map(|p| if row.product == "secrets" { catalog::secret_path(&p).unwrap_or(p) } else { p });
                r.path = Some(path.filter(|p| !p.is_empty()).unwrap_or_else(|| "/".into()));
            }
            Target::One(r)
        }
        Tgt::List { .. } => Target::List { product },
        Tgt::Create { project, .. } => {
            let project = project.and_then(param).or_else(|| headers.get(PROJECT_HEADER).and_then(|v| v.to_str().ok()).map(|v| v.trim().to_string()));
            let environment = match row.env {
                EnvFrom::Param(p) => param(p),
                EnvFrom::Fixed(e) => Some(e.into()),
                EnvFrom::Body(_) => body_env,
                EnvFrom::None => None,
            };
            Target::Create { product, project, environment, unprotected: row.makes_unprotected }
        }
        Tgt::Product | Tgt::AnyGrant => Target::Product { product },
    }
}

/// The storage account a storage request names, read as storage reads it (one function,
/// [`roll_auth::account_named`]), or why it's refused. The default account named by its id is
/// `None`, as it is unnamed: one bucket has one name in rules, lists and the audit log, however it
/// was asked for. Whoever decides by it calls [`Access::learn_default_account`] first and refuses
/// when that fails; an audit row doesn't wait, and names the account as it was asked for until then.
pub(crate) fn storage_account(access: &Access, row: &Row, query: Option<&str>, headers: &axum::http::HeaderMap) -> Result<Option<String>, String> {
    if row.product != "storage" {
        return Ok(None);
    }
    let named = roll_auth::account_named(headers, query)?;
    Ok(named.filter(|account| access.default_account.get() != Some(account)))
}

/// Whether a request of another product hands over a bucket ([`Row::lends`], as [`lend_outcome`]
/// reads it): a rule about that bucket may say its account ([`Access::learn_default_account`]).
pub(crate) fn lends_bucket(row: &Row, params: &[(String, String)], body: Option<&Value>) -> bool {
    match row.lends {
        Some(catalog::Lend::Path(kind, _)) => params.iter().any(|(k, v)| k == kind && v == "bucket"),
        Some(catalog::Lend::Each(f)) => body.is_some_and(|b| f(b).iter().any(|l| l.kind == "bucket")),
        Some(catalog::Lend::Own(_) | catalog::Lend::OwnPath(_)) | None => false,
    }
}

/// The lists of items a list answer holds: `items` names one (`{"items": [...]}`), else the answer
/// is the list, or every list in it whose items have an `id_field` (`{"databases": [...], ...}`).
fn item_lists<'a>(v: &'a mut Value, items: Option<&str>, id_field: &str) -> Vec<&'a mut Vec<Value>> {
    match (items, v) {
        (Some(k), v) => v.get_mut(k).and_then(Value::as_array_mut).into_iter().collect(),
        (None, Value::Array(l)) => vec![l],
        (None, Value::Object(o)) => o
            .values_mut()
            .filter_map(|x| match x {
                Value::Array(l) if l.iter().any(|i| catalog::list_item_id(i, id_field).is_some()) => Some(l),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// How [`describe`] names a create in a project: `new in prj_x` ([`crate::turns::named`] reads it).
pub(crate) const NEW_IN: &str = "new in ";

pub(crate) fn describe(t: &Target) -> Option<String> {
    match t {
        // Indices of a resource read as `cl_1/logs-*`.
        Target::One(r) => r.id.clone().map(|id| match &r.index {
            Some(ix) => format!("{id}/{ix}"),
            None => id,
        }),
        Target::Create { project: Some(p), .. } => Some(format!("{NEW_IN}{p}")),
        _ => None,
    }
}

/// Whether a list needs filtering: some rule about the product names resources, environments or
/// paths (a rule for every resource needs none).
fn narrowed(scope: &Scope, product: &str, action: Action) -> bool {
    // A list answers at once: any rule about it that's narrower than every resource, or that
    // asks, means each item is checked, and only the ones allowed outright stay.
    let wide_allow = |r: &roll_auth::scope::Rule| {
        r.resources == Resources::All && r.environments.is_none() && r.paths.is_none() && r.keys.is_none() && r.actions.get(&action) == Some(&roll_auth::scope::Effect::Allow)
    };
    let matching: Vec<_> = scope.0.iter().filter(|r| (r.product == "*" || r.product == product) && r.actions.contains_key(&action)).collect();
    !matching.iter().any(|r| wide_allow(r))
}

struct Ctx {
    access: Arc<Access>,
    grant: Grant,
    started: Instant,
    ip: Option<IpAddr>,
    mcp: Option<McpCall>,
    method: String,
    route: String,
    /// What a request that isn't an MCP call did, for the log (a push's ref updates).
    args: Option<Value>,
    /// A list's items are named under this (a named storage account's buckets: `<account>/<name>`).
    list_prefix: Option<String>,
    /// The product an audit row is about when not the route's (a link's: the linked resource's).
    about: Option<&'static str>,
    /// What made the request ([`client_name`]).
    client: Option<String>,
    /// A person's session (docs/members.md): decided like a token, but not a token's request. One
    /// that changes something is a row of its own kind (`by`); a read is none.
    session: bool,
    /// Whose row a session's request is, when it's one ([`crate::audit::By::of`]).
    by: Option<crate::audit::By>,
    /// The id the next row takes, when it was named before the route ran (`roll_auth::AuditRow`).
    row_id: Option<String>,
    /// How the route said the request ended, for the next row ([`roll_auth::Outcome`]).
    outcome: Option<String>,
    /// A person's grant decides it (their session, or a token of theirs): a list's items are
    /// resolved as [`Access::resource_as`] resolves them for a person.
    person: bool,
}

impl Ctx {
    fn audit(&self, row: Option<&Row>, action: Option<Action>, resource: Option<String>, decision: &str, approval: Option<&str>, status: StatusCode) {
        self.audit_decided(row, action, resource, decision, approval, status, None);
    }

    /// [`Ctx::audit`] for an allow or an ask, naming the rule that decided it.
    #[allow(clippy::too_many_arguments)]
    fn audit_decided(&self, row: Option<&Row>, action: Option<Action>, resource: Option<String>, decision: &str, approval: Option<&str>, status: StatusCode, rule: Option<crate::decided::Decided>) {
        // Something in a named storage account that isn't one bucket (its list, keys, roles) is
        // about that account.
        let resource = resource.or_else(|| self.list_prefix.clone()).map(|r| crate::redact::resource(row, r));
        if self.session {
            // A person's request that changes something is a row; their reads aren't.
            let Some(by) = &self.by else { return };
            let e = crate::audit::SessionRow {
                by,
                method: &self.method,
                route: &self.route,
                product: self.about.or(row.map(|r| r.product)),
                action: action.map(|a| a.as_str()),
                resource,
                decision,
                status: status.as_u16(),
                args: self.args.as_ref(),
                ip: self.ip,
                started: self.started,
                client: self.client.as_deref(),
            };
            // A time-boxed elevation's approval, when only it allowed the request.
            let e = e.event();
            let id = self.row_id.clone().unwrap_or(e.id.clone());
            crate::audit::write(&self.access, AuditEvent { id, rule, outcome: self.outcome.clone(), approval: approval.map(Into::into), ..e });
            return;
        }
        let e = AuditEvent {
            id: self.row_id.clone().unwrap_or_else(|| new_id("aud")),
            at: code_sql::now_ms(),
            grant_id: Some(self.grant.id.clone()),
            grant_name: Some(self.grant.name.clone()),
            source: if self.mcp.is_some() { "mcp" } else { "api" }.into(),
            tool: self.mcp.as_ref().map(|m| m.tool.to_string()),
            method: roll_net::said::method_name(&self.method).into(),
            route: self.route.clone(),
            product: self.about.or(row.map(|r| r.product)).map(str::to_string),
            action: action.map(|a| a.as_str().to_string()),
            resource,
            decision: decision.into(),
            approval: approval.map(Into::into),
            status: status.as_u16(),
            args: self.mcp.as_ref().map(|m| (*m.args).clone()).or_else(|| self.args.clone()),
            ip: self.ip.map(|i| i.to_string()),
            duration_ms: self.started.elapsed().as_millis() as i64,
            client: self.client.clone(),
            // A person's own token: theirs, for `?user=`.
            user: self.grant.user.clone(),
            connection: self.mcp.as_ref().and_then(|m| m.connection.as_deref()).map(str::to_string),
            rule,
            outcome: self.outcome.clone(),
        };
        if let Some(e) = self.access.store.queue_audit(e) {
            let access = self.access.clone();
            tokio::task::spawn_blocking(move || access.store.audit(&e));
        }
    }
}

async fn decide(access: Arc<Access>, mut req: Request, next: Next) -> Response {
    let started = Instant::now();
    // A read region with no spool keeps no audit row of its own: the home decides (and logs).
    if access.store.unspooled() {
        return to_home();
    }
    let read_only = access.store.db.is_read_only();
    // roll's own work for a grant (roll_auth::ActAs, in process only): the grant by id, as usable
    // as its token would be now; then every check below as for that token.
    let acting = req.extensions().get::<roll_auth::ActAs>().map(|a| a.0.to_string()).filter(|_| !req.headers().contains_key(header::AUTHORIZATION));
    let token = match (&acting, roll_auth::grant_credential(req.headers())) {
        (Some(_), _) => String::new(),
        (None, Some(t)) => t,
        (None, None) => return invalid_token(&access),
    };
    // A refresh token opens nothing here; one whose checksum is wrong isn't roll's (no lookup: a
    // flood of made-up tokens costs nothing).
    if acting.is_none() && (token.starts_with(REFRESH_PREFIX) || !crate::checksum_ok(&token)) {
        return invalid_token(&access);
    }
    let lookup = {
        let (a, t, id) = (access.clone(), token.clone(), acting.clone());
        blocking(move || match id {
            // Narrowed to reading, as a read-only secret's grant is: roll's work for a grant only
            // reads, and never sees a credential its token could reveal.
            Some(id) => {
                let now = code_sql::now_ms();
                match a.store.get(&id) {
                    Ok(mut g) if g.usable(now) && a.store.lineage_holds(&g, now)? => {
                        g.read_only();
                        Ok(Some(g))
                    }
                    Ok(_) | Err(crate::Error::NotFound(_)) => Ok(None),
                    Err(e) => Err(e),
                }
            }
            None => a.store.by_secret(&t),
        })
        .await
    };
    let grant = match lookup {
        // `Access::standing` is the one test of a grant's standing (a search alert rule a token
        // made asks it too).
        Ok(Some(g)) => match match access.standing(&g, code_sql::now_ms()) {
            Ok(s) => s,
            // The policy was never read here: nobody can tell, which is no 401.
            Err(e) => return e.into_response(),
        } {
            crate::Standing::Honoured => g,
            // A decoy (docs/permissions.md, "Decoy tokens"): nobody should ever use it, so whoever
            // did found it where it was planted. It answers as an unknown token does (they learn
            // nothing), and its owner and the admins are told. Before the idle rule: a decoy is
            // never used. Recorded off the request (its writes block): the 401 goes out as soon as
            // an unknown token's would, so its timing doesn't tell a decoy apart.
            // In a read region the home records and tells it: sent there, as an unknown token's
            // request is (below), so the two still take the same time.
            crate::Standing::Decoy if read_only => return to_home(),
            crate::Standing::Decoy => {
                let ip = client_ip(&req, &access.config);
                let route = req.extensions().get::<MatchedPath>().map_or_else(|| "unmatched".to_string(), |m| m.as_str().to_string());
                let ua = req.headers().get(header::USER_AGENT).and_then(|v| v.to_str().ok()).map(|s| s.chars().filter(|c| !c.is_control()).take(120).collect::<String>());
                let a = access.clone();
                tokio::task::spawn_blocking(move || a.decoy_tripped(&g, ip.map(|i| i.to_string()), &route, ua));
                return invalid_token(&access);
            }
            crate::Standing::ClientNotAllowed => return invalid_token_because(&access, CLIENT_NOT_ALLOWED),
            // Kept whole and refused (docs/permissions.md, "Suspending a grant"), before any rule.
            // No `invalid_token` challenge: signing in again wouldn't help, a person resumes it.
            crate::Standing::Suspended => return suspended(&g),
            // Held for its person (docs/permissions.md, "When a client changes"): answered once a
            // bound token's proof has passed, below.
            crate::Standing::ClientChanged => g,
            // Unused longer than the operator's policy allows, it stops (making it again is a
            // person's choice, not an agent's).
            crate::Standing::Unusable | crate::Standing::Idle => return invalid_token(&access),
        },
        // One that waits for an admin, or starts later, says so: its holder isn't left guessing.
        Ok(None) => {
            let a = access.clone();
            return match blocking(move || a.store.not_yet(&token)).await {
                // 403, not 401: the credential is good, it isn't allowed yet (GitHub answers a token
                // its organization's SSO hasn't authorized so). A 401 sends an OAuth MCP client
                // back through sign-in and consent for a connection that's only waiting.
                Ok(Some(crate::store::NotYet::Pending)) => deny(StatusCode::FORBIDDEN, "pending_approval", "this token waits for an admin's approval".into(), json!({})),
                Ok(Some(crate::store::NotYet::Starts(at))) => {
                    let when = chrono::DateTime::from_timestamp_millis(at).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)).unwrap_or_default();
                    deny(StatusCode::UNAUTHORIZED, "not_yet_valid", format!("this token works from {when}"), json!({ "not_before": at }))
                }
                // A read region sends it home, as it does a decoy: answered alike, in the same time.
                _ if read_only => to_home(),
                _ => invalid_token(&access),
            };
        }
        Err(e) => return e.into_response(),
    };
    // DPoP (RFC 9449; `crate::dpop`): a token bound to a key works only as `DPoP <token>` with a
    // fresh proof by that key for this very request, checked before anything is decided; a
    // failure is a 401, never another answer. roll's own calls for it (an MCP tool's, a hop
    // another node decided) were checked where the request came in.
    let mut proof = None;
    if acting.is_none() {
        let inner = req.extensions().get::<McpCall>().is_some() || decided_for(req.extensions().get::<roll_cluster::Forwarded>().and_then(|f| f.decided.as_deref()), &grant.id).0;
        match (&grant.dpop_jkt, roll_auth::dpop_bound(req.headers()).is_some()) {
            (Some(_), false) => return dpop_refused(&access, "invalid_token", "this token is bound to a DPoP key: send it as Authorization: DPoP <token>, with a DPoP proof"),
            (None, true) => return invalid_token_because(&access, "this token isn't bound to a DPoP key: send it as Authorization: Bearer <token>"),
            (Some(jkt), true) if !inner => match dpop_ok(&access, &req, &token, jkt) {
                Ok(p) => proof = Some(p),
                Err(why) => return dpop_refused(&access, "invalid_dpop_proof", why),
            },
            _ => {}
        }
    }
    // Held for its person (docs/permissions.md, "When a client changes"): the approval it waits
    // on, asked once per version of the client. After the proof, so a bad one is still a bad one.
    if grant.client_changed.is_some() {
        let (a, g2) = (access.clone(), grant.clone());
        return match blocking(move || a.hold(&g2)).await {
            Ok(approval) => client_changed(&access, &grant, &approval),
            Err(e) => e.into_response(),
        };
    }
    let ip = client_ip(&req, &access.config);
    let route = req.extensions().get::<MatchedPath>().map_or_else(|| "unmatched".to_string(), |m| m.as_str().to_string());
    // A bot's turn's grant: before anything is served, roll code lowers its turn, so its threads in
    // full_access ask before a command (docs/code/bots.md, "Its own sandbox"). No word in time,
    // nobody to ask, or anything unknown: held, before any product runs. By route, never by what
    // an answer holds.
    // One of roll's own tools that answer in roll's words (`catalog::TURN_TOOLS`, or `TURN_CUT`,
    // whose answer roll's MCP server cuts to them; roll's MCP
    // server's call: a client can't send its `McpCall`) goes on, and so does a hop the node that
    // took it decided (that node held it or let it through already).
    let rolls_tool = req.extensions().get::<McpCall>().is_some_and(|c| crate::catalog::turn_may_call(&c.tool));
    let hop_decided = decided_for(req.extensions().get::<roll_cluster::Forwarded>().and_then(|f| f.decided.as_deref()), &grant.id).0;
    if crate::turns::is_turn(&grant.created_by)
        && access.turn_lowering()
        && !rolls_tool
        && !hop_decided
        && !crate::turns::serves_rolls_own(req.method().as_str(), &route)
        && !access.before_outside(&grant.id).await
    {
        return deny(StatusCode::CONFLICT, "held", roll_auth::lockdown::HELD.to_string(), json!({}));
    }
    // A secret a rotation left working for a while (it may have leaked: that's why one rotates)
    // keeps calling products, but manages no tokens: it can't rotate, change or make one that
    // outlives its grace.
    if route.starts_with("/v1/access") && acting.is_none() {
        let (a, t) = (access.clone(), token.clone());
        if blocking(move || a.store.in_grace(&t)).await.unwrap_or(true) {
            return deny(StatusCode::FORBIDDEN, "rotated_secret", "this secret was rotated: it works until its grace ends, but can't manage tokens (use the new one)".into(), json!({}));
        }
    }
    // Forwarded by a node that decided it for this grant already (a signed hop to an owner): a
    // person isn't asked twice, and the first node logs it. Everything else is decided again.
    let decided = req.extensions().get::<roll_cluster::Forwarded>().and_then(|f| f.decided.as_deref());
    let (decided_before, approved_before, agent_before) = decided_for(decided, &grant.id);
    // A token for roll's MCP server (an MCP client's, RFC 8707) works there and in the calls that
    // server makes for it (or a hop another node decided), never on the API directly: what the
    // server adds (lockdown, the credential guard, a read-only connection URL) can't be stepped
    // around with its token.
    // Only the server itself (and its card) is: everything else under its path is the API's
    // (the gateway's upstreams and their calls, a call made there directly would skip all of that
    // for an upstream; the private registry, the toolsets' costs, a project's services), and its
    // token reaches those only through the server, as any other route (docs/mcp.md, decided
    // 2026-12-05).
    let mcp_served = route == "/v1/mcp" || route == "/v1/mcp/server-card";
    if grant.mcp_only && !mcp_served && req.extensions().get::<McpCall>().is_none() && !decided_before {
        let mut r = deny(StatusCode::UNAUTHORIZED, "invalid_token", "this token is for roll's MCP server (/v1/mcp) only: call the API with a token made for it".into(), json!({}));
        if let Ok(v) = HeaderValue::from_str("Bearer error=\"invalid_token\", error_description=\"the token's audience is roll's MCP server\"") {
            r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
        return r;
    }
    // A grant's request limit: every request counts, an MCP tool call too (as the route it calls),
    // but not the MCP envelope around it (a batch of calls is each call); a hop counts where it was
    // decided. Over it, nothing is written: a flood stays cheap.
    let mut limit = None;
    if let Some(rate) = grant.rate_per_minute.filter(|_| !decided_before && route != "/v1/mcp").map(|r| access.rate_share(r)) {
        match access.limiter.check(&grant.id, rate, Instant::now()) {
            crate::rate::Verdict::Over { retry_after } => return rate_limited(rate, retry_after),
            crate::rate::Verdict::Allowed { remaining, reset } => limit = Some((rate, remaining, reset)),
        }
    }
    // A proof's `jti` is remembered after the grant's own limit counted the request: a flood is
    // its own grant's to pay for first, and fills only its family's share of the replay cache.
    if let Some(p) = &proof
        && let Err(why) = remember_proof(&access, &grant, &token, p).await
    {
        return dpop_refused(&access, "invalid_dpop_proof", why);
    }
    // Which of its grant's secrets it came with, for what outlives the request.
    if acting.is_none() && grant.kind != "workload" {
        req.extensions_mut().insert(roll_auth::TokenSecret { hash: crate::hash(&token).into(), access: grant.access });
    }
    let mut ctx = Ctx { access: access.clone(), grant, started, ip, mcp: req.extensions().get::<McpCall>().cloned(), method: req.method().as_str().to_string(), route, args: None, list_prefix: None, about: None, client: None, session: false, by: None, person: false, row_id: None, outcome: None };
    ctx.client = match ctx.mcp.as_ref().and_then(|m| m.client.clone()) {
        Some(c) => Some(c.to_string()),
        None => req.headers().get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok()).and_then(client_name),
    };
    if !ctx.grant.ip_allow.is_empty() {
        // A list that doesn't parse matches no address.
        let nets = crate::store::parse_ip_allow(&ctx.grant.ip_allow).unwrap_or_default();
        if !ip.is_some_and(|ip| nets.iter().any(|n| n.contains(&ip))) {
            ctx.audit(None, None, None, "deny", None, StatusCode::FORBIDDEN);
            let shown = ip.map_or_else(|| "an unknown address".to_string(), |i| i.to_string());
            return deny(StatusCode::FORBIDDEN, "ip_not_allowed", format!("this token can't be used from {shown}"), json!({}));
        }
    }
    // Used: from an address it may be used from (a refused address neither keeps it from idling
    // nor becomes its last address). roll's own work for it (ActAs) isn't its use: a webhook
    // subscription alone never keeps a token from idling.
    let use_key = crate::store::use_key(&ctx.grant.id, ip.map(|i| i.to_string()).as_deref());
    if !decided_before && acting.is_none() && access.store.touch_due(&use_key) {
        // A network the token hasn't been used from is news the home writes and tells: a read
        // region sends the request there until its replica has the network.
        if read_only {
            let (a, id, ip) = (access.clone(), ctx.grant.id.clone(), ip.map(|i| i.to_string()));
            if !blocking(move || a.store.knows_network(&id, ip.as_deref())).await.unwrap_or(false) {
                access.store.untouch(&use_key);
                return to_home();
            }
        }
        let (a, id, name, user, ip) = (access.clone(), ctx.grant.id.clone(), ctx.grant.name.clone(), ctx.grant.user.clone(), ip.map(|i| i.to_string()));
        let workload = ctx.grant.kind == "workload";
        tokio::spawn(async move {
            let a2 = a.clone();
            if let Ok(Some(new)) = tokio::task::spawn_blocking(move || a2.store.record_use(&id, ip.as_deref()).map(|n| (id, n))).await {
                // A workload's token is a CI job's for minutes: where it runs isn't news.
                if !workload {
                    a.network_notice(&name, &new.0, user.as_deref(), &new.1);
                }
            }
        });
    }
    // A user's own token acts as them (docs/permissions.md, "Users' own tokens"): as they are now
    // (disabled or gone, the token is dead), and only where their session reaches.
    let person = match ctx.grant.user.clone() {
        None => None,
        Some(user) => {
            let Some(people) = access.people.get().cloned() else { return invalid_token(&access) };
            match people.person(&user).await {
                Ok(Some(p)) => {
                    // Their token's use counts as their activity (dormant people), off the request.
                    let (people, user) = (people.clone(), user.clone());
                    drop(tokio::task::spawn_blocking(move || people.used(&user)));
                    Some(p)
                }
                Ok(None) => return invalid_token(&access),
                Err(e) => {
                    tracing::warn!(error = %e, "looking up a token's user");
                    return deny(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "accounts are unavailable; try again".into(), json!({}));
                }
            }
        }
    };
    let as_user = person.as_ref().is_some_and(|p| !p.admin);
    if as_user && let Some(off) = tried_out(&access, &ctx.method, &ctx.route, &req) {
        return off;
    }
    let reachable = matches!(
        req.extensions().get::<roll_auth::RouteAccess>(),
        Some(roll_auth::RouteAccess(roll_auth::Access::Public(_) | roll_auth::Access::Product(_) | roll_auth::Access::User(_) | roll_auth::Access::UserOrCredential(_)))
    );
    if as_user && !reachable {
        ctx.audit(None, None, None, "deny", None, StatusCode::FORBIDDEN);
        // Said so an agent can pass it on (a bot's turn acts as its person, docs/code/bots.md §5.14):
        // which product isn't open to members here, and who can do it instead.
        let path = req.extensions().get::<axum::extract::OriginalUri>().map_or_else(|| req.uri().path().to_string(), |o| o.0.path().to_string());
        let product = catalog::find(&ctx.method, &ctx.route, &path).map(|f| f.row.product).filter(|p| !roll_auth::roles::MEMBER_PRODUCTS.contains(p));
        let text = match product {
            Some(p) => format!(
                "{p} isn't open to members on this roll yet: a member's token reaches roll code, agents, their projects (with their secrets, previews, databases and services) and their search clusters. An admin of this roll can do this for you"
            ),
            None => "a user's token reaches what their account does: roll code, agents, their projects (with their secrets, previews, databases and services) and their search clusters".into(),
        };
        return deny(StatusCode::FORBIDDEN, "operator_only", text, json!({ "product": product }));
    }
    // A person's token acts within their session too (docs/members.md, "Evaluation"): their
    // memberships as they are now, so removing someone stops every token of theirs at once.
    // With their live elevations (docs/members-v1-1.md) only for `roll login`'s connection (D19):
    // any other token of theirs acts within their standing rules.
    let reach = crate::elevation::reaches(&ctx.grant);
    let elevated = match person.as_ref().filter(|_| as_user) {
        Some(p) => {
            let (a, u) = (access.clone(), p.user.clone());
            match blocking(move || a.session(&u, None)).await {
                Ok(s) if reach => Some(s),
                Ok(s) => Some(s.without_elevations()),
                Err(e) => return e.into_response(),
            }
        }
        None => None,
    };
    let within = elevated.as_ref().map(|s| s.grant.clone());
    judge(ctx, req, next, Judge { session: false, as_user, decided_before, approved_before, agent_before, limit, person, within, elevated }).await
}

/// How [`judge`] decides: for a token (a person's acts `within` their session), or for a person's
/// session itself.
struct Judge {
    session: bool,
    as_user: bool,
    decided_before: bool,
    /// The node that decided it let it through on a person's approval of an `ask` ([`ASKED`]).
    approved_before: bool,
    /// The node that decided it decided an agent's call ([`AGENT`]).
    agent_before: bool,
    limit: Option<(u32, u32, std::time::Duration)>,
    person: Option<roll_auth::SignedIn>,
    within: Option<roll_auth::Grant>,
    /// The person's session as it is now, with its standing rules and its time-boxed elevations
    /// apart (the session's own, or the one a person's token acts within).
    elevated: Option<crate::elevation::Session>,
}

/// The answer to a person who isn't roll's admin about a product that is only tried out ([`crate::Config::trial`]): it's off. Before
/// anything is said of what they named.
fn tried_out(access: &Access, method: &str, route: &str, req: &Request) -> Option<Response> {
    if access.config.trial.is_empty() {
        return None;
    }
    let path = req.extensions().get::<axum::extract::OriginalUri>().map_or_else(|| req.uri().path(), |o| o.0.path());
    let product = catalog::find(method, route, path)?.row.product;
    access.tried_out(product).then(|| roll_auth::product_off(product))
}

/// A signed-in person's request (not an admin's) on a route their session may call: on a member
/// product's route (docs/members.md, "Phasing"), their memberships' rules decide it exactly as a
/// token's would. Anything else goes on as it did before members.
async fn decide_session(access: Arc<Access>, req: Request, next: Next) -> Response {
    let Some(person) = req.extensions().get::<roll_auth::SignedIn>().cloned() else { return next.run(req).await };
    let route = req.extensions().get::<MatchedPath>().map_or_else(|| "unmatched".to_string(), |m| m.as_str().to_string());
    let method = req.method().as_str().to_string();
    if let Some(off) = tried_out(&access, &method, &route, &req) {
        return off;
    }
    // What the product decides itself is only watched: one that changes something is an audit row
    // all the same (`audit::witness`), as the ones their memberships decide are below.
    // A person's own (making a project, which they then own): the product decides.
    if catalog::PERSON_OWN.iter().any(|(m, r)| *m == method && *r == route) {
        return crate::audit::witness(access, req, next, None).await;
    }
    let path = req.extensions().get::<axum::extract::OriginalUri>().map_or_else(|| req.uri().path().to_string(), |o| o.0.path().to_string());
    match catalog::find(&method, &route, &path) {
        Some(f) if roll_auth::roles::MEMBER_PRODUCTS.contains(&f.row.product) => {}
        _ => return crate::audit::witness(access, req, next, None).await,
    }
    // A create that names no project makes the person's own (their search cluster): the product
    // makes it theirs and holds it to their caps. Named in a project, the project's role decides.
    if catalog::PERSON_OWN_UNPLACED.iter().any(|(m, r)| *m == method && *r == route) && !req.headers().contains_key(PROJECT_HEADER) {
        return crate::audit::witness(access, req, next, None).await;
    }
    let (a, u, ses) = (access.clone(), person.user.clone(), person.session.clone());
    // A person roll acts for (`roll_auth::ActAsPerson`) has no session: named for them, as a
    // token's is.
    let elevated = match blocking(move || a.session(&u, Some(ses.as_str()).filter(|s| !s.is_empty()))).await {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    // Its standing rules are its own; a live elevation's are rules an approval allowed until its
    // end (added in `judge`, unless the route is decided by standing rules alone).
    let grant = &elevated.grant;
    let stored = Grant { id: grant.id.to_string(), name: grant.name.to_string(), kind: "session", rules: (*elevated.standing).clone(), user: Some(person.user.clone()), ..Default::default() };
    let ip = client_ip(&req, &access.config);
    let by = crate::audit::By::of(&req, &person);
    let client = req.headers().get(header::USER_AGENT).and_then(|v| v.to_str().ok()).and_then(client_name);
    let ctx = Ctx { access: access.clone(), grant: stored, started: Instant::now(), ip, mcp: None, method, route, args: None, list_prefix: None, about: None, client, session: true, by, person: true, row_id: None, outcome: None };
    judge(ctx, req, next, Judge { session: true, as_user: true, decided_before: false, approved_before: false, agent_before: false, limit: None, person: Some(person), within: None, elevated: Some(elevated) }).await
}

/// A refusal for a person's session or their token's session: a project they aren't a member of
/// doesn't exist for them (404, as the workspace answers), and one they are is a 403 that names
/// what their role lacks. `named`: the resource as the path names it. A 404 echoes only that (or
/// the project the caller named), never the id it resolved to or the project it's in, so a
/// stranger's resource answers exactly as a missing one.
///
/// `offer`: the time-boxed elevation the project's policy would let them ask for (docs/members-v1-1.md,
/// "Asking"), carried as `request` on the 403.
fn refuse_session(scope: &Scope, target: &Target, action: Action, about: &str, named: Option<&str>, offer: Option<Value>) -> Response {
    let gone = |what: String| (StatusCode::NOT_FOUND, axum::Json(json!({ "error": format!("no {what}") }))).into_response();
    let project = match target {
        // A resource in none of their projects (or in one that doesn't trust it): its project
        // when it has one they're in, else itself (a project's own routes, their own resource).
        Target::One(r) => r.project.clone().or_else(|| r.id.clone()),
        Target::Create { project, .. } => project.clone(),
        _ => None,
    };
    // Shared with a project of theirs on its own: they see it, so a no says what it is.
    if let (Some(p), Target::One(r)) = (&project, target)
        && r.id.as_ref() != Some(p)
        && !roll_auth::roles::names_project(scope, p)
        && scope.outcome(target, Action::Read) == Outcome::Allow
    {
        let why = format!("it's shared with a project of yours, where your role and what it's shared for don't let you {action} it: the admins of the project it belongs to decide");
        return deny(StatusCode::FORBIDDEN, "forbidden", why, json!({ "needs": { "product": about, "action": action } }));
    }
    match (project, target) {
        (Some(p), Target::One(r)) if !roll_auth::roles::names_project(scope, &p) => match named {
            // A project's own routes (secrets', the workspace's) name the project itself.
            Some(n) if r.project.as_deref() == Some(n) => gone(format!("project {n}")),
            Some(n) => gone(format!("{about} {n}")),
            None => gone(about.to_string()),
        },
        (Some(p), _) if !roll_auth::roles::names_project(scope, &p) => gone(format!("project {p}")),
        (Some(p), _) => {
            // What would: the weakest role that may, and who changes roles (no token's rules can).
            use roll_auth::roles::Role;
            let canvas = about == "workspace" && matches!(target, Target::One(r) if r.index.is_some());
            let would = match canvas.then_some(Role::Developer).or_else(|| roll_auth::roles::weakest_allowed(about, action)) {
                Some(Role::Owner) => ": only its owner may".to_string(),
                Some(Role::Developer) if about != "workspace" => ": a developer may, in the environments their role reaches; a project admin changes members' roles".to_string(),
                Some(r) => format!(": {} {} may; a project admin changes members' roles", if r == Role::Admin { "an" } else { "a" }, r.as_str()),
                None => String::new(),
            };
            let mut more = json!({ "needs": { "product": about, "action": action, "resource": p } });
            if let Some(o) = offer {
                more["request"] = o;
            }
            deny(StatusCode::FORBIDDEN, "forbidden", format!("your role in project {p} can't {action} {about} there{would}"), more)
        }
        (None, _) => deny(StatusCode::FORBIDDEN, "forbidden", format!("your roles can't {action} {about}"), json!({ "needs": { "product": about, "action": action } })),
    }
}

/// Whether something about the resource a request is about couldn't be read
/// ([`roll_auth::scope::Resource::unread`]): what isn't allowed then is no refusal.
pub(crate) fn unread(target: &Target) -> bool {
    matches!(target, Target::One(r) if r.unread)
}

/// A request that can't be decided now ([`unread`]).
fn unavailable() -> Response {
    deny(StatusCode::SERVICE_UNAVAILABLE, "unavailable", UNREAD.into(), json!({}))
}

pub(crate) const UNREAD: &str = "roll couldn't check whether you may do this; try again in a moment";

/// A person refused something a request hands this resource from another ([`lend_outcome`]):
/// answered as missing, as a stranger's resource is, naming the product and the action.
fn refuse_lent(product: &str, action: Action) -> Response {
    let what = match (product, action) {
        ("code", Action::Read) => "a roll code repository you can't read".to_string(),
        _ => format!("a {product} resource you may not {action}"),
    };
    deny(StatusCode::NOT_FOUND, "not_found", format!("the request names {what} (none, as far as you can see)"), json!({ "needs": { "product": product, "action": action } }))
}

/// The elevation a refused person could ask for instead (`refuse_session`'s `offer`): only for a
/// person (never the operator or an admin account), through what an elevation reaches (D19: their
/// session, `roll login`'s connection), never an agent's call through roll's MCP server.
async fn elevation_offer(access: &Arc<Access>, ctx: &Ctx, person: Option<&roll_auth::SignedIn>, target: &Target, action: Action, product: &'static str) -> Option<Value> {
    let p = person.filter(|p| !p.admin)?;
    if ctx.mcp.is_some() || !crate::elevation::reaches(&ctx.grant) {
        return None;
    }
    let (a, user, target) = (access.clone(), p.user.clone(), target.clone());
    blocking(move || Ok(a.elevation_offer(&user, &target, action, product))).await.ok().flatten()
}

/// Whose a body is, in what the gate reads at a time: the person's, with all of their sessions, tokens, logins of CI and bots
/// (each is a grant of the person who made it). A grant without one (a bot's turn that nobody asked for) is the project's that its
/// rules name, or whoever's made it, never one for all.
fn reader(g: &Grant) -> budget::Who {
    let named = || {
        let of = g.rules.0.iter().filter_map(|r| match &r.resources {
            Resources::Some(some) => Some(some),
            Resources::All => None,
        });
        let project = |s: &roll_auth::scope::Selector| match s {
            roll_auth::scope::Selector::Project { project } => Some(format!("project {project}")),
            roll_auth::scope::Selector::Id { .. } => None,
        };
        let id = |s: &roll_auth::scope::Selector| match s {
            roll_auth::scope::Selector::Id { id, .. } => Some(format!("resource {id}")),
            roll_auth::scope::Selector::Project { .. } => None,
        };
        let all: Vec<_> = of.flatten().collect();
        all.iter().filter_map(|s| project(s)).min().or_else(|| all.iter().filter_map(|s| id(s)).min())
    };
    let whose = g.user.clone().or_else(named).unwrap_or_else(|| format!("made by {}", g.created_by));
    budget::Who::new(&whose, &whose)
}

/// The decision itself, once the grant is known: the route's row, the resource, the rules.
async fn judge(mut ctx: Ctx, req: Request, next: Next, j: Judge) -> Response {
    let Judge { session, as_user, decided_before, approved_before, agent_before, limit, person, mut within, elevated } = j;
    let access = ctx.access.clone();
    ctx.person = as_user;
    // A nested service (storage) sees its path without the prefix: the original has it.
    let mut original = req.extensions().get::<axum::extract::OriginalUri>().map_or_else(|| req.uri().clone(), |o| o.0.clone());
    // A signed hop to an owner or leader: the request it carries is the one to decide.
    let hop = catalog::FORWARDS.iter().find(|(r, _, _)| *r == ctx.route).map(|(_, _, p)| *p);
    if let Some((_, h, _)) = catalog::FORWARDS.iter().find(|(r, _, _)| *r == ctx.route) {
        match req.headers().get(*h).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<axum::http::Uri>().ok()) {
            Some(u) => original = u,
            None => return deny(StatusCode::BAD_REQUEST, "bad_request", "a forwarded request without its path".into(), json!({})),
        }
    }
    let Some(found) = catalog::find(&ctx.method, &ctx.route, original.path()) else {
        ctx.audit(None, None, None, "deny", None, StatusCode::FORBIDDEN);
        return deny(StatusCode::FORBIDDEN, "operator_only", format!("{} {} is the operator's: no token can call it", ctx.method, ctx.route), json!({}));
    };
    let row = found.row;
    // A hop carries its own product's routes only: anything else would be decided by another
    // product's row while this one's handler runs it.
    if hop.is_some_and(|p| p != row.product) {
        ctx.audit(None, None, None, "deny", None, StatusCode::FORBIDDEN);
        return deny(StatusCode::FORBIDDEN, "forbidden", format!("a {} hop carries only {} routes", hop.unwrap_or_default(), hop.unwrap_or_default()), json!({}));
    }
    // A user's token on a signed hop: the request it carries must be one their session may call too.
    if as_user && hop.is_some() {
        let carried = req.extensions().get::<roll_auth::RouteRules>().map(|r| r.access(row.route));
        if !matches!(carried, Some(roll_auth::Access::Public(_) | roll_auth::Access::Product(_) | roll_auth::Access::User(_))) {
            ctx.audit(None, None, None, "deny", None, StatusCode::FORBIDDEN);
            return deny(StatusCode::FORBIDDEN, "operator_only", "a user's token reaches what their account does: roll code, agents, their projects (with their secrets, previews, databases and services) and their search clusters".into(), json!({}));
        }
    }
    // A person's time-boxed elevations do the work, and never decide for others (D16): a row
    // decided by standing rules alone doesn't count them, for their session or their token.
    if let Some(e) = &elevated {
        if row.standing {
            if !session {
                within = Some(e.standing_grant());
            }
        } else if session {
            ctx.grant.temporary.extend(e.elevations.iter().cloned());
        }
    }
    // Matched by its real path (a catch-all, a nest, a signed hop): the log names the real route.
    if found.params.is_some() {
        ctx.route = row.route.to_string();
    }
    // What the person owns of the product themselves (their search clusters) is theirs whatever
    // their projects: their session reaches it, and their token within it.
    if as_user
        && let Some(p) = &person
        && access.has_own(row.product)
    {
        let (a, product, user) = (access.clone(), row.product, p.user.clone());
        if let Ok(Some(own)) = tokio::task::spawn_blocking(move || a.own_rule(product, &user)).await {
            if session {
                ctx.grant.rules.0.push(own);
            } else if let Some(w) = within.as_mut() {
                let mut scope = (*w.scope).clone();
                scope.0.push(own);
                w.scope = Arc::new(scope);
            }
        }
    }
    let policy = match access.policy_now() {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    // An agent (a call through roll's MCP server) is held by what the policy says of agents (a
    // session is a person, never an agent). roll's unattended work for the grant (a webhook
    // delivery, a completion, `roll_find`'s lookups) is held too; a quiet probe whose answer
    // reaches nobody (the credential guard's scan) isn't.
    // So is a forward of a call the first node decided as an agent's.
    let agent = !session && (agent_before || ctx.mcp.as_ref().is_some_and(|m| !m.quiet || m.unattended));
    // The guardrails (the policy's `never`): everyone's, admins' tokens too unless they're exempt.
    let guard = crate::guardrails::Guard::new(&policy, agent, policy.exempt_admins && person.as_ref().is_some_and(|p| p.admin));
    let now = code_sql::now_ms();
    let (scope, temporary) = ctx.grant.effective(now, |r| policy.asks_again(r));
    let mut scope = Arc::new(scope);
    // The rules it's asked under, and those of the grant that asked a bot's turn ([`asks_more`]).
    let mut asked_under = vec![(*scope).clone()];
    let (mut parts, body) = req.into_parts();
    let mut params: Vec<(String, String)> = match found.params {
        Some(p) => p,
        None => {
            use axum::extract::FromRequestParts;
            match RawPathParams::from_request_parts(&mut parts, &()).await {
                Ok(p) => p.iter().map(|(k, v)| (k.to_string(), percent_decode(v))).collect(),
                Err(_) => Vec::new(),
            }
        }
    };
    row.read_headers(&parts.headers, &mut params);
    // A person's own call (a review of someone else's change request): their session decides it,
    // never a token, whoever holds it (their own, `roll login`'s, an agent's, a workload's), and
    // never a call through roll's MCP server, even on their session: an agent would be acting
    // through the person's open session (on a fleet's owner too, where the hop says so).
    if let Some(only) = row.session_only.filter(|_| !session || roll_auth::mcp::through_mcp_server(&parts.extensions)) {
        ctx.audit(Some(row), None, None, "deny", None, StatusCode::FORBIDDEN);
        return deny(StatusCode::FORBIDDEN, "needs_session", format!("{} needs your signed-in session", only.what), json!({ "url": only.url(access.web_url(), &params) }));
    }
    // A person's own act (a comment, a star) that the product refuses to a grant with no person
    // behind it, whatever it allows: refused here first, as the product answers, so nobody is asked
    // to approve what can't run.
    if let Some(why) = row.refuses_without_person.filter(|_| !session && person.is_none()) {
        ctx.audit(Some(row), None, None, "deny", None, StatusCode::FORBIDDEN);
        return deny(StatusCode::FORBIDDEN, roll_auth::person_only::CODE, why.to_string(), json!({}));
    }
    // The resource as the path names it, for a refusal that answers as if it didn't exist.
    let named: Option<String> = match row.target {
        Tgt::Param(names, _) => Some(names.iter().filter_map(|n| params.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str())).collect::<Vec<_>>().join("/")),
        _ => None,
    };
    // A query parameter the decision reads (a folder, a copy's source) must be there once: products
    // may read another copy of it than the gate did.
    let decides = [row.path_query, match row.copies_from {
        Some(catalog::CopyFrom::Query(name)) => Some(name),
        _ => None,
    }];
    if let Some(name) = decides.into_iter().flatten().find(|n| original.query().is_some_and(|q| url::form_urlencoded::parse(q.as_bytes()).filter(|(k, _)| k == n).count() > 1)) {
        ctx.audit(Some(row), None, None, "deny", None, StatusCode::BAD_REQUEST);
        return deny(StatusCode::BAD_REQUEST, "repeated_parameter", format!("?{name}= is given more than once"), json!({}));
    }
    if let Some(why) = bad_folder(row, original.query()) {
        ctx.audit(Some(row), None, None, "deny", None, StatusCode::BAD_REQUEST);
        return deny(StatusCode::BAD_REQUEST, "bad_request", why, json!({}));
    }
    if let Err(why) = access.learn_default_account(row.product).await {
        ctx.audit(Some(row), None, None, "deny", None, StatusCode::SERVICE_UNAVAILABLE);
        return deny(StatusCode::SERVICE_UNAVAILABLE, "unavailable", why, json!({}));
    }
    ctx.list_prefix = match storage_account(&access, row, original.query(), &parts.headers) {
        Ok(a) => a,
        Err(why) => {
            ctx.audit(Some(row), None, None, "deny", None, StatusCode::BAD_REQUEST);
            return deny(StatusCode::BAD_REQUEST, "bad_request", why, json!({}));
        }
    };
    // The body, when the action depends on it, or the flow guard may weigh it: an MCP tool call's
    // own deploy (`Row::own_deploy`) is JSON a tool sent, never an upload.
    let mut buffered: Option<bytes::Bytes> = None;
    let mut body = Some(body);
    // A bot's turn's new project names the org it goes in (its space: the crossing below).
    let turn_project = crate::turns::is_turn(&ctx.grant.created_by) && ctx.method == "POST" && ctx.route == "/v1/workspace/projects";
    // Whoever may do nothing at all with what the path names is refused whatever the body says: only a short one is read, which
    // says what to answer. (A person who may ask for more for a while is offered what the body needs, and so is an agent's.)
    let mut target_now = None;
    let mut may_nothing = false;
    let reads = row.reads_body() || (row.own_deploy && ctx.mcp.is_some()) || turn_project;
    if reads && !decided_before && ctx.mcp.is_none() && !ctx.grant.ask_otherwise && !crate::elevation::reaches(&ctx.grant) && row.path_decides() && catalog::placement(row, &params).is_none() {
        let (a, q, h, path) = (access.clone(), original.query().map(str::to_string), parts.headers.clone(), original.path().to_string());
        let params = params.clone();
        let Ok(t) = tokio::task::spawn_blocking(move || target(&a, row, &path, &params, q.as_deref(), &h, None, as_user)).await else { return unavailable() };
        may_nothing = !unread(&t) && Action::ALL.iter().all(|a| scope.outcome(&t, *a) == Outcome::Deny);
        target_now = Some(t);
    }
    let who = reader(&ctx.grant);
    let read = async {
        if reads {
            let most = if may_nothing { crate::body::SHORT } else { crate::body::MOST };
            buffered = Some(access.bodies.bytes(&who, body.take().unwrap_or_default(), most).await?);
        }
        match &buffered {
            Some(b) => access.bodies.json(&who, row, b).await,
            None => Ok(None),
        }
    };
    // One it can't read is refused before anything is decided, asked or counted.
    let json_body = match read.await {
        Ok(v) => v,
        // (What it would need nobody knows, so no action is named. The audit row has the resource as the path spells it.)
        Err(crate::body::Unread::TooLarge) if may_nothing => {
            ctx.audit(Some(row), None, named.clone(), "deny", None, StatusCode::FORBIDDEN);
            let on = named.as_deref().map_or(String::new(), |n| format!(" {n}"));
            return deny(StatusCode::FORBIDDEN, "forbidden", format!("this token may do nothing with {}{on}", row.product), json!({}));
        }
        Err(why) => {
            let (status, code, why) = why.says();
            ctx.audit(Some(row), None, None, "deny", None, status);
            return deny(status, code, why, json!({}));
        }
    };
    if lends_bucket(row, &params, decoded(&json_body))
        && let Err(why) = access.learn_default_account("storage").await
    {
        ctx.audit(Some(row), None, None, "deny", None, StatusCode::SERVICE_UNAVAILABLE);
        return deny(StatusCode::SERVICE_UNAVAILABLE, "unavailable", why, json!({}));
    }
    let mut target = match target_now {
        Some(t) => t,
        None => {
            let (a, q, h, path) = (access.clone(), original.query().map(str::to_string), parts.headers.clone(), original.path().to_string());
            let (params, body_env) = (params.clone(), row.env_in_body(decoded(&json_body)));
            match tokio::task::spawn_blocking(move || target(&a, row, &path, &params, q.as_deref(), &h, body_env, as_user)).await {
                Ok(t) => t,
                Err(e) => return Error::Internal(e.to_string()).into_response(),
            }
        }
    };
    // A create that names its project in its body is decided by it (and by nothing else).
    if let Err(why) = project_from_body(row, &mut target, decoded(&json_body)).and_then(|()| folder_from_body(row, &mut target, decoded(&json_body))) {
        ctx.audit(Some(row), None, None, "deny", None, StatusCode::BAD_REQUEST);
        return deny(StatusCode::BAD_REQUEST, "bad_request", why, json!({}));
    }
    // A call of an upstream's tool is the action the tool was pinned with, or the stricter one
    // the operator holds it at (`Pinned::action`). One that isn't pinned
    // has none: it's decided as a read, so only a grant that reaches the upstream learns it isn't
    // there (404), and nobody is asked about a tool that can't run. One the operator hid is
    // decided as it was pinned, so only a grant that reaches that tool learns it's hidden (404).
    let mut pin: Option<DecidedPin> = None;
    // What an approval of an upstream's tool shows the person deciding: the tool, and the
    // arguments the agent sends, redacted as any route's body is (`Row::redacts_body` keeps them
    // only as their keys and lengths wherever the approval leaves roll).
    let mut asked_args: Option<Value> = None;
    let (mut unpinned, mut hidden) = (false, false);
    // Why a call of a tool with a resource argument names no value to decide it by.
    let mut no_value: Option<String> = None;
    if let catalog::Act::Pinned(tool_param) = row.act {
        let tool = params.iter().find(|(k, _)| k == tool_param).map(|(_, v)| v.clone()).unwrap_or_default();
        let upstream = match &target {
            Target::One(r) => r.id.clone().unwrap_or_default(),
            _ => String::new(),
        };
        let (a, t) = (access.clone(), tool.clone());
        let found = match blocking(move || a.pinned_tool(&upstream, &t)).await {
            Ok(p) => p,
            Err(e) => return e.into_response(),
        };
        if let Some(p) = found {
            hidden = p.curation.hidden;
            // A tool with a resource argument: the call is about that argument's value under the
            // tool (`create_issue:acme/site`), read from the body as it was parsed here once.
            // The handler sends the upstream these same arguments (`DecidedPin::body`).
            let value = match p.resource_value(decoded(&json_body).map_or(&Value::Null, |b| &b["arguments"])) {
                Ok(v) => v,
                Err(why) => {
                    no_value = Some(why);
                    None
                }
            };
            if let Target::One(r) = &mut target {
                match &value {
                    Some(v) => r.index = Some(roll_auth::scope::valued_part(&tool, v)),
                    // No value to decide by: refused below, as a bad request to a grant that
                    // reaches the tool for some value, as any other tool it can't call otherwise.
                    None => r.filters_index = no_value.is_some(),
                }
                // Which of its constraint sets the arguments meet, from the same parse: a rule
                // within a set reaches the call only when they do (docs/mcp.md, "Argument
                // constraints").
                r.args = roll_auth::scope::Args::Checked(Arc::new(p.met(decoded(&json_body).map_or(&Value::Null, |b| &b["arguments"]))));
            }
            let constraints = p.curation.constraints.clone();
            pin = Some(DecidedPin { action: p.action(), hash: p.hash, resource: p.curation.resource_arg.zip(value), body: json_body.clone(), constraints });
        }
        unpinned = pin.is_none();
        // The audit row names the tool (the route's pattern doesn't); an MCP call's has its own.
        ctx.args = Some(json!({ "tool": tool }));
        let arguments = decoded(&json_body).map_or(&Value::Null, |b| &b["arguments"]);
        asked_args = Some(json!({ "tool": tool, "arguments": redact::value(arguments, row.product) }));
    }
    // What the request needs: one action, or every action a push's ref updates take.
    let mut needs = vec![match row.act {
        catalog::Act::Raw(f) => f(buffered.as_deref().unwrap_or_default()),
        catalog::Act::Pinned(_) => pin.as_ref().map_or(Action::Read, |p| p.action),
        _ => row.action_with(&ctx.method, &params, decoded(&json_body), &parts.headers),
    }];
    // Raised to admin, it's still what it was: a deploy past a freeze needs both.
    let raised = raised(&access, row, &ctx.method, &params, (decoded(&json_body), buffered.as_deref()), &parts.headers).await;
    needs.extend(raised);
    // Judged on an empty body too: a call that sends none needs what its row says such a call needs.
    if let Some(more) = row.needs_too {
        needs.extend(more(decoded(&json_body).unwrap_or(&Value::Null)));
    }
    // A git push: its ref updates come first; the pack after them streams on untouched.
    let mut git_commands: Option<bytes::Bytes> = None;
    let mut default_unread = false;
    if matches!(row.act, catalog::Act::GitPush) {
        needs = catalog::UNREAD_PUSH.to_vec();
        // A compressed body isn't read: it needs everything a push can do.
        let encoded = parts.headers.get(axum::http::header::CONTENT_ENCODING).is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"));
        if !encoded {
            let (prefix, rest) = peek_push(body.take().unwrap_or_default()).await;
            let repo = describe(&target).unwrap_or_default();
            let a2 = access.clone();
            // Which branch is the default can't be told: it needs everything a push can do.
            let default = tokio::task::spawn_blocking(move || a2.resolvers.look("default-branch", &repo)).await.unwrap_or_else(|e| Err(e.to_string()));
            // Bound to its ref updates as parsed, never to however much of the pack came with
            // them: the same push sent again finds its approval.
            git_commands = Some(prefix.clone());
            default_unread = default.is_err();
            if let Ok(default) = default
                && let catalog::Push::Commands(updates) = catalog::git_push(&prefix, default.map(|r| r.id).as_deref())
            {
                needs = updates.iter().map(|u| u.action).collect();
                git_commands = Some(bytes::Bytes::from(json!(updates).to_string()));
                ctx.args = Some(json!({ "updates": updates }));
            }
            let head = prefix.clone();
            body = Some(Body::from_stream(futures::stream::once(async move { Ok::<_, axum::Error>(head) }).chain(rest)));
        }
    }
    // Which rule decided the request's own action (its index in `scope`): its audit row names it.
    let (mut outcome, mut action, mut own_rule) = if matches!(row.target, Tgt::AnyGrant) { (Outcome::Allow, needs[0], None) } else { weakest(&needs, &scope, &target) };
    // The constraint sets a call's arguments didn't meet that kept a stronger rule from
    // deciding: its refusal, approval and audit row name them (never the values).
    let unmet = crate::decided::unmet(&scope, &target, action, outcome);
    for need in needs.iter().filter(|n| catalog::held_before(row, **n)) {
        guard.check(&target, *need);
    }
    // Something about it couldn't be read: only what's allowed whatever it is goes on. A refusal
    // that may rest on it (or a person asked) is no answer.
    if (default_unread || unread(&target)) && (outcome != Outcome::Allow || guard.hit().is_some()) {
        return unavailable();
    }
    if unpinned && outcome != Outcome::Deny {
        ctx.audit(Some(row), Some(action), describe(&target), "deny", None, StatusCode::NOT_FOUND);
        return deny(StatusCode::NOT_FOUND, "not_pinned", "no such tool is pinned for this upstream: an operator reviews its tools first (POST /v1/mcp/upstreams/{id}/review)".into(), json!({}));
    }
    if hidden && outcome != Outcome::Deny {
        ctx.audit(Some(row), Some(action), describe(&target), "deny", None, StatusCode::NOT_FOUND);
        return deny(StatusCode::NOT_FOUND, "hidden", "an operator hid this tool: it's pinned, and neither listed nor callable until they show it again".into(), json!({}));
    }
    // Never "every value", and nobody is asked to approve a call that names none. A grant with
    // no rule for the tool at all is refused below as it is for any tool.
    if let Some(why) = no_value.filter(|_| outcome != Outcome::Deny || ctx.grant.ask_otherwise) {
        ctx.audit(Some(row), Some(action), describe(&target), "deny", None, StatusCode::BAD_REQUEST);
        return deny(StatusCode::BAD_REQUEST, "resource_argument", why, json!({}));
    }
    // Putting a resource in a workspace project (or taking it out) changes which tokens reach it:
    // it also needs `admin` on that resource, where it is now, allowed outright.
    if let Some((product, r#ref)) = catalog::placement(row, &params) {
        let (a, product2, r2) = (access.clone(), product, r#ref.clone());
        let moved = tokio::task::spawn_blocking(move || a.resource(product2, product2, &r2)).await.ok();
        // A person's grant (their session, or a token of theirs) proves nothing here: a token's rules
        // can name any product's resources, whatever the person reaches. A person places only what
        // `Owners` says is theirs (their repo, their cluster), an org's own repo onto its project as
        // one of its owners or admins, or moves on its canvas what's already at home in the project.
        // Taking a resource off a person's own canvas is theirs to do (the project's write): only
        // putting one on, or making a project its home, needs it to be theirs.
        let taking_off = as_user && ctx.method == "DELETE";
        let administers = moved.is_some_and(|m| scope.outcome(&Target::One(m), Action::Admin) == Outcome::Allow);
        // What's at home in a project they run moves to another one they run: whose it is the workspace
        // says (`Workspace::hands_over`), and a token of theirs has to administer it as well.
        let hands_over = as_user && administers && row.route == catalog::HOME_ROUTE;
        let ok = taking_off || (!as_user && administers);
        let user = person.as_ref().filter(|_| as_user && !ok).map(|p| p.user.clone());
        let kind = params.iter().find(|(k, _)| k == "kind").and_then(|(_, v)| roll_workspace::Kind::parse(v).ok());
        let project = params.iter().find(|(k, _)| k == "id").map(|(_, v)| v.clone());
        let own = match (user, kind, project) {
            (Some(u), Some(k), Some(p)) => {
                let a = access.clone();
                tokio::task::spawn_blocking(move || {
                    a.workspace.get().is_some_and(|ws| {
                        (hands_over && ws.hands_over(&u, k, &r#ref))
                            || ws.owned_by(&u, k, &r#ref)
                            || (roll_workspace::members::HOME_KINDS.contains(&k) && ws.home_of(k, &r#ref).ok().flatten().as_deref() == Some(p.as_str()))
                            // An org's owners and admins put the org's own repos on its projects.
                            || ws.places_for_org(&u, &p, k, &r#ref)
                    })
                })
                .await
                .unwrap_or(false)
            }
            _ => false,
        };
        if !ok && !own {
            outcome = Outcome::Deny;
        }
    }
    // Taking something out of what a guardrail names loosens it: refused before anyone is asked,
    // and asked again by the product inside its write (`roll_auth::Fixed`).
    if row.takes_out.is_some() {
        if outcome != Outcome::Deny {
            crate::takes_out::check(&access, &guard, row, &ctx.method, &params, decoded(&json_body)).await;
        }
        parts.extensions.insert(guard.fixed().clone());
    }
    // A storage credential in the answer opens buckets the request only names, or every one: no
    // guardrail about one of them is passed by it. Only the policy is asked: the grant's own rules
    // reach every bucket already, or the request is refused.
    let left = match outcome {
        Outcome::Deny => None,
        _ => crate::opens::check(&access, &guard, row, ctx.list_prefix.as_deref(), decoded(&json_body), as_user).await,
    };
    // Copying another environment's values (apps' `variables_from`) is reading them: it needs
    // reveal on the same resource there too, and the request gets the weaker of the two. When the
    // copy decides, the approval is about the environment copied from.
    // What the request itself does, and the second checks it took (a copy's or a link's reveal):
    // each is its own audit row, so what a token used ("Tighten to what it used") has them all.
    let own = (action, describe(&target));
    // What the request's own action decided, before a copy or a lend may decide instead: a lent
    // secret's approval names it too when it asked as well (one approval covers both).
    let own_outcome = outcome;
    // The rule behind `outcome` as a copy or a lend decides instead (an approval names it).
    let mut rule = own_rule;
    // Each with the rule that decided it (its index in `scope`).
    let mut seconds: Vec<(&'static str, Action, Option<String>, Option<usize>)> = Vec::new();
    // A deploy past a freeze used `deploy` as well as `admin`.
    seconds.extend(raised.map(|a| (row.product, a, own.1.clone(), scope.decide(&target, a).1)));
    let mut asked_env: Option<String> = None;
    let mut asked_path: Option<String> = None;
    // What it needs of other resources (a copy's source, a link, what moves) that isn't allowed
    // outright. The approval is about one of these (`head`) or about the request's own action, and
    // names every other one, so whoever a rule of the policy names for any of them decides it.
    let mut beside: Vec<Needed> = Vec::new();
    let mut head: Option<roll_auth::scope::Rule> = None;
    // What a yes lets the product do for this request alone, besides what `lent_rules` already
    // hands over: roll secrets asks the grant again about every environment it copies from.
    let mut on_yes: Vec<roll_auth::scope::Rule> = Vec::new();
    // What it names beside its own resource decides nothing once its own action is refused, and nobody is asked instead.
    let refused = outcome == Outcome::Deny && !ctx.grant.ask_otherwise;
    if !refused
        && let Some(c) = copy_outcome(&access, row, &params, &target, (decoded(&json_body), original.query()), &scope, Some(&guard)).await
    {
        seconds.push((row.product, Action::Reveal, own.1.clone(), c.rule));
        if rank(c.outcome) < rank(outcome) {
            (outcome, action, rule) = (c.outcome, Action::Reveal, c.rule);
            (asked_env, asked_path) = (Some(c.environment), c.path);
            head = c.asks.first().map(|n| n.rule.clone());
        }
        on_yes.extend(c.asks.iter().map(|n| n.rule.clone()));
        beside.extend(c.asks);
    }
    // Handing another resource's credentials to this one (apps' links) is revealing them: when
    // that decides, the request (and its approval) is about the linked resource.
    let mut lent: Option<(&'static str, String)> = None;
    // Which of several it's about, when a refusal (which names them all) asks a person instead.
    let mut lent_first: Option<String> = None;
    // A lent secret's folder, when one decided (an approval keeps to it), and the exact rules the
    // grant handed to the product gets for the lent secrets its own rules don't allow: the request
    // gets this far only allowed or approved, and roll secrets checks the caller again inside.
    let mut lent_folder: Option<(String, String)> = None;
    let mut lent_key: Option<String> = None;
    let mut lent_rules: Vec<roll_auth::scope::Rule> = Vec::new();
    // A person's session: what it lends of a product people aren't members of is theirs to read
    // there (`lend_outcome`'s `session_of`). A token's own rules decide for it, and its person is
    // asked below.
    let session_of = person.as_ref().filter(|_| session).map(|p| p.user.clone());
    let turn_bot = ctx.grant.created_by.strip_prefix(crate::turns::CREATED_BY).filter(|_| crate::turns::is_turn(&ctx.grant.created_by)).map(str::to_string);
    let turn = turn_bot.as_deref().map(|b| (b, &*ctx.grant.id));
    if !refused
        && let Some(l) = lend_outcome(&access, row, &params, decoded(&json_body), &target, &scope, as_user, session_of.as_deref(), Some(&guard), turn).await
    {
        seconds.extend(l.all.into_iter().map(|(p, a, r, rule)| (p, a, Some(r), rule)));
        // A lend with secrets to hand over decides a tie too: an approval then names the secret,
        // never only the route's own resource while handing the secret over. Its rules go to the
        // product only when it decided (what was asked about is what's allowed).
        if rank(l.outcome) < rank(outcome) || (!l.grants.is_empty() && rank(l.outcome) == rank(outcome)) {
            (outcome, action, rule) = (l.outcome, l.action, l.rule);
            (asked_env, asked_path) = (None, None);
            lent = Some((l.product, if l.outcome == Outcome::Ask { l.id.clone() } else { l.every }));
            lent_first = Some(l.id);
            lent_folder = l.folder;
            lent_key = l.key;
            lent_rules = l.grants.into_iter().chain(l.reads).collect();
            head = l.asks.first().map(|n| n.rule.clone());
            beside.extend(l.asks);
        } else if l.outcome == Outcome::Allow {
            // Allowed outright (the token's rules, or an approval remembered as one): only the
            // reading the product does to find the secret.
            lent_rules = l.reads;
        } else {
            on_yes.extend(l.grants.into_iter().chain(l.reads));
            beside.extend(l.asks);
        }
    }
    // A person's token on a member product reaches only what their session does too, creates
    // included (its rules may say `*`: it never makes something in a project its person isn't
    // in, nor where their role doesn't). Only a create that's a person's own, naming no project
    // (`PERSON_OWN_UNPLACED`: their own search cluster), is theirs to make.
    let own_create = matches!(target, Target::Create { project: None, .. }) && catalog::PERSON_OWN_UNPLACED.iter().any(|(m, r)| *m == ctx.method && *r == row.route);
    if let Some(w) = &within
        && roll_auth::roles::MEMBER_PRODUCTS.contains(&row.product)
        && !matches!(row.target, Tgt::AnyGrant | Tgt::List { .. } | Tgt::Product)
        && !own_create
    {
        let (o, a, _) = weakest(&needs, &w.scope, &target);
        if o != Outcome::Allow {
            if unread(&target) {
                return unavailable();
            }
            ctx.audit(Some(row), Some(a), describe(&target), "deny", None, StatusCode::FORBIDDEN);
            let offer = elevation_offer(&access, &ctx, person.as_ref(), &target, a, row.product).await;
            return refuse_session(&w.scope, &target, a, row.product, named.as_deref(), offer);
        }
    }
    // What it hands this resource from others (a branch's parent, a remote) its session must
    // reach too: a member product's by the session's rules, any other's (the repo a service builds
    // from) by what the person may do there themselves, never by the session's rules, which hold
    // none for it. One it doesn't answers as missing, as a stranger's resource does.
    if !refused
        && let Some(w) = &within
        && roll_auth::roles::MEMBER_PRODUCTS.contains(&row.product)
        && let Some(l) = lend_outcome(&access, row, &params, decoded(&json_body), &target, &w.scope, true, ctx.grant.user.as_deref(), None, None).await
        && l.outcome != Outcome::Allow
    {
        ctx.audit(Some(row), Some(l.action), Some(l.every.clone()), "deny", None, StatusCode::NOT_FOUND);
        return refuse_lent(l.product, l.action);
    }
    // So must the values it copies from another environment of the resource (`variables_from`):
    // they'd be read in the one they're copied to.
    if !refused
        && let Some(w) = &within
        && roll_auth::roles::MEMBER_PRODUCTS.contains(&row.product)
        && let Some(c) = copy_outcome(&access, row, &params, &target, (decoded(&json_body), original.query()), &w.scope, None).await
        && c.outcome != Outcome::Allow
    {
        ctx.audit(Some(row), Some(Action::Reveal), describe(&target), "deny", None, StatusCode::FORBIDDEN);
        return refuse_session(&w.scope, &target, Action::Reveal, row.product, named.as_deref(), None);
    }
    // A bot's turn's grant is never wider than the grant that asked the turn (docs/code/bots.md
    // §5.14): that grant, as it is now, decides too, and the weaker wins; one that ended refuses.
    // A routine's standing approval never answers what that grant itself asks or refuses (§5.12):
    // it passes only what the grant that made the routine could do on its own.
    // What it lends (the repo a service builds from, even behind a route any grant may call: a
    // plan's, an import's) is weighed by that grant too.
    let mut asked_allows = true;
    let mut asked_scope: Option<Arc<Scope>> = None;
    // The request's own actions that grant doesn't allow outright.
    let mut asked_needs: Vec<Action> = Vec::new();
    if crate::turns::is_turn(&ctx.grant.created_by) && (!matches!(row.target, Tgt::AnyGrant) || row.lends.is_some()) {
        let (a, g) = (access.clone(), ctx.grant.id.clone());
        // That grant as the gate would take it now (decide.rs's checks): honoured (not revoked,
        // expired, suspended…), its lineage still covering it, and its effective rules.
        let policy = policy.clone();
        let asking = blocking(move || {
            let Some(asked) = a.store.asked_within(&g)? else { return Ok(None) };
            let now = code_sql::now_ms();
            let lineage = a.store.lineage_holds_with(&asked, now, None)?;
            let honoured = a.standing(&asked, now)? == crate::Standing::Honoured && lineage;
            Ok(Some(honoured.then(|| (asked.effective(now, |r| policy.asks_again(r)).0, asked.user.is_some()))))
        })
        .await;
        match asking {
            Ok(None) => {}
            Ok(Some(None)) => {
                ctx.audit(Some(row), Some(action), describe(&target), "deny", None, StatusCode::FORBIDDEN);
                return deny(StatusCode::FORBIDDEN, "insufficient_scope", "the token that asked this bot's turn has ended or isn't honoured now: ask again with a token that works".into(), json!({}));
            }
            Ok(Some(Some((rules, asked_person)))) => {
                asked_under.push(rules.clone());
                if !matches!(row.target, Tgt::AnyGrant) {
                    let (o, a, _) = weakest(&needs, &rules, &target);
                    if o != Outcome::Allow && unread(&target) {
                        return unavailable();
                    }
                    asked_allows = o == Outcome::Allow;
                    asked_needs = needs.iter().copied().filter(|a| rules.outcome(&target, *a) != Outcome::Allow).collect();
                    if rank(o) < rank(outcome) {
                        (outcome, action) = (o, a);
                    }
                }
                if let Some(l) = lend_outcome(&access, row, &params, decoded(&json_body), &target, &rules, asked_person, None, None, None).await {
                    asked_allows &= l.outcome == Outcome::Allow;
                    if rank(l.outcome) < rank(outcome) {
                        (outcome, action) = (l.outcome, l.action);
                        // Its approval is about what's lent, as the turn's own would be.
                        if l.outcome == Outcome::Ask && lent.is_none() {
                            head = l.asks.first().map(|n| n.rule.clone());
                            lent = Some((l.product, l.id));
                            (lent_folder, lent_key) = (l.folder, l.key);
                        }
                    }
                    beside.extend(l.asks);
                }
                // So are the values it copies from another environment (`variables_from`).
                if let Some(c) = copy_outcome(&access, row, &params, &target, (decoded(&json_body), original.query()), &rules, None).await {
                    asked_allows &= c.outcome == Outcome::Allow;
                    if rank(c.outcome) < rank(outcome) {
                        (outcome, action) = (c.outcome, Action::Reveal);
                        // Its approval is about the environment copied from: what the turn lends
                        // was allowed outright, or this wouldn't be the weaker.
                        if c.outcome == Outcome::Ask {
                            lent = None;
                            head = c.asks.first().map(|n| n.rule.clone());
                            (asked_env, asked_path) = (Some(c.environment), c.path);
                        }
                    }
                    beside.extend(c.asks);
                }
                asked_scope = Some(Arc::new(rules));
            }
            Err(_) => return deny(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "access is unavailable; try again".into(), json!({})),
        }
    }
    // "Ask for anything else": what the rules refuse asks a person instead. Operator-only routes
    // were refused before any rule; a move between projects stays refused.
    let asks_otherwise = outcome == Outcome::Deny && ctx.grant.ask_otherwise && catalog::placement(row, &params).is_none();
    if asks_otherwise {
        outcome = Outcome::Ask;
        if let (Some((_, id)), Some(first)) = (lent.as_mut(), lent_first) {
            *id = first;
        }
    }
    // A bot's turn's grant asks its person about what's a person's own act, whatever its rules say
    // (making an org: crate::turns::ASKS).
    if outcome == Outcome::Allow && crate::turns::is_turn(&ctx.grant.created_by) && crate::turns::ASKS.iter().any(|(m, r)| *m == ctx.method && *r == ctx.route) {
        outcome = Outcome::Ask;
    }
    // A bot's turn works in its space (docs/code/bots.md §4.5, §5.14): a change it'd make in another
    // asks its person (roll code shows the card as the placement card); reading isn't limited here.
    // Asked for an ask too, so its card is the placement card and the space's own rules decide
    // first; a failure to look holds the request, never lets it through as "no crossing".
    // Classified by the request's own actions (any change in it), never by an action a lend or the
    // asking grant put in their place: a write that lends a read still crosses.
    let changes = needs.iter().any(|a| !matches!(a, Action::Read | Action::Scan));
    let mut crossing: Option<String> = None;
    if matches!(outcome, Outcome::Allow | Outcome::Ask) && crate::turns::is_turn(&ctx.grant.created_by) && changes {
        let (a, g, t, user) = (access.clone(), ctx.grant.id.clone(), target.clone(), ctx.grant.user.clone());
        let own_create = ctx.method == "POST" && ctx.route == "/v1/workspace/projects";
        // A new project in an org it names is that org's, not its person's own.
        let org = own_create.then(|| decoded(&json_body).and_then(|b| b["org"].as_str()).map(str::to_string)).flatten();
        match blocking(move || a.turn_crossing(&g, &t, user.as_deref(), own_create, org.as_deref())).await {
            Ok(Some(dest)) => {
                // Whether the bot may work there at all (an org's `personal_bots`, an owner's
                // `personal_work`), as roll code says now: decided here, wherever its approval
                // came from (the chat's card, the approvals page).
                let bot = ctx.grant.created_by.strip_prefix(crate::turns::CREATED_BY).unwrap_or_default().to_string();
                let (a, g, d) = (access.clone(), ctx.grant.id.clone(), dest.clone());
                // No roll code here to ask (a node without it): unavailable, never let through.
                let Some(f) = a.resolvers.turn_space.clone() else {
                    return deny(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "roll can't check that space's rules for this bot here; try again".into(), json!({}));
                };
                let may = tokio::task::spawn_blocking(move || f(&bot, &g, &d)).await.unwrap_or(false);
                if !may {
                    ctx.audit(Some(row), Some(action), describe(&target), "deny", None, StatusCode::FORBIDDEN);
                    return deny(StatusCode::FORBIDDEN, "not_its_space", format!("this bot doesn't work in that space ({dest}): its owner's or the org's settings keep it out"), json!({}));
                }
                crossing = Some(dest);
                outcome = Outcome::Ask;
            }
            Ok(None) => {}
            // Unknown where it lands: held as unavailable, never an ask an earlier approval with
            // no destination could answer.
            Err(_) => return deny(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "roll couldn't tell which space this lands in; try again".into(), json!({})),
        }
    }
    // A session never asks (its roles only allow); a list it can't see whole is filtered to what it
    // can (a person in no project sees an empty list); anything else it can't do is refused.
    if session {
        if outcome == Outcome::Ask {
            outcome = Outcome::Deny;
        }
        if outcome == Outcome::Deny && matches!(row.target, Tgt::List { .. }) {
            outcome = Outcome::Allow;
        } else if outcome == Outcome::Deny
            && let Some((product, id)) = lent.as_ref().filter(|(p, _)| !roll_auth::roles::MEMBER_PRODUCTS.contains(p))
        {
            // A lent resource of a product people aren't members of decided: it's that resource
            // they can't reach (their role in the project has nothing to do with it), answered as
            // missing, as that product answers a stranger's.
            ctx.about = Some(*product);
            ctx.audit(Some(row), Some(action), Some(id.clone()), "deny", None, StatusCode::NOT_FOUND);
            return refuse_lent(product, action);
        } else if outcome == Outcome::Deny {
            let offer = elevation_offer(&access, &ctx, person.as_ref(), &target, action, row.product).await;
            let refusal = refuse_session(&scope, &target, action, row.product, named.as_deref(), offer);
            // The row says what decided it, as a token's refusal does (a lent resource, when one did).
            ctx.about = lent.as_ref().map(|(p, _)| *p);
            ctx.audit(Some(row), Some(action), lent.as_ref().map(|(_, id)| id.clone()).or_else(|| describe(&target)), "deny", None, refusal.status());
            return refusal;
        }
    }
    // A list that never asks (`Row::never_asks`: the MCP registry, which clients poll) where the
    // rules would: answered, keeping only the items they allow outright (`post_process`).
    let quiet_list = row.never_asks && outcome == Outcome::Ask;
    if quiet_list {
        outcome = Outcome::Allow;
    }
    let resource = lent.as_ref().map(|(_, id)| id.clone()).or_else(|| describe(&target));
    let about = lent.as_ref().map_or(row.product, |(p, _)| p);
    ctx.about = lent.as_ref().map(|(p, _)| *p);
    // An agent asks a person first for what the policy says agents always ask about, whatever its
    // token allows; roll's unattended work for the grant is refused rather than asked.
    let mut agent_asked = false;
    // Or asks about it too, whatever else does: no standing approval answers that.
    let mut policy_asks = false;
    if outcome == Outcome::Allow && agent {
        let env = match &target {
            Target::One(r) => r.environment.clone(),
            _ => None,
        };
        // Any of the actions the request needs (what it lends was asked above).
        let asks = |a: Action| policy.agent_asks(about, a, env.as_deref(), Some(now));
        if let Some(a) = std::iter::once(action).chain(needs.iter().copied().filter(|_| lent.is_none())).find(|a| asks(*a)) {
            (outcome, action) = (Outcome::Ask, a);
            (agent_asked, policy_asks) = (true, true);
        }
    } else if outcome == Outcome::Ask && agent {
        let env = match (&target, lent.is_some()) {
            (_, true) => lent_folder.as_ref().map(|f| f.0.clone()),
            (Target::One(r), _) => asked_env.clone().or_else(|| r.environment.clone()),
            _ => None,
        };
        policy_asks = policy.agent_asks(about, action, env.as_deref(), Some(now));
        // The reason it asks, unless the token's own rules ask as well.
        let own_ask = asks_otherwise || rule.and_then(|i| scope.0.get(i)).is_some_and(|r| r.actions.get(&action) == Some(&roll_auth::scope::Effect::Ask));
        agent_asked = policy_asks && !own_ask;
    }
    // Daily quotas (docs/permissions.md, "Quotas"): a request the rules allow is counted against
    // the quota of the rule that allowed each action it needs (and its parent token's, for an
    // exchanged child), in one write before the product runs, so a call that fails still counts.
    // Past one, that rule asks and the others decide again. A deciding rule without a quota costs
    // nothing here; a hop's owner was counted for already; a session has no quotas.
    let mut over_quota: Option<crate::store::Over> = None;
    if outcome == Outcome::Allow
        && !session
        && !quiet_list
        && !decided_before
        && guard.hit().is_none()
        && !guard.unsure()
        && !matches!(row.target, Tgt::AnyGrant)
        && needs.iter().any(|a| scope.decide(&target, *a).1.is_some_and(|i| scope.0[i].quota_for(*a).is_some()))
    {
        let (a, g, s, t, n) = (access.clone(), ctx.grant.clone(), (*scope).clone(), target.clone(), needs.clone());
        let settled = match blocking(move || a.store.charge(&g, &s, &t, &n, now, true)).await {
            Ok(s) => s,
            Err(e) => return e.into_response(),
        };
        scope = Arc::new(settled.scope);
        let (o, a, r) = weakest(&needs, &scope, &target);
        if rule == own_rule {
            rule = r;
        }
        own_rule = r;
        if let Some(over) = settled.over {
            // A read-only token never asks, nor a list that never does: past its quota it's refused
            // until the day ends.
            if ctx.grant.read_only || row.never_asks {
                ctx.audit(Some(row), Some(over.action), resource.clone(), "deny", None, StatusCode::FORBIDDEN);
                return deny(StatusCode::FORBIDDEN, "over_quota", format!("this token is {}", over.words()), json!({ "quota": over.json(now) }));
            }
            (outcome, action) = (Outcome::Ask, over.action);
            if o == Outcome::Allow {
                // An ancestor's quota: its own rules still allow.
                rule = r;
            } else {
                (action, rule) = (a, r);
            }
            over_quota = Some(over);
        }
    }
    let quota_decided = over_quota.as_ref().and_then(|o| o.decided(&temporary));
    // Which rule allowed or asked: one no rule allowed got this far only by "ask for anything else".
    let decided = |rule: Option<usize>| match rule {
        Some(i) => ctx.grant.decided(&scope, &temporary, i),
        None => asks_otherwise.then_some(crate::decided::Decided::AskOtherwise),
    };
    // A guardrail refuses what the grant allowed or would ask about, and what it refused anyway:
    // no approval, remembered or not, gets past it (docs/permissions.md, "Guardrails").
    if let Some((index, n)) = guard.hit() {
        let allowed_by = if outcome == Outcome::Deny { None } else { decided(rule) };
        let outside = crate::guardrails::outside(n, &target).filter(|_| guard.why_moved().is_none());
        let resource = guard.named(row).or(resource);
        ctx.audit_decided(Some(row), Some(action), resource.clone(), "deny", None, StatusCode::FORBIDDEN, Some(crate::guardrails::decided(index, n, allowed_by, outside.clone())));
        return crate::guardrails::refusal(index, n, outside.as_ref(), guard.why_moved());
    }
    // One that couldn't be judged holds what the grant allowed or would ask about.
    if guard.unsure() && outcome != Outcome::Deny {
        return deny(StatusCode::SERVICE_UNAVAILABLE, "unavailable", crate::guardrails::UNSURE.into(), json!({}));
    }
    // The flow guard (docs/mcp.md, "Flow guard"): an agent whose token read outside text and
    // private data in the last hour asks before a call that sends data out, and one whose token
    // read outside text asks before a call at the policy's `flow_guard_acts`. It only ever turns an
    // allow into an ask or a refusal, so a guardrail's refusal above always wins; a hop's owner was
    // decided for already.
    // A service's own deploy (docs/mcp.md, "Flow guard"): checked once, and what was checked (the
    // head and the live deployment) pinned for roll apps, which refuses the deploy if either moved.
    // A pin from anywhere else never reaches the product.
    // On the service's owner, a forward from the node that checked carries the pin signed
    // (`roll_cluster::Pin`): roll apps gets it there too, and a client's header never.
    parts.headers.remove(roll_auth::OWN_DEPLOY_HEADER);
    // An admin's override (past a freeze, a hold) is never a service's own deploy.
    let overriding = row.admin_if.is_some_and(|h| parts.headers.contains_key(h));
    let own_pin = if row.own_deploy && ctx.mcp.is_some() && !overriding { own_deploy(&access, &params, decoded(&json_body)).await } else { None };
    let hop_pin = parts.extensions.get::<roll_cluster::Forwarded>().filter(|_| row.own_deploy).and_then(|f| f.pin.clone());
    if let Some(pin) = own_pin.clone().or(hop_pin)
        && let Ok(v) = axum::http::HeaderValue::from_str(&pin)
    {
        parts.headers.insert(roll_auth::OWN_DEPLOY_HEADER, v);
        parts.extensions.insert(roll_cluster::Pin(pin));
    }
    // What a routine's standing approval may answer (docs/code/bots.md §5.12): a plain `write` ask
    // its asking grant allows on its own, never what the policy asks (`agents_ask`, an approval
    // rule's approvers, `flow_guard: refuse`), an override's `admin`, or a change in another space.
    let standing_may = {
        let env = match &target {
            Target::One(r) => r.environment.clone(),
            _ => None,
        };
        own_pin.is_some()
            && asked_allows
            && action == Action::Write
            && !overriding
            && !policy_asks
            && crossing.is_none()
            && policy.flow_guard != crate::flow::FlowGuard::Refuse
            && !policy.gated(about, action.as_str(), env.as_deref())
    };
    let mut flow: Option<(String, String)> = None;
    let mut passed: Option<roll_auth::Approved> = None;
    if outcome == Outcome::Allow
        && agent
        && !decided_before
        && policy.flow_guard != crate::flow::FlowGuard::Off
        && let Some(m) = &ctx.mcp
        && let Some((why, egress)) = flow_held(&access, m, row, pin.as_ref(), &target, &params, action, &needs, decoded(&json_body), own_pin.is_some(), &ctx.grant.taint, flow_acts(&ctx.grant, policy.flow_guard_acts)).await
    {
        // What a yes lets through for the hour: this call (its tool and arguments) to this
        // destination, never another tool's or other arguments' (docs/mcp.md, "Flow guard").
        let key = format!("{} {}", m.binding(), describe(&target).unwrap_or_default());
        let (a, g, k) = (access.clone(), ctx.grant.id.clone(), key.clone());
        // A routine's standing approval answers acting on outside text for exactly the service's
        // own deploy: its person said yes to it ahead, for a run that reads (docs/code/bots.md
        // §5.12). Never data going out.
        let standing = if !egress && standing_may { standing_approval(&access, &ctx.grant.id, &params).await } else { None };
        let found = match standing {
            Some(s) => Ok(Some(s)),
            None => blocking(move || a.store.flow_pass(&g, &k)).await.map(|p| p.map(|(apr, until)| roll_auth::Approved { id: apr.into(), by: Vec::new(), until: Some(until) })),
        };
        match found {
            // A person let this call through for the hour: allowed, their approval named.
            Ok(Some(ok)) if ok.until.is_none() => passed = Some(ok),
            Ok(Some(ok)) => {
                let (a, id) = (access.clone(), ok.id.to_string());
                let by = blocking(move || a.store.approval(&id)).await.map(|a| approvers(&a)).unwrap_or_default();
                passed = Some(roll_auth::Approved { by, ..ok });
            }
            Ok(None) if policy.flow_guard == crate::flow::FlowGuard::Refuse => {
                ctx.audit_decided(Some(row), Some(action), resource.clone(), "deny", None, StatusCode::FORBIDDEN, decided(rule));
                return deny(StatusCode::FORBIDDEN, crate::flow::REFUSED, format!("refused by roll's flow guard: {why}. roll's policy refuses such calls (flow_guard: refuse)"), json!({ "flow": why }));
            }
            Ok(None) => {
                outcome = Outcome::Ask;
                flow = Some((why, key));
            }
            Err(e) => return e.into_response(),
        }
    }
    // Unusual behaviour (docs/permissions.md, "Unusual behaviour"): a token's or agent's first use
    // in its month of a product, an action or an upstream tool, or a spike against its own days,
    // is an alert; with the policy's `unusual: ask` it asks a person first, as the flow guard does.
    // It only ever turns an allow into an ask: a guardrail's refusal above wins. A person's
    // session, roll's quiet probes and a hop's owner (decided for already) aren't held, and roll's
    // own work for a grant is told about but never asks.
    let mut unusual: Option<(String, Vec<String>)> = None;
    let held = !session && !decided_before && !matches!(row.target, Tgt::AnyGrant) && ctx.mcp.as_ref().is_none_or(|m| !m.quiet || m.unattended);
    if held && (outcome == Outcome::Allow || flow.is_some()) {
        let tool = crate::unusual::tool_of(row.route, own.1.as_deref());
        let asks = policy.unusual == crate::unusual::Unusual::Ask && outcome == Outcome::Allow && !ctx.grant.read_only && !row.never_asks && ctx.mcp.as_ref().is_none_or(|m| !m.unattended);
        let mut found = access.unusual(&ctx.grant.id, row.product, own.0, tool.as_deref(), now, false).await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, grant = %ctx.grant.id, "reading a grant's month for unusual behaviour");
            Vec::new()
        });
        // Read again before asking anyone: another node's count, or a person's yes, may be newer.
        if asks && !found.is_empty() {
            found = access.unusual(&ctx.grant.id, row.product, own.0, tool.as_deref(), now, true).await.unwrap_or(found);
        }
        if !found.is_empty() {
            // A read region can't claim telling it: the home does, until its replica says it was.
            if ctx.access.store.db.is_read_only() {
                if !access.unusual_all_told(&ctx.grant.id, &found, now).await {
                    return to_home();
                }
            } else {
                access.tell_unusual(&ctx.grant, &found, asks, now);
            }
        }
        let mut goes_on = outcome == Outcome::Allow;
        if asks && !found.is_empty() {
            let keys: Vec<String> = found.iter().map(crate::unusual::Finding::pass).collect();
            let (a, g, k) = (access.clone(), ctx.grant.id.clone(), keys.clone());
            match blocking(move || a.store.unusual_passes(&g, &k)).await {
                // A person let it through today: allowed, their approval named.
                Ok((passes, Some((apr, until)))) if passes.len() == keys.len() => {
                    let (a, id) = (access.clone(), apr.clone());
                    let by = blocking(move || a.store.approval(&id)).await.map(|a| approvers(&a)).unwrap_or_default();
                    passed = Some(roll_auth::Approved { id: apr.into(), by, until: Some(until) });
                }
                Ok(_) => {
                    outcome = Outcome::Ask;
                    goes_on = false;
                    unusual = Some((crate::unusual::why(&found), keys));
                }
                Err(e) => return e.into_response(),
            }
        }
        if goes_on {
            access.unusual_used(&ctx.grant.id, row.product, own.0, tool.as_deref(), now);
        }
    }
    // One yes covers every action the request needs. It's asked for at the one an approval rule is
    // about, so that rule's people decide: a deploy past a freeze under a rule about deploys is
    // never one person's to approve because it's admin as well. The approval names the others too,
    // and where it's about another resource, the request's own.
    let elsewhere = lent.is_some() || asked_env.is_some();
    let mut too: Vec<Action> = Vec::new();
    if outcome == Outcome::Ask {
        needs.sort_by(|a, b| b.cmp(a));
        needs.dedup();
        let both = raised.is_some() && needs.contains(&Action::Admin);
        let asks = |a: Action| asked_needs.contains(&a) || guard.held(scope.outcome(&target, a), &target, a) != Outcome::Allow;
        // What raised it is asked about with what it was.
        let any = needs.iter().any(|a| asks(*a));
        let asks = |a: Action| (both && any) || asks(a);
        if matches!(row.target, Tgt::AnyGrant) {
            // Any grant may call it: only what it lends is asked about.
        } else if elsewhere {
            too = needs.iter().copied().filter(|a| asks(*a)).collect();
        } else {
            let env = match &target {
                Target::One(r) => r.environment.as_deref(),
                _ => None,
            };
            let first = action;
            if let Some(a) = needs.iter().copied().find(|a| policy.gated(about, a.as_str(), env)) {
                action = a;
            }
            too = needs.iter().copied().filter(|a| *a != action && (*a == first || asks(*a))).collect();
        }
        // The same thing once: a bot's turn needs it of its own rules and of who asked the turn.
        let mut seen = std::collections::HashSet::new();
        beside.retain(|n| seen.insert(serde_json::to_string(&n.rule).unwrap_or_default()));
        // Nobody reads a card of a hundred things, and each is compared with the others.
        if beside.len() > MAX_BESIDE {
            ctx.audit(Some(row), Some(action), resource.clone(), "deny", None, StatusCode::BAD_REQUEST);
            return deny(StatusCode::BAD_REQUEST, "asks_too_much", format!("this needs somebody's yes for {} other things, and one yes covers {MAX_BESIDE} at most: ask for fewer at once", beside.len()), json!({}));
        }
    }
    // What else would ask about a list that never asks (the policy's `agents_ask`) refuses it.
    if row.never_asks && outcome == Outcome::Ask {
        ctx.audit_decided(Some(row), Some(action), resource.clone(), "deny", None, StatusCode::FORBIDDEN, decided(rule));
        return deny(StatusCode::FORBIDDEN, "forbidden", format!("roll's policy asks a person first when an agent does this, and {} never asks: refused", ctx.route), json!({}));
    }
    let mut approved: Option<roll_auth::Approved> = None;
    let mut approved_rule: Option<roll_auth::scope::Rule> = None;
    // A rule's ask that a routine's standing approval answers (docs/code/bots.md §5.12): only the
    // service's own deploy, never what the flow guard, unusual behaviour or a quota asks about.
    // The flow guard looks only at what the rules allow, so for a rule's ask it's asked here too:
    // what it would hold, a standing approval never answers.
    // The person asked hears why the guard holds it too.
    let standing = match (outcome, &own_pin, &ctx.mcp) {
        (Outcome::Ask, Some(_), Some(m)) if standing_may && !decided_before && flow.is_none() && unusual.is_none() && over_quota.is_none() => {
            let held = match policy.flow_guard {
                crate::flow::FlowGuard::Off => None,
                _ => flow_held(&access, m, row, pin.as_ref(), &target, &params, action, &needs, decoded(&json_body), true, &ctx.grant.taint, flow_acts(&ctx.grant, policy.flow_guard_acts)).await,
            };
            match held {
                Some((why, true)) => {
                    flow = Some((why, format!("{} {}", m.binding(), describe(&target).unwrap_or_default())));
                    None
                }
                None | Some((_, false)) => standing_approval(&access, &ctx.grant.id, &params).await,
            }
        }
        _ => None,
    };
    match outcome {
        Outcome::Ask if standing.is_some() => approved = standing,
        Outcome::Deny => {
            ctx.audit_decided(Some(row), Some(action), resource.clone(), "deny", None, StatusCode::FORBIDDEN, crate::decided::with_unmet(None, &unmet));
            let what = resource.as_deref().map_or_else(|| about.to_string(), |r| format!("{about} {r}"));
            // A body that decides between reading and writing (Postgres SQL), from a grant that may
            // read there: the fix is to send it as a read, never to widen the grant to write.
            let reads = row.reads_with.filter(|_| action != Action::Read && lent.is_none() && asked_env.is_none() && weakest(&[Action::Read], &scope, &target).0 != Outcome::Deny);
            // Where a person can allow it: the token's page with this rule proposed (they decide;
            // nothing widens by itself). Not for a workload's token, which is fixed.
            let widen = (ctx.grant.kind != "workload" && reads.is_none()).then(|| {
                let (id, index) = match (&lent, &target) {
                    (Some((_, id)), _) => (Some(id.clone()), None),
                    // As a rule can hold it: a tool's value no rule names exactly proposes the
                    // tool, never the other names a `,` in the value would read as.
                    (None, Target::One(r)) => (r.id.clone(), r.index.as_deref().map(|ix| roll_auth::scope::rule_index(about, ix))),
                    _ => (None, None),
                };
                let mut q = url::form_urlencoded::Serializer::new(String::new());
                q.append_pair("add", &format!("{about}:{}", action.as_str()));
                if let Some(id) = &id {
                    q.append_pair("id", id);
                }
                if let Some(ix) = &index {
                    q.append_pair("index", ix);
                }
                format!("{}/dashboard/access/tokens/{}?{}", access.web_url(), ctx.grant.id, q.finish())
            });
            // What the token itself may ask for (an access request), when it was made to ask people
            // and it's not about tokens and approvals.
            let asks = ctx.grant.ask_otherwise || ctx.grant.rules.0.iter().any(|r| r.actions.values().any(|e| *e == roll_auth::scope::Effect::Ask));
            let request = (widen.is_some() && asks && about != "access").then(|| {
                let mut r = json!({ "product": about, "action": action, "for": "1h", "reason": "<why you need it>" });
                if let Some(id) = &resource {
                    r["resource"] = json!(id);
                }
                r
            });
            // Step-up (MCP's `insufficient_scope` challenge): an OAuth connection's refused tool call
            // keeps the one rule it needed, for the consent screen to propose to its person; the
            // challenge carries only the id, so a client never chooses what's proposed.
            // Only where adding that rule would let the call through: not a move between projects, a
            // copy or a link (another check decided), not access's own rules, not roll's quiet probes.
            let worth = ctx.grant.kind == "oauth"
                && ctx.mcp.as_ref().is_some_and(|m| !m.quiet)
                && widen.is_some()
                && about != "access"
                && lent.is_none()
                && asked_env.is_none()
                && catalog::placement(row, &params).is_none()
                // Only what a rule names exactly as it was asked: a tool's value that would read
                // as a pattern or as other names (`acme/*`, `a,delete_repo`) proposes nothing,
                // so what a client sends never shapes the rule its person is shown.
                && match &target {
                    Target::One(r) => r.index.as_deref().is_none_or(|ix| roll_auth::scope::rememberable_part(about, ix)),
                    _ => true,
                };
            let step_up = if worth {
                let resources = match (&lent, &target) {
                    (Some((_, id)), _) => roll_auth::scope::Resources::Some(vec![roll_auth::scope::Selector::Id { id: id.clone(), index: None }]),
                    (None, Target::One(r)) if r.id.is_some() => roll_auth::scope::Resources::Some(vec![roll_auth::scope::Selector::Id { id: r.id.clone().unwrap_or_default(), index: r.index.clone() }]),
                    _ => roll_auth::scope::Resources::All,
                };
                let rule = roll_auth::scope::Rule {
                    product: about.to_string(),
                    resources,
                    environments: None,
                    paths: None,
                    unprotected: false,
                    keys: None,
                    hours: None,
                    quota: None,
                    within: None,
                    actions: [(action, roll_auth::scope::Effect::Allow)].into_iter().collect(),
                };
                let mut wider = (*scope).clone();
                wider.0.push(rule.clone());
                if weakest(&needs, &wider, &target).0 == Outcome::Allow {
                    let (a2, gid) = (access.clone(), ctx.grant.id.to_string());
                    tokio::task::spawn_blocking(move || a2.store.create_step_up(&gid, &rule)).await.ok().and_then(Result::ok)
                } else {
                    None
                }
            } else {
                None
            };
            let mut message = match (keys_only(&scope, &target, &needs, own_outcome, lent.is_some() || asked_env.is_some(), &ctx.route), reads) {
                (Some(m), _) => m,
                (None, Some(r)) => format!("this token can't {action} {what}, but it may read there: send it read-only ({})", r.how),
                (None, None) => match catalog::credential(row).and_then(|c| too_strong(&c, &scope, &target, &needs)) {
                    Some(why) => format!("this token can't {action} {what}: {why}"),
                    None => format!("this token can't {action} {what}"),
                },
            };
            // A rule would have allowed it within the operator's constraints: which, and how the
            // arguments missed them (never their values).
            if !unmet.is_empty() {
                message.push_str(&format!(" with these arguments ({})", unmet.iter().map(roll_auth::scope::Unmet::words).collect::<Vec<_>>().join("; ")));
            }
            let mut extra = json!({ "needs": { "product": about, "action": action, "resource": resource }, "widen": widen, "request": request, "step_up": step_up });
            if !unmet.is_empty() {
                extra["unmet"] = json!(unmet);
            }
            // The same request as a read, which the grant allows (or may ask for).
            if let Some(r) = reads {
                extra["retry_with"] = json!({ r.field: true });
            }
            return deny(StatusCode::FORBIDDEN, "forbidden", message, extra);
        }
        Outcome::Ask if decided_before => {
            // Asked and approved on the node that sent it here: the product is told so here too.
            if approved_before {
                let own: Vec<Action> = std::iter::once(action).filter(|_| !elsewhere).chain(too.iter().copied()).collect();
                lent_rules.extend(on_yes);
                lent_rules.extend(own_beside(row, &target, original.path(), &own, true));
            }
        }
        Outcome::Ask => {
            // A push is bound to its ref updates (the pack isn't read to ask about it).
            if let Some(c) = &git_commands {
                buffered = Some(c.clone());
            }
            if buffered.is_none() {
                match access.bodies.bytes(&who, body.take().unwrap_or_default(), crate::body::MOST).await {
                    Ok(b) => buffered = Some(b),
                    Err(why) => {
                        let large = why == crate::body::Unread::TooLarge;
                        let (status, code, why) = why.says();
                        ctx.audit(Some(row), Some(action), describe(&target), "deny", None, status);
                        return deny(status, code, if large { "the body is too large to ask about".into() } else { why }, json!({}));
                    }
                }
            }
            let bytes = buffered.clone().unwrap_or_default();
            // Bound to everything that decides what the request does: the method, path and body,
            // what it's about, and the headers that change it (account, project, reviewer, the
            // row's own, `X-Roll-Override`: an approval of a deploy is never one past a freeze, and
            // every other one the approval tells).
            let carries = crate::carries::of(row, &parts.headers, original.query(), bytes.is_empty(), resource.as_deref());
            let bound: Vec<String> = ["x-roll-account", "x-roll-project", "x-roll-user", "x-roll-agent"]
                .into_iter()
                .chain(row.admin_if)
                .map(|h| format!("{h}={}", parts.headers.get(h).and_then(|v| v.to_str().ok()).unwrap_or("")))
                .collect();
            // A flow guard's ask is bound to the call too, its tool and arguments: a fronted tool's
            // request is one of several the call makes, and another call can make the same one.
            let call = flow.as_ref().and(ctx.mcp.as_ref()).map(|m| format!("\ncall {}", m.binding())).unwrap_or_default();
            // A crossing is bound to where it lands and where the turn works: a project that
            // changed hands keeps its id, and its yes is no yes for another space.
            let crossed = match &crossing {
                Some(dest) => {
                    let (a, g) = (access.clone(), ctx.grant.id.clone());
                    match blocking(move || a.store.turn_space(&g)).await {
                        Ok(space) => format!("\ncrossing {dest} from {}", space.unwrap_or_default()),
                        Err(_) => return deny(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "roll couldn't tell which space this turn works in; try again".into(), json!({})),
                    }
                }
                None => String::new(),
            };
            let request_hash = hash(&format!(
                "{}\n{}\n{}\n{:?}\n{}{}{call}{crossed}",
                ctx.method,
                original.path_and_query().map_or("", |p| p.as_str()),
                hex::encode(sha2_of(&bytes)),
                target,
                bound.join("\n"),
                carries.bound
            ));
            let (environment, scope_path, scope_index) = match &target {
                // When a copy's source decided, the approval is about that folder: remembering it
                // allows exactly that.
                _ if lent.is_some() => (lent_folder.as_ref().map(|f| f.0.clone()), lent_folder.as_ref().map(|f| f.1.clone()), None),
                Target::One(r) => (asked_env.clone().or_else(|| r.environment.clone()), asked_path.clone().or_else(|| r.path.clone()), r.index.clone()),
                _ => (None, None, None),
            };
            // Everything else it needs: the approval says each, whoever a rule names for any of
            // them decides it, and what's remembered is all of them, as they were asked, so the next
            // call doesn't ask about the rest.
            let own_too = (!too.is_empty()).then(|| rule_about(row, &target, original.path(), &too));
            let mut also: Vec<roll_auth::scope::Rule> = own_too.into_iter().collect();
            let within = |e: Option<&str>| e.map(|e| format!(" in {e}")).unwrap_or_default();
            let own_env = match &target {
                Target::One(r) => within(r.environment.as_deref()),
                _ => String::new(),
            };
            let mut words: Vec<String> = also.iter().filter(|_| elsewhere).map(|_| format!("{} {}{}{own_env}", actions_in_words(&too), row.product, own.1.as_deref().map(|r| format!(" {r}")).unwrap_or_default())).collect();
            for n in &beside {
                if Some(&n.rule) != head.as_ref() && !also.contains(&n.rule) {
                    also.push(n.rule.clone());
                    words.push(n.words.clone());
                }
            }
            let with = match words.split_last() {
                Some((last, [])) => format!(", and {last}"),
                Some((last, rest)) => format!(", {}, and {last}", rest.join(", ")),
                None => String::new(),
            };
            // A lend's approval says what it lends (its product, folder) and what else it covers.
            let summary = lent.as_ref().map(|(p, id)| {
                let key = lent_key.as_ref().map(|k| format!(" {k}")).unwrap_or_default();
                let at = lent_folder.as_ref().map(|(e, f)| format!("{key} in {e}:{f}")).unwrap_or(key);
                let via = ctx.mcp.as_ref().map(|m| format!(", tool {}", m.tool)).unwrap_or_default();
                // A link hands the resource's credentials to a service's variables, which its code
                // reads: the person approves the lend, and nobody sees the value.
                if row.product == "apps" && row.route.contains("/links/{kind}/{ref}") && action == Action::Reveal {
                    let service = resource.as_deref().unwrap_or("the service");
                    return format!("lend {p} {id}{at} to service {service} (value not shown){with} ({} {}{via})", ctx.method, row.route);
                }
                format!("{action} {p} {id}{at}{with} ({} {}{via})", ctx.method, row.route)
            });
            let summary = summary.unwrap_or_else(|| {
                let line = redact::summary(row, action, &ctx.method, resource.as_deref(), ctx.mcp.as_ref().map(|m| &*m.tool));
                // The line starts with its action: every one of its own it covers, the one its
                // people are chosen for first.
                let own: Vec<Action> = std::iter::once(action).chain(too.iter().copied().filter(|_| !elsewhere)).collect();
                // Which environment, where the line names two things or a copy's source.
                let at = if let Some(e) = &asked_env { asked_path.as_ref().map_or_else(|| within(Some(e)), |p| format!(" in {e}:{p}")) } else if with.is_empty() { String::new() } else { own_env.clone() };
                line.replacen(action.as_str(), &actions_in_words(&own), 1).replacen(&format!(" ({} ", ctx.method), &format!("{at}{with} ({} ", ctx.method), 1)
            });
            // What it carries, before the call the line ends with.
            let mut summary = summary;
            let end = summary.rfind(&format!(" ({} ", ctx.method)).unwrap_or(summary.len());
            summary.insert_str(end, &crate::carries::in_words(&carries.told));
            let asked_rule = crate::decided::with_unmet(quota_decided.clone().or_else(|| decided(rule)), &unmet);
            let asked = Asked { headers: &parts.headers, path: original.path(), query: original.query().filter(|q| !q.is_empty()), path_and_query: original.path_and_query().map_or_else(|| original.path(), |p| p.as_str()), agent, body: &bytes, json: json_body.clone(), request_hash, args: asked_args.clone().or_else(|| ctx.args.clone()), environment, scope_path, scope_index, scope_key: lent_key.clone().filter(|_| lent.is_some()), product: about, summary, also, rule: asked_rule.clone(), flow: flow.clone(), unusual: unusual.clone(), quota: over_quota.as_ref().map(|o| (o.words(), o.json(now))), crossing: crossing.clone(), because: crate::decided::AskedBecause::gate(flow.is_some(), unusual.is_some(), agent_asked, over_quota.is_some(), asked_rule), asked_under, agents_ask: &policy.agents_ask, carries: carries.told };
            match ask(&ctx, row, action, resource.clone(), asked).await {
                Ok(a) => {
                    // What the person approved reaches the product too, for this request alone: a
                    // product that asks the grant again (roll secrets' reveal) sees the approved
                    // action on the approved resource allowed, as a remembered approval's rule is.
                    // Only about one resource, where the request was: never a lend's (its rules go
                    // already), nor a route that answers per environment or index, nor a part a rule
                    // can't name exactly, where a rule from it would reach more than was asked.
                    let one = matches!(&target, Target::One(r) if r.id.is_some()) && lent.is_none() && !row.filters_itself && !row.filters_index;
                    if one && a.scope_index.as_deref().is_none_or(|ix| roll_auth::scope::rememberable_part(&a.product, ix)) && let Ok(mut r) = crate::api::rule_of(&a) {
                        // A copy's is about the environment copied from, not the request's own.
                        r.actions.extend(too.iter().filter(|_| !elsewhere).map(|a| (*a, roll_auth::scope::Effect::Allow)));
                        approved_rule = Some(r);
                    }
                    lent_rules.extend(on_yes);
                    lent_rules.extend(own_beside(row, &target, original.path(), &too, elsewhere));
                    approved = Some(roll_auth::Approved { by: approvers(&a), id: a.id.into(), until: None });
                }
                Err(resp) => return *resp,
            }
        }
        // A person's session: allowed by an elevation's rule alone names its approval.
        Outcome::Allow if passed.is_some() => approved = passed,
        Outcome::Allow => approved = remembered(&access, &ctx.grant, &scope, &target, action).await,
    }
    // A person's token within their session: the token's rules allowed it, and their session
    // reached it through an elevation only.
    if approved.is_none()
        && !session
        && !row.standing
        && roll_auth::roles::MEMBER_PRODUCTS.contains(&row.product)
        && let Some(e) = &elevated
        && let Some((id, until)) = e.elevated_for(&target, &needs)
    {
        let (a, id2) = (access.clone(), id.clone());
        let by = blocking(move || a.store.elevation_row(&id2)).await.ok().flatten().map(|r| r.approved_by.iter().map(|b| b.as_str().into()).collect()).unwrap_or_default();
        approved = Some(roll_auth::Approved { id: id.into(), by, until: Some(until) });
    }
    // Allowed: on as the operator's, narrowed, with the grant for products and the audit. A grant
    // reviews and comments only as itself (roll code takes these headers from the operator).
    parts.headers.remove("x-roll-user");
    if !session && let Ok(v) = axum::http::HeaderValue::from_str(&reviewer_name(&ctx.grant)) {
        parts.headers.insert("x-roll-agent", v);
    }
    // As the operator, narrowed; a user's token as that user (an admin also as the operator).
    if !as_user {
        parts.extensions.insert(roll_auth::Operator);
    }
    // A session's request carries its own `SignedIn` already.
    if let Some(p) = person.as_ref().filter(|_| !session) {
        parts.extensions.insert(roll_auth::SignedIn { session: ctx.grant.id.clone(), ..p.clone() });
    }
    let within_scope = within.as_ref().map(|w| w.scope.clone());
    if let Some(w) = within {
        parts.extensions.insert(roll_auth::SessionGrant(w));
    }
    if let Some(ip) = ctx.ip {
        parts.extensions.insert(roll_auth::ClientIp(ip));
        parts.extensions.insert(roll_cluster::ClientAddr(ip.to_string()));
    }
    // Forwarded to an owner, it carries this decision (signed) so a person isn't asked again, and
    // whether it passed on a person's approval (here, or on the node that forwarded it here): the
    // owner skips asking either way, and only this says which it was.
    if !session {
        let approved = outcome == Outcome::Ask && (!decided_before || approved_before);
        let decision = format!("{}{}{}", ctx.grant.id, if approved { ASKED } else { "" }, if agent { AGENT } else { "" });
        parts.extensions.insert(roll_cluster::Decided(decision));
    } else if let Some(by) = &ctx.by {
        // A person's change is logged here: the owner it's sent on to writes no second row.
        parts.extensions.insert(roll_cluster::Decided(crate::audit::hop(&by.user)));
    }
    // roll's own work for the grant has no token to forward: a forward carries the grant (signed),
    // and the owner's gate acts for it again (rolld's `act_as_from_hop`).
    if !parts.headers.contains_key(header::AUTHORIZATION) && parts.extensions.get::<roll_auth::ActAs>().is_some_and(|a| *a.0 == *ctx.grant.id) {
        parts.extensions.insert(roll_cluster::Acting(ctx.grant.id.clone()));
    }
    if let Some(a) = approved.clone() {
        parts.extensions.insert(a);
    }
    if let Some(p) = pin {
        parts.extensions.insert(p);
    }
    // A stronger action the product may use here (the row's `capable`): decided at it already
    // (allowed or approved), or allowed outright. An `ask` for it asks nobody: the product just
    // does less.
    // `held`: a person's token on a member product is held to their session in what it's answered
    // too (below), as the request itself was: what the token's rules say of it, its person has to
    // reach themselves. So is a bot's turn to the token that asked it. `bounds`: both, for what
    // the product asks about more than the request named.
    let bounds: Vec<Arc<Scope>> = within_scope.iter().chain(&asked_scope).cloned().collect();
    let held: Vec<Arc<Scope>> = within_scope.iter().filter(|_| roll_auth::roles::MEMBER_PRODUCTS.contains(&row.product) && !own_create).chain(&asked_scope).cloned().collect();
    let theirs = |a: Action| held.iter().all(|w| w.outcome(&target, a) == Outcome::Allow);
    // Nor what a guardrail refuses, or the policy has agents ask a person about.
    let env = match &target {
        Target::One(r) => r.environment.clone(),
        _ => None,
    };
    let open = |a: Action| guard.keeps(&target, a) && !(agent && policy.agent_asks(row.product, a, env.as_deref(), Some(now)));
    let capable: Vec<Action> = row.capable.iter().copied().filter(|a| action == *a || (scope.outcome(&target, *a) == Outcome::Allow && theirs(*a) && open(*a))).collect();
    if !capable.is_empty() {
        parts.extensions.insert(roll_auth::Capable(capable));
    }
    // And what the same approval covers beside the action it was asked at.
    if row.capable.iter().any(|a| too.contains(a)) {
        let decided = parts.extensions.remove::<roll_auth::Capable>().map(|c| c.0).unwrap_or_default();
        parts.extensions.insert(roll_auth::Capable(row.capable.iter().copied().filter(|a| too.contains(a) || decided.contains(a)).collect()));
    }
    if agent {
        parts.extensions.insert(roll_auth::AgentCall);
    }
    // A route that answers only the indices the grant reaches of its resource: which they are, as
    // the gate decided it (the resource's project and all), the token's held within the person's
    // session: the patterns of each the other reaches too. A request that went through on an
    // approval of its `ask` (here, or on the node that forwarded it) reaches its `ask` rules too.
    if row.filters_index
        && let Target::One(r) = &target
    {
        let approved_ask = outcome == Outcome::Ask && (!decided_before || approved_before);
        let reach = scope.indices_reaching_within(bounds.iter().map(|w| &**w), r, action, approved_ask);
        parts.extensions.insert(roll_auth::IndexScope(reach));
    }
    // What the guardrails keep of secrets it finds out itself: a backup's environments, a value's
    // references. On any product's request: deleting a project asks secrets too.
    let guarded = guard.guarded(&access, "secrets");
    if let Some(g) = &guarded {
        parts.extensions.insert(g.clone());
    }
    parts.extensions.insert(roll_auth::TurnGrant(crate::turns::is_turn(&ctx.grant.created_by)));
    parts.extensions.insert(crate::body::Whose(who.clone()));
    parts.extensions.insert(roll_auth::Grant {
        id: ctx.grant.id.as_str().into(),
        name: ctx.grant.name.as_str().into(),
        kind: ctx.grant.kind(),
        scope: if lent_rules.is_empty() && approved_rule.is_none() { scope.clone() } else { std::sync::Arc::new(Scope(scope.0.iter().cloned().chain(lent_rules).chain(approved_rule).collect())) },
        user: ctx.grant.user.as_deref().map(Into::into),
        ask_otherwise: ctx.grant.ask_otherwise,
        consented: ctx.grant.consented,
    });
    // The grant's live flow guard marks (crate::flow): a bot's turn or routine this request starts
    // starts with them (roll code reads them), so a marked token can't hand what it read to a
    // fresh, unmarked one.
    let live = |m: &Option<(i64, String)>| m.clone().filter(|(at, _)| now - at < crate::flow::WINDOW_MS);
    let marks = roll_auth::mcp::FlowMarks { untrusted: live(&ctx.grant.taint.untrusted), private: live(&ctx.grant.taint.private) };
    if marks != roll_auth::mcp::FlowMarks::default() {
        parts.extensions.insert(marks);
    }
    // The route's own resource in another of its indices: the same decision, the index changed
    // (search's evaluate reads a judgment list's index beside the one it evaluates). Only an
    // allow reaches it: an `ask` asks nobody here, and an agent's request is refused an action
    // the policy makes agents ask about, as the route's own would have been asked.
    if let Target::One(r) = &target
        && r.id.is_some()
    {
        let (r, s, w, p, product, g) = (r.clone(), scope.clone(), bounds.clone(), policy.clone(), row.product, guard.clone());
        parts.extensions.insert(roll_auth::OtherIndex(Arc::new(move |index: &str, act: Action| {
            if agent && p.agent_asks(product, act, r.environment.as_deref(), Some(now)) {
                return false;
            }
            let t = Target::One(roll_auth::scope::Resource { index: Some(index.to_string()), ..r.clone() });
            if !g.keeps(&t, act) {
                return false;
            }
            s.outcome(&t, act) == Outcome::Allow && w.iter().all(|w| w.outcome(&t, act) == Outcome::Allow)
        })));
    }
    // A person's request: the product may ask this same decision about its other resources (a
    // list narrowed before it's built, a second cluster), resolved as a person's are. So may storage
    // for a token: a setting can send one bucket's contents into another, which takes admin there
    // too. Where the policy makes agents ask about that, an agent's reaches no second bucket.
    if as_user || (row.product == "storage" && !(agent && policy.agent_asks(row.product, Action::Admin, None, Some(now)))) {
        // A resource of the product's own kind (a search cluster by name too), as its links name it.
        let own_kind = catalog::link_target(row.product).filter(|(p, _)| *p == row.product).map_or(row.product, |(_, k)| k);
        let kind = match row.target {
            Tgt::Param(_, kind) => kind,
            Tgt::List { kind, .. } => kind.unwrap_or(own_kind),
            _ => own_kind,
        };
        let (a, s, w, product, g) = (access.clone(), scope.clone(), bounds, row.product, guard.clone());
        // The route's own resource as the gate decided it, its indices included: the gate let the
        // request do what it needs there (allowed or approved), so the product sees it, and any
        // other action on it is decided on the same indices. A token limited to some indices of a
        // cluster reaches the cluster in them, never the whole of it.
        let decided = match &target {
            Target::One(r) if r.product == product && r.id.is_some() => Some((r.clone(), needs.clone())),
            _ => None,
        };
        // The request's own: projects' trust is read once however many it's asked about.
        let memo = std::sync::Mutex::new(crate::TrustMemo::default());
        parts.extensions.insert(roll_auth::Reach(Arc::new(move |id: &str, act: Action| {
            let r = match decided.as_ref().filter(|(r, _)| r.id.as_deref() == Some(id)) {
                Some((_, needs)) if act == Action::Read || needs.contains(&act) => return true,
                Some((r, _)) => r.clone(),
                None => a.resource_with(as_user, product, kind, id, &mut memo.lock().unwrap_or_else(|e| e.into_inner())),
            };
            let t = Target::One(r);
            g.keeps(&t, act) && s.outcome(&t, act) == Outcome::Allow && w.iter().all(|w| w.outcome(&t, act) == Outcome::Allow)
        })));
    }
    // A create in a project: the one the gate decided it by, for the product (never the header
    // again, which it could read otherwise).
    if let Target::Create { project: Some(p), .. } = &target {
        parts.extensions.insert(roll_auth::InProject(p.clone()));
    }
    // A list filtered, an answer's credentials redacted, a create placed: the answer is read.
    // A guardrail about the product takes its items out of a list, and its credentials out of an
    // answer, as a narrower rule would.
    // So does what holds it (`held`), whatever its own rules say (every resource).
    let filter_list = matches!(row.target, Tgt::List { .. }) && (quiet_list || !held.is_empty() || narrowed(&scope, row.product, action) || guard.about(row.product, action));
    // A bot's turn's grant never sees a credential in an answer, whatever it may reveal
    // (crate::turns, docs/code/bots.md §5.14): `reveal` is what lets it lend one to a service in
    // process (`apps_link`), and the turn's answers are kept in its work log.
    let turn = crate::turns::is_turn(&ctx.grant.created_by);
    let redact_fields = !row.reveals.is_empty() && (turn || scope.outcome(&target, Action::Reveal) != Outcome::Allow || !theirs(Action::Reveal) || !guard.keeps(&target, Action::Reveal));
    // A list's items are each their own resource: a token that may reveal some of them, not all of
    // the product's, sees credentials in only those (redact_fields can't tell, it judges the list).
    let redact_items = !redact_fields
        && !row.reveals.is_empty()
        && matches!(row.target, Tgt::List { .. })
        && (!held.is_empty() || scope.outcome(&Target::Product { product: row.product.to_string() }, Action::Reveal) != Outcome::Allow || guard.about(row.product, Action::Reveal));
    let place = match (&row.target, &target) {
        (Tgt::Create { place: Some(kind), id_field, .. }, Target::Create { project: Some(p), .. }) => Some((*kind, *id_field, p.clone())),
        _ => None,
    };
    let body = match (buffered, git_commands.is_some()) {
        (Some(b), false) => Body::from(b),
        _ => body.take().unwrap_or_default(),
    };
    // The row this request's allow is written as, named before the route runs, so what the route
    // keeps about it can say which row is its (`roll_auth::AuditRow`). A person's read writes none.
    let mut row_id = (!decided_before && (!session || ctx.by.is_some())).then(|| new_id("aud"));
    if let Some(id) = &row_id {
        parts.extensions.insert(roll_auth::AuditRow(id.clone()));
    }
    // A token's request to roll's MCP server: one that is a tool call, the server takes this row
    // (roll_auth::EnvelopeRow), so the call is one row, its tool's, not that and this one.
    let envelope = row_id.as_ref().filter(|_| !session && ctx.method == "POST" && ctx.route == "/v1/mcp").map(|id| roll_auth::EnvelopeRow::new(id.clone()));
    if let Some(e) = &envelope {
        parts.extensions.insert(e.clone());
    }
    // What a bot's turn's grant makes is a receipt on its turn (crate::turns): the answer is read
    // for the new resource's id.
    let made = match (&row.target, &target) {
        (Tgt::Create { place, id_field, .. }, Target::Create { project, .. }) if ctx.grant.created_by.starts_with(crate::turns::CREATED_BY) => {
            Some(Made { kind: place.unwrap_or(row.product), id_field, project: project.clone(), path: parts.uri.path().to_string() })
        }
        _ => None,
    };
    // What it was decided by isn't needed any more, and the route may take its time.
    drop((json_body, asked_args));
    let resp = next.run(Request::from_parts(parts, body)).await;
    let status = resp.status();
    ctx.outcome = resp.extensions().get::<roll_auth::Outcome>().and_then(|o| o.code()).map(str::to_string);
    let resp = if status.is_success() && (filter_list || redact_fields || redact_items || place.is_some() || made.is_some()) {
        post_process(&ctx, row, action, &scope, held, &guard, resp, filter_list, redact_fields, redact_items, place, made).await
    } else {
        resp
    };
    let resp = crate::guardrails::without(resp, left).await;
    let mut resp = crate::guardrails::say_left_out(resp, guarded.as_ref());
    // A route that refused with a limit of its own (the MCP gateway's, on an upstream) says which
    // limit that was: the grant's allowance isn't written over it.
    if let Some((rate, remaining, reset)) = limit.filter(|_| !resp.headers().contains_key("ratelimit-limit")) {
        limit_headers(resp.headers_mut(), rate, remaining, reset);
    }
    // When the token stops working, on every answer (GitHub's `GitHub-Authentication-Token-
    // Expiration`): a CLI or an agent can warn before it does.
    if let Some(when) = ctx.grant.expires_at.and_then(chrono::DateTime::from_timestamp_millis)
        && let Ok(v) = HeaderValue::from_str(&when.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    {
        resp.headers_mut().insert("roll-token-expiration", v);
    }
    if !decided_before && !envelope.is_some_and(|e| e.taken()) {
        // A request this approval let run is "ask"; one a remembered rule allowed is "allow", with
        // the approval named all the same.
        let decision = match approved.as_ref().is_some_and(|a| a.until.is_none()) {
            true if flow.is_some() => crate::flow::ASKED,
            true if unusual.is_some() => crate::unusual::ASKED,
            true => "ask",
            false => "allow",
        };
        let approval_used = approved.as_ref().map(|a| a.id.to_string());
        // Each row names the rule that allowed or asked its own check.
        ctx.about = None;
        // A batch's are named together in its one row.
        if row.names_many() && !seconds.is_empty() {
            ctx.args = Some(crate::audit::names(row, seconds.drain(..).filter_map(|(_, _, r, _)| r).collect()));
        }
        ctx.row_id = row_id.take();
        ctx.audit_decided(Some(row), Some(own.0), own.1, decision, approval_used.as_deref(), resp.status(), crate::decided::with_unmet(quota_decided.clone().or_else(|| decided(own_rule)), &unmet));
        ctx.row_id = None;
        ctx.outcome = None;
        // A token's second checks are each a row (what it used, to tighten it to); a person's
        // request is one row.
        for (product, a, r, rule) in seconds.into_iter().filter(|_| !session) {
            ctx.about = Some(product);
            ctx.audit_decided(Some(row), Some(a), r, decision, approval_used.as_deref(), resp.status(), decided(rule));
        }
    }
    resp
}

/// Over a grant's limit: 429, when to come back (`Retry-After`, whole seconds), and the limit
/// (`RateLimit-*`, the IETF draft's fields, as Stripe and GitHub send theirs).
fn rate_limited(rate: u32, retry_after: std::time::Duration) -> Response {
    let secs = retry_after.as_secs_f64().ceil().max(1.0) as u64;
    let mut r = deny(
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        format!("this token may make {rate} requests a minute: try again in {secs} s"),
        json!({ "retry_after": secs, "limit": rate }),
    );
    let h = r.headers_mut();
    h.insert(header::RETRY_AFTER, HeaderValue::from(secs));
    limit_headers(h, rate, 0, retry_after);
    r
}

fn limit_headers(h: &mut axum::http::HeaderMap, rate: u32, remaining: u32, reset: std::time::Duration) {
    h.insert("ratelimit-limit", HeaderValue::from(rate));
    h.insert("ratelimit-remaining", HeaderValue::from(remaining));
    h.insert("ratelimit-reset", HeaderValue::from(reset.as_secs_f64().ceil() as u64));
}

/// The decision on everything a request needs: the weakest outcome, and the action it's for
/// (the strongest among equals).
/// What copying another environment's values needs (a `copies_from` row whose body or query names one):
/// `reveal` on the same resource in that environment, as the product classes it (resolved off the
/// runtime, with the path's own id, as `target` resolves the path's environment).
pub(crate) async fn copy_outcome(
    access: &Arc<Access>,
    row: &'static Row,
    params: &[(String, String)],
    target: &Target,
    (body, query): (Option<&Value>, Option<&str>),
    scope: &Scope,
    guard: Option<&crate::guardrails::Guard>,
) -> Option<Copying> {
    let (Some(from), Target::One(r), Tgt::Param(names, _)) = (row.copies_from, target, row.target) else { return None };
    let sources: catalog::Sources = match from {
        catalog::CopyFrom::Body(field) => vec![(body?.get(field)?.as_str()?.to_string(), None)],
        catalog::CopyFrom::Query(name) => vec![(url::form_urlencoded::parse(query?.as_bytes()).find(|(k, _)| k == name)?.1.into_owned(), None)],
        catalog::CopyFrom::Each(list) => list(body?),
    };
    let id = names.iter().filter_map(|n| params.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone())).collect::<Vec<_>>().join("/");
    // The weakest of the sources decides, and the approval is about that one.
    let mut weakest: Option<(Outcome, String, Option<String>, Option<usize>)> = None;
    let mut asks: Vec<Needed> = Vec::new();
    let refused = |environment: String, path: Option<String>, asks: Vec<Needed>| Some(Copying { outcome: Outcome::Deny, environment, path, rule: None, asks });
    for (src, path) in sources {
        let (a, product, id_of, s2) = (access.clone(), row.product, id.clone(), src.clone());
        let id = id_of.clone();
        // A lookup that fails decides nothing in the request's favour.
        let Ok((env, protected)) = tokio::task::spawn_blocking(move || (a.resolvers.environment(product, &id, &s2), a.resolvers.protected(product, &id, &s2))).await else {
            return refused(src, path, asks);
        };
        let mut from = r.clone();
        from.environment = Some(env.clone());
        // The source's own protection, never the target's: a copy from a protected environment
        // into one that isn't (a preview) is a reveal there. Unknown is protected.
        from.protected = protected;
        // A source's folder as roll secrets spells it; one it would refuse decides nothing in the
        // request's favour (and is never asked about).
        if let Some(p) = path {
            match catalog::secret_path(&p) {
                Some(folder) => from.path = Some(folder),
                None => return refused(env, Some(p), asks),
            }
        }
        if let Some(g) = guard {
            g.check(&Target::One(from.clone()), Action::Reveal);
        }
        let (outcome, rule) = scope.decide(&Target::One(from.clone()), Action::Reveal);
        let outcome = guard.map_or(outcome, |g| g.held(outcome, &Target::One(from.clone()), Action::Reveal));
        let weaker = weakest.as_ref().is_none_or(|(w, ..)| rank(outcome) < rank(*w));
        if outcome != Outcome::Allow {
            asks.insert(if weaker { 0 } else { asks.len() }, needed(&from, from.id.as_deref().unwrap_or(&id_of), Action::Reveal, None));
        }
        if weaker {
            weakest = Some((outcome, env, from.path, rule));
        }
    }
    weakest.map(|(outcome, environment, path, rule)| Copying { outcome, environment, path, rule, asks })
}

/// What copying from another environment decides ([`copy_outcome`]): the weakest source's outcome,
/// where it is, and the rule that decided it (its index in the scope).
pub(crate) struct Copying {
    pub outcome: Outcome,
    pub environment: String,
    pub path: Option<String>,
    pub rule: Option<usize>,
    /// Every source not allowed outright, the weakest first.
    pub asks: Vec<Needed>,
}

/// The most one request may need a yes for beside its own actions.
const MAX_BESIDE: usize = 50;

/// One thing a request needs of another resource that isn't allowed outright: the exact rule that
/// would allow it, and how its approval says it.
#[derive(Clone)]
pub(crate) struct Needed {
    pub rule: roll_auth::scope::Rule,
    pub words: String,
}

/// `action` on exactly `on` (named `id`), and its one `key` when the request names it.
fn needed(on: &Resource, id: &str, action: Action, key: Option<&str>) -> Needed {
    let key_words = key.map(|k| format!(" {k}")).unwrap_or_default();
    let at = match (&on.environment, &on.path) {
        (Some(e), Some(p)) => format!("{key_words} in {e}:{p}"),
        (Some(e), None) => format!("{key_words} in {e}"),
        _ => key_words,
    };
    Needed {
        words: format!("{action} {} {id}{at}", on.product),
        rule: roll_auth::scope::Rule {
            product: on.product.to_string(),
            resources: Resources::Some(vec![roll_auth::scope::Selector::Id { id: id.to_string(), index: on.index.clone() }]),
            environments: on.environment.clone().map(|e| vec![e]),
            paths: on.path.clone().map(|p| vec![p]),
            unprotected: false,
            keys: key.map(|k| vec![k.to_string()]),
            hours: None,
            quota: None,
            within: None,
            actions: [(action, roll_auth::scope::Effect::Allow)].into_iter().collect(),
        },
    }
}

/// The rule for `actions` on exactly what `row`'s request is about: its one resource (or all of the
/// product, when it names none), environment, folder and key.
fn rule_about(row: &Row, target: &Target, path: &str, actions: &[Action]) -> roll_auth::scope::Rule {
    let (resources, environment, folder) = match target {
        Target::One(r) => (r.id.clone().map_or(Resources::All, |id| Resources::Some(vec![roll_auth::scope::Selector::Id { id, index: r.index.clone() }])), r.environment.clone(), r.path.clone()),
        _ => (Resources::All, None, None),
    };
    roll_auth::scope::Rule {
        product: row.product.to_string(),
        resources,
        environments: environment.map(|e| vec![e]),
        paths: folder.map(|p| vec![p]),
        unprotected: false,
        keys: (row.product == "secrets").then(|| catalog::secret_key_in(path)).flatten().map(|k| vec![k]),
        hours: None,
        quota: None,
        within: None,
        actions: actions.iter().map(|a| (*a, roll_auth::scope::Effect::Allow)).collect(),
    }
}

/// The request's own actions `too`, when its approval was about another resource (`elsewhere`) and
/// named them besides: allowed on its one resource, for this request, as a product that asks the
/// grant again must see them. None where a rule can't name exactly that.
fn own_beside(row: &Row, target: &Target, path: &str, too: &[Action], elsewhere: bool) -> Option<roll_auth::scope::Rule> {
    let one = matches!(target, Target::One(r) if r.id.is_some() && r.index.as_deref().is_none_or(|ix| roll_auth::scope::rememberable_part(row.product, ix)));
    (elsewhere && one && !too.is_empty() && !row.filters_itself && !row.filters_index).then(|| rule_about(row, target, path, too))
}

/// What a request raised to `admin` does besides ([`Row::raised`]), as its product says it: a freeze
/// that only stops deploys isn't one ([`crate::Resolvers::stops`]).
pub(crate) async fn raised(access: &Arc<Access>, row: &'static Row, method: &str, params: &[(String, String)], (body, raw): (Option<&Value>, Option<&[u8]>), headers: &axum::http::HeaderMap) -> Option<Action> {
    let raised = row.raised(method, params, body, raw, headers)?;
    let param = |k: &str| params.iter().find(|(p, _)| p == k).map(|(_, v)| v.clone());
    if row.admin_if_field.is_some_and(|f| f.contains(&"freeze"))
        && let Some(stops) = access.resolvers.stops.get(row.product).cloned()
        && let (Some(id), Some(env), Some(body)) = (param("id"), param("env"), body.cloned())
        && tokio::task::spawn_blocking(move || stops(&id, &env, &body)).await.unwrap_or(false)
    {
        return None;
    }
    Some(raised)
}

/// What handing other resources' credentials to this one needs ([`catalog::Lend`]): `reveal` on
/// each, as a rule places it. The weakest decides; a kind roll doesn't know is refused.
///
/// `session_of`: the person (`usr_…`) whose session `scope` is (their own request, or the session
/// a token of theirs is held within). Their session holds rules for the member products only, so
/// a lent resource of any other product (a repo roll apps builds from) is what they may do there
/// themselves: `Access::acting_may` as them on that product's own read route
/// ([`catalog::lent_read_route`]), never `scope`. Anything but reading such a resource is refused.
#[allow(clippy::type_complexity)]
#[allow(clippy::too_many_arguments)]
///
/// `turn`: a bot's turn's grant (its bot, its id): a lent resource of a product with a
/// [`crate::Resolvers::turn_reach`] (a repo) is what that product says the bot may do now, never
/// `scope` (a turn's grant holds no rule for it).
pub(crate) async fn lend_outcome(access: &Arc<Access>, row: &'static Row, params: &[(String, String)], body: Option<&Value>, target: &Target, scope: &Scope, person: bool, session_of: Option<&str>, guard: Option<&crate::guardrails::Guard>, turn: Option<(&str, &str)>) -> Option<Lending> {
    let param = |n: &str| params.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
    let lent: Vec<catalog::Lent> = match row.lends? {
        // A route that names them otherwise than its row is refused, never let through.
        catalog::Lend::Path(k, r) => match (param(k), param(r)) {
            (Some(kind), Some(r#ref)) => vec![catalog::Lent { kind, r#ref, action: Action::Reveal, folder: None, key: None }],
            _ => return Some(Lending { outcome: Outcome::Deny, product: row.product, action: Action::Reveal, id: "a link this route doesn't name".into(), every: "a link this route doesn't name".into(), asks: Vec::new(), all: Vec::new(), folder: None, key: None, grants: Vec::new(), reads: Vec::new(), rule: None }),
        },
        catalog::Lend::Each(f) | catalog::Lend::Own(f) => f(body?),
        catalog::Lend::OwnPath(f) => f(params),
    };
    if lent.is_empty() {
        return None;
    }
    let mut weakest: Option<(Outcome, &'static str, Action, String)> = None;
    // Every one not allowed outright, the weakest first, and its name (approving once hands over
    // all of them).
    let mut asks: Vec<(Needed, String)> = Vec::new();
    let mut all: Vec<(&'static str, Action, String, Option<usize>)> = Vec::new();
    let mut weakest_folder: Option<(String, String)> = None;
    let mut weakest_key: Option<String> = None;
    let mut weakest_rule: Option<usize> = None;
    let mut grants: Vec<roll_auth::scope::Rule> = Vec::new();
    let mut reads: Vec<roll_auth::scope::Rule> = Vec::new();
    for l in lent {
        // A roll secret's folder, as roll secrets asks the caller about it inside.
        if let (true, Some((env, path))) = (l.kind == "secret", l.folder.clone()) {
            let on = match target {
                Target::One(r) if r.also_in.is_empty() => r.project.clone(),
                _ => None,
            };
            // No one project to name: the route refuses it itself, reading nothing.
            let Some(project) = Some(l.r#ref.clone()).filter(|p| !p.is_empty()).or(on) else { continue };
            let (a, e2, p2, named) = (access.clone(), env.clone(), path.clone(), project.clone());
            let resolved = tokio::task::spawn_blocking(move || {
                let mut r = a.resource_as(person, "secrets", "project", &project);
                let id = r.id.clone().unwrap_or(project);
                r.protected = a.resolvers.protected("secrets", &id, &e2);
                r.environment = Some(a.resolvers.environment("secrets", &id, &e2));
                r.path = Some(p2);
                r
            })
            .await;
            // A lookup that fails decides nothing in the request's favour: refused, named as it was
            // sent, and the others are still looked at.
            let (res, found) = match resolved {
                Ok(r) => (r, true),
                Err(_) => (Resource { product: "secrets".into(), id: Some(named), environment: Some(env.clone()), path: Some(path.clone()), protected: Some(true), ..Default::default() }, false),
            };
            // The lent action on its one key, when the request names it: a rule for that key (`keys`)
            // reaches it, and the rule handed over is for that key only.
            let keyed = Target::One(roll_auth::scope::Resource { key: l.key.clone(), ..res.clone() });
            if let Some(g) = guard {
                g.check(&keyed, l.action);
            }
            let (outcome, rule) = if found { scope.decide(&keyed, l.action) } else { (Outcome::Deny, None) };
            let outcome = guard.map_or(outcome, |g| g.held(outcome, &keyed, l.action));
            let id = res.id.clone().unwrap_or_default();
            let named = format!("{id}:{env}:{path}");
            let weaker = weakest.as_ref().is_none_or(|(w, ..)| rank(outcome) < rank(*w));
            if outcome != Outcome::Allow {
                // Exactly that folder in that environment (that key, when it's named), for this one
                // action. Reading the folder to find it, below, stays the folder's.
                let it = needed(&res, &id, l.action, l.key.as_deref());
                grants.push(it.rule.clone());
                asks.insert(if weaker { 0 } else { asks.len() }, (it, named.clone()));
            }
            // Reading that folder, which the product does to find the secret (less than the action
            // itself), for a grant whose rules don't already: handed over only when the action
            // passes.
            if scope.outcome(&Target::One(res.clone()), Action::Read) != Outcome::Allow {
                reads.push(roll_auth::scope::Rule {
                    product: "secrets".into(),
                    resources: Resources::Some(vec![roll_auth::scope::Selector::Id { id: id.clone(), index: None }]),
                    environments: res.environment.clone().map(|e| vec![e]),
                    paths: res.path.clone().map(|p| vec![p]),
                    unprotected: false,
                    keys: None,
                    hours: None,
                    quota: None,
                    within: None,
                    actions: [(Action::Read, roll_auth::scope::Effect::Allow)].into_iter().collect(),
                });
            }
            all.push(("secrets", l.action, named, rule));
            if weaker {
                weakest = Some((outcome, "secrets", l.action, id));
                weakest_folder = res.environment.clone().zip(res.path.clone());
                weakest_key = l.key.clone();
                weakest_rule = rule;
            }
            continue;
        }
        let mut lent_env: Option<String> = None;
        let (found, rule) = match catalog::link_target(&l.kind) {
            None => ((Outcome::Deny, row.product, l.action, format!("{}/{}", l.kind, l.r#ref)), None),
            // (Its credentials would open what is off to them.)
            Some((product, _)) if person && access.tried_out(product) => ((Outcome::Deny, product, l.action, l.r#ref.clone()), None),
            // A bot's turn: what the product says the bot may do now (its access, its person's and
            // asker's rights, read on every request), never a list kept on its grant.
            Some((product, rkind)) if let (Some((bot, grant)), Some(f)) = (turn, access.resolvers.turn_reach.get(product).cloned()) => {
                let (a, bot, grant, id, action) = (access.clone(), bot.to_string(), grant.to_string(), l.r#ref.clone(), l.action);
                let found = tokio::task::spawn_blocking(move || (f(&bot, &grant, &id, action), a.resource_as(person, product, rkind, &id))).await;
                let (may, res) = found.unwrap_or_else(|_| (false, Resource { product: product.into(), id: Some(l.r#ref.clone()), protected: Some(true), ..Default::default() }));
                // The guardrails hold it as they hold any lent resource (an agents-only `never`).
                let on = Target::One(res);
                let may = if may { Outcome::Allow } else { Outcome::Deny };
                let may = guard.map_or(may, |g| {
                    g.check(&on, l.action);
                    g.held(may, &on, l.action)
                });
                ((may, product, l.action, l.r#ref.clone()), None)
            }
            Some((product, _)) if let Some(user) = session_of.filter(|_| !roll_auth::roles::MEMBER_PRODUCTS.contains(&product)) => {
                let may = match catalog::lent_read_route(&l.kind, &l.r#ref).filter(|_| l.action == Action::Read) {
                    // Boxed: the gate's decision of that read asks this again (it lends nothing).
                    Some(path) => Box::pin(access.acting_may(user, false, "GET", &path, None)).await,
                    None => false,
                };
                ((if may { Outcome::Allow } else { Outcome::Deny }, product, l.action, l.r#ref.clone()), None)
            }
            Some((product, rkind)) => {
                let (a, r2) = (access.clone(), l.r#ref.clone());
                match tokio::task::spawn_blocking(move || a.resource_as(person, product, rkind, &r2)).await {
                    // Named as rules name it (a database by name is its id).
                    Ok(res) => {
                        let on = Target::One(res.clone());
                        if let Some(g) = guard {
                            g.check(&on, l.action);
                        }
                        let (o, rule) = scope.decide(&on, l.action);
                        let o = guard.map_or(o, |g| g.held(o, &on, l.action));
                        lent_env = res.environment.clone();
                        ((o, product, l.action, res.id.unwrap_or(l.r#ref)), rule)
                    }
                    Err(_) => ((Outcome::Deny, product, l.action, l.r#ref), None),
                }
            }
        };
        let weaker = weakest.as_ref().is_none_or(|(w, ..)| rank(found.0) < rank(*w));
        if found.0 != Outcome::Allow {
            let on = Resource { product: found.1.into(), environment: lent_env, ..Default::default() };
            asks.insert(if weaker { 0 } else { asks.len() }, (needed(&on, &found.3, found.2, None), found.3.clone()));
        }
        all.push((found.1, found.2, found.3.clone(), rule));
        if weaker {
            weakest = Some(found);
            weakest_folder = None;
            weakest_key = None;
            weakest_rule = rule;
        }
    }
    weakest.map(|(outcome, product, action, id)| {
        // An answer that names one thing names them all.
        let names: Vec<&str> = asks.iter().map(|(_, name)| name.as_str()).collect();
        let every = if names.len() > 1 { names.join(", ") } else { id.clone() };
        Lending { outcome, product, action, id, every, asks: asks.into_iter().map(|(n, _)| n).collect(), all, folder: weakest_folder, key: weakest_key, grants, reads, rule: weakest_rule }
    })
}

/// What handing other resources to this one decides ([`lend_outcome`]): the weakest outcome, the
/// product, action and resource it's about, and every resource it named (each an audit row, with
/// the rule that decided it: its index in the scope).
pub(crate) struct Lending {
    pub outcome: Outcome,
    pub product: &'static str,
    pub action: Action,
    /// The one that decided.
    pub id: String,
    /// Every one not allowed outright, by name.
    pub every: String,
    /// Every one not allowed outright, the one that decided first.
    pub asks: Vec<Needed>,
    pub all: Vec<(&'static str, Action, String, Option<usize>)>,
    /// A lent secret's folder (environment, path), when one decides: its approval keeps to it.
    pub folder: Option<(String, String)>,
    /// That secret's key, when the request names one: its approval card says it.
    pub key: Option<String>,
    /// The exact rules for each lent secret the scope doesn't allow, which the grant handed to the
    /// product carries once the request is allowed or approved.
    pub grants: Vec<roll_auth::scope::Rule>,
    /// Reading each lent secret's folder where the scope doesn't, which the product does to find
    /// it: handed over with `grants`, or alone when the lend is allowed outright.
    pub reads: Vec<roll_auth::scope::Rule>,
    /// The rule that decided the weakest (its index in the scope).
    pub rule: Option<usize>,
}

/// Outcomes from weakest to strongest.
pub(crate) fn rank(o: Outcome) -> u8 {
    match o {
        Outcome::Deny => 0,
        Outcome::Ask => 1,
        Outcome::Allow => 2,
    }
}

/// The refusal of a request about a whole secrets folder that a rule limited to some keys would
/// reach key by key (`roll_auth::scope::keys_only`), when that's what refused it: not a copy's or
/// a lend's second check (`other`). It names the folder and the route, never a key.
fn keys_only(scope: &Scope, target: &Target, needs: &[Action], own: Outcome, other: bool, route: &str) -> Option<String> {
    let Target::One(r) = target else { return None };
    if other || own != Outcome::Deny || r.product != "secrets" || r.key.is_some() || r.filters_keys || !scope.0.iter().any(|x| x.keys.is_some()) {
        return None;
    }
    let by_key = Target::One(roll_auth::scope::Resource { filters_keys: true, ..r.clone() });
    if weakest(needs, scope, &by_key).0 == Outcome::Deny {
        return None;
    }
    let place = match (r.environment.as_deref(), r.path.as_deref()) {
        (Some(e), Some(p)) if !roll_auth::scope::is_root(p) => format!("{e}:{p}"),
        (Some(e), _) => e.to_string(),
        _ => r.project.clone().or_else(|| r.id.clone()).unwrap_or_default(),
    };
    let what = match route.rsplit('/').next().unwrap_or_default() {
        "diff" => "a diff",
        "import" | "imports" => "an import",
        "promote" => "a promote",
        "health" => "health",
        "leaks" => "a leak check",
        "value-requests" => "a value request",
        "folder-policies" => "folder policies",
        _ => "this request",
    };
    Some(roll_auth::scope::keys_only(&place, what))
}

/// The weakest outcome of `scope` over the actions a request needs, the action it's for, and the
/// rule that gave it ([`Scope::decide`]). Among equals, the strongest action.
fn weakest(needs: &[Action], scope: &Scope, target: &Target) -> (Outcome, Action, Option<usize>) {
    let mut sorted = needs.to_vec();
    sorted.sort_by(|a, b| b.cmp(a));
    sorted.dedup();
    let mut out: Option<(Outcome, Action, Option<usize>)> = None;
    for a in sorted {
        let (o, rule) = scope.decide(target, a);
        if out.is_none_or(|(w, _, _)| rank(o) < rank(w)) {
            out = Some((o, a, rule));
        }
    }
    out.unwrap_or((Outcome::Deny, Action::Read, None))
}

/// Why `scope` can't have the credential `c`, which needs `needs`: every action it takes, the ones
/// missing, and whether one that only reads is there without them. `None`: `scope` lacks none.
fn too_strong(c: &catalog::Credential, scope: &Scope, target: &Target, needs: &[Action]) -> Option<String> {
    let mut all = needs.to_vec();
    all.sort();
    all.dedup();
    let missing: Vec<Action> = all.iter().copied().filter(|a| scope.decide(target, *a).0 == Outcome::Deny).collect();
    if missing.is_empty() {
        return None;
    }
    let reads = all == [Action::Reveal];
    let what = c.reads.filter(|_| reads).map_or(c.what, |(only, _)| only);
    let mut why = format!("{what} needs {}, and this token has no {}", actions_in_words(&all), actions_in_words(&missing));
    if let Some((only, how)) = c.reads.filter(|_| !reads) {
        let without = match missing.as_slice() {
            m if m.contains(&Action::Reveal) => "needs reveal alone",
            [_] => "works without it",
            _ => "works without them",
        };
        why.push_str(&format!("; {only} {without} ({how})"));
    }
    Some(why)
}

/// `deploy and admin`, `deploy, delete and write`: several actions, in their order.
fn actions_in_words(all: &[Action]) -> String {
    let all: Vec<&str> = all.iter().map(|a| a.as_str()).collect();
    match all.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => all.concat(),
    }
}

/// The name a grant reviews and comments as in roll code: `token:<its name>` (roll code's agent
/// name rules: 1-100 of `[A-Za-z0-9._@/:+-]`).
fn reviewer_name(g: &Grant) -> String {
    let name: String = g.name.chars().map(|c| if c.is_ascii_alphanumeric() || "._@/+-".contains(c) { c } else { '-' }).take(90).collect();
    format!("token:{name}")
}

/// The start of a push's body: its commands (pkt-lines to the first flush, at most 1 MiB; it
/// stops at the first line that isn't one), and the rest of the stream.
async fn peek_push(body: Body) -> (bytes::Bytes, axum::body::BodyDataStream) {
    use futures::StreamExt;
    let mut stream = body.into_data_stream();
    let (mut prefix, mut commands) = (bytes::BytesMut::new(), catalog::Commands::default());
    while commands.go_on(&prefix) && prefix.len() < (1 << 20) {
        match stream.next().await {
            Some(Ok(chunk)) => prefix.extend_from_slice(&chunk),
            _ => break,
        }
    }
    (prefix.freeze(), stream)
}

fn sha2_of(b: &[u8]) -> [u8; 32] {
    use roll_crypto::sha2::Digest;
    roll_crypto::sha2::Sha256::digest(b).into()
}

/// A path parameter, percent-decoded (`RawPathParams` keeps them as sent).
pub(crate) fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

/// The request an approval is for.
struct Asked<'a> {
    headers: &'a axum::http::HeaderMap,
    path: &'a str,
    query: Option<&'a str>,
    /// The path with its query, and whether it's an agent's call: the request decided again after
    /// the wait ([`decided_again`]).
    path_and_query: &'a str,
    agent: bool,
    body: &'a [u8],
    /// The same as the gate decoded it, for a row that it decides.
    json: Option<Arc<Json>>,
    request_hash: String,
    /// The headers that change what it does, as the approval tells them.
    carries: Vec<crate::carries::Carried>,
    /// What it does, when its body isn't JSON (a push's ref updates).
    args: Option<Value>,
    /// The environment, path and indices the request is about.
    environment: Option<String>,
    scope_path: Option<String>,
    scope_index: Option<String>,
    /// A lend's one secret key (`Lent::key`), which its path doesn't name.
    scope_key: Option<String>,
    /// The product it's about (a link's: the linked resource's).
    product: &'static str,
    /// What the approval says it covers, all of it.
    summary: String,
    /// What it covers besides what it's about, each as its exact rule.
    also: Vec<roll_auth::scope::Rule>,
    /// The flow guard asks (crate::flow): why, and what its approval lets through for the guard's
    /// hour (the call: its tool, arguments and destination), kept on the approval when it asks.
    flow: Option<(String, String)>,
    /// Unusual for its grant (crate::unusual): why, and what its approval lets through for the
    /// rest of the day.
    unusual: Option<(String, Vec<String>)>,
    /// The rule that asked (a pending approval's audit row names it).
    rule: Option<crate::decided::Decided>,
    /// Over a daily quota: the quota in words and as JSON (crate::store::Over).
    quota: Option<(String, Value)>,
    /// A bot's turn's change in another space than its own (crate::turns): that space's namespace.
    crossing: Option<String>,
    /// Why it asks (kept on the approval).
    because: crate::decided::AskedBecause,
    /// The rules it was decided by, and what agents always asked about then ([`asks_more`]).
    asked_under: Vec<Scope>,
    agents_ask: &'a [crate::AskRule],
}

/// Whether what a waiting request needs may ask about more than when it was asked: a rule that
/// allowed something is gone or asks now (the grant's, or of the grant that asked a bot's turn), or
/// the policy has agents ask about more. A rule added to allow more (another approval
/// remembered) changes nothing.
async fn asks_more(ctx: &Ctx, under: Vec<Scope>, agents_ask: &[crate::AskRule], agent: bool) -> Result<bool, Box<Response>> {
    use roll_auth::scope::{Effect, Rule};
    let policy = ctx.access.policy_now().map_err(|e| Box::new(e.into_response()))?;
    if agent && policy.agents_ask.iter().any(|r| !agents_ask.contains(r)) {
        return Ok(true);
    }
    let (a, id, read_only) = (ctx.access.clone(), ctx.grant.id.clone(), ctx.grant.read_only);
    blocking(move || {
        let mut g = a.store.get(&id)?;
        if read_only {
            g.read_only();
        }
        let now = code_sql::now_ms();
        let rules: Vec<Scope> = std::iter::once(g).chain(a.store.asked_within(&id)?).map(|g| g.effective(now, |r| policy.asks_again(r)).0).collect();
        // Each action a rule says `effect` about, as a rule of its own.
        let says = |s: &Scope, effect: Effect| -> Vec<Rule> { s.0.iter().flat_map(|r| r.actions.iter().filter(|(_, e)| **e == effect).map(|(a, e)| Rule { actions: [(*a, *e)].into_iter().collect(), ..r.clone() })).collect() };
        let gained = |from: &Scope, to: &Scope, effect: Effect| {
            let had = says(from, effect);
            says(to, effect).iter().any(|r| !had.contains(r))
        };
        Ok(under.iter().zip(&rules).any(|(then, now)| gained(now, then, Effect::Allow) || gained(then, now, Effect::Ask)))
    })
    .await
    .map_err(|e: crate::Error| Box::new(e.into_response()))
}

/// A secrets folder in the query that roll secrets would refuse (`//`, `/a//b`, `..`, too deep):
/// what to answer, before anyone is asked (`//` would be asked about, and remembered, as a folder
/// reaching every one). The gate and `POST /v1/access/check` both ask it.
pub(crate) fn bad_folder(row: &Row, query: Option<&str>) -> Option<String> {
    let name = row.path_query.filter(|_| row.product == "secrets")?;
    let p = url::form_urlencoded::parse(query?.as_bytes()).find(|(k, _)| k == name)?.1.into_owned();
    catalog::secret_path(&p).is_none().then(|| format!("?{name}= is / or /folder/… with up to {} folders of A-Z, a-z, 0-9, _ and -", roll_secrets_ref::DEPTH_MAX))
}

/// What `approval_mismatch` says when `id` (`found`) was asked for another request than this one
/// (by `grant`, calling `tool`). A flow guard's approval is bound to its call, so it names the call's
/// tool, never its arguments, and only to the grant that asked; any other says only that.
fn mismatch(id: &str, found: &crate::store::Approval, grant: &str, tool: Option<&str>) -> String {
    match found.tool.as_deref().filter(|_| found.flow.is_some() && found.grant_id == grant) {
        Some(t) if tool == Some(t) => format!("{id} was asked for {t} with other arguments: make that same call again, or ask for a new approval"),
        Some(t) => format!("{id} was asked for {t}, not this tool: make that call with exactly the same arguments, or ask for a new approval"),
        None => format!("{id} was asked for another request"),
    }
}

/// Wait for a person: an approval sent with the request (`X-Roll-Approval`), or a new one.
async fn ask(ctx: &Ctx, row: &Row, action: Action, resource: Option<String>, req: Asked<'_>) -> Result<crate::store::Approval, Box<Response>> {
    // A completion never asks a person, nor waits on (or uses up) an approval an agent's call opened.
    if ctx.mcp.as_ref().is_some_and(|m| m.quiet || m.unattended) {
        return Err(Box::new(deny(StatusCode::FORBIDDEN, "would_ask", "this would ask a person, and roll's own work for a connection never does".into(), json!({}))));
    }
    let Asked { headers, path, query, path_and_query, agent, body, json, request_hash, args, environment, scope_path, scope_index, scope_key, product: about, summary, also, rule: req_rule, flow, unusual, quota, crossing, because, asked_under, agents_ask, carries } = req;
    let access = &ctx.access;
    let mut existing = headers.get(APPROVAL_HEADER).and_then(|v| v.to_str().ok()).map(|v| v.trim().to_string());
    // The same request again (a client retrying after the person opened the approval, an agent
    // that dropped the id) waits on or runs with the approval it already has: one per request.
    if existing.is_none() {
        let (a, g, h) = (access.clone(), ctx.grant.id.clone(), request_hash.clone());
        existing = blocking(move || a.store.open_approval(&g, &h)).await.map_err(|e| Box::new(e.into_response()))?.map(|a| a.id);
    }
    let approval = match existing {
        Some(id) => {
            let a = access.clone();
            let id2 = id.clone();
            let found = blocking(move || a.store.approval(&id2)).await.map_err(|e| Box::new(e.into_response()))?;
            if found.grant_id != ctx.grant.id || found.request_hash != request_hash {
                return Err(Box::new(deny(StatusCode::FORBIDDEN, "approval_mismatch", mismatch(&id, &found, &ctx.grant.id, ctx.mcp.as_ref().map(|m| &*m.tool)), json!({}))));
            }
            Some(found)
        }
        None => None,
    };
    // Everything this needs, what it's about first.
    let (env, named) = (environment.clone(), resource.as_deref().map(|r| crate::store::whole_of(r, scope_index.as_deref()).to_string()));
    let needs: Vec<Part<'_>> = std::iter::once(Part { product: about, action: action.as_str(), resource: named.as_deref(), environment: env.as_deref() }).chain(also.iter().flat_map(crate::store::parts_of)).collect();
    // Whether a yes is enough as things are now: it names everything the request needs, enough of
    // the people roll's policy names gave it, and each with the fresh factor it takes. A rule may
    // have changed since, and an older server may have asked about less (a deploy as `admin` alone,
    // a link without the service), counted only the people of the first action, or asked no factor
    // for the others. That yes is never one for the rest.
    let policy = access.policy_now().map_err(|e| Box::new(e.into_response()))?;
    let enough = |a: &crate::store::Approval, policy: &crate::Policy| {
        let named = a.parts();
        let by: Vec<String> = approvers(a).iter().map(|b| b.to_string()).collect();
        needs.iter().all(|n| named.contains(n))
            && policy.gates(a).iter().all(|g| access.rule_met(g, &by))
            && (!access.needs_fresh_factor(a) || by.iter().all(|b| a.fresh_factors.contains_key(b)))
    };
    // One that isn't: it asks again.
    let approval = approval.filter(|a| a.state != "approved" || enough(a, &policy));
    let approval = match approval {
        Some(found) => found,
        None => {
            let args = match args {
                Some(args) => args,
                None if body.is_empty() => Value::Null,
                None => match access.bodies.asked(&reader(&ctx.grant), body, json.as_deref()).await {
                    Ok(json) => redact::asked(row, &json),
                    // What isn't JSON is told by its length. Nobody is asked about what can't be shown to them.
                    Err(crate::body::Unread::Bad(_)) => json!({ "bytes": body.len() }),
                    Err(why) => {
                        let (status, code, why) = why.says();
                        ctx.audit(Some(row), Some(action), resource.clone(), "deny", None, status);
                        return Err(Box::new(deny(status, code, why, json!({}))));
                    }
                },
            };
            // A flow guard's ask is about the call: one whose request carries nothing of it (a
            // fronted tool's `POST …/enable`) shows the call's arguments, as roll's MCP server kept them.
            let args = match (&flow, &ctx.mcp) {
                (Some(_), Some(m)) if args.is_null() => {
                    let mut kept = (*m.args).clone();
                    if let Some(o) = kept.as_object_mut() {
                        o.remove("approval");
                    }
                    kept
                }
                _ => args,
            };
            // Every place an approval shows (the page, a chat card, an email) says the guard asked.
            let summary = if flow.is_some() { format!("flow guard: {summary}") } else { summary };
            let summary = if quota.is_some() { format!("over quota: {summary}") } else { summary };
            let summary = if unusual.is_some() { format!("unusual: {summary}") } else { summary };
            let summary = match &crossing {
                Some(ns) => format!("{} ({ns}): {summary}", crate::turns::CROSSING),
                None => summary,
            };
            let why = flow.as_ref().map(|(w, _)| w.clone());
            let pass = flow.as_ref().map(|(_, key)| key.clone());
            let unusual_why = unusual.as_ref().map(|(w, _)| w.clone());
            let a = access.clone();
            let grant = ctx.grant.clone();
            let (product, method, route, path, tool) =
                (about.to_string(), ctx.method.clone(), ctx.route.clone(), path.to_string(), ctx.mcp.as_ref().map(|m| m.tool.to_string()));
            // Bounded as the path is by the request line; kept whole, since the approval binds it.
            let query = query.map(str::to_string);
            let res = resource.clone();
            let (also, environment) = (also.clone(), environment.clone());
            // The shortest wait a rule covering any part of it says, else the policy's.
            let covering = needs.iter().filter_map(|n| policy.covering_wait_ms(n.product, n.action, n.environment)).min();
            let wait_ms = covering.unwrap_or_else(|| policy.approval_wait_ms(&product, action.as_str(), environment.as_deref()));
            // An unattended agent's ask is parked (docs/permissions.md, "Parked asks"): it waits a
            // day for its person, unless an approval rule covering it, or the policy's own wait,
            // says less.
            let parked_wait = covering.unwrap_or(crate::flow::PARKED_WAIT_MS);
            let parked_wait = policy.approval_wait_minutes.map_or(parked_wait, |m| parked_wait.min(i64::from(m.clamp(1, crate::MAX_WAIT_MINUTES)) * 60_000));
            blocking(move || {
                let wait_ms = if a.store.parks(&grant.id)? { parked_wait } else { wait_ms };
                a.store.ask(Ask {
                    grant: &grant,
                    product: &product,
                    action: action.as_str(),
                    resource: res.as_deref(),
                    method: &method,
                    route: &route,
                    path: &path,
                    query: query.as_deref(),
                    summary: crate::one_line(&summary),
                    args,
                    tool: tool.as_deref(),
                    request_hash,
                    environment: environment.as_deref(),
                    scope_path: scope_path.as_deref(),
                    scope_index: scope_index.as_deref(),
                    scope_key: scope_key.as_deref(),
                    wait_ms,
                    also: &also,
                    flow: why.as_deref(),
                    flow_pass: pass.as_deref(),
                    asked_because: because,
                    unusual: unusual_why.as_deref(),
                    carries: &carries,
                })
            })
            .await
            .map_err(|e| Box::new(e.into_response()))
            .inspect(|a| access.announce(a, ctx.grant.user.as_deref()))?
        }
    };
    // A bot's turn (its grant parks) isn't held on its ask: it goes on with what doesn't depend on
    // it and waits with `access_wait_approval` only when that's all that's left (docs/code/bots.md,
    // §5.14 "Parked steps").
    let parks = {
        let (a, g) = (access.clone(), ctx.grant.id.clone());
        blocking(move || a.store.parks(&g)).await.map_err(|e| Box::new(e.into_response()))?
    };
    let max = if parks || ctx.mcp.as_ref().is_some_and(|m| m.elicits) { std::time::Duration::ZERO } else { access.config.approval_wait };
    let decided = wait(access, &approval.id, max).await.map_err(|e| Box::new(e.into_response()))?;
    // Suspended or revoked while it waited (an incident's cut-off): refused as the gate would
    // refuse it now, whatever a person decided.
    still_honoured(ctx).await?;
    // Approved: decided again as the gate would decide it now (its person, the guardrails, its
    // rules), so an approval never lets through what changed while it waited.
    if decided.state == "approved" {
        // Decided while this waited, before the rule came or on a server that asked fewer people, or
        // before the token's rules or the policy asked about more of it.
        // The policy as it is by now, not the one from before the wait.
        let policy = access.policy_now().map_err(|e| Box::new(e.into_response()))?;
        if !enough(&decided, &policy) || asks_more(ctx, asked_under, agents_ask, agent).await? {
            return Err(Box::new(deny(StatusCode::FORBIDDEN, "approval_short", format!("{} was approved, but that isn't enough for what this needs now (roll's policy or the token's rules changed since it was asked): send the request again to ask for the rest", decided.id), json!({ "approval": decided.id }))));
        }
        // (The body and what it became were kept, and counted, while this waited.)
        decided_again(ctx, &GateRequest { method: &ctx.method, path: path_and_query, headers, body: decoded(&json), raw: Some(body), agent }).await?;
    }
    let url = format!("{}/dashboard/access/approvals?id={}", access.config.web_url.trim_end_matches('/'), decided.id);
    match decided.state.as_str() {
        "approved" => {
            let (a, id, g, h) = (access.clone(), decided.id.clone(), ctx.grant.id.clone(), decided.request_hash.clone());
            // A flow guard's yes lets the call it was asked for through for the guard's hour too
            // (kept on the approval when it asked: `consume` reads it there); an unusual request's
            // lets the same through for the rest of the day.
            let now = code_sql::now_ms();
            let passes: Vec<(String, i64)> = unusual.iter().flat_map(|(_, keys)| keys.iter().map(|k| (k.clone(), crate::store::resets_at(now)))).collect();
            let consumed = blocking(move || {
                let passes: Vec<(&str, &str, i64)> = passes.iter().map(|(k, u)| (g.as_str(), k.as_str(), *u)).collect();
                a.store.consume(&id, &g, &h, &passes)
            });
            if consumed.await.map_err(|e| Box::new(e.into_response()))? {
                Ok(decided)
            } else {
                Err(Box::new(deny(StatusCode::FORBIDDEN, "approval_used", format!("{} was already used", decided.id), json!({ "approval": decided.id }))))
            }
        }
        "denied" => {
            ctx.audit(Some(row), Some(action), resource, "deny", Some(&decided.id), StatusCode::FORBIDDEN);
            let why = decided.reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default();
            Err(Box::new(deny(StatusCode::FORBIDDEN, "denied", format!("a person denied this request{why}"), json!({ "approval": decided.id }))))
        }
        "pending" => {
            let decision = if flow.is_some() {
                crate::flow::ASKED
            } else if unusual.is_some() {
                crate::unusual::ASKED
            } else {
                "ask"
            };
            ctx.audit_decided(Some(row), Some(action), resource, decision, Some(&decided.id), StatusCode::FORBIDDEN, req_rule);
            let guard = flow.as_ref().map(|(why, _)| format!("roll's flow guard asks: {why}. ")).unwrap_or_default();
            let guard = match &unusual {
                Some((why, _)) => format!("{guard}roll asks because this is {why}. "),
                None => guard,
            };
            let guard = match &quota {
                Some((words, _)) => format!("{guard}this token is {words}, so it asks. "),
                None => guard,
            };
            // An MCP call sends the approval as the tool's `approval` argument; it can't set a header.
            let again = if ctx.mcp.is_some() { format!("Call the tool again with \"approval\": \"{}\"", decided.id) } else { format!("Send it again with X-Roll-Approval: {}", decided.id) };
            let mut extra = json!({ "approval": decided.id, "url": url });
            if let Some((why, _)) = &flow {
                extra["flow"] = json!(why);
            }
            if let Some((why, _)) = &unusual {
                extra["unusual"] = json!(why);
            }
            if let Some((_, q)) = &quota {
                extra["quota"] = q.clone();
            }
            Err(Box::new(deny(
                StatusCode::FORBIDDEN,
                "approval_pending",
                format!("{guard}waiting for a person to approve this request: {url}. {again} to wait more, or run it once approved"),
                extra,
            )))
        }
        "used" => Err(Box::new(deny(StatusCode::FORBIDDEN, "approval_used", format!("{} was already used: send the request again to ask again", decided.id), json!({ "approval": decided.id })))),
        other => Err(Box::new(deny(StatusCode::FORBIDDEN, "approval_expired", format!("the approval is {other}: send the request again to ask again"), json!({ "approval": decided.id })))),
    }
}

/// Why the flow guard holds an agent's call, when it does (docs/mcp.md, "Flow guard"): the call
/// sends data out once the token read outside text and private data in the last hour (`egress`),
/// or it's at one of the policy's `flow_guard_acts` (or its row always holds: `flow_holds`) once the
/// token read outside text. The second half says which hold it is: `true` the trifecta's (data
/// going out) or a row that always holds, which nothing answers but a person's yes to the call
/// itself; `false` acting on outside text.
#[allow(clippy::too_many_arguments)]
async fn flow_held(access: &Arc<Access>, m: &McpCall, row: &Row, pin: Option<&DecidedPin>, target: &Target, params: &[(String, String)], action: Action, needs: &[Action], body: Option<&Value>, own: bool, taint: &crate::flow::Taint, acts: crate::flow::Acts) -> Option<(String, bool)> {
    let now = code_sql::now_ms();
    if let Some((untrusted, private)) = taint.both(now)
        && let Some(call) = egress(access, m, row, pin, target, params, action, body, own, &taint.from).await
    {
        return Some((crate::flow::why(untrusted, private, &call), true));
    }
    let untrusted = taint.untrusted(now)?;
    let on = describe(target).map(|r| format!(" on {r}")).unwrap_or_default();
    if let Some(what) = row.flow_holds {
        return Some((crate::flow::why_held(untrusted, &format!("{what} ({}{on})", m.tool)), true));
    }
    let act = needs.iter().find(|a| acts.0.has(**a))?;
    Some((crate::flow::why_acts(untrusted, &format!("needs {act} ({}{on})", m.tool)), false))
}

/// What an agent's call sends out, in words, when it does (docs/mcp.md, "Flow guard"): a tool
/// flagged `egress` (open world and not read-only), an upstream MCP server's tool (whatever it's
/// sent leaves roll, whether the tool reads or writes there; one pinned `read` doesn't count only
/// when all the grant's private data came from that upstream itself, `from`), a write to a public
/// roll code repo (its comments, work items, changes and settings are anyone's to read), a
/// request whose body makes a repo, a bot or a bucket public ([`Row::publishes`]: `visibility`
/// and a bucket's access settings only; the body's text is never read for it), or one whose text
/// lands somewhere public ([`Row::lands`]: a bot session on a public repo, a public bot's profile,
/// a status page, a public bucket, a preview's change on a public repo). A repo is public to the
/// guard when anyone reads it in roll code, or what's written to it leaves roll (resolver
/// `public-repo`: a GitHub mirror, a site roll apps deploys from it).
#[allow(clippy::too_many_arguments)]
async fn egress(access: &Arc<Access>, m: &McpCall, row: &Row, pin: Option<&DecidedPin>, target: &Target, params: &[(String, String)], action: Action, body: Option<&Value>, own: bool, from: &crate::flow::Sources) -> Option<String> {
    let on = describe(target).map(|r| format!(" on {r}")).unwrap_or_default();
    if let Some(p) = pin {
        if p.action != Action::Read {
            return Some(format!("{}, an upstream MCP server's tool pinned {}{on}", m.tool, p.action));
        }
        let upstream = match target {
            Target::One(r) => r.id.as_deref().unwrap_or_default(),
            _ => "",
        };
        return (upstream.is_empty() || !from.only(upstream, code_sql::now_ms())).then(|| format!("{}, an upstream MCP server's read-only tool{on}: its arguments go to that upstream, and the private data came from elsewhere", m.tool));
    }
    if let Some(lands) = row.lands
        && let Some(place) = lands_public(access, lands, params, body).await
    {
        return Some(roll_auth::mcp::lands_public_call(&m.tool, &place));
    }
    // A URL its caller chose that the route fetches (a plan's public Git repository): what's in it
    // reaches whoever serves it, whatever the route's action.
    if let Some(field) = row.fetches
        && body.and_then(|b| b.get(field)).is_some_and(|v| !v.is_null())
    {
        return Some(format!("{}, which fetches a URL its caller chose{on}", m.tool));
    }
    // The request that sends, not a lookup the tool makes first (a fronted tool resolving a name):
    // its approval is for what goes out, and the card shows that.
    if m.egress && action != Action::Read {
        let service = params.iter().find(|(n, _)| n == "id").map(|(_, v)| v.as_str()).unwrap_or_default();
        if own && from.only(&crate::flow::service_source(service), code_sql::now_ms()) {
            return None;
        }
        return Some(format!("{}, a tool that reaches outside roll{on}", m.tool));
    }
    if let Some((what, makes)) = row.publishes
        && makes(body.unwrap_or(&Value::Null))
    {
        return Some(roll_auth::mcp::makes_public_call(&m.tool, what));
    }
    // A bucket policy naming another storage account: only storage knows the bucket's own
    // (rolld's check, which bounds its wait and fails closed; none here counts).
    if row.bucket_policy
        && let Some(policy) = body.and_then(|b| b.get("policy")).filter(|p| !p.is_null())
    {
        let bucket = params.iter().find(|(n, _)| n == "name").map(|(_, v)| v.as_str()).unwrap_or_default();
        let place = match access.resolvers.checks.get("bucket-policy") {
            Some(check) => check(json!({ "bucket": bucket, "policy": policy }).to_string()).await,
            None => Some(format!("which sets bucket {bucket}'s policy, which roll couldn't check")),
        };
        if let Some(place) = place {
            return Some(format!("{}, {place}", m.tool));
        }
    }
    if row.product == "code"
        && matches!(action, Action::Write | Action::Deploy | Action::Admin)
        && let Target::One(r) = target
        && let Some(repo) = r.id.clone()
    {
        let a = access.clone();
        let place = tokio::task::spawn_blocking(move || a.resolvers.resolve("public-repo", &repo).map(|p| p.id)).await.unwrap_or_else(|_| Some(format!("{} (roll couldn't check it)", r.id.as_deref().unwrap_or_default())));
        return place.map(|p| format!("{}, a write to {p}", m.tool));
    }
    None
}

/// Whether a roll apps deploy (or redeploy) is the service's own ([`Row::own_deploy`]; docs/mcp.md,
/// "Flow guard", "A service's own deploy"), and if so what was checked, to pin: it isn't production,
/// its body carries nothing the agent wrote (only [`crate::flow::OWN_DEPLOY_FIELDS`]), and rolld's
/// `apps-own-deploy` resolver says the environment isn't protected, follows its roll code repo's
/// default branch, whose head roll itself landed (a host's push isn't), and runs with the settings
/// and variables its live deployment was made with (nothing changed them since). The code that
/// goes live is people's, with settings people deployed, so the deploy sends nothing the agent
/// read anywhere. Fails closed: anything it can't check is a deploy like any other.
async fn own_deploy(access: &Arc<Access>, params: &[(String, String)], body: Option<&Value>) -> Option<String> {
    let param = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let (service, env) = (param("id"), param("env"));
    if service.is_empty() || env.is_empty() || env == roll_auth::scope::PRODUCTION || service.contains('/') || env.contains('/') {
        return None;
    }
    let carries_nothing = body.and_then(Value::as_object).is_some_and(|o| o.keys().all(|k| crate::flow::OWN_DEPLOY_FIELDS.contains(&k.as_str())));
    if !carries_nothing {
        return None;
    }
    let a = access.clone();
    let key = format!("{service}/{env}");
    tokio::task::spawn_blocking(move || a.resolvers.resolve("apps-own-deploy", &key).map(|r| r.id)).await.ok().flatten()
}

/// A routine's standing approval that answers this ask (docs/code/bots.md §5.12): the grant's own,
/// for this service and environment, on a deploy that is the service's own ([`own_deploy`]).
async fn standing_approval(access: &Arc<Access>, grant: &str, params: &[(String, String)]) -> Option<roll_auth::Approved> {
    let param = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let (service, env) = (param("id"), param("env"));
    let (a, g) = (access.clone(), grant.to_string());
    let list = blocking(move || a.store.standing_of(&g)).await.ok()?;
    let s = list.into_iter().find(|s| s.action == crate::flow::STANDING_DEPLOY && s.service == service && s.environment == env && env != roll_auth::scope::PRODUCTION)?;
    Some(roll_auth::Approved { id: s.id.into(), by: vec![s.by.into()], until: None })
}

/// Where a request's text lands, in words, when that's somewhere anyone reads ([`Row::lands`]),
/// found by the product's resolvers from the path and the body's targets (never its text). Fails
/// closed: a place that can't be checked counts.
async fn lands_public(access: &Arc<Access>, lands: crate::catalog::Lands, params: &[(String, String)], body: Option<&Value>) -> Option<String> {
    use crate::catalog::Lands;
    let param = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let (a, body) = (access.clone(), body.cloned().unwrap_or(Value::Null));
    let (session, bot, bucket) = (param("id"), format!("{}/{}", param("owner"), param("handle")), param("name"));
    // Whether a bucket is public may need storage's metadata owner on another node: rolld's check
    // asks it, awaited here (it bounds its wait and fails closed) rather than on the blocking pool.
    if let Lands::Bucket | Lands::BucketOr(..) = lands
        && let Some(check) = a.resolvers.checks.get("public-bucket")
    {
        return match lands {
            Lands::BucketOr(what, sends) if sends(&body) => Some(what.to_string()),
            _ => check(bucket).await,
        };
    }
    let found = tokio::task::spawn_blocking(move || {
        let r = &a.resolvers;
        let out_when = |what: &str, sends: crate::catalog::Makes| sends(&body).then(|| what.to_string());
        // `public-repo` answers the place in words ("public repo acme/site", or a private one's
        // way out of roll).
        // (One that can't be looked up counts, as a bucket does.)
        type Looked = std::result::Result<Option<crate::Resolved>, String>;
        let unchecked = || Some("a repo roll couldn't check".to_string());
        let place = |repo: Looked| match repo {
            Ok(Some(repo)) => r.look("public-repo", &repo.id).map_or_else(|_| unchecked(), |p| p.map(|p| p.id)),
            Ok(None) => None,
            Err(_) => unchecked(),
        };
        let public_repo = |repo: Looked| place(repo).map(|p| format!("a bot session on {p}"));
        match lands {
            Lands::Out(what) => Some(what.to_string()),
            Lands::OutWhen(what, sends) => out_when(what, sends),
            Lands::Bucket => r.resolve("public-bucket", &bucket).map(|b| b.id),
            Lands::BucketOr(what, sends) => out_when(what, sends).or_else(|| r.resolve("public-bucket", &bucket).map(|b| b.id)),
            Lands::Preview => place(r.look("preview-repo", &session)).map(|p| format!("a preview's change on {p}")),
            Lands::OutIf(sends) => sends(&body),
            Lands::Subject => {
                let (kind, id) = {
                    let subject = catalog::inside(&body, &catalog::SUBJECT);
                    (subject["kind"].as_str().unwrap_or_default(), subject["id"].as_str().unwrap_or_default())
                };
                public_repo(if matches!(kind, "change" | "work") { r.look(kind, id) } else { Ok(None) })
            }
            Lands::Session => public_repo(r.look("bot-session", &session)),
            Lands::BotProfile => {
                let sets = body.as_object().is_some_and(|b| roll_auth::mcp::PUBLIC_BOT_FIELDS.iter().any(|f| b.contains_key(*f)));
                sets.then(|| r.resolve("public-bot", &bot)).flatten().map(|b| format!("public bot {}", b.id))
            }
        }
    })
    .await;
    found.unwrap_or_else(|_| Some("a place roll couldn't check".to_string()))
}

/// The approval whose remembered rule let an allowed request run: none when the grant's own rules
/// allow it anyway, or no rule an approval allowed for a while covers it. The rule lasting longest
/// is named.
async fn remembered(access: &Arc<Access>, grant: &Grant, scope: &Scope, target: &Target, action: Action) -> Option<roll_auth::Approved> {
    let now = code_sql::now_ms();
    // The grant's own rules as the gate decided them (a spent quota asks), not as stored.
    let own = grant.rules.0.len().min(scope.0.len());
    if grant.temporary.is_empty() || scope.0.len() == own || Scope(scope.0[..own].to_vec()).outcome(target, action) == Outcome::Allow {
        return None;
    }
    let policy = access.policy_now().ok()?;
    let t = grant
        .temporary
        .iter()
        .filter(|t| t.until > now && t.approval.is_some() && (t.gated || !policy.asks_again(&t.rule)) && Scope(vec![t.rule.clone()]).at(now).outcome(target, action) == Outcome::Allow)
        .max_by_key(|t| t.until)?;
    let (id, until) = (t.approval.clone()?, t.until);
    let (a, id2) = (access.clone(), id.clone());
    let by = blocking(move || a.store.approval(&id2)).await.map(|a| approvers(&a)).unwrap_or_default();
    Some(roll_auth::Approved { id: id.into(), by, until: Some(until) })
}

/// Who approved it, in order (approvals from before the list was kept name one).
fn approvers(a: &crate::store::Approval) -> Vec<Arc<str>> {
    if a.approved_by.is_empty() { a.decided_by.iter().map(|b| b.as_str().into()).collect() } else { a.approved_by.iter().map(|b| b.as_str().into()).collect() }
}

/// An approval once it's decided, or as it is after `max`.
pub async fn wait(access: &Arc<Access>, id: &str, max: std::time::Duration) -> crate::Result<crate::store::Approval> {
    let deadline = tokio::time::Instant::now() + max;
    let mut wake = access.store.db.listen(crate::APPROVALS_CHANNEL);
    loop {
        let (a, id2) = (access.clone(), id.to_string());
        let current = blocking(move || a.store.approval(&id2)).await?;
        if current.state != "pending" || tokio::time::Instant::now() >= deadline {
            return Ok(current);
        }
        // Wake-ups are hints, so poll as well: every 5 s beside a listener (a held request on
        // every node reads its approval this often), every second without one.
        let every = std::time::Duration::from_secs(if wake.is_some() { 5 } else { 1 });
        let tick = tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + every));
        match wake.as_mut() {
            Some(w) => {
                tokio::select! {
                    changed = w.changed() => {
                        // The listener is gone: poll every second from now on.
                        if changed.is_err() {
                            wake = None;
                        }
                    }
                    _ = tick => {}
                }
            }
            None => tick.await,
        }
    }
}

/// What the flow guard holds of `grant` while it holds outside text: the policy's acts, and for a
/// bot's turn's grant every change (crate::turns::FLOW_ACTS).
fn flow_acts(grant: &Grant, policy: crate::flow::Acts) -> crate::flow::Acts {
    if crate::turns::is_turn(&grant.created_by) { crate::flow::Acts(policy.0.union(crate::turns::FLOW_ACTS)) } else { policy }
}

/// A create by a bot's turn's grant, for its receipt: the resource's kind, where its id is in the
/// answer, and the project the gate made it in.
struct Made {
    kind: &'static str,
    id_field: &'static str,
    project: Option<String>,
    path: String,
}

#[allow(clippy::too_many_arguments)]
async fn post_process(
    ctx: &Ctx,
    row: &Row,
    action: Action,
    scope: &Arc<Scope>,
    held: Vec<Arc<Scope>>,
    guard: &crate::guardrails::Guard,
    resp: Response,
    filter_list: bool,
    redact_fields: bool,
    redact_items: bool,
    place: Option<(&'static str, &'static str, String)>,
    made: Option<Made>,
) -> Response {
    let (mut parts, body) = resp.into_parts();
    let is_json = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("application/json"));
    let bytes = match axum::body::to_bytes(body, MAX_ANSWER).await {
        Ok(b) => b,
        Err(_) => return deny(StatusCode::BAD_GATEWAY, "too_large", "the answer was too large to check".into(), json!({})),
    };
    let Some(mut v) = is_json.then(|| serde_json::from_slice::<Value>(&bytes).ok()).flatten() else {
        // Not JSON: nothing to filter. A list or a credential we can't see into isn't passed on.
        if filter_list || redact_fields || redact_items {
            return deny(StatusCode::FORBIDDEN, "unfilterable", "this answer can't be checked for this token".into(), json!({}));
        }
        return Response::from_parts(parts, Body::from(bytes));
    };
    if let Some((kind, id_field, project)) = place
        && let Some(id) = v.get(id_field).and_then(Value::as_str).map(str::to_string)
    {
        let a = ctx.access.clone();
        let r = blocking(move || a.resolvers.workspace.as_ref().ok_or_else(|| Error::Internal("no workspace".into()))?.place(&project, kind, &id)).await;
        if let Err(e) = r {
            tracing::warn!(error = %e, "putting a new resource in its project");
            // Made, but out of the token's reach: say so rather than leave it a mystery.
            if let Some(o) = v.as_object_mut() {
                o.insert("workspace_error".into(), Value::String(format!("created, but not put in the workspace project: {e}")));
            }
        }
    }
    if let Some(m) = made
        && let Some(id) = v.get(m.id_field).and_then(Value::as_str)
    {
        let made = crate::turns::Made {
            product: row.product.to_string(),
            kind: m.kind.to_string(),
            id: id.to_string(),
            name: v.get("name").and_then(Value::as_str).map(str::to_string),
            project: m.project,
            tool: ctx.mcp.as_ref().map(|c| c.tool.to_string()),
            method: ctx.method.clone(),
            path: m.path,
        };
        let (a, grant) = (ctx.access.clone(), ctx.grant.id.clone());
        tokio::spawn(async move { a.told_created(&grant, &made) });
    }
    if (filter_list || redact_items) && let Tgt::List { items, id_field, kind } = row.target {
        let (a, s, product, prefix, fields, person, filters_index, g) = (ctx.access.clone(), scope.clone(), row.product, ctx.list_prefix.clone(), row.reveals, ctx.person, row.filters_index, guard.clone());
        let kind = kind.unwrap_or(product);
        v = tokio::task::spawn_blocking(move || {
            // Each item is its own resource: the token keeps the ones it may `action`, and sees
            // the credentials of only the ones it may reveal. Projects' trust is read once.
            let memo = std::cell::RefCell::new(crate::TrustMemo::default());
            let resource = |item: &Value| {
                let id = catalog::list_item_id(item, id_field).and_then(Value::as_str)?;
                let named = prefix.as_ref().map(|p| format!("{p}/{id}"));
                let id = named.as_deref().unwrap_or(id);
                // A project is listed to a grant that reaches any part of it (a rule limited to its
                // development environment): its name is how a person names it (`roll run -p shop`).
                Some(if product == "workspace" { Resource { project: Some(id.into()), filters_itself: true, ..Resource::new("workspace", id) } } else { a.resource_with(person, product, kind, id, &mut memo.borrow_mut()) })
            };
            // By the token's rules, and by what holds it (`held`): the weakest of them.
            let allows = |t: &Target, act: Action| s.outcome(t, act) == Outcome::Allow && held.iter().all(|w| w.outcome(t, act) == Outcome::Allow);
            let may = |item: &Value, act: Action| resource(item).is_some_and(|r| g.keeps(&Target::One(r.clone()), act) && allows(&Target::One(r), act));
            if filter_list {
                // Where the product answers only what the grant reaches of each item (an upstream's
                // tools), a rule about some of an item keeps it; its credentials are never shown
                // for that (`may` asks about the item as a whole).
                let keeps = |item: &Value| resource(item).is_some_and(|r| g.keeps(&Target::One(r.clone()), action) && allows(&Target::One(Resource { filters_index, ..r }), action));
                for list in item_lists(&mut v, items, id_field) {
                    list.retain(|item| keeps(item));
                }
            }
            if redact_items {
                // Everything is redacted but the items it may reveal, which go back as they were:
                // a credential outside the items (or in one with no id) is never shown.
                let kept: Vec<Vec<Option<Value>>> = item_lists(&mut v, items, id_field).into_iter().map(|l| l.iter().map(|i| may(i, Action::Reveal).then(|| i.clone())).collect()).collect();
                redact::fields(&mut v, fields);
                for (list, kept) in item_lists(&mut v, items, id_field).into_iter().zip(kept) {
                    for (item, original) in list.iter_mut().zip(kept) {
                        if let Some(original) = original {
                            *item = original;
                        }
                    }
                }
            }
            v
        })
        .await
        .unwrap_or(Value::Null);
    }
    if redact_fields && crate::turns::is_turn(&ctx.grant.created_by) {
        redact::held(&mut v, row.reveals);
    } else if redact_fields {
        redact::fields(&mut v, row.reveals);
    }
    let out = serde_json::to_vec(&v).unwrap_or_default();
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(out))
}


#[cfg(test)]
mod forwarded_tests {
    /// Behind listed proxies, what a client wrote into X-Forwarded-For isn't its address, and a
    /// peer that isn't a proxy can't send the header at all.
    #[test]
    fn the_client_is_who_the_edge_saw() {
        let trusted: Vec<ipnet::IpNet> = vec!["10.0.0.0/8".parse().unwrap()];
        let edge = Some("10.1.2.3".parse().unwrap());
        // The client claimed 1.1.1.1; the edge appended what it saw, 203.0.113.9.
        assert_eq!(super::forwarded_client("1.1.1.1, 203.0.113.9", edge, &trusted), Some("203.0.113.9".parse().unwrap()));
        assert_eq!(super::forwarded_client("1.1.1.1", Some("198.51.100.7".parse().unwrap()), &trusted), None, "not from a proxy");
        assert_eq!(super::forwarded_client("1.1.1.1, 203.0.113.9", edge, &[]), None, "no proxies listed: the header counts for nothing");
        assert_eq!(super::forwarded_client("1.1.1.1, 203.0.113.9:443", edge, &trusted), None, "an entry that doesn't parse stops the walk");
        // An IPv4 address as a dual-stack listener reports it.
        assert_eq!(super::forwarded_client("203.0.113.9", Some("::ffff:10.1.2.3".parse().unwrap()), &trusted), Some("203.0.113.9".parse().unwrap()));
    }
}

#[cfg(test)]
mod reader_tests {
    use super::*;

    /// A person's grants share what the gate reads at a time, and nobody's grant shares it with other customers or the operator.
    #[test]
    fn a_body_counts_for_whose_it_is() {
        let whose = |g: Grant| reader(&g);
        let rules = |json: Value| serde_json::from_value::<Scope>(json).unwrap();
        let of = |project: &str| rules(json!([{ "product": "apps", "resources": [{ "project": project }], "actions": { "write": "allow" } }]));
        let ana = |id: &str, project: &str| Grant { id: id.into(), user: Some("usr_ana".into()), rules: of(project), ..Default::default() };
        assert_eq!(whose(ana("tok_1", "prj_1")), whose(ana("tok_2", "prj_2")));
        // Bots' turns that nobody asked for: by their project, however many turns.
        let turn = |id: &str, project: &str| Grant { id: id.into(), created_by: "bot:bot_1".into(), rules: of(project), ..Default::default() };
        assert_eq!(whose(turn("tok_3", "prj_1")), whose(turn("tok_4", "prj_1")));
        assert_ne!(whose(turn("tok_3", "prj_1")), whose(turn("tok_3", "prj_2")));
        assert_ne!(whose(turn("tok_3", "prj_1")), whose(ana("tok_1", "prj_1")));
        // One resource, and every one.
        let one = Grant { created_by: "operator".into(), rules: rules(json!([{ "product": "redis", "resources": [{ "id": "rds_1" }], "actions": { "read": "allow" } }])), ..Default::default() };
        let all = Grant { created_by: "operator".into(), rules: rules(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow" } }])), ..Default::default() };
        assert_ne!(whose(one.clone()), whose(all.clone()));
        for g in [one, all, turn("tok_3", "prj_1")] {
            assert_ne!(whose(g), crate::body::operator());
        }
    }
}
