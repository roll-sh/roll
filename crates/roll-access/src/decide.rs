//! One request decided as the gate would decide it, without running it (docs/permissions.md,
//! "Deciding as the gate"): what `POST /v1/access/check` answers and what the policy what-if
//! (`POST /v1/access/simulate`, [`crate::simulate`]) replays audit rows through, so a simulated
//! answer and a real one can't drift.
//!
//! It's pure and read-only: no audit row, no approval asked, no quota charged (a quota is read for
//! the day `at` is in, never counted), no grant touched. [`crate::evaluate`]'s `judge` stays the
//! gate, with the side effects only a request that runs has; the pieces both need are shared
//! (`target`, `copy_outcome`, `lend_outcome`, the guard, `Grant::effective`, `Grant::decided`).
//!
//! roll apps' `Access::acting_may` (#1751: may roll act for a grant or a person on a request) is
//! `decide_as_gate(Subject::Grant(id) | Subject::Session(user), …).outcome == Outcome::Allow`.

use crate::catalog::{self, EnvFrom, Row, Tgt};
use crate::decided::Decided;
use crate::{Access, Error, Result};
use roll_auth::scope::{Action, Outcome, Scope, Target};
use serde_json::{Value, json};
use std::sync::Arc;

/// Whose decision.
#[derive(Clone, Debug)]
pub enum Subject {
    /// A stored grant by id, as its token would be decided now: its standing (revoked, expired,
    /// idle, a decoy), the tokens it was exchanged from, its temporary rules.
    Grant(String),
    /// [`Subject::Grant`] past its own end, as if that hadn't come: what else holds it is as now
    /// ([`Access::would_let_in`]).
    PastEnd(String),
    /// Rules nobody holds yet, decided as a token made with them would be (`user`: a person's,
    /// held within their session). `ask_otherwise`: what they don't allow asks instead.
    Rules { rules: Scope, ask_otherwise: bool, user: Option<String> },
    /// A person's session (their memberships, elevations and what they own); an admin's is the
    /// operator's.
    Session(String),
    /// The operator: their own token passes everything (`admin: false`); an admin signed in is
    /// held by the guardrails unless the policy exempts admins.
    Operator { admin: bool },
}

/// The request, as it would be sent.
#[derive(Clone, Copy)]
pub struct GateRequest<'a> {
    pub method: &'a str,
    /// The path with its query (`/v1/projects/prj_x?days=7`).
    pub path: &'a str,
    pub headers: &'a axum::http::HeaderMap,
    pub body: Option<&'a Value>,
    /// The body as it was sent, where the caller has it: a bulk's lines aren't JSON, and what it
    /// does is read from them. `None` (a check): such a body does all it could.
    pub raw: Option<&'a [u8]>,
    /// Made through roll's MCP server: the policy's agent guardrails and `agents_ask` hold it.
    pub agent: bool,
}

/// What the gate would decide.
#[derive(Clone, Debug)]
pub struct Decision {
    pub outcome: Outcome,
    pub why: Option<String>,
    pub code: Option<&'static str>,
    pub product: Option<String>,
    pub action: Option<Action>,
    pub resource: Option<String>,
    /// `METHOD /route`.
    pub route: Option<String>,
    /// The rule that allowed or asked (docs/permissions.md, "Which rule decided"); a guardrail's
    /// entry for its refusal.
    pub rule: Option<Decided>,
    pub guardrail: Option<Value>,
    pub quota: Option<Value>,
    /// What's unusual about it for the token now ([`crate::unusual::Finding`]s), asking or not.
    pub unusual: Option<Value>,
    /// What the route also writes as the caller in another product ([`catalog::Row::writes_too`]),
    /// as that product would decide it: reported, never part of `outcome`. Empty for a denial.
    pub also: Vec<Also>,
    /// The rules decided it: the answer names its resource and rule (null when none).
    full: bool,
}

/// A write a route makes as the caller in another product ([`catalog::Row::writes_too`]), as
/// that product decides it with the caller's grant inside the request: `allow`, or `deny`. Never
/// `ask`: nothing holds a request for a write another product makes inside it, so a rule that
/// asks is a refusal there (`why` says so, and what the route does then).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Also {
    pub product: &'static str,
    pub action: Action,
    /// `<project>:<environment>:<folder>` for a roll secrets folder, as a lend names one;
    /// `<project>:<folder>` when the environment isn't known (an audit row's replay).
    pub resource: String,
    pub outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

impl Decision {
    fn said(outcome: Outcome, why: impl Into<String>) -> Decision {
        Decision { outcome, why: Some(why.into()), code: None, product: None, action: None, resource: None, route: None, rule: None, guardrail: None, quota: None, unusual: None, also: Vec::new(), full: false }
    }

    pub(crate) fn deny(why: impl Into<String>) -> Decision {
        Decision::said(Outcome::Deny, why)
    }

    /// As `POST /v1/access/check` answers it.
    pub fn json(&self) -> Value {
        let mut out = json!({ "decision": self.outcome });
        if let Some(c) = self.code {
            out["code"] = json!(c);
        }
        if let Some(w) = &self.why {
            out["why"] = json!(w);
        }
        if let Some(g) = &self.guardrail {
            out["guardrail"] = g.clone();
        }
        if let Some(p) = &self.product {
            out["product"] = json!(p);
        }
        if let Some(a) = self.action {
            out["action"] = json!(a);
        }
        if let Some(r) = &self.route {
            out["route"] = json!(r);
        }
        if self.full || self.rule.is_some() {
            out["rule"] = json!(self.rule);
        }
        if self.full {
            out["resource"] = json!(self.resource);
        }
        if let Some(q) = &self.quota {
            out["quota"] = q.clone();
        }
        if let Some(u) = &self.unusual {
            out["unusual"] = u.clone();
        }
        if !self.also.is_empty() {
            out["also"] = json!(self.also);
        }
        out
    }
}

