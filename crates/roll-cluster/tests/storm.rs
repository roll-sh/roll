//! Nodes that stand still, lose the backend, die, leave and come back, on every backend, with threads on each that work on
//! keys while it has them. Whatever happens, no two nodes ever have the same key at the same time.
//!
//! `STORM_SEEDS=from-to` runs others, `STORM_SECONDS` longer.

mod common;

use common::{Env, Kind};
use roll_cluster::{Cluster, ClusterConfig, Route};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MS: Duration = Duration::from_millis(1);
const KEYS: u64 = 60;

/// What the storm needs of a node, whichever build of this crate it runs.
trait Node: Send + Sync {
    /// Have `key` here for `long`, if it's this node's: from when to when that was certain.
    fn work(&self, key: &str, long: Duration) -> Option<(Instant, Instant)>;
    fn freeze(&self, on: bool);
    fn cut_off(&self, on: bool);
    fn kill(&self);
    fn leave(&self);
    fn hand_over(&self, key: &str);
}

impl Node for Arc<Cluster> {
    fn work(&self, key: &str, long: Duration) -> Option<(Instant, Instant)> {
        let Ok(Route::Local(g)) = self.route(key) else { return None };
        // (It has it at some moment of each call: so surely from the end of one to the beginning of another.)
        let mut span = g.is_valid().then(Instant::now)?;
        let from = span;
        while from.elapsed() < long {
            let now = Instant::now();
            if !g.is_valid() {
                break;
            }
            span = now;
            std::thread::sleep(MS);
        }
        (span > from).then_some((from, span))
    }
    fn freeze(&self, on: bool) {
        self.fault_freeze(on)
    }
    fn cut_off(&self, on: bool) {
        self.fault_db(on)
    }
    fn kill(&self) {
        self.fault_kill()
    }
    fn leave(&self) {
        Cluster::leave(self)
    }
    fn hand_over(&self, key: &str) {
        self.handoff(key);
    }
}

/// xorshift64*: what happens is the seed's; when, the machine's.
struct Dice(u64);

impl Dice {
    fn new(seed: u64) -> Dice {
        Dice((seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) % n
    }
}

fn join(env: &Env, id: &str) -> Box<dyn Node> {
    let c = env.config(id);
    Box::new(env.join_with(ClusterConfig { rebalance_every: c.rebalance_every * 2, handoff_timeout: c.handoff_timeout / 3, ..c }))
}

type Slot = Arc<Mutex<Option<Arc<dyn Node>>>>;

fn storm(kind: Kind, seed: u64, length: Duration) {
    let Some(env) = Env::new(kind, &format!("storm{seed}")) else { return };
    let lease = env.config("x").lease_ttl;
    let names = Arc::new(AtomicUsize::new(0));
    let new = |env: &Env| -> Arc<dyn Node> { join(env, &format!("n{}", names.fetch_add(1, SeqCst))).into() };
    let nodes: Vec<Slot> = (0..4).map(|_| Arc::new(Mutex::new(Some(new(&env))))).collect();
    let (over, spans) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Vec::new())));
    let mut threads = Vec::new();
    for (n, slot) in nodes.iter().enumerate() {
        for w in 0..5 {
            let (slot, over, spans) = (slot.clone(), over.clone(), spans.clone());
            threads.push(std::thread::spawn(move || {
                let mut dice = Dice::new(seed * 1000 + (n * 10 + w) as u64);
                while !over.load(SeqCst) {
                    let node = slot.lock().unwrap().clone();
                    let key = format!("k{}", dice.below(KEYS));
                    let worked = node.as_ref().and_then(|node| node.work(&key, MS * dice.below(80) as u32));
                    match (node, worked) {
                        (Some(node), Some((a, b))) => spans.lock().unwrap().push((key, Arc::as_ptr(&node) as *const () as usize, a, b)),
                        _ => std::thread::sleep(MS * 3),
                    }
                }
            }));
        }
    }
    let (mut dice, mut did, began) = (Dice::new(seed), HashMap::<&str, u32>::new(), Instant::now());
    while began.elapsed() < length {
        std::thread::sleep(lease * dice.below(40) as u32 / 100);
        let at = &nodes[dice.below(4) as usize];
        let node = at.lock().unwrap().clone().expect("there is one but while it's replaced");
        // Mostly as long as it takes others to begin to take its leases, and a little more: so it comes back in the middle.
        let long = lease * (30 + dice.below(120) as u32) / 100;
        let what = match dice.below(10) {
            0..4 => {
                node.freeze(true);
                std::thread::sleep(long);
                node.freeze(false);
                "stood still"
            }
            4..6 => {
                node.cut_off(true);
                std::thread::sleep(long);
                node.cut_off(false);
                "was cut off"
            }
            6 => {
                node.kill();
                *at.lock().unwrap() = Some(new(&env));
                "died"
            }
            7 => {
                *at.lock().unwrap() = None;
                node.leave();
                *at.lock().unwrap() = Some(new(&env));
                "left"
            }
            _ => {
                (0..KEYS).filter(|_| dice.below(4) == 0).collect::<Vec<_>>().iter().for_each(|k| node.hand_over(&format!("k{k}")));
                "handed over"
            }
        };
        *did.entry(what).or_default() += 1;
    }
    over.store(true, SeqCst);
    threads.into_iter().for_each(|t| t.join().unwrap());
    for n in &nodes {
        if let Some(n) = n.lock().unwrap().take() {
            n.leave();
        }
    }
    let mut by_key: HashMap<String, Vec<(Instant, Instant, usize)>> = HashMap::new();
    let spans = std::mem::take(&mut *spans.lock().unwrap());
    let all = spans.len();
    spans.into_iter().for_each(|(k, n, a, b)| by_key.entry(k).or_default().push((a, b, n)));
    let (mut moves, mut two) = (0, Vec::new());
    for (k, v) in &mut by_key {
        v.sort();
        // (The span that ends last of those before, of each node.)
        let mut ends: HashMap<usize, Instant> = HashMap::new();
        let mut last = None;
        for (a, b, n) in v.iter() {
            if let Some((other, end)) = ends.iter().find(|(m, end)| *m != n && *end > a) {
                two.push(format!("{k}: nodes {other} and {n} both had it, for {:?}", (*end).min(*b) - *a));
            }
            moves += usize::from(last.is_some_and(|l| l != *n));
            last = Some(*n);
            let end = ends.entry(*n).or_insert(*b);
            *end = (*end).max(*b);
        }
    }
    println!("{kind:?}, seed {seed}: {did:?}; keys were worked on {all} times and moved {moves} times");
    assert!(two.is_empty(), "{kind:?}, seed {seed}: {} times two nodes had a key: {:#?}", two.len(), &two[..two.len().min(6)]);
    assert!(moves > KEYS as usize / 4, "too little happened: {moves}");
}

fn storms(kind: Kind) {
    let seconds = std::env::var("STORM_SECONDS").map_or(8, |s| s.parse().unwrap());
    let (from, to) = std::env::var("STORM_SEEDS").ok().and_then(|s| s.split_once('-').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()))).unwrap_or((0, 2));
    let all: Vec<_> = (from..to).map(|seed| std::thread::spawn(move || storm(kind, seed, Duration::from_secs(seconds)))).collect();
    all.into_iter().for_each(|t| t.join().unwrap());
}

#[test]
fn never_two_owners_memory() {
    storms(Kind::Memory);
}

#[test]
fn never_two_owners_postgres() {
    storms(Kind::Postgres);
}

#[test]
fn never_two_owners_dynamodb() {
    storms(Kind::DynamoDb);
}
