//! Nodes that crash, linger and take tenants from each other, branches, states, retention and
//! garbage collection, all at once on a storage that is slow and loses answers, against a plain list
//! of what each tenant was told is stored. Time is virtual, and a seed says all that happens
//! (`a_seed_is_the_same_twice`). Seeds: `TENANT_LOG_SEEDS=<first>..<end>`. One that fails leaves its whole
//! record in `TENANT_LOG_RECORDS` (a directory), whose first line says whether data was lost, and the
//! others go on.

mod common;

use common::*;
use rand::rngs::StdRng;
use rand::seq::IteratorRandom;
use rand::{Rng, SeedableRng};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;
use tokio::task::{LocalSet, spawn_local};
use tokio::time::{Instant, sleep, timeout};

const QUARANTINE: Duration = Duration::from_secs(120);

/// What is known of a tenant.
#[derive(Default, Clone)]
struct Truth {
    /// Frames somebody was told are stored, or found when they opened it: there for good.
    stored: BTreeMap<Lsn, String>,
    /// All that was ever appended under a number.
    tried: HashMap<Lsn, HashSet<String>>,
    keeps_history: bool,
    /// A branch can't go back beyond where it began.
    floor: Lsn,
    deleted: bool,
    parent: Option<String>,
    /// Commits somebody was told aren't stored.
    never: Vec<(Lsn, String)>,
}

impl Truth {
    fn store(&mut self, who: &str, lsn: Lsn, what: &str) {
        assert!(self.tried.get(&lsn).is_some_and(|t| t.contains(what)), "{LOST}: {who}: frame {lsn} is {what}, which nobody appended");
        let had = self.stored.entry(lsn).or_insert_with(|| what.into());
        assert_eq!(had, what, "{LOST}: {who}: frame {lsn} was stored as something else");
    }
}

/// An open tenant, as a product has it.
struct Db {
    id: String,
    tenant: Tenant,
    /// Every frame, from the first.
    content: RefCell<Vec<String>>,
    /// Objects of large commits whose frames aren't appended yet: every state names them.
    pending: RefCell<Vec<String>>,
    /// Held while a state is stored: what it names is what is so then.
    storing: tokio::sync::Mutex<()>,
    /// Those who wait for commits hear of them one after the other: tokio's `watch` wakes them in an order that no
    /// seed decides.
    hearing: tokio::sync::Mutex<()>,
}

impl Db {
    async fn durable(&self, lsn: Lsn) -> Result<()> {
        let _turn = self.hearing.lock().await;
        self.tenant.durable(lsn).await
    }
}

struct Node {
    name: String,
    log: Arc<Log>,
    bucket: Arc<Bucket>,
    open: RefCell<BTreeMap<String, Rc<Db>>>,
}

struct World {
    /// Storage answers 409 to a create that meets another, as S3 does.
    conflicts: bool,
    /// What a node has given up on may still arrive, as in life.
    late: bool,
    rng: RefCell<StdRng>,
    bucket: Arc<Bucket>,
    nodes: RefCell<Vec<Rc<Node>>>,
    truth: RefCell<BTreeMap<String, Truth>>,
    made: Cell<usize>,
    /// Branches asked for: one that seems to have failed may be there.
    asked: RefCell<Vec<String>>,
    /// Tenants that stay open and untouched for some quarantines, while others write and garbage
    /// is collected.
    held: RefCell<BTreeSet<String>>,
    counts: RefCell<BTreeMap<&'static str, usize>>,
    /// All is well again: storage answers, and nobody stands still or takes a tenant from another.
    calm: Cell<bool>,
    /// Who pays for what a tenant leaves, by what the passes said last.
    paid: RefCell<BTreeMap<String, u64>>,
}

