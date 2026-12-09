//! An adversarial simulation of the pooled URL's relay: many clients on one endpoint, each
//! driving the real [`Relay`], [`Ledger`] and [`Budget`] the way `pooled.rs`'s loop does
//! ([`Relay::plan`]), against an in-memory backend that speaks enough of the protocol, on a mocked
//! clock. A connection moves only on an event that would wake the real loop (bytes to read with
//! room, bytes to write, a timer, a retry), so a wait nothing ends shows up as one.
//!
//! After every step it checks, by measurement rather than the ledger's own counts:
//! - invariant A: what each connection and the endpoint hold, as allocated (a counting allocator
//!   tags what each connection's relay allocates, review 7: buffer capacities missed what an
//!   `advance` emptied, and counted a shared text per clone), stays within the bound plus its
//!   stated overshoot;
//! - invariant B: a backend held with no timer is one the backend model owes something;
//! - liveness: every client that reads normally completes, whatever the others do.

use super::*;
use crate::pool::{Budget, Ledger};

/// Review 7: what a connection holds, as allocated. Every allocation made while a connection's
/// relay runs is tagged with it (in a header before the block), and freed against that tag
/// wherever it's freed: buffers whatever their `capacity()` says after an `advance`, maps' and
/// `VecDeque`s' tables, statement texts, a backend's buffers and maps.
mod counting {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    pub const OWNERS: usize = 4096;
    thread_local! {
        static CURRENT: Cell<usize> = const { Cell::new(0) };
        static LIVE: [Cell<isize>; OWNERS] = const { [const { Cell::new(0) }; OWNERS] };
    }

    pub struct Counting;

    fn padded(l: Layout) -> (Layout, usize) {
        let off = l.align().max(16);
        (Layout::from_size_align(l.size() + off, l.align().max(16)).unwrap(), off)
    }

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            let (pl, off) = padded(l);
            let p = unsafe { System.alloc(pl) };
            if p.is_null() {
                return p;
            }
            let owner = CURRENT.try_with(|c| c.get()).unwrap_or(0);
            unsafe { (p.add(off - 8) as *mut usize).write(owner) };
            if owner != 0 {
                let _ = LIVE.try_with(|v| v[owner].set(v[owner].get() + l.size() as isize));
            }
            unsafe { p.add(off) }
        }

        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            let (pl, off) = padded(l);
            let base = unsafe { p.sub(off) };
            let owner = unsafe { (base.add(off - 8) as *const usize).read() };
            if owner != 0 {
                let _ = LIVE.try_with(|v| v[owner].set(v[owner].get() - l.size() as isize));
            }
            unsafe { System.dealloc(base, pl) }
        }
    }

    #[global_allocator]
    static A: Counting = Counting;

    /// Allocations are this connection's until it's dropped.
    pub struct Tag;
    impl Tag {
        pub fn set(owner: usize) -> Tag {
            CURRENT.with(|c| c.set(owner));
            Tag
        }
    }
    impl Drop for Tag {
        fn drop(&mut self) {
            CURRENT.with(|c| c.set(0));
        }
    }

    /// Run `f` with nothing tagged (the backend model's and the client's own memory).
    pub fn untagged<R>(f: impl FnOnce() -> R) -> R {
        let was = CURRENT.with(|c| c.replace(0));
        let r = f();
        CURRENT.with(|c| c.set(was));
        r
    }

    pub fn live(owner: usize) -> usize {
        LIVE.with(|v| v[owner].get().max(0) as usize)
    }

    pub fn reset(owners: usize) {
        LIVE.with(|v| v[..owners.min(OWNERS)].iter().for_each(|c| c.set(0)));
    }
}
use counting::{Tag, untagged};

/// The idle limit and the retry, in steps of the mocked clock.
const IDLE: u64 = 100;
const RETRY: u64 = 5;
/// The endpoint's budget and a connection's cap, small so the limits are reached.
const ENDPOINT: usize = 8 << 20;
const CONNECTION: usize = 2 << 20;
/// What a held backend may add past the budget (its reads, counted after), and what a
/// connection's fixed structure takes beside the ledger.
const BACKEND_OVERSHOOT: usize = 256 * 1024;
const FIXED: usize = 8 * 1024;
const STEPS: u64 = 4000;
/// What Postgres' socket takes before it stops reading (it reads no more while its own output is
/// blocked, and the model makes no more output past 64 KiB unread).
const SOCKET: usize = 256 * 1024;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

fn m(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    message(tag, &parts.concat()).to_vec()
}
fn q(sql: &str) -> Vec<u8> {
    m(b'Q', &[sql.as_bytes(), b"\0"])
}
fn p(name: &str, sql: &str) -> Vec<u8> {
    m(b'P', &[name.as_bytes(), b"\0", sql.as_bytes(), b"\0", &0i16.to_be_bytes()])
}
fn b(stmt: &str, param: usize) -> Vec<u8> {
    let value = vec![b'v'; param];
    m(b'B', &[b"\0", stmt.as_bytes(), b"\0", &0i16.to_be_bytes(), &1i16.to_be_bytes(), &(param as i32).to_be_bytes(), &value, &0i16.to_be_bytes()])
}
fn e() -> Vec<u8> {
    m(b'E', &[b"\0", &0i32.to_be_bytes()])
}
fn s() -> Vec<u8> {
    m(b'S', &[])
}
fn close(name: &str) -> Vec<u8> {
    m(b'C', &[b"S", name.as_bytes(), b"\0"])
}
fn data(n: usize) -> Vec<u8> {
    m(b'd', &[&vec![b'1'; n]])
}

