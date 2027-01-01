//! Tables of counts that forget. A limit by address, name or key counts in a table, which holds so many and no more. Whoever has many
//! addresses can fill it: then it's the counts that matter least that go, never all of them.

use crate::Share;
use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

/// Makes room for `key` in `counts` when it's new and there are `most` already, so it's always counted. `used` says how much of its
/// limit a count has used, on any scale that all of them share; `None`: its time is over. Those that are over go first, and if that
/// isn't enough the tenth that has used least. (So one near its limit goes only once nine in ten are nearer.)
pub fn room<K, V, Q>(counts: &mut HashMap<K, V>, key: &Q, most: usize, used: impl Fn(&V) -> Option<u64>)
where
    K: Hash + Eq + Borrow<Q>,
    Q: Hash + Eq + ?Sized,
{
    if counts.len() < most || counts.contains_key(key) {
        return;
    }
    counts.retain(|_, v| used(v).is_some());
    // (With only a few of them gone, the next new key would look through all again.)
    if counts.len() >= most - most / 10 {
        forget(counts, |_| true, used);
    }
}

/// The same for some of the keys: those whose time is over go, and the tenth that has used least.
pub fn forget<K, V>(counts: &mut HashMap<K, V>, of: impl Fn(&K) -> bool, used: impl Fn(&V) -> Option<u64>) {
    let mut all: Vec<u64> = counts.iter().filter(|(k, _)| of(k)).filter_map(|(_, v)| used(v)).collect();
    if all.is_empty() {
        // The time of the last of them ran out just now.
        return counts.retain(|k, _| !of(k));
    }
    let last = all.len() / 10;
    let (_, &mut cut, _) = all.select_nth_unstable(last);
    // (Of those that used as much as the last one to go, as many as are still to go, whichever they are.)
    let mut equal = last + 1 - all.iter().filter(|u| **u < cut).count();
    counts.retain(|k, v| match used(v).map(|u| u.cmp(&cut)) {
        _ if !of(k) => true,
        None | Some(std::cmp::Ordering::Less) => false,
        Some(std::cmp::Ordering::Equal) if equal > 0 => {
            equal -= 1;
            false
        }
        _ => true,
    });
}

/// So many connections are next to nothing, for [`crate::Budget::of_parts`]: who holds no more may have one while the node has any, and
/// who holds up to sixteen times as many goes on until three quarters of it are taken.
pub const FEW: usize = 64;

/// How many connections of one product a node with so much memory has, those too that only pass through it. One that does nothing takes up
/// to 12 KB (over TLS), so all of them take a thirtieth of it at most. One owner may have a quarter of them, up to 5,000: who holds much
/// gets no more once half of the node is taken, and it isn't to be one alone who takes that half.
pub fn connections(memory_mb: u64) -> Share {
    let node = usize::try_from(memory_mb).unwrap_or(usize::MAX).saturating_mul(8).div_ceil(3).clamp(2_000, 50_000);
    let owner = (node / 4).clamp(1_000, 5_000);
    Share { node, owner, database: owner }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Budget, Who};

    #[test]
    fn a_small_node_has_fewer_connections_and_they_take_little_of_it() {
        let of = |mb| (connections(mb).node, connections(mb).owner);
        assert_eq!([of(512), of(3_800), of(7_800), of(64_000)], [(2_000, 1_000), (10_134, 2_533), (20_800, 5_000), (50_000, 5_000)]);
        assert!([1_024, 3_800, 7_800, 15_900, 64_000].iter().all(|mb| connections(*mb).node as u64 * 12 <= mb * 1024 / 30));
    }

    /// (A database of roll mysql may have 1,000.)
    #[test]
    fn beside_two_owners_with_many_connections_a_third_has_enough() {
        for mb in [3_800, 7_800, 64_000] {
            let b = Budget::of_parts(connections(mb), FEW);
            let all_of = |owner: &str| std::iter::from_fn(|| b.take(&Who::new(owner, owner), 1).ok()).collect::<Vec<_>>();
            let many = ["a", "b"].map(all_of);
            assert_eq!(many.each_ref().map(Vec::len), [connections(mb).owner; 2]);
            let third = all_of("c");
            assert!(third.len() >= 1_000, "{} on a node of {mb} MB", third.len());
        }
    }

    #[test]
    fn what_is_over_goes_first_and_then_what_has_used_least() {
        let used = |v: &Option<u64>| *v;
        let mut m: HashMap<String, Option<u64>> = (0..100).map(|i| (i.to_string(), (i % 2 == 0).then_some(i))).collect();
        room(&mut m, "new", 101, used);
        room(&mut m, "7", 100, used);
        assert_eq!(m.len(), 100, "there is room, or it's in already");
        room(&mut m, "new", 100, used);
        assert!(m.len() == 50 && m.values().all(Option::is_some));
        room(&mut m, "new", 50, used);
        assert_eq!((m.len(), m.values().flatten().min()), (44, Some(&12)));
        // However many come once, who has used much stays, and there is always room for one more.
        let mut m = HashMap::from([("much".to_string(), Some(9))]);
        for i in 0..5_000 {
            room(&mut m, &i.to_string(), 100, used);
            m.insert(i.to_string(), Some(1));
            assert!(m.len() <= 100 && m.contains_key("much"));
        }
        // All alike: some go, not all.
        let most = m.len();
        room(&mut m, "new", most, |_| Some(1));
        assert!(m.len() < most && m.len() > most / 2);
        // Their time runs out while they're looked at.
        let asked = std::cell::Cell::new(0);
        let n = m.len();
        room(&mut m, "new", n, |_| (asked.replace(asked.get() + 1) < n).then_some(1));
        assert!(m.is_empty());
        let mut one = HashMap::from([(1, Some(1))]);
        room(&mut one, &2, 1, used);
        assert!(one.is_empty());
    }
}
