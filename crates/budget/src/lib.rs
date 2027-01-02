//! What a node gives away, and to whom. Everything that a client or a worker can make rolld hold (memory, requests, sockets,
//! streams, processes) is counted against one [`Budget`] of its kind for as long as it's held, by a [`Hold`]. A budget has three
//! bounds: for the node, for one owner's databases together and for one database. And the more an owner holds, the less of the
//! node is open to them: its last quarter only to those who hold next to nothing, so that a few owners who take all they can
//! don't keep the others out (docs/databases/README.md, "What a node gives away").

pub mod body;
pub mod computed;
pub mod cores;
pub mod counts;
pub mod free;
pub mod json;
pub mod line;
pub mod room;

use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// So many wait for a budget at a time. More are refused at once.
const WAITING: usize = 1000;
/// And so many of one owner's.
const WAITING_EACH: usize = 200;
/// So often one that waits asks again for what can go, where anybody keeps such things.
const LOOK: Duration = Duration::from_millis(50);
/// What is never refused because others leave little of the node ([`Budget::beside`]), and as much again for small things ([`Budget::little`]).
pub const FLOOR: usize = 64 << 20;

/// For whom something is held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// Whoever pays for the database. Databases whose owner isn't known are each their own.
    pub owner: Arc<str>,
    pub database: Arc<str>,
    /// How much of what one owner may have is theirs, in percent: their plan's. It is never less than
    /// one database may have: what fits a database fits for everybody.
    pub percent: u8,
    /// So much more than what its database and its owner may have is for them: whatever others of the database hold, there
    /// is a little for who must get in. (They wait in line like everybody.)
    pub beyond: usize,
}

impl Who {
    pub fn new(owner: &str, database: &str) -> Self {
        Who { owner: owner.into(), database: database.into(), percent: 100, beyond: 0 }
    }

    /// Whoever is at an address, where nobody knows more: an IPv6 one's /64 within its /48, which are one customer's, as a rule.
    pub fn address(ip: Option<IpAddr>) -> Self {
        match ip.map(|ip| ip.to_canonical()) {
            Some(IpAddr::V6(a)) => {
                let net = |bits: u32| IpAddr::V6((u128::from(a) >> (128 - bits) << (128 - bits)).into()).to_string();
                Who::new(&net(48), &net(64))
            }
            Some(v4) => Who::new(&v4.to_string(), &v4.to_string()),
            None => Who::new("", ""),
        }
    }

    pub fn with_percent(self, percent: u8) -> Self {
        Who { percent: percent.min(100), ..self }
    }

    pub fn with_beyond(self, beyond: usize) -> Self {
        Who { beyond, ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    pub node: usize,
    /// One owner's databases together.
    pub owner: usize,
    pub database: usize,
}

pub struct Budget {
    share: Share,
    /// What holds next to nothing. (See `part`.)
    small: usize,
    /// What any database may have, whatever its owner's plan.
    least: usize,
    /// So many wait at a time, and so many of one owner's. More are refused at once.
    waiting: (usize, usize),
    /// All of it is one database's: whoever waits stands behind the first.
    one: bool,
    /// Next to nothing gets in beside much of the same owner's ([`Budget::little`]).
    little: bool,
    /// What is free of the node, which may be less than its share.
    free: Option<Arc<free::Free>>,
    held: Mutex<Held>,
}

/// What is kept because it may be wanted again, and can go when the place is needed. It is counted like everything else
/// that is held, by holds of its own ([`Hold::spare`]). Whoever finds no room has some of it given up first, and is refused
/// or waits only if that doesn't do.
pub trait Spares: Send + Sync {
    /// Give up about `n` bytes, or as much as nobody is using: how many it were. It is called from wherever something is
    /// held, by whoever needs it, so it waits for nothing and takes nothing of a budget.
    fn give_up(&self, n: usize) -> usize;

    /// How many bytes nobody is using now.
    fn idle(&self) -> usize;
}

/// Bytes, by who holds them. Nothing is kept for who holds nothing.
#[derive(Default)]
struct Counts {
    node: usize,
    owners: HashMap<Arc<str>, usize>,
    databases: HashMap<Arc<str>, usize>,
}

#[derive(Default)]
struct Held {
    all: Counts,
    /// What of it can go.
    spare: Counts,
    /// The same by owner and database. (A database that got another owner may keep something of both.)
    spared: HashMap<Arc<str>, HashMap<Arc<str>, usize>>,
    /// What of it those hold who wait for more and keep what they have ([`Stays`]), with what is in use of their databases'
    /// `spare`.
    stay: Counts,
    /// That, which is there once for all of a database who wait: for how many, how much, and for whom it is counted. (The
    /// database may get another owner while they do.)
    in_use: HashMap<Arc<str>, (usize, usize, Who)>,
    /// By owner: what small holds have of the node beyond what is open to their owner ([`Budget::little`]).
    little: HashMap<Arc<str>, usize>,
    /// All of that.
    littles: usize,
    /// How many of each database are [`Stays`], whether they wait just now or try once more.
    middle: HashMap<Arc<str>, usize>,
    /// Who can give it up, by database.
    keepers: Vec<(Arc<str>, Weak<dyn Spares>)>,
    /// When it was last asked for for those who wait.
    looked: Option<Instant>,
    /// How much of all that is kept to spare was in use, and when that was asked.
    used: Option<(Instant, usize)>,
    /// In the order they came.
    waiting: VecDeque<Waiting>,
}

/// Somebody who may give something up for one who finds no room.
struct Keeper {
    keeps: usize,
    /// They are of the same database.
    own: bool,
    /// So much of what they keep is counted for the same owner.
    theirs: usize,
    idle: usize,
    spares: Arc<dyn Spares>,
}

struct Waiting {
    who: Who,
    n: usize,
    /// How much there is then in one hold.
    all: usize,
    to: oneshot::Sender<Hold>,
    /// A statement's place: behind those of its database who are [`Stays`].
    place: bool,
}

/// What is kept to spare and in use, so that it can't go now: of the node's, of the owner's and of the database's.
#[derive(Clone, Copy, Debug, Default)]
pub struct InUse {
    pub node: usize,
    pub owner: usize,
    pub database: usize,
}

/// A bound was reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Full {
    #[error("this node is busy: try again in a moment")]
    Node,
    #[error("this account's databases have too much in progress at once")]
    Owner,
    #[error("this database has too much in progress at once")]
    Database,
}

impl Counts {
    fn count(&mut self, who: &Who, n: usize) {
        if n > 0 {
            self.node += n;
            *self.owners.entry(who.owner.clone()).or_default() += n;
            *self.databases.entry(who.database.clone()).or_default() += n;
        }
    }

    fn of(&self, who: &Who) -> (usize, usize) {
        (self.owners.get(&who.owner).copied().unwrap_or(0), self.databases.get(&who.database).copied().unwrap_or(0))
    }

    fn uncount(&mut self, who: &Who, n: usize) {
        if n == 0 {
            return;
        }
        self.node -= n;
        for (of, key) in [(&mut self.owners, &who.owner), (&mut self.databases, &who.database)] {
            if let Some(held) = of.get_mut(key) {
                *held -= n;
                if *held == 0 {
                    of.remove(key);
                    // Many at a time leave no room behind that nobody needs.
                    if of.capacity() > 64 && of.len() < of.capacity() / 8 {
                        of.shrink_to(of.len() * 2);
                    }
                }
            }
        }
    }
}

impl Held {
    fn count(&mut self, who: &Who, n: usize, spare: bool) {
        self.all.count(who, n);
        if spare {
            self.can_go(who, n);
        }
    }

    /// `n` of what is counted can go from now on.
    fn can_go(&mut self, who: &Who, n: usize) {
        if n > 0 {
            self.spare.count(who, n);
            *self.spared.entry(who.owner.clone()).or_default().entry(who.database.clone()).or_default() += n;
        }
    }

    fn uncount(&mut self, who: &Who, n: usize, spare: bool) {
        self.all.uncount(who, n);
        if spare {
            self.spare.uncount(who, n);
            if let Some(its) = self.spared.get_mut(&who.owner) && let Some(kept) = its.get_mut(&who.database) {
                *kept -= n;
                if *kept == 0 {
                    its.remove(&who.database);
                    if its.is_empty() {
                        self.spared.remove(&who.owner);
                    }
                }
            }
        }
    }

    /// What `who` holds that can't go: with their owner's databases, and of this one.
    fn without_spare(&self, who: &Who) -> (usize, usize) {
        let ((owner, database), (o, d)) = (self.all.of(who), self.spare.of(who));
        (owner - o, database - d)
    }

