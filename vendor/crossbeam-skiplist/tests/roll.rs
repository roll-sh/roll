//! roll: `RefEntry::mark_removed`, the drop's port of upstream #1344 and `RefRange`'s fix
//! (#1217) under concurrent writers, removers and readers, as pg-engine's commits use them: a
//! key's versions sort newest first, a writer inserts a new version and marks the one after it
//! removed, reached by `next`, at any height. Every surviving key is read back, and every value is
//! freed once the list and its collector are gone (a collector of its own, dropped before the
//! count, as upstream's tests/drop.rs does: its deferred destructors all run then).

use std::collections::BTreeSet;
use std::ops::Bound;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::Mutex;

use crossbeam_epoch::Collector;
use crossbeam_skiplist::SkipList;

static LIVE: AtomicI64 = AtomicI64::new(0);
/// The keys of the values alive: what the assertion names if any is never freed.
static ALIVE: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

/// A value that counts itself, and names the key it was inserted under.
struct Counted(u64);

impl Counted {
    fn new(k: u64) -> Self {
        LIVE.fetch_add(1, Ordering::SeqCst);
        ALIVE.lock().unwrap().insert(k);
        Counted(k)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        ALIVE.lock().unwrap().remove(&self.0);
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Version `v` of user key `u`: newer versions sort first, as pg-engine's `MemKey`s do.
fn key(u: u32, v: u32) -> u64 {
    (u64::from(u) << 32) | u64::from(u32::MAX - v)
}

fn user(k: u64) -> u32 {
    (k >> 32) as u32
}

#[cfg(not(miri))]
const ROUNDS: u32 = 20_000;
#[cfg(miri)]
const ROUNDS: u32 = 60;
const THREADS: u32 = 8;
const USERS: u32 = 6;
#[cfg(not(miri))]
const TAIL: u32 = 500;
#[cfg(miri)]
const TAIL: u32 = 40;

#[test]
fn marks_under_concurrent_writes_removes_and_scans() {
    {
        let collector = Collector::new();
        let list: SkipList<u64, Counted> = SkipList::new(collector.clone());
        let version = AtomicU32::new(1);
        let inserted = Mutex::new(BTreeSet::new());
        let removed = Mutex::new(BTreeSet::new());
        let marked = AtomicU32::new(0);
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let (list, collector, version, inserted, removed, marked) = (&list, &collector, &version, &inserted, &removed, &marked);
                s.spawn(move || {
                    let handle = collector.register();
                    let mut seed = 0x9E37_79B9u32.wrapping_mul(t + 1);
                    let mut rand = move || {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        seed
                    };
                    let (mut ins, mut rem) = (vec![], vec![]);
                    for _ in 0..ROUNDS {
                        let guard = &handle.pin();
                        let u = rand() % USERS;
                        match rand() % 8 {
                            // (A commit: a new version, a version after it marked, as a hot chain trims.)
                            0..=3 => {
                                let k = key(u, version.fetch_add(1, Ordering::Relaxed));
                                let e = list.insert(k, Counted::new(k), guard);
                                ins.push(k);
                                let mut cur = e.next(guard);
                                e.release(guard);
                                for _ in 0..4 {
                                    let Some(n) = cur.take() else { break };
                                    if user(*n.key()) != u {
                                        n.release(guard);
                                        break;
                                    }
                                    if n.mark_removed() {
                                        rem.push(*n.key());
                                        marked.fetch_add(1, Ordering::Relaxed);
                                        n.release(guard);
                                        break;
                                    }
                                    cur = n.next(guard);
                                    n.release(guard);
                                }
                                if let Some(n) = cur {
                                    n.release(guard);
                                }
                            }
                            // (Another remover: the key's oldest version, with its search.)
                            4 => {
                                let mut r = list.ref_range(key(u, u32::MAX)..=key(u, 0));
                                if let Some(e) = r.next_back(guard) {
                                    if e.remove(guard) {
                                        rem.push(*e.key());
                                    }
                                    e.release(guard);
                                }
                                r.drop_impl(guard);
                            }
                            // (A range of the key's versions, `RefRange` stepping, or a scan of
                            // everything: in order, each value its own key's.)
                            5 | 6 => {
                                let mut last = None;
                                if rand() % 2 == 0 {
                                    let mut r = list.ref_range(key(u, u32::MAX)..=key(u, 0));
                                    for _ in 0..64 {
                                        let Some(e) = r.next(guard) else { break };
                                        assert_eq!(e.value().0, *e.key());
                                        assert!(last < Some(*e.key()));
                                        last = Some(*e.key());
                                        e.release(guard);
                                    }
                                    r.drop_impl(guard);
                                } else {
                                    for e in list.iter(guard).take(256) {
                                        assert_eq!(e.value().0, *e.key());
                                        assert!(last < Some(*e.key()));
                                        last = Some(*e.key());
                                    }
                                }
                            }
                            // (A point read of the newest version.)
                            _ => {
                                if let Some(e) = list.lower_bound(Bound::Included(&key(u, u32::MAX)), guard) {
                                    assert_eq!(e.value().0, *e.key());
                                }
                            }
                        }
                    }
                    inserted.lock().unwrap().extend(ins);
                    removed.lock().unwrap().extend(rem);
                });
            }
        });
        assert!(marked.load(Ordering::Relaxed) > 0, "no version marked");
        let inserted = inserted.into_inner().unwrap();
        let removed = removed.into_inner().unwrap();
        assert!(removed.is_subset(&inserted));
        let mut want: BTreeSet<u64> = inserted.difference(&removed).copied().collect();
        let handle = collector.register();
        {
            let guard = &handle.pin();
            let got: Vec<u64> = list
                .iter(guard)
                .map(|e| {
                    assert_eq!(e.value().0, *e.key());
                    *e.key()
                })
                .collect();
            assert_eq!(got, want.iter().copied().collect::<Vec<_>>(), "the surviving keys");
            assert_eq!(list.len(), want.len());
            // (Keys trimmed and never searched again, as a memtable's keys a commit trims once:
            // each key's two versions in, the first marked, keys after it written first so no
            // search passes the marked ones. An iteration then unlinks them at level 0 only; a
            // tall one stays linked above, and only the drop's every-level walk frees it.)
            for u in (USERS..USERS + TAIL).rev() {
                let (a, b) = (key(u, 1), key(u, 2));
                list.insert(a, Counted::new(a), guard).release(guard);
                let e = list.insert(b, Counted::new(b), guard);
                let n = e.next(guard).unwrap();
                e.release(guard);
                assert_eq!(*n.key(), a);
                assert!(n.mark_removed());
                n.release(guard);
                want.insert(b);
            }
            let got: Vec<u64> = list.iter(guard).map(|e| *e.key()).collect();
            assert_eq!(got, want.into_iter().collect::<Vec<_>>(), "the surviving keys, with the tail");
        }
        drop(handle);
        drop(list);
        drop(collector);
    }
    let left: Vec<(u32, u32)> = ALIVE.lock().unwrap().iter().map(|&k| (user(k), u32::MAX - k as u32)).collect();
    assert_eq!(LIVE.load(Ordering::SeqCst), 0, "values never freed (user, version): {left:?}");
}

