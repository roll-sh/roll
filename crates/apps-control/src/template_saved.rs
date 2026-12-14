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

use crate::integrations::Acting;
use crate::template_data::{Answer, MAX_ROWS};
use crate::{Apps, Error, Result};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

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
}

/// The links whose query runs now: one run a link at a time, so a link passed around wakes one
/// read, not a crowd's.
static RUNNING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

struct Running(String);

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.lock().remove(&self.0);
    }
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

    /// `POST …/template/queries/{q}/links {days?}`: a link for `days` (1–90, default 7), its
    /// path (with the token) answered once. `maker` is who it reads as, asked again on every read.
    pub async fn add_query_link(self: &Arc<Self>, service: &str, env: &str, saved: &str, body: Value, actor: Option<String>, maker: Acting) -> Result<Value> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["days"])?;
        let days = match o.get("days") {
            None | Some(Value::Null) => LINK_DAYS,
            Some(d) => d.as_i64().filter(|d| (1..=MAX_LINK_DAYS).contains(d)).ok_or_else(|| Error::BadRequest(format!("days is 1–{MAX_LINK_DAYS} (default {LINK_DAYS})")))?,
        };
        let token = crate::hooks::new_token();
        let hash = crate::public::token_hash(&token);
        let (sid, e, q) = (service.to_string(), env.to_string(), saved.to_string());
        let link = self
            .db(move |s| {
                let expires = s.now()? + days * DAY_MS;
                s.add_query_link(&sid, &e, &q, &hash, expires, actor.as_deref(), &maker.as_kept())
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

    /// `GET /v1/apps/query-links/{service}/{token}`: the link's saved query run as any is, up to
    /// [`MAX_ROWS`] rows, audited as the link: its name and rows. A failed run answers
    /// [`LINK_FAILED`] with the status it had, never the server's words.
    pub async fn shared_query(self: &Arc<Self>, service: &str, token: &str) -> Result<(String, Answer)> {
        let (env, link) = self.query_link_live(service, token).await?;
        if !RUNNING.lock().insert(link.id.clone()) {
            return Err(Error::Conflict("this link's query is running: try again in a moment".into()));
        }
        // The run owns the slot: a holder who drops the request doesn't free it while the query
        // still runs in the instance.
        let running = Running(link.id.clone());
        let (me, service) = (self.clone(), service.to_string());
        let run = tokio::spawn(async move {
            let _running = running;
            let (sid, e, q) = (service.clone(), env.clone(), link.saved.clone());
            let saved = me.db(move |s| s.saved_query(&sid, &e, &q)).await.map_err(|_| Error::NotFound("no such link".into()))?;
            let id = link.id.clone();
            let _ = me.db(move |s| s.query_link_read(&id)).await;
            let more = [("saved", json!(saved.id)), ("link", json!(link.id))];
            let answer = me.run_query(&service, &env, &saved.query, MAX_ROWS, Some("query link".into()), &more).await.map_err(failed)?;
            Ok((saved.name, answer))
        });
        run.await.map_err(|e| Error::Internal(format!("a link's run stopped: {e}")))?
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
        Error::Db(_) | Error::Internal(_) => Error::Internal(LINK_FAILED.into()),
    }
}
