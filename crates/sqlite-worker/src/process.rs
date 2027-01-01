//! The worker processes of a node.

use budget::cores::Cores;
use budget::{Budget, Full, Hold, Share, Who};
use crate::control::{self, Order};
use crate::db::Error;
use crate::wire::{FRAME, MAX_ROW};
use crate::turns::{AtWork, Seats};
use crate::worker::READY;
use crate::{FIRST, Limits, MARK};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// What to start as a worker: a program whose `main` begins with `if is_worker() { worker_main() }`.
#[derive(Clone, Debug)]
pub struct Program {
    pub path: PathBuf,
    pub args: Vec<OsString>,
}

impl Program {
    /// This program.
    pub fn this() -> io::Result<Self> {
        // (Its path may have another build by now. This is the one that runs, also once it's deleted.)
        let path = if cfg!(target_os = "linux") { "/proc/self/exe".into() } else { std::env::current_exe()? };
        Ok(Program { path, args: vec![] })
    }

    /// This test binary: see [`crate::test_worker`].
    #[doc(hidden)]
    pub fn test() -> Self {
        Program { args: ["--exact", "sqlite_worker_process", "--nocapture", "--test-threads=1"].map(OsString::from).to_vec(), ..Self::this().expect("the test's path") }
    }
}

#[derive(Clone)]
pub struct Config {
    pub program: Program,
    pub limits: Limits,
    /// Workers at a time: the databases that can be in use. (One database has a second for the moment in which its first, which
    /// was given up, goes.) Fewer if the system doesn't allow this process so many tasks: see [`Pool::new`].
    pub workers: Share,
    /// Bytes that all workers hold at a time: [`FIRST`] each, and what they asked for.
    pub held: Share,
    /// What is free of the node: no more than that is given away of these bytes, and of what clients send, whatever the bounds are. (Answers and
    /// what moves don't ask: that is five eighths of `memory`.)
    pub free: Option<Arc<budget::free::Free>>,
    /// Bytes that rolld holds at a time for these databases and their clients, all together: see [`Room`].
    pub memory: Share,
    /// How long a request waits for a connection or a worker.
    pub wait: Duration,
    /// How long a client waits for object storage to acknowledge what it's told.
    pub settle: Duration,
    /// The process that workers are forked from stays this long after the last start, so that the next one is quick.
    pub warm: Duration,
    /// Who computes when many want to: the node's, for everything on it that takes turns.
    pub cores: Arc<Cores>,
}

impl Config {
    pub fn new(program: Program) -> Self {
        const MB: usize = 1 << 20;
        Config {
            program,
            limits: Limits::default(),
            workers: Share { node: 512, owner: 64, database: 4 },
            held: Share { node: 2048 * MB, owner: 1024 * MB, database: 272 * MB },
            free: None,
            memory: Share { node: 1024 * MB, owner: 512 * MB, database: 256 * MB },
            wait: Duration::from_secs(5),
            settle: Duration::from_secs(30),
            warm: Duration::from_secs(10),
            cores: Cores::of_machine(),
        }
    }
}

/// The parts of [`Config::memory`]. Each kind of bytes has its own, so that what waits for one never waits for itself: a request
/// holds what its client sent, then room for a small answer, then for a larger one, then what moves.
#[derive(Clone, Copy, Debug)]
struct Room {
    /// What clients sent: bodies, their values, messages that wait, SQL that's stored.
    sent: Share,
    /// Answers, until the client has them. An answer has room before it's made: as much as the first of these says before its
    /// statement starts, and as much as the next says before it grows beyond that. The last is as large as an answer can be.
    /// An owner has one of each of the two largest at a time: two clients that read slowly aren't all that a node has room for.
    answers: [(usize, Share); 4],
    /// Bytes on their way between rolld and workers: pages, and copies of SQL.
    moving: Share,
}

impl Room {
    fn of(all: Share) -> Self {
        const KB: usize = 1 << 10;
        const MB: usize = 1 << 20;
        let eighth = all.node / 8;
        // (Never more than `all` lets an owner or a database have, and an owner never less than a database.)
        let share = |node: usize, owner: usize, database: usize| {
            let database = database.min(all.database).min(node);
            Share { node, owner: owner.max(database).min(all.owner).min(node), database }
        };
        // A quarter for large answers: three places for those up to 12 MB, which don't wait for the largest, and the rest for these. (One on a
        // node of 4 GB, which has 316 MB here: a BLOB of the largest size fits.)
        let quarter = all.node / 4;
        let largest = (MAX_ROW + FRAME).min(quarter / 2);
        let large = (12 * MB).min(largest / 2);
        let middle = (4 * MB).min(large / 2);
        let places = |of: usize, size: usize| Share { node: of / size * size, owner: size, database: size };
        let the_largest = places(quarter.saturating_sub(3 * large).max(largest), largest);
        let answers = [
            (128 * KB, share(eighth, eighth / 4, eighth / 4)),
            (middle, share(eighth, eighth / 4, middle.max(eighth / 8))),
            (large, places(quarter - the_largest.node, large)),
            (largest, the_largest),
        ];
        let moving = share(eighth, eighth / 4, 16 * MB);
        let sent = all.node.saturating_sub(moving.node + answers.iter().map(|(_, share)| share.node).sum::<usize>()).max(eighth);
        // (The largest request, with what is made of it, fits a database.)
        Room { sent: share(sent, sent / 4, 64 * MB), answers, moving }
    }

