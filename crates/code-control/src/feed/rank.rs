//! The ranking behind the feed and trending (docs/code/feed.md), as pure functions of the rows
//! `super` read: no database, no clock. The same rows and the same `as_of` always give the same
//! order, which is what makes a feed's second page the continuation of its first.

use std::collections::{HashMap, HashSet};

pub(crate) const DAY_S: i64 = 86_400;

// ── trending ──

/// What one star (or follow) is worth: little from an account a day old, and little from one that
/// starred hundreds of things today.
pub(crate) fn weight(account_age_s: i64, given_last_day: u64) -> f64 {
    let age_days = account_age_s.max(0) as f64 / DAY_S as f64;
    (age_days / 7.0).min(1.0) / (1.0 + given_last_day as f64 / 5.0).sqrt()
}

/// `1` now, a half after `half_life`, a quarter after two.
pub(crate) fn halved(age_s: i64, half_life_s: f64) -> f64 {
    (-(age_s.max(0) as f64) / half_life_s).exp2()
}

/// What a steady stream of stars decays to over a window, its half-life a third of the window
/// (`(1 − 2⁻³) / 3 ln 2`): the baseline is brought to the same measure before the two are compared.
const STEADY: f64 = 0.4208;

/// What a repo did in a window.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Signals {
    /// Its stars in the window, weighted.
    pub weight: f64,
    /// The same, each worth less the older it is (a half after a third of the window).
    pub decayed: f64,
    /// Its mean stars a window over the four windows before.
    pub baseline: f64,
    /// People who landed in it, and how much they landed.
    pub people: u64,
    pub landings: u64,
    pub age_s: i64,
}

impl Signals {
    /// Two real people starred it, or two landed in it.
    pub(crate) fn listed(&self) -> bool {
        self.weight >= 1.5 || self.people >= 2
    }

    /// Acceleration against its own past, then attention, then work happening; a new repo gets up
    /// to half as much again.
    pub(crate) fn score(&self) -> f64 {
        let usual = self.baseline * STEADY;
        let surprise = (self.decayed - usual) / (usual + 3.0).sqrt();
        let work = (1.0 + self.people as f64).ln() + 0.4 * (1.0 + self.landings as f64).ln();
        let fresh = 1.0 + 0.5 * halved(self.age_s, 14.0 * DAY_S as f64);
        fresh * (surprise.max(0.0) + 0.6 * (1.0 + self.decayed).ln() + 0.5 * work)
    }
}

/// `items` (best first) with no owner having more than `most` in the first `within`: the ones over
/// it come right after, in their order.
pub(crate) fn spread_owners<T>(items: Vec<T>, most: usize, within: usize, owner: impl Fn(&T) -> String) -> Vec<T> {
    let mut held: HashMap<String, usize> = HashMap::new();
    let (mut first, mut over) = (Vec::with_capacity(items.len()), Vec::new());
    for item in items {
        let n = held.entry(owner(&item)).or_default();
        if first.len() < within && *n >= most {
            over.push(item);
        } else {
            *n += 1;
            first.push(item);
        }
    }
    let at = first.len().min(within);
    let rest = first.split_off(at);
    first.extend(over);
    first.extend(rest);
    first
}

// ── the feed ──

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Starred,
    Created,
    Opened,
    Landed,
    Released,
    Followed,
    Suggested,
}

impl Kind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Kind::Starred => "starred",
            Kind::Created => "created",
            Kind::Opened => "opened",
            Kind::Landed => "landed",
            Kind::Released => "released",
            Kind::Followed => "followed",
            Kind::Suggested => "suggested",
        }
    }

    fn worth(self, count: u64) -> f64 {
        match self {
            Kind::Released => 1.6,
            Kind::Created => 1.4,
            Kind::Landed => (1.0 + count as f64).ln(),
            Kind::Opened => 0.9,
            Kind::Starred => 0.8,
            Kind::Suggested => 0.7,
            Kind::Followed => 0.5,
        }
    }
}

/// Why something is in a person's feed; `detail` names a person, a repo, a language or a topic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reason {
    pub kind: &'static str,
    pub detail: String,
}

impl Reason {
    pub(crate) fn new(kind: &'static str, detail: impl Into<String>) -> Reason {
        Reason { kind, detail: detail.into() }
    }
}

/// One thing that happened, by ids: `actor` did it (nobody, for a repo's own day) to `repo`, or to
/// `owner` for a follow.
#[derive(Clone, Debug)]
pub(crate) struct Event {
    pub kind: Kind,
    pub actor: Option<String>,
    pub repo: Option<String>,
    pub owner: Option<String>,
    /// Unix seconds.
    pub at: i64,
    pub count: u64,
    /// How close the viewer is to it.
    pub affinity: f64,
    /// Less than 1 for what the viewer knows already.
    pub novelty: f64,
    pub reason: Reason,
}

