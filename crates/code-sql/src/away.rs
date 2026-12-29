//! Whether a server still answers.
//!
//! Once a call has waited for a moment, and nobody else had an answer since, one asks whether the server answers at all
//! ([`Server::look`]). If it doesn't, everybody who waits is let go, and nobody begins to wait until it does.
//!
//! A server that is only slow isn't touched: any answer, on any connection, says that it's there.

use crate::{Error, Result};
use parking_lot::Mutex;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// How long one waits, and how many.
#[derive(Clone, Copy, Debug)]
pub struct Patience {
    /// After so long without an answer to anybody, one asks whether the server is there.
    pub suspect: Duration,
    /// So long that has to log in and answer `SELECT 1`. After two in a row that didn't, the server is away.
    pub check: Duration,
    /// So often it's asked again then.
    pub again: Duration,
    /// So many calls of this process wait for one server. One more is refused.
    pub waiting: usize,
    /// So much longer than it may run at the server (`statement_timeout`) a statement is waited for.
    pub beyond: Duration,
}

impl Patience {
    pub const DEFAULT: Patience =
        Patience { suspect: Duration::from_secs(1), check: Duration::from_secs(2), again: Duration::from_secs(1), waiting: 256, beyond: Duration::from_secs(10) };
}

static PATIENCE: OnceLock<Patience> = OnceLock::new();

/// For every pool that is connected from here on, unless its options say otherwise. The first one counts.
pub fn set_patience(p: Patience) {
    let _ = PATIENCE.set(p);
}

pub(crate) fn patience() -> Patience {
    PATIENCE.get().copied().unwrap_or(Patience::DEFAULT)
}

/// Checks in a row without an answer.
const CHECKS: u32 = 2;
/// Whoever goes on waiting asks again after longer and longer, up to this: the server is there then, and only slow.
const RARELY: Duration = Duration::from_secs(10);

/// Those that are there, for the metric.
static SERVERS: Mutex<Vec<Weak<Server>>> = Mutex::new(Vec::new());
/// How long servers were away, in milliseconds, but for the one time that isn't over; and how many calls were refused or let go for it.
static AWAY_MS: AtomicU64 = AtomicU64::new(0);
static LET_GO: AtomicU64 = AtomicU64::new(0);

/// Since this process began: for how many milliseconds a server didn't answer, and how many calls ended for it.
pub fn away_so_far() -> (u64, u64) {
    let now: u128 = SERVERS.lock().iter().filter_map(Weak::upgrade).filter_map(|s| s.gone.lock().map(|at| at.elapsed().as_millis())).sum();
    (AWAY_MS.load(SeqCst) + now as u64, LET_GO.load(SeqCst))
}

/// Why a call has no answer.
pub(crate) enum Failed {
    /// It has one: the server's or the connection's error.
    Said(tokio_postgres::Error),
    /// The server is away.
    Away,
    /// It took longer than any statement may.
    Late(Duration),
}

impl Failed {
    pub fn code(&self) -> Option<&str> {
        match self {
            Failed::Said(e) => e.code().map(|c| c.code()),
            _ => None,
        }
    }
}

impl From<tokio_postgres::Error> for Failed {
    fn from(e: tokio_postgres::Error) -> Self {
        Failed::Said(e)
    }
}

impl From<Failed> for Error {
    fn from(f: Failed) -> Self {
        match f {
            Failed::Said(e) => Error::Postgres(e),
            Failed::Away => away(),
            Failed::Late(d) => Error::Unavailable(format!("the database had no answer within {} s; try again", d.as_secs())),
        }
    }
}

fn away() -> Error {
    LET_GO.fetch_add(1, SeqCst);
    Error::Unavailable("the database doesn't answer just now; try again".into())
}

type Check = Box<dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// One that this process has connections to.
pub(crate) struct Server {
    pub patience: Patience,
    /// Logs in on a connection of its own, asks, and says whether there was any answer.
    check: Check,
    name: String,
    answers: AtomicU64,
    waiting: AtomicUsize,
    looking: AtomicBool,
    away: watch::Sender<bool>,
    /// Since when it's away.
    gone: Mutex<Option<Instant>>,
}

/// A call that may wait, for as long as there is this.
pub(crate) struct Call(Arc<Server>);

impl Drop for Call {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, SeqCst);
    }
}

/// Somebody waits, and wonders now and then.
pub(crate) struct Wonders {
    since: Instant,
    answers: u64,
    after: Duration,
}

impl Server {
    pub fn new(name: String, patience: Patience, check: Check) -> Arc<Server> {
        let s = Arc::new(Server { patience, check, name, answers: AtomicU64::new(0), waiting: AtomicUsize::new(0), looking: AtomicBool::new(false), away: watch::Sender::new(false), gone: Mutex::new(None) });
        let mut all = SERVERS.lock();
        all.retain(|s| s.strong_count() > 0);
        all.push(Arc::downgrade(&s));
        s
    }

    pub fn is_away(&self) -> bool {
        *self.away.borrow()
    }

