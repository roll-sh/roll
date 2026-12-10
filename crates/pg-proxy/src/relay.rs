//! The pooled URL's message state machine (docs/postgres/pooled-url.md, decisions 3 and 5): what
//! a client sends and its backend answers, over byte buffers, with no I/O of its own.
//!
//! It reads message headers, and the few bodies it must: the names in `Parse`, `Bind`,
//! `Describe` and `Close` (statements are the proxy's own on each backend), and the backend's
//! `ReadyForQuery`, `CommandComplete`, `ParameterStatus` and `ParseComplete`. Everything else
//! passes through as it arrives, a long message a piece at a time: nothing is held that hasn't
//! arrived, and no allocation is sized from a length a peer sent.
//!
//! A backend is handed back once it's idle (`ReadyForQuery` `I`) with every `Sync` and `Query`
//! the client sent answered and nothing sent since.
//!
//! Two invariants hold by construction (docs/postgres/pooled-url.md, "Built (phase 2)"):
//!
//! - **A: one ledger per connection.** Every byte the proxy keeps for a client is charged to its
//!   [`Ledger`] ([`Relay::flow_bytes`]): its buffers, as allocated (what an `advance` passed is
//!   taken back, [`reclaim`]), the answers it's owed, its statements' names with a fixed cost each
//!   and their texts (stored once per endpoint however many connections keep them, and charged
//!   once), the backend's copies and the maps' capacity. What's freed is given back. The endpoint's budget is shared out: reads,
//!   copies and kept statements take at most three quarters (kept statements half), and whole
//!   messages being admitted the last quarter, no role more than half of it. What a connection
//!   buffers of answers for its client (its output, its backend's input) is capped at [`ANSWERS`]
//!   by construction and counted apart with its own few KiB (its reported settings, an idle read:
//!   [`Relay::own_bytes`]): a client that reads slowly holds back its own backend, as a direct
//!   session does, and takes no one's budget. A client's read reserves its room first (512 bytes
//!   when nothing is in flight, its own, so an idle client can always send its next message's
//!   head; with no backend, no more than a partial message still needs); out of room, the proxy
//!   stops reading the client and looks again shortly, never ending it for that
//!   ([`Relay::read_rooms`]); a client holding a backend reads within its own cap, counted past
//!   the budget when that's full. A statement is kept, and the copy the next backend needs of one
//!   reserved, before a backend is asked for ([`Relay::precopy`]); copies are made one at a time
//!   ([`grow`]). A message read whole is admitted with its whole room, read no further until then,
//!   and must arrive at [`AHEAD`] a minute, a smaller partial message at a quarter of it a minute,
//!   measured across it ([`Relay::client_read`]). A statement too large ever to fit, or to be
//!   admitted, is refused by its size (`54000`); every other message passes through in pieces.
//! - **B: no wait without a timer.** A held backend waits under the proxy's idle limit (no bytes
//!   moving, Postgres taking what it was sent included) in every state but one: an answer
//!   Postgres is known to owe (a `Sync`, a `Query`, or an `Execute` a `Flush` or `Sync` followed),
//!   outside a copy-in, the client not in the middle of a message ([`Relay::backend_owes`]), or what's
//!   queued for Postgres at [`AHEAD`] (Postgres busy); and a message partly arrived is under it too
//!   with no backend, unless it's the proxy that isn't reading, the clock starting over when it
//!   reads again ([`Relay::plan`]). A backend isn't released while its client waits for room. A client that stops
//!   reading what Postgres owes it holds its backend, as a direct session holds its Postgres. A
//!   copy-in ends at the client's first copy end after its command, in the client's own order,
//!   those Postgres skips included ([`Item::Sync`]). Where the proxy couldn't tell whose answer is
//!   whose, it refuses the protocol rather than guess: a `Query` while extended-protocol messages
//!   that can fail wait for their `Sync` is `08P01`. A `Sync` in a copy-in is passed on as nothing
//!   owed, as Postgres ignores it.
//!
//! `relay_sim.rs` drives this module with many clients misbehaving on one endpoint against a
//! backend model, and checks both invariants by measuring what each connection allocated after
//! every step, and that every client that reads normally completes.

use crate::pool::{BackendState, Keep, Ledger, refusal};
use crate::protocol::{error_with, header, message, parameter_status, query, ready};
use bytes::{Buf, BufMut, Bytes, BytesMut};
use std::collections::{BTreeMap, HashMap, VecDeque};

/// The reported settings that follow a client from backend to backend (decision 5): the backend
/// reports each change, so the proxy keeps the client's value and sets it on the next backend.
/// `client_encoding` first: the others are read in it.
pub const CARRIED: [&str; 6] = ["client_encoding", "application_name", "DateStyle", "IntervalStyle", "TimeZone", "standard_conforming_strings"];

/// The longest name the relay reads in a message (a statement's or a portal's).
const MAX_NAME: usize = 64 * 1024;
/// A backend message longer than this passes through in pieces, unread.
const WHOLE: usize = 64 * 1024;
/// Postgres' own ceiling on a message (`PQ_LARGE_MESSAGE_LIMIT`).
const MAX_MESSAGE: usize = 0x3fff_ffff;
/// The most one read takes, and what a client with nothing in flight reads first.
pub(crate) const READ_CHUNK: usize = 16 * 1024;
const IDLE_READ: usize = 512;
/// A kept statement's fixed cost past its name and text (its map entries and allocations).
const STMT_COST: usize = 192;
/// What one owed answer costs.
const ITEM_COST: usize = std::mem::size_of::<Item>();
/// The longest named statement: read whole and kept (the coordinator's floor, #2174).
const MAX_PARSE: usize = 16 << 20;
/// How much is read ahead of what's handled, and held to be written either way: with a client
/// that doesn't read, its connection holds about three times this (docs/postgres/pooled-url.md,
/// "Built (phase 2)").
pub(crate) const AHEAD: usize = 32 * 1024;
/// The most a connection buffers of answers for its client, as allocated: its output and its
/// backend's input (the backend is read no further once its output is at [`AHEAD`], but for the
/// message in progress, at most [`WHOLE`]). A client that reads slowly holds back its backend at
/// this, as a direct session holds back its Postgres; it's counted apart from the budget (review
/// 8, the pg-engine coordinator's choice).
pub const ANSWERS: usize = 256 * 1024;
/// A portal no client names: closing it answers `CloseComplete` and touches nothing, which is
/// what a client's `Close` of a statement turns into (its statement stays for others).
const NO_PORTAL: &[u8] = b"_roll_none";

/// What a client sent and is still answered for, in the order the backend answers.
enum Item {
    Parse(Parsed),
    /// `Sync`, `Query` (or `FunctionCall`) and `Execute` carry how many copy ends (`CopyDone`,
    /// `CopyFail`) the client had sent before them. A copy-in belongs to the command it answers and
    /// ends at the client's first end after that command, in the client's own wire order, as
    /// Postgres reads it (review 7: pgx writes `CopyDone` before the `CopyInResponse` is back). A
    /// `Sync` sent before that end is ignored by Postgres (libpq and tokio-postgres send one right
    /// after a COPY's `Execute`), and so is answered by no `ReadyForQuery`.
    Sync(u64),
    /// `Query` or `FunctionCall`: answered up to a `ReadyForQuery` of its own. With the number of
    /// simple queries the client sent before it.
    Query(u64, u64),
    /// `Execute`: once a `Flush` or `Sync` follows it (`true`), owed until its `CommandComplete`,
    /// `EmptyQueryResponse`, `PortalSuspended` or error; before, the backend may keep its answer
    /// buffered, and the client is waited on.
    Execute(bool, u64),
    /// The proxy's own `SET`s of the client's settings, answered to no one.
    Setup,
    /// A client's `DEALLOCATE` of one of its statements, answered by the proxy itself (its
    /// `CommandComplete`) once everything before it is: Postgres has the statement under another
    /// name, or not at all.
    Answer(Bytes),
}

struct Parsed {
    /// The proxy's own, answered to no one.
    swallow: bool,
    /// The client's name for it, when the client sent it.
    client: Option<Bytes>,
    /// Its text: the one the connection keeps (charged as kept, not again here), unless it was
    /// closed while this was pending (`charged`).
    body: Bytes,
    charged: bool,
    /// Its name on the backend.
    name: Bytes,
}

impl Parsed {
    fn item(swallow: bool, client: Option<Bytes>, body: Bytes, name: Bytes) -> Item {
        Item::Parse(Parsed { swallow, client, body, charged: false, name })
    }
}

/// What the client last prepared unnamed (`Parse` with no name): sent again on a new backend.
#[derive(Clone)]
enum Unnamed {
    None,
    Some(Bytes),
    /// Too long to keep: it's on the backend it was sent to, and nowhere else.
    TooBig,
}

/// The backend a client holds, as the relay sees it.
pub(crate) struct Held {
    pub st: BackendState,
    /// For the backend, not yet written.
    pub bout: BytesMut,
    pending: VecDeque<Item>,
    /// Messages went to it since the last `Sync` or `Query`.
    unsynced: bool,
    /// Of those, one that can fail (all but a `Close`): a `Query` now couldn't be told from its
    /// error, so it's refused.
    open: bool,
    /// The statement texts its pending `Parse`s alone hold (closed while pending), charged in the
    /// flow: the others are the connection's kept texts, charged once (review 7).
    pending_bytes: usize,
    /// It answered an extended-protocol error and reads nothing but a `Sync` now (Postgres skips
    /// to it): the client's messages until then are dropped here, as there.
    skipping: bool,
    /// The client's unnamed statement is on it.
    unnamed_here: bool,
    /// Bytes of the backend's current message still to pass on (or drop, `swallow`).
    pass: usize,
    swallow: bool,
    /// What its last `ReadyForQuery` said.
    status: u8,
    /// Copy ends (`CopyDone`, `CopyFail`) the client sent on it, whether or not in a copy; the end
    /// the copy-in now open waits for (it's open while `ends` is short of it); and the last
    /// copy's end ([`Item::Sync`]).
    ends: u64,
    copy_end: Option<u64>,
    last_end: u64,
    /// A command that can leave session state behind ran on it (its tag said so): its release
    /// checks all of it, not just advisory locks.
    pub hinted: bool,
    /// How many bytes of its inbox the next whole message needs.
    pub need: usize,
}

impl Held {
    fn push(&mut self, i: Item) {
        self.pending.push_back(i);
    }

    fn pop(&mut self) -> Option<Item> {
        let i = self.pending.pop_front()?;
        if let Item::Parse(p) = &i
            && p.charged
        {
            self.pending_bytes -= p.body.len();
        }
        Some(i)
    }

    /// The connection stopped keeping `body`: a pending `Parse` that holds it is all that's left of
    /// it, charged in the flow until it's answered.
    fn orphan(&mut self, body: &Bytes) {
        for i in self.pending.iter_mut() {
            if let Item::Parse(p) = i
                && !p.charged
                && !p.body.is_empty()
                && body.as_ptr() == p.body.as_ptr()
            {
                p.charged = true;
                self.pending_bytes += p.body.len();
            }
        }
    }

    /// A copy-in is open: Postgres waits for the client's data, and ignores a `Sync` meanwhile.
    fn in_copy(&self) -> bool {
        self.copy_end.is_some()
    }

    /// Answers of the proxy's own whose turn it is, written at a message's boundary.
    fn answer(&mut self, cout: &mut BytesMut) {
        while self.pass == 0
            && let Some(Item::Answer(_)) = self.pending.front()
        {
            let Some(Item::Answer(done)) = self.pop() else { unreachable!() };
            if self.status == b'E' {
                // In a failed transaction Postgres answers anything but its end so.
                cout.extend_from_slice(&error_with("ERROR", "25P02", "current transaction is aborted, commands ignored until end of transaction block"));
            } else {
                cout.extend_from_slice(&done);
            }
            cout.extend_from_slice(&ready(self.status));
        }
    }
}

/// One turn of the session loop ([`Relay::plan`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    /// At most this much from the client, and from the backend.
    pub client: usize,
    pub backend: usize,
    /// The idle limit runs: the client is the one waited on.
    pub timer: bool,
    /// Look again shortly, though no I/O comes.
    pub retry: bool,
    /// The proxy reads the client again after it couldn't for want of room: the idle clock starts
    /// over (the wait was the proxy's, not the client's).
    pub restart: bool,
}

/// Where client input stands.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Flow {
    /// Everything that arrived was handled (or waits for more bytes).
    More,
    /// The next message needs a backend.
    NeedBackend,
}

/// The session ends: what the client is told last, if anything.
#[derive(Debug)]
pub(crate) struct Close(pub Option<BytesMut>);

fn fatal(code: &str, text: &str) -> Close {
    Close(Some(error_with("FATAL", code, text)))
}

pub(crate) struct Relay {
    /// The client's named statements: its name → `Parse` body (text and parameter types).
    stmts: HashMap<Bytes, Bytes>,
    /// For each, how many simple queries the client had sent before it: a `DEALLOCATE ALL` drops
    /// only those sent before its own, in the client's order (review 8).
    born: HashMap<Bytes, u64>,
    /// Simple queries the client sent, and the number of one that drops every statement
    /// (`DEALLOCATE ALL`, `DISCARD ALL`) still to be answered.
    queries: u64,
    dropall: Option<u64>,
    /// What the statement at the head of `cin` was kept with before a backend was asked for
    /// (review 8: a statement that waits for room holds no backend).
    prekept: Option<(usize, Bytes)>,
    /// Those whose text hints at session state ([`hints`]), and the unnamed one's.
    hinting: std::collections::HashSet<Bytes>,
    unnamed_hints: bool,
    /// Everything this connection keeps in rolld (invariant A).
    pub ledger: Ledger,
    /// The query text being forwarded in pieces is scanned for [`hints`].
    scan: Option<Scan>,
    max_stmts: usize,
    unnamed: Unnamed,
    /// The client's [`CARRIED`] settings.
    pub settings: BTreeMap<String, String>,
    /// Every reported setting as the client was last told it.
    pub seen: BTreeMap<String, String>,
    pub cin: BytesMut,
    pub cout: BytesMut,
    /// Bytes of the client's current message still to pass to its backend, or to drop.
    pass: usize,
    drop: usize,
    /// After an error the proxy answered itself: messages are dropped up to the next `Sync`.
    skip: bool,
    /// How many bytes of `cin` the next whole message needs.
    pub need: usize,
    /// The room reserved in the ledger for it, past [`AHEAD`] (invariant A: admitted whole, or
    /// not read until it fits).
    admitted: usize,
    /// Bytes of the admitted message read since the idle clock last started again: it starts
    /// again only every [`AHEAD`] of them (review 7: a trickle mustn't keep the room).
    progress: usize,
    /// The last client read found no room: the loop looks again shortly.
    refused: bool,
    /// A message waits for room in the ledger (a statement to keep, or one prepared again): the
    /// loop looks again shortly.
    waits_room: bool,
    /// The last plan had the proxy waiting for room.
    pressed: bool,
    /// Room reserved for the copy of a statement the next backend needs ([`Relay::precopy`]).
    precopy: usize,
    pub held: Option<Held>,
}

