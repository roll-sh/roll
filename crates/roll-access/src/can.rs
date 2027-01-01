//! What whoever asks may do on a project's cards (docs/workspace.md, "What you may do here"):
//! `GET /v1/workspace/projects/{id}/can`, for a page to know which buttons to show before it asks
//! for anything. It decides nothing: every request is still decided when it's made.
//!
//! Decided by the evaluator itself, as `POST /v1/access/check` and [`crate::reach`] do: the
//! caller's [`Scope::outcome`] on the [`Target`] the gate builds for each card, within the policy's
//! guardrails, and what their project's elevation policy would let them ask for. A quota, an
//! agent's approvals and unusual behaviour are a request's own and aren't read here.
//!
//! One read of the caller's rights, one of the project, and what the gate reads to resolve each
//! card, in [`WORKERS`] at a time; an app's environments come for all of its page at once.

use crate::guardrails::Guard;
use crate::{Access, Error, Result, TrustMemo};
use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::Extensions;
use roll_auth::roles::{MEMBER_PRODUCTS, Role};
use roll_auth::scope::{Action, Outcome, PRODUCTS, Resource, Scope, Target};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Cards an answer holds; the rest come after `next`.
pub const CARDS: usize = 200;
/// Environments an answer names for one card; `more` says there are others.
pub const ENVIRONMENTS: usize = 100;
/// Cards resolved at once: what each reads is waited for, not computed.
const WORKERS: usize = 8;
/// What an answer names: every action but `scan`, which no page of a card does.
const ACTIONS: [Action; 6] = [Action::Read, Action::Write, Action::Delete, Action::Reveal, Action::Deploy, Action::Admin];
/// The Secrets card's key: it's on every project's canvas without being placed there.
const SECRETS: &str = "secrets";
/// An environment nobody can have (names are lowercase words): what holds in one nobody made yet.
const UNMADE: &str = "?";
/// What stands for a card's branches where each has its own mark ([`crate::Resolvers::protected_whole`]).
const OPEN: &str = "open";
const PROTECTED: &str = "protected";

/// One of a resource's environments, as its product knows it ([`crate::Resolvers::environments_of`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvSeen {
    pub name: String,
    /// What rules call it: `preview` for a preview's own, else its name.
    pub ruled: String,
    pub protected: Option<bool>,
}

/// A card's environments: `Err` when they couldn't be read.
type Envs<'a> = std::result::Result<&'a [EnvSeen], &'a String>;

/// What goes through on one card, or in one environment of it.
#[derive(Clone, Debug, Default, Serialize)]
struct Right {
    /// `None`: there's no such mark.
    protected: Option<bool>,
    can: Vec<Action>,
    /// What they can't, but could ask for.
    ask: Vec<Action>,
    /// When what's in `can` only for a while ends (unix ms); the rest of `can` isn't here.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    until: BTreeMap<Action, i64>,
}

#[derive(Debug, Serialize)]
struct Card {
    #[serde(flatten)]
    whole: Right,
    /// Whether the project's people reach it by their role here, whoever asks: what somebody
    /// invited gets. Its product is open to members, and it counts as this project's for a person
    /// (docs/members.md, "The canvas rule").
    members: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    environments: Option<BTreeMap<String, Right>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    more: bool,
}

/// The project itself.
#[derive(Serialize)]
struct Here {
    can: Vec<Action>,
    ask: Vec<Action>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    until: BTreeMap<Action, i64>,
    /// Whether they may move its cards (`PATCH …/canvas`).
    arrange: bool,
    create: Vec<&'static str>,
}

impl Right {
    fn reads(&self) -> bool {
        self.can.contains(&Action::Read)
    }
}

/// What holds in every one of `rights`, never more.
fn strictest(rights: &[Right]) -> Right {
    let every = |f: &dyn Fn(&Right, &Action) -> bool| ACTIONS.into_iter().filter(|a| rights.iter().all(|r| f(r, a))).collect::<Vec<_>>();
    let can = every(&|r, a| r.can.contains(a));
    let ask = every(&|r, a| r.can.contains(a) || r.ask.contains(a)).into_iter().filter(|a| !can.contains(a)).collect();
    let until = can.iter().filter_map(|a| Some((*a, rights.iter().filter_map(|r| r.until.get(a).copied()).min()?))).collect();
    Right { protected: rights.iter().filter_map(|r| r.protected).reduce(|a, b| a || b), can, ask, until }
}

