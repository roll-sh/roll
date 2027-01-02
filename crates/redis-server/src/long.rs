//! Commands that leave their core's thread, as they may compute for long or wait for a socket with the engine (`conn::is_long`: scripts,
//! MIGRATE, DEBUG).
//!
//! **A thread is for who has the engine.** A database does one command after the other, so of those that are sent to it one needs a
//! thread and the others nothing but their turn. They wait for it as tasks, in the order they came, and the thread takes one after the
//! other. So one database has one thread here, however many connections send it scripts.
//!
//! **One account has [`THREADS`]** at a time on a node, as somebody may have many databases. Whose databases have as many already waits too, as
//! a task, and hears so after [`PATIENCE`].
//!
//! **BUSY** is told when it's due ([`Shard::told_busy`](crate::database::Shard)): all who wait for a script that runs past
//! `busy-reply-threshold` hear of it at once, and nobody looks for it in between. SCRIPT KILL and FUNCTION KILL need neither a turn nor a
//! thread: a connection answers them by itself while the script is busy.
//!
//! The threads are this module's own, a few for each core. A core's runtime has others, for a moment's work, which a command without an
//! end would take away from everybody on that core.

use crate::database::{Database, EngineGuard};
use bytes::Bytes;
use parking_lot::{Condvar, Mutex};
use redis_engine::commands::replication::ServerAction;
use redis_engine::commands::scripting;
use redis_engine::{Client, Outcome, Reply};
use std::collections::{HashMap, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, LazyLock, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// So many databases of one account have a command at work that left its core's thread.
pub const THREADS: usize = 16;
/// So long somebody waits for another database of the same account: as `busy-reply-threshold` is by itself.
const PATIENCE: Duration = Duration::from_secs(5);
/// A database that always has a next one gives its place to another one of its account after so long, if one waits.
const SLICE: Duration = Duration::from_millis(50);
/// How long it's known whose a database is.
const KNOWN: Duration = Duration::from_secs(60);
/// And how long the first script of a database waits for that.
const FIRST: Duration = Duration::from_secs(1);
/// A thread that had nothing to do for so long ends.
const RESTS: Duration = Duration::from_secs(10);

/// Why a command didn't run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// A script is busy, or somebody debugs one.
    Busy,
    /// Other databases of the same account have all that it may have.
    Others,
}

/// Whose a database is, asked of a catalog.
type AccountOf = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Who has how much of a node's threads for such commands.
#[derive(Default)]
pub struct Places {
    account: OnceLock<AccountOf>,
    owners: Mutex<HashMap<String, Weak<Semaphore>>>,
}

impl std::fmt::Debug for Places {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Places")
    }
}

impl Places {
    /// Whose a database is. One that's nobody's counts for itself.
    pub fn accounts(&self, of: impl Fn(&str) -> Option<String> + Send + Sync + 'static) {
        let _ = self.account.set(Box::new(of));
    }

    fn of(&self, owner: &str) -> Arc<Semaphore> {
        let mut owners = self.owners.lock();
        if let Some(s) = owners.get(owner).and_then(Weak::upgrade) {
            return s;
        }
        owners.retain(|_, s| s.strong_count() > 0);
        let s = Arc::new(Semaphore::new(THREADS));
        owners.insert(owner.to_string(), Arc::downgrade(&s));
        s
    }
}

/// A database's own line.
#[derive(Default)]
pub struct Line {
    waits: Mutex<Waits>,
    places: OnceLock<Arc<Places>>,
    /// What its account has, and since when that's known.
    whose: Mutex<Option<(Instant, Arc<Semaphore>)>>,
    /// The first of it waits for other databases of the account.
    for_others: AtomicBool,
}

#[derive(Default)]
struct Waits {
    /// In the order they came.
    all: VecDeque<Arc<dyn Waiting>>,
    /// So many of them don't wait any more.
    gone: usize,
    /// Somebody sees to it that each has its turn.
    served: bool,
}

impl Line {
    pub fn set(&self, places: Arc<Places>) {
        let _ = self.places.set(places);
    }

    /// What its account has, if that's known. What is known for long is asked for again beside that: nobody waits for a catalog, which may
    /// take its time.
    fn known(&self, db: &Arc<Database>) -> Option<Arc<Semaphore>> {
        let mut whose = self.whose.lock();
        let (asked, threads) = whose.as_mut()?;
        if asked.elapsed() >= KNOWN {
            *asked = Instant::now();
            let db = db.clone();
            tokio::spawn(async move {
                // (No answer, or nobody's: it stays whose it was.)
                if let Some(owner) = db.long.asks(&db.id).await {
                    db.long.is(&owner);
                }
            });
        }
        Some(threads.clone())
    }

