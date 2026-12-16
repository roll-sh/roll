//! Saved queries and their links (docs/apps/README.md, "Data tab"; Heroku's Dataclips): a
//! template database's read kept under a name in an environment, its text sealed (a query can
//! hold a value), run again with `POST …/template/query {saved}` as any query is: as
//! [`crate::template::READER`], with the same checks, caps and audit.
//!
//! A link hands one saved query's rows to whoever holds its URL, until it expires or is revoked:
//! `GET /v1/apps/query-links/{service}/{token}` runs that query and no other (the URL names
//! nothing else, and takes no parameter but `format`), at most once at a time a link, each read
//! audited. Its token is random (`rlk_…`, as a deploy hook's, so secret scanning revokes a
//! leaked one), kept only as a hash and looked up on every request. It reads only while whoever
//! made it may still make it ([`crate::integrations::LinkMakers`], asked on every read), and runs
//! the saved query's text as it is then: a link follows its query's id.
//!
//! A link answers its query's last result while it's younger than the link's `max_age` (Dataclips'
//! cached results): kept in the store, sealed for the link, when the whole result came within
//! [`RESULT_BYTES`] of the client's output; one bigger runs every read. A Data tab run of the query
//! (the admin's refresh) that came back whole is each of its links' new one, and one that was cut
//! drops them. Its query's edit, the query, the link or its environment going, or a key rotation
//! drops it, and a run of a query edited meanwhile keeps nothing. A link runs its query at most
//! once every [`FLOOR`] (a 429 sooner; a kept result doesn't count) and answers at most
//! [`READS_A_MINUTE`] reads a minute of any kind, on the service's owner, where every read runs:
//! past it, a 429 with `Retry-After` before anything else is read (review 28, finding 2).
//!
//! A read that would be a 409 (the database waking, unreachable or failing, or the link's run
//! still going) or a [`FLOOR`] 429 answers the link's kept result instead, however old within [`STALE_FOR`],
//! saying so ([`Stale`]): what a spreadsheet shows rather than `#N/A`. It passes every check a
//! fresh one does (the maker, expiry, the query's version) and never refreshes what's kept.
//!
//! Each change of a query's text keeps the text before as a version ([`QueryVersion`], sealed
//! for its row, [`MAX_VERSIONS`] a query), which can be read and restored; every audit entry of a
//! run of it names the version that ran.
//!
//! A saved query runs on its source ([`crate::data_source`]): the template database, or a roll
//! Postgres the service links (`pg:<ref>`), read through roll Postgres' own `read_only` route as
//! whoever runs it; a link's as its maker, who must still be able to read that database on every
//! read, a kept result's too. Everything else here is the same for both.
//!
//! A link that stops reading because its maker can't any more (Dataclips' "owner no longer has
//! access") is marked stopped on its row, and the project's notification targets hear it, as a
//! `data.link_stopped` event, at most once a link every [`TOLD_EVERY`]; its holder still gets the
//! 404 of an unknown link.

