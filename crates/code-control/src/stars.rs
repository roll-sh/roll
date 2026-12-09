//! Stars and topics (docs/code/http-api.md, "Stars" and "Topics"): the repos a person marks, and
//! the words a repo's admins file it under.
//!
//! Both are facts beside a repo's row that every `Repo` answer carries, so a list reads them for
//! all of its repos at once ([`Code::repo_extras`]), never one repo at a time. A star says nothing
//! to a caller who can't read its repo: the lists here name only what their caller reads.

use crate::model::{Owner, Repo, RepoRow};
use crate::{Caller, Code, Error, Result};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use code_sql::params;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- The repos a person starred, by owner id; `at` in unix milliseconds.
CREATE TABLE IF NOT EXISTS stars (
    owner_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, repo_id)
);
CREATE INDEX IF NOT EXISTS stars_repo ON stars (repo_id, at);
-- The topics a repo is filed under: lowercase `a-z0-9-`.
CREATE TABLE IF NOT EXISTS repo_topics (
    repo_id TEXT NOT NULL,
    topic TEXT NOT NULL,
    PRIMARY KEY (repo_id, topic)
);
CREATE INDEX IF NOT EXISTS repo_topics_topic ON repo_topics (topic);
"#;

/// Most topics a repo has.
pub const TOPICS_MAX: usize = 20;
/// The longest a topic is.
pub const TOPIC_LEN: usize = 35;
/// Most owners or repos a stars list answers.
const STARS_MAX: usize = 100;
/// The starred repos a list or a count looks through for the ones its caller reads.
const STARS_SCAN: usize = 1_000;
/// The ids one `IN (…)` names.
const CHUNK: usize = 200;

/// A topic as it's kept: lowercase, 1 to [`TOPIC_LEN`] of `a-z0-9-`, not starting with `-`.
pub(crate) fn topic(t: &str) -> Option<String> {
    let t = t.trim().to_ascii_lowercase();
    let ok = (1..=TOPIC_LEN).contains(&t.len()) && !t.starts_with('-') && t.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    ok.then_some(t)
}

/// A `PATCH`'s `topics`: the set it leaves, sorted, or what's wrong with it.
pub(crate) fn topics(v: &Value) -> Result<Vec<String>> {
    let list = v.as_array().ok_or_else(|| Error::Invalid("topics must be a list of names".into()))?;
    let mut out = BTreeSet::new();
    for t in list {
        let raw = t.as_str().ok_or_else(|| Error::Invalid("topics must be a list of names".into()))?;
        let Some(t) = topic(raw) else {
            let shown: String = raw.chars().take(TOPIC_LEN + 5).collect();
            return Err(Error::Invalid(format!("a topic is 1 to {TOPIC_LEN} of a-z, 0-9 and -, not starting with -: {shown:?} isn't")));
        };
        out.insert(t);
    }
    if out.len() > TOPICS_MAX {
        return Err(Error::Invalid(format!("at most {TOPICS_MAX} topics")));
    }
    Ok(out.into_iter().collect())
}

/// What `Repo` answers say beside the repos' rows, for one caller.
#[derive(Default)]
pub(crate) struct Extras {
    stars: HashMap<String, u64>,
    starred: HashSet<String>,
    topics: HashMap<String, Vec<String>>,
}

impl Extras {
    /// `(stars_count, viewer_starred, topics)` of a repo.
    pub(crate) fn of(&self, repo_id: &str) -> (u64, bool, Vec<String>) {
        (self.stars.get(repo_id).copied().unwrap_or(0), self.starred.contains(repo_id), self.topics.get(repo_id).cloned().unwrap_or_default())
    }
}

impl Code {
    /// The person looking, by their owner's id: nobody for an agent's token, the admin, an app or
    /// anyone anonymous.
    pub(crate) fn viewer(&self, caller: &Caller) -> Option<String> {
        self.credit(caller).filter(|c| !c.agent).map(|c| c.owner_id)
    }