    /// One more who waits, of a database that is using so much of what it keeps to spare.
    fn stays(&mut self, who: &Who, has: usize, in_use: usize) {
        let (waiting, n, of) = self.in_use.entry(who.database.clone()).or_insert_with(|| (0, 0, who.clone()));
        *waiting += 1;
        self.stay.uncount(of, *n);
        (*n, *of) = (in_use, who.clone());
        self.stay.count(who, has + in_use);
    }

    fn goes_on(&mut self, who: &Who, has: usize) {
        self.stay.uncount(who, has);
        if let Some((waiting, in_use, of)) = self.in_use.get_mut(&who.database) {
            *waiting -= 1;
            if *waiting == 0 {
                self.stay.uncount(of, *in_use);
                self.in_use.remove(&who.database);
            }
        }
    }
}

impl Budget {
    pub fn new(share: Share) -> Arc<Self> {
        Self::of_parts(share, share.owner / 256)
    }

    /// One that is given away in parts of about this size: an owner with one of them holds next to nothing.
    pub fn of_parts(share: Share, part: usize) -> Arc<Self> {
        Self::make(share, part, share.database, (WAITING, WAITING_EACH))
    }

    /// The same for one database alone, for which `waiting` may wait at a time.
    pub fn of_one(size: usize, waiting: usize) -> Arc<Self> {
        let share = Share { node: size, owner: size, database: size };
        Arc::new(Budget { share, small: 1, least: size, waiting: (waiting, waiting), one: true, little: false, free: None, held: Mutex::default() })
    }

    /// One in which an owner's percentage counts for each of their databases too, but no database has less
    /// than `least`: what the largest thing takes that everybody may ask for. And next to nothing gets in beside much of the same
    /// owner's: a small statement doesn't wait for the large ones of its database.
    pub fn for_plans(share: Share, least: usize) -> Arc<Self> {
        let mut b = Arc::into_inner(Self::make(share, share.owner / 256, least.min(share.database), (WAITING, WAITING_EACH))).expect("just made");
        b.little = true;
        Arc::new(b)
    }

    fn make(share: Share, small: usize, least: usize, waiting: (usize, usize)) -> Arc<Self> {
        Arc::new(Budget { share, small: small.max(1), least, waiting, one: false, little: false, free: None, held: Mutex::default() })
    }

    /// One that gives away no more than is free of the node, whatever its share says. (Not for what frees memory while it holds some, as
    /// writing out does: it would wait for itself.) To be said before anybody has something of it.
    pub fn beside(self: Arc<Self>, free: &Arc<free::Free>) -> Arc<Self> {
        let mut b = Arc::into_inner(self).expect("nobody has it yet");
        b.free = Some(free.clone());
        Arc::new(b)
    }

    /// One for which so many may wait at a time, and so many of one owner's. To be said before anybody has something of it.
    pub fn with_waiting(self: Arc<Self>, most: usize, each: usize) -> Arc<Self> {
        let mut b = Arc::into_inner(self).expect("nobody has it yet");
        b.waiting = (most, each);
        Arc::new(b)
    }

    /// To be called before the lock is taken: [`free::Free::look`].
    fn see(&self) {
        self.free.iter().for_each(|f| f.look());
    }

    /// How much may be held of the node now, with so much `held`: what all go by who decide or wait.
    fn node(&self, held: usize) -> usize {
        match &self.free {
            Some(free) => self.share.node.min(held.saturating_add(free.more()).max(FLOOR)),
            None => self.share.node,
        }
    }

    /// `n` of it, now or not at all.
    pub fn take(self: &Arc<Self>, who: &Who, n: usize) -> Result<Hold, Full> {
        self.take_as(who, n, n)
    }

    /// The same for a hold that has so much in `all` then.
    fn take_as(self: &Arc<Self>, who: &Who, n: usize, all: usize) -> Result<Hold, Full> {
        let little = self.get(who, n, all, false).inspect_err(|full| self.was_full(who, *full, Instant::now(), free::REFUSED))?;
        Ok(self.hold(who, n, little))
    }

    /// Now or not at all, once what can go has gone if it must. How much of it is [`Budget::little`].
    fn get(&self, who: &Who, n: usize, all: usize, spare: bool) -> Result<usize, Full> {
        self.see();
        loop {
            let full = {
                let mut h = self.held.lock();
                match self.add(&mut h, who, n, all, spare) {
                    Ok(little) => return Ok(little),
                    Err(full) => full,
                }
            };
            if !self.make_room(who, n) {
                return Err(full);
            }
        }
    }

    /// Somebody has waited `since` then for that, or was refused: what counts for `least` so long.
    fn was_full(&self, who: &Who, why: Full, since: Instant, least: Duration) {
        if let (Full::Node, Some(free)) = (why, &self.free) {
            free.was_full(&who.owner, since, least);
        }
    }

    /// How much has to go for `n` more, and who is to be asked for it, one after the other: nothing and nobody if there is room.
    /// `None` when there wouldn't be even without all that nobody is using.
    #[cold]
    fn room(&self, who: &Who, n: usize) -> Option<(usize, Vec<Arc<dyn Spares>>)> {
        self.see();
        let sum = |held: usize| held.saturating_add(n);
        let (its, owners) = self.bounds(who);
        // What somebody holds of the owner's, the database's and the node's.
        let mut h = self.held.lock();
        let most = self.node(h.all.node);
        let fits = |owner: usize, database: usize, node: usize| sum(database) <= its && sum(owner) <= owners && sum(node) <= self.part(most, sum(owner));
        let (owner, database, node, mut keepers) = {
            let ((owner, database), node) = (h.all.of(who), h.all.node);
            if fits(owner, database, node) {
                return Some((0, vec![]));
            }
            // Nobody is asked for who won't fit without all of it either: on a full node that is each who waits.
            let (o, d) = h.without_spare(who);
            if !fits(o, d, node - h.spare.node) {
                return None;
            }
            let full = sum(node) > self.part(most, sum(owner));
            h.keepers.retain(|k| k.1.strong_count() > 0);
            // Whose can help: of the database, or who keep something of its owner's, or everybody's.
            let of_owner = h.spared.get(&who.owner);
            let of = h.keepers.iter().filter_map(|(database, spares)| {
                let (own, theirs) = (*database == who.database, of_owner.and_then(|o| o.get(database)).copied().unwrap_or(0));
                let helps = full || own || sum(owner) > owners && theirs > 0;
                Some(Keeper { keeps: h.spare.databases.get(database).copied().filter(|_| helps)?, own, theirs, idle: 0, spares: spares.upgrade()? })
            });
            (owner, database, node, of.collect::<Vec<_>>())
        };
        drop(h);
        // What is in use stays.
        keepers.iter_mut().for_each(|k| k.idle = k.spares.idle());
        let can = |of: fn(&Keeper) -> usize| keepers.iter().map(of).sum::<usize>();
        let (own, theirs, all) = (can(|k| if k.own { k.idle } else { 0 }), can(|k| k.idle.min(k.theirs)), can(|k| k.idle));
        if !fits(owner.saturating_sub(theirs), database.saturating_sub(own), node.saturating_sub(all)) {
            return None;
        }
        // The first bound that `add` would go past, by how much, and whose go for it.
        let (over, whose): (usize, fn(&Keeper) -> bool) = match () {
            _ if sum(database) > its => (sum(database) - its, |k| k.own),
            _ if sum(owner) > owners => (sum(owner) - owners, |k| k.theirs > 0),
            _ => (sum(node).saturating_sub(self.part(most, sum(owner))), |_| true),
        };
        // Whoever keeps most of it gives first.
        keepers.sort_by_key(|k| std::cmp::Reverse(k.keeps));
        Some((over, keepers.into_iter().filter(whose).map(|k| k.spares).collect()))
    }

    /// Have so much given up that there is room for `n`, if there can be, without the lock: whether to try once more.
    #[cold]
    fn make_room(&self, who: &Who, n: usize) -> bool {
        let Some((over, keepers)) = self.room(who, n) else { return false };
        let mut gone = 0;
        for spares in keepers {
            if gone >= over {
                break;
            }
            gone += spares.give_up(over - gone);
        }
        // (Or something has gone meanwhile.)
        over == 0 || gone > 0
    }

