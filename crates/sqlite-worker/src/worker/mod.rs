//! The processes that rolld starts: the nursery, and the workers it forks, each one database's SQLite, confined.

mod confine;
mod memory;
mod sql;
mod sys;
mod turns;
mod vfs;

use crate::Limits;
use crate::control::{self, Order};
use crate::wire::{self, FromWorker, SqlError, State, ToWorker};
use libsqlite3_sys as ffi;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};

/// Runs code of a test in the worker, as a tenant would who found a bug in SQLite.
pub type Probe = fn(&str) -> String;
static PROBE: std::sync::OnceLock<Probe> = std::sync::OnceLock::new();

/// What a connection runs, for the thread that takes rolld's orders to stop.
pub struct Running {
    /// The number of its request, as rolld counts them too, and SQLite's side of it while it's open.
    now: Mutex<(u64, *mut ffi::sqlite3)>,
    stopped: AtomicBool,
    /// A request that is to stop, and isn't here yet: it comes on another socket than the order to.
    early: AtomicU64,
}
// SQLite lets another thread interrupt a connection that's open: the pointer is only used under the lock, and taken out of it first.
unsafe impl Send for Running {}
unsafe impl Sync for Running {}

impl Running {
    fn new() -> Arc<Self> {
        Arc::new(Running { now: Mutex::new((0, std::ptr::null_mut())), stopped: AtomicBool::new(false), early: AtomicU64::new(0) })
    }

    /// The next request begins.
    fn next(&self) {
        let mut now = self.now.lock();
        now.0 += 1;
        self.stopped.store(self.early.load(Ordering::Relaxed) == now.0, Ordering::Relaxed);
    }

