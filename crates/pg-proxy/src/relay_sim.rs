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
//! - liveness: every client that reads normally completes, whatever the others do;
//! - answers (review 8): the backend model checks statement names as Postgres does (`26000` for
//!   one it doesn't have, `42P05` for one it has, the unnamed one dropped by a simple query), so a
//!   well-behaved client given an answer Postgres directly wouldn't give fails the run.
//!
//! Review 8 also models a pool of a given size (clients wait their turn, cut after 30 s), and a
//! copy-in that fails on a row while the client is still sending.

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
/// Review 8: how long a client waits for a backend of a full pool (30 s against the idle limit's 60).
const WAIT: u64 = IDLE / 2;
/// Review 9: the most a connection with no backend should buffer of the proxy's own answers
/// (proposed; uncharged and untimed, it's what each of an endpoint's clients can hold for good).
const NO_BACKEND_ANSWERS: usize = 2 * AHEAD;
/// Review 9: the settings Postgres 18 reports at login, as a client is told them.
const REPORTED: [(&str, &str); 15] = [
    ("application_name", "app"),
    ("client_encoding", "UTF8"),
    ("DateStyle", "ISO, MDY"),
    ("default_transaction_read_only", "off"),
    ("in_hot_standby", "off"),
    ("integer_datetimes", "on"),
    ("IntervalStyle", "postgres"),
    ("is_superuser", "off"),
    ("scram_iterations", "4096"),
    ("search_path", "\"$user\", public"),
    ("server_encoding", "UTF8"),
    ("server_version", "18.1"),
    ("session_authorization", "app"),
    ("standard_conforming_strings", "on"),
    ("TimeZone", "Etc/UTC"),
];
/// Review 9: until when a warm statement cache sits idle, connected, before its transaction.
const CACHE_IDLE: u64 = 15 * IDLE;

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
    err("42601")
}
fn err(code: &str) -> Vec<u8> {
    m(b'E', &[b"SERROR\0C", code.as_bytes(), b"\0Mno\0\0"])
}