    /// How many answers may wait for a place of this kind at a time. They keep what they have in the one before it meanwhile, and so
    /// do those that have their place here already, until they're read. At most half of what those leave is for who waits: the rest
    /// is for answers that are no larger than that, which never wait for large ones.
    fn waiting(&self, n: usize) -> usize {
        let Some(before) = n.checked_sub(1).map(|n| self.answers[n]) else { return 1 };
        let (size, share) = self.answers[n];
        let have = share.node / (size - before.0);
        ((before.1.node / before.0).saturating_sub(have) / 2).max(1)
    }
}

/// Room for answers up to a size.
pub(crate) struct Lane {
    pub size: usize,
    pub room: Arc<Budget>,
    /// Answers that have outgrown the lane before this and wait for a place here: see [`Room::waiting`].
    pub waiting: Arc<Budget>,
}

/// The node's workers. Holds nothing while no database is in use.
pub struct Pool {
    pub(crate) cfg: Config,
    workers: Arc<Budget>,
    held: Arc<Budget>,
    pub(crate) tight: Arc<Tight>,
    memory: Arc<Budget>,
    pub(crate) answers: [Lane; 4],
    pub(crate) moving: Arc<Budget>,
    running: Arc<AtomicUsize>,
    seats: Arc<Seats>,
    nursery: tokio::sync::Mutex<Kept>,
}

#[derive(Default)]
struct Kept {
    /// The one that the workers there are came from.
    last: Weak<Nursery>,
    /// The same, for a while after the last start.
    warm: Option<Arc<Nursery>>,
    /// Until when, if a timer runs for it.
    warm_until: Option<Instant>,
    /// How many workers were started.
    started: u64,
}

/// Somebody needs memory that the node hasn't: the workers that nobody uses go at once.
#[derive(Default)]
pub(crate) struct Tight {
    pub unused: Notify,
    last: Mutex<Option<Instant>>,
    /// Workers that wait for room.
    waiting: AtomicUsize,
}

impl Tight {
    /// Whether that is so now, or was a moment ago.
    pub fn is(&self) -> bool {
        self.waiting.load(Ordering::Relaxed) > 0 || self.last.lock().is_some_and(|at| at.elapsed() < Duration::from_secs(1))
    }

    /// (Once in a second: one who asks all the time doesn't keep all others from a worker that is still there.)
    fn says(&self, full: Full) {
        let (mut last, now) = (self.last.lock(), Instant::now());
        if full == Full::Node && last.is_none_or(|at| now >= at + Duration::from_secs(1)) {
            *last = Some(now);
            self.unused.notify_waiters();
        }
    }
}

/// What a database may have whatever its owner's plan: the largest value fits, on its way in and out.
const LEAST: usize = 80 << 20;

impl Pool {
    /// Every worker has all its threads from its start ([`Limits::connections`] and a few), and they count wherever the system
    /// bounds a process's tasks: the control group it runs in, its user, the kernel. So there are never more workers than three
    /// quarters of that make, however many `cfg` would have.
    pub fn new(mut cfg: Config) -> Arc<Self> {
        let (tasks, each) = (tasks_allowed(), cfg.limits.tasks());
        let most = (tasks / 4 * 3 / each).max(1);
        if most < cfg.workers.node {
            tracing::warn!(tasks, each, workers = most, wanted = cfg.workers.node, "the system allows this process few tasks: fewer databases can be in use at a time");
            cfg.workers.node = most;
        }
        let free = cfg.free.clone();
        let beside = move |b: Arc<Budget>| free.iter().fold(b, |b, free| b.beside(free));
        let room = Room::of(cfg.memory);
        let mut lane = 0..;
        let answers = room.answers.map(|(size, share)| {
            let most = lane.next().map_or(1, |n| room.waiting(n));
            let half = (most / 2).max(1);
            Lane { size, room: Budget::of_parts(share, size), waiting: Budget::of_parts(Share { node: most, owner: half, database: half }, 1) }
        });
        cfg.limits.answer_bytes = cfg.limits.answer_bytes.min((room.answers[3].0 - FRAME) as u64);
        cfg.limits.memory_bytes = cfg.limits.memory_bytes.min(cfg.held.database as u64);
        Arc::new(Pool { workers: Budget::new(cfg.workers), held: beside(Budget::for_plans(cfg.held, LEAST)), tight: Arc::default(), memory: beside(Budget::new(room.sent)), answers, moving: Budget::new(room.moving), seats: Seats::new(cfg.cores.clone()), cfg, running: Arc::default(), nursery: Default::default() })
    }

