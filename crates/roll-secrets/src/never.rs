//! roll's guardrails inside roll secrets (the policy's `never`, docs/permissions.md, "Guardrails").
//! rolld's gate refuses what a request itself says it's about. What only roll secrets finds out (a
//! backup takes in every environment, a folder's delete everything under it, a value names another
//! environment's key) it asks here, of the same entries ([`roll_auth::Guarded`], which the gate puts
//! on the request).
//!
//! What's refused and what's only left out is what a grant's own rules do: a list (names, a search,
//! the audit log, a folder's values) goes on without what an entry keeps and says so; anything about
//! one place, or that can't leave a part out, is refused in the entry's words. An admin's lists
//! aren't shortened (docs/permissions.md): of theirs, `read` refuses only what names a place.
//!
//! Something made before an entry was, and anything that runs later as whoever made it, isn't a
//! request: no guardrail holds it. Ending something never is held either.

use crate::access::{Action, Caller, Grants, Scope, Takes, scope_action};
use crate::write::{Item, ItemAction};
use crate::{Error, Result};
use roll_auth::scope::{Resource, Spans};
use roll_auth::{Guarded, Kept};
use std::collections::BTreeSet;
use std::sync::Arc;

/// `0`'s grants, never what `1` keeps.
#[derive(Debug)]
struct Held(Arc<dyn Grants>, Guarded);

/// Whether `action` only looks: names, history, whether a candidate is a value.
fn looks(action: Action) -> bool {
    matches!(action, Action::Read | Action::Scan)
}

/// `action` at `at` as the guardrails are asked of it; `None`: no guardrail is.
fn asked(action: Action, at: &Scope<'_>) -> Option<Resource> {
    // A look at a project that answers place by place asks of each one.
    if at.takes == Takes::Nothing || (looks(action) && at.env.is_none() && !at.whole) {
        return None;
    }
    let all = match at.takes {
        Takes::ByAct if looks(action) => at.whole,
        Takes::ByAct => matches!(action, Action::Reveal | Action::Delete),
        takes => takes == Takes::All,
    };
    // Values are read one folder at a time; a delete or a restore goes all the way down.
    let down = all && (at.path.is_none() || action != Action::Reveal || at.takes == Takes::All);
    let spans = Spans { environments: all, folders: down && at.key.is_none(), keys: all && !at.by_key };
    Some(Resource {
        product: "secrets".into(),
        id: Some(at.project.into()),
        project: Some(at.project.into()),
        environment: at.env.map(Into::into),
        path: at.path.map(Into::into),
        key: at.key.map(Into::into),
        spans,
        ..Default::default()
    })
}

/// The first guardrail that keeps `action` at `at` from the request, if any.
fn keeps(g: &Guarded, action: Action, at: &Scope<'_>) -> Option<usize> {
    asked(action, at).and_then(|r| g.about(&r, scope_action(action)).first().copied())
}

/// The guardrail that keeps `action` at `at` from the request, in words: which part to ask for
/// instead, when it's what `at` takes in and not what it names.
fn kept(g: &Guarded, action: Action, at: &Scope<'_>) -> Option<Kept> {
    let r = asked(action, at)?;
    let i = keeps(g, action, at)?;
    let mut k = g.says(i);
    if !g.about(&Resource { spans: Spans::default(), ..r }, scope_action(action)).contains(&i) {
        k.error.push_str(match (at.env, at.path) {
            _ if looks(action) => ". This answers for the whole project at once, so it can't leave that out",
            (None, _) => ". What you asked for takes in every environment of the project: ask for the environments you need one by one",
            (Some(_), None) => ". What you asked for takes in every folder of the environment: ask for the folders you need one by one",
            (Some(_), Some(_)) => ". What you asked for takes in everything under the folder: ask for the folders or keys you need one by one",
        });
    }
    Some(k)
}

impl Held {
    /// Whether the guardrails leave `action` at `at` to the grants. What a list goes on without is
    /// said on its answer ([`roll_auth::Guardrails::leave_out`]).
    fn open(&self, action: Action, at: &Scope<'_>) -> bool {
        self.1.know(at.project);
        if looks(action) && self.0.everything() {
            return true;
        }
        let Some(i) = keeps(&self.1, action, at) else { return true };
        if looks(action) {
            self.1.leave_out(i);
        }
        false
    }
}

impl Grants for Held {
    fn allows(&self, action: Action, at: &Scope<'_>) -> bool {
        self.0.allows(action, at) && self.open(action, at)
    }
    fn offers(&self, action: Action, at: &Scope<'_>) -> bool {
        self.0.offers(action, at) && self.open(action, at)
    }
    fn know(&self, project: &str) {
        self.0.know(project);
        self.1.know(project);
    }
    /// The gate decided the request by the key it names.
    fn reaches_key(&self, action: Action, project: &str, name: &str) -> bool {
        self.0.reaches_key(action, project, name)
    }
    /// The gate decided it by the CA and the environment it names.
    fn signs(&self, project: &str, env: Option<&str>, ca: &str, listed: &[String]) -> bool {
        self.0.signs(project, env, ca, listed)
    }
    fn limits_keys(&self) -> bool {
        self.1.limits_keys || self.0.limits_keys()
    }
    fn key_names(&self) -> Option<BTreeSet<String>> {
        self.0.key_names()
    }
    fn project(&self) -> Option<&str> {
        self.0.project()
    }
    fn projects(&self) -> Option<BTreeSet<String>> {
        self.0.projects()
    }
    fn untrusted(&self) -> bool {
        self.0.untrusted()
    }
    fn reads_code(&self, project: &str, repo: &str) -> bool {
        self.0.reads_code(project, repo)
    }
    fn acting(&self) -> Option<String> {
        self.0.acting()
    }
    fn sees(&self, project: &str) -> bool {
        self.0.sees(project)
    }
    fn everything(&self) -> bool {
        self.0.everything()
    }
    fn hook(&self) -> Option<&str> {
        self.0.hook()
    }
    fn each_grant(&self, f: &dyn Fn(&roll_auth::Grant) -> bool) -> bool {
        self.0.each_grant(f)
    }
    fn guarded(&self) -> Option<&Guarded> {
        Some(&self.1)
    }
}

