//! One room of a node for what requests' bodies take: their bytes, and what they are decoded to. Every product takes from it, so
//! that all of them together don't take more than a node has.
//!
//! It has three lanes. What is still **arriving** has a quarter. Whoever has begun goes before whoever begins, and of those who
//! wait for each other one always gets to its end. **Small**
//! requests have a sixteenth, so they never stand behind large ones. The rest is for the others: those of up to [`MIDDLE`] take
//! what there is, and only larger ones stand in line for it.
//!
//! One product's requests have two thirds of the large lane at most, and one account in one product as much as its largest request
//! takes, on every node the same: a request that is taken by one node is taken by each. What an account may never have is refused
//! at once ([`NoRoom::TooLarge`]).

use crate::{Budget, Full, Hold, Share, Who};
use parking_lot::Mutex;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

/// The most that one request takes, of any product. A room is never so small that it doesn't fit.
pub const LARGEST: usize = 256 << 20;
/// The most bytes that the body of one request has, of any product.
pub const BODY: usize = 64 << 20;
/// A request that takes no more is small.
pub const SMALL: usize = 1 << 20;
/// One that takes no more doesn't stand in line behind a larger one, whoever's that is.
pub const MIDDLE: usize = 16 << 20;
/// The part of a machine's memory that is the room.
const PART: usize = 4;
/// So often one asks again whether there is room where nobody tells.
const LOOK: Duration = Duration::from_millis(20);

/// The most that a body may take to arrive: a minute, and a second more for each 32 KiB of it. (Where others wait, a slow one gives
/// its place up earlier: [`Place::told`].)
pub fn arrives_by(began: Instant, read: usize) -> Instant {
    began + Duration::from_secs(60 + (read / (32 << 10)) as u64)
}

/// With room for everybody nobody is cut off for being slow. While others wait for room, whoever has sent less than this a second...
const SLOWEST: usize = 256 << 10;
/// ...for so long, or nothing for so long, gives up their place, the slowest first.
const SLOW_FOR: Duration = Duration::from_secs(120);
const SILENT_FOR: Duration = Duration::from_secs(20);
/// Whoever was told and has the place still after so long doesn't listen: the next is told.
const LISTENS: Duration = Duration::from_secs(2);
/// Of a body that's no longer than [`SPARED`] so much a second is enough: with less it wouldn't arrive in its time ([`arrives_by`]).
const TRICKLES: usize = 16 << 10;
const SPARED: usize = 4 << 20;

/// A body that is arriving, as those see it who wait for room.
struct Arrival {
    product: &'static str,
    seen: Mutex<Seen>,
    /// It's to give up its place, since then.
    told: Notify,
    asked: Mutex<Option<Instant>>,
}

struct Seen {
    /// How much was here when, a sample a second, back to [`SLOW_FOR`] ago.
    since: VecDeque<(Instant, usize)>,
    last: Instant,
    read: usize,
    /// It waits for room itself, since then: its sender is held back, and not slow.
    waits: Option<Instant>,
}

/// Until it's dropped, a body waits for room.
struct Waits(Arc<Arrival>);

impl Waits {
    fn new(of: Arc<Arrival>) -> Waits {
        of.waits(true);
        Waits(of)
    }
}

impl Drop for Waits {
    fn drop(&mut self) {
        self.0.waits(false);
    }
}

impl Arrival {
    fn new(product: &'static str) -> Arc<Self> {
        let now = Instant::now();
        Arc::new(Arrival { product, seen: Mutex::new(Seen { since: [(now, 0)].into(), last: now, read: 0, waits: None }), told: Notify::new(), asked: Mutex::new(None) })
    }

    fn read(&self, all: usize) {
        let (mut seen, now) = (self.seen.lock(), Instant::now());
        (seen.read, seen.last) = (all, now);
        if seen.since.back().is_none_or(|(at, _)| now - *at >= Duration::from_secs(1)) {
            seen.since.push_back((now, all));
        }
        while seen.since.get(1).is_some_and(|(at, _)| now - *at >= SLOW_FOR) {
            seen.since.pop_front();
        }
    }

    fn waits(&self, waits: bool) {
        let (mut seen, now) = (self.seen.lock(), Instant::now());
        if waits {
            seen.waits = Some(now);
        } else if let Some(at) = seen.waits.take() {
            // As if that time hadn't been: neither slow for it, nor looked at anew.
            seen.last += now - at;
            seen.since.iter_mut().for_each(|(then, _)| *then += now - at);
        }
    }

    /// How much a second, if it's so slow that it has to give way.
    fn slow(&self) -> Option<usize> {
        let (seen, now) = (self.seen.lock(), Instant::now());
        let (at, was) = *seen.since.front()?;
        if seen.waits.is_some() {
            return None;
        }
        if now - seen.last >= SILENT_FOR {
            return Some(0);
        }
        let rate = seen.read.saturating_sub(was) / (now - at).as_secs().max(1) as usize;
        let enough = if seen.read <= SPARED { TRICKLES } else { SLOWEST };
        (now - at >= SLOW_FOR && rate < enough).then_some(rate)
    }
}

/// Why there is no room.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NoRoom {
    /// There never is, for one request of this product: whoever sent it has to send less at a time.
    #[error("the request is too large")]
    TooLarge,
    /// There isn't now.
    #[error(transparent)]
    Full(#[from] Full),
}