/// Rights held for a while beside the lasting ones: a person's elevations, a token's temporary
/// rules.
struct Borrowed {
    lasting: Scope,
    rules: Vec<(Scope, i64)>,
}

impl Borrowed {
    fn new(lasting: Scope, temporary: &[crate::store::TempRule], now: i64) -> Option<Borrowed> {
        let rules: Vec<_> = temporary.iter().filter(|t| t.until > now).map(|t| (Scope(vec![t.rule.clone()]).at(now), t.until)).collect();
        (!rules.is_empty()).then(|| Borrowed { lasting: lasting.at(now), rules })
    }

    /// When `action` on `target`, allowed now, ends: the last rule that gives it. `None`: it lasts.
    fn ends(&self, target: &Target, action: Action) -> Option<i64> {
        if self.lasting.outcome(target, action) == Outcome::Allow {
            return None;
        }
        self.rules.iter().filter(|(r, _)| r.outcome(target, action) == Outcome::Allow).map(|(_, until)| *until).max()
    }
}

/// Whose answer it is, resolved once.
struct Asker {
    /// The operator, or an admin account: the guardrails alone hold them.
    all: bool,
    scope: Scope,
    /// What a person's token acts within, on member products.
    within: Option<Scope>,
    /// A token that asks a person for whatever its rules don't allow.
    ask_otherwise: bool,
    person: bool,
    guard: Guard,
    /// The project whose policy a person's session could ask under, and the roles it offers.
    offers: Option<(String, Vec<Role>)>,
    /// Its own, and those of the person it acts within.
    borrowed: Vec<Borrowed>,
    /// When the first right that's only for a while ends, a token's own end included.
    until: Option<i64>,
}

impl Asker {
    /// What `action` on `target` answers now: allowed, to be asked for, or neither.
    fn one(&self, target: &Target, action: Action) -> Outcome {
        if self.guard.refuses(target, action).is_some() {
            return Outcome::Deny;
        }
        if self.all {
            return Outcome::Allow;
        }
        if let Some(w) = &self.within
            && w.outcome(target, action) != Outcome::Allow
        {
            return Outcome::Deny;
        }
        match self.scope.outcome(target, action) {
            Outcome::Allow => Outcome::Allow,
            Outcome::Ask => Outcome::Ask,
            Outcome::Deny if self.ask_otherwise => Outcome::Ask,
            Outcome::Deny => match &self.offers {
                Some((project, roles)) if crate::elevation::offered(roles, project, target, action).is_some() => Outcome::Ask,
                _ => Outcome::Deny,
            },
        }
    }

    fn right(&self, target: &Target, protected: Option<bool>) -> Right {
        let mut r = Right { protected, ..Default::default() };
        for a in ACTIONS {
            match self.one(target, a) {
                Outcome::Allow => {
                    r.can.push(a);
                    r.until.extend(self.borrowed.iter().filter_map(|b| b.ends(target, a)).min().map(|t| (a, t)));
                }
                Outcome::Ask => r.ask.push(a),
                Outcome::Deny => {}
            }
        }
        r
    }
}

/// The product whose resources are workspace kind `kind`'s cards.
fn product_of(kind: &str) -> Option<&'static str> {
    PRODUCTS.iter().copied().find(|p| crate::catalog::workspace_kind(p) == Some(kind))
}

