//! Index APIs: create, delete, exists, get, mappings, settings, open/close, blocks, stats,
//! resolve.

use super::{index_expressions, resolve_indices, warn_system_access};
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::mapping::{self, Mapping, MappingCtx, MapperRef, MergeReason};
use crate::meta::index_mode::IndexMode;
use crate::units::TimeValue;
use crate::meta::blocks::{self, Level};
use crate::meta::index_settings::{self, Scope};
use crate::meta::names::{self, random_uuid};
use crate::meta::resolve::{self, IndicesOptions};
use crate::meta::settings::{SettingValue, Settings};
use crate::meta::{AliasMeta, ClusterState, IndexMeta, IndexState, templates};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::xcontent::filter::glob_match;
use crate::xpack::security::AliasAuth;
use std::collections::BTreeMap;
use std::sync::Arc;

/// `MetadataCreateIndexService.calculateNumRoutingShards`.
pub fn routing_num_shards(shards: u32) -> u32 {
    let log2_shards = 32 - (shards.saturating_sub(1)).leading_zeros();
    let splits = (10i32 - log2_shards as i32).max(1);
    shards << splits
}

/// The parsed body of a create-index request.
#[derive(Clone, Default)]
pub struct CreateRequest {
    pub settings: Settings,
    pub mappings: Option<Map>,
    pub aliases: Vec<(String, AliasMeta)>,
    /// Settings the system provides (`settingsSystemProvided`: the downsample target's):
    /// private ones allowed, applied over the request's.
    pub system: Settings,
    /// A system index a plugin makes for itself: no index template applies (their settings,
    /// pipelines and aliases are anyone's who may put a template).
    pub no_templates: bool,
    /// The record of the index this one's mapping is copied from
    /// ([`IndexMeta::typed_by_restricted`]: a downsample's source): kept for the paths the
    /// new mapping has. Never read from a request's body.
    pub typed_by_restricted: std::collections::BTreeSet<String>,
}

pub fn parse_create_body(body: Option<Map>) -> EsResult<CreateRequest> {
    let mut r = CreateRequest::default();
    let Some(body) = body else { return Ok(r) };
    for (k, v) in &body {
        match k.as_str() {
            "settings" => {
                if !matches!(v, Value::Obj(_)) {
                    return Err(EsError::parse("key [settings] must be an object"));
                }
                r.settings = Settings::from_json(v)?;
            }
            "mappings" => match v {
                Value::Obj(m) => r.mappings = Some(m.clone()),
                _ => return Err(EsError::parse("key [mappings] must be an object")),
            },
            "aliases" => {
                if !matches!(v, Value::Obj(_)) {
                    return Err(EsError::parse("key [aliases] must be an object"));
                }
                r.aliases = crate::meta::aliases::parse_aliases(v)?;
            }
            other => return Err(EsError::parse(format!("unknown key [{other}] for create index"))),
        }
    }
    // A body that is only settings (`{"number_of_shards": 1}`) is accepted by Elasticsearch's
    // parser only under `settings`; anything else was rejected above.
    r.settings.normalize_prefix("index.");
    Ok(r)
}

/// What a backing index of a data stream is created from.
pub struct BackingOf<'a> {
    pub data_stream: &'a str,
    pub template: &'a templates::ComposableTemplate,
    /// Data-stream-level settings and mappings overrides.
    pub settings: &'a Settings,
    pub mappings: Option<&'a Map>,
    /// A past backing index of a time series data stream: its `[start, end)` bounds in epoch
    /// millis (`MetadataCreateDataStreamService.createPastBackingIndex`).
    pub past: Option<(i64, i64)>,
}

/// The `@timestamp` mapping data stream backing indices start from (lowest precedence), with
/// `_routing.required` following the template's `allow_custom_routing`.
pub fn default_timestamp_mapping(custom_routing: bool) -> Map {
    // Elasticsearch's snippet also spells out `_routing.required: false`, the default, which is
    // left out here; `ignore_malformed: false` matters where the index default is `true` (logs).
    let mut m = Map::new();
    if custom_routing {
        m.insert("_routing".into(), obj! { "required" => true });
    }
    m.insert("properties".into(), obj! { "@timestamp" => obj! { "type" => "date", "ignore_malformed" => false } });
    m
}

/// The `_data_stream_timestamp` snippet every backing index ends with (highest precedence).
pub fn data_stream_mapping_snippet() -> Map {
    match obj! { "_data_stream_timestamp" => obj! { "enabled" => true } } {
        Value::Obj(m) => m,
        _ => unreachable!(),
    }
}

/// The mapping of failure store indices (`DataStreamFailureStoreDefinition`): the failed
/// document's identity and the error, nothing dynamic.
fn failure_store_mapping() -> Map {
    let kw = || obj! { "type" => "keyword" };
    let m = obj! {
        "dynamic" => "false",
        "_data_stream_timestamp" => obj! { "enabled" => true },
        "properties" => obj! {
            "@timestamp" => obj! { "type" => "date" },
            "document" => obj! { "properties" => obj! { "id" => kw(), "index" => kw(), "routing" => kw() } },
            "error" => obj! { "properties" => obj! {
                "message" => obj! { "type" => "match_only_text" },
                "pipeline" => kw(),
                "pipeline_trace" => kw(),
                "processor_tag" => kw(),
                "processor_type" => kw(),
                "stack_trace" => obj! { "type" => "text" },
                "type" => kw(),
            } },
        },
    };
    match m {
        Value::Obj(m) => m,
        _ => unreachable!(),
    }
}

/// Creates a failure store index of a data stream: the template's settings (not its mappings),
/// hidden, with the failure store mapping.
pub fn create_failure_index(st: &mut ClusterState, name: &str, template: &templates::ComposableTemplate, ds_settings: &Settings, now_ms: i64) -> EsResult<()> {
    let composed = templates::compose(&st.metadata, template)?;
    let mut req = CreateRequest { settings: composed.settings, ..CreateRequest::default() };
    req.settings.merge(ds_settings);
    // Settings that only make sense for the data stream's own backing indices.
    for k in ["index.mode", "index.routing_path", "index.sort.field", "index.sort.order", "index.sort.mode", "index.sort.missing", "index.lifecycle.name", "index.default_pipeline", "index.final_pipeline"] {
        req.settings.remove(k);
    }
    req.settings.set("index.hidden", "true");
    req.settings.set("index.failure_store.version", "1");
    if !req.settings.contains("index.routing.allocation.include._tier_preference") {
        req.settings.set("index.routing.allocation.include._tier_preference", "data_hot");
    }
    req.mappings = Some(failure_store_mapping());
    create_index_core(st, name, name, req, now_ms, None).map(|_| ())
}

/// The settings Elasticsearch's index settings providers add to a data stream's new backing
/// index: logsdb for `logs-*-*` streams, TSDB time bounds and dimensions, logsdb host sorting.
pub fn data_stream_index_settings(md: &crate::meta::Metadata, data_stream: &str, settings: &mut Settings, mappings: &[Map], now_ms: i64) -> EsResult<()> {
    // `logs-*-*` data streams default to logsdb (`cluster.logsdb.enabled`).
    if !settings.contains("index.mode") && logs_pattern(data_stream) && cluster_bool(md, "cluster.logsdb.enabled", true) {
        settings.set("index.mode", "logsdb");
    }
    let mode = IndexMode::of(settings);
    if mode == IndexMode::TimeSeries {
        tsdb_backing_settings(md, data_stream, settings, mappings, now_ms)?;
    } else if mode.is_logs() {
        logsdb_backing_settings(settings, mappings)?;
    }
    Ok(())
}

/// Whether a data stream name matches `logs-*-*`.
fn logs_pattern(name: &str) -> bool {
    crate::xcontent::filter::glob_match("logs-*-*", name)
}

/// A boolean cluster setting (transient over persistent over the default).
fn cluster_bool(md: &crate::meta::Metadata, key: &str, default: bool) -> bool {
    md.transient.get(key).or_else(|| md.persistent.get(key)).map(|v| v == "true").unwrap_or(default)
}

/// `LogsdbIndexModeSettingsProvider` for data stream backing indices in a logs mode: sort on
/// `host.name` when it is (or can be added as) a keyword or numeric field with doc values, and
/// on `message.template_id` when asked to and `message` is a `pattern_text`.
fn logsdb_backing_settings(settings: &mut Settings, mappings: &[Map]) -> EsResult<()> {
    if settings.contains("index.sort.field") {
        return Ok(());
    }
    let flag = |s: &Settings, k: &str| s.get(k) == Some("true");
    let ctx = MappingCtx::from_settings(settings);
    let mut merged = Mapping::empty();
    for src in mappings {
        // Invalid mappings fail later, at the real merge.
        let Ok(m) = Mapping::parse(&mapping::unwrap_type(src), &ctx) else { return Ok(()) };
        let Ok(next) = merged.merge(&m, &ctx, mapping::MergeReason::IndexTemplate) else { return Ok(()) };
        merged = next;
    }
    let host_name = merged.lookup("host.name");
    let add_host = flag(settings, "index.logsdb.add_host_name_field")
        // Strict columnar modes keep fields flat: a `host` field doesn't stop `host.name`.
        || (host_name.is_none() && (merged.lookup("host").is_none() || !merged.root.subobjects_enabled() || IndexMode::of(settings).is_strict_columnar()));
    let sortable = match host_name {
        Some(MapperRef::Field(f)) => {
            let numeric = matches!(f.ty, "long" | "integer" | "short" | "byte" | "double" | "float" | "half_float" | "scaled_float" | "unsigned_long");
            (f.ty == "keyword" || numeric) && f.bool_param("doc_values", &ctx)
        }
        _ => false,
    };
    let sort_on_host = flag(settings, "index.logsdb.sort_on_host_name") || add_host || sortable;
    if sort_on_host {
        if add_host {
            settings.set("index.logsdb.add_host_name_field", "true");
        }
        settings.set("index.logsdb.sort_on_host_name", "true");
    }
    // `index.logsdb.default_sort_on_message_template`: sort on the template ids of a
    // `pattern_text` `message`.
    if flag(settings, "index.logsdb.default_sort_on_message_template")
        && matches!(merged.lookup("message"), Some(MapperRef::Field(f)) if f.templated())
    {
        settings.set("index.logsdb.sort_on_message_template", "true");
    }
    Ok(())
}

/// `DataStreamIndexSettingsProvider`: what a time series data stream's backing index gets on
/// top of its template — its time bounds (from now, or continuing the previous write index), no
/// sequence numbers, synthetic ids, and the dimensions to route on (`index.dimensions`, or
/// `index.routing_path` when dynamic templates make dimensions).
fn tsdb_backing_settings(md: &crate::meta::Metadata, data_stream: &str, settings: &mut Settings, mappings: &[Map], now_ms: i64) -> EsResult<()> {
    let time = |key: &str, default: TimeValue, max: Option<TimeValue>| -> EsResult<TimeValue> {
        let t = match settings.get(key) {
            Some(v) => TimeValue::parse(v, key)?,
            None => default,
        };
        Ok(match max {
            Some(m) if t.as_millis() > m.as_millis() => m,
            _ => t,
        })
    };
    let look_ahead = time("index.look_ahead_time", TimeValue::minutes(9), Some(TimeValue::hours(2)))?;
    let look_back = time("index.look_back_time", TimeValue::hours(2), None)?;
    let truncate = |ms: i64| ms.div_euclid(1000) * 1000;
    let fmt = crate::time::DateFormatter::new("strict_date_optional_time").map_err(EsError::illegal_argument)?;
    let ds = md.data_streams.get(data_stream);
    let migrating = ds.is_some_and(|d| d.index_mode.as_deref().is_none_or(|m| m.eq_ignore_ascii_case("standard")));
    let (start, end) = match ds.and_then(|d| d.write_index()).and_then(|w| md.indices.get(w)) {
        Some(write) if !migrating => {
            let Some(prev_end) = write.settings.get("index.time_series.end_time") else {
                return Err(EsError::illegal_state(format!(
                    "backing index [{}] in tsdb mode doesn't have the [index.time_series.end_time] index setting",
                    write.name
                )));
            };
            let start = fmt.parse_millis(prev_end).map_err(EsError::illegal_argument)?;
            let end = if start > now_ms { truncate(start + look_ahead.as_millis()) } else { truncate(now_ms + look_ahead.as_millis()) };
            (start, end)
        }
        // The first backing index keeps bounds its template sets explicitly.
        _ if settings.contains("index.time_series.start_time") && settings.contains("index.time_series.end_time") => (i64::MIN, i64::MIN),
        _ => (truncate(now_ms - look_back.as_millis()), truncate(now_ms + look_ahead.as_millis())),
    };
    if start != i64::MIN {
        // Bounds the template sets itself win over the computed ones (provider settings are
        // applied below the template's) on the first backing index.
        let first = ds.and_then(|d| d.write_index()).is_none() || migrating;
        if !(first && settings.contains("index.time_series.start_time")) {
            settings.set("index.time_series.start_time", fmt.format_millis(start));
        }
        if !(first && settings.contains("index.time_series.end_time")) {
            settings.set("index.time_series.end_time", fmt.format_millis(end));
        }
    }
    if !settings.contains("index.disable_sequence_numbers") {
        settings.set("index.disable_sequence_numbers", "true");
    }
    if !settings.contains("index.mapping.synthetic_id") {
        settings.set("index.mapping.synthetic_id", "true");
    }
    if !settings.contains("index.routing_path") && !mappings.is_empty() {
        let ctx = MappingCtx::from_settings(settings);
        let mut merged = Mapping::empty();
        for src in mappings {
            let m = Mapping::parse(&mapping::unwrap_type(src), &ctx).map_err(|e| ctx.wrap_parse_error(e))?;
            merged = merged.merge(&m, &ctx, mapping::MergeReason::IndexTemplate)?;
        }
        let (dimensions, all) = merged.dimension_fields(&ctx);
        if !dimensions.is_empty() {
            let key = if all && settings.get("index.dimensions_tsid_strategy_enabled") != Some("false") { "index.dimensions" } else { "index.routing_path" };
            settings.insert(key, SettingValue::List(dimensions));
        }
    }
    Ok(())
}

