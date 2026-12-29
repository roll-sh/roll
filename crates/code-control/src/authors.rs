//! Whose roll account a commit's author is. A commit says a name and an address, as git was set up
//! where it was made; the account the address belongs to is `handle` beside them, so a person is the
//! same person on a commit as everywhere else.
//!
//! An address names an account only in a repo its person has a hand in (they can work in it, or
//! landed, opened or reviewed something there). Anyone can write any address in a commit, so
//! answering for every one would tell a stranger whose account an address is.
//!
//! It says who a commit says it's by and proves nothing: never decide anything by it.

use crate::model::RepoRow;
use crate::{Code, Result};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// The addresses people's accounts proved are theirs: rolld's (roll accounts).
pub trait Addresses: Send + Sync {
    /// The roll code owner (`own_…`) of the account behind each of `emails` that has one, by the
    /// address as it was asked.
    fn owners(&self, emails: &[String]) -> anyhow::Result<HashMap<String, String>>;
    /// The addresses of the account whose roll code owner is `owner_id`.
    fn of(&self, owner_id: &str) -> anyhow::Result<Vec<String>>;
}

/// What roll writes as a person's address when they commit through it: `<handle>@users.roll.sh`.
const OWN: &str = "@users.roll.sh";

/// The most asked of the database at once.
const BATCH: usize = 500;

fn marks(n: usize) -> String {
    vec!["?"; n].join(", ")
}

/// The authors and committers in an answer: its own, and those of the changesets it lists.
fn signatures(v: &mut Value) -> Vec<&mut Value> {
    let mut out = Vec::new();
    for (key, x) in v.as_object_mut().into_iter().flatten() {
        match key.as_str() {
            "author" | "committer" => out.push(x),
            "items" | "changesets" | "ranges" => out.extend(x.as_array_mut().into_iter().flatten().filter_map(|i| i.get_mut("author"))),
            _ => {}
        }
    }
    out
}

impl Code {
    /// Plug in the addresses people's accounts have.
    pub fn set_addresses(&self, a: Arc<dyn Addresses>) {
        let _ = self.addresses.set(a);
    }

    /// Say in `v` (a log, a changeset, a compare or a blame of `r`) which of its authors have a roll
    /// account. An answer whose accounts can't be read goes without.
    pub(crate) async fn name_authors(self: &Arc<Self>, r: &RepoRow, v: &mut Value) {
        let emails: BTreeSet<String> = signatures(v).iter().filter_map(|s| s["email"].as_str()).filter(|e| !e.is_empty()).map(str::to_string).collect();
        if emails.is_empty() {
            return;
        }
        let (code, repo) = (self.clone(), r.clone());
        let handles = match tokio::task::spawn_blocking(move || code.handles_of(&repo, &emails.into_iter().collect::<Vec<_>>())).await {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => return tracing::warn!(repo = %r.id, error = %e, "commits' authors weren't matched to their accounts"),
            Err(e) => return tracing::warn!(repo = %r.id, error = %e, "commits' authors weren't matched to their accounts"),
        };
        for s in signatures(v) {
            if let Some(handle) = s["email"].as_str().and_then(|e| handles.get(e)) {
                s["handle"] = json!(handle);
            }
        }
    }

    /// The addresses commits by the person called `handle` have in `r`: none for anyone
    /// [`Code::name_authors`] wouldn't name there.
    pub(crate) async fn addresses_in(self: &Arc<Self>, r: &RepoRow, handle: &str) -> Vec<String> {
        let (code, repo, handle) = (self.clone(), r.clone(), handle.trim().trim_start_matches('@').to_ascii_lowercase());
        let read = move || -> Result<Vec<String>> {
            let Some(id) = code.people_called(std::slice::from_ref(&handle))?.remove(&handle) else { return Ok(Vec::new()) };
            if code.hands_in(&repo, &HashSet::from([id.clone()]))?.is_empty() {
                return Ok(Vec::new());
            }
            let mut out = code.addresses.get().map(|a| a.of(&id)).transpose()?.unwrap_or_default();
            out.push(format!("{handle}{OWN}"));
            Ok(out)
        };
        match tokio::task::spawn_blocking(read).await {
            Ok(Ok(a)) => a,
            Ok(Err(e)) => {
                tracing::warn!(repo = %r.id, error = %e, "a person's addresses weren't read");
                Vec::new()
            }
            Err(_) => Vec::new(),
        }
    }

    /// The handle behind each of `emails` that has one in `r`.
    fn handles_of(&self, r: &RepoRow, emails: &[String]) -> Result<HashMap<String, String>> {
        let mut owners = self.addresses.get().map(|a| a.owners(emails)).transpose()?.unwrap_or_default();
        let own: Vec<(&String, String)> = emails.iter().filter_map(|e| Some((e, e.to_ascii_lowercase().strip_suffix(OWN)?.to_string()))).collect();
        let called = self.people_called(&own.iter().map(|(_, name)| name.clone()).collect::<Vec<_>>())?;
        owners.extend(own.into_iter().filter_map(|(e, name)| Some((e.clone(), called.get(&name)?.clone()))));
        let names = self.hands_in(r, &owners.values().cloned().collect())?;
        Ok(owners.into_iter().filter_map(|(e, id)| Some((e, names.get(&id)?.clone()))).collect())
    }

    /// The people (never an organisation) with these names: name → owner id.
    fn people_called(&self, names: &[String]) -> Result<HashMap<String, String>> {
        let mut out = HashMap::new();
        for some in names.chunks(BATCH) {
            let sql = format!("SELECT name, id FROM owners WHERE kind = 'user' AND name IN ({})", marks(some.len()));
            out.extend(self.db.sql().query(&sql, some, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?);
        }
        Ok(out)
    }

    /// Those of `ids` (people) who have a hand in `r`: owner id → name.
    fn hands_in(&self, r: &RepoRow, ids: &HashSet<String>) -> Result<HashMap<String, String>> {
        let ids: Vec<&String> = ids.iter().collect();
        let mut out = HashMap::new();
        for some in ids.chunks(BATCH) {
            let args: Vec<String> = std::iter::once(&r.id).chain(some.iter().copied()).cloned().collect();
            let sql = format!("SELECT DISTINCT owner_id FROM contributions WHERE repo_id = ? AND owner_id IN ({})", marks(some.len()));
            let did: HashSet<String> = self.db.sql().query(&sql, args, |r| r.get(0))?.into_iter().collect();
            for id in some {
                // roll's admin works in roll's own orgs without being a member of them.
                let Some(person) = self.bot_person(id)? else { continue };
                if (did.contains(*id) || Self::permission_on(&person, r).is_some())
                    && let Some(name) = person.identity()
                {
                    out.insert(id.to_string(), name);
                }
            }
        }
        Ok(out)
    }
}