thread_local! {
    /// How far the wall clock of whoever is asked next is from the true time (ms). Set at each step.
    static SKEW: Cell<i64> = const { Cell::new(0) };
    /// When the seed that this thread runs began, its random numbers, and all that happened.
    static BEGAN: Cell<Option<Instant>> = const { Cell::new(None) };
    static RANDOM: RefCell<Option<StdRng>> = const { RefCell::new(None) };
    static RECORD: RefCell<String> = const { RefCell::new(String::new()) };
    /// What was wrong. A seed goes on after what isn't about data, to see whether data is lost too.
    static WRONG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// What a message about lost data begins with, and one of an error that nothing explains.
const LOST: &str = "LOST DATA";
const MAYBE: &str = "MAYBE LOST DATA";

/// What a frame begins with that only names an object.
const LARGE: &str = "LARGE ";

fn true_ms() -> i64 {
    1_800_000_000_000 + BEGAN.get().map_or(0, |b| b.elapsed().as_millis() as i64)
}

/// No two nodes have the same time, and none has it exactly: up to two seconds off either way.
fn skewed_ms() -> i64 {
    true_ms() + SKEW.get()
}

fn random() -> u64 {
    RANDOM.with_borrow_mut(|r| r.as_mut().expect("a seed is running").r#gen())
}

fn record(what: impl std::fmt::Display) {
    RECORD.with_borrow_mut(|r| *r += &format!("{:>9} {what}\n", true_ms() - 1_800_000_000_000));
}

fn wrong(what: String) {
    record(format!("WRONG: {what}"));
    WRONG.with_borrow_mut(|w| w.push(what));
}

/// An error is the storage's, or a bug.
fn expected(what: &str, e: &Error) {
    record(format!("{what}: {e:?}"));
    if let Error::Storage(e) = e {
        let text = format!("{e:#} {e:?}");
        let fine = ["the network", "no answer about", "took too long", "over and over", "changes faster", "changes too fast", "being collected elsewhere", "is lost"];
        assert!(fine.iter().any(|f| text.contains(f)), "{MAYBE}: {what}: {text}");
    }
}

impl World {
    fn count(&self, what: &'static str) {
        record(what);
        *self.counts.borrow_mut().entry(what).or_default() += 1;
    }

    fn heard(&self, c: &Collected) {
        self.paid.borrow_mut().extend(c.kept.iter().map(|k| (k.of.clone(), k.by.iter().map(|b| b.1).sum())));
    }

    fn chance(&self, p: f64) -> bool {
        self.rng.borrow_mut().gen_bool(p)
    }

    fn below(&self, n: usize) -> usize {
        self.rng.borrow_mut().gen_range(0..n)
    }

    async fn start(&self, i: usize) -> Rc<Node> {
        let bucket = self.bucket.another();
        bucket.conflicts.store(self.conflicts, std::sync::atomic::Ordering::Relaxed);
        let cfg = LogConfig { min_gap: Duration::from_millis(20), quarantine: QUARANTINE, ..Default::default() };
        record(format!("n{i} starts"));
        Rc::new(Node { name: format!("n{i}"), log: Log::start(&format!("n{i}"), if self.late { bucket.late() } else { bucket.objects() }, cfg).await.unwrap(), bucket, open: Default::default() })
    }

    fn node(&self) -> Rc<Node> {
        self.nodes.borrow()[self.below(self.nodes.borrow().len())].clone()
    }

    fn some_db(&self) -> Option<Rc<Db>> {
        let node = self.node();
        let open = node.open.borrow();
        let mut ids: Vec<_> = open.keys().filter(|id| !self.held.borrow().contains(*id)).collect();
        ids.sort();
        ids.into_iter().choose(&mut *self.rng.borrow_mut()).map(|id| open[id].clone())
    }

    fn some_tenant(&self) -> Option<String> {
        self.truth.borrow().iter().filter(|(id, t)| !t.deleted && !self.held.borrow().contains(*id)).map(|(id, _)| id.clone()).choose(&mut *self.rng.borrow_mut())
    }

    async fn create(&self) {
        let id = format!("kv/t{}", self.made.replace(self.made.get() + 1));
        let keeps_history = self.chance(0.6);
        let retention = Duration::from_secs(if keeps_history { 1 << 30 } else { 0 });
        // Tried again without knowing what became of it, it may be there.
        while let Err(e) = self.node().log.create(&id, state(0, &[]), retention).await {
            expected("create", &e);
            if matches!(e, Error::Exists(_)) {
                break;
            }
        }
        self.truth.borrow_mut().insert(id, Truth { keeps_history, ..Default::default() });
    }

    async fn open(&self, node: Rc<Node>, id: String) -> Option<Rc<Db>> {
        // It takes over from a node that may still have it, in half of the cases.
        let claim = self.chance(0.5);
        let mut missing = 0;
        let (before, had, mut o) = loop {
            let before = self.truth.borrow()[&id].stored.clone();
            drop(node.open.borrow_mut().remove(&id));
            let had = if claim { self.whoever_has(&id) } else { Vec::new() };
            let began = Instant::now();
            let e = match node.log.open_claiming(&id, claim, |_| {}).await {
                Ok(o) => break (before, had, o),
                Err(e) => e,
            };
            assert!(!matches!(e, Error::NotFound(_)) || self.truth.borrow()[&id].deleted, "{LOST}: {id} is gone");
            // An open that stood still while another node took the tenant and its log went says that something is
            // missing (tests/between.rs). Opened again at once it has to have all that was acknowledged until then.
            // Nothing goes sooner than a quarantine, but for what clocks differ: said by one that didn't stand
            // still, it has another cause.
            if format!("{e:?}").contains("is missing") {
                record(format!("open: {e:?}"));
                self.count("missing, and opened again");
                missing += 1;
                assert!(!self.calm.get(), "{MAYBE}: {id}, which nobody else has: {e:?}");
                assert!(began.elapsed() > QUARANTINE * 9 / 10, "{MAYBE}: {id}, try {missing}, after {:?}: {e:?}", began.elapsed());
                assert!(missing < 5, "{MAYBE}: {id} opened again and again: {e:?}");
                continue;
            }
            expected("open", &e);
            if missing > 0 && !matches!(e, Error::NotFound(_)) {
                // Storage fails now and then, and others open it too.
                continue;
            }
            return None;
        };
        let mut content: Vec<String> = Vec::new();
        for key in o.state.refs.iter().filter(|k| k.contains("/content-")) {
            let raw = loop {
                match node.log.objects().get(key).await {
                    Ok(raw) => break raw,
                    Err(_) => sleep(Duration::from_millis(100)).await,
                }
            };
            if raw.is_none() && self.truth.borrow()[&id].deleted {
                return None;
            }
            content.extend(serde_json::from_slice::<Vec<String>>(&raw.unwrap_or_else(|| panic!("{LOST}: {id} needs {key}, which is gone"))).unwrap());
        }
        assert_eq!(content.len() as u64, o.state.covered, "{LOST}: {id}: its state");
        while let Some(f) = futures::StreamExt::next(&mut o.replay).await {
            match f {
                Ok(f) => {
                    assert_eq!(f.lsn, content.len() as u64 + 1, "{LOST}: {id}: the next frame");
                    content.push(String::from_utf8(f.payload.to_vec()).unwrap());
                }
                Err(e) => {
                    if !self.truth.borrow()[&id].deleted {
                        expected("replay", &e);
                    }
                    return None;
                }
            }
        }
        if !self.has_large(&node, &id, &content[o.state.covered as usize..]).await {
            return None;
        }
        for (lsn, what) in &before {
            assert_eq!(content.get(*lsn as usize - 1), Some(what), "{LOST}: {id}: opened without frame {lsn}, which was acknowledged; has {}", content.len());
        }
        for (i, what) in content.iter().enumerate() {
            self.truth.borrow_mut().get_mut(&id).unwrap().store(&id, i as u64 + 1, what);
        }
        self.count(if claim { "claim" } else { "open" });
        let db = Rc::new(Db { id: id.clone(), tenant: o.tenant, content: RefCell::new(content), pending: Default::default(), storing: Default::default(), hearing: Default::default() });
        node.open.borrow_mut().insert(id.clone(), db.clone());
        self.are_refused(&id, had, "a claim").await;
        Some(db)
    }

    /// Whether what these frames name is there. False: the tenant is deleted, and so may that be.
    async fn has_large(&self, node: &Node, id: &str, frames: &[String]) -> bool {
        for what in frames {
            let Some(key) = what.strip_prefix(LARGE) else { continue };
            let raw = loop {
                match node.log.objects().get(key).await {
                    Ok(raw) => break raw,
                    Err(_) => sleep(Duration::from_millis(100)).await,
                }
            };
            if raw.is_none() && self.truth.borrow().get(id).is_none_or(|t| t.deleted) {
                return false;
            }
            assert!(raw.is_some_and(|r| r == key), "{LOST}: {id}: a frame names {key}, which is gone");
        }
        true
    }

    async fn append(&self, db: Rc<Db>) {
        let mut last = 0;
        for _ in 0..1 + self.below(4) {
            let n = if self.chance(0.1) { 3000 } else { self.below(60) };
            let what: String = (0..12 + n).map(|_| self.rng.borrow_mut().gen_range('a'..='z')).collect();
            let Some(lsn) = self.append_one(&db, what) else { return };
            last = lsn;
        }
        self.hear(&db, last).await;
    }

    fn append_one(&self, db: &Db, what: String) -> Option<Lsn> {
        // Recorded first: the frame is on its way as soon as it's appended.
        let lsn = db.content.borrow().len() as u64 + 1;
        self.truth.borrow_mut().get_mut(&db.id).unwrap().tried.entry(lsn).or_default().insert(what.clone());
        match db.tenant.append(&[&what.as_bytes()[..5], &what.as_bytes()[5..]]) {
            Ok(got) => assert_eq!(got, lsn),
            Err(e) => {
                expected("append", &e);
                return None;
            }
        }
        db.content.borrow_mut().push(what);
        Some(lsn)
    }

    async fn hear(&self, db: &Db, last: Lsn) {
        match db.durable(last).await {
            Ok(()) => {
                self.count("commit");
                let content = db.content.borrow()[..last as usize].to_vec();
                let mut truth = self.truth.borrow_mut();
                for (i, what) in content.iter().enumerate() {
                    truth.get_mut(&db.id).unwrap().store(&db.id, i as u64 + 1, what);
                }
            }
            Err(Error::Unknown(_)) => self.count("unknown"),
            Err(e) => {
                self.count("fenced");
                expected("durable", &e);
                if matches!(e, Error::Fenced(_)) {
                    // It isn't stored, and never will be.
                    let what = db.content.borrow()[last as usize - 1].clone();
                    self.truth.borrow_mut().get_mut(&db.id).unwrap().never.push((last, what));
                }
            }
        }
    }

    /// A new state. `large`: for a commit that comes right after it, and whose frame only names an object.
    async fn advance(&self, node: Rc<Node>, db: Rc<Db>, large: bool) {
        let covered = { self.rng.borrow_mut().gen_range(0..=db.content.borrow().len()) };
        let content = serde_json::to_vec(&db.content.borrow()[..covered]).unwrap();
        let key = db.tenant.new_key("content");
        if node.log.objects().put(&key, content.into()).await.is_err() {
            return;
        }
        let object = db.tenant.new_key("large");
        if large && node.log.objects().put(&object, object.clone().into()).await.is_err() {
            return;
        }
        let _ = db.durable(covered as u64).await;
        let storing = db.storing.lock().await;
        if large {
            db.pending.borrow_mut().push(object.clone());
        }
        let mut ahead = db.pending.borrow().clone();
        ahead.extend(db.content.borrow()[covered..].iter().filter_map(|what| what.strip_prefix(LARGE)).map(String::from));
        let refs: Vec<&str> = [&key].into_iter().chain(&ahead).map(String::as_str).collect();
        // A node of a release before `advance_ahead` has it in between: what it stores says that it stays whole.
        let older = large && self.chance(0.2);
        match db.tenant.advance_ahead(state(covered as u64, &refs), if older { Vec::new() } else { ahead.clone() }).await {
            Ok(()) => self.count("advance"),
            Err(Error::Storage(e)) if format!("{e}").contains("a state up to") => return,
            Err(e) => return expected("advance", &e),
        }
        if older && !self.stays(&node, &db.id).await {
            return;
        }
        if large && let Some(lsn) = self.append_one(&db, format!("{LARGE}{object}")) {
            db.pending.borrow_mut().retain(|k| *k != object);
            drop(storing);
            self.count(if older { "large, by an older release" } else { "large" });
            self.hear(&db, lsn).await;
        }
    }

    async fn stays(&self, node: &Node, id: &str) -> bool {
        let key = format!("dblog/t/{id}/manifest.json");
        let Ok(Some((raw, version))) = node.log.objects().get_versioned(&key).await else { return false };
        let mut m: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        (m["keep"], m["made"]) = (true.into(), random().into());
        matches!(node.log.objects().put_if(&key, m.to_string().into(), Some(&version)).await, Ok(Some(_)))
    }

    /// `id` as it was at each of `moments`, and at some also by the time of the last frame then.
    async fn goes_back(&self, node: &Node, id: &str, moments: impl IntoIterator<Item = Lsn>) {
        for at in moments {
            let (n, last) = self.as_it_was(node, id, At::Lsn(at)).await;
            assert_eq!(n, at, "{LOST}: {id} at {at}");
            // (A state says the time of all frames that came into the log with its last one. So by time a history begins a little later than
            // by number, and says so.)
            let from = node.log.oldest_ms(id).await.unwrap();
            if let Some(ms) = last.filter(|ms| *ms >= from && self.chance(0.3)) {
                // (Others may have the same time.)
                let (n, _) = self.as_it_was(node, id, At::Ms(ms)).await;
                assert!(n >= at, "{LOST}: {id} at the time of {at} has {n}");
                *self.counts.borrow_mut().entry("moments, by time").or_default() += 1;
            }
            *self.counts.borrow_mut().entry("moments").or_default() += 1;
        }
    }

    /// How many frames it has then, each as it was stored, and when the last was written if it had to be replayed.
    async fn as_it_was(&self, node: &Node, id: &str, at: At) -> (Lsn, Option<i64>) {
        let to = format!("kv/m{}", self.made.replace(self.made.get() + 1));
        node.log.branch(id, &to, at, Duration::ZERO).await.unwrap_or_else(|e| panic!("{LOST}: {id}: no moment {at:?}: {e:?}"));
        let mut o = node.log.open(&to).await.unwrap();
        let mut content: Vec<String> = Vec::new();
        for key in o.state.refs.iter().filter(|k| k.contains("/content-")) {
            let raw = node.log.objects().get(key).await.unwrap().unwrap_or_else(|| panic!("{LOST}: {id} at {at:?} needs {key}, which is gone"));
            content.extend(serde_json::from_slice::<Vec<String>>(&raw).unwrap());
        }
        let covered = content.len();
        let replayed = frames(&mut o).await;
        content.extend(replayed.iter().map(|f| String::from_utf8(f.payload.to_vec()).unwrap()));
        let n = content.len() as u64;
        assert!(content.iter().eq(self.truth.borrow()[id].stored.range(..=n).map(|f| f.1)), "{LOST}: {id} at {at:?}");
        self.has_large(node, id, &content[covered..]).await;
        o.tenant.close().await.unwrap();
        node.log.delete(&to).await.unwrap();
        (n, replayed.last().map(|f| f.at_ms))
    }

    async fn close(&self, node: Rc<Node>, id: String) {
        let Some(db) = node.open.borrow_mut().remove(&id) else { return };
        // Someone may still be busy with it: then this is a crash of the tenant.
        if let Ok(db) = Rc::try_unwrap(db) {
            match db.tenant.close().await {
                Ok(_) => self.count("close"),
                Err(e) => expected("close", &e),
            }
        }
    }

    async fn branch(&self, node: Rc<Node>, from: String) {
        let before = self.truth.borrow()[&from].clone();
        let newest = before.stored.keys().last().copied().unwrap_or(0);
        let at = if self.chance(0.5) { At::Now } else { At::Lsn(self.below(newest as usize + 1) as u64) };
        let to = format!("kv/t{}", self.made.replace(self.made.get() + 1));
        self.asked.borrow_mut().push(to.clone());
        let r = node.log.branch(&from, &to, at, Duration::from_secs(1 << 30)).await;
        let now = self.truth.borrow()[&from].clone();
        match r {
            Ok(()) => {
                let end = match at {
                    At::Lsn(l) => l,
                    _ => Lsn::MAX,
                };
                let mut t = Truth { tried: now.tried, stored: before.stored, keeps_history: true, floor: Lsn::MAX, deleted: false, parent: Some(from.clone()), never: Vec::new() };
                t.stored.retain(|l, _| *l <= end);
                t.tried.retain(|l, _| *l <= end);
                self.count("branch");
                self.truth.borrow_mut().insert(to.clone(), t);
                let Some(db) = self.open(node, to.clone()).await else { return };
                let n = db.content.borrow().len() as u64;
                assert!(end == Lsn::MAX || n == end, "{LOST}: {to}: branched at {end}, has {n}");
                self.truth.borrow_mut().get_mut(&to).unwrap().floor = n;
            }
            Err(Error::OutOfHistory(_)) => assert!(matches!(at, At::Lsn(l) if !now.keeps_history || l < now.floor), "{LOST}: {from}: no {at:?}"),
            Err(Error::NotFound(_)) => assert!(now.deleted, "{LOST}: {from} is gone"),
            Err(_) if now.deleted => {}
            Err(e) => expected("branch", &e),
        }
    }

    /// Those who have it open now, wherever they are.
    fn whoever_has(&self, id: &str) -> Vec<Rc<Db>> {
        self.nodes.borrow().iter().filter_map(|n| n.open.borrow().get(id).cloned()).collect()
    }

    async fn are_refused(&self, id: &str, had: Vec<Rc<Db>>, after: &str) {
        for db in had {
            let lsn = db.content.borrow().len() as u64 + 1;
            let what = format!("after {after} {}", self.below(1 << 30));
            self.truth.borrow_mut().get_mut(id).unwrap().tried.entry(lsn).or_default().insert(what.clone());
            if db.tenant.append(&[what.as_bytes()]).is_ok() {
                db.content.borrow_mut().push(what);
                assert!(db.durable(lsn).await.is_err(), "{LOST}: {id}: {lsn} was acknowledged after {after}");
            }
        }
    }

    async fn fence(&self, node: Rc<Node>, id: String) {
        let before = self.truth.borrow()[&id].stored.clone();
        let had = self.whoever_has(&id);
        match node.log.fence(&id).await {
            Ok(()) => self.count("fence"),
            // As in `open`, which looks whether all is there.
            Err(e) if format!("{e:?}").contains("is missing") => {
                self.count("missing, by a fence");
                self.open(node, id).await;
                return;
            }
            Err(e) => return expected("fence", &e),
        }
        self.are_refused(&id, had, "a fence").await;
        // It takes nothing from the tenant.
        let truth = self.truth.borrow();
        assert!(before.iter().all(|(l, what)| truth[&id].stored.get(l) == Some(what)), "{LOST}: {id}: by a fence");
    }

    /// More history than it had, never less: what can still be gone back to stays right.
    async fn retain(&self, node: Rc<Node>, id: String) {
        let keeps = self.truth.borrow()[&id].keeps_history;
        let days = if keeps { (1 << 30) + self.below(1000) as u64 } else { self.below(2) as u64 };
        match node.log.set_retention(&id, Duration::from_secs(days)).await {
            Ok(()) => self.count("retention"),
            Err(e) => expected("retention", &e),
        }
    }

    async fn delete(&self, node: Rc<Node>, id: String) {
        self.truth.borrow_mut().get_mut(&id).unwrap().deleted = true;
        while let Err(e) = node.log.delete(&id).await {
            expected("delete", &e);
            if matches!(e, Error::NotFound(_)) {
                break;
            }
        }
        self.count("delete");
    }
}

async fn run(seed: u64) -> BTreeMap<&'static str, usize> {
    let mut rng = StdRng::seed_from_u64(seed);
    let p = if rng.gen_bool(0.3) { 0.0 } else { 0.03 };
    let faults = Faults { latency: Duration::from_millis(25), jitter: Duration::from_millis(rng.gen_range(0..25)), refused: p, unanswered: p, slow: p, speed: 0, clock: None };
    // How long between two things that happen: from seconds, to all at the same time.
    let pause = rng.gen_range(5..1500u64);
    let crashes = rng.gen_range(0..4u32);
    let w = Rc::new(World {
        conflicts: seed % 2 == 1,
        late: seed / 4 % 2 == 1,
        rng: RefCell::new(rng),
        bucket: Bucket::new(seed, faults),
        nodes: Default::default(),
        truth: Default::default(),
        made: Cell::new(0),
        asked: Default::default(),
        held: Default::default(),
        counts: Default::default(),
        paid: Default::default(),
        calm: Cell::new(false),
    });
    for i in 0..3 {
        let n = w.start(i).await;
        w.nodes.borrow_mut().push(n);
    }
    for _ in 0..3 {
        w.create().await;
    }
    let collecting = Rc::new(Cell::new(true));
    let (gc, on) = (w.clone(), collecting.clone());
    let collector = spawn_local(async move {
        while on.get() {
            sleep(Duration::from_secs(45)).await;
            // A dead node's answer never comes.
            match timeout(Duration::from_secs(60), gc.node().log.collect_garbage()).await {
                Ok(Ok(c)) => {
                    assert_eq!(c.held, Vec::<String>::new(), "{MAYBE}: the collector found lists that don't agree");
                    gc.heard(&c);
                    record(format!("collected {}, next {:?}", c.gone, c.next_ms.map(|at| at - true_ms())));
                    *gc.counts.borrow_mut().entry("collected").or_default() += c.gone as usize
                }
                Ok(Err(e)) => expected("collect", &e),
                Err(_) => {}
            }
        }
    });
    let mut busy = Vec::new();
    for step in 0..900 {
        let wait = w.below(pause as usize * 2) as u64;
        SKEW.set(w.below(4001) as i64 - 2000);
        sleep(Duration::from_millis(wait)).await;
        match step {
            // Some with a state stored while a commit is on its way, so that the manifest names segments.
            200 | 600 => {
                for _ in 0..4 {
                    let Some(db) = w.some_db() else { continue };
                    let Some(node) = w.nodes.borrow().iter().find(|n| n.open.borrow().get(&db.id).is_some_and(|d| Rc::ptr_eq(d, &db))).cloned() else { continue };
                    w.held.borrow_mut().insert(db.id.clone());
                    w.count("held");
                    for _ in 0..3 {
                        let (w2, db) = (w.clone(), db.clone());
                        busy.push(spawn_local(async move { w2.append(db).await }));
                        sleep(Duration::from_millis(w.below(60) as u64)).await;
                    }
                    if w.chance(0.7) {
                        let w2 = w.clone();
                        let large = w.chance(0.3);
                        busy.push(spawn_local(async move { w2.advance(node, db, large).await }));
                    }
                }
            }
            201..300 | 601..700 => sleep(QUARANTINE / 25).await,
            300 | 700 => w.held.borrow_mut().clear(),
            _ => {}
        }
        let (w2, node) = (w.clone(), w.node());
        let Some(id) = w.some_tenant() else { continue };
        let what = w.below(100);
        record(format!("step {step}: {what} on {} with {id}", node.name));
        busy.push(match what {
            0..=8 => spawn_local(async move { _ = w2.open(node, id).await }),
            // Someone wants to be sure that nobody else writes to it any more.
            9 => spawn_local(async move { w2.fence(node, id).await }),
            10 => spawn_local(async move { w2.retain(node, id).await }),
            // A node stands still, longer than a fence of its log may be there, and goes on. Where writes arrive
            // late that is most of what makes them late.
            11 if w.late && w.below(2) == 0 || w.below(30) == 0 => {
                // At any request that writes or lists, or between the two lists of a takeover.
                node.bucket.hold(Some(["dblog/", "dblog/seg", "dblog/idx"][w.below(3)]));
                w.count("paused");
                let w3 = w.clone();
                spawn_local(async move {
                    sleep(QUARANTINE / 100 * (10 + w3.below(300)) as u32).await;
                    node.bucket.hold(None);
                })
            }
            12..=71 => match w.some_db() {
                Some(db) => spawn_local(async move { w2.append(db).await }),
                None => continue,
            },
            72..=81 => {
                let db = { let open = node.open.borrow(); let mut ids: Vec<_> = open.keys().filter(|id| !w.held.borrow().contains(*id)).cloned().collect(); ids.sort(); ids.first().map(|i| open[i].clone()) };
                match db {
                    Some(db) => {
                        let large = w.chance(0.3);
                        spawn_local(async move { w2.advance(node, db, large).await })
                    }
                    None => continue,
                }
            }
            82..=87 => spawn_local(async move { w2.close(node, id).await }),
            // The product forgets it without a word.
            95 | 96 => {
                node.open.borrow_mut().remove(&id);
                w.count("dropped");
                continue;
            }
            88..=92 => spawn_local(async move { w2.branch(node, id).await }),
            93 if w.truth.borrow().values().filter(|t| !t.deleted).count() > 3 => spawn_local(async move { w2.delete(node, id).await }),
            94 if w.below(4) < crashes as usize => {
                let i = w.below(3);
                w.count("crash");
                let new = w.start(i).await;
                record(format!("n{i} dies"));
                let old = std::mem::replace(&mut w.nodes.borrow_mut()[i], new);
                old.bucket.die();
                old.open.borrow_mut().clear();
                continue;
            }
            _ => continue,
        });
    }
    // Everything still going on ends, but for what waits for a dead node.
    sleep(Duration::from_secs(60)).await;
    for t in busy {
        if !t.is_finished() {
            t.abort();
        }
        if let Err(e) = t.await && e.is_panic() {
            std::panic::resume_unwind(e.into_panic());
        }
    }
    collecting.set(false);
    collector.await.unwrap();

    // Whoever lost a tenant lets go of it at last.
    for n in w.nodes.borrow().iter() {
        n.bucket.hold(None);
        n.open.borrow_mut().clear();
    }
    SKEW.set(0);
    // All is well again: every tenant is whole, on a node that never saw it.
    w.calm.set(true);
    *w.bucket.faults.lock() = Faults::default();
    let last = w.start(9).await;
    // A node may have died with a deletion under way: whoever wanted it asks again.
    let deleted: Vec<String> = w.truth.borrow().iter().filter(|(_, t)| t.deleted).map(|(id, _)| id.clone()).collect();
    for id in deleted {
        w.delete(last.clone(), id).await;
    }
    let asked = w.asked.take();
    let half_made: Vec<String> = asked.into_iter().filter(|id| !w.truth.borrow().contains_key(id)).collect();
    for id in half_made {
        if let Err(e) = last.log.delete(&id).await {
            wrong(format!("GARBAGE: {id}, which was perhaps never made, can't be deleted: {e:?}"));
        }
    }
    let ids: Vec<String> = w.truth.borrow().iter().filter(|(_, t)| !t.deleted).map(|(id, _)| id.clone()).collect();
    for id in &ids {
        w.open(last.clone(), id.clone()).await.unwrap_or_else(|| panic!("{MAYBE}: {id} can't be opened"));
        // Nobody else is there any more, and storage answers.
        let db = Rc::try_unwrap(last.open.borrow_mut().remove(id).unwrap()).ok().expect("nobody has it");
        if let Err(e) = db.tenant.close().await {
            wrong(format!("{MAYBE}: {id} can't be closed: {e:?}"));
        }
        if let Err(e) = last.log.fence(id).await {
            wrong(format!("{MAYBE}: {id} can't be fenced: {e:?}"));
        }
        assert!(last.log.stored_bytes(id).await.unwrap().1 > 0);
    }
    // (Where a branch begins that couldn't be opened then isn't known.) Each can go back to any moment it keeps, also after passes that had time to delete. (To all of one's, and in some seeds of everyone's.)
    let back: Vec<(String, Lsn, Lsn)> = w.truth.borrow().iter().filter(|(_, t)| !t.deleted && t.keeps_history).map(|(id, t)| (id.clone(), t.floor, t.stored.len() as u64)).filter(|(_, floor, end)| floor <= end).collect();
    for _ in 0..3 {
        sleep(QUARANTINE).await;
        w.heard(&last.log.collect_garbage().await.unwrap());
    }
    let whole = w.below(back.len().max(1));
    for (i, (id, floor, end)) in back.into_iter().enumerate() {
        let moments: Vec<Lsn> = if i == whole || seed % 16 == 5 { (floor..=end).collect() } else { (0..8).map(|_| floor + w.below((end - floor + 1) as usize) as u64).collect() };
        w.goes_back(&last, &id, moments).await;
    }
    // (The branches of those moments are deleted one shortly after the other: let them all be due.)
    sleep(QUARANTINE * 2).await;
    // Half of them sleep on with hardly any history: a pass takes it, but for what branches need.
    for id in ids.iter().step_by(2) {
        last.log.set_retention(id, Duration::from_secs(1)).await.unwrap();
    }
    // And nothing is left behind that nobody needs: no segment, no index.
    // A pass says itself when the next one has something to do. That may be often, if many branches of
    // branches are gone, but not for nothing.
    let mut idle = 0;
    loop {
        let began = true_ms();
        let c = last.log.collect_garbage().await.unwrap();
        assert_eq!(c.held, Vec::<String>::new(), "{MAYBE}: the collector found lists that don't agree");
        w.heard(&c);
        // Everybody sleeps by now, so it's what the manifest says.
        for (id, own) in &c.shorter {
            w.count("shorter");
            let is = last.log.stored_bytes(id).await.unwrap().0;
            if is != *own {
                wrong(format!("BILL: {id} is told to store {own} after its history got shorter, and stores {is}"));
            }
        }
        let book = last.log.objects().get("dblog/gc/book.zst").await.unwrap().map_or("none".into(), |b| String::from_utf8_lossy(&zstd::decode_all(&b[..]).unwrap()).to_string());
        record(format!("pass: {} gone, next in {:?} ms, book {book}", c.gone, c.next_ms.map(|at| at - began)));
        let Some(at) = c.next_ms.filter(|at| *at < began + 1_000_000_000) else { break };
        sleep(Duration::from_millis((at - true_ms()).max(1000) as u64)).await;
        idle = if c.gone == 0 { idle + 1 } else { 0 };
        if idle > 12 {
            wrong("GARBAGE: passes ask for more and delete nothing".into());
            break;
        }
    }
    let left = last.log.objects().list("dblog/").await.unwrap();
    let shared: Vec<_> = left.iter().filter(|(k, _)| k.starts_with("dblog/seg/") || k.starts_with("dblog/idx/")).collect();
    if !shared.is_empty() {
        wrong(format!("GARBAGE: left: {shared:?}"));
    }
    // Of a deleted tenant only what a branch still comes from is remembered.
    let truth = w.truth.borrow().clone();
    let mut remembered: HashSet<String> = HashSet::new();
    for t in truth.values().filter(|t| !t.deleted) {
        let mut next = t.parent.clone();
        while let Some(id) = next {
            next = truth[&id].parent.clone();
            remembered.insert(id);
        }
    }
    let deleted: Vec<_> = truth.iter().filter(|(id, t)| t.deleted && !remembered.contains(*id)).map(|(id, _)| format!("dblog/t/{id}/manifest.json")).collect();
    let left_over: Vec<_> = left.iter().filter(|(k, _)| deleted.contains(k)).collect();
    if !left_over.is_empty() {
        wrong(format!("GARBAGE: deleted, and still there: {left_over:?}"));
    }
    // Nor an object, if every node lived to tell of it: what isn't named by something is garbage.
    if !w.counts.borrow().contains_key("crash") {
        let mut all = String::new();
        for (k, _) in left.iter().filter(|(k, _)| !k.contains("/o/") && !k.contains("/gc/")) {
            let raw = last.log.objects().get(k).await.unwrap().unwrap();
            // Manifests are plain, the log's own lists are packed.
            all += &String::from_utf8_lossy(&zstd::decode_all(&raw[..]).unwrap_or(raw.to_vec()));
        }
        let lost: Vec<_> = left.iter().map(|(k, _)| k).filter(|k| k.contains("/o/") || k.contains("/h/")).filter(|k| !all.contains(k.as_str())).collect();
        if !lost.is_empty() {
            wrong(format!("GARBAGE: nobody needs {lost:?}"));
        }
    }
    // All that a deleted tenant still has there is on somebody's bill, once.
    if !w.counts.borrow().contains_key("crash") {
        for (id, _) in truth.iter().filter(|(_, t)| t.deleted) {
            let there: u64 = left.iter().filter(|(k, _)| k.starts_with(&format!("dblog/t/{id}/o/")) || k.starts_with(&format!("dblog/t/{id}/h/"))).map(|o| o.1).sum();
            let paid = w.paid.borrow().get(id).copied().unwrap_or(0);
            if there != paid {
                wrong(format!("BILL: {there} bytes are kept of {id}, and {paid} are paid for"));
            }
        }
    }
    for id in ids {
        w.open(last.clone(), id.clone()).await.unwrap_or_else(|| panic!("{MAYBE}: {id} can't be opened after the collection"));
    }
    for (id, t) in w.truth.borrow().iter() {
        for (lsn, what) in &t.never {
            assert_ne!(t.stored.get(lsn), Some(what), "{LOST}: {id}: frame {lsn} is stored, and was told not to be");
        }
    }
    for what in std::mem::take(&mut *w.bucket.late.lock()) {
        w.count(what);
    }
    w.counts.borrow().clone()
}

/// Runs a seed: all that happened, and what was wrong. A panic in a task is wrong too, if nobody waits for it.
fn play(seed: u64) -> (BTreeMap<&'static str, usize>, String, Vec<String>) {
    Tuning { clock: skewed_ms, random, window: 4, patience: Duration::from_millis(60), answer: Duration::from_secs(5), block: 8, inline: 200, object: 2000, inline_state: 60, base_gap: 1500, replay: 20_000, reach: 3, book: 30_000, fold: 6, swaps: 2, burst: (30.0, 15.0), quiet: Duration::from_millis(200) }.set();
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let usual = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |p| {
            if BEGAN.get().is_none() {
                return usual(p);
            }
            let text = p.payload_as_str().unwrap_or("a panic that says nothing");
            wrong(format!("{text} ({})", p.location().map_or(String::new(), |l| l.to_string())));
        }));
    });
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    BEGAN.set(Some(rt.block_on(async { Instant::now() })));
    SKEW.set(0);
    RANDOM.set(Some(StdRng::seed_from_u64(!seed)));
    let counts = catch_unwind(AssertUnwindSafe(|| LocalSet::new().block_on(&rt, run(seed)))).unwrap_or_default();
    let done = (counts, RECORD.take(), WRONG.take());
    drop(rt);
    // What the runtime still dropped isn't the next seed's.
    BEGAN.set(None);
    RECORD.take();
    WRONG.take();
    done
}

