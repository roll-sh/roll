//! A person's own feed (docs/code/feed.md, "For you"): what the people they follow did, what moved
//! in the repos they star and land in, and repos they may like. Everything is read when it's asked
//! for, from rows with a bound on each, and kept only when the caller reads the repo it names.

use super::rank::{DAY_S, Event, Item, Kind, Reason, Taste, alike, best_first, overlap, roll_up, spread, spread_owners};
use super::trending::{Board, is_prose, topics_of};
use super::{CHUNK, marks, texts};
use crate::db::now;
use crate::model::{OwnerKind, RepoRow, Visibility};
use crate::{Caller, Code, Result};
use code_sql::{Row, Value, params};
use std::collections::{BTreeMap, HashMap, HashSet};

/// How far back the feed looks.
const BACK_S: i64 = 14 * DAY_S;
/// How far back a landing makes a repo one of the person's.
const MINE_DAYS: i64 = 90;
/// The most owners a person follows, repos they starred and repos they land in that count, the
/// newest (and most landed in) first.
const FOLLOWS: i64 = 500;
const STARS: usize = 300;
const MINE: i64 = 100;
/// The most repos of the orgs they follow.
const ORG_REPOS: usize = 300;
/// The most rows of one kind of event, newest first.
const EVENTS: i64 = 2_000;
/// The most repos suggested in a feed, and the most items it goes on for.
const DISCOVERIES: usize = 60;
const FEED: usize = 300;
/// The people whose stars are like theirs, and the stars of them all, that suggestions look at.
const ALIKE: usize = 100;
const THEIR_STARS: i64 = 5_000;

/// Whose feed it is, and all it's built from.
pub(crate) struct Viewer {
    me: String,
    /// The people and orgs they follow: name by id.
    people: HashMap<String, String>,
    orgs: HashMap<String, String>,
    /// The repos they starred, newest first, and every one's id.
    starred: Vec<RepoRow>,
    all_starred: HashSet<String>,
    /// The repos they land in, most first, and their own.
    lands_in: Vec<RepoRow>,
    own: Vec<RepoRow>,
    hidden_repos: HashSet<String>,
    hidden_owners: HashSet<String>,
}

impl Viewer {
    /// Nothing to go on: nobody followed, nothing starred.
    pub(crate) fn cold(&self) -> bool {
        self.people.is_empty() && self.orgs.is_empty() && self.starred.is_empty()
    }

    fn hides(&self, r: &RepoRow) -> bool {
        self.hidden_repos.contains(&r.id) || self.hidden_owners.contains(&r.owner_id)
    }
}

