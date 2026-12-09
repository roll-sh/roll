//! OpenSearch's Search Relevance Workbench (`_plugins/_search_relevance/*`, the bundled
//! `opensearch-search-relevance` plugin): query sets, search configurations, judgment lists and
//! experiments. Checked against OpenSearch 3.9.0 (`tests/fixtures/rest/os_srw.json`); the design
//! is docs/search/relevance-experiments.md, section 1.
//!
//! **Stores.** As the plugin does, every resource is a document in an index with one shard, made
//! on first use with the plugin's mapping ([`Store`]): a client reading those indices sees the
//! plugin's documents, and they branch, snapshot and restore with the cluster. A `GET` answers
//! the store's own search response (newest first, or the one document), as the plugin does. The
//! stores change only through the Workbench's APIs, as system indices do under the security
//! plugin: any other write, mapping or settings change is refused ([`outside_write`]); deleting
//! a store is allowed, and the Workbench makes it again.
//!
//! **Bounds.** An experiment takes one of [`MAX_RUNNING`] slots before anything awaits, reads a
//! query set within `query_set.maximum` as stored and at most [`MAX_RUN_HITS`] hits, charges
//! what it holds to the cluster's request breaker, and writes its results in pages as it goes.
//!
//! **What runs.**
//! - Query sets: `manual` (`PUT`), and `topn`, `random` and `pptss` sampled from UBI's
//!   `ubi_queries` (`POST`).
//! - Judgments: `IMPORT_JUDGMENT`, and `UBI_JUDGMENT` (`clickModel: coec`) from UBI's
//!   `ubi_events` through the COEC that roll's own judgments from clicks use
//!   ([`crate::analytics::coec`]).
//! - Experiments: `POINTWISE_EVALUATION` and `PAIRWISE_COMPARISON`, one search per query and
//!   configuration as the user who made the experiment, after the answer when the node runs
//!   background work. Their metrics are the plugin's (`Coverage`, `Precision`, `Recall`, `MAP`,
//!   `MRR`, `DCG`, `NDCG`; `jaccard`, `rbo50`, `rbo90`, `frequencyWeighted`), not `_rank_eval`'s.
//!
//! **Stats** (`…/stats`, [`Stats`]): the plugin's seven counters, since the cluster loaded, as its
//! node's `timestamped_event_counter`s (`include_metadata`), and the cluster version.
//!
//! **An experiment a node stopped running** (unloaded, or taken over) stays `PROCESSING` on the
//! plugin. roll marks it `ERROR` when its cluster loads again ([`fail_interrupted`]): nothing runs
//! it any more.
//!
//! **Left out** (400, saying so): `LLM_JUDGMENT` (an ML Commons model; documents would go to a
//! model provider), `HYBRID_OPTIMIZER` (neural-search hybrid pipelines), scheduled experiments.
//! SRW's own quirks aren't copied: storing a `PUT` query set it refuses, a 500 null pointer for a
//! missing field (roll names the field, 400).

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::routes::Api;
use crate::xpack::internal;

const QUERY_SETS: Store = Store {
    index: "search-relevance-queryset",
    mapping: r#"{"_meta":{"schema_version":1},"properties":{"description":{"type":"text"},"id":{"type":"keyword"},"name":{"type":"keyword"},"querySetQueries":{"type":"nested","properties":{"customFields":{"type":"object","dynamic":"true"},"queryText":{"type":"text"}}},"sampling":{"type":"keyword"},"timestamp":{"type":"date","format":"strict_date_time"}}}"#,
};
const CONFIGS: Store = Store {
    index: "search-relevance-search-config",
    mapping: r#"{"_meta":{"schema_version":1},"properties":{"description":{"type":"text"},"id":{"type":"keyword"},"index":{"type":"keyword"},"name":{"type":"keyword"},"query":{"type":"text","fields":{"keyword":{"type":"keyword","ignore_above":256}}},"queryBody":{"type":"text"},"searchPipeline":{"type":"keyword"},"timestamp":{"type":"date","format":"strict_date_time"}}}"#,
};
const JUDGMENTS: Store = Store {
    index: "search-relevance-judgment",
    mapping: r#"{"_meta":{"schema_version":0},"properties":{"id":{"type":"keyword"},"judgmentRatings":{"type":"nested","properties":{"query":{"type":"text"},"ratings":{"type":"nested","properties":{"docId":{"type":"text"},"rating":{"type":"float"}}}}},"metadata":{"type":"object","dynamic":"false"},"name":{"type":"keyword"},"status":{"type":"text","fields":{"keyword":{"type":"keyword","ignore_above":256}}},"timestamp":{"type":"date","format":"strict_date_time"},"type":{"type":"keyword"}}}"#,
};
const EXPERIMENTS: Store = Store {
    index: ".plugins-search-relevance-experiment",
    mapping: r#"{"_meta":{"schema_version":1},"properties":{"description":{"type":"text"},"id":{"type":"keyword"},"inputSignature":{"dynamic":"false","properties":{"judgment_list":{"type":"keyword","ignore_above":128},"query_set":{"type":"keyword","ignore_above":128},"search_configurations":{"type":"keyword","ignore_above":128}}},"isScheduled":{"type":"keyword"},"judgmentList":{"type":"keyword"},"name":{"type":"text","fields":{"keyword":{"type":"keyword"}}},"querySetId":{"type":"keyword"},"results":{"type":"object","dynamic":"false"},"scheduledExperimentJobId":{"type":"keyword"},"searchConfigurationList":{"type":"keyword"},"size":{"type":"keyword"},"status":{"type":"keyword"},"timestamp":{"type":"date","format":"strict_date_time"},"type":{"type":"keyword"}}}"#,
};
const VARIANTS: Store = Store {
    index: "search-relevance-experiment-variant",
    mapping: r#"{"_meta":{"schema_version":0},"properties":{"experimentId":{"type":"keyword"},"id":{"type":"keyword"},"parameters":{"type":"object","dynamic":"false"},"results":{"type":"nested","properties":{"details":{"type":"text","fields":{"keyword":{"type":"keyword","ignore_above":256}}},"evaluationResultId":{"type":"keyword"}}},"status":{"type":"keyword"},"timestamp":{"type":"date","format":"strict_date_time"},"type":{"type":"keyword"}}}"#,
};
/// Evaluation results (`judgmentIds` is mapped dynamically, as the plugin's first result maps it).
const RESULTS: Store = Store {
    index: "search-relevance-evaluation-result",
    mapping: r#"{"_meta":{"schema_version":0},"properties":{"documentIds":{"type":"keyword"},"experimentId":{"type":"keyword"},"experimentVariantId":{"type":"keyword"},"experimentVariantParameters":{"type":"keyword"},"id":{"type":"keyword"},"judgmentList":{"type":"keyword"},"metrics":{"type":"nested","properties":{"metric":{"type":"keyword"},"value":{"type":"float"}}},"scheduledRunId":{"type":"keyword"},"searchConfigurationId":{"type":"keyword"},"searchText":{"type":"keyword"},"timestamp":{"type":"date","format":"strict_date_time"}}}"#,
};

/// The setting that turns the Workbench off (a plain-text 403 for every route).
const ENABLED: &str = "plugins.search_relevance.workbench_enabled";
/// Hits a collection's `GET` answers.
const LIST_SIZE: usize = 1000;
/// UBI events one click judgment reads at most.
const MAX_EVENTS: usize = 200_000;
/// The setting bounding a query set's queries (the plugin's; past it a plain-text 403).
const QUERY_SET_MAXIMUM: &str = "plugins.search_relevance.query_set.maximum";
/// Experiments one cluster runs at once (more answer 429).
const MAX_RUNNING: usize = 4;
/// The task an experiment's run is registered as (it keeps the cluster loaded while it runs).
const EXPERIMENT_ACTION: &str = "cluster:admin/opensearch/search_relevance/experiment/run";
/// Hits one experiment reads at most (queries × search configurations × `size`).
const MAX_RUN_HITS: usize = 200_000;
/// Judgment lists one experiment names at most, and the bytes of one list (as JSON) a run reads
/// or an import stores: what a run holds of them stays bounded before it's read.
const MAX_LISTS: usize = 10;
const MAX_LIST_BYTES: usize = if cfg!(test) { 8 << 10 } else { 32 << 20 };
/// UBI judgment lists one cluster builds at once (more answer 429).
const MAX_UBI_BUILDS: usize = 2;
/// The task a UBI judgment list's build is registered as.
const UBI_ACTION: &str = "cluster:admin/opensearch/search_relevance/judgment/ubi";
/// About how many times its JSON text a parsed JSON tree takes in memory.
const PARSED: usize = 3;
/// Results and variants a run writes per bulk, as it goes, and the bytes past which a page is
/// written sooner.
const PAGE: usize = 500;
const PAGE_BYTES: usize = 1 << 20;
/// The private setting marking an index as one of the Workbench's stores: set when the Workbench
/// makes one, never by a request.
pub const STORE: &str = "index.roll.search_relevance.store";
/// How [`crate::meta::blocks::check`] reports a write to a store from outside the Workbench.
pub const STORE_BLOCK: &str = "FORBIDDEN/search relevance store: it changes only through _plugins/_search_relevance";
/// The default UBI events and queries indices.
const UBI_EVENTS: &str = "ubi_events";
const UBI_QUERIES: &str = "ubi_queries";

/// One of the plugin's indices and the mapping it makes it with.
#[derive(Clone, Copy)]
struct Store {
    index: &'static str,
    mapping: &'static str,
}

/// Whether this module handles an API.
pub fn implemented(api: Api) -> bool {
    matches!(
        api,
        Api::SearchRelevancePutQuerySets
            | Api::SearchRelevancePostQuerySets
            | Api::SearchRelevanceGetQuerySets
            | Api::SearchRelevanceDeleteQuerySets
            | Api::SearchRelevanceSearchQuerySets
            | Api::SearchRelevancePutSearchConfigurations
            | Api::SearchRelevanceGetSearchConfigurations
            | Api::SearchRelevanceDeleteSearchConfigurations
            | Api::SearchRelevanceSearchSearchConfigurations
            | Api::SearchRelevancePutJudgments
            | Api::SearchRelevanceGetJudgments
            | Api::SearchRelevanceDeleteJudgments
            | Api::SearchRelevanceSearchJudgments
            | Api::SearchRelevancePutExperiments
            | Api::SearchRelevanceGetExperiments
            | Api::SearchRelevanceDeleteExperiments
            | Api::SearchRelevanceSearchExperiments
            | Api::SearchRelevanceStats
    )
}