    /// Have made room for those who wait, by whichever of them is the first to ask again: for the first of each database.
    fn look(self: &Arc<Self>) {
        self.see();
        let waiting: Vec<(Who, usize)> = {
            let mut h = self.held.lock();
            let now = Instant::now();
            // (Who waits asks again only as long as there are any.)
            h.keepers.retain(|k| k.1.strong_count() > 0);
            if h.spare.node == 0 && self.free.is_none() || h.looked.is_some_and(|at| now < at + LOOK) {
                return;
            }
            h.looked = Some(now);
            if h.spare.node == 0 {
                drop(h);
                return self.grant();
            }
            let mut databases = HashSet::new();
            h.waiting.iter().filter(|w| !w.to.is_closed() && !(w.place && h.middle.contains_key(&w.who.database)) && databases.insert(w.who.database.clone())).map(|w| (w.who.clone(), w.n)).collect()
        };
        for (who, n) in &waiting {
            self.make_room(who, *n);
        }
        // (That may have taken a while.)
        self.held.lock().looked = Some(Instant::now());
        self.grant();
    }

    /// Those whose spares may be asked for from now on, until they are dropped.
    pub fn keeps_spares(&self, who: &Who, spares: Weak<dyn Spares>) {
        let mut h = self.held.lock();
        h.keepers.retain(|k| k.1.strong_count() > 0);
        h.keepers.push((who.database.clone(), spares));
    }

    /// `n` of it, as soon as there is so much, but no later than `until`. Those of the same owner or database get it in the order
    /// they asked in; only who asks for next to nothing doesn't stand behind the others.
    pub async fn wait(self: &Arc<Self>, who: &Who, n: usize, until: Instant) -> Result<Hold, Full> {
        self.wait_as(who, n, n, until, false).await
    }

    /// `all`: how much there is then in the hold that it's for.
    async fn wait_as(self: &Arc<Self>, who: &Who, n: usize, all: usize, until: Instant, place: bool) -> Result<Hold, Full> {
        let mut got = {
            // First what is kept without need goes, and then it is waited.
            // (Whoever waits in the middle comes before a statement's place.)
            let first = |h: &Held| (!place || !h.middle.contains_key(&who.database)) && (h.waiting.is_empty() || n <= self.small);
            if first(&self.held.lock()) && let Ok(little) = self.get(who, n, all, false) {
                return Ok(self.hold(who, n, little));
            }
            let mut h = self.held.lock();
            if first(&h) && let Ok(little) = self.add(&mut h, who, n, all, false) {
                return Ok(self.hold(who, n, little));
            }
            let (to, got) = oneshot::channel();
            let (most, each) = self.waiting;
            if self.one && h.waiting.len() >= most {
                h.waiting.retain(|w| !w.to.is_closed());
            }
            let theirs = || h.waiting.iter().filter(|w| w.who.owner == who.owner && !w.to.is_closed()).count();
            // (Who doesn't get in line mustn't cost a walk along it.)
            if h.waiting.len() >= most || until <= Instant::now() || theirs() >= each {
                return self.add(&mut h, who, n, all, false).map(|little| self.hold(who, n, little));
            }
            let why = self.allows(&h.all, who, n).err();
            h.waiting.push_back(Waiting { who: who.clone(), n, all, to, place });
            InLine { of: self, got, waits: true, who, why, since: Instant::now() }
        };
        self.grant();
        loop {
            // What somebody uses now can go once they are done, and nobody tells: so it's asked for again.
            // (Nor does anybody tell when others have left more of the node.)
            let look = if self.free.is_none() && self.held.lock().keepers.is_empty() { until } else { until.min(Instant::now() + LOOK) };
            match tokio::time::timeout_at(look, &mut got.got).await {
                Ok(Ok(hold)) => {
                    got.waits = false;
                    return Ok(hold);
                }
                Err(_) if look < until => self.look(),
                _ => {
                    drop(got);
                    return self.take_as(who, n, all);
                }
            }
        }
    }

    /// Nothing yet: a hold that is to grow.
    pub fn nothing(self: &Arc<Self>, who: &Who) -> Hold {
        self.hold(who, 0, 0)
    }

    /// How much more there is for them now, with what can go.
    pub fn left(&self, who: &Who) -> usize {
        self.see();
        let h = self.held.lock();
        let (owner, database) = h.without_spare(who);
        let node = self.part(self.node(h.all.node), owner.saturating_add(self.small)).saturating_sub(h.all.node - h.spare.node);
        let (its, owners) = self.bounds(who);
        node.min(owners.saturating_sub(owner)).min(its.saturating_sub(database))
    }

    pub fn share(&self) -> Share {
        self.share
    }

    /// How much is held now, of the whole node.
    pub fn held(&self) -> usize {
        self.held.lock().all.node
    }

    /// How much of that can go.
    pub fn spare(&self) -> usize {
        self.held.lock().spare.node
    }

    fn hold(self: &Arc<Self>, who: &Who, n: usize, little: usize) -> Hold {
        Hold { budget: self.clone(), who: who.clone(), n, little, spare: false, and: None }
    }

    /// What this database may have, and all of its owner's.
    fn bounds(&self, who: &Who) -> (usize, usize) {
        let part = |n: usize| (n as u128 * who.percent as u128 / 100) as usize;
        let database = part(self.share.database).max(self.least);
        // (But no more than an owner who holds much may fill of the node: they would wait for what never comes.)
        let beyond = |n: usize| n.saturating_add(who.beyond).min(self.part(self.share.node, usize::MAX)).max(n);
        (beyond(database), beyond(part(self.share.owner).max(database.min(self.share.owner))))
    }

    /// How far the `node` ([`Budget::node`]) may be filled by an owner who holds so much then.
    fn part(&self, node: usize, owner: usize) -> usize {
        let part = if owner <= self.small {
            node
        } else if owner <= self.small.saturating_mul(16) {
            node / 4 * 3 + node % 4
        } else {
            node / 2
        };
        // (Shares so large that nothing is left for others leave nothing.)
        part.max(self.share.owner.min(node))
    }

    /// `n` more, for a hold that has so much in `all` then: how much of it is [`Budget::little`].
    fn add(&self, h: &mut Held, who: &Who, n: usize, all: usize, spare: bool) -> Result<usize, Full> {
        let little = match self.allows(&h.all, who, n) {
            Ok(()) => 0,
            Err(Full::Node) if !spare && self.is_little(h, who, n, all) => n,
            Err(full) => return Err(full),
        };
        h.count(who, n, spare);
        self.free.iter().for_each(|f| f.goes(n));
        if little > 0 {
            *h.little.entry(who.owner.clone()).or_default() += little;
            h.littles += little;
        }
        Ok(little)
    }

    /// Whether `n` gets in though their owner holds too much for that: `all` of the hold is next to nothing. Such holds go up to seven
    /// eighths of the node (the rest is for owners who hold next to nothing), and an owner has no more of them there than sixteen, and what
    /// is kept for who must get in ([`Who::beyond`]). Where others leave less of the node than its share, all of them together have no more than [`FLOOR`], and the last quarter of
    /// that is for owners who hold next to nothing.
    fn is_little(&self, h: &Held, who: &Who, n: usize, all: usize) -> bool {
        let theirs = h.little.get(&who.owner).copied().unwrap_or(0);
        let most = match h.all.of(who).0.saturating_add(n) {
            _ if self.node(h.all.node) >= self.share.node => usize::MAX,
            owner if owner <= self.small => FLOOR,
            _ => FLOOR / 4 * 3,
        };
        self.little && h.littles + n <= most && all <= self.small && h.all.node + n <= self.share.node / 8 * 7 && theirs + n <= self.small * 16 + who.beyond
    }

    /// Whether `n` more would be within the bounds, if `h` were what is held.
    fn allows(&self, h: &Counts, who: &Who, n: usize) -> Result<(), Full> {
        let (owner, database) = h.of(who);
        self.within(self.node(h.node), (h.node, owner, database), who, n)
    }

    /// The same of what the node, their owner and their database hold, where `most` may be held of the node.
    fn within(&self, most: usize, (node, owner, database): (usize, usize, usize), who: &Who, n: usize) -> Result<(), Full> {
        let sum = |held: usize| held.checked_add(n);
        let (its, owners) = self.bounds(who);
        if sum(database).is_none_or(|n| n > its) {
            return Err(Full::Database);
        }
        let Some(owner) = sum(owner).filter(|n| *n <= owners) else { return Err(Full::Owner) };
        if sum(node).is_none_or(|n| n > self.part(most, owner)) {
            return Err(Full::Node);
        }
        Ok(())
    }

