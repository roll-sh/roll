//! Which databases compute when several want the node's cores ([`budget::cores`]).
//!
//! A worker is a process with a thread for each statement, and the kernel shares the cores by threads: who has many statements at
//! work would have nearly all of it. So while statements run longer than a moment, their worker is looked at every few
//! milliseconds from outside. One that works needs places, one for each of its statements up to the number of cores. When somebody
//! who had less waits, it gives one back. With fewer places than statements it runs on as many cores, and with none it stands
//! still (SIGSTOP) until its next turn. Nothing of this needs the worker's help, or asks it anything.
//!
//! An owner who has been the only one for a while takes no turns: the kernel shares among their databases. The statements of one
//! database always share what it has that way. A worker without statements
//! stands still too: whatever a tenant's code would do there, nobody asked for.

use crate::control::Order;
use crate::process::Worker;
use budget::Who;
use budget::cores::{Beside, Cores, Runs};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::Poll;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// How long a worker computes before somebody else may have its place, and how often it's looked at.
const SLICE: Duration = Duration::from_millis(5);

/// How often it's asked who pays, while there is always something to do.
const ASKED: Duration = Duration::from_secs(1);

/// Who pays for a database now, unless it's gone.
type Payer = Box<dyn Fn() -> Option<Who> + Send + Sync>;

/// A statement at work, for as long as this is kept. Its worker is looked after from the first one on.
pub(crate) struct Working(Weak<Worker>, u64);

impl Working {
    /// Of the connection `id`, whose request `request` ends at `stop_at`, or as much later as its worker stood still, but no more than
    /// `most` later.
    pub fn new(worker: &Arc<Worker>, id: u64, request: u64, stop_at: Instant, most: Duration, payer: impl FnOnce() -> Payer) -> Self {
        let statement = Statement { request, stop_at, stood: worker.stood(), most, told: false };
        let mut w = worker.at_work.lock();
        w.statements.insert(id, statement);
        // (It goes on at once, unless it needs a place for that.)
        if let Some(free) = w.rests.take() {
            if free {
                worker.stand(false);
            }
            worker.awaken.notify_one();
        }
        if !std::mem::replace(&mut w.looked_after, true) {
            // (Made here: a runtime that goes may never begin the task, but it drops what the task has.)
            let looked_after = LookedAfter(Arc::downgrade(worker), true);
            drop(w);
            tokio::spawn(turns(looked_after, worker.awaken.clone(), worker.seats.clone(), payer()));
            return Working(Arc::downgrade(worker), id);
        }
        drop(w);
        Working(Arc::downgrade(worker), id)
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        if let Some(w) = self.0.upgrade() {
            let mut s = w.at_work.lock();
            s.statements.remove(&self.1);
            if s.exact && s.statements.is_empty() {
                w.awaken.notify_one();
            }
        }
    }
}

/// A worker's statements, by their connections, and whether somebody looks after its turns.
#[derive(Default)]
pub(crate) struct AtWork {
    statements: HashMap<u64, Statement>,
    looked_after: bool,
    /// There were none at the last look: it stands still until one begins, and goes on then without a place (true), or once it has one.
    rests: Option<bool>,
    /// Its owner had much lately: it gives its place back as soon as there is none.
    exact: bool,
}

struct Statement {
    request: u64,
    stop_at: Instant,
    stood: Duration,
    most: Duration,
    /// It was told to stop.
    told: bool,
}

impl AtWork {
    /// Those whose time is over, once each. (Whoever waits for one's answer does the same, but a cursor may have nobody.)
    fn over(&mut self, now: Instant, stood: Duration) -> Vec<Order> {
        let over = |s: &Statement| !s.told && now >= s.stop_at + stood.saturating_sub(s.stood).min(s.most);
        self.statements.iter_mut().filter(|(_, s)| over(s)).map(|(id, s)| {
            s.told = true;
            Order::Interrupt { id: *id, request: s.request }
        }).collect()
    }
}

/// The node's cores, and how many workers are bound to each.
pub(crate) struct Seats {
    pub cores: Arc<Cores>,
    bound: Mutex<Vec<(usize, usize)>>,
}

impl Seats {
    pub fn new(cores: Arc<Cores>) -> Arc<Self> {
        Arc::new(Seats { cores, bound: Mutex::new(crate::process::allowed().into_iter().map(|core| (core, 0)).collect()) })
    }

    /// Instead of `had`, so many cores that the fewest are bound to. With all of them, or none, it's bound to none.
    fn choose(&self, had: &mut Vec<usize>, n: usize) {
        let mut bound = self.bound.lock();
        let n = if n < bound.len() { n } else { 0 };
        if n == had.len() {
            return;
        }
        bound.iter_mut().filter(|(core, _)| had.contains(core)).for_each(|(_, by)| *by -= 1);
        bound.sort_by_key(|(core, by)| (*by, !had.contains(core), *core));
        *had = bound[..n].iter_mut().map(|(core, by)| {
            *by += 1;
            *core
        }).collect();
    }