    /// How many workers there can be at a time.
    pub fn most_workers(&self) -> usize {
        self.cfg.workers.node
    }

    /// What a worker may use here. (Less than was asked for, if this node has no room for that.)
    pub fn limits(&self) -> &Limits {
        &self.cfg.limits
    }

    /// What counts the bytes that rolld holds of what clients sent. Whoever takes some from them counts it here.
    pub fn memory(&self) -> &Arc<Budget> {
        &self.memory
    }

    /// Bytes that are counted for the workers now.
    pub fn held(&self) -> usize {
        self.held.held()
    }

    /// Processes there are: the workers and their nursery.
    pub fn running(&self) -> usize {
        self.running.load(Ordering::Relaxed)
    }

    /// `tell` hears of the working time that nobody asked about when the worker ends.
    pub(crate) async fn take(self: &Arc<Self>, who: &Who, tell: Tell, until: Instant) -> Result<Worker, Error> {
        let slot = self.workers.wait(who, 1, until).await.map_err(Error::Full)?;
        let held = match self.held.take(who, FIRST) {
            Err(full) => {
                struct Waits<'a>(&'a AtomicUsize);
                impl Drop for Waits<'_> {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::Relaxed);
                    }
                }
                self.tight.says(full);
                self.tight.waiting.fetch_add((full == Full::Node) as usize, Ordering::Relaxed);
                let _waits = (full == Full::Node).then(|| Waits(&self.tight.waiting));
                self.held.wait(who, FIRST, until).await.map_err(Error::Full)?
            }
            Ok(held) => held,
        };
        let mut kept = self.nursery.lock().await;
        kept.started += 1;
        // (It is there, unless something killed it: then its workers are gone too, and a new one starts.)
        let mut worker = match kept.last.upgrade().and_then(|n| n.fork(kept.started, &self.seats).ok()) {
            Some(w) => w,
            None => {
                let (cfg, running) = (self.cfg.clone(), self.running.clone());
                let nursery = tokio::task::spawn_blocking(move || Nursery::start(&cfg, running)).await.map_err(io::Error::other).flatten().map_err(Error::Start)?;
                let nursery = Arc::new(nursery);
                kept.last = Arc::downgrade(&nursery);
                nursery.fork(kept.started, &self.seats).map_err(Error::Start)?
            }
        };
        if !self.cfg.warm.is_zero() {
            kept.warm = Some(worker.nursery.clone());
            let mut until = Instant::now() + self.cfg.warm;
            // (One timer for all of them, which goes on while there are more.)
            if kept.warm_until.replace(until).is_none() {
                let pool = Arc::downgrade(self);
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep_until(until).await;
                        let Some(pool) = pool.upgrade() else { return };
                        let mut kept = pool.nursery.lock().await;
                        match kept.warm_until {
                            Some(later) if later > until => until = later,
                            _ => {
                                (kept.warm, kept.warm_until) = (None, None);
                                return;
                            }
                        }
                    }
                });
            }
        }
        (worker.slot, worker.tell) = (Some(slot), Some(tell));
        worker.memory = Mutex::new(Some(Memory { may: held.size(), held, said: vec![], most: self.cfg.limits.memory_bytes as usize, top: FIRST, over: None, tight: self.tight.clone() }));
        Ok(worker)
    }
}

/// How many tasks the system allows this process and those it starts, as far as it says.
fn tasks_allowed() -> usize {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut least = usize::MAX;
    #[cfg(target_os = "linux")]
    {
        let mut look = |path: &std::path::Path| {
            if let Some(n) = std::fs::read_to_string(path).ok().and_then(|n| n.trim().parse().ok()) {
                least = least.min(n);
            }
        };
        look("/proc/sys/kernel/threads-max".as_ref());
        look("/proc/sys/kernel/pid_max".as_ref());
        // (Every group above its own counts it too.)
        for line in std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default().lines() {
            let mut parts = line.splitn(3, ':').skip(1);
            let (Some(kinds), Some(group)) = (parts.next(), parts.next()) else { continue };
            let root = match kinds {
                "" => "/sys/fs/cgroup",
                kinds if kinds.split(',').any(|k| k == "pids") => "/sys/fs/cgroup/pids",
                _ => continue,
            };
            let group = std::path::Path::new(root).join(group.trim_start_matches('/'));
            group.ancestors().take_while(|at| at.starts_with(root)).for_each(|at| look(&at.join("pids.max")));
        }
        let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // (Of all that the user runs. root isn't held to it.)
        if unsafe { libc::geteuid() != 0 && libc::getrlimit(libc::RLIMIT_NPROC, &mut l) == 0 } && l.rlim_cur != libc::RLIM_INFINITY {
            least = least.min(l.rlim_cur as usize);
        }
    }
    least
}

