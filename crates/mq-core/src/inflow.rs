//! What this node's connections have sent and no queue has taken yet: messages that have only half arrived, those that wait in a
//! channel's mailbox, and open transactions.
//!
//! It is counted for each connection, not for each message. A connection is one stream of bytes: while it isn't read on for one
//! message, none of its others gets to its end either. A connection that finds no room is only held back: what is here stays, and
//! it is read on once there is room.
//!
//! Shares and turns go by whose a connection is ([`Whose`]), called its owner here: the account that pays for its vhost, or the
//! vhost by itself.
//!
//! What waits in a mailbox goes on without the client. A half message or a transaction ends only if the client is read on
//! ([`Part::stays`]). So that nobody waits for ever, one connection of each owner has a turn to go on past what the owner may have,
//! and one of the node past what the node has. While others wait a turn takes [`TURN`], and then its connection waits again, with
//! what it has.
//!
//! - **Who's next:** the one that holds the least, and every other time the one that has waited longest; of the node's by owners
//!   first. So whoever waits has a turn after two for each that waited before, at the latest. Between two turns there may be
//!   [`LONG`], if somebody has to give way first.
//! - **The most of a node:** [`Bounds::node`], one [`Bounds::conn`] of whose turn it is, and one of those whose turns are over. Of
//!   4 GiB these are 256 and 160, so 576 MiB.
//! - **Who gives way** ([`Source::told`]), only while others wait: whoever sends nothing or next to nothing, and if those whose
//!   turns are over hold too much for another turn, the largest of them.
//!
//! As long as nobody waits there is hardly a lock here: a connection takes more room than it needs and keeps it, and those who
//! wait take back what isn't in use.
//!
//! (Not counted: the one frame that a connection is just reading, and [`FREE`].)

use crate::Whose;
use parking_lot::Mutex;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed, Ordering::SeqCst};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// The most of it, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub node: usize,
    pub owner: usize,
    /// Of one connection. More than this of what only its client can end isn't waited for: nobody else could make room.
    pub conn: usize,
}

impl Bounds {
    /// For a node with so much memory (a sixteenth of it) and messages of up to `max` bytes.
    pub fn new(memory: u64, max: u64) -> Bounds {
        let conn = (max as usize).saturating_mul(10).max(1 << 20);
        let node = ((memory / 16) as usize).clamp(128 << 20, 512 << 20);
        Bounds { node, owner: node / 2, conn }
    }
}

/// So much of a connection isn't counted.
pub const FREE: usize = 16 << 10;
/// What a message takes besides its bytes, about.
const EACH: usize = 1 << 10;
/// What a connection takes to spare: as much as it has, but no less and no more than this.
const SPARE: (usize, usize) = (64 << 10, 256 << 10);
/// Whoever sent nothing for so long gives way to those who wait...
const SILENT_FOR: Duration = Duration::from_secs(20);
/// ...or less than this a second...
const SLOWEST: u64 = 256 << 10;
/// ...for so long.
const SLOW_FOR: Duration = Duration::from_secs(120);
/// So long one connection goes past what the node or its owner has while others wait. Then it waits again, with what it has.
const TURN: Duration = Duration::from_secs(20);
/// Once somebody has waited for so long and there are no more turns, one of those that didn't get on for as long gives way.
const LONG: Duration = Duration::from_secs(30);
/// While there is an alarm everybody is held back by this node. Only after so long the largest have to go.
const ALARM: Duration = Duration::from_secs(120);
/// Whoever was told to give way and doesn't isn't waited for longer than this.
const REACTS_IN: Duration = Duration::from_secs(2);
/// How often somebody who waits looks for one who is to give way.
const LOOK: Duration = Duration::from_millis(500);

/// All connections of a node.
pub struct Inflow {
    bounds: Bounds,
    state: Mutex<State>,
    /// How many wait.
    waiting: AtomicUsize,
}

#[derive(Default)]
struct State {
    next: u64,
    held: usize,
    owners: HashMap<Arc<str>, Owner>,
    /// Those that hold something or wait.
    conns: HashMap<u64, One>,
    /// The connection that goes past what the node has.
    past: Option<Past>,
    looked: Option<Instant>,
    /// There is an alarm: this node holds everybody back who publishes.
    alarm: bool,
    /// Since when there is one for its memory. (Whoever gives way frees no disk.)
    memory: Option<Instant>,
    /// How often somebody's turn came.
    turns: u64,
    /// Who holds what is only watched while somebody waits: a number for each such time.
    watch: u64,
}

#[derive(Clone, Copy)]
struct Past {
    id: u64,
    /// What it held before. Once it's back there, another may.
    from: usize,
    since: Instant,
}

#[derive(Default)]
struct Owner {
    held: usize,
    /// How many wait or hold something.
    conns: usize,
    /// The connection that goes past what the owner may have.
    past: Option<Past>,
    /// Who waits for the owner's room, and who for the node's.
    of_owner: Line,
    of_node: Line,
    /// When it was last its turn to go past the node's, and how often one's of its own came.
    had: u64,
    turns: u64,
}

/// Those that wait.
#[derive(Default)]
struct Line {
    least: BTreeSet<Turn>,
    longest: BTreeSet<(u64, u64)>,
}

impl Line {
    fn insert(&mut self, turn: Turn) {
        self.least.insert(turn);
        self.longest.insert((turn.1, turn.2));
    }