impl Access {
    async fn asker(self: &Arc<Self>, ext: &Extensions, project: &str) -> Result<Asker> {
        use crate::api::Who;
        let policy = self.policy_now()?;
        let now = code_sql::now_ms();
        let everything = |exempt| Asker { all: true, scope: Scope::default(), within: None, ask_otherwise: false, person: false, guard: Guard::new(&policy, false, exempt), offers: None, borrowed: Vec::new(), until: None };
        // The gate puts a person's session on their request as a grant: they're still a person,
        // who may ask, and whose elevations end.
        let person = ext.get::<roll_auth::SignedIn>().filter(|u| !u.admin && roll_auth::Grant::on(ext).is_some_and(|g| g.kind == roll_auth::GrantKind::Session));
        let who = match person {
            Some(u) => Who::User(u.clone()),
            None => crate::api::who(self, ext)?,
        };
        match who {
            Who::Operator => Ok(everything(policy.exempt_admins || ext.get::<roll_auth::SignedIn>().is_none())),
            Who::User(u) => {
                let (a, user, ses, p) = (self.clone(), u.user.clone(), u.session.clone(), project.to_string());
                blocking(move || {
                    let s = a.session_at(&user, Some(ses.as_str()).filter(|s| !s.is_empty()), now)?;
                    let own: Vec<_> = MEMBER_PRODUCTS.iter().filter_map(|m| a.own_rule(m, &user)).collect();
                    let with_own = |s: &Scope| Scope(s.0.iter().chain(&own).cloned().collect());
                    let until = s.elevations.iter().filter(|t| roll_auth::roles::names_project(&Scope(vec![t.rule.clone()]), &p)).map(|t| t.until).min();
                    let borrowed = Borrowed::new(with_own(&s.standing), &s.elevations, now).into_iter().collect();
                    let offers = a.elevation_roles(&user, &p).map(|r| (p, r));
                    Ok(Asker { all: false, scope: with_own(&s.grant.scope).at(now), within: None, ask_otherwise: false, person: true, guard: Guard::new(&policy, false, false), offers, borrowed, until })
                })
                .await
            }
            Who::Grant(g) => {
                let user = g.user.as_deref().map(str::to_string);
                let held = crate::decide::Held { scope: g.scope.as_ref().clone(), ask_otherwise: g.ask_otherwise, user, named: None, person: false, admin: false, token: true, session: None };
                let held = self.person_of(held).await?.map_err(|d| Error::Forbidden(d.why.unwrap_or_default()))?;
                let (a, id) = (self.clone(), g.id.to_string());
                blocking(move || {
                    let stored = a.store.get(&id).ok();
                    let mut borrowed: Vec<_> = stored.iter().filter_map(|g| Borrowed::new(g.rules.clone(), &g.temporary, now)).collect();
                    let within = match held.user.as_deref().filter(|_| held.person) {
                        None => None,
                        Some(u) => {
                            let s = a.session_within(&id, u)?;
                            let own: Vec<_> = MEMBER_PRODUCTS.iter().filter_map(|m| a.own_rule(m, u)).collect();
                            let with_own = |s: &Scope| Scope(s.0.iter().chain(&own).cloned().collect());
                            borrowed.extend(Borrowed::new(with_own(&s.standing), &s.elevations, now));
                            Some(with_own(&s.grant.scope).at(now))
                        }
                    };
                    let expires = stored.and_then(|g| g.expires_at).filter(|t| *t > now);
                    let until = borrowed.iter().flat_map(|b| b.rules.iter().map(|(_, t)| *t)).chain(expires).min();
                    let guard = Guard::new(&policy, false, policy.exempt_admins && held.admin);
                    Ok(Asker { all: false, scope: held.scope.at(now), within, ask_otherwise: held.ask_otherwise, person: held.person, guard, offers: None, borrowed, until })
                })
                .await
            }
        }
    }