/// The process that workers are forked from ([`crate::worker_main`]). It ends when this is dropped, and with it whatever worker is left.
struct Nursery {
    orders: UnixStream,
    pid: u32,
    /// Taken when it's dropped.
    child: Option<Child>,
    /// What it holds itself. That is counted as each worker's too.
    holds: usize,
    running: Arc<AtomicUsize>,
    processes: Mutex<Processes>,
}

/// The processes of a nursery's workers, as it says them.
#[derive(Default)]
struct Processes {
    of: HashMap<u64, u32>,
    said: Vec<u8>,
    /// Workers that ended before it said theirs.
    over: HashSet<u64>,
    /// It's gone, and its workers with it: their numbers may be anybody's.
    ended: bool,
}

/// Told of processor time, in microseconds.
pub(crate) type Tell = Arc<dyn Fn(u64) + Send + Sync>;

impl Nursery {
    fn start(cfg: &Config, running: Arc<AtomicUsize>) -> io::Result<Self> {
        let (orders, theirs) = pair(Duration::from_secs(2))?;
        let mut command = Command::new(&cfg.program.path);
        // (mimalloc, which rolld has, maps its first gigabyte at once, and the system counts it whether it's used or not. What the
        // worker's own code takes out of that would be bounded by nothing. And what it's given back it keeps for a while, unless it's told not to.)
        command.args(&cfg.program.args).env_clear().env(MARK, cfg.limits.format()).env("MIMALLOC_ARENA_EAGER_COMMIT", "0").env("MIMALLOC_PURGE_DELAY", "0").stdin(Stdio::from(OwnedFd::from(theirs))).stdout(Stdio::null()).stderr(Stdio::null());
        std::os::unix::process::CommandExt::arg0(&mut command, "roll-sqlite-workers");
        let child = command.spawn()?;
        // (It has the other end of the socket: rolld wouldn't see the nursery end.)
        drop(command);
        running.fetch_add(1, Ordering::Relaxed);
        let mut nursery = Nursery { orders, pid: child.id(), child: Some(child), holds: 0, running, processes: Mutex::default() };
        nursery.orders.set_read_timeout(Some(READY_IN))?;
        let said = line(&nursery.orders).map_err(|e| io::Error::other(format!("it wasn't ready within {} s ({e})", READY_IN.as_secs())))?;
        match said.as_str() {
            READY => {
                nursery.holds = holds(nursery.pid).unwrap_or(0);
                Ok(nursery)
            }
            "" => {
                let ended = nursery.child.as_mut().map(Child::wait).transpose()?;
                Err(io::Error::other(format!("it ended before it was ready ({})", ended.map_or_else(String::new, |s| s.to_string()))))
            }
            why => Err(io::Error::other(why)),
        }
    }

    fn fork(self: Arc<Self>, id: u64, seats: &Arc<Seats>) -> io::Result<Worker> {
        // (A worker that doesn't take an order in this time is ended.)
        let (orders, theirs) = pair(Duration::from_millis(200))?;
        control::send(&self.orders, Order::Fork { id }, Some(theirs.as_fd()))?;
        self.running.fetch_add(1, Ordering::Relaxed);
        // (So that what it says is never too much for its socket.)
        drop(self.hear());
        Ok(Worker { id, orders, nursery: self, dead: AtomicBool::new(false), slot: None, memory: Mutex::default(), worked: Mutex::default(), at_work: Mutex::default(), awaken: Arc::default(), seats: seats.clone(), tell: None })
    }

    fn hear(&self) -> parking_lot::MutexGuard<'_, Processes> {
        let mut p = self.processes.lock();
        let (more, ended) = control::processes(&self.orders, &mut p.said);
        for (id, pid, how) in more {
            if how != 0 {
                say_how(how);
            } else if !p.over.remove(&id) {
                p.of.insert(id, pid);
            }
        }
        p.ended |= ended;
        p
    }
}

/// A worker ended by itself: a signal is a crash of it (SIGABRT: Rust had no memory), or the kernel's doing when the node has none (SIGKILL).
fn say_how(how: i32) {
    let (signal, exit) = (libc::WIFSIGNALED(how).then(|| libc::WTERMSIG(how)), libc::WIFEXITED(how).then(|| libc::WEXITSTATUS(how)));
    tracing::error!(signal, exit, "a worker of SQLite's ended by itself: its database's connections were lost");
}

/// How long a nursery may take until it has tried out a worker.
const READY_IN: Duration = Duration::from_secs(20);