    fn places(&self) -> &Arc<Places> {
        static ALONE: LazyLock<Arc<Places>> = LazyLock::new(Arc::default);
        self.places.get().unwrap_or(&ALONE)
    }

    /// Whose the database is.
    async fn asks(&self, db: &str) -> Option<String> {
        let (places, id) = (self.places().clone(), db.to_string());
        places.account.get()?;
        tokio::task::spawn_blocking(move || places.account.get().and_then(|of| of(&id))).await.ok().flatten()
    }

    fn is(&self, owner: &str) -> Arc<Semaphore> {
        let threads = self.places().of(owner);
        *self.whose.lock() = Some((Instant::now(), threads.clone()));
        threads
    }

    /// What its account has. The first time it has to be asked for.
    async fn whose(&self, db: &Arc<Database>) -> Arc<Semaphore> {
        if let Some(threads) = self.known(db) {
            return threads;
        }
        match tokio::time::timeout(FIRST, self.asks(&db.id)).await.ok().flatten() {
            Some(owner) => self.is(&owner),
            // (Two names can't be one: an account's has no such beginning.)
            None => self.is(&format!("db:{}", db.id)),
        }
    }

    /// The next one. If there's none, whoever comes sees to it again that they're served.
    fn next(&self) -> Option<Arc<dyn Waiting>> {
        let mut w = self.waits.lock();
        let next = w.all.pop_front();
        w.served = next.is_some();
        next
    }

    /// One of them doesn't wait any more. (They're taken out together: a script that is busy may send all of them away at once.)
    fn leaves(&self) {
        let mut w = self.waits.lock();
        w.gone += 1;
        if w.gone * 2 > w.all.len() {
            w.all.retain(|one| one.waits());
            w.gone = 0;
        }
    }

    fn comes(&self, one: Arc<dyn Waiting>, db: &Arc<Database>) {
        let mut w = self.waits.lock();
        w.all.push_back(one);
        if std::mem::replace(&mut w.served, true) {
            return;
        }
        drop(w);
        // (At once, as a rule.)
        let free = self.known(db).and_then(|threads| threads.try_acquire_owned().ok()).filter(|_| !db.shard(0).engine.is_locked());
        match free {
            Some(place) => serve(db.clone(), place),
            None => drop(tokio::spawn(begin(db.clone()))),
        }
    }
}

/// Wait for a place and the engine, without a thread, and then serve.
async fn begin(db: Arc<Database>) {
    /// If it doesn't come to that, whoever comes next begins anew.
    struct Begins<'a>(&'a Line);
    impl Drop for Begins<'_> {
        fn drop(&mut self) {
            self.0.waits.lock().served = false;
            self.0.for_others.store(false, SeqCst);
        }
    }
    let line = &db.long;
    let begins = Begins(line);
    let threads = line.whose(&db).await;
    let place = match threads.clone().try_acquire_owned() {
        Ok(place) => place,
        Err(_) => {
            line.for_others.store(true, SeqCst);
            let place = threads.acquire_owned().await.expect("it's never closed");
            line.for_others.store(false, SeqCst);
            place
        }
    };
    // (If it's busy, those who wait hear so by themselves.)
    drop(db.engine_unless_busy_async(0).await);
    std::mem::forget(begins);
    serve(db, place);
}

/// On a thread beside the core's, one after the other for as long as there are any: who comes next doesn't wait for the core to send it.
fn serve(db: Arc<Database>, place: OwnedSemaphorePermit) {
    let runtime = tokio::runtime::Handle::current();
    beside(Box::new(move || {
        let _in = runtime.enter();
        let began = Instant::now();
        while let Some(next) = db.long.next() {
            // (One that panics ends its connection, and not the line.)
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| next.goes(&db)));
            // (Other databases of the account may wait for the place.)
            if began.elapsed() > SLICE && place.semaphore().available_permits() == 0 {
                drop(place);
                tokio::spawn(begin(db));
                return;
            }
        }
    }));
}

/// A command in the line.
trait Waiting: Send + Sync {
    fn waits(&self) -> bool;
    fn goes(&self, db: &Arc<Database>);
}

/// What comes of it, with what it was done with.
type Told<S, T> = tokio::sync::oneshot::Sender<(S, Result<T, Refused>)>;

struct Waiter<S, T> {
    /// Until it has its turn, or doesn't wait any more.
    what: Mutex<Option<(S, Told<S, T>)>>,
    f: fn(&mut S, &mut EngineGuard<'_>) -> T,
}

impl<S: Send, T: Send> Waiting for Waiter<S, T> {
    fn waits(&self) -> bool {
        self.what.lock().is_some()
    }