use crate::data_source::{Source, engine};
use crate::integrations::Acting;
use crate::template_data::{Answer, Cut, Format, MAX_ROWS};
use crate::template_stream::{Download, HEAD, STREAM_ROWS, interactive};
use crate::{Apps, Error, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// The most saved queries in an environment.
pub const MAX_SAVED: i64 = 100;
/// The most live links to one saved query.
pub const MAX_LINKS: i64 = 10;
/// The longest name, in characters.
pub const MAX_NAME: usize = 100;
/// How long a link lasts unless it says (`days`), and at most.
pub const LINK_DAYS: i64 = 7;
pub const MAX_LINK_DAYS: i64 = 90;
const DAY_MS: i64 = 86_400_000;
/// What a save without a query's text is told.
const QUERY: &str = "query is the statement (MySQL), the JSON query (MongoDB) or the SQL (a linked Postgres) to keep";

/// What a link's holder reads when its query fails: the server's words can echo the saved text, so
/// they're for its owner, in the Data tab.
pub const LINK_FAILED: &str = "the saved query failed; its owner sees why in the Data tab";
/// How long a link's last result answers its reads unless it says (`max_age`, seconds), and at
/// most; 0 keeps none.
pub const MAX_AGE: i64 = 300;
pub const MAX_MAX_AGE: i64 = 86_400;
/// The most of the client's output a kept result came from: a bigger result isn't kept.
pub const RESULT_BYTES: usize = 2 << 20;
/// The most kept results hold, sealed, in a project, and in all (on one node, its store; on a
/// fleet, the catalog every node shares): a project's oldest go first, and past the whole cap the
/// biggest project's, so one tenant never empties another's (review 27, finding 6).
pub const RESULTS_PROJECT_BYTES: i64 = 16 << 20;
pub const RESULTS_NODE_BYTES: i64 = 256 << 20;
/// The least time between two runs of one link's query.
pub const FLOOR: Duration = Duration::from_secs(2);
/// The most reads one link answers in a minute, kept or run: past it a 429 with `Retry-After`.
pub const READS_A_MINUTE: u32 = 60;
const MINUTE: Duration = Duration::from_secs(60);
/// The oldest kept result a read answers in place of an error ([`Stale`]).
pub const STALE_FOR: i64 = 7 * DAY_MS;
/// The most earlier versions a saved query keeps: the oldest go.
pub const MAX_VERSIONS: i64 = 50;

/// No `Debug`: its text can hold a value.
#[derive(Serialize, Clone)]
pub struct SavedQuery {
    pub id: String,
    pub name: String,
    pub query: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Its text's version: 1 when it was saved, one more each time its text changes.
    pub version: i64,
    /// Where it runs: `template` or `pg:<ref>` ([`crate::data_source`]).
    pub source: String,
}

/// One of a saved query's earlier texts: the version it was (`number`), who wrote it and when.
/// Its text only when one is asked for. No `Debug`: its text can hold a value.
#[derive(Serialize, Clone)]
pub struct QueryVersion {
    pub id: String,
    pub number: i64,
    pub created_at: i64,
    pub created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

/// A link to a saved query, never its token (shown once, when it's made).
#[derive(Serialize, Debug, Clone)]
pub struct QueryLink {
    pub id: String,
    pub saved: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub created_by: Option<String>,
    /// How many times it was read, and the last.
    pub reads: i64,
    pub last_read_at: Option<i64>,
    /// How long its last result answers its reads, in seconds (0: never kept).
    pub max_age: i64,
    /// When its last read answered a kept result in place of an error ([`Stale`]): when that
    /// result was read. None when its last read was fresh.
    pub stale_from: Option<i64>,
    /// Since when it reads for nobody because its maker can't any more, and why ([`Stopped`]);
    /// none once a read finds them able again.
    pub stopped_at: Option<i64>,
    pub stopped_reason: Option<String>,
    /// When its maker was last told it stopped (one [`TOLD_EVERY`] at most).
    #[serde(skip)]
    pub stopped_told_at: Option<i64>,
}

/// Why a link stopped reading for its maker.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stopped {
    /// Its maker may no longer make a link to the query (`LinkMakers`).
    Service,
    /// Its maker may no longer read the linked Postgres it runs on (`Resources::pg_may_read`).
    Database,
}

impl Stopped {
    pub fn as_str(self) -> &'static str {
        match self {
            Stopped::Service => "service",
            Stopped::Database => "database",
        }
    }
}

/// A link's maker is told it stopped reading at most this often (a holder reading it in a loop
/// sends one notification a day, not one a read).
pub const TOLD_EVERY: i64 = DAY_MS;

/// What a link's read answers: its saved query's name, when its rows were read (milliseconds),
/// the rows, and why they're older than the link's `max_age`, when they are.
pub struct LinkRead {
    pub name: String,
    pub at: i64,
    pub rows: LinkRows,
    pub stale: Option<Stale>,
}

/// Why a link's read answered its kept result past its `max_age`, in place of the error it had.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stale {
    /// Its query was running (a 409).
    Running,
    /// It ran within [`FLOOR`] (a 429).
    Floor,
    /// The database didn't answer: waking, unreachable or failing (a 409).
    Unavailable,
}

impl Stale {
    pub fn as_str(self) -> &'static str {
        match self {
            Stale::Running => "running",
            Stale::Floor => "floor",
            Stale::Unavailable => "unavailable",
        }
    }

}

pub enum LinkRows {
    /// No `format`: the Data tab's answer (500 rows and 1 MiB at most).
    Rows(Answer),
    /// A download, as the `format` asked.
    File(Download, Format),
}