/// A line that the nursery or a worker says, or nothing if it ends.
fn line(mut from: &UnixStream) -> io::Result<String> {
    let (mut line, mut byte) = (vec![], [0]);
    while line.len() < 500 && from.read(&mut byte)? == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

/// Two ends of a socket; what's sent from the first waits for room for so long.
fn pair(wait: Duration) -> io::Result<(UnixStream, UnixStream)> {
    let (ours, theirs) = UnixStream::pair()?;
    ours.set_write_timeout(Some(wait))?;
    Ok((ours, theirs))
}

impl Drop for Nursery {
    fn drop(&mut self) {
        let (Some(mut child), running) = (self.child.take(), self.running.clone()) else { return };
        // (It ends its last workers, says how they ended, and is gone in a moment. Nothing here waits for that.)
        let _ = self.orders.shutdown(std::net::Shutdown::Write);
        let (orders, mut said) = (self.orders.try_clone(), std::mem::take(&mut self.processes.lock().said));
        let reap = std::thread::Builder::new().name("sqlite-reap".into()).spawn(move || {
            if let Ok(mut orders) = orders {
                let _ = orders.set_read_timeout(Some(Duration::from_secs(1)));
                let _ = orders.read_to_end(&mut said);
                control::said(&said).iter().filter(|(.., how)| *how != 0).for_each(|(.., how)| say_how(*how));
            }
            let _ = child.kill();
            let _ = child.wait();
            running.fetch_sub(1, Ordering::Relaxed);
        });
        drop(reap);
    }
}

/// One database's process. Dropping it kills it.
pub(crate) struct Worker {
    id: u64,
    orders: UnixStream,
    nursery: Arc<Nursery>,
    dead: AtomicBool,
    slot: Option<Hold>,
    memory: Mutex<Option<Memory>>,
    worked: Mutex<Worked>,
    tell: Option<Tell>,
    /// Its statements, which [`crate::turns`] looks after, and what wakes that when one begins.
    pub at_work: Mutex<AtWork>,
    pub awaken: Arc<tokio::sync::Notify>,
    pub seats: Arc<Seats>,
}

/// What is counted of a worker's memory, which is all that it may hold.
struct Memory {
    held: Hold,
    /// What it may hold. Less than `held` for as long as what it gave back hasn't left its process: that stays counted.
    may: usize,
    /// The beginning of what it says next.
    said: Vec<u8>,
    most: usize,
    /// The most it ever might hold, and since when it really holds far more than that.
    top: usize,
    over: Option<Instant>,
    tight: Arc<Tight>,
}

/// What a worker may really hold beyond one and a half times the most that it was given: an allocator keeps some, and has holes.
const BESIDE: usize = 64 << 20;

#[derive(Default)]
struct Worked {
    /// Its process, and how much of its processor time is counted, in microseconds, once somebody looked. The process's number is its
    /// own while this is held and the worker isn't `dead`.
    clock: Option<(u32, u64)>,
    /// The process itself, whatever becomes of its number: signals go there. (Without it, it never stands still.)
    handle: Option<OwnedFd>,
    /// What was counted of it altogether.
    had: u64,
    /// For how long it was made to stand still, and since when it does.
    stood: Duration,
    still: Option<Instant>,
}

impl Worker {
    /// Its processor time since the last look, in microseconds, of all that runs in it: the kernel's word, not its own. (Also of one
    /// that crashed: it's reaped only when it's told to end.) Its start isn't in it: that belongs to the wake. Several statements that
    /// run at once are one count: whoever looks has what is new for all of them.
    ///
    /// What isn't known yet is in the next look: which process it is, or what its start took. Whoever ends it looks last
    /// ([`Worker::kill`]). Where the kernel doesn't say, it's `passed`, the time since whoever asks began: too much rather than nothing.
    pub fn worked(&self, passed: Duration) -> u64 {
        self.look().unwrap_or_else(|| {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!("this system doesn't say how much processor time SQLite's processes had: working time (work_ms) counts the time that statements took instead, their waiting too, and no database makes room for others"));
            passed.as_micros() as u64
        })
    }

    /// The same, or nothing where the kernel doesn't say.
    pub fn look(&self) -> Option<u64> {
        let mut w = self.worked.lock();
        if self.dead() { Some(0) } else { self.count(&mut w) }
    }

    fn count(&self, w: &mut Worked) -> Option<u64> {
        if w.clock.is_none() {
            let Some(pid) = self.nursery.hear().of.get(&self.id).copied() else { return Some(0) };
            let Some(start) = control::start(&self.orders) else { return Some(0) };
            (w.clock, w.handle) = (Some((pid, start)), handle(pid));
        }
        let (pid, before) = w.clock.as_mut()?;
        let now = processor_us(*pid);
        // (Its socket ends before its workers do, so as long as it's there the number was the worker's.)
        if self.nursery.hear().ended {
            w.handle = None;
            return Some(0);
        }
        let new = more(before, now?);
        w.had += new;
        Some(new)
    }

    /// Answer what it asked for, and see what it really holds: one that has far more than it may have isn't SQLite any more.
    pub fn hold(&self) {
        // (Before it is known which process it is, nothing it says is read.)
        let Some((pid, _)) = self.worked.lock().clock else { return };
        let mut m = self.memory.lock();
        let Some(Memory { held, may, said, most, top, over, tight }) = &mut *m else { return };
        if let Some((number, wants)) = control::wanted(&self.orders, said) {
            let (has, wants) = (held.size(), usize::try_from(wants).unwrap_or(usize::MAX));
            let most = held.of_database().0.min(*most);
            if wants <= *may {
                *may = wants.max(FIRST);
            } else if wants <= has {
                *may = has;
            } else if wants <= most {
                // (Twice as much, or half of that step, and so on: it doesn't ask for every little, also of the last that there is.)
                let (needs, plenty) = (wants - has, (2 * has).max(wants).min(most) - has);
                let step = std::iter::successors(Some(plenty), |n| Some(n / 2)).take_while(|n| *n > needs).find(|n| held.fits(*n));
                if !step.is_some_and(|n| held.grow(n).is_ok())
                    && let Err(full) = held.grow(needs)
                {
                    tight.says(full);
                }
                *may = held.size();
            }
            let _ = self.order(if wants > most.max(has) { Order::Never { number, most: most as u64 } } else { Order::May { number, bytes: *may as u64 } }, None);
        }
        let really = if self.dead() { None } else { holds(pid) }.map_or(0, |n| n.saturating_sub(self.nursery.holds));
        // (An allocator keeps some of what it's given back, and gives it to the system when it likes: that counts too, as far as there is room.)
        held.shrink_to(really.max(*may).min(held.size()));
        let more = really.min(held.of_database().0).saturating_sub(held.size());
        if more > 0 {
            let _ = held.grow(more);
        }
        *top = (*top).max(*may);
        // (By what it was given itself, not by what there was room to count: nobody is ended because others hold much.)
        let most = *top / 2 * 3 + BESIDE;
        let since = if really > most { Some(*over.get_or_insert_with(Instant::now)) } else { None };
        *over = since;
        drop(m);
        if since.is_some_and(|at| at.elapsed() >= Duration::from_millis(200) || really > most + 3 * BESIDE) && !self.nursery.hear().ended {
            tracing::error!(really_mb = really >> 20, most_mb = most >> 20, "a worker of SQLite's holds far more memory than it may, and is ended");
            self.kill();
        }
    }

    /// Whoever pays for it hears of so much working time.
    pub fn tell(&self, work_us: u64) {
        if work_us > 0 && let Some(tell) = &self.tell {
            tell(work_us);
        }
    }

    /// All that was counted of it so far, in microseconds.
    pub fn had(&self) -> u64 {
        self.worked.lock().had
    }

    /// Whether it's known which process it is, or never will be. Until then [`Self::stand`] can't stop it.
    pub fn known(&self) -> bool {
        self.worked.lock().clock.is_some() || self.nursery.hear().ended
    }

    /// Whether it stands still from now on: nothing of it computes then, and what it's sent waits.
    pub fn stand(&self, still: bool) {
        let mut w = self.worked.lock();
        if self.dead() || still == w.still.is_some() {
            return;
        }
        if w.handle.as_ref().is_some_and(|h| signal(h, still)) {
            let since = std::mem::replace(&mut w.still, still.then(Instant::now));
            w.stood += since.map_or(Duration::ZERO, |s| s.elapsed());
        }
    }

    /// How long it has stood still so far.
    pub fn stood(&self) -> Duration {
        let w = self.worked.lock();
        w.stood + w.still.map_or(Duration::ZERO, |s| s.elapsed())
    }

    /// It computes on these cores only, all its threads. (Best effort: where the system doesn't let it, the kernel shares them.)
    pub fn bind(&self, cores: &[usize]) {
        let w = self.worked.lock();
        if !self.dead()
            && let Some((pid, _)) = w.clock
            && !self.nursery.hear().ended
        {
            bind(pid, cores);
        }
    }

    pub fn order(&self, order: Order, socket: Option<BorrowedFd<'_>>) -> io::Result<()> {
        control::send(&self.orders, order, socket).inspect_err(|_| self.kill())
    }

    /// A new connection's socket.
    pub fn connect(&self, id: u64) -> io::Result<tokio::net::UnixStream> {
        let (ours, theirs) = UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        self.order(Order::Connect { id }, Some(theirs.as_fd()))?;
        tokio::net::UnixStream::from_std(ours)
    }

    /// End it, now. Nothing it says counts any more. What it worked since the last look does, for whoever its database's meter tells.
    pub fn kill(&self) {
        let mut w = self.worked.lock();
        if self.dead() {
            return;
        }
        let rest = self.count(&mut w).unwrap_or(0);
        self.dead.store(true, Ordering::Relaxed);
        let since = w.still.take();
        w.stood += since.map_or(Duration::ZERO, |s| s.elapsed());
        let began = w.clock.is_some();
        drop(w);
        self.tell(rest);
        self.awaken.notify_one();
        let mut p = self.nursery.hear();
        if p.of.remove(&self.id).is_none() && !p.ended {
            p.over.insert(self.id);
        }
        drop(p);
        // (Why it couldn't begin. What one says that has begun is a tenant's word, and nobody's to read.)
        if !began
            && self.orders.set_nonblocking(true).is_ok()
            && let Ok(why) = line(&self.orders)
            && !why.is_empty()
            && !why.starts_with('\0')
        {
            tracing::error!(why, "a worker of SQLite's ended before it began");
        }
        if control::send(&self.nursery.orders, Order::End { id: self.id }, None).is_err() {
            // The nursery is gone, or as good as: its workers go with it, this one for certain. (It isn't reaped before it's dropped,
            // so the number is still its own.)
            unsafe { libc::kill(self.nursery.pid as libc::pid_t, libc::SIGKILL) };
        }
    }

    pub fn dead(&self) -> bool {
        self.dead.load(Ordering::Relaxed)
    }
}

