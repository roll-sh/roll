//! An adversarial simulation of the pooled URL's relay: many clients on one endpoint, each
//! driving the real [`Relay`], [`Ledger`] and [`Budget`] the way `pooled.rs`'s loop does
//! ([`Relay::plan`]), against an in-memory backend that speaks enough of the protocol, on a mocked
//! clock. A connection moves only on an event that would wake the real loop (bytes to read with
//! room, bytes to write, a timer, a retry), so a wait nothing ends shows up as one.
//!
//! After every step it checks, by measurement rather than the ledger's own counts:
//! - invariant A: what each connection and the endpoint hold (buffer capacities, owed answers,
//!   kept texts) stays within the bound plus its stated overshoot;
//! - invariant B: a backend held with no timer is one the backend model owes something;
//! - liveness: every client that reads normally completes, whatever the others do.

use super::*;
use crate::pool::{Budget, Ledger};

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
/// everything here), with errors, pauses and results larger than any buffer.
#[derive(Default)]
struct Model {
    recv: BytesMut,
    out: BytesMut,
    skipping: bool,
    copy: bool,
    status: u8,
    /// Steps it answers nothing.
    pause: u64,
    /// Rows of a large result still to send, and their size.
    rows: usize,
    row: usize,
    /// Answers owed after `rows` (a `C` and maybe a `Z`).
    after: Vec<u8>,
}

impl Model {
    fn new() -> Model {
        Model { status: b'I', ..Default::default() }
    }

