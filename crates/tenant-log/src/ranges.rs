//! Sets of segment numbers. They are runs mostly, so a million of them is a few pairs.

use serde::{Deserialize, Serialize};

/// First and last of each run, in order, with something missing between two.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ranges(Vec<(u64, u64)>);

impl Ranges {
    pub fn add(&mut self, from: u64, to: u64) {
        let i = self.0.partition_point(|r| r.1 + 1 < from);
        let j = i + self.0[i..].partition_point(|r| r.0 <= to + 1);
        if i == j {
            self.0.insert(i, (from, to));
        } else {
            let run = (self.0[i].0.min(from), self.0[j - 1].1.max(to));
            self.0.splice(i..j, [run]);
        }
    }

    pub fn extend(&mut self, other: &Ranges) {
        for (a, b) in &other.0 {
            self.add(*a, *b);
        }
    }

    pub fn contains(&self, n: u64) -> bool {
        self.0.get(self.0.partition_point(|r| r.1 < n)).is_some_and(|r| r.0 <= n)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> u64 {
        self.0.iter().map(|r| r.1 - r.0 + 1).sum()
    }

    pub fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        self.0.iter().flat_map(|r| r.0..=r.1)
    }

    pub fn into_numbers(self) -> impl Iterator<Item = u64> + Send + 'static {
        self.0.into_iter().flat_map(|r| r.0..=r.1)
    }

    /// The first that isn't before `n`.
    pub fn next(&self, n: u64) -> Option<u64> {
        self.0.get(self.0.partition_point(|r| r.1 < n)).map(|r| r.0.max(n))
    }

    pub fn last(&self) -> Option<u64> {
        self.0.last().map(|r| r.1)
    }

    /// Those after `n`.
    pub fn after(&self, n: u64) -> Ranges {
        Ranges(self.0.iter().filter(|r| r.1 > n).map(|r| (r.0.max(n + 1), r.1)).collect())
    }

    pub fn without(&self, other: &Ranges) -> Ranges {
        let mut out = Vec::new();
        for &(mut a, b) in &self.0 {
            for &(x, y) in &other.0[other.0.partition_point(|r| r.1 < a)..] {
                if x > b {
                    break;
                }
                if x > a {
                    out.push((a, x - 1));
                }
                a = y + 1;
            }
            if a <= b {
                out.push((a, b));
            }
        }
        Ranges(out)
    }

    pub fn both(&self, other: &Ranges) -> Ranges {
        self.without(&self.without(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng;
    use std::collections::BTreeSet;

    #[test]
    fn they_are_sets() {
        let mut rng = rand::thread_rng();
        for _ in 0..500 {
            let mut some = || {
                let (mut r, mut s) = (Ranges::default(), BTreeSet::new());
                for _ in 0..rng.gen_range(0..12) {
                    let from = rng.gen_range(1..60);
                    let to = from + rng.gen_range(0..8);
                    r.add(from, to);
                    s.extend(from..=to);
                }
                (r, s)
            };
            let ((a, x), (b, y)) = (some(), some());
            let is = |r: &Ranges, s: Vec<u64>| {
                assert_eq!(r.iter().collect::<Vec<_>>(), s);
                assert!(r.len() == s.len() as u64 && r.is_empty() == s.is_empty() && r.0.windows(2).all(|w| w[0].1 + 1 < w[1].0), "{r:?}");
            };
            is(&a, x.iter().copied().collect());
            is(&a.without(&b), x.difference(&y).copied().collect());
            is(&a.both(&b), x.intersection(&y).copied().collect());
            is(&a.after(30), x.iter().copied().filter(|n| *n > 30).collect());
            let mut both = a.clone();
            both.extend(&b);
            is(&both, x.union(&y).copied().collect());
            assert!((0..80).all(|n| a.contains(n) == x.contains(&n) && a.next(n) == x.range(n..).next().copied()));
            assert_eq!(a.last(), x.last().copied());
        }
    }
}
