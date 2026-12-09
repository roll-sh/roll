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
//!   [`Ledger`] and so to the endpoint's budget ([`Relay::flow_bytes`]): its buffers both ways and
//!   its backend's, the answers it's owed and the texts its pending `Parse`s hold, its statements'
//!   names and texts with a fixed cost each (the unnamed one's too, and the backend's copies), the
//!   maps' capacity and the reported settings. What's freed is given back (a `Close`, a
//!   `DEALLOCATE`, a backend's statements dropped, a grown buffer or map shrunk). A client's read
//!   reserves its room first (512 bytes when nothing is in flight, so an idle client holds about
//!   3 KiB); out of room, the proxy stops reading the client and looks again shortly, never ending
//!   it for that ([`Relay::read_rooms`]). A message read whole (a statement, kept to prepare again)
//!   is admitted with its whole room, within a quarter of the endpoint's budget for admissions
//!   together, and nothing more of it is read until then; kept statements may hold three quarters.
//!   A statement too large ever to fit is refused by its size (`54000`); every other message passes
//!   through in pieces. A backend's read is never held back (only its answers drain what's owed):
//!   it's counted after, and with the client's output full it reads only the rest of the message
//!   in progress, so it adds at most about 256 KiB of capacity per held backend.
//! - **B: no wait without a timer.** A held backend waits under the proxy's idle limit in every
//!   state but one: an answer Postgres is known to owe (a `Sync`, a `Query`, or an `Execute` a
//!   `Flush` or `Sync` followed), outside a copy-in, the client not in the middle of a message
//!   ([`Relay::backend_owes`]); and a message partly arrived is under it too, backend or not
//!   ([`Relay::plan`]). Where the proxy couldn't tell whose answer is whose, it refuses the
//!   protocol rather than guess: a `Query` while extended-protocol messages that can fail wait
//!   for their `Sync` is `08P01`. A `Sync` in a copy-in is passed on as nothing owed, as Postgres
//!   ignores it.
//!
//! `relay_sim.rs` drives this module with many clients misbehaving on one endpoint against a
//! backend model, and checks both invariants by measurement after every step, and that every
//! client that reads normally completes.

use crate::pool::{BackendState, Ledger, refusal};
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
/// A portal no client names: closing it answers `CloseComplete` and touches nothing, which is
/// what a client's `Close` of a statement turns into (its statement stays for others).
const NO_PORTAL: &[u8] = b"_roll_none";

/// What a client sent and is still answered for, in the order the backend answers.
enum Item {
    Parse(Parsed),
    /// With how many copies the client had ended (`CopyDone`, `CopyFail`) when it sent it: a
    /// `Sync` sent during a copy-in is ignored (libpq and tokio-postgres send one right after a
    /// COPY's `Execute`), so it's answered by no `ReadyForQuery`.
    Sync(u64),
    /// `Query` or `FunctionCall`: answered up to a `ReadyForQuery` of its own.
    Query,
    /// `Execute`: once a `Flush` or `Sync` follows it (`true`), owed until its `CommandComplete`,
    /// `EmptyQueryResponse`, `PortalSuspended` or error; before, the backend may keep its answer
    /// buffered, and the client is waited on.
    Execute(bool),
    /// The proxy's own `SET`s of the client's settings, answered to no one.
    Setup,
}

struct Parsed {
    /// The proxy's own, answered to no one.
    swallow: bool,
    /// The client's name for it, when the client sent it.
    client: Option<Bytes>,
    body: Bytes,
    /// Its name on the backend.
    name: Bytes,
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
    /// The statement texts its pending `Parse`s hold, charged in the flow.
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
    /// Copies the client ended on it, and copy-ins it started.
    copy_ends: u64,
    copies: u64,
    /// A command that can leave session state behind ran on it (its tag said so): its release
    /// checks all of it, not just advisory locks.
    pub hinted: bool,
    /// How many bytes of its inbox the next whole message needs.
    pub need: usize,
}

