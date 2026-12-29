//! [`budget::line`]'s rule in virtual time: made-up statements on the real budget, its queue and the real line. How many are
//! answered must not get less, nor how long it takes much longer. What they need and how long they compute was measured (roll mysql, 28 Dec 2026, a node of 512 MB,
//! 96 for a database); what a place does with its memory is `mysql-engine/src/exec/place.rs`, here in a few lines.
//!
//! Row locks are in it one for each statement at most, in the order they are asked for; not in it is what sessions and transactions keep.
//! The processors are four, shared evenly.

use budget::line::{InMiddle, InQueue, Line, NEXT, Refused};
use budget::{Budget, Full, Hold, Share, Spares, Who};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

const MB: f64 = (1 << 20) as f64;
const STEP: f64 = 0.01;
/// So many seconds one place is waited for in the queue, all of them, and in the middle.
const ONE: f64 = 30.0;
/// For places, and in the middle, if its transaction has locks.
const WITH_LOCKS: (f64, f64) = (10.0, 0.7);
const NO_LOCKS: usize = usize::MAX;
const IN_ALL: f64 = 40.0;
const MIDDLE: f64 = 10.0;

/// In MB and seconds: its text, what it needs until it can't begin again, and what its trigger needs then; how long it computes
/// for either, and sleeps in the end; below 0, it wants its row then, with all it has.
#[derive(Clone, Copy)]
struct Kind(f64, f64, f64, f64, f64, f64);

/// `INSERT … SELECT` with a list of 5,000 numbers and a trigger with one of 60,000; with 1,000 and 100,000.
const SMALL: Kind = Kind(0.03, 2.4, 22.0, 0.05, 0.3, 0.1);
const SMALL_100: Kind = Kind(0.01, 0.5, 32.5, 0.02, 0.5, 0.1);
/// With 1,000 and 20,000.
const QUICK: Kind = Kind(0.01, 0.5, 9.6, 0.01, 0.15, 0.1);
/// Its trigger is compiled already.
const COMPILED: Kind = Kind(0.03, 2.4, 0.6, 0.05, 0.02, 0.1);
/// Two large lists, one of them in the trigger: 80,000 and 85,000; 40,000 and 60,000.
const TWO: Kind = Kind(0.5, 38.0, 37.0, 1.0, 1.0, 0.1);
const MID: Kind = Kind(0.25, 19.0, 26.0, 0.5, 0.8, 0.1);
/// A sort of long rows on a slow machine; one that needs 20 MB; and one that has 85 MB and wants a row then.
const SORTS: Kind = Kind(0.0, 3.3, 0.0, 0.29, 0.0, 0.0);
/// One of many that have their memory at once, share the processors and are through at the same moment, on a very slow machine.
const TOGETHER: Kind = Kind(0.0, 3.1, 0.0, 0.01, 0.0, 3.2);
const TWENTY: Kind = Kind(0.0, 20.0, 0.0, 0.4, 0.0, 0.0);
const WANTS: Kind = Kind(0.0, 85.0, 0.0, 0.3, 0.0, -1.0);
/// A transaction's statement with 80,000 numbers; an UPDATE with 50,000, and one with none.
const WRITES: Kind = Kind(0.0, 38.0, 0.0, 0.4, 0.0, 0.1);
const UPDATES: Kind = Kind(0.0, 24.0, 0.0, 0.25, 0.0, -1.0);
const SHORT: Kind = Kind(0.0, 0.0, 0.0, 0.001, 0.0, -1.0);
/// A SELECT with a list of so many thousand.
const fn list(n: f64) -> Kind {
    Kind(n * 0.0068, n * 0.482, 0.0, n / 185.0, 0.0, 0.0)
}

enum Does<'a> {
    Comes(f64),
    /// Its own need, or its trigger's: how far it is.
    Computes(bool, f64),
    Queues { got: Pin<Box<dyn Future<Output = Result<Hold, Full>> + 'a>>, waits: InQueue<'a>, since: f64, looks: f64 },
    Middle(f64),
    Sleeps(f64),
    /// Its row, to begin with or in the end.
    Wants(bool),
    Over(bool),
}

