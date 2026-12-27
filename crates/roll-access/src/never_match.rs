//! Rules that can never match (docs/permissions.md, "Rules that match nothing"): a preview named by
//! its own name, a product without environments or folders narrowed to some, an action the
//! product has none of. It's refused where a person writes it, and what was saved before is named
//! in the checkup. A guardrail like the first two holds more than it says, never nothing
//! (`guardrails/untold.rs`), and is named there all the same.
//!
//! What a product has comes from the catalogue, never from a second list. Only what a person or a
//! token writes is checked: rules roll makes itself, and ones kept as they were, go on. A preview's own
//! name may still hold for an environment a person named that way, so what's said of it says so:
//! nobody takes away a guardrail that works.

use crate::catalog::{self, Act, EnvFrom};
use crate::guardrails::Never;
use crate::{Actions, Error, Policy, Result};
use roll_auth::scope::{Action, PREVIEW, Rule, Scope, env_covers, names_one_preview};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::LazyLock;

/// What the catalogue's routes of one product can be about.
#[derive(Default)]
struct Has {
    actions: Actions,
    environments: bool,
    folders: bool,
}

static HAS: LazyLock<HashMap<&'static str, Has>> = LazyLock::new(|| {
    use Action::*;
    let mut out: HashMap<&'static str, Has> = HashMap::new();
    for row in catalog::rows() {
        let has = out.entry(row.product).or_default();
        let actions = match row.act {
            Act::Is(a) => Actions::of(&[a]),
            Act::ByMethod => match row.method {
                "GET" | "HEAD" => Actions::of(&[Read]),
                "DELETE" => Actions::of(&[Delete]),
                "*" => Actions::of(&[Read, Write, Delete]),
                _ => Actions::of(&[Write]),
            },
            Act::ProductionIf(_) => Actions::of(&[Write, Deploy]),
            Act::GitPush => Actions::of(&[Write, Delete, Deploy]),
            Act::Pinned(_) => Actions::of(&[Read, Write, Delete]),
            // Read from the body by a function: any of these. `deploy` only where one says so
            // (a debug build checks it on every request, `Row::action_with`).
            Act::Body(_) | Act::Raw(_) if DEPLOYS.contains(&row.product) => Actions::of(&[Read, Write, Delete, Reveal, Admin, Deploy]),
            Act::Body(_) | Act::Raw(_) => Actions::of(&[Read, Write, Delete, Reveal, Admin]),
        };
        has.actions = has.actions.union(actions).union(Actions::of(row.capable));
        if let Some(more) = row.needs_too {
            has.actions = has.actions.union(Actions::of(&more(&serde_json::Value::Null)));
        }
        if !row.reveals.is_empty() {
            has.actions = has.actions.union(Actions::of(&[Reveal]));
        }
        if row.admin_if.is_some() || row.admin_if_field.is_some() {
            has.actions = has.actions.union(Actions::of(&[Admin]));
        }
        has.environments |= !matches!(row.env, EnvFrom::None);
        has.folders |= row.path_query.is_some() || row.path_body.is_some();
    }
    out
});

/// The products with a body that can make a request a `deploy`.
const DEPLOYS: [&str; 2] = ["apps", "code"];

/// Whether any request about `product` can be `action`.
pub(crate) fn can_be(product: &str, action: Action) -> bool {
    product == "*" || HAS.get(product).is_some_and(|h| h.actions.has(action))
}

/// The products some of whose routes have what `f` asks, in words.
fn those(f: impl Fn(&Has) -> bool) -> String {
    let mut names: Vec<&str> = HAS.iter().filter(|(_, h)| f(h)).map(|(p, _)| *p).collect();
    names.sort_unstable();
    names.join(", ")
}

/// Why one of these environments never matches in `product`, if one doesn't.
fn environments(product: &str, list: &[String]) -> Option<String> {
    if let Some(e) = list.iter().find(|e| names_one_preview(e)) {
        return Some(format!("{e:?} matches no preview: rules know every preview's environment as {PREVIEW:?}, so write {PREVIEW:?}, which stands for all of them (it holds only for an environment somebody made and named so themselves)"));
    }
    (product == "previews" && !list.iter().any(|e| env_covers(e, PREVIEW))).then(|| format!("a preview's environment is always {PREVIEW:?}, never {}", list.join(", ")))
}

