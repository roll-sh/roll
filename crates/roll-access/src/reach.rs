//! Who can do X on this resource (docs/permissions.md, "Who can do X"): every principal whose rules
//! reach one action on one resource, as GCP's Policy Analyzer and AWS IAM Access Analyzer answer it.
//! `GET /v1/access/reach?product=&resource=&action=`. A principal a guardrail (the policy's
//! `never`) refuses is left out, and the answer names the entry (`never`, `agents_never`).
//!
//! Decided by the evaluator itself: each grant's and each person's [`Scope::outcome`] on the
//! [`Target`] the gate builds for the product's resource ([`Access::resource_with`]), as a
//! person's grant sees it for their sessions and their tokens. Nothing here matches a rule by hand.
//!
//! The cost is one read of the unexpired grants and one pass over them, plus, per person in the
//! resource's projects, one read of their memberships, building their session once: O(grants +
//! rules + members). docs/permissions.md has the measured number.

use crate::{Access, Error, Result, USER_REACH};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::Extensions;
use roll_auth::roles::{MEMBER_PRODUCTS, Membership, Role};
use roll_auth::scope::{Action, Outcome, PRODUCTS, Resources, Rule, Scope, Selector, Target, sub_resources};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Lines a page holds unless `limit` says otherwise, and at most.
const LIMIT: usize = 100;
const LIMIT_MAX: usize = 500;

/// What `GET /v1/access/reach` asks.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    pub product: String,
    /// The product's own id (`owner/repo` for code, `queue:emails` for tasks). None: the product
    /// as a whole (its settings, its usage), which only rules for every resource reach.
    #[serde(default)]
    pub resource: Option<String>,
    pub action: String,
    /// Part of it ([`sub_resources`]: search's indices, secrets' encryption keys, an upstream's tools).
    #[serde(default)]
    pub index: Option<String>,
    /// The environment, as the product's routes name it (secrets', apps').
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    /// The last line's `id` of the page before.
    #[serde(default)]
    pub after: Option<String>,
    /// Who could at this time (RFC 3339) instead of now: the rules' time windows. Which grants
    /// are live is as now.
    #[serde(default)]
    pub at: Option<String>,
}

/// One principal that reaches it.
#[derive(Clone, Debug, Serialize)]
pub struct Line {
    /// `operator`, `admin` (a roll admin account), `person`, `everyone` (every signed-in person),
    /// `token`, `oauth`, `machine_client`, `enterprise_app` or `workload`.
    pub kind: &'static str,
    /// A grant's id (`tok_…`), a person's (`usr_…`), `operator` or `everyone`: what paging goes by.
    pub id: String,
    pub name: String,
    /// The person it acts as, and their handle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// `allow`, or `ask` (a person approves each request).
    pub outcome: Outcome,
    /// The rule that gives it: the first of the grant's (or the session's) rules with that effect.
    /// None for the operator and admins (everything), and for a grant that asks for anything else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<Rule>,
    /// A person's: the project and role whose rules give it, or `{"own": true}` for their own resource.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<Value>,
    /// Its rules don't reach it, but it asks a person for anything else.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ask_otherwise: bool,
    /// What it's called and its rules are its person's, and left out here.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
}

/// What a product's resource ids are, as its catalogue rows name them (`one(…, kind)`): the kind
/// [`Access::resource_with`] resolves. Tasks' ids say their kind (`queue:emails`); `None`: the
/// product has no resources by id (observability, access).
pub(crate) fn kind(product: &str) -> Option<&'static str> {
    Some(match product {
        "workspace" | "secrets" => "project",
        "postgres" => "postgres-project",
        "redis" => "database",
        "nosql" => "nosql-database",
        "sqlite" => "sqlite-database",
        "mysql" => "mysql-database",
        "storage" => "bucket",
        "streams" => "stream",
        "queues" => "vhost",
        "code" => "repo",
        "agents" => "owner",
        "apps" => "service",
        "previews" => "preview",
        "search" => "cluster",
        "mcp" => crate::upstreams::KIND,
        _ => return None,
    })
}