/// Events rolled into what the feed shows as one.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub kind: Kind,
    /// The newest thing in it.
    pub at: i64,
    pub actors: Vec<String>,
    pub repos: Vec<String>,
    pub owners: Vec<String>,
    /// How many: pull requests or changes for opened and landed, repos or people for the rest.
    pub count: u64,
    pub reason: Reason,
    pub score: f64,
}

/// The most of an item's repos or people it carries: `count` says how many there are.
const SHOWN: usize = 3;
/// The most of an item's actors it carries.
const ACTORS: usize = 10;

fn decay(at: i64, as_of: i64) -> f64 {
    let hours = (as_of - at).max(0) as f64 / 3600.0;
    (1.0 + hours / 12.0).powf(-1.3)
}

fn push_new(list: &mut Vec<String>, id: &Option<String>) {
    if let Some(id) = id.as_ref().filter(|id| !list.contains(id)) {
        list.push(id.clone());
    }
}

/// Events as items, best first. Several people starring one repo (or following one person) are one
/// item, worth more the more of them agree; then one person's same kind of thing in a day is one;
/// opened and landed are one a repo, a person and a day. A repo's own day is left out when someone
/// the viewer follows already has it.
pub(crate) fn roll_up(mut events: Vec<Event>, as_of: i64) -> Vec<Item> {
    events.retain(|e| e.at <= as_of);
    // Newest first, and one order for what happened in the same second.
    events.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| (&a.actor, &a.repo, &a.owner).cmp(&(&b.actor, &b.repo, &b.owner))));
    let target = |e: &Event| (e.kind, e.repo.clone().or_else(|| e.owner.clone()));
    let mut agree: HashMap<(Kind, Option<String>), HashSet<String>> = HashMap::new();
    for e in events.iter().filter(|e| matches!(e.kind, Kind::Starred | Kind::Followed)) {
        agree.entry(target(e)).or_default().extend(e.actor.clone());
    }
    let days: HashSet<(Option<String>, i64)> = events.iter().filter(|e| e.kind == Kind::Landed && e.actor.is_some()).map(|e| (e.repo.clone(), e.at / DAY_S)).collect();

    #[derive(PartialEq, Eq, Hash)]
    enum Key {
        /// Many people, one thing.
        Agreed(Kind, Option<String>),
        /// One person's day of one kind.
        Day(Kind, Option<String>, i64),
        /// One person's (or the repo's own) day in one repo.
        In(Kind, Option<String>, Option<String>, i64),
    }
    let mut at: HashMap<Key, usize> = HashMap::new();
    let mut items: Vec<Item> = Vec::new();
    for e in events {
        let day = e.at / DAY_S;
        if e.kind == Kind::Landed && e.actor.is_none() && days.contains(&(e.repo.clone(), day)) {
            continue;
        }
        let key = match e.kind {
            Kind::Starred | Kind::Followed if agree.get(&target(&e)).is_some_and(|who| who.len() > 1) => Key::Agreed(e.kind, target(&e).1),
            Kind::Starred | Kind::Followed | Kind::Created => Key::Day(e.kind, e.actor.clone(), day),
            Kind::Opened | Kind::Landed | Kind::Released | Kind::Suggested => Key::In(e.kind, e.actor.clone(), e.repo.clone(), day),
        };
        let score = e.affinity * e.novelty * decay(e.at, as_of);
        let i = *at.entry(key).or_insert_with(|| {
            items.push(Item { kind: e.kind, at: e.at, actors: vec![], repos: vec![], owners: vec![], count: 0, reason: e.reason.clone(), score: 0.0 });
            items.len() - 1
        });
        let item = &mut items[i];
        push_new(&mut item.actors, &e.actor);
        push_new(&mut item.repos, &e.repo);
        push_new(&mut item.owners, &e.owner);
        item.score = item.score.max(score);
        item.count += e.count;
    }
    for item in &mut items {
        match item.kind {
            Kind::Starred | Kind::Created | Kind::Released | Kind::Suggested => item.count = item.repos.len() as u64,
            Kind::Followed => item.count = item.owners.len() as u64,
            Kind::Opened | Kind::Landed => {}
        }
        item.score *= item.kind.worth(item.count) * (1.0 + 0.5 * item.actors.len().saturating_sub(1) as f64);
        item.actors.truncate(ACTORS);
        item.repos.truncate(SHOWN);
        item.owners.truncate(SHOWN);
    }
    items.sort_by(best_first);
    items
}