/// Why `product` has none of `actions` (`every`: why it lacks one of them).
fn actions(product: &str, actions: &[Action], every: bool) -> Option<String> {
    let lacking: Vec<&str> = actions.iter().filter(|a| !can_be(product, **a)).map(|a| a.as_str()).collect();
    if lacking.is_empty() || (!every && lacking.len() < actions.len()) {
        return None;
    }
    let there: Vec<&str> = Action::ALL.iter().filter(|a| can_be(product, **a)).map(|a| a.as_str()).collect();
    Some(if there.is_empty() {
        format!("no request is about {product} yet, so nothing matches it")
    } else {
        format!("nothing in {product} is {}: its actions are {}", lacking.join(" or "), there.join(", "))
    })
}

/// Why `r` matches nothing, or an environment it names doesn't.
fn rule(r: &Rule) -> Option<String> {
    let has = |f: fn(&Has) -> bool| r.product == "*" || HAS.get(r.product.as_str()).is_none_or(f);
    let named: Vec<Action> = r.actions.keys().copied().collect();
    actions(&r.product, &named, false)
        .or_else(|| {
            (r.environments.is_some() && !has(|h| h.environments))
                .then(|| format!("rules know no environments in {}, so one for some of them never matches there: leave environments out and name the project or the resources (only {} have them)", r.product, those(|h| h.environments)))
        })
        .or_else(|| r.environments.as_ref().and_then(|l| environments(&r.product, l)))
        .or_else(|| (r.paths.is_some() && !has(|h| h.folders)).then(|| format!("{} has no folders, so a rule for some paths never matches there (only {} has)", r.product, those(|h| h.folders))))
}

/// The first of a grant's rules that matches nothing: its place, and why.
pub(crate) fn first(rules: &Scope) -> Option<(usize, String)> {
    rules.0.iter().enumerate().find_map(|(i, r)| rule(r).map(|why| (i, why)))
}

/// Rules someone writes: one that matches nothing is refused, unless it's among `was` (what the
/// grant had: a change of something else isn't held up by it). What can't be a rule at all is
/// refused first, in the store's own words.
pub(crate) fn check(rules: &Scope, was: &Scope) -> Result<()> {
    crate::store::check_rules(rules)?;
    let mut new = rules.0.iter().enumerate().filter(|(_, r)| !was.0.contains(r));
    match new.find_map(|(i, r)| rule(r).map(|why| (i, why))) {
        Some((i, why)) => Err(Error::BadRequest(format!("rule {}: {why}", i + 1))),
        None => Ok(()),
    }
}

/// An entry of the policy that doesn't do what it says: it matches nothing, less than it names, or
/// (a guardrail limited to what roll can't tell) more.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// The policy's list it's in: `never`, `agents_ask` or `approval_rules`.
    pub list: &'static str,
    pub index: usize,
    pub why: String,
}

/// The policy's entries that don't do what they say, as they stand. An `agents_ask` or approval
/// rule for some environments also covers a request about none, so on a product without
/// environments it holds everything there, which its docs say.
pub(crate) fn policy(p: &Policy) -> Vec<Entry> {
    entries(p, |n| n.holds_more())
}

/// [`Entry`] for each: `more` says what of a guardrail's environments or folders roll can't tell.
fn entries(p: &Policy, more: impl Fn(&Never) -> Option<String>) -> Vec<Entry> {
    let listed = |product: &str, acts: Actions, envs: &Option<Vec<String>>| {
        let named: Vec<Action> = Action::ALL.into_iter().filter(|a| acts.has(*a)).collect();
        actions(product, &named, true).or_else(|| envs.as_ref().and_then(|l| environments(product, l)))
    };
    let named = |list: &'static str, why: Vec<Option<String>>| why.into_iter().enumerate().filter_map(move |(index, why)| Some(Entry { list, index, why: why? }));
    // A guardrail that names an action the product hasn't protects less than it says.
    named("never", p.never.iter().map(|n| more(n).or_else(|| listed(&n.product, Actions::of(&n.actions), &n.environments))).collect())
        .chain(named("agents_ask", p.agents_ask.iter().map(|r| listed(&r.product, r.actions, &r.environments)).collect()))
        .chain(named("approval_rules", p.approval_rules.iter().map(|r| listed(&r.product, r.actions, &r.environments)).collect()))
        .collect()
}