    /// Give those who wait what is free. Nobody gets something that one before them waits for: of the same database or owner, or
    /// one to whom at least as much of the node is open. Nor does a statement get a place
    /// while somebody of its database waits with what they have; whoever stands behind it doesn't wait for that.
    fn grant(self: &Arc<Self>) {
        let mut granted = vec![];
        {
            let mut h = self.held.lock();
            if h.waiting.is_empty() {
                return;
            }
            // (Many of one database may wait, and all may give up at once: only the first is looked at.)
            while self.one && let Some(w) = h.waiting.pop_front() {
                if w.to.is_closed() {
                    continue;
                }
                let Ok(little) = self.add(&mut h, &w.who, w.n, w.all, false) else {
                    h.waiting.push_front(w);
                    break;
                };
                granted.push((w.to, self.hold(&w.who, w.n, little)));
            }
            let (mut owners, mut databases, mut node) = (HashSet::new(), HashSet::new(), None);
            let all = if self.one { VecDeque::new() } else { std::mem::take(&mut h.waiting) };
            for w in all {
                if w.to.is_closed() {
                    continue;
                }
                if w.place && h.middle.contains_key(&w.who.database) {
                    h.waiting.push_back(w);
                    continue;
                }
                let most = self.node(h.all.node);
                let theirs = h.all.of(&w.who).0.saturating_add(w.n);
                let part = self.part(most, theirs);
                if w.n <= self.small || !(owners.contains(&w.who.owner) || databases.contains(&w.who.database) || node.is_some_and(|before| before >= part)) {
                    match self.add(&mut h, &w.who, w.n, w.all, false) {
                        Ok(little) => {
                            granted.push((w.to, self.hold(&w.who, w.n, little)));
                            continue;
                        }
                        Err(Full::Database) => _ = databases.insert(w.who.database.clone()),
                        Err(Full::Owner) => _ = owners.insert(w.who.owner.clone()),
                        // (Not even once all have given back what they hold: others leave too little of the node, and nobody knows for how long. Who fits
                        // goes past.)
                        Err(Full::Node) if theirs > part => {}
                        Err(Full::Node) => node = node.max(Some(part)),
                    }
                }
                h.waiting.push_back(w);
            }
        }
        for (to, hold) in granted {
            // (One that has just gone gives it back here.)
            let _ = to.send(hold);
        }
    }

    fn give_back(self: &Arc<Self>, who: &Who, n: usize, little: usize, spare: bool) {
        if n == 0 {
            return;
        }
        let mut h = self.held.lock();
        h.uncount(who, n, spare);
        self.free.iter().for_each(|f| f.comes_back(n));
        h.littles -= little;
        if little > 0 && let Some(theirs) = h.little.get_mut(&who.owner) {
            *theirs -= little;
            if *theirs == 0 {
                h.little.remove(&who.owner);
            }
        }
        drop(h);
        self.grant();
    }
}

/// A place in the queue. Who gives up leaves it at once: others stand behind it, or find it full.
struct InLine<'a> {
    of: &'a Arc<Budget>,
    got: oneshot::Receiver<Hold>,
    waits: bool,
    who: &'a Who,
    /// Why they had to, and since when they do.
    why: Option<Full>,
    since: Instant,
}

impl Drop for InLine<'_> {
    fn drop(&mut self) {
        if let Some(why) = self.why {
            self.of.was_full(self.who, why, self.since, Duration::ZERO);
        }
        if self.waits {
            self.got.close();
            self.of.grant();
        }
    }
}

/// Somebody who waits for more of a budget and keeps what they have, from [`Stays::may`] on until they don't.
///
/// Those of several databases never all wait for each other, whosever they are. (In one database [`line`] sees to it.) One may wait
/// only if what they lack would be within the bounds once everybody was gone who doesn't wait like that, and all of their own
/// database. Of those who stood in a circle one would have come last, and seen that only the others in it could help: that one
/// is refused, and gives back what they have. (Who doesn't wait here can
/// stay for long, or wait for something else that one of these has. What sessions and open transactions keep isn't seen
/// across databases. Only the time ends such a wait.)
pub struct Stays {
    budget: Arc<Budget>,
    who: Who,
    /// What they hold, while they wait.
    has: Option<usize>,
}

impl Stays {
    /// Whether they may wait (on) for `lacks` more, holding `has`, while their database is using `in_use` of what it keeps to
    /// spare ([`Hold::spare_in_use`]): that can't go before those who wait do. It is to be asked again and again: those who
    /// could help may begin to wait themselves.
    pub fn may(&mut self, has: usize, lacks: usize, in_use: usize) -> bool {
        self.budget.see();
        // One lock for both, or two who ask at one moment wouldn't see each other.
        let mut h = self.budget.held.lock();
        if let Some(has) = self.has.take() {
            h.goes_on(&self.who, has);
        }
        let (owner, database) = h.stay.of(&self.who);
        // (After a change of owner not all that is the database's is this owner's. What is in use isn't counted against the
        // database itself: others may be using it, who will be gone.)
        let others = (h.stay.node - database + in_use, owner.saturating_sub(database) + in_use, 0);
        let may = has.checked_add(lacks).is_some_and(|n| self.budget.within(self.budget.node(h.all.node), others, &self.who, n).is_ok());
        if may {
            h.stays(&self.who, has, in_use);
            self.has = Some(has);
        }
        may
    }

    /// They go on, for now at least.
    pub fn go_on(&mut self) {
        if let Some(has) = self.has.take() {
            self.budget.held.lock().goes_on(&self.who, has);
        }
    }
}

impl Drop for Stays {
    fn drop(&mut self) {
        self.go_on();
        let last = {
            let mut h = self.budget.held.lock();
            let n = h.middle.get_mut(&self.who.database).expect("counted since it was made");
            *n -= 1;
            *n == 0 && h.middle.remove(&self.who.database).is_some()
        };
        // Those in the queue had to wait for it.
        if last {
            self.budget.grant();
        }
    }
}

/// What is held of a budget, until it's dropped.
pub struct Hold {
    budget: Arc<Budget>,
    who: Who,
    n: usize,
    /// So much of that is [`Budget::little`]. It goes back first.
    little: usize,
    /// It can go ([`Spares`]).
    spare: bool,
    /// More, of another budget: what was joined to it.
    and: Option<Box<Hold>>,
}

impl Hold {
    /// The same, for something that can go when its place is needed: `spares` is asked for it then.
    pub fn spare(mut self) -> Hold {
        if !self.spare {
            self.budget.held.lock().can_go(&self.who, self.n);
        }
        self.spare = true;
        self.and = self.and.take().map(|and| Box::new(and.spare()));
        self
    }

    /// [`Budget::keeps_spares`], of this one's budget and database.
    pub fn keeps_spares(&self, spares: Weak<dyn Spares>) {
        self.budget.keeps_spares(&self.who, spares);
    }

    /// Less than a quarter of what one database may have is left for this one.
    pub fn is_short(&self) -> bool {
        self.budget.left(&self.who) < self.budget.bounds(&self.who).0 / 4
    }

    /// So much of the same budget for the same database, as a hold of its own: [`Budget::wait`].
    pub async fn wait_more(&self, n: usize, until: Instant) -> Result<Hold, Full> {
        self.budget.wait_as(&self.who, n, self.size().saturating_add(n), until, false).await
    }

    /// The same for a statement that is to begin again and keeps next to nothing: it lets those of its database go first who wait
    /// with what they have ([`Stays`]).
    pub async fn wait_for_place(&self, n: usize, until: Instant) -> Result<Hold, Full> {
        self.budget.wait_as(&self.who, n, self.size().saturating_add(n), until, true).await
    }

    /// One that is to hold `n` in all would go past somebody of the same database or owner who waits. (Never for next
    /// to nothing.)
    pub fn goes_past(&self, n: usize) -> bool {
        n > self.budget.small && self.budget.held.lock().waiting.iter().any(|w| !w.to.is_closed() && (w.who.database == self.who.database || w.who.owner == self.who.owner))
    }

    /// Whether [`Hold::grow`] by so much would be allowed now, once what can go has gone; nothing goes for the question. (What is
    /// [`Hold::left`] is no promise: more of the node is open to who asks for little.)
    pub fn fits(&self, n: usize) -> bool {
        self.budget.room(&self.who, n).is_some() || !self.spare && {
            let h = self.budget.held.lock();
            self.budget.allows(&h.all, &self.who, n) == Err(Full::Node) && self.budget.is_little(&h, &self.who, n, self.size().saturating_add(n))
        }
    }

