//! Explore (docs/code/feed.md): a person's feed of what the people they follow did and what moved
//! in the repos they star, and the public repos and people gaining attention fastest.
//!
//! Nothing is recorded for it: every signal is a row roll code writes anyway (`stars`, `follows`,
//! `contributions`, `changes`, `releases`), read when it's asked for. The lander never does any of
//! it. Every repo an answer names is one its caller reads, checked on the request.

mod for_you;
mod rank;
mod trending;

use crate::api::{Body, Q};
use crate::db::now;
use crate::model::{Owner, OwnerKind, Repo, RepoRow, Visibility};
use crate::{Caller, Code, Error, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use code_sql::{Value as Arg, params};
use rank::{DAY_S, Item, Kind, Reason};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
pub use trending::Boards;
use trending::Window;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- What a person asked not to see in their feed: `target` is a repo's or an owner's id. `at` in unix
-- seconds.
CREATE TABLE IF NOT EXISTS feed_hidden (
    owner_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, kind, target)
);
CREATE INDEX IF NOT EXISTS feed_hidden_target ON feed_hidden (target);
"#;

/// What trending and the feed read by time; `changes.ended_at` is newer than its table.
pub(crate) const INDEXES: &str = "CREATE INDEX IF NOT EXISTS stars_at ON stars (at); \
     CREATE INDEX IF NOT EXISTS follows_at ON follows (at); \
     CREATE INDEX IF NOT EXISTS contributions_day ON contributions (day); \
     CREATE INDEX IF NOT EXISTS contributions_repo ON contributions (repo_id, day); \
     CREATE INDEX IF NOT EXISTS changes_ended ON changes (repo_id, ended_at)";

/// The ids one `IN (…)` names.
const CHUNK: usize = 200;
/// The most of one kind of thing a list answers.
const MOST: usize = 100;
/// Fewer trending repos than this and the answer also has the recently active ones.
const QUIET: usize = 8;
const RECENT: usize = 12;
/// How many repos, and how many people, are suggested.
const SUGGESTED: usize = 6;
/// The pull requests an item names.
const NAMED: i64 = 3;
/// How old a page's `as_of` may be.
const CURSOR_S: i64 = 7 * DAY_S;

/// `?, ?, ?`
fn marks(n: usize) -> String {
    vec!["?"; n].join(", ")
}

fn texts(ids: &[String]) -> Vec<Arg> {
    ids.iter().cloned().map(Arg::Text).collect()
}

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/trending", get(trending))
        .route("/v1/code/trending/people", get(trending_people))
        .route("/v1/code/feed", get(feed))
        .route("/v1/code/feed/suggestions", get(suggestions))
        .route("/v1/code/feed/hide", post(hide))
}

/// The person whose feed it is: 401 for nobody, 403 for a token that's no person's.
fn person(code: &Code, caller: &Caller) -> Result<String> {
    if *caller == Caller::Anonymous {
        return Err(Error::Unauthorized);
    }
    crate::inbox::person(code, caller)?.ok_or_else(|| Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::FEED.into()))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::Internal(e.into()))?
}

fn many(limit: Option<usize>, usual: usize) -> usize {
    limit.unwrap_or(usual).clamp(1, MOST)
}

/// The repos and owners an answer names, as its caller sees them, each read once.
#[derive(Default)]
struct Shown {
    repos: HashMap<String, Repo>,
    owners: HashMap<String, Owner>,
}

impl Shown {
    fn repo(&self, id: &str) -> Option<&Repo> {
        self.repos.get(id)
    }

    fn owners(&self, ids: &[String]) -> Vec<&Owner> {
        ids.iter().filter_map(|id| self.owners.get(id)).collect()
    }
}

impl Code {
    async fn shown(&self, caller: &Caller, rows: &[RepoRow], owners: HashSet<String>) -> Result<Shown> {
        let mut out = Shown::default();
        for (row, repo) in rows.iter().zip(self.repo_views(caller, rows).await?) {
            out.repos.insert(row.id.clone(), repo);
        }
        for id in owners {
            if let Some(o) = self.db.owner_by_id(&id)? {
                out.owners.insert(id, self.owner_seen(caller, o)?);
            }
        }
        Ok(out)
    }

    /// The public repos among `ids`, by id: what trending names is checked again on every request.
    fn public_repos(&self, ids: &[String]) -> Result<HashMap<String, RepoRow>> {
        Ok(self.db.repos_by_ids(ids)?.into_iter().filter(|r| r.visibility == Visibility::Public).map(|r| (r.id.clone(), r)).collect())
    }
}