/// A node's room.
pub struct Room {
    size: usize,
    arriving: Arc<Budget>,
    /// As much of that lane as one body needs, for one at a time that can't go on otherwise: or all would stand half arrived.
    last: Arc<Budget>,
    one: Arc<Semaphore>,
    small: Arc<Budget>,
    rest: Arc<Budget>,
    /// Another process of this node has the other half.
    half: AtomicBool,
    /// ...and keeps it: this one is on its way out.
    over: AtomicBool,
    products: Mutex<Vec<Weak<Product>>>,
    /// The bodies that are arriving and aren't small.
    arrivals: Mutex<Vec<Weak<Arrival>>>,
    /// When somebody who waits last looked for slow ones among them.
    looked: Mutex<Option<Instant>>,
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Room").field("size", &self.size).field("held", &self.held()).finish()
    }
}

impl Room {
    /// The room on a machine (or in a container) with so much memory.
    pub fn of_memory(memory: usize) -> Arc<Room> {
        Room::new(memory / PART)
    }

    pub fn new(size: usize) -> Arc<Room> {
        // The largest request fits wherever it's alone, and where there are two rooms for a while.
        let size = size.max(LARGEST * 2);
        let (arriving, small) = (size / 4, size / 16);
        let rest = size - arriving - small;
        let lane = |node: usize, owner: usize| Budget::new(Share { node, owner, database: owner });
        Arc::new(Room { size, arriving: lane(arriving - BODY, arriving - BODY), last: lane(BODY, BODY), one: Arc::new(Semaphore::new(1)), small: lane(small, small / 8), rest: lane(rest, rest), half: AtomicBool::new(false), over: AtomicBool::new(false), products: Default::default(), arrivals: Default::default(), looked: Default::default() })
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// How much of it is taken now.
    pub fn held(&self) -> usize {
        self.arriving.held() + self.last.held() + self.small.held() + self.rest.held()
    }

    /// While two processes of a node overlap, each has half: what is taken stays, and nothing but small requests goes past the
    /// half (about: two who ask at one moment don't see each other). The new one begins with it and has all of it once it's alone.
    pub fn halve(&self, half: bool) {
        self.half.store(half, Relaxed);
    }

    /// The old one hands over: it has half from now on, whatever [`Room::halve`] says later.
    pub fn hands_over(&self) {
        self.over.store(true, Relaxed);
    }

    /// What product `name` takes from it. One of its accounts may work on `account` at a time, and have `body` arriving: its largest
    /// request, and its largest body.
    pub fn product(self: &Arc<Self>, name: &'static str, account: usize, body: usize) -> Arc<Product> {
        let (account, body) = (account.min(LARGEST), body.min(BODY));
        // (Of a budget half is open to those who hold much, and all of it to those who hold little. What arrives has no bound for
        // the product here: it may not begin, but goes on.)
        let part = |node: usize, most: usize| Budget::new(Share { node, owner: most, database: most });
        let (own, coming) = (part(self.size, account), part(usize::MAX / 4, body));
        let product = Arc::new(Product { room: self.clone(), name, own, large: part(usize::MAX / 4, usize::MAX / 4), coming, begun: part(usize::MAX / 4, usize::MAX / 4), past: Default::default(), waited: AtomicU64::new(0), refused: AtomicU64::new(0), too_large: AtomicU64::new(0) });
        self.products.lock().push(Arc::downgrade(&product));
        product
    }

    /// Who takes from it.
    pub fn products(&self) -> Vec<Arc<Product>> {
        self.products.lock().iter().filter_map(Weak::upgrade).collect()
    }

    /// Whether `n` more is within the half, while there is only half. Who asks has `mine`, which goes back when they get it.
    fn open(&self, n: usize, mine: usize) -> bool {
        let held = || self.held().saturating_sub(mine);
        !(self.half.load(Relaxed) || self.over.load(Relaxed)) || held() == 0 || held() + n <= self.size / 2
    }

    /// The last third of the arriving lane is for those who have begun, and one product begins none past its half.
    fn begins(&self, n: usize, product: usize) -> bool {
        let lane = self.arriving.share().node;
        self.open(n, 0) && self.arriving.held() <= lane / 3 * 2 && product <= lane / 2
    }

    /// Somebody waits for room to arrive in: the slowest of those who are too slow is told to give up its place. One at a time.
    /// (Who sends fast enough stays, however much of the lane their account has. If requests are refused for that, here is the place
    /// for a second rule: once somebody has waited for half a minute, the largest body of the account that has most goes.)
    fn make_way(&self) {
        let now = Instant::now();
        // (One look is for all who wait.)
        {
            let mut looked = self.looked.lock();
            if looked.is_some_and(|at| now - at < LOOK) {
                return;
            }
            *looked = Some(now);
        }
        let mut arrivals = self.arrivals.lock();
        arrivals.retain(|a| a.strong_count() > 0);
        let all: Vec<_> = arrivals.iter().filter_map(Weak::upgrade).collect();
        let asked = |a: &Arrival| *a.asked.lock();
        if all.iter().any(|a| asked(a).is_some_and(|at| now - at < LISTENS)) {
            return;
        }
        if let Some((_, slowest)) = all.iter().filter(|a| asked(a).is_none()).filter_map(|a| Some((a.slow()?, a))).min_by_key(|(rate, _)| *rate) {
            // (The last who was told is here still. Its reader doesn't ask [`Place::told`], which is a mistake of ours.)
            if let Some(deaf) = all.iter().filter(|a| asked(a).is_some()).max_by_key(|a| asked(a)) {
                tracing::warn!(product = deaf.product, "a slow body that was told to give way is still arriving: its reader doesn't listen");
            }
            *slowest.asked.lock() = Some(now);
            slowest.told.notify_one();
        }
    }

    async fn until(&self, until: Instant, ask: impl Fn(&Room) -> bool) -> Result<(), Full> {
        while !ask(self) {
            if Instant::now() >= until {
                return Err(Full::Node);
            }
            tokio::time::sleep_until(until.min(Instant::now() + LOOK)).await;
        }
        Ok(())
    }
}

/// A product's part of a [`Room`].
pub struct Product {
    room: Arc<Room>,
    pub name: &'static str,
    /// What it works on.
    own: Arc<Budget>,
    /// What of that is in the large lane.
    large: Arc<Budget>,
    /// What is arriving for it. (Apart from that, or what it works on would keep the next from arriving.)
    coming: Arc<Budget>,
    /// What of that has begun and is in the arriving lane. (Not who waits to begin: two of them would keep each other out.)
    begun: Arc<Budget>,
    /// The accounts of which one body goes on past what the account may have: or two of its own would wait for each other.
    past: Mutex<HashSet<Arc<str>>>,
    waited: AtomicU64,
    refused: AtomicU64,
    too_large: AtomicU64,
}

/// How often a product's requests found no room since the node began.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Crowded {
    /// They got it after a while.
    pub waited: u64,
    /// They didn't.
    pub refused: u64,
    /// They were larger than one may be.
    pub too_large: u64,
}