    /// Stars and topics of the repos `ids` name, as `caller` sees them: three grouped reads for
    /// the whole list.
    pub(crate) fn repo_extras(&self, caller: &Caller, ids: &[&str]) -> Result<Extras> {
        let mut out = Extras::default();
        if ids.is_empty() {
            return Ok(out);
        }
        let sql = self.db.sql();
        let viewer = self.viewer(caller);
        for chunk in ids.chunks(CHUNK) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let args: Vec<String> = chunk.iter().map(|id| id.to_string()).collect();
            let counts: Vec<(String, i64)> = sql.query(&format!("SELECT repo_id, COUNT(*) FROM stars WHERE repo_id IN ({marks}) GROUP BY repo_id"), args.clone(), |r| Ok((r.get(0)?, r.get(1)?)))?;
            out.stars.extend(counts.into_iter().map(|(id, n)| (id, n.max(0) as u64)));
            let named: Vec<(String, String)> = sql.query(&format!("SELECT repo_id, topic FROM repo_topics WHERE repo_id IN ({marks}) ORDER BY repo_id, topic"), args.clone(), |r| Ok((r.get(0)?, r.get(1)?)))?;
            for (id, t) in named {
                out.topics.entry(id).or_default().push(t);
            }
            if let Some(v) = &viewer {
                let mut mine = vec![v.clone()];
                mine.extend(args);
                let rows: Vec<String> = sql.query(&format!("SELECT repo_id FROM stars WHERE owner_id = ? AND repo_id IN ({marks})"), mine, |r| r.get(0))?;
                out.starred.extend(rows);
            }
        }
        Ok(out)
    }

    /// The repos in `rows` as `caller` sees them, in order: a list's `Repo`s.
    pub async fn repo_views(&self, caller: &Caller, rows: &[RepoRow]) -> Result<Vec<Repo>> {
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        let extras = self.repo_extras(caller, &ids)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(self.repo_with(r, &extras).await?);
        }
        Ok(out)
    }

    /// The owners who starred `r`, newest first.
    fn stargazers(&self, caller: &Caller, r: &RepoRow) -> Result<Vec<Owner>> {
        let ids: Vec<String> = self.db.sql().query("SELECT owner_id FROM stars WHERE repo_id = ? ORDER BY at DESC, owner_id LIMIT ?", params![r.id, STARS_MAX as i64], |row| row.get(0))?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(o) = self.db.owner_by_id(&id)? {
                out.push(self.owner_seen(caller, o)?);
            }
        }
        Ok(out)
    }

    /// The repos `o` starred that `caller` reads, newest star first: the others are left out as if
    /// they weren't starred. Looks through the newest [`STARS_SCAN`] stars.
    async fn starred(&self, caller: &Caller, o: &Owner) -> Result<Vec<Repo>> {
        let rows: Vec<RepoRow> = self.db.starred(&o.id, None, STARS_SCAN)?.into_iter().filter(|r| Self::can_read(caller, r)).take(STARS_MAX).collect();
        self.repo_views(caller, &rows).await
    }

    /// How many of the repos `o` starred `caller` reads: every public one, and the private ones
    /// among the newest [`STARS_SCAN`] that are theirs to read.
    pub(crate) fn stars_seen(&self, caller: &Caller, o: &Owner) -> Result<u64> {
        let public: i64 = self.db.sql().query_row("SELECT COUNT(*) FROM stars s JOIN repos r ON r.id = s.repo_id WHERE s.owner_id = ? AND r.visibility <> 'private'", [o.id.as_str()], |r| r.get(0))?;
        let private = self.db.starred(&o.id, Some(false), STARS_SCAN)?.iter().filter(|r| Self::can_read(caller, r)).count();
        Ok(public.max(0) as u64 + private as u64)
    }
}

// ── routes ──

/// `PUT /repos/{owner}/{repo}/star`: a person's, on a repo they read.
pub(crate) async fn star(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<StatusCode> {
    let me = code.person(&caller)?;
    let r = code.readable(&caller, &owner, &repo)?;
    code.db.sql().execute("INSERT INTO stars (owner_id, repo_id, at) VALUES (?, ?, ?) ON CONFLICT (owner_id, repo_id) DO NOTHING", params![me, r.id, crate::db::now_ms()])?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn unstar(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<StatusCode> {
    let me = code.person(&caller)?;
    let r = code.readable(&caller, &owner, &repo)?;
    code.db.sql().execute("DELETE FROM stars WHERE owner_id = ? AND repo_id = ?", [me.as_str(), r.id.as_str()])?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn stargazers(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    Ok(Json(json!({ "items": code.stargazers(&caller, &r)? })))
}

pub(crate) async fn starred(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = code.owner_or_404(&owner)?;
    Ok(Json(json!({ "items": code.starred(&caller, &o).await? })))
}