// ── trending ──

#[derive(Deserialize)]
struct TrendingQuery {
    window: Option<String>,
    language: Option<String>,
    topic: Option<String>,
    limit: Option<usize>,
}

/// `GET /trending`: everyone's, anonymous included.
async fn trending(State(code): S, caller: Caller, Q(q): Q<TrendingQuery>) -> Result<Json<Value>> {
    let window = Window::parse(q.window.as_deref())?;
    let board = code.board(window).await?;
    let public = code.public_repos(&board.repos.iter().map(|h| h.repo.clone()).collect::<Vec<_>>())?;
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for l in board.repos.iter().filter(|h| public.contains_key(&h.repo)).filter_map(|h| h.language.as_deref()) {
        *counts.entry(l).or_default() += 1;
    }
    let mut languages: Vec<(&str, usize)> = counts.into_iter().collect();
    languages.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));

    let wanted = |of: &Option<String>| of.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_lowercase);
    let (language, topic) = (wanted(&q.language), wanted(&q.topic));
    let listed: Vec<_> = board
        .repos
        .iter()
        .filter(|h| public.contains_key(&h.repo))
        .filter(|h| language.as_ref().is_none_or(|l| h.language.as_ref().is_some_and(|x| x.to_lowercase() == *l)))
        .filter(|h| topic.as_ref().is_none_or(|t| h.topics.contains(t)))
        .take(many(q.limit, 25))
        .collect();
    // A quiet week has little to rank: what's new or active fills in, as what it is.
    let on: HashSet<&str> = listed.iter().map(|h| h.repo.as_str()).collect();
    let recent: Vec<RepoRow> = if listed.len() < QUIET && language.is_none() && topic.is_none() {
        let rows = code.public_repos(&board.recent)?;
        board.recent.iter().filter(|id| !on.contains(id.as_str())).filter_map(|id| rows.get(id).cloned()).take(RECENT).collect()
    } else {
        Vec::new()
    };
    let rows: Vec<RepoRow> = listed.iter().filter_map(|h| public.get(&h.repo).cloned()).collect();
    let shown = code.shown(&caller, &rows, listed.iter().flat_map(|h| h.people.clone()).collect()).await?;
    let items: Vec<Value> = listed
        .iter()
        .enumerate()
        .map(|(i, h)| {
            json!({
                "rank": i + 1, "repo": shown.repo(&h.repo), "stars_gained": h.stars_gained, "landings": h.landings, "contributors": h.contributors,
                "daily": h.daily, "people": shown.owners(&h.people),
            })
        })
        .collect();
    Ok(Json(json!({
        "window": window.as_str(), "computed_at": board.computed_at, "items": items,
        "languages": languages.into_iter().map(|(l, _)| l).collect::<Vec<_>>(),
        "recent": code.repo_views(&caller, &recent).await?,
    })))
}

/// `GET /trending/people`: everyone's too.
async fn trending_people(State(code): S, caller: Caller, Q(q): Q<TrendingQuery>) -> Result<Json<Value>> {
    let window = Window::parse(q.window.as_deref())?;
    let board = code.board(window).await?;
    let listed = &board.people[..board.people.len().min(many(q.limit, 25))];
    let public = code.public_repos(&listed.iter().filter_map(|p| p.repo.clone()).collect::<Vec<_>>())?;
    let rows: Vec<RepoRow> = public.into_values().collect();
    let shown = code.shown(&caller, &rows, listed.iter().map(|p| p.owner.clone()).collect()).await?;
    let followed: HashSet<String> = match code.viewer(&caller) {
        Some(me) => {
            let mut args = vec![Arg::Text(me)];
            args.extend(listed.iter().map(|p| Arg::Text(p.owner.clone())));
            if listed.is_empty() { HashSet::new() } else { code.db.sql().query(&format!("SELECT followee FROM follows WHERE follower = ? AND followee IN ({})", marks(listed.len())), args, |r| r.get(0))?.into_iter().collect() }
        }
        None => HashSet::new(),
    };
    let items: Vec<Value> = listed
        .iter()
        .filter_map(|p| Some((p, shown.owners.get(&p.owner)?)))
        .enumerate()
        .map(|(i, (p, owner))| {
            json!({
                "rank": i + 1, "owner": owner, "followers_gained": p.followers_gained, "landings": p.landings,
                "repo": p.repo.as_ref().and_then(|id| shown.repo(id)), "viewer_follows": followed.contains(&p.owner),
            })
        })
        .collect();
    Ok(Json(json!({ "window": window.as_str(), "computed_at": board.computed_at, "items": items })))
}