/// roll: the searches' "last bigger" (a node that ended the level above isn't compared again
/// below) against a `BTreeMap` ordered by `[u8]::cmp`, one thread: byte keys sharing prefixes of
/// every length up to past 40 (keys inline and spilled in pg-engine's `MemKey`), tails with zero
/// bytes ("ab" / "ab\0"), inserts and removes interleaved; every `get`, `lower_bound`,
/// `upper_bound`, `range` (both ways) and `insert` as the model has it.
#[test]
fn searches_read_as_a_sorted_map() {
    use crossbeam_skiplist::SkipMap;
    use std::collections::BTreeMap;
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut rnd = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let base: Vec<u8> = (0..48u8).map(|i| 0x20 + i).collect();
    let key = |rnd: &mut dyn FnMut(u64) -> u64| {
        let p = rnd(49) as usize;
        let mut k = base[..p].to_vec();
        for _ in 0..rnd(5) {
            k.push([0u8, 1, 0x20, 0x7f, 0xff][rnd(5) as usize]);
        }
        k
    };
    let bound = |rnd: &mut dyn FnMut(u64) -> u64, k: Vec<u8>| match rnd(3) {
        0 => Bound::Included(k),
        1 => Bound::Excluded(k),
        _ => Bound::Unbounded,
    };
    fn as_ref(b: &Bound<Vec<u8>>) -> Bound<&[u8]> {
        match b {
            Bound::Included(k) => Bound::Included(k.as_slice()),
            Bound::Excluded(k) => Bound::Excluded(k.as_slice()),
            Bound::Unbounded => Bound::Unbounded,
        }
    }
    let (mut checks, mut found) = (0u64, 0u64);
    for _ in 0..4 {
        let map: SkipMap<Vec<u8>, u32> = SkipMap::new();
        let mut model: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
        for step in 0..12_000u32 {
            let k = key(&mut rnd);
            if rnd(5) == 0 {
                assert_eq!(map.remove(k.as_slice()).map(|e| *e.value()), model.remove(&k), "remove {k:?}");
            } else {
                assert_eq!(map.insert(k.clone(), step).key(), &k);
                model.insert(k, step);
            }
            if step % 4 != 0 {
                continue;
            }
            let q = key(&mut rnd);
            assert_eq!(map.get(q.as_slice()).map(|e| *e.value()), model.get(&q).copied(), "get {q:?}");
            found += model.contains_key(&q) as u64;
            let b = bound(&mut rnd, q.clone());
            let lo = model.range::<[u8], _>((as_ref(&b), Bound::Unbounded)).next().map(|(k, _)| k.clone());
            assert_eq!(map.lower_bound(as_ref(&b)).map(|e| e.key().clone()), lo, "lower_bound {b:?}");
            let hi = model.range::<[u8], _>((Bound::Unbounded, as_ref(&b))).next_back().map(|(k, _)| k.clone());
            assert_eq!(map.upper_bound(as_ref(&b)).map(|e| e.key().clone()), hi, "upper_bound {b:?}");
            let k2 = key(&mut rnd);
            let (b1, b2) = (b, bound(&mut rnd, k2));
            // (Bounds `BTreeMap::range` refuses: start past end, or both excluded at one key.)
            if matches!((&b1, &b2), (Bound::Included(a) | Bound::Excluded(a), Bound::Included(e) | Bound::Excluded(e)) if a > e)
                || matches!((&b1, &b2), (Bound::Excluded(a), Bound::Excluded(e)) if a == e)
            {
                continue;
            }
            let want: Vec<Vec<u8>> = model.range::<[u8], _>((as_ref(&b1), as_ref(&b2))).take(20).map(|(k, _)| k.clone()).collect();
            let got: Vec<Vec<u8>> = map.range::<[u8], _>((as_ref(&b1), as_ref(&b2))).take(20).map(|e| e.key().clone()).collect();
            assert_eq!(got, want, "range {b1:?} {b2:?}");
            let want: Vec<Vec<u8>> = model.range::<[u8], _>((as_ref(&b1), as_ref(&b2))).rev().take(20).map(|(k, _)| k.clone()).collect();
            let got: Vec<Vec<u8>> = map.range::<[u8], _>((as_ref(&b1), as_ref(&b2))).rev().take(20).map(|e| e.key().clone()).collect();
            assert_eq!(got, want, "range back {b1:?} {b2:?}");
            checks += 1;
        }
        assert!(map.iter().map(|e| e.key().clone()).eq(model.keys().cloned()));
    }
    assert!(checks > 8_000 && found > 1_000, "{checks} range checks, {found} keys found");
}

