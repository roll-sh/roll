//! Async search: `POST <index>/_async_search`, `GET _async_search/<id>`,
//! `GET _async_search/status/<id>`, `DELETE _async_search/<id>`.
//!
//! The search runs through the core search API ([`internal`]) with the submit request's
//! parameters (minus the async ones), so it has exactly the search API's semantics and errors.
//! It always runs to completion before submit answers (roll's searches don't outlive their
//! request), so a response is never partial; `wait_for_completion_timeout` only bounds how long
//! a client is prepared to wait. Results kept with `keep_on_completion` live in
//! [`super::async_results`] until `keep_alive` (5 days by default) passes or they are deleted.
//! Ids have Elasticsearch's format and malformed ones fail the same way.

use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::units::TimeValue;
use crate::xpack::async_results::{self, Entry, Kind};
use crate::xpack::{enc, internal};

const DEFAULT_KEEP_ALIVE_MS: i64 = 5 * 24 * 3600 * 1000;

/// Parameters of the submit request that aren't search parameters.
const ASYNC_PARAMS: &[&str] = &["keep_on_completion", "keep_alive", "wait_for_completion_timeout", "error_trace", "filter_path", "pretty", "human", "format"];

/// The submit's `keep_alive` (a second at least; five days when it has none).
fn keep_alive(ctx: &Ctx) -> EsResult<i64> {
    let ka = ctx.time_param("keep_alive", TimeValue::millis(DEFAULT_KEEP_ALIVE_MS))?;
    if ctx.has_query("keep_alive") && ka.as_millis() < 1000 {
        return Err(EsError::action_request_validation(&[format!("[keep_alive] must be greater or equals than 1 second, got:{}", ctx.query("keep_alive").unwrap_or_default())]));
    }
    Ok(ka.as_millis())
}

/// The search's query string: the submit request's parameters minus the async ones.
pub fn forwarded_query(ctx: &Ctx, drop: &[&str]) -> String {
    let q = ctx.uri.split_once('?').map_or("", |(_, q)| q);
    let mut out = String::new();
    for (k, v) in crate::rest::parse_query(q) {
        if drop.contains(&k.as_str()) {
            continue;
        }
        out.push(if out.is_empty() { '?' } else { '&' });
        out.push_str(&enc(&k));
        out.push('=');
        out.push_str(&enc(&v));
    }
    out
}