// ── the feed ──

#[derive(Deserialize)]
struct FeedQuery {
    cursor: Option<String>,
    limit: Option<usize>,
}

/// Where a page starts: when its first page was asked for, and how many items were before it.
fn cursor(c: Option<&str>, now_s: i64) -> Result<(i64, usize)> {
    let Some(c) = c.filter(|c| !c.is_empty()) else { return Ok((now_s, 0)) };
    let read = || {
        let (at, from) = c.split_once('.')?;
        Some((at.parse::<i64>().ok()?, from.parse::<usize>().ok()?))
    };
    read().filter(|(at, _)| (now_s - CURSOR_S..=now_s).contains(at)).ok_or_else(|| Error::Invalid("this cursor isn't one of the feed's, or it's too old: ask for the first page again".into()))
}

fn said(r: &Reason) -> Value {
    json!({ "kind": r.kind, "detail": r.detail })
}

/// `GET /feed`: a person's own.
async fn feed(State(code): S, caller: Caller, Q(q): Q<FeedQuery>) -> Result<Json<Value>> {
    let me = person(&code, &caller)?;
    let (as_of, from) = cursor(q.cursor.as_deref(), now())?;
    let limit = many(q.limit, 30);
    let board = code.board(Window::Week).await?;
    let (c, who) = (code.clone(), caller.clone());
    let (cold, more, page, rows) = blocking(move || {
        let v = c.feed_viewer(&who, &me)?;
        let all = c.feed_items(&who, &v, &board, as_of)?;
        let page: Vec<Item> = all.iter().skip(from).take(limit).cloned().collect();
        let ids: HashSet<String> = page.iter().flat_map(|i| i.repos.clone()).collect();
        let rows: Vec<RepoRow> = c.db.repos_by_ids(&ids.into_iter().collect::<Vec<_>>())?.into_iter().filter(|r| Code::can_read(&who, r)).collect();
        Ok((v.cold(), all.len() > from.saturating_add(limit), page, rows))
    })
    .await?;
    let shown = code.shown(&caller, &rows, page.iter().flat_map(|i| i.actors.iter().chain(&i.owners).cloned()).collect()).await?;
    let mut items = Vec::with_capacity(page.len());
    for item in &page {
        if let Some(v) = item_view(&code, item, &shown, as_of)? {
            items.push(v);
        }
    }
    let next = more.then(|| format!("{as_of}.{}", from + limit));
    Ok(Json(json!({ "items": items, "next": next, "as_of": as_of, "cold": cold })))
}

/// An item as the page draws it; nothing when what it's about went since it was ranked.
fn item_view(code: &Code, item: &Item, shown: &Shown, as_of: i64) -> Result<Option<Value>> {
    let repos: Vec<&Repo> = item.repos.iter().filter_map(|id| shown.repo(id)).collect();
    let (actors, owners) = (shown.owners(&item.actors), shown.owners(&item.owners));
    if repos.is_empty() && owners.is_empty() || (actors.is_empty() && !item.actors.is_empty()) {
        return Ok(None);
    }
    let day = item.at / DAY_S;
    let (from, to) = (day * DAY_S, ((day + 1) * DAY_S - 1).min(as_of));
    // What it was, by name: the pull requests behind a number, and a release's tag.
    let mut changes: Vec<Value> = Vec::new();
    let mut release = Value::Null;
    if let Some(repo) = item.repos.first() {
        let named = |time: &str, landed: &str, by: Option<&String>| {
            let mut args = vec![Arg::Text(repo.clone()), Arg::Int(from), Arg::Int(to)];
            args.extend(by.map(|id| Arg::Text(id.clone())));
            let by = if by.is_some() { "AND opened_by = ?" } else { "" };
            let sql = format!("SELECT number, title FROM changes WHERE repo_id = ? AND {time} >= ? AND {time} <= ? {landed} {by} AND draft = 0 ORDER BY {time} DESC, number DESC LIMIT {NAMED}");
            code.db.sql().query(&sql, args, |r| Ok(json!({ "number": r.get::<_, i64>(0)?, "title": r.get::<_, String>(1)? })))
        };
        match item.kind {
            Kind::Opened => changes = named("created_at", "AND bot_id IS NULL AND state NOT IN ('landed', 'closed')", item.actors.first())?,
            Kind::Landed => changes = named("ended_at", "AND state = 'landed'", item.actors.first())?,
            Kind::Released => {
                let found: Vec<Value> = code.db.sql().query(
                    "SELECT tag, name FROM releases WHERE repo_id = ? AND draft = 0 AND published_ms >= ? AND published_ms <= ? ORDER BY published_ms DESC, tag LIMIT 1",
                    params![repo, from * 1000, to * 1000 + 999],
                    |r| Ok(json!({ "tag": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)? })),
                )?;
                release = found.into_iter().next().unwrap_or(Value::Null);
            }
            _ => {}
        }
    }
    let names = |list: &[&Owner]| list.iter().map(|o| o.name.clone()).collect::<Vec<_>>().join("+");
    let about = repos.iter().map(|r| r.full_name.clone()).collect::<Vec<_>>().join("+");
    Ok(Some(json!({
        "id": format!("{}:{}:{}:{day}", item.kind.as_str(), names(&actors), if about.is_empty() { names(&owners) } else { about }),
        "at": item.at, "kind": item.kind.as_str(), "actors": actors, "repos": repos, "owners": owners, "count": item.count,
        "changes": changes, "release": release, "reason": said(&item.reason),
    })))
}