/// Creates an index in `st` (templates applied). Returns warnings.
pub fn create_index(st: &mut ClusterState, provided_name: &str, name: &str, req: CreateRequest, now_ms: i64) -> EsResult<Vec<String>> {
    create_index_core(st, provided_name, name, req, now_ms, None)
}

/// Creates a data stream's backing index from its template (the request carries only
/// `index.hidden`).
pub fn create_backing_index(st: &mut ClusterState, name: &str, backing: BackingOf<'_>, now_ms: i64) -> EsResult<Vec<String>> {
    let mut req = CreateRequest::default();
    req.settings.set("index.hidden", "true");
    create_index_core(st, name, name, req, now_ms, Some(backing))
}

fn create_index_core(st: &mut ClusterState, provided_name: &str, name: &str, mut req: CreateRequest, now_ms: i64, backing: Option<BackingOf<'_>>) -> EsResult<Vec<String>> {
    let typed = std::mem::take(&mut req.typed_by_restricted);
    // OpenSearch's ISM templates pick new indices up from the cluster state change
    // (`opensearch::ism::reconcile`, run by `Cluster::update`).
    let warnings = create_index_unhooked(st, provided_name, name, req, now_ms, backing)?;
    // The record that comes with a copied mapping, for the paths the new mapping has.
    if !typed.is_empty()
        && let Some(idx) = st.metadata.indices.get_mut(name)
    {
        let kept: std::collections::BTreeSet<String> = typed.into_iter().filter(|p| idx.mapping.lookup(p).is_some() || idx.mapping.runtime.contains_key(p)).collect();
        Arc::make_mut(idx).typed_by_restricted = kept;
    }
    Ok(warnings)
}

fn create_index_unhooked(st: &mut ClusterState, provided_name: &str, name: &str, req: CreateRequest, now_ms: i64, backing: Option<BackingOf<'_>>) -> EsResult<Vec<String>> {
    names::validate_index_name(name)?;
    // The dot-prefix check is a filter on the create index action; data stream backing
    // indices are created by other actions and never warned about.
    let mut warnings = if backing.is_none() { names::index_name_warnings(name) } else { Vec::new() };
    // The request's settings are checked against the registry before the index's existence.
    index_settings::validate_keys_and_values(st.dialect, &req.settings)?;
    if let Some(existing) = st.metadata.indices.get(name) {
        return Err(EsError::index_already_exists(name, &existing.uuid));
    }
    if st.has_alias(name) || st.metadata.data_stream_aliases.contains_key(name) {
        return Err(EsError::invalid_index_name(name, "already exists as alias"));
    }
    if crate::xpack::esql::is_view(st, name) {
        return Err(EsError::invalid_index_name(name, "already exists as an ESQL view"));
    }
    index_settings::reject_private(st.dialect, &req.settings)?;
    index_settings::reject_translog_retention_in(st.dialect, &req.settings)?;
    if req.settings.get("index.soft_deletes.enabled") == Some("false") {
        return Err(EsError::illegal_argument(
            "Creating indices with soft-deletes disabled is no longer supported. Please do not specify a value for setting [index.soft_deletes.enabled].",
        ));
    }
    let mut req = req;
    // System indices are hidden. OpenSearch Dashboards' (`.kibana`, its tenants' `.kibana_…`)
    // aren't on OpenSearch: Dashboards finds them by alias when it migrates them.
    let dashboards = st.dialect == crate::cluster::Dialect::OpenSearch && (name == ".kibana" || name.starts_with(".kibana_"));
    if names::is_system_index(name) && !dashboards && !req.settings.contains("index.hidden") {
        req.settings.set("index.hidden", "true");
    }
    // Dashboards' own indices (its index, a tenant's, and their versions) take no index template:
    // a template's aliases, settings or pipelines are anyone's who may put a template.
    if dashboards && crate::xpack::security::opensearch::tenants::dashboards_family(name) {
        req.no_templates = true;
    }
    let hidden = req.settings.get("index.hidden") == Some("true");
    if backing.is_none()
        && !req.no_templates
        && let Some((tname, t)) = templates::find_composable(&st.metadata, name, hidden)
        && t.data_stream.is_some()
    {
        return Err(EsError::illegal_argument(format!(
            "cannot create index with name [{name}], because it matches with template [{tname}] that creates data streams only, use create data stream api instead"
        )));
    }
    let mut composed = match &backing {
        Some(b) => templates::compose(&st.metadata, b.template)?,
        None if req.no_templates => templates::Composed::default(),
        None => templates::for_new_index(&st.metadata, name, hidden)?,
    };
    if let Some(b) = &backing {
        // Data stream aliases are the data stream's, not its backing indices'.
        composed.aliases.clear();
        composed.settings.merge(b.settings);
        let custom_routing = b.template.data_stream.as_ref().and_then(|d| d.get("allow_custom_routing")).and_then(Value::as_bool).unwrap_or(false);
        composed.mappings.insert(0, default_timestamp_mapping(custom_routing));
        if let Some(m) = b.mappings {
            composed.mappings.push(m.clone());
        }
        composed.mappings.push(data_stream_mapping_snippet());
    }
    if backing.is_none() && templates::find_composable(&st.metadata, name, hidden).is_none() {
        let legacy = templates::find_legacy(&st.metadata, name, hidden);
        if legacy.len() > 1 {
            let mut names: Vec<&str> = legacy.iter().map(|(n, _)| n.as_str()).collect();
            names.sort_unstable();
            warnings.push(format!(
                "index [{name}] matches multiple legacy templates [{}], composable templates will only match a single template",
                names.join(", ")
            ));
        }
    }

    // Settings: templates, then the request.
    let mut settings = composed.settings.clone();
    // Explicit `null`s in the request stay in the index's settings (Elasticsearch prints them).
    settings.overlay_keeping_nulls(&req.settings);
    settings.merge(&req.system);
    if !settings.contains("index.number_of_shards") {
        settings.set("index.number_of_shards", "1");
    }
    if !settings.contains("index.number_of_replicas") {
        settings.set("index.number_of_replicas", "1");
    }
    let shards: u32 = settings.get("index.number_of_shards").and_then(|s| s.parse().ok()).unwrap_or(1);
    if settings.get("index.mode").is_some_and(|m| m.eq_ignore_ascii_case("lookup")) && shards != 1 {
        return Err(EsError::illegal_argument(format!(
            "index with [lookup] mode must have [index.number_of_shards] set to 1 or unset; provided {shards}"
        )));
    }
    let routing_shards = match settings.get("index.number_of_routing_shards").and_then(|s| s.parse::<u32>().ok()) {
        Some(r) => {
            if r < shards || r % shards != 0 {
                return Err(EsError::illegal_argument(format!("the number of source shards [{shards}] must be a factor of [{r}]")));
            }
            r
        }
        None => routing_num_shards(shards),
    };
    let partition = settings.get("index.routing_partition_size").and_then(|s| s.parse::<u32>().ok()).unwrap_or(1);
    if partition >= routing_shards {
        return Err(EsError::illegal_argument(format!(
            "routing partition size [{partition}] should be a positive number less than the number of routing shards [{routing_shards}] for [{name}]"
        )));
    }
    let opensearch = st.dialect == crate::cluster::Dialect::OpenSearch;
    // Elasticsearch keeps the routing shard count in the index metadata, not in its settings
    // (OpenSearch keeps it in both).
    if !opensearch {
        settings.remove("index.number_of_routing_shards");
    }
    let uuid = random_uuid();
    if opensearch {
        // OpenSearch has no data tiers; its indices replicate documents by default.
        if !settings.contains("index.replication.type") {
            settings.set("index.replication.type", "DOCUMENT");
        }
    } else if !settings.contains("index.routing.allocation.include._tier_preference") {
        let tier = if backing.is_some() { "data_hot" } else { "data_content" };
        settings.set("index.routing.allocation.include._tier_preference", tier);
    }
    if let Some(d) = &st.semantic_default
        && !settings.contains("index.semantic_text.default_inference_id")
    {
        settings.set("index.semantic_text.default_inference_id", d.clone());
    }
    settings.set("index.provided_name", provided_name);
    settings.set("index.creation_date", now_ms.to_string());
    settings.set("index.uuid", uuid.clone());
    settings.set("index.version.created", if opensearch { crate::version::OPENSEARCH_INDEX_VERSION_ID } else { crate::version::INDEX_VERSION_ID });
    crate::meta::auto_expand::apply(&mut settings);
    if opensearch {
        crate::opensearch::check_adaptive_shard_selection(name, &settings)?;
    }
    // `cluster.max_shards_per_node`: refused before anything is made.
    crate::meta::shard_limit::check_adding(st, crate::meta::shard_limit::shards_of(&settings))?;
    if let Some(b) = &backing {
        data_stream_index_settings(&st.metadata, b.data_stream, &mut settings, &composed.mappings, now_ms)?;
        if let Some((start, end)) = b.past {
            let fmt = crate::time::DateFormatter::new("strict_date_optional_time").map_err(EsError::illegal_argument)?;
            settings.set("index.time_series.start_time", fmt.format_millis(start));
            settings.set("index.time_series.end_time", fmt.format_millis(end));
            settings.set("index.lifecycle.origination_date", end.to_string());
            settings.set("index.lifecycle.indexing_complete", "true");
        }
    }
    let mode = IndexMode::of(&settings);
    // `cluster.columnar.enabled: false` stops new strict columnar indices (existing ones stay).
    if mode.is_strict_columnar() && !cluster_bool(&st.metadata, "cluster.columnar.enabled", true) {
        return Err(EsError::illegal_argument(format!(
            "index mode [{}] is disabled: [cluster.columnar.enabled] is set to [false]",
            mode.name()
        )));
    }
    mode.validate_settings(&settings)?;
    mode.provided_settings(&mut settings);
    crate::meta::index_sort::validate_settings(&settings)?;

    // Analysis is built (and so validated) before the mappings that reference it.
    crate::analysis::validate_settings(&settings, Some(name))?;
    warnings.extend(crate::analysis::deprecation_warnings(&settings));

    // Mappings: the index mode's, templates in order, then the request (later definitions
    // win), then validation.
    let ctx = MappingCtx::from_settings_in(st.dialect, &settings);
    let mut sources = composed.mappings.clone();
    if let Some(default) = mode.default_mapping(&settings) {
        sources.insert(0, default);
    }
    if let Some(m) = &req.mappings
        && mapping::unwrap_type(m).get("_source").and_then(|s| s.get("mode")).is_some()
        && st.dialect == crate::cluster::Dialect::Elasticsearch
    {
        warnings.push(
            "Configuring source mode in mappings is deprecated and will be removed in future versions. Use [index.mapping.source.mode] index setting instead."
                .to_string(),
        );
    }
    if let Some(m) = &req.mappings {
        if sources.is_empty() && backing.is_none() {
            let mapping = mapping::for_create(m, &ctx)?;
            ctx.warnings.borrow_mut().iter().for_each(|w| warnings.push(w.clone()));
            return finish_create(st, name, uuid, settings, mapping, composed.aliases, req.aliases, routing_shards, warnings, false);
        }
        sources.push(m.clone());
    }
    let mapping = if sources.is_empty() {
        Mapping::empty()
    } else {
        let mut acc = Mapping::empty();
        for src in &sources {
            let m = Mapping::parse(&mapping::unwrap_type(src), &ctx).map_err(|e| ctx.wrap_parse_error(e))?;
            acc = acc.merge(&m, &ctx, MergeReason::IndexTemplate)?;
        }
        acc.validate(&ctx)?;
        // Logs modes ignore malformed values by default, but never on `@timestamp`
        // (`DataStreamTimestampFieldMapper`): the field says so explicitly.
        if mode.is_logs()
            && let Some(crate::mapping::Mapper::Field(ts)) = acc.root.children.get_mut("@timestamp")
            && matches!(ts.ty, "date" | "date_nanos")
            && ts.raw("ignore_malformed").is_none()
        {
            ts.set("ignore_malformed", Value::Bool(false));
        }
        acc
    };
    warnings.extend(ctx.warnings.borrow().iter().cloned());
    finish_create(st, name, uuid, settings, mapping, composed.aliases, req.aliases, routing_shards, warnings, backing.is_some())
}

