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