/// What the backend sends back.
fn row(n: usize) -> Vec<u8> {
    m(b'D', &[&1i16.to_be_bytes(), &(n as i32).to_be_bytes(), &vec![b'x'; n]])
}
fn done() -> Vec<u8> {
    m(b'C', &[b"SELECT 1\0"])
}
fn error() -> Vec<u8> {
    m(b'E', &[b"SERROR\0C42601\0Mno\0\0"])
}

/// The backend: answers in order as it reads, as Postgres does after a `Sync` (it flushes
/// everything here), with errors, pauses and results larger than any buffer. It reads from the
/// relay only what its socket takes (review 7: it took everything at once): 256 KiB, plus the rest
/// of the message it's in while it isn't blocked writing or busy.
#[derive(Default)]
struct Model {
    recv: BytesMut,
    out: BytesMut,
    /// Extended-protocol answers Postgres keeps until a `Sync` or `Flush` (or 8 KiB of them).
    unflushed: BytesMut,
    skipping: bool,
    copy: bool,
    /// The copy-in was begun by an `Execute`: its end is answered by `CommandComplete` alone, and
    /// a `Sync` after it by `ReadyForQuery`.
    copy_ext: bool,
    /// The unnamed statement is a `COPY`.
    copy_stmt: bool,
    status: u8,
    /// Steps it answers nothing.
    pause: u64,
    /// Rows of a large result still to send, and their size.
    rows: usize,
    row: usize,
    /// Answers owed after `rows` (a `C` and maybe a `Z`).
    after: Vec<u8>,
    /// The unnamed statement says `SLOW`: its `Execute` keeps Postgres busy (reading nothing) for
    /// longer than the idle limit.
    slow: bool,
}

impl Model {
    fn new() -> Model {
        Model { status: b'I', ..Default::default() }
    }

    /// Whether it owes the relay anything now or will without more input (what it keeps unflushed
    /// it sends only when asked).
    fn owes(&self) -> bool {
        !self.out.is_empty() || self.rows > 0 || self.pause > 0 && complete(&self.recv)
    }

    /// An extended-protocol answer: kept until a `Sync` or `Flush`, as Postgres does.
    fn hold(&mut self, m: &[u8]) {
        self.unflushed.extend_from_slice(m);
        if self.unflushed.len() >= 8 * 1024 {
            self.flush();
        }
    }

    fn flush(&mut self) {
        let held = std::mem::take(&mut self.unflushed);
        self.out.extend_from_slice(&held);
    }

    fn run(&mut self, rng: &mut Rng) {
        if self.pause > 0 {
            self.pause -= 1;
            return;
        }
        // Like a socket's buffer: a large result is made as it's read.
        while self.rows > 0 && self.out.len() < 64 * 1024 {
            self.out.extend_from_slice(&row(self.row));
            self.rows -= 1;
            if self.rows == 0 {
                self.out.extend_from_slice(&std::mem::take(&mut self.after));
            }
        }
        while self.rows == 0 && self.out.len() < 64 * 1024 {
            let Some((tag, len)) = header(&self.recv) else { return };
            if self.recv.len() < 5 + len as usize {
                return;
            }
            let msg = self.recv.split_to(5 + len as usize);
            let body = &msg[5..];
            if self.skipping && tag != b'S' {
                continue;
            }
            match tag {
                b'Q' => {
                    let sql = String::from_utf8_lossy(body);
                    if sql.contains("DEALLOCATE") {
                        // The relay answers a client's DEALLOCATE of its own statements itself:
                        // one reaching Postgres names none of them.
                        self.out.extend_from_slice(&m(b'E', &[b"SERROR\0C26000\0Mno such statement\0\0"]));
                        self.out.extend_from_slice(&ready(self.status));
                    } else if sql.contains("COPY") {
                        self.copy = true;
                        self.out.extend_from_slice(&m(b'G', &[&[0u8][..], &0i16.to_be_bytes()]));
                    } else if sql.contains("ERR") {
                        self.out.extend_from_slice(&error());
                        self.out.extend_from_slice(&ready(self.status));
                    } else if sql.contains("BIG") {
                        self.rows = 300;
                        self.row = 10_011;
                        self.after = [done(), ready(self.status).to_vec()].concat();
                    } else {
                        if sql.contains("BEGIN") {
                            self.status = b'T';
                        }
                        if sql.contains("COMMIT") {
                            self.status = b'I';
                        }
                        self.out.extend_from_slice(&row(8));
                        self.out.extend_from_slice(&done());
                        self.out.extend_from_slice(&ready(self.status));
                    }
                }
                // An error is flushed at once, what was kept before it with it (elog.c).
                b'P' if rng.chance(3) && !body.windows(4).any(|w| w == b"COPY") => {
                    self.hold(&error());
                    self.flush();
                    self.skipping = true;
                }
                b'P' => {
                    self.slow = body.windows(4).any(|w| w == b"SLOW");
                    if body.first() == Some(&0) {
                        self.copy_stmt = body.windows(4).any(|w| w == b"COPY");
                    }
                    self.hold(&message(b'1', &[]));
                }
                b'B' => self.hold(&message(b'2', &[])),
                b'D' => self.hold(&message(b'n', &[])),
                // An Execute of a COPY begins a copy-in, flushed as Postgres does.
                b'E' if std::mem::take(&mut self.copy_stmt) => {
                    self.copy = true;
                    self.copy_ext = true;
                    self.hold(&m(b'G', &[&[0u8][..], &0i16.to_be_bytes()]));
                    self.flush();
                }
                b'E' => {
                    self.hold(&row(8));
                    self.hold(&done());
                    if std::mem::take(&mut self.slow) {
                        self.pause = 2 * IDLE;
                        return;
                    }
                }
                b'C' => self.hold(&message(b'3', &[])),
                // In a copy-in Postgres ignores a Sync and a Flush.
                b'S' | b'H' if self.copy => {}
                b'H' => self.flush(),
                b'S' => {
                    self.skipping = false;
                    self.hold(&ready(self.status));
                    self.flush();
                }
                b'c' | b'f' if self.copy => {
                    self.copy = false;
                    let end = if tag == b'c' { m(b'C', &[b"COPY 1\0"]) } else { error() };
                    if std::mem::take(&mut self.copy_ext) {
                        // Then the Sync the client sends after its end.
                        self.skipping = tag == b'f';
                        self.hold(&end);
                        if tag == b'f' {
                            self.flush();
                        }
                    } else {
                        self.out.extend_from_slice(&end);
                        self.out.extend_from_slice(&ready(self.status));
                    }
                }
                _ => {}
            }
            if rng.chance(1) {
                self.pause = rng.below(3 * IDLE);
            }
        }
    }
}