pub async fn dispatch(ctx: &Ctx<'_>) -> EsResult<Reply> {
    if ctx.state().metadata.cluster_setting(ENABLED) == Some("false") {
        return Ok(Reply::Raw(403, "text/plain; charset=UTF-8".into(), bytes::Bytes::from_static(b"Search Relevance Workbench is disabled")));
    }
    match ctx.api {
        Api::SearchRelevancePutQuerySets => put_query_set(ctx).await,
        Api::SearchRelevancePostQuerySets => sample_query_set(ctx).await,
        Api::SearchRelevancePutSearchConfigurations => put_config(ctx).await,
        Api::SearchRelevancePutJudgments => put_judgment(ctx).await,
        Api::SearchRelevancePutExperiments => put_experiment(ctx).await,
        Api::SearchRelevanceGetQuerySets => get(ctx, QUERY_SETS, "query_set_id").await,
        Api::SearchRelevanceGetSearchConfigurations => get(ctx, CONFIGS, "search_configuration_id").await,
        Api::SearchRelevanceGetJudgments => get(ctx, JUDGMENTS, "judgment_id").await,
        Api::SearchRelevanceGetExperiments => get(ctx, EXPERIMENTS, "experiment_id").await,
        Api::SearchRelevanceDeleteQuerySets => delete(ctx, QUERY_SETS, "query_set_id").await,
        Api::SearchRelevanceDeleteSearchConfigurations => delete(ctx, CONFIGS, "search_configuration_id").await,
        Api::SearchRelevanceDeleteJudgments => delete(ctx, JUDGMENTS, "judgment_id").await,
        Api::SearchRelevanceDeleteExperiments => delete(ctx, EXPERIMENTS, "experiment_id").await,
        Api::SearchRelevanceSearchQuerySets => search(ctx, QUERY_SETS).await,
        Api::SearchRelevanceSearchSearchConfigurations => search(ctx, CONFIGS).await,
        Api::SearchRelevanceSearchJudgments => search(ctx, JUDGMENTS).await,
        Api::SearchRelevanceSearchExperiments => search(ctx, EXPERIMENTS).await,
        Api::SearchRelevanceStats => stats(ctx),
        other => Err(EsError::not_implemented(other.name())),
    }
}

// ------------------------------------------------------------------------------ errors and bodies

fn srw(status: u16, msg: impl Into<String>) -> EsError {
    EsError::new(status, "search_relevance_exception", msg)
}

fn iae(msg: impl Into<String>) -> EsError {
    EsError::java(400, "illegal_argument_exception", msg)
}

/// A field roll requires where the plugin answers a null pointer.
fn missing(field: &str) -> EsError {
    iae(format!("[{field}] is required"))
}

fn body_of(ctx: &Ctx) -> EsResult<Map> {
    match ctx.body()? {
        Some(Value::Obj(m)) => Ok(m),
        None => Err(EsError::new(400, "parse_exception", "request body is required")),
        Some(_) => Err(EsError::new(400, "parsing_exception", "Failed to parse object: expecting token of type [START_OBJECT]")),
    }
}

fn text(m: &Map, k: &str) -> Option<String> {
    m.get(k).and_then(Value::as_str).map(str::to_string)
}

/// `UUID.randomUUID().toString()`.
fn uuid() -> String {
    super::random_uuid()
}