/// A kept result, as sealed.
#[derive(Deserialize, Clone)]
struct Kept {
    template: String,
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
    cut: Option<Cut>,
}

#[derive(Serialize)]
struct Keeping<'a> {
    template: &'a str,
    columns: &'a [String],
    rows: &'a [Vec<Value>],
    cut: Option<Cut>,
}

/// The links whose query runs now (one run a link at a time, so a link passed around wakes one
/// read, not a crowd's), when each last started one (at most one every [`FLOOR`]), and each one's
/// reads this minute.
#[derive(Default)]
struct Runs {
    running: HashSet<String>,
    started: HashMap<String, Instant>,
    minutes: HashMap<String, Minute>,
}

/// A link's reads in its current minute (from `began`), and its kept reads not yet in an audit
/// entry: the first kept read of a minute writes one entry that counts them, so a link read in a
/// loop adds one entry a minute, not one a read.
struct Minute {
    began: Instant,
    reads: u32,
    kept_unaudited: u32,
    /// Whether this minute's entry is written.
    audited: bool,
}

/// One more read of `link` now: the 429 past [`READS_A_MINUTE`] in its minute.
fn count_read(link: &str) -> Result<()> {
    let mut r = RUNS.lock();
    let now = Instant::now();
    // Forgotten after an hour without a read: what they hadn't audited is in the link's `reads`.
    r.minutes.retain(|_, m| now.duration_since(m.began) < MINUTE * 60);
    let m = r.minutes.entry(link.to_string()).or_insert(Minute { began: now, reads: 0, kept_unaudited: 0, audited: false });
    if now.duration_since(m.began) >= MINUTE {
        (m.began, m.reads, m.audited) = (now, 0, false);
    }
    if m.reads >= READS_A_MINUTE {
        let wait = (MINUTE.saturating_sub(now.duration_since(m.began))).as_secs_f64().ceil().max(1.0) as u64;
        return Err(Error::TooSoon(wait, format!("this link was read {READS_A_MINUTE} times in the last minute: try again in a moment")));
    }
    m.reads += 1;
    Ok(())
}

/// A kept read of `link`: `Some(n)` when it writes the audit entry, standing for `n` kept reads
/// (this one and those since the last entry); `None` when its minute has one already.
fn kept_read(link: &str) -> Option<u32> {
    let mut r = RUNS.lock();
    let Some(m) = r.minutes.get_mut(link) else { return Some(1) };
    m.kept_unaudited += 1;
    if std::mem::replace(&mut m.audited, true) {
        return None;
    }
    Some(std::mem::take(&mut m.kept_unaudited))
}

static RUNS: LazyLock<Mutex<Runs>> = LazyLock::new(Default::default);

struct Running(String);

impl Drop for Running {
    fn drop(&mut self) {
        RUNS.lock().running.remove(&self.0);
    }
}

/// A run of `link` started now, or why not: the 409 while one runs, the 429 within [`FLOOR`] of
/// the last.
fn start_run(link: &str) -> Result<Running> {
    let mut r = RUNS.lock();
    if r.running.contains(link) {
        return Err(Error::Conflict("this link's query is running: try again in a moment".into()));
    }
    let now = Instant::now();
    r.started.retain(|_, at| now.duration_since(*at) < FLOOR);
    if let Some(at) = r.started.get(link) {
        let wait = (FLOOR - now.duration_since(*at)).as_secs_f64().ceil().max(1.0) as u64;
        return Err(Error::TooSoon(wait, format!("this link ran its query less than {} s ago: try again in a moment", FLOOR.as_secs())));
    }
    r.started.insert(link.to_string(), now);
    r.running.insert(link.to_string());
    Ok(Running(link.to_string()))
}

/// As if `link`'s [`FLOOR`] had passed: the tests' way past it, never a sleep in the merge gate.
#[doc(hidden)]
pub fn end_floor(link: &str) {
    RUNS.lock().started.remove(link);
}

fn name_of(o: &serde_json::Map<String, Value>) -> Result<String> {
    o.get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| (1..=MAX_NAME).contains(&n.chars().count()) && !n.chars().any(char::is_control))
        .map(str::to_string)
        .ok_or_else(|| Error::BadRequest(format!("name is 1–{MAX_NAME} characters on one line")))
}