/// A grant, and the approval of each of its temporary rules.
type Named = Option<(crate::store::Grant, Vec<Option<String>>)>;

/// What a product's own questions are decided by: a request's [`roll_auth::Grant`], and the
/// [`roll_auth::SessionGrant`] beside it.
#[derive(Clone, Debug)]
pub struct Rules {
    pub scope: Arc<Scope>,
    pub within: Option<Arc<Scope>>,
}

/// A subject resolved: the rules that decide for it (windows not yet decided: [`judge`] decides
/// them for its `at`), and whose they are.
#[derive(Clone)]
pub(crate) struct Held {
    pub scope: Scope,
    pub ask_otherwise: bool,
    pub user: Option<String>,
    /// The grant the rules are (or would be) and its temporary rules' approvals, to name the rule
    /// that decides ([`crate::store::Grant::decided`]).
    pub named: Named,
    /// A person's token or session: what it reaches is resolved as a person's is.
    pub person: bool,
    /// A token of an admin's (the guardrails pass it under `exempt_admins`).
    pub admin: bool,
    /// A token's or a connection's rules, whoever's: not a person's own session.
    pub token: bool,
    /// A person's session: its standing rules and elevations, joined per route ([`judge`]).
    pub session: Option<crate::elevation::Session>,
}

/// A request located in the catalogue: its row, what it's about and the action it needs.
pub(crate) struct Located<'a> {
    pub row: &'static Row,
    pub method: String,
    pub params: Vec<(String, String)>,
    pub query: Option<String>,
    /// The storage account it names ([`crate::evaluate::storage_account`]).
    pub account: Option<String>,
    pub body: Option<&'a Value>,
    pub target: Target,
    pub action: Action,
    /// What it is besides when a header or its body raised it to `admin` ([`Row::raised`]).
    pub raised: Option<Action>,
    /// Its body's other needs, copies and lends are decided too. A replayed audit row is one
    /// check alone (each of a request's checks is its own row).
    pub whole: bool,
}

/// What a decision may read besides the rules: the policy (the current one, or a proposed one),
/// and whether a quota is read.
pub(crate) struct With<'a> {
    pub policy: &'a crate::Policy,
    pub quotas: bool,
    /// Unusual behaviour is read, as the token's month is now (never in a replay: a row's month
    /// then isn't kept).
    pub unusual: bool,
    /// A token's rules as proposed: the token by id, and the rules (the what-if). Its children
    /// (exchanged from it) are held by them too.
    pub rules_of: Option<(&'a str, &'a Scope)>,
}

async fn blocking<T: Send + 'static>(a: &Arc<Access>, f: impl FnOnce(&Access) -> Result<T> + Send + 'static) -> Result<T> {
    let a = a.clone();
    tokio::task::spawn_blocking(move || f(&a)).await.map_err(|e| Error::Internal(e.to_string()))?
}

impl Access {
    /// Decide `req` for `subject` as the gate would at `at` (Unix ms): its end, its temporary rules
    /// and the rules' time windows for then; everything else as now. Read-only.
    pub async fn decide_as_gate(self: &Arc<Self>, subject: Subject, req: GateRequest<'_>, at: i64) -> Result<Decision> {
        Ok(self.decide_and_hold(subject, req, at).await?.0)
    }

    /// [`Access::decide_as_gate`], and who it was decided for (`None`: nobody whose rules decided).
    pub(crate) async fn decide_and_hold(self: &Arc<Self>, subject: Subject, req: GateRequest<'_>, at: i64) -> Result<(Decision, Option<Held>)> {
        let policy = self.policy_now()?;
        let with = With { policy: &policy, quotas: true, unusual: true, rules_of: None };
        let held = match self.held(subject, at, &with).await? {
            Ok(h) => h,
            Err(d) => return Ok((d, None)),
        };
        Ok((self.decide_held(&held, req, at, &with).await?, Some(held)))
    }

    /// The rules the gate would give a product on a request to `path` for its own questions, for
    /// who it was decided for: theirs, and the session a person's token is held within. An admin's
    /// session has none.
    pub(crate) async fn rules_of(self: &Arc<Self>, held: &Held, method: &str, path: &str, at: i64) -> Result<Option<Rules>> {
        let path = path.split_once('?').map_or(path, |(p, _)| p);
        let Some(found) = catalog::by_path(method, path) else { return Ok(None) };
        let row = found.row;
        let policy = self.policy_now()?;
        let (scope, named) = self.scope_on(held, row, at, &policy).await?;
        if named.is_none() {
            return Ok(None);
        }
        let within = match &held.user {
            Some(user) if held.person && held.session.is_none() => Some(Arc::new(self.within_session(&named, user.clone(), row.product, at).await?)),
            _ => None,
        };
        Ok(Some(Rules { scope: Arc::new(scope.at(at)), within }))
    }