/// The better score, then the newer, then by what it's about: never by chance.
pub(crate) fn best_first(a: &Item, b: &Item) -> std::cmp::Ordering {
    b.score.total_cmp(&a.score).then(b.at.cmp(&a.at)).then_with(|| (a.kind.as_str(), &a.repos, &a.actors).cmp(&(b.kind.as_str(), &b.repos, &b.actors)))
}

/// How many of the last ones taken an item's actor and repo are compared with.
const LOOK_BACK: usize = 5;

/// How many of `shown` have one of `mine` among theirs.
fn seen(shown: &[Item], mine: &[String], theirs: impl Fn(&Item) -> &[String]) -> i32 {
    shown.iter().filter(|i| theirs(i).iter().any(|x| mine.contains(x))).count() as i32
}

/// The feed's order, `most` at most: the best left each time, worth less when its person or its
/// repo was just shown, and every fifth place a discovery while there is one.
pub(crate) fn spread(mut items: Vec<Item>, discoveries: Vec<Item>, most: usize) -> Vec<Item> {
    let mut found = discoveries.into_iter().peekable();
    let mut out: Vec<Item> = Vec::new();
    while out.len() < most {
        if items.is_empty() || (out.len() % 5 == 4 && found.peek().is_some()) {
            match found.next() {
                Some(d) => out.push(d),
                None => break,
            }
            continue;
        }
        let recent = &out[out.len().saturating_sub(LOOK_BACK)..];
        let (mut best, mut top) = (0, f64::MIN);
        for (i, item) in items.iter().enumerate() {
            // They're best first: once the plain score is no better, nothing after it is.
            if item.score <= top {
                break;
            }
            let score = item.score * 0.6f64.powi(seen(recent, &item.actors, |i| &i.actors) + seen(recent, &item.repos, |i| &i.repos));
            if score > top {
                (best, top) = (i, score);
            }
        }
        out.push(items.remove(best));
    }
    out
}

// ── discovery ──

/// How alike two lists of things are: what they share against how long they are.
pub(crate) fn overlap(shared: usize, a: usize, b: usize) -> f64 {
    if a == 0 || b == 0 { 0.0 } else { shared as f64 / (a as f64 * b as f64).sqrt() }
}

/// What a repo is, or a person likes, as weighted words: a language (`l:Rust`) or a topic (`t:cli`).
pub(crate) type Taste = HashMap<String, f64>;