    fn remove(&mut self, turn: &Turn) {
        self.least.remove(turn);
        self.longest.remove(&(turn.1, turn.2));
    }

    fn is_empty(&self) -> bool {
        self.least.is_empty()
    }

    /// Whose turn is the next, if so many were before.
    fn first(&self, turns: u64) -> Option<u64> {
        if turns.is_multiple_of(2) { self.least.first().map(|t| t.2) } else { self.longest.first().map(|t| t.1) }
    }
}

/// (What it holds, when it came, who.)
type Turn = (usize, u64, u64);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lacks {
    OfOwner,
    OfNode,
}

struct One {
    owner: Arc<str>,
    held: usize,
    here: Arc<Here>,
    waits: Option<(Lacks, Turn, Instant)>,
    /// Since when it's looked at, and how much had come of it then.
    since: Option<(u64, Instant, u64)>,
    /// When it last sent something, as far as was seen, and how much had come. (Or when it could.)
    last: (Instant, u64),
    /// When something last came, whoever's fault it is.
    moved: (Instant, u64),
    told: Option<Instant>,
    /// It had its turn, and wasn't done when that was over.
    had: bool,
}

/// What is here of one connection.
struct Here {
    of: Arc<Inflow>,
    id: u64,
    owner: Arc<str>,
    now: AtomicUsize,
    /// What of that only the client can end.
    stays: AtomicUsize,
    /// What it has room for. (Changed under the lock only.)
    held: AtomicUsize,
    /// It stands in a line.
    waits: AtomicBool,
    /// All that ever came.
    all: AtomicU64,
    /// It's this node that doesn't read on just now.
    busy: AtomicUsize,
    /// The connection is gone, and only what its channels still have is left.
    gone: AtomicBool,
    told: Notify,
    room: Notify,
}

/// One connection.
pub struct Source {
    here: Arc<Here>,
}

/// One message of a connection. What is here of it is counted until this is dropped, which is once a queue has taken it.
pub struct Part {
    here: Arc<Here>,
    n: usize,
    stays: bool,
}

/// While it lives, it isn't the client's fault that nothing comes.
pub struct Busy(Arc<Here>);

impl Part {
    /// So many bytes of it are here now.
    pub fn is(&mut self, bytes: usize) {
        let n = bytes + EACH;
        if n > self.n {
            self.here.all.fetch_add((n - self.n) as u64, Relaxed);
        }
        self.count(n);
    }

    fn count(&mut self, n: usize) {
        let was = std::mem::replace(&mut self.n, n);
        if n > was {
            self.here.now.fetch_add(n - was, SeqCst);
            if self.stays {
                self.here.stays.fetch_add(n - was, Relaxed);
            }
        } else if n < was {
            if self.stays {
                self.here.stays.fetch_sub(was - n, Relaxed);
            }
            let (now, conn) = (self.here.now.fetch_sub(was - n, SeqCst), self.here.of.bounds.conn);
            if now > conn && now - (was - n) <= conn {
                self.here.room.notify_one();
            }
            // (Whoever begins to wait says so first, and then looks at what is here. A little that isn't used waits for the next look
            // at all: or every message would take the lock.)
            let unused = self.here.held.load(SeqCst).saturating_sub(needs(now - (was - n)));
            if unused >= 2 * SPARE.0 && self.here.of.waiting.load(SeqCst) > 0 || self.here.gone.load(SeqCst) {
                self.here.less();
            }
        }
    }

    /// All of it is here, so many bytes, and it goes on without the client.
    pub fn whole(&mut self, bytes: usize) {
        self.stays(false);
        self.is(bytes);
    }

    /// Whether only the client can end it: it's half here, or in a transaction.
    pub fn stays(&mut self, stays: bool) {
        if stays != self.stays {
            self.stays = stays;
            if stays { self.here.stays.fetch_add(self.n, Relaxed) } else { self.here.stays.fetch_sub(self.n, Relaxed) };
        }
    }

    /// There is more than one connection may have of what only its client can end.
    pub fn too_much(&self) -> bool {
        self.here.too_much()
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        self.count(0);
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Relaxed);
    }
}

impl Inflow {
    pub fn new(bounds: Bounds) -> Arc<Inflow> {
        Arc::new(Inflow { bounds, state: Default::default(), waiting: Default::default() })
    }

    /// A connection to `vhost`, which is `whose`.
    pub fn source(self: &Arc<Self>, whose: &Whose, vhost: &str) -> Source {
        let id = {
            let mut s = self.state.lock();
            s.next += 1;
            s.next
        };
        let here = Here {
            of: self.clone(),
            id,
            owner: match whose {
                Whose::Account(account) => account.clone(),
                Whose::Operators | Whose::Unknown => format!("vhost {vhost}").into(),
            },
            now: Default::default(),
            stays: Default::default(),
            held: Default::default(),
            waits: Default::default(),
            all: Default::default(),
            busy: Default::default(),
            gone: Default::default(),
            told: Default::default(),
            room: Default::default(),
        };
        Source { here: Arc::new(here) }
    }

    /// Whether there is an alarm, and whether it's for the node's memory. The broker says so once, and nobody who asks for room.
    pub fn alarm(&self, any: bool, memory: bool) {
        let mut s = self.state.lock();
        let now = Instant::now();
        s.memory = if memory { s.memory.or(Some(now)) } else { None };
        if std::mem::replace(&mut s.alarm, any) && !any {
            // What nobody could do meanwhile isn't held against them.
            s.watch += 1;
            for c in s.conns.values_mut() {
                c.moved.0 = now;
                c.waits.iter_mut().for_each(|(_, _, at)| *at = now);
            }
            [&mut s.past].into_iter().flatten().for_each(|p| p.since = now);
            s.owners.values_mut().flat_map(|v| &mut v.past).for_each(|p| p.since = now);
        }
    }

