//! What a statement keeps by a key, of which there may be very many: DISTINCT, groups, the table of a join. One hash table grows and goes in
//! one piece, and with 200,000 keys that holds up everybody on its thread for 0.1 s. So a large one is many small ones, which are let go of
//! by turns with others. (A small one is a `HashMap` as ever.)

use super::SLICE;
use super::work::Charge;
use crate::api::Killer;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::ops::{Deref, DerefMut};
use std::sync::Mutex;
use std::time::Instant;

type Piece<V> = HashMap<Vec<u8>, V, RandomState>;

/// From so many keys on there are pieces. (Below that one table grows and goes in some milliseconds, and finds a key sooner.)
const SPLIT: usize = 32 << 10;
const PIECES: usize = 64;

pub enum Many<V: Send + 'static> {
    One(Piece<V>),
    /// [`PIECES`] of them, all with one hasher.
    Pieces(Box<[Piece<V>]>),
}

impl<V: Send + 'static> Default for Many<V> {
    fn default() -> Many<V> {
        Many::One(HashMap::new())
    }
}

impl<V: Send + 'static> Many<V> {
    fn pieces(&self) -> &[Piece<V>] {
        match self {
            Many::One(one) => std::slice::from_ref(one),
            Many::Pieces(p) => p,
        }
    }

    fn of(&self, key: &[u8]) -> &Piece<V> {
        match self {
            Many::One(one) => one,
            Many::Pieces(p) => &p[place(p[0].hasher(), key)],
        }
    }

    fn of_mut(&mut self, key: &[u8]) -> &mut Piece<V> {
        match self {
            Many::One(one) => one,
            Many::Pieces(p) => &mut p[place(p[0].hasher(), key)],
        }
    }

    /// Where one more key goes.
    fn with_room(&mut self, key: &[u8]) -> &mut Piece<V> {
        if let Many::One(one) = self && one.len() >= SPLIT {
            let mut pieces: Box<[Piece<V>]> = (0..PIECES).map(|_| HashMap::with_hasher(one.hasher().clone())).collect();
            for (key, value) in one.drain() {
                pieces[place(pieces[0].hasher(), &key)].insert(key, value);
            }
            *self = Many::Pieces(pieces);
        }
        self.of_mut(key)
    }

    pub fn contains(&self, key: &[u8]) -> bool {
        self.of(key).contains_key(key)
    }

    pub fn get(&self, key: &[u8]) -> Option<&V> {
        self.of(key).get(key)
    }

    pub fn get_mut(&mut self, key: &[u8]) -> Option<&mut V> {
        self.of_mut(key).get_mut(key)
    }

    pub fn insert(&mut self, key: Vec<u8>, value: V) {
        self.with_room(&key).insert(key, value);
    }

    /// What is there of the key, or this.
    pub fn or_default(&mut self, key: Vec<u8>) -> &mut V
    where
        V: Default,
    {
        self.with_room(&key).entry(key).or_default()
    }

    pub fn len(&self) -> usize {
        self.pieces().iter().map(HashMap::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// All of them, piece by piece.
    pub fn take(&mut self) -> impl Iterator<Item = (Vec<u8>, V)> + use<V> {
        let (one, pieces) = match self {
            Many::One(one) => (std::mem::take(one), Box::default()),
            Many::Pieces(p) => (HashMap::new(), std::mem::take(p)),
        };
        *self = Many::default();
        pieces.into_iter().chain([one]).flatten()
    }

    /// Drop it, a large one by turns with others.
    pub async fn let_go(self) {
        if let Many::Pieces(p) = self {
            in_turns(p.into_iter().map(drop)).await;
        }
    }
}

/// Of a key: bits that a piece itself goes by neither for its place nor for its tag.
fn place(hasher: &RandomState, key: &[u8]) -> usize {
    (hasher.hash_one(key) >> 40) as usize % PIECES
}

/// The same with the memory it takes. Dropped, a large one stays with its statement, which lets go of it in small parts ([`Killer::lets_go`]).
pub struct Held<V: Send + 'static> {
    many: Many<V>,
    pub charge: Charge,
}

impl<V: Send + 'static> Held<V> {
    pub fn new(charge: Charge) -> Held<V> {
        Held { many: Many::default(), charge }
    }

    /// Let go of all there is, now.
    pub async fn empty(&mut self) {
        std::mem::take(&mut self.many).let_go().await;
        self.charge.clear();
    }
}

impl<V: Send + 'static> Deref for Held<V> {
    type Target = Many<V>;

    fn deref(&self) -> &Many<V> {
        &self.many
    }
}

