//! Guardrails (docs/permissions.md, "Guardrails"): the policy's `never`, what nobody may do
//! whatever their own grant says, as AWS's service and resource control policies and GCP's deny
//! policies say it for an organisation. An entry is a rule's shape with no effect, matched by
//! [`Rule::matches`] as a rule is: never a second matcher. It binds every grant and every person,
//! admins too (unless the policy's `exempt_admins`); only the operator's own token
//! (`ROLL_ADMIN_TOKEN`) passes, as break-glass.

use crate::{Access, catalog};
use axum::extract::{MatchedPath, OriginalUri, RawPathParams, Request};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use roll_auth::scope::{Action, Effect, Outcome, Resources, Rule, Scope, Target};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};

/// One of the policy's `never`: a product (or `*`), which of its resources (every one when left
/// out), the actions nobody may take there, and the environments, folders and keys a rule names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Never {
    pub product: String,
    #[serde(default = "every")]
    pub resources: Resources,
    pub actions: Vec<Action>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environments: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<String>>,
    /// Only requests made through roll's MCP server (agents), as `agents_ask` holds them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agents_only: bool,
    /// MCP only: only calls of an upstream's tool whose arguments don't meet the operator's
    /// constraint set of this name on that tool (docs/mcp.md, "Argument constraints"): "never
    /// refund more than 10,000". A call whose arguments are missing or of the wrong type isn't
    /// within the set, so it's refused too. Anything that isn't a call isn't about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside: Option<String>,
    /// Why, in the operator's words: the refusal says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn every() -> Resources {
    Resources::All
}

impl Never {
    /// The entry as the rule it's shaped like, every action allowed: what it matches, a rule with
    /// it would match.
    pub fn rule(&self) -> Rule {
        Rule {
            product: self.product.clone(),
            resources: self.resources.clone(),
            environments: self.environments.clone(),
            paths: self.paths.clone(),
            unprotected: false,
            keys: self.keys.clone(),
            hours: None,
            quota: None,
            within: None,
            actions: self.actions.iter().map(|a| (*a, Effect::Allow)).collect(),
        }
    }

    /// The entry in words: "never delete postgres in production (agents only)".
    pub fn text(&self) -> String {
        let actions = self.actions.iter().map(|a| a.as_str()).collect::<Vec<_>>().join(", ");
        let product = if self.product == "*" { "anything".to_string() } else { self.product.clone() };
        let mut s = format!("never {actions} {product}");
        if let Resources::Some(sel) = &self.resources {
            let names: Vec<String> = sel
                .iter()
                .map(|x| match x {
                    roll_auth::scope::Selector::Id { id, index: Some(ix) } => format!("{id}/{ix}"),
                    roll_auth::scope::Selector::Id { id, index: None } => id.clone(),
                    roll_auth::scope::Selector::Project { project } => format!("project {project}"),
                })
                .collect();
            s.push_str(&format!(" {}", names.join(", ")));
        }
        for (word, list) in [("in", &self.environments), ("under", &self.paths), ("keys", &self.keys)] {
            if let Some(l) = list {
                s.push_str(&format!(" {word} {}", l.join(", ")));
            }
        }
        if let Some(set) = &self.outside {
            s.push_str(&format!(" outside constraint set {set}"));
        }
        if self.agents_only {
            s.push_str(" (agents only)");
        }
        s
    }

    /// Whether it's about `target`'s arguments (none to say: every request it matches).
    fn args_match(&self, target: &Target) -> bool {
        match (&self.outside, target) {
            (None, _) => true,
            (Some(set), Target::One(r)) => matches!(&r.args, roll_auth::scope::Args::Checked(met) if !met.holds(set)),
            (Some(_), _) => false,
        }
    }

    /// What's wrong with it, if anything: the checks a rule gets, so the shapes are the same.
    pub(crate) fn problems(&self, at: &str) -> Option<String> {
        if self.actions.is_empty() {
            return Some(format!("{at}: names no actions"));
        }
        if self.reason.as_ref().is_some_and(|r| r.trim().is_empty() || r.chars().count() > 200 || r.chars().any(char::is_control)) {
            return Some(format!("{at}: reason is one line of 1-200 characters"));
        }
        if let Some(set) = &self.outside {
            if self.product != "mcp" {
                return Some(format!("{at}: only mcp entries are outside a tool's constraint set"));
            }
            if !roll_auth::scope::constraint_set_name(set) {
                return Some(format!("{at}: outside names a constraint set: 1-32 of a-z, 0-9, _ and -"));
            }
        }
        Scope(vec![self.rule()]).problems().into_iter().next().map(|p| format!("{at}: {}", p.trim_start_matches("rule 1: ")))
    }
}