impl Drop for Relay {
    /// The endpoint's shared texts of its statements are given back (its own costs go with the
    /// ledger).
    fn drop(&mut self) {
        for (name, body) in self.stmts.drain() {
            self.ledger.unkeep_statement(own_cost(&name), &body);
        }
        if let Unnamed::Some(body) = std::mem::replace(&mut self.unnamed, Unnamed::None) {
            self.ledger.unkeep_statement(STMT_COST, &body);
        }
        if let Some((own, body)) = self.prekept.take() {
            self.ledger.unkeep_statement(own, &body);
        }
    }
}

impl Relay {
    pub fn new(max_stmts: usize, ledger: Ledger) -> Relay {
        Relay {
            stmts: HashMap::new(),
            born: HashMap::new(),
            queries: 0,
            dropall: None,
            prekept: None,
            hinting: Default::default(),
            unnamed_hints: false,
            ledger,
            scan: None,
            max_stmts,
            unnamed: Unnamed::None,
            settings: BTreeMap::new(),
            seen: BTreeMap::new(),
            cin: BytesMut::new(),
            cout: BytesMut::new(),
            pass: 0,
            drop: 0,
            skip: false,
            need: 0,
            admitted: 0,
            progress: 0,
            refused: false,
            waits_room: false,
            pressed: false,
            precopy: 0,
            held: None,
        }
    }

    /// How much of the client's input to hold before reading more.
    pub fn read_cap(&self) -> usize {
        AHEAD.max(self.need)
    }

    /// A backend for the client: the client's settings set on it first, and anything it reports
    /// that the client was told otherwise, told.
    pub fn attach(&mut self, st: BackendState) {
        let mut h = Held {
            st,
            bout: BytesMut::new(),
            pending: VecDeque::new(),
            unsynced: false,
            open: false,
            pending_bytes: 0,
            skipping: false,
            unnamed_here: false,
            pass: 0,
            swallow: false,
            status: b'I',
            need: 0,
            ends: 0,
            copy_end: None,
            last_end: 0,
            hinted: false,
        };
        for (k, v) in &h.st.params {
            if !CARRIED.contains(&k.as_str()) && self.seen.get(k) != Some(v) {
                self.cout.extend_from_slice(&parameter_status(k, v));
                self.seen.insert(k.clone(), v.clone());
            }
        }
        let sets = set_sql(&self.settings, &h.st.params);
        if !sets.is_empty() {
            h.bout.extend_from_slice(&query(&sets));
            h.push(Item::Setup);
        }
        self.held = Some(h);
    }

    /// Whether to read more from the client: while what it sent fits, and what's waiting to be
    /// written either way is under [`AHEAD`] (a client that doesn't read holds nothing more).
    pub fn wants_client(&self) -> bool {
        // A message waiting to be admitted, or for room for what the proxy writes itself, is read
        // no further until it has it.
        !self.awaiting_room()
            && !self.waits_room
            && self.cin.len() < self.read_cap()
            && self.cout.len() < AHEAD
            && self.held.as_ref().is_none_or(|h| h.bout.len() < AHEAD)
    }

    /// What this connection's buffers and owed answers take in rolld now (the ledger's flow).
    pub fn flow_bytes(&self) -> usize {
        let params = |m: &BTreeMap<String, String>| m.iter().map(|(k, v)| k.len() + v.len() + 64).sum::<usize>();
        // (An idle client's read and its settings are its own: [`Relay::own_bytes`].)
        let cin = if self.idle_read() { 0 } else { self.cin.capacity().max(self.admitted) };
        cin + self.precopy
            + self.stmts.capacity() * 64
            + self.born.capacity() * 48
            + self.hinting.capacity() * 32
            + self.held.as_ref().map_or(0, |h| {
                h.bout.capacity() + h.pending.capacity() * ITEM_COST + h.pending_bytes + h.st.stmts.capacity() * 64 + h.st.stmts.len() * STMT_COST + params(&h.st.params)
            })
    }

    /// What this connection buffers of answers for its client (its output, its backend's input):
    /// at most [`ANSWERS`], counted apart from the budget.
    pub fn answer_bytes(&self) -> usize {
        self.cout.capacity() + self.held.as_ref().map_or(0, |h| h.st.inbox.capacity())
    }

    /// What's this connection's own, counted apart from the budget with its answers: the answers,
    /// the reported settings it was told, and an idle client's read (review 9: idle clients'
    /// fixed cost took the budget's reads' share, 18 MiB at 10,000 of them). Bounded by the
    /// connection, at most [`ANSWERS`] and a few KiB.
    pub fn own_bytes(&self) -> usize {
        let params = |m: &BTreeMap<String, String>| m.iter().map(|(k, v)| k.len() + v.len() + 64).sum::<usize>();
        self.answer_bytes() + params(&self.seen) + params(&self.settings) + if self.idle_read() { self.cin.capacity() } else { 0 }
    }

    /// The client's input is at most an idle read's: its own, not the budget's.
    fn idle_read(&self) -> bool {
        self.held.is_none() && self.admitted == 0 && self.cin.capacity() <= IDLE_READ
    }

    /// How much to read from the client and from the backend now (invariant A). The ledger is
    /// brought up to what the connection holds, and a client's read takes room reserved for it
    /// first (none: no read, the backpressure), or the room its whole message was admitted with.
    /// A backend's read is never held back by the ledger: only its answers drain what's owed.
    pub fn read_rooms(&mut self) -> (usize, usize) {
        self.trim();
        let flow = self.flow_bytes();
        self.ledger.settle(flow, self.own_bytes());
        // A client with nothing in flight reads a little first: an idle one holds no more, and
        // that read is never held back, so an idle client can always send its next message's head
        // (review 8). One with no backend and answers it hasn't taken reads as little (what it
        // sends waits on its answers).
        let idle = self.held.is_none() && self.cin.is_empty() && self.cout.is_empty();
        let mut chunk = if self.held.is_none() && (idle || !self.cout.is_empty()) { IDLE_READ } else { READ_CHUNK };
        // With no backend, a message partly arrived reads no more than it still needs (review 9:
        // each held a 16 KiB read's room whatever had come).
        if self.held.is_none() && self.need > self.cin.len() {
            chunk = chunk.min(self.need - self.cin.len());
        }
        self.refused = false;
        let client = if self.admitted_room() > 0 {
            self.admitted_room()
        } else if !self.wants_client() {
            0
        } else if if idle { true } else if self.held.is_some() { self.ledger.reserve_held(chunk) } else { self.ledger.reserve(chunk) } {
            chunk.min(self.read_cap() - self.cin.len())
        } else {
            // Out of room now: the loop looks again shortly (another connection may give some).
            self.refused = true;
            0
        };
        // With the client's output full, only the rest of the message in progress: that read ends
        // the message exactly, and reading stops there.
        let backend = match self.held.as_ref() {
            Some(h) if self.cout.len() < AHEAD => AHEAD.max(h.need).saturating_sub(h.st.inbox.len()),
            Some(h) => h.need.saturating_sub(h.st.inbox.len()),
            _ => 0,
        };
        (client, backend)
    }

    /// What the session loop does this turn, decided from the relay alone (both invariants): how
    /// much to read each way, whether the idle limit runs (`timer`) and whether to look again
    /// shortly though nothing happens (`retry`). The loop in `pooled.rs` and the simulation in
    /// `relay_sim.rs` both follow it.
    pub fn plan(&mut self) -> Plan {
        let (client, backend) = self.read_rooms();
        // The proxy not reading the client for want of room isn't the client idling (review 7),
        // and once it reads again the client's clock starts over (review 8).
        let backpressure = self.awaiting_room() || self.refused || self.waits_room;
        let restart = std::mem::replace(&mut self.pressed, backpressure) && !backpressure && self.held.is_none();
        let timer = match self.held.as_ref() {
            // With no backend: a message partly arrived (a half-sent one holds its room). Answers
            // the client takes slowly, or not at all, aren't timed: they're capped ([`ANSWERS`]),
            // and the client holds nothing else (the pg-engine coordinator's choice, review 8).
            None => !backpressure && self.need > 0,
            // Invariant B: a held backend waits under the limit unless Postgres owes an answer, or
            // is working on what it was sent (it reads nothing more meanwhile).
            // With what's for it at [`AHEAD`], Postgres is the one not reading (busy, or blocked
            // on a client that doesn't read): the proxy stopped reading the client, not the client
            // sending (review 9).
            Some(h) => h.bout.len() < AHEAD && (self.need > 0 || !self.backend_owes()),
        };
        Plan { client, backend, timer, retry: backpressure, restart }
    }

    /// The client sent `n` bytes: whether that starts the idle clock again. A message partly
    /// arrived holds room others may need, so its clock starts again only as it comes, measured
    /// across it, whatever the reads: every [`AHEAD`] of a message admitted whole, at least 32 KiB
    /// a minute (review 7: one byte a minute kept 16 MiB), or at its end.
    pub fn client_read(&mut self, n: usize) -> bool {
        if self.need == 0 {
            return n > 0;
        }
        // A smaller message partly arrived, every quarter of it (review 9: one a byte a minute
        // held its read room for good; a 24 KiB one sent 1 KiB every 5 s, the coordinator's
        // steady sender, starts its clock over every 30 s).
        self.progress += n;
        let step = if self.admitted > 0 { AHEAD } else { self.need.div_ceil(4) };
        if self.progress >= step || self.cin.len() >= self.need {
            self.progress = 0;
            return true;
        }
        false
    }

    /// The size of the message being admitted whole, while one is (0 otherwise).
    pub fn admitting(&self) -> usize {
        self.admitted
    }

    /// Bytes moved that weren't the client's (a write either way, a backend's read): they start the
    /// idle clock again, unless a message admitted whole is arriving ([`Relay::client_read`]).
    pub fn moved(&self, n: usize) -> bool {
        // (Nor, with no backend, while a message is partly arrived: answers taken slowly don't
        // keep its room.)
        n > 0 && self.admitted == 0 && (self.held.is_some() || self.need == 0)
    }

    /// The client took `n` bytes of its output.
    pub fn client_wrote(&mut self, n: usize) {
        self.cout.advance(n);
        reclaim(&mut self.cout);
    }

    /// The backend took `n` bytes of what's for it.
    pub fn backend_wrote(&mut self, n: usize) {
        if let Some(h) = self.held.as_mut() {
            h.bout.advance(n);
            reclaim(&mut h.bout);
        }
    }

    /// Room a message being read whole was admitted with, still to arrive: read without a
    /// reservation of its own (it's counted already).
    pub fn admitted_room(&self) -> usize {
        if self.need > self.cin.len() && self.admitted >= self.need { self.need - self.cin.len() } else { 0 }
    }

    /// A message waits to be admitted (its room isn't free yet): the loop asks again shortly.
    pub fn awaiting_room(&self) -> bool {
        self.need > AHEAD && self.admitted < self.need
    }

    /// Give back what a large message grew the buffers to, once little is left in them: a client
    /// idle after one holds no more than its base.
    pub fn trim(&mut self) {
        let shrink = |b: &mut BytesMut| {
            if b.is_empty() {
                // What an `advance` passed is hidden from `capacity()`, still allocated.
                let _ = b.try_reclaim(IDLE_READ + 1);
            }
            if b.is_empty() && b.capacity() > IDLE_READ {
                *b = BytesMut::new();
            } else if b.capacity() > 2 * AHEAD && b.len() < AHEAD {
                *b = BytesMut::from(&b[..]);
            }
        };
        // A message being read whole keeps the buffer made for it (review 7: trimmed, it grew by
        // doubling to twice its size).
        if self.admitted == 0 {
            shrink(&mut self.cin);
        }
        shrink(&mut self.cout);
        // Maps and the owed answers keep their size as they empty: given back at a quarter.
        if self.stmts.len() < self.stmts.capacity() / 4 {
            self.stmts.shrink_to_fit();
        }
        if self.hinting.len() < self.hinting.capacity() / 4 {
            self.hinting.shrink_to_fit();
        }
        if let Some(h) = self.held.as_mut() {
            shrink(&mut h.bout);
            shrink(&mut h.st.inbox);
            if h.pending.len() < h.pending.capacity() / 4 {
                h.pending.shrink_to_fit();
            }
            if h.st.stmts.len() < h.st.stmts.capacity() / 4 {
                h.st.stmts.shrink_to_fit();
            }
        }
    }

    /// Whether the backend held owes the client an answer (a `Sync`, `Query` or `Execute` not yet
    /// answered, outside a copy-in, and the client not in the middle of a message): otherwise a
    /// held backend waits on the client, which the proxy's own idle-in-transaction limit bounds.
    pub fn backend_owes(&self) -> bool {
        self.pass == 0
            && self.need == 0
            && self.held.as_ref().is_some_and(|h| !h.in_copy() && h.pending.iter().any(|i| !matches!(i, Item::Parse(_) | Item::Execute(false, _) | Item::Answer(_))))
    }

