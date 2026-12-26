//! A guardrail that names a repo is about that repo, not about whatever has its name
//! (docs/permissions.md, "Guardrails"). Renamed, moved to another owner, or its org renamed, it
//! stays held, and a repo that takes the name afterwards isn't.
//!
//! Which repo each name is stays beside the policy, in a setting of its own, so a server that
//! doesn't know it reads the policy as ever. The policy says the names the repos have now; between
//! two reads the gate knows a repo by its own id ([`crate::guardrails::Guard`]). Only an entry
//! about `code` follows: one for every product (`*`) is about a name in all of them.
//!
//! No request waits for roll code's names, whatever it's about: reading the policy asks for them
//! beside it, and what they are goes into the next read. Only what is about the names themselves
//! (reading or saving the policy, a what-if) waits, for [`IN_TIME`]. When they can't be read the
//! entries stay on the repos known already, and a name no server ever looked up holds requests
//! about repos alone ([`Policy::repos_unread`]).

use crate::{Access, Policy};
use roll_auth::scope::{Resources, Selector, bare_repo};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

/// How long what is about the names waits for them. What reading the policy learned later than that
/// is there for the next read.
const IN_TIME: Duration = Duration::from_secs(3);

/// How many look-ups may hang at once.
const AT_ONCE: usize = 8;

/// How long a server that starts waits to know them ([`Access::names_first`]).
const SETTLE: Duration = Duration::from_secs(60);

/// The repos the policy's guardrails name.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Named {
    /// Each one's own id, and what it's called.
    pub ids: BTreeMap<String, String>,
    /// The names no repo had when they were looked up.
    pub none: BTreeSet<String>,
}

impl Named {
    fn id(&self, name: &str) -> Option<&String> {
        self.ids.iter().find(|(_, called)| same(called, name)).map(|(id, _)| id)
    }
}

/// What roll code says of its repos' names. `Err`: it couldn't be read.
pub trait Repos: Send + Sync {
    /// The own id and the name now of the repo called `name` (`owner/name`). One that was renamed
    /// away from it is that repo only when `renamed` asks so.
    fn called(&self, name: &str, renamed: bool) -> std::result::Result<Option<(String, String)>, String>;
    /// What the repo with this own id is called now (`None`: it's gone).
    fn name(&self, id: &str) -> std::result::Result<Option<String>, String>;
}

fn same(a: &str, b: &str) -> bool {
    bare_repo(a).eq_ignore_ascii_case(bare_repo(b))
}

/// A name an entry has, and the own id of the repo it was about when that's known.
type Asked = (String, Option<String>);

/// A repo's own id and its name now, if there is one.
type Found = Option<(String, String)>;

/// What a look-up answers. `Err`: roll code couldn't say.
type Said = std::result::Result<BTreeMap<Asked, Found>, String>;

/// What roll code last said, about the names it was asked for then: an answer is about the name and
/// the repo it was asked for, so it says nothing of a policy written since that means another one.
#[derive(Default)]
pub(crate) struct Names(Mutex<BTreeMap<Asked, Found>>);

impl Names {
    fn said(&self) -> std::sync::MutexGuard<'_, BTreeMap<Asked, Found>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The repos called `names`, each with its own id when that's known. The first that can't be read
/// ends it: the rest couldn't be either.
fn look_up(repos: &dyn Repos, names: Vec<Asked>) -> Said {
    let one = |asked: Asked| {
        let now = match &asked.1 {
            Some(id) => repos.name(id)?.map(|now| (id.clone(), now)),
            None => None,
        };
        let found = if now.is_some() { now } else { repos.called(&asked.0, true)? };
        Ok((asked, found))
    };
    names.into_iter().map(one).collect()
}

impl Policy {
    /// The names its guardrails about `code` have for repos.
    fn repo_names(&mut self) -> impl Iterator<Item = &mut String> {
        let entries = self.never.iter_mut().filter(|n| n.product == "code");
        let named = entries.filter_map(|n| if let Resources::Some(l) = &mut n.resources { Some(l) } else { None }).flatten();
        named.filter_map(|s| if let Selector::Id { id, .. } = s { Some(id) } else { None })
    }