#[allow(clippy::too_many_arguments)]
fn finish_create(
    st: &mut ClusterState,
    name: &str,
    uuid: String,
    settings: Settings,
    mapping: Mapping,
    template_aliases: BTreeMap<String, AliasMeta>,
    request_aliases: Vec<(String, AliasMeta)>,
    routing_shards: u32,
    warnings: Vec<String>,
    data_stream: bool,
) -> EsResult<Vec<String>> {
    let mode = IndexMode::of(&settings);
    mode.validate_source(&mapping, &settings)?;
    mode.validate_mapping(&mapping, &settings, data_stream)?;
    // A partitioned index must require routing (`MapperService` checks it once a mapping exists).
    if settings.get("index.routing_partition_size").and_then(|s| s.parse::<u32>().ok()).unwrap_or(1) > 1
        && !mapping.is_empty()
        && mapping.routing_required != Some(true)
    {
        return Err(EsError::illegal_argument(format!("mapping type [_doc] must have routing required for partitioned index [{name}]")));
    }
    crate::meta::index_sort::validate_mapping_in(st.dialect, &settings, &mapping, name)?;
    crate::meta::index_sort::validate_fields(&settings, &mapping, name)?;
    // Template aliases may name the index they land on (`{index}`, MetadataCreateIndexService).
    let mut aliases: BTreeMap<String, AliasMeta> = template_aliases.into_iter().map(|(k, v)| (k.replace("{index}", name), v)).collect();
    for (k, v) in request_aliases {
        // Alias names may use date math (`<logs-{now/d}>`).
        let k = resolve::resolve_date_math(&k, crate::time::now_millis())?;
        names::validate_alias_name(&k)?;
        aliases.insert(k, v);
    }
    for alias in aliases.keys() {
        if alias == name {
            return Err(EsError::illegal_argument(format!("alias name [{alias}] self-conflicts with index name")));
        }
        if st.metadata.indices.contains_key(alias) || crate::xpack::esql::is_view(st, alias) {
            return Err(EsError::invalid_alias_name(alias, "an index, data stream, ESQL view, or ESQL dataset exists with the same name as the alias"));
        }
    }
    let shards = settings.get("index.number_of_shards").and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
    let idx = IndexMeta {
        name: name.to_string(),
        uuid,
        state: IndexState::Open,
        settings,
        mapping: Arc::new(mapping),
        aliases,
        version: 1,
        mapping_version: 1,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: routing_shards,
        primary_terms: vec![1; shards],
        system: names::is_system_index(name),
        recovery_source: None,
        rollover_info: Default::default(),
        typed_by_restricted: Default::default(),
        dialect: st.dialect,
    };
    st.metadata.indices.insert(name.to_string(), Arc::new(idx));
    st.check_write_indices()?;
    st.check_hidden_aliases()?;
    st.check_unique_names()?;
    Ok(warnings)
}

/// The aliases a request creates an index with (a create, a resize, a rollover), their date math
/// resolved once so the names authorized are the names made, and what authorizes them on the new
/// index ([`AliasAuth::check`], inside the update that makes it).
pub fn authorized_aliases(ctx: &Ctx, aliases: &mut [(String, AliasMeta)]) -> EsResult<(AliasAuth, Vec<String>)> {
    for (name, _) in aliases.iter_mut() {
        *name = resolve::resolve_date_math(name, ctx.now_ms)?;
    }
    Ok((AliasAuth::of(ctx), aliases.iter().map(|(n, _)| n.clone()).collect()))
}

pub async fn create(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let provided = ctx.path_param("index").unwrap_or_default().to_string();
    let name = resolve::resolve_date_math(&provided, ctx.now_ms)?;
    let body = ctx.body_map()?;
    let mut req = parse_create_body(body)?;
    let hidden = req.settings.get("index.hidden") == Some("true");
    let now = ctx.now_ms;
    let n2 = name.clone();
    let scripts = ctx.cluster.scripts.clone();
    let (auth, aliases) = authorized_aliases(ctx, &mut req.aliases)?;
    let warnings = ctx
        .cluster
        .update(move |st| {
            auth.check_new(st, &n2, &aliases)?;
            let w = create_index(st, &provided, &n2, req, now)?;
            if let Some(idx) = st.metadata.indices.get(&n2).cloned() {
                crate::search::runtime::check_mapping_scripts(&scripts, st, &idx.mapping)?;
            }
            Ok(w)
        })
        .await?;
    ctx.warn_all(warnings);
    if name.starts_with('.') && !hidden && !names::dot_name_allowed(&name) {
        ctx.warn_dialect(
            None,
            Some(format!(
                "index name [{name}] starts with a dot '.', in the next major version, index names starting with a dot are reserved for hidden indices and system indices"
            )),
        );
    }
    let st = ctx.state();
    let started = st.metadata.indices.get(&name).is_none_or(|idx| !ctx.cluster.shards_failed(&st, idx));
    Reply::ok(obj! { "acknowledged" => true, "shards_acknowledged" => started, "index" => name })
}

pub async fn delete(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let exprs = index_expressions(ctx);
    if ctx.cluster.destructive_requires_name() {
        resolve::require_names(&exprs)?;
    }
    let opts = ctx.indices_options(IndicesOptions::STRICT_EXPAND)?;
    let now = ctx.now_ms;
    ctx.cluster
        .update(move |st| {
            // Aliases can't be used to delete indices (with `ignore_unavailable` they are skipped).
            let mut kept = Vec::with_capacity(exprs.len());
            for e in &exprs {
                if !st.metadata.indices.contains_key(e) && st.has_alias(e) && !resolve::is_wildcard(e) {
                    if opts.ignore_unavailable {
                        continue;
                    }
                    return Err(EsError::illegal_argument(format!(
                        "The provided expression [{e}] matches an alias, specify the corresponding concrete indices instead."
                    )));
                }
                kept.push(e.clone());
            }
            let opts = IndicesOptions { allow_aliases: false, include_data_streams: false, ..opts };
            let names = if kept.is_empty() && !exprs.is_empty() { Vec::new() } else { resolve::resolve(st, &kept, &opts, now)? };
            delete_indices(st, &names)
        })
        .await?;
    let st = ctx.state();
    let live: std::collections::HashSet<&str> = st.metadata.indices.values().map(|i| i.uuid.as_str()).collect();
    ctx.cluster.ops.retain(|u| live.contains(u));
    Reply::acknowledged()
}

/// Deletes indices from `st`, detaching backing indices from their data streams (whose write
/// indices can't be deleted).
pub fn delete_indices(st: &mut ClusterState, names: &[String]) -> EsResult<()> {
    for n in names {
        if let Some(ds) = st.metadata.data_stream_of(n) {
            let failure = ds.failure_write_index() == Some(n.as_str());
            if failure || ds.write_index() == Some(n.as_str()) {
                return Err(EsError::illegal_argument(format!(
                    "index [{n}] is the {}write index for data stream [{}] and cannot be deleted",
                    if failure { "failure store " } else { "" },
                    ds.name
                )));
            }
        }
    }
    for n in names {
        if let Some(ds) = st.metadata.data_stream_of(n).cloned() {
            let mut d = (*ds).clone();
            d.indices.retain(|i| i != n);
            d.failure_indices.retain(|i| i != n);
            d.generation += 1;
            st.metadata.data_streams.insert(d.name.clone(), Arc::new(d));
        }
        st.metadata.indices.remove(n);
        // Synonym sets are documents of their system index on Elasticsearch.
        if n == super::synonyms::SYSTEM_INDEX && !st.metadata.synonyms.is_empty() {
            st.metadata.synonyms = Default::default();
            st.metadata.synonyms_version += 1;
        }
        // So are the x-pack objects (users, ML jobs, connectors, ...).
        crate::xpack::store::on_index_deleted(st, n);
    }
    Ok(())
}

pub fn exists(ctx: &Ctx) -> EsResult<Reply> {
    let names = resolve_indices(ctx, IndicesOptions::STRICT_EXPAND_OPEN)?;
    Ok(Reply::Empty(if names.is_empty() { 404 } else { 200 }))
}

fn get_indices<'a>(st: &'a ClusterState, names: &[String]) -> Vec<&'a IndexMeta> {
    names.iter().filter_map(|n| st.metadata.indices.get(n).map(|i| i.as_ref())).collect()
}

/// Settings of an index as `GET` prints them (`index.verified_before_close` etc. included).
/// The index's settings as `GET` prints them; `?human` adds the readable creation date and
/// version.
pub fn settings_json(idx: &IndexMeta, flat: bool, human: bool) -> Value {
    if !human {
        return idx.settings.to_json(flat);
    }
    let mut s = idx.settings.clone();
    if let Some(d) = s.get("index.creation_date").and_then(|d| d.parse::<i64>().ok()) {
        s.set("index.creation_date_string", crate::time::DateFormatter::new("strict_date_time").expect("built-in").format_millis(d));
    }
    if s.contains("index.version.created") {
        s.set("index.version.created_string", crate::version::INDEX_VERSION_STRING);
    }
    s.to_json(flat)
}

pub fn get(ctx: &Ctx) -> EsResult<Reply> {
    let st = ctx.state();
    let names = resolve_indices(ctx, IndicesOptions::STRICT_EXPAND_OPEN)?;
    warn_system_access(ctx, &names);
    let flat = ctx.flat_settings()?;
    let include_defaults = ctx.bool_param("include_defaults", false)?;
    let features: Vec<String> = match ctx.query("features") {
        Some(f) => {
            let list: Vec<String> = f.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            let invalid: Vec<&String> = list.iter().filter(|x| !matches!(x.as_str(), "aliases" | "mappings" | "settings")).collect();
            if !invalid.is_empty() {
                let l: Vec<&str> = invalid.iter().map(|s| s.as_str()).collect();
                return Err(EsError::illegal_argument(format!("Invalid features specified [{}]", l.join(","))));
            }
            list
        }
        None => vec!["aliases".into(), "mappings".into(), "settings".into()],
    };
    let indices = get_indices(&st, &names);
    blocks::check(indices.iter().copied(), Level::MetadataRead)?;
    let mut out = Map::new();
    for idx in indices {
        let mut m = Map::new();
        let has = |f: &str| features.iter().any(|x| x == f);
        let mut aliases = Map::new();
        if has("aliases") {
            for (k, a) in &idx.aliases {
                aliases.insert(k.clone(), a.to_value());
            }
        }
        m.insert("aliases".into(), Value::Obj(aliases));
        m.insert("mappings".into(), if has("mappings") { idx.mapping_json(false) } else { obj! {} });
        m.insert("settings".into(), if has("settings") { settings_json(idx, flat, ctx.human) } else { obj! {} });
        if include_defaults && has("settings") {
            m.insert("defaults".into(), index_settings::defaults_for_in(idx.dialect, &idx.settings).to_json(flat));
        }
        if let Some(ds) = st.metadata.data_stream_of(&idx.name) {
            m.insert("data_stream".into(), Value::from(ds.name.clone()));
        }
        out.insert(idx.name.clone(), Value::Obj(m));
    }
    Reply::ok(Value::Obj(out))
}

pub fn get_mapping(ctx: &Ctx) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let st = ctx.state();
    let names = resolve_indices(ctx, IndicesOptions::STRICT_EXPAND_OPEN)?;
    warn_system_access(ctx, &names);
    let indices = get_indices(&st, &names);
    blocks::check(indices.iter().copied(), Level::MetadataRead)?;
    let mut out = Map::new();
    // Under field level security the fields the reader may not see aren't listed.
    let security = crate::xpack::security::dls::ReadSecurity::of(ctx);
    for idx in indices {
        let mut mappings = idx.mapping_json(false);
        if let Some(f) = security.as_ref().and_then(|s| s.fields(crate::xpack::security::dls::READ, &idx.name)) {
            mappings = f.filter_mapping(mappings);
        }
        out.insert(idx.name.clone(), obj! { "mappings" => mappings });
    }
    Reply::ok(Value::Obj(out))
}