/// The names at the start of a message's body (each ended by a 0).
fn names_of(body: &[u8], n: usize) -> Vec<&[u8]> {
    body.split(|&b| b == 0).take(n).collect()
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
    /// Review 8: the statements it has, as Postgres checks them. A `Bind` or `Describe` of one it
    /// doesn't have is `26000`, a `Parse` of a name it has `42P05`, a simple query drops the
    /// unnamed one: so the relay's renaming and carrying is checked against what Postgres would say.
    names: std::collections::HashSet<Vec<u8>>,
    unnamed: bool,
    /// Review 9: a `LOCKED` statement was analysed (it waits on its lock once).
    locked: bool,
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

    /// An extended-protocol error: flushed at once, the rest skipped to the next `Sync`.
    fn refuse(&mut self, code: &str) {
        self.hold(&err(code));
        self.flush();
        self.skipping = true;
        self.fail();
    }

    /// Review 9: an error inside a transaction fails it, as Postgres does (status `E`: everything
    /// but its end is `25P02` until `ROLLBACK`, `COMMIT` or `ROLLBACK TO SAVEPOINT`).
    fn fail(&mut self) {
        if self.status == b'T' {
            self.status = b'E';
        }
    }

    fn has(&self, name: &[u8]) -> bool {
        if name.is_empty() { self.unnamed } else { self.names.contains(name) }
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
            // Review 9: a failed transaction answers anything but its end with 25P02.
            if self.status == b'E' && matches!(tag, b'P' | b'B' | b'D' | b'E') {
                self.refuse("25P02");
                continue;
            }
            match tag {
                b'Q' if self.status == b'E' => {
                    let sql = String::from_utf8_lossy(body);
                    self.unnamed = false;
                    if sql.contains("ROLLBACK TO") {
                        self.status = b'T';
                        self.out.extend_from_slice(&m(b'C', &[b"ROLLBACK\0"]));
                    } else if sql.contains("ROLLBACK") || sql.contains("COMMIT") {
                        self.status = b'I';
                        self.out.extend_from_slice(&m(b'C', &[b"ROLLBACK\0"]));
                    } else {
                        self.out.extend_from_slice(&err("25P02"));
                    }
                    self.out.extend_from_slice(&ready(self.status));
                }
                b'Q' => {
                    let sql = String::from_utf8_lossy(body);
                    // A simple query drops the unnamed statement.
                    self.unnamed = false;
                    if sql.contains("DEALLOCATE ALL") || sql.contains("DISCARD ALL") {
                        self.names.clear();
                        let tag = if sql.contains("DISCARD") { &b"DISCARD ALL\0"[..] } else { b"DEALLOCATE ALL\0" };
                        self.out.extend_from_slice(&m(b'C', &[tag]));
                        self.out.extend_from_slice(&ready(self.status));
                    } else if sql.contains("DEALLOCATE") {
                        // The relay answers a client's DEALLOCATE of its own statements itself:
                        // one reaching Postgres names none of them.
                        self.out.extend_from_slice(&m(b'E', &[b"SERROR\0C26000\0Mno such statement\0\0"]));
                        self.out.extend_from_slice(&ready(self.status));
                    } else if sql.contains("COPY") {
                        self.copy = true;
                        self.out.extend_from_slice(&m(b'G', &[&[0u8][..], &0i16.to_be_bytes()]));
                    } else if sql.contains("ERR") {
                        self.fail();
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
                // A failed unnamed Parse still drops the unnamed statement before it (postgres.c).
                // (Review 9: a cache's statements, prepared before, don't fail: `CACHE`.)
                b'P' if rng.chance(3) && !body.windows(4).any(|w| w == b"COPY") && !body.windows(5).any(|w| w == b"CACHE") => {
                    self.unnamed &= body.first() != Some(&0);
                    self.refuse("42601");
                }
                b'P' if body.first() != Some(&0) && self.names.contains(names_of(body, 1)[0]) => self.refuse("42P05"),
                // Review 9: parse analysis waiting on a lock: Postgres reads nothing for two idle
                // limits.
                b'P' if body.windows(6).any(|w| w == b"LOCKED") && self.pause == 0 && !self.locked => {
                    self.locked = true;
                    self.names.insert(names_of(body, 1)[0].to_vec());
                    self.hold(&message(b'1', &[]));
                    self.pause = 2 * IDLE;
                    return;
                }
                b'P' => {
                    self.slow = body.windows(4).any(|w| w == b"SLOW");
                    if body.first() == Some(&0) {
                        self.copy_stmt = body.windows(4).any(|w| w == b"COPY");
                        self.unnamed = true;
                    } else {
                        self.names.insert(names_of(body, 1)[0].to_vec());
                    }
                    self.hold(&message(b'1', &[]));
                }
                b'B' if !self.has(names_of(body, 2)[1]) => self.refuse("26000"),
                b'B' => self.hold(&message(b'2', &[])),
                b'D' if body.first() == Some(&b'S') && !self.has(names_of(&body[1..], 1)[0]) => self.refuse("26000"),
                b'D' => self.hold(&message(b'n', &[])),
                // Review 8: bad data in a copy-in fails it at once; an extended-protocol copy's error
                // then skips to the next Sync (the one after the client's end), as Postgres does.
                b'd' if self.copy && body.windows(3).any(|w| w == b"BAD") => {
                    self.copy = false;
                    if std::mem::take(&mut self.copy_ext) {
                        self.refuse("22P02");
                    } else {
                        self.fail();
                        self.out.extend_from_slice(&err("22P02"));
                        self.out.extend_from_slice(&ready(self.status));
                    }
                }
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
                b'C' => {
                    if body.first() == Some(&b'S') {
                        let name = names_of(&body[1..], 1)[0];
                        if name.is_empty() {
                            self.unnamed = false;
                        } else {
                            self.names.remove(name);
                        }
                    }
                    self.hold(&message(b'3', &[]));
                }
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
                    if tag == b'f' {
                        self.fail();
                    }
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
    /// Review 8. As `Unread`, but takes one segment's worth (1,448 bytes) of its answers just
    /// inside the idle limit, every time: the 60 s cut for answers not taken has no rate.
    SlowRead,
    /// Review 8. Keeps statements up to half its cap (a driver's statement cache), then idles:
    /// ordinary, and fills the endpoint's share for kept statements with a few of its kind.
    Keeper,
    /// Review 8. Three large results, read at 4 KiB a step: an ordinary consumer. Must complete.
    Stream,
    /// Review 8. In a transaction, an unnamed statement of 40 KiB (an ORM's `IN` list) bound in
    /// the same pipeline, then `COMMIT`. Must complete.
    HeldOrm,
    /// Review 8. libpq's or tokio-postgres' COPY in the extended protocol, inside a savepoint:
    /// the first fails on its first row while the client is still sending, the savepoint is
    /// rolled back, the COPY is sent again and succeeds, then a statement with arguments and
    /// `COMMIT`. Must complete.
    SavepointCopy,
    /// Review 8. `DEALLOCATE ALL`, then the same name prepared again and bound, in one pipeline
    /// (pgx's `DeallocateAll` then a statement, pipelined). Must complete with no error.
    PipeDeallocate,
    /// Review 8. A named statement of half its cap (two take the endpoint's share for
    /// admissions), sent 32 KiB every idle limit, the documented floor.
    Paced,
    /// Review 8. An unnamed statement of 200 KiB sent 16 KiB every 20 steps (12 s): 2.5 times the
    /// documented floor of 32 KiB a minute, but 150 s for the whole. Must complete.
    SlowBig,
    /// Review 9. A driver's warm statement cache (PgJDBC's, asyncpg's, pgx's): 200 named statements
    /// of 2 KiB prepared in one pipeline and bound; then, still connected and idle for a while (a
    /// pool's connection between requests), one more prepared and bound in a transaction.
    /// Ordinary; must complete.
    Cache,
    /// Review 9. As `Paced`, but one of the app's own clients (the well-behaved's role): the
    /// per-role split doesn't separate it from them.
    PacedApp,
    /// Review 9. A named `Parse`'s header claiming 30 KiB (under [`AHEAD`], so not admitted),
    /// then a byte just inside the idle limit, every time: its read's room is held for as long as
    /// it likes, from the share everyone's reads take.
    SmallTrickle,
    /// Review 9. pgx's batch preparing its statements (`Parse`/`Describe` for each, then `Sync`),
    /// the first of which Postgres takes more than the idle limit to analyse (a lock a migration
    /// holds on its table): Postgres reads nothing meanwhile, so the proxy stops reading the rest
    /// of the pipeline mid-message. Must complete, as directly.
    Locked,
    /// Review 9. With no backend, `Bind`s of a statement that doesn't exist with a 64 KiB name
    /// (the error the proxy writes names it), after small ones that bring its output just under
    /// [`AHEAD`]; never read. What the proxy keeps of its own answers for it, uncharged and
    /// untimed.
    FatAnswers,
    /// Review 10. `Cache`'s statements, the same texts, from another role on the endpoint (a
    /// migration or a reporting role): it binds them once and goes, while the app keeps them.
    CacheOther,
    /// Review 10. As `SmallTrickle`, but at the small-partial floor round 9 added: named `Parse`s
    /// of 30 KiB (under [`AHEAD`], so not admitted) sent 8 KiB every idle limit, just over a
    /// quarter of the message a minute, one after another.
    SmallPaced,
}

/// The clients that must complete.
fn good(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Normal
            | Kind::Slow
            | Kind::EagerCopy
            | Kind::Orm
            | Kind::BigOrm
            | Kind::Busy
            | Kind::Steady
            | Kind::ExtCopy
            | Kind::Psycopg
            | Kind::Stream
            | Kind::HeldOrm
            | Kind::SavepointCopy
            | Kind::PipeDeallocate
            | Kind::SlowBig
            | Kind::Cache
            | Kind::Locked
    )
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
    /// Review 8: the step now (for clients paced by the clock), whether it saw an error it caused
    /// (after which a missing statement is its own doing), and the first answer Postgres directly
    /// wouldn't have given it: a statement missing (`26000`) or already there (`42P05`).
    now: u64,
    failed: bool,
    wrong: Option<String>,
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
            Kind::SlowRead => {
                let mut flood = Vec::new();
                for _ in 0..4000 {
                    flood.extend(b("zz", 0));
                    flood.extend(s());
                }
                segments.push_back((flood, Wait::Nothing));
            }
            Kind::Keeper => {
                let mut prepare = Vec::new();
                for i in 0..7 {
                    prepare.extend(p(&format!("k{id}_{i}"), &format!("SELECT {i}, '{}'", "k".repeat(128 * 1024))));
                }
                prepare.extend(s());
                segments.push_back((prepare, Wait::Ready(1)));
            }
            Kind::Stream => {
                for _ in 0..3 {
                    segments.push_back((q("SELECT BIG"), Wait::Ready(1)));
                }
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::HeldOrm => {
                let sql = format!("SELECT $1 WHERE x IN ({})", "1,".repeat(20 * 1024));
                segments.push_back((q("BEGIN"), Wait::Ready(1)));
                segments.push_back(([p("", &sql), b("", 8), e(), s()].concat(), Wait::Ready(1)));
                segments.push_back((q("COMMIT"), Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::SavepointCopy => {
                segments.push_back((q("BEGIN"), Wait::Ready(1)));
                segments.push_back((q("SAVEPOINT a"), Wait::Ready(1)));
                segments.push_back(([p("", "COPY t FROM STDIN"), b("", 0), e(), s()].concat(), Wait::CopyIn));
                let mut rows = m(b'd', &[b"BAD\n"]);
                for _ in 0..3 {
                    rows.extend(data(200 * 1024));
                }
                segments.push_back(([rows, m(b'c', &[]), s()].concat(), Wait::Ready(1)));
                segments.push_back((q("ROLLBACK TO SAVEPOINT a"), Wait::Ready(1)));
                segments.push_back(([p("", "COPY t FROM STDIN"), b("", 0), e(), s()].concat(), Wait::CopyIn));
                segments.push_back(([data(100), m(b'c', &[]), s()].concat(), Wait::Ready(1)));
                // tokio-postgres' `execute` with arguments, then its `commit` (a simple query).
                segments.push_back(([p("", "INSERT $1"), b("", 8), e(), s()].concat(), Wait::Ready(1)));
                segments.push_back((q("COMMIT"), Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::Paced => {
                let size = CONNECTION / 2 - 4096;
                // The header and the name at once: the whole statement is admitted then.
                let name = format!("paced{id}");
                let msg = [p(&name, &"x".repeat(size - 32)), s()].concat();
                let head = 5 + name.len() + 1;
                segments.push_back((msg[..head].to_vec(), Wait::Nothing));
                segments.push_back((msg[head..].to_vec(), Wait::Ready(1)));
            }
            Kind::SlowBig => {
                let sql = format!("INSERT INTO t VALUES {}", "(1),".repeat(50 * 1024));
                segments.push_back(([p("", &sql), b("", 8), e(), s()].concat(), Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::Cache => {
                let mut prepare = Vec::new();
                let mut bind = Vec::new();
                for i in 0..200 {
                    let name = format!("c{id}_{i}");
                    prepare.extend(p(&name, &format!("SELECT {i}, '{}' WHERE x = $1 -- CACHE", "c".repeat(2048))));
                    if i % 20 == 0 {
                        bind.extend(b(&name, 8));
                        bind.extend(e());
                    }
                }
                prepare.extend(s());
                bind.extend(s());
                segments.push_back((prepare, Wait::Ready(1)));
                segments.push_back((bind, Wait::Ready(1)));
                let name = format!("c{id}_tx");
                segments.push_back((q("BEGIN"), Wait::Ready(1)));
                segments.push_back(([p(&name, &format!("UPDATE t SET y = '{}' WHERE x = $1 -- CACHE", "u".repeat(2048))), b(&name, 8), e(), s()].concat(), Wait::Ready(1)));
                segments.push_back((q("COMMIT"), Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::PacedApp => {
                let size = CONNECTION / 2 - 4096;
                let name = format!("pacedapp{id}");
                let msg = [p(&name, &"x".repeat(size - 32)), s()].concat();
                let head = 5 + name.len() + 1;
                segments.push_back((msg[..head].to_vec(), Wait::Nothing));
                segments.push_back((msg[head..].to_vec(), Wait::Ready(1)));
            }
            Kind::CacheOther => {
                let mut prepare = Vec::new();
                for i in 0..200 {
                    let name = format!("o{id}_{i}");
                    prepare.extend(p(&name, &format!("SELECT {i}, '{}' WHERE x = $1 -- CACHE", "c".repeat(2048))));
                    if i % 20 == 0 {
                        prepare.extend(b(&name, 8));
                        prepare.extend(e());
                    }
                }
                prepare.extend(s());
                segments.push_back((prepare, Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::SmallPaced => {
                for k in 0..6 {
                    let name = format!("sp{id}_{k}");
                    segments.push_back(([p(&name, &"q".repeat(30 * 1024 - name.len() - 16)), s()].concat(), Wait::Ready(1)));
                }
            }
            Kind::SmallTrickle => {
                let claim: i32 = 30 * 1024;
                segments.push_back(([&b"P"[..], &claim.to_be_bytes(), format!("st{id}\0").as_bytes()].concat(), Wait::Nothing));
                segments.push_back((vec![b'x'; 30 * 1024], Wait::Nothing));
            }
            Kind::Locked => {
                let mut batch = p(&format!("l{id}"), "SELECT * FROM locked -- LOCKED CACHE");
                for i in 0..200 {
                    let name = format!("l{id}_{i}");
                    batch.extend(p(&name, &format!("SELECT {i}, '{}' WHERE x = $1 -- CACHE", "l".repeat(2048))));
                    batch.extend(m(b'D', &[b"S", name.as_bytes(), b"\0"]));
                }
                batch.extend(s());
                segments.push_back((batch, Wait::Ready(1)));
                segments.push_back((m(b'X', &[]), Wait::Nothing));
            }
            Kind::FatAnswers => {
                // 436 small errors and their ReadyForQuery: 32,700 bytes, just under AHEAD.
                let mut flood = Vec::new();
                for _ in 0..436 {
                    flood.extend(b("zz", 0));
                    flood.extend(s());
                }
                for _ in 0..4 {
                    flood.extend(b(&"n".repeat(MAX_NAME - 1), 0));
                    flood.extend(s());
                }
                segments.push_back((flood, Wait::Nothing));
            }
            Kind::PipeDeallocate => {
                let name = format!("pd{id}");
                segments.push_back(([p(&name, "SELECT 1"), s()].concat(), Wait::Ready(1)));
                segments.push_back(([q("DEALLOCATE ALL"), p(&name, "SELECT 2"), b(&name, 8), e(), s()].concat(), Wait::Ready(2)));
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
        let start = if matches!(kind, Kind::Exact | Kind::LongClose) {
            rng.below(300)
        } else {
            0
        };
        Client { kind, segments, sending: Vec::new(), sent: 0, wait: Wait::Nothing, readbuf: BytesMut::new(), finished: false, start, total: 0, read: 0, now: 0, failed: false, wrong: None }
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
            Kind::NoRead | Kind::Unread | Kind::FatAnswers => None,
            Kind::SlowRead if self.now.is_multiple_of(IDLE - 10) => Some(1448),
            Kind::SlowRead => None,
            Kind::Stream => Some(4096),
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
            if tag == b'E' {
                let (code, _) = crate::protocol::error_fields(&self.readbuf[5..5 + len as usize]);
                match code.as_str() {
                    "42601" | "22P02" => self.failed = true,
                    "26000" | "42P05" if !self.failed && self.wrong.is_none() => self.wrong = Some(code),
                    _ => {}
                }
            }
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
    /// Review 8: since when it has waited for a backend of a full pool.
    acquiring: Option<u64>,
    /// Review 9: the backend it holds was given nothing yet since it was attached.
    unused: bool,
}

/// Review 8: the endpoint's pool, backends handed out in the order clients asked (as
/// `Pooler::take`'s waiters), a wait cut after [`WAIT`].
struct Pool {
    size: usize,
    used: usize,
    queue: VecDeque<usize>,
}

impl Pool {
    /// Whether connection `id` may take a backend now: one is free for it, the clients before it
    /// in the queue served first.
    fn may_take(&self, id: usize) -> bool {
        let ahead = self.queue.iter().position(|&q| q == id).unwrap_or(self.queue.len());
        self.used + ahead < self.size
    }
    fn take(&mut self, id: usize) {
        self.queue.retain(|&q| q != id);
        self.used += 1;
    }
}

fn run(seed: u64, mixes: &[(Kind, usize)]) {
    run_from(seed, mixes, 0)
}

/// [`run`], the well-behaved starting at step `later` (the others in place first).
fn run_from(seed: u64, mixes: &[(Kind, usize)], later: u64) {
    run_pool(seed, mixes, later, usize::MAX, STEPS)
}

/// [`run_from`] with a pool of `size` backends, the well-behaved done by step `steps`.
fn run_pool(seed: u64, mixes: &[(Kind, usize)], later: u64, size: usize, steps: u64) {
    let mut pool = Pool { size, used: 0, queue: VecDeque::new() };
    let mut rng = Rng(seed);
    let budget = Budget::new(ENDPOINT);
    let mut conns: Vec<Conn> = Vec::new();
    counting::reset(mixes.iter().map(|(_, n)| n).sum::<usize>() + 1);
    for &(kind, n) in mixes {
        for _ in 0..n {
            let id = conns.len();
            let mut client = Client::new(kind, &mut rng, id);
            // (Review 9: warm caches are there before the others start.)
            if good(kind) && kind != Kind::Cache {
                client.start = later;
            }
            let tag = Tag::set(id + 1);
            // The well-behaved are one role, each kind of misbehaviour another (review 8: no role
            // takes more than half the admissions).
            let role = if good(kind) || kind == Kind::PacedApp { "app".to_string() } else { format!("{kind:?}") };
            let mut relay = Relay::new(1000, Ledger::new(budget.clone(), CONNECTION, &role));
            // Review 9: what a client is told at login (Postgres 18's reported settings), kept
            // and charged for as long as it's connected.
            for (k, v) in REPORTED {
                relay.seen.insert(k.to_string(), v.to_string());
            }
            let relay = Some(relay);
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
                acquiring: None,
                unused: false,
            });
        }
    }
    // Clients start in a shuffled order.
    for i in (1..conns.len()).rev() {
        conns.swap(i, rng.below(i as u64 + 1) as usize);
    }
    for now in 0..steps {
        let mut total = 0;
        let mut held = 0;
        for c in conns.iter_mut() {
            if c.ended.is_some() {
                continue;
            }
            step(c, now, &mut rng, &mut pool);
            if let Some(r) = c.relay.as_ref() {
                let held_now = r.held.is_some();
                held += usize::from(held_now);
                // What it allocated (review 7: not its buffers' `capacity()`, which an `advance`
                // makes less than the allocation, nor texts per clone, which share one).
                let mine = counting::live(c.id);
                assert!(
                    mine <= CONNECTION + ANSWERS + BACKEND_OVERSHOOT * usize::from(held_now) + FIXED,
                    "seed {seed} step {now}: a {:?} connection holds {mine} bytes (invariant A)",
                    c.client.kind
                );
                // Review 8 (the pg-engine coordinator's choice): what it buffers of answers is
                // capped, apart from the budget.
                assert!(r.answer_bytes() <= ANSWERS, "seed {seed} step {now}: a {:?} connection buffers {} bytes of answers", c.client.kind, r.answer_bytes());
                // Review 9: with no backend, what it buffers is the proxy's own answers, uncharged
                // and untimed (an endpoint's 10,000 clients hold this much each for as long as they
                // stay): proposed at most twice what's read ahead.
                if !held_now {
                    assert!(r.answer_bytes() <= NO_BACKEND_ANSWERS, "seed {seed} step {now}: a {:?} connection with no backend buffers {} bytes of the proxy's own answers", c.client.kind, r.answer_bytes());
                }
                total += mine;
            }
        }
        assert!(
            total <= ENDPOINT + budget.answers() + held * BACKEND_OVERSHOOT + conns.len() * FIXED,
            "seed {seed} step {now}: the endpoint holds {total} bytes with {held} backends held, its budget says {} and answers {} (invariant A)",
            budget.used(),
            budget.answers()
        );
        if now % 200 == 0 && std::env::var("ROLL_SIM_DEBUG").is_ok() {
            let open = conns.iter().filter(|c| c.ended.is_none()).count();
            let good_left = conns.iter().filter(|c| good(c.client.kind) && !c.client.finished && c.ended.is_none()).count();
            let kept: usize = conns.iter().filter_map(|c| c.relay.as_ref()).map(|r| r.ledger.kept()).sum();
            let ended: Vec<_> = conns.iter().filter_map(|c| c.ended.clone()).filter(|e| !e.is_empty()).collect();
            eprintln!("DEBUG step {now}: budget {} kept {kept} open {open} good left {good_left} ended {ended:?}", budget.used());
        }
        if conns.iter().filter(|c| good(c.client.kind)).all(|c| c.client.finished || c.ended.is_some()) {
            break;
        }
    }
    for c in &conns {
        // Slow readers are held back, never cut (the pg-engine coordinator's choice, review 8).
        if matches!(c.client.kind, Kind::SlowRead | Kind::PartRead) {
            assert!(c.ended.is_none(), "seed {seed}: a {:?} client was cut: {:?}", c.client.kind, c.ended);
        }
        if good(c.client.kind) {
            assert!(c.ended.is_none() || c.client.finished, "seed {seed}: a {:?} client was ended: {:?} (endpoint budget used {} of {ENDPOINT})", c.client.kind, c.ended, budget.used());
            assert!(c.client.finished, "seed {seed}: a {:?} client never completed (liveness; endpoint budget used {} of {ENDPOINT})", c.client.kind, budget.used());
            assert!(c.client.wrong.is_none(), "seed {seed}: a {:?} client was answered {:?}, which Postgres directly wouldn't (a wrong answer)", c.client.kind, c.client.wrong);
        }
    }
    // Review 10: once every connection has gone, the endpoint's budget is back to nothing: every
    // shared text's count reached zero, and every charge was given back exactly once.
    for c in conns.iter_mut() {
        c.relay = None;
    }
    assert_eq!(
        (budget.used(), budget.kept_bytes(), budget.shared_texts(), budget.answers()),
        (0, 0, 0, 0),
        "seed {seed}: the endpoint's budget (used, kept, shared texts, answers) once every connection went"
    );
}

/// One step of one connection. As in `pooled.rs`'s loop, a connection does anything only when
/// one of the branches its last plan armed is ready (bytes to read with room, bytes to write, the
/// idle timer due, a retry due); then it moves what's ready and takes the loop's top: handle what
/// arrived, release or acquire, plan again. With nothing ready it sleeps, as the real one would.
fn step(c: &mut Conn, now: u64, rng: &mut Rng, pool: &mut Pool) {
    c.client.now = now;
    if c.acquiring.is_some_and(|t| now >= t + WAIT) {
        return end(c, pool, Some(error_with("FATAL", "53300", "timed out waiting for a backend")));
    }
    let acquire_ready = c.acquiring.is_some() && pool.may_take(c.id);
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
    let plan = c.plan.unwrap_or(Plan { client: 0, backend: 0, timer: false, retry: false, restart: false });
    let active = now >= c.client.start;
    // A trickle sends its header at once, then a byte just inside the idle limit, every time; a
    // steady sender 1 KiB every 5 s (the idle limit is 60).
    let drip = matches!(c.client.kind, Kind::Trickle | Kind::SmallTrickle) && c.client.total >= 7;
    let steady = c.client.kind == Kind::Steady;
    // A paced statement sends 32 KiB (two reads) every idle limit, at the floor.
    let floor = matches!(c.client.kind, Kind::Paced | Kind::PacedApp) && c.client.total >= 12;
    let slow_big = c.client.kind == Kind::SlowBig;
    // Review 10: 8 KiB every idle limit, just over the small-partial floor.
    let small_paced = c.client.kind == Kind::SmallPaced;
    // A warm cache stays connected, idle, before its transaction (a pool's connection between
    // requests).
    let cache_idle = c.client.kind == Kind::Cache && c.client.segments.len() <= 4 && now < CACHE_IDLE;
    let paced = !cache_idle && (!drip || now.is_multiple_of(IDLE - 10)) && (!steady || now.is_multiple_of(IDLE / 12)) && (!floor || now % (IDLE - 10) < 2) && (!slow_big || now.is_multiple_of(20)) && (!small_paced || now.is_multiple_of(IDLE - 10));
    let client_ready = active && plan.client > 0 && !c.client.pending().is_empty() && paced;
    let client_gone = c.client.kind == Kind::Drop && c.client.segments.is_empty() && c.client.sent == c.client.sending.len();
    let cout_ready = !r.cout.is_empty() && c.client.reads().is_some();
    let backend_ready = r.held.is_some() && plan.backend > 0 && !c.model.out.is_empty();
    let timer_due = plan.timer && c.quiet >= IDLE;
    let retry_due = plan.retry && now >= c.retry_at;
    if client_gone && c.client.sent > 0 {
        return end(c, pool, None);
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
        let n = ready.len().min(room).min(if drip { 1 } else if steady { 1024 } else if small_paced { 8 * 1024 } else { usize::MAX });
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
        if std::env::var("ROLL_SIM_DEBUG").is_ok() {
            let h = r.held.as_ref();
            eprintln!("DEBUG25 {:?} step {now}: retry {} need {} cin {} cout {} waits_room {} kept {} pending {:?} bout {} model_recv {} model_out {} owes {}", c.client.kind, plan.retry, r.need, r.cin.len(), r.cout.len(), r.waits_room, r.ledger.kept(), h.map(|h| h.pending.len()), h.map(|h| h.bout.len()).unwrap_or(0), c.model.recv.len(), c.model.out.len(), r.backend_owes());
        }
        return end(c, pool, Some(error_with("FATAL", "25P03", "idle")));
    }
    if !(first || wrote || client_ready || cout_ready || backend_ready || retry_due || acquire_ready) {
        check_b(c, &plan);
        return;
    }
    // The loop's top, again after a release or an acquire (an acquire completes at once here).
    for _ in 0..3 {
        let flow = match r.client() {
            Ok(f) => f,
            Err(Close(m)) => return end(c, pool, m),
        };
        if let Err(Close(m)) = r.backend() {
            return end(c, pool, m);
        }
        if r.held.as_ref().is_some_and(|h| !h.bout.is_empty() || !h.pending.is_empty()) {
            c.unused = false;
        }
        if r.releasable() {
            // Review 9: a backend released before anything was sent to it is acquired again at
            // once by `pooled.rs`'s loop (the message that needed it is still there), each time
            // with a reset on Postgres, and nothing times the loop.
            assert!(
                !c.unused,
                "a {:?} client released the backend it needed before sending it anything (step {now}, waits for room {}): the loop acquires and releases backends with no pause and no timer",
                c.client.kind,
                r.waits_room
            );
            r.detach();
            pool.used -= 1;
            c.model = Model::new();
        } else if flow == Flow::NeedBackend && r.held.is_none() && pool.may_take(c.id) {
            pool.take(c.id);
            c.acquiring = None;
            c.unused = true;
            r.attach(BackendState::default());
        } else if flow == Flow::NeedBackend && r.held.is_none() {
            if c.acquiring.is_none() {
                c.acquiring = Some(now);
                pool.queue.push_back(c.id);
            }
            break;
        } else {
            break;
        }
    }
    let plan = r.plan();
    if plan.retry {
        c.retry_at = now + RETRY;
    }
    // As `pooled.rs`: the proxy reads the client again after waiting for room.
    if plan.restart {
        c.quiet = 0;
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
                Item::Query(..) => "Query",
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

fn end(c: &mut Conn, pool: &mut Pool, last: Option<BytesMut>) {
    if c.relay.as_ref().is_some_and(|r| r.held.is_some()) {
        pool.used -= 1;
    }
    pool.queue.retain(|&q| q != c.id);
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
    each_seed(name, n, |seed| run_from(seed, mix, later));
}

/// `f` on each seed of [`seed_list`]: the first failure is the test's. Review 9: in a sweep
/// (`ROLL_SIM_SEEDS`) every seed runs, and how many failed is printed (`SWEEP`).
fn each_seed(name: &str, n: usize, f: impl Fn(u64) + std::panic::RefUnwindSafe) {
    let list = seed_list(n);
    let sweep = std::env::var("ROLL_SIM_SEEDS").is_ok();
    let mut first = None;
    let mut failed = 0;
    for &seed in &list {
        if let Err(e) = std::panic::catch_unwind(|| f(seed)) {
            let why = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            failed += 1;
            first.get_or_insert(why);
            if !sweep {
                break;
            }
        }
    }
    if sweep {
        eprintln!("SWEEP {name}: {failed} of {} seeds fail", list.len());
    }
    if let Some(why) = first {
        panic!("{name}: {why}");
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


/// [`seeds`] with a pool of `size` backends.
fn pooled(name: &str, mix: &[(Kind, usize)], later: u64, size: usize) {
    each_seed(name, 3, |seed| run_pool(seed, mix, later, size, STEPS));
}

/// Review 8: clients with no backend that take a little of their answers just inside the idle
/// limit hold the endpoint's budget for as long as they like.
#[test]
fn slow_readers_with_no_backend_dont_starve_the_endpoint() {
    scenario("answers taken 1,448 bytes a minute", &[(Kind::Normal, 12), (Kind::SlowRead, 200)], 30);
}

/// Review 8: kept statements (drivers' caches) and ordinary consumers of large results, nothing
/// misbehaving: a transaction's 40 KiB statement must not be cut for want of room.
#[test]
fn ordinary_load_doesnt_end_a_transaction() {
    scenario("statement caches and large results", &[(Kind::Keeper, 6), (Kind::Stream, 24), (Kind::HeldOrm, 4), (Kind::Normal, 4)], 200);
}

/// Review 8: an extended-protocol COPY that fails while the client is still sending, rolled back
/// to a savepoint and sent again.
#[test]
fn a_copy_failed_in_a_savepoint_can_run_again() {
    scenario("COPY fails, ROLLBACK TO SAVEPOINT, COPY again", &[(Kind::SavepointCopy, 4)], 0);
}

/// Review 8: `DEALLOCATE ALL` pipelined with a `Parse` of a name it dropped.
#[test]
fn a_name_deallocated_in_a_pipeline_can_be_prepared_again() {
    scenario("DEALLOCATE ALL, then Parse and Bind of the same name", &[(Kind::PipeDeallocate, 4)], 0);
}

/// Review 8: more clients than backends wait their turn and complete (short transactions: on the
/// sim's clock a step is 0.6 s, so a large result takes minutes).
#[test]
fn clients_queue_for_a_small_pool() {
    pooled("24 clients, 8 backends", &[(Kind::Orm, 8), (Kind::Psycopg, 8), (Kind::ExtCopy, 4), (Kind::EagerCopy, 4)], 0, 8);
}

/// Review 8: clients that stop reading a large result hold their backends with no timer
/// (invariant B's exception: Postgres owes them), so a pool that size is theirs for good. As
/// directly (a session blocked writing to its client waits forever), and as PgBouncer; recorded,
/// not asserted to pass.
#[test]
#[ignore = "review 8, finding 5: a client that stops reading holds its backend with no timer"]
fn clients_that_stop_reading_dont_hold_the_pool() {
    pooled("4 non-readers, 4 backends", &[(Kind::Normal, 8), (Kind::NoRead, 4)], 30, 4);
}

/// Review 8: a statement over 32 KiB sent steadily at 2.5 times the documented floor (32 KiB a
/// minute) isn't cut.
#[test]
fn a_large_statement_above_the_floor_isnt_cut() {
    scenario("200 KiB at 16 KiB every 12 s", &[(Kind::SlowBig, 2)], 0);
}

/// Review 8: a statement admitted after waiting longer than the idle limit for room isn't cut as
/// it starts to arrive (the wait was the proxy's, not the client's).
#[test]
fn a_statement_admitted_after_a_long_wait_isnt_cut() {
    scenario("the share taken for a minute", &[(Kind::Orm, 6), (Kind::Paced, 2)], 5);
}

/// Review 8: with the two fixes above (the floor as documented, the clock started again after a
/// wait for room), two connections sending statements of half their cap at the floor hold the
/// endpoint's share for admissions for as long as their statements take (16 MiB at 32 KiB a
/// minute: eight and a half hours), and every statement over 32 KiB waits behind them. The
/// well-behaved must be done within five idle limits.
#[test]
fn a_statement_at_the_floor_doesnt_hold_the_admissions() {
    each_seed("two statements at the floor", 3, |seed| run_pool(seed, &[(Kind::Orm, 6), (Kind::Paced, 2)], 5, usize::MAX, 5 * IDLE));
}

/// Review 9: warm statement caches of ordinary drivers (200 statements of 2 KiB each, under
/// PgJDBC's default `preparedStatementCacheQueries` of 256 and its 5 MiB) fill the endpoint's
/// half for kept statements at about 9 connections here, 145 with the defaults (64 MiB at about
/// 450 KB each); the next connection's prepares are refused with `54000`, `FATAL` mid-pipeline or
/// in a transaction. Postgres directly takes them.
#[test]
fn warm_statement_caches_dont_refuse_others() {
    scenario("200 cached statements a connection, 12 connections", &[(Kind::Cache, 12)], 0);
}

/// Review 9: one of the app's own clients sending a statement of half its cap at the floor holds
/// the app's whole share of the admissions (one role: the per-role split doesn't separate it), so
/// the app's other clients' statements over 32 KiB wait behind it: with no backend for as long as
/// it takes (16 MiB at 32 KiB a minute: eight and a half hours), and in a transaction they're cut
/// with `25P03` after a minute. The well-behaved must be done within five idle limits.
#[test]
#[ignore = "review 9, finding 5: within one role the admissions' share is first come, first served; the pg-engine coordinator's to decide (docs/postgres/pooled-url.md)"]
fn one_slow_client_of_the_app_doesnt_hold_its_admissions() {
    each_seed("one of the app's own statements at the floor", 3, |seed| run_pool(seed, &[(Kind::Orm, 4), (Kind::HeldOrm, 4), (Kind::PacedApp, 1)], 5, usize::MAX, 5 * IDLE));
}

/// Review 9: Postgres taking longer than the idle limit over a `Parse` in the middle of a pipeline
/// (parse analysis waiting on a lock) reads nothing meanwhile; the proxy stops reading the client
/// with a message half in, and its timer runs as though the client were the one idling: `25P03`.
#[test]
fn a_pipeline_behind_a_parse_postgres_is_slow_over_isnt_cut() {
    scenario("a Parse analysed for two idle limits, a pipeline behind it", &[(Kind::Locked, 4)], 0);
}

/// Review 9: with no backend, a client that never reads keeps the proxy's own answers in rolld,
/// uncharged and untimed: up to what's read ahead plus one more answer, and an error naming a
/// 64 KiB statement name is 64 KiB.
#[test]
fn no_backend_answers_stay_small() {
    scenario("errors naming 64 KiB names, never read", &[(Kind::Normal, 12), (Kind::FatAnswers, 100)], 30);
}

/// Review 9: idle connections (each about 3 KiB, its 512-byte read taken past the budget's
/// reads' share) and warm statement caches under the kept half together fill the three quarters
/// reads and kept statements share: every new statement then waits for room (`Keep::Later`) with
/// no timer and nothing that frees it, and in a transaction it's cut with `25P03`.
#[test]
fn idle_clients_and_warm_caches_dont_stall_new_statements() {
    scenario("8 warm caches, 800 idle clients", &[(Kind::Cache, 8), (Kind::Idle, 800), (Kind::Normal, 8), (Kind::Orm, 4)], 300);
}

/// Review 9: partial messages under [`AHEAD`] aren't admitted, so no floor and no role's share
/// applies: a byte a minute keeps each one's read room, and enough of them fill the share
/// everyone's reads take. The well-behaved, of another role, must still complete.
#[test]
fn small_trickles_dont_starve_the_endpoint() {
    scenario("30 KiB statements a byte a minute", &[(Kind::Normal, 12), (Kind::Orm, 4), (Kind::SmallTrickle, 200)], 30);
}

/// Review 10: the app's warm caches and another role's, the same texts, stored once on the
/// endpoint: the other role's connections go while the app's keep them, and the app's must still
/// complete with their own statements (the end of every run checks the counts come back to zero).
#[test]
fn caches_of_two_roles_share_texts_and_give_them_back() {
    scenario("the same 200 statements in two roles", &[(Kind::Cache, 8), (Kind::CacheOther, 8), (Kind::Normal, 4)], 0);
}

/// Review 10: small partial messages at round 9's floor (a quarter of the message a minute),
/// from another role: 200 of them hold the reads' share as the 1-byte trickle did, at 8 KiB a
/// minute each. The well-behaved, of the app's role, must still complete.
#[test]
#[ignore = "review 10, finding B: fix before the flag goes on (docs/postgres/pooled-url.md)"]
fn small_partials_at_the_floor_dont_starve_other_roles() {
    scenario("30 KiB statements at a quarter a minute", &[(Kind::Normal, 12), (Kind::Orm, 4), (Kind::HeldOrm, 4), (Kind::SmallPaced, 200)], 30);
}