    /// Puts its names as the repos are called now, by `said`, and says in `repos` which repos they
    /// are. A name `said` has nothing of stays on what it was in `kept`; one that isn't there
    /// either goes into `repos_unread`. A name no repo has, or whose repo is gone, stays as it is.
    fn follow(&mut self, said: impl Fn(&str) -> Option<Found>, kept: &Named) {
        let (mut named, mut unknown) = (Named::default(), Vec::new());
        for name in self.repo_names() {
            match (said(name), kept.id(name)) {
                (Some(Some((id, now))), _) => {
                    if !same(&now, name) {
                        name.clone_from(&now);
                    }
                    named.ids.insert(id, now);
                }
                (Some(None), _) => _ = named.none.insert(name.clone()),
                (None, Some(id)) => _ = named.ids.insert(id.clone(), kept.ids[id].clone()),
                (None, None) if kept.none.iter().any(|n| same(n, name)) => _ = named.none.insert(name.clone()),
                (None, None) => unknown.push(name.clone()),
            }
        }
        self.repos = Arc::new(named);
        self.repos_unread = (!unknown.is_empty()).then(|| Arc::new(unknown));
    }
}

impl Access {
    /// Asks roll code about `names`, on a thread of its own, since its database may hang. `keep`:
    /// what it says is kept for the next read of the policy.
    fn ask_names(&self, names: Vec<Asked>, keep: bool) -> std::result::Result<mpsc::Receiver<Said>, String> {
        let repos = self.resolvers.repos.clone().ok_or("this server has no roll code")?;
        let kept = self.names.clone();
        // One is this server's own and one is `kept`; every other is a look-up still running.
        if Arc::strong_count(&kept) > AT_ONCE + 1 {
            return Err("the look-ups before this one haven't ended".into());
        }
        let (done, answer) = mpsc::channel();
        let look = move || {
            let said = look_up(&*repos, names);
            match &said {
                Ok(said) if keep => kept.said().clone_from(said),
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "reading which repos roll's guardrails are about; trying again"),
            }
            let _ = done.send(said);
        };
        std::thread::Builder::new().name("guardrail-repos".into()).spawn(look).map_err(|e| e.to_string())?;
        Ok(answer)
    }

    /// The names in `p`, which somebody is saving or trying out: each is the repo it names now. For
    /// one that can't be read now, the repo it was in `was`, the policy before it.
    pub(crate) fn follow_new(&self, p: &mut Policy, was: &Named) {
        let names: Vec<Asked> = p.repo_names().map(|n| (n.clone(), None)).collect();
        if names.is_empty() || self.resolvers.repos.is_none() {
            return;
        }
        let said = self.ask_names(names, false).ok().and_then(|a| a.recv_timeout(IN_TIME).ok()?.ok()).unwrap_or_default();
        p.follow(|name| said.get(&(name.to_string(), None)).cloned(), was);
    }

    /// The policy stored as `text`, with its repos followed; `kept`: which they were when it was
    /// stored. `wait` for what roll code says of them now, or go by what it said last and ask again
    /// for the next read. What changed is stored too, so the old name is free for good; a write
    /// that fails is tried again with the next read.
    pub(crate) fn followed(&self, mut p: Policy, text: &str, kept: Option<&str>, wait: bool) -> Policy {
        if self.resolvers.repos.is_none() {
            return p;
        }
        let was: Named = kept.and_then(|k| serde_json::from_str(k).ok()).unwrap_or_default();
        let asked = |name: &str| (name.to_string(), was.id(name).cloned());
        let names: Vec<Asked> = p.repo_names().map(|n| asked(n)).collect();
        // One look-up beside the requests at a time: one that hangs isn't joined by another.
        if !names.is_empty()
            && (wait || Arc::strong_count(&self.names) == 1)
            && let Ok(answer) = self.ask_names(names, true)
            && wait
        {
            let _ = answer.recv_timeout(IN_TIME);
        }
        {
            let said = self.names.said();
            p.follow(|name| said.get(&asked(name)).cloned(), &was);
        }
        if p.repos_unread.is_none()
            && *p.repos != was
            && let Err(e) = self.store.set_policy(&p, Some((text, kept)))
        {
            tracing::warn!(error = %e, "keeping which repos roll's guardrails are about");
        }
        p
    }

    /// Waits until this server knows which repos the policy's guardrails name, so that it doesn't
    /// hold requests about repos the servers beside it answer: part of the one check before it's put
    /// into service (rolld's `access::policy_first`). At most [`SETTLE`]: then it serves, and only
    /// what those entries could be about answers 503.
    pub async fn names_first(self: &Arc<Self>) {
        let known = async {
            loop {
                let a = self.clone();
                if tokio::task::spawn_blocking(move || a.policy_followed()).await.is_ok_and(|p| p.is_ok_and(|p| p.repos_unread.is_none())) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        };
        if tokio::time::timeout(SETTLE, known).await.is_err() {
            tracing::error!(waited_s = SETTLE.as_secs(), "the repos roll's guardrails name still can't be read: serving without; requests about repos those guardrails could hold answer 503");
        }
    }

    /// The own id of the repo called `name` now, asked only while a guardrail names one.
    /// `Err`: it couldn't be read.
    pub(crate) fn repo_id(&self, name: &str) -> std::result::Result<Option<String>, String> {
        match &self.resolvers.repos {
            Some(repos) if self.names_repos() => Ok(repos.called(name, false)?.map(|(id, _)| id)),
            _ => Ok(None),
        }
    }
}
