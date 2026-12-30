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
use roll_auth::scope::{Action, Effect, Home, Outcome, Resource, Resources, Rule, Scope, Target};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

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

/// `target` as something in the project it's at home in, which only an entry counts: what a
/// canvas doesn't show there is no token's for it (docs/permissions.md, "Guardrails").
fn at_home(target: &Target) -> Option<Target> {
    let Target::One(r) = target else { return None };
    let Home::In(home) = &r.home else { return None };
    Some(Target::One(Resource { also_in: r.also_in.iter().chain([home]).cloned().collect(), ..r.clone() }))
}

/// The policy's `never` as one request meets it: the entries that bind it (an agent's, every
/// one; anyone else's, all but `agents_only`), the first that refused anything asked of it, and
/// whether one couldn't be judged ([`Guard::unsure`]).
#[derive(Clone, Default)]
pub struct Guard {
    entries: Arc<Vec<(usize, Never, Rule)>>,
    /// The entry, and what it was asked about.
    hit: Arc<OnceLock<(usize, Option<String>)>>,
    unsure: Arc<std::sync::atomic::AtomicBool>,
    /// The repos the entries name (crate::follow).
    repos: Arc<crate::follow::Named>,
    /// The names the entries have for repos nobody has looked up.
    unknown: Arc<Vec<String>>,
    /// What the policy has agents ask a person about first (`agents_ask`), for an agent's request.
    asks: Arc<Vec<crate::AskRule>>,
    /// Every entry, those that don't bind the request too: moving something out of one loosens it
    /// whoever it's for.
    all: Arc<Vec<Never>>,
    /// The entries that name projects or single resources, as [`crate::takes_out`] holds a move by
    /// them.
    fixed: roll_auth::Fixed,
    /// What a move would have taken out of the entry that was hit, in words.
    moved: Arc<OnceLock<String>>,
}