impl Caller {
    /// This caller, held to the guardrails of the request it makes.
    pub(crate) fn guarded_by(mut self, g: &Guarded) -> Caller {
        self.grants = Arc::new(Held(self.grants, g.clone()));
        self
    }

    /// Refused (403 `policy_never`) when a guardrail keeps `action` at `at` from the request,
    /// whatever its caller may do: for what a call takes in besides what [`Caller::need`] asked.
    pub(crate) fn kept(&self, action: Action, at: &Scope<'_>) -> Result<()> {
        let whole_list = looks(action) && at.env.is_none() && self.grants.everything();
        match self.grants.guarded().filter(|_| !whole_list).and_then(|g| kept(g, action, at)) {
            Some(k) => Err(Error::PolicyNever(k.error, Box::new(k.guardrail))),
            None => Ok(()),
        }
    }

    /// Whether a list goes on with what's at `at`, as far as the guardrails say (an admin's lists
    /// aren't shortened).
    pub(crate) fn lists(&self, action: Action, at: &Scope<'_>) -> bool {
        (looks(action) && self.grants.everything()) || self.kept(action, at).is_ok()
    }

    /// Says on the answer that it goes on without what's at `at`, when a guardrail keeps it.
    pub(crate) fn goes_without(&self, action: Action, at: &Scope<'_>) {
        if let Some(g) = self.grants.guarded()
            && let Some(i) = keeps(g, action, at)
        {
            g.leave_out(i);
        }
    }

    /// [`Caller::kept`] of each change `items` make in `env`: a set writes its key and hands every
    /// reader of its folder what the value references elsewhere, a delete deletes it, and a move
    /// reads it out of its folder and deletes it there.
    pub(crate) fn kept_items(&self, project: &str, env: &str, items: &[Item]) -> Result<()> {
        if self.grants.guarded().is_none() {
            return Ok(());
        }
        for i in items {
            let at = Scope::at(project, env, &i.path).key(&i.key);
            match &i.action {
                ItemAction::Delete { .. } => self.kept(Action::Delete, &at)?,
                ItemAction::Set { value, .. } => {
                    self.kept(Action::Write, &at)?;
                    for r in value.as_ref().map(|v| crate::refs::refs(v.expose())).unwrap_or_default() {
                        let Some(e) = r.env.as_deref().filter(|e| *e != env || r.path != i.path) else { continue };
                        self.kept(Action::Reveal, &Scope::at(project, e, &r.path).key(&r.key))?;
                    }
                }
                ItemAction::Move { from, replace } => {
                    let there = Scope::at(project, env, from).key(&i.key);
                    for action in [Action::Reveal, Action::Write, Action::Delete] {
                        self.kept(action, &there)?;
                    }
                    self.kept(Action::Write, &at)?;
                    if *replace {
                        self.kept(Action::Delete, &at)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Refused when renaming environment `from` to `to` would take it out of a guardrail that names
    /// it: guardrails name environments by slug, so its secrets would be open under the new one.
    pub(crate) fn keeps_name(&self, project: &str, from: &str, to: &str) -> Result<()> {
        let Some(g) = self.grants.guarded().filter(|_| from != to) else { return Ok(()) };
        // Unread, either may be any an entry names, so nothing would seem to be lost.
        let (Some(was), Some(_)) = (g.named(project, from), g.named(project, to)) else {
            return Err(Error::Unavailable(format!("roll couldn't read whether its policy is about {from}, so it isn't renamed: try again")));
        };
        // A preview goes by `preview` before and after.
        if was != from {
            return Ok(());
        }
        // Whatever an entry about it is limited to besides: its folders and keys are all renamed.
        let spans = Spans { environments: false, folders: true, keys: true };
        let at = |env: &str| Resource { product: "secrets".into(), id: Some(project.into()), project: Some(project.into()), environment: Some(env.into()), spans, ..Default::default() };
        for action in Action::ALL.map(scope_action) {
            let still = g.about(&at(to), action);
            if let Some(left) = g.about(&at(from), action).into_iter().find(|i| !still.contains(i)) {
                let k = g.says(left);
                return Err(Error::PolicyNever(format!("{}. It names {from}: renamed to {to}, the guardrail wouldn't hold it any more", k.error), Box::new(k.guardrail)));
            }
        }
        Ok(())
    }

    /// Refused when a guardrail is about anything in `base`, which an environment made on it shows
    /// every reader, whatever comes there later too.
    pub(crate) fn kept_base(&self, project: &str, base: &str) -> Result<()> {
        let Some(g) = self.grants.guarded() else { return Ok(()) };
        let Some(i) = keeps(g, Action::Reveal, &Scope::env(project, base).takes(Takes::All)) else { return Ok(()) };
        let k = g.says(i);
        Err(Error::PolicyNever(format!("{}. An environment made on {base} shows everything in it: choose another base", k.error), Box::new(k.guardrail)))
    }
}