/// The rule of `scope` that gives `outcome` for `action` on `target`, as the gate reports it
/// (`Scope::decide`, the one evaluator's own answer).
fn deciding<'a>(scope: &'a Scope, target: &Target, action: Action, outcome: Outcome) -> Option<&'a Rule> {
    match scope.decide(target, action) {
        (o, Some(i)) if o == outcome => scope.0.get(i),
        _ => None,
    }
}

/// What a grant row is, as a reader calls it.
fn grant_kind(g: &crate::store::Grant) -> &'static str {
    match g.kind {
        "workload" => "workload",
        "oauth" if g.client.as_ref().is_some_and(|c| c.id.starts_with("mcl_")) => "machine_client",
        "oauth" if g.created_by.starts_with("enterprise:") => "enterprise_app",
        "oauth" => "oauth",
        _ => "token",
    }
}

/// Who asks, when it isn't the operator or an admin.
pub struct Asker {
    pub user: String,
    /// Their token's rules, or `None` for their session.
    pub token: Option<Scope>,
}

/// A person as their tokens and their session are decided: built once each.
struct Person {
    handle: String,
    admin: bool,
    /// Their session (memberships' rules, those of what's shared with them and their own), once asked for.
    session: Option<(Scope, Vec<Membership>, Vec<roll_auth::roles::SharedThing>)>,
}

impl Access {
    /// The resource `ask` names as a `person`'s grant sees it (or the product as a whole).
    fn reach_target(&self, ask: &Ask, person: bool, memo: &mut crate::TrustMemo) -> Result<Target> {
        let Some(id) = ask.resource.as_deref() else { return Ok(Target::Product { product: ask.product.clone() }) };
        let mut r = match (ask.product.as_str(), kind(&ask.product)) {
            ("tasks", _) => {
                let Some((what, name)) = id.split_once(':').filter(|(w, n)| matches!(*w, "queue" | "topic" | "schedule" | "function") && !n.is_empty()) else {
                    return Err(Error::BadRequest("a tasks resource is queue:<name>, topic:<name>, schedule:<id> or function:<id>".into()));
                };
                self.resource_with(person, "tasks", &format!("tasks-{what}"), name, memo)
            }
            (p, Some(kind)) => self.resource_with(person, p, kind, id, memo),
            (p, None) => return Err(Error::BadRequest(format!("{p} has no resources by id: leave resource out to ask about {p} as a whole"))),
        };
        // As the gate reads an environment from a path (`EnvFrom::Param`); a preview's own is
        // always `preview` (its rows' `EnvFrom::Fixed`).
        let env = ask.environment.as_deref().or((ask.product == "previews").then_some("preview"));
        if let Some(e) = env {
            r.protected = self.resolvers.protected(&ask.product, id, e);
            r.environment = Some(self.resolvers.environment(&ask.product, id, e));
        }
        r.index = ask.index.clone();
        // A tool of an upstream, asked about with no call's arguments: whoever reaches it for
        // some arguments (a rule within one of its constraint sets) can, so they're listed.
        if ask.product == "mcp" && r.index.is_some() {
            r.args = roll_auth::scope::Args::Any;
        }
        Ok(Target::One(r))
    }