/// Java's `Instant.toString()` of `ms` as the plugin stores it (`strict_date_time`).
fn timestamp(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map_or_else(|| ms.to_string(), |d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

fn sha256_hex(text: &str) -> String {
    use roll_crypto::sha2::Digest;
    roll_crypto::sha2::Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

// ------------------------------------------------------------------------------ stores

tokio::task_local! {
    /// Set around the Workbench's own writes to its stores ([`as_store`]).
    static WRITING: ();
}

/// Runs `f` as the Workbench's own write: there, and only there, its stores take writes. Nothing
/// a client sends sets it.
async fn as_store<F: Future>(f: F) -> F::Output {
    WRITING.scope((), f).await
}

/// Whether a write to `idx` is one into a Workbench store from outside the Workbench's APIs
/// (refused).
pub fn outside_write(idx: &crate::meta::IndexMeta) -> bool {
    idx.settings.get(STORE).is_some() && WRITING.try_with(|_| ()).is_err()
}

/// Whether store `s` has been made; an index of its name made some other way isn't it, and is
/// refused rather than read or written.
fn stored(cluster: &Cluster, s: Store) -> EsResult<bool> {
    match cluster.state().metadata.indices.get(s.index) {
        None => Ok(false),
        Some(i) if i.settings.get(STORE).is_some() => Ok(true),
        Some(_) => Err(not_ours(s)),
    }
}

fn not_ours(s: Store) -> EsError {
    srw(409, format!("index [{}] wasn't made by the Search Relevance Workbench: delete it, and the Workbench makes its store again", s.index))
}

/// Makes the store when it doesn't exist yet: one shard, as the plugin makes it, marked as the
/// Workbench's, and with no pipeline (a template's included) running on its writes.
async fn ensure(cluster: &Cluster, s: Store) -> EsResult<()> {
    if stored(cluster, s)? {
        return Ok(());
    }
    let Ok(Some(Value::Obj(mapping))) = crate::json::parse(s.mapping.as_bytes()) else { return Err(srw(500, "the store's mapping didn't parse")) };
    let mut req = crate::api::indices::CreateRequest { mappings: Some(mapping), ..Default::default() };
    req.settings.set("index.number_of_shards", "1");
    req.settings.set("index.auto_expand_replicas", "0-1");
    req.settings.set("index.default_pipeline", "_none");
    req.settings.set("index.final_pipeline", "_none");
    req.settings.set("index.search.default_pipeline", "_none");
    req.system.set(STORE, "true");
    let now = crate::time::now_millis();
    cluster
        .update(move |st| match st.metadata.indices.get(s.index) {
            // Another request made it meanwhile.
            Some(i) if i.settings.get(STORE).is_some() => Ok(()),
            Some(_) => Err(not_ours(s)),
            None => crate::api::indices::create_index(st, s.index, s.index, req, now).map(|_| ()),
        })
        .await
}

/// Writes document `id` of store `index` (made on first use), refreshed.
async fn write(cluster: &Cluster, s: Option<Store>, index: &str, id: &str, doc: &Value) -> EsResult<Value> {
    if let Some(s) = s {
        ensure(cluster, s).await?;
    }
    as_store(internal::call_system(cluster, "PUT", &format!("/{index}/_doc/{}?refresh=true", crate::xpack::enc(id)), Some(doc))).await
}

/// Whether `name` is one of the Workbench's stores' names.
pub fn is_store_name(name: &str) -> bool {
    [QUERY_SETS, CONFIGS, JUDGMENTS, EXPERIMENTS, VARIANTS, RESULTS].iter().any(|s| s.index == name)
}

/// The plugin's answer for a store not made yet: an empty search response.
fn no_hits() -> Value {
    let shards = obj! { "total" => 0, "successful" => 0, "skipped" => 0, "failed" => 0 };
    let hits = obj! { "total" => obj! { "value" => 0, "relation" => "eq" }, "max_score" => 0.0, "hits" => Value::Arr(Vec::new()) };
    obj! { "took" => 0, "timed_out" => false, "_shards" => shards, "hits" => hits }
}

/// Document `id`'s stored source in store `s` as its bytes, if it's there: measured before
/// anything parses it.
async fn read_bytes(cluster: &Cluster, s: Store, id: &str) -> EsResult<Option<bytes::Bytes>> {
    if !stored(cluster, s)? {
        return Ok(None);
    }
    let mut req = crate::rest::EsRequest::new("GET", &format!("/{}/_source/{}", s.index, crate::xpack::enc(id)));
    req.headers.push((internal::SYSTEM_HEADER.into(), "true".into()));
    let resp = crate::rest::handle(cluster, req).await;
    match resp.status {
        200 => Ok(Some(resp.body)),
        404 => Ok(None),
        status => Err(internal::error_from_body(status, &crate::json::parse(&resp.body).ok().flatten().unwrap_or(Value::Null))),
    }
}

/// A document the Workbench reads whole is refused past [`MAX_LIST_BYTES`].
fn too_big(what: &str, bytes: usize) -> EsError {
    iae(format!("{what} is [{bytes}] bytes: the Search Relevance Workbench keeps judgment lists of at most [{MAX_LIST_BYTES}]"))
}

/// Document `id`'s `_source` in store `s`, if it's there.
async fn read(cluster: &Cluster, s: Store, id: &str) -> EsResult<Option<Map>> {
    if !stored(cluster, s)? {
        return Ok(None);
    }
    let body = obj! { "query" => obj! { "term" => obj! { "_id" => id } } };
    let v = internal::call_system(cluster, "POST", &format!("/{}/_search", s.index), Some(&body)).await?;
    Ok(v.pointer(&["hits", "hits"]).and_then(Value::as_array).and_then(|h| h.first()).and_then(|h| h.get("_source")).and_then(Value::as_object).cloned())
}

/// `GET …/{collection}` (the store's search response, newest first) and `GET …/{collection}/{id}`
/// (one hit, or 404).
async fn get(ctx: &Ctx<'_>, s: Store, param: &str) -> EsResult<Reply> {
    let exists = stored(ctx.cluster, s)?;
    match ctx.path_param(param) {
        None => {
            if !exists {
                return Reply::ok(no_hits());
            }
            let body = obj! { "query" => obj! { "match_all" => obj! {} }, "sort" => Value::Arr(vec![obj! { "timestamp" => obj! { "order" => "desc" } }]), "size" => LIST_SIZE };
            Reply::ok(internal::call_system(ctx.cluster, "POST", &format!("/{}/_search", s.index), Some(&body)).await?)
        }
        Some(id) => {
            if !exists {
                return Err(srw(500, "Failed to get document").caused_by(EsError::index_not_found(s.index)));
            }
            // A judgment list is measured before the search parses it (the other stores' documents
            // are bounded where they're made), its read charged at its peak.
            if s.index == JUDGMENTS.index {
                let mut memory = search_aggs::memory::MemTracker::with_label(Some(ctx.cluster.breakers.request_budget().clone()), "<search relevance judgment>");
                memory.ensure(MAX_LIST_BYTES * (PARSED + 1)).map_err(crate::search::aggs::agg_error)?;
                if let Some(b) = read_bytes(ctx.cluster, s, id).await?
                    && b.len() > MAX_LIST_BYTES
                {
                    return Err(too_big(&format!("document [{id}]"), b.len()));
                }
            }
            let body = obj! { "query" => obj! { "term" => obj! { "_id" => id } } };
            let v = internal::call_system(ctx.cluster, "POST", &format!("/{}/_search", s.index), Some(&body)).await?;
            if v.pointer(&["hits", "hits"]).and_then(Value::as_array).is_none_or(|h| h.is_empty()) {
                return Err(EsError::new(404, "resource_not_found_exception", format!("Document not found: {id}")));
            }
            Reply::ok(v)
        }
    }
}

/// `DELETE …/{collection}/{id}`: the delete response (404 with `result: not_found`). The store is
/// made first if it isn't there, as the plugin's delete makes it.
async fn delete(ctx: &Ctx<'_>, s: Store, param: &str) -> EsResult<Reply> {
    let id = ctx.path_param(param).unwrap_or_default().to_string();
    // A deleted experiment's run stops, and stores nothing.
    if s.index == EXPERIMENTS.index {
        cancel_run(ctx.cluster, &id);
    }
    ensure(ctx.cluster, s).await?;
    let uri = format!("/{}/_doc/{}?refresh=true", s.index, crate::xpack::enc(&id));
    match as_store(internal::call_system(ctx.cluster, "DELETE", &uri, None)).await {
        Ok(v) => {
            let status = if v.get("result").and_then(Value::as_str) == Some("not_found") { 404 } else { 200 };
            Ok(Reply::Body(status, v))
        }
        // The delete response of a missing document, which the plugin passes on with its 404.
        Err(e) if e.status == 404 && e.kind != "index_not_found_exception" => {
            let shards = obj! { "total" => 1, "successful" => 1, "failed" => 0 };
            Ok(Reply::Body(404, obj! { "_index" => s.index, "_id" => id, "_version" => 1, "result" => "not_found", "forced_refresh" => true, "_shards" => shards, "_seq_no" => 0, "_primary_term" => 1 }))
        }
        Err(e) => Err(e),
    }
}

/// `GET|POST …/{collection}/_search`: a search of the store, run as the plugin runs it (the store
/// is its own). Nothing in it may read another index's documents: a terms lookup, an indexed
/// shape, a stored percolated document, `more_like_this` documents or a `wrapper` would read them
/// with the store's authority.
async fn search(ctx: &Ctx<'_>, s: Store) -> EsResult<Reply> {
    let body = ctx.body()?;
    if let Some(Value::Obj(m)) = &body
        && crate::query::reads::reads_elsewhere(m)
    {
        return Err(iae("a search of the Search Relevance Workbench's store reads only the store: no terms lookup, indexed shape, stored percolated document, more_like_this documents or wrapper"));
    }
    // Only the store itself, never an alias or data stream of its name.
    if !stored(ctx.cluster, s)? {
        return Reply::ok(no_hits());
    }
    Reply::ok(internal::call_system(ctx.cluster, "POST", &format!("/{}/_search", s.index), body.as_ref()).await?)
}

/// The query set limit (`plugins.search_relevance.query_set.maximum`, 1000 by default).
fn query_set_maximum(ctx: &Ctx) -> usize {
    ctx.state().metadata.cluster_setting(QUERY_SET_MAXIMUM).and_then(|v| v.parse().ok()).unwrap_or(1000)
}

/// The plugin's answer past the query set limit.
fn over_limit() -> Reply {
    Reply::Raw(403, "text/plain; charset=UTF-8".into(), bytes::Bytes::from_static(b"Query Set Limit Exceeded."))
}

// ------------------------------------------------------------------------------ query sets

fn query_set_doc(id: &str, name: &str, description: &str, sampling: &str, now: i64, queries: Vec<String>) -> Value {
    let qs: Vec<Value> = queries.into_iter().map(|q| obj! { "queryText" => q, "customFields" => obj! {} }).collect();
    obj! { "id" => id, "name" => name, "description" => description, "sampling" => sampling, "timestamp" => timestamp(now), "querySetQueries" => Value::Arr(qs) }
}

fn created(kind: &str, id: &str) -> EsResult<Reply> {
    let mut m = Map::new();
    m.insert(format!("{kind}_id"), Value::from(id));
    m.insert(format!("{kind}_result"), Value::from("CREATED"));
    Reply::ok(Value::Obj(m))
}

/// `PUT …/query_sets`: a `manual` set of the queries listed.
async fn put_query_set(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let m = body_of(ctx)?;
    let sampling = text(&m, "sampling").unwrap_or_else(|| "manual".into());
    if sampling != "manual" {
        return Err(srw(400, format!("Support sampling as manual only. sampling: {sampling}")));
    }
    let name = text(&m, "name").ok_or_else(|| missing("name"))?;
    let description = text(&m, "description").unwrap_or_default();
    let Some(list) = m.get("querySetQueries").and_then(Value::as_array) else { return Err(missing("querySetQueries")) };
    let queries: Vec<String> = list.iter().filter_map(|q| q.get("queryText").and_then(Value::as_str).map(str::to_string)).collect();
    if queries.len() > query_set_maximum(ctx) {
        return Ok(over_limit());
    }
    let id = uuid();
    write(ctx.cluster, Some(QUERY_SETS), QUERY_SETS.index, &id, &query_set_doc(&id, &name, &description, &sampling, ctx.now_ms, queries)).await?;
    created("query_set", &id)
}

/// `POST …/query_sets`: `querySetSize` queries sampled from `ubi_queries`' `user_query`: `topn`
/// (the most frequent), `random`, or `pptss` (probability proportional to frequency).
async fn sample_query_set(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let m = body_of(ctx)?;
    if !ctx.state().metadata.indices.contains_key(UBI_QUERIES) {
        return Err(srw(409, "UBI queries index does not exist"));
    }
    let sampling = text(&m, "sampling").unwrap_or_default();
    if !["topn", "random", "pptss"].contains(&sampling.as_str()) {
        return Err(srw(400, format!("Unknown sampler type: {sampling}")));
    }
    let name = text(&m, "name").ok_or_else(|| missing("name"))?;
    let description = text(&m, "description").unwrap_or_default();
    let size = m.get("querySetSize").and_then(Value::as_i64).unwrap_or(20).max(1) as usize;
    if size > query_set_maximum(ctx) {
        return Ok(over_limit());
    }
    // Read as the caller, as the plugin reads it: `ubi_queries` is the caller's to read or not.
    let body = obj! { "size" => 0, "aggs" => obj! { "q" => obj! { "terms" => obj! { "field" => "user_query", "size" => 10_000 } } } };
    let v = internal::call_as(ctx, ctx.cluster, "POST", &format!("/{UBI_QUERIES}/_search"), Some(&body)).await?;
    let counts: Vec<(String, u64)> = v
        .pointer(&["aggregations", "q", "buckets"])
        .and_then(Value::as_array)
        .map(|b| b.iter().filter_map(|b| Some((b.get("key")?.as_str()?.to_string(), b.get("doc_count")?.as_i64()?.max(0) as u64))).collect())
        .unwrap_or_default();
    let queries = sample(&sampling, counts, size);
    let id = uuid();
    write(ctx.cluster, Some(QUERY_SETS), QUERY_SETS.index, &id, &query_set_doc(&id, &name, &description, &sampling, ctx.now_ms, queries)).await?;
    created("query_set", &id)
}

/// `size` of the distinct queries with their counts (most frequent first, ties by text).
fn sample(sampling: &str, mut counts: Vec<(String, u64)>, size: usize) -> Vec<String> {
    use rand::Rng;
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    match sampling {
        "topn" => counts.into_iter().take(size).map(|(q, _)| q).collect(),
        "random" => {
            let mut rng = rand::thread_rng();
            let mut out = Vec::new();
            while !counts.is_empty() && out.len() < size {
                let i = rng.gen_range(0..counts.len());
                out.push(counts.swap_remove(i).0);
            }
            out
        }
        _ => {
            // Without replacement, each pick weighted by its count.
            let mut rng = rand::thread_rng();
            let mut out = Vec::new();
            while !counts.is_empty() && out.len() < size {
                let total: u64 = counts.iter().map(|c| c.1.max(1)).sum();
                let mut at = rng.gen_range(0..total);
                let i = counts.iter().position(|c| {
                    let w = c.1.max(1);
                    if at < w {
                        true
                    } else {
                        at -= w;
                        false
                    }
                });
                out.push(counts.remove(i.unwrap_or(0)).0);
            }
            out
        }
    }
}

// ------------------------------------------------------------------------------ search configurations

/// `PUT …/search_configurations`: `{name, index, query, searchPipeline?, description?}`, the query
/// a search body as text with `%SearchText%` where each query goes.
async fn put_config(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let m = body_of(ctx)?;
    let name = text(&m, "name").ok_or_else(|| missing("name"))?;
    let index = text(&m, "index").ok_or_else(|| missing("index"))?;
    let query = text(&m, "query").ok_or_else(|| missing("query"))?;
    if crate::meta::resolve::resolve(&ctx.state(), std::slice::from_ref(&index), &crate::meta::resolve::IndicesOptions::LENIENT_EXPAND_OPEN, ctx.now_ms).unwrap_or_default().is_empty() {
        return Err(srw(400, format!("Index [{index}] does not exist in the cluster")));
    }
    let id = uuid();
    let doc = obj! {
        "id" => id.clone(), "name" => name, "timestamp" => timestamp(ctx.now_ms), "index" => index, "query" => query,
        "searchPipeline" => text(&m, "searchPipeline").unwrap_or_default(), "description" => text(&m, "description").unwrap_or_default(),
    };
    write(ctx.cluster, Some(CONFIGS), CONFIGS.index, &id, &doc).await?;
    created("search_configuration", &id)
}

// ------------------------------------------------------------------------------ judgments

/// `PUT …/judgments`: `IMPORT_JUDGMENT` stores the ratings given; `UBI_JUDGMENT` builds them from
/// UBI's events (COEC) behind the answer.
async fn put_judgment(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let m = body_of(ctx)?;
    let ty = text(&m, "type").unwrap_or_default();
    let name = text(&m, "name").ok_or_else(|| missing("name"))?;
    let id = uuid();
    let now = ctx.now_ms;
    let base = |status: &str, metadata: Value, ratings: Value| {
        obj! { "id" => id.clone(), "timestamp" => timestamp(now), "name" => name.clone(), "status" => status, "type" => ty.clone(), "metadata" => metadata, "judgmentRatings" => ratings }
    };
    match ty.as_str() {
        "IMPORT_JUDGMENT" => {
            let ratings = m.get("judgmentRatings").cloned().ok_or_else(|| missing("judgmentRatings"))?;
            let doc = base("COMPLETED", obj! {}, ratings);
            // The stored document, measured as a run reads it.
            let bytes = doc.to_json().len();
            if bytes > MAX_LIST_BYTES {
                return Err(too_big("the judgment list", bytes));
            }
            write(ctx.cluster, Some(JUDGMENTS), JUDGMENTS.index, &id, &doc).await?;
            ctx.cluster.srw.count(Stat::ImportJudgments);
        }
        "UBI_JUDGMENT" => {
            let model = text(&m, "clickModel").unwrap_or_default();
            let max_rank = m.get("maxRank").and_then(Value::as_i64).unwrap_or(20).clamp(1, 1000) as u32;
            let events = text(&m, "ubiEventsIndex");
            let (start, end) = (text(&m, "startDate").unwrap_or_default(), text(&m, "endDate").unwrap_or_default());
            let index = events.clone().unwrap_or_else(|| UBI_EVENTS.into());
            if !has_ubi_fields(ctx.cluster, &index) {
                return Err(match events {
                    None => srw(400, format!("No 'ubiEventsIndex' parameter was provided and the default UBI events index [{UBI_EVENTS}] does not exist or is missing required UBI event fields (query_id, action_name, event_attributes.object.object_id). Ingest UBI events data into [{UBI_EVENTS}], or set the 'ubiEventsIndex' parameter to an existing UBI events index.")),
                    Some(i) => srw(400, format!("The UBI events index [{i}] does not exist or is missing required UBI event fields (query_id, action_name, event_attributes.object.object_id).")),
                });
            }
            let metadata = obj! { "clickModel" => model.clone(), "endDate" => end.clone(), "ubiEventsIndex" => index.clone(), "startDate" => start.clone(), "maxRank" => max_rank };
            if model != "coec" {
                let doc = base("ERROR", obj! { "error" => format!("Unsupported click model: {model}") }, Value::Arr(Vec::new()));
                write(ctx.cluster, Some(JUDGMENTS), JUDGMENTS.index, &id, &doc).await?;
                return Reply::ok(obj! { "judgment_id" => id });
            }
            // A slot taken before anything awaits; the build holds its events' text, charged.
            let slot = Ending(
                ctx.cluster,
                ctx.cluster.tasks.start_detached(crate::cluster::NewTask {
                    action: UBI_ACTION.into(),
                    description: format!("search relevance judgment [{id}]"),
                    describe: None,
                    parent: None,
                    headers: Vec::new(),
                    cancellable: false,
                    cancelled: None,
                }),
            );
            if ctx.cluster.tasks.list().iter().filter(|t| t.action == UBI_ACTION).count() > MAX_UBI_BUILDS {
                return Err(EsError::new(429, "rejected_execution_exception", format!("{MAX_UBI_BUILDS} UBI judgment lists are being built on this cluster: build another when one ends")));
            }
            let mut memory = search_aggs::memory::MemTracker::with_label(Some(ctx.cluster.breakers.request_budget().clone()), "<search relevance judgment>");
            let ratings = ubi_ratings(ctx, &index, max_rank, &start, &end, &mut memory).await?;
            let doc = base("COMPLETED", metadata, ratings);
            let bytes = doc.to_json().len();
            if bytes > MAX_LIST_BYTES {
                return Err(too_big("the judgment list these events make", bytes));
            }
            write(ctx.cluster, Some(JUDGMENTS), JUDGMENTS.index, &id, &doc).await?;
            ctx.cluster.srw.count(Stat::UbiJudgments);
            drop(slot);
        }
        "LLM_JUDGMENT" => return Err(iae("LLM_JUDGMENT isn't run by roll: it needs an ML Commons model, and it would send documents to a model provider")),
        _ => {
            return Err(iae("Invalid or missing judgment type").caused_by(iae(format!("No enum constant org.opensearch.searchrelevance.model.JudgmentType.{ty}"))));
        }
    }
    Reply::ok(obj! { "judgment_id" => id })
}

/// Whether `index` exists with the UBI event fields the plugin requires.
fn has_ubi_fields(cluster: &Cluster, index: &str) -> bool {
    let st = cluster.state();
    let Some(meta) = st.metadata.indices.get(index) else { return false };
    let m = meta.mapping_json(false);
    let has = |path: &[&str]| {
        let mut at = &m;
        for p in path {
            match at.get("properties").and_then(|x| x.get(p)) {
                Some(x) => at = x,
                None => return false,
            }
        }
        true
    };
    has(&["query_id"]) && has(&["action_name"]) && has(&["event_attributes", "object", "object_id"])
}

/// One query's UBI events: (document, position) → (impressions, clicks).
type EventCells = std::collections::HashMap<(String, u32), (u64, u64)>;

/// The ratings COEC makes of UBI events (`impression` and `click`, each with its query's text,
/// document and position), as the plugin stores them: per query in the order first met,
/// `{docId, rating}` with the rating a string to three decimals. The events are read as the
/// caller (the index is theirs to read or not), through a scroll, at most [`MAX_EVENTS`].
async fn ubi_ratings(ctx: &Ctx<'_>, index: &str, max_rank: u32, start: &str, end: &str, memory: &mut search_aggs::memory::MemTracker) -> EsResult<Value> {
    let mut filter = vec![obj! { "terms" => obj! { "action_name" => Value::Arr(vec![Value::from("impression"), Value::from("click")]) } }];
    if !start.is_empty() || !end.is_empty() {
        let mut range = Map::new();
        if !start.is_empty() {
            range.insert("gte".into(), Value::from(start));
        }
        if !end.is_empty() {
            range.insert("lte".into(), Value::from(end));
        }
        filter.push(obj! { "range" => obj! { "timestamp" => Value::Obj(range) } });
    }
    let body = obj! {
        "size" => 5000, "query" => obj! { "bool" => obj! { "filter" => Value::Arr(filter) } },
        // Only the leaves read: an event's other attributes never come back.
        "_source" => Value::Arr(["user_query", "action_name", "event_attributes.object.object_id", "event_attributes.position.ordinal"].into_iter().map(Value::from).collect()),
    };
    let mut page = internal::call_as(ctx, ctx.cluster, "POST", &format!("/{}/_search?scroll=1m", crate::xpack::enc(index)), Some(&body)).await?;
    // Per query (in the order first met): its cells, (document, position) → (impressions, clicks).
    let mut order: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut queries: Vec<(String, EventCells)> = Vec::new();
    let mut read = 0usize;
    // The text kept (each query twice and again per cell, as COEC copies it, each document twice,
    // with their maps' share): charged as it's kept, and a list past the bound is refused before
    // anything is stored.
    let mut kept = 0usize;
    let mut refused: Option<EsError> = None;
    let none = Vec::new();
    let scroll_id = loop {
        // Read where it lies: a page is held once.
        let hits = page.pointer(&["hits", "hits"]).and_then(Value::as_array).unwrap_or(&none);
        for h in hits {
            let s = h.get("_source");
            let get = |p: &[&str]| s.and_then(|s| s.pointer(p));
            let (Some(q), Some(d), Some(pos), Some(a)) = (
                get(&["user_query"]).and_then(Value::as_str),
                get(&["event_attributes", "object", "object_id"]).map(Value::to_es_string),
                get(&["event_attributes", "position", "ordinal"]).and_then(Value::as_i64),
                get(&["action_name"]).and_then(Value::as_str),
            ) else {
                continue;
            };
            if pos < 1 || pos > i64::from(u32::MAX) {
                continue;
            }
            let at = match order.get(q) {
                Some(at) => *at,
                None => {
                    kept += 2 * q.len() + 64;
                    queries.push((q.to_string(), std::collections::HashMap::new()));
                    order.insert(q.to_string(), queries.len() - 1);
                    queries.len() - 1
                }
            };
            let c = match queries[at].1.entry((d, pos as u32)) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    // The document, and the query as COEC copies it for each cell.
                    kept += q.len() + 2 * e.key().0.len() + 48;
                    e.insert((0, 0))
                }
            };
            if a == "click" { c.1 += 1 } else { c.0 += 1 }
        }
        let charged = memory.ensure(kept).map_err(crate::search::aggs::agg_error);
        if kept > MAX_LIST_BYTES || charged.is_err() {
            refused = Some(charged.err().unwrap_or_else(|| too_big(&format!("the judgment list the UBI events of [{index}] make (narrow them with startDate and endDate)"), kept)));
            break page.get("_scroll_id").and_then(Value::as_str).map(str::to_string);
        }
        read += hits.len();
        let id = page.get("_scroll_id").and_then(Value::as_str).map(str::to_string);
        if hits.is_empty() || read >= MAX_EVENTS {
            break id;
        }
        let Some(id) = id else { break None };
        page = internal::call_as(ctx, ctx.cluster, "POST", "/_search/scroll", Some(&obj! { "scroll" => "1m", "scroll_id" => id })).await?;
    };
    if let Some(id) = scroll_id {
        let _ = internal::call_as(ctx, ctx.cluster, "DELETE", "/_search/scroll", Some(&obj! { "scroll_id" => id })).await;
    }
    if let Some(e) = refused {
        return Err(e);
    }
    let cells = queries.iter().flat_map(|(q, cs)| cs.iter().map(move |((d, p), (i, c))| (q.as_str(), d.as_str(), *p, *i, *c)));
    let judged = crate::analytics::coec(cells, max_rank, |_| true);
    let mut by_query: Vec<Vec<&crate::analytics::Judged>> = vec![Vec::new(); queries.len()];
    for j in &judged {
        if let Some(i) = order.get(&j.query) {
            by_query[*i].push(j);
        }
    }
    let out: Vec<Value> = queries
        .iter()
        .zip(by_query)
        .filter(|(_, rs)| !rs.is_empty())
        .map(|((q, _), mut rs)| {
            rs.sort_by(|a, b| a.doc.cmp(&b.doc));
            let ratings: Vec<Value> = rs.iter().map(|j| obj! { "docId" => j.doc.clone(), "rating" => format!("{:.3}", j.coec) }).collect();
            obj! { "query" => q.clone(), "ratings" => Value::Arr(ratings) }
        })
        .collect();
    Ok(Value::Arr(out))
}

// ------------------------------------------------------------------------------ experiments

/// `PUT …/experiments`: `{querySetId, searchConfigurationList, judgmentList?, size, type}`, run
/// behind the answer.
async fn put_experiment(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let m = body_of(ctx)?;
    let ty = text(&m, "type").unwrap_or_default();
    match ty.as_str() {
        "POINTWISE_EVALUATION" | "PAIRWISE_COMPARISON" => {}
        "HYBRID_OPTIMIZER" => return Err(iae("HYBRID_OPTIMIZER experiments aren't run by roll yet: they need neural-search hybrid query pipelines")),
        _ => return Err(iae("Invalid or missing experiment type")),
    }
    let ids = |k: &str| -> Vec<String> { m.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default() };
    let qs_id = text(&m, "querySetId").ok_or_else(|| missing("querySetId"))?;
    let configs = ids("searchConfigurationList");
    match (ty.as_str(), configs.len()) {
        ("POINTWISE_EVALUATION", n) if n != 1 => return Err(srw(400, "POINTWISE_EVALUATION requires exactly 1 search configuration")),
        ("PAIRWISE_COMPARISON", n) if n != 2 => return Err(srw(400, "PAIRWISE_COMPARISON requires exactly 2 search configurations")),
        _ => {}
    }
    let judgments = ids("judgmentList");
    // Bounded before anything is read: each list is read whole.
    if judgments.len() > MAX_LISTS {
        return Err(iae(format!("[judgmentList] names at most [{MAX_LISTS}] judgments, not [{}]", judgments.len())));
    }
    if let Some(j) = judgments.iter().enumerate().find_map(|(i, j)| judgments[..i].contains(j).then_some(j)) {
        return Err(iae(format!("[judgmentList] names judgment [{j}] twice")));
    }
    let size = m.get("size").and_then(Value::as_i64).unwrap_or(10).clamp(1, 1000) as usize;
    // The run's slot is taken before anything awaits, so PUTs racing each other can't all pass
    // the count. It's registered as a task until the run ends: it keeps the cluster loaded, and a
    // delete (or the node going) cancels it.
    let id = uuid();
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slot = Ending(
        ctx.cluster,
        ctx.cluster.tasks.start_detached(crate::cluster::NewTask {
            action: EXPERIMENT_ACTION.into(),
            description: run_description(&id),
            describe: None,
            parent: None,
            headers: Vec::new(),
            cancellable: true,
            cancelled: Some(cancelled.clone()),
        }),
    );
    if running(ctx.cluster) > MAX_RUNNING {
        return Err(EsError::new(429, "rejected_execution_exception", format!("{MAX_RUNNING} Search Relevance Workbench experiments are running on this cluster: start another when one ends")));
    }
    let Some(qs) = read(ctx.cluster, QUERY_SETS, &qs_id).await? else { return Err(srw(400, format!("QuerySet [{qs_id}] does not exist"))) };
    let mut confs = Vec::new();
    for c in &configs {
        match read(ctx.cluster, CONFIGS, c).await? {
            Some(s) => confs.push((c.clone(), s)),
            None => return Err(srw(400, format!("SearchConfig [{c}] does not exist"))),
        }
    }
    // Each list is charged as it's read, before the next, and hashed for the signature from its
    // text; only a pointwise run keeps them.
    let mut memory = search_aggs::memory::MemTracker::with_label(Some(ctx.cluster.breakers.request_budget().clone()), "<search relevance experiment>");
    let (mut held, mut hashed) = (0usize, <roll_crypto::sha2::Sha256 as roll_crypto::sha2::Digest>::new());
    roll_crypto::sha2::Digest::update(&mut hashed, b"[");
    let mut lists = Vec::new();
    let pointwise = ty == "POINTWISE_EVALUATION";
    for (i, j) in judgments.iter().enumerate() {
        // The most a read can bring is reserved before it, then what it brought.
        // The read path parses the document before it answers its bytes, so its peak is the
        // parsed tree and the text.
        memory.ensure(held + MAX_LIST_BYTES * (PARSED + 1)).map_err(crate::search::aggs::agg_error)?;
        let Some(text) = read_bytes(ctx.cluster, JUDGMENTS, j).await? else { return Err(srw(400, format!("Judgment [{j}] does not exist"))) };
        if text.len() > MAX_LIST_BYTES {
            return Err(too_big(&format!("judgment [{j}]"), text.len()));
        }
        held += text.len() * if pointwise { PARSED } else { 1 };
        memory.ensure(held).map_err(crate::search::aggs::agg_error)?;
        if i > 0 {
            roll_crypto::sha2::Digest::update(&mut hashed, b",");
        }
        roll_crypto::sha2::Digest::update(&mut hashed, &text);
        if pointwise {
            match crate::json::parse(&text) {
                Ok(Some(Value::Obj(list))) => lists.push(list),
                _ => return Err(srw(500, format!("judgment [{j}] isn't a JSON object"))),
            }
        }
    }
    roll_crypto::sha2::Digest::update(&mut hashed, b"]");
    if ty == "POINTWISE_EVALUATION" && lists.is_empty() {
        return Err(iae("POINTWISE_EVALUATION needs a judgmentList"));
    }
    let queries: Vec<String> = qs.get("querySetQueries").and_then(Value::as_array).map(|a| a.iter().filter_map(|q| q.get("queryText").and_then(Value::as_str).map(str::to_string)).collect()).unwrap_or_default();
    // The plugin's limit holds for the set the run reads, however it was stored.
    if queries.len() > query_set_maximum(ctx) {
        return Ok(over_limit());
    }
    let hits = queries.len().saturating_mul(confs.len()).saturating_mul(size);
    if hits > MAX_RUN_HITS {
        return Err(iae(format!("an experiment reads at most [{MAX_RUN_HITS}] hits (queries × search configurations × size): this one would read [{hits}]")));
    }
    let signature = obj! {
        "query_set" => sha256_hex(&Value::Obj(qs.clone()).to_string()),
        "judgment_list" => roll_crypto::sha2::Digest::finalize(hashed).iter().map(|b| format!("{b:02x}")).collect::<String>(),
        "search_configurations" => sha256_hex(&Value::Arr(confs.iter().map(|(_, c)| Value::Obj(c.clone())).collect()).to_string()),
    };
    let mut doc = obj! {
        "id" => id.clone(), "timestamp" => timestamp(ctx.now_ms), "name" => format!("{ty}-{}", &id[..8]), "type" => ty.clone(), "status" => "PROCESSING",
        "querySetId" => qs_id, "searchConfigurationList" => Value::Arr(configs.into_iter().map(Value::from).collect()),
        "judgmentList" => Value::Arr(judgments.iter().cloned().map(Value::from).collect()), "size" => size,
        "isScheduled" => false, "scheduledExperimentJobId" => Value::Null, "results" => Value::Arr(Vec::new()), "inputSignature" => signature,
    };
    write(ctx.cluster, Some(EXPERIMENTS), EXPERIMENTS.index, &id, &doc).await?;
    ctx.cluster.srw.count(Stat::Experiments);
    ctx.cluster.srw.count(if ty == "PAIRWISE_COMPARISON" { Stat::Pairwise } else { Stat::Pointwise });
    let run = Run {
        id: id.clone(),
        ty,
        queries,
        confs,
        judgments,
        lists,
        size,
        // As snapshot management keeps its user: the cluster's owner (no user of its own) runs
        // with the cluster's authority, anyone else as themselves.
        owner: internal::stored_user(crate::xpack::security::principal(ctx)).as_ref().and_then(internal::principal_of),
        cancelled,
        task: slot.hand_over(),
        // A pairwise run keeps no lists, so nothing stays charged for them.
        lists_memory: pointwise.then_some(memory),
    };
    match ctx.cluster.handle() {
        Some(cluster) => {
            crate::rest::spawn_charged(async move {
                let mut doc = doc;
                finish(&cluster, run, &mut doc).await;
            });
        }
        None => finish(ctx.cluster, run, &mut doc).await,
    }
    created("experiment", &id)
}

/// One experiment to run.
struct Run {
    id: String,
    ty: String,
    queries: Vec<String>,
    /// (id, stored configuration).
    confs: Vec<(String, Map)>,
    judgments: Vec<String>,
    /// The judgment lists, as stored.
    lists: Vec<Map>,
    size: usize,
    owner: Option<crate::xpack::security::Principal>,
    /// Its task's cancellation (a delete, the node going).
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    task: u64,
    /// What reading its judgment lists charged, held while the run holds them.
    lists_memory: Option<search_aggs::memory::MemTracker>,
}

/// The task description an experiment's run is registered under.
fn run_description(id: &str) -> String {
    format!("search relevance experiment [{id}]")
}

/// Experiments running on the cluster.
fn running(cluster: &Cluster) -> usize {
    cluster.tasks.list().iter().filter(|t| t.action == EXPERIMENT_ACTION).count()
}

/// Cancels experiment `id`'s run, if one is running.
fn cancel_run(cluster: &Cluster, id: &str) {
    let description = run_description(id);
    for t in cluster.tasks.list().iter().filter(|t| t.action == EXPERIMENT_ACTION && t.description == description) {
        t.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Ends a run's task however its future ends.
struct Ending<'a>(&'a Cluster, u64);

impl Ending<'_> {
    /// The task, now the run's to end.
    fn hand_over(self) -> u64 {
        let task = self.1;
        std::mem::forget(self);
        task
    }
}

impl Drop for Ending<'_> {
    fn drop(&mut self) {
        self.0.tasks.end(self.1);
    }
}

