//! [`budget::line`]'s rule in virtual time: made-up statements on the real budget, its queue and the real line. How many are
//! answered must not get less, nor how long it takes much longer. What they need and how long they compute was measured (roll mysql, 28 Dec 2026, a node of 512 MB,
//! 96 for a database); what a place does with its memory is `mysql-engine/src/exec/place.rs`, here in a few lines.
//!
//! Not in it: row locks, what sessions and transactions keep, and transactions that have only two seconds. The processors are
//! four, shared evenly.
#![allow(dead_code)]

use budget::line::{InMiddle, InQueue, Line, NEXT, Refused};
use budget::{Budget, Full, Hold, Share, Spares, Who};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

const MB: f64 = (1 << 20) as f64;
const STEP: f64 = 0.01;
/// So many seconds one place is waited for in the queue, all of them, and in the middle.
#[allow(dead_code)]
const ONE: f64 = 30.0;
const IN_ALL: f64 = 40.0;
const MIDDLE: f64 = 10.0;

/// In MB and seconds: its text, what it needs until it can't begin again, and what its trigger needs then; how long it computes
/// for either, and sleeps in the end.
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
    Wants,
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
    of: usize,
    nth: usize,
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
/// (Trying only.) How long somebody with locks waits in the queue: so long; or as long as places are given, and so long after the last, up to so long in all.
#[derive(Clone, Copy, Debug)]
enum Rule { So(f64), Moves(f64, f64) }