    /// The rules that decide for `held` on `row` at `at`, and whose they are. For a person's
    /// session: its standing rules, its elevations unless the route is decided by standing rules
    /// alone (D16), and what they own of the product.
    async fn scope_on(self: &Arc<Self>, held: &Held, row: &'static Row, at: i64, policy: &crate::Policy) -> Result<(Scope, Named)> {
        let Some(s) = &held.session else { return Ok((held.scope.clone(), held.named.clone())) };
        let temporary = if row.standing { Vec::new() } else { s.elevations.clone() };
        let mut g = crate::store::Grant { id: s.grant.id.to_string(), name: s.grant.name.to_string(), kind: "session", rules: (*s.standing).clone(), user: held.user.clone(), temporary, ..Default::default() };
        if self.has_own(row.product)
            && let Some(u) = held.user.clone()
            && let Some(own) = blocking(self, move |a| Ok(a.own_rule(row.product, &u))).await?
        {
            g.rules.0.push(own);
        }
        let (scope, temps) = g.effective(at, |r| policy.asks_again(r));
        Ok((scope, Some((g, temps))))
    }

    /// A stored grant by id as the gate would hand it to a product on a request now: its standing,
    /// lineage and temporary rules as [`Access::decide_as_gate`] holds them (a person's token with
    /// its person: `(grant, Some(user), admin)`). `None`: it works for nothing now. For a product
    /// that keeps a short-lived handle of its own on a grant (roll packages' registry tokens) and
    /// re-asks on every use; never cached. `read_only`: narrowed to reading, as a read-only
    /// secret's grant is ([`Access::grant_of_secret`]).
    pub async fn grant_now(self: &Arc<Self>, id: &str, read_only: bool) -> Result<Option<(roll_auth::Grant, Option<String>, bool)>> {
        let policy = self.policy_now()?;
        let with = With { policy: &policy, quotas: false, unusual: false, rules_of: None };
        let mut held = match self.held(Subject::Grant(id.to_string()), code_sql::now_ms(), &with).await? {
            Ok(h) => h,
            Err(_) => return Ok(None),
        };
        if read_only {
            held.scope.0.iter_mut().for_each(|r| r.actions.retain(|a, e| *a == Action::Read && *e == roll_auth::scope::Effect::Allow));
            held.scope.0.retain(|r| !r.actions.is_empty());
            held.ask_otherwise = false;
        }
        let Some((g, _)) = &held.named else { return Ok(None) };
        let grant = roll_auth::Grant {
            id: g.id.as_str().into(),
            name: g.name.as_str().into(),
            kind: g.kind(),
            scope: Arc::new(held.scope.clone()),
            user: held.user.as_deref().map(Into::into),
            ask_otherwise: held.ask_otherwise,
            consented: g.consented,
        };
        Ok(Some((grant, held.user.clone(), held.admin)))
    }

    /// A roll token's secret presented where the gate doesn't read one (a registry client's Basic
    /// password, roll packages' `docker login`): its grant's id and whether the secret is
    /// read-only, when the gate would honour it on a request now. Never a refresh token, a
    /// secret bound to a DPoP key or to roll's MCP server, or one whose checksum is wrong (no
    /// lookup). The grant itself is then [`Access::grant_now`].
    pub async fn grant_of_secret(self: &Arc<Self>, secret: &str) -> Result<Option<(String, bool)>> {
        if !roll_auth::is_grant_token(secret) || secret.starts_with(crate::store::REFRESH_PREFIX) || !crate::checksum_ok(secret) {
            return Ok(None);
        }
        let s = secret.to_string();
        let Some(g) = blocking(self, move |a| a.store.by_secret(&s)).await? else { return Ok(None) };
        if g.dpop_jkt.is_some() || g.mcp_only || self.standing(&g, code_sql::now_ms())? != crate::Standing::Honoured {
            return Ok(None);
        }
        Ok(Some((g.id.clone(), g.read_only)))
    }

    /// [`Access::decide_as_gate`] for a subject resolved already.
    pub(crate) async fn decide_held(self: &Arc<Self>, held: &Held, req: GateRequest<'_>, at: i64, with: &With<'_>) -> Result<Decision> {
        let loc = match self.locate(&req, held.person).await? {
            Ok(l) => l,
            Err(d) => return Ok(d),
        };
        // What only a person does themselves, whatever a token's rules allow.
        let no = |code, why| Ok(Decision { code: Some(code), route: Some(format!("{} {}", loc.row.method, loc.row.route)), ..Decision::deny(why) });
        if let Some(only) = loc.row.session_only.filter(|_| held.token || req.agent) {
            return no("needs_session", format!("{} needs a person's signed-in session", only.what));
        }
        if let Some(why) = loc.row.refuses_without_person.filter(|_| held.token && held.user.is_none()) {
            return no(roll_auth::person_only::CODE, why.to_string());
        }
        let d = self.judge(held, &loc, req.agent, at, with).await?;
        // As the gate: what couldn't be read about it is no reason to refuse, or to ask.
        if d.outcome != Outcome::Allow && crate::evaluate::unread(&loc.target) {
            return Err(Error::Code(503, "unavailable", crate::evaluate::UNREAD.into()));
        }
        Ok(d)
    }