struct Statement<'a> {
    kind: Kind,
    database: usize,
    who: Who,
    does: Does<'a>,
    has: Hold,
    kept: Option<Hold>,
    waits: Option<InMiddle<'a>>,
    since: f64,
    lacks: usize,
    tries: u32,
    waited: f64,
    /// When it came, until it's counted.
    came: Option<f64>,
    has_locks: bool,
    row: usize,
}

impl Statement<'_> {
    fn holds(&self) -> usize {
        self.has.size() + self.kept.as_ref().map_or(0, Hold::size)
    }

    /// `n` in all: of what is kept for it, and then of what everybody has. As `Place::take`.
    fn grow(&mut self, n: usize, can_begin_again: bool) -> bool {
        let more = n.saturating_sub(self.has.size());
        if self.kept.is_none() && can_begin_again && self.has.goes_past(n) {
            return false;
        }
        let part = self.kept.as_mut().map(|k| k.split(more));
        if self.has.grow(more - part.as_ref().map_or(0, Hold::size)).is_err() {
            if let (Some(k), Some(part)) = (&mut self.kept, part) {
                k.join(part);
            }
            return false;
        }
        part.into_iter().for_each(|p| self.has.join(p));
        true
    }

    fn is_over(&mut self, answered: bool) {
        self.does = Does::Over(answered);
        self.waits = None;
        self.kept = None;
        self.has.shrink_to(0);
    }
}

/// Who keeps definitions that are all in use.
struct Used;

impl Spares for Used {
    fn give_up(&self, _: usize) -> usize {
        0
    }