/// What a run makes besides its experiment's own document: evaluation results and variants,
/// written in pages as they're made, and the memory it holds, charged to the cluster's request
/// breaker until the run ends.
struct Output<'a> {
    cluster: &'a Cluster,
    /// The page being filled (`_bulk` lines) and its documents.
    page: String,
    docs: usize,
    /// Every (store, id) written so far: deleted again if the run ends without its experiment.
    written: Vec<(&'static str, String)>,
    /// Bytes held besides the page.
    held: usize,
    memory: search_aggs::memory::MemTracker,
}

impl<'a> Output<'a> {
    fn new(cluster: &'a Cluster) -> Output<'a> {
        let budget = Some(cluster.breakers.request_budget().clone());
        Output { cluster, page: String::new(), docs: 0, written: Vec::new(), held: 0, memory: search_aggs::memory::MemTracker::with_label(budget, "<search relevance experiment>") }
    }

    /// Charges `bytes` more, held until the run ends.
    fn hold(&mut self, bytes: usize) -> EsResult<()> {
        self.held += bytes;
        self.memory.ensure(self.held + self.page.len()).map_err(crate::search::aggs::agg_error)
    }

    /// Adds document `id` of store `s` to the page, writing the page once it's full.
    async fn add(&mut self, s: Store, id: String, doc: &Value) -> EsResult<()> {
        self.page.push_str(&obj! { "index" => obj! { "_index" => s.index, "_id" => id.clone() } }.to_json());
        self.page.push('\n');
        self.page.push_str(&doc.to_json());
        self.page.push('\n');
        self.docs += 1;
        let kept = id.len() + 32;
        self.written.push((s.index, id));
        self.hold(kept)?;
        if self.docs >= PAGE || self.page.len() >= PAGE_BYTES {
            self.flush().await?;
        }
        Ok(())
    }

    /// Writes the page (unrefreshed: [`Output::refresh`] does that once, at the end).
    async fn flush(&mut self) -> EsResult<()> {
        if self.page.is_empty() {
            return Ok(());
        }
        ensure(self.cluster, RESULTS).await?;
        ensure(self.cluster, VARIANTS).await?;
        let page = std::mem::take(&mut self.page);
        self.docs = 0;
        bulk_errors(&as_store(internal::call_ndjson_system(self.cluster, "/_bulk", page)).await?)
    }

    async fn refresh(&self) {
        if !self.written.is_empty() {
            let _ = internal::call_system(self.cluster, "POST", &format!("/{},{}/_refresh", RESULTS.index, VARIANTS.index), None).await;
        }
    }

    /// Deletes what the run wrote: its experiment failed, or is gone.
    async fn remove(&mut self) {
        self.page.clear();
        for chunk in self.written.chunks(PAGE) {
            let mut ndjson = String::new();
            for (index, id) in chunk {
                ndjson.push_str(&obj! { "delete" => obj! { "_index" => *index, "_id" => id.clone() } }.to_json());
                ndjson.push('\n');
            }
            let _ = as_store(internal::call_ndjson_system(self.cluster, "/_bulk?refresh=true", ndjson)).await;
        }
        self.written.clear();
    }
}

/// The first failed item of a `_bulk` answer, as an error.
fn bulk_errors(v: &Value) -> EsResult<()> {
    if v.get("errors").and_then(Value::as_bool) != Some(true) {
        return Ok(());
    }
    let items = v.get("items").and_then(Value::as_array).into_iter().flatten();
    let reason = items.filter_map(|i| i.as_object()?.values().next()?.pointer(&["error", "reason"])?.as_str().map(str::to_string)).next();
    Err(srw(500, format!("writing the experiment's results failed: {}", reason.unwrap_or_default())))
}

/// Runs `run` and stores its results and status in `doc`. A cancelled run stores nothing (a
/// deleted experiment stays deleted; one the node stopped is marked when the cluster loads
/// again). Results and variants are written as they're made; the experiment is updated in
/// place, only while it exists, once they're searchable, and what a run that ends without its
/// experiment wrote is deleted again.
async fn finish(cluster: &Cluster, mut run: Run, doc: &mut Value) {
    let _ending = Ending(cluster, run.task);
    let mut out = Output::new(cluster);
    let outcome = match run.ty.as_str() {
        "PAIRWISE_COMPARISON" => pairwise(cluster, &run, &mut out).await,
        _ => pointwise(cluster, &mut run, &mut out).await,
    };
    let cancelled = |run: &Run| run.cancelled.load(std::sync::atomic::Ordering::Relaxed);
    let Value::Obj(d) = doc else { return };
    if cancelled(&run) {
        out.remove().await;
        return;
    }
    match outcome {
        Ok(results) => {
            d.insert("status".into(), Value::from("COMPLETED"));
            d.insert("results".into(), results);
            out.refresh().await;
        }
        Err(e) => {
            d.insert("status".into(), Value::from("ERROR"));
            d.insert("results".into(), Value::Arr(vec![obj! { "error" => e.reason().to_string() }]));
            out.remove().await;
        }
    }
    let uri = format!("/{}/_update/{}?refresh=true", EXPERIMENTS.index, crate::xpack::enc(&run.id));
    // A store deleted meanwhile took the experiment with it (an update would make the index).
    if cancelled(&run) || !matches!(stored(cluster, EXPERIMENTS), Ok(true)) || as_store(internal::call_system(cluster, "POST", &uri, Some(&obj! { "doc" => Value::Obj(d.clone()) }))).await.is_err() {
        out.remove().await;
    }
}

/// The ids configuration `conf` finds for query `q`: its query text with `%SearchText%` replaced
/// (as JSON string content), `size` hits, run as the experiment's owner.
async fn search_ids(cluster: &Cluster, run: &Run, conf: &Map, q: &str) -> EsResult<Vec<String>> {
    if run.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(EsError::new(400, "task_cancelled_exception", "cancelled"));
    }
    // Its maker may have lost their access since: each search is theirs, checked as it runs.
    if let Some(e) = internal::principal_refusal(cluster, run.owner.as_ref()) {
        return Err(e);
    }
    let index = conf.get("index").and_then(Value::as_str).unwrap_or_default();
    let template = conf.get("query").and_then(Value::as_str).unwrap_or_default();
    let escaped = Value::from(q).to_string();
    let text = template.replace("%SearchText%", &escaped[1..escaped.len() - 1]);
    let mut body = match crate::json::parse(text.as_bytes()) {
        Ok(Some(Value::Obj(b))) => b,
        _ => return Err(iae(format!("the search configuration's query isn't a JSON object for [{q}]"))),
    };
    body.insert("size".into(), Value::from(run.size));
    body.insert("_source".into(), Value::from(false));
    let pipeline = conf.get("searchPipeline").and_then(Value::as_str).filter(|p| !p.is_empty());
    let uri = match pipeline {
        Some(p) => format!("/{}/_search?search_pipeline={}", crate::xpack::enc(index), crate::xpack::enc(p)),
        None => format!("/{}/_search", crate::xpack::enc(index)),
    };
    let v = internal::as_principal(run.owner.clone(), internal::call(cluster, "POST", &uri, Some(&Value::Obj(body)))).await?;
    Ok(v.pointer(&["hits", "hits"]).and_then(Value::as_array).map(|h| h.iter().filter_map(|h| h.get("_id").and_then(Value::as_str).map(str::to_string)).collect()).unwrap_or_default())
}