/// What is new since `before`, which it is then.
fn more(before: &mut u64, now: u64) -> u64 {
    let more = now.saturating_sub(*before);
    *before += more;
    more
}

/// The processor time that process `pid` has had, in microseconds.
#[cfg(target_os = "linux")]
fn processor_us(pid: u32) -> Option<u64> {
    let (mut clock, mut t) = (0, libc::timespec { tv_sec: 0, tv_nsec: 0 });
    let read = unsafe { libc::clock_getcpuclockid(pid as libc::pid_t, &mut clock) == 0 && libc::clock_gettime(clock, &mut t) == 0 };
    read.then_some(t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1_000)
}

/// What the process `pid` holds of memory that isn't a file's, in bytes. (Every program has some of its own file: a system that says it has
/// none doesn't tell the two apart, as gVisor.)
#[cfg(target_os = "linux")]
fn holds(pid: u32) -> Option<usize> {
    let said = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let mut pages = said.split(' ').skip(1).map(|n| n.parse::<usize>().ok());
    let (all, files) = (pages.next()??, pages.next()??);
    (files > 0).then(|| all.saturating_sub(files) * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize)
}

/// Development only.
#[cfg(not(target_os = "linux"))]
fn holds(_: u32) -> Option<usize> {
    None
}

/// Development only.
#[cfg(not(target_os = "linux"))]
fn processor_us(_: u32) -> Option<u64> {
    None
}