    fn goes(&self, db: &Arc<Database>) {
        let Some((mut what, tell)) = self.what.lock().take() else { return };
        let done = db.engine_unless_busy(0).map(|mut eng| (self.f)(&mut what, &mut eng)).ok_or(Refused::Busy);
        let _ = tell.send((what, done));
    }
}

/// Who goes away doesn't wait any more.
struct Mine<'a, S, T>(Arc<Waiter<S, T>>, &'a Line);

impl<S, T> Mine<'_, S, T> {
    /// What it waited with, unless it has its turn already.
    fn leaves(&self) -> Option<S> {
        let (what, _) = self.0.what.lock().take()?;
        self.1.leaves();
        Some(what)
    }
}

impl<S, T> Drop for Mine<'_, S, T> {
    fn drop(&mut self) {
        self.leaves();
    }
}

/// What a command did, and what there is to do for its connection.
pub struct Ran {
    pub out: Outcome,
    pub pushes: Vec<Bytes>,
    pub actions: Vec<ServerAction>,
    /// When it is to give up waiting, if it blocked.
    pub deadline: Option<i64>,
    /// It wrote something ([`EngineGuard::wrote`]).
    pub wrote: bool,
}

/// Run one that may take long ([`run`]).
pub async fn command(db: &Arc<Database>, client: Client, args: Vec<Bytes>) -> (Client, Vec<Bytes>, Result<Ran, Refused>) {
    let ((client, args), ran) = run(db, (client, args), |(client, args), eng| {
        let out = eng.call(client, args);
        let deadline = matches!(out, Outcome::Blocked).then(|| eng.block_deadline(client.id).unwrap_or(0));
        Ran { out, pushes: eng.take_after_reply(), actions: eng.take_server_actions(), deadline, wrote: eng.wrote() }
    })
    .await;
    (client, args, ran)
}

/// What its client hears of one that was refused.
pub fn refusal(db: &Database, why: Refused, client: &Client, args: &[Bytes]) -> Reply {
    match why {
        Refused::Busy => db.while_busy(client, args),
        Refused::Others => Reply::error(scripting::BUSY_OTHERS),
    }
}

