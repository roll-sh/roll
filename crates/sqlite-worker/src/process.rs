//! The worker processes of a node.

use crate::budget::{Budget, Hold, Share, Who};
use crate::control::{self, Order};
use crate::db::Error;
use crate::{Limits, MARK};
use std::ffi::OsString;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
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

#[derive(Clone, Debug)]
pub struct Config {
    pub program: Program,
    pub limits: Limits,
    /// Workers at a time: the databases that can be in use. (One database has a second for the moment in which its first, which
    /// was given up, goes.)
    pub workers: Share,
    /// Bytes that rolld holds at a time of what clients sent and what they're to be told: bodies, values, rows, answers.
    pub memory: Share,
    /// How long a request waits for a connection or a worker.
    pub wait: Duration,
    /// How long a client waits for object storage to acknowledge what it's told.
    pub settle: Duration,
    /// The process that workers are forked from stays this long after the last start, so that the next one is quick.
    pub warm: Duration,
}

impl Config {
    pub fn new(program: Program) -> Self {
        Config { program, limits: Limits::default(), workers: Share { node: 512, owner: 128, database: 4 }, memory: Share { node: 1 << 30, owner: 512 << 20, database: 256 << 20 }, wait: Duration::from_secs(5), settle: Duration::from_secs(30), warm: Duration::from_secs(10) }
    }
}

/// The node's workers. Holds nothing while no database is in use.
pub struct Pool {
    pub(crate) cfg: Config,
    workers: Arc<Budget>,
    memory: Arc<Budget>,
    running: Arc<AtomicUsize>,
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

impl Pool {
    pub fn new(cfg: Config) -> Arc<Self> {
        Arc::new(Pool { workers: Budget::new(cfg.workers), memory: Budget::new(cfg.memory), cfg, running: Arc::default(), nursery: Default::default() })
    }

    /// What counts the bytes that rolld holds for clients. Whoever takes some from them counts it here.
    pub fn memory(&self) -> &Arc<Budget> {
        &self.memory
    }

    /// Processes there are: the workers and their nursery.
    pub fn running(&self) -> usize {
        self.running.load(Ordering::Relaxed)
    }

    pub(crate) async fn take(self: &Arc<Self>, who: &Who) -> Result<Worker, Error> {
        let slot = self.workers.wait(who, 1, Instant::now() + self.cfg.wait).await.map_err(Error::Full)?;
        let mut kept = self.nursery.lock().await;
        kept.started += 1;
        // (It is there, unless something killed it: then its workers are gone too, and a new one starts.)
        let mut worker = match kept.last.upgrade().and_then(|n| n.fork(kept.started).ok()) {
            Some(w) => w,
            None => {
                let (cfg, running) = (self.cfg.clone(), self.running.clone());
                let nursery = tokio::task::spawn_blocking(move || Nursery::start(&cfg, running)).await.map_err(io::Error::other).flatten().map_err(Error::Start)?;
                let nursery = Arc::new(nursery);
                kept.last = Arc::downgrade(&nursery);
                nursery.fork(kept.started).map_err(Error::Start)?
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
        worker.slot = Some(slot);
        Ok(worker)
    }
}

/// The process that workers are forked from ([`crate::worker_main`]). It ends when this is dropped, and with it whatever worker is left.
struct Nursery {
    orders: UnixStream,
    pid: u32,
    /// Taken when it's dropped.
    child: Option<Child>,
    running: Arc<AtomicUsize>,
}

impl Nursery {
    fn start(cfg: &Config, running: Arc<AtomicUsize>) -> io::Result<Self> {
        let (orders, theirs) = pair(Duration::from_secs(2))?;
        let mut command = Command::new(&cfg.program.path);
        command.args(&cfg.program.args).env_clear().env(MARK, cfg.limits.format()).stdin(Stdio::from(OwnedFd::from(theirs))).stdout(Stdio::null()).stderr(Stdio::null());
        std::os::unix::process::CommandExt::arg0(&mut command, "roll-sqlite-workers");
        let child = command.spawn()?;
        running.fetch_add(1, Ordering::Relaxed);
        Ok(Nursery { orders, pid: child.id(), child: Some(child), running })
    }

    fn fork(self: Arc<Self>, id: u64) -> io::Result<Worker> {
        // (A worker that doesn't take an order in this time is ended.)
        let (orders, theirs) = pair(Duration::from_millis(200))?;
        control::send(&self.orders, Order::Fork { id }, Some(theirs.as_fd()))?;
        self.running.fetch_add(1, Ordering::Relaxed);
        Ok(Worker { id, orders, nursery: self, dead: AtomicBool::new(false), slot: None })
    }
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
        let _ = child.kill();
        // (It's gone in a moment. Nothing here waits for that.)
        let reap = std::thread::Builder::new().name("sqlite-reap".into()).spawn(move || {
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
}

impl Worker {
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

    /// End it, now. Nothing it says counts any more.
    pub fn kill(&self) {
        if !self.dead.swap(true, Ordering::Relaxed) && control::send(&self.nursery.orders, Order::End { id: self.id }, None).is_err() {
            // The nursery is gone, or as good as: its workers go with it, this one for certain. (It isn't reaped before it's dropped,
            // so the number is still its own.)
            unsafe { libc::kill(self.nursery.pid as libc::pid_t, libc::SIGKILL) };
        }
    }

    pub fn dead(&self) -> bool {
        self.dead.load(Ordering::Relaxed)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.kill();
        self.nursery.running.fetch_sub(1, Ordering::Relaxed);
    }
}