    pub fn open(&self, db: *mut ffi::sqlite3) {
        self.now.lock().1 = db;
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    fn stop(&self, request: u64) {
        let now = self.now.lock();
        if request > now.0 {
            self.early.store(request, Ordering::Relaxed);
        }
        if now.0 == request {
            self.stopped.store(true, Ordering::Relaxed);
            if !now.1.is_null() {
                // (Some of what SQLite does in one step looks for this alone: count(*).)
                unsafe { sys::interrupt(now.1) };
            }
        }
    }
}

/// Whether rolld started this process for its workers: then `main` calls [`worker_main`] before anything else, while it has one
/// thread only.
pub fn is_worker() -> bool {
    std::env::var_os(crate::MARK).is_some()
}

/// The nursery: it forks a worker for each database that rolld names, and ends them. It never runs a tenant's SQL. Its workers
/// share its memory until they write to it, above all what loading a program as large as rolld takes (some 35 MB each otherwise).
///
/// rolld's end of its socket (standard input) is its life line, and it is its workers'. The first thing it says there is
/// [`READY`], or why it can't be.
pub fn worker_main() -> ! {
    let orders = unsafe { UnixStream::from(OwnedFd::from_raw_fd(0)) };
    let me = std::process::id();
    let limits = match begin(&orders, me) {
        Ok(limits) => limits,
        Err(why) => {
            say(&orders, &why);
            std::process::exit(1)
        }
    };
    say(&orders, READY);
    let mut workers: HashMap<u64, libc::pid_t> = HashMap::new();
    while let Ok(order) = control::receive(&orders) {
        match order {
            (Order::Fork { id }, Some(socket)) => match unsafe { libc::fork() } {
                0 => {
                    // (A worker must not reach the nursery.)
                    drop(orders);
                    work(socket.into(), limits, me)
                }
                // (One that couldn't be made: its socket closes here, which tells rolld.)
                -1 => {}
                pid => {
                    workers.insert(id, pid);
                    // (Said here and not by the worker, which a tenant's code can be in: rolld reads that process's clock.)
                    if std::io::Write::write_all(&mut &orders, &control::forked(id, pid as u32)).is_err() {
                        break;
                    }
                }
            },
            (Order::End { id }, _) => {
                if let Some(pid) = workers.remove(&id) {
                    // (Not reaped before, so the number is still its own.)
                    let mut how = 0;
                    if unsafe { libc::waitpid(pid, &mut how, libc::WNOHANG) } != pid {
                        unsafe {
                            libc::kill(pid, libc::SIGKILL);
                            libc::waitpid(pid, std::ptr::null_mut(), 0);
                        }
                    // (0: rolld had let go of it.)
                    } else if how != 0 && std::io::Write::write_all(&mut &orders, &control::fell(id, how)).is_err() {
                        break;
                    }
                }
            }
            _ => break,
        }
    }
    std::process::exit(0)
}

/// What the nursery says once it has seen that it can have workers.
pub const READY: &str = "ready";

/// A line for rolld.
fn say(to: &UnixStream, line: &str) {
    let _ = std::io::Write::write_all(&mut &*to, format!("{}\n", line.replace('\n', " ")).as_bytes());
}

fn begin(orders: &UnixStream, me: u32) -> Result<Limits, String> {
    let limits = std::env::var(crate::MARK).ok().and_then(|v| Limits::parse(&v)).ok_or("its limits can't be read")?;
    confine::begin(&limits)?;
    // `datetime(…, 'localtime')` is UTC, and needs no file to know it.
    unsafe {
        std::env::set_var("TZ", "UTC0");
        sys::tzset();
    }
    if !vfs::register() {
        return Err("SQLite's files can't be set up".into());
    }
    unsafe {
        sys::soft_heap_limit64((limits.heap_bytes / 4 * 3) as i64);
        sys::hard_heap_limit64(limits.heap_bytes as i64);
    }
    // One worker is tried out: that it starts, and has the memory that it's promised. (What the system counts, and against what,
    // depends on more than this program knows. It must not come out at a tenant's query.)
    match unsafe { libc::fork() } {
        0 => {
            let tried = prepare(&limits, me).and_then(|_jobs| has_memory(&limits));
            if let Err(why) = &tried {
                say(orders, why);
            }
            unsafe { libc::_exit(tried.is_err() as i32) }
        }
        -1 => Err(format!("it can't be forked: {}", std::io::Error::last_os_error())),
        pid => {
            let mut status = 0;
            while unsafe { libc::waitpid(pid, &mut status, 0) } == -1 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {}
            match status {
                0 => Ok(limits),
                // (It has said why.)
                status if libc::WIFEXITED(status) => std::process::exit(1),
                status => Err(format!("it was ended by the signal {} as it started", libc::WTERMSIG(status))),
            }
        }
    }
}

/// Everything a worker does before it obeys.
fn prepare(limits: &Limits, nursery: u32) -> Result<mpsc::Sender<Job>, String> {
    if !confine::end_with(nursery) {
        return Err("rolld ended".into());
    }
    let jobs = threads(limits).map_err(|e| format!("its {} threads can't be made: {e}", limits.servers()))?;
    if !confine::lock() {
        return Err(format!("the kernel refused its seccomp filter: {}", std::io::Error::last_os_error()));
    }
    Ok(jobs)
}

/// As much as `Limits` promise, once: SQLite's from libc, and ours from the program's own allocator.
fn has_memory(limits: &Limits) -> Result<(), String> {
    let heap = std::hint::black_box(unsafe { libc::malloc(limits.heap_bytes as usize) });
    let mut own = Vec::<u8>::new();
    let had = !heap.is_null() && own.try_reserve_exact((limits.cache_bytes + limits.stage_bytes) as usize).is_ok();
    std::hint::black_box(&own);
    unsafe { libc::free(heap) };
    if had { Ok(()) } else { Err(format!("it can't have its {} MB of memory", (limits.heap_bytes + limits.cache_bytes + limits.stage_bytes) >> 20)) }
}

/// The whole life of a worker.
fn work(orders: UnixStream, limits: Limits, nursery: u32) -> ! {
    match prepare(&limits, nursery) {
        Ok(jobs) => {
            // (Before its first order: no tenant's code has run here yet, so rolld can believe it. It takes the first of these only.)
            let _ = std::io::Write::write_all(&mut &orders, &control::began(process_us()));
            let orders = Arc::new(orders);
            memory::begin(orders.clone(), &limits);
            let understood = obey(orders, limits, jobs);
            unsafe { libc::_exit(if understood { 0 } else { NOT_UNDERSTOOD }) }
        }
        Err(why) => say(&orders, &why),
    }
    unsafe { libc::_exit(0) }
}

/// The processor time this process has had, in microseconds.
fn process_us() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    let read = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut t) } == 0;
    if read { t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1_000 } else { 0 }
}

