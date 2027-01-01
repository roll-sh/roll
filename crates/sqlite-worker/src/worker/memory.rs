//! What a worker holds: SQLite's heap, the pages it keeps, what large requests bring and large rows take. It may have no more than
//! rolld has counted for it ([`crate::process`]), and asks before it takes more. rolld answers at its next look at the worker, a few
//! milliseconds later.
//!
//! This is for a worker that is itself. One that a tenant's code is in asks for nothing, and rolld ends it once it sees what it has.

use super::vfs::Shared;
use crate::wire::PAGE;
use crate::{FIRST, Limits};
use parking_lot::{Condvar, Mutex};
use std::cell::Cell;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// How long a request waits for memory in all: after a no it's asked again, as others may give something back. (Less than what it has to
/// stop in when it's told to. And it may have the write lock, which others wait for.)
const PATIENCE: Duration = Duration::from_secs(1);
/// So long after a no nobody asks for what they can do without, nor waits if another did in vain; and so often what isn't needed any more is
/// given back.
const LATELY: Duration = Duration::from_secs(1);

static HELD: AtomicUsize = AtomicUsize::new(0);
/// (The nursery asks nobody, nor does a worker that nobody answers.)
static MAY: AtomicUsize = AtomicUsize::new(usize::MAX);
/// The most that was held since something was last given back.
static PEAK: AtomicUsize = AtomicUsize::new(0);
/// The most that the database's statements may ever have together, as far as is known.
static MOST: AtomicUsize = AtomicUsize::new(usize::MAX);
static ASKS: Mutex<Asks> = Mutex::new(Asks { to: None, most: usize::MAX, asked: 0, answered: 0, refused: None, in_vain: None, gave_back: None, requests: 0, brought: 0 });
static ANSWERED: Condvar = Condvar::new();
/// A request that brought much is over.
static LEFT: Condvar = Condvar::new();
/// Whose cache goes before a statement fails.
static CACHE: OnceLock<Arc<Shared>> = OnceLock::new();
/// For tests: [`super::allocations_left`]. So many that others than this thread may still make of SQLite's, and whether only the next one fails.
static ALLOCATIONS: Mutex<Option<(usize, bool, std::thread::ThreadId)>> = Mutex::new(None);
static ONE_FAILED: AtomicBool = AtomicBool::new(false);
static COUNTS_ALLOCATIONS: AtomicBool = AtomicBool::new(false);
/// For tests: [`super::pages_left`].
pub static PAGES_LEFT: AtomicUsize = AtomicUsize::new(usize::MAX);

thread_local! {
    /// How long this thread's request has waited for memory.
    static WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    /// It didn't get what the database might have, for the node had too little.
    static REFUSED: Cell<bool> = const { Cell::new(false) };
    /// It went without something that it asked for, whoever had too little.
    static SHORT: Cell<bool> = const { Cell::new(false) };
    /// What it took itself, less what it gave back, and the most that was: SQLite's memory, its text and its rows. (Not pages: others drop
    /// them.)
    static OWN: Cell<(isize, isize)> = const { Cell::new((0, 0)) };
}

struct Asks {
    to: Option<Arc<UnixStream>>,
    most: usize,
    /// The number of the last question, and of the last that was answered.
    asked: u64,
    answered: u64,
    /// When the last no came, and when somebody last waited for nothing.
    refused: Option<Instant>,
    in_vain: Option<Instant>,
    gave_back: Option<Instant>,
    /// Requests that run, and the bytes that the large ones of them brought.
    requests: usize,
    brought: usize,
}

fn lately(at: Option<Instant>) -> bool {
    at.is_some_and(|at| at.elapsed() < LATELY)
}

impl Asks {
    /// Say what it holds, or wants to.
    fn ask(&mut self, bytes: usize) -> bool {
        self.asked += 1;
        let said = crate::control::wants(self.asked, bytes as u64);
        self.to.as_ref().is_some_and(|to| (&**to).write_all(&said).is_ok())
    }
}

/// A worker begins: from now on it has what rolld gives.
pub fn begin(to: Arc<UnixStream>, limits: &Limits) {
    let mut a = ASKS.lock();
    (a.to, a.most) = (Some(to), limits.memory_bytes as usize);
    MOST.store(limits.heap_bytes.min(limits.memory_bytes) as usize, Relaxed);
    MAY.store(FIRST, Relaxed);
}