/// The cores this process may use.
#[cfg(target_os = "linux")]
pub(crate) fn allowed() -> Vec<usize> {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    let read = unsafe { libc::sched_getaffinity(0, size_of_val(&set), &mut set) } == 0;
    (0..libc::CPU_SETSIZE as usize).filter(|core| read && unsafe { libc::CPU_ISSET(*core, &set) }).collect()
}

/// What names the process `pid` for as long as this is kept, and nobody else once it's gone.
#[cfg(target_os = "linux")]
fn handle(pid: u32) -> Option<OwnedFd> {
    static SAID: std::sync::Once = std::sync::Once::new();
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd >= 0 {
        return Some(unsafe { OwnedFd::from_raw_fd(fd as i32) });
    }
    let error = io::Error::last_os_error();
    // (One that has ended meanwhile has none, and that says nothing of the system.)
    if error.raw_os_error() != Some(libc::ESRCH) {
        SAID.call_once(|| tracing::warn!(%error, "this system gives no handle of a process (pidfd): SQLite's processes are never stopped, and an owner's databases can take the processor time of the others'"));
    }
    None
}

/// Stop a process, or let it go on. Whether it's there.
#[cfg(target_os = "linux")]
fn signal(process: &OwnedFd, still: bool) -> bool {
    let signal = if still { libc::SIGSTOP } else { libc::SIGCONT };
    unsafe { libc::syscall(libc::SYS_pidfd_send_signal, process.as_raw_fd(), signal, std::ptr::null::<libc::siginfo_t>(), 0) == 0 }
}

/// Development only.
#[cfg(not(target_os = "linux"))]
fn handle(_: u32) -> Option<OwnedFd> {
    None
}

#[cfg(not(target_os = "linux"))]
fn signal(_: &OwnedFd, _: bool) -> bool {
    false
}

/// Every thread of the process `pid`. (It has all it will ever have.)
#[cfg(target_os = "linux")]
fn bind(pid: u32, cores: &[usize]) {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    cores.iter().for_each(|core| unsafe { libc::CPU_SET(*core, &mut set) });
    for thread in std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
        if let Some(thread) = thread.file_name().to_str().and_then(|t| t.parse().ok()) {
            unsafe { libc::sched_setaffinity(thread, size_of_val(&set), &set) };
        }
    }
}

/// Development only.
#[cfg(not(target_os = "linux"))]
pub(crate) fn allowed() -> Vec<usize> {
    vec![]
}

#[cfg(not(target_os = "linux"))]
fn bind(_: u32, _: &[usize]) {}