impl Apps {
    /// `GET …/template/queries[?source=]`: `env`'s saved queries on `source` by name, with their
    /// text.
    pub async fn saved_queries(self: &Arc<Self>, service: &str, env: &str, source: &Source) -> Result<Vec<SavedQuery>> {
        let (sid, e, src) = (service.to_string(), env.to_string(), source.key());
        self.db(move |s| {
            s.environment(&sid, &e)?;
            s.saved_queries(&sid, &e, &src)
        })
        .await
    }

    /// `POST …/template/queries {name, query, source?}`: checked as a run on its source checks it,
    /// before it's kept.
    pub async fn save_query(self: &Arc<Self>, service: &str, env: &str, body: Value, actor: Option<String>) -> Result<SavedQuery> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["name", "query", "source"])?;
        let name = name_of(&o)?;
        let query = o.get("query").and_then(Value::as_str).ok_or_else(|| Error::BadRequest(QUERY.into()))?.to_string();
        let source = match o.get("source") {
            None | Some(Value::Null) => Source::Template,
            Some(Value::String(s)) => Source::parse(Some(s))?,
            Some(_) => return Err(Error::BadRequest("source is template or pg:<ref>".into())),
        };
        self.checked_for(service, env, &source, &query).await?;
        let (sid, e, src) = (service.to_string(), env.to_string(), source.key());
        self.db(move |s| {
            s.environment(&sid, &e)?;
            s.add_saved_query(&sid, &e, &src, &name, &query, actor.as_deref())
        })
        .await
    }

    /// `query` checked as a save of saved query `id` on its own source checks it.
    async fn checked_as_saved(self: &Arc<Self>, service: &str, env: &str, id: &str, query: &str) -> Result<()> {
        let (sid, e, i) = (service.to_string(), env.to_string(), id.to_string());
        let saved = self.db(move |s| s.saved_query(&sid, &e, &i)).await?;
        self.checked_for(service, env, &Source::parse(Some(&saved.source))?, query).await
    }

    /// `PATCH …/template/queries/{q} {name?, query?}`: renamed, its text changed (checked as a save
    /// checks it, and sealed again; the text before kept as a version), or both. Its links run the
    /// new text from then on.
    pub async fn change_saved_query(self: &Arc<Self>, service: &str, env: &str, id: &str, body: Value, actor: Option<String>) -> Result<SavedQuery> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["name", "query"])?;
        let name = o.contains_key("name").then(|| name_of(&o)).transpose()?;
        let query = match o.get("query") {
            None => None,
            Some(Value::String(q)) => Some(q.clone()),
            Some(_) => return Err(Error::BadRequest(QUERY.into())),
        };
        if name.is_none() && query.is_none() {
            return Err(Error::BadRequest("give its new name, its new query, or both".into()));
        }
        if let Some(q) = &query {
            self.checked_as_saved(service, env, id, q).await?;
        }
        let (sid, e, i) = (service.to_string(), env.to_string(), id.to_string());
        self.db(move |s| s.change_saved_query(&sid, &e, &i, name.as_deref(), query.as_deref(), actor.as_deref())).await
    }

    /// `GET …/template/queries/{q}/versions`: its earlier texts' versions, newest first, without
    /// the texts.
    pub async fn query_versions(self: &Arc<Self>, service: &str, env: &str, saved: &str) -> Result<Vec<QueryVersion>> {
        let (sid, e, q) = (service.to_string(), env.to_string(), saved.to_string());
        self.db(move |s| {
            s.saved_query_exists(&sid, &e, &q)?;
            s.query_versions(&sid, &e, &q)
        })
        .await
    }

    /// `GET …/template/queries/{q}/versions/{v}`: one, with its text.
    pub async fn query_version(self: &Arc<Self>, service: &str, env: &str, saved: &str, version: &str) -> Result<QueryVersion> {
        let (sid, e, q, v) = (service.to_string(), env.to_string(), saved.to_string(), version.to_string());
        self.db(move |s| {
            s.saved_query_exists(&sid, &e, &q)?;
            s.query_version(&sid, &e, &q, &v)
        })
        .await
    }

    /// `POST …/template/queries/{q}/versions/{v}/restore`: the query's text back to that version's,
    /// as a `PATCH` would change it (checked again, and the text it had kept as a version).
    pub async fn restore_query_version(self: &Arc<Self>, service: &str, env: &str, saved: &str, version: &str, actor: Option<String>) -> Result<SavedQuery> {
        let old = self.query_version(service, env, saved, version).await?;
        let query = old.query.unwrap_or_default();
        self.checked_as_saved(service, env, saved, &query).await?;
        let (sid, e, q) = (service.to_string(), env.to_string(), saved.to_string());
        self.db(move |s| s.change_saved_query(&sid, &e, &q, None, Some(&query), actor.as_deref())).await
    }

    /// `DELETE …/template/queries/{q}`: its links stop working with it.
    pub async fn delete_saved_query(self: &Arc<Self>, service: &str, env: &str, id: &str) -> Result<()> {
        let (sid, e, i) = (service.to_string(), env.to_string(), id.to_string());
        match self.db(move |s| s.delete_saved_query(&sid, &e, &i)).await? {
            true => Ok(()),
            false => Err(Error::NotFound(format!("no saved query {id}"))),
        }
    }

    /// `GET …/template/queries/{q}/links`: those that haven't expired.
    pub async fn query_links(self: &Arc<Self>, service: &str, env: &str, saved: &str) -> Result<Vec<QueryLink>> {
        let (sid, e, q) = (service.to_string(), env.to_string(), saved.to_string());
        self.db(move |s| {
            s.saved_query_exists(&sid, &e, &q)?;
            s.query_links(&sid, &e, &q)
        })
        .await
    }

    /// `POST …/template/queries/{q}/links {days?, max_age?}`: a link for `days` (1–90, default 7)
    /// whose last result answers for `max_age` seconds (0–86400, default 300; 0 keeps none), its
    /// path (with the token) answered once. `maker` is who it reads as, asked again on every read.
    pub async fn add_query_link(self: &Arc<Self>, service: &str, env: &str, saved: &str, body: Value, actor: Option<String>, maker: Acting) -> Result<Value> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["days", "max_age"])?;
        let days = match o.get("days") {
            None | Some(Value::Null) => LINK_DAYS,
            Some(d) => d.as_i64().filter(|d| (1..=MAX_LINK_DAYS).contains(d)).ok_or_else(|| Error::BadRequest(format!("days is 1–{MAX_LINK_DAYS} (default {LINK_DAYS})")))?,
        };
        let max_age = match o.get("max_age") {
            None | Some(Value::Null) => MAX_AGE,
            Some(m) => m.as_i64().filter(|m| (0..=MAX_MAX_AGE).contains(m)).ok_or_else(|| Error::BadRequest(format!("max_age is 0–{MAX_MAX_AGE} seconds (0: its result is never kept; default {MAX_AGE})")))?,
        };
        let token = crate::hooks::new_token();
        let hash = crate::public::token_hash(&token);
        let (sid, e, q) = (service.to_string(), env.to_string(), saved.to_string());
        let link = self
            .db(move |s| {
                let expires = s.now()? + days * DAY_MS;
                s.add_query_link(&sid, &e, &q, &hash, expires, max_age, actor.as_deref(), &maker.as_kept())
            })
            .await?;
        let mut v = serde_json::to_value(&link).expect("a link serializes");
        v["path"] = json!(format!("/v1/apps/query-links/{service}/{token}"));
        Ok(v)
    }

    /// `DELETE …/template/queries/{q}/links/{link}`: it reads nothing from now.
    pub async fn delete_query_link(self: &Arc<Self>, service: &str, env: &str, saved: &str, id: &str) -> Result<()> {
        let (sid, e, q, i) = (service.to_string(), env.to_string(), saved.to_string(), id.to_string());
        match self.db(move |s| s.delete_query_link(&sid, &e, &q, &i)).await? {
            true => Ok(()),
            false => Err(Error::NotFound(format!("no link {id}"))),
        }
    }

    /// The live link of `service` with `token`, its environment and its maker: one whose maker may
    /// still make it ([`crate::integrations::LinkMakers`], asked now, never cached; a link with no
    /// maker reads for nobody), and, for a linked Postgres' query, may still read that database
    /// ([`crate::integrations::Resources::pg_may_read`], asked now too). Anything else is the same
    /// 404 as an unknown token; an expired one says so (only its holder gets that far).
    pub async fn query_link_live(self: &Arc<Self>, service: &str, token: &str) -> Result<(String, QueryLink, Acting)> {
        let none = || Error::NotFound("no such link".into());
        let (sid, hash) = (service.to_string(), crate::public::token_hash(token));
        let (env, link, maker, source) = self.db(move |s| s.query_link_by_hash(&sid, &hash)).await?.ok_or_else(none)?;
        // Past the rate, nothing more is read (its maker's rights, a Postgres' branch and
        // endpoints), unsealed or run: one indexed read before it (review 30). A `HEAD` counts.
        count_read(&link.id)?;
        let maker = maker.as_deref().and_then(Acting::from_kept).ok_or_else(none)?;
        let source = source.as_deref().map(|s| Source::parse(Some(s))).transpose().ok().flatten().ok_or_else(none)?;
        let reaches = match self.link_makers() {
            Some(m) => m.reaches(&maker, service, &env, &link.saved).await,
            None => maker == Acting::Operator,
        };
        let stopped = match &source {
            _ if !reaches => Some(Stopped::Service),
            Source::Template => None,
            // (No branch to read on is no answer about the maker: the 404, untold.)
            Source::Pg(r) => match self.pg_branch(service, &env, r).await {
                Ok(branch) => (!self.deps.resources.pg_may_read(&maker, r, branch.as_deref()).await).then_some(Stopped::Database),
                Err(_) => return Err(none()),
            },
        };
        let expired = link.expires_at <= code_sql::now_ms();
        if let Some(why) = stopped {
            if !expired {
                self.link_stopped(service, &env, &link, &maker, &source, why).await;
            }
            return Err(none());
        }
        if expired {
            return Err(Error::NotFound("this link has expired: ask for a new one".into()));
        }
        if link.stopped_at.is_some() {
            let (sid, id) = (service.to_string(), link.id.clone());
            if let Err(e) = self.db(move |s| s.query_link_reads_again(&sid, &id)).await {
                tracing::warn!(link = %link.id, error = %e, "apps: a link reading again stays marked stopped");
            }
        }
        Ok((env, link, maker))
    }

    /// Link `link` stopped reading because its maker can't any more: marked so on its row, and,
    /// unless they were told in the last [`TOLD_EVERY`] for the same reason, told through the
    /// project's notification targets (`data.link_stopped`, in the same write). The row read with
    /// the link says whether to write at all, so a holder reading it in a loop writes once a day,
    /// past the link's [`READS_A_MINUTE`] already. Its event names the saved query and the maker,
    /// never the query's text. A failed write is logged: the holder's answer is the 404 either way.
    async fn link_stopped(self: &Arc<Self>, service: &str, env: &str, link: &QueryLink, maker: &Acting, source: &Source, why: Stopped) {
        let now = code_sql::now_ms();
        if link.stopped_reason.as_deref() == Some(why.as_str()) && link.stopped_told_at.is_some_and(|t| now - t < TOLD_EVERY) {
            return;
        }
        let mut data = json!({ "link": link.id, "saved": link.saved, "maker": link.created_by.clone().unwrap_or_else(|| maker.as_kept()), "why": why.as_str() });
        if let Source::Pg(r) = source {
            data["database"] = json!(r);
        }
        let (sid, e, id) = (service.to_string(), env.to_string(), link.id.clone());
        if let Err(err) = self.db(move |s| s.query_link_stopped(&sid, &e, &id, why.as_str(), TOLD_EVERY, data)).await {
            tracing::warn!(link = %link.id, error = %err, "apps: couldn't mark a link stopped");
        }
    }

    /// `GET /v1/apps/query-links/{service}/{token}[?format=…]`: the link's saved query's last
    /// result while it's younger than the link's `max_age`, or the query run as any is (up to
    /// [`STREAM_ROWS`] rows, streamed past its head), audited as the link: its name, the version
    /// that ran, and rows. A run holds the link's slot until it ends, whether or not its reader
    /// stays. A failed run answers [`LINK_FAILED`] with the status it had, never the server's
    /// words; it's never kept. A 409 or a [`FLOOR`] 429 answers the kept result instead when
    /// there's one younger than [`STALE_FOR`] ([`Stale`]); past [`READS_A_MINUTE`], a 429 first.
    pub async fn shared_query(self: &Arc<Self>, service: &str, token: &str, format: Option<Format>) -> Result<LinkRead> {
        let (env, link, maker) = self.query_link_live(service, token).await?;
        let (sid, e, q) = (service.to_string(), env.clone(), link.saved.clone());
        let saved = self.db(move |s| s.saved_query(&sid, &e, &q)).await.map_err(|_| Error::NotFound("no such link".into()))?;
        let more = vec![("saved", json!(saved.id)), ("version", json!(saved.version)), ("link", json!(link.id))];
        // Only a result of the query's version as it is now.
        let kept = match link.max_age {
            0 => None,
            _ => {
                let (sid, e, q, l, v) = (service.to_string(), env.clone(), saved.id.clone(), link.id.clone(), saved.version);
                self.db(move |s| s.query_result(&sid, &e, &q, &l, v)).await?.and_then(|(value, at)| {
                    let k = serde_json::from_str::<Kept>(&value).ok()?;
                    Some((engine(&k.template)?, k, at))
                })
            }
        };
        let now = code_sql::now_ms();
        let usable = |within: i64| kept.as_ref().is_some_and(|(_, _, at)| now - at < within);
        // The kept result, `stale` when past its `max_age`, the link's row written as `note` says.
        let answer = |stale: Option<Stale>, note: Note| {
            let (t, k, at) = kept.clone().expect("answered only when kept");
            let (svc, id, env, name, more) = (service.to_string(), link.id.clone(), env.clone(), saved.name.clone(), more.clone());
            let this = self.clone();
            async move {
                let stale_from = stale.map(|_| at);
                let i = id.clone();
                let _ = match note {
                    Note::Read => this.db(move |s| s.query_link_read(&i, stale_from)).await,
                    Note::Stale => this.db(move |s| s.query_link_stale(&i, stale_from)).await,
                };
                if let Some(reads) = kept_read(&id) {
                    let mut data = json!({ "template": t, "rows": k.rows.len(), "cut": k.cut, "failed": false, "kept": true, "reads": reads });
                    if let Some(why) = stale {
                        data["stale"] = json!(why.as_str());
                    }
                    for (k, v) in &more {
                        data[*k] = v.clone();
                    }
                    this.audit("template.queried", &svc, &env, Some("query link".into()), data).await;
                }
                let a = Answer { template: t, columns: k.columns, rows: k.rows, cut: k.cut, limit: STREAM_ROWS, took_ms: 0 };
                LinkRead { name, at, rows: fit(a, format), stale }
            }
        };
        if usable(link.max_age * 1000) {
            return Ok(answer(None, Note::Read).await);
        }
        let running = match start_run(&link.id) {
            Ok(r) => r,
            Err(e) if usable(STALE_FOR) => return Ok(answer(Some(if matches!(e, Error::TooSoon(..)) { Stale::Floor } else { Stale::Running }), Note::Read).await),
            Err(e) => return Err(e),
        };
        let id = link.id.clone();
        let _ = self.db(move |s| s.query_link_read(&id, None)).await;
        let began = code_sql::now_ms();
        // A result that could be kept is read whole first, up to what a kept one may come from.
        let head = if link.max_age > 0 { RESULT_BYTES } else { HEAD };
        let source = Source::parse(Some(&saved.source)).map_err(|_| Error::NotFound("no such link".into()))?;
        let run = match &source {
            Source::Template => self.stream_query(service, &env, &saved.query, STREAM_ROWS, head, Some("query link".into()), more.clone(), Box::new(running)).await,
            // Answered whole (roll Postgres' route does), as its maker; the slot held through it.
            Source::Pg(r) => {
                let ran = self.pg_download(service, &env, r, &saved.query, STREAM_ROWS, &maker, Some("query link".into()), more.clone()).await;
                drop(running);
                ran
            }
        };
        let run = match run {
            Ok(run) => run,
            Err(e @ (Error::Conflict(_) | Error::Refused(..) | Error::TooSoon(..))) if usable(STALE_FOR) => {
                // Still the kept result of the query as it is: an edit during the run dropped it.
                let (sid, e2, q, l, v) = (service.to_string(), env.clone(), saved.id.clone(), link.id.clone(), saved.version);
                let at = kept.as_ref().map(|(_, _, at)| *at);
                let still = self.db(move |s| s.query_result(&sid, &e2, &q, &l, v)).await.ok().flatten().is_some_and(|(_, now)| Some(now) == at);
                return if still { Ok(answer(Some(Stale::Unavailable), Note::Stale).await) } else { Err(failed(e)) };
            }
            Err(e) => return Err(failed(e)),
        };
        match run {
            Download::Whole(a) => {
                let at = code_sql::now_ms();
                // A Postgres' result is kept as a template's is: when it came within RESULT_BYTES.
                if link.max_age > 0 && (source == Source::Template || keeping(&a).len() <= RESULT_BYTES) {
                    let value = keeping(&a);
                    let (sid, e, q, l, ran) = (service.to_string(), env.clone(), saved.id.clone(), link.id.clone(), saved.updated_at);
                    if let Err(e) = self.db(move |s| s.keep_query_result(&sid, &e, &q, &l, ran, &value, at)).await {
                        tracing::warn!(link = %link.id, error = %e, "apps: keeping a link's result");
                    }
                }
                Ok(LinkRead { name: saved.name, at, rows: fit(a, format), stale: None })
            }
            Download::Streamed(s) => Ok(LinkRead {
                name: saved.name,
                at: began,
                rows: match format {
                    None => LinkRows::Rows(s.first(MAX_ROWS).await),
                    Some(f) => LinkRows::File(Download::Streamed(s), f),
                },
                stale: None,
            }),
        }
    }

    /// A Data tab run of saved query `saved` (its `updated_at` as the run read it) that answered
    /// `whole` (none: streamed past its head): an answer that wasn't cut is each of its links' new
    /// kept result; one that was cut drops theirs, so their next read runs it. A failed run leaves
    /// them.
    pub(crate) async fn refreshed(self: &Arc<Self>, service: &str, env: &str, saved: &SavedQuery, whole: Option<&Answer>) {
        let (sid, e, q, ran) = (service.to_string(), env.to_string(), saved.id.clone(), saved.updated_at);
        let r = match whole.filter(|a| a.cut.is_none()) {
            Some(a) => {
                let (value, at) = (keeping(a), code_sql::now_ms());
                self.db(move |s| s.keep_saved_result(&sid, &e, &q, ran, &value, at)).await
            }
            None => self.db(move |s| s.drop_query_results(&sid, &e, &q)).await,
        };
        if let Err(e) = r {
            tracing::warn!(saved = %saved.id, error = %e, "apps: refreshing a saved query's links' results");
        }
    }
}