pub async fn submit(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let keep_alive = keep_alive(ctx)?;
    let keep = ctx.bool_param("keep_on_completion", false)?;
    ctx.time_param("wait_for_completion_timeout", TimeValue::seconds(1))?;
    let mut errors = vec![];
    if ctx.has_query("scroll") {
        if ctx.opt_bool_param("request_cache")? != Some(false) {
            errors.push("[request_cache] cannot be used in a scroll context".to_string());
        }
        errors.push("[scroll] queries are not supported".to_string());
    }
    if !errors.is_empty() {
        return Err(EsError::action_request_validation(&errors));
    }
    let path = match ctx.path_param("index") {
        Some(i) => format!("/{}/_search", enc(i)),
        None => "/_search".to_string(),
    };
    let uri = path + &forwarded_query(ctx, ASYNC_PARAMS);
    let body = ctx.body()?;
    let start = ctx.now_ms;
    // Saturating: a `keep_alive` past the clock's range (`106751991167d`) keeps the result,
    // where the plain sum would wrap to a time long past.
    let expires = start.saturating_add(keep_alive);
    // As the submitter, a superuser too: a point in time the body names is bound to its opener.
    let (result, failed) = crate::search::noting_failed_shards(internal::as_caller(internal::Caller::client(ctx), internal::call(ctx.cluster, "POST", &uri, body.as_ref()))).await;
    let id = async_results::async_id(&ctx.cluster.node.id);
    let mut m = Map::new();
    let status;
    match result {
        Ok(resp) => {
            let took = resp.get("took").and_then(Value::as_i64).unwrap_or(0);
            m.insert("is_partial".into(), false.into());
            m.insert("is_running".into(), false.into());
            m.insert("start_time_in_millis".into(), start.into());
            m.insert("expiration_time_in_millis".into(), expires.into());
            m.insert("completion_time_in_millis".into(), (start + took).into());
            m.insert("response".into(), resp);
            status = 200;
        }
        Err(e) => {
            status = e.status;
            m.insert("is_partial".into(), true.into());
            m.insert("is_running".into(), false.into());
            m.insert("start_time_in_millis".into(), start.into());
            m.insert("expiration_time_in_millis".into(), expires.into());
            // A search that failed once its shards were known: when it ended, and the response
            // Elasticsearch had by then, which the status reads its shard counts from. One that
            // failed before that (a missing index) has neither, there too.
            if let Some(shards) = failed {
                let done = crate::time::now_millis().max(start);
                m.insert("completion_time_in_millis".into(), done.into());
                m.insert("response".into(), failed_response(done - start, shards, &e));
            }
            let wrapped = EsError::new(e.status, "status_exception", "error while executing search").caused_by(e);
            m.insert("error".into(), wrapped.to_value(false));
        }
    }
    if keep {
        // `AsyncTaskIndexService`'s limit on a stored response (`search.max_async_search_response_size`).
        let max = ctx.state().metadata.cluster_setting("search.max_async_search_response_size").and_then(|v| crate::units::ByteSize::parse(v, "search.max_async_search_response_size").ok()).map_or(10 << 20, |b| b.bytes());
        // The stored copy (charged by the store); `m` itself is the reply.
        let stored = Value::Obj(m.clone());
        if max >= 0 {
            let mut buf = Vec::new();
            crate::json::write::write_json(&mut buf, &stored, false);
            if buf.len() as i64 > max {
                return Err(EsError::illegal_argument(format!("Can't store an async search response larger than [{max}] bytes. This limit can be set by changing the [search.max_async_search_response_size] setting.")));
            }
        }
        ctx.cluster.xpack.results.put(
            id.clone(),
            Entry {
                kind: Kind::Search,
                response: stored,
                start_ms: start,
                expiration_ms: expires,
                bytes: 0,
                extra: Value::from(status as i64),
                owner: async_results::owner(ctx),
            },
            ctx.now_ms,
        )?;
        let mut with_id = Map::new();
        with_id.insert("id".into(), id.into());
        with_id.extend(m);
        m = with_id;
    }
    Ok(Reply::Body(status, Value::Obj(m)))
}

/// The response of a search that failed with `e` on `shards`, as Elasticsearch 9.5.5 answers it
/// beside the error: no hits, no shard successful, the shards' failures as the error groups them.
fn failed_response(took: i64, shards: crate::search::FailedShards, e: &EsError) -> Value {
    let mut counts = Map::new();
    for (k, n) in [("total", shards.total), ("successful", 0), ("skipped", shards.skipped), ("failed", shards.failed)] {
        counts.insert(k.into(), (n as i64).into());
    }
    if let Some((_, failures)) = e.meta().iter().find(|(k, v)| k == "failed_shards" && v.as_array().is_some_and(|a| !a.is_empty())) {
        counts.insert("failures".into(), failures.clone());
    }
    obj! {
        "took" => took,
        "timed_out" => false,
        "terminated_early" => false,
        "num_reduce_phases" => 0,
        "_shards" => Value::Obj(counts),
        "hits" => obj! { "total" => obj! { "value" => 0, "relation" => "gte" }, "max_score" => Value::Null, "hits" => Value::Arr(Vec::new()) },
    }
}

/// `keep_alive` on a get or a status: its opener's result now ends that long from now, sooner as
/// well as later (`AsyncTaskIndexService.updateExpirationTime`). Any time over 0 ms moves it (a
/// second at least is the submit's rule); 0, `-1` and none leave it.
///
/// Elasticsearch 9.5.5 moves the expiry before it checks who asks, so there anyone let in ends or
/// extends somebody else's result with it, a 404 in hand. Here it is the opener's alone: call
/// this only with a result [`async_results::opened_by_caller`].
fn move_expiry(ctx: &Ctx, id: &str, e: &mut Entry, keep_alive: i64) {
    if keep_alive > 0 {
        e.expiration_ms = ctx.now_ms.saturating_add(keep_alive);
        ctx.cluster.xpack.results.set_expiry(id, e.expiration_ms);
    }
}