impl Drop for Worker {
    fn drop(&mut self) {
        self.kill();
        self.nursery.running.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: usize = 1 << 20;

    /// What rolld gives nodes of 3 (which is less than they need), 4, 8 and 16 GB.
    fn nodes() -> impl Iterator<Item = (usize, Room)> {
        [256, 316, 666, 1024].into_iter().map(|node| {
            let database = (node / 4).max(128);
            (node, Room::of(Share { node: node * MB, owner: (node / 2).max(database) * MB, database: database * MB }))
        })
    }

    /// On a busy machine a worker can have answered its first statement before its nursery, which the test is here, says which process
    /// it is. It stands still all the same as soon as that is known, and goes on with the next statement.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_worker_whose_process_is_known_late_stands_still_too() {
        use crate::turns::Working;
        use std::io::Write;
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let pid = child.id();
        let still = || std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap().contains(") T ");
        let becomes = async |then: bool| {
            let began = Instant::now();
            while still() != then {
                assert!(began.elapsed() < Duration::from_secs(10), "standing still: {}", still());
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let ((orders, mut says), (to_worker, mut worker_says)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        let nursery = Arc::new(Nursery { orders, pid, child: None, holds: 0, running: Arc::default(), processes: Mutex::default() });
        let worker = Arc::new(Worker {
            id: 1, orders: to_worker, nursery, dead: AtomicBool::new(false), slot: None, memory: Mutex::default(), worked: Mutex::default(), at_work: Mutex::default(),
            awaken: Arc::default(), seats: Seats::new(Cores::new(1)), tell: None,
        });
        let statement = |request| Working::new(&worker, 1, request, Instant::now() + Duration::from_secs(60), Duration::ZERO, || Box::new(|| None));
        worker_says.write_all(&control::began(0)).unwrap();
        drop(statement(1));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!still());
        says.write_all(&control::forked(1, pid)).unwrap();
        becomes(true).await;
        let next = statement(2);
        becomes(false).await;
        drop(next);
        becomes(true).await;
        worker.kill();
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn working_time_is_what_is_new() {
        let mut before = 1_000;
        assert_eq!([5_000, 5_000, 5_600].map(|now| more(&mut before, now)), [4_000, 0, 600]);
    }

    #[test]
    fn the_parts_are_the_whole() {
        for (node, r) in nodes() {
            println!("{node} MB: {r:?}");
            let parts: Vec<Share> = [r.sent, r.moving].into_iter().chain(r.answers.map(|(_, share)| share)).collect();
            assert!(parts.iter().map(|s| s.node).sum::<usize>() <= node * MB);
            assert!(parts.iter().all(|s| s.database <= s.owner && s.owner <= s.node));
            // The largest request there is, pages of the largest transaction's piece, and an answer of each size.
            assert!(r.sent.database >= 56 * MB && r.moving.database >= 15 * MB && r.answers.iter().all(|(size, s)| s.database >= *size));
        }
    }

    /// Owners who take all that they get, one after the other, leave room for many others: on every node, of each kind of bytes.
    #[test]
    fn a_few_owners_never_fill_a_node() {
        // How many it takes until one that needs so much gets nothing. (Each has as many databases as it takes.)
        let fill = |b: &Arc<Budget>, held: &mut Vec<Hold>, needs: usize| {
            let mut owners = 0;
            while b.take(&Who::new("new", "new"), needs).is_ok() {
                let (me, mut size) = (format!("{needs}, {owners}"), needs.max(64 * MB / needs * needs));
                while size >= needs {
                    match b.take(&Who::new(&me, &format!("{me}, {}", held.len())), size) {
                        Ok(h) => held.push(h),
                        Err(_) => size = size / 2 / needs * needs,
                    }
                }
                owners += 1;
            }
            owners
        };
        for (node, r) in nodes().skip(1) {
            let sent = Budget::new(r.sent);
            let mut held = vec![];
            let requests = [16 * MB, MB, 64 << 10].map(|needs| fill(&sent, &mut held, needs));
            let answers = r.answers.map(|(size, share)| fill(&Budget::of_parts(share, size), &mut vec![], size));
            let waiting = [1, 2, 3].map(|n| r.waiting(n));
            println!("{node} MB: {waiting:?} may wait for larger room; owners until one more is refused: requests of 16 MB, then 1 MB, then 64 KB: {requests:?}; answers up to {} KB, {} MB, {} MB, {} MB: {answers:?}", r.answers[0].0 >> 10, r.answers[1].0 >> 20, r.answers[2].0 >> 20, r.answers[3].0 >> 20);
            assert!(requests[0] >= 1 && requests[1] >= 5 && requests[2] >= 100, "{node} MB: {requests:?}");
            assert!(answers[0] >= 50 && answers[1] >= 5 && answers[2] >= 3 && answers[3] >= 1, "{node} MB: {answers:?}");
        }
    }
}
