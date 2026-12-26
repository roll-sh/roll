//! The processes that rolld starts: the nursery, and the workers it forks, each one database's SQLite, confined.

mod confine;
mod sql;
mod sys;
mod vfs;

use crate::Limits;
use crate::control::{self, Order};
use crate::wire::{self, FromWorker, SqlError, State, ToWorker};
use libsqlite3_sys as ffi;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Runs code of a test in the worker, as a tenant would who found a bug in SQLite.
pub type Probe = fn(&str) -> String;
static PROBE: std::sync::OnceLock<Probe> = std::sync::OnceLock::new();

/// The connections, and what stops one: SQLite asks for it as it runs, and so does a wait for the write lock.
type Running = Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>;

/// Whether rolld started this process for its workers: then `main` calls [`worker_main`] before anything else, while it has one
/// thread only.
pub fn is_worker() -> bool {
    std::env::var_os(crate::MARK).is_some()
}

/// The nursery: it forks a worker for each database that rolld names, and ends them. It never runs a tenant's SQL. Its workers
/// share its memory until they write to it, above all what loading a program as large as rolld takes (some 35 MB each otherwise).
///
/// rolld's end of its socket (standard input) is its life line, and it is its workers'.
pub fn worker_main() -> ! {
    let Some(limits) = std::env::var(crate::MARK).ok().and_then(|v| Limits::parse(&v)) else { std::process::exit(2) };
    confine::begin(&limits);
    // `datetime(…, 'localtime')` is UTC, and needs no file to know it.
    unsafe {
        std::env::set_var("TZ", "UTC0");
        sys::tzset();
    }
    if !vfs::register() {
        std::process::exit(3);
    }
    unsafe {
        sys::soft_heap_limit64((limits.heap_bytes / 4 * 3) as i64);
        sys::hard_heap_limit64(limits.heap_bytes as i64);
    }
    let orders = unsafe { UnixStream::from(OwnedFd::from_raw_fd(0)) };
    let mut workers: HashMap<u64, libc::pid_t> = HashMap::new();
    let me = std::process::id();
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
                }
            },
            (Order::End { id }, _) => {
                if let Some(pid) = workers.remove(&id) {
                    // (Not reaped before, so the number is still its own.)
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                        libc::waitpid(pid, std::ptr::null_mut(), 0);
                    }
                }
            }
            _ => break,
        }
    }
    std::process::exit(0)
}

/// The whole life of a worker.
fn work(orders: UnixStream, limits: Limits, nursery: u32) -> ! {
    if confine::end_with(nursery) && confine::lock() {
        obey(orders, limits);
    }
    unsafe { libc::_exit(0) }
}

/// [`worker_main`] for tests of the confinement: SQL has a function `roll_probe(text)`, which calls `probe`.
#[doc(hidden)]
pub fn worker_main_with(probe: Probe) -> ! {
    let _ = PROBE.set(probe);
    worker_main()
}

/// Take rolld's orders until it's gone.
fn obey(orders: UnixStream, limits: Limits) {
    let running = Running::default();
    let mut shared = None;
    while let Ok((order, socket)) = control::receive(&orders) {
        match (order, &shared) {
            (Order::Start { version, pages }, None) => shared = Some(vfs::Shared::new(limits.clone(), version, pages)),
            (Order::Connect { id }, Some(shared)) => {
                let (Some(socket), shared, running) = (socket, shared.clone(), running.clone()) else { return };
                let cancelled = Arc::new(AtomicBool::new(false));
                running.lock().insert(id, cancelled.clone());
                // (A thread that can't start closes its socket, which tells rolld. The stack is for the deepest expression allowed.)
                let _ = std::thread::Builder::new().stack_size(16 << 20).spawn(move || {
                    serve(id, Arc::new(socket.into()), shared, cancelled);
                    running.lock().remove(&id);
                });
            }
            (Order::Interrupt { id }, Some(shared)) => {
                if let Some(cancelled) = running.lock().get(&id) {
                    cancelled.store(true, Ordering::Relaxed);
                }
                shared.wake();
            }
            _ => return,
        }
    }
}

/// One connection, until rolld closes its socket.
fn serve(id: u64, socket: Arc<UnixStream>, shared: Arc<vfs::Shared>, cancelled: Arc<AtomicBool>) {
    // (Opened by its first request: rolld gives pages only while it waits for an answer.)
    let mut opened: Option<Result<sql::Sql, SqlError>> = None;
    while let Ok((request, _)) = wire::receive(&mut &*socket) {
        let sql = opened.get_or_insert_with(|| {
            let sql = sql::Sql::open(vfs::Connection::new(id, socket.clone(), shared.clone(), cancelled.clone()))?;
            if let Some(probe) = PROBE.get() {
                add_probe(&sql, *probe);
            }
            Ok(sql)
        });
        let (result, state, cost) = match sql {
            Err(e) => (Err(e.clone()), State { session: true, autocommit: true, ..State::default() }, Default::default()),
            Ok(sql) => {
                let result = match request {
                    ToWorker::Execute { statement, bounds, fresh } => sql.execute(&statement, &bounds, fresh),
                    ToWorker::Sequence { sql: text, bounds, fresh } => sql.sequence(&text, &bounds, fresh),
                    ToWorker::Describe { sql: text } => sql.describe(&text),
                    _ => break,
                };
                (result, sql.state(), std::mem::take(&mut sql.connection().cost))
            }
        };
        if wire::send(&mut &*socket, &FromWorker::End { result, state, cost }).is_err() {
            break;
        }
    }
}

fn add_probe(sql: &sql::Sql, _: Probe) {
    unsafe extern "C" fn call(c: *mut ffi::sqlite3_context, _: std::ffi::c_int, args: *mut *mut ffi::sqlite3_value) {
        let text = unsafe { sys::text(sys::value_text(*args) as *const _) }.unwrap_or_default();
        let answer = PROBE.get().map(|p| p(&text)).unwrap_or_default();
        unsafe { sys::result_text(c, answer.as_ptr() as *const _, answer.len() as _) };
    }
    unsafe { sys::create_function(sql.handle(), c"roll_probe".as_ptr(), 1, call) };
}
