//! The ids of the aborted transactions, all of them since the start (pg_xact's "aborted"): an id
//! that isn't here and has ended committed, so none may be forgotten. The heap models name
//! aborted writers until a page is pruned, however long that takes.
//!
//! 4,096 ids a chunk, by how many of them aborted: none (no chunk), a list, a bit each, or all
//! (a PL/pgSQL loop whose EXCEPTION block runs each time). At most a bit an id that was handed
//! out, where PostgreSQL's pg_xact has two.

use std::collections::BTreeMap;

const IDS: u64 = 4096;
const WORDS: usize = IDS as usize / 64;
/// A list as long as this takes what the bits do.
const FEW: usize = WORDS * 8 / 2;

enum Chunk {
    /// Sorted.
    Few(Vec<u16>),
    Bits(Box<[u64; WORDS]>),
    All,
}

#[derive(Default)]
pub struct Aborted(BTreeMap<u64, Chunk>);

impl Aborted {
    pub fn insert(&mut self, xid: u64) {
        let (i, c) = ((xid % IDS) as u16, self.0.entry(xid / IDS).or_insert(Chunk::Few(Vec::new())));
        match c {
            Chunk::Few(l) => {
                // (Nearly always the newest one.)
                if l.last().is_none_or(|&x| x < i) {
                    l.push(i);
                } else if let Err(at) = l.binary_search(&i) {
                    l.insert(at, i);
                }
                if l.len() > FEW {
                    let mut b = Box::new([0; WORDS]);
                    l.iter().for_each(|&i| b[i as usize / 64] |= 1 << (i % 64));
                    *c = Chunk::Bits(b);
                }
            }
            Chunk::Bits(b) => {
                let w = &mut b[i as usize / 64];
                *w |= 1 << (i % 64);
                if *w == u64::MAX && b.iter().all(|&w| w == u64::MAX) {
                    *c = Chunk::All;
                }
            }
            Chunk::All => {}
        }
    }

    pub fn remove(&mut self, xid: u64) {
        let (n, i) = (xid / IDS, (xid % IDS) as u16);
        let Some(c) = self.0.get_mut(&n) else { return };
        if let Chunk::All = c {
            *c = Chunk::Bits(Box::new([u64::MAX; WORDS]));
        }
        match c {
            Chunk::Few(l) => {
                if let Ok(at) = l.binary_search(&i) {
                    l.remove(at);
                }
                if l.is_empty() {
                    self.0.remove(&n);
                }
            }
            Chunk::Bits(b) => b[i as usize / 64] &= !(1 << (i % 64)),
            Chunk::All => {}
        }
    }

    pub fn contains(&self, xid: u64) -> bool {
        let i = (xid % IDS) as u16;
        match self.0.get(&(xid / IDS)) {
            None => false,
            Some(Chunk::Few(l)) => l.binary_search(&i).is_ok(),
            Some(Chunk::Bits(b)) => b[i as usize / 64] >> (i % 64) & 1 != 0,
            Some(Chunk::All) => true,
        }
    }

    /// The first one from `xid` on.
    pub fn next_from(&self, xid: u64) -> Option<u64> {
        self.0.range(xid / IDS..).find_map(|(&n, c)| {
            let from = if n == xid / IDS { xid % IDS } else { 0 };
            let i = match c {
                Chunk::Few(l) => l.get(l.partition_point(|&i| (i as u64) < from)).map(|&i| i as u64),
                Chunk::Bits(b) => (from as usize / 64..WORDS).find_map(|w| {
                    let bits = if w == from as usize / 64 { b[w] & (u64::MAX << (from % 64)) } else { b[w] };
                    (bits != 0).then(|| w as u64 * 64 + bits.trailing_zeros() as u64)
                }),
                Chunk::All => Some(from),
            };
            i.map(|i| n * IDS + i)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Against a plain set: sparse, half full, full and mixed chunks, put in out of order and taken out.
    #[test]
    fn holds_what_a_set_holds() {
        let (mut a, mut s) = (Aborted::default(), BTreeSet::new());
        let mut r = 7u64;
        let mut rnd = |n: u64| {
            r = r.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (r >> 33) % n
        };
        for x in 0..40_000u64 {
            let put = match x / IDS {
                0 => x % 97 == 0,
                1 => x % 2 == 0,
                2 | 3 => true,
                4 => false,
                _ => rnd(5) != 0,
            };
            // (Some later than ids after them, as transactions end.)
            let y = if x > 50 && rnd(3) == 0 { x - rnd(50) } else { x };
            if put {
                a.insert(y);
                s.insert(y);
            }
            if rnd(40) == 0 {
                let y = rnd(x + 1);
                a.remove(y);
                s.remove(&y);
            }
        }
        for x in 2 * IDS..4 * IDS {
            a.insert(x);
            s.insert(x);
        }
        assert!(matches!(a.0[&2], Chunk::All), "a full chunk takes no bits");
        a.remove(2 * IDS + 5);
        s.remove(&(2 * IDS + 5));
        for x in 0..41_000 {
            assert_eq!(a.contains(x), s.contains(&x), "{x}");
            assert_eq!(a.next_from(x), s.range(x..).next().copied(), "from {x}");
        }
        s.iter().for_each(|&x| a.remove(x));
        assert_eq!(a.next_from(0), None);
    }
}