/// Whether `buf` holds a whole message.
fn complete(buf: &[u8]) -> bool {
    header(buf).is_some_and(|(_, len)| buf.len() >= 5 + len as usize)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// Pipelines and transactions, reading everything: must complete.
    Normal,
    /// The same, reading 2 KiB a step: must complete.
    Slow,
    /// A large result it never reads.
    NoRead,
    /// Logs in and sends nothing.
    Idle,
    /// The header and name of a named `Parse` claiming most of its cap, then nothing.
    HalfParse,
    /// Half a large `Bind` inside a transaction, then nothing.
    Stall,
    /// Half a large `Bind`, then gone.
    Drop,
    /// Review 7. pgx's `CopyFrom` inside a transaction: the `Query`, its `CopyData` and
    /// `CopyDone` written before the `CopyInResponse` comes back, then an extended-protocol
    /// statement and a simple `COMMIT` (pgx's `Exec` with no arguments). Must complete.
    EagerCopy,
    /// Review 7. A statement over [`AHEAD`] prepared unnamed with `Describe`/`Sync`, then bound in
    /// its own `Sync` (pgx's describe-exec, asyncpg with no statement cache). Must complete.
    Orm,
    /// Review 7. `Bind`s of a statement that doesn't exist, each with its `Sync`, holding no
    /// backend, never reading the errors.
    Unread,
    /// Review 7. One `Close` of a statement with a 64 KiB name, holding no backend, then idle.
    LongClose,
    /// Review 7. A named `Parse`'s header claiming most of its cap, then a byte just inside the
    /// idle limit, every time.
    Trickle,
    /// Review 7. Prepares named statements up to its cap, then binds them all in one pipeline on
    /// its next backend, and reads no more.
    Rebind,
    /// Review 7. One unnamed statement of 1.5 MiB (under its cap of 2), bound in its own
    /// pipeline. Must complete.
    BigOrm,
    /// Review 7. A pipeline in a transaction (pgx's batch, psycopg's pipeline): a statement that
    /// keeps Postgres busy past the idle limit, then a 600 KiB `Bind`, then `Sync`. Must complete.
    Busy,
    /// Review 7. `Sync`s and `Close`s with no backend whose answers come to exactly 32 KiB, read
    /// once they're all in; then idle.
    Exact,
    /// The coordinator's slow but steady sender (round 6, condition 2): 1 KiB every 5 s, a named
    /// statement of 24 KiB with no backend held, then a query of 24 KiB in a transaction, each
    /// for about two minutes. Must complete.
    Steady,
    /// Errors with no backend (as `Unread`) it reads 20 KiB of, then nothing more: what it read
    /// stays hidden in its buffer's allocation unless it's taken back.
    PartRead,
    /// libpq's and tokio-postgres' COPY in the extended protocol: `Parse`/`Bind`/`Execute`/`Sync`
    /// (that `Sync` is ignored in the copy), then the data, `CopyDone` and another `Sync`. Must
    /// complete.
    ExtCopy,
    /// psycopg 3 with libpq before 17: prepared statements evicted with SQL `DEALLOCATE`, then
    /// prepared again by the same name, in a transaction and out of one. Must complete.
    Psycopg,
}

/// The clients that must complete.
fn good(kind: Kind) -> bool {
    matches!(kind, Kind::Normal | Kind::Slow | Kind::EagerCopy | Kind::Orm | Kind::BigOrm | Kind::Busy | Kind::Steady | Kind::ExtCopy | Kind::Psycopg)
}

/// What a client waits to read before it sends its next segment.
#[derive(Clone, Copy)]
enum Wait {
    Ready(usize),
    CopyIn,
    /// A `CommandComplete` (after a `Flush`, no `ReadyForQuery` comes).
    Complete,
    Nothing,
}

struct Client {
    kind: Kind,
    segments: VecDeque<(Vec<u8>, Wait)>,
    sending: Vec<u8>,
    sent: usize,
    wait: Wait,
    readbuf: BytesMut,
    finished: bool,
    /// The step it starts sending at, and what it has sent and read.
    start: u64,
    total: usize,
    read: usize,
}