struct Case {
    rule: Rule,
    slower: f64,
    /// Which of `says` have locks; the others come when those... `late`: how much later than the first each comes.
    locks: &'static [bool],
    late: f64,
    /// The last of `says` asks again for so long.
    stream: f64,
    name: &'static str,
    others: (usize, f64),
    /// What they hold is definitions that are all in use.
    definitions: bool,
    says: &'static [(Kind, usize, usize)],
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
/// Of those with locks: answered, the last one's answer, and the longest that one kept its locks, refused or not. And when the first of all was through.
async fn run(case: &Case, seed: u64) -> (f64, f64, f64, f64) {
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
        for (database, nth) in (0..databases).flat_map(|d| (0..each).map(move |n| (d, n))) {
            let kind = Kind(k.0, random.about(k.1, 0.05), random.about(k.2, 0.05), random.about(k.3, 0.4), random.about(k.4, 0.4), k.5);
            let who = who(database);
            all.push(Statement { kind, database, has: node.nothing(&who), who, does: Does::Comes(random.next() * 0.05 + if of > 0 { case.late } else { 0.0 }), of, nth, kept: None, waits: None, since: 0.0, lacks: 0, tries: 0, waited: 0.0, came: None });
        }
    }
    let (began, mut t, mut last, mut answered, mut longest, mut first_over, mut moved) = (Instant::now(), 0.0f64, 0.0f64, 0, 0.0f64, 0.0f64, vec![0.0f64; 10]);
    while all.iter().any(|s| s.came.is_some() || !matches!(s.does, Does::Over(_))) {
        assert!(t < 200.0, "{}: somebody is left over", case.name);
        others.retain(|o| case.others.1 == 0.0 || o.1 > t);
        let busy = all.iter().filter(|s| matches!(s.does, Does::Computes(..))).count();
        let rate = (4.0 / busy.max(1) as f64).min(1.0);
        let mut order: Vec<usize> = (0..all.len()).collect();
        (1..order.len()).rev().for_each(|i| order.swap(i, (random.next() * (i + 1) as f64) as usize));
        for s in &mut all {
            if let (Does::Over(ok), Some(came)) = (&s.does, s.came) {
                s.came = None;
                if case.locks[s.of] {
                    answered += usize::from(*ok);
                    longest = longest.max(t - came);
                    if *ok { last = t; }
                }
                if s.of == 0 && s.nth == 0 { first_over = t; }
                if s.of + 1 == case.says.len() && t < case.stream {
                    (s.does, s.tries, s.waited) = (Does::Comes(t), 0, 0.0);
                }
            }
        }
        // The row that the first one wants: the second kind's first has it.
        let row_is_free = !all.iter().any(|s| s.of == 1 && s.nth == 0 && !matches!(s.does, Does::Over(_)));
        for i in order {
            let (database, brief) = (all[i].database, case.locks[all[i].of]);
            let line = &lines[database];
            let theirs = all.iter().filter(|s| s.database == database).map(Statement::holds).sum::<usize>();
            let s = &mut all[i];
            let Kind(text, own, trigger, first, second, sleeps) = s.kind;
            match &mut s.does {
                Does::Comes(at) if *at <= t => {
                    if s.has.grow(mb(text)).is_ok() {
                        s.came = Some(t);
                        s.does = Does::Computes(false, 0.0);
                    }
                }
                Does::Computes(in_trigger, far) => {
                    let in_trigger = *in_trigger;
                    let (base, needs, takes) = if in_trigger { (text + own, trigger, second) } else { (text, own, first) };
                    let far = (*far + STEP * rate / (takes * case.slower).max(STEP)).min(1.0);
                    if s.grow(mb(base + needs * far), !in_trigger) {
                        s.does = match (far < 1.0, in_trigger || trigger == 0.0) {
                            (true, _) => Does::Computes(in_trigger, far),
                            (false, false) => Does::Computes(true, 0.0),
                            (false, true) => {
                                s.waits = None;
                                if sleeps < 0.0 { Does::Wants } else { Does::Sleeps(t + sleeps) }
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
                        let (one, in_all) = match case.rule { _ if !brief => (ONE, IN_ALL), Rule::So(n) => (n, n), Rule::Moves(_, most) => (most, most) };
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
                        moved[database] = t;
                        s.kept = Some(place);
                        s.does = Does::Computes(false, 0.0);
                    }
                    Poll::Ready(Err(_)) => s.is_over(false),
                    Poll::Pending if t >= *looks => {
                        *looks = t + NEXT.as_secs_f64();
                        let stands = matches!(case.rule, Rule::Moves(n, _) if brief && t - since.max(moved[database]) > n);
                        if stands || waits.goes(&s.has, theirs, began + Duration::from_secs_f64(t)) {
                            s.is_over(false);
                        }
                    }
                    Poll::Pending => {}
                },
                Does::Middle(looks) if t >= *looks => {
                    *looks = t + 0.02;
                    let (waits, has) = (s.waits.as_mut().unwrap(), s.has.size());
                    if t - s.since > if brief { 0.7 } else { MIDDLE } || !waits.may(has, s.lacks, &s.has, theirs) {
                        s.is_over(false);
                    } else if waits.is_its_turn(i, s.lacks, |n| s.has.fits(n)) {
                        s.does = Does::Computes(true, 0.0);
                    }
                }
                Does::Sleeps(until) if *until <= t => s.is_over(true),
                Does::Wants if row_is_free => s.is_over(true),
                _ => {}
            }
        }
        tokio::time::advance(Duration::from_secs_f64(STEP)).await;
        t += STEP;
    }
    drop((others, spare));
    assert_eq!(node.held(), 0);
    (answered as f64, last, longest, first_over)
}

const NONE: (usize, f64) = (0, 0.0);

/// `SELECT ... ORDER BY ... LIMIT 200`, 3.3 MB; 20 MB; one that has 85 MB and then wants a row; and a small one of 2 MB.
const SORTS: Kind = Kind(0.0, 3.3, 0.0, 0.073, 0.0, 0.0);
const LARGE: Kind = Kind(0.0, 20.0, 0.0, 0.4, 0.0, 0.0);
const WANTS: Kind = Kind(0.0, 85.0, 0.0, 0.3, 0.0, -1.0);
const BESIDE: &[(Kind, usize, usize)] = &[(list(100.0), 1, 4), (SORTS, 1, 30)];
const LITTLE: Kind = Kind(0.0, 2.0, 0.0, 0.05, 0.0, 0.0);

#[test]
fn how_long_somebody_with_locks_waits() {
    let of = |name, says, locks, slower, late, stream| move |rule| Case { name, others: NONE, definitions: false, says, spare: 0, again: 0.0, least: 0.0, within: 0.0, rule, slower, locks, late, stream };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
    let mut cases: Vec<Box<dyn Fn(Rule) -> Case>> = vec![];
    for slower in [1.0, 2.0, 4.0, 8.0] {
        cases.push(Box::new(of("60 of 3.3 MB", &[(SORTS, 1, 60)], &[true], slower, 0.0, 0.0)));
    }
    for slower in [1.0, 4.0] {
        cases.push(Box::new(of("150 of 3.3 MB", &[(SORTS, 1, 150)], &[true], slower, 0.0, 0.0)));
        cases.push(Box::new(of("20 of 20 MB", &[(LARGE, 1, 20)], &[true], slower, 0.0, 0.0)));
        cases.push(Box::new(of("30 of 3.3 MB beside 4 lists of 100,000 without locks", BESIDE, &[false, true], slower, 0.3, 0.0)));
    }
    cases.push(Box::new(of("STANDS: one with 85 MB wants the row of the first of 6 of 20 MB", &[(WANTS, 1, 1), (LARGE, 1, 6)], &[false, true], 1.0, 0.5, 0.0)));
    cases.push(Box::new(of("STANDS, and little ones come again and again", &[(WANTS, 1, 1), (LARGE, 1, 6), (LITTLE, 1, 4)], &[false, true, false], 1.0, 0.5, 20.0)));
    for case in &cases {
        for rule in [Rule::So(2.0), Rule::Moves(2.0, 10.0), Rule::Moves(3.0, 10.0), Rule::Moves(4.0, 10.0), Rule::Moves(3.0, 20.0)] {
            let case = case(rule);
            let runs: Vec<_> = (1..=16).map(|seed| runtime.block_on(run(&case, seed))).collect();
            let mean = |f: fn(&(f64, f64, f64, f64)) -> f64| runs.iter().map(f).sum::<f64>() / 16.0;
            let asked: usize = case.says.iter().zip(case.locks).filter(|x| *x.1).map(|s| s.0.1 * s.0.2).sum();
            println!("ROW|{}|{}x|{rule:?}|{:.1} of {asked}|{:.1}|{:.1}|{:.1}", case.name, case.slower, mean(|r| r.0), mean(|r| r.1), mean(|r| r.2), mean(|r| r.3));
        }
    }
}
