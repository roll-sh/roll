//! Trending (docs/code/feed.md): the public repos and the people gaining attention fastest, the
//! same for everyone. A [`Board`] is worked out from the rows at most every [`FRESH_S`] seconds a
//! window, on the node that's asked: it's a few aggregates over indexed columns, so nodes don't
//! share one and nothing has to be kept in step. What it names is read again on every request, so a
//! repo that went private or was deleted since is never shown.

use super::rank::{DAY_S, Signals, halved, spread_owners, weight};
use super::{CHUNK, marks, texts};
use crate::db::now;
use crate::model::{OwnerKind, RepoRow, Visibility};
use crate::{Code, Error, Result};
use code_sql::params;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// How long a board is served before it's worked out again.
const FRESH_S: i64 = 300;
/// A board older than this isn't served while a new one is made: the asker waits.
const STALE_S: i64 = 3_600;
/// The most repos and people a board keeps.
pub(crate) const KEPT: usize = 100;
/// The most listed repos whose landings and languages a board looks up.
const LOOKED_AT: usize = 300;
/// The most stars, follows or contribution rows one window reads, newest first.
const ROWS: i64 = 200_000;
/// The members of an org whose stars of its own repos don't count.
const MEMBERS: usize = 1_000;
/// The newest or lately active repos a board keeps for a quiet week, and the most one owner has.
const RECENT: usize = 24;
const RECENT_EACH: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    Day,
    Week,
    Month,
}

impl Window {
    /// The window a query names; a week when it names none.
    pub(crate) fn parse(s: Option<&str>) -> Result<Window> {
        match s.unwrap_or("week") {
            "day" => Ok(Window::Day),
            "week" => Ok(Window::Week),
            "month" => Ok(Window::Month),
            _ => Err(Error::Invalid("window is day, week or month".into())),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Window::Day => "day",
            Window::Week => "week",
            Window::Month => "month",
        }
    }

    fn days(self) -> i64 {
        match self {
            Window::Day => 1,
            Window::Week => 7,
            Window::Month => 30,
        }
    }

    /// How its stars are drawn: 24 hours, 7 days or 30.
    fn buckets(self) -> (usize, i64) {
        match self {
            Window::Day => (24, 3_600),
            w => (w.days() as usize, DAY_S),
        }
    }
}

/// A repo on the board, by id.
#[derive(Clone, Debug)]
pub(crate) struct Hot {
    pub repo: String,
    pub score: f64,
    pub language: Option<String>,
    pub topics: Vec<String>,
    pub stars_gained: u64,
    pub landings: u64,
    pub contributors: u64,
    pub daily: Vec<u64>,
    /// Up to three who landed in it, most landings first.
    pub people: Vec<String>,
}

/// A person on the board, by id.
#[derive(Clone, Debug)]
pub(crate) struct Rising {
    pub owner: String,
    pub score: f64,
    pub followers_gained: u64,
    pub landings: u64,
    /// Their public repo that gained the most stars.
    pub repo: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Board {
    pub computed_at: i64,
    pub repos: Vec<Hot>,
    pub people: Vec<Rising>,
    /// Public repos made or active last: what a quiet week shows instead, and never as trending.
    pub recent: Vec<String>,
}

/// A window's board and the one computation of it that may be running.
#[derive(Default)]
struct Slot {
    board: parking_lot::RwLock<Option<Arc<Board>>>,
    work: Arc<tokio::sync::Mutex<()>>,
}

/// Each window's board.
#[derive(Default)]
pub struct Boards([Slot; 3]);

impl Boards {
    fn slot(&self, w: Window) -> &Slot {
        &self.0[w as usize]
    }

