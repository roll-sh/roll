//! The policy what-if (docs/permissions.md, "What would change"), as GCP's Policy Simulator
//! replays recent access: a proposed change (a token's rules, the policy's `never`, `agents_ask`
//! or `flow_guard`, an upstream tool's pinned action or constraint sets) against the audit rows of
//! the last days it could affect. Each row is decided twice by [`crate::decide`] (the rules and
//! policy as they are now, and with the change) at the row's own time, and the rows whose decision
//! differs are listed.
//!
//! Read-only: it changes nothing and charges no quota. Admin only (`admin` on `access`): a replay
//! reveals other grants' traffic. Answers carry ids, routes, resources, actions and rules, never a
//! body, a value or an argument. An audit row keeps no body, nor the environment, folder or key a
//! path parameter or a body named, nor a tool call's arguments: a row whose decision could turn on
//! those under the change is `may`, never gained or lost.

use crate::catalog::{self, Tgt};
use crate::decide::{Decision, Held, Located, Subject, With};
use crate::{Access, Error, Result};
use axum::extract::State;
use axum::http::Extensions;
use axum::Json;
use roll_auth::scope::{Action, Outcome, Resource, Resources, Rule, Scope, Target};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// How far back a replay reads, at most (and by default).
pub const MAX_DAYS: i64 = 90;
pub const DEFAULT_DAYS: i64 = 7;
/// How many audit rows it reads, at most (and by default).
pub const MAX_ROWS: usize = 20_000;
pub const DEFAULT_ROWS: usize = 5_000;