/// One query's ratings, indexed for a run: document → rating, and what the metrics need of all
/// of them.
#[derive(Default)]
pub struct Rated {
    by_doc: std::collections::HashMap<String, f64>,
    /// The highest rating: documents rated it are the relevant ones, when it's above 0.
    max: f64,
    relevant: usize,
    /// The ideal DCG at the run's `k`.
    idcg: f64,
}

impl Rated {
    pub fn new(by_doc: std::collections::HashMap<String, f64>, k: usize) -> Rated {
        let max = by_doc.values().copied().fold(f64::NEG_INFINITY, f64::max);
        let relevant = if max > 0.0 { by_doc.values().filter(|r| **r >= max).count() } else { 0 };
        // Only the best `k` count: select them, then sort those.
        let mut ideal: Vec<f64> = by_doc.values().copied().collect();
        let k = k.min(ideal.len());
        if k > 0 && k < ideal.len() {
            ideal.select_nth_unstable_by(k - 1, |a, b| b.total_cmp(a));
        }
        ideal.truncate(k);
        ideal.sort_by(|a, b| b.total_cmp(a));
        let idcg = ideal.iter().enumerate().map(|(i, r)| (2f64.powf(*r) - 1.0) / ((i + 2) as f64).log2()).sum();
        Rated { by_doc, max, relevant, idcg }
    }
}