/// The cosine of two tastes, and the word they agree on most.
pub(crate) fn alike<'a>(a: &'a Taste, b: &Taste) -> (f64, Option<&'a str>) {
    let norm = |t: &Taste| t.values().map(|w| w * w).sum::<f64>().sqrt();
    let (na, nb) = (norm(a), norm(b));
    if na == 0.0 || nb == 0.0 {
        return (0.0, None);
    }
    // In the words' order, so the sum and a tie are the same every time.
    let mut words: Vec<(&str, f64)> = a.iter().filter_map(|(k, w)| Some((k.as_str(), w * b.get(k)?))).collect();
    words.sort_by(|x, y| y.1.total_cmp(&x.1).then_with(|| x.0.cmp(y.0)));
    (words.iter().map(|w| w.1).sum::<f64>() / (na * nb), words.first().map(|w| w.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_766_000_000 / DAY_S * DAY_S + 20 * 3600;

    fn event(kind: Kind, actor: &str, repo: &str, hours_ago: i64) -> Event {
        let id = |s: &str| (!s.is_empty()).then(|| s.to_string());
        Event { kind, actor: id(actor), repo: id(repo), owner: None, at: NOW - hours_ago * 3600, count: 1, affinity: 1.0, novelty: 1.0, reason: Reason::new("following", actor) }
    }

    #[test]
    fn trending_is_acceleration_by_real_people() {
        // 2 a week to 40 beats 2,000 to 2,100.
        let old = 400 * DAY_S;
        let small = Signals { weight: 40.0, decayed: 40.0 * STEADY, baseline: 2.0, age_s: old, ..Default::default() };
        let big = Signals { weight: 2_100.0, decayed: 2_100.0 * STEADY, baseline: 2_000.0, age_s: old, ..Default::default() };
        assert!(small.score() > 1.5 * big.score(), "{} {}", small.score(), big.score());
        // An account made today, or one starring everything, is worth little.
        assert!(weight(3600, 0) < 0.01);
        assert_eq!(weight(30 * DAY_S, 0), 1.0);
        assert!(weight(30 * DAY_S, 200) < 0.2);
        // Two real people list a repo; five made today don't, nor one person landing all day.
        assert!(Signals { weight: 2.0, ..Default::default() }.listed());
        assert!(!Signals { weight: 5.0 * weight(3600, 0), ..Default::default() }.listed());
        assert!(!Signals { people: 1, landings: 500, ..Default::default() }.listed());
        assert!(Signals { people: 2, landings: 2, ..Default::default() }.listed());
        // New counts for more than old, all else the same.
        let s = Signals { weight: 3.0, decayed: 3.0, ..Default::default() };
        assert!(Signals { age_s: DAY_S, ..s }.score() > Signals { age_s: old, ..s }.score());
    }

    #[test]
    fn no_owner_fills_the_top() {
        let got = spread_owners(vec!["a1", "a2", "a3", "a4", "b1", "a5", "c1"], 3, 5, |s| s[..1].to_string());
        assert_eq!(got, ["a1", "a2", "a3", "b1", "c1", "a4", "a5"]);
        // Past the top nobody is held back.
        assert_eq!(spread_owners(vec!["a1", "a2", "a3"], 1, 1, |s| s[..1].to_string()).len(), 3);
    }

    #[test]
    fn what_belongs_together_is_one_item() {
        let mut events = vec![
            // Ada starred two things alone today, and one Grace starred too.
            event(Kind::Starred, "ada", "r1", 1),
            event(Kind::Starred, "ada", "r2", 2),
            event(Kind::Starred, "ada", "r3", 3),
            event(Kind::Starred, "grace", "r3", 9),
            // Her landings in one repo in a day, and that repo's own day.
            event(Kind::Landed, "ada", "r4", 1),
            event(Kind::Landed, "", "r4", 2),
            event(Kind::Landed, "", "r5", 2),
        ];
        events[4].count = 7;
        let items = roll_up(events.clone(), NOW);
        let of = |repo: &str| items.iter().find(|i| i.repos.iter().any(|r| r == repo)).unwrap();
        assert_eq!((of("r1").repos.as_slice(), of("r1").count), (["r1".to_string(), "r2".into()].as_slice(), 2));
        assert_eq!(of("r3").actors, ["ada", "grace"]);
        assert_eq!((of("r4").actors.as_slice(), of("r4").count), (["ada".to_string()].as_slice(), 7), "the repo's own day is Ada's already");
        assert!(of("r5").actors.is_empty());
        assert_eq!(items.len(), 4);
        // Two people agreeing is worth more than one, and nothing after `as_of` counts.
        let alone = roll_up(vec![event(Kind::Starred, "ada", "r3", 3)], NOW);
        assert!(of("r3").score > alone[0].score);
        assert!(roll_up(events, NOW - 30 * 3600).is_empty());
        // Many repos are counted, a few carried.
        let many = roll_up((0..8).map(|i| event(Kind::Starred, "ada", &format!("m{i}"), 1)).collect(), NOW);
        assert_eq!((many[0].count, many[0].repos.len()), (8, 3));
    }

    #[test]
    fn the_order_is_spread_out_and_the_same_every_time() {
        let mut events: Vec<Event> = (0..6).map(|i| event(Kind::Opened, "ada", &format!("a{i}"), 1)).collect();
        events.push(event(Kind::Opened, "grace", "g", 4));
        let found: Vec<Item> = (0..3)
            .map(|i| Item { kind: Kind::Suggested, at: NOW, actors: vec![], repos: vec![format!("d{i}")], owners: vec![], count: 1, reason: Reason::new("trending", ""), score: 0.1 })
            .collect();
        let order = |events: Vec<Event>| spread(roll_up(events, NOW), found.clone(), 100).into_iter().map(|i| i.repos[0].clone()).collect::<Vec<_>>();
        let first = order(events.clone());
        assert_eq!(first[1], "g", "Grace isn't under all of Ada's: {first:?}");
        assert_eq!((first[4].as_str(), first[9].as_str()), ("d0", "d2"), "{first:?}");
        assert_eq!(first.len(), 10, "nothing is lost: {first:?}");
        events.reverse();
        assert_eq!(order(events), first, "however the rows came");
        assert_eq!(spread(vec![], found.clone(), 2).len(), 2);
    }

    #[test]
    fn alike_names_what_two_share() {
        let taste = |w: &[(&str, f64)]| w.iter().map(|(k, v)| (k.to_string(), *v)).collect::<Taste>();
        let me = taste(&[("l:Rust", 0.9), ("t:cli", 0.4)]);
        let (score, word) = alike(&me, &taste(&[("l:Rust", 1.0)]));
        assert!(score > 0.9 && word == Some("l:Rust"));
        assert_eq!(alike(&me, &taste(&[("l:Go", 1.0)])), (0.0, None));
        assert_eq!(alike(&me, &Taste::new()), (0.0, None));
        assert_eq!(overlap(2, 4, 1), 1.0);
        assert_eq!(overlap(0, 0, 3), 0.0);
    }
}