    /// One card's answer, or `None` when the gate can't say: a product that decides about people
    /// itself (roll code), or what the gate would answer 503 for, since what the card is about couldn't
    /// be read ([`Resource::unread`]). That's never told as "you may not".
    fn card(&self, asker: &Asker, project: &str, (product, kind, id): (&'static str, &str, &str), envs: Option<Envs<'_>>, memo: &mut TrustMemo) -> Option<Card> {
        if asker.person && !MEMBER_PRODUCTS.contains(&product) {
            // A person's rules never name it, so there's nothing to look up.
            return (!self.resolvers.person_reach.contains_key(product)).then(|| Card { whole: Right::default(), members: false, environments: None, more: false });
        }
        // The default Tasks server is the product: its queues and topics are resources of their own.
        let Some(r) = ((product, id) != ("tasks", "default")).then(|| self.resource_with(asker.person, product, kind, id, memo)) else {
            return Some(Card { whole: asker.right(&Target::Product { product: product.into() }, None), members: false, environments: None, more: false });
        };
        // A member's look at it is the asker's own, for a person.
        let theirs = (MEMBER_PRODUCTS.contains(&product) && !asker.person).then(|| self.resource_with(true, product, kind, id, memo));
        if r.unread || theirs.as_ref().is_some_and(|r| r.unread) || matches!(envs, Some(Err(_))) {
            return None;
        }
        let ours = |r: &Resource| r.project.as_deref() == Some(project) || r.also_in.iter().any(|p| p == project);
        let members = MEMBER_PRODUCTS.contains(&product) && ours(theirs.as_ref().unwrap_or(&r));
        // A mark is named to who may read what has it, as an environment is.
        let whole = asker.right(&Target::One(r.clone()), r.protected);
        let whole = Right { protected: whole.protected.filter(|_| whole.reads()), ..whole };
        let Some(envs) = envs.and_then(std::result::Result::ok) else {
            // One that's marked whole has branches with a mark of their own: what holds for either.
            let marks = self.resolvers.protected_whole.contains_key(product).then(|| {
                [(OPEN, false), (PROTECTED, true)].map(|(name, mark)| (name.to_string(), asker.right(&Target::One(Resource { protected: Some(mark), ..r.clone() }), Some(mark)))).into()
            });
            return Some(Card { whole, members, environments: marks, more: false });
        };
        let at = |ruled: &str, protected: Option<bool>| asker.right(&Target::One(Resource { environment: Some(ruled.into()), protected, ..r.clone() }), protected);
        let mut each: Vec<(String, Right)> = envs.iter().map(|e| (e.name.clone(), at(&e.ruled, e.protected))).collect();
        // The card's own answer stands in for an environment the page doesn't know yet, so it's
        // what holds in all of them, one nobody made and one the policy names included.
        let mut all: Vec<Right> = std::iter::once(whole).chain(each.iter().map(|(_, r)| r.clone())).collect();
        let marked = strictest(&all).protected.filter(|_| all.iter().any(Right::reads));
        all.extend(asker.guard.environments().chain([UNMADE]).map(|e| at(e, Some(true))));
        each.retain(|(_, r)| r.reads());
        let more = each.len() > ENVIRONMENTS;
        each.truncate(ENVIRONMENTS);
        Some(Card { whole: Right { protected: marked, ..strictest(&all) }, members, environments: Some(each.into_iter().collect()), more })
    }

    /// Whether this node runs `product`. What has no switch of its own (`ROLL_PRODUCTS`) always runs.
    pub(crate) fn runs(&self, product: &str) -> bool {
        let on = &self.config.products;
        on.is_empty() || matches!(product, "workspace" | "access" | "mcp") || on.iter().any(|p| p == product)
    }

    /// The kinds the caller may make here now: as each product's create, named in `project`, is
    /// decided. A product that decides about people itself isn't listed for them.
    fn makes(&self, asker: &Asker, project: &str) -> Vec<&'static str> {
        let none = (axum::http::HeaderMap::new(), json!({}));
        roll_workspace::Kind::ALL
            .iter()
            .filter(|k| {
                let Some(product) = product_of(k.as_str()).filter(|p| self.runs(p)) else { return false };
                // No token makes one (a Tasks server): only roll's own admins do.
                let Some(row) = crate::catalog::creates(product) else { return asker.all && asker.one(&Target::Product { product: product.into() }, Action::Write) == Outcome::Allow };
                let target = Target::Create { product: product.into(), project: Some(project.into()), environment: None, unprotected: row.makes_unprotected };
                asker.one(&target, row.action_with("POST", &[], Some(&none.1), &none.0)) == Outcome::Allow
            })
            .map(|k| k.as_str())
            .collect()
    }