impl Guard {
    /// The guard for a request: `agent`, made through roll's MCP server; `exempt`, the caller
    /// passes every guardrail (the operator's token, or an admin under `exempt_admins`).
    pub fn new(policy: &crate::Policy, agent: bool, exempt: bool) -> Guard {
        let entries = if exempt { Vec::new() } else { policy.never.iter().enumerate().filter(|(_, n)| agent || !n.agents_only).map(|(i, n)| (i, n.clone(), n.rule())).collect() };
        let asks = if agent { policy.agents_ask.clone() } else { Vec::new() };
        let named = policy.never.iter().enumerate().filter(|(_, n)| n.resources != Resources::All);
        // Whatever its actions, environments, folders and keys: they're all gone with the thing.
        let fixed = named.map(|(index, n)| roll_auth::FixedBy { index, rule: Rule { environments: None, paths: None, keys: None, ..n.rule() }, text: n.text() }).collect();
        Guard { entries: Arc::new(entries), asks: Arc::new(asks), all: Arc::new(policy.never.clone()), fixed: roll_auth::Fixed::new(fixed), repos: policy.repos.clone(), unknown: policy.repos_unread.clone().unwrap_or_default(), ..Default::default() }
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

    /// What this request may not take anywhere else, for the product that moves it.
    pub fn fixed(&self) -> &roll_auth::Fixed {
        &self.fixed
    }

    /// The request takes something out of the entry `index`, or opens what it keeps among more than
    /// it names: refused as `why` says.
    pub(crate) fn moved(&self, index: usize, why: String) {
        if self.hit.set((index, None)).is_ok() {
            let _ = self.moved.set(why);
        }
    }

    /// Something asked of it couldn't be read ([`Guard::unsure`]).
    pub(crate) fn cant_tell(&self) {
        self.unsure.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The refusal of what was [`Guard::hit`], in words when it has its own ([`Guard::moved`]).
    pub(crate) fn why_moved(&self) -> Option<&str> {
        self.moved.get().map(String::as_str)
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
        self.first(target, action).or_else(|| self.first(&self.as_named(target)?, action)).or_else(|| self.first(&at_home(target)?, action))
    }

    /// A repo under the name the entries have for it, when it was renamed since the policy was read.
    fn as_named(&self, target: &Target) -> Option<Target> {
        let Target::One(r) = target else { return None };
        let name = self.repos.ids.get(r.own.as_ref()?)?;
        (r.id.as_ref() != Some(name)).then(|| Target::One(Resource { id: Some(name.clone()), ..r.clone() }))
    }

    /// The first entry about `action` on `target`, by its index.
    fn first(&self, target: &Target, action: Action) -> Option<usize> {
        self.entries.iter().find(|(_, n, r)| r.actions.contains_key(&action) && untold::held(r, target.product()).matches(target) && n.args_match(target)).map(|(i, _, _)| *i)
    }

    /// The entry that would refuse `action` on some of `product`'s resources, there or made later, for
    /// a request that takes in every one of them: one that names a project, or a resource `theirs`
    /// says is among them. One about the whole product refuses it as [`Target::Product`].
    pub(crate) fn refuses_any(&self, product: &str, action: Action, theirs: impl Fn(&str) -> bool) -> Option<(usize, &Never)> {
        let one = |r: Resource| self.refuses(&Target::One(Resource { product: product.into(), ..r }), action);
        let mut named = self.entries.iter().filter_map(|(_, _, rule)| if let Resources::Some(named) = &rule.resources { Some(named) } else { None }).flatten();
        let index = named.find_map(|s| match s {
            roll_auth::scope::Selector::Project { project } => one(Resource { project: Some(project.clone()), ..Default::default() }),
            roll_auth::scope::Selector::Id { id, .. } if theirs(id) => one(Resource { id: Some(id.clone()), ..Default::default() }),
            roll_auth::scope::Selector::Id { .. } => None,
        })?;
        self.entry(index)
    }

    /// The entry `index`, with it.
    pub(crate) fn entry(&self, index: usize) -> Option<(usize, &Never)> {
        self.all.get(index).map(|n| (index, n))
    }

    /// [`Guard::refuses`], remembered: the request it's for is refused naming the first entry
    /// that did ([`Guard::hit`]), and held when one couldn't be judged ([`Guard::unsure`]).
    pub fn check(&self, target: &Target, action: Action) -> bool {
        match self.refuses(target, action) {
            Some(i) => {
                let _ = self.hit.set((i, crate::evaluate::describe(target)));
                true
            }
            None => {
                if self.might_refuse(target, action) {
                    self.cant_tell();
                }
                false
            }
        }
    }

    /// Whether a list item (one resource) stays in an answer for `action`: not while an entry
    /// that might refuse it can't be judged.
    pub fn keeps(&self, target: &Target, action: Action) -> bool {
        self.refuses(target, action).is_none() && !self.might_refuse(target, action)
    }

    /// Whether an entry might refuse `action` on `target` and nobody can tell now: which project
    /// it's in ([`roll_auth::scope::Resource::unplaced`]) or at home in ([`Home`]), which one it is
    /// ([`roll_auth::scope::Resource::unnamed`]) or which repo it is couldn't be read, and in one of
    /// the projects the entries name, as one of their ids or as one of their repos, it would be.
    fn might_refuse(&self, target: &Target, action: Action) -> bool {
        let Target::One(r) = target else { return false };
        let mut named = self.entries.iter().filter_map(|(_, _, rule)| if let Resources::Some(named) = &rule.resources { Some(named) } else { None }).flatten();
        let as_repo = |name: &String| self.first(&Target::One(Resource { id: Some(name.clone()), ..r.clone() }), action).is_some();
        let a_repo_of_theirs = || r.product == "code" && r.own.is_none() && self.repos.ids.values().any(as_repo);
        // An entry's repo that nobody could look up may be any repo, under the name it has now.
        if r.product == "code" && (r.unread || r.id.as_ref().is_some_and(|id| id.contains('/'))) && self.unknown.iter().any(as_repo) {
            return true;
        }
        let theirs = |s: &roll_auth::scope::Selector| {
            let may_be = match s {
                roll_auth::scope::Selector::Project { project } => Resource { project: Some(project.clone()), ..r.clone() },
                roll_auth::scope::Selector::Id { id, .. } if r.unnamed => Resource { id: Some(id.clone()), ..r.clone() },
                _ => return false,
            };
            self.refuses(&Target::One(may_be), action).is_some()
        };
        ((r.unplaced || r.home == Home::Unread) && named.any(theirs)) || (r.unread && a_repo_of_theirs())
    }

    /// Whether something asked of it couldn't be judged, and no entry refused anything for certain
    /// ([`Guard::hit`]): the request then goes no further ([`UNSURE`]), whoever makes it.
    pub fn unsure(&self) -> bool {
        self.hit.get().is_none() && self.unsure.load(std::sync::atomic::Ordering::Relaxed)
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

    /// What `product` asks of its guardrails itself, for what a request turns out to be about besides
    /// what it says ([`roll_auth::Guarded`]); `None`: no entry is about it, and the request goes on
    /// as it would with no guardrail.
    pub fn guarded(&self, access: &Arc<Access>, product: &'static str) -> Option<roll_auth::Guarded> {
        let entries: Vec<(usize, Never, Rule)> = self.entries.iter().filter(|(_, _, r)| r.product == "*" || r.product == product).cloned().collect();
        let limits_keys = entries.iter().any(|(_, _, r)| r.keys.is_some());
        (!entries.is_empty()).then(|| roll_auth::Guarded::new(limits_keys, Rails { entries, access: access.clone(), product, named: Default::default(), left: Default::default() }))
    }

    /// The first entry that refused something asked of it.
    pub fn hit(&self) -> Option<(usize, &Never)> {
        self.entry(self.hit.get()?.0)
    }

    /// What [`Guard::hit`]'s entry refused, for a row that names resources of its own product
    /// ([`catalog::Row::names_own`]): the topic of a batch, not the batch.
    pub fn named(&self, row: &catalog::Row) -> Option<String> {
        self.hit.get().filter(|_| row.names_own()).and_then(|(_, about)| about.clone())
    }
}

/// The entries about one product, for one request ([`Guard::guarded`]).
struct Rails {
    entries: Vec<(usize, Never, Rule)>,
    access: Arc<Access>,
    product: &'static str,
    /// Each resource's environments as rules name them (every preview's is `preview`), looked up
    /// once: a list asks key by key. `None`: they couldn't be read.
    named: Mutex<HashMap<String, Option<HashMap<String, String>>>>,
    /// The entries that took something out of an answer that goes on without it.
    left: Mutex<BTreeSet<usize>>,
}

impl roll_auth::Guardrails for Rails {
    fn named(&self, id: &str, env: &str) -> Option<String> {
        if !self.entries.iter().any(|(_, n, _)| n.environments.is_some()) {
            return Some(env.to_string());
        }
        roll_auth::Guardrails::know(self, id);
        match self.named.lock().expect("environments").get(id) {
            Some(None) => return None,
            Some(Some(all)) if all.contains_key(env) => return all.get(env).cloned(),
            _ => {}
        }
        // Made since, or nobody made it.
        let mut r = Resource::default();
        self.access.resolvers.put_environment(&mut r, self.product, id, env);
        let name = r.environment.filter(|_| !r.unread)?;
        if let Some(Some(all)) = self.named.lock().expect("environments").get_mut(id) {
            all.insert(env.to_string(), name.clone());
        }
        Some(name)
    }

    fn know(&self, id: &str) {
        if !self.entries.iter().any(|(_, n, _)| n.environments.is_some()) || self.named.lock().expect("environments").contains_key(id) {
            return;
        }
        let all = match self.access.resolvers.environments_of.get(self.product).and_then(|f| f(&[id.to_string()]).remove(id)) {
            Some(Ok(seen)) => Some(seen.into_iter().map(|e| (e.name, e.ruled)).collect()),
            Some(Err(e)) => {
                tracing::warn!(product = self.product, resource = id, error = %e, "guardrails: the environments couldn't be read");
                None
            }
            None => Some(HashMap::new()),
        };
        self.named.lock().expect("environments").entry(id.to_string()).or_insert(all);
    }

    fn about(&self, r: &Resource, action: Action) -> Vec<usize> {
        let mut r = r.clone();
        if let (Some(id), Some(env)) = (&r.id, &r.environment) {
            r.environment = roll_auth::Guardrails::named(self, id, env);
            // Which it is couldn't be read: it may be any an entry names.
            r.spans.environments |= r.environment.is_none();
        }
        let target = Target::One(r);
        self.entries.iter().filter(|(_, n, rule)| rule.actions.contains_key(&action) && untold::held(rule, self.product).meets(&target) && n.args_match(&target)).map(|(i, _, _)| *i).collect()
    }

    fn says(&self, index: usize) -> roll_auth::Kept {
        let mut said = self.entries.iter().find(|(i, _, _)| *i == index).map(|(i, n, _)| said(*i, n, None, None)).unwrap_or_default();
        roll_auth::Kept { error: said["error"].as_str().unwrap_or("roll's policy refuses this").to_string(), guardrail: said["guardrail"].take() }
    }

    fn leave_out(&self, index: usize) {
        self.left.lock().expect("left out").insert(index);
    }

    fn left_out(&self) -> Option<String> {
        let left = self.left.lock().expect("left out");
        let said: Vec<String> = self.entries.iter().filter(|(i, _, _)| left.contains(i)).map(|(i, n, _)| format!("never[{i}] {}", n.text())).collect();
        (!said.is_empty()).then(|| said.join("; "))
    }
}

/// What a request hears when a guardrail couldn't be judged ([`Guard::unsure`]): 503
/// `unavailable`, naming no entry, since nobody knows that one refuses it.
pub const UNSURE: &str = "roll couldn't check its policy for this just now; try again";

/// [`UNSURE`] as an answer: 503 `unavailable`.
pub fn unsure() -> crate::Error {
    crate::Error::Code(503, "unavailable", UNSURE.into())
}

/// On an answer that goes on without what a guardrail keeps: which entries took something out.
pub const LEFT_OUT: &str = "roll-policy-left-out";

pub(crate) fn say_left_out(mut resp: Response, guarded: Option<&roll_auth::Guarded>) -> Response {
    if resp.status().is_success()
        && let Some(said) = guarded.and_then(|g| g.left_out())
        && let Ok(v) = axum::http::HeaderValue::from_str(&said)
    {
        resp.headers_mut().insert(LEFT_OUT, v);
    }
    resp
}

/// The refusal: 403 `policy_never`, naming the entry by its index in `never` and in words, and
/// for an entry `outside` a constraint set, how the call's arguments missed it (never their
/// values). `moved`: it's refused for what it takes out of the entry, in words.
pub fn refusal(index: usize, n: &Never, outside: Option<&roll_auth::scope::Unmet>, moved: Option<&str>) -> Response {
    (StatusCode::FORBIDDEN, axum::Json(said(index, n, outside, moved))).into_response()
}

/// [`refusal`]'s body.
fn said(index: usize, n: &Never, outside: Option<&roll_auth::scope::Unmet>, moved: Option<&str>) -> Value {
    let text = n.text();
    let why = n.reason.as_ref().map(|r| format!(": {r}")).unwrap_or_default();
    let missed = outside.map(|u| format!(" ({})", u.words())).unwrap_or_default();
    let refused = moved.map_or_else(
        || {
            let more = n.holds_more().map(|m| format!(". {m}")).unwrap_or_default();
            format!("roll's policy refuses this for everyone, whatever their token or role allows (guardrail never[{index}], {text}){missed}{why}{more}")
        },
        |m| format!("{m}{why}"),
    );
    let mut body = json!({
        "error": refused,
        "code": "policy_never",
        "guardrail": { "index": index, "text": text, "entry": n },
    });
    if let Some(u) = outside {
        body["guardrail"]["unmet"] = json!(u);
    }
    body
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
///
/// Every node a request comes to holds it: one another node forwarded (a signed hop) is decided by
/// the request it carries, as a token's is.
pub(crate) async fn admin(access: Arc<Access>, mut req: Request, next: Next) -> Response {
    let policy = access.policy_now();
    if policy.as_ref().is_ok_and(|p| p.never.is_empty()) {
        req.extensions_mut().insert(roll_auth::Unheld);
        return pass(access, req, next).await;
    }
    let route = req.extensions().get::<MatchedPath>().map_or_else(|| "unmatched".to_string(), |m| m.as_str().to_string());
    let method = req.method().as_str().to_string();
    let mut original = req.extensions().get::<OriginalUri>().map_or_else(|| req.uri().clone(), |o| o.0.clone());
    let hop = catalog::FORWARDS.iter().find(|(r, _, _)| *r == route);
    if let Some((_, h, _)) = hop {
        match req.headers().get(*h).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<axum::http::Uri>().ok()) {
            Some(u) => original = u,
            None => return (StatusCode::BAD_REQUEST, axum::Json(json!({ "error": "a forwarded request without its path", "code": "bad_request" }))).into_response(),
        }
    }
    // No row: nothing is decided here, and nothing says so either.
    let Some(found) = catalog::find(&method, &route, original.path()) else { return pass(access, req, next).await };
    // This server never read the policy: a guardrail could be about anything the catalogue names.
    let policy = match policy {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let row = found.row;
    if let Some((_, _, p)) = hop.filter(|(_, _, p)| *p != row.product) {
        return (StatusCode::FORBIDDEN, axum::Json(json!({ "error": format!("a {p} hop carries only {p} routes"), "code": "forbidden" }))).into_response();
    }
    // An exempt admin passes every entry, and still loosens none: taking something out of one is
    // the operator's own token's, as the policy itself is.
    let exempt = policy.exempt_admins;
    if exempt {
        req.extensions_mut().insert(roll_auth::Unheld);
        if row.takes_out.is_none() {
            return pass(access, req, next).await;
        }
    }
    // An agent's call on the person's session keeps being one on the node it was forwarded to.
    let agent = req.extensions().get::<crate::evaluate::McpCall>().is_some_and(|m| !m.quiet || m.unattended) || (hop.is_some() && roll_auth::mcp::through_mcp_server(req.extensions()));
    let guard = Guard::new(&policy, agent, exempt);
    let (mut parts, body) = req.into_parts();
    let mut params: Vec<(String, String)> = match found.params {
        Some(p) => p,
        None => {
            use axum::extract::FromRequestParts;
            match RawPathParams::from_request_parts(&mut parts, &()).await {
                Ok(p) => p.iter().map(|(k, v)| (k.to_string(), crate::evaluate::percent_decode(v))).collect(),
                Err(_) => Vec::new(),
            }
        }
    };
    row.read_headers(&parts.headers, &mut params);
    // What only roll secrets finds out of what a request is about, it asks itself: of any product's
    // (deleting a project deletes its secrets). An admin's lists aren't shortened, but what a copy
    // goes on without is said ([`pass`]).
    if let Some(guarded) = guard.guarded(&access, "secrets") {
        parts.extensions.insert(guarded);
    }
    // The actions a body decides (a pinned tool's, a deploy's override) are read from it, as the
    // gate reads them for a token: a body a guardrail could be about (its product's, or one
    // handing over another resource's credentials) is read, at most 4 MiB.
    let moves = row.takes_out.is_some() && !guard.fixed().is_empty();
    if !guard.touches(row.product) && row.copies_from.is_none() && (row.lends.is_none() || row.names_own()) && !moves {
        parts.extensions.insert(roll_auth::Unheld);
        return pass(access, Request::from_parts(parts, body), next).await;
    }
    if let Err(why) = access.learn_default_account(row.product).await {
        return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({ "error": why, "code": "unavailable" }))).into_response();
    }
    let (body, json_body, raw) = if row.reads_body() {
        match axum::body::to_bytes(body, 4 << 20).await {
            Ok(b) => match row.body(&b) {
                Ok(v) => (axum::body::Body::from(b.clone()), v, Some(b)),
                Err(why) => {
                    let refused = (StatusCode::BAD_REQUEST, axum::Json(json!({ "error": why, "code": "bad_request" }))).into_response();
                    return crate::audit::witness(access, Request::from_parts(parts, axum::body::Body::empty()), next, Some(refused)).await;
                }
            },
            Err(_) => {
                let refused = (StatusCode::PAYLOAD_TOO_LARGE, axum::Json(json!({ "error": "the body is too large to check against roll's policy", "code": "too_large" }))).into_response();
                return crate::audit::witness(access, Request::from_parts(parts, axum::body::Body::empty()), next, Some(refused)).await;
            }
        }
    } else {
        (body, None, None)
    };
    if guard.touches("storage")
        && crate::evaluate::lends_bucket(row, &params, json_body.as_ref())
        && let Err(why) = access.learn_default_account("storage").await
    {
        return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({ "error": why, "code": "unavailable" }))).into_response();
    }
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
    let needs: Vec<Action> = std::iter::once(action).chain(raised).chain(shows).chain(row.needs_too.map(|f| f(json_body.as_ref().unwrap_or(&Value::Null))).unwrap_or_default()).collect();
    let _ = crate::evaluate::project_from_body(row, &mut target, json_body.as_ref());
    let _ = crate::evaluate::folder_from_body(row, &mut target, json_body.as_ref());
    for need in needs.iter().filter(|n| catalog::held_before(row, **n)) {
        guard.check(&target, *need);
    }
    // A second index the request reads (search's evaluate, a judgment list's) is held as the
    // route's own is: an admin reaches all but what's kept from everyone.
    if let Target::One(r) = &target
        && r.id.is_some()
    {
        let (r, g) = (r.clone(), guard.clone());
        parts.extensions.insert(roll_auth::OtherIndex(Arc::new(move |index: &str, act: Action| g.keeps(&Target::One(roll_auth::scope::Resource { index: Some(index.to_string()), ..r.clone() }), act))));
    }
    // A storage credential in its answer opens buckets the request only names, or every one.
    let account = crate::evaluate::storage_account(&access, row, original.query(), &parts.headers).ok().flatten();
    let left = crate::opens::check(&access, &guard, row, account.as_deref(), json_body.as_ref(), false).await;
    // What it hands over from elsewhere (a copy's source, a link's credentials) is held too.
    let empty = Scope::default();
    let _ = crate::evaluate::copy_outcome(&access, row, &params, &target, (json_body.as_ref(), original.query()), &empty, Some(&guard)).await;
    let _ = crate::evaluate::lend_outcome(&access, row, &params, json_body.as_ref(), &target, &empty, false, None, Some(&guard), None).await;
    if moves {
        crate::takes_out::check(&access, &guard, row, &method, &params, json_body.as_ref()).await;
        parts.extensions.insert(guard.fixed().clone());
    }
    // Storage asks about a second bucket (evaluate.rs): an admin reaches all but what's kept from
    // everyone.
    if row.product == "storage" {
        let (a, g) = (access.clone(), guard.clone());
        parts.extensions.insert(roll_auth::Reach(Arc::new(move |id: &str, act: Action| g.keeps(&Target::One(a.resource_as(false, "storage", "bucket", id)), act))));
    }
    // What it was decided by isn't needed any more, and the route may take its time.
    drop((json_body, raw));
    let req = Request::from_parts(parts, body);
    let Some((index, n)) = guard.hit() else {
        if guard.unsure() {
            return crate::Error::Code(503, "unavailable", UNSURE.into()).into_response();
        }
        // An answer holding credentials (a database's connection string) that a guardrail on
        // `reveal` covers has them taken out, as a token's is.
        let resp = pass(access, req, next).await;
        let resp = if row.reveals.is_empty() || guard.keeps(&target, Action::Reveal) { resp } else { redacted(resp, row.reveals, None).await };
        return without(resp, left).await;
    };
    let outside = outside(n, &target).filter(|_| guard.why_moved().is_none());
    let refused = refusal(index, n, outside.as_ref(), guard.why_moved());
    let person = req.extensions().get::<roll_auth::SignedIn>().cloned();
    if let Some(p) = person {
        let by = crate::audit::By { user: p.user.clone(), handle: Some(p.handle.clone()).filter(|h| !h.is_empty()), session: Some(p.session.clone()).filter(|s| s.starts_with("ses_")) };
        let row_ = crate::audit::SessionRow {
            by: &by,
            method: &method,
            route: row.route,
            product: Some(row.product),
            action: Some(action.as_str()),
            resource: guard.named(row).or_else(|| crate::evaluate::describe(&target)).map(|r| crate::redact::resource(Some(row), r)),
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

/// `resp` without the credential a guardrail keeps out of it ([`crate::opens::check`]), and why in
/// `left_out`, by its field. An answer that never had it stays as it is.
pub(crate) async fn without(resp: Response, left: Option<crate::opens::LeftOut>) -> Response {
    match left {
        Some(l) => redacted(resp, l.fields, Some(&l.why)).await,
        None => resp,
    }
}

/// `resp` with `fields` taken out, saying `why` when there's more to say than that: an answer that
/// isn't JSON (or is too large to read) isn't passed on.
async fn redacted(resp: Response, fields: &[&str], why: Option<&str>) -> Response {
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
    let had: Vec<&str> = fields.iter().copied().filter(|f| crate::redact::holds(&v, f)).collect();
    crate::redact::fields(&mut v, fields);
    if let (Some(why), Some(o), false) = (why, v.as_object_mut(), had.is_empty()) {
        o.insert("left_out".into(), had.iter().map(|f| (f.to_string(), json!(why))).collect::<serde_json::Map<_, _>>().into());
    }
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, axum::body::Body::from(serde_json::to_vec(&v).unwrap_or_default()))
}

async fn pass(access: Arc<Access>, req: Request, next: Next) -> Response {
    let guarded = roll_auth::Guarded::on(req.extensions()).cloned();
    say_left_out(run(access, req, next).await, guarded.as_ref())
}

async fn run(access: Arc<Access>, req: Request, next: Next) -> Response {
    if matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS) {
        next.run(req).await
    } else {
        crate::audit::witness(access, req, next, None).await
    }
}

mod untold;