impl<V: Send + 'static> DerefMut for Held<V> {
    fn deref_mut(&mut self) -> &mut Many<V> {
        &mut self.many
    }
}

impl<V: Send + 'static> Drop for Held<V> {
    fn drop(&mut self) {
        if let Many::Pieces(p) = std::mem::take(&mut self.many) {
            self.charge.stays(p.into_iter().map(drop));
        }
    }
}

/// A part goes with each `next`.
type Parts = Box<dyn Iterator<Item = ()> + Send>;

/// What a statement needs no more, each with the memory it takes until it's gone.
#[derive(Default)]
pub struct Left(Mutex<Vec<(Parts, Charge)>>);

impl Left {
    pub fn clear(&self) {
        // (What goes may leave something itself.)
        loop {
            let all = std::mem::take(&mut *self.0.lock().unwrap());
            if all.is_empty() {
                return;
            }
        }
    }
}

impl Charge {
    /// What this was for goes later, in these parts, and stays counted until then.
    pub fn stays(&mut self, parts: impl Iterator<Item = ()> + Send + 'static) {
        let its = std::mem::replace(self, Charge::new(&self.budget));
        let killer = its.budget.killer.clone();
        killer.left().0.lock().unwrap().push((Box::new(parts), its));
    }
}

impl Killer {
    fn next_left(&self) -> Option<(Parts, Charge)> {
        self.left().0.lock().unwrap().pop()
    }

    /// Let go of what the statement needs no more, by turns with others.
    pub(crate) async fn lets_go(&self) {
        while let Some((parts, _charge)) = self.next_left() {
            in_turns(parts).await;
        }
    }
}

async fn in_turns(parts: impl Iterator<Item = ()>) {
    let mut pace = Pace::default();
    for () in parts {
        pace.part().await;
    }
}

/// Gives others turns in a loop that has no [`super::Cx`].
pub struct Pace {
    since: Instant,
    rows: usize,
}

impl Default for Pace {
    fn default() -> Pace {
        Pace { since: Instant::now(), rows: 0 }
    }
}

impl Pace {
    /// After each row, which is little work.
    pub async fn row(&mut self) {
        self.rows += 1;
        if self.rows.is_multiple_of(super::BATCH) {
            self.part().await;
        }
    }

    pub async fn part(&mut self) {
        if self.since.elapsed() >= SLICE {
            tokio::task::yield_now().await;
            self.since = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::work::{Budget, Work, WorkOptions};
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn many_are_in_small_pieces_and_all_there() {
        let mut m = Many::default();
        let key = |n: usize| format!("key {n}").into_bytes();
        for n in 0..100_000 {
            assert!(!m.contains(&key(n)));
            m.insert(key(n), n);
            assert_eq!(matches!(m, Many::Pieces(_)), n >= SPLIT);
        }
        assert!(m.pieces().iter().all(|p| p.len() < 3_000));
        assert_eq!(m.len(), 100_000);
        *m.or_default(key(77_777)) += 1;
        assert!((0..100_000).all(|n| m.get(&key(n)) == Some(&(n + (n == 77_777) as usize))));
        assert_eq!(m.get(b"another"), None);
        let mut all: Vec<_> = m.take().map(|(_, n)| n).collect();
        all.sort();
        assert_eq!((all.len(), all[0], all[99_999]), (100_000, 0, 99_999));
        assert!(!m.contains(&key(1)));
        m.insert(key(1), 5);
        *m.or_default(key(2)) += 7;
        assert_eq!((m.get(&key(1)), m.get(&key(2)), m.len()), (Some(&5), Some(&7), 2));
    }

    #[tokio::test]
    async fn what_a_statement_needs_no_more_is_counted_until_it_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let work = Work::new(WorkOptions::new(dir.path())).unwrap();
        let budget = Budget::new(work.clone(), None);
        let there = Arc::new(());
        let mut held = Held::new(Charge::new(&budget));
        for n in 0..100_000 {
            held.charge.add(100).unwrap();
            held.insert(format!("key {n}").into_bytes(), there.clone());
        }
        drop(held);
        // A LIMIT ended it, say: all of it waits, and is counted.
        assert_eq!(Arc::strong_count(&there), 100_001);
        assert!(work.used().0 >= 10_000_000);
        let (mut parts, charge) = budget.killer.next_left().unwrap();
        parts.next();
        assert!((97_000..100_000).contains(&Arc::strong_count(&there)) && charge.bytes() == 10_000_000);
        budget.killer.left().0.lock().unwrap().push((parts, charge));
        budget.killer.clone().lets_go().await;
        assert_eq!(Arc::strong_count(&there), 1);
        drop(budget);
        assert_eq!(work.used(), (0, 0));
    }
}