    /// How much more this one's database could have now if `goes` of what it holds went back, and all that is kept to spare but
    /// what is `in_use`.
    pub fn could_have(&self, goes: usize, in_use: InUse) -> usize {
        let b = &self.budget;
        let (its, owners) = b.bounds(&self.who);
        b.see();
        let h = b.held.lock();
        let (owner, database) = h.without_spare(&self.who);
        let most = b.node(h.all.node);
        let held = [h.all.node - h.spare.node + in_use.node, owner + in_use.owner, database + in_use.database];
        let [node, owner, database] = held.map(|held| held.saturating_sub(goes));
        // Who holds little then may fill more of the node.
        let node = [b.small, b.small.saturating_mul(16), usize::MAX].map(|holds| b.part(most, holds).saturating_sub(node).min(holds.saturating_sub(owner)));
        node.into_iter().max().unwrap_or(0).min(owners.saturating_sub(owner)).min(its.saturating_sub(database))
    }

    /// How many of this one's database are in the queue for a place.
    pub fn in_queue(&self) -> usize {
        self.budget.held.lock().waiting.iter().filter(|w| w.place && w.who.database == self.who.database && !w.to.is_closed()).count()
    }

    /// For one who has to wait for more and keep what they have. Until it is dropped no statement of the same database
    /// that stands in the queue gets a place.
    pub fn stays(&self) -> Stays {
        *self.budget.held.lock().middle.entry(self.who.database.clone()).or_default() += 1;
        Stays { budget: self.budget.clone(), who: self.who.clone(), has: None }
    }

    /// [`Budget::left`] of whose this is.
    pub fn left(&self) -> usize {
        self.budget.left(&self.who)
    }

    /// What is kept to spare and in use now. (It asks who keeps it; all of the node no more often than [`Budget::look`] does.)
    pub fn spare_in_use(&self) -> InUse {
        let now = Instant::now();
        let (all, (owner, database), known, keepers) = {
            let h = self.budget.held.lock();
            let known = h.used.filter(|used| now < used.0 + LOOK).map(|used| used.1);
            let of_owner = h.spared.get(&self.who.owner);
            let of = h.keepers.iter().filter_map(|(database, spares)| {
                let (own, theirs) = (*database == self.who.database, of_owner.and_then(|o| o.get(database)).copied().unwrap_or(0));
                (known.is_none() || own || theirs > 0).then(|| Some((own, theirs, spares.upgrade()?)))?
            });
            (h.spare.node, h.spare.of(&self.who), known, of.collect::<Vec<_>>())
        };
        let idle: Vec<(bool, usize, usize)> = keepers.iter().map(|(own, theirs, spares)| (*own, *theirs, spares.idle())).collect();
        let node = known.unwrap_or_else(|| {
            let used = all.saturating_sub(idle.iter().map(|k| k.2).sum());
            self.budget.held.lock().used = Some((now, used));
            used
        });
        InUse {
            node,
            owner: owner.saturating_sub(idle.iter().map(|k| k.2.min(k.1)).sum()),
            database: database.saturating_sub(idle.iter().filter(|k| k.0).map(|k| k.2).sum()),
        }
    }

    /// The most that this one's database may hold in all, and what it holds now that can't go.
    pub fn of_database(&self) -> (usize, usize) {
        let (database, owner) = self.budget.bounds(&self.who);
        (database.min(owner), self.budget.held.lock().without_spare(&self.who).1)
    }

    pub fn size(&self) -> usize {
        self.n + self.and.as_ref().map_or(0, |a| a.size())
    }

    pub fn grow(&mut self, n: usize) -> Result<(), Full> {
        // (Who keeps what they have tries again soon.)
        let refused = |full: &Full| self.budget.was_full(&self.who, *full, Instant::now(), LOOK);
        self.little += self.budget.get(&self.who, n, self.size().saturating_add(n), self.spare).inspect_err(refused)?;
        self.n += n;
        Ok(())
    }

    /// Count `n` more that are there already, over the bounds if it must be: the next who asks is refused.
    pub fn must_grow(&mut self, n: usize) {
        self.budget.held.lock().count(&self.who, n, self.spare);
        self.budget.free.iter().for_each(|f| f.goes(n));
        self.n += n;
    }

    /// Give back all but `n`.
    pub fn shrink_to(&mut self, n: usize) {
        let own = self.n.min(n);
        if let Some(and) = &mut self.and {
            and.shrink_to(n - own);
            if and.size() == 0 {
                self.and = None;
            }
        }
        let little = self.little.min(self.n - own);
        self.little -= little;
        self.budget.give_back(&self.who, self.n - own, little, self.spare);
        self.n = own;
    }

    /// Part of it, up to `n`, as a hold of its own.
    pub fn split(&mut self, n: usize) -> Hold {
        let own = n.min(self.n);
        self.n -= own;
        // (What stays keeps as little of that as it can.)
        let little = self.little.min(own);
        self.little -= little;
        let mut part = self.budget.hold(&self.who, own, little);
        part.spare = self.spare;
        if let Some(and) = self.and.as_mut().filter(|_| own < n) {
            part.join(and.split(n - own));
        }
        part
    }

    /// Two become one.
    pub fn join(&mut self, mut other: Hold) {
        if let Some(and) = other.and.take() {
            self.join(*and);
        }
        if Arc::ptr_eq(&self.budget, &other.budget) && self.who == other.who && self.spare == other.spare {
            self.n += std::mem::take(&mut other.n);
            self.little += std::mem::take(&mut other.little);
        } else if other.n > 0 {
            match &mut self.and {
                Some(and) => and.join(other),
                none => *none = Some(Box::new(other)),
            }
        }
    }
}