pub async fn put_mapping(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let body = ctx.body_map()?.ok_or_else(|| EsError::parse("request body is required"))?;
    // OpenSearch refuses a mapping wrapped in its `_doc` type.
    if ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch && body.len() == 1 && body.contains_key("_doc") {
        return Err(EsError::illegal_argument("Types cannot be provided in put mapping requests"));
    }
    let exprs = index_expressions(ctx);
    let opts = ctx.indices_options(IndicesOptions { allow_no_indices: false, ..IndicesOptions::STRICT_EXPAND })?;
    crate::xpack::security::check_index_change(ctx, &exprs, &opts)?;
    let write_only = ctx.bool_param("write_index_only", false)?;
    let now = ctx.now_ms;
    let warnings = ctx
        .cluster
        .update(move |st| {
            let mut names = resolve::resolve(st, &exprs, &opts, now)?;
            if write_only {
                names.retain(|n| {
                    let idx = &st.metadata.indices[n];
                    exprs.iter().all(|e| match st.aliases().get(e.as_str()) {
                        Some(members) => members.iter().any(|(i, a)| i.name == idx.name && (a.is_write_index == Some(true) || members.len() == 1)),
                        None => true,
                    })
                });
            }
            let indices: Vec<Arc<IndexMeta>> = names.iter().map(|n| st.metadata.indices[n].clone()).collect();
            crate::xpack::ccr::refuse_mapping(st, indices.iter().map(|i| i.as_ref()))?;
            blocks::check(indices.iter().map(|i| i.as_ref()), Level::MetadataWrite)?;
            let mut warnings = Vec::new();
            let mut updated = Vec::new();
            for idx in &indices {
                let mctx = idx.mapping_ctx();
                let merged = mapping::for_update(&idx.mapping, &body, &mctx)?;
                if merged.runtime != idx.mapping.runtime {
                    crate::search::runtime::check_mapping_scripts(&ctx.cluster.scripts, st, &merged)?;
                }
                let added: Vec<&str> = merged.runtime.keys().filter(|k| !idx.mapping.runtime.contains_key(*k)).map(String::as_str).collect();
                crate::search::runtime::check_time_series(idx, &added, false)?;
                let mode = IndexMode::of(&idx.settings);
                mode.validate_source(&merged, &idx.settings)?;
                mode.validate_mapping(&merged, &idx.settings, st.metadata.data_stream_of(&idx.name).is_some())?;
                crate::meta::index_sort::validate_mapping_in(idx.dialect, &idx.settings, &merged, &idx.name)?;
                warnings.extend(mctx.warnings.borrow().iter().cloned());
                // A field this body names has its type stated now, by a caller the invariant
                // let make a mapping update: it is no longer what a restricted writer typed.
                let stated = crate::xpack::security::invariant::stated(&body);
                let typed: std::collections::BTreeSet<String> = idx.typed_by_restricted.iter().filter(|p| !crate::xpack::security::invariant::states(&stated, p)).cloned().collect();
                // On the node's log, once a field: the record is the only trace that a writer
                // under a restriction typed it, and a tool that puts a whole mapping back
                // states every field at once.
                for path in idx.typed_by_restricted.difference(&typed) {
                    tracing::info!(cluster = %ctx.cluster.name, index_uuid = %idx.uuid, field = %path, "a mapping update stated the type of a field that a document of a writer under a document restriction mapped: restrictions that name it read it again");
                }
                if merged != *idx.mapping || typed != idx.typed_by_restricted {
                    let mut ni = (**idx).clone();
                    if merged != *idx.mapping {
                        ni.mapping = Arc::new(merged);
                    }
                    // The record moves with the mapping's version too: a follower copies both
                    // when it moves, and takes no mapping update of its own.
                    ni.mapping_version += 1;
                    ni.typed_by_restricted = typed;
                    ni.version += 1;
                    updated.push(ni);
                }
            }
            for ni in updated {
                st.metadata.indices.insert(ni.name.clone(), Arc::new(ni));
            }
            warnings.dedup();
            Ok(warnings)
        })
        .await?;
    ctx.warn_all(warnings);
    Reply::acknowledged()
}

/// Metadata fields `GET _mapping/field/*` lists.
const MAPPING_METADATA_FIELDS: &[&str] = &[
    "_routing", "_doc_count", "_inference_fields", "_ignored_source", "_index", "_feature", "_index_mode", "_ignored", "_tier",
    "_seq_no", "_nested_path", "_data_stream_timestamp", "_field_names", "_source", "_id", "_version",
];

pub fn get_field_mapping(ctx: &Ctx) -> EsResult<Reply> {
    let st = ctx.state();
    let names = resolve_indices(ctx, IndicesOptions::STRICT_EXPAND_OPEN)?;
    let patterns = ctx.list_param("fields").unwrap_or_default();
    let include_defaults = ctx.bool_param("include_defaults", false)?;
    let indices = get_indices(&st, &names);
    blocks::check(indices.iter().copied(), Level::MetadataRead)?;
    let mut out = Map::new();
    let security = crate::xpack::security::dls::ReadSecurity::of(ctx);
    for idx in indices {
        let mctx = idx.mapping_ctx();
        let mut fields = Map::new();
        let fls = security.as_ref().and_then(|s| s.fields(crate::xpack::security::dls::READ, &idx.name));
        let paths: Vec<_> = idx.mapping.field_paths().into_iter().filter(|(p, _)| fls.as_ref().is_none_or(|f| f.allows(p))).collect();
        for p in &patterns {
            for meta in MAPPING_METADATA_FIELDS {
                if glob_match(p, meta) && !fields.contains_key(*meta) {
                    let mapping = match *meta {
                        "_routing" => idx.mapping.routing_value(include_defaults).map(|r| obj! { "_routing" => r }).unwrap_or_else(|| obj! {}),
                        _ => obj! {},
                    };
                    fields.insert(meta.to_string(), obj! { "full_name" => *meta, "mapping" => mapping });
                }
            }
            for (path, m) in &paths {
                if !glob_match(p, path) || fields.contains_key(path) {
                    continue;
                }
                // The mapper's own name: the last path segment, or the whole dotted name of
                // a field flattened under `subobjects: false` (or a columnar mode).
                let leaf = match m {
                    MapperRef::Field(f) => f.name.as_str(),
                    MapperRef::Alias(a) => a.name.as_str(),
                    MapperRef::Object(o) => o.name.as_str(),
                };
                let mv = match m {
                    MapperRef::Field(f) => f.to_value(&mctx, include_defaults),
                    MapperRef::Alias(a) => obj! { "type" => "alias", "path" => a.path.clone() },
                    MapperRef::Object(_) => continue,
                };
                fields.insert(path.clone(), obj! { "full_name" => path.clone(), "mapping" => obj! { leaf => mv } });
            }
        }
        // Elasticsearch collects the fields in a `HashMap`.
        out.insert(idx.name.clone(), obj! { "mappings" => Value::Obj(crate::json::java_hash_map(fields, 16)) });
    }
    // `GetFieldMappingsResponse` keys indices in a `HashMap`.
    Reply::ok(Value::Obj(crate::json::java_hash_map(out, 16)))
}

pub fn get_settings(ctx: &Ctx) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let st = ctx.state();
    let names = resolve_indices(ctx, IndicesOptions::STRICT_EXPAND_OPEN)?;
    warn_system_access(ctx, &names);
    let flat = ctx.flat_settings()?;
    let include_defaults = ctx.bool_param("include_defaults", false)?;
    let filters = ctx.list_param("name");
    let indices = get_indices(&st, &names);
    blocks::check(indices.iter().copied(), Level::MetadataRead)?;
    let keep = |s: &Settings| -> Settings {
        match &filters {
            None => s.clone(),
            Some(fs) if fs.iter().any(|f| f == "_all") => s.clone(),
            Some(fs) => {
                let mut out = Settings::new();
                for (k, v) in s.iter() {
                    if fs.iter().any(|f| glob_match(f, k)) {
                        out.insert(k.clone(), v.clone());
                    }
                }
                out
            }
        }
    };
    let mut out = Map::new();
    for idx in indices {
        let settings = keep(&idx.settings);
        if filters.is_some() && settings.is_empty() && !include_defaults {
            continue;
        }
        let mut m = Map::new();
        m.insert("settings".into(), settings.to_json(flat));
        if include_defaults {
            m.insert("defaults".into(), keep(&index_settings::defaults_for_in(idx.dialect, &idx.settings)).to_json(flat));
        }
        out.insert(idx.name.clone(), Value::Obj(m));
    }
    // `GetSettingsResponse` keys indices in a `HashMap`.
    Reply::ok(Value::Obj(crate::json::java_hash_map(out, 16)))
}