/// The judgment lists' ratings by query (a later list's wins for a document), indexed at `k`, and
/// about the bytes the index holds.
fn index_ratings(lists: &[Map], k: usize) -> (std::collections::HashMap<String, Rated>, usize) {
    let mut by_query: std::collections::HashMap<String, std::collections::HashMap<String, f64>> = std::collections::HashMap::new();
    let mut bytes = 0;
    for l in lists {
        for jr in l.get("judgmentRatings").and_then(Value::as_array).into_iter().flatten() {
            let Some(q) = jr.get("query").and_then(Value::as_str) else { continue };
            let docs = by_query.entry(q.to_string()).or_insert_with(|| {
                bytes += q.len() + 64;
                std::collections::HashMap::new()
            });
            for r in jr.get("ratings").and_then(Value::as_array).into_iter().flatten() {
                let Some(d) = r.get("docId").map(Value::to_es_string) else { continue };
                let rating = r.get("rating").and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0.0);
                bytes += d.len() + 48;
                docs.insert(d, rating);
            }
        }
    }
    (by_query.into_iter().map(|(q, docs)| (q, Rated::new(docs, k))).collect(), bytes)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// The plugin's pointwise metrics of `found` (best first) against `rated`, at `k`.
pub fn pointwise_metrics(found: &[String], rated: &Rated, k: usize) -> Vec<(String, f64)> {
    let rating = |d: &str| rated.by_doc.get(d).copied();
    let relevant = |r: f64| rated.max > 0.0 && r >= rated.max;
    let n = found.len();
    let judged = found.iter().filter(|d| rating(d).is_some()).count();
    let mut hits = 0usize;
    let mut ap = 0.0;
    let mut rr = 0.0;
    let mut dcg = 0.0;
    for (i, d) in found.iter().enumerate() {
        let r = rating(d).unwrap_or(0.0);
        if relevant(r) {
            hits += 1;
            ap += hits as f64 / (i + 1) as f64;
            if rr == 0.0 {
                rr = 1.0 / (i + 1) as f64;
            }
        }
        dcg += (2f64.powf(r) - 1.0) / ((i + 2) as f64).log2();
    }
    let ratio = |a: f64, b: f64| if b > 0.0 { a / b } else { 0.0 };
    vec![
        (format!("Coverage@{k}"), round2(ratio(judged as f64, n as f64))),
        (format!("Precision@{k}"), round2(ratio(hits as f64, n as f64))),
        (format!("Recall@{k}"), round2(ratio(hits as f64, rated.relevant as f64))),
        (format!("MAP@{k}"), round2(ratio(ap, rated.relevant as f64))),
        ("MRR".to_string(), round2(rr)),
        (format!("DCG@{k}"), round2(dcg)),
        (format!("NDCG@{k}"), round2(ratio(dcg, rated.idcg))),
    ]
}

async fn pointwise(cluster: &Cluster, run: &mut Run, out: &mut Output<'_>) -> EsResult<Value> {
    // Indexed once, off the async workers: a click list can rate tens of thousands of documents
    // for one query.
    let (lists, k) = (std::mem::take(&mut run.lists), run.size);
    let sink = search_index::cpu::current();
    let (rated, bytes) = tokio::task::spawn_blocking(move || search_index::cpu::charge(sink, || index_ratings(&lists, k))).await.map_err(|_| srw(500, "indexing the judgment lists failed"))?;
    // The lists are gone: their charge goes, the index's comes.
    run.lists_memory = None;
    out.hold(bytes)?;
    let unrated = Rated::default();
    let mut results = Vec::new();
    for q in &run.queries {
        let rated = rated.get(q).unwrap_or(&unrated);
        for (cid, conf) in &run.confs {
            let found = search_ids(cluster, run, conf, q).await?;
            let metrics: Vec<Value> = pointwise_metrics(&found, rated, run.size).into_iter().map(|(m, v)| obj! { "metric" => m, "value" => v }).collect();
            let (eval_id, variant_id) = (uuid(), uuid());
            let now = crate::time::now_millis();
            let result = obj! {
                "id" => eval_id.clone(), "timestamp" => timestamp(now), "searchConfigurationId" => cid.clone(), "searchText" => q.clone(),
                "judgmentIds" => Value::Arr(run.judgments.iter().cloned().map(Value::from).collect()),
                "documentIds" => Value::Arr(found.into_iter().map(Value::from).collect()), "metrics" => Value::Arr(metrics),
                "experimentId" => run.id.clone(), "experimentVariantId" => variant_id.clone(),
            };
            out.add(RESULTS, eval_id.clone(), &result).await?;
            let variant = obj! {
                "id" => variant_id.clone(), "timestamp" => timestamp(now), "type" => run.ty.clone(), "status" => "COMPLETED", "experimentId" => run.id.clone(),
                "parameters" => obj! { "searchConfigId" => cid.clone(), "searchPipeline" => conf.get("searchPipeline").cloned().unwrap_or(Value::from("")) }, "results" => obj! { "evaluationResultId" => eval_id.clone() },
            };
            out.add(VARIANTS, variant_id, &variant).await?;
            out.hold(eval_id.len() + q.len() + cid.len() + 96)?;
            results.push(obj! { "evaluationId" => eval_id, "queryText" => q.clone(), "searchConfigurationId" => cid.clone() });
        }
    }
    out.flush().await?;
    Ok(Value::Arr(results))
}

/// Rank-biased overlap of `a` and `b` at persistence `p` over the longer list's depth `k`,
/// normalized by the most it can be at that depth (`1 - p^k`), as the plugin computes it.
fn rbo(a: &[String], b: &[String], p: f64) -> f64 {
    let depth = a.len().max(b.len());
    if depth == 0 {
        return 1.0;
    }
    let mut sum = 0.0;
    for d in 1..=depth {
        let sa: std::collections::HashSet<&String> = a.iter().take(d).collect();
        let overlap = b.iter().take(d).filter(|x| sa.contains(x)).count();
        sum += p.powi(d as i32 - 1) * overlap as f64 / d as f64;
    }
    (1.0 - p) * sum / (1.0 - p.powi(depth as i32))
}

/// The plugin's pairwise metrics of two result lists.
pub fn pairwise_metrics(a: &[String], b: &[String]) -> Vec<(String, f64)> {
    let sa: std::collections::HashSet<&String> = a.iter().collect();
    let sb: std::collections::HashSet<&String> = b.iter().collect();
    let union = sa.union(&sb).count();
    let inter = sa.intersection(&sb).count();
    let jaccard = if union == 0 { 1.0 } else { inter as f64 / union as f64 };
    // Each document counted once per list it's in: the shared ones over all of them.
    let all = sa.len() + sb.len();
    let frequency = if all == 0 { 1.0 } else { (2 * inter) as f64 / all as f64 };
    vec![
        ("jaccard".into(), round2(jaccard)),
        ("rbo50".into(), round2(rbo(a, b, 0.5))),
        ("rbo90".into(), round2(rbo(a, b, 0.9))),
        ("frequencyWeighted".into(), round2(frequency)),
    ]
}

async fn pairwise(cluster: &Cluster, run: &Run, out: &mut Output<'_>) -> EsResult<Value> {
    let mut results = Vec::new();
    for q in &run.queries {
        let mut lists = Vec::new();
        for (cid, conf) in &run.confs {
            let ids = search_ids(cluster, run, conf, q).await?;
            // Kept in the experiment's document until the run ends.
            out.hold(ids.iter().map(|d| d.len() + 16).sum::<usize>() + cid.len() + 64)?;
            lists.push((cid.clone(), ids));
        }
        out.hold(q.len() + 160)?;
        let metrics = match lists.as_slice() {
            [(_, a), (_, b)] => pairwise_metrics(a, b),
            _ => Vec::new(),
        };
        let snapshots: Vec<Value> = lists.into_iter().map(|(cid, ids)| obj! { "searchConfigurationId" => cid, "docIds" => Value::Arr(ids.into_iter().map(Value::from).collect()) }).collect();
        results.push(obj! {
            "snapshots" => Value::Arr(snapshots),
            "metrics" => Value::Arr(metrics.into_iter().map(|(m, v)| obj! { "metric" => m, "value" => v }).collect()),
            "query_text" => q.clone(),
        });
    }
    Ok(Value::Arr(results))
}