    /// Whether it owes the relay anything now or will without more input.
    fn owes(&self) -> bool {
        !self.out.is_empty() || self.rows > 0 || self.pause > 0 && complete(&self.recv)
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
                    if sql.contains("COPY") {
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
                b'P' if rng.chance(3) => {
                    self.out.extend_from_slice(&error());
                    self.skipping = true;
                }
                b'P' => self.out.extend_from_slice(&message(b'1', &[])),
                b'B' => self.out.extend_from_slice(&message(b'2', &[])),
                b'D' => self.out.extend_from_slice(&message(b'n', &[])),
                b'E' => {
                    self.out.extend_from_slice(&row(8));
                    self.out.extend_from_slice(&done());
                }
                b'C' => self.out.extend_from_slice(&message(b'3', &[])),
                b'S' if self.copy => {}
                b'S' => {
                    self.skipping = false;
                    self.out.extend_from_slice(&ready(self.status));
                }
                b'c' | b'f' if self.copy => {
                    self.copy = false;
                    self.out.extend_from_slice(&if tag == b'c' { m(b'C', &[b"COPY 1\0"]) } else { error() });
                    self.out.extend_from_slice(&ready(self.status));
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
}

/// What a client waits to read before it sends its next segment.
#[derive(Clone, Copy)]
enum Wait {
    Ready(usize),
    CopyIn,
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
        }
        Client { kind, segments, sending: Vec::new(), sent: 0, wait: Wait::Nothing, readbuf: BytesMut::new(), finished: false }
    }

    /// Bytes it has ready to send now.
    fn pending(&mut self) -> &[u8] {
        if self.sent == self.sending.len() && matches!(self.wait, Wait::Nothing) {
            if let Some((bytes, wait)) = self.segments.pop_front() {
                self.sending = bytes;
                self.sent = 0;
                self.wait = wait;
            } else if matches!(self.kind, Kind::Normal | Kind::Slow) {
                self.finished = true;
            }
        }
        &self.sending[self.sent..]
    }

    fn reads(&self) -> Option<usize> {
        match self.kind {
            Kind::NoRead => None,
            Kind::Slow => Some(2048),
            _ => Some(usize::MAX),
        }
    }

    fn take(&mut self, bytes: &[u8]) {
        self.readbuf.extend_from_slice(bytes);
        while complete(&self.readbuf) {
            let (tag, len) = header(&self.readbuf).unwrap();
            self.readbuf.advance(5 + len as usize);
            match (self.wait, tag) {
                (Wait::Ready(1), b'Z') | (Wait::CopyIn, b'G') => self.wait = Wait::Nothing,
                (Wait::Ready(n), b'Z') => self.wait = Wait::Ready(n - 1),
                _ => {}
            }
        }
    }
}

struct Conn {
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

/// What a connection holds, measured from its buffers and maps, not the ledger.
fn measured(r: &Relay) -> usize {
    let texts: usize = r.stmts.iter().map(|(k, v)| k.len() + v.len()).sum();
    let unnamed = if let Unnamed::Some(body) = &r.unnamed { body.len() } else { 0 };
    r.cin.capacity()
        + r.cout.capacity()
        + texts
        + unnamed
        + r.held.as_ref().map_or(0, |h| {
            let pending: usize = h.pending.iter().map(|i| if let Item::Parse(p) = i { p.body.len() } else { 0 }).sum();
            h.bout.capacity() + h.st.inbox.capacity() + h.pending.capacity() * ITEM_COST + pending
        })
}

fn run(seed: u64, mixes: &[(Kind, usize)]) {
    let mut rng = Rng(seed);
    let budget = Budget::new(ENDPOINT);
    let mut conns: Vec<Conn> = Vec::new();
    for &(kind, n) in mixes {
        for _ in 0..n {
            let id = conns.len();
            conns.push(Conn {
                relay: Some(Relay::new(1000, Ledger::new(budget.clone(), CONNECTION))),
                client: Client::new(kind, &mut rng, id),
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
                let mine = measured(r);
                assert!(
                    mine <= CONNECTION + BACKEND_OVERSHOOT * usize::from(held_now) + FIXED,
                    "seed {seed} step {now}: a {:?} connection holds {mine} bytes (invariant A)",
                    c.client.kind
                );
                total += mine;
            }
        }
        assert!(total <= ENDPOINT + held * BACKEND_OVERSHOOT + conns.len() * FIXED, "seed {seed} step {now}: the endpoint holds {total} bytes (invariant A)");
        if now % 200 == 0 && std::env::var("ROLL_SIM_DEBUG").is_ok() {
            let open = conns.iter().filter(|c| c.ended.is_none()).count();
            let good_left = conns.iter().filter(|c| matches!(c.client.kind, Kind::Normal | Kind::Slow) && !c.client.finished && c.ended.is_none()).count();
            eprintln!("DEBUG step {now}: budget {} open {open} good left {good_left}", budget.used());
        }
        if conns.iter().filter(|c| matches!(c.client.kind, Kind::Normal | Kind::Slow)).all(|c| c.client.finished || c.ended.is_some()) {
            break;
        }
    }
    for c in &conns {
        if matches!(c.client.kind, Kind::Normal | Kind::Slow) {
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
    let r = c.relay.as_mut().unwrap();
    if let Some(h) = r.held.as_mut() {
        c.model.recv.extend_from_slice(&h.bout);
        h.bout.clear();
        c.model.run(rng);
    }
    let first = c.plan.is_none();
    let plan = c.plan.unwrap_or(Plan { client: 0, backend: 0, timer: false, retry: false });
    let client_ready = plan.client > 0 && !c.client.pending().is_empty();
    let client_gone = c.client.kind == Kind::Drop && c.client.segments.is_empty() && c.client.sent == c.client.sending.len();
    let cout_ready = !r.cout.is_empty() && c.client.reads().is_some();
    let backend_ready = r.held.is_some() && plan.backend > 0 && !c.model.out.is_empty();
    let timer_due = plan.timer && c.quiet >= IDLE;
    let retry_due = plan.retry && now >= c.retry_at;
    let mut moved = false;
    if client_gone && c.client.sent > 0 {
        return end(c, None);
    }
    if client_ready {
        let room = plan.client.min(READ_CHUNK);
        let ready = c.client.pending();
        let n = ready.len().min(room);
        r.cin.reserve(room);
        r.cin.extend_from_slice(&ready[..n]);
        c.client.sent += n;
        moved = true;
    }
    if cout_ready {
        let n = r.cout.len().min(c.client.reads().unwrap());
        let got = r.cout.split_to(n);
        c.client.take(&got);
    }
    if backend_ready {
        let h = r.held.as_mut().unwrap();
        let room = plan.backend.min(READ_CHUNK);
        let n = room.min(c.model.out.len());
        h.st.inbox.reserve(room);
        h.st.inbox.extend_from_slice(&c.model.out.split_to(n));
        moved = true;
    }
    c.quiet = if moved { 0 } else { c.quiet + 1 };
    if timer_due {
        return end(c, Some(error_with("FATAL", "25P03", "idle")));
    }
    if !(first || client_ready || cout_ready || backend_ready || retry_due) {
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
        assert!(c.unowed < 2 * IDLE, "a {:?} client's backend is held with no timer though nothing is owed (invariant B)", c.client.kind);
    } else {
        c.unowed = 0;
    }
}

fn end(c: &mut Conn, last: Option<BytesMut>) {
    // A client that sent everything, Terminate last, is done.
    if last.is_none() && c.client.segments.is_empty() && c.client.sent == c.client.sending.len() && matches!(c.client.kind, Kind::Normal | Kind::Slow) {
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
        for seed in [0x5eed_1234_u64, 0xdead_beef, 0x0bad_cafe] {
            let mix: Vec<_> = GOOD.iter().copied().chain(bad.iter().copied()).collect();
            if let Err(e) = std::panic::catch_unwind(|| run(seed, &mix)) {
                let why = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                panic!("{name}: {why}");
            }
        }
    }
}