    /// How much room is taken now.
    pub fn held(&self) -> usize {
        self.state.lock().held
    }

    /// How many connections wait for room.
    pub fn waiting(&self) -> usize {
        self.waiting.load(Relaxed)
    }
}

/// What it needs room for with so much here.
fn needs(now: usize) -> usize {
    if now <= FREE { 0 } else { now }
}

impl Here {
    fn too_much(&self) -> bool {
        self.stays.load(Relaxed) > self.of.bounds.conn
    }

    /// Less is here, and others wait.
    fn less(&self) {
        let mut s = self.of.state.lock();
        s.settle(self.id, &self.of.bounds);
        s.wake(&self.owner);
    }
}

impl State {
    /// What `id` lacks for `n` more.
    fn lacks(&self, id: u64, owner: &Arc<str>, n: usize, b: &Bounds) -> Option<Lacks> {
        let none = Owner::default();
        let v = self.owners.get(owner).unwrap_or(&none);
        let mine = |past: Option<Past>| past.is_some_and(|p| p.id == id);
        // Whoever goes past the node's needs no room of the owner's: or it and one that goes past the owner's could wait for each
        // other. (Within reason: those whose turn was over and who couldn't give way have to end first.)
        if mine(self.past) && v.held + n <= b.owner + 2 * (b.conn + SPARE.1) {
            return None;
        }
        // (Whoever's turn was ended may still have what they took. The next begins only while there's no more than one such: or they
        // would add up.)
        if v.held + n > b.owner && !mine(v.past) && (v.past.is_some() || v.held > b.owner + b.conn || v.of_owner.first(v.turns).is_some_and(|first| first != id)) {
            return Some(Lacks::OfOwner);
        }
        let full = self.held + n > Self::of_node(v.held + n, b) && !mine(self.past);
        (full && (self.past.is_some() || self.held > b.node + b.conn || self.first().is_some_and(|first| first != id))).then_some(Lacks::OfNode)
    }

    /// Whose turn to go past the node's is the next.
    fn first(&self) -> Option<u64> {
        let waits = self.owners.values().filter(|v| !v.of_node.is_empty());
        let v = match self.turns % 2 {
            0 => waits.min_by_key(|v| v.held),
            _ => waits.min_by_key(|v| v.of_node.longest.first().map(|t| t.0.max(v.had))),
        };
        v?.of_node.first(self.turns)
    }

    /// How full the node may be for a owner that is to hold so much: the last quarter is for those who hold little.
    fn of_node(owner: usize, b: &Bounds) -> usize {
        if owner > b.node / 16 { b.node / 4 * 3 } else { b.node }
    }

    fn take(&mut self, id: u64, n: usize, b: &Bounds) {
        let Some(c) = self.conns.get_mut(&id) else { return };
        let past = Past { id, from: c.held, since: Instant::now() };
        c.held += n;
        c.here.held.store(c.held, SeqCst);
        self.held += n;
        let v = self.owners.get_mut(&c.owner).expect("one of it is known");
        v.held += n;
        if self.held > Self::of_node(v.held, b) && self.past.is_none() {
            self.past = Some(past);
            (self.turns, self.next, v.had) = (self.turns + 1, self.next + 1, self.next + 1);
        }
        if v.held > b.owner && v.past.is_none() && self.past.is_none_or(|p| p.id != id) {
            v.past = Some(past);
            v.turns += 1;
        }
    }

    /// Take back what `id` doesn't use.
    fn settle(&mut self, id: u64, b: &Bounds) {
        let Some(c) = self.conns.get_mut(&id) else { return };
        let mut to = needs(c.here.now.load(SeqCst));
        if to < c.held {
            // More may come meanwhile. Whoever adds it looks at `held` afterwards, and here it's the other way round: so one of the
            // two sees the other.
            loop {
                c.here.held.store(to, SeqCst);
                let now = needs(c.here.now.load(SeqCst)).min(c.held);
                if now <= to {
                    break;
                }
                to = now;
            }
            let n = c.held - to;
            c.held = to;
            self.held -= n;
            let v = self.owners.get_mut(&c.owner).expect("one of it is known");
            v.held -= n;
            if let Some((l, turn, _)) = &mut c.waits {
                let waits = if *l == Lacks::OfOwner { &mut v.of_owner } else { &mut v.of_node };
                waits.remove(turn);
                turn.0 = to;
                waits.insert(*turn);
            }
            let over = |p: &Past, fits: bool| fits || p.id == id && (to == 0 || to < p.from);
            if self.past.is_some_and(|p| over(&p, self.held <= b.node / 4 * 3)) {
                self.past = None;
            }
            if v.past.is_some_and(|p| over(&p, v.held <= b.owner)) {
                v.past = None;
            }
        }
        if c.held == 0 && c.waits.is_none() {
            self.forget(id);
        }
    }

    fn forget(&mut self, id: u64) {
        let Some(c) = self.conns.remove(&id) else { return };
        let Some(v) = self.owners.get_mut(&c.owner) else { return };
        v.conns -= 1;
        if v.conns == 0 {
            self.owners.remove(&c.owner);
        }
    }