/// `GET /feed/suggestions`: repos and people a person may like.
async fn suggestions(State(code): S, caller: Caller) -> Result<Json<Value>> {
    let me = person(&code, &caller)?;
    let board = code.board(Window::Week).await?;
    let (c, who) = (code.clone(), caller.clone());
    let (repos, people) = blocking(move || {
        let v = c.feed_viewer(&who, &me)?;
        let mut repos = c.discoveries(&v, &board)?;
        repos.truncate(SUGGESTED);
        Ok((repos, c.people_to_follow(&v, &board, SUGGESTED)?))
    })
    .await?;
    let rows: Vec<RepoRow> = repos.iter().map(|(r, ..)| r.clone()).collect();
    let shown = code.shown(&caller, &rows, people.iter().map(|(id, _)| id.clone()).collect()).await?;
    Ok(Json(json!({
        "repos": repos.iter().filter_map(|(r, _, why)| Some(json!({ "repo": shown.repo(&r.id)?, "reason": said(why) }))).collect::<Vec<_>>(),
        "people": people.iter().filter_map(|(id, why)| Some(json!({ "owner": shown.owners.get(id).filter(|o| o.kind == OwnerKind::User)?, "reason": said(why) }))).collect::<Vec<_>>(),
    })))
}

/// `POST /feed/hide {repo}` or `{owner}`: not in this person's feed again.
async fn hide(State(code): S, caller: Caller, Body(b): Body) -> Result<StatusCode> {
    let me = person(&code, &caller)?;
    let (kind, target) = match (b["repo"].as_str(), b["owner"].as_str()) {
        (Some(repo), None) => {
            let (owner, name) = repo.split_once('/').ok_or_else(|| Error::Invalid("repo is owner/name".into()))?;
            ("repo", code.readable(&caller, owner, name)?.id)
        }
        (None, Some(owner)) => ("owner", code.owner_or_404(owner)?.id),
        _ => return Err(Error::Invalid("name one thing to hide: repo (owner/name) or owner".into())),
    };
    code.db.sql().execute("INSERT INTO feed_hidden (owner_id, kind, target, at) VALUES (?, ?, ?, ?) ON CONFLICT (owner_id, kind, target) DO NOTHING", params![me, kind, target, now()])?;
    Ok(StatusCode::NO_CONTENT)
}

/// What a deleted owner or repo leaves here: what they hid, and that others hid it.
pub(crate) fn forget(c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM feed_hidden WHERE owner_id = ?1 OR target = ?1", [id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_is_one_of_the_feeds_own() {
        let now_s = 1_766_000_000;
        assert_eq!(cursor(None, now_s).unwrap(), (now_s, 0));
        assert_eq!(cursor(Some(&format!("{}.30", now_s - 60)), now_s).unwrap(), (now_s - 60, 30));
        for bad in ["x", "1.2", "1766000001.0", "1765999999", "1765999999.-1", "1765999999.99999999999999999999999"] {
            assert!(cursor(Some(bad), now_s).is_err(), "{bad}");
        }
    }
}