// ------------------------------------------------------------------------------ stats

/// One of the plugin's counters, in the order its stats answer lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stat {
    ImportJudgments,
    LlmJudgments,
    UbiJudgments,
    HybridOptimizer,
    Pairwise,
    Experiments,
    Pointwise,
}

/// (group, name) of each [`Stat`].
const STATS: [(Stat, &str, &str); 7] = [
    (Stat::ImportJudgments, "judgments", "import_judgment_rating_generations"),
    (Stat::LlmJudgments, "judgments", "llm_judgment_rating_generations"),
    (Stat::UbiJudgments, "judgments", "ubi_judgment_rating_generations"),
    (Stat::HybridOptimizer, "experiments", "experiment_hybrid_optimizer_executions"),
    (Stat::Pairwise, "experiments", "experiment_pairwise_comparison_executions"),
    (Stat::Experiments, "experiments", "experiment_executions"),
    (Stat::Pointwise, "experiments", "experiment_pointwise_evaluation_executions"),
];
/// The info statistic.
const CLUSTER_VERSION: &str = "cluster_version";
/// The window a counter's `trailing_interval_value` counts (its last complete one).
const INTERVAL_MS: i64 = 5 * 60_000;
/// The setting that turns the stats route off.
const STATS_ENABLED: &str = "plugins.search_relevance.stats_enabled";

/// One `timestamped_event_counter`: its value, its last event, and the events of its current and
/// previous windows.
#[derive(Clone, Copy, Debug, Default)]
struct Counter {
    value: u64,
    last_ms: Option<i64>,
    window: i64,
    in_window: u64,
    in_previous: u64,
}

/// The Workbench's counters since the cluster loaded.
#[derive(Debug, Default)]
pub struct Stats {
    counters: parking_lot::Mutex<[Counter; 7]>,
}

impl Stats {
    pub fn count(&self, stat: Stat) {
        let now = crate::time::now_millis();
        let i = STATS.iter().position(|(s, _, _)| *s == stat).unwrap_or(0);
        let mut c = self.counters.lock();
        let c = &mut c[i];
        let window = now.div_euclid(INTERVAL_MS);
        if window != c.window {
            c.in_previous = if window == c.window + 1 { c.in_window } else { 0 };
            c.in_window = 0;
            c.window = window;
        }
        c.value += 1;
        c.in_window += 1;
        c.last_ms = Some(now);
    }

    /// (value, events in the last complete window, minutes since the last event) of each counter.
    fn read(&self, now: i64) -> [(u64, u64, i64); 7] {
        let c = self.counters.lock();
        let window = now.div_euclid(INTERVAL_MS);
        std::array::from_fn(|i| {
            let c = c[i];
            let trailing = if c.window == window { c.in_previous } else if c.window + 1 == window { c.in_window } else { 0 };
            (c.value, trailing, (now - c.last_ms.unwrap_or(0)).max(0) / 60_000)
        })
    }
}

/// `GET …/stats[/{stat}]` and `GET …/{node_id}/stats[/{stat}]`: the counters of this node (the
/// only one), under `all_nodes` and the node's id; `stat` keeps only those named.
fn stats(ctx: &Ctx<'_>) -> EsResult<Reply> {
    if ctx.state().metadata.cluster_setting(STATS_ENABLED) == Some("false") {
        return Ok(Reply::Raw(403, "text/plain; charset=UTF-8".into(), bytes::Bytes::from_static(b"Search Relevance Workbench stats is disabled")));
    }
    let wanted: Option<Vec<String>> = ctx.path_param("stat").map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect());
    if let Some(w) = &wanted {
        let known: std::collections::BTreeSet<String> = STATS.iter().map(|(_, _, n)| n.to_string()).chain([CLUSTER_VERSION.to_string()]).collect();
        let unknown: std::collections::BTreeSet<String> = w.iter().filter(|x| !known.contains(*x)).cloned().collect();
        if !unknown.is_empty() {
            return Err(iae(crate::rest::params::unrecognized(&ctx.path, &unknown, &known, "stat")));
        }
    }
    let keep = |name: &str| wanted.as_ref().is_none_or(|w| w.iter().any(|x| x == name));
    let flag = |k: &str| matches!(ctx.query(k), Some("true") | Some(""));
    let (metadata, flat) = (flag("include_metadata"), flag("flat_stat_paths"));
    let now = crate::time::now_millis();
    let values = ctx.cluster.srw.read(now);
    let mut groups = Map::new();
    for (i, (_, group, name)) in STATS.iter().enumerate() {
        if !keep(name) {
            continue;
        }
        let (value, trailing, minutes) = values[i];
        let v = if metadata {
            obj! { "value" => value, "stat_type" => "timestamped_event_counter", "trailing_interval_value" => trailing, "minutes_since_last_event" => minutes }
        } else {
            Value::from(value)
        };
        if flat {
            groups.insert(format!("{group}.{name}"), v);
        } else if let Some(Value::Obj(g)) = groups.get_mut(*group) {
            g.insert(name.to_string(), v);
        } else {
            let mut g = Map::new();
            g.insert(name.to_string(), v);
            groups.insert(group.to_string(), Value::Obj(g));
        }
    }
    let mut info = Map::new();
    if keep(CLUSTER_VERSION) {
        let version = Value::from(crate::version::OPENSEARCH_VERSION);
        info.insert(CLUSTER_VERSION.into(), if metadata { obj! { "value" => version, "stat_type" => "info_string" } } else { version });
    }
    let mut nodes = Map::new();
    nodes.insert(ctx.cluster.node.id.clone(), Value::Obj(groups.clone()));
    Reply::ok(obj! {
        "_nodes" => obj! { "total" => 1, "successful" => 1, "failed" => 0 },
        "cluster_name" => ctx.cluster.name.clone(),
        "info" => Value::Obj(info),
        "all_nodes" => Value::Obj(groups),
        "nodes" => Value::Obj(nodes),
    })
}

// ------------------------------------------------------------------------------ interrupted runs

/// Marks `ERROR` the experiments still `PROCESSING` when the cluster loads: their runs ended with
/// the node that ran them (behind the answer), and nothing runs them again.
pub fn fail_interrupted(cluster: &Cluster) {
    if cluster.dialect != crate::cluster::Dialect::OpenSearch || !matches!(stored(cluster, EXPERIMENTS), Ok(true)) {
        return;
    }
    let Some(c) = cluster.handle() else { return };
    tokio::spawn(async move {
        let _ = fail_interrupted_now(&c).await;
    });
}

/// [`fail_interrupted`]'s work: how many it marked. A run registered here (one started as the
/// cluster loaded) is running, not interrupted; the runs that were registered when the search
/// ran are read after it, so a run found `PROCESSING` and no longer registered has ended. Each
/// mark is an update of the version the search found, so a run that ended since (its own update)
/// or an experiment deleted since is left as it is.
pub async fn fail_interrupted_now(cluster: &Cluster) -> EsResult<usize> {
    let body = obj! { "size" => LIST_SIZE, "_source" => false, "seq_no_primary_term" => true, "query" => obj! { "term" => obj! { "status" => "PROCESSING" } } };
    let v = internal::call_system(cluster, "POST", &format!("/{}/_search", EXPERIMENTS.index), Some(&body)).await?;
    let running: std::collections::HashSet<String> = cluster.tasks.list().into_iter().filter(|t| t.action == EXPERIMENT_ACTION).map(|t| t.description).collect();
    let mut n = 0;
    for h in v.pointer(&["hits", "hits"]).and_then(Value::as_array).cloned().unwrap_or_default() {
        let (Some(id), Some(seq_no), Some(term)) = (h.get("_id").and_then(Value::as_str), h.get("_seq_no").and_then(Value::as_i64), h.get("_primary_term").and_then(Value::as_i64)) else { continue };
        if running.contains(&run_description(id)) {
            continue;
        }
        if mark_error(cluster, id, seq_no, term).await? {
            n += 1;
        }
    }
    Ok(n)
}