    /// It waits for this now, or for nothing.
    fn waits(&mut self, id: u64, lacks: Option<Lacks>, waiting: &AtomicUsize) {
        let Some(c) = self.conns.get_mut(&id) else { return };
        let v = self.owners.get_mut(&c.owner).expect("one of it is known");
        let was = c.waits.take();
        if let Some((l, turn, _)) = was {
            if l == Lacks::OfOwner { v.of_owner.remove(&turn) } else { v.of_node.remove(&turn) };
        }
        if let Some(l) = lacks {
            self.next += 1;
            let (came, at) = was.map_or((self.next, Instant::now()), |(_, t, at)| (t.1, at));
            let turn = (c.held, came, id);
            if l == Lacks::OfOwner { v.of_owner.insert(turn) } else { v.of_node.insert(turn) };
            c.waits = Some((l, turn, at));
        }
        c.here.waits.store(lacks.is_some(), Relaxed);
        match (was.is_some(), lacks.is_some()) {
            (false, true) if waiting.fetch_add(1, SeqCst) == 0 => self.watch += 1,
            (true, false) => _ = waiting.fetch_sub(1, SeqCst),
            _ => {}
        }
    }

    /// Those whose turn it is look again: of this owner, and of the node.
    fn wake(&self, owner: &Arc<str>) {
        let own = self.owners.get(owner).and_then(|v| v.of_owner.first(v.turns));
        for id in own.into_iter().chain(self.first()) {
            self.conns[&id].here.room.notify_one();
        }
    }

    /// Somebody waits: what isn't in use is taken back, and one connection is told to give way if there is one that has to. One at
    /// a time.
    fn make_way(&mut self, b: &Bounds) {
        let now = Instant::now();
        if self.looked.is_some_and(|at| now - at < LOOK) {
            return;
        }
        self.looked = Some(now);
        for id in self.conns.iter().filter(|(_, c)| c.held > needs(c.here.now.load(SeqCst))).map(|(id, _)| *id).collect::<Vec<_>>() {
            self.settle(id, b);
        }
        let told = self.watch(now);
        self.end_turns(now);
        let Some(id) = (if told { None } else { self.goes(now, b) }) else { return };
        let c = self.conns.get_mut(&id).expect("it's one of them");
        c.told = Some(now);
        c.here.told.notify_one();
    }

    /// See what came of each since the last time. Whether one was just told to give way.
    fn watch(&mut self, now: Instant) -> bool {
        let mut told = false;
        for c in self.conns.values_mut() {
            told |= c.told.is_some_and(|at| now - at < REACTS_IN);
            let all = c.here.all.load(Relaxed);
            if c.moved.1 != all {
                c.moved = (now, all);
            }
            // Whoever is held back by this node isn't slow.
            let back = self.alarm || c.waits.is_some() || c.here.busy.load(Relaxed) > 0;
            if back || c.last.1 != all || c.since.is_none_or(|(w, _, _)| w != self.watch) {
                c.last = (now, all);
            }
            if back || c.since.is_none_or(|(w, at, was)| w != self.watch || now - at >= SLOW_FOR && (all - was) / (now - at).as_secs() >= SLOWEST) {
                c.since = Some((self.watch, now, all));
            }
        }
        told
    }

    /// Those whose turn is over don't go past the others any longer, nor those that were told and couldn't give way.
    fn end_turns(&mut self, now: Instant) {
        let conns = &mut self.conns;
        let node = self.owners.values().any(|v| !v.of_node.is_empty());
        let own = self.owners.values_mut().map(|v| (!v.of_owner.is_empty(), &mut v.past));
        for (_, past) in own.chain([(node, &mut self.past)]).filter(|(others, _)| *others) {
            let Some(p) = past else { continue };
            let c = conns.get_mut(&p.id);
            if now - p.since >= TURN || c.as_ref().is_none_or(|c| c.told.is_some_and(|at| now - at >= REACTS_IN)) {
                c.into_iter().for_each(|c| c.had = true);
                *past = None;
            }
        }
    }

    /// Who has to give way: the slowest, else the largest.
    fn goes(&self, now: Instant, b: &Bounds) -> Option<u64> {
        // What only its client can end, of those that weren't told already.
        let stays = |c: &One| c.here.stays.load(Relaxed);
        let mut can: Vec<_> = self.conns.iter().filter(|(_, c)| c.told.is_none() && stays(c) > FREE).collect();
        if self.alarm {
            let long = self.memory.is_some_and(|at| now - at >= ALARM);
            return can.into_iter().filter(|_| long).max_by_key(|(_, c)| stays(c)).map(|(id, _)| *id);
        }
        let node = self.owners.values().any(|v| !v.of_node.is_empty());
        can.retain(|(_, c)| node || !self.owners[&c.owner].of_owner.is_empty());
        let slow = |c: &One| {
            let (_, at, was) = c.since?;
            let rate = (c.last.1 - was) / (now - at).as_secs().max(1);
            if now - c.last.0 >= SILENT_FOR { Some(0) } else { (now - at >= SLOW_FOR && rate < SLOWEST).then_some(rate) }
        };
        if let Some((_, id)) = can.iter().filter_map(|(id, c)| Some((slow(c)?, **id))).min() {
            return Some(id);
        }
        // Somebody has waited for long, and so much is held past the bound that nobody has a turn: one that didn't get on for as
        // long either goes, of the same owner, or for the node's room of the owner that holds the most. First the largest of those
        // that had their turn. Nobody goes for their own sake.
        let none = |past: Option<Past>, held: usize, most: usize| past.is_none() && held > most + b.conn;
        let node = none(self.past, self.held, b.node);
        let long: Vec<_> = self.conns.iter().filter_map(|(id, c)| c.waits.filter(|(_, _, at)| now - *at >= LONG).map(|(l, _, _)| (*id, &c.owner, l))).collect();
        let most = self.owners.values().map(|v| v.held).max()?;
        let can = can.into_iter().filter(|(id, c)| {
            now - c.moved.0 >= LONG
                && long.iter().any(|(other, owner, lacks)| {
                    let v = &self.owners[&c.owner];
                    let own = *lacks == Lacks::OfOwner && *owner == &c.owner && none(v.past, v.held, b.owner);
                    other != *id && (own || *lacks == Lacks::OfNode && node && v.held == most)
                })
        });
        can.max_by_key(|(_, c)| (c.had, stays(c))).map(|(id, _)| *id)
    }
}

