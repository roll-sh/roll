//! OpenSearch's Alerting plugin (`_plugins/_alerting`, with its `_opendistro/_alerting`
//! aliases): monitors, their runs and the alerts they raise, as OpenSearch 3.9.0 answers them
//! (`tests/fixtures/rest/os_alerting.json`).
//!
//! **Storage, as the plugin keeps it.** A monitor is the document `{"monitor": …}` of the hidden
//! `.opendistro-alerting-config` index (its `_version`, `_seq_no` and `_primary_term` are that
//! document's, and `_search` searches the index). Alerts are documents of
//! `.opendistro-alerting-alerts` routed by their monitor's id; an alert that completes, or whose
//! monitor is deleted, moves to `.opendistro-alerting-alert-history-<yyyy.MM.dd>-1` through the
//! write alias `.opendistro-alerting-alert-history-write`. The mappings are the plugin's.
//!
//! **Running.** What the scheduler needs lives in the cluster metadata, one record per monitor
//! (family [`JOBS`]): its schedule and next run, who stored it (a user, or `superuser`,
//! recorded as such), the `_seq_no`/`_primary_term` of the document the API wrote, and a
//! document-level monitor's position per shard. The cluster's job scheduler
//! ([`crate::opensearch::jobs`]) starts due monitors on the cluster's owner, each on a task of its
//! own (at most [`MAX_RUNNING`] at once, so ISM, ILM and Watcher never wait on a slow webhook),
//! setting the next run first: a run that fails never makes the monitor due again at once, and
//! repeated failures back off. It sleeps until the next one and wakes a sleeping cluster for it,
//! so monitors run on one node only and survive unloads and takeovers. A branch's copies of its
//! parent's monitors are paused ([`crate::branch::mark_inherited`]) until put again. [`run`] runs the three monitor types (query, bucket and document level), their
//! painless triggers and their actions, and keeps the alerts' states (`ACTIVE`, `ACKNOWLEDGED`,
//! `COMPLETED`, `ERROR`, `DELETED`) and throttles as the plugin does.
//!
//! **Security.** The alerting and notification indices are restricted, as the security plugin
//! keeps them system indices: only these APIs write them. A monitor runs its searches as the user
//! who stored it, at that user's rights at each run
//! ([`crate::xpack::internal::principal_refusal`] first, then
//! [`crate::xpack::internal::as_principal`]: document and field level security and masking
//! apply). The user is kept in the job record only (the index and the alerts keep no creator),
//! and a monitor document without a job record, or changed since the API wrote it, never runs
//! ([`owner`]): its run fails as refused. Actions send through the Notifications plugin's
//! channels ([`super::notifications`]); the alert and its throttle are saved before they send.
//!
//! **Not yet:** workflows (composite monitors), cluster-metrics and PPL monitors, findings
//! (`_plugins/_alerting/findings`), comments, the legacy destinations API, and bucket-level
//! `action_execution_policy` scopes other than per alert.

pub mod alerts;
pub mod run;
#[cfg(test)]
mod tests;

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::meta::ClusterState;
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::routes::Api;
use crate::xpack::{internal, store};

pub const CONFIG_INDEX: &str = ".opendistro-alerting-config";
pub const ALERTS_INDEX: &str = ".opendistro-alerting-alerts";
pub const HISTORY_WRITE: &str = ".opendistro-alerting-alert-history-write";
/// Every alert index (active and history): what `GET …/monitors/alerts` reads.
pub const ALL_ALERTS: &str = ".opendistro-alerting-alert*";
/// One record per monitor: `next_run`, `user`, `run_context`.
pub const JOBS: &str = "alerting.job";

const CONFIG_MAPPING: &str = include_str!("config_mapping.json");
const ALERT_MAPPING: &str = include_str!("alert_mapping.json");

pub fn implemented(api: Api) -> bool {
    matches!(
        api,
        Api::AlertingCreateMonitor
            | Api::AlertingUpdateMonitor
            | Api::AlertingGetMonitor
            | Api::AlertingDeleteMonitor
            | Api::AlertingSearchMonitors
            | Api::AlertingExecuteMonitor
            | Api::AlertingGetAlerts
            | Api::AlertingAcknowledgeAlerts
    )
}

pub async fn dispatch(ctx: &Ctx<'_>) -> EsResult<Reply> {
    match ctx.api {
        Api::AlertingCreateMonitor => put(ctx, None).await,
        Api::AlertingUpdateMonitor => put(ctx, ctx.path_param("monitor_id").map(str::to_string)).await,
        Api::AlertingGetMonitor => get(ctx).await,
        Api::AlertingDeleteMonitor => delete(ctx).await,
        Api::AlertingSearchMonitors => search(ctx).await,
        Api::AlertingExecuteMonitor => run::execute(ctx).await,
        Api::AlertingGetAlerts => alerts::get(ctx).await,
        Api::AlertingAcknowledgeAlerts => alerts::acknowledge(ctx).await,
        other => Err(EsError::not_implemented(other.name())),
    }
}

// ------------------------------------------------------------------------------ errors

/// The plugin's `AlertingException` around a Java exception (`class`: its name).
pub(crate) fn alerting(status: u16, class: &str, msg: impl Into<String>) -> EsError {
    let msg = msg.into();
    EsError::new(status, "alerting_exception", msg.clone())
        .caused_by(EsError::new(status, "exception", format!("{class}: {msg}")))
        .with_root_causes(vec![EsError::new(status, "alerting_exception", msg)])
}

fn iae(msg: impl Into<String>) -> EsError {
    alerting(400, "java.lang.IllegalArgumentException", msg)
}

pub(crate) fn status_exc(status: u16, msg: impl Into<String>) -> EsError {
    alerting(status, "org.opensearch.OpenSearchStatusException", msg)
}

// ------------------------------------------------------------------------------ indices