    /// Every principal whose rules reach `ask`'s action on its resource, a page of them by id.
    /// `asker`: a person who isn't an admin, who sees their own lines, and in a project they're an
    /// admin of those of its people and of the grants that are its own ([`Asker`]). `admins`:
    /// roll's admin accounts that can sign in. Blocking.
    pub fn reach(&self, ask: &Ask, asker: Option<&Asker>, admins: &[String]) -> Result<Value> {
        let mine = asker.map(|a| a.user.as_str());
        if !PRODUCTS.contains(&ask.product.as_str()) {
            return Err(Error::BadRequest(format!("product {:?}: one of {}", ask.product, PRODUCTS.join(", "))));
        }
        if mine.is_some() && self.tried_out(&ask.product) {
            return Err(Error::NotFound(format!("roll {} is off on this node (ROLL_PRODUCTS)", ask.product)));
        }
        let action = Action::parse(&ask.action).ok_or_else(|| Error::BadRequest(format!("action {:?}: one of read, write, delete, reveal, deploy, admin, scan", ask.action)))?;
        if ask.resource.is_none() && (ask.index.is_some() || ask.environment.is_some()) {
            return Err(Error::BadRequest("index and environment go with resource".into()));
        }
        if ask.index.is_some() && sub_resources(&ask.product).is_none() {
            return Err(Error::BadRequest(format!("{} has no parts to name with index", ask.product)));
        }
        let limit = ask.limit.unwrap_or(LIMIT);
        if !(1..=LIMIT_MAX).contains(&limit) {
            return Err(Error::BadRequest(format!("limit is 1 to {LIMIT_MAX}")));
        }
        let mut memo = crate::TrustMemo::default();
        let target = self.reach_target(ask, false, &mut memo)?;
        let as_person = self.reach_target(ask, true, &mut memo)?;
        let member_product = MEMBER_PRODUCTS.contains(&ask.product.as_str());
        let now = code_sql::now_ms();
        let at = crate::parse_at(ask.at.as_deref(), now)?;
        let policy = self.policy_now()?;
        let mut people: HashMap<String, Option<Person>> = HashMap::new();
        let mut lines: BTreeMap<String, Line> = BTreeMap::new();
        // The projects it's in whose admin asks: what others there reach through them is theirs to
        // see. A token of theirs only where it may manage the resource itself.
        let runs: Vec<String> = match (asker, &as_person, self.workspace.get()) {
            (Some(a), Target::One(r), Some(ws)) if member_product && a.token.as_ref().is_none_or(|t| t.at(now).outcome(&as_person, Action::Admin) == Outcome::Allow) => {
                let theirs = ws.memberships_of(&a.user).map_err(|e| Error::Internal(format!("reading memberships: {e}")))?;
                theirs.into_iter().filter(|m| m.role >= Role::Admin && r.project.iter().chain(&r.also_in).any(|p| *p == m.project)).map(|m| m.project).collect()
            }
            _ => Vec::new(),
        };
        // Somebody reaches it some other way: said, never who or how many.
        let mut outside = false;

        if mine.is_none() {
            lines.insert("operator".into(), Line { kind: "operator", id: "operator".into(), name: "the operator's token: everything".into(), user: None, handle: None, outcome: Outcome::Allow, rule: None, role: None, ask_otherwise: false, private: false, expires_at: None, last_used_at: None });
            for u in admins {
                let handle = self.person_now(u, &mut people).map(|p| p.handle.clone());
                lines.insert(u.clone(), Line { kind: "admin", id: u.clone(), name: "a roll admin account: acts as the operator".into(), user: Some(u.clone()), handle, outcome: Outcome::Allow, rule: None, role: None, ask_otherwise: false, private: false, expires_at: None, last_used_at: None });
            }
            // The MCP gateway's upstreams that take a person's own sign-in: every signed-in person.
            if ask.product == "mcp"
                && let Some(open) = self.own_rule("mcp", "")
            {
                let scope = Scope(vec![open]);
                let o = scope.outcome(&as_person, action);
                if o != Outcome::Deny {
                    let rule = deciding(&scope, &as_person, action, o).cloned();
                    lines.insert("everyone".into(), Line { kind: "everyone", id: "everyone".into(), name: "every signed-in person: an upstream that takes their own sign-in".into(), user: None, handle: None, outcome: o, rule, role: Some(json!({ "own": true })), ask_otherwise: false, private: false, expires_at: None, last_used_at: None });
                }
            }
        }

        // People, through their sessions: the members of the projects it's in (as a person's grant
        // sees them: a canvas counts only where it trusts), and whoever owns it themselves.
        if member_product && let Target::One(r) = &as_person {
            let mut who: Vec<String> = Vec::new();
            if let Some(ws) = self.workspace.get() {
                // And of those it's shared with on its own.
                let shared = match (crate::catalog::workspace_kind(&ask.product).map(roll_workspace::Kind::parse), r.id.as_deref()) {
                    (Some(Ok(kind)), Some(id)) => ws.shared_to(kind, id).map_err(|e| Error::Internal(format!("reading who it's shared with: {e}")))?,
                    _ => Vec::new(),
                };
                for p in r.project.iter().chain(&r.also_in).chain(&shared) {
                    who.extend(ws.roles_in(p).map_err(|e| Error::Internal(format!("reading members: {e}")))?.into_iter().map(|(u, _)| u));
                }
            }
            if let (Some(f), Some(id)) = (self.resolvers.owner.get(ask.product.as_str()), r.id.as_deref()) {
                who.extend(f(id).filter(|u| u.starts_with("usr_")));
            }
            who.sort();
            who.dedup();
            for u in who.iter().filter(|u| !runs.is_empty() || mine.is_none_or(|m| m == u.as_str())) {
                if lines.contains_key(u.as_str()) {
                    continue;
                }
                let Some(all) = self.session_reach(u, &ask.product, &as_person, action, &mut people)? else { continue };
                let (o, rule, role) = match mine.is_none_or(|m| m == u.as_str()) {
                    true => all,
                    false => match Self::through(&runs, u, &as_person, action, &people) {
                        Some(here) => here,
                        None => {
                            outside = true;
                            continue;
                        }
                    },
                };
                let Some(p) = people.get(u.as_str()).and_then(Option::as_ref) else { continue };
                if p.admin {
                    continue;
                }
                lines.insert(u.clone(), Line { kind: "person", id: u.clone(), name: format!("{}'s session", p.handle), user: Some(u.clone()), handle: Some(p.handle.clone()), outcome: o, rule, role: Some(role), ask_otherwise: false, private: false, expires_at: None, last_used_at: None });
            }
        }

        // Grants: one pass over every unexpired one.
        for g in self.store.unexpired(now)? {
            let theirs = mine.is_none_or(|m| g.user.as_deref() == Some(m));
            if (!theirs && runs.is_empty()) || crate::standing_with(&g, now, || Ok(&policy))? != crate::Standing::Honoured {
                continue;
            }
            let scope = g.effective_rules(now, |r| policy.asks_again(r)).at(at);
            let (o, rule) = match g.user.as_deref() {
                // The operator's: its rules decide.
                None => {
                    let o = scope.outcome(&target, action);
                    (o, deciding(&scope, &target, action, o).cloned())
                }
                Some(u) => match self.person_now(u, &mut people).map(|p| p.admin) {
                    // Its person can't sign in: it works for nothing.
                    None => continue,
                    // An admin's token is the operator's, narrowed by its rules.
                    Some(true) => {
                        let o = scope.outcome(&target, action);
                        (o, deciding(&scope, &target, action, o).cloned())
                    }
                    // Anyone else's reaches only what their account does, and on a member
                    // product only what their session allows too (the gate's `within`).
                    Some(false) => {
                        if !USER_REACH.contains(&ask.product.as_str()) {
                            continue;
                        }
                        let o = scope.outcome(&as_person, action);
                        if o == Outcome::Deny && !g.ask_otherwise {
                            continue;
                        }
                        if member_product && self.session_reach(u, &ask.product, &as_person, action, &mut people)?.is_none_or(|(s, _, _)| s != Outcome::Allow) {
                            continue;
                        }
                        (o, deciding(&scope, &as_person, action, o).cloned())
                    }
                },
            };
            let (outcome, ask_otherwise) = match o {
                Outcome::Deny if g.ask_otherwise => (Outcome::Ask, true),
                Outcome::Deny => continue,
                o => (o, false),
            };
            // Another's: there when it's the project's own (all its rules name it, or this) or its
            // person reaches this through the project. What it's called and its rules can be about
            // other projects, so they're told only of the project's own; of the others, the role
            // here that bounds them.
            let (mut name, mut rule, mut role, mut private) = (g.name.clone(), rule, None, false);
            if !theirs {
                let names_it = |r: &Rule| r.product == ask.product && matches!(&r.resources, Resources::Some(v) if v.iter().all(|s| matches!(s, Selector::Id { id, .. } if Some(id) == ask.resource.as_ref())));
                let confined = |r: &Rule| names_it(r) || roll_auth::roles::confined_within(&Scope(vec![r.clone()]), false, |p| runs.iter().any(|r| r == p));
                let own = !g.ask_otherwise && g.rules.0.iter().chain(g.temporary.iter().map(|t| &t.rule)).all(confined);
                let here = g.user.as_deref().filter(|u| people.get(*u).and_then(Option::as_ref).is_some_and(|p| !p.admin)).and_then(|u| Self::through(&runs, u, &as_person, action, &people));
                if !own && here.is_none() {
                    outside = true;
                    continue;
                }
                if !own || (g.kind == "workload" && g.user.is_some()) {
                    name = match grant_kind(&g) {
                        "oauth" => "a connection",
                        "workload" => "an agent at work",
                        _ => "a token",
                    }
                    .into();
                    if !own {
                        rule = None;
                        role = here.map(|(_, _, role)| role);
                    }
                    private = true;
                }
            }
            let handle = g.user.as_deref().and_then(|u| people.get(u)).and_then(Option::as_ref).map(|p| p.handle.clone());
            lines.insert(g.id.clone(), Line { kind: grant_kind(&g), id: g.id.clone(), name, user: g.user.clone(), handle, outcome, rule, role, ask_otherwise, private, expires_at: g.expires_at, last_used_at: g.last_used_at });
        }

        // The guardrails (the policy's `never`): whoever one refuses can't, whatever their rules or
        // role, so they're left out and the answer names the entry. Only the operator's token
        // passes (admins too under `exempt_admins`). One for agents only holds their MCP calls:
        // named, nobody left out.
        let guard = crate::guardrails::Guard::new(&policy, false, false);
        let (held, held_person) = (guard.refuses(&target, action), guard.refuses(&as_person, action));
        let admin = |u: Option<&str>| u.and_then(|u| people.get(u)).and_then(Option::as_ref).is_some_and(|p| p.admin);
        lines.retain(|_, l| {
            let by = match l.kind {
                "operator" => None,
                "admin" if policy.exempt_admins => None,
                "admin" => held,
                "person" | "everyone" => held_person,
                _ if l.user.is_some() && admin(l.user.as_deref()) => held.filter(|_| !policy.exempt_admins),
                _ if l.user.is_some() => held_person,
                _ => held,
            };
            by.is_none()
        });
        let agents = crate::guardrails::Guard::new(&policy, true, false).refuses(&target, action).filter(|i| held != Some(*i));
        let named = |i: Option<usize>| i.and_then(|i| policy.never.get(i).map(|n| json!({ "index": i, "text": n.text(), "entry": n })));
        let total = lines.len();
        let page: Vec<Line> = lines.into_values().filter(|l| ask.after.as_deref().is_none_or(|a| l.id.as_str() > a)).take(limit + 1).collect();
        let next = (page.len() > limit).then(|| page[limit - 1].id.clone());
        let page = &page[..page.len().min(limit)];
        let mut out = json!({
            "product": ask.product,
            "resource": ask.resource,
            "action": action,
            "lines": page,
            "total": total,
            "next": next,
            "seen": match (mine, runs.is_empty()) {
                (None, _) => "everyone",
                (_, false) => "project",
                _ => "own",
            },
        });
        if outside {
            out["outside"] = json!(true);
        }
        if let Some(g) = named(held.or(held_person)) {
            out["never"] = g;
        }
        if let Some(g) = named(agents) {
            out["agents_never"] = g;
        }
        if !member_product && ask.resource.is_some() {
            out["people"] = json!(format!("{} decides people's own reach itself (not through project roles): only grants, admins and the operator are listed", ask.product));
        }
        Ok(out)
    }