/// [`worker_main`] for tests of the confinement: SQL has a function `roll_probe(text)`, which calls `probe`.
#[doc(hidden)]
pub fn worker_main_with(probe: Probe) -> ! {
    let _ = PROBE.set(probe);
    worker_main()
}

/// For [`Probe`]s: on every other connection SQLite finds memory so many times from now on, and then not once, or never again.
/// Whether one has failed since this was last said.
#[doc(hidden)]
pub fn allocations_left(left: Option<(usize, bool)>) -> bool {
    memory::allocations_left(left)
}

/// For [`Probe`]s: so many pages find memory from now on, and then none. How many were left.
#[doc(hidden)]
pub fn pages_left(n: usize) -> usize {
    memory::PAGES_LEFT.swap(n, Ordering::Relaxed)
}

/// A connection for a thread to serve.
struct Job {
    id: u64,
    socket: UnixStream,
    shared: Arc<vfs::Shared>,
    running: Arc<Running>,
    all: Arc<Mutex<HashMap<u64, Arc<Running>>>>,
}

/// A thread's stack, for the deepest expression allowed.
const STACK: usize = 16 << 20;

/// All the threads there will ever be: `confine::lock` lets nobody make another. (Not one by one as connections come: whichever
/// thread could still make them shares its memory with a tenant's code, which would make them through it, without end.) Those
/// without a connection wait. They cost little but their number, which [`crate::Pool`] keeps within what the system allows.
fn threads(limits: &Limits) -> std::io::Result<mpsc::Sender<Job>> {
    let (jobs, todo) = mpsc::channel::<Job>();
    let todo = Arc::new(Mutex::new(todo));
    for _ in 0..limits.servers() {
        let todo = todo.clone();
        std::thread::Builder::new().stack_size(STACK).spawn(move || {
            loop {
                let job = todo.lock().recv();
                let Ok(job) = job else { return };
                serve(job.id, Arc::new(job.socket), job.shared, job.running);
                job.all.lock().remove(&job.id);
            }
        })?;
    }
    Ok(jobs)
}

/// How a worker ends that was told something it can't do.
const NOT_UNDERSTOOD: i32 = 3;

/// Take rolld's orders until it's gone. False: one of them makes no sense.
fn obey(orders: Arc<UnixStream>, limits: Limits, jobs: mpsc::Sender<Job>) -> bool {
    let all: Arc<Mutex<HashMap<u64, Arc<Running>>>> = Arc::default();
    let mut shared = None;
    loop {
        let (order, socket) = match control::receive(&orders) {
            Ok(order) => order,
            Err(e) => return e.kind() != std::io::ErrorKind::InvalidData,
        };
        match (order, &mut shared) {
            (Order::Start { version, pages }, None) => memory::cache(shared.insert(vfs::Shared::new(limits.clone(), version, pages))),
            (Order::May { number, bytes }, _) => memory::answer(number, bytes),
            (Order::Never { number, most }, _) => memory::never(number, most),
            (Order::Connect { id }, Some(shared)) => {
                let Some(socket) = socket else { return false };
                let running = Running::new();
                all.lock().insert(id, running.clone());
                if jobs.send(Job { id, socket: socket.into(), shared: shared.clone(), running, all: all.clone() }).is_err() {
                    return false;
                }
            }
            (Order::Interrupt { id, request }, Some(shared)) => {
                if let Some(running) = all.lock().get(&id) {
                    running.stop(request);
                }
                shared.wake();
            }
            _ => return false,
        }
    }
}