/// The policy's `never` as one request meets it: the entries that bind it (an agent's, every
/// one; anyone else's, all but `agents_only`), and the first that refused anything asked of it.
#[derive(Clone, Default)]
pub struct Guard {
    entries: Arc<Vec<(usize, Never, Rule)>>,
    hit: Arc<OnceLock<usize>>,
    /// What the policy has agents ask a person about first (`agents_ask`), for an agent's request.
    asks: Arc<Vec<crate::AskRule>>,
}

impl Guard {
    /// The guard for a request: `agent`, made through roll's MCP server; `exempt`, the caller
    /// passes every guardrail (the operator's token, or an admin under `exempt_admins`).
    pub fn new(policy: &crate::Policy, agent: bool, exempt: bool) -> Guard {
        let entries = if exempt { Vec::new() } else { policy.never.iter().enumerate().filter(|(_, n)| agent || !n.agents_only).map(|(i, n)| (i, n.clone(), n.rule())).collect() };
        let asks = if agent { policy.agents_ask.clone() } else { Vec::new() };
        Guard { entries: Arc::new(entries), hit: Arc::default(), asks: Arc::new(asks) }
    }

    /// What the caller's rules decide about `action` on `on`, as the policy holds it: an agent asks
    /// a person first for what the policy says it always does (`agents_ask`), whatever they allow.
    pub fn held(&self, outcome: Outcome, on: &Target, action: Action) -> Outcome {
        let (product, environment) = match on {
            Target::One(r) => (&*r.product, r.environment.as_deref()),
            Target::Create { product, .. } | Target::List { product } | Target::Product { product } => (&**product, None),
        };
        let asks = || self.asks.iter().any(|r| r.covers(product, action, environment, Some(code_sql::now_ms())));
        if outcome == Outcome::Allow && asks() { Outcome::Ask } else { outcome }
    }

    /// The entry (its index in `never`) that refuses `action` on `target`, if any. A list is
    /// refused whole only by an entry about every resource of the product; any other entry takes
    /// its items out ([`Guard::keeps`]).
    pub fn refuses(&self, target: &Target, action: Action) -> Option<usize> {
        let whole;
        let target = match target {
            Target::List { product } => {
                whole = Target::Product { product: product.clone() };
                &whole
            }
            t => t,
        };
        self.entries.iter().find(|(_, n, r)| r.actions.contains_key(&action) && r.matches(target) && n.args_match(target)).map(|(i, _, _)| *i)
    }

    /// [`Guard::refuses`], remembered: the request it's for is refused naming the first entry
    /// that did ([`Guard::hit`]).
    pub fn check(&self, target: &Target, action: Action) -> bool {
        match self.refuses(target, action) {
            Some(i) => {
                let _ = self.hit.set(i);
                true
            }
            None => false,
        }
    }

    /// Whether a list item (one resource) stays in an answer for `action`.
    pub fn keeps(&self, target: &Target, action: Action) -> bool {
        self.refuses(target, action).is_none()
    }

    /// Whether any entry is about `product` and `action` (a list of it is then filtered).
    pub fn about(&self, product: &str, action: Action) -> bool {
        self.entries.iter().any(|(_, _, r)| (r.product == "*" || r.product == product) && r.actions.contains_key(&action))
    }

    /// The environments its entries name.
    pub fn environments(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().flat_map(|(_, n, _)| n.environments.iter().flatten()).map(String::as_str)
    }

    /// Whether any entry is about `product` at all.
    pub fn touches(&self, product: &str) -> bool {
        self.entries.iter().any(|(_, _, r)| r.product == "*" || r.product == product)
    }

    /// The first entry that refused something asked of it.
    pub fn hit(&self) -> Option<(usize, &Never)> {
        let i = *self.hit.get()?;
        self.entries.iter().find(|(j, _, _)| *j == i).map(|(i, n, _)| (*i, n))
    }
}

/// The refusal: 403 `policy_never`, naming the entry by its index in `never` and in words, and
/// for an entry `outside` a constraint set, how the call's arguments missed it (never their
/// values).
pub fn refusal(index: usize, n: &Never, outside: Option<&roll_auth::scope::Unmet>) -> Response {
    let text = n.text();
    let why = n.reason.as_ref().map(|r| format!(": {r}")).unwrap_or_default();
    let missed = outside.map(|u| format!(" ({})", u.words())).unwrap_or_default();
    let mut body = json!({
        "error": format!("roll's policy refuses this for everyone, whatever their token or role allows (guardrail never[{index}], {text}){missed}{why}"),
        "code": "policy_never",
        "guardrail": { "index": index, "text": text, "entry": n },
    });
    if let Some(u) = outside {
        body["guardrail"]["unmet"] = json!(u);
    }
    (StatusCode::FORBIDDEN, axum::Json(body)).into_response()
}