    /// `user` as they are now, looked up once: `None` once they can't sign in.
    fn person_now<'a>(&self, user: &str, people: &'a mut HashMap<String, Option<Person>>) -> Option<&'a Person> {
        if !people.contains_key(user) {
            let p = self.people.get().and_then(|s| s.person_now(user).ok().flatten()).map(|p| Person { handle: p.handle, admin: p.admin, session: None });
            people.insert(user.to_string(), p);
        }
        people.get(user).and_then(Option::as_ref)
    }

    /// What `user`'s roles in `runs` alone decide for `action` on `target`, their session built
    /// already ([`Self::session_reach`]). `None`: a no there.
    fn through(runs: &[String], user: &str, target: &Target, action: Action, people: &HashMap<String, Option<Person>>) -> Option<(Outcome, Option<Rule>, Value)> {
        let (_, memberships, _) = people.get(user)?.as_ref()?.session.as_ref()?;
        memberships.iter().filter(|m| runs.contains(&m.project)).find_map(|m| {
            let scope = Scope(roll_auth::roles::rules(m));
            let o = scope.outcome(target, action);
            (o != Outcome::Deny).then(|| (o, deciding(&scope, target, action, o).cloned(), json!({ "project": m.project, "role": m.role })))
        })
    }

    /// What `user`'s session decides for `action` on `target` (`None`: they can't sign in, or it's
    /// a no), the rule, and the membership whose role gives it (`{"own": true}`: their own
    /// resource). Their session is built once.
    fn session_reach(&self, user: &str, product: &str, target: &Target, action: Action, people: &mut HashMap<String, Option<Person>>) -> Result<Option<(Outcome, Option<Rule>, Value)>> {
        if self.person_now(user, people).is_none() {
            return Ok(None);
        }
        let Some(Some(p)) = people.get_mut(user) else { return Ok(None) };
        if p.session.is_none() {
            let memberships = match self.workspace.get() {
                Some(ws) => ws.memberships_of(user).map_err(|e| Error::Internal(format!("reading memberships: {e}")))?,
                None => Vec::new(),
            };
            let mut scope = roll_auth::roles::session_scope(&memberships);
            let shared = self.shared_with(user, &memberships)?;
            scope.0.extend(shared.iter().flat_map(roll_auth::roles::shared_rules));
            scope.0.extend(self.own_rule(product, user));
            p.session = Some((scope, memberships, shared));
        }
        let Some((scope, memberships, shared)) = &p.session else { return Ok(None) };
        let o = scope.outcome(target, action);
        if o == Outcome::Deny {
            return Ok(None);
        }
        let role = memberships
            .iter()
            .find(|m| Scope(roll_auth::roles::rules(m)).outcome(target, action) == o)
            .map(|m| json!({ "project": m.project, "role": m.role }))
            .or_else(|| {
                let t = shared.iter().find(|t| Scope(roll_auth::roles::shared_rules(t)).outcome(target, action) == o)?;
                Some(json!({ "project": t.through.project, "role": t.through.role, "shared": t.access }))
            })
            .unwrap_or_else(|| json!({ "own": true }));
        Ok(Some((o, deciding(scope, target, action, o).cloned(), role)))
    }
}