/// The stored result the request names, if the caller opened it: anyone else's answers as a
/// missing one (`AsyncTaskIndexService.ensureAuthenticatedUserIsSame`), whatever their roles.
fn stored(ctx: &Ctx) -> EsResult<(String, Entry)> {
    let id = ctx.path_param("id").unwrap_or_default().to_string();
    async_results::check_id(&id)?;
    match async_results::get_own(ctx, &id, Kind::Search)? {
        Some(e) => Ok((id, e)),
        None => Err(EsError::resource_not_found(id)),
    }
}

/// [`stored`] for the status alone: also somebody else's, to a caller with cluster `monitor`
/// ([`async_results::get_for_status`]).
fn stored_for_status(ctx: &Ctx) -> EsResult<(String, Entry)> {
    let id = ctx.path_param("id").unwrap_or_default().to_string();
    async_results::check_id(&id)?;
    match async_results::get_for_status(ctx, &id, Kind::Search)? {
        Some(e) => Ok((id, e)),
        None => Err(EsError::resource_not_found(id)),
    }
}

/// The HTTP status the stored search answered with.
fn stored_status(e: &Entry) -> i64 {
    e.extra.as_i64().unwrap_or(200)
}

fn with_id(id: &str, v: &Value, expiration: i64) -> Map {
    let mut m = Map::new();
    m.insert("id".into(), id.into());
    if let Value::Obj(src) = v {
        for (k, val) in src {
            if k == "expiration_time_in_millis" {
                m.insert(k.clone(), expiration.into());
            } else {
                m.insert(k.clone(), val.clone());
            }
        }
    }
    m
}

pub fn get(ctx: &Ctx) -> EsResult<Reply> {
    ctx.time_param("wait_for_completion_timeout", TimeValue::millis(-1))?;
    let ka = ctx.time_param("keep_alive", TimeValue::millis(-1))?.as_millis();
    let (id, mut e) = stored(ctx)?;
    move_expiry(ctx, &id, &mut e, ka);
    let status = stored_status(&e) as u16;
    Ok(Reply::Body(status, Value::Obj(with_id(&id, &e.response, e.expiration_ms))))
}

pub fn status(ctx: &Ctx) -> EsResult<Reply> {
    let ka = ctx.time_param("keep_alive", TimeValue::millis(-1))?.as_millis();
    let (id, mut e) = stored_for_status(ctx)?;
    // The opener's alone: `monitor` reads anyone's status and moves nobody's expiry.
    if async_results::opened_by_caller(ctx, &e) {
        move_expiry(ctx, &id, &mut e, ka);
    }
    let r = &e.response;
    let mut m = Map::new();
    m.insert("id".into(), id.into());
    m.insert("is_running".into(), false.into());
    for k in ["is_partial", "start_time_in_millis", "expiration_time_in_millis", "completion_time_in_millis"] {
        if let Some(v) = r.get(k) {
            m.insert(k.into(), if k == "expiration_time_in_millis" { e.expiration_ms.into() } else { v.clone() });
        }
    }
    let status = stored_status(&e);
    // Only what Elasticsearch's status holds, since `monitor` reads anyone's: the four shard
    // counts, never the stored `_shards` (it carries `failures`: the shards' errors, with index
    // names and what the query said), and never the stored `error`, for the opener either.
    // Always there: zeros for a search that failed before its shards were known.
    let shards = r.get("response").and_then(|x| x.get("_shards"));
    let mut counts = Map::new();
    for k in ["total", "successful", "skipped", "failed"] {
        counts.insert(k.into(), shards.and_then(|s| s.get(k)).and_then(Value::as_i64).unwrap_or(0).into());
    }
    m.insert("_shards".into(), Value::Obj(counts));
    m.insert("completion_status".into(), status.into());
    Reply::ok(Value::Obj(m))
}

pub fn delete(ctx: &Ctx) -> EsResult<Reply> {
    let id = ctx.path_param("id").unwrap_or_default().to_string();
    async_results::check_id(&id)?;
    if async_results::remove_own(ctx, &id, Kind::Search) {
        Reply::ok(obj! { "acknowledged" => true })
    } else {
        Err(EsError::resource_not_found(id))
    }
}