    /// Before anything that may wait.
    pub fn enter(self: &Arc<Self>) -> Result<Call> {
        self.here()?;
        let call = Call(self.clone());
        if self.waiting.fetch_add(1, SeqCst) >= self.patience.waiting {
            LET_GO.fetch_add(1, SeqCst);
            return Err(Error::Unavailable("too many wait for the database just now; try again".into()));
        }
        Ok(call)
    }

    pub fn here(&self) -> Result<()> {
        if self.is_away() { Err(away()) } else { Ok(()) }
    }

    /// The server said something, on whatever connection.
    pub fn answered(&self) {
        self.answers.fetch_add(1, SeqCst);
        if self.is_away() {
            self.is_back();
        }
    }

    pub fn wonders(&self) -> Wonders {
        Wonders { since: Instant::now(), answers: self.answers.load(SeqCst), after: self.patience.suspect }
    }

    /// Ask whether it's there if `w` has waited for long enough and nobody had an answer meanwhile.
    pub fn wonder(self: &Arc<Self>, w: &mut Wonders) {
        if w.since.elapsed() < w.after {
            return;
        }
        let answers = self.answers.load(SeqCst);
        if answers == w.answers {
            self.look();
            w.after = (w.after * 2).min(RARELY);
        }
        (w.since, w.answers) = (Instant::now(), answers);
    }

    /// Wait on this thread for what a client asked: until it's there, until the server is away, or for `most`.
    pub fn wait<T>(self: &Arc<Self>, most: Option<Duration>, f: impl Future<Output = Result<T, tokio_postgres::Error>>) -> Result<T, Failed> {
        // (Its timers are our runtime's: this thread may belong to none.)
        let _timers = crate::pg::rt().enter();
        let r = futures::executor::block_on(tokio::task::unconstrained(async {
            tokio::pin!(f);
            let (began, mut w, mut away) = (Instant::now(), self.wonders(), self.away.subscribe());
            loop {
                tokio::select! {
                    biased;
                    r = &mut f => return r.map_err(Failed::Said),
                    _ = away.wait_for(|a| *a) => return Err(Failed::Away),
                    _ = tokio::time::sleep(w.after) => self.wonder(&mut w),
                }
                if let Some(most) = most.filter(|m| began.elapsed() >= *m) {
                    return Err(Failed::Late(most));
                }
            }
        }));
        // (Also a refusal is an answer. A connection that broke isn't one.)
        if match &r { Ok(_) => true, Err(Failed::Said(e)) => e.as_db_error().is_some(), Err(_) => false } {
            self.answered();
        }
        r
    }

    /// Before trying again: `d`, or less if it turns out to be away.
    pub fn pause(self: &Arc<Self>, d: Duration) {
        let _timers = crate::pg::rt().enter();
        let mut away = self.away.subscribe();
        let _ = futures::executor::block_on(tokio::task::unconstrained(tokio::time::timeout(d, async { away.wait_for(|a| *a).await.map(|_| ()) })));
    }

    /// Ask, unless somebody does already, until there is an answer.
    pub fn look(self: &Arc<Self>) {
        if self.looking.swap(true, SeqCst) {
            return;
        }
        let me = self.clone();
        crate::pg::rt().spawn(async move {
            let (before, mut failed) = (me.answers.load(SeqCst), 0);
            loop {
                let began = tokio::time::Instant::now();
                if tokio::time::timeout(me.patience.check, (me.check)()).await.unwrap_or(false) {
                    me.answered();
                }
                if me.answers.load(SeqCst) != before {
                    break;
                }
                failed += 1;
                if failed == CHECKS {
                    // (One that refuses at once may be starting again: it has as long as one that is silent.)
                    tokio::time::sleep_until(began + me.patience.check).await;
                    if me.answers.load(SeqCst) != before {
                        break;
                    }
                    me.is_gone(before);
                }
                // Not at the same moment as every other process that noticed.
                let shift = Duration::from_micros(shift() % (me.patience.again.as_micros() as u64 / 4).max(1));
                tokio::time::sleep_until(began + if failed < CHECKS { me.patience.check } else { me.patience.again } + shift).await;
            }
            me.looking.store(false, SeqCst);
        });
    }

    fn is_gone(&self, answers: u64) {
        if self.away.send_if_modified(|a| !std::mem::replace(a, true)) {
            *self.gone.lock() = Some(Instant::now());
            tracing::warn!(db = %self.name, "the database doesn't answer; nobody waits for it until it does");
            // (An answer in just this moment.)
            if self.answers.load(SeqCst) != answers {
                self.is_back();
            }
        }
    }

    fn is_back(&self) {
        if self.away.send_if_modified(|a| std::mem::replace(a, false)) {
            let away = self.gone.lock().take().map_or(Duration::ZERO, |at| at.elapsed());
            AWAY_MS.fetch_add(away.as_millis() as u64, SeqCst);
            tracing::warn!(db = %self.name, after_s = away.as_secs_f64(), "the database answers again");
        }
    }
}

/// Some number, another one in each process.
fn shift() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| u64::from(d.subsec_nanos()));
    now ^ u64::from(std::process::id()).wrapping_mul(2_654_435_761)
}