/// An answer as a kept result is sealed.
fn keeping(a: &Answer) -> String {
    serde_json::to_string(&Keeping { template: a.template, columns: &a.columns, rows: &a.rows, cut: a.cut }).expect("rows serialize")
}

/// A whole answer as a link's read gives it: the Data tab's rows, or the file `format` asks for.
fn fit(a: Answer, format: Option<Format>) -> LinkRows {
    match format {
        None => LinkRows::Rows(interactive(a, MAX_ROWS)),
        Some(f) => LinkRows::File(Download::Whole(a), f),
    }
}

/// What a kept answer writes on its link's row: the read counted (and whether it was stale), only
/// that it was stale (a failed run counted it already).
#[derive(Clone, Copy)]
enum Note {
    Read,
    Stale,
}

/// A run's failure as a link's holder reads it: its status, never its words.
fn failed(e: Error) -> Error {
    match e {
        Error::BadRequest(_) => Error::BadRequest(LINK_FAILED.into()),
        Error::NotFound(_) => Error::NotFound(LINK_FAILED.into()),
        Error::Conflict(_) => Error::Conflict(LINK_FAILED.into()),
        Error::Refused(c, _) => Error::Refused(c, LINK_FAILED.into()),
        Error::TooLarge(_) => Error::TooLarge(LINK_FAILED.into()),
        Error::Forbidden(_) | Error::StepUpRequired(_) | Error::RevealApprovalRequired { .. } | Error::NotAPerson(_) => Error::Forbidden(LINK_FAILED.into()),
        Error::Unavailable(_) => Error::Unavailable(LINK_FAILED.into()),
        Error::TooSoon(n, _) => Error::TooSoon(n, LINK_FAILED.into()),
        Error::Db(_) | Error::Internal(_) => Error::Internal(LINK_FAILED.into()),
    }
}