    /// Whether any is bound but the one that has these.
    fn others(&self, mine: &[usize]) -> bool {
        self.bound.lock().iter().map(|(_, by)| by).sum::<usize>() > mine.len()
    }

    fn all(&self) -> Vec<usize> {
        self.bound.lock().iter().map(|(core, _)| *core).collect()
    }
}

type Ask = Pin<Box<dyn Future<Output = Beside> + Send>>;

/// The places of one worker, while it needs any.
struct Places {
    seats: Arc<Seats>,
    runs: Arc<Runs>,
    has: Vec<Beside>,
    asks: Vec<Ask>,
    /// The cores that are taken for it, if not all are its, and those that its process was bound to last.
    on: Vec<usize>,
    bound: Vec<usize>,
}

impl Places {
    /// How many it has a use for: one for each statement, but while somebody waits only as many as it works on `at_once`, and one more
    /// if it has work for that. (Its statements can be in each other's way, and then most of them wait.)
    fn useful(&self, at_once: f32, statements: usize) -> usize {
        let most = statements.clamp(1, self.seats.cores.places());
        if !self.seats.cores.wanted() {
            return most;
        }
        let has = self.has.len() as f32;
        let useful = match has {
            0.0 => at_once.ceil(),
            _ if at_once > has - 0.2 => has + 1.0,
            _ if at_once < has - 0.6 => has - 1.0,
            _ => has,
        };
        (useful as usize).clamp(1, most)
    }

    /// Ask for as many as it `wants` altogether, and give back what is more.
    fn want(&mut self, wants: usize) {
        self.has.truncate(wants);
        self.asks.truncate(wants - self.has.len());
        while self.has.len() + self.asks.len() < wants {
            let runs = self.runs.clone();
            self.asks.push(Box::pin(async move { runs.beside().await.uncounted() }));
        }
    }

    /// Take those that are there, and wait until it has `least`.
    async fn take(&mut self, least: usize) {
        poll_fn(|cx| {
            let has = &mut self.has;
            self.asks.retain_mut(|ask| match ask.as_mut().poll(cx) {
                Poll::Ready(place) => {
                    has.push(place);
                    false
                }
                Poll::Pending => true,
            });
            if has.len() < least { Poll::Pending } else { Poll::Ready(()) }
        })
        .await
    }

    /// Bind the worker to `n` cores, if it has more statements than that, or others are bound: it would share a core with one of them
    /// for as long as the kernel leaves it there.
    fn bind(&mut self, worker: &Worker, n: usize, statements: usize) {
        let shares = n < statements || (statements > 0 && self.seats.others(&self.on));
        self.seats.choose(&mut self.on, if shares { n } else { 0 });
        if self.on != self.bound {
            self.bound.clone_from(&self.on);
            if self.on.is_empty() { worker.bind(&self.seats.all()) } else { worker.bind(&self.on) }
        }
    }
}

impl Drop for Places {
    fn drop(&mut self) {
        self.seats.choose(&mut self.on, 0);
    }
}

/// Somebody looks after a worker for as long as there is this. However that ends (rolld fails there, or its runtime goes), the worker
/// doesn't stay as it is: it goes on, and its next statement has somebody look after it again, unless nobody can.
struct LookedAfter(Weak<Worker>, bool);

impl Drop for LookedAfter {
    fn drop(&mut self) {
        if let Some(w) = self.0.upgrade() {
            let mut s = w.at_work.lock();
            (s.looked_after, s.rests, s.exact) = (!self.1, None, false);
            w.stand(false);
        }
    }
}