/// `POST /v1/access/simulate`: one proposed change, the window and the cap.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Simulate {
    /// A token's new rules: the token (`tok_…`), with `rules`.
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub rules: Option<Scope>,
    /// A policy change: any of `never`, `agents_ask`, `flow_guard`, `unusual`. A list's entries are
    /// added to the policy's (one it has already isn't added twice), unless `replace`.
    #[serde(default)]
    pub policy: Option<PolicyChange>,
    /// The policy change's lists replace the policy's instead of adding to them (the dashboard
    /// sends a whole edited list, so a removal is replayed too).
    #[serde(default)]
    pub replace: bool,
    /// An upstream tool's pin: its action, or that its constraint sets change.
    #[serde(default)]
    pub upstream: Option<UpstreamChange>,
    #[serde(default)]
    pub days: Option<i64>,
    #[serde(default)]
    pub max: Option<usize>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyChange {
    #[serde(default)]
    pub never: Option<Vec<crate::guardrails::Never>>,
    #[serde(default)]
    pub agents_ask: Option<Vec<crate::AskRule>>,
    #[serde(default)]
    pub flow_guard: Option<crate::flow::FlowGuard>,
    #[serde(default)]
    pub unusual: Option<crate::unusual::Unusual>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamChange {
    /// The upstream (`up_…`).
    pub id: String,
    /// The tool, as the upstream names it.
    pub tool: String,
    /// The action it would be pinned (or held) at.
    #[serde(default)]
    pub action: Option<Action>,
    /// Its constraint sets would change: calls of it are decided by arguments a row doesn't keep.
    #[serde(default)]
    pub constraints: bool,
}

/// A policy change's list: replacing the policy's, or its entries added to it (one already there
/// isn't added twice, so adding what's there changes nothing).
fn merge<T: PartialEq>(list: &mut Vec<T>, change: Vec<T>, replace: bool) {
    if replace {
        *list = change;
        return;
    }
    for entry in change {
        if !list.contains(&entry) {
            list.push(entry);
        }
    }
}

/// One audit row as a replay reads it.
pub struct Replayed {
    pub id: String,
    pub at: i64,
    pub grant: Option<String>,
    pub user: Option<String>,
    pub source: String,
    pub method: String,
    pub route: String,
    pub product: Option<String>,
    pub action: Option<String>,
    pub resource: Option<String>,
    pub decision: String,
    /// What a batch named ([`crate::audit::names`]), and whether there were more than its row has.
    pub names: Vec<String>,
    pub more: bool,
}

/// What a row doesn't keep that its decision may read.
#[derive(Clone, Copy, Default)]
struct Unknown {
    /// The environment a path parameter or the body named.
    env: bool,
    /// The folder a query or the body named.
    path: bool,
    /// The secret key the path named.
    key: bool,
    /// A tool call's arguments (its constraint sets).
    args: bool,
    /// Some of the resources a batch named.
    names: bool,
}

impl Unknown {
    fn any(&self) -> bool {
        self.env || self.path || self.key || self.args || self.names
    }

    /// Whether a rule (or an entry shaped like one) reads something the row doesn't keep.
    fn reads(&self, r: &Rule) -> bool {
        (self.env && (r.environments.is_some() || r.unprotected)) || (self.path && r.paths.is_some()) || (self.key && r.keys.is_some()) || (self.args && r.within.is_some()) || (self.names && r.resources != Resources::All)
    }
}

enum Change {
    Token { id: String, rules: Scope },
    Policy,
    Upstream(UpstreamChange),
}

pub(crate) async fn route(State(a): State<Arc<Access>>, ext: Extensions, Json(s): Json<Simulate>) -> Result<Json<Value>> {
    // The gate asked `admin` on `access` of a token; a person who isn't an admin never gets here
    // with their session, and is refused if they do.
    match crate::api::who(&a, &ext)? {
        crate::api::Who::User(_) => return Err(Error::Forbidden("only an admin can simulate a change: a replay reads every token's recent requests".into())),
        crate::api::Who::Grant(g) if g.user.is_some() => return Err(Error::Forbidden("only an admin can simulate a change: a replay reads every token's recent requests".into())),
        _ => {}
    }
    Ok(Json(a.simulate(s).await?))
}

impl Access {
    /// Replay the audit rows a proposed change could affect ([`Simulate`]); read-only.
    pub async fn simulate(self: &Arc<Self>, s: Simulate) -> Result<Value> {
        let now = code_sql::now_ms();
        let days = s.days.unwrap_or(DEFAULT_DAYS);
        if !(1..=MAX_DAYS).contains(&days) {
            return Err(Error::BadRequest(format!("days is 1 to {MAX_DAYS}")));
        }
        let max = s.max.unwrap_or(DEFAULT_ROWS);
        if !(1..=MAX_ROWS).contains(&max) {
            return Err(Error::BadRequest(format!("max is 1 to {MAX_ROWS}")));
        }
        let since = now - days * 24 * 3600 * 1000;
        let current = self.policy_now()?;
        let mut proposed = current.clone();
        let replace = s.replace;
        if replace && s.policy.is_none() {
            return Err(Error::BadRequest("replace goes with a policy change: it says whether its lists replace the policy's or add to them".into()));
        }
        let change = match (s.token, s.rules, s.policy, s.upstream) {
            (Some(id), Some(rules), None, None) => {
                crate::store::check_rules(&rules)?;
                let id2 = id.clone();
                let g = tokio::task::spawn_blocking({
                    let a = self.clone();
                    move || a.store.get(&id2)
                })
                .await
                .map_err(|e| Error::Internal(e.to_string()))??;
                crate::never_match::check(&rules, &g.rules)?;
                Change::Token { id: g.id, rules }
            }
            (None, None, Some(p), None) => {
                if p.never.is_none() && p.agents_ask.is_none() && p.flow_guard.is_none() && p.unusual.is_none() {
                    return Err(Error::BadRequest("policy names never, agents_ask, flow_guard or unusual: what would replace the policy's".into()));
                }
                if let Some(n) = p.never {
                    merge(&mut proposed.never, n, replace);
                }
                if let Some(x) = p.agents_ask {
                    merge(&mut proposed.agents_ask, x, replace);
                }
                if let Some(f) = p.flow_guard {
                    proposed.flow_guard = f;
                }
                if let Some(u) = p.unusual {
                    proposed.unusual = u;
                }
                // As the policy itself would take the repos it names (follow.rs).
                let (a, was) = (self.clone(), current.repos.clone());
                proposed = tokio::task::spawn_blocking(move || {
                    a.follow_new(&mut proposed, &was);
                    proposed
                })
                .await
                .map_err(|e| Error::Internal(e.to_string()))?;
                if let Some(problem) = proposed.problems().or_else(|| proposed.untold_guardrail(&current)) {
                    return Err(Error::BadRequest(problem));
                }
                crate::never_match::check_policy(&proposed, &current)?;
                Change::Policy
            }
            (None, None, None, Some(u)) => {
                if u.action.is_none() && !u.constraints {
                    return Err(Error::BadRequest("upstream names the tool's new action, or constraints: true".into()));
                }
                let (a, id, tool) = (self.clone(), u.id.clone(), u.tool.clone());
                let pinned = tokio::task::spawn_blocking(move || a.pinned_tool(&id, &tool)).await.map_err(|e| Error::Internal(e.to_string()))??;
                if pinned.is_none() {
                    return Err(Error::NotFound(format!("no tool {} is pinned for upstream {}", u.tool, u.id)));
                }
                Change::Upstream(u)
            }
            (Some(_), None, None, None) | (None, Some(_), None, None) => return Err(Error::BadRequest("a token's change is token and rules, together".into())),
            _ => return Err(Error::BadRequest("one change at a time: token and rules, policy, or upstream".into())),
        };
        // The rows it could affect: a token's and its children's; a tool's calls; for the policy,
        // everyone's.
        let (grants, route) = match &change {
            Change::Token { id, .. } => {
                let (a, id2) = (self.clone(), id.clone());
                let mut ids = tokio::task::spawn_blocking(move || a.store.descendants(&id2)).await.map_err(|e| Error::Internal(e.to_string()))??;
                ids.insert(0, id.clone());
                (Some(ids), None)
            }
            Change::Policy => (None, None),
            Change::Upstream(u) => (None, Some(("/v1/mcp/upstreams/{id}/tools/{tool}/call", format!("{}/{}", u.id, u.tool)))),
        };
        let rows = {
            let a = self.clone();
            tokio::task::spawn_blocking(move || a.store.replay_rows(since, grants.as_deref(), route.as_ref().map(|(r, x)| (*r, x.as_str(), roll_auth::scope::VALUE_SEPARATOR)), max + 1))
                .await
                .map_err(|e| Error::Internal(e.to_string()))??
        };
        let capped = rows.len() > max;
        let rules_of = match &change {
            Change::Token { id, rules } => Some((id.as_str(), rules)),
            _ => None,
        };
        let was_with = With { policy: &current, quotas: false, unusual: false, rules_of: None };
        let new_with = With { policy: &proposed, quotas: false, unusual: false, rules_of };
        let mut held_was: HashMap<String, std::result::Result<Held, Decision>> = HashMap::new();
        let mut held_new: HashMap<String, std::result::Result<Held, Decision>> = HashMap::new();
        let (mut changed, mut gained, mut lost, mut may, mut skipped) = (Vec::new(), 0usize, 0usize, 0usize, 0usize);
        let replayed = rows.len().min(max);
        'rows: for row in rows.iter().take(max) {
            let (subject, key) = match (&row.grant, row.source.as_str(), &row.user) {
                (Some(g), _, _) => (Subject::Grant(g.clone()), format!("g:{g}")),
                (None, "session", Some(u)) => (Subject::Session(u.clone()), format!("u:{u}")),
                _ => {
                    skipped += 1;
                    continue;
                }
            };
            let was_h = match held_was.get(&key) {
                Some(h) => h.clone(),
                None => match self.held(subject.clone(), now, &was_with).await {
                    Ok(h) => held_was.entry(key.clone()).or_insert(h).clone(),
                    // A token since deleted: nothing to decide it by.
                    Err(_) => {
                        skipped += 1;
                        continue;
                    }
                },
            };
            let new_h = match held_new.get(&key) {
                Some(h) => h.clone(),
                None => match self.held(subject, now, &new_with).await {
                    Ok(h) => held_new.entry(key).or_insert(h).clone(),
                    Err(_) => {
                        skipped += 1;
                        continue;
                    }
                },
            };
            let person = match (&was_h, &new_h) {
                (Ok(h), _) | (_, Ok(h)) => h.person,
                _ => false,
            };
            let Some((loc, mut unknown)) = self.replayed_at(row, person).await else {
                skipped += 1;
                continue;
            };
            // The tool's new action, for its calls.
            let new_action = match &change {
                Change::Upstream(u) => u.action.unwrap_or(loc.action),
                _ => loc.action,
            };
            let new_loc = Located { action: new_action, raised: None, target: loc.target.clone(), params: Vec::new(), method: loc.method.clone(), query: None, account: None, body: None, row: loc.row, whole: false };
            let agent = row.source == "mcp";
            let was = match &was_h {
                Ok(h) => self.judge(h, &loc, agent, row.at, &was_with).await,
                Err(d) => Ok(d.clone()),
            };
            let would = match &new_h {
                Ok(h) => self.judge(h, &new_loc, agent, row.at, &new_with).await,
                Err(d) => Ok(d.clone()),
            };
            let (Ok(mut was), Ok(mut would)) = (was, would) else {
                skipped += 1;
                continue;
            };
            // What a batch named decides it too, the strictest of them, as at the gate.
            let mut about = row.resource.clone();
            for name in &row.names {
                let named = Located { action: loc.action, target: Target::One(Resource::new(loc.row.product, name)), params: Vec::new(), method: loc.method.clone(), query: None, account: None, body: None, row: loc.row, raised: None, whole: false };
                for (h, with, so_far) in [(&was_h, &was_with, &mut was), (&new_h, &new_with, &mut would)] {
                    let Ok(h) = h else { continue };
                    let Ok(d) = self.judge(h, &named, agent, row.at, with).await else {
                        skipped += 1;
                        continue 'rows;
                    };
                    if crate::evaluate::rank(d.outcome) < crate::evaluate::rank(so_far.outcome) {
                        *so_far = d;
                        about = Some(name.clone());
                    }
                }
            }
            // One it names is refused: whatever else it named, so is the batch.
            unknown.names &= would.outcome != Outcome::Deny;
            let scope_of = |h: &std::result::Result<Held, Decision>| h.as_ref().map(|h| h.scope.clone()).unwrap_or_default();
            let unsure = unknown.any() && touches(unknown, row.product.as_deref().unwrap_or(""), (loc.action, new_action), (&scope_of(&was_h), &scope_of(&new_h)), (&current, &proposed), agent, matches!(&change, Change::Upstream(u) if u.constraints));
            // The flow guard reads what the token had read in the hour before: an agent's call that
            // could send data out is `may` when the guard changes.
            let flow = agent && current.flow_guard != proposed.flow_guard && was.outcome == Outcome::Allow && would.outcome == Outcome::Allow && new_action != Action::Read;
            // Whether a token's request was unusual then reads its month before it, which no row
            // keeps: one the rules allow is `may` when `unusual` changes. A person's never is.
            let unusual = row.grant.is_some() && current.unusual != proposed.unusual && was.outcome == Outcome::Allow && would.outcome == Outcome::Allow;
            // What the route also writes as the caller in another product (`also`): its row keeps no
            // environment, so a change to rules about that product's environments is `may`.
            let also = also_changes(&was.also, &would.also, |a| touches(Unknown { env: unknown.env, ..Unknown::default() }, a.product, (a.action, a.action), (&scope_of(&was_h), &scope_of(&new_h)), (&current, &current), false, false));
            let also_shift = also.iter().filter(|c| !c.may).map(|c| crate::evaluate::rank(c.would).cmp(&crate::evaluate::rank(c.was))).find(|o| o.is_ne());
            let would_be = if unsure || flow || unusual {
                may += 1;
                json!("may")
            } else if was.outcome != would.outcome {
                if crate::evaluate::rank(would.outcome) > crate::evaluate::rank(was.outcome) {
                    gained += 1;
                } else {
                    lost += 1;
                }
                json!(would.outcome)
            } else if also.iter().any(|c| c.may) {
                // The route's own decision stands; only its second write may change.
                may += 1;
                json!(would.outcome)
            } else if let Some(o) = also_shift {
                if o.is_gt() {
                    gained += 1;
                } else {
                    lost += 1;
                }
                json!(would.outcome)
            } else {
                continue;
            };
            let may_row = would_be == json!("may");
            changed.push(json!({
                "audit_id": row.id,
                "at": row.at,
                "grant": row.grant,
                "user": if row.grant.is_none() { row.user.clone() } else { None },
                "route": format!("{} {}", row.method, row.route),
                "product": row.product,
                "resource": about,
                "action": row.action,
                "was": was.outcome,
                "would_be": would_be,
                "rule_was": was.rule,
                "rule_would_be": if may_row { None } else { would.rule },
            }));
            if !also.is_empty()
                && let Some(last) = changed.last_mut()
            {
                last["also"] = json!(also.iter().map(|c| json!({ "product": c.of.product, "action": c.of.action, "resource": c.of.resource, "was": c.was, "would_be": if c.may { json!("may") } else { json!(c.would) } })).collect::<Vec<_>>());
            }
        }
        let mut out = json!({
            "days": days,
            "since": since,
            "rows": changed,
            "totals": { "replayed": replayed, "changed": changed.len(), "gained": gained, "lost": lost, "may": may, "skipped": skipped },
            "capped": capped,
        });
        if matches!(change, Change::Policy) {
            out["lists"] = json!(if replace { "replaced" } else { "added" });
        }
        Ok(out)
    }

    /// An audit row's request as the decision reads it: the route's row, what it was about and its
    /// action, and what the row doesn't keep. `None`: no catalogue row decides it any more.
    async fn replayed_at(self: &Arc<Self>, row: &Replayed, person: bool) -> Option<(Located<'static>, Unknown)> {
        let product = row.product.clone()?;
        let action: Action = serde_json::from_value(json!(row.action.as_deref()?)).ok()?;
        let crow = catalog::find(&row.method, &row.route, &row.route)?.row;
        // A second check of a request (a copy's source, a link's credentials) is its own row: about
        // another environment or another product's resource.
        let second = product != crow.product || (crow.copies_from.is_some() && action == Action::Reveal) || (crow.lends.is_some() && !crow.names_own());
        let pinned = matches!(crow.act, catalog::Act::Pinned(_));
        let unknown = Unknown {
            env: second || crate::decide::env_unknown(crow),
            path: second || crow.path_query.is_some() || crow.path_body.is_some(),
            key: second || crow.secret_key,
            args: pinned,
            names: row.more,
        };
        let kind = match crow.target {
            Tgt::Param(_, k) if product == crow.product => k,
            _ => crate::reach::kind(&product).unwrap_or(""),
        };
        let fixed = match crow.env {
            catalog::EnvFrom::Fixed(e) if !second => Some(e),
            _ => None,
        };
        let target = match (crow.target, row.resource.clone()) {
            (Tgt::Create { .. }, r) => Target::Create { product: product.clone(), project: r.and_then(|r| r.strip_prefix("new in ").map(str::to_string)), environment: fixed.map(str::to_string), unprotected: crow.makes_unprotected },
            (Tgt::List { .. }, None) => Target::List { product: product.clone() },
            (Tgt::Param(..), Some(res)) | (Tgt::List { .. }, Some(res)) => {
                // A resource's indices are named after it (`cl_1/logs-a`, a tool's `up_1/tool:value`,
                // `prj_1/canvas`).
                let split = !second && (crow.index.is_some() || !crow.index_prefix.is_empty() || pinned);
                let (id, index) = match res.split_once('/') {
                    Some((id, ix)) if split => (id.to_string(), Some(ix.to_string())),
                    _ => (res, None),
                };
                let (a, p, k) = (self.clone(), product.clone(), kind);
                let read = move || {
                    if k.starts_with("tasks-") {
                        return roll_auth::scope::Resource::new(&p, &id);
                    }
                    let mut r = a.resource_as(person, &p, k, &id);
                    // The first guardrail that names a project may be the one being tried out.
                    a.put_home(&mut r);
                    r
                };
                let mut r = tokio::task::spawn_blocking(read).await.ok()?;
                r.index = index;
                if !second {
                    r.filters_itself = crow.filters_itself;
                    r.filters_index = crow.filters_index;
                    r.filters_keys = crow.filters_keys;
                }
                if let (Some(e), Some(id)) = (fixed, r.id.clone()) {
                    r.protected = self.resolvers.protected(&product, &id, e);
                    r.environment = Some(e.to_string());
                }
                Target::One(r)
            }
            // What a request to the whole product named of it (a topic published to) is its own row.
            (Tgt::Product, Some(res)) if crow.names_own() => Target::One(roll_auth::scope::Resource::new(&product, &res)),
            _ => Target::Product { product: product.clone() },
        };
        Some((Located { row: crow, method: row.method.clone(), params: Vec::new(), query: None, account: None, body: None, target, action, raised: None, whole: false }, unknown))
    }
}