impl Client {
    fn new(kind: Kind, rng: &mut Rng, id: usize) -> Client {
        let mut segments = VecDeque::new();
        match kind {
            Kind::Normal | Kind::Slow => {
                for t in 0..(2 + rng.below(4)) {
                    let name = format!("s{id}_{t}");
                    match rng.below(9) {
                        0 => segments.push_back((q("SELECT 1"), Wait::Ready(1))),
                        1 => {
                            segments.push_back(([p(&name, "SELECT $1"), m(b'D', &[b"S", name.as_bytes(), b"\0"]), s()].concat(), Wait::Ready(1)));
                            segments.push_back(([b(&name, 8), e(), s()].concat(), Wait::Ready(1)));
                            segments.push_back(([close(&name), s()].concat(), Wait::Ready(1)));
                        }
                        2 => {
                            segments.push_back((q("BEGIN"), Wait::Ready(1)));
                            segments.push_back((q("SELECT 1"), Wait::Ready(1)));
                            segments.push_back((q("COMMIT"), Wait::Ready(1)));
                        }
                        3 => segments.push_back(([p("", "INSERT $1"), b("", 300 * 1024), e(), s()].concat(), Wait::Ready(1))),
                        4 => {
                            let mut batch = p("", "INSERT $1");
                            for _ in 0..2000 {
                                batch.extend(b("", 8));
                                batch.extend(e());
                            }
                            batch.extend(s());
                            segments.push_back((batch, Wait::Ready(1)));
                        }
                        5 => {
                            segments.push_back((q("COPY t FROM STDIN"), Wait::CopyIn));
                            segments.push_back(([data(200 * 1024), s(), data(200 * 1024), m(b'c', &[])].concat(), Wait::Ready(1)));
                        }
                        6 => segments.push_back((q("SELECT ERR"), Wait::Ready(1))),
                        // A Flush, its answers read before the Sync (Postgres keeps them till one).
                        8 if rng.chance(50) => {
                            segments.push_back(([p("", "SELECT $1"), b("", 8), e(), m(b'H', &[])].concat(), Wait::Complete));
                            segments.push_back((s(), Wait::Ready(1)));
                        }
                        7 => {
                            segments.push_back((q("BEGIN"), Wait::Ready(1)));
                            let mut churn = Vec::new();
                            for i in 0..50 {
                                churn.extend(p("a", &format!("SELECT {i}, '{}'", "y".repeat(4096))));
                                churn.extend(close("a"));
                            }
                            churn.extend(s());
                            segments.push_back((churn, Wait::Ready(1)));
                            segments.push_back((q("COMMIT"), Wait::Ready(1)));
                        }
                        _ => segments.push_back((q("SELECT BIG"), Wait::Ready(1))),
                    }
                }
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::NoRead => segments.push_back((q("SELECT BIG"), Wait::Nothing)),
            Kind::Idle => {}
            Kind::HalfParse => {
                let claim = (CONNECTION / 2 - 4096) as i32;
                segments.push_back(([&b"P"[..], &claim.to_be_bytes(), b"a\0"].concat(), Wait::Nothing));
            }
            Kind::Stall | Kind::Drop => {
                segments.push_back((q("BEGIN"), Wait::Ready(1)));
                let half = b("", 600 * 1024);
                segments.push_back(([p("", "INSERT $1"), half[..half.len() / 2].to_vec()].concat(), Wait::Nothing));
            }
            Kind::EagerCopy => {
                segments.push_back((q("BEGIN"), Wait::Ready(1)));
                segments.push_back(([q("COPY t FROM STDIN"), data(100), m(b'c', &[])].concat(), Wait::Ready(1)));
                segments.push_back(([p("", "INSERT $1"), b("", 8), e(), s()].concat(), Wait::Ready(1)));
                segments.push_back((q("COMMIT"), Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::Orm => {
                let sql = format!("SELECT $1 WHERE x IN ({})", "1,".repeat(20 * 1024));
                segments.push_back(([p("", &sql), m(b'D', &[b"S\0"]), s()].concat(), Wait::Ready(1)));
                segments.push_back(([b("", 8), e(), s()].concat(), Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::Unread => {
                let mut flood = Vec::new();
                for _ in 0..4000 {
                    flood.extend(b("zz", 0));
                    flood.extend(s());
                }
                segments.push_back((flood, Wait::Nothing));
            }
            Kind::LongClose => segments.push_back((close(&"n".repeat(MAX_NAME - 1)), Wait::Nothing)),
            Kind::Trickle => {
                let claim = (CONNECTION / 2 - 4096) as i32;
                segments.push_back(([&b"P"[..], &claim.to_be_bytes(), b"t\0"].concat(), Wait::Nothing));
                segments.push_back((vec![b'x'; CONNECTION / 2], Wait::Nothing));
            }
            Kind::Rebind => {
                let mut prepare = Vec::new();
                let mut bind = Vec::new();
                for i in 0..7 {
                    let name = format!("r{id}_{i}");
                    prepare.extend(p(&name, &format!("SELECT {i}, '{}'", "z".repeat(128 * 1024))));
                    bind.extend(b(&name, 8));
                    bind.extend(e());
                }
                prepare.extend(s());
                bind.extend(s());
                // A large result first, never read: the backend stops reading the re-Parses.
                let bind = [q("SELECT BIG"), bind].concat();
                segments.push_back((prepare, Wait::Ready(1)));
                segments.push_back((bind, Wait::Nothing));
            }
            Kind::BigOrm => {
                let sql = format!("INSERT INTO t VALUES {}", "(1),".repeat(1536 * 1024 / 4));
                segments.push_back(([p("", &sql), b("", 8), e(), s()].concat(), Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::Busy => {
                segments.push_back((q("BEGIN"), Wait::Ready(1)));
                segments.push_back(([p("", "UPDATE t SET x = $1 -- SLOW"), b("", 8), e(), b("", 600 * 1024), e(), s()].concat(), Wait::Ready(1)));
                segments.push_back((q("COMMIT"), Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::Exact => {
                // 5,458 ReadyForQuery (6 bytes) and 4 CloseComplete (5): 32,768.
                let mut both = Vec::new();
                for _ in 0..5458 {
                    both.extend(s());
                }
                for _ in 0..4 {
                    both.extend(close(""));
                }
                segments.push_back((both, Wait::Nothing));
            }
            Kind::Steady => {
                let name = format!("steady{id}");
                segments.push_back(([p(&name, &format!("SELECT $1, '{}'", "s".repeat(24 * 1024))), s()].concat(), Wait::Ready(1)));
                segments.push_back(([b(&name, 8), e(), s()].concat(), Wait::Ready(1)));
                segments.push_back((q("BEGIN"), Wait::Ready(1)));
                segments.push_back((q(&format!("SELECT '{}'", "t".repeat(24 * 1024))), Wait::Ready(1)));
                segments.push_back((q("COMMIT"), Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::PartRead => {
                let mut flood = Vec::new();
                for _ in 0..4000 {
                    flood.extend(b("zz", 0));
                    flood.extend(s());
                }
                segments.push_back((flood, Wait::Nothing));
            }
            Kind::ExtCopy => {
                for _ in 0..2 {
                    segments.push_back(([p("", "COPY t FROM STDIN"), b("", 0), e(), s()].concat(), Wait::CopyIn));
                    segments.push_back(([data(100), m(b'c', &[]), s()].concat(), Wait::Ready(1)));
                }
                segments.push_back((q("SELECT 1"), Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::Psycopg => {
                for tx in [false, true] {
                    let name = format!("_pg3_{id}");
                    if tx {
                        segments.push_back((q("BEGIN"), Wait::Ready(1)));
                    }
                    segments.push_back(([p(&name, "SELECT $1"), b(&name, 8), e(), s()].concat(), Wait::Ready(1)));
                    segments.push_back((q(&format!("DEALLOCATE {name}")), Wait::Ready(1)));
                    segments.push_back(([p(&name, "SELECT $1 + 1"), b(&name, 8), e(), s()].concat(), Wait::Ready(1)));
                    segments.push_back((q(&format!("deallocate prepare \"{name}\";")), Wait::Ready(1)));
                    if tx {
                        segments.push_back((q("COMMIT"), Wait::Ready(1)));
                    }
                }
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
        }
        // Those that leave something behind arrive one by one, so what they leave adds up.
        let start = if matches!(kind, Kind::Exact | Kind::LongClose) { rng.below(300) } else { 0 };
        Client { kind, segments, sending: Vec::new(), sent: 0, wait: Wait::Nothing, readbuf: BytesMut::new(), finished: false, start, total: 0, read: 0 }
    }

    /// Bytes it has ready to send now.
    fn pending(&mut self) -> &[u8] {
        if self.sent == self.sending.len() && matches!(self.wait, Wait::Nothing) {
            if let Some((bytes, wait)) = self.segments.pop_front() {
                self.sending = bytes;
                self.sent = 0;
                self.wait = wait;
            } else if good(self.kind) {
                self.finished = true;
            }
        }
        &self.sending[self.sent..]
    }

    fn reads(&self) -> Option<usize> {
        let sending = self.sent < self.sending.len() || !self.segments.is_empty();
        match self.kind {
            Kind::NoRead | Kind::Unread => None,
            Kind::PartRead if self.read >= 20 * 1024 => None,
            Kind::PartRead => Some(20 * 1024 - self.read),
            Kind::Rebind if self.segments.is_empty() && self.total > 0 => None,
            Kind::Exact if sending || self.total == 0 => None,
            Kind::Slow => Some(2048),
            _ => Some(usize::MAX),
        }
    }

    fn take(&mut self, bytes: &[u8]) {
        self.read += bytes.len();
        self.readbuf.extend_from_slice(bytes);
        while complete(&self.readbuf) {
            let (tag, len) = header(&self.readbuf).unwrap();
            self.readbuf.advance(5 + len as usize);
            match (self.wait, tag) {
                (Wait::Ready(1), b'Z') | (Wait::CopyIn, b'G') | (Wait::Complete, b'C' | b'E') => self.wait = Wait::Nothing,
                (Wait::Ready(n), b'Z') => self.wait = Wait::Ready(n - 1),
                _ => {}
            }
        }
    }
}

struct Conn {
    /// Its tag in the counting allocator.
    id: usize,
    relay: Option<Relay>,
    client: Client,
    model: Model,
    /// Steps since bytes last moved, the next retry, and how long it's been held with no timer
    /// though the backend owes nothing.
    quiet: u64,
    retry_at: u64,
    unowed: u64,
    ended: Option<String>,
    /// The branches its loop armed last.
    plan: Option<Plan>,
}

fn run(seed: u64, mixes: &[(Kind, usize)]) {
    run_from(seed, mixes, 0)
}

/// [`run`], the well-behaved starting at step `later` (the others in place first).
fn run_from(seed: u64, mixes: &[(Kind, usize)], later: u64) {
    let mut rng = Rng(seed);
    let budget = Budget::new(ENDPOINT);
    let mut conns: Vec<Conn> = Vec::new();
    counting::reset(mixes.iter().map(|(_, n)| n).sum::<usize>() + 1);
    for &(kind, n) in mixes {
        for _ in 0..n {
            let id = conns.len();
            let mut client = Client::new(kind, &mut rng, id);
            if good(kind) {
                client.start = later;
            }
            let tag = Tag::set(id + 1);
            let relay = Some(Relay::new(1000, Ledger::new(budget.clone(), CONNECTION)));
            drop(tag);
            conns.push(Conn {
                id: id + 1,
                relay,
                client,
                model: Model::new(),
                quiet: 0,
                retry_at: 0,
                unowed: 0,
                ended: None,
                plan: None,
            });
        }
    }
    // Clients start in a shuffled order.
    for i in (1..conns.len()).rev() {
        conns.swap(i, rng.below(i as u64 + 1) as usize);
    }
    for now in 0..STEPS {
        let mut total = 0;
        let mut held = 0;
        for c in conns.iter_mut() {
            if c.ended.is_some() {
                continue;
            }
            step(c, now, &mut rng);
            if let Some(r) = c.relay.as_ref() {
                let held_now = r.held.is_some();
                held += usize::from(held_now);
                // What it allocated (review 7: not its buffers' `capacity()`, which an `advance`
                // makes less than the allocation, nor texts per clone, which share one).
                let mine = counting::live(c.id);
                assert!(
                    mine <= CONNECTION + BACKEND_OVERSHOOT * usize::from(held_now) + FIXED,
                    "seed {seed} step {now}: a {:?} connection holds {mine} bytes (invariant A)",
                    c.client.kind
                );
                total += mine;
            }
        }
        assert!(total <= ENDPOINT + held * BACKEND_OVERSHOOT + conns.len() * FIXED, "seed {seed} step {now}: the endpoint holds {total} bytes with {held} backends held, its budget says {} (invariant A)", budget.used());
        if now % 200 == 0 && std::env::var("ROLL_SIM_DEBUG").is_ok() {
            let open = conns.iter().filter(|c| c.ended.is_none()).count();
            let good_left = conns.iter().filter(|c| good(c.client.kind) && !c.client.finished && c.ended.is_none()).count();
            eprintln!("DEBUG step {now}: budget {} open {open} good left {good_left}", budget.used());
        }
        if conns.iter().filter(|c| good(c.client.kind)).all(|c| c.client.finished || c.ended.is_some()) {
            break;
        }
    }
    for c in &conns {
        if good(c.client.kind) {
            assert!(c.ended.is_none() || c.client.finished, "seed {seed}: a {:?} client was ended: {:?} (endpoint budget used {} of {ENDPOINT})", c.client.kind, c.ended, budget.used());
            assert!(c.client.finished, "seed {seed}: a {:?} client never completed (liveness; endpoint budget used {} of {ENDPOINT})", c.client.kind, budget.used());
        }
    }
}

/// One step of one connection. As in `pooled.rs`'s loop, a connection does anything only when
/// one of the branches its last plan armed is ready (bytes to read with room, bytes to write, the
/// idle timer due, a retry due); then it moves what's ready and takes the loop's top: handle what
/// arrived, release or acquire, plan again. With nothing ready it sleeps, as the real one would.
fn step(c: &mut Conn, now: u64, rng: &mut Rng) {
    let _tag = Tag::set(c.id);
    let r = c.relay.as_mut().unwrap();
    // A write to the backend wakes the loop (`BackendWrote`).
    let mut wrote = 0;
    if let Some(h) = r.held.as_mut() {
        // Postgres' socket takes what fits, and Postgres reads the message it's in whole into its
        // own buffer, whatever its size, unless it's blocked writing its answers (or busy). The
        // loop's write advances `bout`, as here.
        let mut room = SOCKET.saturating_sub(c.model.recv.len());
        if c.model.out.len() < 64 * 1024
            && c.model.pause == 0
            && let Some((_, len)) = header(&c.model.recv)
        {
            room = room.max((5 + len.max(0) as usize).saturating_sub(c.model.recv.len()));
        }
        wrote = h.bout.len().min(room);
        untagged(|| c.model.recv.extend_from_slice(&h.bout[..wrote]));
        r.backend_wrote(wrote);
        untagged(|| c.model.run(rng));
    }
    let mut moved = r.moved(wrote);
    let wrote = wrote > 0;
    let first = c.plan.is_none();
    let plan = c.plan.unwrap_or(Plan { client: 0, backend: 0, timer: false, retry: false });
    let active = now >= c.client.start;
    // A trickle sends its header at once, then a byte just inside the idle limit, every time; a
    // steady sender 1 KiB every 5 s (the idle limit is 60).
    let drip = c.client.kind == Kind::Trickle && c.client.total >= 7;
    let steady = c.client.kind == Kind::Steady;
    let paced = (!drip || now.is_multiple_of(IDLE - 10)) && (!steady || now.is_multiple_of(IDLE / 12));
    let client_ready = active && plan.client > 0 && !c.client.pending().is_empty() && paced;
    let client_gone = c.client.kind == Kind::Drop && c.client.segments.is_empty() && c.client.sent == c.client.sending.len();
    let cout_ready = !r.cout.is_empty() && c.client.reads().is_some();
    let backend_ready = r.held.is_some() && plan.backend > 0 && !c.model.out.is_empty();
    let timer_due = plan.timer && c.quiet >= IDLE;
    let retry_due = plan.retry && now >= c.retry_at;
    if client_gone && c.client.sent > 0 {
        return end(c, None);
    }
    // `client_io` and `backend_io` reserve their room as their read is polled, whether or not
    // bytes come: always when nothing else is ready, half the time when another branch is
    // (`select!` polls in a random order and stops at the first ready one).
    let others = cout_ready || backend_ready;
    if plan.client > 0 && (client_ready || !others || rng.chance(50)) {
        r.cin.reserve(plan.client.min(READ_CHUNK));
    }
    if let Some(h) = r.held.as_mut()
        && plan.backend > 0
        && (backend_ready || !(client_ready || cout_ready) || rng.chance(50))
    {
        h.st.inbox.reserve(plan.backend.min(READ_CHUNK));
    }
    if client_ready {
        let room = plan.client.min(READ_CHUNK);
        let ready = c.client.pending();
        let n = ready.len().min(room).min(if drip { 1 } else if steady { 1024 } else { usize::MAX });
        r.cin.extend_from_slice(&ready[..n]);
        c.client.sent += n;
        c.client.total += n;
        moved |= r.client_read(n);
    }
    if cout_ready {
        let n = r.cout.len().min(c.client.reads().unwrap());
        untagged(|| c.client.take(&r.cout[..n]));
        r.client_wrote(n);
        moved |= r.moved(n);
    }
    if backend_ready {
        let h = r.held.as_mut().unwrap();
        let room = plan.backend.min(READ_CHUNK);
        let n = room.min(c.model.out.len());
        let got = untagged(|| c.model.out.split_to(n));
        h.st.inbox.extend_from_slice(&got);
        untagged(|| drop(got));
        moved |= r.moved(n);
    }
    // As `pooled.rs`: bytes moving either way start the idle clock again, an admitted message's
    // only every `AHEAD` of it.
    c.quiet = if moved { 0 } else { c.quiet + 1 };
    if timer_due {
        return end(c, Some(error_with("FATAL", "25P03", "idle")));
    }
    if !(first || wrote || client_ready || cout_ready || backend_ready || retry_due) {
        check_b(c, &plan);
        return;
    }
    // The loop's top, again after a release or an acquire (an acquire completes at once here).
    for _ in 0..3 {
        let flow = match r.client() {
            Ok(f) => f,
            Err(Close(m)) => return end(c, m),
        };
        if let Err(Close(m)) = r.backend() {
            return end(c, m);
        }
        if r.releasable() {
            r.detach();
            c.model = Model::new();
        } else if flow == Flow::NeedBackend && r.held.is_none() {
            r.attach(BackendState::default());
        } else {
            break;
        }
    }
    let plan = r.plan();
    if plan.retry {
        c.retry_at = now + RETRY;
    }
    c.plan = Some(plan);
    check_b(c, &plan);
}

/// Invariant B: no timer means the backend owes something (within the limit: the model may be
/// working through a pause or a large result).
fn check_b(c: &mut Conn, plan: &Plan) {
    let Some(h) = c.relay.as_ref().and_then(|r| r.held.as_ref()) else {
        c.unowed = 0;
        return;
    };
    if !plan.timer && !c.model.owes() && h.bout.is_empty() && !complete(&h.st.inbox) {
        c.unowed += 1;
        let pending: Vec<_> = h
            .pending
            .iter()
            .map(|i| match i {
                Item::Parse(_) => "Parse",
                Item::Sync(_) => "Sync",
                Item::Query(_) => "Query",
                Item::Execute(true, _) => "Execute(flushed)",
                Item::Execute(..) => "Execute",
                Item::Setup => "Setup",
                Item::Answer(_) => "Answer",
            })
            .collect();
        assert!(
            c.unowed < 2 * IDLE,
            "a {:?} client's backend is held with no timer though nothing is owed (invariant B): owed {pending:?}, copy {:?}, unflushed {} bytes, received {} bytes",
            c.client.kind,
            h.copy_end,
            c.model.unflushed.len(),
            c.model.recv.len()
        );
    } else {
        c.unowed = 0;
    }
}

fn end(c: &mut Conn, last: Option<BytesMut>) {
    // A client that sent everything, Terminate last, is done.
    if last.is_none() && c.client.segments.is_empty() && c.client.sent == c.client.sending.len() && good(c.client.kind) {
        c.client.finished = true;
    }
    c.ended = Some(last.map(|m| crate::protocol::error_fields(&m[5..]).0).unwrap_or_default());
    c.relay = None;
}

/// The well-behaved, who must complete.
const GOOD: [(Kind, usize); 2] = [(Kind::Normal, 12), (Kind::Slow, 4)];

/// Each kind of misbehaviour beside the well-behaved, then all of them at once, on several seeds.
#[test]
fn clients_misbehaving_on_one_endpoint_never_break_the_invariants() {
    let scenarios: [(&str, Vec<(Kind, usize)>); 5] = [
        ("clients that never read a large result", vec![(Kind::NoRead, 3)]),
        ("idle clients", vec![(Kind::Idle, 400)]),
        ("half-sent named Parses", vec![(Kind::HalfParse, 8)]),
        ("stalls and drops mid-message", vec![(Kind::Stall, 3), (Kind::Drop, 3)]),
        ("all at once", vec![(Kind::NoRead, 3), (Kind::Idle, 160), (Kind::HalfParse, 8), (Kind::Stall, 3), (Kind::Drop, 3)]),
    ];
    let filter = std::env::var("ROLL_SIM").ok();
    for (name, bad) in scenarios {
        if filter.as_deref().is_some_and(|f| !name.contains(f)) {
            continue;
        }
        for seed in seed_list(3) {
            let mix: Vec<_> = GOOD.iter().copied().chain(bad.iter().copied()).collect();
            if let Err(e) = std::panic::catch_unwind(|| run(seed, &mix)) {
                let why = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                panic!("{name}: {why}");
            }
        }
    }
}

/// One scenario on three seeds, its name on a failure.
fn scenario(name: &str, mix: &[(Kind, usize)], later: u64) {
    seeds(name, mix, later, 3)
}

/// The seeds a scenario runs on: three fixed ones, or `ROLL_SIM_SEEDS=<n>` more for a sweep.
fn seed_list(n: usize) -> Vec<u64> {
    match std::env::var("ROLL_SIM_SEEDS").ok().and_then(|v| v.parse::<u64>().ok()) {
        Some(sweep) => (1..=sweep).map(|i| i.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1).collect(),
        None => [0x5eed_1234_u64, 0xdead_beef, 0x0bad_cafe].into_iter().take(n).collect(),
    }
}

fn seeds(name: &str, mix: &[(Kind, usize)], later: u64, n: usize) {
    for seed in seed_list(n) {
        if let Err(e) = std::panic::catch_unwind(|| run_from(seed, mix, later)) {
            let why = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            panic!("{name}: {why}");
        }
    }
}

/// Review 7: an unnamed statement over [`AHEAD`] prepared with `Describe`/`Sync` and bound after
/// a release (pgx's describe-exec, asyncpg with no statement cache) is carried to the next
/// backend.
#[test]
fn a_carried_unnamed_statement_completes() {
    scenario("unnamed statements bound after a release", &[(Kind::Orm, 8)], 0);
}

/// Review 7, finding 1: pgx's `CopyFrom` writes `CopyData` and `CopyDone` before the
/// `CopyInResponse` comes back; in a transaction, a statement and `COMMIT` must still work.
#[test]
fn pgx_copy_from_in_a_transaction_completes() {
    scenario("pgx CopyFrom in a transaction", &[(Kind::EagerCopy, 4)], 0);
}

/// Review 7: an unnamed statement too large to keep passes through, bound in its own pipeline.
#[test]
fn a_statement_too_large_to_keep_passes_through() {
    scenario("a 1.5 MiB unnamed statement", &[(Kind::BigOrm, 1)], 0);
}

/// Review 7, finding 4: Postgres busy past the idle limit on a statement the client pipelined,
/// with the rest of the pipeline queued behind it, isn't the client idling.
#[test]
fn a_busy_backend_isnt_an_idle_client() {
    scenario("a pipeline queued behind a slow statement", &[(Kind::Busy, 4)], 0);
}

/// Review 7, finding 2: no-backend answers a client doesn't read stay within the budget and don't
/// stop the well-behaved.
#[test]
fn unread_answers_with_no_backend_dont_starve_the_endpoint() {
    scenario("errors never read", &[(Kind::Normal, 12), (Kind::Unread, 130)], 30);
}

/// Review 7, finding 3: a buffer emptied to its end is still counted while its client sits idle.
#[test]
fn an_emptied_buffer_is_counted() {
    // 400 connections each: one seed.
    seeds("answers read to the end of their buffer, then idle", &[(Kind::Orm, 2), (Kind::Exact, 400)], 400, 1);
    seeds("long Close names, then idle", &[(Kind::Orm, 2), (Kind::LongClose, 400)], 400, 1);
}

/// Review 7, finding 4: a statement trickled in can't hold the admissions' share past the idle
/// limit, and the well-behaved waiting on it aren't ended for the proxy's own backpressure.
#[test]
fn a_trickled_statement_doesnt_end_the_others() {
    scenario("trickled statements", &[(Kind::Orm, 6), (Kind::Trickle, 2)], 30);
}

/// Review 7, finding 6: a backend's re-`Parse`s of kept statements stay within the bound.
#[test]
fn re_prepared_statements_stay_in_the_bound() {
    scenario("everything rebound on a new backend that stops reading", &[(Kind::Normal, 4), (Kind::Rebind, 6)], 0);
}

/// The coordinator's condition on round 6: the cut of a half-sent message is an idle limit, not
/// one on the whole message; a slow but steady sender isn't cut, with a backend held or not.
#[test]
fn a_slow_steady_sender_isnt_cut() {
    scenario("1 KiB every 5 s", &[(Kind::Steady, 4)], 0);
}

/// What a client read of its output stays allocated, hidden from `capacity()`, until it's taken
/// back: clients that read part of their answers and stop.
#[test]
fn a_partly_read_buffer_is_counted() {
    scenario("answers read in part, then not", &[(Kind::Normal, 12), (Kind::PartRead, 130)], 30);
}

/// COPY in the extended protocol (libpq, tokio-postgres) and psycopg 3's SQL `DEALLOCATE`s.
#[test]
fn drivers_copies_and_deallocates_complete() {
    scenario("extended-protocol COPY, psycopg's DEALLOCATE", &[(Kind::ExtCopy, 4), (Kind::Psycopg, 4), (Kind::Normal, 4)], 0);
}