    fn idle(&self) -> usize {
        0
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn about(&mut self, n: f64, by: f64) -> f64 {
        n * (1.0 - by + 2.0 * by * self.next())
    }
}

/// So many MB others hold, and when they are gone; and in how many databases how many connections say what at one moment.
struct Case {
    name: &'static str,
    others: (usize, f64),
    /// What they hold is definitions that are all in use.
    definitions: bool,
    says: &'static [(Kind, usize, usize)],
    /// The kinds from this one on lock their row before anything else; they come half a second after those that don't.
    locks: usize,
    /// Of so many: of each kind the first has the first one, and so on.
    rows: usize,
    /// Held by no statement all the while, in the first database: a compiled trigger in use, or what sessions keep.
    spare: usize,
    /// Each connection says it again and again for so many seconds.
    again: f64,
    /// So many are answered on average, and the last one after so many seconds at most: of those who ask again whoever takes
    /// longest, answered or refused.
    least: f64,
    within: f64,
}

fn mb(n: f64) -> usize {
    (n * MB) as usize
}

/// How many were answered, and how long the last one took, or whoever took longest.
async fn run(case: &Case, seed: u64) -> (usize, f64) {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    (0..5).for_each(|_| _ = random.next());
    let node = Budget::new(Share { node: 512 << 20, owner: 128 << 20, database: 96 << 20 });
    let lines: Vec<Line> = (0..10).map(|_| Line::default()).collect();
    let keeper: Arc<dyn Spares> = Arc::new(Used);
    let mut others: Vec<(Hold, f64)> = (0..case.others.0 / 7).map(|n| {
        let name = format!("other {n}");
        let mut hold = node.nothing(&Who::new(&name, &name));
        if case.definitions {
            hold.keeps_spares(Arc::downgrade(&keeper));
            hold = hold.spare();
        }
        hold.grow(7 << 20).unwrap();
        (hold, case.others.1 * (0.5 + random.next() / 2.0))
    }).collect();
    let who = |d: usize| Who::new(&format!("d{d}"), &format!("d{d}"));
    let spare = node.take(&who(0), case.spare << 20).unwrap();
    let mut all: Vec<Statement<'_>> = vec![];
    for (of, &(k, databases, each)) in case.says.iter().enumerate() {
        for (n, database) in (0..databases).flat_map(|d| (0..each).map(move |_| d)).enumerate() {
            let kind = Kind(k.0, random.about(k.1, 0.05), random.about(k.2, 0.05), random.about(k.3, 0.4), random.about(k.4, 0.4), k.5);
            let who = who(database);
            all.push(Statement { kind, database, has: node.nothing(&who), who, does: Does::Comes(random.next() * 0.05 + if of >= case.locks && of > 0 { 0.5 } else { 0.0 }), has_locks: of >= case.locks, row: n % case.rows, kept: None, waits: None, since: 0.0, lacks: 0, tries: 0, waited: 0.0, came: None });
        }
    }
    // Of each row who has it, and then who wants it. (The first time those with locks have asked for it already.)
    let mut rows: Vec<VecDeque<usize>> = vec![VecDeque::new(); case.rows];
    all.iter().enumerate().filter(|(_, s)| s.has_locks).for_each(|(i, s)| rows[s.row].push_back(i));
    let (began, mut t, mut last, mut answered) = (Instant::now(), 0.0, 0.0f64, 0);
    while all.iter().any(|s| s.came.is_some() || !matches!(s.does, Does::Over(_))) {
        assert!(t < 200.0, "{}: somebody is left over", case.name);
        others.retain(|o| case.others.1 == 0.0 || o.1 > t);
        let busy = all.iter().filter(|s| matches!(s.does, Does::Computes(..))).count();
        let rate = (4.0 / busy.max(1) as f64).min(1.0);
        let mut order: Vec<usize> = (0..all.len()).collect();
        (1..order.len()).rev().for_each(|i| order.swap(i, (random.next() * (i + 1) as f64) as usize));
        for (i, s) in all.iter_mut().enumerate() {
            if let (Does::Over(ok), Some(came)) = (&s.does, s.came) {
                rows[s.row].retain(|q| *q != i);
                answered += usize::from(*ok);
                s.came = None;
                if case.again > 0.0 {
                    last = last.max(t - came);
                } else if *ok {
                    last = t;
                }
                if t < case.again {
                    (s.does, s.tries, s.waited) = (Does::Comes(t), 0, 0.0);
                }
            }
        }
        for (i, s) in all.iter().enumerate().filter(|(_, s)| matches!(s.does, Does::Wants(_))) {
            if !rows[s.row].contains(&i) {
                rows[s.row].push_back(i);
            }
        }
        for i in order {
            let (database, has_locks) = (all[i].database, all[i].has_locks);
            let (one, in_all, middle) = if has_locks { let w = if rule() == "base" { 2.0 } else { WITH_LOCKS.0 }; (w, w, WITH_LOCKS.1) } else { (ONE, IN_ALL, MIDDLE) };
            let line = &lines[database];
            let theirs = all.iter().filter(|s| s.database == database).map(Statement::holds).sum::<usize>();
            let s = &mut all[i];
            let has_row = rows[s.row].front() == Some(&i);
            let is_wanted = has_row && rows[s.row].len() > 1;
            let Kind(text, own, trigger, first, second, sleeps) = s.kind;
            match &mut s.does {
                Does::Comes(at) if *at <= t => {
                    if s.has.grow(mb(text)).is_ok() {
                        s.came = Some(t);
                        s.does = if has_locks { Does::Wants(true) } else { Does::Computes(false, 0.0) };
                    }
                }
                Does::Computes(in_trigger, far) => {
                    let in_trigger = *in_trigger;
                    let (base, needs, takes) = if in_trigger { (text + own, trigger, second) } else { (text, own, first) };
                    let far = (*far + STEP * rate / takes.max(STEP)).min(1.0);
                    if s.grow(mb(base + needs * far), !in_trigger) {
                        s.does = match (far < 1.0, in_trigger || trigger == 0.0) {
                            (true, _) => Does::Computes(in_trigger, far),
                            (false, false) => Does::Computes(true, 0.0),
                            (false, true) => {
                                s.waits = None;
                                if sleeps < 0.0 { Does::Wants(false) } else { Does::Sleeps(t + sleeps) }
                            }
                        };
                    } else if in_trigger {
                        // It waits where it is, with what it has.
                        s.has.shrink_to(mb(base));
                        s.kept = None;
                        s.lacks = mb(needs * far);
                        let waits = s.waits.get_or_insert_with(|| {
                            s.since = t;
                            line.middle()
                        });
                        waits.was_refused(s.has.fits(s.lacks));
                        s.does = Does::Middle(t);
                    } else {
                        // Back to its text, and into the queue.
                        let before = s.holds();
                        s.has.shrink_to(mb(text));
                        s.kept = None;
                        s.tries += 1;
                        let (wanted, text) = (mb(needs * far), mb(text));
                        // (What is in use of the spare is held by no statement here.)
                        let all = (96usize << 20).saturating_sub(text + if database == 0 { spare.size() } else { 0 });
                        if all <= wanted || s.waited >= in_all {
                            s.is_over(false);
                            continue;
                        }
                        let refused = Refused { wanted, text, again: s.tries > 1, all, in_use: s.has.spare_in_use() };
                        let asks = line.asks(refused, &s.has, theirs - before + text);
                        let room = node.nothing(&s.who);
                        let until = tokio::time::Instant::now() + Duration::from_secs_f64((in_all - s.waited).min(one));
                        s.does = Does::Queues { waits: line.queue(text, asks), got: Box::pin(async move { room.wait_for_place(asks, until).await }), since: t, looks: t };
                    }
                }
                Does::Queues { got, waits, since, looks } => match got.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                    Poll::Ready(Ok(place)) => {
                        s.waited += t - *since;
                        waits.got(began + Duration::from_secs_f64(t));
                        s.kept = Some(place);
                        s.does = Does::Computes(false, 0.0);
                    }
                    Poll::Ready(Err(_)) => s.is_over(false),
                    Poll::Pending if t >= *looks => {
                        *looks = t + NEXT.as_secs_f64();
                        let at = |t| began + Duration::from_secs_f64(t);
                        if waits.goes(&s.has, theirs, at(t)) || is_wanted && match rule() { "base" => false, "since2" => t - *since > 2.0, "since1" => t - *since > 1.0, "since05" => t - *since > 0.5, _ => waits.stands(at(*since), at(t)) } {
                            s.is_over(false);
                        }
                    }
                    Poll::Pending => {}
                },
                Does::Middle(looks) if t >= *looks => {
                    *looks = t + 0.02;
                    let (waits, has) = (s.waits.as_mut().unwrap(), s.has.size());
                    if t - s.since > middle || !waits.may(has, s.lacks, &s.has, theirs) {
                        s.is_over(false);
                    } else if waits.is_its_turn(i, s.lacks, |n| s.has.fits(n)) {
                        s.does = Does::Computes(true, 0.0);
                    }
                }
                Does::Sleeps(until) if *until <= t => s.is_over(true),
                Does::Wants(true) if has_row => s.does = Does::Computes(false, 0.0),
                Does::Wants(false) if has_row => s.is_over(true),
                _ => {}
            }
        }
        tokio::time::advance(Duration::from_secs_f64(STEP)).await;
        t += STEP;
    }
    drop((others, spare));
    assert_eq!(node.held(), 0);
    (answered, last)
}

