//! The long statements of a database take turns among themselves, as many at a time as it has cores. So a short one finds a core
//! that isn't shared by all of them. (Which databases have how many is rolld's to say: `crate::turns`.)
//!
//! A statement needs a turn once it has run for a [`SLICE`], and asks for it where SQLite asks whether to go on. It has none while it
//! waits: for pages, for the write lock, for its client. One that doesn't ask again, in a long function say, keeps nobody waiting for
//! long: its turn is over whether it says so or not.

use parking_lot::Mutex;
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::Thread;
use std::time::{Duration, Instant};

/// Whoever waited this long for pages (or for its client) starts anew, as one that begins: it doesn't stand in line for each of them.
const WAITED: Duration = Duration::from_millis(1);
/// So long a statement runs without a turn, and then with one before it's the next one's.
const SLICE: Duration = Duration::from_millis(5);
/// Whoever waited for so long has a turn all the same: the line is long and the process stands still a lot, or something is in the way that
/// this doesn't know of.
const ENOUGH: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Turns {
    state: Mutex<State>,
    waiting: AtomicUsize,
}

#[derive(Default)]
struct State {
    next: u64,
    line: VecDeque<(u64, Thread)>,
    /// Who has a turn, and when it began by the process's own clock. (That one stands still when the process does.)
    at_work: Vec<(u64, u64)>,
}

impl State {
    /// Whether another turn may begin.
    fn has_room(&mut self) -> bool {
        let cores = cores();
        if self.at_work.len() >= cores {
            let over = clock().saturating_sub(3 * SLICE.as_micros() as u64 * cores as u64);
            self.at_work.retain(|(_, began)| *began > over);
        }
        self.at_work.len() < cores
    }
}

/// The process's own clock. (In rv-worker's tests it stands still, as it nearly does on Linux while nobody computes. Under gVisor
/// waiting itself costs processor time.)
fn clock() -> u64 {
    if cfg!(test) { 1_000_000_000 } else { super::process_us() }
}

/// How many this process may use now: rolld binds it to fewer while others want some.
#[cfg(target_os = "linux")]
fn cores() -> usize {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    let read = unsafe { libc::sched_getaffinity(0, size_of_val(&set), &mut set) } == 0;
    if read { (unsafe { libc::CPU_COUNT(&set) } as usize).max(1) } else { 1 }
}

/// Development only.
#[cfg(not(target_os = "linux"))]
fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

impl Turns {
    fn enter(&self, stop: impl Fn() -> bool) -> Option<u64> {
        let began = Instant::now();
        let mut s = self.state.lock();
        s.next += 1;
        let me = s.next;
        s.line.push_back((me, std::thread::current()));
        self.waiting.store(s.line.len(), Ordering::Relaxed);
        loop {
            let first = s.line.front().is_some_and(|(n, _)| *n == me);
            let turn = (first && s.has_room()) || began.elapsed() >= ENOUGH;
            if turn || stop() {
                s.line.retain(|(n, _)| *n != me);
                self.waiting.store(s.line.len(), Ordering::Relaxed);
                if turn {
                    s.at_work.push((me, clock()));
                }
                // (There may be room for one more, or this one was the first.)
                if let Some((_, next)) = s.line.front() {
                    next.unpark();
                }
                return turn.then_some(me);
            }
            drop(s);
            std::thread::park_timeout(if first { SLICE } else { 10 * SLICE });
            s = self.state.lock();
        }
    }

    fn leave(&self, turn: u64) {
        let mut s = self.state.lock();
        s.at_work.retain(|(n, _)| *n != turn);
        if let Some((_, next)) = s.line.front() {
            next.unpark();
        }
    }

    /// Somebody was told to stop: they look.
    pub fn wake(&self) {
        self.state.lock().line.iter().for_each(|(_, t)| t.unpark());
    }
}

/// One connection's.
pub struct Turn {
    all: Arc<Turns>,
    /// When its request began.
    began: Cell<Instant>,
    /// Its turn, if it has one, and since when.
    has: Cell<Option<(u64, Instant)>>,
}

impl Turn {
    pub fn new(all: Arc<Turns>) -> Self {
        Turn { all, began: Cell::new(Instant::now()), has: Cell::new(None) }
    }

    /// A request begins.
    pub fn begin(&self) {
        self.leave();
        self.began.set(Instant::now());
    }