    fn get(&self, w: Window, within: i64) -> Option<Arc<Board>> {
        self.slot(w).board.read().clone().filter(|b| now() - b.computed_at < within)
    }
}

impl Code {
    /// `w`'s board: a fresh one, or one up to an hour old while the next is worked out behind it.
    pub(crate) async fn board(self: &Arc<Self>, w: Window) -> Result<Arc<Board>> {
        if let Some(b) = self.trending.get(w, FRESH_S) {
            return Ok(b);
        }
        if let Some(b) = self.trending.get(w, STALE_S) {
            if let Ok(working) = self.trending.slot(w).work.clone().try_lock_owned() {
                let code = self.clone();
                tokio::spawn(async move {
                    let _working = working;
                    if let Err(e) = code.work_out(w).await {
                        tracing::warn!(window = w.as_str(), error = %e, "trending wasn't worked out");
                    }
                });
            }
            return Ok(b);
        }
        let _working = self.trending.slot(w).work.lock().await;
        // Whoever had the lock may have just made it.
        match self.trending.get(w, FRESH_S) {
            Some(b) => Ok(b),
            None => self.work_out(w).await,
        }
    }

    async fn work_out(self: &Arc<Self>, w: Window) -> Result<Arc<Board>> {
        let code = self.clone();
        let (mut board, rows) = tokio::task::spawn_blocking(move || code.count_up(w)).await.map_err(|e| Error::Internal(e.into()))??;
        // A repo's main language, and out with the ones nothing was ever pushed to.
        let mut kept = Vec::with_capacity(board.repos.len());
        for mut hot in std::mem::take(&mut board.repos) {
            let Some(r) = rows.get(&hot.repo) else { continue };
            let Some(head) = self.head(r)? else { continue };
            match self.repo_summary(r, &head).await {
                Ok((languages, _)) => hot.language = main_language(&languages),
                // One repo that can't be read never takes the whole list with it.
                Err(e) => tracing::warn!(repo = r.id, error = %e, "a trending repo's languages weren't read"),
            }
            kept.push(hot);
            if kept.len() == KEPT {
                break;
            }
        }
        board.repos = kept;
        let board = Arc::new(board);
        *self.trending.slot(w).board.write() = Some(board.clone());
        Ok(board)
    }

