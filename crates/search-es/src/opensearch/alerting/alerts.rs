//! Alerts (`Alert`): their documents in `.opendistro-alerting-alerts` and the history indices,
//! `GET _plugins/_alerting/monitors/alerts` and `_acknowledge/alerts`.

use super::{ALERTS_INDEX, ALL_ALERTS, HISTORY_WRITE, alerting};
use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::xpack::{enc, internal};

/// The alert schema version the plugin writes.
const SCHEMA_VERSION: i64 = 6;

/// An alert read back: its document id, `_version` and body.
#[derive(Clone)]
pub(crate) struct Stored {
    pub id: String,
    pub version: i64,
    pub alert: Map,
}

impl Stored {
    pub fn state(&self) -> &str {
        self.alert.get("state").and_then(Value::as_str).unwrap_or_default()
    }

    pub fn trigger_id(&self) -> &str {
        self.alert.get("trigger_id").and_then(Value::as_str).unwrap_or_default()
    }

    /// A bucket-level alert's bucket keys, joined as the plugin keys them (`#`).
    pub fn bucket_hash(&self) -> Option<String> {
        let keys = self.alert.get("agg_alert_content")?.get("bucket_keys")?.as_array()?;
        Some(keys.iter().map(Value::to_es_string).collect::<Vec<_>>().join("#"))
    }

    /// The alert as a template argument (`Alert.asTemplateArg`).
    pub fn template(&self) -> Value {
        let a = &self.alert;
        let g = |k: &str| a.get(k).cloned().unwrap_or(Value::Null);
        let mut m = obj! {
            "_id" => self.id.clone(), "_version" => self.version, "state" => g("state"), "error_message" => g("error_message"),
            "severity" => g("severity"), "start_time" => g("start_time"), "last_notification_time" => g("last_notification_time"),
            "end_time" => g("end_time"), "acknowledged_time" => g("acknowledged_time"), "action_execution_results" => g("action_execution_results"),
        };
        if let (Value::Obj(m), Some(c)) = (&mut m, a.get("agg_alert_content")) {
            m.insert("agg_alert_content".into(), c.clone());
            m.insert("bucket_keys".into(), c.get("bucket_keys").cloned().unwrap_or(Value::Null));
        }
        m
    }
}

/// What a new alert is made of.
pub(crate) struct New<'a> {
    pub monitor_id: &'a str,
    pub monitor_version: i64,
    pub monitor_name: &'a Value,
    pub execution_id: &'a str,
    pub user: Value,
    pub trigger_id: &'a str,
    pub trigger_name: &'a Value,
    pub severity: &'a Value,
    pub state: &'a str,
    pub error: Option<String>,
    pub finding_ids: Vec<Value>,
    pub related_doc_ids: Vec<Value>,
    pub agg: Option<Value>,
    pub now: i64,
}

/// A new alert document, in the plugin's field order (`Alert.toXContent`).
pub(crate) fn new_alert(n: New<'_>) -> Map {
    let mut m = Map::new();
    m.insert("id".into(), "".into());
    m.insert("version".into(), (-1i64).into());
    m.insert("monitor_id".into(), n.monitor_id.into());
    m.insert("workflow_id".into(), "".into());
    m.insert("workflow_name".into(), "".into());
    m.insert("associated_alert_ids".into(), Value::Arr(vec![]));
    m.insert("schema_version".into(), SCHEMA_VERSION.into());
    m.insert("monitor_version".into(), n.monitor_version.into());
    m.insert("monitor_name".into(), n.monitor_name.clone());
    m.insert("execution_id".into(), n.execution_id.into());
    m.insert("monitor_user".into(), n.user);
    m.insert("trigger_id".into(), n.trigger_id.into());
    m.insert("trigger_name".into(), n.trigger_name.clone());
    m.insert("finding_ids".into(), Value::Arr(n.finding_ids));
    m.insert("related_doc_ids".into(), Value::Arr(n.related_doc_ids));
    m.insert("state".into(), n.state.into());
    m.insert("error_message".into(), n.error.map(Value::from).unwrap_or(Value::Null));
    m.insert("alert_history".into(), Value::Arr(vec![]));
    m.insert("severity".into(), n.severity.clone());
    m.insert("action_execution_results".into(), Value::Arr(vec![]));
    m.insert("start_time".into(), n.now.into());
    m.insert("last_notification_time".into(), n.now.into());
    m.insert("end_time".into(), Value::Null);
    m.insert("acknowledged_time".into(), Value::Null);
    if let Some(a) = n.agg {
        m.insert("agg_alert_content".into(), a);
    }
    m
}