    /// It waited since then for something that isn't here.
    pub fn waited(&self, since: Instant) {
        if since.elapsed() >= WAITED {
            self.began.set(Instant::now());
        }
    }

    /// In the middle of work: go on, or wait here until it's its turn again, or it's to `stop`.
    pub fn go_on(&self, stop: impl Fn() -> bool) {
        let now = Instant::now();
        match self.has.get() {
            None if now - self.began.get() < SLICE => return,
            Some((_, since)) if now - since < SLICE => return,
            Some(_) if self.all.waiting.load(Ordering::Relaxed) == 0 => return,
            _ => self.leave(),
        }
        self.has.set(self.all.enter(stop).map(|turn| (turn, Instant::now())));
    }

    /// It waits for something, or is done.
    pub fn leave(&self) {
        if let Some((turn, _)) = self.has.take() {
            self.all.leave(turn);
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.leave();
    }
}

/// rv-worker on 0366baf24e: says what should hold, and fails where it doesn't.
#[cfg(all(test, target_os = "linux"))]
mod review {
    use super::*;
    use std::sync::atomic::AtomicBool;

    static ONE: Mutex<()> = Mutex::new(());

    /// This thread, and those it makes, have one core.
    fn one_core() {
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            libc::sched_getaffinity(0, size_of_val(&set), &mut set);
            let first = (0..libc::CPU_SETSIZE as usize).find(|c| libc::CPU_ISSET(*c, &set)).unwrap();
            let mut one: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(first, &mut one);
            assert_eq!(libc::sched_setaffinity(0, size_of_val(&one), &one), 0);
        }
        assert_eq!(cores(), 1);
    }

    /// 28 long statements of a database that has a fortieth of a core: a turn of 5 ms takes 200 there, as it stands still in between.
    #[test]
    fn everybody_in_a_long_line_has_turns() {
        let _one = ONE.lock();
        let had: Vec<usize> = std::thread::spawn(|| {
            one_core();
            let (all, go) = (Arc::new(Turns::default()), Arc::new(AtomicBool::new(true)));
            let threads: Vec<_> = (0..28)
                .map(|_| {
                    let (all, go) = (all.clone(), go.clone());
                    std::thread::spawn(move || {
                        let (turn, mut had) = (Turn::new(all), 0);
                        std::thread::sleep(SLICE);
                        while go.load(Ordering::Relaxed) {
                            turn.go_on(|| !go.load(Ordering::Relaxed));
                            if turn.has.get().is_some() {
                                had += 1;
                                std::thread::sleep(40 * SLICE);
                            } else {
                                std::thread::sleep(Duration::from_micros(100));
                            }
                        }
                        had
                    })
                })
                .collect();
            std::thread::sleep(Duration::from_secs(28));
            go.store(false, Ordering::Relaxed);
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        })
        .join()
        .unwrap();
        println!("line: turns that each of 28 had in 28 s: {had:?}");
        // (Five each, if they were shared.)
        assert!(had.iter().all(|n| *n >= 2), "{had:?}");
    }

    /// One that waits for something while it has a turn (for room in its socket: `Connection::call` gives it back only after it has
    /// written) doesn't hold up the others for long.
    #[test]
    fn who_has_a_turn_and_waits_holds_nobody_up() {
        let _one = ONE.lock();
        let looked = std::thread::spawn(|| {
            one_core();
            let all = Arc::new(Turns::default());
            let theirs = all.clone();
            let holds = std::thread::spawn(move || {
                let turn = Turn::new(theirs);
                std::thread::sleep(SLICE);
                turn.go_on(|| false);
                assert!(turn.has.get().is_some());
                std::thread::sleep(Duration::from_secs(4));
            });
            std::thread::sleep(Duration::from_millis(100));
            let (turn, began, mut looked) = (Turn::new(all), Instant::now(), 0);
            std::thread::sleep(SLICE);
            // (Each of these is a thousand of SQLite's steps or so.)
            while began.elapsed() < Duration::from_millis(3500) {
                turn.go_on(|| false);
                looked += 1;
            }
            holds.join().unwrap();
            looked
        })
        .join()
        .unwrap();
        println!("blocked: another came to {looked} looks in 3.5 s, with 1 s of patience");
        assert!(looked > 100, "{looked}");
    }
}