    /// Whether the backend can go back to its pool: idle, everything the client sent answered
    /// and written, nothing sent since.
    pub fn releasable(&self) -> bool {
        // Never while a message waits for room: the backend would go back unused, and come again
        // at once (review 9).
        !self.waits_room
            && self.held.as_ref().is_some_and(|h| {
            h.status == b'I' && !h.unsynced && h.pass == 0 && self.pass == 0 && h.bout.is_empty() && !h.pending.iter().any(|i| !matches!(i, Item::Parse(_)))
        })
    }

    /// Whether the proxy's own setup on the backend is still being answered.
    pub fn setting_up(&self) -> bool {
        self.held.as_ref().is_some_and(|h| h.pending.iter().any(|i| matches!(i, Item::Setup)))
    }

    pub fn detach(&mut self) -> Option<BackendState> {
        self.held.take().map(|h| h.st)
    }

    /// Handle what the client sent.
    pub fn client(&mut self) -> Result<Flow, Close> {
        self.waits_room = false;
        let before = self.cin.len();
        let flow = self.handle();
        // A message being read whole keeps the buffer made for it.
        if self.cin.len() < before && self.admitted == 0 {
            reclaim(&mut self.cin);
        }
        flow
    }

    fn handle(&mut self) -> Result<Flow, Close> {
        loop {
            if self.drop > 0 {
                let n = self.drop.min(self.cin.len());
                self.cin.advance(n);
                self.drop -= n;
                if self.drop > 0 {
                    return Ok(Flow::More);
                }
                continue;
            }
            if self.pass > 0 {
                let n = self.pass.min(self.cin.len());
                if n == 0 {
                    return Ok(Flow::More);
                }
                let h = self.held.as_mut().expect("a message passes only to a held backend");
                let piece = self.cin.split_to(n);
                if let Some(scan) = self.scan.as_mut()
                    && scan.feed(&piece)
                {
                    h.hinted = true;
                }
                h.bout.extend_from_slice(&piece);
                self.pass -= n;
                if self.pass == 0 {
                    self.scan = None;
                }
                continue;
            }
            self.need = 0;
            self.scan = None;
            let Some((tag, len)) = header(&self.cin) else { return Ok(Flow::More) };
            let len = usize::try_from(len).ok().filter(|l| *l <= MAX_MESSAGE).ok_or_else(|| fatal("08P01", "invalid message length"))?;
            let skipping = self.held.as_ref().is_some_and(|h| h.skipping);
            if (self.skip || skipping) && tag != b'S' && tag != b'X' {
                // A copy end Postgres skips too still counts, in the client's order (review 8: the
                // next copy in the transaction waited for one more).
                if skipping
                    && (tag == b'c' || tag == b'f')
                    && let Some(h) = self.held.as_mut()
                {
                    h.ends += 1;
                }
                self.cin.advance(5);
                self.drop = len;
                continue;
            }
            let step = match tag {
                b'X' => return Err(Close(None)),
                b'H' | b'S' => {
                    // Neither has a body: a length that says otherwise is no Postgres client's.
                    if len != 0 {
                        return Err(fatal("08P01", "invalid message length"));
                    }
                    if !self.whole(len)? {
                        return Ok(Flow::More);
                    }
                    let Some(h) = self.held.as_mut() else {
                        // No backend means idle: nothing before it went anywhere.
                        if tag == b'S' {
                            if !self.answer(&ready(b'I')) {
                                return Ok(Flow::More);
                            }
                            self.skip = false;
                        }
                        self.cin.advance(5);
                        continue;
                    };
                    h.bout.extend_from_slice(&self.cin.split_to(5));
                    // In a copy-in Postgres ignores a Sync (and a Flush): passed on as nothing to
                    // answer, and the copy goes on.
                    if h.in_copy() {
                        continue;
                    }
                    for i in h.pending.iter_mut() {
                        if let Item::Execute(flushed, _) = i {
                            *flushed = true;
                        }
                    }
                    if tag == b'S' {
                        h.push(Item::Sync(h.ends));
                        h.unsynced = false;
                        h.open = false;
                        h.skipping = false;
                    }
                    None
                }
                // Copy data outside a copy: Postgres ignores it too.
                b'd' | b'c' | b'f' => {
                    if let Some(h) = self.held.as_mut() {
                        // Every end counts, in the client's order: a copy-in ends at the first one
                        // after its command, which may come before the backend says it's begun
                        // (review 7, pgx's CopyFrom); a stray one outside a copy is ignored by
                        // Postgres, and ends nothing here.
                        if tag != b'd' {
                            h.ends += 1;
                            if h.copy_end.is_some_and(|e| h.ends >= e) {
                                h.copy_end = None;
                            }
                        }
                        self.forward(len);
                    } else {
                        self.cin.advance(5);
                        self.drop = len;
                    }
                    None
                }
                b'Q' | b'F' => {
                    // After extended-protocol messages with no Sync yet, whose answer an error
                    // would be can't be told: not taken (invariant B).
                    if self.held.as_ref().is_some_and(|h| h.open) {
                        return Err(fatal("08P01", "a simple Query while extended-protocol messages wait for their Sync isn't taken on the pooled URL: send Sync first"));
                    }
                    // psycopg 3 (with libpq before 17) evicts its statements with SQL: the
                    // backend has them under the proxy's names, so it's answered here.
                    let mut drops_all = false;
                    if tag == b'Q' && len <= DEALLOCATE_MAX {
                        if !self.whole(len)? {
                            return Ok(Flow::More);
                        }
                        let sql = &self.cin[5..5 + len];
                        drops_all = drops_every_statement(sql);
                        if let Some(name) = deallocated(sql).filter(|n| self.stmts.contains_key(&n[..])) {
                            let done = message(b'C', b"DEALLOCATE\0").freeze();
                            if self.held.is_none() && !self.answer(&[&done[..], &ready(b'I')[..]].concat()) {
                                return Ok(Flow::More);
                            }
                            self.cin.advance(5 + len);
                            self.queries += 1;
                            // In a failed transaction Postgres refuses it (`25P02`, at its turn), and
                            // the statement stays (review 8), when that's known now.
                            let failed = self.held.as_ref().is_some_and(|h| h.status == b'E' && h.pending.is_empty());
                            if !failed {
                                let body = self.stmts.remove(&name[..]).expect("kept");
                                self.ledger.unkeep_statement(own_cost(&name), &body);
                                self.hinting.remove(&name[..]);
                                self.born.remove(&name[..]);
                                if let Some(h) = self.held.as_mut() {
                                    h.orphan(&body);
                                }
                            }
                            // A simple query drops the unnamed statement, as Postgres does.
                            set_unnamed(&mut self.unnamed, &mut self.ledger, Unnamed::None, self.held.as_mut());
                            self.unnamed_hints = false;
                            if let Some(h) = self.held.as_mut() {
                                h.unnamed_here = false;
                                h.push(Item::Answer(done));
                                h.answer(&mut self.cout);
                            }
                            continue;
                        }
                    }
                    let Some(h) = self.held.as_mut() else { return Ok(Flow::NeedBackend) };
                    if tag == b'Q' {
                        // A simple query drops the unnamed statement, as Postgres does.
                        set_unnamed(&mut self.unnamed, &mut self.ledger, Unnamed::None, Some(&mut *h));
                        self.unnamed_hints = false;
                        h.unnamed_here = false;
                    }
                    if drops_all {
                        self.dropall = Some(self.queries);
                    }
                    h.push(Item::Query(h.ends, self.queries));
                    self.queries += 1;
                    h.unsynced = false;
                    h.open = false;
                    self.forward(len);
                    self.scan = (len > 0).then(Scan::default);
                    None
                }
                b'P' => self.parse(len)?,
                b'B' => self.bind(len)?,
                b'D' | b'C' => self.describe_or_close(tag, len)?,
                _ => {
                    let Some(h) = self.held.as_mut() else {
                        if tag == b'E' {
                            return Ok(Flow::NeedBackend);
                        }
                        return Err(fatal("08P01", &format!("invalid frontend message type {tag}")));
                    };
                    h.unsynced = true;
                    h.open = true;
                    if tag == b'E' {
                        h.push(Item::Execute(false, h.ends));
                    }
                    self.forward(len);
                    None
                }
            };
            if let Some(flow) = step {
                return Ok(flow);
            }
        }
    }

    /// Whether the whole message is in; if not, how much is needed.
    fn whole(&mut self, len: usize) -> Result<bool, Close> {
        if self.cin.len() >= 5 + len {
            self.done_waiting();
            return Ok(true);
        }
        self.wait_for(5 + len)?;
        Ok(false)
    }

    /// Wait for `need` bytes of `cin` (its room is the ledger's to give): a message larger than
    /// the connection's cap never fits, and ends it.
    fn wait_for(&mut self, need: usize) -> Result<(), Close> {
        if !self.ledger.fits_message(need) {
            return Err(fatal("54000", &format!("a message of {need} bytes is more than the pooled URL holds for this connection: use the direct URL (DATABASE_URL)")));
        }
        self.need = need;
        // Past what's read ahead anyway, its whole room is reserved before any more of it is read,
        // within the endpoint's share for admissions (with none free now, nothing more is read,
        // and the loop asks again). Its buffer is made exactly that size, read in one go.
        if need > AHEAD && need > self.admitted && self.ledger.admit(need, self.cin.capacity()) {
            // (Its progress isn't started over: it's measured across the message, review 8.)
            self.admitted = need;
            let mut exact = BytesMut::with_capacity(need);
            exact.extend_from_slice(&self.cin);
            self.cin = exact;
        }
        Ok(())
    }

    /// The message waited on whole is in (or no longer waited on): its admission is given back.
    fn done_waiting(&mut self) {
        self.progress = 0;
        if self.admitted > 0 {
            self.admitted = 0;
            self.ledger.unadmit();
        }
    }

    /// Pass the current message on to the backend, as it arrives.
    fn forward(&mut self, len: usize) {
        self.done_waiting();
        let h = self.held.as_mut().expect("a held backend");
        h.bout.extend_from_slice(&self.cin.split_to(5));
        self.pass = len;
    }

    /// Answer the current message with an error of the proxy's own. With no backend held, it's an
    /// `ERROR` and messages up to the next `Sync` are dropped, as Postgres does; with one held
    /// (mid-pipeline, or in a transaction the backend would have to fail too) the session ends.
    fn refuse(&mut self, len: usize, code: &str, text: &str) -> Result<Option<Flow>, Close> {
        self.done_waiting();
        if self.held.is_some() {
            return Err(fatal(code, text));
        }
        if !self.answer(&error_with("ERROR", code, text)) {
            return Ok(Some(Flow::More));
        }
        self.cin.advance(5);
        self.drop = len;
        self.skip = true;
        Ok(None)
    }

    /// Write an answer of the proxy's own with no backend held, if the client has taken what it
    /// was told up to [`AHEAD`]: it's among the connection's answers, capped ([`ANSWERS`]) and
    /// counted apart from the budget, as a backend's are (review 8). `false`: the message waits,
    /// unhandled, and the client is read no further, till it reads.
    fn answer(&mut self, m: &[u8]) -> bool {
        if self.cout.len() >= AHEAD {
            return false;
        }
        self.cout.extend_from_slice(m);
        true
    }

    /// The `n` names (each ended by a 0) at the start of the current message's body, once they've
    /// arrived; `Err` when they can't be read. An admission made for them is kept for the message
    /// (review 8: given back and taken again, another connection could take it between).
    fn names(&mut self, len: usize, n: usize) -> Result<Option<Vec<std::ops::Range<usize>>>, Close> {
        let avail = &self.cin[5..self.cin.len().min(5 + len)];
        let mut out = Vec::with_capacity(n);
        let mut at = 0;
        for _ in 0..n {
            match avail[at..].iter().position(|&b| b == 0) {
                Some(end) => {
                    out.push(at..at + end);
                    at += end + 1;
                }
                None if avail.len() >= len || avail.len() >= n * MAX_NAME => return Err(fatal("08P01", "invalid string in message")),
                None => {
                    self.wait_for(5 + len.min(n * MAX_NAME + n))?;
                    return Ok(None);
                }
            }
        }
        Ok(Some(out))
    }