/// Look after a worker's turns for as long as it lives.
async fn turns(mut looked_after: LookedAfter, awaken: Arc<Notify>, seats: Arc<Seats>, payer: Payer) {
    let worker = looked_after.0.clone();
    let mut places: Option<Places> = None;
    // (Not the first who looks after it, if the one before failed: what was counted then is over.)
    let (mut before, mut began) = (worker.upgrade().map_or(0, |w| w.had()), Instant::now());
    let (mut who, mut asked, mut exact) = (payer(), began, false);
    loop {
        // (Another place counts as soon as it's there. While it has one it waits for more no longer than a slice, and works meanwhile:
        // if several waited for each other's, nobody would go on.)
        while let Some(p) = places.as_mut().filter(|p| !p.asks.is_empty())
            && tokio::time::timeout_at(began + SLICE, p.take(p.has.len() + 1)).await.is_ok()
        {
            let Some(w) = worker.upgrade() else { return };
            let statements = w.at_work.lock().statements.len();
            p.bind(&w, p.has.len(), statements);
        }
        if exact {
            let _ = tokio::time::timeout_at(began + SLICE, awaken.notified()).await;
        } else {
            tokio::time::sleep_until(began + SLICE).await;
        }
        let Some(w) = worker.upgrade().filter(|w| !w.dead()) else { return };
        // (Without a clock nobody can say who works: then there are no turns, and it's looked after by nobody from now on. Nor does anybody hear
        // what it asks for.)
        let Some(new) = w.look() else {
            looked_after.1 = false;
            let _ = w.order(Order::May { number: u64::MAX, bytes: u64::MAX }, None);
            return;
        };
        w.tell(new);
        w.hold();
        let (now, had, stood) = (Instant::now(), w.had(), w.stood());
        let (statements, over) = {
            let mut s = w.at_work.lock();
            (s.statements.len(), s.over(now, stood))
        };
        over.into_iter().for_each(|order| _ = w.order(order, None));
        let (worked, passed) = (Duration::from_micros(had - before), (now - began).max(Duration::from_micros(1)));
        (before, began) = (had, now);
        if now - asked >= ASKED {
            let now_who = payer();
            if now_who != who && let Some(mut p) = places.take() {
                p.bind(&w, 0, 0);
            }
            (who, asked) = (now_who, now);
        }
        if places.is_none() && !worked.is_zero() && let Some(who) = &who {
            places = Some(Places { runs: seats.cores.runs(who), seats: seats.clone(), has: vec![], asks: vec![], on: vec![], bound: vec![] });
        }
        if let Some(p) = &places {
            // (All of it counts for its owner: many databases that each do a little do much. But that doesn't make others take turns.)
            if worked * 10 >= SLICE { p.runs.had(worked) } else { p.runs.did(worked) }
        }
        // (While its owner is the only one, the kernel shares: turns would cost some of the cores, and gain nobody anything.)
        let shares = places.as_ref().is_some_and(|p| !p.runs.is_alone());
        exact = shares && places.as_ref().is_some_and(|p| p.runs.is_heavy());

        // Nothing to do: it stands still, and has no place, until there is a statement.
        let mut still = None;
        if statements == 0 {
            let mut s = w.at_work.lock();
            // (On a busy machine it can have answered before its nursery says which process it is. Then it's looked at again.)
            if s.statements.is_empty() && w.known() {
                (s.rests, s.exact) = (Some(!exact), false);
                still = Some(Still::new(&w));
            }
        }
        if still.is_some() {
            match &mut places {
                Some(p) if exact => p.want(0),
                // (What it had isn't kept for one that rests.)
                Some(p) => {
                    p.bind(&w, 0, 0);
                    places = None;
                }
                None => {}
            }
            drop(w);
            awaken.notified().await;
            let Some(w) = worker.upgrade().filter(|w| !w.dead()) else { return };
            if exact && let Some(p) = places.as_mut().filter(|p| p.runs.is_heavy() && !p.runs.is_alone()) {
                drop(w);
                p.seats.choose(&mut p.on, 0);
                p.want(1);
                p.take(1).await;
                let Some(w) = worker.upgrade() else { return };
                let mut s = w.at_work.lock();
                s.exact = true;
                let statements = s.statements.len();
                drop(s);
                p.bind(&w, 1, statements);
            }
            drop(still);
            began = Instant::now();
            if began - asked >= ASKED {
                let now_who = payer();
                if now_who != who && let Some(mut p) = places.take() && let Some(w) = worker.upgrade() {
                    p.bind(&w, 0, 0);
                }
                (who, asked) = (now_who, began);
            }
            continue;
        }
        w.at_work.lock().exact = exact;
        let Some(p) = &mut places else { continue };
        // One that waits for its storage or for its client needs none, nor does small work of an owner who hadn't much lately.
        let works = shares && (worked * 4 >= passed || (exact && !worked.is_zero()));
        let wants = if works { p.useful(worked.as_secs_f32() / passed.as_secs_f32(), statements) } else { 0 };
        if !p.has.is_empty() && p.runs.yields(SLICE) {
            // (First it leaves the core, and then the place: whoever has that next looks for a core.)
            match p.has.len() - 1 {
                0 => {
                    still = Some(Still::new(&w));
                    p.seats.choose(&mut p.on, 0);
                }
                n => p.bind(&w, n, statements),
            }
            p.has.pop();
        }
        p.want(wants);
        p.take(0).await;
        let mut w = w;
        if wants > 0 && p.has.is_empty() {
            // Not its turn. (It isn't held here meanwhile: whoever closes the database ends it.)
            still = still.or_else(|| Some(Still::new(&w)));
            p.seats.choose(&mut p.on, 0);
            drop(w);
            p.take(1).await;
            let Some(again) = worker.upgrade() else { return };
            w = again;
        }
        p.bind(&w, p.has.len(), if wants > 0 { statements } else { 0 });
        if still.take().is_some() {
            began = Instant::now();
        }
    }
}

/// The worker stands still as long as there is one of these.
struct Still(Weak<Worker>);

impl Still {
    fn new(worker: &Arc<Worker>) -> Self {
        worker.stand(true);
        Still(Arc::downgrade(worker))
    }
}

impl Drop for Still {
    fn drop(&mut self) {
        if let Some(w) = self.0.upgrade() {
            w.stand(false);
        }
    }
}