/// `SELECT …` once for each [`CHUNK`] of `ids`, which `{in}` in `sql` stands for; `after` are the
/// parameters behind them.
fn each<T>(code: &Code, sql: &str, ids: &[String], after: &[Value], mut row: impl FnMut(&Row<'_>) -> code_sql::Result<T>) -> Result<Vec<T>> {
    let mut out = Vec::new();
    for chunk in ids.chunks(CHUNK) {
        let mut args = texts(chunk);
        args.extend_from_slice(after);
        out.extend(code.db.sql().query(&sql.replace("{in}", &marks(chunk.len())), args, &mut row)?);
    }
    Ok(out)
}

impl Code {
    pub(crate) fn feed_viewer(&self, caller: &Caller, me: &str) -> Result<Viewer> {
        let sql = self.db.sql();
        let follows: Vec<(String, String, String)> = sql.query(
            "SELECT o.id, o.name, o.kind FROM follows f JOIN owners o ON o.id = f.followee WHERE f.follower = ? ORDER BY f.at DESC, f.followee LIMIT ?",
            params![me, FOLLOWS],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let (people, orgs): (Vec<_>, Vec<_>) = follows.into_iter().partition(|(_, _, kind)| OwnerKind::parse(kind) == OwnerKind::User);
        let named = |list: Vec<(String, String, String)>| list.into_iter().map(|(id, name, _)| (id, name)).collect::<HashMap<_, _>>();
        let mine: Vec<(String, i64)> = sql.query(
            "SELECT repo_id, SUM(count) FROM contributions WHERE owner_id = ? AND day >= ? AND kind IN ('landing', 'agent_landing') GROUP BY repo_id ORDER BY SUM(count) DESC, repo_id LIMIT ?",
            params![me, now() / DAY_S - MINE_DAYS, MINE],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut lands_in = self.db.repos_by_ids(&mine.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>())?;
        lands_in.retain(|r| Self::can_read(caller, r));
        let place: HashMap<&str, usize> = mine.iter().enumerate().map(|(i, (id, _))| (id.as_str(), i)).collect();
        lands_in.sort_by_key(|r| place.get(r.id.as_str()).copied());
        let hidden: Vec<(String, String)> = sql.query("SELECT kind, target FROM feed_hidden WHERE owner_id = ?", [me], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let (repos, owners): (Vec<_>, Vec<_>) = hidden.into_iter().partition(|(kind, _)| kind == "repo");
        Ok(Viewer {
            me: me.to_string(),
            people: named(people),
            orgs: named(orgs),
            starred: self.db.starred(me, None, STARS)?.into_iter().filter(|r| Self::can_read(caller, r)).collect(),
            all_starred: sql.query("SELECT repo_id FROM stars WHERE owner_id = ? LIMIT ?", params![me, 10 * EVENTS], |r| r.get(0))?.into_iter().collect(),
            lands_in,
            own: self.db.repos(Some(me))?,
            hidden_repos: repos.into_iter().map(|(_, id)| id).collect(),
            hidden_owners: owners.into_iter().map(|(_, id)| id).collect(),
        })
    }

    /// `v`'s whole feed as of `as_of`, in order: the same rows give the same list, so a page is a
    /// slice of it.
    pub(crate) fn feed_items(&self, caller: &Caller, v: &Viewer, board: &Board, as_of: i64) -> Result<Vec<Item>> {
        let mut items = roll_up(self.feed_events(caller, v, as_of)?, as_of);
        items.sort_by(best_first);
        // Nothing is suggested that the feed tells of anyway.
        let told: HashSet<String> = items.iter().flat_map(|i| i.repos.iter().cloned()).collect();
        let found = self.discoveries(v, board)?.into_iter().filter(|(r, ..)| !told.contains(&r.id)).map(|(r, score, reason)| Item {
            kind: Kind::Suggested,
            at: r.updated_at.min(as_of),
            actors: vec![],
            repos: vec![r.id],
            owners: vec![],
            count: 1,
            reason,
            score,
        });
        Ok(spread(items, found.collect(), FEED))
    }

    fn feed_events(&self, caller: &Caller, v: &Viewer, as_of: i64) -> Result<Vec<Event>> {
        let since = as_of - BACK_S;
        let (since_s, since_ms, most) = (Value::Int(since), Value::Int(since * 1000), Value::Int(EVENTS));
        let people: Vec<String> = sorted(v.people.keys());
        let followed: Vec<String> = sorted(v.people.keys().chain(v.orgs.keys()));

        // What the people they follow did: (kind, who, repo, whom, when, how many).
        type Did = (Kind, String, Option<String>, Option<String>, i64, i64);
        let mut did: Vec<Did> = Vec::new();
        did.extend(each::<Did>(self, "SELECT owner_id, repo_id, at FROM stars WHERE owner_id IN ({in}) AND at >= ? ORDER BY at DESC LIMIT ?", &people, &[since_ms.clone(), most.clone()], |r| {
            Ok((Kind::Starred, r.get(0)?, r.get(1)?, None, r.get::<_, i64>(2)? / 1000, 1))
        })?);
        did.extend(each::<Did>(self, "SELECT owner_id, id, created_at FROM repos WHERE owner_id IN ({in}) AND created_at >= ? ORDER BY created_at DESC LIMIT ?", &followed, &[since_s.clone(), most.clone()], |r| {
            Ok((Kind::Created, r.get(0)?, r.get(1)?, None, r.get(2)?, 1))
        })?);
        // One that landed is told as landed, and one that was closed isn't told.
        did.extend(each::<Did>(
            self,
            "SELECT opened_by, repo_id, created_at FROM changes WHERE opened_by IN ({in}) AND updated_at >= ? AND created_at >= ? AND draft = 0 AND bot_id IS NULL AND state NOT IN ('landed', 'closed') ORDER BY created_at DESC LIMIT ?",
            &people,
            &[since_s.clone(), since_s.clone(), most.clone()],
            |r| Ok((Kind::Opened, r.get(0)?, r.get(1)?, None, r.get(2)?, 1)),
        )?);
        // A landing is kept by its day: it's as new as the day's end, or now.
        did.extend(each::<Did>(
            self,
            "SELECT owner_id, repo_id, day, SUM(count) FROM contributions WHERE owner_id IN ({in}) AND day >= ? AND kind IN ('landing', 'agent_landing') \
             GROUP BY owner_id, repo_id, day ORDER BY day DESC LIMIT ?",
            &people,
            &[Value::Int(since / DAY_S), most.clone()],
            |r| {
                let day: i64 = r.get(2)?;
                Ok((Kind::Landed, r.get(0)?, r.get(1)?, None, if day == as_of / DAY_S { as_of } else { (day + 1) * DAY_S - 1 }, r.get(3)?))
            },
        )?);
        did.extend(each::<Did>(self, "SELECT follower, followee, at FROM follows WHERE follower IN ({in}) AND at >= ? ORDER BY at DESC LIMIT ?", &people, &[since_ms.clone(), most.clone()], |r| {
            Ok((Kind::Followed, r.get(0)?, None, r.get(1)?, r.get::<_, i64>(2)? / 1000, 1))
        })?);

        // The repos that are theirs in some way, the closest reason first.
        let mut near: HashMap<String, (f64, Reason)> = HashMap::new();
        for r in &v.lands_in {
            near.insert(r.id.clone(), (1.5, Reason::new("contributed", r.full_name())));
        }
        for r in &v.starred {
            near.entry(r.id.clone()).or_insert_with(|| (1.0, Reason::new("starred", r.full_name())));
        }
        let mut of_orgs = 0;
        for org in sorted(v.orgs.keys()) {
            for r in self.db.repos(Some(&org))?.into_iter().filter(|r| Self::can_read(caller, r)).take(ORG_REPOS.saturating_sub(of_orgs)) {
                of_orgs += 1;
                near.entry(r.id.clone()).or_insert_with(|| (1.0, Reason::new("following", r.owner.clone())));
            }
        }
        let near_ids = sorted(near.keys());
        // Their own landings aren't news to them.
        let landed: Vec<(String, i64, i64)> = each(
            self,
            "SELECT repo_id, MAX(ended_at), COUNT(*) FROM changes WHERE repo_id IN ({in}) AND state = 'landed' AND ended_at >= ? AND ended_at <= ? AND (opened_by IS NULL OR opened_by <> ?) \
             GROUP BY repo_id, ended_at / 86400 LIMIT ?",
            &near_ids,
            &[since_s, Value::Int(as_of), Value::Text(v.me.clone()), most.clone()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let released: Vec<(String, i64)> = each(
            self,
            "SELECT repo_id, published_ms FROM releases WHERE repo_id IN ({in}) AND draft = 0 AND published_ms >= ? ORDER BY published_ms DESC LIMIT ?",
            &near_ids,
            &[since_ms, most],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? / 1000)),
        )?;

        // Only what the caller reads and hasn't hidden.
        let ids = sorted(did.iter().filter_map(|d| d.2.as_ref()).chain(near.keys()));
        let rows: HashMap<String, RepoRow> = self.db.repos_by_ids(&ids)?.into_iter().filter(|r| Self::can_read(caller, r) && !v.hides(r)).map(|r| (r.id.clone(), r)).collect();
        // Closer to someone whose repo they starred, or who lands where they do.
        let their_repos: HashSet<&str> = v.starred.iter().map(|r| r.owner_id.as_str()).collect();
        let mine: HashSet<&str> = v.lands_in.iter().map(|r| r.id.as_str()).collect();
        let together: HashSet<String> = did.iter().filter(|d| d.0 == Kind::Landed && d.2.as_ref().is_some_and(|r| mine.contains(r.as_str()))).map(|d| d.1.clone()).collect();

        let mut out = Vec::with_capacity(did.len());
        for (kind, who, repo, whom, at, n) in did {
            if v.hidden_owners.contains(&who) || who == v.me {
                continue;
            }
            let Some(name) = v.people.get(&who).or_else(|| v.orgs.get(&who)) else { continue };
            let novelty = match (&repo, &whom) {
                (Some(id), _) => {
                    let Some(r) = rows.get(id) else { continue };
                    if kind == Kind::Starred && r.owner_id == who {
                        continue;
                    }
                    if kind == Kind::Starred && v.all_starred.contains(id) { 0.3 } else { 1.0 }
                }
                (None, Some(id)) if *id == v.me || v.hidden_owners.contains(id) => continue,
                (None, Some(id)) => {
                    if v.people.contains_key(id) || v.orgs.contains_key(id) { 0.3 } else { 1.0 }
                }
                (None, None) => continue,
            };
            let affinity = 1.0 + if their_repos.contains(who.as_str()) { 0.5 } else { 0.0 } + if together.contains(&who) { 0.5 } else { 0.0 };
            out.push(Event { kind, actor: Some(who), repo, owner: whom, at, count: n.max(0) as u64, affinity, novelty, reason: Reason::new("following", name.clone()) });
        }
        let own = landed.into_iter().map(|(id, at, n)| (Kind::Landed, id, at, n)).chain(released.into_iter().map(|(id, at)| (Kind::Released, id, at, 1)));
        for (kind, id, at, n) in own {
            if let (true, Some((affinity, reason))) = (rows.contains_key(&id), near.get(&id)) {
                out.push(Event { kind, actor: None, repo: Some(id), owner: None, at, count: n.max(0) as u64, affinity: *affinity, novelty: 1.0, reason: reason.clone() });
            }
        }
        Ok(out)
    }

    /// Public repos `v` hasn't starred, doesn't own and doesn't land in, best first, each with why.
    pub(crate) fn discoveries(&self, v: &Viewer, board: &Board) -> Result<Vec<(RepoRow, f64, Reason)>> {
        // People like them: whoever starred what they starred, worth more the more they share.
        let mine: Vec<String> = v.starred.iter().map(|r| r.id.clone()).collect();
        let names: HashMap<&str, String> = v.starred.iter().map(|r| (r.id.as_str(), r.full_name())).collect();
        let shared: Vec<(String, String)> = each(
            self,
            "SELECT owner_id, repo_id FROM stars WHERE repo_id IN ({in}) AND owner_id <> ? ORDER BY at DESC, owner_id, repo_id LIMIT ?",
            &mine,
            &[Value::Text(v.me.clone()), Value::Int(THEIR_STARS)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut like: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (who, repo) in shared {
            like.entry(who).or_default().push(repo);
        }
        let mut like: Vec<(String, Vec<String>)> = like.into_iter().collect();
        like.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        like.truncate(ALIKE);
        let who: Vec<String> = like.iter().map(|(id, _)| id.clone()).collect();
        let theirs: HashMap<String, i64> = each(self, "SELECT owner_id, COUNT(*) FROM stars WHERE owner_id IN ({in}) GROUP BY owner_id", &who, &[], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
        let near: HashMap<&str, (f64, &str)> = like
            .iter()
            .filter_map(|(id, repos)| Some((id.as_str(), (overlap(repos.len(), theirs.get(id).copied().unwrap_or(0).max(0) as usize, mine.len()), repos.first()?.as_str()))))
            .collect();
        let picks: Vec<(String, String)> =
            each(self, "SELECT owner_id, repo_id FROM stars WHERE owner_id IN ({in}) ORDER BY at DESC, owner_id, repo_id LIMIT ?", &who, &[Value::Int(THEIR_STARS)], |r| Ok((r.get(0)?, r.get(1)?)))?;
        // A repo's likeness, and the starred repo its closest fan shares with them.
        let mut co: HashMap<String, (f64, f64, String)> = HashMap::new();
        for (who, repo) in picks {
            if let Some((like, through)) = near.get(who.as_str()).filter(|_| !v.all_starred.contains(&repo)) {
                let c = co.entry(repo).or_default();
                c.0 += like;
                if *like > c.1 {
                    (c.1, c.2) = (*like, names.get(through).cloned().unwrap_or_default());
                }
            }
        }

        let trend: HashMap<&str, f64> = {
            let top = board.repos.first().map(|h| h.score).filter(|s| *s > 0.0).unwrap_or(1.0);
            board.repos.iter().map(|h| (h.repo.as_str(), h.score / top)).collect()
        };
        let ids = sorted(co.keys().chain(board.repos.iter().map(|h| &h.repo)).chain(&board.recent));
        let skip: HashSet<&str> = v.lands_in.iter().chain(&v.own).map(|r| r.id.as_str()).collect();
        let rows: Vec<RepoRow> = self
            .db
            .repos_by_ids(&ids)?
            .into_iter()
            .filter(|r| r.visibility == Visibility::Public && r.owner_id != v.me && !v.all_starred.contains(&r.id) && !skip.contains(r.id.as_str()) && !v.hides(r))
            .collect();
        let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();

        // The few repos everybody starred don't win every time.
        let fans: HashMap<String, i64> = each(self, "SELECT repo_id, COUNT(*) FROM stars WHERE repo_id IN ({in}) GROUP BY repo_id", &ids, &[], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
        for (id, c) in &mut co {
            c.0 /= (fans.get(id).copied().unwrap_or(1).max(1) as f64).sqrt();
        }
        let most = rows.iter().filter_map(|r| co.get(&r.id)).map(|c| c.0).fold(0.0, f64::max).max(f64::MIN_POSITIVE);

        let liked: Vec<String> = sorted(v.starred.iter().chain(&v.lands_in).chain(&v.own).map(|r| &r.id));
        let of = self.tastes(&sorted(liked.iter().chain(&ids)))?;
        let mut taste = Taste::new();
        for (word, w) in liked.iter().filter_map(|id| of.get(id)).flatten() {
            *taste.entry(word.clone()).or_default() += w;
        }

        let mut out: Vec<(RepoRow, f64, Reason)> = rows
            .into_iter()
            .map(|r| {
                let (like, through) = co.get(&r.id).map(|c| (0.5 * c.0 / most, c.2.clone())).unwrap_or_default();
                let (content, word) = of.get(&r.id).map(|t| alike(t, &taste)).unwrap_or_default();
                let (content, moving) = (0.3 * content, 0.2 * trend.get(r.id.as_str()).copied().unwrap_or(0.0));
                let reason = match word.and_then(|w| w.split_once(':')) {
                    _ if like > 0.0 && like >= content && like >= moving && !through.is_empty() => Reason::new("similar", through),
                    Some((kind, name)) if content >= moving => Reason::new(if kind == "l" { "language" } else { "topic" }, name),
                    _ if moving > 0.0 => Reason::new("trending", ""),
                    _ => Reason::new("recent", ""),
                };
                (r, like + content + moving, reason)
            })
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.updated_at.cmp(&a.0.updated_at)).then_with(|| a.0.id.cmp(&b.0.id)));
        let mut out = spread_owners(out, 2, 12, |d| d.0.owner_id.clone());
        out.truncate(DISCOVERIES);
        Ok(out)
    }

    /// What each repo is, in words: its languages by their share of its code, its topics by how
    /// rare they are here.
    fn tastes(&self, ids: &[String]) -> Result<HashMap<String, Taste>> {
        let mut out: HashMap<String, Taste> = HashMap::new();
        let saved: Vec<(String, String)> = each(self, "SELECT repo_id, languages FROM repo_summaries WHERE repo_id IN ({in})", ids, &[], |r| Ok((r.get(0)?, r.get(1)?)))?;
        for (id, languages) in saved {
            let mut languages: BTreeMap<String, u64> = serde_json::from_str(&languages).unwrap_or_default();
            // Every repo has a README: it says nothing about anyone's taste.
            languages.retain(|l, _| !is_prose(l));
            let all = languages.values().sum::<u64>().max(1) as f64;
            out.entry(id).or_default().extend(languages.into_iter().map(|(l, n)| (format!("l:{l}"), n as f64 / all)));
        }
        let topics = topics_of(self, ids)?;
        let named = sorted(topics.values().flatten());
        let used: HashMap<String, i64> = each(self, "SELECT topic, COUNT(*) FROM repo_topics WHERE topic IN ({in}) GROUP BY topic", &named, &[], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
        for (id, list) in topics {
            let t = out.entry(id).or_default();
            for topic in list {
                let n = used.get(&topic).copied().unwrap_or(1).max(1) as f64;
                t.insert(format!("t:{topic}"), 1.0 / n.sqrt());
            }
        }
        Ok(out)
    }

    /// People `v` may want to follow, best first: followed by those they follow, landing where they
    /// do, then trending or active.
    pub(crate) fn people_to_follow(&self, v: &Viewer, board: &Board, most: usize) -> Result<Vec<(String, Reason)>> {
        let known = |id: &str| id == v.me || v.people.contains_key(id) || v.hidden_owners.contains(id);
        let mut out: Vec<(String, Reason)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut add = |id: String, reason: Reason| {
            if !known(&id) && seen.insert(id.clone()) {
                out.push((id, reason));
            }
        };
        let theirs: Vec<(String, String)> = each(
            self,
            "SELECT f.followee, f.follower FROM follows f JOIN owners o ON o.id = f.followee WHERE f.follower IN ({in}) AND o.kind = 'user' ORDER BY f.at DESC, f.followee, f.follower LIMIT ?",
            &sorted(v.people.keys()),
            &[Value::Int(THEIR_STARS)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        for (id, by) in most_first(theirs) {
            add(id, Reason::new("following", v.people.get(&by).cloned().unwrap_or_default()));
        }
        let near: HashMap<&str, String> = v.starred.iter().chain(&v.lands_in).map(|r| (r.id.as_str(), r.full_name())).collect();
        let working: Vec<(String, String)> = each(
            self,
            "SELECT c.owner_id, c.repo_id FROM contributions c JOIN owners o ON o.id = c.owner_id WHERE c.repo_id IN ({in}) AND c.day >= ? AND c.kind IN ('landing', 'agent_landing') AND o.kind = 'user' \
             GROUP BY c.owner_id, c.repo_id ORDER BY SUM(c.count) DESC, c.owner_id, c.repo_id LIMIT ?",
            &sorted(near.keys().map(|id| id.to_string()).collect::<Vec<_>>().iter()),
            &[Value::Int(now() / DAY_S - MINE_DAYS), Value::Int(EVENTS)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        for (id, repo) in most_first(working) {
            add(id, Reason::new("contributed", near.get(repo.as_str()).cloned().unwrap_or_default()));
        }
        for p in &board.people {
            // Somebody who only landed a lot is active: trending takes people noticing.
            add(p.owner.clone(), Reason::new(if p.followers_gained > 0 { "trending" } else { "recent" }, ""));
        }
        out.truncate(most);
        Ok(out)
    }
}

/// `ids` once each, in one order: a query's chunks, and so its answer, are the same every time.
fn sorted<'a>(ids: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut out: Vec<String> = ids.cloned().collect();
    out.sort();
    out.dedup();
    out
}

/// Each first of `pairs` with the first second it came with, those with the most of them first.
fn most_first(pairs: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<(String, String, usize)> = Vec::new();
    for (id, by) in pairs {
        let i = *at.entry(id.clone()).or_insert_with(|| {
            out.push((id, by, 0));
            out.len() - 1
        });
        out[i].2 += 1;
    }
    out.sort_by_key(|p| std::cmp::Reverse(p.2));
    out.into_iter().map(|(id, by, _)| (id, by)).collect()
}