    fn parse(&mut self, len: usize) -> Result<Option<Flow>, Close> {
        let Some(names) = self.names(len, 1)? else { return Ok(Some(Flow::More)) };
        let name = Bytes::copy_from_slice(&self.cin[5..][names[0].clone()]);
        let body_len = len - name.len() - 1;
        if name.is_empty() {
            // Kept like a named one, to prepare again on another backend (read whole before a
            // backend is asked for); one too large ever to hold passes through, kept nowhere.
            let mut keepable = self.prekept.is_some() || body_len <= MAX_PARSE && self.ledger.fits_message(5 + len + stmt_cost(b"", body_len)) && (5 + len <= AHEAD || self.ledger.admissible(5 + len));
            if keepable && !self.whole(len)? {
                return Ok(Some(Flow::More));
            }
            // Kept before a backend is asked for: one that waits for room holds none (review 8).
            if keepable && self.prekept.is_none() {
                match self.ledger.keep_statement(STMT_COST, &self.cin[6..5 + len]) {
                    Ok(text) => self.prekept = Some((STMT_COST, text)),
                    Err(Keep::Later) => {
                        self.waits_room = true;
                        return Ok(Some(Flow::More));
                    }
                    Err(_) => keepable = false,
                }
            }
            if self.held.is_none() {
                return Ok(Some(Flow::NeedBackend));
            }
            let kept = self.prekept.take().map(|(_, text)| text);
            let h = self.held.as_mut().unwrap();
            if !keepable {
                set_unnamed(&mut self.unnamed, &mut self.ledger, Unnamed::TooBig, Some(&mut *h));
                self.unnamed_hints = false;
                h.unnamed_here = true;
                h.push(Parsed::item(false, None, Bytes::new(), Bytes::new()));
                h.unsynced = true;
                h.open = true;
                self.forward(len);
                self.scan = (len > 0).then(Scan::default);
                return Ok(None);
            }
            let m = self.cin.split_to(5 + len);
            let body = kept.expect("kept");
            self.unnamed_hints = hints(&body);
            h.hinted |= self.unnamed_hints;
            set_unnamed(&mut self.unnamed, &mut self.ledger, Unnamed::Some(body), Some(&mut *h));
            h.unnamed_here = true;
            // The error path reads no unnamed body: none kept twice.
            h.push(Parsed::item(false, Some(Bytes::new()), Bytes::new(), Bytes::new()));
            h.unsynced = true;
            h.open = true;
            h.bout.extend_from_slice(&m);
            return Ok(None);
        }
        // A name a `DEALLOCATE ALL` sent before this drops is free again, in the client's order
        // (review 8: it was refused, pipelined).
        if self.dropall.is_some_and(|q| self.born.get(&name).is_some_and(|b| *b <= q))
            && let Some(body) = self.stmts.remove(&name)
        {
            self.ledger.unkeep_statement(own_cost(&name), &body);
            self.hinting.remove(&name);
            self.born.remove(&name);
            if let Some(h) = self.held.as_mut() {
                h.orphan(&body);
            }
        }
        if self.stmts.contains_key(&name) {
            return self.refuse(len, "42P05", &format!("prepared statement \"{}\" already exists", quoted(&name)));
        }
        if self.stmts.len() >= self.max_stmts {
            let text = format!("too many prepared statements on the pooled URL: a connection keeps at most {} (close some, or use the direct URL)", self.max_stmts);
            return self.refuse(len, "54000", &text);
        }
        // A named statement is read whole and kept, to prepare again on another backend: one
        // that can't be is refused by its size, before any of it is read.
        if self.prekept.is_none() && (body_len > MAX_PARSE || !self.ledger.fits_message(5 + len + stmt_cost(&name, body_len)) || !(5 + len <= AHEAD || self.ledger.admissible(5 + len))) {
            let text = format!("a prepared statement of {body_len} bytes is more than the pooled URL keeps (at most {MAX_PARSE}): use the direct URL (DATABASE_URL)");
            return self.refuse(len, "54000", &text);
        }
        if !self.whole(len)? {
            return Ok(Some(Flow::More));
        }
        // Kept before a backend is asked for: one that waits for room holds none, and runs no
        // timer (review 8: it was cut with 25P03 holding a pool's backend).
        if self.prekept.is_none() {
            match self.ledger.keep_statement(own_cost(&name), &self.cin[5 + name.len() + 1..5 + len]) {
                Ok(text) => self.prekept = Some((own_cost(&name), text)),
                // The endpoint's budget is full of what's in flight now: it waits for room, as a
                // read does (review 7: a client in a transaction was ended for others' load).
                Err(Keep::Later) => {
                    self.waits_room = true;
                    return Ok(Some(Flow::More));
                }
                Err(_) => return self.refuse(len, "54000", &refusal("statement text")),
            }
        }
        if self.held.is_none() {
            return Ok(Some(Flow::NeedBackend));
        }
        let (_, body) = self.prekept.take().expect("kept");
        self.cin.advance(5 + len);
        self.stmts.insert(name.clone(), body.clone());
        self.born.insert(name.clone(), self.queries);
        let hinted = hints(&body);
        if hinted {
            self.hinting.insert(name.clone());
        }
        let h = self.held.as_mut().unwrap();
        h.hinted |= hinted;
        let bname = h.st.fresh_name();
        h.st.stmts.insert(body.clone(), bname.clone());
        h.bout.extend_from_slice(&parse_message(&bname, &body));
        h.push(Parsed::item(false, Some(name), body, bname));
        h.unsynced = true;
        h.open = true;
        Ok(None)
    }

    /// The backend's name for the client's statement `name` (the unnamed one too: `None` for one
    /// it doesn't have, which the backend then refuses as Postgres does), prepared on it first if
    /// it isn't yet. `Err`: not now, the message waits: what's for the backend is at [`AHEAD`]
    /// (Postgres takes it first), or the ledger has no room for the copy (looked at again
    /// shortly). A copy is made one at a time, its room reserved (review 7: a backend that stopped
    /// reading had them all copied, counted after).
    fn backend_name(&mut self, name: &[u8]) -> Result<Option<Bytes>, ()> {
        // What was reserved for the copy before the backend was asked for goes to it.
        let mut pre = std::mem::take(&mut self.precopy);
        let h = self.held.as_mut().expect("a held backend");
        let body = if name.is_empty() {
            match &self.unnamed {
                _ if h.unnamed_here => return Ok(Some(Bytes::new())),
                Unnamed::Some(body) => body,
                _ => return Ok(None),
            }
        } else {
            let Some(body) = self.stmts.get(name) else { return Ok(None) };
            if let Some(n) = h.st.stmts.get(body) {
                return Ok(Some(n.clone()));
            }
            body
        };
        // The message: its header, a name of the proxy's (under 32 bytes) and the text.
        let size = 6 + 32 + body.len();
        if h.bout.len() >= AHEAD {
            return Err(());
        }
        let reserved = |k: usize| {
            let covered = pre.min(k);
            pre -= covered;
            covered == k || self.ledger.reserve_copy(k - covered)
        };
        if !grow(&mut h.bout, size, reserved) {
            self.waits_room = true;
            return Err(());
        }
        let n = if name.is_empty() {
            h.unnamed_here = true;
            Bytes::new()
        } else {
            let n = h.st.fresh_name();
            h.st.stmts.insert(body.clone(), n.clone());
            n
        };
        h.bout.extend_from_slice(&parse_message(&n, body));
        h.push(Parsed::item(true, None, body.clone(), n.clone()));
        Ok(Some(n))
    }

    /// Before a backend is asked for: room for the copy a fresh one needs of the statement `name`
    /// (none has the client's statements after its reset), reserved now, as a statement is kept
    /// before (review 9: reserved after an acquire, a backend went back unused, and came again at
    /// once). `false`: no room now, and the message waits, holding no backend.
    fn precopy(&mut self, name: &[u8]) -> bool {
        if self.precopy > 0 {
            return true;
        }
        let len = match (name.is_empty(), &self.unnamed) {
            (true, Unnamed::Some(body)) => body.len(),
            (true, _) => return true,
            (false, _) => match self.stmts.get(name) {
                Some(body) => body.len(),
                None => return true,
            },
        };
        // The copy's message, and the proxy's own settings sent before it.
        let size = 6 + 32 + len + 1024;
        if self.ledger.reserve_copy(size) {
            self.precopy = size;
            true
        } else {
            self.waits_room = true;
            false
        }
    }

    /// A name that no backend has, for a statement the client doesn't have: the backend answers
    /// with Postgres' own error, in the transaction's own order.
    fn missing(name: &[u8]) -> Bytes {
        // The unnamed one too: the backend may have one the client dropped (a DEALLOCATE answered here).
        if name.is_empty() || name.starts_with(b"_roll_") { Bytes::from_static(b"_roll_missing") } else { Bytes::copy_from_slice(name) }
    }

    /// The unnamed statement was too large to keep and isn't on this backend (or there's none):
    /// Postgres' `26000` would say only that it doesn't exist.
    fn unnamed_lost(&self) -> Option<String> {
        let here = self.held.as_ref().is_some_and(|h| h.unnamed_here);
        (matches!(self.unnamed, Unnamed::TooBig) && !here).then(|| {
            format!("the unnamed statement was too large for the pooled URL to keep across transactions (more than {MAX_PARSE} bytes, or the connection's room): name it, bind it in the transaction that prepared it, or use the direct URL (DATABASE_URL)")
        })
    }

    fn bind(&mut self, len: usize) -> Result<Option<Flow>, Close> {
        let Some(names) = self.names(len, 2)? else { return Ok(Some(Flow::More)) };
        if names[1].is_empty()
            && let Some(text) = self.unnamed_lost()
        {
            return self.refuse(len, "54000", &text);
        }
        let stmt = &self.cin[5..][names[1].clone()];
        let known = stmt.is_empty() || self.stmts.contains_key(stmt);
        if !known && self.held.is_none() {
            let text = format!("prepared statement \"{}\" does not exist", quoted(stmt));
            return self.refuse(len, "26000", &text);
        }
        let stmt = Bytes::copy_from_slice(stmt);
        if self.held.is_none() {
            if known && !self.precopy(&stmt) {
                return Ok(Some(Flow::More));
            }
            return Ok(Some(Flow::NeedBackend));
        }
        let Ok(bname) = self.backend_name(&stmt) else { return Ok(Some(Flow::More)) };
        let bname = bname.unwrap_or_else(|| Self::missing(&stmt));
        // Running a statement whose text hints at session state makes the release check it.
        let hinted = if stmt.is_empty() { self.unnamed_hints } else { self.hinting.contains(&stmt) };
        let portal = Bytes::copy_from_slice(&self.cin[5..][names[0].clone()]);
        let prefix = names[1].end + 1;
        // The rest passes through in pieces: its names' admission is done.
        self.done_waiting();
        self.cin.advance(5 + prefix);
        let rest = len - prefix;
        let h = self.held.as_mut().unwrap();
        h.unsynced = true;
        h.open = true;
        h.hinted |= hinted;
        h.bout.put_u8(b'B');
        h.bout.put_i32((4 + portal.len() + 1 + bname.len() + 1 + rest) as i32);
        h.bout.put_slice(&portal);
        h.bout.put_u8(0);
        h.bout.put_slice(&bname);
        h.bout.put_u8(0);
        self.pass = rest;
        Ok(None)
    }

    fn describe_or_close(&mut self, tag: u8, len: usize) -> Result<Option<Flow>, Close> {
        if len > MAX_NAME + 2 {
            return Err(fatal("08P01", "invalid string in message"));
        }
        if !self.whole(len)? {
            return Ok(Some(Flow::More));
        }
        let body = &self.cin[5..5 + len];
        let (kind, name) = (body.first().copied().unwrap_or(0), body.get(1..len.saturating_sub(1)).unwrap_or_default());
        if len < 2 || body[len - 1] != 0 || name.contains(&0) {
            return Err(fatal("08P01", "invalid string in message"));
        }
        let name = Bytes::copy_from_slice(name);
        match (tag, kind) {
            (b'D', b'S') => {
                if name.is_empty()
                    && let Some(text) = self.unnamed_lost()
                {
                    return self.refuse(len, "54000", &text);
                }
                let known = name.is_empty() || self.stmts.contains_key(&name);
                if !known && self.held.is_none() {
                    return self.refuse(len, "26000", &format!("prepared statement \"{}\" does not exist", quoted(&name)));
                }
                if self.held.is_none() {
                    if known && !self.precopy(&name) {
                        return Ok(Some(Flow::More));
                    }
                    return Ok(Some(Flow::NeedBackend));
                }
                let Ok(bname) = self.backend_name(&name) else { return Ok(Some(Flow::More)) };
                let bname = bname.unwrap_or_else(|| Self::missing(&name));
                self.cin.advance(5 + len);
                let h = self.held.as_mut().unwrap();
                h.bout.extend_from_slice(&target_message(b'D', b'S', &bname));
                h.unsynced = true;
                h.open = true;
            }
            (b'C', b'S') => {
                if self.held.is_none() && !self.answer(&message(b'3', &[])) {
                    return Ok(Some(Flow::More));
                }
                let mut freed = None;
                if name.is_empty() {
                    set_unnamed(&mut self.unnamed, &mut self.ledger, Unnamed::None, self.held.as_mut());
                    self.unnamed_hints = false;
                } else if let Some(body) = self.stmts.remove(&name) {
                    self.ledger.unkeep_statement(own_cost(&name), &body);
                    self.hinting.remove(&name);
                    self.born.remove(&name);
                    if let Some(h) = self.held.as_mut() {
                        h.orphan(&body);
                    }
                    // The last of the client's names for this text: the backend's copy goes too.
                    if !self.stmts.values().any(|b| *b == body) {
                        freed = Some(body);
                    }
                }
                self.cin.advance(5 + len);
                match self.held.as_mut() {
                    // The unnamed one is the client's alone.
                    Some(h) if name.is_empty() => {
                        h.unnamed_here = false;
                        h.bout.extend_from_slice(&target_message(b'C', b'S', b""));
                        h.unsynced = true;
                    }
                    Some(h) => {
                        match freed.and_then(|body| h.st.stmts.remove(&body)) {
                            Some(bname) => h.bout.extend_from_slice(&target_message(b'C', b'S', &bname)),
                            None => h.bout.extend_from_slice(&target_message(b'C', b'P', NO_PORTAL)),
                        }
                        h.unsynced = true;
                    }
                    // Answered above.
                    None => {}
                }
            }
            (b'C', b'P') if self.held.is_none() => {
                // Portals live inside a transaction: with no backend there are none.
                if !self.answer(&message(b'3', &[])) {
                    return Ok(Some(Flow::More));
                }
                self.cin.advance(5 + len);
            }
            _ => {
                let Some(h) = self.held.as_mut() else { return Ok(Some(Flow::NeedBackend)) };
                h.unsynced = true;
                h.open |= tag == b'D';
                h.bout.extend_from_slice(&self.cin.split_to(5 + len));
            }
        }
        Ok(None)
    }

    /// Handle what the backend sent.
    pub fn backend(&mut self) -> Result<(), Close> {
        let Some(before) = self.held.as_ref().map(|h| h.st.inbox.len()) else { return Ok(()) };
        let done = self.handle_backend();
        if let Some(h) = self.held.as_mut()
            && h.st.inbox.len() < before
        {
            reclaim(&mut h.st.inbox);
        }
        done
    }

