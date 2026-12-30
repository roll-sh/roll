//! What a statement keeps by a key, of which there may be very many: DISTINCT, groups, the table of a join. One hash table grows and goes in
//! one piece, and with 200,000 keys that holds up everybody on its thread for 0.1 s. So a large one is many small ones, and is let go of
//! where it holds up nobody. (A small one is a `HashMap` as ever.)

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

type Piece<V> = HashMap<Vec<u8>, V, RandomState>;

/// From so many keys on there are pieces.
const SPLIT: usize = 8 << 10;
const PIECES: usize = 256;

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

    pub fn clear(&mut self) {
        *self = Many::default();
    }
}

/// Of a key: bits that a piece itself goes by neither for its place nor for its tag.
fn place(hasher: &RandomState, key: &[u8]) -> usize {
    (hasher.hash_one(key) >> 40) as usize % PIECES
}

impl<V: Send + 'static> Drop for Many<V> {
    fn drop(&mut self) {
        if let Many::Pieces(p) = self && !p.is_empty() && let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let pieces = std::mem::take(p);
            runtime.spawn_blocking(move || drop(pieces));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn many_are_in_small_pieces_and_all_there() {
        let mut m = Many::default();
        let key = |n: usize| format!("key {n}").into_bytes();
        for n in 0..100_000 {
            assert!(!m.contains(&key(n)));
            m.insert(key(n), n);
            assert_eq!(matches!(m, Many::Pieces(_)), n >= SPLIT);
        }
        assert!(m.pieces().iter().all(|p| p.len() < 1_000));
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
}