    /// The answer for `project`: the cards `only` names (empty: every one), after `after`. Blocking.
    fn can(&self, asker: &Asker, project: &str, only: &[String], after: Option<&str>) -> Result<Value> {
        let ws = self.workspace.get().ok_or_else(|| Error::NotFound(format!("no project {project}")))?;
        let p = ws.get(roll_workspace::Scope::All, project).map_err(|e| match e {
            roll_workspace::Error::NotFound(m) => Error::NotFound(m),
            e => Error::Internal(format!("reading the project: {e}")),
        })?;
        let mut cards: Vec<(String, &'static str, &'static str, String)> = Vec::new();
        if self.resolvers.environments_of.contains_key(SECRETS) {
            cards.push((SECRETS.into(), "secrets", "project", project.into()));
        }
        cards.extend(p.resources.iter().filter_map(|r| {
            // (They aren't shown its card either.)
            let product = product_of(r.kind.as_str()).filter(|p| !(asker.person && self.tried_out(p)))?;
            Some((format!("{}:{}", r.kind.as_str(), r.r#ref), product, crate::reach::kind(product).unwrap_or(""), r.r#ref.clone()))
        }));
        // And what's shared with it on its own, which is on its canvas too.
        let seen = if asker.person { roll_workspace::Scope::Member("") } else { roll_workspace::Scope::All };
        let shared = ws.things_shared_with(seen, project).map_err(|e| Error::Internal(format!("reading what's shared with the project: {e}")))?;
        cards.extend(shared.iter().filter_map(|(kind, r)| {
            let product = product_of(kind.as_str())?;
            Some((format!("{}:{r}", kind.as_str()), product, crate::reach::kind(product).unwrap_or(""), r.clone()))
        }));
        let shared: Vec<String> = shared.into_iter().map(|(kind, r)| format!("{}:{r}", kind.as_str())).collect();
        // One that isn't on this canvas is missing, as one that doesn't exist is.
        cards.retain(|(key, ..)| (only.is_empty() || only.contains(key)) && after.is_none_or(|a| key.as_str() > a));
        cards.sort();
        cards.dedup();
        let next = (cards.len() > CARDS).then(|| cards[CARDS - 1].0.clone());
        cards.truncate(CARDS);

        // Every environment of the page's cards, a product at a time.
        let mut envs: HashMap<(&str, String), std::result::Result<Vec<EnvSeen>, String>> = HashMap::new();
        for (product, f) in &self.resolvers.environments_of {
            let ids: Vec<String> = cards.iter().filter(|(_, p, ..)| p == product).map(|(.., id)| id.clone()).collect();
            if !ids.is_empty() {
                envs.extend(f(&ids).into_iter().map(|(id, e)| {
                    if let Err(e) = &e {
                        tracing::warn!(product, resource = %id, error = %e, "access: a card's environments couldn't be read");
                    }
                    ((*product, id), e)
                }));
            }
        }
        let resolved: Vec<(String, Option<Card>)> = std::thread::scope(|s| {
            let each = cards.len().div_ceil(WORKERS).max(1);
            let (envs, shared) = (&envs, &shared);
            let workers: Vec<_> = cards
                .chunks(each)
                .map(|part| {
                    s.spawn(move || {
                        let mut memo = TrustMemo::default();
                        part.iter()
                            .map(|(key, product, kind, id)| {
                                let e = self.resolvers.environments_of.contains_key(product).then(|| envs.get(&(*product, id.clone())).map_or(Ok(&[][..]), |e| e.as_ref().map(Vec::as_slice)));
                                let mut card = self.card(asker, project, (product, kind, id), e, &mut memo);
                                // Its people reach it by their role here, as one of their own.
                                if let Some(card) = card.as_mut().filter(|_| shared.contains(key)) {
                                    card.members = true;
                                }
                                (key.clone(), card)
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().map_err(|_| Error::Internal("deciding a card failed".into()))).collect::<Result<Vec<_>>>()
        })?
        .into_iter()
        .flatten()
        .collect();
        let here = self.resource_as(asker.person, "workspace", "project", project);
        let canvas = roll_auth::scope::Resource { index: Some(roll_auth::scope::CANVAS.into()), ..here.clone() };
        let arrange = asker.one(&Target::One(canvas), Action::Write) == Outcome::Allow;
        let own = asker.right(&Target::One(here), None);
        Ok(json!({
            "project": Here { can: own.can, ask: own.ask, until: own.until, arrange, create: self.makes(asker, project) },
            "resources": resolved.into_iter().collect::<BTreeMap<_, _>>(),
            "until": asker.until,
            "next": next,
        }))
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::Internal(e.to_string()))?
}

/// `GET /v1/workspace/projects/{id}/can?resource=<card>…&after=`: the gate has let the caller read
/// the project (somebody who isn't in it got its 404).
pub(crate) async fn route(State(a): State<Arc<Access>>, ext: Extensions, Path(project): Path<String>, RawQuery(q): RawQuery) -> Result<Json<Value>> {
    let (mut only, mut after) = (Vec::new(), None);
    for (k, v) in url::form_urlencoded::parse(q.as_deref().unwrap_or_default().as_bytes()) {
        match k.as_ref() {
            "resource" if only.len() < CARDS => only.push(v.into_owned()),
            "resource" => return Err(Error::BadRequest(format!("at most {CARDS} resources at once"))),
            "after" => after = Some(v.into_owned()),
            k => return Err(Error::BadRequest(format!("{k:?}: resource and after are what this reads"))),
        }
    }
    let asker = a.asker(&ext, &project).await?;
    Ok(Json(blocking(move || a.can(&asker, &project, &only, after.as_deref())).await?))
}
