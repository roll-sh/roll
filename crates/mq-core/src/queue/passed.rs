//! Publishes that another node passes on to a queue's owner. If that one dies before it has answered,
//! nobody knows whether it had stored them, and they're sent once more to the next owner. So each
//! carries a number, which is stored behind the message, and an owner knows a repeat by it.
//!
//! In doubt a message is stored twice, never dropped: numbers are forgotten when there are too many.

use bytes::{Buf, BufMut, Bytes, BytesMut};
use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::time::Instant;

/// The only kind of mark there is behind a message so far.
const NUMBER: u8 = 1;
/// How many numbers a queue keeps.
const KEEPS: usize = 256 << 10;
/// How many all queues of a node keep (about 64 bytes each, reckoned); beyond that a queue keeps its
/// latest.
const ALL_KEEP: usize = 1 << 20;
const LATEST: usize = 1024;
/// A sender that has said nothing for this long is forgotten.
const SILENT: Duration = Duration::from_secs(600);

static KEPT: AtomicUsize = AtomicUsize::new(0);

/// Which publish it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Number {
    /// Whoever passes it on.
    pub from: u64,
    /// Counted there. A repeat has the same.
    pub n: u64,
    /// All before this one have been answered: they were stored or refused, and never come again.
    pub open: u64,
}

/// A publish that was passed on, on its way to being stored.
#[derive(Clone)]
pub struct Passed {
    pub number: Number,
    /// Lives until nobody can send it again.
    pub held: Option<Arc<dyn Any + Send + Sync>>,
    /// The version of the metadata that whoever passes it on goes by.
    pub seen: u64,
    /// The generation of the delayed exchange it's for, as they know it. (Empty for a queue.)
    pub generation: String,
}

impl Number {
    /// Behind a message, where whoever doesn't know it doesn't look.
    pub(crate) fn encode(&self, out: &mut BytesMut) {
        out.put_u8(NUMBER);
        out.put_u64(self.from);
        out.put_u64(self.n);
        out.put_u64(self.open);
    }

    /// What's behind a message, if it's this.
    pub(crate) fn decode(rest: &mut Bytes) -> Option<Number> {
        if rest.len() < 25 || rest[0] != NUMBER {
            return None;
        }
        rest.advance(1);
        Some(Number { from: rest.get_u64(), n: rest.get_u64(), open: rest.get_u64() })
    }