const NONE: (usize, f64) = (0, 0.0);

const fn case(name: &'static str, others: (usize, f64), says: &'static [(Kind, usize, usize)], least: f64, within: f64) -> Case {
    Case { name, others, definitions: false, says, locks: NO_LOCKS, rows: 1, spare: 0, again: 0.0, least, within }
}

/// `least` is a little under what the rule of 28 Dec 2026 does with the first eight seeds, and `within` a fifth over it. The one
/// before it answered 12 of 20 and 12 of 40 with 40 % of the node others', and 25 of the 40 with none; one that let those in the
/// middle wait half a second before they went, 2, 2 and 4.
const CASES: &[Case] = &[
    case("20 small", NONE, &[(SMALL, 1, 20)], 20.0, 9.0),
    case("40 small", NONE, &[(SMALL, 1, 40)], 39.5, 17.0),
    case("40 with a trigger of 100,000", NONE, &[(SMALL_100, 1, 40)], 21.5, 14.0),
    case("others have 40 %: 10 small", (203, 0.0), &[(SMALL, 1, 10)], 10.0, 5.0),
    case("others have 40 %: 20 small", (203, 0.0), &[(SMALL, 1, 20)], 17.5, 10.0),
    case("others have 40 %: 40 small", (203, 0.0), &[(SMALL, 1, 40)], 21.0, 25.0),
    // (As the two before, which it must not matter for.)
    Case { definitions: true, ..case("others use definitions of 40 %: 20 small", (203, 0.0), &[(SMALL, 1, 20)], 17.5, 10.0) },
    Case { definitions: true, ..case("others use definitions of 40 %: 40 small", (203, 0.0), &[(SMALL, 1, 40)], 21.0, 25.0) },
    case("others have 40 %: 40 with a trigger of 100,000", (203, 0.0), &[(SMALL_100, 1, 40)], 16.0, 14.0),
    case("others have 60 %, for 5 s: 20 small", (301, 5.0), &[(SMALL, 1, 20)], 17.0, 12.0),
    case("others have 60 %, for 20 s: 3 lists of 185,000", (301, 20.0), &[(list(185.0), 1, 3)], 3.0, 21.0),
    case("3 lists of 185,000", NONE, &[(list(185.0), 1, 3)], 3.0, 5.0),
    case("8 lists of 185,000", NONE, &[(list(185.0), 1, 8)], 6.0, 19.0),
    case("20 lists of 150,000", NONE, &[(list(150.0), 1, 20)], 20.0, 22.0),
    case("3 lists of 185,000 beside 3 small", NONE, &[(list(185.0), 1, 3), (SMALL, 1, 3)], 5.8, 6.0),
    case("6 with two large lists", NONE, &[(TWO, 1, 6)], 3.5, 32.0),
    case("ten databases with a list of 185,000 each", NONE, &[(list(185.0), 10, 1)], 10.0, 7.0),
    case("ten databases with three of two large lists each", NONE, &[(TWO, 10, 3)], 24.0, 43.0),
    case("ten databases with two of two lists and two of 150,000 each", NONE, &[(MID, 10, 2), (list(150.0), 10, 2)], 38.5, 25.0),
    Case { name: "20 whose trigger is compiled and in use", others: NONE, definitions: false, says: &[(COMPILED, 1, 20)], locks: NO_LOCKS, rows: 1, spare: 24, again: 0.0, least: 20.0, within: 2.0 },
    Case { name: "10 lists of 60,000 beside a compiled trigger in use", others: NONE, definitions: false, says: &[(list(60.0), 1, 10)], locks: NO_LOCKS, rows: 1, spare: 24, again: 0.0, least: 10.0, within: 5.0 },
    Case { name: "sessions keep 36 MB: 8 lists of 100,000", others: NONE, definitions: false, says: &[(list(100.0), 1, 8)], locks: NO_LOCKS, rows: 1, spare: 36, again: 0.0, least: 7.9, within: 7.0 },
    Case { name: "again and again, sessions keep 36 MB: 8 lists of 100,000", others: NONE, definitions: false, says: &[(list(100.0), 1, 8)], locks: NO_LOCKS, rows: 1, spare: 36, again: 40.0, least: 74.0, within: 8.0 },
    // What everybody at one moment doesn't show: whether somebody is left standing while others come and go. (The first of
    // these is worse on a server than here: there about half of the lists are refused, whatever the order in the queue, as the
    // quick ones take all room that comes free.)
    Case { name: "again and again: 12 quick beside 12 lists of 100,000", others: NONE, definitions: false, says: &[(QUICK, 1, 12), (list(100.0), 1, 12)], locks: NO_LOCKS, rows: 1, spare: 0, again: 40.0, least: 440.0, within: 25.0 },
    // Those with locks wait for their turn (60 on a machine four times as slow; with two seconds for a place 44 were answered), but not
    // when who has the memory wants a row of theirs (with ten seconds for a place that took 10.8 s).
    Case { name: "with locks: 60 sorts of 3.3 MB", others: NONE, definitions: false, says: &[(SORTS, 1, 60)], locks: 0, rows: 60, spare: 0, again: 0.0, least: 60.0, within: 9.0 },
    // Nobody gets a place for over three seconds here, and yet nothing stands still: nobody wants a lock. (29 are answered if only
    // the places are looked at. On a server that was up to 27 refused of 60, with 15 % of a processor.)
    Case { name: "with locks: 60 of 3 MB, of whom those that fit are through at the same moment", others: NONE, definitions: false, says: &[(TOGETHER, 1, 60)], locks: 0, rows: 60, spare: 0, again: 0.0, least: 58.0, within: 16.0 },
    Case { name: "with locks: 20 of 20 MB", others: NONE, definitions: false, says: &[(TWENTY, 1, 20)], locks: 0, rows: 60, spare: 0, again: 0.0, least: 19.5, within: 8.5 },
    Case { name: "with locks: 6 of 20 MB, and who has 85 MB wants the row of one", others: NONE, definitions: false, says: &[(WANTS, 1, 1), (TWENTY, 1, 6)], locks: 1, rows: 60, spare: 0, again: 0.0, least: 5.5, within: 7.5 },
    // Who has the memory wants the rows of those who wait for it, and so does everybody else.
    Case { name: "with locks, again and again: 10 of 38 MB, 10 that have 24 MB and want one of their 3 rows, and 3 that want only that", others: NONE, definitions: false, says: &[(UPDATES, 1, 10), (SHORT, 1, 3), (WRITES, 1, 10)], locks: 2, rows: 3, spare: 0, again: 20.0, least: 1.0, within: 100.0 },
    Case { name: "with locks, again and again: 20 of 38 MB, each with a row of its own", others: NONE, definitions: false, says: &[(WRITES, 1, 20)], locks: 0, rows: 20, spare: 0, again: 20.0, least: 1.0, within: 100.0 },
    Case { name: "again and again, others have 40 %: 6 small beside 6 lists of 30,000", others: (203, 0.0), definitions: false, says: &[(SMALL, 1, 6), (list(30.0), 1, 6)], locks: NO_LOCKS, rows: 1, spare: 0, again: 40.0, least: 150.0, within: 20.0 },
];