/// `GET /v1/access/reach`: the operator (and admins) see everyone; a person who isn't an admin,
/// or their token, sees their own lines, and what reaches it through a project they're an admin of.
pub(crate) async fn route(State(a): State<Arc<Access>>, ext: Extensions, Query(ask): Query<Ask>) -> Result<Json<Value>> {
    let who = crate::api::who(&a, &ext)?;
    let asker = who.mine().map(|u| Asker {
        user: u.to_string(),
        token: match &who {
            crate::api::Who::Grant(g) if g.kind != roll_auth::GrantKind::Session => Some(g.scope.as_ref().clone()),
            _ => None,
        },
    });
    let admins = match (&asker, a.people.get()) {
        (None, Some(people)) => people.admins().await.map_err(|e| Error::Internal(format!("reading admins: {e}")))?,
        _ => Vec::new(),
    };
    a.learn_default_account(&ask.product).await.map_err(|why| Error::Code(503, "unavailable", why))?;
    let out = tokio::task::spawn_blocking(move || a.reach(&ask, asker.as_ref(), &admins)).await.map_err(|e| Error::Internal(e.to_string()))??;
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    /// Each product's kind is one its catalogue rows name its resources by.
    #[test]
    fn kinds_are_the_catalogues() {
        for p in roll_auth::scope::PRODUCTS {
            let Some(kind) = super::kind(p) else { continue };
            let named = crate::catalog::rows().iter().any(|r| r.product == *p && matches!(r.target, crate::catalog::Tgt::Param(_, k) if k == kind));
            assert!(named, "{p}: no catalogue row names its resources as {kind}");
        }
    }
}