/// What a request takes, until this is dropped.
pub struct Place {
    room: Arc<Room>,
    who: Who,
    /// Of the product's.
    own: Hold,
    /// Of the node's. (Given back before `last` and `past`, as the fields go in their order.)
    node: Hold,
    /// What of that is in the large lane, for the product.
    large: Option<Hold>,
    /// It's arriving, and is no longer among the small ones: so much of it, for the product.
    begun: Option<Hold>,
    arrival: Option<Arc<Arrival>>,
    /// It's the one that has [`Room::last`].
    last: Option<OwnedSemaphorePermit>,
    /// It's the one of its account that goes on past the account's part.
    past: Option<Past>,
}

/// Until it's dropped, an account has its one ([`Product::past`]).
struct Past(Arc<Product>, Arc<str>);

impl Drop for Past {
    fn drop(&mut self) {
        self.0.past.lock().remove(&self.1);
    }
}

/// `n` of a budget. Only what is larger than [`MIDDLE`] stands in line from the start.
async fn get(of: &Arc<Budget>, who: &Who, n: usize, until: Instant) -> Result<Hold, Full> {
    if n <= MIDDLE && let Ok(hold) = of.take(who, n) {
        return Ok(hold);
    }
    of.wait(who, n, until).await
}

impl Product {
    /// `n` for a request of `who`'s, whose body is all here, as soon as there is so much, but no later than `until`.
    pub async fn wait(self: &Arc<Self>, who: &Who, n: usize, until: Instant) -> Result<Place, NoRoom> {
        self.wait_beside(who, n, 0, until).await
    }

    /// The same for one who has `mine` until then.
    async fn wait_beside(self: &Arc<Self>, who: &Who, n: usize, mine: usize, until: Instant) -> Result<Place, NoRoom> {
        if n > self.own.share().database {
            return Err(self.too_large());
        }
        let began = Instant::now();
        // The product's part first and then the node's, always: nobody has the second and waits for the first.
        let got = async {
            let own = get(&self.own, who, n, until).await?;
            // (Whoever has much that is small at a time takes of the rest as well.)
            let small = if n <= SMALL { self.room.small.take(who, n).ok() } else { None };
            let mut place = self.place(who, own, self.room.rest.nothing(who));
            match small {
                Some(hold) => place.node = hold,
                None => {
                    // (One of its accounts always has its largest request.)
                    let most = (self.room.rest.share().node / 3 * 2).max(self.own.share().database);
                    self.room.until(until, |r| r.open(n, mine) && self.large.held() + n <= most).await?;
                    let mut large = self.large.nothing(who);
                    large.must_grow(n);
                    place.large = Some(large);
                    place.node = get(&self.room.rest, who, n, until).await?;
                }
            }
            Ok(place)
        };
        self.counted(began, got.await)
    }

    /// Room for the first `n` bytes of a body that is arriving. The rest of it is [`Product::more`].
    pub async fn arriving(self: &Arc<Self>, who: &Who, n: usize, until: Instant) -> Result<Place, NoRoom> {
        let mut place = self.place(who, self.coming.nothing(who), self.room.small.nothing(who));
        self.more(&mut place, n, until).await?;
        Ok(place)
    }