/// One connection, until rolld closes its socket.
fn serve(id: u64, socket: Arc<UnixStream>, shared: Arc<vfs::Shared>, running: Arc<Running>) {
    // (Opened by its first request: rolld gives pages only while it waits for an answer.)
    let mut opened: Option<Result<sql::Sql, SqlError>> = None;
    // (What its user's counts are, if it's to be opened once more.)
    let mut counts: Option<wire::Counts> = None;
    while let Ok(head) = wire::head(&mut &*socket) {
        running.next();
        let counted = memory::Request::new();
        let writes = matches!(&opened, Some(Ok(sql)) if sql.connection().writing());
        let mut held = memory::Brought::new(head.message(), writes);
        let request = if held.is_some() { head.receive(&mut &*socket).map(|(request, _)| Some(request)) } else { head.skip(&mut &*socket).map(|()| None) };
        let Ok(request) = request else { break };
        held.iter_mut().for_each(|h| h.read());
        let sql = opened.get_or_insert_with(|| {
            let sql = sql::Sql::open(vfs::Connection::new(id, socket.clone(), shared.clone(), running.clone()))?;
            if let Some(probe) = PROBE.get() {
                add_probe(&sql, *probe);
            }
            Ok(sql)
        });
        let (result, state, cost) = match sql {
            Err(e) => {
                let e = e.clone();
                // (The next request tries again.)
                opened = None;
                (Err(e), State { not_begun: true, autocommit: true, counts: counts.unwrap_or_default(), ..State::default() }, Default::default())
            }
            Ok(sql) => {
                let not_begun = request.is_none();
                let result = match request {
                    None => Err(sql.not_read()),
                    Some(ToWorker::Execute { statement, bounds, fresh, most, write }) => sql.execute(&statement, &bounds, fresh.or(counts.take()), most, write),
                    Some(ToWorker::Sequence { sql: text, bounds, fresh, most, write }) => sql.sequence(&text, &bounds, fresh.or(counts.take()), most, write),
                    Some(ToWorker::Describe { sql: text, fresh }) => sql.describe(&text, fresh.or(counts.take())),
                    _ => break,
                };
                sql.connection().turn.leave();
                let state = sql.state();
                // (Those that are kept still, if the request that would have taken them wasn't read.)
                (result, State { not_begun, counts: counts.unwrap_or(state.counts), ..state }, std::mem::take(&mut sql.connection().cost))
            }
        };
        let result = result.map_err(short);
        // An extension that had no memory may have lost what it knows of its tables. So the next request has the connection anew, unless it has
        // something of its user's: then nobody else gets it ([`State::session`]).
        if memory::short() && state.autocommit && !state.session && opened.is_some() {
            (opened, counts) = (None, Some(state.counts));
        }
        drop(held);
        drop(counted);
        if wire::send(&mut &*socket, &FromWorker::End { result, state, cost }).is_err() {
            break;
        }
    }
}

/// SQLite's messages can name anything of the SQL, at any length.
fn short(mut e: SqlError) -> SqlError {
    if e.message.len() > wire::MAX_ERROR {
        let end = (0..wire::MAX_ERROR).rev().find(|i| e.message.is_char_boundary(*i)).unwrap_or(0);
        e.message.truncate(end);
        e.message.push('…');
    }
    e
}

fn add_probe(sql: &sql::Sql, _: Probe) {
    unsafe extern "C" fn call(c: *mut ffi::sqlite3_context, _: std::ffi::c_int, args: *mut *mut ffi::sqlite3_value) {
        let text = unsafe { sys::text(sys::value_text(*args) as *const _) }.unwrap_or_default();
        let answer = PROBE.get().map(|p| p(&text)).unwrap_or_default();
        unsafe { sys::result_text(c, answer.as_ptr() as *const _, answer.len() as _) };
    }
    unsafe { sys::create_function(sql.handle(), c"roll_probe".as_ptr(), 1, call) };
}
