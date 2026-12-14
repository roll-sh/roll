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
//! [`RESULT_BYTES`] of the client's output; one bigger runs every read. Its query's edit, the
//! query, the link or its environment going, a key rotation, or the query run in the Data tab (the
//! admin's refresh) drops it, and a run of a query edited meanwhile keeps nothing. A link runs its
//! query at most once every [`FLOOR`] (a 429 sooner; a kept result doesn't count) and answers at
//! most [`READS_A_MINUTE`] reads a minute of any kind, on the service's owner, where every read
//! runs.

use crate::integrations::Acting;
use crate::template::Template;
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

/// No `Debug`: its text can hold a value.
#[derive(Serialize, Clone)]
pub struct SavedQuery {
    pub id: String,
    pub name: String,
    pub query: String,
    pub created_at: i64,
    pub updated_at: i64,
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
}

/// What a link's read answers: its saved query's name, when its rows were read (milliseconds),
/// and the rows.
pub struct LinkRead {
    pub name: String,
    pub at: i64,
    pub rows: LinkRows,
}

pub enum LinkRows {
    /// No `format`: the Data tab's answer (500 rows and 1 MiB at most).
    Rows(Answer),
    /// A download, as the `format` asked.
    File(Download, Format),
}

/// A kept result, as sealed.
#[derive(Deserialize)]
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

fn name_of(o: &serde_json::Map<String, Value>) -> Result<String> {
    o.get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| (1..=MAX_NAME).contains(&n.chars().count()) && !n.chars().any(char::is_control))
        .map(str::to_string)
        .ok_or_else(|| Error::BadRequest(format!("name is 1–{MAX_NAME} characters on one line")))
}

impl Apps {
    /// `GET …/template/queries`: `env`'s saved queries by name, with their text.
    pub async fn saved_queries(self: &Arc<Self>, service: &str, env: &str) -> Result<Vec<SavedQuery>> {
        let (sid, e) = (service.to_string(), env.to_string());
        self.db(move |s| {
            s.environment(&sid, &e)?;
            s.saved_queries(&sid, &e)
        })
        .await
    }