    /// `n` more for a body that is arriving. While it waits its sender is only held back, so `until` may be [`arrives_by`].
    pub async fn more(self: &Arc<Self>, place: &mut Place, n: usize, until: Instant) -> Result<(), NoRoom> {
        let all = place.own.size() + n;
        if all > self.coming.share().database {
            return Err(self.too_large());
        }
        let began = Instant::now();
        let got = async {
            if place.begun.is_some() {
                return self.goes_on(place, n, until).await;
            }
            let own = place.own.wait_more(n, until).await?;
            if all <= SMALL && let Ok(more) = self.room.small.take(&place.who, n) {
                place.node.join(more);
            } else {
                // It isn't small any more: all of it goes to the others that arrive.
                place.node = loop {
                    if self.room.begins(all, self.begun.held()) && let Ok(hold) = self.room.arriving.take(&place.who, all) {
                        break hold;
                    }
                    if Instant::now() >= until {
                        return Err(Full::Node);
                    }
                    self.room.make_way();
                    tokio::time::sleep_until(until.min(Instant::now() + LOOK)).await;
                };
                let mut begun = self.begun.nothing(&place.who);
                begun.must_grow(all);
                place.begun = Some(begun);
                let arrival = Arrival::new(self.name);
                self.room.arrivals.lock().push(Arc::downgrade(&arrival));
                place.arrival = Some(arrival);
            }
            place.own.join(own);
            Ok(())
        };
        let got = got.await;
        self.counted(began, got)
    }

    /// `n` more for a body that has begun: of its account's part and of the arriving lane, or past the one and of what is kept for
    /// the other's last.
    async fn goes_on(self: &Arc<Self>, place: &mut Place, n: usize, until: Instant) -> Result<(), Full> {
        let mut own = None;
        // (Its sender isn't slow while it waits here.)
        let mut waits = None;
        loop {
            // The account's part first. One of its bodies doesn't need it.
            if own.is_none() {
                own = place.past.is_none().then(|| self.coming.take(&place.who, n).ok()).flatten();
            }
            if own.is_none() && (place.past.is_some() || self.past.lock().insert(place.who.owner.clone())) {
                place.past.get_or_insert_with(|| Past(self.clone(), place.who.owner.clone()));
                let mut more = self.coming.nothing(&place.who);
                more.must_grow(n);
                own = Some(more);
            }
            let mut full = Full::Owner;
            if own.is_some() {
                let of = if place.last.is_some() { &self.room.last } else { &self.room.arriving };
                match of.take(&place.who, n) {
                    Ok(more) => {
                        place.node.join(more);
                        place.own.join(own.take().expect("it has it"));
                        place.begun.iter_mut().for_each(|b| b.must_grow(n));
                        return Ok(());
                    }
                    Err(e) => full = e,
                }
                if place.last.is_none() && let Ok(one) = self.room.one.clone().try_acquire_owned() {
                    place.last = Some(one);
                    continue;
                }
            }
            if Instant::now() >= until {
                return Err(full);
            }
            waits = waits.or_else(|| place.arrival.clone().map(Waits::new));
            self.room.make_way();
            tokio::time::sleep_until(until.min(Instant::now() + LOOK)).await;
        }
    }

    fn place(&self, who: &Who, own: Hold, node: Hold) -> Place {
        Place { room: self.room.clone(), who: who.clone(), own, node, large: None, begun: None, arrival: None, last: None, past: None }
    }

    /// Counted, too.
    pub(crate) fn too_large(&self) -> NoRoom {
        self.too_large.fetch_add(1, Relaxed);
        NoRoom::TooLarge
    }

    fn counted<T>(&self, began: Instant, got: Result<T, Full>) -> Result<T, NoRoom> {
        match &got {
            Err(_) => _ = self.refused.fetch_add(1, Relaxed),
            Ok(_) if began.elapsed().as_millis() > 0 => _ = self.waited.fetch_add(1, Relaxed),
            Ok(_) => {}
        }
        got.map_err(NoRoom::Full)
    }

    pub fn crowded(&self) -> Crowded {
        Crowded { waited: self.waited.load(Relaxed), refused: self.refused.load(Relaxed), too_large: self.too_large.load(Relaxed) }
    }

    /// How much this product has taken now.
    pub fn held(&self) -> usize {
        self.own.held() + self.coming.held()
    }
}

impl Place {
    /// The body is all here: room for `n` that working on it takes. What it had while it arrived goes back once it has that.
    pub async fn arrived(self, product: &Arc<Product>, n: usize, until: Instant) -> Result<Place, NoRoom> {
        // (Nothing more comes, and nobody asks whether it's told.)
        let _waits = self.arrival.clone().map(Waits::new);
        product.wait_beside(&self.who, n, self.node.size(), until).await
    }

    /// So much of the body is here. (Whoever reads it says so each time some of it comes.)
    pub fn read(&self, all: usize) {
        self.arrival.iter().for_each(|a| a.read(all));
    }

    /// Resolves when this body is to give up its place, because it is slow and others wait for it: to be answered with a 503 and
    /// `Retry-After`, that a faster line or smaller requests help. Ask it beside the body's next piece.
    pub async fn told(&self) {
        match &self.arrival {
            Some(arrival) => arrival.told.notified().await,
            None => std::future::pending().await,
        }
    }

    /// What a request made for this one takes beside it (a call of a tool, a product behind the gate). It never waits: it would
    /// wait for what this one has. The next who asks finds less.
    pub fn within(&mut self, n: usize) {
        self.own.must_grow(n);
        // (Something large in a small one is no small one's matter.)
        if self.node.size() + n <= SMALL {
            return self.node.must_grow(n);
        }
        let mut more = self.room.rest.nothing(&self.who);
        more.must_grow(n);
        self.node.join(more);
    }