/// How many alerts one search page reads (a few in tests, so paging runs).
const PAGE: i64 = if cfg!(test) { 2 } else { 1_000 };

/// A monitor's alerts in the active alerts index (every page; a monitor keeps at most
/// [`super::run::MAX_ACTIVE`] of them, so this is bounded). A deleted monitor's are moved a page
/// at a time ([`retire_monitor`]).
pub(crate) async fn active(cluster: &Cluster, monitor_id: &str) -> EsResult<Vec<Stored>> {
    if !cluster.state().metadata.indices.contains_key(ALERTS_INDEX) {
        return Ok(Vec::new());
    }
    let mut out: Vec<Stored> = Vec::new();
    let mut after: Option<Value> = None;
    loop {
        let mut body = obj! { "size" => PAGE, "version" => true, "query" => obj! { "term" => obj! { "monitor_id" => monitor_id } }, "sort" => crate::arr![obj! { "start_time" => "asc" }, obj! { "id" => "asc" }] };
        if let (Some(a), Value::Obj(m)) = (&after, &mut body) {
            m.insert("search_after".into(), a.clone());
        }
        let r = internal::call_system(cluster, "POST", &format!("/{ALERTS_INDEX}/_search?routing={}", enc(monitor_id)), Some(&body)).await?;
        let page = hits(&r);
        let last = r.pointer(&["hits", "hits"]).and_then(Value::as_array).and_then(|h| h.last()).and_then(|h| h.get("sort")).cloned();
        let full = page.len() as i64 == PAGE;
        out.extend(page);
        match (full, last) {
            (true, Some(l)) => after = Some(l),
            _ => return Ok(out),
        }
    }
}

/// How many unacknowledged alerts a monitor has in the active index (what its cap counts: an
/// acknowledged alert makes room).
pub(crate) async fn count(cluster: &Cluster, monitor_id: &str) -> EsResult<usize> {
    if !cluster.state().metadata.indices.contains_key(ALERTS_INDEX) {
        return Ok(0);
    }
    let body = obj! { "query" => obj! { "bool" => obj! {
        "filter" => crate::arr![obj! { "term" => obj! { "monitor_id" => monitor_id } }],
        "must_not" => crate::arr![obj! { "term" => obj! { "state" => "ACKNOWLEDGED" } }],
    } } };
    let r = internal::call_system(cluster, "POST", &format!("/{ALERTS_INDEX}/_count?routing={}", enc(monitor_id)), Some(&body)).await?;
    Ok(r.get("count").and_then(Value::as_i64).unwrap_or(0).max(0) as usize)
}

/// The first page of a monitor's active alerts.
async fn first_page(cluster: &Cluster, monitor_id: &str) -> EsResult<Vec<Stored>> {
    if !cluster.state().metadata.indices.contains_key(ALERTS_INDEX) {
        return Ok(Vec::new());
    }
    let body = obj! { "size" => PAGE, "version" => true, "query" => obj! { "term" => obj! { "monitor_id" => monitor_id } }, "sort" => crate::arr![obj! { "start_time" => "asc" }, obj! { "id" => "asc" }] };
    let r = internal::call_system(cluster, "POST", &format!("/{ALERTS_INDEX}/_search?routing={}", enc(monitor_id)), Some(&body)).await?;
    Ok(hits(&r))
}

/// Some of a monitor's active alerts, by id.
async fn by_ids(cluster: &Cluster, monitor_id: &str, ids: &[String]) -> EsResult<Vec<Stored>> {
    if ids.is_empty() || !cluster.state().metadata.indices.contains_key(ALERTS_INDEX) {
        return Ok(Vec::new());
    }
    let body = obj! {
        "size" => ids.len(), "version" => true,
        "query" => obj! { "bool" => obj! { "filter" => crate::arr![obj! { "term" => obj! { "monitor_id" => monitor_id } }, obj! { "ids" => obj! { "values" => Value::Arr(ids.iter().map(Value::from).collect()) } }] } },
    };
    let r = internal::call_system(cluster, "POST", &format!("/{ALERTS_INDEX}/_search?routing={}", enc(monitor_id)), Some(&body)).await?;
    Ok(hits(&r))
}