    /// `POST …/template/queries {name, query}`: checked as a run checks it, before it's kept.
    pub async fn save_query(self: &Arc<Self>, service: &str, env: &str, body: Value) -> Result<SavedQuery> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["name", "query"])?;
        let name = name_of(&o)?;
        let query = o.get("query").and_then(Value::as_str).ok_or_else(|| Error::BadRequest("query is the statement (MySQL) or the JSON query (MongoDB) to keep".into()))?.to_string();
        self.checked_query(service, &query).await?;
        let (sid, e) = (service.to_string(), env.to_string());
        self.db(move |s| {
            s.environment(&sid, &e)?;
            s.add_saved_query(&sid, &e, &name, &query)
        })
        .await
    }

    /// `PATCH …/template/queries/{q} {name?, query?}`: renamed, its text changed (checked as a save
    /// checks it, and sealed again), or both. Its links run the new text from then on.
    pub async fn change_saved_query(self: &Arc<Self>, service: &str, env: &str, id: &str, body: Value) -> Result<SavedQuery> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["name", "query"])?;
        let name = o.contains_key("name").then(|| name_of(&o)).transpose()?;
        let query = match o.get("query") {
            None => None,
            Some(Value::String(q)) => Some(q.clone()),
            Some(_) => return Err(Error::BadRequest("query is the statement (MySQL) or the JSON query (MongoDB) to keep".into())),
        };
        if name.is_none() && query.is_none() {
            return Err(Error::BadRequest("give its new name, its new query, or both".into()));
        }
        if let Some(q) = &query {
            self.checked_query(service, q).await?;
        }
        let (sid, e, i) = (service.to_string(), env.to_string(), id.to_string());
        self.db(move |s| s.change_saved_query(&sid, &e, &i, name.as_deref(), query.as_deref())).await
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

    /// The live link of `service` with `token`, and its environment: one whose maker may still
    /// make it ([`crate::integrations::LinkMakers`], asked now, never cached; a link with no maker
    /// reads for nobody). Anything else is the same 404 as an unknown token; an expired one says
    /// so (only its holder gets that far).
    pub async fn query_link_live(self: &Arc<Self>, service: &str, token: &str) -> Result<(String, QueryLink)> {
        let none = || Error::NotFound("no such link".into());
        let (sid, hash) = (service.to_string(), crate::public::token_hash(token));
        let (env, link, maker) = self.db(move |s| s.query_link_by_hash(&sid, &hash)).await?.ok_or_else(none)?;
        let maker = maker.as_deref().and_then(Acting::from_kept).ok_or_else(none)?;
        let reaches = match self.link_makers() {
            Some(m) => m.reaches(&maker, service, &env, &link.saved).await,
            None => maker == Acting::Operator,
        };
        if !reaches {
            return Err(none());
        }
        if link.expires_at <= code_sql::now_ms() {
            return Err(Error::NotFound("this link has expired: ask for a new one".into()));
        }
        Ok((env, link))
    }

    /// `GET /v1/apps/query-links/{service}/{token}[?format=…]`: the link's saved query's last
    /// result while it's younger than the link's `max_age`, or the query run as any is (up to
    /// [`STREAM_ROWS`] rows, streamed past its head), audited as the link: its name and rows. A run
    /// holds the link's slot until it ends, whether or not its reader stays. A failed run answers
    /// [`LINK_FAILED`] with the status it had, never the server's words; it's never kept.
    pub async fn shared_query(self: &Arc<Self>, service: &str, token: &str, format: Option<Format>) -> Result<LinkRead> {
        let (env, link) = self.query_link_live(service, token).await?;
        count_read(&link.id)?;
        let (sid, e, q) = (service.to_string(), env.clone(), link.saved.clone());
        let saved = self.db(move |s| s.saved_query(&sid, &e, &q)).await.map_err(|_| Error::NotFound("no such link".into()))?;
        let fit = |a: Answer| match format {
            None => LinkRows::Rows(interactive(a, MAX_ROWS)),
            Some(f) => LinkRows::File(Download::Whole(a), f),
        };
        let more = vec![("saved", json!(saved.id)), ("link", json!(link.id))];
        if link.max_age > 0 {
            let (sid, e, q, l) = (service.to_string(), env.clone(), saved.id.clone(), link.id.clone());
            let kept = self.db(move |s| s.query_result(&sid, &e, &q, &l)).await?;
            let fresh = kept.filter(|(_, at)| code_sql::now_ms() - at < link.max_age * 1000);
            if let Some((value, at)) = fresh
                && let Ok(k) = serde_json::from_str::<Kept>(&value)
                && let Ok(t) = Template::parse(&k.template)
            {
                let id = link.id.clone();
                let _ = self.db(move |s| s.query_link_read(&id)).await;
                if let Some(reads) = kept_read(&link.id) {
                    let mut data = json!({ "template": t.name(), "rows": k.rows.len(), "cut": k.cut, "failed": false, "kept": true, "reads": reads });
                    for (k, v) in &more {
                        data[*k] = v.clone();
                    }
                    self.audit("template.queried", service, &env, Some("query link".into()), data).await;
                }
                let a = Answer { template: t.name(), columns: k.columns, rows: k.rows, cut: k.cut, limit: STREAM_ROWS, took_ms: 0 };
                return Ok(LinkRead { name: saved.name, at, rows: fit(a) });
            }
        }
        let running = start_run(&link.id)?;
        let id = link.id.clone();
        let _ = self.db(move |s| s.query_link_read(&id)).await;
        let began = code_sql::now_ms();
        // A result that could be kept is read whole first, up to what a kept one may come from.
        let head = if link.max_age > 0 { RESULT_BYTES } else { HEAD };
        let run = self.stream_query(service, &env, &saved.query, STREAM_ROWS, head, Some("query link".into()), more, Box::new(running)).await.map_err(failed)?;
        match run {
            Download::Whole(a) => {
                let at = code_sql::now_ms();
                if link.max_age > 0 {
                    let value = serde_json::to_string(&Keeping { template: a.template, columns: &a.columns, rows: &a.rows, cut: a.cut }).expect("rows serialize");
                    let (sid, e, q, l, ran) = (service.to_string(), env.clone(), saved.id.clone(), link.id.clone(), saved.updated_at);
                    if let Err(e) = self.db(move |s| s.keep_query_result(&sid, &e, &q, &l, ran, &value, at)).await {
                        tracing::warn!(link = %link.id, error = %e, "apps: keeping a link's result");
                    }
                }
                Ok(LinkRead { name: saved.name, at, rows: fit(a) })
            }
            Download::Streamed(s) => Ok(LinkRead {
                name: saved.name,
                at: began,
                rows: match format {
                    None => LinkRows::Rows(s.first(MAX_ROWS).await),
                    Some(f) => LinkRows::File(Download::Streamed(s), f),
                },
            }),
        }
    }
}

/// A run's failure as a link's holder reads it: its status, never its words.
fn failed(e: Error) -> Error {
    match e {
        Error::BadRequest(_) => Error::BadRequest(LINK_FAILED.into()),
        Error::NotFound(_) => Error::NotFound(LINK_FAILED.into()),
        Error::Conflict(_) => Error::Conflict(LINK_FAILED.into()),
        Error::Refused(c, _) => Error::Refused(c, LINK_FAILED.into()),
        Error::TooLarge(_) => Error::TooLarge(LINK_FAILED.into()),
        Error::Forbidden(_) => Error::Forbidden(LINK_FAILED.into()),
        Error::Unavailable(_) => Error::Unavailable(LINK_FAILED.into()),
        Error::TooSoon(n, _) => Error::TooSoon(n, LINK_FAILED.into()),
        Error::Db(_) | Error::Internal(_) => Error::Internal(LINK_FAILED.into()),
    }
}