    pub fn size(&self) -> usize {
        self.own.size()
    }

    /// Give back all but `n`: what is no longer needed, before waiting for somebody else.
    pub fn shrink_to(&mut self, n: usize) {
        self.own.shrink_to(n);
        self.node.shrink_to(n);
        self.large.iter_mut().for_each(|l| l.shrink_to(n));
        self.begun.iter_mut().for_each(|b| b.shrink_to(n));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const GB: usize = 1 << 30;
    const MB: usize = 1 << 20;

    fn who(n: usize) -> Who {
        Who::new(&format!("usr_{n}"), &format!("usr_{n}"))
    }

    fn now() -> Instant {
        Instant::now()
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    /// The largest request of a product is taken by the smallest node, and how many at once on a small and a large one.
    #[tokio::test(start_paused = true)]
    async fn the_largest_request_fits_every_node() {
        for (memory, at_least) in [(GB, 1), (3800 * MB, 1), (15_700 * MB, 7)] {
            let room = Room::of_memory(memory);
            let redis = room.product("redis", LARGEST, BODY);
            let mut kept = Vec::new();
            while let Ok(p) = redis.wait(&who(kept.len()), LARGEST, now()).await {
                kept.push(p);
            }
            println!("{} MB: a room of {} MB takes {} of the largest at once", memory / MB, room.size() / MB, kept.len());
            assert!(kept.len() >= at_least, "{} MB: {}", memory / MB, kept.len());
            // Another product's largest fits beside them, where the machine isn't tiny.
            let other = room.product("definitions", LARGEST, BODY).wait(&who(97), LARGEST, now()).await;
            assert!(other.is_ok() || memory == GB, "{} MB", memory / MB);
            drop(other);
            // Small ones have room all the same, and nobody's arriving body is in the way.
            assert!(room.product("queues", LARGEST, BODY).wait(&who(99), SMALL, now()).await.is_ok());
            assert!(redis.arriving(&who(98), 64 * MB, now()).await.is_ok());
            drop(kept);
            assert_eq!((room.held(), redis.held()), (0, 0));
        }
    }

    /// What was taken before there was one room for all still is, by a node that is quiet: the most that each product takes for one
    /// request.
    #[tokio::test(start_paused = true)]
    async fn what_each_product_takes_for_one_request_fits() {
        for (product, most) in [
            ("a Redis pipeline of 64 MiB, and its commands beside it", 192 * MB + 64),
            ("the most of a Redis request", 256 * MB),
            ("messages published to a queue", 192 * MB),
            ("a broker's definitions", 256 * MB),
            ("a commit of 64 MiB over roll code's API, decoded to 128", 192 * MB),
            ("a request to a NoSQL database", 128 * MB),
            ("what the gate reads of a body, and what a person is asked about", 64 * MB),
        ] {
            for memory in [GB, 3800 * MB] {
                let room = Room::of_memory(memory);
                assert!(room.product(product, most, BODY).wait(&who(1), most, now()).await.is_ok(), "{product} with {} MB", memory / MB);
            }
        }
        // Two pipelines of that size, of two accounts, on a small node.
        let redis = Room::of_memory(3800 * MB).product("redis", LARGEST, BODY);
        let (one, two) = (redis.wait(&who(1), 192 * MB + 64, now()).await, redis.wait(&who(2), 192 * MB + 64, now()).await);
        assert!(one.is_ok() && two.is_ok());
    }

    /// Bodies that take their time to arrive fill their own lane and no other; one account has one of the largest there; and small
    /// ones go past them.
    #[tokio::test(start_paused = true)]
    async fn slow_bodies_keep_nobody_out() {
        let room = Room::of_memory(3800 * MB);
        let (redis, queues) = (room.product("redis", LARGEST, BODY), room.product("queues", LARGEST, BODY));
        let mut slow = Vec::new();
        while let Ok(p) = redis.arriving(&who(1), 16 * MB, now()).await {
            slow.push(p);
        }
        assert_eq!(slow.len(), 4, "one account");
        for n in [1, 4, 8, 16, 64] {
            assert!(queues.arriving(&who(2), n * MB, now()).await.is_ok(), "{n} MB of another product's");
        }
        // Many accounts: the last third is for those who have begun, and small bodies go on all the same.
        for n in 10..1000 {
            match redis.arriving(&who(n), 16 * MB, now()).await {
                Ok(p) => slow.push(p),
                Err(_) => break,
            }
        }
        assert!(slow.len() < 1000);
        assert!(redis.more(slow.last_mut().unwrap(), 16 * MB, now()).await.is_ok(), "it has begun");
        assert!(queues.arriving(&who(5000), 300 << 10, now()).await.is_ok(), "a small one");
        assert!(queues.wait(&who(5000), LARGEST, now()).await.is_ok(), "one that's here");
        assert!(redis.crowded().refused > 0 && queues.crowded() == Crowded::default());
    }

    /// Bodies that began together all arrive, and one that's too large for the product is refused at once, by that name.
    #[tokio::test(start_paused = true)]
    async fn bodies_that_grow_together_all_arrive() {
        let redis = Room::of_memory(3800 * MB).product("redis", LARGEST, BODY);
        for many in [2, 3, 4, 6, 12] {
            let all: Vec<_> = (0..many).map(|n| {
                let redis = redis.clone();
                tokio::spawn(async move {
                    let mut place = redis.arriving(&who(n), 4096, arrives_by(now(), 0)).await.unwrap();
                    while place.size() < BODY {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        let more = place.size();
                        redis.more(&mut place, more, arrives_by(now(), 0)).await.unwrap_or_else(|e| panic!("{n} of {many} at {more}: {e}"));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    place.arrived(&redis, 192 * MB, arrives_by(now(), 0)).await.unwrap();
                })
            }).collect();
            for one in all {
                one.await.unwrap();
            }
            assert_eq!(redis.held(), 0);
        }
        // Those of one account too: they arrive one after the other, and none waits for the other for good.
        for (many, size) in [(2, 40 * MB), (3, 40 * MB), (5, BODY), (3, 20 * MB)] {
            let began = now();
            let all: Vec<_> = (0..many).map(|_| {
                let redis = redis.clone();
                tokio::spawn(async move {
                    let mut place = redis.arriving(&who(1), 4096, arrives_by(now(), 0)).await.unwrap();
                    while place.size() < size {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        let more = place.size().min(BODY - place.size());
                        redis.more(&mut place, more, arrives_by(now(), 0)).await.unwrap();
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                })
            }).collect();
            for one in all {
                one.await.unwrap();
            }
            assert!(began.elapsed() < Duration::from_secs(5), "{many} of {} MB: {:?}", size / MB, began.elapsed());
            assert_eq!((redis.held(), redis.past.lock().len()), (0, 0));
        }
        let began = now();
        assert_eq!(redis.arriving(&who(1), BODY + 1, soon()).await.err(), Some(NoRoom::TooLarge));
        assert_eq!(redis.wait(&who(1), LARGEST + 1, soon()).await.err(), Some(NoRoom::TooLarge));
        assert_eq!((began.elapsed(), redis.crowded().too_large), (Duration::ZERO, 2));
        assert_eq!(arrives_by(began, 0) - began, Duration::from_secs(60));
        assert_eq!(arrives_by(began, BODY) - began, Duration::from_secs(60 + 2048));
    }

    /// A body of `size` that sends `rate` a second: how long it took, or when it was told to give way.
    async fn sends(p: Arc<Product>, n: usize, size: usize, rate: usize) -> Result<Duration, Duration> {
        let (began, mut read) = (now(), 0);
        let mut place = p.arriving(&who(n), 8 * MB, arrives_by(began, 0)).await.unwrap();
        while read < size {
            tokio::select! {
                () = place.told() => return Err(began.elapsed()),
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
            read = (read + rate).min(size);
            place.read(read);
            if read > place.size() {
                let more = place.size().min(size - place.size());
                p.more(&mut place, more, arrives_by(began, read)).await.unwrap();
            }
        }
        Ok(began.elapsed())
    }

    /// With room for everybody a slow body gets through. While somebody waits for its room, it gives way after two minutes, one that
    /// sends nothing after twenty seconds, and who waited is served. One that's fast enough stays.
    #[tokio::test(start_paused = true)]
    async fn a_slow_body_gives_way_only_to_who_waits() {
        const KB: usize = 1 << 10;
        let redis = Room::new(0).product("redis", LARGEST, BODY);
        let alone = sends(redis.clone(), 1, 32 * MB, 64 * KB).await;
        assert_eq!(alone, Ok(Duration::from_secs(512)), "nobody waits");

        for (rate, gives_way) in [(100 * KB, Some(120)), (300 * KB, None)] {
            let slow = tokio::spawn(sends(redis.clone(), 1, BODY, rate));
            let other = tokio::spawn(sends(redis.clone(), 2, BODY, 2 * rate));
            tokio::time::sleep(Duration::from_secs(60)).await;
            let began = now();
            let waited = redis.arriving(&who(3), 48 * MB, now() + Duration::from_secs(400)).await;
            let after = began.elapsed().as_secs();
            match gives_way {
                Some(at) => {
                    let told = slow.await.unwrap().expect_err("it gave way").as_secs();
                    assert!((at..at + 3).contains(&told), "{told}");
                    assert!(waited.is_ok() && after < 80, "{after}");
                    drop(waited);
                    let _ = other.await.unwrap();
                }
                None => {
                    drop(waited);
                    assert!(slow.await.unwrap().is_ok() && other.await.unwrap().is_ok(), "fast enough");
                }
            }
        }

        // Two bodies of one account, both fast, and a third account that waits: the one that is held back by the other isn't slow.
        let two = [1, 1].map(|n| tokio::spawn(sends(redis.clone(), n, 40 * MB, 300 * KB)));
        tokio::time::sleep(Duration::from_secs(30)).await;
        let third = redis.arriving(&who(3), 48 * MB, now() + Duration::from_secs(600)).await;
        assert!(third.is_ok());
        drop(third);
        for one in two {
            assert!(one.await.unwrap().is_ok(), "nobody was slow");
        }

        // Of four slow ones the slowest doesn't listen: the others are told all the same, and who waits is served, whether there is
        // no room for them to begin (36 MB each) or some, but not enough (28).
        for each in [36 * MB, 28 * MB] {
            let node = Room::of_memory(3800 * MB);
            let (tasks, more, other) = (node.product("tasks", LARGEST, BODY), node.product("definitions", LARGEST, BODY), node.product("queues", 192 * MB, BODY));
            let mut slow = Vec::new();
            for n in 0..4 {
                // (Of two products: one begins no more once it has half of the lane.)
                let place = if n % 2 == 0 { &tasks } else { &more }.arriving(&who(10 + n), each, soon()).await.unwrap();
                slow.push(tokio::spawn(async move {
                    let mut read = 5 * MB;
                    loop {
                        tokio::select! {
                            () = place.told(), if n > 0 => return,
                            () = tokio::time::sleep(Duration::from_secs(1)) => {}
                        }
                        read += (n + 1) * 10 * KB;
                        place.read(read);
                    }
                }));
            }
            let began = now();
            let served = [60, 61].map(|n| {
                let other = other.clone();
                tokio::spawn(async move { (other.arriving(&who(n), 60 * MB, arrives_by(began, 8 * MB)).await.unwrap(), began.elapsed().as_secs()) })
            });
            let mut kept = Vec::new();
            for one in served {
                kept.push(one.await.unwrap());
            }
            let last = kept.iter().map(|(_, after)| *after).max().unwrap();
            assert!((100..140).contains(&last), "{last}");
            assert!(!slow[0].is_finished());
            slow[0].abort();
        }

        // It stops in the middle.
        let silent = redis.arriving(&who(1), 48 * MB, now()).await.unwrap();
        silent.read(10 * MB);
        let next = tokio::spawn({
            let redis = redis.clone();
            async move { redis.arriving(&who(2), 48 * MB, soon() + Duration::from_secs(60)).await.is_ok() }
        });
        let began = now();
        silent.told().await;
        assert!((20..23).contains(&began.elapsed().as_secs()));
        drop(silent);
        assert!(next.await.unwrap());
        // One of up to 4 MiB may be slow.
        let short = tokio::spawn(sends(redis.clone(), 1, 4 * MB, 30 * KB));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(redis.arriving(&who(2), BODY, now() + Duration::from_secs(400)).await.is_ok());
        assert_eq!(short.await.unwrap(), Ok(Duration::from_secs(137)));
    }

    /// Short bodies that fill what's open to those who begin, and then send nothing or next to nothing, give way like long ones,
    /// quickly one after the other.
    #[tokio::test(start_paused = true)]
    async fn many_short_bodies_that_stop_give_way() {
        // (Two minutes, and up to two of its pieces more, that it's measured by.)
        for (every, gives_way) in [(1000, 20..22), (19, 120..160)] {
            let room = Room::of_memory(3800 * MB);
            let (tasks, more, queues) = (room.product("tasks", LARGEST, BODY), room.product("definitions", LARGEST, BODY), room.product("queues", 192 * MB, BODY));
            let mut stopped = Vec::new();
            for n in 0..48 {
                let Ok(place) = if n % 2 == 0 { &tasks } else { &more }.arriving(&who(n % 3), 4 * MB, now()).await else { continue };
                stopped.push(tokio::spawn(async move {
                    let mut read = 4 * MB - 100;
                    loop {
                        place.read(read);
                        tokio::select! {
                            () = place.told() => return,
                            () = tokio::time::sleep(Duration::from_secs(every)) => read += 1,
                        }
                    }
                }));
            }
            assert!(stopped.len() > 25 && queues.arriving(&who(4), 8 * MB, now()).await.is_err(), "{}", stopped.len());
            let began = now();
            let served = queues.arriving(&who(4), 8 * MB, now() + Duration::from_secs(300)).await;
            assert!(served.is_ok() && gives_way.contains(&began.elapsed().as_secs()), "{:?}", began.elapsed());
            // Who wants as much as all of them have waits for all of them: about a second.
            drop(served);
            let began = now();
            let large = [5, 6].map(|n| tokio::spawn({
                let queues = queues.clone();
                async move { queues.arriving(&who(n), BODY, now() + Duration::from_secs(300)).await }
            }));
            let mut kept = Vec::new();
            for one in large {
                kept.push(one.await.unwrap().unwrap());
            }
            assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
            stopped.iter().for_each(|s| s.abort());
        }
    }

    /// A large request that waits holds up nobody for whom there is room.
    #[tokio::test(start_paused = true)]
    async fn who_waits_for_much_holds_up_no_other() {
        let room = Room::of_memory(3800 * MB);
        let (redis, queues) = (room.product("redis", LARGEST, BODY), room.product("queues", 192 * MB, BODY));
        let kept = (redis.wait(&who(1), LARGEST, now()).await.unwrap(), room.product("definitions", LARGEST, BODY).wait(&who(2), 200 * MB, now()).await.unwrap());
        let waits = tokio::spawn({
            let definitions = room.product("others", LARGEST, BODY);
            async move { definitions.wait(&who(3), LARGEST, soon()).await.is_ok() }
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        for n in [1, 2, 4, 10, 16] {
            let began = now();
            assert!(queues.wait(&who(100 + n), n * MB, soon()).await.is_ok(), "{n} MB");
            assert_eq!(began.elapsed(), Duration::ZERO, "{n} MB");
        }
        drop(kept);
        assert!(waits.await.unwrap());
    }

    /// Two processes of a node have half of it each: what the old one has stays, small requests go on, and the new one has all of it
    /// once it's alone.
    #[tokio::test(start_paused = true)]
    async fn two_processes_have_half_each() {
        let room = Room::of_memory(3800 * MB);
        let redis = room.product("redis", LARGEST, BODY);
        let kept = (redis.wait(&who(1), 192 * MB, now()).await.unwrap(), redis.wait(&who(2), 192 * MB, now()).await.unwrap());
        room.halve(true);
        assert_eq!(room.held(), 384 * MB, "it keeps what it has");
        assert!(redis.wait(&who(3), 100 * MB, now()).await.is_err());
        assert!(redis.wait(&who(3), 100 << 10, now()).await.is_ok(), "a small one");
        let next = tokio::spawn({
            let redis = redis.clone();
            async move { redis.wait(&who(3), 192 * MB, soon()).await.is_ok() }
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        drop(kept.0);
        assert!(next.await.unwrap(), "there's room in the half again");
        room.halve(false);
        assert!(redis.wait(&who(4), 192 * MB, now()).await.is_ok());
        // And the largest fits in the half of the smallest room.
        let tiny = Room::new(0);
        tiny.halve(true);
        let redis = tiny.product("redis", LARGEST, BODY);
        assert!(redis.wait(&who(1), LARGEST, now()).await.is_ok());
        // Also for a body that has just arrived, and has its place there until then.
        let body = redis.arriving(&who(1), BODY, now()).await.unwrap();
        assert!(body.arrived(&redis, LARGEST, now()).await.is_ok());
        // Who has handed over never has all of it again.
        tiny.hands_over();
        tiny.halve(false);
        let _kept = redis.wait(&who(1), 200 * MB, now()).await.unwrap();
        assert!(redis.wait(&who(2), 100 * MB, now()).await.is_err());
    }

    /// One product has half of it at most, so the others go on; one account that takes all it can has no other's part.
    #[tokio::test(start_paused = true)]
    async fn no_product_and_no_account_takes_everything() {
        let room = Room::of_memory(15_700 * MB);
        let (redis, queues) = (room.product("redis", LARGEST, BODY), room.product("queues", 192 * MB, BODY));
        let mut kept = Vec::new();
        for n in 0..1000 {
            match redis.wait(&who(n), 64 * MB, now()).await {
                Ok(p) => kept.push(p),
                Err(_) => break,
            }
        }
        assert!(redis.held() <= room.size() / 2);
        // Nor do many accounts with requests of a middling size.
        let small_node = Room::of_memory(3800 * MB);
        let (tasks, definitions) = (small_node.product("tasks", 192 * MB, BODY), small_node.product("definitions", 192 * MB, BODY));
        let mut many = Vec::new();
        while let Ok(p) = tasks.wait(&who(many.len()), 10 * MB, now()).await {
            many.push(p);
        }
        assert!(many.len() > 20 && definitions.wait(&who(5000), 192 * MB, now()).await.is_ok(), "{}", many.len());
        assert!(queues.wait(&who(2000), 192 * MB, now()).await.is_ok());
        assert!(queues.wait(&who(2001), 193 * MB, now()).await.is_err());
        let small: Vec<_> = futures_of(&queues, 100).await;
        assert!(small.iter().all(|p| p.is_some()), "one account's small requests go on in the large lane");
    }

    async fn futures_of(p: &Arc<Product>, n: usize) -> Vec<Option<Place>> {
        let mut all = Vec::new();
        for _ in 0..n {
            all.push(p.wait(&who(3000), MB, now()).await.ok());
        }
        all
    }

    /// A request inside another never waits for what the outer one has; who comes next does.
    #[tokio::test(start_paused = true)]
    async fn a_request_inside_a_request_never_waits() {
        let room = Room::of_memory(3800 * MB);
        let gate = room.product("gate", 64 * MB, BODY);
        let mut outer = gate.wait(&who(1), 60 * MB, now()).await.unwrap();
        outer.within(60 * MB);
        assert_eq!((outer.size(), room.held()), (120 * MB, 120 * MB));
        assert!(gate.wait(&who(1), 8 * MB, soon()).await.is_err());
        // It gives back what it no longer needs before it waits for somebody.
        outer.shrink_to(MB);
        assert!(gate.wait(&who(1), 8 * MB, soon()).await.is_ok());
        assert_eq!(gate.crowded(), Crowded { waited: 0, refused: 1, too_large: 0 });
        let mut coming = gate.arriving(&who(8), 40 * MB, now()).await.unwrap();
        coming.shrink_to(MB);
        assert_eq!((gate.begun.held(), room.arriving.held()), (MB, MB));
        drop(coming);
        // Something large within a small one leaves the small ones their lane.
        let mut small = gate.wait(&who(7), SMALL / 2, now()).await.unwrap();
        small.within(60 * MB);
        assert!(room.small.held() <= 2 * SMALL && small.size() == 60 * MB + SMALL / 2);
        drop(small);
        // And who waits gets it once it's there.
        outer.within(60 * MB);
        let next = tokio::spawn({
            let gate = gate.clone();
            async move { gate.wait(&who(1), 30 * MB, soon()).await.is_ok() }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(outer);
        assert!(next.await.unwrap());
        assert_eq!(gate.crowded().waited, 1);
    }
}