impl Source {
    /// A message that begins to arrive. It counts once something is said of it ([`Part::is`]).
    pub fn part(&self) -> Part {
        Part { here: self.here.clone(), n: 0, stays: true }
    }

    /// How much is here.
    pub fn now(&self) -> usize {
        self.here.now.load(Relaxed)
    }

    /// [`Part::too_much`].
    pub fn too_much(&self) -> bool {
        self.here.too_much()
    }

    /// It has taken room: it can be told to give way.
    pub fn holds(&self) -> bool {
        self.here.held.load(Relaxed) > 0
    }

    /// This node does something else before it reads on.
    pub fn busy(&self) -> Busy {
        self.here.busy.fetch_add(1, Relaxed);
        Busy(self.here.clone())
    }

    /// To be asked before the connection is read on: whether it has to wait ([`Source::room`]) first. While there is an `alarm` it
    /// waits in any case.
    pub fn lacks(&self, alarm: bool) -> bool {
        let now = self.here.now.load(SeqCst);
        // (The usual way out.)
        let of = &self.here.of;
        if alarm {
            self.ask(now);
            return true;
        }
        // It has as much as one may have, and some of that goes on by itself.
        if now > of.bounds.conn && !self.too_much() {
            return true;
        }
        if !self.here.waits.load(Relaxed) && (now <= FREE || now <= self.here.held.load(SeqCst)) {
            return false;
        }
        self.ask(now)
    }

    fn ask(&self, now: usize) -> bool {
        let Here { of, id, owner, .. } = &*self.here;
        let (id, b) = (*id, &of.bounds);
        let mut s = of.state.lock();
        if s.alarm {
            s.make_way(b);
        }
        if !s.conns.contains_key(&id) {
            if needs(now) == 0 {
                return false;
            }
            s.owners.entry(owner.clone()).or_default().conns += 1;
            let last = (Instant::now(), self.here.all.load(Relaxed));
            s.conns.insert(id, One { owner: owner.clone(), held: 0, here: self.here.clone(), waits: None, since: None, last, moved: last, told: None, had: false });
        }
        let crowded = |s: &State| of.waiting.load(Relaxed) > s.conns.get(&id).is_some_and(|c| c.waits.is_some()) as usize;
        let more = |s: &State| needs(now).saturating_sub(s.conns.get(&id).map_or(0, |c| c.held));
        // Something to spare first, then only what it needs, and then again with what the others don't use.
        let spare = more(&s) + if crowded(&s) { SPARE.0 } else { now.clamp(SPARE.0, SPARE.1) };
        let mut lacks = None;
        let mut takes = 0;
        if more(&s) > 0 && s.lacks(id, owner, spare, b).is_none() {
            takes = spare;
        } else if more(&s) > 0 {
            lacks = s.lacks(id, owner, more(&s), b);
            if lacks.is_some() {
                s.waits(id, lacks, &of.waiting);
                s.make_way(b);
                lacks = s.lacks(id, owner, more(&s), b);
            }
            match lacks {
                None => takes = more(&s),
                l => s.waits(id, l, &of.waiting),
            }
        }
        if takes > 0 {
            s.take(id, takes, b);
        }
        if lacks.is_none() && s.conns.get(&id).is_some_and(|c| c.waits.is_some()) {
            s.waits(id, None, &of.waiting);
            // The next one's turn.
            s.wake(owner);
        }
        lacks.is_some()
    }

    /// Until there is room for what is here. It may be dropped and asked for again.
    pub async fn room(&self, alarm: impl Fn() -> bool) {
        while self.lacks(alarm()) {
            let _ = tokio::time::timeout(LOOK, self.here.room.notified()).await;
        }
    }

    /// Others wait: what only this connection's client can end has to go. It may be dropped and asked for again.
    pub async fn told(&self) {
        loop {
            self.here.told.notified().await;
            // (It may have been for something that is gone.)
            if self.here.of.state.lock().conns.get(&self.here.id).is_some_and(|c| c.told.is_some()) {
                return;
            }
        }
    }