    /// Who `subject` is, as the gate finds it; or the answer when that alone decides.
    pub(crate) async fn held(self: &Arc<Self>, subject: Subject, now: i64, with: &With<'_>) -> Result<std::result::Result<Held, Decision>> {
        let policy = with.policy;
        let past_end = matches!(subject, Subject::PastEnd(_));
        let token = !matches!(subject, Subject::Operator { .. } | Subject::Session(_));
        let (scope, ask_otherwise, user, named, session) = match subject {
            Subject::Operator { admin: false } => return Ok(Err(Decision::said(Outcome::Allow, "the operator may do everything"))),
            // An admin signed in acts as the operator, held by the guardrails all the same:
            // decided as every rule allowed, then the guardrails.
            Subject::Operator { admin: true } => {
                if policy.never.is_empty() || policy.exempt_admins {
                    return Ok(Err(Decision::said(Outcome::Allow, "the operator may do everything")));
                }
                (Scope(vec![every_rule()]), false, None, None, None)
            }
            Subject::Rules { rules, ask_otherwise, user } => {
                crate::store::check_rules(&rules)?;
                let named = crate::store::Grant { rules: rules.clone(), kind: "token", ..Default::default() };
                (rules, ask_otherwise, user, Some((named, Vec::new())), None)
            }
            Subject::Grant(id) | Subject::PastEnd(id) => {
                let over = with.rules_of.map(|(t, r)| (t.to_string(), r.clone()));
                let found = blocking(self, move |a| {
                    let mut g = a.store.get(&id)?;
                    if let Some((t, r)) = &over
                        && *t == g.id
                    {
                        g.rules = r.clone();
                    }
                    // Those it was exchanged from end with it or later: asked about just before
                    // it did, and revoked or suspended since they still count as that.
                    let at = g.expires_at.filter(|_| past_end).map_or(now, |end| now.min(end - 1));
                    let lineage = a.store.lineage_holds_with(&g, at, over.as_ref().map(|(t, r)| (t.as_str(), r)))?;
                    if past_end {
                        g.expires_at = None;
                    }
                    Ok((g, lineage))
                })
                .await?;
                let (g, lineage) = found;
                // As the gate takes it: honoured, or not at all.
                match self.standing(&g, now)? {
                    crate::Standing::Honoured => {}
                    crate::Standing::ClientChanged => return Ok(Err(Decision::said(Outcome::Ask, "the connection is held for its person: its client changed since they consented"))),
                    _ => return Ok(Err(Decision::deny("the token isn't honoured now (revoked, expired, not started, waiting for an admin, idle, a decoy, or its client isn't allowed)"))),
                }
                if !lineage {
                    return Ok(Err(Decision::deny("the token it was exchanged from no longer covers its rules (or is gone): it works for nothing")));
                }
                let (scope, temps) = g.effective(now, |r| policy.asks_again(r));
                (scope, g.ask_otherwise, g.user.clone(), Some((g, temps)), None)
            }
            Subject::Session(user) => {
                let Some(people) = self.people.get() else { return Ok(Err(Decision::deny("roll has no accounts here: nobody signs in"))) };
                match people.person(&user).await {
                    Ok(Some(p)) if p.admin => return Box::pin(self.held(Subject::Operator { admin: true }, now, with)).await,
                    Ok(Some(_)) => {}
                    Ok(None) => return Ok(Err(Decision::deny("the person can't sign in"))),
                    Err(e) => return Err(Error::Internal(format!("looking up the person: {e}"))),
                }
                let u = user.clone();
                let s = blocking(self, move |a| a.session_at(&u, None, now)).await?;
                (Scope::default(), false, Some(user), None, Some(s))
            }
        };
        let session_person = session.is_some();
        let held = Held { scope, ask_otherwise, user, named, person: session_person, admin: false, token, session };
        if session_person {
            return Ok(Ok(held));
        }
        self.person_of(held).await
    }

    /// `held` with its person, as the gate decides a person's token: as a person's grant (a canvas
    /// counts only where it trusts) unless they're an admin, whose token is the operator's,
    /// narrowed. A token whose person can't sign in is dead at the gate: so it is here.
    pub(crate) async fn person_of(&self, mut held: Held) -> Result<std::result::Result<Held, Decision>> {
        let dead = || Ok(Err(Decision::deny("the token's person can't sign in: it works for nothing")));
        let Some(u) = held.user.clone() else { return Ok(Ok(held)) };
        let Some(people) = self.people.get() else { return dead() };
        match people.person(&u).await {
            Ok(Some(p)) => {
                held.admin = p.admin;
                held.person = !p.admin;
                Ok(Ok(held))
            }
            Ok(None) => dead(),
            Err(e) => Err(Error::Internal(format!("looking up the token's person: {e}"))),
        }
    }