/// Interleaved runs with gaps, backfills, replacements, marks and unlinks.
/// A hint can be stale, equal, ahead or from another stream at each step.
#[test]
fn insert_hints_preserve_order() {
    use crossbeam_skiplist::map::HintedMap;
    let map = HintedMap::<u64, u64>::default();
    let mut model = std::collections::BTreeMap::new();
    for round in 0..TAIL as u64 {
        for stream in 0..6 {
            let k = (stream << 32) + 2 * round;
            let slot = (stream % 4) as usize;
            for x in [k, k.saturating_sub(5), k] {
                map.insert_hinted(slot, x, round);
                model.insert(x, round);
            }
            if round % 7 == 0 {
                assert!(map.get(&k).unwrap().mark_removed());
                model.remove(&k);
            } else if round % 11 == 0 {
                assert!(map.remove(&k).is_some());
                model.remove(&k);
            }
        }
        if round % 53 == 0 {
            assert!(map.iter().map(|e| (*e.key(), *e.value())).eq(model.iter().map(|(&k, &v)| (k, v))));
        }
    }
    assert!(map.iter().map(|e| (*e.key(), *e.value())).eq(model));
}

#[test]
fn racing_hint_replacements_and_removals() {
    use crossbeam_skiplist::map::HintedMap;
    let map = HintedMap::<u64, u64>::default();
    std::thread::scope(|s| {
        for t in 0..THREADS {
            let map = &map;
            s.spawn(move || {
                for i in 0..ROUNDS {
                    let k = u64::from(i * THREADS + t);
                    let e = map.insert_hinted((t % 2) as usize, k, !k);
                    match k % 3 {
                        0 => assert!(e.mark_removed()),
                        1 => assert!(map.remove(&k).is_some()),
                        _ => assert_eq!(*map.get(&k).unwrap().value(), !k),
                    }
                }
            });
        }
    });
    let keep = (0..u64::from(ROUNDS * THREADS)).filter(|k| k % 3 == 2);
    assert!(map.iter().map(|e| (*e.key(), *e.value())).eq(keep.map(|k| (k, !k))));
}