#[test]
fn no_fewer_are_answered_than_when_the_rule_was_made() {
    let seeds: u64 = std::env::var("ROLL_WAITING_SEEDS").map_or(8, |s| s.parse().unwrap());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let worse = parking_lot::Mutex::new(vec![]);
    std::thread::scope(|threads| {
        for _ in 0..4 {
            threads.spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
                while let Some(case) = CASES.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let runs: Vec<(usize, f64)> = (1..=seeds).map(|seed| runtime.block_on(run(case, seed))).collect();
                    let mean = |f: fn(&(usize, f64)) -> f64| runs.iter().map(f).sum::<f64>() / seeds as f64;
                    let (answered, last, of) = (mean(|r| r.0 as f64), mean(|r| r.1), case.says.iter().map(|s| s.1 * s.2).sum::<usize>());
                    let of = if case.again > 0.0 { "all who came".into() } else { of.to_string() };
                    let said = format!("{answered:>5.1} of {of} answered, the last after {last:.1} s, and expected are {} within {} s: {}", case.least, case.within, case.name);
                    println!("{said}");
                    if answered < case.least || last > case.within {
                        worse.lock().push(said);
                    }
                }
            });
        }
    });
    let worse = worse.into_inner();
    assert!(worse.is_empty(), "\n{}", worse.join("\n"));
}

fn rule() -> &'static str {
    static R: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    R.get_or_init(|| std::env::var("RV_RULE").unwrap_or_default())
}