/// One second write of a replayed row ([`crate::decide::Also`]) before and after the change.
struct AlsoChange<'a> {
    of: &'a crate::decide::Also,
    was: Outcome,
    would: Outcome,
    /// The change touches rules that read what the row didn't keep (its environment).
    may: bool,
}

/// Each second write before and after the change. A side without it (its route refused there, so
/// nothing was written) counts as a refusal; `unsure` says whether the row can't tell.
fn also_changes<'a>(was: &'a [crate::decide::Also], would: &'a [crate::decide::Also], unsure: impl Fn(&crate::decide::Also) -> bool) -> Vec<AlsoChange<'a>> {
    (0..was.len().max(would.len()))
        .filter_map(|i| {
            let of = was.get(i).or(would.get(i))?;
            Some(AlsoChange { of, was: was.get(i).map_or(Outcome::Deny, |a| a.outcome), would: would.get(i).map_or(Outcome::Deny, |a| a.outcome), may: unsure(of) })
        })
        .collect()
}

/// Whether the change could turn a row's decision on what the row doesn't keep: the rules, guardrails
/// or agents' asks about its product and action differ, and one of them reads it.
fn touches(unknown: Unknown, product: &str, actions: (Action, Action), scopes: (&Scope, &Scope), policies: (&crate::Policy, &crate::Policy), agent: bool, constraints: bool) -> bool {
    let about = |p: &str, a: Action, acts: &dyn Fn(Action) -> bool| (p == "*" || p == product) && acts(a);
    let rules = |s: &Scope, a: Action| s.0.iter().filter(|r| about(&r.product, a, &|a| r.actions.contains_key(&a))).cloned().collect::<Vec<Rule>>();
    let (was, now) = (rules(scopes.0, actions.0), rules(scopes.1, actions.1));
    if (was != now || constraints) && was.iter().chain(&now).any(|r| unknown.reads(r)) {
        return true;
    }
    let never = |p: &crate::Policy, a: Action| p.never.iter().filter(|n| (agent || !n.agents_only) && about(&n.product, a, &|a| n.actions.contains(&a))).cloned().collect::<Vec<_>>();
    let (was, now) = (never(policies.0, actions.0), never(policies.1, actions.1));
    let reads = |n: &crate::guardrails::Never| unknown.reads(&n.rule()) || (unknown.args && n.outside.is_some());
    if (was != now || constraints) && was.iter().chain(&now).any(reads) {
        return true;
    }
    if agent {
        let asks = |p: &crate::Policy, a: Action| p.agents_ask.iter().filter(|r| about(&r.product, a, &|a| r.actions.is_empty() || r.actions.has(a))).cloned().collect::<Vec<_>>();
        let (was, now) = (asks(policies.0, actions.0), asks(policies.1, actions.1));
        if was != now && unknown.env && was.iter().chain(&now).any(|r| r.environments.is_some()) {
            return true;
        }
    }
    false
}