    /// That of the `i`th message of a batch.
    pub(crate) fn plus(self, i: usize) -> Number {
        Number { n: self.n + i as u64, ..self }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Known {
    New,
    /// It's in the queue, or was, as this seq.
    Stored(u64),
    /// A copy that's late: its sender has heard an answer already. That only holds as long as nothing but
    /// the answer to a publish that was stored or refused closes its number ([`Number::open`]).
    Answered,
}

struct Sender {
    open: u64,
    /// Number → seq. A queue that starts goes on after its highest live seq, so one here can be a newer
    /// message's, too. Then one number too many is taken back, or a repeat waits for that one's write.
    stored: BTreeMap<u64, u64>,
    heard: Instant,
}

/// The numbers an owner has stored.
pub(crate) struct Numbers {
    senders: HashMap<u64, Sender>,
    /// As they were stored. (Some may be gone already.)
    order: VecDeque<(u64, u64)>,
    len: usize,
    swept: Instant,
}

impl Numbers {
    pub(crate) fn new() -> Self {
        Numbers { senders: HashMap::new(), order: VecDeque::new(), len: 0, swept: Instant::now() }
    }

    fn count(&mut self, added: usize, gone: usize) {
        self.len = self.len + added - gone;
        KEPT.fetch_add(added, Ordering::Relaxed);
        KEPT.fetch_sub(gone, Ordering::Relaxed);
    }

    /// Whether this one is here already.
    pub(crate) fn look(&mut self, number: Number) -> Known {
        let now = Instant::now();
        if now.duration_since(self.swept) > SILENT / 10 {
            self.swept = now;
            let before = self.len;
            self.senders.retain(|_, s| now.duration_since(s.heard) < SILENT);
            let left = self.senders.values().map(|s| s.stored.len()).sum::<usize>();
            self.count(0, before - left);
        }
        let s = self.senders.entry(number.from).or_insert_with(|| Sender { open: 0, stored: BTreeMap::new(), heard: now });
        s.heard = now;
        let mut gone = 0;
        if number.open > s.open {
            s.open = number.open;
            let kept = s.stored.split_off(&number.open);
            gone = std::mem::replace(&mut s.stored, kept).len();
        }
        let known = match s.stored.get(&number.n) {
            Some(seq) => Known::Stored(*seq),
            None if number.n < s.open => Known::Answered,
            None => Known::New,
        };
        self.count(0, gone);
        known
    }

    /// It's stored as `seq`, or about to be.
    pub(crate) fn store(&mut self, number: Number, seq: u64) {
        self.look(number);
        let Some(s) = self.senders.get_mut(&number.from) else { return };
        if s.stored.insert(number.n, seq).is_none() {
            self.count(1, 0);
        }
        self.order.push_back((number.from, number.n));
        while self.len > KEEPS || self.len > LATEST && KEPT.load(Ordering::Relaxed) > ALL_KEEP {
            let Some((from, n)) = self.order.pop_front() else { break };
            if self.senders.get_mut(&from).is_some_and(|s| s.stored.remove(&n).is_some()) {
                self.count(0, 1);
            }
        }
        if self.order.len() > 2 * self.len + LATEST {
            let senders = &self.senders;
            self.order.retain(|(from, n)| senders.get(from).is_some_and(|s| s.stored.contains_key(n)));
        }
    }

    /// These weren't stored after all: they may come again.
    pub(crate) fn take_back(&mut self, seqs: &HashSet<u64>) {
        let before = self.len;
        for s in self.senders.values_mut() {
            s.stored.retain(|_, seq| !seqs.contains(seq));
        }
        let left = self.senders.values().map(|s| s.stored.len()).sum::<usize>();
        self.count(0, before - left);
    }
}

impl Drop for Numbers {
    fn drop(&mut self) {
        self.count(0, self.len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(from: u64, n: u64, open: u64) -> Number {
        Number { from, n, open }
    }

    #[test]
    fn a_repeat_is_known_until_it_was_answered() {
        let mut all = Numbers::new();
        for n in 0..10 {
            assert_eq!(all.look(number(7, n, 0)), Known::New);
            all.store(number(7, n, 0), 100 + n);
        }
        assert_eq!(all.look(number(7, 3, 0)), Known::Stored(103));
        assert_eq!(all.look(number(8, 3, 0)), Known::New, "somebody else's");
        // Up to 5 all are answered.
        assert_eq!(all.look(number(7, 10, 5)), Known::New);
        assert_eq!((all.len, all.look(number(7, 5, 5))), (5, Known::Stored(105)));
        assert_eq!(all.look(number(7, 3, 0)), Known::Answered, "a copy that was late");
        // 6 wasn't stored after all.
        all.take_back(&HashSet::from([106]));
        assert_eq!((all.len, all.look(number(7, 6, 5))), (4, Known::New));
    }

    #[test]
    fn no_more_than_so_many_are_kept() {
        let mut all = Numbers::new();
        for n in 0..KEEPS as u64 + 10 {
            all.store(number(n % 3, n, 0), n);
        }
        assert_eq!(all.len, KEEPS);
        assert_eq!(all.look(number(0, 9, 0)), Known::New, "the oldest go first");
        assert_eq!(all.look(number(1, 10, 0)), Known::Stored(10));
        // Answered ones leave nothing behind.
        for n in 0..100_000 {
            all.store(number(9, n, n), n);
        }
        assert!(all.order.len() <= 2 * all.len + LATEST);
    }

    #[test]
    fn a_number_is_read_back() {
        let mut b = BytesMut::new();
        number(1, 2, 3).encode(&mut b);
        assert_eq!(Number::decode(&mut b.clone().freeze()), Some(number(1, 2, 3)));
        assert_eq!(Number::decode(&mut b.freeze().slice(..24)), None);
        assert_eq!(Number::decode(&mut Bytes::from_static(&[2; 40])), None);
    }
}