/// Marks experiment `id` `ERROR` if it's still at `seq_no`/`term`: whether it did.
async fn mark_error(cluster: &Cluster, id: &str, seq_no: i64, term: i64) -> EsResult<bool> {
    // A store deleted meanwhile took the experiment with it (an update would make the index).
    if !matches!(stored(cluster, EXPERIMENTS), Ok(true)) {
        return Ok(false);
    }
    let uri = format!("/{}/_update/{}?if_seq_no={seq_no}&if_primary_term={term}&refresh=true", EXPERIMENTS.index, crate::xpack::enc(id));
    match as_store(internal::call_system(cluster, "POST", &uri, Some(&obj! { "doc" => obj! { "status" => "ERROR" } }))).await {
        Ok(_) => Ok(true),
        // Changed since (its run ended), or deleted: an update never makes it again.
        Err(e) if e.status == 409 || e.status == 404 => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// OpenSearch 3.9.0's numbers for these hits and ratings (see the module doc's fixture).
    #[test]
    fn pointwise_metrics_are_the_plugins() {
        let get = |found: &[&str], rated: &[(&str, f64)], k| pointwise_metrics(&ids(found), &Rated::new(rated.iter().map(|(d, r)| (d.to_string(), *r)).collect(), k), k);
        let v = get(&["1", "2", "3", "4", "5", "6"], &[("1", 3.0), ("2", 1.0)], 10);
        assert_eq!(v.iter().map(|(_, x)| *x).collect::<Vec<_>>(), [0.33, 0.17, 1.0, 1.0, 1.0, 7.63, 1.0]);
        let v = get(&["1", "2", "3"], &[("1", 0.0), ("2", 1.0), ("3", 2.0), ("4", 3.0), ("9", 3.0)], 3);
        assert_eq!(v.iter().map(|(_, x)| *x).collect::<Vec<_>>(), [1.0, 0.0, 0.0, 0.0, 0.0, 2.13, 0.16]);
        let v = get(&["3", "1", "2"], &[("3", 0.5), ("1", 1.4)], 3);
        assert_eq!(v.iter().map(|(_, x)| *x).collect::<Vec<_>>(), [0.67, 0.33, 1.0, 0.5, 0.5, 1.45, 0.76]);
        let v = get(&["1", "2", "3"], &[("1", 3.0), ("2", 2.9), ("3", 1.0)], 3);
        assert_eq!(v.iter().map(|(_, x)| *x).collect::<Vec<_>>(), [1.0, 0.33, 1.0, 1.0, 1.0, 11.58, 1.0]);
    }

    /// A run its node stopped (left `PROCESSING`) is marked `ERROR` when the cluster loads; a
    /// finished one isn't touched, nor one started here as the cluster loaded (its own run marks
    /// it), and a deleted experiment stays deleted.
    #[tokio::test]
    async fn an_interrupted_experiment_is_marked_error() {
        let cfg = crate::ClusterConfig { dialect: crate::cluster::Dialect::OpenSearch, unsealed_secrets: true, ..crate::ClusterConfig::new("t") };
        let c = Cluster::open(cfg, std::sync::Arc::new(crate::MemoryStore::new())).await.unwrap();
        for (id, status) in [("a", "PROCESSING"), ("b", "COMPLETED"), ("new", "PROCESSING"), ("gone", "PROCESSING")] {
            write(&c, Some(EXPERIMENTS), EXPERIMENTS.index, id, &obj! { "id" => id, "status" => status, "type" => "POINTWISE_EVALUATION" }).await.unwrap();
        }
        let task = c.tasks.start_detached(crate::cluster::NewTask { action: EXPERIMENT_ACTION.into(), description: run_description("new"), describe: None, parent: None, headers: Vec::new(), cancellable: true, cancelled: None });
        // Found by the search, then deleted before its mark.
        let v = internal::call_system(&c, "GET", &format!("/{}/_doc/gone", EXPERIMENTS.index), None).await.unwrap();
        let (seq_no, term) = (v.get("_seq_no").and_then(Value::as_i64).unwrap(), v.get("_primary_term").and_then(Value::as_i64).unwrap());
        as_store(internal::call_system(&c, "DELETE", &format!("/{}/_doc/gone?refresh=true", EXPERIMENTS.index), None)).await.unwrap();
        assert!(!mark_error(&c, "gone", seq_no, term).await.unwrap());
        assert_eq!(fail_interrupted_now(&c).await.unwrap(), 1);
        c.tasks.end(task);
        for (id, status) in [("a", Some("ERROR")), ("b", Some("COMPLETED")), ("new", Some("PROCESSING")), ("gone", None)] {
            let doc = read(&c, EXPERIMENTS, id).await.unwrap();
            assert_eq!(doc.as_ref().and_then(|d| d.get("status")).and_then(Value::as_str), status, "{id}");
        }
    }

    /// A running experiment is a task until it ends (a task keeps its node from unloading the
    /// cluster: `Loaded::pinned`), taken before its PUT awaits anything, so racing PUTs can't
    /// both take the last slot; deleting it cancels it: it stores nothing and stays deleted. A
    /// query set is held to the limit as stored when a run reads it, judgment lists are bounded
    /// before they're read (a UBI list past the bound is never stored), and the stores change only
    /// through the Workbench (no template or restore marks another index as one).
    #[tokio::test(flavor = "current_thread")]
    async fn an_experiment_is_a_bounded_task_a_delete_cancels() {
        let dir = std::env::temp_dir().join(format!("roll-srw-{}", std::process::id()));
        let mut cfg = crate::ClusterConfig { dialect: crate::cluster::Dialect::OpenSearch, unsealed_secrets: true, ..crate::ClusterConfig::new("t") };
        cfg.node_settings.push(("path.repo".into(), dir.to_string_lossy().into_owned()));
        let c = std::sync::Arc::new(Cluster::open(cfg, std::sync::Arc::new(crate::MemoryStore::new())).await.unwrap());
        c.enable_background_tasks();
        let call = |m: &str, u: &str, b: &str| {
            let (c, req) = (c.clone(), crate::EsRequest::json(m, u, b.to_string()));
            async move {
                let r = crate::handle(&c, req).await;
                (r.status, crate::json::parse(&r.body).ok().flatten().unwrap_or(Value::Null))
            }
        };
        let get = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_else(|| panic!("{v}")).to_string();
        assert_eq!(call("PUT", "/p/_doc/1?refresh=true", r#"{"t":"a"}"#).await.0, 201);
        let qs = get(&call("PUT", "/_plugins/_search_relevance/query_sets", r#"{"name":"q","description":"d","sampling":"manual","querySetQueries":[{"queryText":"a"}]}"#).await.1, "query_set_id");
        let conf = get(&call("PUT", "/_plugins/_search_relevance/search_configurations", r#"{"name":"c","index":"p","query":"{\"query\":{\"match_all\":{}}}"}"#).await.1, "search_configuration_id");
        let body = format!(r#"{{"querySetId":"{qs}","searchConfigurationList":["{conf}","{conf}"],"size":3,"type":"PAIRWISE_COMPARISON"}}"#);
        let put = || call("PUT", "/_plugins/_search_relevance/experiments", &body);
        let status = |id: String| {
            let c = c.clone();
            async move { read(&c, EXPERIMENTS, &id).await.unwrap().and_then(|d| d.get("status").and_then(Value::as_str).map(str::to_string)) }
        };
        let settle = || async {
            while running(&c) > 0 {
                tokio::task::yield_now().await;
            }
        };
        // Spawned behind the answer: on this one thread it hasn't run yet, and its task is there.
        let kept = get(&put().await.1, "experiment_id");
        assert_eq!(running(&c), 1, "registered before it runs");
        assert!(!c.tasks.is_empty());
        settle().await;
        assert_eq!(status(kept).await.as_deref(), Some("COMPLETED"));
        let gone = get(&put().await.1, "experiment_id");
        assert_eq!(call("DELETE", &format!("/_plugins/_search_relevance/experiments/{gone}"), "").await.0, 200);
        settle().await;
        assert_eq!(status(gone).await, None, "a deleted experiment stays deleted");

        // Three slots taken: of two PUTs racing for the last, one gets it.
        let task = || crate::cluster::NewTask { action: EXPERIMENT_ACTION.into(), description: String::new(), describe: None, parent: None, headers: Vec::new(), cancellable: true, cancelled: None };
        let taken: Vec<u64> = (0..3).map(|_| c.tasks.start_detached(task())).collect();
        let (a, b) = tokio::join!(put(), put());
        let mut statuses = [a.0, b.0];
        statuses.sort_unstable();
        assert_eq!(statuses, [200, 429]);
        taken.into_iter().for_each(|t| c.tasks.end(t));
        settle().await;

        // Judgment lists are bounded before any is read (these don't exist).
        let lists = |ids: &[String]| format!(r#"{{"querySetId":"{qs}","searchConfigurationList":["{conf}"],"judgmentList":{},"size":3,"type":"POINTWISE_EVALUATION"}}"#, Value::Arr(ids.iter().map(|i| Value::from(i.as_str())).collect()));
        for (ids, says) in [(vec!["x".to_string(); 2], "twice"), ((0..11).map(|i| i.to_string()).collect(), "at most [10]")] {
            let (s, v) = call("PUT", "/_plugins/_search_relevance/experiments", &lists(&ids)).await;
            assert!(s == 400 && v.to_string().contains(says), "{s} {v}");
        }

        // A set past the limit (lowered since it was stored) is refused when a run would read it.
        assert_eq!(call("PUT", "/_cluster/settings", r#"{"persistent":{"plugins.search_relevance.query_set.maximum":0}}"#).await.0, 200);
        assert_eq!(put().await.0, 403);
        // Nothing else writes the stores.
        assert_eq!(call("PUT", "/search-relevance-queryset/_doc/x?refresh=true", r#"{"querySetQueries":[]}"#).await.0, 403);
        assert_eq!(call("PUT", "/search-relevance-queryset/_settings", r#"{"index.default_pipeline":"p"}"#).await.0, 403);
        assert_eq!(call("PUT", "/search-relevance-queryset/_block/write", "").await.0, 403);
        assert_eq!(call("POST", "/search-relevance-queryset/_clone/copy", "").await.0, 400);
        // Nor does a template or a restore set the marker on another index.
        let marker = r#"{"index.roll.search_relevance.store":"true"}"#;
        assert_eq!(call("PUT", "/_index_template/t", &format!(r#"{{"index_patterns":["x-*"],"template":{{"settings":{marker}}}}}"#)).await.0, 400);
        assert_eq!(call("POST", "/_snapshot/r/s/_restore", &format!(r#"{{"index_settings":{marker}}}"#)).await.0, 400);
        // A store's snapshot restored under another name is a plain index.
        assert_eq!(call("PUT", "/_snapshot/r", r#"{"type":"fs","settings":{"location":"r"}}"#).await.0, 200);
        assert_eq!(call("PUT", "/_snapshot/r/s?wait_for_completion=true", r#"{"indices":"search-relevance-queryset"}"#).await.0, 200);
        let (st, v) = call("POST", "/_snapshot/r/s/_restore?wait_for_completion=true", r#"{"indices":"search-relevance-queryset","rename_pattern":"(.+)","rename_replacement":"copy-$1"}"#).await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(call("PUT", "/copy-search-relevance-queryset/_doc/x", "{}").await.0, 201);
        let _ = std::fs::remove_dir_all(&dir);

        // UBI events that would make a list past the bound are refused, and nothing is stored.
        let long = "q".repeat(200);
        let events: String = (0..60).map(|i| format!("{{\"index\":{{}}}}\n{{\"query_id\":\"{i}\",\"action_name\":\"impression\",\"user_query\":\"{long}{i}\",\"event_attributes\":{{\"object\":{{\"object_id\":\"1\"}},\"position\":{{\"ordinal\":1}}}}}}\n")).collect();
        let mut bulk = crate::EsRequest::new("POST", "/ev/_bulk?refresh=true");
        bulk.headers.push(("Content-Type".into(), "application/x-ndjson".into()));
        bulk.body = bytes::Bytes::from(events);
        let r = crate::handle(&c, bulk).await;
        assert_eq!(r.status, 200);
        let ubi = r#"{"name":"u","type":"UBI_JUDGMENT","clickModel":"coec","ubiEventsIndex":"ev"}"#;
        let (st, v) = call("PUT", "/_plugins/_search_relevance/judgments", ubi).await;
        assert!(st == 400 && v.to_string().contains("startDate"), "{st} {v}");
        let (_, v) = call("GET", "/_plugins/_search_relevance/judgments", "").await;
        assert_eq!(v.pointer(&["hits", "total", "value"]).and_then(Value::as_i64), Some(0), "{v}");
        // So are events of one long query over many documents: COEC copies the query per cell.
        let long = "q".repeat(1000);
        let events: String = (0..40).map(|d| format!("{{\"index\":{{}}}}\n{{\"query_id\":\"1\",\"action_name\":\"impression\",\"user_query\":\"{long}\",\"event_attributes\":{{\"object\":{{\"object_id\":\"{d}\"}},\"position\":{{\"ordinal\":1}}}}}}\n")).collect();
        let mut bulk = crate::EsRequest::new("POST", "/ev2/_bulk?refresh=true");
        bulk.headers.push(("Content-Type".into(), "application/x-ndjson".into()));
        bulk.body = bytes::Bytes::from(events);
        assert_eq!(crate::handle(&c, bulk).await.status, 200);
        let (st, v) = call("PUT", "/_plugins/_search_relevance/judgments", &ubi.replace("\"ev\"", "\"ev2\"")).await;
        assert!(st == 400 && v.to_string().contains("startDate"), "{st} {v}");
        let (_, v) = call("GET", "/_plugins/_search_relevance/judgments", "").await;
        assert_eq!(v.pointer(&["hits", "total", "value"]).and_then(Value::as_i64), Some(0), "{v}");
    }

    #[test]
    fn pairwise_metrics_are_the_plugins() {
        let a = ids(&["1", "2", "3"]);
        assert!(pairwise_metrics(&a, &a).iter().all(|(_, v)| *v == 1.0));
        let v = pairwise_metrics(&ids(&["1", "2", "3", "4"]), &ids(&["6", "5", "4", "3"]));
        assert_eq!(v.iter().map(|(_, x)| *x).collect::<Vec<_>>(), [0.33, 0.03, 0.11, 0.5]);
    }
}