    fn handle_backend(&mut self) -> Result<(), Close> {
        let Relay { held, stmts, born, dropall, unnamed, settings, seen, cout, ledger, hinting, .. } = self;
        let Some(h) = held.as_mut() else { return Ok(()) };
        loop {
            h.answer(cout);
            if h.pass > 0 {
                let n = h.pass.min(h.st.inbox.len());
                if n == 0 {
                    return Ok(());
                }
                let piece = h.st.inbox.split_to(n);
                if !h.swallow {
                    cout.extend_from_slice(&piece);
                }
                h.pass -= n;
                continue;
            }
            h.need = 0;
            let Some((tag, len)) = header(&h.st.inbox) else { return Ok(()) };
            let Some(len) = usize::try_from(len).ok().filter(|l| *l <= MAX_MESSAGE) else {
                return Err(fatal("08P01", "the database sent a message the proxy can't read"));
            };
            let setup = matches!(h.pending.front(), Some(Item::Setup));
            if len > WHOLE {
                if matches!(tag, b'Z' | b'1' | b'3' | b'S' | b'C' | b'K') {
                    return Err(fatal("08P01", "the database sent a message the proxy can't read"));
                }
                let head = h.st.inbox.split_to(5);
                if !setup {
                    cout.extend_from_slice(&head);
                }
                h.swallow = setup;
                h.pass = len;
                continue;
            }
            if h.st.inbox.len() < 5 + len {
                h.need = 5 + len;
                return Ok(());
            }
            let m = h.st.inbox.split_to(5 + len);
            let body = &m[5..];
            if tag == b'S' {
                let (k, v) = crate::protocol::parameter(body);
                h.st.params.insert(k.clone(), v.clone());
                if setup {
                    continue;
                }
                if CARRIED.contains(&k.as_str()) {
                    settings.insert(k.clone(), v.clone());
                }
                seen.insert(k, v);
            }
            if setup {
                match tag {
                    b'Z' => {
                        h.pop();
                        h.status = body.first().copied().unwrap_or(b'I');
                    }
                    // The client's own settings, as the backend reported them, failed to set: a
                    // backend that can't take them can't serve it.
                    b'E' => {
                        let (code, text) = crate::protocol::error_fields(body);
                        return Err(fatal(&code, &text));
                    }
                    _ => {}
                }
                continue;
            }
            // Any error ends a copy in progress (a simple query's too): Postgres drops the rest of it.
            if tag == b'E' {
                h.copy_end = None;
            }
            match tag {
                b'1' => {
                    if let Some(Item::Parse(p)) = h.pending.front()
                        && p.swallow
                    {
                        h.pop();
                        continue;
                    }
                    if matches!(h.pending.front(), Some(Item::Parse(_))) {
                        h.pop();
                    }
                }
                b'Z' => {
                    while let Some(i) = h.pop() {
                        if let Item::Query(_, q) = i
                            && *dropall == Some(q)
                        {
                            *dropall = None;
                        }
                        if matches!(i, Item::Sync(_) | Item::Query(..)) {
                            break;
                        }
                    }
                    h.status = body.first().copied().unwrap_or(b'I');
                }
                b'E' if !matches!(h.pending.front(), Some(Item::Query(..))) => {
                    // An extended-protocol error: the backend skips to the next Sync, so what
                    // was prepared since never was; with no Sync on its way, what the client
                    // sends until one is dropped here too.
                    h.skipping = true;
                    while matches!(h.pending.front(), Some(Item::Parse(_) | Item::Query(..) | Item::Execute(..))) {
                        if let Some(Item::Parse(p)) = h.pop() {
                            if p.client.as_deref() == Some(b"") {
                                set_unnamed(unnamed, ledger, Unnamed::None, Some(&mut *h));
                            } else if let Some(name) = &p.client
                                && stmts.get(name) == Some(&p.body)
                            {
                                stmts.remove(name);
                                hinting.remove(name);
                                born.remove(name);
                                ledger.unkeep_statement(own_cost(name), &p.body);
                            }
                            if p.name.is_empty() {
                                h.unnamed_here = false;
                            } else if h.st.stmts.get(&p.body) == Some(&p.name) {
                                h.st.stmts.remove(&p.body);
                            }
                        }
                    }
                    // A Sync already on its way ends the skip there.
                    if matches!(h.pending.front(), Some(Item::Sync(_))) {
                        h.skipping = false;
                    }
                }
                // A copy-in, of the command answered now: it ends at the client's first copy end
                // after that command (and after the last copy's), already sent or still to come.
                // The Syncs sent before that end are ignored, as Postgres does.
                b'G' => {
                    let since = match h.pending.front() {
                        Some(Item::Query(s, _) | Item::Execute(_, s)) => *s,
                        _ => h.ends,
                    };
                    let end = since.max(h.last_end) + 1;
                    h.last_end = end;
                    h.copy_end = (h.ends < end).then_some(end);
                    h.pending.retain(|i| !matches!(i, Item::Sync(s) if *s < end));
                }
                // An Execute's end: CommandComplete, EmptyQueryResponse, PortalSuspended.
                b'I' | b's' if matches!(h.pending.front(), Some(Item::Execute(..))) => {
                    h.pop();
                }
                b'C' => {
                    if matches!(h.pending.front(), Some(Item::Execute(..))) {
                        h.pop();
                    }
                    let tag_text = body.strip_suffix(b"\0").unwrap_or(body);
                    if tag_text == b"LISTEN" {
                        return Err(fatal("0A000", "LISTEN isn't supported on the pooled URL: use DATABASE_URL"));
                    }
                    // The client's own SQL dropped every prepared statement: the backend's, and
                    // so the client's, as directly (review 7: a name used again got 42P05). A
                    // single DEALLOCATE of one of the client's is answered by the proxy; another
                    // name is no statement of the proxy's.
                    // Those the client prepared after its query stay, as there (review 8).
                    if tag_text == b"DEALLOCATE ALL" || tag_text == b"DISCARD ALL" {
                        let q = match h.pending.front() {
                            Some(Item::Query(_, q)) => *q,
                            _ => u64::MAX,
                        };
                        h.st.stmts.clear();
                        let gone: Vec<Bytes> = stmts.keys().filter(|n| born.get(*n).is_none_or(|b| *b <= q)).cloned().collect();
                        for name in gone {
                            let body = stmts.remove(&name).expect("listed");
                            ledger.unkeep_statement(own_cost(&name), &body);
                            hinting.remove(&name);
                            born.remove(&name);
                            h.orphan(&body);
                        }
                    }
                    // SET (SET ROLE too), RESET, a cursor, PREPARE, CREATE TABLE (a temporary one),
                    // SELECT INTO and CREATE TABLE AS (`SELECT n`, as any SELECT: not a hint).
                    if [&b"SET"[..], b"RESET", b"DECLARE CURSOR", b"PREPARE", b"CREATE TABLE"].contains(&tag_text) {
                        h.hinted = true;
                    }
                }
                _ => {}
            }
            cout.extend_from_slice(&m);
        }
    }
}

/// Words in statement text that can leave session state behind without a command tag saying so
/// (the pg-engine coordinator's choice on #2174): a release after a transaction that ran one is
/// checked in full. A substring scan, case-insensitive, no round trip.
const HINTS: [&[u8]; 4] = [b"advisory_lock", b"advisory_xact", b"set_config", b"pg_temp"];

/// Whether `text` holds any of [`HINTS`], `temp` or `temporary` as a word, or `WITH HOLD`.
pub(crate) fn hints(text: &[u8]) -> bool {
    let lower = text.to_ascii_lowercase();
    HINTS.iter().any(|h| lower.windows(h.len()).any(|w| w == *h)) || word(&lower, b"temp") || word(&lower, b"temporary") || with_hold(&lower)
}

/// `w` with no identifier character either side (so not `attempts` or `template`).
fn word(lower: &[u8], w: &[u8]) -> bool {
    let ident = |c: Option<&u8>| c.is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$');
    lower.windows(w.len()).enumerate().any(|(i, x)| x == w && !ident(i.checked_sub(1).and_then(|j| lower.get(j))) && !ident(lower.get(i + w.len())))
}

/// `with hold`, whatever whitespace is between.
fn with_hold(lower: &[u8]) -> bool {
    lower.windows(4).enumerate().any(|(i, w)| w == b"with" && {
        let rest = &lower[i + 4..];
        let skip = rest.iter().take_while(|c| c.is_ascii_whitespace()).count();
        skip > 0 && rest[skip..].starts_with(b"hold")
    })
}

/// [`hints`] over text that arrives in pieces: the end of each piece is kept for the next.
#[derive(Default)]
pub(crate) struct Scan {
    tail: Vec<u8>,
}

impl Scan {
    /// Whether the text so far hints at session state.
    pub fn feed(&mut self, piece: &[u8]) -> bool {
        let mut window = std::mem::take(&mut self.tail);
        window.extend_from_slice(piece);
        let hit = hints(&window);
        let keep = window.len().min(32);
        self.tail = window[window.len() - keep..].to_vec();
        hit
    }
}

/// What a kept statement costs in the ledger.
fn stmt_cost(name: &[u8], body: usize) -> usize {
    name.len() + body + STMT_COST
}

/// What of a kept statement is its connection's own (its text is the endpoint's, shared).
fn own_cost(name: &[u8]) -> usize {
    name.len() + STMT_COST
}

/// A statement's name as the proxy's own errors quote it: at most 63 bytes, as Postgres keeps
/// (`NAMEDATALEN`; review 9: a 64 KiB name made a 64 KiB answer).
fn quoted(name: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(&name[..name.len().min(63)])
}

/// The client's unnamed statement now `new` (`Some`: kept in the ledger already). A copy of the
/// old one still pending on the backend held is charged till it's answered.
fn set_unnamed(unnamed: &mut Unnamed, ledger: &mut Ledger, new: Unnamed, held: Option<&mut Held>) {
    if let Unnamed::Some(old) = unnamed {
        ledger.unkeep_statement(STMT_COST, old);
        if let Some(h) = held {
            h.orphan(old);
        }
    }
    *unnamed = new;
}

/// Room in `buf` for `n` more bytes, its growth reserved first by `reserve` (invariant A, review
/// 7: what the proxy writes itself is reserved like a read, and not counted after as what a peer
/// sends is). It grows by doubling, as a `Vec` would. `false`: no room now.
fn grow(buf: &mut BytesMut, n: usize, reserve: impl FnOnce(usize) -> bool) -> bool {
    if n <= buf.capacity() - buf.len() {
        return true;
    }
    let cap = (buf.len() + n).max(2 * buf.capacity());
    if !reserve(cap - buf.capacity()) {
        return false;
    }
    let mut grown = BytesMut::with_capacity(cap);
    grown.extend_from_slice(buf);
    *buf = grown;
    true
}

/// After bytes were taken from the front of `buf`: what they took is still allocated, and hidden
/// from `capacity()` (review 7: an emptied buffer was counted as nothing). It's taken back in place
/// when what's left fits before it, or what's left is copied to a buffer of its own: so a buffer's
/// `capacity()` is all it holds.
fn reclaim(buf: &mut BytesMut) {
    if !buf.try_reclaim(buf.capacity() - buf.len() + 1) {
        *buf = BytesMut::from(&buf[..]);
    }
}

/// Whether `sql` is exactly `DEALLOCATE [PREPARE] ALL` or `DISCARD ALL`.
fn drops_every_statement(sql: &[u8]) -> bool {
    let Some(sql) = sql.strip_suffix(b"\0") else { return false };
    let sql = sql.trim_ascii();
    let words: Vec<_> = sql.strip_suffix(b";").unwrap_or(sql).split(|c| c.is_ascii_whitespace()).filter(|w| !w.is_empty()).map(|w| w.to_ascii_lowercase()).collect();
    matches!(&words.join(&b' ')[..], b"deallocate all" | b"deallocate prepare all" | b"discard all")
}

/// The longest simple query read whole to see whether it's a `DEALLOCATE`.
const DEALLOCATE_MAX: usize = 1024;

/// The statement `DEALLOCATE [PREPARE] <name>` names, as the protocol has it (an unquoted name
/// folded to lower case): `None` for any other query, `DEALLOCATE ALL` among them.
fn deallocated(sql: &[u8]) -> Option<Vec<u8>> {
    let sql = sql.strip_suffix(b"\0")?.trim_ascii();
    let sql = sql.strip_suffix(b";").unwrap_or(sql).trim_ascii_end();
    let keyword = |s: &[u8], k: &[u8]| s.len() > k.len() && s[..k.len()].eq_ignore_ascii_case(k) && s[k.len()].is_ascii_whitespace();
    if !keyword(sql, b"deallocate") {
        return None;
    }
    let mut rest = sql[10..].trim_ascii_start();
    if keyword(rest, b"prepare") {
        rest = rest[7..].trim_ascii_start();
    }
    let name = if let Some(quoted) = rest.strip_prefix(b"\"") {
        let mut name = Vec::new();
        let mut i = 0;
        loop {
            match (quoted.get(i), quoted.get(i + 1)) {
                (Some(&b'"'), Some(&b'"')) => {
                    name.push(b'"');
                    i += 2;
                }
                (Some(&b'"'), None) => break name,
                (Some(&b'"'), Some(_)) | (None, _) => return None,
                (Some(&c), _) => {
                    name.push(c);
                    i += 1;
                }
            }
        }
    } else {
        let ident = rest.first().is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_') && rest.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$');
        if !ident || rest.eq_ignore_ascii_case(b"all") {
            return None;
        }
        rest.to_ascii_lowercase()
    };
    (!name.is_empty()).then_some(name)
}

/// `Parse` of `body` (text, then parameter types) as `name`.
fn parse_message(name: &[u8], body: &[u8]) -> BytesMut {
    let mut m = BytesMut::with_capacity(6 + name.len() + body.len());
    m.put_u8(b'P');
    m.put_i32((4 + name.len() + 1 + body.len()) as i32);
    m.put_slice(name);
    m.put_u8(0);
    m.put_slice(body);
    m
}

/// `Describe` or `Close` of a statement (`S`) or portal (`P`).
fn target_message(tag: u8, kind: u8, name: &[u8]) -> BytesMut {
    let mut body = Vec::with_capacity(name.len() + 2);
    body.push(kind);
    body.extend_from_slice(name);
    body.push(0);
    message(tag, &body)
}

/// The `SET`s that give a backend the client's settings, as one simple query.
fn set_sql(want: &BTreeMap<String, String>, has: &BTreeMap<String, String>) -> String {
    let mut sql = String::new();
    for name in CARRIED {
        if let Some(v) = want.get(name)
            && has.get(name) != Some(v)
        {
            // An E'' literal reads the same whatever standard_conforming_strings is.
            let lit = v.replace('\\', "\\\\").replace('\'', "''");
            sql.push_str(&format!("SET {name} TO E'{lit}'; "));
        }
    }
    sql
}