pub fn cache(of: &Arc<Shared>) {
    let _ = CACHE.set(of.clone());
}

/// rolld's answer to the question `number`: so much it may have. (To none of them: it's asked nothing from now on.)
pub fn answer(number: u64, bytes: u64) {
    let mut a = ASKS.lock();
    if number == a.asked || number == u64::MAX {
        MAY.store(bytes.try_into().unwrap_or(usize::MAX), Relaxed);
        a.answered = number;
        ANSWERED.notify_all();
    }
}

/// The same when it asked for more than it may ever have.
pub fn never(number: u64, most: u64) {
    let mut a = ASKS.lock();
    if number == a.asked {
        MOST.fetch_min(most as usize, Relaxed);
        (a.most, a.answered) = (a.most.min(most as usize), number);
        ANSWERED.notify_all();
    }
}

/// A request that runs, as long as this is kept.
pub struct Request;

impl Request {
    pub fn new() -> Self {
        WAITED.set(Duration::ZERO);
        REFUSED.set(false);
        SHORT.set(false);
        OWN.set((0, 0));
        ASKS.lock().requests += 1;
        Request
    }
}

impl Drop for Request {
    /// What the last ones didn't need goes back once in a while, when nothing runs; at once after a no, for then others need it too.
    fn drop(&mut self) {
        let mut a = ASKS.lock();
        a.requests -= 1;
        let (full, may) = (lately(a.refused), MAY.load(Relaxed));
        if a.requests > 0 || may == usize::MAX || !full && lately(a.gave_back) {
            return;
        }
        a.gave_back = Some(Instant::now());
        let held = HELD.load(Relaxed);
        let peak = PEAK.swap(held, Relaxed);
        let peak = if full { held } else { peak };
        let needs = (peak + peak / 4).max(FIRST);
        if needs < may / 4 * 3 {
            #[cfg(target_env = "gnu")]
            unsafe {
                libc::malloc_trim(0);
            }
            MAY.store(needs, Relaxed);
            a.ask(needs);
        }
    }
}

/// What the database's statements may have together, if this thread's request, which had too little, took most of that alone: then it's no
/// use to try it again.
pub fn too_much() -> Option<usize> {
    let most = MOST.load(Relaxed);
    (!REFUSED.get() && OWN.get().1 > (most / 2) as isize).then_some(most)
}

/// Whether the request went without memory somewhere, or found SQLite's heap full, though it may have gone through.
pub fn short() -> bool {
    SHORT.get()
}

/// SQLite's own bound said no, which isn't asked here.
pub fn was_short() {
    SHORT.set(true);
}

fn own(n: isize) {
    let (now, peak) = OWN.get();
    OWN.set((now + n, peak.max(now + n)));
}

/// Count `n` bytes more, or not. Who is `patient` can't go on without.
fn take(n: usize, patient: bool) -> bool {
    let held = HELD.fetch_add(n, Relaxed) + n;
    if held > PEAK.load(Relaxed) {
        PEAK.fetch_max(held, Relaxed);
    }
    held <= MAY.load(Relaxed) || more(n, patient)
}

fn give(n: usize) {
    HELD.fetch_sub(n, Relaxed);
}

/// (Whoever is here has no lock but SQLite's own of its allocator: the others of the worker wait for memory too then.)
#[cold]
fn more(n: usize, patient: bool) -> bool {
    let (began, before) = (Instant::now(), WAITED.get());
    let waited = || before + began.elapsed();
    let mut a = ASKS.lock();
    let mut cached = patient;
    let got = loop {
        let held = HELD.load(Relaxed);
        if held <= MAY.load(Relaxed) {
            break true;
        }
        let (too_much, lately_no) = (held > a.most, !patient && lately(a.refused));
        if !too_much && !lately_no {
            if !a.ask(held) {
                break false;
            }
            let me = a.asked;
            while a.answered < me {
                ANSWERED.wait(&mut a);
            }
            if HELD.load(Relaxed) <= MAY.load(Relaxed) {
                continue;
            }
            a.refused = Some(Instant::now());
        }
        // Pages can be read again.
        if std::mem::take(&mut cached) && CACHE.get().is_some_and(|shared| shared.forget()) {
            continue;
        }
        // (Nobody waits for what others of this database hold: they may need the allocator to give it back. Nor after one who waited for
        // nothing: each would do so in turn.)
        if !patient || held > a.most || lately(a.in_vain) {
            break false;
        }
        if waited() >= PATIENCE {
            a.in_vain = Some(Instant::now());
            break false;
        }
    };
    let within = HELD.load(Relaxed) <= a.most;
    drop(a);
    WAITED.set(waited());
    if !got {
        give(n);
        if patient {
            SHORT.set(true);
            REFUSED.set(REFUSED.get() || within);
            own(n as isize);
            own(-(n as isize));
        }
    }
    got
}