fn mapping(text: &str) -> Map {
    crate::json::parse(text.as_bytes()).ok().flatten().and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn create(st: &mut ClusterState, name: &str, mapping_text: &str, alias: Option<&str>, now: i64) -> EsResult<()> {
    if st.metadata.indices.contains_key(name) {
        return Ok(());
    }
    let mut req = crate::api::indices::CreateRequest::default();
    for (k, v) in [("index.hidden", "true"), ("index.number_of_shards", "1"), ("index.auto_expand_replicas", "0-1")] {
        req.settings.set(k, v);
    }
    req.mappings = Some(mapping(mapping_text));
    // Made as the plugin's system index: no template's settings, pipelines or aliases.
    req.no_templates = true;
    if let Some(a) = alias {
        req.aliases.push((a.to_string(), crate::meta::AliasMeta { is_hidden: Some(true), is_write_index: Some(true), ..Default::default() }));
    }
    crate::api::indices::create_index(st, name, name, req, now).map(|_| ())
}

/// Whether an index is one of the plugin's own.
fn is_alerting_index(name: &str) -> bool {
    name == CONFIG_INDEX || name == ALERTS_INDEX || name.starts_with(HISTORY_PREFIX)
}

const HISTORY_PREFIX: &str = ".opendistro-alerting-alert-history-";

/// Why the plugin's indices can't be trusted: one runs an ingest pipeline on writes, or has an
/// alias the plugin didn't make (the history's write alias is its own). roll makes them with
/// neither; an index restored or changed to have one is refused until that's removed.
pub(crate) fn tampered(st: &ClusterState) -> Option<EsError> {
    for idx in st.metadata.indices.values().filter(|i| is_alerting_index(&i.name)) {
        for key in ["index.default_pipeline", "index.final_pipeline"] {
            if idx.settings.get(key).is_some_and(|p| !p.is_empty() && p != "_none") {
                return Some(EsError::illegal_state(format!("the alerting index [{}] has [{key}] set, which the alerting plugin doesn't: remove it to use alerting", idx.name)));
            }
        }
        if let Some(a) = idx.aliases.keys().find(|a| !(a.as_str() == HISTORY_WRITE && idx.name.starts_with(HISTORY_PREFIX))) {
            return Some(EsError::illegal_state(format!("the alerting index [{}] has the alias [{a}], which the alerting plugin didn't make: remove it to use alerting", idx.name)));
        }
    }
    None
}

/// Creates the config index (and with it the alerts index) if missing; refuses indices that
/// were [`tampered`] with.
pub(crate) async fn ensure_indices(cluster: &Cluster, now: i64) -> EsResult<()> {
    let st = cluster.state();
    if let Some(e) = tampered(&st) {
        return Err(e);
    }
    if st.metadata.indices.contains_key(CONFIG_INDEX) && st.metadata.indices.contains_key(ALERTS_INDEX) {
        return Ok(());
    }
    drop(st);
    cluster
        .update(move |st| {
            create(st, CONFIG_INDEX, CONFIG_MAPPING, None, now)?;
            create(st, ALERTS_INDEX, ALERT_MAPPING, None, now)
        })
        .await
}

/// Creates today's history index behind the write alias if no index has it.
pub(crate) async fn ensure_history(cluster: &Cluster, now: i64) -> EsResult<()> {
    if let Some(e) = tampered(&cluster.state()) {
        return Err(e);
    }
    if cluster.state().metadata.indices.values().any(|i| i.aliases.contains_key(HISTORY_WRITE)) {
        return Ok(());
    }
    let day = chrono::DateTime::from_timestamp_millis(now).map(|d| d.format("%Y.%m.%d").to_string()).unwrap_or_default();
    let name = format!(".opendistro-alerting-alert-history-{day}-1");
    cluster.update(move |st| create(st, &name, ALERT_MAPPING, Some(HISTORY_WRITE), now)).await
}

// ------------------------------------------------------------------------------ monitors

/// A stored monitor: its document's metadata and body (`user` included).
pub(crate) struct Stored {
    pub id: String,
    pub version: i64,
    pub seq_no: i64,
    pub primary_term: i64,
    pub monitor: Map,
}

/// Reads a monitor's document (`None`: no such monitor).
pub(crate) async fn read(cluster: &Cluster, id: &str) -> EsResult<Option<Stored>> {
    if id.is_empty() || !cluster.state().metadata.indices.contains_key(CONFIG_INDEX) {
        return Ok(None);
    }
    if let Some(e) = tampered(&cluster.state()) {
        return Err(e);
    }
    let r = match internal::call_system(cluster, "GET", &format!("/{CONFIG_INDEX}/_doc/{}", crate::xpack::enc(id)), None).await {
        Ok(r) => r,
        Err(e) if e.status == 404 => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(Value::Obj(m)) = r.pointer(&["_source", "monitor"]).cloned() else { return Ok(None) };
    let n = |k: &str| r.get(k).and_then(Value::as_i64).unwrap_or(0);
    Ok(Some(Stored { id: id.to_string(), version: n("_version"), seq_no: n("_seq_no"), primary_term: n("_primary_term"), monitor: m }))
}

/// A monitor as the API prints it (its `user` is never shown).
pub(crate) fn shown(monitor: &Map) -> Value {
    let mut m = monitor.clone();
    m.shift_remove("user");
    Value::Obj(m)
}

/// `ChronoUnit`'s names with their (estimated, past weeks) lengths in milliseconds; `FOREVER`
/// never comes.
const CHRONO_UNITS: [(&str, i64); 16] = [
    ("NANOS", 0), ("MICROS", 0), ("MILLIS", 1), ("SECONDS", 1_000), ("MINUTES", 60_000), ("HOURS", 3_600_000), ("HALF_DAYS", 43_200_000), ("DAYS", 86_400_000),
    ("WEEKS", 604_800_000), ("MONTHS", 2_629_746_000), ("YEARS", 31_556_952_000), ("DECADES", 315_569_520_000), ("CENTURIES", 3_155_695_200_000), ("MILLENNIA", 31_556_952_000_000), ("ERAS", i64::MAX), ("FOREVER", i64::MAX),
];

/// The shortest gap between two runs of a monitor: OpenSearch takes any unit (a 30 s interval),
/// roll runs a monitor at most once a minute, so a short interval never keeps the scheduler busy.
pub(crate) const MIN_INTERVAL_MS: i64 = 60_000;

/// The length of a schedule's or throttle's unit.
fn unit_ms(unit: &str) -> Option<i64> {
    CHRONO_UNITS.iter().find(|(n, _)| *n == unit).map(|(_, ms)| *ms)
}

/// A schedule as the job scheduler parses it (`ScheduleParser`).
fn schedule(v: Option<&Value>) -> EsResult<Value> {
    let Some(Value::Obj(s)) = v else { return Err(iae("Monitor schedule is null")) };
    if let Some(Value::Obj(p)) = s.get("period") {
        let interval = p.get("interval").and_then(Value::as_i64).ok_or_else(|| iae("Interval is required"))?;
        if interval <= 0 {
            return Err(iae("Interval must be a positive integer"));
        }
        // The plugin reads it as a Java `int`.
        if interval > i64::from(i32::MAX) {
            return Err(iae(format!("Numeric value ({interval}) out of range of int")));
        }
        let unit = p.get("unit").map(Value::to_es_string).unwrap_or_else(|| "MINUTES".into());
        if unit_ms(&unit).is_none() {
            return Err(iae(format!("No enum constant java.time.temporal.ChronoUnit.{unit}")));
        }
        return Ok(obj! { "period" => obj! { "interval" => interval, "unit" => unit } });
    }
    if let Some(Value::Obj(c)) = s.get("cron") {
        let expr = c.get("expression").map(Value::to_es_string).unwrap_or_default();
        let tz = c.get("timezone").map(Value::to_es_string).unwrap_or_else(|| "UTC".into());
        if super::cron::next_after(&expr, &tz, 0).is_none() {
            return Err(iae(format!("Invalid cron expression [{expr}]")));
        }
        return Ok(obj! { "cron" => obj! { "expression" => expr, "timezone" => tz } });
    }
    Err(iae("Invalid schedule type"))
}

/// When a schedule next fires after `after` (a period counts from `enabled_time`).
pub(crate) fn next_run(schedule: &Value, enabled_time: i64, after: i64) -> Option<i64> {
    if let Some(p) = schedule.get("period") {
        // Checked throughout: a period past what a time can hold never comes.
        let ms = unit_ms(&p.get("unit")?.to_es_string())?.checked_mul(p.get("interval")?.as_i64()?)?.max(MIN_INTERVAL_MS);
        let k = after.checked_sub(enabled_time)?.div_euclid(ms).checked_add(1)?.max(1);
        return enabled_time.checked_add(k.checked_mul(ms)?);
    }
    let c = schedule.get("cron")?;
    super::cron::next_after(&c.get("expression")?.to_es_string(), &c.get("timezone").map(Value::to_es_string).unwrap_or_else(|| "UTC".into()), after)
}

/// A period's length (the cron's gap around `now`), for `period_start`.
pub(crate) fn period_ms(schedule: &Value, now: i64) -> i64 {
    if let Some(p) = schedule.get("period") {
        let unit = p.get("unit").map(Value::to_es_string).unwrap_or_default();
        return unit_ms(&unit).unwrap_or(60_000).saturating_mul(p.get("interval").and_then(Value::as_i64).unwrap_or(1));
    }
    match (next_run(schedule, 0, now), next_run(schedule, 0, now).and_then(|n| next_run(schedule, 0, n))) {
        (Some(a), Some(b)) => b - a,
        _ => 60_000,
    }
}

fn script(v: Option<&Value>, lang: &str) -> Value {
    match v {
        Some(Value::Obj(s)) => {
            let mut m = Map::new();
            m.insert("source".into(), s.get("source").or_else(|| s.get("inline")).cloned().unwrap_or(Value::from("")));
            m.insert("lang".into(), s.get("lang").cloned().unwrap_or(Value::from(lang)));
            if let Some(p) = s.get("params") {
                m.insert("params".into(), p.clone());
            }
            Value::Obj(m)
        }
        Some(Value::Str(s)) => obj! { "source" => s.clone(), "lang" => lang },
        _ => obj! { "source" => "", "lang" => lang },
    }
}

fn action(a: &Value) -> EsResult<Value> {
    let Value::Obj(a) = a else { return Err(iae("Action must be an object")) };
    let mut m = Map::new();
    m.insert("id".into(), a.get("id").map(Value::to_es_string).unwrap_or_else(crate::meta::names::time_based_id).into());
    m.insert("name".into(), a.get("name").cloned().ok_or_else(|| iae("Action name is null"))?);
    if let Some(d) = a.get("destination_id") {
        m.insert("destination_id".into(), d.clone());
    }
    m.insert("message_template".into(), script(a.get("message_template"), "mustache"));
    m.insert("throttle_enabled".into(), a.get("throttle_enabled").and_then(Value::as_bool).unwrap_or(false).into());
    if a.contains_key("subject_template") {
        m.insert("subject_template".into(), script(a.get("subject_template"), "mustache"));
    }
    if let Some(Value::Obj(t)) = a.get("throttle") {
        m.insert("throttle".into(), obj! { "value" => t.get("value").cloned().unwrap_or(Value::from(10)), "unit" => t.get("unit").cloned().unwrap_or(Value::from("MINUTES")) });
    }
    if let Some(p) = a.get("action_execution_policy") {
        m.insert("action_execution_policy".into(), p.clone());
    }
    Ok(Value::Obj(m))
}

const TRIGGER_TYPES: [&str; 3] = ["query_level_trigger", "bucket_level_trigger", "document_level_trigger"];

fn trigger(t: &Value) -> EsResult<Value> {
    let Some((kind, Value::Obj(body))) = t.as_object().and_then(|m| m.iter().next()) else { return Err(iae("Trigger must be an object")) };
    if !TRIGGER_TYPES.contains(&kind.as_str()) {
        return Err(iae(format!("Unknown trigger type [{kind}]")));
    }
    let mut m = Map::new();
    m.insert("id".into(), body.get("id").map(Value::to_es_string).unwrap_or_else(crate::meta::names::time_based_id).into());
    m.insert("name".into(), body.get("name").cloned().ok_or_else(|| iae("Trigger name is null"))?);
    m.insert("severity".into(), Value::from(body.get("severity").map(Value::to_es_string).unwrap_or_else(|| "1".into())));
    let cond = body.get("condition");
    let condition = if kind == "bucket_level_trigger" {
        let mut c = Map::new();
        let paths: Map = cond.and_then(|c| c.get("buckets_path")).and_then(Value::as_object).cloned().unwrap_or_default();
        c.insert("buckets_path".into(), Value::Obj(crate::json::java_hash_map(paths, 16)));
        c.insert("parent_bucket_path".into(), cond.and_then(|c| c.get("parent_bucket_path")).cloned().unwrap_or(Value::Null));
        c.insert("script".into(), script(cond.and_then(|c| c.get("script")), "painless"));
        c.insert("gap_policy".into(), cond.and_then(|c| c.get("gap_policy")).map(|g| Value::from(g.to_es_string().to_ascii_lowercase())).unwrap_or(Value::from("skip")));
        Value::Obj(c)
    } else {
        obj! { "script" => script(cond.and_then(|c| c.get("script")), "painless") }
    };
    m.insert("condition".into(), condition);
    if body.get("actions").and_then(Value::as_array).is_some_and(|a| a.len() > MAX_ACTIONS) {
        return Err(iae(format!("A trigger can have at most {MAX_ACTIONS} actions.")));
    }
    let actions = body.get("actions").and_then(Value::as_array).map(|a| a.iter().map(action).collect::<EsResult<Vec<_>>>()).transpose()?.unwrap_or_default();
    m.insert("actions".into(), Value::Arr(actions));
    Ok(obj! { kind.clone() => Value::Obj(m) })
}

/// The most triggers a monitor takes (`plugins.alerting.monitor.max_triggers`' default).
pub(crate) const MAX_TRIGGERS: usize = 10;
/// The most actions a trigger takes (roll's bound: OpenSearch 3.9 takes any number).
pub(crate) const MAX_ACTIONS: usize = 10;

/// The keys `SearchSourceBuilder.toXContent` prints, in its order.
const SOURCE_ORDER: [&str; 22] = [
    "from", "size", "timeout", "terminate_after", "query", "post_filter", "min_score", "version", "seq_no_primary_term", "explain", "_source", "stored_fields",
    "docvalue_fields", "script_fields", "sort", "track_scores", "track_total_hits", "search_after", "aggregations", "highlight", "suggest", "collapse",
];

/// Aggregations as `AggregatorFactories.Builder` prints them: `aggs` named `aggregations`, a
/// composite's defaults.
fn aggregations(v: &Value) -> Value {
    let Value::Obj(aggs) = v else { return v.clone() };
    let mut out = Map::new();
    for (name, body) in aggs {
        let Value::Obj(b) = body else {
            out.insert(name.clone(), body.clone());
            continue;
        };
        let mut nb = Map::new();
        let mut subs = None;
        for (k, x) in b {
            match k.as_str() {
                "aggs" | "aggregations" => subs = Some(aggregations(x)),
                "composite" => {
                    let mut c = Map::new();
                    let src = x.as_object().cloned().unwrap_or_default();
                    c.insert("size".into(), src.get("size").cloned().unwrap_or(Value::from(10)));
                    let sources: Vec<Value> = src
                        .get("sources")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|s| {
                            let Some((sname, Value::Obj(sb))) = s.as_object().and_then(|m| m.iter().next()) else { return s.clone() };
                            let Some((ty, Value::Obj(tb))) = sb.iter().next() else { return s.clone() };
                            let mut t = tb.clone();
                            t.entry("missing_bucket".to_string()).or_insert(Value::Bool(false));
                            t.entry("order".to_string()).or_insert(Value::from("asc"));
                            obj! { sname.clone() => obj! { ty.clone() => Value::Obj(t) } }
                        })
                        .collect();
                    c.insert("sources".into(), Value::Arr(sources));
                    for (ck, cv) in &src {
                        if !matches!(ck.as_str(), "size" | "sources") {
                            c.insert(ck.clone(), cv.clone());
                        }
                    }
                    nb.insert(k.clone(), Value::Obj(c));
                }
                _ => {
                    nb.insert(k.clone(), x.clone());
                }
            }
        }
        if let Some(s) = subs {
            nb.insert("aggregations".into(), s);
        }
        out.insert(name.clone(), Value::Obj(nb));
    }
    Value::Obj(out)
}

/// A search input's request as the plugin stores it (`SearchSourceBuilder` round trip): its
/// query parsed and printed in OpenSearch's form.
fn search_source(v: Option<&Value>) -> EsResult<Value> {
    let src = v.and_then(Value::as_object).cloned().unwrap_or_default();
    let mut out = Map::new();
    for k in SOURCE_ORDER {
        let key = if k == "aggregations" && !src.contains_key("aggregations") { "aggs" } else { k };
        let Some(x) = src.get(key) else { continue };
        let printed = match k {
            "query" | "post_filter" => {
                let (q, _) = crate::query::parse_query(x, None, &[])?;
                q.to_value_in(crate::cluster::Dialect::OpenSearch)
            }
            "aggregations" => aggregations(x),
            _ => x.clone(),
        };
        out.insert(k.into(), printed);
    }
    for (k, x) in &src {
        if !SOURCE_ORDER.contains(&k.as_str()) && k != "aggs" {
            out.insert(k.clone(), x.clone());
        }
    }
    Ok(Value::Obj(out))
}

fn input(v: &Value) -> EsResult<Value> {
    if let Some(Value::Obj(s)) = v.get("search") {
        let indices: Vec<Value> = s.get("indices").and_then(Value::as_array).cloned().unwrap_or_default();
        return Ok(obj! { "search" => obj! { "indices" => Value::Arr(indices), "query" => search_source(s.get("query"))? } });
    }
    if let Some(Value::Obj(d)) = v.get("doc_level_input") {
        let mut m = Map::new();
        m.insert("description".into(), d.get("description").cloned().unwrap_or(Value::from("")));
        m.insert("indices".into(), d.get("indices").cloned().unwrap_or(Value::Arr(vec![])));
        let mut queries = Vec::new();
        for q in d.get("queries").and_then(Value::as_array).into_iter().flatten() {
            let mut qm = Map::new();
            qm.insert("id".into(), q.get("id").map(Value::to_es_string).unwrap_or_else(crate::meta::names::time_based_id).into());
            qm.insert("name".into(), q.get("name").cloned().unwrap_or(Value::from("")));
            qm.insert("fields".into(), q.get("fields").cloned().unwrap_or(Value::Arr(vec![])));
            qm.insert("query".into(), q.get("query").cloned().ok_or_else(|| iae("Query is null"))?);
            qm.insert("tags".into(), q.get("tags").cloned().unwrap_or(Value::Arr(vec![])));
            qm.insert("query_field_names".into(), q.get("query_field_names").cloned().unwrap_or(Value::Arr(vec![])));
            queries.push(Value::Obj(qm));
        }
        m.insert("queries".into(), Value::Arr(queries));
        m.insert("fan_out_enabled".into(), d.get("fan_out_enabled").cloned().unwrap_or(Value::Bool(true)));
        return Ok(obj! { "doc_level_input" => Value::Obj(m) });
    }
    Err(iae("Invalid input type"))
}

fn data_sources() -> Value {
    obj! {
        "query_index" => ".opensearch-alerting-queries",
        "findings_index" => ".opensearch-alerting-finding-history-write",
        "findings_index_pattern" => "<.opensearch-alerting-finding-history-{now/d}-1>",
        "alerts_index" => ALERTS_INDEX,
        "alerts_history_index" => HISTORY_WRITE,
        "alerts_history_index_pattern" => "<.opendistro-alerting-alert-history-{now/d}-1>",
        "comments_index" => ".opensearch-alerting-comments-history-write",
        "comments_index_pattern" => "<.opensearch-alerting-comments-history-{now/d}-1>",
        "query_index_mappings_by_type" => obj! {},
        "findings_enabled" => false,
    }
}

/// The `monitor_user` of an alert (`User.toXContent`), always as the plugin writes it without
/// security: who made a monitor stays in its job record, out of every index a grant can read.
pub(crate) fn empty_user() -> Value {
    obj! { "name" => "", "backend_roles" => Value::Arr(vec![]), "roles" => Value::Arr(vec![]), "user_requested_tenant" => Value::Null, "user_requested_tenant_access" => Value::Null, "custom_attribute_names" => Value::Arr(vec![]) }
}

/// Parses a monitor request body into the stored form (`Monitor.parse`, then the transport
/// action's defaults). `previous`: the monitor an update replaces.
pub(crate) fn parse_monitor(body: &Map, previous: Option<&Map>, now: i64) -> EsResult<Map> {
    let name = body.get("name").filter(|v| !v.is_null()).ok_or_else(|| iae("Monitor name is null"))?;
    let sched = schedule(body.get("schedule"))?;
    let monitor_type = body.get("monitor_type").map(Value::to_es_string).unwrap_or_else(|| "query_level_monitor".into());
    let enabled = body.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let enabled_time = match (enabled, previous.and_then(|p| p.get("enabled_time")).and_then(Value::as_i64)) {
        (false, _) => Value::Null,
        (true, Some(t)) if previous.and_then(|p| p.get("enabled")).and_then(Value::as_bool) == Some(true) => Value::from(t),
        (true, _) => Value::from(now),
    };
    // `Monitor`'s own rule: one input; and `plugins.alerting.monitor.max_triggers` (10, not read:
    // roll holds every monitor to the default, an inline `_execute` too, where the plugin runs
    // more). Actions per trigger are roll's own bound ([`MAX_ACTIONS`]; the plugin takes any).
    if body.get("inputs").and_then(Value::as_array).is_some_and(|a| a.len() > 1) {
        return Err(iae("Monitors can only have 1 search input."));
    }
    if body.get("triggers").and_then(Value::as_array).is_some_and(|a| a.len() > MAX_TRIGGERS) {
        return Err(iae(format!("The current cluster settings only allow up to {MAX_TRIGGERS} triggers per monitor.")));
    }
    let inputs = body.get("inputs").and_then(Value::as_array).map(|a| a.iter().map(input).collect::<EsResult<Vec<_>>>()).transpose()?.unwrap_or_default();
    let triggers = body.get("triggers").and_then(Value::as_array).map(|a| a.iter().map(trigger).collect::<EsResult<Vec<_>>>()).transpose()?.unwrap_or_default();
    let mut m = Map::new();
    m.insert("type".into(), "monitor".into());
    // The plugin prints 0 for a monitor it creates and its schema version for one it updates.
    m.insert("schema_version".into(), if previous.is_some() { 9 } else { 0 }.into());
    m.insert("name".into(), name.clone());
    m.insert("monitor_type".into(), monitor_type.into());
    m.insert("enabled".into(), enabled.into());
    m.insert("enabled_time".into(), enabled_time);
    m.insert("schedule".into(), sched);
    m.insert("inputs".into(), Value::Arr(inputs));
    m.insert("triggers".into(), Value::Arr(triggers));
    m.insert("last_update_time".into(), now.into());
    m.insert("data_sources".into(), data_sources());
    m.insert("delete_query_index_in_every_run".into(), body.get("delete_query_index_in_every_run").cloned().unwrap_or(Value::Bool(false)));
    m.insert("should_create_single_alert_for_findings".into(), body.get("should_create_single_alert_for_findings").cloned().unwrap_or(Value::Bool(false)));
    m.insert("owner".into(), body.get("owner").cloned().unwrap_or(Value::from("alerting")));
    Ok(m)
}

// ------------------------------------------------------------------------------ job records

/// Who a stored monitor runs as, from its job record ([`JOBS`]): `Ok(Some(user))`, `Ok(None)`
/// for a superuser creator (recorded as such, never inferred), or why it may not run: no record
/// (a document the API didn't store), or a document that changed since the API wrote it.
pub(crate) fn owner(st: &ClusterState, stored: &Stored) -> Result<Option<Value>, String> {
    let Some(rec) = st.metadata.xpack.get(JOBS, &stored.id) else {
        return Err(format!("monitor [{}] wasn't stored through the alerting API: put it again", stored.id));
    };
    let bound = rec.pointer(&["doc", "seq_no"]).and_then(Value::as_i64) == Some(stored.seq_no)
        && rec.pointer(&["doc", "primary_term"]).and_then(Value::as_i64) == Some(stored.primary_term)
        && rec.get("digest").and_then(Value::as_str) == Some(digest(&stored.monitor).as_str());
    if !bound {
        return Err(format!("monitor [{}] was changed outside the alerting API: put it again", stored.id));
    }
    match rec.get("owner").and_then(Value::as_str) {
        Some("superuser") => Ok(None),
        Some("user") => rec.get("user").cloned().map(Some).ok_or_else(|| format!("monitor [{}] has no recorded creator", stored.id)),
        _ => Err(format!("monitor [{}] has no recorded creator", stored.id)),
    }
}

/// A monitor's digest as the API built it: what its job record binds, so a document that differs
/// from it (rewritten by a pipeline, restored from elsewhere, another lineage's after a branch
/// reset) never runs.
fn digest(monitor: &Map) -> String {
    use roll_crypto::sha2::Digest;
    let h = roll_crypto::sha2::Sha256::digest(Value::Obj(monitor.clone()).to_json().as_bytes());
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// When a monitor described by its job record next runs after `after` (none when disabled).
fn job_next(rec: &Map, after: i64) -> Option<i64> {
    let enabled_time = rec.get("enabled_time").and_then(Value::as_i64)?;
    next_run(rec.get("schedule")?, enabled_time, after)
}

async fn put(ctx: &Ctx<'_>, update: Option<String>) -> EsResult<Reply> {
    let body = ctx.body_map()?.unwrap_or_default();
    let now = ctx.now_ms;
    let previous = match &update {
        Some(id) => Some(read(ctx.cluster, id).await?.ok_or_else(|| status_exc(404, format!("Monitor with {id} is not found")))?),
        None => None,
    };
    let user = internal::stored_user(crate::xpack::security::principal(ctx));
    let monitor = parse_monitor(&body, previous.as_ref().map(|p| &p.monitor), now)?;
    ensure_indices(ctx.cluster, now).await?;
    let doc = obj! { "monitor" => Value::Obj(monitor.clone()) };
    let r = match &update {
        Some(id) => {
            let mut uri = format!("/{CONFIG_INDEX}/_doc/{}?refresh=true", crate::xpack::enc(id));
            for k in ["if_seq_no", "if_primary_term"] {
                if let Some(v) = ctx.param(k) {
                    uri.push_str(&format!("&{k}={}", crate::xpack::enc(v)));
                }
            }
            internal::call_system(ctx.cluster, "PUT", &uri, Some(&doc)).await?
        }
        None => internal::call_system(ctx.cluster, "POST", &format!("/{CONFIG_INDEX}/_doc?refresh=true"), Some(&doc)).await?,
    };
    let id = r.get("_id").map(Value::to_es_string).unwrap_or_default();
    let seq_no = r.get("_seq_no").and_then(Value::as_i64).unwrap_or(-1);
    let term = r.get("_primary_term").and_then(Value::as_i64).unwrap_or(0);
    let doc_level = monitor.get("monitor_type").and_then(Value::as_str) == Some("doc_level_monitor");
    // A document-level monitor reads the documents written after it was stored. Put again, it
    // keeps its position (as 3.9.0 does), unless its last run was capped: then it starts over at
    // what's searchable now, and the skipped window is recorded.
    let (prev, skipped) = match ctx.state().metadata.xpack.get(JOBS, &id) {
        Some(j) if j.get("last_error").and_then(Value::as_str).is_some_and(|e| e.contains(run::CAPPED)) => (None, true),
        Some(j) => (j.get("run_context").cloned(), false),
        None => (None, false),
    };
    let context = if doc_level { Some(run::initial_context(ctx.cluster, &monitor, prev.as_ref(), now).await) } else { None };
    let skipped = skipped && doc_level;
    let job_id = id.clone();
    let schedule = monitor.get("schedule").cloned().unwrap_or(Value::Null);
    let enabled_time = monitor.get("enabled_time").and_then(Value::as_i64);
    let digest = digest(&monitor);
    ctx.cluster
        .update(move |st| {
            let old = st.metadata.xpack.get(JOBS, &job_id).and_then(Value::as_object).cloned().unwrap_or_default();
            // Two puts racing: the record follows the later document.
            if old.get("doc").and_then(|d| d.get("seq_no")).and_then(Value::as_i64).is_some_and(|s| s > seq_no) {
                return Ok(());
            }
            let mut rec = Map::new();
            match &user {
                Some(u) => {
                    rec.insert("owner".into(), "user".into());
                    rec.insert("user".into(), u.clone());
                }
                None => {
                    rec.insert("owner".into(), "superuser".into());
                }
            }
            rec.insert("doc".into(), obj! { "seq_no" => seq_no, "primary_term" => term });
            rec.insert("digest".into(), digest.into());
            rec.insert("schedule".into(), schedule);
            if let Some(t) = enabled_time {
                rec.insert("enabled_time".into(), t.into());
            }
            if let Some(n) = job_next(&rec, now) {
                rec.insert("next_run".into(), n.into());
            }
            if skipped {
                rec.insert("last_error".into(), "put again after a capped run: the documents of the window it was stuck on weren't alerted on".into());
            }
            if let Some(c) = context {
                rec.insert("run_context".into(), c);
            }
            store::put(st, JOBS, &job_id, Value::Obj(rec), now).map(|_| ())
        })
        .await?;
    let n = |k: &str| r.get(k).cloned().unwrap_or(Value::from(0));
    let status = if update.is_some() { 200 } else { 201 };
    Ok(Reply::Body(status, obj! { "_id" => id, "_version" => n("_version"), "_seq_no" => n("_seq_no"), "_primary_term" => n("_primary_term"), "monitor" => shown(&monitor) }))
}

async fn get(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let id = ctx.path_param("monitor_id").unwrap_or_default();
    let Some(s) = read(ctx.cluster, id).await? else { return Err(status_exc(404, "Monitor not found.")) };
    Reply::ok(obj! {
        "_id" => s.id, "_version" => s.version, "_seq_no" => s.seq_no, "_primary_term" => s.primary_term,
        "monitor" => shown(&s.monitor), "associated_workflows" => Value::Arr(vec![]),
    })
}

async fn delete(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let id = ctx.path_param("monitor_id").unwrap_or_default().to_string();
    if read(ctx.cluster, &id).await?.is_none() {
        return Err(EsError::new(404, "status_exception", format!("Monitor with {id} is not found")));
    }
    let r = internal::call_system(ctx.cluster, "DELETE", &format!("/{CONFIG_INDEX}/_doc/{}?refresh=true", crate::xpack::enc(&id)), None).await?;
    let now = ctx.now_ms;
    let job = id.clone();
    ctx.cluster
        .update(move |st| {
            store::remove(st, JOBS, &job);
            Ok(())
        })
        .await?;
    // Its alerts move to the history as `DELETED`.
    alerts::retire_monitor(ctx.cluster, &id, now).await?;
    Reply::ok(obj! { "_id" => id, "_version" => r.get("_version").cloned().unwrap_or(Value::from(1)) })
}

/// The `_search` body keys the plugin's monitor search takes (`SearchSourceBuilder`'s); the
/// others are refused.
const SEARCH_KEYS: [&str; 13] = ["query", "from", "size", "sort", "track_total_hits", "search_after", "timeout", "terminate_after", "min_score", "version", "seq_no_primary_term", "_source", "aggregations"];

/// `_search`: the request's query over the config index's monitors (never its other documents),
/// each hit's `_source` the monitor as `GET` prints it. The search runs with the cluster's
/// authority over that one index, so a body that would read anything else (a terms lookup,
/// `more_like_this` items, `percolate` by id, a `wrapper`) is refused. Monitors keep no creator
/// in the index, so nothing here can show who made them.
async fn search(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let mut body = ctx.body_map()?.unwrap_or_default();
    if let Some(aggs) = body.shift_remove("aggs") {
        body.insert("aggregations".into(), aggs);
    }
    if let Some(k) = body.keys().find(|k| !SEARCH_KEYS.contains(&k.as_str())) {
        return Err(EsError::illegal_argument(format!("[{k}] is not supported in a monitor search")));
    }
    let query = body.shift_remove("query").unwrap_or_else(|| obj! { "match_all" => obj! {} });
    body.shift_remove("_source");
    body.insert("query".into(), obj! { "bool" => obj! { "must" => crate::arr![query], "filter" => crate::arr![obj! { "exists" => obj! { "field" => "monitor" } }] } });
    body.insert("seq_no_primary_term".into(), Value::Bool(true));
    body.insert("version".into(), Value::Bool(true));
    let parsed = crate::search_source::SearchSource::parse(&Value::Obj(body.clone()), None)?;
    if crate::search::source_reads_other_documents(&parsed) {
        return Err(EsError::illegal_argument("a monitor search may only read monitors"));
    }
    if !ctx.state().metadata.indices.contains_key(CONFIG_INDEX) {
        ensure_indices(ctx.cluster, ctx.now_ms).await?;
    }
    let mut r = internal::call_system(ctx.cluster, "POST", &format!("/{CONFIG_INDEX}/_search"), Some(&Value::Obj(body))).await?;
    if let Some(Value::Arr(hits)) = r.as_object_mut().and_then(|m| m.get_mut("hits")).and_then(Value::as_object_mut).and_then(|h| h.get_mut("hits")) {
        for h in hits.iter_mut() {
            let Value::Obj(hm) = h else { continue };
            let monitor = hm.get("_source").and_then(|s| s.get("monitor")).and_then(Value::as_object).cloned().unwrap_or_default();
            let mut out = Map::new();
            for k in ["_index", "_id", "_version", "_seq_no", "_primary_term", "_score"] {
                if let Some(v) = hm.get(k) {
                    out.insert(k.into(), v.clone());
                }
            }
            out.insert("_source".into(), shown(&monitor));
            for (k, v) in hm.iter() {
                if !out.contains_key(k) && k != "_source" {
                    out.insert(k.clone(), v.clone());
                }
            }
            *hm = out;
        }
    }
    Reply::ok(r)
}

// ------------------------------------------------------------------------------ scheduling

/// Monitors running at once on one cluster, past which due ones wait for the next pass.
const MAX_RUNNING: usize = 4;
/// The longest a monitor that keeps failing waits between runs.
const MAX_BACKOFF_MS: i64 = 3_600_000;

/// Runs going on right now (monitors', and watches' through [`crate::xpack::Runtime::watcher_runs`]),
/// each a task of its own off the job loop: the host keeps the cluster loaded meanwhile
/// ([`Runs::busy`]), and an unload ends them ([`Runs::abort_all`]) so none outlives its cluster.
#[derive(Default)]
pub struct Runs {
    running: parking_lot::Mutex<std::collections::HashSet<String>>,
    /// The task of each run started with [`Runs::track`].
    aborts: parking_lot::Mutex<std::collections::HashMap<String, tokio::task::AbortHandle>>,
    /// Set by [`Runs::abort_all`] (the cluster is being unloaded): no run starts after it.
    closed: std::sync::atomic::AtomicBool,
    finished: tokio::sync::Notify,
}

impl Runs {
    pub fn busy(&self) -> bool {
        !self.running.lock().is_empty()
    }

    pub(crate) fn begin(&self, id: &str) -> bool {
        let mut r = self.running.lock();
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        r.len() < MAX_RUNNING && r.insert(id.to_string())
    }

    pub(crate) fn end(&self, id: &str) {
        self.running.lock().remove(id);
        self.aborts.lock().remove(id);
        self.finished.notify_waiters();
    }

    /// Keeps the task of run `id` (begun with [`Runs::begin`]), to end it on an unload; a run that
    /// ended already is left alone.
    pub(crate) fn track(&self, id: &str, task: tokio::task::AbortHandle) {
        let running = self.running.lock();
        // A run begun just before an unload closed the runs ends at once.
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            task.abort();
            return;
        }
        if running.contains(id) {
            self.aborts.lock().insert(id.to_string(), task);
        }
    }

    /// Ends every run now (the cluster is being unloaded): their tasks stop at their next await,
    /// dropping what they hold of the cluster. Returns how many there were.
    pub fn abort_all(&self) -> usize {
        // Under `running`'s lock, so a `begin` or `track` either came before (its task is drained
        // here or aborted by `track`) or sees the runs closed.
        {
            let _running = self.running.lock();
            self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let tasks: Vec<tokio::task::AbortHandle> = self.aborts.lock().drain().map(|(_, t)| t).collect();
        for t in &tasks {
            t.abort();
        }
        tasks.len()
    }

    /// Waits until no monitor runs.
    pub async fn settled(&self) {
        loop {
            let done = self.finished.notified();
            tokio::pin!(done);
            done.as_mut().enable();
            if !self.busy() {
                return;
            }
            done.await;
        }
    }
}

/// When the next enabled monitor runs (the cluster's job scheduler sleeps until then).
pub fn next_due(st: &ClusterState) -> Option<i64> {
    st.metadata.xpack.iter(JOBS).filter_map(|(_, j)| j.get("next_run").and_then(Value::as_i64)).min()
}

/// Starts every monitor that is due (the job scheduler's turn), each on a task of its own: its
/// next run is set first, so a run that fails (or never finishes) doesn't make it due again at
/// once. Returns how many started.
pub async fn run_due(cluster: &Cluster, now: i64) -> usize {
    let runs = &cluster.xpack.alerting_runs;
    let due: Vec<(String, i64)> = cluster
        .state()
        .metadata
        .xpack
        .iter(JOBS)
        .filter_map(|(id, j)| j.get("next_run").and_then(Value::as_i64).filter(|t| *t <= now).map(|t| (id.clone(), t)))
        .collect();
    let mut started = 0;
    for (id, at) in due {
        if !runs.begin(&id) {
            continue;
        }
        if advance(cluster, &id, at, now).await.is_err() {
            runs.end(&id);
            continue;
        }
        started += 1;
        match cluster.handle() {
            Some(c) => {
                // The slot ends the run however its task ends: done, panicked or aborted.
                struct Slot(std::sync::Arc<Cluster>, String);
                impl Drop for Slot {
                    fn drop(&mut self) {
                        self.0.xpack.alerting_runs.end(&self.1);
                    }
                }
                let task = tokio::spawn({
                    let id = id.clone();
                    async move {
                        let _slot = Slot(c.clone(), id.clone());
                        // A run's whole time is bounded, as a watch's is.
                        let _ = tokio::time::timeout(crate::xpack::watcher::RUN_MAX, run::scheduled(&c, &id, now)).await;
                    }
                });
                runs.track(&id, task.abort_handle());
            }
            // A cluster not shared behind a handle (tests): run here.
            None => {
                let _ = tokio::time::timeout(crate::xpack::watcher::RUN_MAX, run::scheduled(cluster, &id, now)).await;
                runs.end(&id);
            }
        }
    }
    started
}

/// Sets a due monitor's next run (unless an update moved it meanwhile): its schedule's next
/// time after `now`, later while its last runs failed (doubling, up to an hour).
async fn advance(cluster: &Cluster, id: &str, due: i64, now: i64) -> EsResult<()> {
    let id = id.to_string();
    cluster
        .update(move |st| {
            let Some(Value::Obj(mut rec)) = st.metadata.xpack.get(JOBS, &id).cloned() else { return Ok(()) };
            if rec.get("next_run").and_then(Value::as_i64) != Some(due) {
                return Ok(());
            }
            rec.shift_remove("next_run");
            if let Some(mut n) = job_next(&rec, now) {
                let failures = rec.get("failures").and_then(Value::as_i64).unwrap_or(0).clamp(0, 20);
                if failures > 0 {
                    let gap = (n - now).max(60_000);
                    n = n.max(now + gap.saturating_mul(1 << failures).min(MAX_BACKOFF_MS));
                }
                rec.insert("next_run".into(), n.into());
            }
            store::put(st, JOBS, &id, Value::Obj(rec), now).map(|_| ())
        })
        .await
}

/// Records how a scheduled run ended on the monitor's job record (`failures`, `last_error`), and a
/// document-level monitor's new position when it moved.
pub(crate) async fn finished(cluster: &Cluster, id: &str, error: Option<String>, context: Option<Value>, now: i64) {
    let id = id.to_string();
    let _ = cluster
        .update(move |st| {
            let Some(Value::Obj(mut rec)) = st.metadata.xpack.get(JOBS, &id).cloned() else { return Ok(()) };
            let before = rec.clone();
            match &error {
                Some(e) => {
                    let n = rec.get("failures").and_then(Value::as_i64).unwrap_or(0) + 1;
                    rec.insert("failures".into(), n.into());
                    rec.insert("last_error".into(), e.clone().into());
                }
                None => {
                    rec.shift_remove("failures");
                    rec.shift_remove("last_error");
                }
            }
            if let Some(c) = context {
                rec.insert("run_context".into(), c);
            }
            if rec == before {
                return Ok(());
            }
            store::put(st, JOBS, &id, Value::Obj(rec), now).map(|_| ())
        })
        .await;
}