fn hits(r: &Value) -> Vec<Stored> {
    r.pointer(&["hits", "hits"])
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|h| {
            Some(Stored {
                id: h.get("_id")?.to_es_string(),
                version: h.get("_version").and_then(Value::as_i64).unwrap_or(1),
                alert: h.get("_source")?.as_object()?.clone(),
            })
        })
        .collect()
}

/// A new alert's id: document-level alerts are named by a random UUID, the others by an index id.
pub(crate) fn new_id(alert: &Map) -> String {
    if alert.get("related_doc_ids").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) { super::run::random_uuid() } else { crate::meta::names::time_based_id() }
}

/// One `_bulk` of alert writes into `index`, refreshed (each alert's `id` field set to its id).
async fn bulk(cluster: &Cluster, index: &str, alerts: Vec<(String, Map)>) -> EsResult<()> {
    if alerts.is_empty() {
        return Ok(());
    }
    let mut body = String::new();
    for (id, mut a) in alerts {
        let routing = a.get("monitor_id").map(Value::to_es_string).unwrap_or_default();
        a.insert("id".into(), id.clone().into());
        body.push_str(&obj! { "index" => obj! { "_index" => index, "_id" => id, "routing" => routing } }.to_json());
        body.push('\n');
        body.push_str(&Value::Obj(a).to_json());
        body.push('\n');
    }
    let r = internal::call_ndjson_system(cluster, "/_bulk?refresh=true", body).await?;
    bulk_errors(&r)
}

fn bulk_errors(r: &Value) -> EsResult<()> {
    if r.get("errors").and_then(Value::as_bool) != Some(true) {
        return Ok(());
    }
    let first = r.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(|i| i.as_object()?.values().next()?.get("error")).next();
    let reason = first.and_then(|e| e.get("reason")).map(Value::to_es_string).unwrap_or_else(|| "an alert write failed".into());
    Err(EsError::illegal_state(format!("saving alerts failed: {reason}")))
}

/// Writes alerts to the active index in one refreshed `_bulk` (each `id` field set).
pub(crate) async fn save_many(cluster: &Cluster, alerts: Vec<(String, Map)>) -> EsResult<()> {
    bulk(cluster, ALERTS_INDEX, alerts).await
}

/// Moves alerts to the history (they completed, or their monitor went): written there, then
/// removed from the active index.
pub(crate) async fn to_history_many(cluster: &Cluster, alerts: Vec<(String, Map)>, now: i64) -> EsResult<()> {
    if alerts.is_empty() {
        return Ok(());
    }
    super::ensure_history(cluster, now).await?;
    let mut deletes = String::new();
    for (id, a) in &alerts {
        let routing = a.get("monitor_id").map(Value::to_es_string).unwrap_or_default();
        deletes.push_str(&obj! { "delete" => obj! { "_index" => ALERTS_INDEX, "_id" => id.clone(), "routing" => routing } }.to_json());
        deletes.push('\n');
    }
    bulk(cluster, HISTORY_WRITE, alerts).await?;
    let r = internal::call_ndjson_system(cluster, "/_bulk?refresh=true", deletes).await?;
    // An alert already gone from the active index is fine.
    let failed = r.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(|i| i.get("delete")).any(|d| d.get("error").is_some() && d.get("status").and_then(Value::as_i64) != Some(404));
    if failed { bulk_errors(&r) } else { Ok(()) }
}

/// A deleted monitor's alerts: moved to the history as `DELETED`, a page at a time (each page
/// leaves the active index before the next is read).
pub(crate) async fn retire_monitor(cluster: &Cluster, monitor_id: &str, now: i64) -> EsResult<()> {
    loop {
        let page = first_page(cluster, monitor_id).await?;
        if page.is_empty() {
            return Ok(());
        }
        let moved = page
            .into_iter()
            .map(|a| {
                let mut alert = a.alert;
                alert.insert("state".into(), "DELETED".into());
                alert.insert("version".into(), a.version.into());
                (a.id, alert)
            })
            .collect();
        to_history_many(cluster, moved, now).await?;
    }
}

/// An alert as the alerts API prints it: its document's version, no `monitor_user`.
fn shown(a: &Stored) -> Value {
    let mut m = a.alert.clone();
    m.shift_remove("monitor_user");
    m.insert("version".into(), a.version.into());
    Value::Obj(m)
}