    /// What had to go is gone.
    pub fn gave_way(&self) {
        if let Some(c) = self.here.of.state.lock().conns.get_mut(&self.here.id) {
            (c.told, c.since) = (None, None);
        }
        self.here.less();
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let Here { of, id, owner, .. } = &*self.here;
        self.here.gone.store(true, SeqCst);
        let mut s = of.state.lock();
        s.waits(*id, None, &of.waiting);
        // (What its channels still have goes with them.)
        s.settle(*id, &of.bounds);
        s.wake(owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;
    const MS: Duration = Duration::from_millis(1);

    impl Inflow {
        /// A connection to a vhost that counts by itself.
        fn of(self: &Arc<Self>, vhost: &str) -> Source {
            self.source(&Whose::Operators, vhost)
        }
    }

    fn inflow() -> Arc<Inflow> {
        Inflow::new(Bounds { node: 256 * MIB, owner: 128 * MIB, conn: 160 * MIB })
    }

    /// What was so when a client had to give way.
    #[derive(Clone, Copy, Debug)]
    struct Gone {
        #[allow(dead_code)]
        after: Duration,
        /// It had its turn before.
        had: bool,
        /// How much the node held.
        held: usize,
    }

    /// A client whose messages arrive in turns, a piece of each at a time, until all are here. How long it took.
    async fn sends(of: Arc<Inflow>, owner: String, messages: usize, size: usize, pause: Duration) -> Result<Duration, Gone> {
        let (source, began) = (of.of(&owner), Instant::now());
        let mut parts: Vec<_> = (0..messages).map(|_| source.part()).collect();
        for n in 1..=size.div_ceil(MIB) {
            for p in &mut parts {
                tokio::select! {
                    biased;
                    _ = source.told() => {
                        let s = of.state.lock();
                        return Err(Gone { after: began.elapsed(), had: s.conns[&source.here.id].had, held: s.held });
                    }
                    _ = source.room(|| false) => {}
                }
                p.is((n * MIB).min(size));
                tokio::time::sleep(pause).await;
            }
        }
        Ok(began.elapsed())
    }

    fn is_empty(of: &Inflow) -> bool {
        let s = of.state.lock();
        s.held == 0 && s.conns.is_empty() && s.owners.is_empty() && s.past.is_none() && of.waiting() == 0
    }

    #[tokio::test(start_paused = true)]
    async fn halves_of_one_connection_do_not_wait_for_each_other() {
        let of = inflow();
        // Others have so much that whoever isn't small goes past the node's.
        let others: Vec<_> = (0..2).map(|v| of.of(&format!("other-{v}"))).collect();
        let mut held: Vec<_> = others.iter().map(|o| o.part()).collect();
        held.iter_mut().for_each(|p| p.is(90 * MIB));
        assert!(others.iter().all(|o| !o.lacks(false)));
        let took = sends(of.clone(), "own".into(), 8, 16 * MIB, Duration::from_millis(1)).await;
        assert!(took.is_ok_and(|t| t < Duration::from_secs(2)), "{took:?}");
        drop((held, others));
        assert!(is_empty(&of));
    }

    #[tokio::test(start_paused = true)]
    async fn everybody_gets_to_the_end() {
        for owners in [1, 2, 40] {
            let of = inflow();
            let all: Vec<_> = (0..40).map(|n| tokio::spawn(sends(of.clone(), format!("v{}", n % owners), 4, 16 * MIB, Duration::from_millis(5)))).collect();
            let mut most = 0;
            while !all.iter().all(|t| t.is_finished()) {
                most = most.max(of.held());
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let mut slowest = Duration::ZERO;
            for t in all {
                slowest = slowest.max(t.await.unwrap().expect("nobody has to give way"));
            }
            println!("{owners} owners: at most {} MiB, the last after {slowest:?}", most / MIB);
            assert!(most <= (256 + 160 + 1) * MIB);
            assert!(is_empty(&of));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn whoever_is_silent_or_slow_gives_way_but_only_to_others() {
        // (So little for one connection that nobody has a turn as long as the first two have what they have.)
        let of = Inflow::new(Bounds { conn: 20 * MIB, ..inflow().bounds });
        let silent = of.of("a");
        let mut part = silent.part();
        part.is(120 * MIB);
        assert!(!silent.lacks(false));
        // Alone it stays as long as it likes.
        assert!(tokio::time::timeout(Duration::from_secs(3600), silent.told()).await.is_err());
        let second = of.of("a");
        let mut more = second.part();
        more.is(30 * MIB);
        let third = of.of("a");
        let mut last = third.part();
        last.is(MIB);
        // (The second goes past the owner's share, the third waits.)
        assert!(!second.lacks(false) && third.lacks(false));
        let began = Instant::now();
        tokio::select! {
            _ = silent.told() => {}
            _ = third.room(|| false) => panic!("there was no room"),
        }
        assert!((20..23).contains(&began.elapsed().as_secs()), "{:?}", began.elapsed());
        drop(part);
        silent.gave_way();
        tokio::time::timeout(Duration::from_secs(1), third.room(|| false)).await.unwrap();
        assert!(!silent.lacks(false));
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_holds_the_node_by_waiting() {
        // (In more than one order: each has a pace of its own.)
        for seed in 0..2u32 {
            // Forty connections of ten owners fill it, send no more than they have to, and come back when they are thrown out.
            let (of, mut others) = (inflow(), tokio::task::JoinSet::new());
            for v in 0..10 {
                for n in 0..4 {
                    let of = of.clone();
                    others.spawn(async move {
                        loop {
                            let _ = sends(of.clone(), format!("v{v}"), 10, 16 * MIB, Duration::from_millis(3000) - MS * (n * 37 + v * 11) * seed).await;
                        }
                    });
                }
            }
            tokio::time::sleep(Duration::from_secs(120)).await;
            println!("{} MiB held, {} wait", of.held() / MIB, of.waiting());
            assert!(of.waiting() > 10);
            for _ in 0..2 {
                let took = sends(of.clone(), "honest".into(), 2, 16 * MIB, Duration::from_millis(5)).await;
                println!("{took:?}");
                // (Ten owners wait before it.)
                assert!(took.is_ok_and(|t| t < 2 * TURN * 11), "{took:?}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn large_messages_get_through_beside_many_small_ones() {
        // (In more than one order: each has a pace of its own.)
        for seed in 0..2u32 {
            // Of the same owner, and of others.
            for owners in [1, 12] {
                let (of, mut others) = (inflow(), tokio::task::JoinSet::new());
                for n in 0..12 {
                    let of = of.clone();
                    others.spawn(async move {
                        loop {
                            let _ = sends(of.clone(), format!("v{}", n % owners), 2, 8 * MIB, Duration::from_secs(1) - MS * (n * 13 % 30) * seed).await;
                        }
                    });
                }
                tokio::time::sleep(Duration::from_secs(60)).await;
                {
                    let took = sends(of.clone(), "v0".into(), 6, 16 * MIB, Duration::from_millis(5)).await;
                    println!("{owners} owners: {took:?}, {} wait", of.waiting());
                    assert!(took.is_ok_and(|t| t < 2 * TURN * 13), "{took:?}");
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn who_needs_no_room_any_more_leaves_the_line() {
        let of = Inflow::new(Bounds { conn: 20 * MIB, ..inflow().bounds });
        let sources: Vec<_> = (0..4).map(|_| of.of("v")).collect();
        let mut parts: Vec<_> = sources.iter().map(|s| s.part()).collect();
        parts[0].is(120 * MIB);
        parts[1].is(30 * MIB);
        assert!(!sources[0].lacks(false) && !sources[1].lacks(false));
        parts[2].is(MIB);
        parts[3].is(2 * MIB);
        assert!(sources[2].lacks(false) && sources[3].lacks(false));
        // The first in line has none of its messages any more (they were in a mailbox), just as there is a turn for one.
        drop(parts.remove(2));
        parts[1].is(20 * MIB);
        let began = Instant::now();
        tokio::join!(sources[2].room(|| false), sources[3].room(|| false));
        // (The second has its turn until then.)
        assert!(began.elapsed() < TURN + Duration::from_secs(1), "{:?}", began.elapsed());
        assert!(!sources[3].lacks(false) && of.waiting() == 0);
    }

    #[tokio::test(start_paused = true)]
    async fn one_connection_does_not_keep_the_others_of_its_owner_out() {
        let of = inflow();
        let large: Vec<_> = (0..3).map(|_| tokio::spawn(sends(of.clone(), "v".into(), 9, 16 * MIB, Duration::from_secs(2)))).collect();
        tokio::time::sleep(Duration::from_secs(300)).await;
        let took = sends(of.clone(), "v".into(), 2, 16 * MIB, Duration::from_millis(5)).await;
        println!("{took:?}");
        assert!(took.is_ok_and(|t| t < Duration::from_secs(150)), "{took:?}");
        drop(large);
    }

    #[tokio::test(start_paused = true)]
    async fn turns_that_end_do_not_add_up() {
        for owners in [1, 20] {
            let of = inflow();
            let Bounds { node, owner, conn } = of.bounds;
            let all: Vec<_> = (0..20)
                .map(|n| {
                    let source = of.of(&format!("v{}", n % owners));
                    tokio::spawn(async move {
                        // Whole messages, which no queue ever takes.
                        let mut parts = Vec::new();
                        loop {
                            source.room(|| false).await;
                            let mut p = source.part();
                            p.is(MIB);
                            p.stays(false);
                            parts.push(p);
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                    })
                })
                .collect();
            let mut most = 0;
            // (Seven turns.)
            for _ in 0..150 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                most = most.max(of.state.lock().conns.values().map(|c| c.here.now.load(Relaxed)).sum::<usize>());
            }
            println!("{owners} owners: {} MiB at most", most / MIB);
            // (One message of each connection may be here that there was no room for.)
            assert!(most <= if owners == 1 { owner } else { node } + 2 * conn + 22 * MIB);
            all.iter().for_each(|t| t.abort());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_alarm_holds_everybody_back_and_then_the_largest_go() {
        let of = inflow();
        // (Somebody who only consumes goes on, and asks all the time.)
        let consumer = of.of("c");
        let mut acks = consumer.part();
        acks.is(20 << 10);
        tokio::spawn(async move {
            loop {
                assert!(!consumer.lacks(false));
                acks.is(20 << 10);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        let (large, small) = (of.of("a"), of.of("b"));
        let (mut l, mut s) = (large.part(), small.part());
        l.is(50 * MIB);
        s.is(20 * MIB);
        assert!(!large.lacks(false) && !small.lacks(false));
        // A full disk isn't freed by anybody who gives way.
        of.alarm(true, false);
        assert!(tokio::time::timeout(Duration::from_secs(600), async { tokio::select! { _ = large.room(|| true) => {} _ = large.told() => {} } }).await.is_err());
        of.alarm(true, true);
        let began = Instant::now();
        tokio::select! {
            _ = large.told() => {}
            _ = small.told() => panic!("the larger goes first"),
            _ = large.room(|| true) => panic!("there is an alarm"),
        }
        assert!((120..122).contains(&began.elapsed().as_secs()), "{:?}", began.elapsed());
        // The next alarm has its own time.
        of.alarm(false, false);
        assert!(!small.lacks(false));
        of.alarm(true, true);
        assert!(tokio::time::timeout(Duration::from_secs(60), async { tokio::select! { _ = small.room(|| true) => {} _ = small.told() => {} } }).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn halves_that_hold_too_much_for_another_turn_give_way() {
        // Each gets half of its messages here in a turn, so the turns of a few leave no room for another.
        let (of, mut others) = (inflow(), tokio::task::JoinSet::new());
        let enough = of.bounds.node + of.bounds.conn;
        let went = Arc::new(AtomicUsize::new(0));
        for n in 0..16 {
            let (of, went) = (of.clone(), went.clone());
            others.spawn(async move {
                loop {
                    // Whoever has to go had a turn, and there is none for anybody.
                    if let Err(gone) = sends(of.clone(), format!("v{n}"), 10, 16 * MIB, 270 * MS).await {
                        assert!(gone.had && gone.held > enough, "{gone:?}");
                        went.fetch_add(1, Relaxed);
                    }
                }
            });
        }
        tokio::time::sleep(Duration::from_secs(300)).await;
        let took = sends(of.clone(), "honest".into(), 2, 16 * MIB, 5 * MS).await;
        println!("{} gave way, {took:?}", went.load(Relaxed));
        assert!(went.load(Relaxed) > 0);
        assert!(took.is_ok_and(|t| t < 2 * (TURN + LONG) * 17), "{took:?}");
        // (One of them ends only if what it asks isn't so.)
        assert!(others.try_join_next().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn an_accounts_vhosts_share_what_one_may_have() {
        let of = inflow();
        let account = Whose::Account("a".into());
        let (one, two, other) = (of.source(&account, "v1"), of.source(&account, "v2"), of.source(&Whose::Unknown, "a"));
        let mut parts = [one.part(), two.part(), other.part()];
        parts.iter_mut().zip([65, 65, 10]).for_each(|(p, n)| p.is(n * MIB));
        assert!(!one.lacks(false) && !other.lacks(false));
        // (It goes on, past the account's: there is one turn.)
        assert!(!two.lacks(false));
        let third = of.source(&account, "v3");
        let mut more = third.part();
        more.is(MIB);
        assert!(third.lacks(false) && !other.lacks(false));
    }

    #[tokio::test(start_paused = true)]
    async fn what_ends_by_itself_is_waited_for() {
        let of = Inflow::new(Bounds { node: 8 * MIB, owner: 4 * MIB, conn: 2 * MIB });
        let source = of.of("a");
        let mut parts: Vec<_> = (0..4).map(|_| source.part()).collect();
        for p in &mut parts {
            p.is(MIB);
            p.stays(false);
        }
        // Whole messages in a mailbox are no transaction.
        assert!(!source.too_much());
        parts.iter_mut().for_each(|p| p.stays(true));
        assert!(source.too_much() && parts[0].too_much());
        parts.truncate(1);
        assert!(!source.too_much());
        // What the channels still have when the connection is gone counts until it's gone too.
        assert!(!source.lacks(false));
        drop(source);
        assert!(of.held() > MIB && of.held() < 2 * MIB);
        drop(parts);
        assert!(is_empty(&of));
    }

    /// What is taken back while its owner adds to it: once all are quiet nobody has more than was taken for them.
    #[test]
    fn taking_back_never_misses_what_comes_meanwhile() {
        let of = inflow();
        let stop = Arc::new(AtomicBool::new(false));
        // Somebody always waits, so that everybody's is taken back all the time.
        let waits = of.of("w");
        let mut much = waits.part();
        much.is(150 * MIB);
        waits.lacks(false);
        let second = of.of("w");
        let mut more = second.part();
        more.is(MIB);
        assert!(second.lacks(false));
        std::thread::scope(|threads| {
            let takes = threads.spawn(|| {
                while !stop.load(Relaxed) {
                    let mut s = of.state.lock();
                    let ids: Vec<_> = s.conns.keys().copied().collect();
                    ids.into_iter().for_each(|id| s.settle(id, &of.bounds));
                }
            });
            let clients: Vec<_> = (0..4)
                .map(|n| {
                    let of = &of;
                    threads.spawn(move || {
                        let source = of.of(&format!("v{n}"));
                        for round in 0..20_000usize {
                            let mut parts = [source.part(), source.part()];
                            for step in 1..4 {
                                parts[step % 2].is(step * 9_000 + round % 500);
                                if !source.lacks(false) {
                                    // (Under the lock: whoever takes back stores the smaller number first and corrects it then.)
                                    let _state = of.state.lock();
                                    let (now, held) = (source.now(), source.here.held.load(SeqCst));
                                    assert!(needs(now) <= held, "{now} here, room for {held}");
                                }
                            }
                        }
                    })
                })
                .collect();
            clients.into_iter().for_each(|c| c.join().unwrap());
            stop.store(true, Relaxed);
            takes.join().unwrap();
        });
        let s = of.state.lock();
        assert_eq!(s.held, s.conns.values().map(|c| c.held).sum::<usize>());
        assert_eq!(s.held, s.owners.values().map(|v| v.held).sum::<usize>());
        drop(s);
        drop((much, more, waits, second));
        assert!(is_empty(&of));
    }
}
