//! Which databases compute when several want the node's cores ([`budget::cores`]).
//!
//! A worker is a process with a thread for each statement, and the kernel shares the cores by threads: who has many statements at
//! work would have nearly all of it. So while statements run longer than a moment, their worker is looked at every few
//! milliseconds from outside. One that works needs places, one for each of its statements up to the number of cores. When somebody
//! who had less waits, it gives one back. With fewer places than statements it runs on as many cores, and with none it stands
//! still (SIGSTOP) until its next turn. Nothing of this needs the worker's help, or asks it anything.
//!
//! An owner who has been the only one for a while takes no turns: the kernel shares among their databases. The statements of one
//! database always share what it has that way. Nothing runs for a worker that has nothing to do.

use crate::process::Worker;
use budget::Who;
use budget::cores::{Beside, Cores, Runs};
use parking_lot::Mutex;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::Poll;
use std::time::Duration;
use tokio::time::Instant;

/// How long a worker computes before somebody else may have its place, and how often it's looked at.
const SLICE: Duration = Duration::from_millis(5);

/// Told of processor time as it's seen, in microseconds.
pub(crate) type Tell = Arc<dyn Fn(u64) + Send + Sync>;

/// A statement at work. Its worker has turns while there are any.
pub(crate) struct Working(Weak<Worker>);

impl Working {
    pub fn new(worker: &Arc<Worker>, who: impl FnOnce() -> Who, tell: impl FnOnce() -> Tell) -> Self {
        if worker.at_work.lock().begins() {
            tokio::spawn(turns(Arc::downgrade(worker), worker.seats.clone(), who(), tell()));
        }
        Working(Arc::downgrade(worker))
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        if let Some(w) = self.0.upgrade() {
            w.at_work.lock().statements -= 1;
        }
    }
}

/// How many statements a worker has, and whether somebody looks after its turns.
#[derive(Default)]
pub(crate) struct AtWork {
    statements: usize,
    looked_after: bool,
}

impl AtWork {
    /// One more. Whether it's the first in a while.
    fn begins(&mut self) -> bool {
        self.statements += 1;
        !std::mem::replace(&mut self.looked_after, true)
    }

    /// Whether nobody has to look after it any more.
    fn ends(&mut self) -> bool {
        self.looked_after = self.statements > 0;
        !self.looked_after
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

/// Look after a worker's turns until it has nothing to do any more.
async fn turns(worker: Weak<Worker>, seats: Arc<Seats>, who: Who, tell: Tell) {
    let mut places: Option<Places> = None;
    let Some(mut before) = worker.upgrade().map(|w| w.had()) else { return };
    let mut began = Instant::now();
    loop {
        // (Another place counts as soon as it's there.)
        while let Some(p) = places.as_mut().filter(|p| !p.asks.is_empty())
            && tokio::time::timeout_at(began + SLICE, p.take(p.has.len() + 1)).await.is_ok()
        {
            let Some(w) = worker.upgrade() else { return };
            let statements = w.at_work.lock().statements;
            p.bind(&w, p.has.len(), statements);
        }
        tokio::time::sleep_until(began + SLICE).await;
        let Some(w) = worker.upgrade() else { return };
        // (Without a clock nobody can say who works: then there are no turns, and it's looked after by nobody from now on.)
        let Some(new) = w.look() else { return };
        if new > 0 {
            tell(new);
        }
        let (now, had, statements) = (Instant::now(), w.had(), w.at_work.lock().statements);
        let (worked, passed) = (Duration::from_micros(had - before), now - began);
        (before, began) = (had, now);
        if places.is_none() && worked * 10 >= passed {
            places = Some(Places { runs: seats.cores.runs(&who), seats: seats.clone(), has: vec![], asks: vec![], on: vec![], bound: vec![] });
        }
        let p = match &mut places {
            Some(p) => p,
            None if w.at_work.lock().ends() => return,
            None => continue,
        };
        p.runs.had(worked);
        // One that waits for its storage or for its client needs none, nor does small work of an owner who hadn't much lately.
        // While its owner is the only one, the kernel shares: turns would cost some of the cores, and gain nobody anything.
        let works = !p.runs.is_alone() && (worked * 4 >= passed || (p.runs.is_heavy() && worked * 10 >= passed));
        let wants = if works { p.useful(worked.as_secs_f32() / passed.as_secs_f32(), statements) } else { 0 };
        let mut still = None;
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
        if wants == 0 && w.at_work.lock().ends() {
            return;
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