    /// The request's row, target and action, as the gate finds them; or the answer when the
    /// request is refused before any rule (no row, a body it doesn't read, a bad folder).
    pub(crate) async fn locate<'a>(self: &Arc<Self>, req: &GateRequest<'a>, person: bool) -> Result<std::result::Result<Located<'a>, Decision>> {
        let method = req.method.to_ascii_uppercase();
        let uri: axum::http::Uri = req.path.parse().map_err(|_| Error::BadRequest("path isn't a request path".into()))?;
        let Some(found) = catalog::by_path(&method, uri.path()) else {
            return Ok(Err(Decision::deny("no grant can call this route: it's the operator's")));
        };
        let row = found.row;
        let mut params = found.params.unwrap_or_default();
        row.read_headers(req.headers, &mut params);
        if let Err(why) = row.check_body(req.body.filter(|_| row.reads_body())) {
            return Ok(Err(Decision::deny(why)));
        }
        let about = if crate::evaluate::lends_bucket(row, &params, req.body) { "storage" } else { row.product };
        if let Err(why) = self.learn_default_account(about).await {
            return Ok(Err(Decision::deny(why)));
        }
        // A folder or a storage account the gate refuses before deciding is refused here too.
        if let Some(why) = crate::evaluate::bad_folder(row, uri.query()) {
            return Ok(Err(Decision::deny(why)));
        }
        let account = match crate::evaluate::storage_account(self, row, uri.query(), req.headers) {
            Ok(account) => account,
            Err(why) => return Ok(Err(Decision::deny(why))),
        };
        // Decided as the gate decides: the request's headers (a create's `X-Roll-Project`), the
        // project a create's body names, the copy a body asks for.
        let (q, h, path) = (uri.query().map(str::to_string), req.headers.clone(), uri.path().to_string());
        let (params2, body_env) = (params.clone(), row.env_in_body(req.body));
        let mut target = blocking(self, move |a| Ok(crate::evaluate::target(a, row, &path, &params2, q.as_deref(), &h, body_env, person))).await?;
        crate::evaluate::project_from_body(row, &mut target, req.body).map_err(Error::BadRequest)?;
        if let Err(why) = crate::evaluate::folder_from_body(row, &mut target, req.body) {
            return Ok(Err(Decision::deny(why)));
        }
        let mut action = match (row.act, req.raw) {
            (catalog::Act::Raw(f), Some(b)) => f(b),
            _ => row.action_with(&method, &params, req.body, req.headers),
        };
        // A body read as it came (a bulk's lines) that isn't here does all it could.
        let sent = req.body.filter(|_| req.raw.is_none() && !matches!(row.act, catalog::Act::Raw(_))).map(Value::to_string);
        let raised = crate::evaluate::raised(self, row, &method, &params, (req.body, req.raw.or(sent.as_deref().map(str::as_bytes))), req.headers).await;
        // A call of an upstream's pinned tool, as the gate decides it: at the pin's action, about the
        // value of its resource argument when it has one. One that isn't pinned stays the strongest.
        if let catalog::Act::Pinned(tool_param) = row.act
            && let Target::One(r) = &mut target
        {
            let tool = params.iter().find(|(k, _)| k == tool_param).map(|(_, v)| v.clone()).unwrap_or_default();
            let (upstream, t) = (r.id.clone().unwrap_or_default(), tool.clone());
            if let Some(pin) = blocking(self, move |a| a.pinned_tool(&upstream, &t)).await? {
                action = pin.action();
                let arguments = req.body.map_or(&Value::Null, |b| &b["arguments"]);
                match pin.resource_value(arguments) {
                    Ok(Some(value)) => r.index = Some(roll_auth::scope::valued_part(&tool, &value)),
                    Ok(None) => {}
                    Err(why) => return Ok(Err(Decision::deny(why))),
                }
                // Which of its constraint sets the arguments meet, as the gate hands it on.
                r.args = roll_auth::scope::Args::Checked(Arc::new(pin.met(arguments)));
            }
        }
        Ok(Ok(Located { row, method, params, query: uri.query().map(str::to_string), account, body: req.body, target, action, raised, whole: true }))
    }

    /// The decision itself, the request located: the rules, the guardrails, a person's session,
    /// `agents_ask`, a quota, "ask for anything else", in the gate's order.
    pub(crate) async fn judge(self: &Arc<Self>, held: &Held, loc: &Located<'_>, agent: bool, at: i64, with: &With<'_>) -> Result<Decision> {
        let (row, policy) = (loc.row, with.policy);
        let session = held.session.is_some();
        if (session || held.person) && !held.admin && self.tried_out(row.product) {
            return Ok(Decision::deny(format!("roll {} is off on this node (ROLL_PRODUCTS)", row.product)));
        }
        let (base, named) = self.scope_on(held, row, at, policy).await?;
        // Every rule's window decided for the time asked about.
        let scope = base.at(at);
        let target = &loc.target;
        let mut action = loc.action;
        let asked = action;
        let more: Vec<Action> = if loc.whole { loc.raised.into_iter().chain(row.needs_too.map(|f| f(loc.body.unwrap_or(&Value::Null))).unwrap_or_default()).collect() } else { Vec::new() };
        // The guardrails, as the gate holds the request: an admin's token passes them only when the
        // policy exempts admins; an agent's call meets the entries for agents too.
        let agent = agent && !session;
        let guard = crate::guardrails::Guard::new(policy, agent, policy.exempt_admins && held.admin);
        guard.check(target, action);
        for m in more.iter().filter(|m| catalog::held_before(row, **m)) {
            guard.check(target, *m);
        }
        // A person's session on a product people aren't members of: the gate lets it through, and
        // the product decides what the person may do themselves (`Resolvers::person_reach`). Their
        // session holds no rule there; a product that says nothing here stays refused.
        let reach = match (session, held.user.clone(), self.resolvers.person_reach.get(row.product).cloned(), target) {
            (true, Some(user), Some(f), Target::One(r)) if !roll_auth::roles::MEMBER_PRODUCTS.contains(&row.product) && r.id.is_some() => {
                let people = self.people.get().cloned();
                let Some(p) = (match people {
                    Some(people) => people.person(&user).await.map_err(Error::Internal)?,
                    None => None,
                }) else {
                    return Ok(Decision::deny("the person can't sign in"));
                };
                let (id, needs) = (r.id.clone().unwrap_or_default(), std::iter::once(action).chain(more.iter().copied()).collect::<Vec<_>>());
                Some(blocking(self, move |_| Ok(needs.into_iter().find(|n| !f(&p, &id, *n)))).await?)
            }
            _ => None,
        };
        // `rule`: the one that decided (its index in `scope`).
        let (mut outcome, mut rule) = match reach {
            Some(None) => (Outcome::Allow, None),
            Some(Some(_)) => (Outcome::Deny, None),
            None if matches!(row.target, Tgt::AnyGrant) => (Outcome::Allow, None),
            None => scope.decide(target, action),
        };
        if let Some(Some(refused)) = reach {
            action = refused;
        }
        // What else its body needs, as the gate asks it: the weakest decides.
        for m in more.iter().filter(|_| reach.is_none()) {
            let (o, r) = scope.decide(target, *m);
            if crate::evaluate::rank(o) < crate::evaluate::rank(outcome) {
                (outcome, action, rule) = (o, *m, r);
            }
        }
        let mut about: (&str, Option<String>) = (row.product, None);
        // A copy from another environment decided: it's about that one alone.
        let mut copies = false;
        if loc.whole {
            if outcome != Outcome::Deny {
                crate::takes_out::check(self, &guard, row, &loc.method, &loc.params, loc.body).await;
                // An answer that only goes without its credential is allowed all the same.
                let _ = crate::opens::check(self, &guard, row, loc.account.as_deref(), loc.body, held.person).await;
            }
            if let Some(c) = crate::evaluate::copy_outcome(self, row, &loc.params, target, (loc.body, loc.query.as_deref()), &scope, Some(&guard)).await
                && crate::evaluate::rank(c.outcome) < crate::evaluate::rank(outcome)
            {
                (outcome, action, rule) = (c.outcome, Action::Reveal, c.rule);
                copies = true;
            }
            let session_of = held.user.as_deref().filter(|_| session);
            // A bot's turn's grant: what it lends of roll code is the product's answer for the bot,
            // as on the request's first decision (an approved repo-backed service decided again).
            let turn = held.named.as_ref().and_then(|(g, _)| g.created_by.strip_prefix(crate::turns::CREATED_BY).filter(|_| crate::turns::is_turn(&g.created_by)).map(|b| (b.to_string(), g.id.clone())));
            if let Some(l) = crate::evaluate::lend_outcome(self, row, &loc.params, loc.body, target, &scope, held.person, session_of, Some(&guard), turn.as_ref().map(|(b, g)| (b.as_str(), g.as_str()))).await
                && (crate::evaluate::rank(l.outcome) < crate::evaluate::rank(outcome) || (!l.grants.is_empty() && l.outcome == outcome))
            {
                (outcome, action, rule) = (l.outcome, l.action, l.rule);
                about = (l.product, Some(l.every));
            }
        }
        let route = format!("{} {}", row.method, row.route);
        // A person's token on a member product reaches only what their session does too (their
        // memberships now, and what they own), creates and what a request hands over from others
        // or copies from another environment included: the gate refuses the rest before any rule can
        // ask, so it's a no here.
        if held.person
            && !session
            && let Some(u) = held.user.clone()
            && roll_auth::roles::MEMBER_PRODUCTS.contains(&row.product)
        {
            let within = self.within_session(&named, u, row.product, at).await?;
            let own_create = matches!(target, Target::Create { project: None, .. }) && catalog::PERSON_OWN_UNPLACED.iter().any(|(m, r)| *m == loc.method && *r == row.route);
            let reaches = matches!(row.target, Tgt::AnyGrant | Tgt::List { .. } | Tgt::Product) || own_create || within.outcome(target, asked) == Outcome::Allow;
            let lends = !loc.whole || crate::evaluate::lend_outcome(self, row, &loc.params, loc.body, target, &within, true, held.user.as_deref(), None, None).await.is_none_or(|l| l.outcome == Outcome::Allow);
            let copies = !loc.whole || crate::evaluate::copy_outcome(self, row, &loc.params, target, (loc.body, loc.query.as_deref()), &within, None).await.is_none_or(|c| c.outcome == Outcome::Allow);
            if !reaches || !lends || !copies {
                return Ok(Decision {
                    product: Some(row.product.to_string()),
                    action: Some(asked),
                    route: Some(route),
                    ..Decision::deny("the token's person can't do this themselves: a person's token reaches only what their projects and their own resources let them do")
                });
            }
        }
        let decided_by = |rule: Option<usize>, scope: &Scope| rule.and_then(|i| named.as_ref().and_then(|(g, temps)| g.decided(scope, temps, i)));
        let mut decided = if outcome == Outcome::Deny { None } else { decided_by(rule, &scope) };
        // The constraint sets the call's arguments missed that kept a stronger rule from deciding.
        let unmet = crate::decided::unmet(&scope, target, action, outcome);
        if guard.unsure() && outcome != Outcome::Deny {
            return Err(Error::Code(503, "unavailable", crate::guardrails::UNSURE.into()));
        }
        if let Some((index, n)) = guard.hit() {
            let outside = crate::guardrails::outside(n, target).filter(|_| guard.why_moved().is_none());
            let missed = outside.as_ref().map(|u| format!(": {}", u.words())).unwrap_or_default();
            let more = n.holds_more().map(|m| format!(". {m}")).unwrap_or_default();
            let mut guardrail = json!({ "index": index, "text": n.text(), "entry": n });
            if let Some(u) = &outside {
                guardrail["unmet"] = json!(u);
            }
            return Ok(Decision {
                code: Some("policy_never"),
                guardrail: Some(guardrail),
                product: Some(about.0.to_string()),
                action: Some(action),
                route: Some(route),
                rule: Some(crate::guardrails::decided(index, n, decided, outside)),
                ..Decision::deny(format!("roll's policy refuses this for everyone (guardrail never[{index}], {}){missed}{more}", n.text()))
            });
        }
        // Daily quotas, as the gate counts them for the day `at` is in (nothing is counted here): a
        // rule whose quota is used up asks, and the token's other rules decide again.
        let mut why: Option<String> = None;
        let mut quota: Option<Value> = None;
        if with.quotas && !session && outcome == Outcome::Allow && !matches!(row.target, Tgt::AnyGrant) {
            let needs: Vec<Action> = std::iter::once(asked).chain(more.iter().copied()).collect();
            if needs.iter().any(|x| scope.decide(target, *x).1.is_some_and(|i| scope.0[i].quota_for(*x).is_some())) {
                let g = named.as_ref().map(|(g, _)| g.clone()).unwrap_or_default();
                let (s, t, n) = (scope.clone(), target.clone(), needs.clone());
                let settled = blocking(self, move |a| a.store.charge(&g, &s, &t, &n, at, false)).await?;
                match settled.over {
                    Some(over) => {
                        outcome = Outcome::Ask;
                        action = over.action;
                        decided = over.decided(named.as_ref().map_or(&[][..], |(_, t)| t.as_slice()));
                        why = Some(format!("would ask: {}", over.words()));
                        quota = Some(over.json(at));
                    }
                    None => {
                        let (_, r) = settled.scope.decide(target, action);
                        decided = decided_by(r, &settled.scope);
                    }
                }
            }
        }
        if outcome == Outcome::Deny && held.ask_otherwise && catalog::placement(row, &loc.params).is_none() {
            outcome = Outcome::Ask;
            decided = Some(Decided::AskOtherwise);
        }
        // A session never asks (its roles only allow); a list it can't see whole is filtered to what
        // it can; anything else it can't do is refused.
        if session {
            if outcome == Outcome::Ask {
                outcome = Outcome::Deny;
            }
            if outcome == Outcome::Deny && matches!(row.target, Tgt::List { .. }) {
                outcome = Outcome::Allow;
            } else if outcome == Outcome::Deny {
                return Ok(Decision { product: Some(about.0.to_string()), action: Some(action), route: Some(route), ..Decision::deny(format!("the person's roles can't {action} {}", about.0)) });
            }
        }
        // A list that never asks (the MCP registry): where the rules would, it answers only the
        // items they allow outright; past a quota it's refused.
        if row.never_asks && outcome == Outcome::Ask {
            if quota.is_some() {
                outcome = Outcome::Deny;
                why = why.map(|w| format!("{w}, but this list never asks: refused"));
            } else {
                outcome = Outcome::Allow;
                why = Some("this list never asks: it answers only the items the rules allow outright".into());
            }
        }
        // An agent asks a person first for what the policy says agents always ask about, whatever
        // its token allows (a list that never asks is refused instead).
        if outcome == Outcome::Allow && agent {
            let env = match target {
                Target::One(r) => r.environment.clone(),
                _ => None,
            };
            let others = more.iter().copied().filter(|_| about.1.is_none());
            if let Some(a) = std::iter::once(action).chain(others).find(|a| policy.agent_asks(about.0, *a, env.as_deref(), Some(at))) {
                action = a;
                outcome = if row.never_asks { Outcome::Deny } else { Outcome::Ask };
                why = Some(if row.never_asks { "roll's policy asks a person first when an agent does this (agents_ask), and this list never asks: refused" } else { "roll's policy asks a person first when an agent does this (agents_ask)" }.into());
            }
        }
        // Unusual for the token (crate::unusual), as the gate reads its month now: named whatever
        // the policy, and asked about under `unusual: ask` unless a person let it through today.
        let mut unusual = None;
        if with.unusual
            && outcome == Outcome::Allow
            && !session
            && !matches!(row.target, Tgt::AnyGrant)
            && let Some((g, _)) = named.as_ref().filter(|(g, _)| !g.id.is_empty())
        {
            let tool = crate::unusual::tool_of(row.route, crate::evaluate::describe(target).as_deref());
            let (id, product) = (g.id.clone(), row.product);
            let open = blocking(self, move |a| {
                let found = a.store.pattern(&id, at)?.judge(product, asked, tool.as_deref(), at);
                let keys: Vec<String> = found.iter().map(crate::unusual::Finding::pass).collect();
                let (passed, _) = a.store.unusual_passes(&id, &keys)?;
                Ok(found.into_iter().filter(|f| !passed.contains(&f.pass())).collect::<Vec<_>>())
            })
            .await?;
            if !open.is_empty() {
                unusual = Some(json!(open));
                if policy.unusual == crate::unusual::Unusual::Ask && !g.read_only && !row.never_asks {
                    outcome = Outcome::Ask;
                    why = Some(format!("would ask: {}", crate::unusual::why(&open)));
                }
            }
        }
        // Asked at the action an approval rule is about, as the gate asks it.
        if outcome == Outcome::Ask && about.1.is_none() && !copies {
            let env = match target {
                Target::One(r) => r.environment.as_deref(),
                _ => None,
            };
            if let Some(a) = std::iter::once(asked).chain(more.iter().copied()).filter(|a| policy.gated(about.0, a.as_str(), env)).max() {
                action = a;
            }
        }
        // What a path resolves to (an endpoint's project, a replica's database) only for what the
        // token reaches. A link that decided is reported as itself: the linked resource's product
        // and id.
        let resource = if outcome == Outcome::Deny { None } else { about.1.or_else(|| crate::evaluate::describe(target)) };
        let also = if outcome == Outcome::Deny { Vec::new() } else { self.writes_too(row, target, &scope, held, &named, at).await? };
        if !unmet.is_empty() && outcome != Outcome::Allow && why.is_none() {
            why = Some(format!("within the token's rules but for the call's arguments: {}", unmet.iter().map(roll_auth::scope::Unmet::words).collect::<Vec<_>>().join("; ")));
        }
        Ok(Decision {
            outcome,
            why,
            code: None,
            product: Some(about.0.to_string()),
            action: Some(action),
            resource,
            route: Some(route),
            // The rule that allowed or asked: none for a denial. A call whose arguments missed a
            // rule's constraint set names the set and the constraint (`kind: "unmet"`), never the
            // values.
            rule: crate::decided::with_unmet(decided, &unmet),
            guardrail: None,
            quota,
            unusual,
            also,
            full: true,
        })
    }

    /// The rules a person's token is held within, for `product`: their session's (with their
    /// elevations only for `roll login`'s connection, D19) and what they own of it.
    async fn within_session(self: &Arc<Self>, named: &Named, user: String, product: &'static str, at: i64) -> Result<Scope> {
        let reach = named.as_ref().is_some_and(|(g, _)| crate::elevation::reaches(g));
        blocking(self, move |a| {
            let s = a.session_at(&user, None, at)?;
            let mut scope = (*if reach { s.grant } else { s.standing_grant() }.scope).clone();
            scope.0.extend(a.own_rule(product, &user));
            Ok(scope)
        })
        .await
    }

    /// [`catalog::Row::writes_too`] decided as the product decides it inside the request: the
    /// rules (and a person's token held within their session, as roll secrets holds it) must allow
    /// it outright.
    async fn writes_too(self: &Arc<Self>, row: &Row, target: &Target, scope: &Scope, held: &Held, named: &Named, at: i64) -> Result<Vec<Also>> {
        let Some(catalog::WritesToo::ServiceFolder) = row.writes_too else { return Ok(Vec::new()) };
        // A service in no project has no folder: roll apps keeps its variables, writing nothing.
        let Target::One(svc) = target else { return Ok(Vec::new()) };
        let (Some(service), Some(project)) = (svc.id.clone(), svc.project.clone()) else { return Ok(Vec::new()) };
        // apps_control::model::service_folder.
        let path = format!("/services/{service}");
        let (env, person, p2) = (svc.environment.clone(), held.person, path.clone());
        let res = blocking(self, move |a| {
            let mut r = a.resource_as(person, "secrets", "project", &project);
            let id = r.id.clone().unwrap_or(project);
            if let Some(e) = &env {
                r.protected = a.resolvers.protected("secrets", &id, e);
                r.environment = Some(a.resolvers.environment("secrets", &id, e));
            }
            r.path = Some(p2);
            Ok(r)
        })
        .await?;
        let named_as = match &res.environment {
            Some(e) => format!("{}:{e}:{path}", res.id.clone().unwrap_or_default()),
            None => format!("{}:{path}", res.id.clone().unwrap_or_default()),
        };
        let t = Target::One(res);
        let rules = scope.outcome(&t, Action::Write);
        let within = match (&held.user, held.person && held.session.is_none()) {
            (Some(u), true) => self.within_session(named, u.clone(), "secrets", at).await?.outcome(&t, Action::Write),
            _ => Outcome::Allow,
        };
        let otherwise = "roll apps keeps the variables, untouched, and the deploy goes on";
        let (outcome, why) = match (rules, within) {
            (Outcome::Allow, Outcome::Allow) => (Outcome::Allow, None),
            (Outcome::Allow, _) => (Outcome::Deny, Some(format!("the token's person can't write it themselves: {otherwise}"))),
            (Outcome::Ask, _) => (Outcome::Deny, Some(format!("the rules ask for it, and nothing holds a deploy for a write roll secrets decides inside it: refused there, so {otherwise}"))),
            _ => (Outcome::Deny, Some(format!("the rules don't allow it: {otherwise}"))),
        };
        Ok(vec![Also { product: "secrets", action: Action::Write, resource: named_as, outcome, why }])
    }
}

/// Every action on everything: an admin's grant, held by the guardrails.
pub(crate) fn every_rule() -> roll_auth::scope::Rule {
    roll_auth::scope::Rule {
        product: "*".into(),
        resources: roll_auth::scope::Resources::All,
        environments: None,
        paths: None,
        unprotected: false,
        keys: None,
        hours: None,
        quota: None,
        within: None,
        actions: Action::ALL.iter().map(|x| (*x, roll_auth::scope::Effect::Allow)).collect(),
    }
}

/// The environment a row's target takes from the path or body (lost in an audit row), or is
/// fixed (kept).
pub(crate) fn env_unknown(row: &Row) -> bool {
    matches!(row.env, EnvFrom::Param(_) | EnvFrom::Body(_))
}
