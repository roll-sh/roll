//! Whether a server still answers.
//!
//! Once a call has waited for a moment, and nobody else had an answer since, one asks whether the server answers at all
//! ([`Server::look`]). If it doesn't, everybody who waits is let go, and nobody begins to wait until it does.
//!
//! A server that is only slow isn't touched: any answer, on any connection, says that it's there.

use crate::pg::OPENING;
use crate::{Error, Result};
use parking_lot::Mutex;
use std::cell::Cell;
use std::future::Future;
use std::marker::PhantomData;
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
    /// So many calls of this process wait for a server once it's asked whether it's there. One more is refused.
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
/// While it's away, every so many times [`Patience::again`] one call is let through as if it weren't.
const TRIES: u32 = 10;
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

/// (Whether it was a value that the database can't hold, [`Error::Unfit`], is said where it's known what was sent: `PgConn::note_of`.)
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
    /// The same as `away` says, for whoever only looks.
    is_away: AtomicBool,
    /// Since when it's away.
    gone: Mutex<Option<Instant>>,
    /// When the next call is let through although it's away.
    next_try: Mutex<Instant>,
    /// How long a check has: twice what the last answer to one took, and at least [`Patience::check`].
    patient: Mutex<Duration>,
    /// Whether it takes `client_connection_check_interval`: what the first session heard.
    pub looks: OnceLock<bool>,
}

/// How the call of this thread takes it that the server is away.
#[derive(Clone, Copy, PartialEq)]
enum Insists {
    No,
    /// It tries all the same, for as long as a connection may take to be opened.
    Tries,
    /// It waits as if nobody had noticed.
    Waits,
}

thread_local! {
    static INSISTS: Cell<Insists> = const { Cell::new(Insists::No) };
    static PARKED: (Arc<Parked>, std::task::Waker) = {
        let me = Arc::new(Parked { thread: std::thread::current(), woken: AtomicBool::new(false) });
        (me.clone(), me.into())
    };
}

/// Whoever waits for a statement looks up so often: is the server away, has it taken too long?
pub(crate) const LOOK_UP: Duration = Duration::from_millis(100);

/// A thread that waits for a statement.
struct Parked {
    thread: std::thread::Thread,
    woken: AtomicBool,
}

impl std::task::Wake for Parked {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if !self.woken.swap(true, SeqCst) {
            self.thread.unpark();
        }
    }
}

/// A call that may wait, for as long as there is this. It stays on its thread.
pub(crate) struct Call<'a> {
    counted: Option<&'a Server>,
    before: Insists,
    _here: PhantomData<*const ()>,
}

impl<'a> Call<'a> {
    fn new(counted: Option<&'a Server>, insists: Insists) -> Call<'a> {
        // (One inside another goes on as that one does.)
        let before = INSISTS.get();
        if before == Insists::No {
            INSISTS.set(insists);
        }
        Call { counted, before, _here: PhantomData }
    }
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        INSISTS.set(self.before);
        if let Some(s) = &self.counted {
            s.waiting.fetch_sub(1, SeqCst);
        }
    }
}

/// A call of the cluster's own (its leases): it's neither counted nor let go.
pub(crate) fn apart() -> Call<'static> {
    Call::new(None, Insists::Waits)
}

/// Somebody waits, and wonders now and then.
pub(crate) struct Wonders {
    since: Instant,
    answers: u64,
    after: Duration,
}

impl Server {
    pub fn new(name: String, patience: Patience, check: Check) -> Arc<Server> {
        let s = Arc::new(Server { patience, check, name, answers: AtomicU64::new(0), waiting: AtomicUsize::new(0), looking: AtomicBool::new(false), away: watch::Sender::new(false), is_away: AtomicBool::new(false), gone: Mutex::new(None), next_try: Mutex::new(Instant::now()), patient: Mutex::new(patience.check), looks: OnceLock::new() });
        let mut all = SERVERS.lock();
        all.retain(|s| s.strong_count() > 0);
        all.push(Arc::downgrade(&s));
        s
    }

    /// Tells when it's away and when it's there again.
    pub fn away(&self) -> watch::Receiver<bool> {
        self.away.subscribe()
    }

    pub fn is_away(&self) -> bool {
        self.is_away.load(SeqCst)
    }