/// For an entry `outside` a constraint set that refused a call: the set's first constraint the
/// call's arguments missed.
pub fn outside(n: &Never, target: &Target) -> Option<roll_auth::scope::Unmet> {
    let set = n.outside.as_ref()?;
    let Target::One(r) = target else { return None };
    let roll_auth::scope::Args::Checked(met) = &r.args else { return None };
    let tool = r.index.as_deref().map_or("", |ix| ix.split(roll_auth::scope::VALUE_SEPARATOR).next().unwrap_or(ix));
    Some(met.why(tool, set))
}

/// What an audit row names for a guardrail's refusal: the entry, the grant's rule that had
/// allowed or asked, when one had, and the constraint an entry `outside` a set found unmet.
pub fn decided(index: usize, n: &Never, allowed_by: Option<crate::decided::Decided>, outside: Option<roll_auth::scope::Unmet>) -> crate::decided::Decided {
    crate::decided::Decided::Never { index, text: n.clone(), allowed_by: allowed_by.map(Box::new), unmet: outside }
}

/// An admin's request with their session (`roll_auth::Authorizer::handle_admin`): admins act as
/// the operator, so no rule decides it, but the guardrails hold it as they hold everyone (unless
/// `exempt_admins`). Then it goes on as before: a state-changing one is watched
/// ([`crate::audit::witness`]), a read just runs.
pub(crate) async fn admin(access: Arc<Access>, req: Request, next: Next) -> Response {
    let policy = access.policy_now();
    if policy.never.is_empty() || policy.exempt_admins {
        return pass(access, req, next).await;
    }
    let route = req.extensions().get::<MatchedPath>().map_or_else(|| "unmatched".to_string(), |m| m.as_str().to_string());
    let method = req.method().as_str().to_string();
    let original = req.extensions().get::<OriginalUri>().map_or_else(|| req.uri().clone(), |o| o.0.clone());
    let Some(found) = catalog::find(&method, &route, original.path()) else { return pass(access, req, next).await };
    let row = found.row;
    let agent = req.extensions().get::<crate::evaluate::McpCall>().is_some_and(|m| !m.quiet || m.unattended);
    let guard = Guard::new(&policy, agent, false);
    let (mut parts, body) = req.into_parts();
    let params: Vec<(String, String)> = match found.params {
        Some(p) => p,
        None => {
            use axum::extract::FromRequestParts;
            match RawPathParams::from_request_parts(&mut parts, &()).await {
                Ok(p) => p.iter().map(|(k, v)| (k.to_string(), crate::evaluate::percent_decode(v))).collect(),
                Err(_) => Vec::new(),
            }
        }
    };
    // The actions a body decides (a pinned tool's, a deploy's override) are read from it, as the
    // gate reads them for a token: a body a guardrail could be about (its product's, or one
    // handing over another resource's credentials) is read, at most 4 MiB.
    if !guard.touches(row.product) && row.copies_from.is_none() && row.lends.is_none() {
        return pass(access, Request::from_parts(parts, body), next).await;
    }
    let (body, json_body, raw) = if row.needs_body() {
        match axum::body::to_bytes(body, 4 << 20).await {
            Ok(b) => {
                let v = serde_json::from_slice::<Value>(&b).ok();
                (axum::body::Body::from(b.clone()), v, Some(b))
            }
            Err(_) => return (StatusCode::PAYLOAD_TOO_LARGE, axum::Json(json!({ "error": "the body is too large to check against roll's policy", "code": "too_large" }))).into_response(),
        }
    } else {
        (body, None, None)
    };
    let mut action = match (row.act, raw.as_deref()) {
        (catalog::Act::Raw(f), Some(b)) => f(b),
        _ => row.action_with(&method, &params, json_body.as_ref(), &parts.headers),
    };
    let raised = crate::evaluate::raised(&access, row, &method, &params, (json_body.as_ref(), raw.as_deref()), &parts.headers).await;
    let (a, path, query, headers, params2) = (access.clone(), original.path().to_string(), original.query().map(str::to_string), parts.headers.clone(), params.clone());
    let body_env = row.env_in_body(json_body.as_ref());
    let Ok(mut target) = tokio::task::spawn_blocking(move || crate::evaluate::target(&a, row, &path, &params2, query.as_deref(), &headers, body_env, false)).await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({ "error": "checking roll's policy failed" }))).into_response();
    };
    // A call of an upstream's pinned tool is held as a token's is: at the pin's action, about the
    // value of its resource argument, with what its arguments met of its constraint sets.
    if let catalog::Act::Pinned(tool_param) = row.act
        && let Target::One(r) = &mut target
    {
        let tool = params.iter().find(|(k, _)| k == tool_param).map(|(_, v)| v.clone()).unwrap_or_default();
        let (a, up, t) = (access.clone(), r.id.clone().unwrap_or_default(), tool.clone());
        if let Ok(Ok(Some(pin))) = tokio::task::spawn_blocking(move || a.pinned_tool(&up, &t)).await {
            action = pin.action();
            let arguments = json_body.as_ref().map_or(&Value::Null, |b| &b["arguments"]);
            if let Ok(Some(value)) = pin.resource_value(arguments) {
                r.index = Some(roll_auth::scope::valued_part(&tool, &value));
            }
            r.args = roll_auth::scope::Args::Checked(Arc::new(pin.met(arguments)));
        }
    }
    // A new password is in the answer, and nobody asks an admin whether they may see it: what keeps
    // everyone from revealing keeps them from this too.
    let shows = row.answers_credential().then_some(Action::Reveal);
    let needs: Vec<Action> = std::iter::once(action).chain(raised).chain(shows).chain(row.needs_too.zip(json_body.as_ref()).map(|(f, b)| f(b)).unwrap_or_default()).collect();
    let _ = crate::evaluate::project_from_body(row, &mut target, json_body.as_ref());
    let _ = crate::evaluate::folder_from_body(row, &mut target, json_body.as_ref());
    for need in &needs {
        guard.check(&target, *need);
    }
    // What it hands over from elsewhere (a copy's source, a link's credentials) is held too.
    let empty = Scope::default();
    let _ = crate::evaluate::copy_outcome(&access, row, &params, &target, (json_body.as_ref(), original.query()), &empty, Some(&guard)).await;
    let _ = crate::evaluate::lend_outcome(&access, row, &params, json_body.as_ref(), &target, &empty, false, None, Some(&guard), None).await;
    let req = Request::from_parts(parts, body);
    let Some((index, n)) = guard.hit() else {
        // An answer holding credentials (a database's connection string) that a guardrail on
        // `reveal` covers has them taken out, as a token's is.
        if row.reveals.is_empty() || guard.keeps(&target, Action::Reveal) {
            return pass(access, req, next).await;
        }
        return redacted(pass(access, req, next).await, row.reveals).await;
    };
    let outside = outside(n, &target);
    let refused = refusal(index, n, outside.as_ref());
    let person = req.extensions().get::<roll_auth::SignedIn>().cloned();
    if let Some(p) = person {
        let by = crate::audit::By { user: p.user.clone(), handle: Some(p.handle.clone()).filter(|h| !h.is_empty()), session: Some(p.session.clone()).filter(|s| s.starts_with("ses_")) };
        let row_ = crate::audit::SessionRow {
            by: &by,
            method: &method,
            route: row.route,
            product: Some(row.product),
            action: Some(action.as_str()),
            resource: crate::evaluate::describe(&target),
            decision: "deny",
            status: refused.status().as_u16(),
            args: None,
            ip: crate::evaluate::client_ip(&req, &access.config),
            started: std::time::Instant::now(),
            client: None,
        };
        crate::audit::write(&access, crate::store::AuditEvent { rule: Some(decided(index, n, None, outside)), ..row_.event() });
    }
    refused
}

/// `resp` with `fields` taken out: an answer that isn't JSON (or is too large to read) isn't passed
/// on.
async fn redacted(resp: Response, fields: &[&str]) -> Response {
    if !resp.status().is_success() {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    let value = match axum::body::to_bytes(body, 64 << 20).await {
        Ok(b) => serde_json::from_slice::<Value>(&b).ok(),
        Err(_) => None,
    };
    let Some(mut v) = value else {
        return (StatusCode::FORBIDDEN, axum::Json(json!({ "error": "this answer holds credentials roll's policy keeps from everyone, and it can't be checked", "code": "unfilterable" }))).into_response();
    };
    crate::redact::fields(&mut v, fields);
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, axum::body::Body::from(serde_json::to_vec(&v).unwrap_or_default()))
}

async fn pass(access: Arc<Access>, req: Request, next: Next) -> Response {
    if matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS) {
        next.run(req).await
    } else {
        crate::audit::witness(access, req, next, None).await
    }
}
