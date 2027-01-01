//! Finds commits of forks' merge requests that aren't known as code from outside yet ([`crate::db::Db::mark_outside`]), and marks them.
//! A repo's owner does it when it takes the repo: once, and once more a day later.

use crate::github::{mark, set_mark};
use crate::{Code, Result, cs_id};
use code_store::{Ahead, ChangesetId};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

/// So long after the first time comes the second.
const AGAIN: i64 = 24 * 3600;
/// After so many commits it looks whether the repo is still this node's.
const LOOK_UP: usize = 256;
/// A search that took longer is logged also when it marked nothing.
const SLOW_MS: u128 = 1000;
/// One repo at a time: a node that starts takes many at once.
static TURN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

fn key(repo_id: &str) -> String {
    format!("outside-found:{repo_id}")
}

/// Look for them in the background, if that's still to do.
pub(crate) fn start(code: &Arc<Code>, repo_id: &str) {
    let now = crate::db::now();
    let (value, due) = match mark(code, &key(repo_id)) {
        Ok(None) => (format!("first {now}"), true),
        Ok(Some(v)) => (format!("twice {now}"), v.strip_prefix("first ").and_then(|t| t.parse::<i64>().ok()).is_some_and(|t| now - t > AGAIN)),
        Err(_) => return,
    };
    if !due || tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let (me, id) = (Arc::downgrade(code), repo_id.to_string());
    let task = tokio::spawn(async move {
        let Ok(turn) = TURN.acquire().await else { return };
        // (Not on the runtime's own threads: it reads history for as long as there is some. Nobody can stop it there, so it looks itself
        // whether it should.)
        let _ = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let Some(code) = me.upgrade() else { return };
            let began = Instant::now();
            match find(&code, &id) {
                Ok(None) => {}
                Ok(Some(Found { marked: found, looked_at })) => {
                    let ms = began.elapsed().as_millis();
                    if found > 0 || ms > SLOW_MS {
                        tracing::info!(repo = %id, found, looked_at, ms = ms as u64, "looked for commits from outside");
                    }
                    if let Err(e) = set_mark(&code, &key(&id), &value) {
                        tracing::warn!(repo = %id, error = %e, "noting that commits from outside were looked for");
                    }
                }
                Err(e) => tracing::warn!(repo = %id, error = %e, "looking for commits from outside; the repo's next owner tries again"),
            }
        })
        .await;
    });
    code.track(repo_id, task.abort_handle());
}

struct Found {
    marked: usize,
    /// How many commits the walk went over.
    looked_at: usize,
}

/// Mark what forks' merge requests brought and isn't marked. `None` if the repo went to another node meanwhile,
/// which does it.
fn find(code: &Code, repo_id: &str) -> Result<Option<Found>> {
    let r = code.repo_by_id(repo_id)?;
    let heads: Vec<String> = code.db.sql().query(
        "SELECT DISTINCT v.head FROM change_revisions v JOIN changes c ON c.id = v.change_id WHERE c.repo_id = ? AND c.trusted = 0",
        [repo_id],
        |r| r.get(0),
    )?;
    let mut forks = HashSet::new();
    for h in &heads {
        forks.extend(code.store.resolve(repo_id, h)?);
    }
    if forks.is_empty() {
        return Ok(Some(Found { marked: 0, looked_at: 0 }));
    }
    // A fork can grow from a branch of the team's that hasn't landed: from that branch's tip on it's the team's. Not from what lies
    // under a tip: somebody may have brought a fork's work up to date and pushed it as a branch of the team's. A tip that is known as
    // from outside is such work too; one that should be and isn't counts as the team's, as nobody can tell the two apart.
    let tips: Vec<ChangesetId> = code.store.refs(repo_id)?.iter().map(|i| i.changeset).collect();
    let taken_over = code.db.outside_of(repo_id, &tips.iter().map(cs_id).collect::<Vec<_>>())?;
    let team: HashSet<ChangesetId> = tips.into_iter().filter(|t| !taken_over.contains(&cs_id(t)) && !forks.contains(t)).collect();
    let Some((theirs, looked_at)) = alone(code, repo_id, &forks, &team, code.head(&r)?)? else { return Ok(None) };
    let mut marked = 0;
    for some in theirs.chunks(500) {
        let some: Vec<String> = some.iter().map(cs_id).collect();
        let known = code.db.outside_of(repo_id, &some)?;
        let missed: Vec<String> = some.into_iter().filter(|cs| !known.contains(cs)).collect();
        code.db.mark_outside(repo_id, &missed)?;
        marked += missed.len();
    }
    Ok(Some(Found { marked, looked_at }))
}

/// What's in `forks` and before them, up to what has landed (`main` and everything before it) and to the tips of `team`. One walk from
/// the newest to the oldest for all of them: a commit's turn comes after all that grew from it, so by then it's decided whose it is.
/// With how many it went over.
fn alone(code: &Code, repo_id: &str, forks: &HashSet<ChangesetId>, team: &HashSet<ChangesetId>, main: Option<ChangesetId>) -> Result<Option<(Vec<ChangesetId>, usize)>> {
    #[derive(Default)]
    struct Walk {
        /// By generation: a commit's is above all its parents'.
        next: BinaryHeap<(u64, ChangesetId)>,
        /// Of what's in `next`: whether it has landed.
        landed: HashMap<ChangesetId, bool>,
        /// How many there haven't.
        open: usize,
    }
    impl Walk {
        fn add(&mut self, code: &Code, repo_id: &str, cs: ChangesetId, landed: bool) -> Result<()> {
            match self.landed.get_mut(&cs) {
                Some(l) => {
                    if landed && !*l {
                        *l = true;
                        self.open -= 1;
                    }
                }
                None => {
                    let meta = code.store.meta(repo_id, &cs)?.ok_or_else(|| anyhow::anyhow!("a commit's record is missing from the history"))?;
                    self.next.push((meta.generation, cs));
                    self.landed.insert(cs, landed);
                    self.open += !landed as usize;
                }
            }
            Ok(())
        }
    }
    let mut walk = Walk::default();
    if let Some(cs) = main {
        walk.add(code, repo_id, cs, true)?;
    }
    for cs in forks {
        walk.add(code, repo_id, *cs, false)?;
    }
    let (mut theirs, mut steps, mut ahead) = (Vec::new(), 0, Ahead::default());
    while walk.open > 0
        && let Some((_, cs)) = walk.next.pop()
    {
        if steps % LOOK_UP == 0 && !code.owns_repo(repo_id) {
            return Ok(None);
        }
        steps += 1;
        let landed = walk.landed.remove(&cs).unwrap_or(true);
        if !landed {
            walk.open -= 1;
            if team.contains(&cs) {
                continue;
            }
            theirs.push(cs);
        }
        for p in code.store.parents_ahead(repo_id, &cs, &mut ahead)? {
            walk.add(code, repo_id, p, landed)?;
        }
    }
    Ok(Some((theirs, steps)))
}