/// Bytes that are counted as long as this is kept.
pub struct Held {
    bytes: usize,
    own: bool,
}

impl Held {
    /// What the request answers, or brings ([`Brought`]).
    pub fn new(bytes: usize) -> Option<Self> {
        take(bytes, true).then(|| {
            own(bytes as isize);
            Held { bytes, own: true }
        })
    }

    pub fn page(patient: bool) -> Option<Self> {
        let left = PAGES_LEFT.load(Relaxed);
        if left != usize::MAX {
            PAGES_LEFT.store(left.saturating_sub(1), Relaxed);
        }
        // (Not `then_some`: one that is made and dropped gives back what was never taken.)
        (left > 0 && take(PAGE, patient)).then(|| Held { bytes: PAGE, own: false })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        give(self.bytes);
        if self.own {
            own(-(self.bytes as isize));
        }
    }
}

/// What a large request brings: its text and values.
pub struct Brought {
    held: Held,
    /// What of it is counted among those of all requests: nothing, if it's small.
    door: usize,
}

impl Brought {
    /// As it comes, and as it's read: `n` bytes each. All requests together have at most half of what the database may: those that wait for
    /// the write lock must leave something for the one who has it. A large one that finds no room there waits, holding nothing. (`writes`: it's
    /// the one who has it.)
    pub fn new(n: usize, writes: bool) -> Option<Self> {
        let n = 2 * n;
        if n <= crate::wire::FRAME {
            return Some(Brought { held: Held::new(n)?, door: 0 });
        }
        let began = Instant::now();
        let mut a = ASKS.lock();
        // (The first always may: what is too large for the database is said by who counts it.)
        while !writes && a.brought > 0 && a.brought + n > a.most / 2 {
            if LEFT.wait_until(&mut a, began + PATIENCE).timed_out() {
                REFUSED.set(true);
                return None;
            }
        }
        a.brought += n;
        drop(a);
        WAITED.set(WAITED.get() + began.elapsed());
        let held = Held::new(n);
        if held.is_none() {
            left(n);
        }
        Some(Brought { held: held?, door: n })
    }

    /// It's read: what it came in is gone.
    pub fn read(&mut self) {
        let (half, door) = (self.held.bytes / 2, self.door / 2);
        (self.held.bytes, self.door) = (self.held.bytes - half, self.door - door);
        give(half);
        own(-(half as isize));
        left(door);
    }
}

impl Drop for Brought {
    fn drop(&mut self) {
        left(self.door);
    }
}

fn left(n: usize) {
    if n == 0 {
        return;
    }
    ASKS.lock().brought -= n;
    LEFT.notify_all();
}

pub fn allocations_left(left: Option<(usize, bool)>) -> bool {
    *ALLOCATIONS.lock() = left.map(|(n, once)| (n, once, std::thread::current().id()));
    COUNTS_ALLOCATIONS.store(left.is_some(), Relaxed);
    ONE_FAILED.swap(false, Relaxed)
}

#[cold]
fn allowed() -> bool {
    match &mut *ALLOCATIONS.lock() {
        Some((left, once, by)) if *by != std::thread::current().id() => {
            let yes = *left > 0;
            ONE_FAILED.fetch_or(!yes, Relaxed);
            *left = if yes { *left - 1 } else if *once { usize::MAX } else { 0 };
            yes
        }
        _ => true,
    }
}

/// For SQLite's allocator (`src/sqlite.c`).
#[unsafe(no_mangle)]
extern "C" fn roll_sqlite_memory_take(n: u64) -> std::ffi::c_int {
    if COUNTS_ALLOCATIONS.load(Relaxed) && !allowed() {
        REFUSED.set(true);
        SHORT.set(true);
        return 0;
    }
    let got = take(n as usize, true);
    if got {
        own(n as isize);
    }
    got.into()
}

#[unsafe(no_mangle)]
extern "C" fn roll_sqlite_memory_give(n: u64) {
    give(n as usize);
    own(-(n as isize));
}