    /// The board from its rows, without languages, and the rows of the repos on it.
    fn count_up(&self, w: Window) -> Result<(Board, HashMap<String, RepoRow>)> {
        let sql = self.db.sql();
        let (now_s, len) = (now(), w.days() * DAY_S);
        let since = now_s - len;
        let ms = |s: i64| s * 1000;
        let half = len as f64 / 3.0;

        // Stars.
        type Star = (String, String, i64, i64, String, String);
        let stars: Vec<Star> = sql.query(
            "SELECT s.owner_id, s.repo_id, s.at, u.created_at, r.owner_id, o.kind FROM stars s JOIN repos r ON r.id = s.repo_id JOIN owners u ON u.id = s.owner_id \
             JOIN owners o ON o.id = r.owner_id WHERE s.at >= ? AND r.visibility <> 'private' ORDER BY s.at DESC LIMIT ?",
            params![ms(since), ROWS],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?;
        let given = |table: &str, by: &str| -> Result<HashMap<String, u64>> {
            let rows: Vec<(String, i64)> = sql.query(&format!("SELECT {by}, COUNT(*) FROM {table} WHERE at >= ? GROUP BY {by}"), params![ms(now_s - DAY_S)], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.into_iter().map(|(id, n)| (id, n.max(0) as u64)).collect())
        };
        let before = |table: &str, of: &str| -> Result<HashMap<String, f64>> {
            let rows: Vec<(String, i64)> =
                sql.query(&format!("SELECT {of}, COUNT(*) FROM {table} WHERE at >= ? AND at < ? GROUP BY {of}"), params![ms(since - 4 * len), ms(since)], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.into_iter().map(|(id, n)| (id, n as f64 / 4.0)).collect())
        };
        let (stars_given, stars_before) = (given("stars", "owner_id")?, before("stars", "repo_id")?);
        let mut insiders: HashMap<String, HashSet<String>> = HashMap::new();
        let mut signals: HashMap<String, Signals> = HashMap::new();
        let mut gained: HashMap<String, (u64, Vec<u64>)> = HashMap::new();
        // Each person's public repo that gained the most, by its owner.
        let mut best: HashMap<String, (u64, String)> = HashMap::new();
        let (buckets, bucket_s) = w.buckets();
        for (who, repo, at, joined, owner, kind) in &stars {
            let age = now_s - at / 1000;
            let own = who == owner
                || (OwnerKind::parse(kind) == OwnerKind::Org
                    && insiders
                        .entry(owner.clone())
                        .or_insert_with(|| {
                            let people = self.org_reach.get().map(|o| o.people(owner, true, MEMBERS));
                            people.and_then(|p| p.ok()).map(|p| p.members.into_iter().map(|m| m.code_owner).collect()).unwrap_or_default()
                        })
                        .contains(who));
            let worth = if own { 0.0 } else { weight(now_s - joined, stars_given.get(who).copied().unwrap_or(0)) };
            let s = signals.entry(repo.clone()).or_default();
            s.weight += worth;
            s.decayed += worth * halved(age, half);
            let (n, daily) = gained.entry(repo.clone()).or_insert_with(|| (0, vec![0; buckets]));
            *n += 1;
            let back = (age.max(0) / bucket_s) as usize;
            if back < buckets {
                daily[buckets - 1 - back] += 1;
            }
            let top = best.entry(owner.clone()).or_default();
            if *n > top.0 {
                *top = (*n, repo.clone());
            }
        }

        // Landings. They're kept by day, so a day's window reads today and yesterday.
        let work: Vec<(String, String, i64)> = sql.query(
            "SELECT c.repo_id, c.owner_id, SUM(c.count) FROM contributions c JOIN repos r ON r.id = c.repo_id \
             WHERE c.day >= ? AND c.kind IN ('landing', 'agent_landing') AND r.visibility <> 'private' \
             GROUP BY c.repo_id, c.owner_id ORDER BY SUM(c.count) DESC, c.repo_id, c.owner_id LIMIT ?",
            params![since / DAY_S, ROWS],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let mut hands: HashMap<String, Vec<String>> = HashMap::new();
        let mut landed: HashMap<String, u64> = HashMap::new();
        for (repo, who, n) in work {
            let n = n.max(0) as u64;
            let s = signals.entry(repo.clone()).or_default();
            s.people += 1;
            s.landings += n;
            hands.entry(repo).or_default().push(who.clone());
            *landed.entry(who).or_default() += n;
        }

        let ids: Vec<String> = signals.iter().filter(|(_, s)| s.listed()).map(|(id, _)| id.clone()).collect();
        let rows: HashMap<String, RepoRow> = self.db.repos_by_ids(&ids)?.into_iter().filter(|r| r.visibility == Visibility::Public).map(|r| (r.id.clone(), r)).collect();
        let mut hot: Vec<Hot> = rows
            .values()
            .map(|r| {
                let mut s = signals.remove(&r.id).unwrap_or_default();
                s.baseline = stars_before.get(&r.id).copied().unwrap_or(0.0);
                s.age_s = now_s - r.created_at;
                let (stars_gained, daily) = gained.remove(&r.id).unwrap_or_else(|| (0, vec![0; buckets]));
                let mut people = hands.remove(&r.id).unwrap_or_default();
                people.truncate(3);
                Hot { repo: r.id.clone(), score: s.score(), language: None, topics: Vec::new(), stars_gained, landings: s.landings, contributors: s.people, daily, people }
            })
            .collect();
        hot.sort_by(|a, b| b.score.total_cmp(&a.score).then(b.stars_gained.cmp(&a.stars_gained)).then_with(|| a.repo.cmp(&b.repo)));
        let mut hot = spread_owners(hot, 3, 25, |h| rows.get(&h.repo).map(|r| r.owner_id.clone()).unwrap_or_default());
        hot.truncate(LOOKED_AT);
        let mut topics = topics_of(self, &hot.iter().map(|h| h.repo.clone()).collect::<Vec<_>>())?;
        for h in &mut hot {
            h.topics = topics.remove(&h.repo).unwrap_or_default();
        }

        // People, by the followers they gained.
        let follows: Vec<(String, String, i64, i64)> = sql.query(
            "SELECT f.follower, f.followee, f.at, u.created_at FROM follows f JOIN owners u ON u.id = f.follower JOIN owners o ON o.id = f.followee \
             WHERE f.at >= ? AND o.kind = 'user' ORDER BY f.at DESC LIMIT ?",
            params![ms(since), ROWS],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let (follows_given, followers_before) = (given("follows", "follower")?, before("follows", "followee")?);
        let mut people: HashMap<String, (Signals, u64)> = HashMap::new();
        for (who, whom, at, joined) in follows {
            let worth = weight(now_s - joined, follows_given.get(&who).copied().unwrap_or(0));
            let (s, n) = people.entry(whom).or_default();
            s.weight += worth;
            s.decayed += worth * halved(now_s - at / 1000, half);
            *n += 1;
        }
        for (who, n) in &landed {
            people.entry(who.clone()).or_default().0.landings = *n;
        }
        let mut people: Vec<Rising> = people
            .into_iter()
            // Two real followers, or work out in the open.
            .filter(|(_, (s, _))| s.weight >= 1.5 || s.landings >= 3)
            .map(|(owner, (mut s, followers_gained))| {
                s.baseline = followers_before.get(&owner).copied().unwrap_or(0.0);
                // Nobody's account being new makes them trend.
                s.age_s = i64::MAX / 2;
                Rising { score: s.score(), followers_gained, landings: s.landings, repo: best.get(&owner).map(|(_, repo)| repo.clone()), owner }
            })
            .collect();
        people.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.owner.cmp(&b.owner)));
        people.truncate(KEPT);

        let recent = self.lately_active()?;
        Ok((Board { computed_at: now_s, repos: hot, people, recent }, rows))
    }

    /// Public repos made or active last, with something in them, [`RECENT_EACH`] an owner.
    fn lately_active(&self) -> Result<Vec<String>> {
        let ids: Vec<String> = self.db.sql().query("SELECT id FROM repos WHERE visibility <> 'private' ORDER BY updated_at DESC, id LIMIT 200", (), |r| r.get(0))?;
        let mut rows = self.db.repos_by_ids(&ids)?;
        rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
        let mut held: HashMap<String, usize> = HashMap::new();
        let mut out = Vec::new();
        for r in rows {
            let n = held.entry(r.owner_id.clone()).or_default();
            if *n < RECENT_EACH && self.head(&r)?.is_some() {
                *n += 1;
                out.push(r.id);
            }
            if out.len() == RECENT {
                break;
            }
        }
        Ok(out)
    }
}

/// What nearly every repo has some of, whatever it's written in. `lib/owner-page.ts` has the same.
pub(crate) fn is_prose(language: &str) -> bool {
    matches!(language, "Markdown" | "JSON" | "YAML" | "TOML")
}

/// The language most of a repo's code is in; its prose's when it has no code.
pub(crate) fn main_language(languages: &BTreeMap<String, u64>) -> Option<String> {
    languages.iter().max_by(|a, b| (!is_prose(a.0), a.1).cmp(&(!is_prose(b.0), b.1)).then_with(|| b.0.cmp(a.0))).map(|(name, _)| name.clone())
}

/// The topics of the repos `ids` name.
pub(crate) fn topics_of(code: &Code, ids: &[String]) -> Result<HashMap<String, Vec<String>>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for chunk in ids.chunks(CHUNK) {
        let rows: Vec<(String, String)> =
            code.db.sql().query(&format!("SELECT repo_id, topic FROM repo_topics WHERE repo_id IN ({}) ORDER BY repo_id, topic", marks(chunk.len())), texts(chunk), |r| Ok((r.get(0)?, r.get(1)?)))?;
        for (id, t) in rows {
            out.entry(id).or_default().push(t);
        }
    }
    Ok(out)
}