/// Do `f` with the database's engine, on a thread beside the core's, in turn. What it is done with (`what`) comes back in any case.
pub async fn run<S: Send + 'static, T: Send + 'static>(db: &Arc<Database>, what: S, f: fn(&mut S, &mut EngineGuard<'_>) -> T) -> (S, Result<T, Refused>) {
    if db.shard(0).is_busy() {
        return (what, Err(Refused::Busy));
    }
    let came = Instant::now();
    let (tell, mut told) = tokio::sync::oneshot::channel();
    let mine = Mine(Arc::new(Waiter { what: Mutex::new(Some((what, tell))), f }), &db.long);
    db.long.comes(mine.0.clone(), db);
    let why = tokio::select! {
        biased;
        done = &mut told => return done.expect("command thread"),
        () = db.busy(0) => Refused::Busy,
        () = held_up(&db.long, came) => Refused::Others,
    };
    // (If it has its turn already, the one that is busy is this one.)
    match mine.leaves() {
        Some(what) => (what, Err(why)),
        None => told.await.expect("command thread"),
    }
}

/// Resolves when whoever came then has waited for long enough, if it's for other databases.
async fn held_up(line: &Line, came: Instant) {
    let mut until = came + PATIENCE;
    loop {
        tokio::time::sleep_until(until.into()).await;
        if line.for_others.load(SeqCst) {
            return;
        }
        until = Instant::now() + PATIENCE;
    }
}

type Work = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Threads {
    /// What is to be done, and how many threads rest.
    state: Mutex<(VecDeque<Work>, usize)>,
    comes: Condvar,
}

/// On a thread that nothing else waits for. It has the processor of the core that started it, as its data is there: so each core has its
/// own, and so has whoever isn't a core (the HTTP API).
fn beside(work: Work) {
    static THREADS: LazyLock<Vec<Threads>> = LazyLock::new(|| (0..=crate::cores::pool().len()).map(|_| Threads::default()).collect());
    let all = &THREADS[crate::cores::current().map_or(0, |core| core + 1)];
    let mut s = all.state.lock();
    s.0.push_back(work);
    // (Who was woken and isn't there yet still rests, and its work is still here.)
    if s.0.len() <= s.1 {
        all.comes.notify_one();
        return;
    }
    drop(s);
    let goes_on = || {
        let mut s = all.state.lock();
        loop {
            if let Some(work) = s.0.pop_front() {
                drop(s);
                work();
                s = all.state.lock();
                continue;
            }
            s.1 += 1;
            let rested = all.comes.wait_for(&mut s, RESTS).timed_out();
            s.1 -= 1;
            if rested && s.0.is_empty() {
                return;
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("roll-script".into()).spawn(goes_on) {
        tracing::error!(error = %e, "no thread for a command that may take long");
        // (One of the runtime's, then: better than none.)
        if let Some(work) = all.state.lock().0.pop_back() {
            tokio::task::spawn_blocking(work);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(id: &str) -> Arc<Database> {
        Database::new(id, redis_engine::Config::default(), 1)
    }

    /// However many are refused while a script runs, they leave nothing behind.
    #[tokio::test]
    async fn who_is_refused_isnt_in_the_line() {
        let db = db("refused");
        let (ends, until) = std::sync::mpsc::channel::<()>();
        let first = tokio::spawn({
            let db = db.clone();
            async move { run(&db, until, |until, _| until.recv().is_ok()).await.1 }
        });
        while !db.shard(0).engine.is_locked() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        // Those that wait for a moment, and go away or hear BUSY.
        for round in 0..100 {
            let all: Vec<_> = (0..100).map(|_| tokio::spawn({ let db = db.clone(); async move { run(&db, (), |_, _| ()).await.1 } })).collect();
            tokio::time::sleep(Duration::from_millis(1)).await;
            if round % 2 == 0 {
                all.iter().for_each(|t| t.abort());
            } else {
                db.shard(0).scripts.busy.store(true, SeqCst);
                db.shard(0).told_busy.notify_waiters();
            }
            for t in all {
                assert!(matches!(t.await, Err(_) | Ok(Err(Refused::Busy))));
            }
            db.shard(0).scripts.busy.store(false, SeqCst);
            assert!(db.long.waits.lock().all.len() <= 1, "{}", db.long.waits.lock().all.len());
        }
        // And those that come while it's busy.
        db.shard(0).scripts.busy.store(true, SeqCst);
        for _ in 0..100_000 {
            assert_eq!(run(&db, (), |_, _| ()).await.1, Err(Refused::Busy));
        }
        assert!(db.long.waits.lock().all.len() <= 1);
        db.shard(0).scripts.busy.store(false, SeqCst);
        ends.send(()).unwrap();
        assert_eq!(first.await.unwrap(), Ok(true));
        assert_eq!(run(&db, 1, |n, _| *n).await, (1, Ok(1)));
    }

    /// A catalog that doesn't answer holds up no script, but the first one for a second. What was known stays.
    #[tokio::test]
    async fn nobody_waits_for_the_catalog() {
        let (slow, asked) = (Arc::new(AtomicBool::new(false)), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let places = Arc::<Places>::default();
        let (s, a) = (slow.clone(), asked.clone());
        places.accounts(move |_| {
            a.fetch_add(1, SeqCst);
            if s.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(1_500));
                return None;
            }
            Some("somebody".into())
        });
        let db = db("asks");
        db.long.set(places.clone());
        assert_eq!(run(&db, (), |_, _| ()).await.1, Ok(()));
        let theirs = places.of("somebody");
        let long_ago = || db.long.whose.lock().as_mut().unwrap().0 = Instant::now().checked_sub(KNOWN).unwrap();
        // (Until its thread is through, whoever comes joins that line, and nobody asks.)
        while db.long.waits.lock().served {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        slow.store(true, SeqCst);
        long_ago();
        let began = Instant::now();
        assert_eq!(run(&db, (), |_, _| ()).await.1, Ok(()));
        assert!(began.elapsed() < Duration::from_millis(500), "{:?}", began.elapsed());
        tokio::time::timeout(Duration::from_secs(30), async {
            while asked.load(SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("it's asked again");
        // (And has no answer.)
        tokio::time::sleep(Duration::from_millis(1_700)).await;
        assert!(Arc::ptr_eq(&db.long.whose.lock().as_ref().unwrap().1, &theirs));
        // The first one of another database.
        let other = Database::new("asks-2", redis_engine::Config::default(), 1);
        other.long.set(places);
        let began = Instant::now();
        assert_eq!(run(&other, (), |_, _| ()).await.1, Ok(()));
        assert!(began.elapsed() < Duration::from_millis(1_400), "{:?}", began.elapsed());
    }

    /// One that panics is its connection's end, and the next one runs.
    #[tokio::test]
    async fn the_line_goes_on_after_a_panic() {
        let db = db("panics");
        let bad = tokio::spawn({
            let db = db.clone();
            async move { run(&db, (), |_, _| -> i32 { panic!("on purpose") }).await.1 }
        });
        assert!(bad.await.is_err());
        for _ in 0..3 {
            let next = tokio::time::timeout(Duration::from_secs(5), run(&db, 1, |n, _| *n + 1)).await.expect("it runs");
            assert_eq!(next, (1, Ok(2)));
        }
    }
}