impl Held {
    fn push(&mut self, i: Item) {
        if let Item::Parse(p) = &i {
            self.pending_bytes += p.body.len();
        }
        self.pending.push_back(i);
    }

    fn pop(&mut self) -> Option<Item> {
        let i = self.pending.pop_front()?;
        if let Item::Parse(p) = &i {
            self.pending_bytes -= p.body.len();
        }
        Some(i)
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
    /// The last client read found no room: the loop looks again shortly.
    refused: bool,
    pub held: Option<Held>,
}

impl Relay {
    pub fn new(max_stmts: usize, ledger: Ledger) -> Relay {
        Relay {
            stmts: HashMap::new(),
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
            refused: false,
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
        let mut h = Held { st, bout: BytesMut::new(), pending: VecDeque::new(), unsynced: false, open: false, pending_bytes: 0, skipping: false, unnamed_here: false, pass: 0, swallow: false, status: b'I', need: 0, copy_ends: 0, copies: 0, hinted: false };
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
        // A message waiting to be admitted is read no further until it is.
        !self.awaiting_room() && self.cin.len() < self.read_cap() && self.cout.len() < AHEAD && self.held.as_ref().is_none_or(|h| h.bout.len() < AHEAD)
    }

    /// What this connection's buffers and owed answers take in rolld now (the ledger's flow).
    pub fn flow_bytes(&self) -> usize {
        let params = |m: &BTreeMap<String, String>| m.iter().map(|(k, v)| k.len() + v.len() + 64).sum::<usize>();
        self.cin.capacity().max(self.admitted)
            + self.cout.capacity()
            + self.stmts.capacity() * 64
            + self.hinting.capacity() * 32
            + params(&self.seen)
            + params(&self.settings)
            + self.held.as_ref().map_or(0, |h| {
                h.bout.capacity() + h.st.inbox.capacity() + h.pending.capacity() * ITEM_COST + h.pending_bytes + h.st.stmts.capacity() * 64 + h.st.stmts.len() * STMT_COST + params(&h.st.params)
            })
    }

    /// How much to read from the client and from the backend now (invariant A). The ledger is
    /// brought up to what the connection holds, and a client's read takes room reserved for it
    /// first (none: no read, the backpressure), or the room its whole message was admitted with.
    /// A backend's read is never held back by the ledger: only its answers drain what's owed.
    pub fn read_rooms(&mut self) -> (usize, usize) {
        self.trim();
        let flow = self.flow_bytes();
        self.ledger.settle(flow);
        // A client with nothing in flight reads a little first: an idle one holds no more.
        let chunk = if self.held.is_none() && self.cin.is_empty() && self.cout.is_empty() { IDLE_READ } else { READ_CHUNK };
        self.refused = false;
        let client = if self.admitted_room() > 0 {
            self.admitted_room()
        } else if !self.wants_client() {
            0
        } else if self.ledger.reserve(chunk) {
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
    /// `sim.rs` both follow it.
    pub fn plan(&mut self) -> Plan {
        let (client, backend) = self.read_rooms();
        // A message partly arrived is waited on under the limit too, held or not (a half-sent one
        // holds its room).
        let timer = self.need > 0 || self.held.as_ref().is_some_and(|h| h.bout.len() < AHEAD) && !self.backend_owes();
        Plan { client, backend, timer, retry: self.awaiting_room() || self.refused }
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
            if b.is_empty() && b.capacity() > IDLE_READ {
                *b = BytesMut::new();
            } else if b.capacity() > 2 * AHEAD && b.len() < AHEAD {
                *b = BytesMut::from(&b[..]);
            }
        };
        shrink(&mut self.cin);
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
            && self.held.as_ref().is_some_and(|h| h.copies <= h.copy_ends && h.pending.iter().any(|i| !matches!(i, Item::Parse(_) | Item::Execute(false))))
    }

    /// Whether the backend can go back to its pool: idle, everything the client sent answered
    /// and written, nothing sent since.
    pub fn releasable(&self) -> bool {
        self.held.as_ref().is_some_and(|h| {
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
                    let m = self.cin.split_to(5 + len);
                    // In a copy-in Postgres ignores a Sync (and a Flush): passed on as nothing to
                    // answer, and the copy goes on.
                    if let Some(h) = self.held.as_mut()
                        && h.copies > h.copy_ends
                    {
                        h.bout.extend_from_slice(&m);
                        continue;
                    }
                    if let Some(h) = self.held.as_mut() {
                        for i in h.pending.iter_mut() {
                            if let Item::Execute(flushed) = i {
                                *flushed = true;
                            }
                        }
                    }
                    match (self.held.as_mut(), tag) {
                        (Some(h), b'H') => h.bout.extend_from_slice(&m),
                        (Some(h), _) => {
                            h.bout.extend_from_slice(&m);
                            h.push(Item::Sync(h.copy_ends));
                            h.unsynced = false;
                            h.open = false;
                            h.skipping = false;
                        }
                        // No backend means idle: nothing before it went anywhere.
                        (None, b'S') => {
                            self.skip = false;
                            self.cout.extend_from_slice(&ready(b'I'));
                        }
                        (None, _) => {}
                    }
                    None
                }
                // Copy data outside a copy: Postgres ignores it too.
                b'd' | b'c' | b'f' => {
                    if let Some(h) = self.held.as_mut() {
                        // Only one that ends a copy-in the backend started counts: a stray one
                        // outside a copy is ignored by Postgres too.
                        if tag != b'd' && h.copies > h.copy_ends {
                            h.copy_ends += 1;
                        }
                        self.forward(len);
                    } else {
                        self.cin.advance(5);
                        self.drop = len;
                    }
                    None
                }
                b'Q' | b'F' => {
                    let Some(h) = self.held.as_mut() else { return Ok(Flow::NeedBackend) };
                    // After extended-protocol messages with no Sync yet, whose answer an error
                    // would be can't be told: not taken (invariant B).
                    if h.open {
                        return Err(fatal("08P01", "a simple Query while extended-protocol messages wait for their Sync isn't taken on the pooled URL: send Sync first"));
                    }
                    if tag == b'Q' {
                        // A simple query drops the unnamed statement, as Postgres does.
                        set_unnamed(&mut self.unnamed, &mut self.ledger, Unnamed::None);
                        self.unnamed_hints = false;
                        h.unnamed_here = false;
                    }
                    h.push(Item::Query);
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
                        h.push(Item::Execute(false));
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
            self.admitted = need;
            let mut exact = BytesMut::with_capacity(need);
            exact.extend_from_slice(&self.cin);
            self.cin = exact;
        }
        Ok(())
    }

    /// The message waited on whole is in (or no longer waited on): its admission is given back.
    fn done_waiting(&mut self) {
        if self.admitted > 0 {
            self.admitted = 0;
            self.ledger.unadmit();
        }
    }

    /// Pass the current message on to the backend, as it arrives.
    fn forward(&mut self, len: usize) {
        let h = self.held.as_mut().expect("a held backend");
        h.bout.extend_from_slice(&self.cin.split_to(5));
        self.pass = len;
    }

    /// Answer the current message with an error of the proxy's own. With no backend held, it's an
    /// `ERROR` and messages up to the next `Sync` are dropped, as Postgres does; with one held
    /// (mid-pipeline, or in a transaction the backend would have to fail too) the session ends.
    fn refuse(&mut self, len: usize, code: &str, text: &str) -> Result<Option<Flow>, Close> {
        if self.held.is_some() {
            return Err(fatal(code, text));
        }
        self.cin.advance(5);
        self.drop = len;
        self.cout.extend_from_slice(&error_with("ERROR", code, text));
        self.skip = true;
        Ok(None)
    }

    /// The `n` names (each ended by a 0) at the start of the current message's body, once they've
    /// arrived; `Err` when they can't be read.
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
        self.done_waiting();
        Ok(Some(out))
    }

    fn parse(&mut self, len: usize) -> Result<Option<Flow>, Close> {
        let Some(names) = self.names(len, 1)? else { return Ok(Some(Flow::More)) };
        let name = Bytes::copy_from_slice(&self.cin[5..][names[0].clone()]);
        let body_len = len - name.len() - 1;
        if name.is_empty() {
            // Kept like a named one, to prepare again on another backend (read whole before a
            // backend is asked for); one too large ever to hold passes through, kept nowhere.
            let keepable = body_len <= MAX_PARSE && self.ledger.fits_message(5 + len + stmt_cost(b"", body_len));
            if keepable && !self.whole(len)? {
                return Ok(Some(Flow::More));
            }
            let Some(h) = self.held.as_mut() else { return Ok(Some(Flow::NeedBackend)) };
            if !keepable {
                set_unnamed(&mut self.unnamed, &mut self.ledger, Unnamed::TooBig);
                self.unnamed_hints = false;
                h.unnamed_here = true;
                h.push(Item::Parse(Parsed { swallow: false, client: None, body: Bytes::new(), name: Bytes::new() }));
                h.unsynced = true;
                h.open = true;
                self.forward(len);
                self.scan = (len > 0).then(Scan::default);
                return Ok(None);
            }
            let m = self.cin.split_to(5 + len);
            let body = Bytes::copy_from_slice(&m[6..]);
            self.unnamed_hints = hints(&body);
            h.hinted |= self.unnamed_hints;
            set_unnamed(&mut self.unnamed, &mut self.ledger, Unnamed::Some(body));
            h.unnamed_here = true;
            // The error path reads no unnamed body: none kept twice.
            h.push(Item::Parse(Parsed { swallow: false, client: Some(Bytes::new()), body: Bytes::new(), name: Bytes::new() }));
            h.unsynced = true;
            h.open = true;
            h.bout.extend_from_slice(&m);
            return Ok(None);
        }
        if self.stmts.contains_key(&name) {
            return self.refuse(len, "42P05", &format!("prepared statement \"{}\" already exists", String::from_utf8_lossy(&name)));
        }
        if self.stmts.len() >= self.max_stmts {
            let text = format!("too many prepared statements on the pooled URL: a connection keeps at most {} (close some, or use the direct URL)", self.max_stmts);
            return self.refuse(len, "54000", &text);
        }
        // A named statement is read whole and kept, to prepare again on another backend: one
        // that can't be is refused by its size, before any of it is read.
        if body_len > MAX_PARSE || !self.ledger.fits_message(5 + len + stmt_cost(&name, body_len)) {
            let text = format!("a prepared statement of {body_len} bytes is more than the pooled URL keeps (at most {MAX_PARSE}): use the direct URL (DATABASE_URL)");
            return self.refuse(len, "54000", &text);
        }
        if !self.whole(len)? {
            return Ok(Some(Flow::More));
        }
        if self.held.is_none() {
            return Ok(Some(Flow::NeedBackend));
        }
        if !self.ledger.keep(stmt_cost(&name, body_len)) {
            return self.refuse(len, "54000", &refusal("statement text"));
        }
        let m = self.cin.split_to(5 + len);
        let body = Bytes::copy_from_slice(&m[5 + name.len() + 1..]);
        self.stmts.insert(name.clone(), body.clone());
        let hinted = hints(&body);
        if hinted {
            self.hinting.insert(name.clone());
        }
        let h = self.held.as_mut().unwrap();
        h.hinted |= hinted;
        let bname = h.st.fresh_name();
        h.st.stmts.insert(body.clone(), bname.clone());
        h.bout.extend_from_slice(&parse_message(&bname, &body));
        h.push(Item::Parse(Parsed { swallow: false, client: Some(name), body, name: bname }));
        h.unsynced = true;
        h.open = true;
        Ok(None)
    }

    /// The backend's name for the client's statement `name` (the unnamed one too), prepared on it
    /// first if it isn't yet. `Err(())`: the client has no such statement.
    fn backend_name(&mut self, name: &[u8]) -> Result<Bytes, ()> {
        let h = self.held.as_mut().expect("a held backend");
        if name.is_empty() {
            if !h.unnamed_here
                && let Unnamed::Some(body) = &self.unnamed
            {
                h.bout.extend_from_slice(&parse_message(b"", body));
                h.push(Item::Parse(Parsed { swallow: true, client: None, body: body.clone(), name: Bytes::new() }));
                h.unnamed_here = true;
            }
            return Ok(Bytes::new());
        }
        let body = self.stmts.get(name).ok_or(())?;
        if let Some(n) = h.st.stmts.get(body) {
            return Ok(n.clone());
        }
        let n = h.st.fresh_name();
        h.st.stmts.insert(body.clone(), n.clone());
        h.bout.extend_from_slice(&parse_message(&n, body));
        h.push(Item::Parse(Parsed { swallow: true, client: None, body: body.clone(), name: n.clone() }));
        Ok(n)
    }

    /// A name that no backend has, for a statement the client doesn't have: the backend answers
    /// with Postgres' own error, in the transaction's own order.
    fn missing(name: &[u8]) -> Bytes {
        if name.starts_with(b"_roll_") { Bytes::from_static(b"_roll_missing") } else { Bytes::copy_from_slice(name) }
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
            let text = format!("prepared statement \"{}\" does not exist", String::from_utf8_lossy(stmt));
            return self.refuse(len, "26000", &text);
        }
        if self.held.is_none() {
            return Ok(Some(Flow::NeedBackend));
        }
        let stmt = Bytes::copy_from_slice(stmt);
        let bname = if known { self.backend_name(&stmt).expect("known") } else { Self::missing(&stmt) };
        // Running a statement whose text hints at session state makes the release check it.
        let hinted = if stmt.is_empty() { self.unnamed_hints } else { self.hinting.contains(&stmt) };
        let portal = Bytes::copy_from_slice(&self.cin[5..][names[0].clone()]);
        let prefix = names[1].end + 1;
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
                    return self.refuse(len, "26000", &format!("prepared statement \"{}\" does not exist", String::from_utf8_lossy(&name)));
                }
                if self.held.is_none() {
                    return Ok(Some(Flow::NeedBackend));
                }
                let bname = if known { self.backend_name(&name).expect("known") } else { Self::missing(&name) };
                self.cin.advance(5 + len);
                let h = self.held.as_mut().unwrap();
                h.bout.extend_from_slice(&target_message(b'D', b'S', &bname));
                h.unsynced = true;
                h.open = true;
            }
            (b'C', b'S') => {
                let mut freed = None;
                if name.is_empty() {
                    set_unnamed(&mut self.unnamed, &mut self.ledger, Unnamed::None);
                    self.unnamed_hints = false;
                } else if let Some(body) = self.stmts.remove(&name) {
                    self.ledger.unkeep(stmt_cost(&name, body.len()));
                    self.hinting.remove(&name);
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
                    None => self.cout.extend_from_slice(&message(b'3', &[])),
                }
            }
            (b'C', b'P') if self.held.is_none() => {
                // Portals live inside a transaction: with no backend there are none.
                self.cin.advance(5 + len);
                self.cout.extend_from_slice(&message(b'3', &[]));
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
        let Relay { held, stmts, unnamed, settings, seen, cout, ledger, hinting, .. } = self;
        let Some(h) = held.as_mut() else { return Ok(()) };
        loop {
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
                h.copy_ends = h.copy_ends.max(h.copies);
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
                        if matches!(i, Item::Sync(_) | Item::Query) {
                            break;
                        }
                    }
                    h.status = body.first().copied().unwrap_or(b'I');
                }
                b'E' if !matches!(h.pending.front(), Some(Item::Query)) => {
                    // An extended-protocol error: the backend skips to the next Sync, so what
                    // was prepared since never was; with no Sync on its way, what the client
                    // sends until one is dropped here too.
                    h.skipping = true;
                    while matches!(h.pending.front(), Some(Item::Parse(_) | Item::Query | Item::Execute(_))) {
                        if let Some(Item::Parse(p)) = h.pop() {
                            if p.client.as_deref() == Some(b"") {
                                set_unnamed(unnamed, ledger, Unnamed::None);
                            } else if let Some(name) = &p.client
                                && stmts.get(name) == Some(&p.body)
                            {
                                stmts.remove(name);
                                hinting.remove(name);
                                ledger.unkeep(stmt_cost(name, p.body.len()));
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
                // A copy-in: the Syncs sent before the copy's end are ignored, as Postgres does.
                b'G' => {
                    let k = h.copies;
                    h.copies += 1;
                    h.pending.retain(|i| !matches!(i, Item::Sync(e) if *e == k));
                }
                // An Execute's end: CommandComplete, EmptyQueryResponse, PortalSuspended.
                b'I' | b's' if matches!(h.pending.front(), Some(Item::Execute(_))) => {
                    h.pop();
                }
                b'C' => {
                    if matches!(h.pending.front(), Some(Item::Execute(_))) {
                        h.pop();
                    }
                    let tag_text = body.strip_suffix(b"\0").unwrap_or(body);
                    if tag_text == b"LISTEN" {
                        return Err(fatal("0A000", "LISTEN isn't supported on the pooled URL: use DATABASE_URL"));
                    }
                    if tag_text.starts_with(b"DEALLOCATE") || tag_text == b"DISCARD ALL" {
                        h.st.stmts.clear();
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

/// The client's unnamed statement now `new`, kept in the ledger if it fits (otherwise it's on the
/// backend it was sent to and nowhere else, as one too long to keep).
fn set_unnamed(unnamed: &mut Unnamed, ledger: &mut Ledger, new: Unnamed) {
    if let Unnamed::Some(old) = unnamed {
        ledger.unkeep(stmt_cost(b"", old.len()));
    }
    *unnamed = match new {
        Unnamed::Some(body) if ledger.keep(stmt_cost(b"", body.len())) => Unnamed::Some(body),
        Unnamed::Some(_) => Unnamed::TooBig,
        other => other,
    };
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
        Relay::new(3, Ledger::new(Budget::new(usize::MAX), 1 << 20))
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
        let mut r = Relay::new(10, Ledger::new(Budget::new(usize::MAX), 256 * 1024));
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
        let budget = Budget::new(4000);
        let (mut a, mut b) = (Relay::new(10, Ledger::new(budget.clone(), 1 << 20)), Relay::new(10, Ledger::new(budget.clone(), 1 << 20)));
        a.attach(BackendState::default());
        b.attach(BackendState::default());
        feed(&mut a, &[parse("s", &"x".repeat(2000))]);
        assert_eq!(a.stmts.len(), 1);
        assert!(b.client().is_ok() && { b.cin.extend_from_slice(&parse("s", &"x".repeat(1000))); b.client().is_err() }, "past the endpoint's share for statements");
        drop(a);
        // A connection out of room isn't read (backpressure), and has room again as it's freed.
        let mut ledger = Ledger::new(Budget::new(usize::MAX), 64 * 1024);
        assert!(ledger.reserve(32 * 1024) && ledger.reserve(32 * 1024) && !ledger.reserve(1));
        ledger.settle(16 * 1024);
        assert!(ledger.reserve(16 * 1024));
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

        // After DEALLOCATE ALL in the client's own SQL it's prepared again, by a new name.
        feed(&mut r, &[query("DEALLOCATE ALL")]);
        backend_says(&mut r, &[msg(b'C', &[b"DEALLOCATE ALL\0"]), ready(b'I')]);
        r.held.as_mut().unwrap().bout.clear();
        r.cout.clear();
        feed(&mut r, &[bind("s0"), sync()]);
        let sent = split(std::mem::take(&mut r.held.as_mut().unwrap().bout));
        assert!(sent[0].1.starts_with(b"_roll_p2\0"), "{sent:?}");

        // A failed injected Parse is the client's error where BindComplete would be.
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