#[cfg(test)]
#[path = "relay_sim.rs"]
mod sim;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::Budget;

    fn msg(tag: u8, parts: &[&[u8]]) -> BytesMut {
        message(tag, &parts.concat())
    }

    fn parse(name: &str, sql: &str) -> BytesMut {
        msg(b'P', &[name.as_bytes(), b"\0", sql.as_bytes(), b"\0", &0i16.to_be_bytes()])
    }

    fn bind(stmt: &str) -> BytesMut {
        msg(b'B', &[b"\0", stmt.as_bytes(), b"\0", &0i16.to_be_bytes(), &0i16.to_be_bytes(), &0i16.to_be_bytes()])
    }

    fn sync() -> BytesMut {
        msg(b'S', &[])
    }

    /// The messages in `buf`: type and body.
    fn split(mut buf: BytesMut) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        while let Some((tag, len)) = header(&buf) {
            let m = buf.split_to(5 + len as usize);
            out.push((tag, m[5..].to_vec()));
        }
        out
    }

    fn relay() -> Relay {
        Relay::new(3, Ledger::new(Budget::new(usize::MAX), 1 << 20, "r"))
    }

    /// The client's input as one buffer, handled until it needs a backend; then `st` is attached.
    fn feed(r: &mut Relay, input: &[BytesMut]) -> Flow {
        for m in input {
            r.cin.extend_from_slice(m);
        }
        r.client().unwrap()
    }

    fn backend_says(r: &mut Relay, input: &[BytesMut]) {
        for m in input {
            r.held.as_mut().unwrap().st.inbox.extend_from_slice(m);
        }
        r.backend().unwrap();
    }

    /// psycopg 3's eviction (`DEALLOCATE _pg3_N`), as SQL spells it: the client's statement,
    /// answered here; anything else goes to Postgres.
    #[test]
    fn a_clients_deallocate_is_read_as_sql_spells_it() {
        let name = |sql: &str| deallocated(format!("{sql}\0").as_bytes()).map(|n| String::from_utf8(n).unwrap());
        assert_eq!(name("DEALLOCATE _pg3_0").as_deref(), Some("_pg3_0"));
        assert_eq!(name("  deallocate prepare S1 ; ").as_deref(), Some("s1"));
        assert_eq!(name("DEALLOCATE \"Mixed\"\"Q\"").as_deref(), Some("Mixed\"Q"));
        for other in ["DEALLOCATE ALL", "deallocate prepare all", "DEALLOCATE a b", "DEALLOCATE \"open", "DEALLOCATEx", "SELECT 1", "DEALLOCATE 1a"] {
            assert_eq!(name(other), None, "{other}");
        }

        let mut r = relay();
        assert_eq!(feed(&mut r, &[parse("s1", "SELECT 1"), sync()]), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        backend_says(&mut r, &[msg(b'1', &[]), ready(b'I')]);
        r.detach();
        r.cout.clear();
        // With no backend held it's answered at once; the name is free again.
        assert_eq!(feed(&mut r, &[query("DEALLOCATE s1")]), Flow::More);
        assert_eq!(split(std::mem::take(&mut r.cout)).iter().map(|m| m.0).collect::<Vec<_>>(), [b'C', b'Z']);
        assert_eq!(feed(&mut r, &[parse("s1", "SELECT 2"), sync()]), Flow::NeedBackend);
    }

    #[test]
    fn a_backend_is_released_only_when_idle_and_every_sync_answered() {
        let mut r = relay();
        assert_eq!(feed(&mut r, &[query("BEGIN")]), Flow::NeedBackend);
        r.attach(BackendState::default());
        assert_eq!(r.client().unwrap(), Flow::More);
        backend_says(&mut r, &[msg(b'C', &[b"BEGIN\0"]), ready(b'T')]);
        assert!(!r.releasable(), "in a transaction");
        feed(&mut r, &[query("SELECT 1/0")]);
        backend_says(&mut r, &[msg(b'E', &[b"SERROR\0C22012\0\0"]), ready(b'E')]);
        assert!(!r.releasable(), "in a failed transaction");
        feed(&mut r, &[query("ROLLBACK")]);
        backend_says(&mut r, &[msg(b'C', &[b"ROLLBACK\0"]), ready(b'I')]);
        r.held.as_mut().unwrap().bout.clear();
        assert!(r.releasable());

        // A pipeline of two Syncs: not released between them.
        feed(&mut r, &[bind(""), msg(b'E', &[b"\0", &0i32.to_be_bytes()]), sync(), bind(""), msg(b'E', &[b"\0", &0i32.to_be_bytes()]), sync()]);
        r.held.as_mut().unwrap().bout.clear();
        backend_says(&mut r, &[msg(b'2', &[]), msg(b'C', &[b"SELECT 1\0"]), ready(b'I')]);
        assert!(!r.releasable(), "a Sync is still unanswered");
        backend_says(&mut r, &[msg(b'2', &[]), msg(b'C', &[b"SELECT 1\0"]), ready(b'I')]);
        assert!(r.releasable());

        // Messages sent since the last Sync hold it too.
        feed(&mut r, &[bind("")]);
        r.held.as_mut().unwrap().bout.clear();
        assert!(!r.releasable());
    }

    #[test]
    fn a_client_that_doesnt_read_is_read_no_further() {
        // Queries piling up for a backend that takes none: reading stops near AHEAD.
        let mut r = relay();
        r.attach(BackendState::default());
        let q = query("SELECT 1");
        while r.wants_client() {
            r.cin.extend_from_slice(&q);
            r.client().unwrap();
        }
        assert!(r.held.as_ref().unwrap().bout.len() < AHEAD + q.len());
        // Syncs answered with no backend, never read back: the same.
        let mut r = relay();
        while r.wants_client() {
            r.cin.extend_from_slice(&sync());
            r.client().unwrap();
        }
        assert!(r.cout.len() < AHEAD + 6);
        // A Sync that claims a body is refused, not buffered.
        let mut r = relay();
        r.cin.extend_from_slice(&msg(b'S', &[b"x"]));
        assert!(r.client().is_err());
    }

    /// Invariant B: every state a held backend can wait in runs the idle limit, but an answer
    /// Postgres is known to owe; and what can't be told apart is refused.
    #[test]
    fn every_wait_on_a_held_backend_has_a_timer() {
        let execute = || msg(b'E', &[b"\0", &0i32.to_be_bytes()]);
        let held = || {
            let mut r = relay();
            r.attach(BackendState::default());
            r
        };
        // Idle in a transaction.
        let mut r = held();
        feed(&mut r, &[query("BEGIN")]);
        assert!(r.backend_owes(), "the BEGIN is owed its answer");
        backend_says(&mut r, &[msg(b'C', &[b"BEGIN\0"]), ready(b'T')]);
        assert!(!r.backend_owes());
        // The client in the middle of a message.
        r.cin.extend_from_slice(&query("SELECT 1")[..5]);
        r.client().unwrap();
        assert!(!r.backend_owes());
        // An Execute with neither Flush nor Sync after it; then with a Flush, owed till it ends.
        let mut r = held();
        feed(&mut r, &[parse("", "SELECT 1"), bind(""), execute()]);
        assert!(!r.backend_owes());
        feed(&mut r, &[msg(b'H', &[])]);
        assert!(r.backend_owes());
        backend_says(&mut r, &[msg(b'1', &[]), msg(b'2', &[]), msg(b'C', &[b"SELECT 1\0"])]);
        assert!(!r.backend_owes());
        // A copy-in waits on the client's data; a Sync in it is passed on as nothing to answer, as
        // Postgres ignores it, and the copy goes on.
        let mut r = held();
        feed(&mut r, &[query("COPY t FROM STDIN")]);
        backend_says(&mut r, &[msg(b'G', &[&[0u8][..], &0i16.to_be_bytes()])]);
        assert!(!r.backend_owes());
        feed(&mut r, &[msg(b'd', &[b"1\n"]), sync(), msg(b'd', &[b"2\n"]), msg(b'c', &[])]);
        r.held.as_mut().unwrap().bout.clear();
        backend_says(&mut r, &[msg(b'C', &[b"COPY 2\0"]), ready(b'I')]);
        assert!(r.releasable(), "the Sync in the copy is owed nothing");
        // PgJDBC (preferQueryMode=extendedForPrepared) closes dead statements, then sends a simple
        // Query: a Close can't fail, so that's taken.
        let mut r = held();
        feed(&mut r, &[msg(b'C', &[b"Sdead\0"]), query("SELECT 1")]);
        assert!(r.backend_owes());
        // A Query while extended messages wait for their Sync is refused.
        let mut r = held();
        feed(&mut r, &[parse("", "SELECT 1"), bind(""), msg(b'H', &[])]);
        r.cin.extend_from_slice(&query("SELECT 1"));
        assert!(r.client().is_err());
    }

    #[test]
    fn after_an_extended_error_the_client_is_dropped_to_its_sync() {
        let mut r = relay();
        r.attach(BackendState::default());
        feed(&mut r, &[bind("nope_portal"), msg(b'H', &[])]);
        backend_says(&mut r, &[msg(b'E', &[b"SERROR\0C34000\0\0"])]);
        r.held.as_mut().unwrap().bout.clear();
        let execute = msg(b'E', &[b"\0", &0i32.to_be_bytes()]);
        for _ in 0..10_000 {
            r.cin.extend_from_slice(&execute);
            r.client().unwrap();
        }
        feed(&mut r, &[parse("s9", "SELECT 9")]);
        let h = r.held.as_ref().unwrap();
        assert!(h.pending.is_empty() && h.bout.is_empty() && r.stmts.is_empty(), "nothing queued, sent or kept while the backend skips");
        feed(&mut r, &[sync()]);
        assert_eq!(split(std::mem::take(&mut r.held.as_mut().unwrap().bout)).iter().map(|m| m.0).collect::<Vec<_>>(), [b'S']);
        backend_says(&mut r, &[ready(b'I')]);
        assert!(r.releasable());
    }

    #[test]
    fn the_unnamed_statement_is_charged_and_buffers_shrink() {
        let mut r = relay();
        r.attach(BackendState::default());
        let text = format!("SELECT '{}'", "x".repeat(200_000));
        feed(&mut r, &[parse("", &text), sync()]);
        assert!(r.ledger.kept() > 200_000, "the unnamed text is kept in the ledger");
        backend_says(&mut r, &[msg(b'1', &[]), ready(b'I')]);
        r.held.as_mut().unwrap().bout.clear();
        r.trim();
        assert!(r.cin.capacity() <= 2 * AHEAD, "back to its base once little is left");
        feed(&mut r, &[query("SELECT 1")]);
        assert_eq!(r.ledger.kept(), 0, "a simple query drops it, and its charge");
    }

    /// A pgx or psycopg batch: thousands of Bind and Execute before one Sync, more than the
    /// ledger's cap owed at once. The client's reads stop; the backend's never do, so its answers
    /// drain what's owed and the batch completes.
    #[test]
    fn a_batch_larger_than_the_ledger_completes() {
        let mut r = Relay::new(10, Ledger::new(Budget::new(usize::MAX), 256 * 1024, "r"));
        r.attach(BackendState::default());
        let mut input = BytesMut::new();
        for _ in 0..8000 {
            input.extend_from_slice(&bind(""));
            input.extend_from_slice(&msg(b'E', &[b"\0", &0i32.to_be_bytes()]));
        }
        input.extend_from_slice(&sync());
        let (mut owed, mut synced, mut done, mut stalled) = (0usize, false, false, 0);
        // What the backend has read, whole messages taken off as they complete.
        let mut received = BytesMut::new();
        for _ in 0..100_000 {
            let (client_room, backend_room) = r.read_rooms();
            if client_room == 0 && !input.is_empty() {
                stalled += 1;
            }
            let n = client_room.min(input.len()).min(READ_CHUNK);
            r.cin.extend_from_slice(&input.split_to(n));
            r.client().unwrap();
            received.extend_from_slice(&std::mem::take(&mut r.held.as_mut().unwrap().bout));
            while let Some((tag, len)) = header(&received).filter(|(_, l)| received.len() >= 5 + *l as usize) {
                received.advance(5 + len as usize);
                match tag {
                    b'E' => owed += 1,
                    b'S' => synced = true,
                    _ => {}
                }
            }
            // The backend runs more slowly than the batch arrives: 100 answers a turn at most.
            let mut answers = BytesMut::new();
            while owed > 0 && answers.len() + 21 <= backend_room.min(100 * 21) {
                answers.extend_from_slice(&msg(b'2', &[]));
                answers.extend_from_slice(&msg(b'C', &[b"INSERT 0 1\0"]));
                owed -= 1;
            }
            if owed == 0 && synced && !done {
                answers.extend_from_slice(&ready(b'I'));
                done = true;
            }
            r.held.as_mut().unwrap().st.inbox.extend_from_slice(&answers);
            r.backend().unwrap();
            r.cout.clear();
            if done && input.is_empty() {
                break;
            }
        }
        assert!(stalled > 0, "the batch did fill the ledger");
        assert!(done && r.releasable(), "and completed");
    }

    #[test]
    fn statement_text_that_can_leave_state_hints_the_release() {
        assert!(hints(b"SELECT pg_advisory_lock(1)") && hints(b"select SET_CONFIG('a','b',false)") && hints(b"CREATE TEMPORARY TABLE x ()"));
        assert!(hints(b"create temp table t (n int)") && hints(b"CREATE VIEW pg_temp.v AS SELECT 1"));
        assert!(!hints(b"UPDATE jobs SET attempts = attempts + 1") && !hints(b"SELECT * FROM template_items"));
        assert!(hints(b"DECLARE c CURSOR WITH\n  HOLD FOR SELECT 1"));
        assert!(!hints(b"SELECT id FROM users WHERE id = $1"));
        let mut scan = Scan::default();
        assert!(!scan.feed(b"SELECT pg_advis"));
        assert!(scan.feed(b"ory_lock(7)"), "across pieces");
        // Running a statement prepared with such text, in a later transaction, hints it again.
        let mut r = relay();
        r.attach(BackendState::default());
        feed(&mut r, &[parse("lk", "SELECT pg_advisory_lock($1)"), sync()]);
        assert!(r.held.as_ref().unwrap().hinted);
        r.detach();
        feed(&mut r, &[bind("lk"), sync()]);
        r.attach(BackendState::default());
        r.client().unwrap();
        assert!(r.held.as_ref().unwrap().hinted);
    }

    /// Invariant A: what a connection keeps is in its ledger, and a loop of Parse, Close and Sync
    /// in one transaction keeps no more than one statement anywhere.
    #[test]
    fn a_connection_keeps_no_more_than_its_ledger() {
        let mut r = relay();
        r.attach(BackendState::default());
        feed(&mut r, &[query("BEGIN")]);
        backend_says(&mut r, &[msg(b'C', &[b"BEGIN\0"]), ready(b'T')]);
        r.held.as_mut().unwrap().bout.clear();
        for i in 0..1000 {
            feed(&mut r, &[parse("a", &format!("SELECT {i}, '{}'", "y".repeat(1000))), msg(b'C', &[b"Sa\0"]), sync()]);
            let sent = split(std::mem::take(&mut r.held.as_mut().unwrap().bout));
            assert_eq!(sent[1].0, b'C');
            assert!(sent[1].1.starts_with(b"S_roll_p"), "the backend's statement is closed too");
            backend_says(&mut r, &[msg(b'1', &[]), msg(b'3', &[]), ready(b'T')]);
            r.cout.clear();
        }
        assert!(r.held.as_ref().unwrap().st.stmts.is_empty() && r.stmts.is_empty());
        assert_eq!(r.ledger.kept(), 0);
        // Pipelined, unanswered, the texts pending Parses hold are in the flow, Close or not.
        for i in 0..2000 {
            feed(&mut r, &[parse("a", &format!("SELECT {i}, '{}'", "z".repeat(4096))), msg(b'C', &[b"Sa\0"])]);
        }
        assert!(r.flow_bytes() + r.ledger.kept() >= 2000 * 4096);
        r.held.as_mut().unwrap().bout.clear();
        backend_says(&mut r, &(0..2000).flat_map(|_| [msg(b'1', &[]), msg(b'3', &[])]).collect::<Vec<_>>());
        r.trim();
        assert!(r.flow_bytes() < 1 << 20, "and leave it as they're answered");
        assert!(r.flow_bytes() < 1 << 20);
        // An endpoint's connections share one budget: what one keeps, another can't.
        let budget = Budget::new(6000);
        let (mut a, mut b) = (Relay::new(10, Ledger::new(budget.clone(), 1 << 20, "r")), Relay::new(10, Ledger::new(budget.clone(), 1 << 20, "r")));
        a.attach(BackendState::default());
        b.attach(BackendState::default());
        feed(&mut a, &[parse("s", &"x".repeat(2000))]);
        assert_eq!(a.stmts.len(), 1);
        assert!(b.client().is_ok() && { b.cin.extend_from_slice(&parse("s", &"x".repeat(1000))); b.client().is_err() }, "past the endpoint's share for statements");
        drop(a);
        // A connection out of room isn't read (backpressure), and has room again as it's freed.
        let mut ledger = Ledger::new(Budget::new(usize::MAX), 64 * 1024, "r");
        assert!(ledger.reserve(32 * 1024) && ledger.reserve(32 * 1024) && !ledger.reserve(1));
        ledger.settle(16 * 1024, 0);
        assert!(ledger.reserve(16 * 1024));
    }

    /// Review 9: a `Bind` of a statement the next backend must be given again waits for the
    /// copy's room before a backend is asked for, so none is acquired and released unused.
    #[test]
    fn a_bind_waits_for_its_copys_room_before_a_backend_is_asked_for() {
        let budget = Budget::new(1 << 20);
        let mut r = Relay::new(10, Ledger::new(budget.clone(), 256 * 1024, "r"));
        assert_eq!(feed(&mut r, &[parse("s", &"t".repeat(4096)), sync()]), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        r.held.as_mut().unwrap().bout.clear();
        backend_says(&mut r, &[msg(b'1', &[]), ready(b'I')]);
        assert!(r.releasable());
        r.detach();
        r.cout.clear();
        // Everyone else's reads fill the share.
        let mut hog = Ledger::new(budget.clone(), 1 << 20, "h");
        while hog.reserve(1024) {}
        assert_eq!(feed(&mut r, &[bind("s"), sync()]), Flow::More, "no backend asked for");
        assert!(r.plan().retry);
        drop(hog);
        assert_eq!(r.client().unwrap(), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        let sent = split(std::mem::take(&mut r.held.as_mut().unwrap().bout));
        assert_eq!(sent.iter().map(|m| m.0).collect::<Vec<_>>(), [b'P', b'B', b'S']);
    }

    fn close_stmt(name: &str) -> BytesMut {
        msg(b'C', &[b"S", name.as_bytes(), b"\0"])
    }

    /// Review 10: statements prepared on a backend that then goes back, as a pool's connection
    /// between requests.
    fn prepared(r: &mut Relay, stmts: &[(&str, &str)]) {
        let mut input: Vec<BytesMut> = stmts.iter().map(|(n, t)| parse(n, t)).collect();
        input.push(sync());
        assert_eq!(feed(r, &input), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        r.held.as_mut().unwrap().bout.clear();
        let mut answers: Vec<BytesMut> = stmts.iter().map(|_| msg(b'1', &[])).collect();
        answers.push(ready(b'I'));
        backend_says(r, &answers);
        assert!(r.releasable());
        r.detach();
        r.cout.clear();
    }

    /// Review 10: the client's `Bind`s of `names` in one pipeline on a fresh backend, answered:
    /// the text each `Bind`'s statement was prepared with on that backend, in order.
    fn rebound(r: &mut Relay, names: &[&str]) -> Vec<String> {
        let mut input: Vec<BytesMut> = names.iter().map(|n| bind(n)).collect();
        input.push(sync());
        assert_eq!(feed(r, &input), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        let mut texts: HashMap<Vec<u8>, String> = HashMap::new();
        let (mut out, mut answers) = (Vec::new(), Vec::new());
        for (tag, body) in split(std::mem::take(&mut r.held.as_mut().unwrap().bout)) {
            let parts: Vec<&[u8]> = body.split(|&b| b == 0).collect();
            match tag {
                b'P' => {
                    texts.insert(parts[0].to_vec(), String::from_utf8(parts[1].to_vec()).unwrap());
                    answers.push(msg(b'1', &[]));
                }
                b'B' => {
                    out.push(texts[parts[1]].clone());
                    answers.push(msg(b'2', &[]));
                }
                _ => {}
            }
        }
        answers.push(ready(b'I'));
        backend_says(r, &answers);
        assert!(r.releasable());
        r.detach();
        r.cout.clear();
        out
    }

    /// Review 10: texts are stored and charged once per endpoint, whoever keeps them (an
    /// endpoint's budget is shared by its roles and databases). A fresh backend is given the text
    /// the client itself prepared under each name, never another connection's statement of that
    /// name, and a text stays for a connection still keeping it after the one that kept it first
    /// has gone.
    #[test]
    fn a_shared_text_never_stands_in_for_another_connections_statement() {
        let budget = Budget::new(64 << 20);
        let (t1, t2) = ("SELECT * FROM a.t WHERE id = $1", "SELECT * FROM b.t WHERE id = $1");
        let body = |t: &str| t.len() + 3;
        let mut alice = Relay::new(10, Ledger::new(budget.clone(), 1 << 20, "alice"));
        let mut bob = Relay::new(10, Ledger::new(budget.clone(), 1 << 20, "bob"));
        prepared(&mut alice, &[("s", t1)]);
        assert_eq!(budget.kept_bytes(), 1 + STMT_COST + body(t1));
        prepared(&mut bob, &[("s", t2), ("t", t1)]);
        assert_eq!(budget.shared_texts(), 2);
        assert_eq!(budget.kept_bytes(), 3 * (1 + STMT_COST) + body(t1) + body(t2), "t1 is charged once");
        assert_eq!(bob.ledger.kept(), 2 * (1 + STMT_COST) + body(t1) + body(t2), "bob's own half counts all of it");
        assert_eq!(rebound(&mut alice, &["s"]), [t1]);
        drop(alice);
        assert_eq!(budget.shared_texts(), 2, "bob's t keeps t1");
        assert_eq!(budget.kept_bytes(), 2 * (1 + STMT_COST) + body(t1) + body(t2));
        assert_eq!(rebound(&mut bob, &["s", "t", "s"]), [t2, t1, t2]);
        drop(bob);
        assert_eq!((budget.shared_texts(), budget.kept_bytes(), budget.used()), (0, 0, 0));
    }

    /// Review 10: every way a client's statement goes (a `Close` and a `DEALLOCATE` with no
    /// backend, `DEALLOCATE ALL` on one, an error skipping it, the unnamed one replaced and then
    /// dropped by a simple query, the connection going with one kept before a backend came) gives
    /// its share of a text back, while another connection keeps the same texts throughout.
    #[test]
    fn every_way_a_statement_goes_gives_its_shared_text_back() {
        let budget = Budget::new(64 << 20);
        let (t, u) = ("SELECT $1 -- t", "SELECT $1 -- u");
        let mut keeper = Relay::new(10, Ledger::new(budget.clone(), 1 << 20, "keeper"));
        prepared(&mut keeper, &[("k1", t), ("k2", u)]);
        let base = (2, budget.kept_bytes());
        let settled = |b: &Budget, what: &str| assert_eq!((b.shared_texts(), b.kept_bytes()), base, "after {what}");
        let mut r = Relay::new(10, Ledger::new(budget.clone(), 1 << 20, "r"));

        prepared(&mut r, &[("c", t)]);
        assert_eq!(feed(&mut r, &[close_stmt("c"), sync()]), Flow::More);
        r.cout.clear();
        settled(&budget, "a Close with no backend");

        prepared(&mut r, &[("d", u)]);
        assert_eq!(feed(&mut r, &[query("DEALLOCATE d")]), Flow::More);
        r.cout.clear();
        settled(&budget, "a DEALLOCATE with no backend");

        prepared(&mut r, &[("a1", t), ("a2", u), ("a3", "SELECT 3")]);
        assert_eq!(feed(&mut r, &[query("DEALLOCATE ALL")]), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        r.held.as_mut().unwrap().bout.clear();
        backend_says(&mut r, &[msg(b'C', &[b"DEALLOCATE ALL\0"]), ready(b'I')]);
        r.detach();
        r.cout.clear();
        settled(&budget, "DEALLOCATE ALL");

        assert_eq!(feed(&mut r, &[parse("e", t), sync()]), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        r.held.as_mut().unwrap().bout.clear();
        backend_says(&mut r, &[error_with("ERROR", "42601", "syntax error"), ready(b'I')]);
        r.detach();
        r.cout.clear();
        settled(&budget, "a Parse Postgres refused");

        prepared(&mut r, &[("", t)]);
        prepared(&mut r, &[("", u)]);
        assert_eq!(feed(&mut r, &[query("SELECT 1")]), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        r.held.as_mut().unwrap().bout.clear();
        backend_says(&mut r, &[msg(b'C', &[b"SELECT 1\0"]), ready(b'I')]);
        r.detach();
        r.cout.clear();
        settled(&budget, "the unnamed statement replaced, then dropped by a simple query");

        prepared(&mut r, &[("z1", t)]);
        assert_eq!(feed(&mut r, &[parse("z2", u)]), Flow::NeedBackend, "kept before a backend is asked for");
        drop(r);
        settled(&budget, "the connection going");

        drop(keeper);
        assert_eq!((budget.shared_texts(), budget.kept_bytes(), budget.used()), (0, 0, 0));
    }

    /// Review 10: connections of two roles keeping and dropping one text at once, and texts of
    /// their own, on one endpoint: the count of each text and the charges stay exact.
    #[test]
    fn connections_keeping_one_text_at_once_balance() {
        let budget = Budget::new(64 << 20);
        let shared = vec![b'x'; 4096];
        std::thread::scope(|s| {
            for id in 0..8u8 {
                let (budget, shared) = (budget.clone(), &shared);
                s.spawn(move || {
                    let mut l = Ledger::new(budget, 1 << 20, &format!("r{}", id % 2));
                    let own = vec![id; 1024];
                    for _ in 0..2000 {
                        let a = l.keep_statement(STMT_COST, shared).unwrap();
                        let b = l.keep_statement(STMT_COST, &own).unwrap();
                        assert_eq!(&a[..], &shared[..]);
                        l.unkeep_statement(STMT_COST, &a);
                        l.unkeep_statement(STMT_COST, &b);
                    }
                });
            }
        });
        assert_eq!((budget.shared_texts(), budget.kept_bytes(), budget.used()), (0, 0, 0));
    }

    /// Review 10, measured (`--ignored --nocapture`): how long the endpoint's `texts` lock is held
    /// to keep and to drop one statement of 16 MiB that another connection keeps too (hashed
    /// twice and compared under the lock to keep, hashed twice to drop). The lock is a
    /// `std::sync::Mutex` taken on a Tokio worker: every connection of the endpoint that keeps or
    /// drops a statement meanwhile parks its worker.
    #[test]
    #[ignore = "a measurement"]
    fn how_long_a_large_shared_text_holds_the_endpoints_lock() {
        let budget = Budget::new(1 << 30);
        let text = vec![b'x'; 16 << 20];
        let mut first = Ledger::new(budget.clone(), 64 << 20, "a");
        let kept = first.keep_statement(STMT_COST, &text).unwrap();
        let mut other = Ledger::new(budget.clone(), 64 << 20, "b");
        let (mut keep, mut drop_) = (Vec::new(), Vec::new());
        for _ in 0..5 {
            let t = std::time::Instant::now();
            let again = other.keep_statement(STMT_COST, &text).unwrap();
            keep.push(t.elapsed());
            let t = std::time::Instant::now();
            other.unkeep_statement(STMT_COST, &again);
            drop_.push(t.elapsed());
        }
        first.unkeep_statement(STMT_COST, &kept);
        eprintln!("MEASURE 16 MiB shared text: keep {keep:?}, drop {drop_:?}");
    }

    /// Review 10: the copy reserved before a backend is asked for is the first statement's only.
    /// A pipeline binding two statements the fresh backend must be given again (pgx's batch, any
    /// driver's cache after a release) waits for the second copy's room holding the backend, and
    /// the wait is timed as the client's: with the reads' share full for the idle limit it's cut
    /// with `25P03`, though it sent everything (review 9's finding 2, for a pipeline).
    #[test]
    #[ignore = "review 10, finding C: fix before the flag goes on (docs/postgres/pooled-url.md)"]
    fn a_pipelines_second_copy_isnt_timed_as_the_clients_wait() {
        let budget = Budget::new(1 << 20);
        let mut r = Relay::new(10, Ledger::new(budget.clone(), 256 * 1024, "r"));
        prepared(&mut r, &[("s1", &"a".repeat(2048)), ("s2", &"b".repeat(20 * 1024))]);
        let mut hog = Ledger::new(budget.clone(), 1 << 20, "h");
        let mut held = 0;
        while hog.reserve(1024) {
            held += 1024;
        }
        // Room frees for the first copy while the client waits...
        hog.settle(held - 8 * 1024, 0);
        assert_eq!(feed(&mut r, &[bind("s1"), bind("s2"), sync()]), Flow::NeedBackend);
        // ...and others take it again before the backend comes.
        while hog.reserve(256) {}
        r.attach(BackendState::default());
        assert_eq!(r.client().unwrap(), Flow::More, "the second copy waits for room");
        assert!(r.held.is_some() && !r.releasable());
        let plan = r.plan();
        assert!(plan.retry);
        assert!(!plan.timer, "a held backend waiting for the proxy's room runs the client's idle limit: 25P03");
    }

    /// Review 10: a client that pipelines and reads slowly (the coordinator's rule since review 8:
    /// slow readers are held back, never cut). Its backend goes back once the first query is
    /// answered, with the next message partly in and up to 32 KiB more answers than the proxy
    /// reads past; the proxy reads the client no further till those are taken, and since review 9
    /// the client taking them doesn't start the clock: `08P01` at the idle limit.
    #[test]
    #[ignore = "review 10, finding E: fix before the flag goes on (docs/postgres/pooled-url.md)"]
    fn a_slow_reader_with_a_message_partly_in_isnt_cut() {
        let mut r = relay();
        assert_eq!(feed(&mut r, &[query("SELECT rows")]), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        r.held.as_mut().unwrap().bout.clear();
        let mut next = parse("", &"n".repeat(4096));
        assert_eq!(feed(&mut r, &[next.split_to(2048)]), Flow::More, "the next message, partly in");
        let row = || msg(b'D', &[&1i16.to_be_bytes(), &1000i32.to_be_bytes(), &[b'r'; 1000]]);
        // What one read takes while the client's output is under 32 KiB, twice.
        backend_says(&mut r, &(0..31).map(|_| row()).collect::<Vec<_>>());
        assert!(r.cout.len() < AHEAD && r.plan().backend > 0);
        let mut rest: Vec<BytesMut> = (0..31).map(|_| row()).collect();
        rest.extend([msg(b'C', &[b"SELECT 62\0"]), ready(b'I')]);
        backend_says(&mut r, &rest);
        assert!(r.cout.len() > AHEAD + 28 * 1024, "{}", r.cout.len());
        assert!(r.releasable(), "nothing of the next message went to it");
        r.detach();
        let plan = r.plan();
        assert_eq!(plan.client, 0, "the proxy reads no more of it while its output is full");
        r.client_wrote(1448);
        assert!(!plan.timer || r.moved(1448), "the client is taking its answers and the proxy isn't reading it, yet the idle limit runs and taking them doesn't restart it");
    }

    #[test]
    fn a_parse_in_pieces_asks_for_no_backend_until_its_whole() {
        let mut r = relay();
        let p = parse("s0", "SELECT 1");
        feed(&mut r, &[BytesMut::from(&p[..p.len() - 3])]);
        assert_eq!(r.client().unwrap(), Flow::More);
        r.cin.extend_from_slice(&p[p.len() - 3..]);
        assert_eq!(r.client().unwrap(), Flow::NeedBackend);
    }

    #[test]
    fn a_sync_sent_into_a_copy_in_is_not_waited_for() {
        let mut r = relay();
        r.attach(BackendState::default());
        // tokio-postgres' COPY: Bind, Execute, Sync; then, once the copy-in starts, the data,
        // CopyDone and Sync.
        feed(&mut r, &[bind(""), msg(b'E', &[b"\0", &0i32.to_be_bytes()]), sync()]);
        backend_says(&mut r, &[msg(b'2', &[]), msg(b'G', &[&[0u8][..], &0i16.to_be_bytes()])]);
        assert!(!r.backend_owes(), "in a copy-in the backend waits on the client");
        feed(&mut r, &[msg(b'd', &[b"1\n"]), msg(b'c', &[]), sync()]);
        r.held.as_mut().unwrap().bout.clear();
        backend_says(&mut r, &[msg(b'C', &[b"COPY 1\0"]), ready(b'I')]);
        assert!(r.releasable(), "one ReadyForQuery answers the copy");
        // A stray CopyDone outside any copy isn't counted: the next query is still owed.
        feed(&mut r, &[msg(b'c', &[]), query("SELECT 1")]);
        assert!(r.backend_owes());
    }


    #[test]
    fn statements_are_renamed_and_prepared_again_on_another_backend() {
        let mut r = relay();
        assert_eq!(feed(&mut r, &[parse("s0", "SELECT $1"), sync()]), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        let sent = split(std::mem::take(&mut r.held.as_mut().unwrap().bout));
        assert_eq!(sent[0].0, b'P');
        assert!(sent[0].1.starts_with(b"_roll_p1\0SELECT $1\0"), "renamed: {sent:?}");
        backend_says(&mut r, &[msg(b'1', &[]), ready(b'I')]);
        assert_eq!(split(std::mem::take(&mut r.cout)).iter().map(|m| m.0).collect::<Vec<_>>(), [b'1', b'Z']);
        assert!(r.releasable());
        r.detach();

        // On a new backend, Bind prepares it first, and its ParseComplete isn't the client's.
        assert_eq!(feed(&mut r, &[bind("s0"), sync()]), Flow::NeedBackend);
        r.attach(BackendState::default());
        r.client().unwrap();
        let sent = split(std::mem::take(&mut r.held.as_mut().unwrap().bout));
        assert_eq!(sent.iter().map(|m| m.0).collect::<Vec<_>>(), [b'P', b'B', b'S']);
        assert!(sent[0].1.starts_with(b"_roll_p1\0SELECT $1\0"));
        assert!(sent[1].1.starts_with(b"\0_roll_p1\0"), "bound by the backend's name");
        backend_says(&mut r, &[msg(b'1', &[]), msg(b'2', &[]), ready(b'I')]);
        assert_eq!(split(std::mem::take(&mut r.cout)).iter().map(|m| m.0).collect::<Vec<_>>(), [b'2', b'Z']);

        // Already there: bound as is.
        feed(&mut r, &[bind("s0"), sync()]);
        let sent = split(std::mem::take(&mut r.held.as_mut().unwrap().bout));
        assert_eq!(sent.iter().map(|m| m.0).collect::<Vec<_>>(), [b'B', b'S']);
        backend_says(&mut r, &[msg(b'2', &[]), ready(b'I')]);

        // After DEALLOCATE ALL in the client's own SQL its statements are gone, as directly: a
        // Bind of one is the backend's to refuse, and the name can be prepared again (review 7).
        feed(&mut r, &[query("DEALLOCATE ALL")]);
        backend_says(&mut r, &[msg(b'C', &[b"DEALLOCATE ALL\0"]), ready(b'I')]);
        r.held.as_mut().unwrap().bout.clear();
        r.cout.clear();
        feed(&mut r, &[bind("s0"), sync()]);
        let sent = split(std::mem::take(&mut r.held.as_mut().unwrap().bout));
        assert!(sent[0].1.starts_with(b"\0s0\0"), "{sent:?}");
        backend_says(&mut r, &[msg(b'E', &[b"SERROR\0C26000\0\0"]), ready(b'I')]);
        r.cout.clear();
        feed(&mut r, &[parse("s0", "SELECT $1"), sync()]);
        let sent = split(std::mem::take(&mut r.held.as_mut().unwrap().bout));
        assert!(sent[0].1.starts_with(b"_roll_p2\0"), "{sent:?}");
        backend_says(&mut r, &[msg(b'1', &[]), ready(b'I')]);
        r.cout.clear();

        // A failed injected Parse is the client's error where BindComplete would be.
        r.detach();
        r.attach(BackendState::default());
        feed(&mut r, &[bind("s0"), sync()]);
        let sent = split(std::mem::take(&mut r.held.as_mut().unwrap().bout));
        assert_eq!(sent.iter().map(|m| m.0).collect::<Vec<_>>(), [b'P', b'B', b'S']);
        backend_says(&mut r, &[msg(b'E', &[b"SERROR\0C42P01\0\0"]), ready(b'I')]);
        assert_eq!(split(std::mem::take(&mut r.cout)).iter().map(|m| m.0).collect::<Vec<_>>(), [b'E', b'Z']);
        assert!(r.held.as_ref().unwrap().st.stmts.is_empty(), "not prepared there after all");
    }

    #[test]
    fn closing_and_limits_are_answered_without_a_backend() {
        let mut r = relay();
        r.attach(BackendState::default());
        feed(&mut r, &[parse("a", "SELECT 1"), parse("b", "SELECT 2"), parse("c", "SELECT 3"), sync()]);
        backend_says(&mut r, &[msg(b'1', &[]), msg(b'1', &[]), msg(b'1', &[]), ready(b'I')]);
        r.cout.clear();
        r.detach();
        // The fourth is past the limit: an error, then everything to the Sync dropped.
        assert_eq!(feed(&mut r, &[parse("d", "SELECT 4"), bind("d"), sync()]), Flow::More);
        let out = split(std::mem::take(&mut r.cout));
        assert_eq!(out.iter().map(|m| m.0).collect::<Vec<_>>(), [b'E', b'Z']);
        assert!(String::from_utf8_lossy(&out[0].1).contains("54000"));
        // Close needs no backend; then there's room again.
        feed(&mut r, &[msg(b'C', &[b"Sa\0"]), sync()]);
        assert_eq!(split(std::mem::take(&mut r.cout)).iter().map(|m| m.0).collect::<Vec<_>>(), [b'3', b'Z']);
        assert_eq!(feed(&mut r, &[parse("a", "SELECT 5")]), Flow::NeedBackend);
        // An unknown statement is Postgres' error.
        let mut r2 = relay();
        feed(&mut r2, &[bind("nope"), sync()]);
        let out = split(std::mem::take(&mut r2.cout));
        assert!(String::from_utf8_lossy(&out[0].1).contains("26000"));
    }

    #[test]
    fn reported_settings_follow_the_client() {
        let mut r = relay();
        r.settings.insert("TimeZone".into(), "UTC".into());
        let mut st = BackendState::default();
        st.params.insert("TimeZone".into(), "Europe/Budapest".into());
        st.params.insert("is_superuser".into(), "off".into());
        feed(&mut r, &[query("SET TimeZone = 'Asia/Tokyo'")]);
        r.attach(st);
        r.client().unwrap();
        let sent = split(std::mem::take(&mut r.held.as_mut().unwrap().bout));
        assert_eq!(sent[0].1, b"SET TimeZone TO E'UTC'; \0");
        // The setup's answers are no one's; the client's own are the client's.
        backend_says(&mut r, &[parameter_status("TimeZone", "UTC"), msg(b'C', &[b"SET\0"]), ready(b'I')]);
        backend_says(&mut r, &[parameter_status("TimeZone", "Asia/Tokyo"), msg(b'C', &[b"SET\0"]), ready(b'I')]);
        let out = split(std::mem::take(&mut r.cout));
        assert_eq!(out.iter().map(|m| m.0).collect::<Vec<_>>(), [b'S', b'S', b'C', b'Z'], "is_superuser told, then the client's SET");
        assert_eq!(r.settings["TimeZone"], "Asia/Tokyo");
        assert!(r.releasable());
        assert_eq!(set_sql(&r.settings, &BTreeMap::new()), "SET TimeZone TO E'Asia/Tokyo'; ");
        assert_eq!(set_sql(&BTreeMap::from([("application_name".into(), "it's \\".into())]), &BTreeMap::new()), "SET application_name TO E'it''s \\\\'; ");
    }

    #[test]
    fn listen_ends_the_client_and_long_messages_stream() {
        let mut r = relay();
        feed(&mut r, &[query("LISTEN x")]);
        r.attach(BackendState::default());
        r.client().unwrap();
        r.held.as_mut().unwrap().st.inbox.extend_from_slice(&msg(b'C', &[b"LISTEN\0"]));
        let Close(Some(last)) = r.backend().unwrap_err() else { panic!() };
        assert!(String::from_utf8_lossy(&last).contains("0A000"));

        // A query of a megabyte, arriving in pieces, passes in pieces.
        let mut r = relay();
        r.attach(BackendState::default());
        let big = query(&"x".repeat(1 << 20));
        r.cin.extend_from_slice(&big[..1000]);
        r.client().unwrap();
        assert!(r.cin.is_empty() && r.held.as_ref().unwrap().bout.len() == 1000);
        r.cin.extend_from_slice(&big[1000..]);
        r.client().unwrap();
        assert_eq!(r.held.as_ref().unwrap().bout.len(), big.len());
        // A DataRow of a megabyte streams back the same way.
        let row = msg(b'D', &[&1i16.to_be_bytes(), &(1i32 << 20).to_be_bytes(), &vec![b'y'; 1 << 20]]);
        r.held.as_mut().unwrap().st.inbox.extend_from_slice(&row[..70_000]);
        r.backend().unwrap();
        r.held.as_mut().unwrap().st.inbox.extend_from_slice(&row[70_000..]);
        r.backend().unwrap();
        assert_eq!(r.cout, row);
    }
}