impl std::fmt::Debug for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hold({})", self.size())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.budget.give_back(&self.who, self.n, self.little, self.spare);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nothing_is_left(b: &Budget) -> bool {
        let h = b.held.lock();
        [&h.all, &h.spare, &h.stay].iter().all(|c| c.node == 0 && c.owners.is_empty() && c.databases.is_empty())
            && h.little.is_empty() && h.littles == 0 && h.spared.is_empty() && h.in_use.is_empty() && h.middle.is_empty() && h.waiting.is_empty()
    }

    /// A node of 400 MB in all for this budget, of which others leave so much free as `left` says.
    fn beside_others(left: usize) -> (Arc<Budget>, Arc<std::sync::atomic::AtomicUsize>) {
        let left = Arc::new(std::sync::atomic::AtomicUsize::new(left));
        let l = left.clone();
        let free = free::Free::new(move || Some(l.load(std::sync::atomic::Ordering::Relaxed)));
        (Budget::for_plans(Share { node: 400 << 20, owner: 200 << 20, database: 100 << 20 }, 32 << 20).beside(&free), left)
    }

    const MB: usize = 1 << 20;
    const SOON: Duration = Duration::from_millis(200);

    #[tokio::test(start_paused = true)]
    async fn no_more_is_given_away_than_others_leave_of_the_node() {
        let (b, left) = beside_others(150 * MB);
        let [a, c, d] = ["a", "c", "d"].map(|n| Who::new(n, n));
        let first = b.take(&a, 90 * MB).unwrap();
        // 60 are left, of which an owner who holds much leaves the half of all to others: it's known at once, without asking anew.
        assert_eq!(b.take(&c, 70 * MB).unwrap_err(), Full::Node);
        assert!(b.left(&c) <= 60 * MB && first.is_short(), "{}", b.left(&c));
        // Who has taken it and holds it: nothing more is free, and small things go on.
        left.store(0, std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(SOON).await;
        assert_eq!(b.take(&c, 10 * MB).unwrap_err(), Full::Node);
        let small: Vec<Hold> = (0..300).map_while(|n| b.take(&Who::new(&format!("s{n}"), &format!("s{n}")), 500 << 10).ok()).collect();
        assert_eq!(small.len(), (64 << 10) / 500, "but not without end");
        drop(small);
        // Owners who take all they get leave room for a small thing of somebody new.
        let many: Vec<Hold> = (0..20).flat_map(|o| {
            let o = Who::new(&format!("o{o}"), &format!("o{o}"));
            let large = b.take(&o, 32 * MB).ok();
            let more: Vec<Hold> = (0..40).map_while(|_| b.take(&o, 500 << 10).ok()).collect();
            large.into_iter().chain(more)
        }).collect();
        assert!(b.take(&a, 500 << 10).is_err() && (0..30).all(|n| b.take(&Who::new(&format!("n{n}"), "n"), 500 << 10).is_ok()));
        drop(many);
        // What comes back can be had again. Others leave more: then there is more, up to the budget's own bounds.
        drop(first);
        drop(b.take(&c, 60 * MB).unwrap());
        left.store(4000 * MB, std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(SOON).await;
        let all = [b.take(&a, 100 * MB).unwrap(), b.take(&c, 100 * MB).unwrap()];
        assert_eq!(b.take(&d, 100 * MB).unwrap_err(), Full::Node, "half of the node");
        drop(all);
        assert!(nothing_is_left(&b));
    }

    /// Nobody tells when others leave more: who waits finds out. And who fits goes past one who doesn't.
    #[tokio::test(start_paused = true)]
    async fn who_waits_gets_it_once_others_leave_more() {
        let (b, left) = beside_others(70 * MB);
        let wait = |name: &str, n: usize| {
            let (b, who) = (b.clone(), Who::new(name, name));
            tokio::spawn(async move { b.wait(&who, n, Instant::now() + Duration::from_secs(20)).await.map(|h| (h, Instant::now())) })
        };
        let (began, large) = (Instant::now(), wait("large", 90 * MB));
        tokio::time::sleep(SOON).await;
        let (small, at) = wait("small", 30 * MB).await.unwrap().unwrap();
        assert!(at < began + 2 * SOON && !large.is_finished());
        tokio::time::sleep(Duration::from_secs(5)).await;
        left.store(500 * MB, std::sync::atomic::Ordering::Relaxed);
        let (_, at) = large.await.unwrap().unwrap();
        assert!(at < began + Duration::from_secs(5) + 3 * SOON, "after {:?}", at - began);
        // So long the node was full for one of them, and for the other while it waited for its turn: no longer than they waited.
        let full = b.free.as_ref().unwrap().full_since_last();
        assert!(full.is_zero() || full <= at - began, "{full:?}");
        drop(small);
    }

    /// Waits of some milliseconds are a busy node's, not a full one's. Who is refused counts for more.
    #[tokio::test(start_paused = true)]
    async fn short_waits_make_no_full_node() {
        let (b, _) = beside_others(4000 * MB);
        let free = b.free.clone().unwrap();
        for round in 0..20 {
            let holds = ["x", "y"].map(|n| b.take(&Who::new(n, n), 100 * MB).unwrap());
            let waits = ["a", "c"].map(|n| {
                let b = b.clone();
                tokio::spawn(async move { b.wait(&Who::new(n, n), 50 * MB, Instant::now() + Duration::from_secs(5)).await.is_ok() })
            });
            tokio::time::sleep(Duration::from_millis(5)).await;
            drop(holds);
            for w in waits {
                assert!(w.await.unwrap(), "{round}");
            }
        }
        let waited = free.full_since_last();
        assert!(waited > Duration::ZERO && waited <= 20 * Duration::from_millis(7), "{waited:?}");
        let _all = ["x", "y"].map(|n| b.take(&Who::new(n, n), 100 * MB).unwrap());
        assert!(["a", "c"].map(|n| b.take(&Who::new(n, n), 50 * MB).is_err()) == [true; 2]);
        assert_eq!(free.full_since_last(), free::REFUSED);
    }

    /// Two in the middle who would be helped by each other on an empty node: where others leave too little for both, one goes.
    #[tokio::test(start_paused = true)]
    async fn those_in_the_middle_go_by_what_is_free() {
        let (b, left) = beside_others(4000 * MB);
        let holds = ["a", "c"].map(|n| b.take(&Who::new(n, n), 60 * MB).unwrap());
        left.store(10 * MB, std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(SOON).await;
        let [mut one, mut two] = [holds[0].stays(), holds[1].stays()];
        // With the other gone there are 70: enough for the one who lacks 30, and not for 80.
        assert!(!one.may(60 * MB, 80 * MB, 0) && one.may(60 * MB, 30 * MB, 0));
        assert!(!two.may(60 * MB, 30 * MB, 0), "the other waits and keeps what it has");
        assert_eq!(holds[0].could_have(0, InUse::default()), 10 * MB);
    }

    #[tokio::test(start_paused = true)]
    async fn who_gives_up_leaves_the_queue() {
        let (b, who) = (Budget::of_one(100, 10), Who::new("a", "a"));
        let first = b.take(&who, 60).unwrap();
        let wait = |n, seconds| {
            let (b, who) = (b.clone(), who.clone());
            tokio::spawn(async move { b.wait(&who, n, Instant::now() + Duration::from_secs(seconds)).await.map(|h| (h, Instant::now())) })
        };
        let began = Instant::now();
        // Ten ask for more than is left, and nobody else gets in line.
        let many: Vec<_> = (0..9).map(|_| wait(50, 1)).chain([wait(50, 100)]).collect();
        tokio::task::yield_now().await;
        assert!(wait(50, 100).await.unwrap().is_err());
        tokio::time::sleep(Duration::from_secs(2)).await;
        // Nine have given up. What fits stands behind the one that is left, until it goes too: by itself or because nobody asks any more.
        let small = wait(30, 100);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!small.is_finished());
        many[9].abort();
        assert_eq!(small.await.unwrap().unwrap().1 - began, Duration::from_secs(4));
        drop(first);
        assert!(nothing_is_left(&b));
    }

    /// Things of ten bytes, the oldest first; those in use stay.
    struct Shelf(Mutex<Vec<(u32, bool, Hold)>>);

    impl Spares for Shelf {
        fn idle(&self) -> usize {
            self.0.lock().iter().filter(|i| !i.1).count() * 10
        }

        fn give_up(&self, n: usize) -> usize {
            let mut its = self.0.lock();
            let mut gone = vec![];
            while gone.len() * 10 < n && let Some(at) = its.iter().position(|i| !i.1) {
                gone.push(its.remove(at));
            }
            drop(its);
            gone.len() * 10
        }
    }

    impl Shelf {
        fn of(b: &Arc<Budget>, who: &Who) -> Arc<Shelf> {
            let shelf = Arc::new(Shelf(Mutex::default()));
            b.keeps_spares(who, Arc::downgrade(&shelf) as Weak<dyn Spares>);
            shelf
        }

        fn put(&self, b: &Arc<Budget>, who: &Who, name: u32) -> Result<(), Full> {
            let mut hold = b.nothing(who).spare();
            hold.grow(10)?;
            self.0.lock().push((name, false, hold));
            Ok(())
        }

        fn has(&self) -> Vec<u32> {
            self.0.lock().iter().map(|i| i.0).collect()
        }
    }

    /// What is kept is found by whom it's counted for, whoever the database belonged to when it was loaded.
    #[test]
    fn what_a_database_keeps_goes_for_its_owner_before_and_after() {
        let b = Budget::make(Share { node: 400, owner: 80, database: 70 }, 1, 70, (10, 10));
        let (before, after) = (Who::new("a", "1"), Who::new("b", "1"));
        let shelf = Shelf::of(&b, &before);
        (1..=3).for_each(|n| shelf.put(&b, &before, n).unwrap());
        (4..=6).for_each(|n| shelf.put(&b, &after, n).unwrap());
        // For another database of the owner it had.
        let mut theirs = b.nothing(&Who::new("a", "2"));
        assert!(!theirs.fits(81));
        theirs.grow(60).unwrap();
        assert_eq!(shelf.has(), [2, 3, 4, 5, 6]);
        theirs.shrink_to(0);
        // And for one of the owner it has now. (What is older goes before that is found, though it's no help.)
        let mut its = b.nothing(&Who::new("b", "3"));
        its.grow(70).unwrap();
        assert_eq!(shelf.has(), [6]);
        drop((theirs, its, shelf));
        assert!(nothing_is_left(&b));
    }

    /// What is held already can go from a moment on: it is counted once all the while, joined holds too.
    #[test]
    fn what_is_held_can_become_something_that_can_go() {
        let b = Budget::make(Share { node: 200, owner: 80, database: 50 }, 1, 50, (10, 10));
        let (mut hold, mut other) = (b.nothing(&Who::new("a", "1")), b.nothing(&Who::new("a", "2")));
        hold.grow(30).unwrap();
        other.grow(10).unwrap();
        hold.join(other);
        assert_eq!((b.held(), b.spare()), (40, 0));
        let hold = hold.spare().spare();
        assert_eq!((b.held(), b.spare(), hold.size()), (40, 40, 40));
        assert_eq!((hold.of_database().1, b.left(&Who::new("a", "2"))), (0, 50));
        drop(hold);
        assert!(nothing_is_left(&b));
    }

    #[tokio::test(start_paused = true)]
    async fn what_can_go_does_before_anybody_is_refused_or_waits() {
        let b = Budget::make(Share { node: 200, owner: 80, database: 50 }, 1, 50, (10, 10));
        let (one, two) = (Who::new("a", "1"), Who::new("a", "2"));
        let (first, second) = (Shelf::of(&b, &one), Shelf::of(&b, &two));
        (1..=5).for_each(|n| first.put(&b, &one, n).unwrap());
        // It counts as held, and as free for whoever asks how much there is.
        let mut hold = b.nothing(&one);
        assert_eq!((b.held(), b.spare(), b.left(&one), hold.of_database(), hold.is_short()), (50, 50, 50, (50, 0), false));
        // Another of its kind takes the place of the oldest.
        first.put(&b, &one, 6).unwrap();
        assert_eq!(first.has(), [2, 3, 4, 5, 6]);
        hold.grow(15).unwrap();
        assert_eq!((first.has(), b.held(), b.left(&one)), (vec![4, 5, 6], 45, 35));
        // Nothing goes for who won't fit anyway.
        assert_eq!(hold.grow(36), Err(Full::Database));
        // Nor for who only asks whether they would fit.
        assert!(hold.fits(16) && !hold.fits(36));
        assert_eq!(first.has(), [4, 5, 6]);
        // Nor when what could go is in use.
        assert_eq!(hold.spare_in_use().database, 0);
        first.0.lock().iter_mut().take(2).for_each(|i| i.1 = true);
        assert_eq!(hold.spare_in_use().database, 20);
        assert!(!hold.fits(16) && hold.grow(16) == Err(Full::Database));
        assert_eq!(first.has(), [4, 5, 6]);
        first.0.lock().iter_mut().for_each(|i| i.1 = false);
        // The other database's go when their owner has no more room: of 80 it holds 45 already.
        (11..=13).for_each(|n| second.put(&b, &two, n).unwrap());
        let other = b.take(&two, 20).unwrap();
        assert_eq!((first.has(), second.has(), b.held()), (vec![6], vec![11, 12, 13], 75));
        // One in use stays, and who waits gets its place once nobody uses it any more.
        first.0.lock().iter_mut().chain(second.0.lock().iter_mut()).for_each(|i| i.1 = true);
        assert_eq!(hold.grow(10), Err(Full::Owner));
        let waits = {
            let (b, one) = (b.clone(), one.clone());
            tokio::spawn(async move { b.wait(&one, 15, Instant::now() + Duration::from_secs(10)).await.map(|h| h.size()) })
        };
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!waits.is_finished());
        second.0.lock()[0].1 = false;
        assert_eq!(waits.await.unwrap(), Ok(15));
        assert_eq!((first.has(), second.has()), (vec![6], vec![12, 13]));
        drop((hold, other));
        first.0.lock().clear();
        // Whose keeper is gone nobody asks any more.
        let last = std::mem::take(&mut *second.0.lock());
        drop(second);
        assert_eq!(b.take(&two, 45).unwrap_err(), Full::Database);
        drop(last);
        assert!(nothing_is_left(&b));
    }

    #[tokio::test]
    async fn nobody_takes_what_others_need() {
        let small = Budget::new(Share { node: 200, owner: 40, database: 5 });
        let part = |percent, database: &str| Who::new("o", database).with_percent(percent);
        let _held = (small.take(&part(25, "a"), 5).unwrap(), small.take(&part(25, "b"), 5).unwrap());
        assert_eq!(small.take(&part(25, "c"), 1).unwrap_err(), Full::Owner, "a quarter of 40 is taken");
        assert!(small.take(&part(100, "c"), 5).is_ok());
        assert!(Budget::new(Share { node: 200, owner: 40, database: 5 }).take(&part(1, "a"), 5).is_ok(), "one database's worth is everybody's");

        let b = Budget::new(Share { node: 20, owner: 6, database: 4 });
        let (a1, a2, c) = (Who::new("a", "1"), Who::new("a", "2"), Who::new("c", "3"));
        let mut one = b.take(&a1, 3).unwrap();
        assert_eq!(b.take(&a1, 2).unwrap_err(), Full::Database);
        let two = b.take(&a2, 3).unwrap();
        assert_eq!(one.grow(1).unwrap_err(), Full::Owner);
        let mut three = b.take(&c, 4).unwrap();
        // One that waits gets it as soon as it's there, or gives up in time.
        let until = Instant::now() + Duration::from_millis(50);
        assert_eq!(b.wait(&a1, 1, until).await.unwrap_err(), Full::Owner);
        let (got, ()) = tokio::join!(b.wait(&a1, 1, Instant::now() + Duration::from_secs(5)), async { drop(two) });
        one.join(got.unwrap());
        // Holds of two budgets are one, and each part goes back to where it's from.
        let other = Budget::new(Share { node: 9, owner: 9, database: 9 });
        three.join(other.take(&c, 5).unwrap());
        let part = three.split(6);
        assert_eq!((three.size(), part.size(), b.held(), other.held()), (3, 6, 8, 5));
        three.shrink_to(1);
        assert_eq!((three.size(), b.held(), other.held()), (1, 8, 3));
        drop((one, part, three));
        assert!(nothing_is_left(&b) && nothing_is_left(&other));
        // What is there already is counted, and nobody gets more until it's gone.
        let mut all = b.nothing(&a1);
        assert_eq!((b.left(&a1), all.size()), (4, 0));
        all.must_grow(9);
        assert_eq!((b.left(&a1), b.left(&c), b.take(&a2, 1).unwrap_err()), (0, 4, Full::Owner));
        all.shrink_to(1);
        assert_eq!(b.left(&a1), 3);
        drop(all);
        assert!(nothing_is_left(&b));
    }

    /// A plan's part counts for each database, down to what everybody has.
    #[test]
    fn a_smaller_plan_has_less_for_one_database_too() {
        let b = Budget::for_plans(Share { node: 1000, owner: 200, database: 200 }, 30);
        for (percent, most) in [(100, 200), (50, 100), (25, 50), (5, 30)] {
            let who = Who::new("o", "d").with_percent(percent);
            assert_eq!(b.left(&who), most);
            assert!(b.take(&who, most).is_ok() && b.take(&who, most + 1).is_err());
            let half = b.take(&who, most / 2).unwrap();
            assert!(!half.is_short() && b.take(&Who::new("o", "e").with_percent(percent), most).is_err());
        }
    }

    /// Eight owners have the half of a node that is open to who holds much.
    #[tokio::test(start_paused = true)]
    async fn next_to_nothing_gets_in_beside_much_of_the_same_owners() {
        const MB: usize = 1 << 20;
        const LITTLE: usize = 64 << 10;
        let share = Share { node: 475 * MB, owner: 118 * MB, database: 96 * MB };
        let who = |n: usize| Who::new(&format!("o{n}"), &format!("d{n}"));
        let much = |b: &Arc<Budget>| (1..=8).map(|n| b.take(&who(n), if n < 8 { 30 * MB } else { 27 * MB + MB / 2 }).unwrap()).collect::<Vec<_>>();
        let of_places = Budget::new(share);
        let held = much(&of_places);
        assert_eq!(of_places.take(&who(8), LITTLE).unwrap_err(), Full::Node, "in a budget of anything else it's as it was");
        drop(held);
        assert!(nothing_is_left(&of_places));

        let b = Budget::for_plans(share, 32 * MB);
        let mut held = much(&b);
        assert_eq!(b.take(&who(8), MB).unwrap_err(), Full::Node);
        // One that grows does until it's more than next to nothing, however small its steps.
        let mut grows = b.nothing(&who(8));
        while grows.fits(LITTLE) {
            grows.grow(LITTLE).unwrap();
        }
        assert_eq!((grows.size(), grows.grow(LITTLE)), (7 * LITTLE, Err(Full::Node)));
        let part = grows.split(3 * LITTLE);
        grows.shrink_to(LITTLE);
        assert_eq!(b.held.lock().little["o8"], 4 * LITTLE);
        assert!(grows.wait_more(LITTLE, Instant::now() + Duration::from_secs(30)).await.is_ok());
        grows.join(part);
        drop(grows);
        assert!(b.held.lock().little.is_empty());
        // However many an owner has, together they are no more than sixteen of the largest.
        let small = 118 * MB / 256;
        let crowd = |b: &Arc<Budget>, who: &Who| std::iter::from_fn(|| b.take(who, LITTLE).ok()).collect::<Vec<_>>();
        let first = crowd(&b, &who(8));
        assert_eq!(first.len(), small * 16 / LITTLE);
        // What is kept for who must get in is there still.
        let more = crowd(&b, &who(8).with_beyond(8 * MB));
        assert!((8 * MB / LITTLE..=8 * MB / LITTLE + 1).contains(&more.len()), "{}", more.len());
        held.extend(first.into_iter().chain(more));
        // And the node is never full of them: who has nothing gets it.
        for n in 1..=8 {
            held.extend(crowd(&b, &who(n).with_beyond(40 * MB)));
        }
        assert!((share.node / 8 * 7 - LITTLE..=share.node / 8 * 7).contains(&b.held()), "{}", b.held() >> 20);
        assert!(b.take(&who(9), LITTLE).is_ok());
        drop(held);
        assert!(nothing_is_left(&b));
    }

    /// A little is kept for some of a database, beyond what it may have; never more than the node has.
    #[test]
    fn a_little_beyond_the_rest_is_only_for_who_may() {
        let who = Who::new("o", "d");
        let more = who.clone().with_beyond(8);
        let b = Budget::new(Share { node: 1000, owner: 100, database: 100 });
        let full = b.take(&who, 100).unwrap();
        assert_eq!((b.left(&who), b.left(&more)), (0, 8));
        let theirs = b.take(&more, 8).unwrap();
        assert!(b.take(&more, 1).is_err() && theirs.of_database() == (108, 108));
        drop((full, theirs));
        assert!(nothing_is_left(&b));
        // (Alone on the node they get no more than what is promised.)
        for (node, owner, most) in [(100, 100, 100), (24, 12, 12), (30, 12, 15)] {
            let hold = Budget::new(Share { node, owner, database: owner }).nothing(&more);
            assert_eq!(hold.of_database().0, most, "{node} {owner}");
        }
    }

    /// One owner can't have the whole queue.
    #[tokio::test(start_paused = true)]
    async fn an_owner_waits_in_a_part_of_the_queue() {
        let b = Budget::of_parts(Share { node: 100, owner: 10, database: 10 }, 1);
        let (one, other) = (Who::new("one", "1"), Who::new("other", "2"));
        let _held = (b.take(&one, 10).unwrap(), b.take(&other, 10).unwrap());
        let until = Instant::now() + Duration::from_millis(300);
        let ask = |who: &Who, n: usize| { let (b, who) = (b.clone(), who.clone()); async move { b.wait(&who, n, until).await.map(drop) } };
        let mut all: Vec<_> = (0..WAITING_EACH + 50).map(|_| tokio::spawn(ask(&one, 5))).collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(all.iter().filter(|t| t.is_finished()).count(), 50, "refused at once");
        all.push(tokio::spawn(ask(&other, 5)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!all.last().unwrap().is_finished(), "another waits");
        futures_done(all).await;
        assert_eq!(b.held(), 20);
    }

    async fn futures_done(all: Vec<tokio::task::JoinHandle<Result<(), Full>>>) {
        for t in all {
            assert!(t.await.unwrap().is_err());
        }
    }

    #[tokio::test]
    async fn they_get_it_in_order() {
        let b = Budget::of_parts(Share { node: 200, owner: 50, database: 40 }, 1);
        let (a, other) = (Who::new("a", "1"), Who::new("b", "2"));
        let first = b.take(&a, 30).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let order = Mutex::new(vec![]);
        let one = |name, n| {
            let (b, a, order) = (&b, &a, &order);
            async move {
                let h = b.wait(a, n, until).await.unwrap();
                order.lock().push(name);
                tokio::time::sleep(Duration::from_millis(20)).await;
                drop(h);
            }
        };
        let gone = tokio::time::timeout(Duration::from_millis(20), b.wait(&a, 40, until));
        assert!(gone.await.is_err());
        tokio::join!(biased; one("large", 40), one("fits, but came later", 10), one("next to nothing", 1), async {
            // Another owner doesn't stand behind them.
            drop(b.wait(&other, 40, until).await.unwrap());
            order.lock().push("other");
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(first);
        });
        assert_eq!(*order.lock(), ["next to nothing", "other", "large", "fits, but came later"]);
        assert!(nothing_is_left(&b));
    }

    /// Who holds something asks for more in its own name, and sees that somebody waits.
    #[tokio::test(start_paused = true)]
    async fn a_hold_waits_for_more() {
        let b = Budget::new(Share { node: 1000, owner: 1000, database: 100 });
        let (a, other) = (Who::new("o", "a"), Who::new("p", "c"));
        let first = b.take(&a, 80).unwrap();
        assert_eq!((first.of_database(), first.goes_past(50)), ((100, 80), false));
        let nothing = b.nothing(&a);
        let waits = tokio::spawn(async move { nothing.wait_more(60, Instant::now() + Duration::from_secs(5)).await.map(|h| h.size()) });
        tokio::task::yield_now().await;
        assert!(first.goes_past(90) && !first.goes_past(1) && !b.nothing(&other).goes_past(90));
        drop(first);
        assert_eq!(waits.await.unwrap(), Ok(60));
    }

    /// Three owners on a node of which each may have half.
    #[test]
    fn those_who_wait_and_keep_what_they_have_never_stand_in_a_circle() {
        let all = Budget::new(Share { node: 800, owner: 400, database: 300 });
        let of = |owner: &str, db: &str| all.nothing(&Who::new(owner, db));
        let (a, a2, b, c) = (of("a", "1"), of("a", "2"), of("b", "3"), of("c", "4"));
        let (mut wa, mut wa2, mut wb, mut wc) = (a.stays(), a2.stays(), b.stays(), c.stays());
        // 400 of the node are open to each. Whoever else holds something isn't asked: they will be gone.
        assert!(wa.may(200, 100, 0));
        assert!(!wb.may(150, 60, 0), "200, 150 and 60 are more than 400, and both would wait");
        assert!(wb.may(150, 50, 0));
        assert!(!wc.may(40, 20, 0) && wc.may(40, 10, 0));
        // The first turns out to lack more, now that the others wait too: there is nobody left who could help.
        assert!(!wa.may(200, 20, 0) && wa.may(200, 10, 0));
        wb.go_on();
        assert!(wa.may(200, 100, 0));
        // One owner's databases, and a database alone.
        drop((wb, wc));
        assert!(!wa2.may(150, 60, 0) && wa2.may(150, 50, 0));
        drop(wa2);
        assert!(!wa.may(250, 60, 0) && wa.may(250, 50, 0));
        drop(wa);
        // What a database is using of what it keeps to spare doesn't go before they do, and is there once for all who wait.
        let (mut wa, mut again, mut wb) = (a.stays(), a.stays(), b.stays());
        assert!(wa.may(150, 50, 50));
        assert!(!wb.may(100, 60, 50) && wb.may(100, 40, 50));
        drop(wb);
        assert!(again.may(50, 200, 50));
        assert_eq!(all.held.lock().stay.node, 150 + 50 + 50);
        drop((wa, again));
        assert!(nothing_is_left(&all));
        // The database gets another owner while they wait: what it's using is that one's then, and nothing stays counted.
        let sold = of("b", "1");
        let (mut before, mut after) = (a.stays(), sold.stays());
        assert!(before.may(100, 50, 50) && after.may(100, 40, 60));
        assert_eq!(all.held.lock().stay.owners, HashMap::from([("a".into(), 100), ("b".into(), 160)]));
        before.go_on();
        assert!(before.may(100, 40, 30));
        assert_eq!(all.held.lock().stay.owners, HashMap::from([("a".into(), 130), ("b".into(), 100)]));
        drop(before);
        drop(after);
        assert!(nothing_is_left(&all));
    }

    /// What a database could have beside others is what it would be given then, and not a byte more.
    #[test]
    fn what_could_be_had_is_as_much_as_there_would_be() {
        let all = Budget::of_parts(Share { node: 1000, owner: 400, database: 300 }, 10);
        for others in [0, 550, 650, 720, 900, 995, 1000] {
            for (own, goes) in [(0, 0), (5, 0), (5, 5), (100, 0), (100, 60), (290, 290)] {
                let (mut of_others, mut mine) = (all.nothing(&Who::new("others", "others")), all.nothing(&Who::new("a", "a")));
                of_others.must_grow(others);
                mine.must_grow(own);
                let could = mine.could_have(goes, InUse::default());
                mine.shrink_to(own - goes);
                assert!(could == 0 || mine.fits(could), "{others} {own} {goes}: {could}");
                assert!(!mine.fits(could + 1), "{others} {own} {goes}: {could}");
            }
        }
    }

    /// Somebody who holds little may fill more of the node than with what they ask for: `fits` says what `grow` will.
    #[test]
    fn what_is_left_is_no_promise_and_what_fits_is() {
        let b = Budget::new(Share { node: 1 << 30, owner: 256 << 20, database: 256 << 20 });
        let mut others = Vec::new();
        for owner in ["b", "c", "d"] {
            let mut h = b.nothing(&Who::new(owner, owner));
            h.must_grow(205 << 20);
            others.push(h);
        }
        let mut mine = b.nothing(&Who::new("a", "a"));
        let n = 100 << 20;
        assert!(mine.left() >= n && !mine.fits(n) && mine.grow(n) == Err(Full::Node), "{}", mine.left() >> 20);
        others.pop();
        assert!(mine.fits(n) && mine.grow(n).is_ok());
    }
}