pub async fn get(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let mut filters = Vec::new();
    if let Some(id) = ctx.param("monitorId").filter(|s| !s.is_empty()) {
        filters.push(obj! { "term" => obj! { "monitor_id" => id } });
    }
    if let Some(ids) = ctx.param("monitorIds").filter(|s| !s.is_empty()) {
        filters.push(obj! { "terms" => obj! { "monitor_id" => Value::Arr(ids.split(',').map(Value::from).collect()) } });
    }
    for (param, field) in [("alertState", "state"), ("severityLevel", "severity")] {
        if let Some(v) = ctx.param(param).filter(|v| *v != "ALL" && !v.is_empty()) {
            filters.push(obj! { "term" => obj! { field => v } });
        }
    }
    let mut must = Vec::new();
    if let Some(s) = ctx.param("searchString").filter(|s| !s.is_empty()) {
        must.push(obj! { "query_string" => obj! { "query" => format!("*{s}*"), "default_operator" => "AND", "fields" => crate::arr!["monitor_name", "trigger_name"] } });
    }
    let sort_field = ctx.param("sortString").unwrap_or("monitor_name.keyword");
    let order = if ctx.param("sortOrder").is_some_and(|o| o.eq_ignore_ascii_case("desc")) { "desc" } else { "asc" };
    let mut sort = obj! { "order" => order };
    if let (Some(m), Value::Obj(s)) = (ctx.param("missing"), &mut sort) {
        s.insert("missing".into(), m.into());
    }
    let body = obj! {
        "from" => ctx.int_param("startIndex", 0)?.max(0), "size" => ctx.int_param("size", 10)?.max(0), "version" => true,
        "query" => obj! { "bool" => obj! { "must" => Value::Arr(must), "filter" => Value::Arr(filters) } },
        "sort" => crate::arr![obj! { sort_field => sort }],
    };
    let r = internal::call_system(ctx.cluster, "POST", &format!("/{ALL_ALERTS}/_search?expand_wildcards=all&ignore_unavailable=true"), Some(&body)).await?;
    let total = r.pointer(&["hits", "total", "value"]).and_then(Value::as_i64).unwrap_or(0);
    let alerts: Vec<Value> = hits(&r).iter().map(shown).collect();
    Reply::ok(obj! { "alerts" => Value::Arr(alerts), "totalAlerts" => total })
}

pub async fn acknowledge(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let monitor_id = ctx.path_param("monitor_id").unwrap_or_default().to_string();
    let body = ctx.body_map()?.unwrap_or_default();
    let ids: Vec<String> = body.get("alerts").and_then(Value::as_array).into_iter().flatten().map(Value::to_es_string).collect();
    if ids.is_empty() {
        return Err(EsError::illegal_argument("You must provide at least one alert id."));
    }
    if super::read(ctx.cluster, &monitor_id).await?.is_none() {
        return Err(alerting(500, "org.opensearch.ResourceNotFoundException", format!("No monitor found with id [{monitor_id}]")));
    }
    let found = by_ids(ctx.cluster, &monitor_id, &ids).await?;
    let (mut success, mut failed) = (Vec::new(), Vec::new());
    for id in &ids {
        let reason = match found.iter().find(|a| &a.id == id) {
            None => Some(format!("Alert: {id} does not exist (it may have already completed).")),
            Some(a) if a.state() == "ACKNOWLEDGED" => Some("Alert has already been acknowledged.".to_string()),
            Some(a) if !matches!(a.state(), "ACTIVE" | "ERROR") => Some(format!("Alert: {id} is in state {}", a.state())),
            Some(a) => {
                let mut alert = a.alert.clone();
                alert.insert("state".into(), "ACKNOWLEDGED".into());
                alert.insert("acknowledged_time".into(), ctx.now_ms.into());
                // A document-level alert never completes: acknowledged, it moves to the history at
                // once, as 3.9.0 moves it (still listed, as `ACKNOWLEDGED`).
                if alert.get("related_doc_ids").and_then(Value::as_array).is_some_and(|d| !d.is_empty()) {
                    to_history_many(ctx.cluster, vec![(id.clone(), alert)], ctx.now_ms).await?;
                } else {
                    save_many(ctx.cluster, vec![(id.clone(), alert)]).await?;
                }
                success.push(Value::from(id.clone()));
                None
            }
        };
        if let Some(r) = reason {
            failed.push(obj! { id.clone() => obj! { "failed_reason" => r } });
        }
    }
    Reply::ok(obj! { "success" => Value::Arr(success), "failed" => Value::Arr(failed) })
}