    /// Before anything that may wait.
    pub fn enter(&self) -> Result<Call<'_>> {
        let insists = if self.is_away() && INSISTS.get() == Insists::No {
            self.try_now()?;
            Insists::Tries
        } else {
            Insists::No
        };
        let before = self.waiting.fetch_add(1, SeqCst);
        let call = Call::new(Some(self), insists);
        // (Only once somebody wonders: while it answers, nobody is refused, however many they are.)
        if before >= self.patience.waiting && self.looking.load(SeqCst) {
            LET_GO.fetch_add(1, SeqCst);
            return Err(Error::Unavailable("too many wait for the database just now; try again".into()));
        }
        Ok(call)
    }

    pub fn here(&self) -> Result<()> {
        if self.is_away() && INSISTS.get() == Insists::No { Err(away()) } else { Ok(()) }
    }

    /// It's away: is it this call's turn to try all the same? A check logs in, and who is logged in may be answered before anybody can.
    fn try_now(&self) -> Result<()> {
        let mut next = self.next_try.lock();
        let now = Instant::now();
        if now < *next {
            return Err(away());
        }
        *next = now + self.patience.again * TRIES;
        Ok(())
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
    ///
    /// Every statement goes through this. One that is answered soon costs what waiting for it does, and to say that there was an answer:
    /// no clock, no timer, nothing anybody shares. Only who waits for longer looks up now and then ([`LOOK_UP`]).
    pub fn wait<T>(self: &Arc<Self>, most: Option<Duration>, f: impl Future<Output = Result<T, tokio_postgres::Error>>) -> Result<T, Failed> {
        let mut f = std::pin::pin!(tokio::task::unconstrained(f));
        let mut waits: Option<(Instant, Wonders)> = None;
        let r = PARKED.with(|(me, waker)| {
            let mut cx = std::task::Context::from_waker(waker);
            loop {
                if let std::task::Poll::Ready(r) = f.as_mut().poll(&mut cx) {
                    return r.map_err(Failed::Said);
                }
                while !me.woken.swap(false, SeqCst) {
                    std::thread::park_timeout(LOOK_UP);
                    if !me.woken.load(SeqCst) {
                        self.goes_on(most, waits.get_or_insert_with(|| (Instant::now(), self.wonders())))?;
                    }
                }
            }
        });
        // (Also a refusal is an answer. A connection that broke isn't one.)
        if match &r { Ok(_) => true, Err(Failed::Said(e)) => e.as_db_error().is_some(), Err(_) => false } {
            self.answered();
        }
        r
    }

    /// Whether a statement is still waited for, by whoever has done so for a while.
    #[cold]
    fn goes_on(self: &Arc<Self>, most: Option<Duration>, (began, w): &mut (Instant, Wonders)) -> Result<(), Failed> {
        let insists = INSISTS.get();
        if insists == Insists::No && self.is_away() {
            return Err(Failed::Away);
        }
        let most = if insists == Insists::Tries { Some(most.unwrap_or(OPENING).min(OPENING)) } else { most };
        if let Some(most) = most.filter(|m| began.elapsed() >= *m) {
            return Err(Failed::Late(most));
        }
        self.wonder(w);
        Ok(())
    }

    /// Before trying again: `d`, or less if it turns out to be away.
    pub fn pause(self: &Arc<Self>, d: Duration) {
        if INSISTS.get() != Insists::No {
            return std::thread::sleep(d);
        }
        let _timers = crate::pg::rt().enter();
        let mut away = self.away.subscribe();
        let _ = futures::executor::block_on(tokio::task::unconstrained(tokio::time::timeout(d, async { away.wait_for(|a| *a).await.map(|_| ()) })));
    }

    /// How many answers there were, for [`Server::look_unless_answered`].
    pub fn answers(&self) -> u64 {
        self.answers.load(SeqCst)
    }

    /// [`Server::look`], if there was no answer to anybody since there were so many (a refusal is one, too).
    pub fn look_unless_answered(self: &Arc<Self>, before: u64) {
        if self.answers() == before {
            self.look();
        }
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
                let (began, has) = (tokio::time::Instant::now(), *me.patient.lock());
                me.ask(has).await;
                if me.answers.load(SeqCst) != before {
                    break;
                }
                failed += 1;
                if failed == CHECKS {
                    // (One that refuses at once may be starting again: it has as long as one that is silent.)
                    tokio::time::sleep_until(began + has).await;
                    if me.answers.load(SeqCst) != before {
                        break;
                    }
                    me.is_gone(before);
                    tokio::spawn(me.clone().ask_slowly(before));
                }
                // Not at the same moment as every other process that noticed.
                let shift = Duration::from_micros(shift() % (me.patience.again.as_micros() as u64 / 4).max(1));
                tokio::time::sleep_until(began + if failed < CHECKS { has } else { me.patience.again } + shift).await;
            }
            me.looking.store(false, SeqCst);
        });
    }

    /// One check, for `has`.
    async fn ask(&self, has: Duration) {
        let began = Instant::now();
        if tokio::time::timeout(has, (self.check)()).await.unwrap_or(false) {
            *self.patient.lock() = (began.elapsed() * 2).clamp(self.patience.check, OPENING.max(self.patience.check));
            self.answered();
        }
    }

    /// Beside the others, while there is no answer: one that has longer and longer. The server may only be slow to let anybody in.
    async fn ask_slowly(self: Arc<Self>, before: u64) {
        let mut has = *self.patient.lock();
        while self.answers.load(SeqCst) == before {
            has = (has * 2).min(OPENING.max(self.patience.check));
            self.ask(has).await;
            tokio::time::sleep(self.patience.again).await;
        }
    }

    fn is_gone(&self, answers: u64) {
        if self.away.send_if_modified(|a| {
            self.is_away.store(true, SeqCst);
            !std::mem::replace(a, true)
        }) {
            *self.gone.lock() = Some(Instant::now());
            *self.next_try.lock() = Instant::now() + self.patience.again * TRIES;
            tracing::warn!(db = %self.name, "the database doesn't answer; nobody waits for it until it does");
            // (An answer in just this moment.)
            if self.answers.load(SeqCst) != answers {
                self.is_back();
            }
        }
    }

    fn is_back(&self) {
        if self.away.send_if_modified(|a| {
            self.is_away.store(false, SeqCst);
            std::mem::replace(a, false)
        }) {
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
