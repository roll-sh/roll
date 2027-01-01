//! One plan for all who ask for the same clone at once: they wait for it together, and it takes one place. It's a task of its own, so it
//! doesn't matter whose place it has, and it ends when the last who waits for it is gone.

use crate::backend::{FetchPlan, FetchRequest, GitError};
use crate::cost::Cost;
use crate::places::{Place, Which, Who};
use crate::server::aside;
use futures::future::BoxFuture;
use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{Notify, watch};

/// A clone that names more isn't compared with others.
const WANTS: usize = 4096;
/// Of so many that took long it's known when they're asked for again.
const LONG: usize = 256;

/// Why there's no plan.
#[derive(Clone, Debug)]
pub(crate) enum Unplanned {
    /// There was no place for it in time.
    Busy,
    /// All who waited for it hear the same, so that they don't try one after the other what failed for one.
    Git(Arc<GitError>),
}

/// A plan, and the memory that it's counted with.
pub(crate) struct Made {
    pub plan: FetchPlan,
    pub _cost: Cost,
}

pub(crate) type Plan = Result<Arc<Made>, Unplanned>;
/// Holds what a plan becomes. Its receivers are those who wait.
type Making = watch::Sender<Option<Plan>>;
type Waits = watch::Receiver<Option<Plan>>;
/// A repo, and what's asked of it.
type Asked = (String, FetchRequest);
type UnderWay = HashMap<Asked, (Weak<Making>, Which)>;

#[derive(Default)]
pub(crate) struct Planning {
    /// Those that have a place.
    under_way: Mutex<UnderWay>,
    begun: Notify,
    /// What was asked for and took long, the last at the end.
    long: Mutex<VecDeque<u64>>,
}

/// The same for the same asked of the same repo, in whichever order.
pub(crate) fn asked(repo: &str, req: &FetchRequest) -> u64 {
    let mut wants = req.wants.clone();
    wants.sort_unstable();
    let mut hasher = DefaultHasher::new();
    (repo, wants, &req.haves, req.depth, req.deepen_relative, &req.client_shallow, &req.filter).hash(&mut hasher);
    hasher.finish()
}

/// What a plan is shared by. `None`: nobody else asks for the same. (What a client has already is hardly ever what another has.)
fn key(repo: &str, req: &FetchRequest) -> Option<Asked> {
    if !req.haves.is_empty() || !req.client_shallow.is_empty() || req.wants.len() > WANTS {
        return None;
    }
    let mut req = req.clone();
    req.wants.sort_unstable();
    Some((repo.to_string(), req))
}

impl Planning {
    /// Whether the same is being planned.
    pub fn is_under_way(&self, repo: &str, req: &FetchRequest) -> bool {
        let Some(key) = key(repo, req) else { return false };
        self.under_way.lock().unwrap_or_else(|e| e.into_inner()).get(&key).is_some_and(|(making, _)| making.strong_count() > 0)
    }

    /// Whether it took long the last time.
    pub fn takes_long(&self, asked: u64) -> bool {
        self.long.lock().unwrap_or_else(|e| e.into_inner()).contains(&asked)
    }

    /// `long`: it's one that does, or it didn't this time.
    pub fn took(&self, asked: u64, takes_long: bool) {
        let mut long = self.long.lock().unwrap_or_else(|e| e.into_inner());
        long.retain(|a| *a != asked);
        if takes_long {
            long.push_back(asked);
        }
        if long.len() > LONG {
            long.pop_front();
        }
    }

    /// The plan of `req`, which `make` makes in the place that `enter` finds, unless the same is under way. Whoever finds none under way
    /// waits for a place of its own, and for somebody else's plan of the same to begin.
    pub async fn plan<E>(&self, repo: &str, req: &FetchRequest, who: &Who, enter: impl Fn() -> E, make: impl Fn(Place) -> BoxFuture<'static, Plan>) -> Plan
    where
        E: Future<Output = Option<Place>>,
    {
        let Some(key) = key(repo, req) else { return make(enter().await.ok_or(Unplanned::Busy)?).await };
        loop {
            // (Out of the line before it waits for a plan: a place that comes then would be nobody's.)
            let mut waits = {
                let mut place = std::pin::pin!(enter());
                loop {
                    let mut begun = std::pin::pin!(self.begun.notified());
                    begun.as_mut().enable();
                    if let Some(waits) = self.join(&key, who) {
                        break waits;
                    }
                    tokio::select! {
                        biased;
                        place = &mut place => break self.begin(&key, who, place.ok_or(Unplanned::Busy)?, &make),
                        () = begun => {}
                    }
                }
            };
            if let Ok(made) = waits.wait_for(Option::is_some).await
                && let Some(made) = made.clone()
            {
                return made;
            }
            // (It ended just as this one came: everybody before had gone.)
        }
    }

    fn join(&self, key: &Asked, who: &Who) -> Option<Waits> {
        let all = self.under_way.lock().unwrap_or_else(|e| e.into_inner());
        joined(&all, key, who)
    }

    /// Begins the plan in `place`, unless somebody else's began meanwhile.
    fn begin(&self, key: &Asked, who: &Who, place: Place, make: &impl Fn(Place) -> BoxFuture<'static, Plan>) -> Waits {
        let mut all = self.under_way.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(waits) = joined(&all, key, who) {
            return waits;
        }
        all.retain(|_, (m, _)| m.strong_count() > 0);
        let (making, waits) = watch::channel(None);
        let making = Arc::new(making);
        all.insert(key.clone(), (Arc::downgrade(&making), place.which()));
        drop(all);
        let work = make(place);
        tokio::spawn(async move {
            tokio::select! {
                biased;
                made = aside(work) => {
                    making.send_replace(Some(made.unwrap_or_else(|_| Err(Unplanned::Git(Arc::new(GitError::Internal(anyhow::anyhow!("a fetch's plan ended without a word"))))))));
                }
                () = making.closed() => {}
            }
        });
        self.begun.notify_waiters();
        waits
    }
}

/// Waits for the plan that's under way, which is `who`'s too then.
fn joined(all: &UnderWay, key: &Asked, who: &Who) -> Option<Waits> {
    let (making, place) = all.get(key)?;
    let waits = making.upgrade()?.subscribe();
    place.is_for(who);
    Some(waits)
}