/// Which code this was built from: FNV-1a of each source. (Only as true as the build: into an empty target
/// directory, or cargo may link an older library to a newer test.)
fn code() -> String {
    let hash = |raw: &[u8]| raw.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3));
    macro_rules! all {
        ($($f:literal)*) => { [$(format!("{} {:016x}", $f, hash(include_bytes!(concat!("../src/", $f))))),*].join(", ") };
    }
    all!("gc.rs" "lib.rs" "reader.rs" "writer.rs" "tenant.rs" "manifest.rs" "segment.rs" "count.rs" "ranges.rs" "tuning.rs")
}

fn seeds(part: u64) {
    if part == 0 {
        println!("CODE {}", code());
    }
    let (first, end) = match std::env::var("TENANT_LOG_SEEDS").ok().as_deref().and_then(|s| s.split_once("..")) {
        Some((a, b)) => (a.parse().unwrap(), b.parse().unwrap()),
        None => (0, 24),
    };
    let records = std::env::var("TENANT_LOG_RECORDS").unwrap_or(env!("CARGO_TARGET_TMPDIR").into());
    let commit = std::env::var("TENANT_LOG_COMMIT").unwrap_or("not said".into());
    let mut all: BTreeMap<&str, usize> = BTreeMap::new();
    let (mut passed, mut failed) = (0, Vec::new());
    for seed in (first..end).filter(|s| s % 4 == part) {
        let (counts, record, wrong) = play(seed);
        for (k, n) in counts {
            *all.entry(k).or_default() += n;
        }
        // The worst first.
        // (An assertion says something of its own before its message.)
        let kind = |w: &String| if w.contains(MAYBE) { MAYBE } else if w.contains(LOST) { LOST } else { "no data lost that was looked at" };
        let Some(worst) = wrong.iter().min_by_key(|w| (kind(w) != LOST, kind(w) != MAYBE)) else {
            passed += 1;
            continue;
        };
        let head = format!("{}: {worst}\nseed {seed}, commit {commit}\n{}", kind(worst), code());
        println!("FAILED seed {seed}: {}", head.lines().next().unwrap().chars().take(300).collect::<String>());
        std::fs::write(format!("{records}/model-{seed}.txt"), format!("{head}\n\n{}\n\n{record}", wrong.join("\n"))).unwrap();
        failed.push(seed);
    }
    println!("RESULT part {part} of {first}..{end}: {passed} passed, {} failed {failed:?}; {all:?}", failed.len());
    assert!(failed.is_empty(), "records of {failed:?} in {records}");
}

/// Without this a seed that failed says nothing.
#[test]
fn a_seed_is_the_same_twice() {
    for seed in [3, 100_568] {
        let (one, two) = (play(seed).1, play(seed).1);
        let differ = one.lines().zip(two.lines()).position(|(a, b)| a != b);
        assert!(one == two, "seed {seed}, from line {differ:?} on: {:?}", differ.map(|n| (one.lines().nth(n), two.lines().nth(n))));
    }
}

#[test]
fn nothing_acknowledged_is_lost_0() {
    seeds(0);
}

#[test]
fn nothing_acknowledged_is_lost_1() {
    seeds(1);
}

#[test]
fn nothing_acknowledged_is_lost_2() {
    seeds(2);
}

#[test]
fn nothing_acknowledged_is_lost_3() {
    seeds(3);
}