/// A policy someone writes over `was`: an entry that matches nothing, or names a preview by its own
/// name, is refused, unless it was there (only the operator's own token takes a guardrail away, so
/// an admin's other changes would be stuck behind it).
pub(crate) fn check_policy(p: &Policy, was: &Policy) -> Result<()> {
    let there = |e: &Entry| match e.list {
        "never" => was.never.contains(&p.never[e.index]),
        "agents_ask" => was.agents_ask.contains(&p.agents_ask[e.index]),
        _ => was.approval_rules.contains(&p.approval_rules[e.index]),
    };
    match entries(p, |_| None).into_iter().find(|e| !there(e)) {
        Some(e) => Err(Error::BadRequest(format!("{}[{}]: {}", e.list, e.index, e.why))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What each product has is read off the catalogue: only a rule no request can meet is named,
    /// so the presets, and every action of a product that has it, never are.
    #[test]
    fn only_what_no_request_can_meet_is_named() {
        let why = |r: serde_json::Value| first(&Scope(vec![serde_json::from_value(r).unwrap()])).map(|(_, why)| why);
        for (r, says) in [
            (json!({ "product": "apps", "resources": "*", "environments": ["pv-12"], "actions": { "write": "allow" } }), "stands for all of them"),
            (json!({ "product": "secrets", "resources": "*", "environments": ["staging", "pv-*"], "actions": { "read": "allow" } }), "stands for all of them"),
            (json!({ "product": "*", "resources": "*", "environments": ["pv*"], "actions": { "read": "allow" } }), "stands for all of them"),
            (json!({ "product": "previews", "resources": "*", "environments": ["staging"], "actions": { "read": "allow" } }), "always \"preview\""),
            (json!({ "product": "postgres", "resources": "*", "environments": ["production"], "actions": { "delete": "allow" } }), "only apps, previews, secrets have them"),
            (json!({ "product": "redis", "resources": "*", "paths": ["/api"], "actions": { "read": "allow" } }), "no folders"),
            (json!({ "product": "redis", "resources": "*", "actions": { "deploy": "allow" } }), "nothing in redis is deploy"),
            (json!({ "product": "observability", "resources": "*", "actions": { "read": "allow" } }), "no request is about observability"),
        ] {
            assert!(why(r.clone()).is_some_and(|w| w.contains(says)), "{r}: {:?}", why(r.clone()));
        }
        for r in [
            json!({ "product": "apps", "resources": "*", "environments": ["preview", "staging"], "actions": { "write": "allow", "deploy": "ask" } }),
            json!({ "product": "previews", "resources": "*", "environments": ["pre*"], "actions": { "read": "allow" } }),
            json!({ "product": "secrets", "resources": "*", "environments": ["production"], "paths": ["/api"], "actions": { "scan": "allow" } }),
            // One action it has is enough in a token: the other gives nothing and hides nothing.
            json!({ "product": "redis", "resources": "*", "actions": { "read": "allow", "deploy": "allow" } }),
        ] {
            assert_eq!(why(r.clone()), None, "{r}");
        }
        for p in crate::api::presets().as_array().unwrap() {
            for r in p["rules"].as_array().unwrap() {
                let mut r = r.clone();
                r["resources"] = json!("*");
                assert_eq!(why(r), None, "{}", p["id"]);
            }
        }
        // A guardrail is held to each action it names.
        let p: Policy = serde_json::from_value(json!({ "never": [{ "product": "redis", "actions": ["delete", "deploy"] }], "agents_ask": [{ "product": "postgres", "environments": ["production"] }] })).unwrap();
        assert_eq!(policy(&p).iter().map(|e| (e.list, e.index)).collect::<Vec<_>>(), [("never", 0)]);
    }
}