pub async fn put_settings(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let body = ctx.body_map()?.unwrap_or_default();
    let source = match body.get("settings") {
        Some(Value::Obj(inner)) if body.len() == 1 => Value::Obj(inner.clone()),
        _ => Value::Obj(body.clone()),
    };
    let mut update = Settings::from_json(&source)?;
    update.normalize_prefix("index.");
    if update.is_empty() {
        return Err(EsError::action_request_validation(&["no settings to update".into()]));
    }
    let preserve = ctx.bool_param("preserve_existing", false)?;
    let reopen = ctx.bool_param("reopen", false)?;
    let exprs = index_expressions(ctx);
    let opts = ctx.indices_options(IndicesOptions::STRICT_EXPAND)?;
    crate::xpack::security::check_index_change(ctx, &exprs, &opts)?;
    let now = ctx.now_ms;
    // The indices whose settings changed, to apply to their loaded shards once committed.
    let changed_names: Arc<parking_lot::Mutex<Vec<String>>> = Default::default();
    let changed_out = changed_names.clone();
    ctx.cluster
        .update(move |st| {
            changed_out.lock().clear();
            // Validation that doesn't depend on the indices.
            let d = st.dialect;
            let os = d == crate::cluster::Dialect::OpenSearch;
            let mut unknown = Vec::new();
            for (k, _) in update.iter() {
                match index_settings::lookup_in(d, k) {
                    Some(def) if def.scope == Scope::Internal => unknown.push(index_settings::unknown_internal(k)),
                    Some(def) if def.scope == Scope::Private => {
                        let owner = if os { "OpenSearch" } else { "Elasticsearch" };
                        let mut e = EsError::illegal_argument(format!("can not update private setting [{k}]; this setting is managed by {owner}"));
                        if os {
                            e.kind = "settings_exception".into();
                        }
                        return Err(e);
                    }
                    Some(def) if def.scope == Scope::Managed => {
                        let mut e = EsError::illegal_argument(format!("can not update internal setting [{k}]; this setting is managed via a dedicated API"));
                        if os {
                            e.kind = "settings_exception".into();
                        }
                        return Err(e);
                    }
                    Some(_) => {}
                    None if index_settings::is_group_key(k) || k.starts_with("archived.") => {}
                    None => unknown.push(index_settings::unknown_setting_in(d, k)),
                }
            }
            if !unknown.is_empty() {
                if os {
                    // OpenSearch reports them as settings exceptions.
                    for e in unknown.iter_mut() {
                        e.kind = "settings_exception".into();
                    }
                }
                let first = unknown.remove(0);
                return Err(first.with_suppressed(unknown));
            }
            let validate_values = || -> EsResult<()> {
                for (k, v) in update.iter() {
                    if let Some(def) = index_settings::lookup_in(d, k) {
                        index_settings::validate_value_in(d, def, v)?;
                    }
                }
                Ok(())
            };
            // OpenSearch checks values first; Elasticsearch once the update scope is known to be fine.
            if os {
                validate_values()?;
            }
            index_settings::reject_translog_retention_in(d, &update)?;
            let names = resolve::resolve(st, &exprs, &opts, now)?;
            let indices: Vec<Arc<IndexMeta>> = names.iter().map(|n| st.metadata.indices[n].clone()).collect();
            let only_blocks = update.keys().all(|k| k.starts_with("index.blocks."));
            if !only_blocks {
                blocks::check(indices.iter().map(|i| i.as_ref()), Level::MetadataWrite)?;
            } else {
                blocks::check_stores(indices.iter().map(|i| i.as_ref()))?;
            }
            let scope_of = |k: &str| index_settings::lookup_in(d, k).map(|d| d.scope).unwrap_or_else(|| index_settings::group_scope(k));
            let non_dynamic: Vec<&String> = update.keys().filter(|k| scope_of(k) != Scope::Dynamic).collect();
            let finals: Vec<&String> = update.keys().filter(|k| scope_of(k) == Scope::Final).collect();
            let open: Vec<&Arc<IndexMeta>> = indices.iter().filter(|i| !i.is_closed()).collect();
            if !non_dynamic.is_empty() && !open.is_empty() && !(reopen && finals.is_empty()) {
                let nd: Vec<&str> = non_dynamic.iter().map(|s| s.as_str()).collect();
                let idx_list: Vec<String> = open.iter().map(|i| format!("{}/{}", i.name, i.uuid)).collect();
                let msg = if os {
                    format!("Can't update non dynamic settings [[{}]] for open indices [[{}]]", nd.join(", "), idx_list.join(", "))
                } else if finals.is_empty() {
                    format!(
                        "Can't update non dynamic setting(s) [[{}]] for open indices [[{}]]. You can either resubmit the update with `?reopen=true`, or create a new index with the desired setting(s) and reindex your data. See https://www.elastic.co/docs/api/doc/elasticsearch/operation/operation-reindex",
                        nd.join(", "),
                        idx_list.join(", ")
                    )
                } else {
                    let f: Vec<&str> = finals.iter().map(|s| s.as_str()).collect();
                    format!(
                        "Can't update non dynamic setting(s) [[{}]] for open indices [[{}]]. The setting(s) [[{}]] cannot be modified on an index once it is created. You will need to create a new index with the desired setting(s) and reindex your data. See https://www.elastic.co/docs/api/doc/elasticsearch/operation/operation-reindex",
                        nd.join(", "),
                        idx_list.join(", "),
                        f.join(", ")
                    )
                };
                return Err(EsError::illegal_argument(msg));
            }
            if let Some(f) = finals.first() {
                let name = indices.first().map(|i| i.name.as_str()).unwrap_or("index");
                let mut e = EsError::illegal_argument(format!("final {name} setting [{f}], not updateable"));
                if os {
                    e.kind = "settings_exception".into();
                }
                return Err(e);
            }
            if !os {
                validate_values()?;
            }
            for idx in &indices {
                let mut ni = (**idx).clone();
                let mut changed = false;
                for (k, v) in update.iter() {
                    if preserve && ni.settings.contains(k) {
                        continue;
                    }
                    match v {
                        SettingValue::Null => {
                            changed |= ni.settings.remove(k).is_some();
                        }
                        v => {
                            if ni.settings.get_value(k) != Some(v) {
                                ni.settings.insert(k.clone(), v.clone());
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    if let Some(end) = update.get("index.time_series.end_time")
                        && IndexMode::of(&ni.settings) == IndexMode::TimeSeries
                    {
                        validate_end_time_update(idx, &ni, end)?;
                    }
                    crate::meta::auto_expand::apply(&mut ni.settings);
                    if update.keys().any(|k| k.starts_with("index.analysis.")) {
                        crate::analysis::validate_settings(&ni.settings, Some(&ni.name))?;
                    }
                    // Mapping limits must still hold.
                    let mctx = ni.mapping_ctx();
                    ni.mapping.validate(&mctx)?;
                    ni.settings_version += 1;
                    ni.version += 1;
                    changed_out.lock().push(ni.name.clone());
                    st.metadata.indices.insert(ni.name.clone(), Arc::new(ni));
                }
            }
            Ok(())
        })
        .await?;
    // Their loaded shards follow the new settings now (`refresh_interval` for the refresh
    // threads), not only once a request next syncs their index.
    let st = ctx.state();
    for name in changed_names.lock().iter() {
        if let Some(idx) = st.metadata.indices.get(name) {
            ctx.cluster.engine.apply_settings(idx);
        }
    }
    Reply::acknowledged()
}

/// A TSDB index's end time may only move forward (`TimestampBounds.updateEndTime`), and stays
/// after its start time.
fn validate_end_time_update(before: &IndexMeta, after: &IndexMeta, end: &str) -> EsResult<()> {
    let new = index_settings::parse_date_setting(end)?;
    let start = after.settings.get("index.time_series.start_time").map(index_settings::parse_date_setting).transpose()?;
    if start.is_some_and(|s| s > new) {
        return Err(EsError::illegal_argument("index.time_series.end_time must be larger than index.time_series.start_time"));
    }
    if let Some(cur) = before.settings.get("index.time_series.end_time").map(index_settings::parse_date_setting).transpose()?
        && cur > new
    {
        return Err(EsError::illegal_argument(format!(
            "index.time_series.end_time must be larger than current value [{cur}] but was [{}]",
            crate::time::java_instant_string(new)
        )));
    }
    Ok(())
}

pub async fn close(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let exprs = index_expressions(ctx);
    if ctx.cluster.destructive_requires_name() {
        resolve::require_names(&exprs)?;
    }
    let opts = ctx.indices_options(IndicesOptions::STRICT_EXPAND_OPEN)?.without_data_streams();
    let now = ctx.now_ms;
    let closed: Vec<(String, String)> = ctx
        .cluster
        .update(move |st| {
            let names = resolve::resolve(st, &exprs, &opts, now)?;
            let indices: Vec<Arc<IndexMeta>> = names.iter().map(|n| st.metadata.indices[n].clone()).collect();
            blocks::check(indices.iter().map(|i| i.as_ref()), Level::MetadataWrite)?;
            let mut closed = Vec::new();
            for idx in indices {
                if idx.is_closed() {
                    continue;
                }
                let mut ni = (*idx).clone();
                ni.state = IndexState::Close;
                ni.settings.set("index.verified_before_close", "true");
                ni.version += 1;
                ni.settings_version += 1;
                closed.push((ni.name.clone(), ni.uuid.clone()));
                st.metadata.indices.insert(ni.name.clone(), Arc::new(ni));
            }
            Ok(closed)
        })
        .await?;
    let mut indices = Map::new();
    for (n, uuid) in &closed {
        // Elasticsearch flushes a closing index and reopens it on that commit, so everything
        // indexed before the close is visible after `_open`, refreshed or not.
        if let Some(ie) = ctx.cluster.engine.loaded(uuid) {
            ie.refresh_all()?;
            for s in &ie.shards {
                // In memory that is the commit; the storage commits durable shards (and trims
                // their translog) before the close is acknowledged.
                if s.log.is_none() {
                    s.committed(s.translog_mark());
                }
            }
        }
        ctx.cluster.analysis.forget(uuid);
        ctx.cluster.ops.forget(uuid);
        indices.insert(n.clone(), obj! { "closed" => true });
    }
    Reply::ok(obj! { "acknowledged" => true, "shards_acknowledged" => !closed.is_empty(), "indices" => Value::Obj(indices) })
}

pub async fn open(ctx: &Ctx<'_>) -> EsResult<Reply> {
    if ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch && !ctx.bool_param("wait_for_completion", true)? {
        // OpenSearch: the open runs as a task whose outcome `_tasks` reports.
        ctx.time_param("task_execution_timeout", crate::units::TimeValue::seconds(30))?;
        let description = format!("open indices [{}]", index_expressions(ctx).join(", "));
        let headers = ctx.request.header("x-opaque-id").map(|v| vec![("X-Opaque-Id".to_string(), v.to_string())]).unwrap_or_default();
        let guard = ctx.cluster.tasks.start_stored("indices:admin/open", &description, headers);
        let outcome = open_indices(ctx).await;
        let id = ctx.cluster.tasks.finish(guard, outcome);
        return Reply::ok(obj! { "task" => format!("{}:{id}", ctx.cluster.node.id) });
    }
    Reply::ok(open_indices(ctx).await?)
}

async fn open_indices(ctx: &Ctx<'_>) -> EsResult<Value> {
    ctx.validate_timeouts()?;
    let exprs = index_expressions(ctx);
    let opts = ctx.indices_options(IndicesOptions { expand_open: false, expand_closed: true, ..IndicesOptions::STRICT_EXPAND_OPEN })?;
    let now = ctx.now_ms;
    let names = ctx
        .cluster
        .update(move |st| {
            let names = resolve::resolve(st, &exprs, &opts, now)?;
            let indices: Vec<Arc<IndexMeta>> = names.iter().map(|n| st.metadata.indices[n].clone()).collect();
            blocks::check(indices.iter().map(|i| i.as_ref()), Level::MetadataWrite)?;
            // Opening closed indices opens their shards: `cluster.max_shards_per_node`.
            let reopened = indices.iter().filter(|i| i.is_closed()).map(|i| crate::meta::shard_limit::shards_of(&i.settings)).fold(0u64, u64::saturating_add);
            crate::meta::shard_limit::check_adding(st, reopened)?;
            for idx in indices {
                if !idx.is_closed() {
                    continue;
                }
                let mut ni = (*idx).clone();
                ni.state = IndexState::Open;
                ni.settings.remove("index.verified_before_close");
                ni.version += 1;
                ni.settings_version += 1;
                st.metadata.indices.insert(ni.name.clone(), Arc::new(ni));
            }
            Ok(names)
        })
        .await?;
    let st = ctx.state();
    for idx in names.iter().filter_map(|n| st.metadata.indices.get(n)) {
        // An index whose analysis no longer builds (a synonyms set it loads at start) stays
        // unassigned: `shards_acknowledged: false`, not an error.
        if ctx.cluster.engine.loaded(&idx.uuid).is_some()
            && let Ok(ie) = ctx.cluster.engine.index(ctx.cluster, &st, idx)
        {
            ie.reopen_shards();
        }
    }
    let started = names.iter().filter_map(|n| st.metadata.indices.get(n)).all(|idx| !ctx.cluster.shards_failed(&st, idx));
    Ok(obj! { "acknowledged" => true, "shards_acknowledged" => started })
}

async fn set_block(ctx: &Ctx<'_>, value: bool) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let block = ctx.path_param("block").unwrap_or_default().to_string();
    if block == "read_only_allow_delete" {
        return Err(EsError::action_request_validation(&["read_only_allow_delete block is for internal use only".into()]));
    }
    let Some(key) = crate::meta::blocks::block_setting(&block) else {
        return Err(EsError::illegal_argument(format!("No block found with name {block}")));
    };
    let exprs = index_expressions(ctx);
    if value && ctx.cluster.destructive_requires_name() {
        resolve::require_names(&exprs)?;
    }
    let opts = ctx.indices_options(IndicesOptions::STRICT_EXPAND_OPEN)?;
    let now = ctx.now_ms;
    let names = ctx
        .cluster
        .update(move |st| {
            let names = resolve::resolve(st, &exprs, &opts, now)?;
            crate::meta::blocks::check_stores(names.iter().map(|n| st.metadata.indices[n].as_ref()))?;
            for n in &names {
                let mut ni = (*st.metadata.indices[n]).clone();
                if ni.settings.get(key) != Some(if value { "true" } else { "false" }) {
                    ni.settings.set(key, if value { "true" } else { "false" });
                    ni.settings_version += 1;
                    ni.version += 1;
                    st.metadata.indices.insert(n.clone(), Arc::new(ni));
                }
            }
            Ok(names)
        })
        .await?;
    let field = if value { "blocked" } else { "unblocked" };
    let list: Vec<Value> = names.iter().map(|n| obj! { "name" => n.clone(), field => true }).collect();
    if value {
        Reply::ok(obj! { "acknowledged" => true, "shards_acknowledged" => true, "indices" => Value::Arr(list) })
    } else {
        Reply::ok(obj! { "acknowledged" => true, "indices" => Value::Arr(list) })
    }
}

pub async fn add_block(ctx: &Ctx<'_>) -> EsResult<Reply> {
    set_block(ctx, true).await
}

pub async fn remove_block(ctx: &Ctx<'_>) -> EsResult<Reply> {
    set_block(ctx, false).await
}

/// Health of an index on a single node: replicas can't be assigned.
pub fn index_health(cluster: &crate::Cluster, st: &ClusterState, idx: &IndexMeta) -> &'static str {
    if cluster.shards_failed(st, idx) {
        "red"
    } else if idx.is_closed() {
        // Closed indices with replicas report like open ones (shards are allocated closed).
        if idx.number_of_replicas() > 0 { "yellow" } else { "green" }
    } else if idx.number_of_replicas() > 0 {
        "yellow"
    } else {
        "green"
    }
}

/// A fresh index's stats block (all zeros), as each dialect prints it.
fn stats_template(d: crate::cluster::Dialect) -> Value {
    static ES: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    static OS: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    match d {
        crate::cluster::Dialect::Elasticsearch => {
            ES.get_or_init(|| crate::json::parse(include_bytes!("index_stats_template.json")).ok().flatten().unwrap_or_default()).clone()
        }
        crate::cluster::Dialect::OpenSearch => {
            OS.get_or_init(|| crate::json::parse(include_bytes!("index_stats_template_os.json")).ok().flatten().unwrap_or_default()).clone()
        }
    }
}

/// OpenSearch's `indices.stats` metrics.
const OS_STATS_METRICS: &[&str] =
    &["_all", "completion", "docs", "fielddata", "query_cache", "flush", "get", "indexing", "merge", "request_cache", "refresh", "search", "segments", "store", "warmer", "suggest", "translog", "recovery"];

const STATS_METRICS: &[&str] = &[
    "_all", "completion", "docs", "fielddata", "query_cache", "flush", "get", "indexing", "mappings", "merge", "recovery", "request_cache",
    "refresh", "search", "segments", "shard_stats", "store", "translog", "warmer", "bulk", "dense_vector", "sparse_vector",
];

/// Adds shard operation counts to a stats block (where the metrics are present).
fn add_ops(block: &mut Value, c: crate::cluster::OpCounts) {
    let Some(m) = block.as_object_mut() else { return };
    let mut bump = |section: &str, key: &str, by: u64| {
        if let Some(s) = m.get_mut(section).and_then(Value::as_object_mut) {
            let cur = s.get(key).and_then(Value::as_i64).unwrap_or(0);
            s.insert(key.into(), Value::from(cur + by as i64));
        }
    };
    bump("flush", "total", c.flush);
    bump("refresh", "total", c.refresh);
    bump("refresh", "external_total", c.external_refresh);
}

/// The summed operation counts of an index's started shards.
fn index_ops(ctx: &Ctx, idx: &IndexMeta) -> crate::cluster::OpCounts {
    let mut sum = crate::cluster::OpCounts { flush: 0, refresh: 0, external_refresh: 0 };
    if idx.is_closed() {
        return sum;
    }
    for s in 0..idx.number_of_shards() as usize {
        let c = ctx.cluster.ops.get(&idx.uuid, s);
        sum.flush += c.flush;
        sum.refresh += c.refresh;
        sum.external_refresh += c.external_refresh;
    }
    sum
}

/// Adds an open index's engine figures to a stats block from [`stats_block_in`]: docs, store,
/// indexing, get, search, segments, merges and translog per shard (`ShardEngine::stats_into`),
/// plus its flush and refresh counts. `shard` limits it to one shard. Blocks accumulate, so a
/// node-level block takes every index in turn. `throttle`: the response's readings of the
/// indexing throttle, the same for every block of it.
pub fn add_index_stats(cluster: &crate::Cluster, idx: &IndexMeta, block: &mut Value, shard: Option<u32>, throttle: &crate::engine::ThrottleReadings) {
    if idx.is_closed() {
        return;
    }
    let mut ops = crate::cluster::OpCounts { flush: 0, refresh: 0, external_refresh: 0 };
    for s in (0..idx.number_of_shards()).filter(|s| shard.is_none_or(|x| x == *s)) {
        let c = cluster.ops.get(&idx.uuid, s as usize);
        ops.flush += c.flush;
        ops.refresh += c.refresh;
        ops.external_refresh += c.external_refresh;
    }
    add_ops(block, ops);
    let (Some(e), Value::Obj(bm)) = (cluster.engine.loaded(&idx.uuid), block) else { return };
    for s in e.shards.iter().filter(|s| shard.is_none_or(|x| x == s.id)) {
        s.stats_into(bm, throttle);
    }
}

/// Drops the figures the engine reports that OpenSearch's stats sections don't have
/// (`docs.total_size_in_bytes`, `store.total_data_set_size_in_bytes`, …): scalar keys absent
/// from its template. Per-field breakdowns (objects) stay.
fn os_prune(b: &mut Map, d: crate::cluster::Dialect) {
    let t = stats_template(d);
    let Some(tm) = t.as_object() else { return };
    for (sec, v) in b.iter_mut() {
        if let (Value::Obj(sm), Some(Value::Obj(tsec))) = (v, tm.get(sec)) {
            sm.retain(|k, v| matches!(v, Value::Obj(_) | Value::Arr(_)) || tsec.contains_key(k));
        }
    }
}

/// One index's stats block with `shards` primaries (zeros until the engine reports numbers).
pub fn stats_block(metrics: &[String], shards: u64) -> Value {
    stats_block_in(crate::cluster::Dialect::Elasticsearch, metrics, shards)
}

pub fn stats_block_in(d: crate::cluster::Dialect, metrics: &[String], shards: u64) -> Value {
    let mut t = stats_template(d);
    if let Some(m) = t.as_object_mut() {
        if let Some(Value::Obj(ss)) = m.get_mut("shard_stats") {
            ss.insert("total_count".into(), Value::from(shards));
        }
        let all = metrics.is_empty() || metrics.iter().any(|x| x == "_all");
        if !all {
            m.retain(|k, _| {
                let name = if k == "merges" { "merge" } else { k.as_str() };
                metrics.iter().any(|x| x == name)
            });
        }
    }
    t
}

pub fn stats(ctx: &Ctx) -> EsResult<Reply> {
    let mut r = stats_inner(ctx)?;
    if ctx.human
        && let Reply::Body(_, v) = &mut r
    {
        crate::units::humanize(v);
    }
    Ok(r)
}

fn stats_inner(ctx: &Ctx) -> EsResult<Reply> {
    let st = ctx.state();
    let names = resolve_indices(ctx, IndicesOptions::STRICT_EXPAND_OPEN)?;
    let metrics = ctx.list_param("metric").unwrap_or_default();
    let d = ctx.cluster.dialect;
    let os = d == crate::cluster::Dialect::OpenSearch;
    // `BaseRestHandler.unrecognized`: every unknown metric, each with its suggestions.
    let known = if os { OS_STATS_METRICS } else { STATS_METRICS };
    let invalid: std::collections::BTreeSet<String> = metrics.iter().filter(|m| !known.contains(&m.as_str())).cloned().collect();
    if !invalid.is_empty() {
        let candidates: std::collections::BTreeSet<String> = known.iter().filter(|k| **k != "_all").map(|k| k.to_string()).collect();
        return Err(EsError::illegal_argument(crate::rest::params::unrecognized(&ctx.path, &invalid, &candidates, "metric")));
    }
    let level = ctx.query("level").unwrap_or("indices");
    if !matches!(level, "cluster" | "indices" | "shards") {
        return Err(EsError::illegal_argument(format!("level parameter must be one of [cluster] or [indices] or [shards] but was [{level}]")));
    }
    // Closed indices are only reported when asked for (`forbid_closed_indices=false`).
    let with_closed = !ctx.bool_param("forbid_closed_indices", true)?;
    let indices = get_indices(&st, &names);
    let (mut total_shards, mut primaries) = (0u64, 0u64);
    let mut all_ops = crate::cluster::OpCounts { flush: 0, refresh: 0, external_refresh: 0 };
    let mut per_index = Map::new();
    // Engine figures summed over indices for `_all` (ops counts are added separately).
    let mut engine_all: std::collections::HashMap<(String, String, String), i64> = std::collections::HashMap::new();
    let mut all_vectors: std::collections::HashMap<String, crate::engine::VectorStats> = std::collections::HashMap::new();
    let mut field_all: std::collections::BTreeMap<(String, String, String, String), i64> = std::collections::BTreeMap::new();
    // `indexing.is_throttled` of `_all`: any index's (`IndexingStats.Stats.add`).
    let mut all_throttled = false;
    // Each shard's throttle clock is read once for the whole response.
    let throttle = crate::engine::ThrottleReadings::default();
    let groups = ctx.list_param("groups").unwrap_or_default();
    // `fields` applies to both; `fielddata_fields` / `completion_fields` to one each.
    let both = ctx.list_param("fields").unwrap_or_default();
    let fd_fields: Vec<String> = ctx.list_param("fielddata_fields").unwrap_or_default().into_iter().chain(both.iter().cloned()).collect();
    let cp_fields: Vec<String> = ctx.list_param("completion_fields").unwrap_or_default().into_iter().chain(both.iter().cloned()).collect();
    let file_sizes = !os && ctx.bool_param("include_segment_file_sizes", false)?;
    let mut all_files = FileSizes::default();
    for idx in &indices {
        // Closed indices are only reported when asked for; indices without a started shard
        // have no stats.
        if (idx.is_closed() && !with_closed) || ctx.cluster.shards_failed(&st, idx) {
            continue;
        }
        let p = idx.number_of_shards() as u64;
        let t = if idx.is_closed() { p } else { p * (1 + idx.number_of_replicas() as u64) };
        total_shards += t;
        primaries += p;
        let mut m = Map::new();
        m.insert("uuid".into(), idx.uuid.clone().into());
        if !os {
            m.insert("health".into(), index_health(ctx.cluster, &st, idx).into());
            m.insert("status".into(), idx.state.as_str().into());
        }
        let ops = index_ops(ctx, idx);
        all_ops.flush += ops.flush;
        all_ops.refresh += ops.refresh;
        all_ops.external_refresh += ops.external_refresh;
        let unloaded = idx.is_closed() && ctx.bool_param("include_unloaded_segments", false).unwrap_or(false);
        for k in ["primaries", "total"] {
            let mut b = stats_block_in(d, &metrics, p);
            add_ops(&mut b, ops);
            // A closed index's segments stay on disk; `include_unloaded_segments` counts them.
            if unloaded
                && let Some(e) = ctx.cluster.engine.loaded(&idx.uuid)
                && let Value::Obj(bm) = &mut b
                && let Some(Value::Obj(seg)) = bm.get_mut("segments")
            {
                let n: usize = e.shards.iter().map(|s| s.shard.segments().len()).sum();
                seg.insert("count".into(), Value::from(n as i64));
                *engine_all.entry((k.to_string(), "segments".into(), "count".into())).or_insert(0) += n as i64;
            }
            if !idx.is_closed()
                && let Some(e) = ctx.cluster.engine.loaded(&idx.uuid)
                && let Value::Obj(bm) = &mut b
            {
                let table = e.table();
                let mut vs = crate::engine::VectorStats::default();
                if file_sizes && let Some(Value::Obj(seg)) = bm.get_mut("segments") {
                    let mut files = FileSizes::default();
                    // A partially mounted (frozen) index's segments aren't loaded: their files
                    // count only with `include_unloaded_segments`.
                    let unloaded_frozen = idx.settings.get("index.store.snapshot.partial") == Some("true") && !ctx.bool_param("include_unloaded_segments", false).unwrap_or(false);
                    for s in e.shards.iter().filter(|_| !unloaded_frozen) {
                        files.add_shard(&s.shard);
                    }
                    seg.insert("file_sizes".into(), files.to_value());
                    if k == "total" {
                        all_files.merge(&files);
                    }
                }
                for s in &e.shards {
                    s.stats_into(bm, &throttle);
                    e.field_stats_into(s, bm, &fd_fields, &cp_fields);
                    s.group_stats_into(bm, &groups);
                    if bm.contains_key("dense_vector") || bm.contains_key("sparse_vector") {
                        vs.add(&s.vector_stats(&table));
                    }
                }
                if bm.contains_key("dense_vector") {
                    bm.insert("dense_vector".into(), vs.dense_value(true));
                }
                if let Some(Value::Obj(sv)) = bm.get_mut("sparse_vector") {
                    sv.insert("value_count".into(), Value::from(vs.sparse_count as i64));
                }
                all_vectors.entry(k.to_string()).or_default().add(&vs);
                all_throttled |= bm.get("indexing").and_then(|i| i.get("is_throttled")).and_then(Value::as_bool) == Some(true);
                for (ak, av) in bm.iter() {
                    if matches!(ak.as_str(), "refresh" | "flush" | "shard_stats") {
                        continue;
                    }
                    if let Value::Obj(sec) = av {
                        for (sk, sv) in sec {
                            if let Some(n) = sv.as_i64() {
                                *engine_all.entry((k.to_string(), ak.clone(), sk.clone())).or_insert(0) += n;
                            }
                            if ak == "search"
                                && sk == "groups"
                                && let Value::Obj(fm) = sv
                            {
                                for (fname, fv) in fm {
                                    if let Value::Obj(inner) = fv {
                                        for (ik, iv) in inner {
                                            if let Some(n) = iv.as_i64() {
                                                *field_all.entry((k.to_string(), "search_groups".into(), fname.clone(), ik.clone())).or_insert(0) += n;
                                            }
                                        }
                                    }
                                }
                            }
                            if sk == "global_ordinals"
                                && let Value::Obj(go) = sv
                                && let Some(Value::Obj(fm)) = go.get("fields")
                            {
                                for (fname, fv) in fm {
                                    if let Value::Obj(inner) = fv {
                                        for (ik, iv) in inner {
                                            if let Some(n) = iv.as_i64() {
                                                *field_all.entry((k.to_string(), "global_ordinals".into(), fname.clone(), ik.clone())).or_insert(0) += n;
                                            }
                                        }
                                    }
                                }
                            }
                            // Per-field figures (`fielddata.fields.x.memory_size_in_bytes`).
                            if sk == "fields"
                                && let Value::Obj(fm) = sv
                            {
                                for (fname, fv) in fm {
                                    if let Value::Obj(inner) = fv {
                                        for (ik, iv) in inner {
                                            if let Some(n) = iv.as_i64() {
                                                *field_all.entry((k.to_string(), ak.clone(), fname.clone(), ik.clone())).or_insert(0) += n;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if !idx.is_closed()
                && let Value::Obj(bm) = &mut b
                && let Some(Value::Obj(tl)) = bm.get_mut("translog")
            {
                // No engine yet (nothing written): every shard still has its empty translog
                // generation, as `ShardEngine::stats_into` reports it once there is one.
                let bytes = (crate::engine::TRANSLOG_HEADER_BYTES * p) as i64;
                for sk in ["size_in_bytes", "uncommitted_size_in_bytes"] {
                    tl.insert(sk.into(), Value::from(bytes));
                    *engine_all.entry((k.to_string(), "translog".into(), sk.into())).or_insert(0) += bytes;
                }
            }
            if os && let Value::Obj(bm) = &mut b {
                os_prune(bm, d);
            }
            m.insert(k.into(), b);
        }
        if level == "shards" {
            m.insert("shards".into(), shard_stats(ctx, idx, &metrics, &throttle));
        }
        per_index.insert(idx.name.clone(), Value::Obj(m));
    }
    let mut body = Map::new();
    body.insert("_shards".into(), obj! { "total" => total_shards, "successful" => primaries, "failed" => 0 });
    let mut all = Map::new();
    for k in ["primaries", "total"] {
        let mut b = stats_block_in(d, &metrics, primaries);
        if let Value::Obj(bm) = &mut b {
            for ((kk, sec, key), n) in &engine_all {
                if kk != k {
                    continue;
                }
                if let Some(Value::Obj(sm)) = bm.get_mut(sec)
                    && let Some(cur) = sm.get(key).and_then(Value::as_i64)
                    && !(sec == "shard_stats")
                {
                    let _ = cur;
                    sm.insert(key.clone(), Value::from(*n));
                }
            }
            if all_throttled && let Some(Value::Obj(im)) = bm.get_mut("indexing") {
                im.insert("is_throttled".into(), Value::from(true));
            }
        }
        if let Value::Obj(bm) = &mut b {
            for ((kk, sec, fname, key), n) in &field_all {
                if kk != k {
                    continue;
                }
                let target = if sec == "global_ordinals" {
                    match bm.get_mut("fielddata") {
                        Some(Value::Obj(fd)) => fd.get_mut("global_ordinals"),
                        _ => None,
                    }
                } else if sec == "search_groups" {
                    bm.get_mut("search")
                } else {
                    bm.get_mut(sec)
                };
                let slot = if sec == "search_groups" { "groups" } else { "fields" };
                if let Some(Value::Obj(sm)) = target {
                    let fields = sm.entry(slot.to_string()).or_insert_with(|| Value::Obj(Map::new()));
                    if let Value::Obj(fm) = fields {
                        let e = fm.entry(fname.clone()).or_insert_with(|| Value::Obj(Map::new()));
                        if let Value::Obj(em) = e {
                            em.insert(key.clone(), Value::from(*n));
                        }
                    }
                }
            }
        }
        add_ops(&mut b, all_ops);
        if file_sizes
            && let Value::Obj(bm) = &mut b
            && let Some(Value::Obj(seg)) = bm.get_mut("segments")
        {
            seg.insert("file_sizes".into(), all_files.to_value());
        }
        // Vector sizes add up across indices; the per-field breakdown is per index only.
        if let Value::Obj(bm) = &mut b
            && bm.contains_key("dense_vector")
        {
            bm.insert("dense_vector".into(), all_vectors.get(k).cloned().unwrap_or_default().dense_value(false));
        }
        all.insert(k.into(), b);
    }
    body.insert("_all".into(), Value::Obj(all));
    if level != "cluster" {
        // `IndicesStatsResponse` collects indices in a `HashMap`.
        body.insert("indices".into(), Value::Obj(crate::json::java_hash_map(per_index, 16)));
    }
    Reply::ok(Value::Obj(body))
}

/// `include_segment_file_sizes`: segment bytes per Lucene file kind (`SegmentsStats.files`).
/// A roll segment is one container file; each section kind stands for the Lucene file holding
/// the same data (term index `tip`, term blocks `tim`, postings `doc`/`pos`/`pay`, norms `nvd`,
/// doc values `dvd`, points `kdd`, stored fields `fdt`/`fdm`, vectors `vec`/`vex`/`veq`, bloom
/// filters `bfi`, completion `cmp`, and the segment and field infos `si`), counted once per
/// segment that has it.
#[derive(Default)]
pub(crate) struct FileSizes {
    /// Extension → (total, min, max, files).
    pub(crate) by_ext: std::collections::BTreeMap<&'static str, (u64, u64, u64, u64)>,
}

impl FileSizes {
    fn add_file(&mut self, ext: &'static str, size: u64) {
        let e = self.by_ext.entry(ext).or_insert((0, u64::MAX, 0, 0));
        e.0 += size;
        e.1 = e.1.min(size);
        e.2 = e.2.max(size);
        e.3 += 1;
    }

    pub(crate) fn add_shard(&mut self, shard: &search_index::Shard) {
        use search_codec::container::SectionKind as K;
        for seg in shard.searcher().segments() {
            let mut per: std::collections::BTreeMap<&'static str, u64> = std::collections::BTreeMap::new();
            let sections = seg.reader.sections();
            let in_sections: u64 = sections.iter().map(|s| s.2).sum();
            for (kind, _, len) in sections {
                let ext = match kind {
                    K::Meta => "si",
                    K::TermsIndex => "tip",
                    K::TermsMeta => "tim",
                    K::Docs => "doc",
                    K::Positions => "pos",
                    K::Payloads => "pay",
                    K::Norms => "nvd",
                    K::DocValues => "dvd",
                    K::Points => "kdd",
                    K::Stored => "fdt",
                    K::StoredDict => "fdm",
                    K::VectorData => "vec",
                    K::VectorGraph => "vex",
                    K::VectorQuantized => "veq",
                    K::TermsBloom => "bfi",
                    K::Suggest => "cmp",
                };
                *per.entry(ext).or_insert(0) += len;
            }
            // The container's header and section directory belong with the segment info.
            *per.entry("si").or_insert(0) += seg.reader.size_in_bytes().saturating_sub(in_sections);
            if seg.has_deletions() {
                per.insert("liv", (seg.max_doc() as u64).div_ceil(64) * 8);
            }
            for (ext, size) in per {
                self.add_file(ext, size);
            }
        }
    }

    pub(crate) fn merge(&mut self, o: &FileSizes) {
        for (ext, &(sum, min, max, n)) in &o.by_ext {
            let e = self.by_ext.entry(ext).or_insert((0, u64::MAX, 0, 0));
            e.0 += sum;
            e.1 = e.1.min(min);
            e.2 = e.2.max(max);
            e.3 += n;
        }
    }

    fn to_value(&self) -> Value {
        let mut m = Map::new();
        for (ext, &(sum, min, max, n)) in &self.by_ext {
            m.insert(
                (*ext).to_string(),
                obj! {
                    "description" => lucene_file_description(ext),
                    "size_in_bytes" => sum as i64,
                    "min_size_in_bytes" => min as i64,
                    "max_size_in_bytes" => max as i64,
                    "average_size_in_bytes" => (sum / n.max(1)) as i64,
                    "count" => n as i64,
                },
            );
        }
        Value::Obj(crate::json::java_hash_map(m, 16))
    }
}

/// `LuceneFilesExtensions.getDescription`.
fn lucene_file_description(ext: &str) -> &'static str {
    match ext {
        "si" => "Segment Info",
        "tip" => "Term Index",
        "tim" => "Term Dictionary",
        "doc" => "Frequencies",
        "pos" => "Positions",
        "pay" => "Payloads",
        "nvd" => "Norms",
        "dvd" => "DocValues",
        "kdd" => "Points",
        "fdt" => "Field Data",
        "fdm" => "Field Metadata",
        "vec" => "Vector Data",
        "vex" => "Vector Index",
        "veq" => "Scalar Quantized Vector Data",
        "bfi" => "BloomFilter Index",
        "cmp" => "Completion Index",
        "liv" => "Live Documents",
        _ => "Others",
    }
}

/// A stable pseudo-random base64 id derived from an index, a shard and a purpose (commit ids,
/// translog and history UUIDs; Elasticsearch's are random).
fn derived_id(idx: &IndexMeta, shard: u32, purpose: &str, len: usize, url_safe: bool) -> String {
    use base64::Engine;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut out = vec![0u8; len];
    for (i, b) in out.iter_mut().enumerate() {
        for x in idx.uuid.bytes().chain(shard.to_le_bytes()).chain(purpose.bytes()).chain([i as u8]) {
            h ^= x as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        *b = (h >> 32) as u8;
    }
    if url_safe { base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(out) } else { base64::engine::general_purpose::STANDARD.encode(out) }
}

/// `level=shards`: each started copy (the primaries; replicas stay unassigned on one node).
fn shard_stats(ctx: &Ctx, idx: &IndexMeta, metrics: &[String], throttle: &crate::engine::ThrottleReadings) -> Value {
    let node = &ctx.cluster.node;
    let os = ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch;
    let mut shards = Map::new();
    for shard in 0..idx.number_of_shards() {
        let mut m = Map::new();
        m.insert("routing".into(), obj! { "state" => "STARTED", "primary" => true, "node" => node.id.clone(), "relocating_node" => Value::Null });
        let mut block = stats_block_in(ctx.cluster.dialect, metrics, 1);
        if !idx.is_closed() {
            add_ops(&mut block, ctx.cluster.ops.get(&idx.uuid, shard as usize));
            if let Some(e) = ctx.cluster.engine.loaded(&idx.uuid)
                && let Value::Obj(b) = &mut block
            {
                e.shard(shard).stats_into(b, throttle);
                if os {
                    os_prune(b, ctx.cluster.dialect);
                }
            }
        } else if ctx.bool_param("include_unloaded_segments", false).unwrap_or(false)
            && let Some(e) = ctx.cluster.engine.loaded(&idx.uuid)
            && let Value::Obj(b) = &mut block
            && let Some(Value::Obj(seg)) = b.get_mut("segments")
        {
            // A closed index's segments stay on disk; `include_unloaded_segments` counts them.
            seg.insert("count".into(), Value::from(e.shard(shard).shard.segments().len() as i64));
        }
        if let Value::Obj(mut block) = block {
            // Off-heap vector sizes are only summed per index.
            if let Some(Value::Obj(dv)) = block.get_mut("dense_vector") {
                dv.shift_remove("off_heap");
            }
            m.extend(block);
        }
        // OpenSearch's commit user data has no `es_version` and comes in its `HashMap` order.
        let user_data = if os {
            obj! {
                "translog_uuid" => derived_id(idx, shard, "translog", 16, true),
                "history_uuid" => derived_id(idx, shard, "history", 16, true),
                "local_checkpoint" => "-1",
                "max_seq_no" => "-1",
                "max_unsafe_auto_id_timestamp" => "-1",
            }
        } else {
            obj! {
                "translog_uuid" => derived_id(idx, shard, "translog", 16, true),
                "es_version" => crate::version::INDEX_VERSION_ID,
                "local_checkpoint" => "-1",
                "max_seq_no" => "-1",
                "max_unsafe_auto_id_timestamp" => "-1",
                "history_uuid" => derived_id(idx, shard, "history", 16, true),
            }
        };
        m.insert("commit".into(), obj! { "id" => derived_id(idx, shard, "commit", 16, false), "generation" => 2, "user_data" => user_data, "num_docs" => 0 });
        // The shard's sequence numbers (a single node: the global checkpoint is the local one).
        let (max_seq, checkpoint) = match ctx.cluster.engine.loaded(&idx.uuid) {
            Some(e) if !idx.is_closed() => {
                let sh = &e.shard(shard).shard;
                (sh.max_seq_no(), sh.local_checkpoint())
            }
            _ => (-1, -1),
        };
        m.insert("seq_no".into(), obj! { "max_seq_no" => max_seq, "local_checkpoint" => checkpoint, "global_checkpoint" => checkpoint });
        m.insert(
            "retention_leases".into(),
            obj! {
                "primary_term" => 1,
                "version" => 1,
                "leases" => Value::Arr(vec![obj! {
                    "id" => format!("peer_recovery/{}", node.id),
                    "retaining_seq_no" => 0,
                    "timestamp" => idx.creation_date(),
                    "source" => "peer recovery",
                }]),
            },
        );
        m.insert("shard_path".into(), obj! { "state_path" => "/data", "data_path" => "/data", "is_custom_data_path" => false });
        if !os {
            m.insert("search_idle".into(), false.into());
            m.insert("search_idle_time".into(), 0.into());
        }
        shards.insert(shard.to_string(), Value::Arr(vec![Value::Obj(m)]));
    }
    Value::Obj(shards)
}

/// `GET _resolve/index/<name>`: the local indices, aliases and data streams, and those of the
/// linked remote clusters the expressions name (asked there, named `alias:name`). A remote that
/// can't be reached is left out when its `skip_unavailable` says so, and fails the request
/// otherwise.
pub async fn resolve_index(ctx: &Ctx<'_>) -> EsResult<Reply> {
    use crate::remote::links;
    let exprs = ctx.list_param("name").unwrap_or_default();
    let Some(split) = links::split(ctx, &exprs)? else { return resolve_index_here(ctx, exprs).map(|v| Reply::Body(200, v)) };
    let qs = links::query_string(ctx, &["name", "pretty", "human", "error_trace", "filter_path"], &[]);
    let mut legs = Vec::new();
    for (r, target, remote_exprs) in &split.legs {
        let rq = links::request(ctx, &r.alias, "GET", &format!("/_resolve/index/{}{qs}", links::path_segment(remote_exprs)), None);
        legs.push((r.clone(), links::leg(ctx, r, target.clone(), rq)));
    }
    let mut out = match split.local.is_empty() {
        true => obj! { "indices" => Value::Arr(Vec::new()), "aliases" => Value::Arr(Vec::new()), "data_streams" => Value::Arr(Vec::new()) },
        false => resolve_index_here(ctx, split.local.clone())?,
    };
    for (r, h) in legs {
        let v = match links::join(&r.alias, h).await {
            links::Answer::Ok(v) => v,
            links::Answer::Failed(e) | links::Answer::Unavailable(e) => {
                if r.skip_unavailable {
                    continue;
                }
                return Err(e);
            }
        };
        for k in ["indices", "aliases", "data_streams"] {
            let add: Vec<Value> = v
                .get(k)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|e| {
                    let mut e = e.clone();
                    if let Some(Value::Str(n)) = e.as_object_mut().and_then(|m| m.get_mut("name")) {
                        *n = format!("{}:{n}", r.alias);
                    }
                    e
                })
                .collect();
            if let Some(Value::Arr(list)) = out.as_object_mut().and_then(|m| m.get_mut(k)) {
                list.extend(add);
            }
        }
    }
    Reply::ok(out)
}

/// What `exprs` resolve to on this node: its local expressions, and each loopback remote's
/// (this cluster's own indices, aliases and data streams) named `alias:name`, as a linked
/// remote's are. Wildcards list what the principal may see on either; a loopback's explicit
/// names are authorized as local names by the request's own check. A linked cluster's
/// request names no further remote, a loopback included.
fn resolve_index_here(ctx: &Ctx, exprs: Vec<String>) -> EsResult<Value> {
    let st = ctx.state();
    let Some(plan) = crate::remote::plan(ctx.cluster, &st, &exprs)? else { return resolve_index_local(ctx, exprs) };
    drop(st);
    if !plan.remote.is_empty() && ctx.request.header(crate::remote::links::REMOTE_ACCESS_HEADER).is_some() {
        return Err(EsError::security(403, "a linked cluster's request names no further remote"));
    }
    let mut out = match plan.local {
        Some(local) => resolve_index_local(ctx, local)?,
        None => obj! { "indices" => Value::Arr(Vec::new()), "aliases" => Value::Arr(Vec::new()), "data_streams" => Value::Arr(Vec::new()) },
    };
    for (alias, group) in plan.remote {
        let v = resolve_index_local(ctx, group)?;
        for k in ["indices", "aliases", "data_streams"] {
            let add: Vec<Value> = v
                .get(k)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|e| {
                    let mut e = e.clone();
                    if let Some(Value::Str(n)) = e.as_object_mut().and_then(|m| m.get_mut("name")) {
                        *n = format!("{alias}:{n}");
                    }
                    e
                })
                .collect();
            if let Some(Value::Arr(list)) = out.as_object_mut().and_then(|m| m.get_mut(k)) {
                list.extend(add);
            }
        }
    }
    Ok(out)
}

fn resolve_index_local(ctx: &Ctx, exprs: Vec<String>) -> EsResult<Value> {
    let st = ctx.state();
    let opts = ctx.indices_options(IndicesOptions::STRICT_EXPAND_OPEN)?;
    resolve::reject_remote(&exprs)?;
    // Aliases are listed as aliases, not expanded into the indices they point at; a concrete
    // name must still exist as one or the other.
    if !opts.ignore_unavailable {
        for e in &exprs {
            let e = resolve::resolve_date_math(e, ctx.now_ms)?;
            let md = &st.metadata;
            let known = md.indices.contains_key(&e) || st.has_alias(&e) || md.data_streams.contains_key(&e) || md.data_stream_aliases.contains_key(&e);
            if !resolve::is_wildcard(&e) && e != "_all" && !e.starts_with('-') && !known {
                return Err(EsError::index_not_found(&e));
            }
        }
    }
    // Data streams are listed as data streams, not expanded into their backing indices.
    // `mode`: only indices in these index modes (and aliases' members among them).
    let modes: Option<Vec<String>> = match ctx.query("mode") {
        None => None,
        Some(raw) => {
            let mut out = Vec::new();
            for m in raw.split(',') {
                let m = m.trim().to_ascii_lowercase();
                if !crate::meta::index_settings::INDEX_MODES.contains(&m.as_str()) {
                    return Err(EsError::illegal_argument(format!(
                        "[{m}] is an invalid index mode, valid modes are: [{}]",
                        crate::meta::index_settings::INDEX_MODES.join(",")
                    )));
                }
                out.push(m);
            }
            Some(out)
        }
    };
    let mode_of = |idx: &IndexMeta| idx.settings.get("index.mode").map(str::to_ascii_lowercase).unwrap_or_else(|| "standard".into());
    let selected = |idx: &IndexMeta| modes.as_ref().is_none_or(|ms| ms.contains(&mode_of(idx)));
    // Only what the principal may see (Elasticsearch expands the wildcards to authorized names).
    let visible = crate::xpack::security::authorized_names(ctx);
    let names = resolve::resolve(&st, &exprs, &IndicesOptions { allow_aliases: false, ignore_unavailable: true, include_data_streams: false, ..opts }, ctx.now_ms)?;
    let mut indices = Vec::new();
    for n in names.iter().filter(|n| visible(n)) {
        let idx = &st.metadata.indices[n];
        if !selected(idx) {
            continue;
        }
        let mut m = Map::new();
        m.insert("name".into(), n.clone().into());
        if !idx.aliases.is_empty() {
            m.insert("aliases".into(), Value::from(idx.aliases.keys().cloned().collect::<Vec<_>>()));
        }
        let mut attrs = Vec::new();
        if idx.is_hidden() {
            attrs.push("hidden");
        }
        if idx.system {
            attrs.push("system");
        }
        attrs.push(if idx.is_closed() { "closed" } else { "open" });
        attrs.sort_unstable();
        m.insert("attributes".into(), Value::from(attrs));
        if let Some(ds) = st.metadata.data_stream_of(n) {
            m.insert("data_stream".into(), Value::from(ds.name.clone()));
        }
        m.insert("mode".into(), mode_of(idx).into());
        indices.push(Value::Obj(m));
    }
    // Aliases matched by the expressions.
    let mut aliases = Vec::new();
    for (alias, members) in st.aliases() {
        let matched = exprs.is_empty() || exprs.iter().any(|e| e == "_all" || glob_match(e, alias));
        let hidden = members.iter().any(|(_, a)| a.is_hidden == Some(true));
        if matched && (!hidden || opts.expand_hidden) && visible(alias) {
            let mut list: Vec<String> = members.iter().filter(|(i, _)| selected(i)).map(|(i, _)| i.name.clone()).collect();
            if list.is_empty() {
                continue;
            }
            list.sort();
            aliases.push(obj! { "name" => alias, "indices" => list });
        }
    }
    // Data stream aliases, then data streams.
    for (alias, a) in &st.metadata.data_stream_aliases {
        if (exprs.is_empty() || exprs.iter().any(|e| e == "_all" || glob_match(e, alias))) && visible(alias) {
            aliases.push(obj! { "name" => alias.clone(), "indices" => a.data_streams.clone() });
        }
    }
    aliases.sort_by(|a, b| a.get("name").and_then(Value::as_str).cmp(&b.get("name").and_then(Value::as_str)));
    let ds_opts = IndicesOptions { ignore_unavailable: true, ..opts };
    let ds_names = super::data_streams::resolve_data_streams(&st, &exprs, &ds_opts).unwrap_or_default();
    let mut data_streams = Vec::new();
    for n in ds_names.into_iter().filter(|n| visible(n)) {
        let ds = &st.metadata.data_streams[&n];
        let mut m = Map::new();
        m.insert("name".into(), Value::from(n.clone()));
        m.insert("backing_indices".into(), Value::from(ds.indices.clone()));
        if !ds.failure_indices.is_empty() {
            m.insert("failure_indices".into(), Value::from(ds.failure_indices.clone()));
        }
        m.insert("timestamp_field".into(), Value::from(crate::meta::data_streams::TIMESTAMP_FIELD));
        data_streams.push(Value::Obj(m));
    }
    Ok(obj! { "indices" => Value::Arr(indices), "aliases" => Value::Arr(aliases), "data_streams" => Value::Arr(data_streams) })
}

/// `_flush`: parameter validation, then the broadcast shape.
pub fn flush(ctx: &Ctx) -> EsResult<Reply> {
    let force = ctx.bool_param("force", false)?;
    let wait = ctx.bool_param("wait_if_ongoing", true)?;
    if force && !wait {
        return Err(EsError::action_request_validation(&["wait_if_ongoing must be true for a force flush".into()]));
    }
    // Every open shard flushes; a forced flush refreshes internally first.
    let r = broadcast(ctx)?;
    for idx in open_targets(ctx)? {
        if let Some(e) = ctx.cluster.engine.loaded(&idx.uuid) {
            for s in &e.shards {
                s.refresh()?;
                let mark = s.translog_mark();
                s.shard.flush().map_err(crate::engine::convert::index_error)?;
                // In memory the flush is the commit; the storage commits a durable shard (and
                // trims its translog) before this request is answered.
                match &s.log {
                    None => s.committed(mark),
                    Some(log) => log.flush_requested(),
                }
                s.counters.flush_total.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        ctx.cluster.ops.record(&idx.uuid, idx.number_of_shards() as usize, |c| {
            c.flush += 1;
            if force {
                c.refresh += 1;
            }
        });
    }
    Ok(r)
}

/// `_refresh`: every open shard refreshes for searchers.
pub fn refresh(ctx: &Ctx) -> EsResult<Reply> {
    let r = broadcast(ctx)?;
    for idx in open_targets(ctx)? {
        if let Some(e) = ctx.cluster.engine.loaded(&idx.uuid) {
            e.refresh_all()?;
        }
        ctx.cluster.ops.record(&idx.uuid, idx.number_of_shards() as usize, |c| {
            c.refresh += 1;
            c.external_refresh += 1;
        });
    }
    Ok(r)
}

/// The open indices a broadcast request targets.
fn open_targets(ctx: &Ctx) -> EsResult<Vec<Arc<IndexMeta>>> {
    let st = ctx.state();
    let names = resolve_indices(ctx, IndicesOptions::STRICT_EXPAND_OPEN)?;
    warn_system_access(ctx, &names);
    Ok(names.iter().filter_map(|n| st.metadata.indices.get(n)).filter(|i| !i.is_closed()).cloned().collect())
}

/// `_forcemerge`: parameter validation; `wait_for_completion=false` answers with a task id.
pub fn forcemerge(ctx: &Ctx) -> EsResult<Reply> {
    let os = ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch;
    let expunge = ctx.bool_param("only_expunge_deletes", false)?;
    let max_segments = ctx.int_param("max_num_segments", -1)?;
    if expunge && max_segments != -1 {
        if os {
            ctx.warn("setting only_expunge_deletes and max_num_segments at the same time is deprecated and will be rejected in a future version");
        } else {
            return Err(EsError::action_request_validation(&[
                "cannot set only_expunge_deletes and max_num_segments at the same time, those two parameters are mutually exclusive".into(),
            ]));
        }
    }
    let flush = ctx.bool_param("flush", true)?;
    let primary_only = os && ctx.bool_param("primary_only", false)?;
    if !ctx.bool_param("wait_for_completion", true)? {
        // The merge runs as a task whose outcome (even a missing index) is kept for `_tasks`.
        let mut description = format!(
            "Force-merge indices [{}], maxSegments[{max_segments}], onlyExpungeDeletes[{expunge}], flush[{flush}]",
            super::index_expressions(ctx).join(", ")
        );
        if os {
            description.push_str(&format!(", primaryOnly[{primary_only}]"));
        }
        let headers = ctx.request.header("x-opaque-id").map(|v| vec![("X-Opaque-Id".to_string(), v.to_string())]).unwrap_or_default();
        let id = ctx.cluster.tasks.run_stored("indices:admin/forcemerge", &description, headers, || {
            force_merge(ctx, max_segments, expunge, flush)?;
            broadcast_value(ctx, primary_only)
        });
        return Reply::ok(obj! { "task" => format!("{}:{id}", ctx.cluster.node.id) });
    }
    force_merge(ctx, max_segments, expunge, flush)?;
    Reply::ok(broadcast_value(ctx, primary_only)?)
}

/// Merges the shards of the request's open indices.
fn force_merge(ctx: &Ctx, max_segments: i64, expunge: bool, flush: bool) -> EsResult<()> {
    for idx in open_targets(ctx)? {
        if let Some(e) = ctx.cluster.engine.loaded(&idx.uuid) {
            for s in &e.shards {
                s.refresh()?;
                let max = if max_segments > 0 { Some(max_segments as usize) } else { None };
                // Off the reactor: the merge runs for minutes, and waits for the node's
                // forced-merge slot first (another tenant's merge may hold it).
                let merge = || s.shard.force_merge(max, expunge);
                let r = if crate::rest::can_block_in_place() { tokio::task::block_in_place(merge) } else { merge() };
                r.map_err(crate::engine::convert::index_error)?;
                s.publish()?;
                if flush {
                    s.shard.flush().map_err(crate::engine::convert::index_error)?;
                    if let Some(log) = &s.log {
                        log.flush_requested();
                    }
                }
            }
        }
    }
    Ok(())
}

/// `_refresh`, `_flush`, `_forcemerge`: the `_shards` summary of the request's open indices.
pub fn broadcast(ctx: &Ctx) -> EsResult<Reply> {
    Reply::ok(broadcast_value(ctx, false)?)
}

/// The `_shards` summary of a broadcast over the request's open indices (`primary_only`:
/// OpenSearch's force merge of primaries only).
fn broadcast_value(ctx: &Ctx, primary_only: bool) -> EsResult<Value> {
    let st = ctx.state();
    let names = resolve_indices(ctx, IndicesOptions::STRICT_EXPAND_OPEN)?;
    let mut total = 0u64;
    let mut ok = 0u64;
    for n in &names {
        let idx = &st.metadata.indices[n];
        if idx.is_closed() {
            continue;
        }
        let copies = if primary_only { 1 } else { 1 + idx.number_of_replicas() as u64 };
        total += idx.number_of_shards() as u64 * copies;
        ok += idx.number_of_shards() as u64;
    }
    Ok(obj! { "_shards" => obj! { "total" => total, "successful" => ok, "failed" => 0 } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_shards_like_elasticsearch() {
        assert_eq!(routing_num_shards(1), 1024);
        assert_eq!(routing_num_shards(2), 1024);
        assert_eq!(routing_num_shards(3), 768);
        assert_eq!(routing_num_shards(5), 640);
        assert_eq!(routing_num_shards(1024), 2048);
    }
}
