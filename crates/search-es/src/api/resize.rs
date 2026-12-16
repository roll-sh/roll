//! `_shrink`, `_split` and `_clone`: a new index created from an existing, write-blocked one
//! with a different number of shards (`TransportResizeAction`,
//! `MetadataCreateIndexService.prepareResizeIndexSettings`).
//!
//! The target takes the source's mapping and (copyable) settings, the request's settings and
//! aliases on top, and the source's routing shard count (so documents keep routing to the
//! right shard after a split or shrink). Validation and error texts follow Elasticsearch: the
//! source must be write-blocked, shard counts must divide (or multiply) cleanly, and some
//! settings can't change. The documents of the source are the engine's to copy: on a node this
//! is a segment-level copy (clone), or a filtered copy per target shard (split/shrink).

use super::indices::routing_num_shards;
use crate::error::{EsError, EsResult};
use crate::json::locate::key_location;
use crate::meta::blocks::{self, Level};
use crate::meta::index_settings;
use crate::meta::names::{self, random_uuid};
use crate::meta::resolve::resolve_date_math;
use crate::meta::settings::Settings;
use crate::meta::{AliasMeta, ClusterState, IndexMeta, IndexState};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::units::ByteSize;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ResizeType {
    Shrink,
    Split,
    Clone,
}

/// Settings a resize never copies from the source (they describe the source itself, or are
/// set anew).
const NOT_COPIED: &[&str] = &[
    "index.number_of_shards",
    "index.number_of_replicas",
    "index.uuid",
    "index.creation_date",
    "index.provided_name",
    "index.version.created",
    "index.routing_partition_size",
    "index.verified_before_close",
    "index.resize.source.name",
    "index.resize.source.uuid",
    "index.number_of_routing_shards",
];

/// Settings a resize can't change (`UNMODIFIABLE_SETTINGS_DURING_RESIZE`).
const UNMODIFIABLE: &[&str] = &[
    "index.mode",
    "index.mapping.source.mode",
    "index.recovery.use_synthetic_source",
    "index.sort.field",
    "index.sort.order",
    "index.sort.mode",
    "index.sort.missing",
];

struct ResizeRequest {
    settings: Settings,
    aliases: Vec<(String, AliasMeta)>,
    max_primary_shard_size: Option<ByteSize>,
}

fn parse(ctx: &Ctx) -> EsResult<ResizeRequest> {
    let mut r = ResizeRequest { settings: Settings::new(), aliases: Vec::new(), max_primary_shard_size: None };
    let Some(body) = ctx.body_map()? else { return Ok(r) };
    let raw = ctx.raw_json();
    for (k, v) in &body {
        match k.as_str() {
            "settings" => {
                r.settings = Settings::from_json(v)?;
                r.settings.normalize_prefix("index.");
            }
            "aliases" => r.aliases = crate::meta::aliases::parse_aliases(v)?,
            // OpenSearch names the shrink's per-shard bound `max_shard_size`.
            "max_shard_size" if crate::opensearch::active() => r.max_primary_shard_size = Some(ByteSize::parse(&v.to_es_string(), "max_shard_size")?),
            "max_primary_shard_size" if !crate::opensearch::active() => {
                r.max_primary_shard_size = Some(ByteSize::parse(&v.to_es_string(), "max_primary_shard_size")?)
            }
            other => {
                let (l, c) = raw.and_then(|b| key_location(b, &[], other)).unwrap_or((1, 1));
                return Err(EsError::x_content_parse(l, c, format!("[resize_request] unknown field [{other}]")));
            }
        }
    }
    Ok(r)
}

/// `IndexMetadata.getRoutingFactor`.
fn routing_factor(source: u32, target: u32) -> EsResult<u32> {
    if source < target {
        let f = target / source;
        if f * source != target || f <= 1 {
            return Err(EsError::illegal_argument(format!("the number of source shards [{source}] must be a factor of [{target}]")));
        }
        Ok(f)
    } else if source > target {
        let f = source / target;
        if f * target != source || f <= 1 {
            return Err(EsError::illegal_argument(format!("the number of source shards [{source}] must be a multiple of [{target}]")));
        }
        Ok(f)
    } else {
        Ok(1)
    }
}

/// Creates the resized index in `st`.
fn resize(st: &mut ClusterState, kind: ResizeType, source: &str, target: &str, req: ResizeRequest, now_ms: i64) -> EsResult<()> {
    let src = st.metadata.indices.get(source).cloned().ok_or_else(|| EsError::index_not_found_bare(source))?;
    // `TransportResizeAction`: time series indices can't split (the message names the source).
    if kind == ResizeType::Split && crate::engine::tsdb::is_time_series(&src) {
        return Err(EsError::illegal_argument(format!("index-split is not supported because the destination index [{source}] is in time_series mode")));
    }
    let source_shards = src.number_of_shards();
    let requested: Option<u32> = match req.settings.get("index.number_of_shards") {
        Some(v) => Some(v.parse().map_err(|_| EsError::illegal_argument(format!("Failed to parse value [{v}] for setting [index.number_of_shards]")))?),
        None => None,
    };
    let target_shards = match kind {
        ResizeType::Shrink => match (requested, &req.max_primary_shard_size) {
            (Some(_), Some(_)) => return Err(EsError::illegal_argument("Cannot set both index.number_of_shards and max_primary_shard_size for the target index")),
            (Some(n), None) => n,
            // The source's store size decides the count; an empty store fits in one shard.
            (None, Some(_)) | (None, None) => 1,
        },
        ResizeType::Split => requested.unwrap_or(source_shards),
        ResizeType::Clone => requested.unwrap_or(source_shards),
    };
    // `TransportResizeAction.prepareCreateIndexRequest` picks the source shards of every target
    // shard (`IndexMetadata.select*Shard`) before any other check.
    match kind {
        ResizeType::Shrink => {
            if source_shards < target_shards {
                return Err(EsError::illegal_argument(format!(
                    "the number of target shards [{target_shards}] must be less that the number of source shards [{source_shards}]"
                )));
            }
            routing_factor(source_shards, target_shards)?;
        }
        ResizeType::Split => {
            routing_factor(source_shards, target_shards)?;
            if source_shards > target_shards {
                return Err(EsError::illegal_argument(format!(
                    "the number of source shards [{source_shards}] must be less that the number of target shards [{target_shards}]"
                )));
            }
            let routing = if source_shards == 1 { target_shards } else { src.routing_num_shards };
            if routing % target_shards != 0 {
                return Err(EsError::illegal_state(format!(
                    "the number of routing shards [{routing}] must be a multiple of the target shards [{target_shards}]"
                )));
            }
        }
        ResizeType::Clone => {
            if source_shards != target_shards {
                return Err(EsError::illegal_argument(format!(
                    "the number of target shards ({target_shards}) must be the same as the number of  source shards ( {source_shards})"
                )));
            }
        }
    }
    if req.settings.contains("index.routing_partition_size") {
        return Err(EsError::illegal_argument("cannot provide a routing partition size value when resizing an index"));
    }
    if req.settings.contains("index.number_of_routing_shards") && !(kind == ResizeType::Split && source_shards == 1) {
        return Err(EsError::illegal_argument("cannot provide index.number_of_routing_shards on resize"));
    }
    if src.settings.get("index.soft_deletes.enabled") != Some("false") && req.settings.get("index.soft_deletes.enabled") == Some("false") {
        return Err(EsError::illegal_argument("Can't disable [index.soft_deletes.enabled] setting on resize"));
    }
    names::validate_index_name(target)?;
    if crate::xpack::esql::is_view(st, target) {
        return Err(EsError::invalid_index_name(target, "already exists as an ESQL view"));
    }
    // `validateResize`.
    if let Some(existing) = st.metadata.indices.get(target) {
        return Err(EsError::index_already_exists(target, &existing.uuid));
    }
    if let Some(ds) = st.metadata.data_stream_of(source)
        && ds.write_index() == Some(source)
    {
        return Err(EsError::illegal_argument(format!("cannot resize the write index [{source}] for data stream [{}]", ds.name)));
    }
    // A store is the Workbench's alone: a copy would be a store under a name of the caller's.
    if src.settings.get(crate::opensearch::srw::STORE).is_some() {
        return Err(EsError::illegal_argument(format!("[{source}] is a Search Relevance Workbench store: it can't be resized")));
    }
    if blocks::check([src.as_ref()], Level::Write).is_ok() {
        return Err(EsError::illegal_state(format!("index {source} must be read-only to resize index. use \"index.blocks.write=true\"")));
    }
    // `validateShrinkIndex`, after `validateResize`.
    if kind == ResizeType::Shrink && source_shards == 1 {
        return Err(EsError::illegal_argument("can't shrink an index with only one shard"));
    }
    for s in UNMODIFIABLE {
        if req.settings.get_value(s).is_some_and(|v| *v != crate::meta::settings::SettingValue::Null) {
            return Err(EsError::illegal_argument(format!("can't change setting [{s}] during resize")));
        }
    }
    // Settings: the source's copyable ones, then the request's.
    let mut settings = Settings::new();
    for (k, v) in src.settings.iter() {
        if !NOT_COPIED.contains(&k.as_str()) && !k.starts_with("index.routing.allocation.initial_recovery.") {
            settings.insert(k.clone(), v.clone());
        }
    }
    settings.overlay_keeping_nulls(&req.settings);
    index_settings::validate_user_settings_in(st.dialect, &req.settings, true)?;
    settings.set("index.number_of_shards", target_shards.to_string());
    if !settings.contains("index.number_of_replicas") {
        settings.set("index.number_of_replicas", "1");
    }
    let routing_shards = if source_shards == 1 {
        match req.settings.get("index.number_of_routing_shards").and_then(|v| v.parse::<u32>().ok()) {
            Some(r) => r,
            None => routing_num_shards(target_shards),
        }
    } else {
        src.routing_num_shards
    };
    settings.remove("index.number_of_routing_shards");
    let uuid = random_uuid();
    settings.set("index.routing_partition_size", src.settings.get("index.routing_partition_size").unwrap_or("1"));
    settings.set("index.provided_name", target);
    settings.set("index.creation_date", now_ms.to_string());
    settings.set("index.uuid", uuid.clone());
    settings.set("index.version.created", src.settings.get("index.version.created").unwrap_or(crate::version::INDEX_VERSION_ID));
    crate::meta::auto_expand::apply(&mut settings);
    crate::analysis::validate_settings(&settings, Some(target))?;
    let mut aliases = BTreeMap::new();
    for (k, v) in req.aliases {
        let k = resolve_date_math(&k, now_ms)?;
        names::validate_alias_name(&k)?;
        aliases.insert(k, v);
    }
    // Primary terms start above every term the source shards had.
    let term = src.primary_terms.iter().copied().max().unwrap_or(1) + 1;
    let idx = IndexMeta {
        name: target.to_string(),
        uuid,
        state: IndexState::Open,
        settings,
        mapping: src.mapping.clone(),
        aliases,
        version: 1,
        mapping_version: 1,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: routing_shards,
        primary_terms: vec![term; target_shards as usize],
        system: src.system,
        recovery_source: None,
        rollover_info: Default::default(),
        // The copy has the source's mapping, so it has what a restricted writer typed of it.
        typed_by_restricted: src.typed_by_restricted.clone(),
        dialect: src.dialect,
    };
    crate::meta::shard_limit::check_putting(st, target, &idx.settings)?;
    st.metadata.indices.insert(target.to_string(), Arc::new(idx));
    st.check_write_indices()?;
    st.check_hidden_aliases()?;
    st.check_unique_names()?;
    Ok(())
}

pub async fn handle(ctx: &Ctx<'_>, kind: ResizeType) -> EsResult<Reply> {
    if ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch && ctx.has_query("copy_settings") && !ctx.bool_param("copy_settings", true)? {
        return Err(EsError::illegal_argument("parameter [copy_settings] can not be explicitly set to [false]"));
    }
    ctx.validate_timeouts()?;
    let req = parse(ctx)?;
    if ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch {
        return handle_opensearch(ctx, kind, req).await;
    }
    // `ResizeRequest.validate`.
    let mut errors = Vec::new();
    if req.settings.keys().any(|k| k.starts_with("index.sort.")) {
        errors.push("can't override index sort when resizing an index".to_string());
    }
    if kind == ResizeType::Split && !req.settings.contains("index.number_of_shards") {
        errors.push("index.number_of_shards is required for split operations".to_string());
    }
    if req.max_primary_shard_size.is_some_and(|b| b.bytes() <= 0) {
        errors.push("max_primary_shard_size must be greater than 0".to_string());
    }
    if !errors.is_empty() {
        return Err(EsError::action_request_validation(&errors));
    }
    let now = ctx.now_ms;
    let source = resolve_date_math(ctx.path_param("index").unwrap_or_default(), now)?;
    let target = resolve_date_math(ctx.path_param("target").unwrap_or_default(), now)?;
    crate::xpack::security::check_resize(ctx, &source, &target)?;
    let mut req = req;
    let (auth, aliases) = crate::api::indices::authorized_aliases(ctx, &mut req.aliases)?;
    let t = target.clone();
    let src_name = source.clone();
    ctx.cluster
        .update(move |st| {
            auth.check_new(st, &t, &aliases)?;
            resize(st, kind, &source, &t, req, now)
        })
        .await?;
    // The target starts with the source's documents (Elasticsearch hard-links its segments).
    let st = ctx.state();
    if let (Some(s), Some(d)) = (st.metadata.indices.get(&src_name).cloned(), st.metadata.indices.get(&target).cloned()) {
        crate::write::copy_index(ctx.cluster, &s, &d)?;
    }
    Reply::ok(obj! { "acknowledged" => true, "shards_acknowledged" => true, "index" => target })
}

/// OpenSearch's resize: its own validation (`max_shard_size`, target blocks that would leave
/// the new shards unassigned) and `wait_for_completion=false`, which runs the resize as an
/// `indices:admin/resize` task whose outcome `_tasks` keeps.
async fn handle_opensearch(ctx: &Ctx<'_>, kind: ResizeType, mut req: ResizeRequest) -> EsResult<Reply> {
    let now = ctx.now_ms;
    let source = resolve_date_math(ctx.path_param("index").unwrap_or_default(), now)?;
    let target = resolve_date_math(ctx.path_param("target").unwrap_or_default(), now)?;
    crate::xpack::security::check_resize(ctx, &source, &target)?;
    let mut errors = Vec::new();
    if req.settings.keys().any(|k| k.starts_with("index.sort.")) {
        errors.push("can't override index sort when resizing an index".to_string());
    }
    if req.settings.contains("index.routing_partition_size") {
        errors.push("cannot provide a routing partition size value when resizing an index".to_string());
    }
    if kind == ResizeType::Split && !req.settings.contains("index.number_of_shards") {
        errors.push("index.number_of_shards is required for split operations".to_string());
    }
    if kind != ResizeType::Shrink && req.max_primary_shard_size.is_some() {
        errors.push("Unsupported parameter [max_shard_size]".to_string());
    }
    if kind == ResizeType::Shrink && req.settings.contains("index.number_of_shards") && req.max_primary_shard_size.is_some() {
        errors.push("Cannot set max_shard_size and index.number_of_shards at the same time!".to_string());
    }
    if req.max_primary_shard_size.is_some_and(|b| b.bytes() <= 0) {
        errors.push("max_shard_size must be greater than 0".to_string());
    }
    for block in ["read_only", "metadata"] {
        if req.settings.get(&format!("index.blocks.{block}")) == Some("true") {
            errors.push(format!(
                "target index [{target}] will be blocked by [index.blocks.{block}=true], this will disable metadata writes and cause the shards to be unassigned"
            ));
        }
    }
    if !errors.is_empty() {
        return Err(EsError::action_request_validation(&errors));
    }
    // `TransportResizeAction`: blocks the target would inherit from the source.
    if let Some(src) = ctx.state().metadata.indices.get(&source) {
        for block in ["read_only", "metadata"] {
            let key = format!("index.blocks.{block}");
            if !req.settings.contains(&key) && src.settings.get(&key) == Some("true") {
                return Err(EsError::illegal_argument(format!(
                    "target index [{target}] will be blocked by [{key}=true] which is copied from the source index [{source}], this will disable metadata writes and cause the shards to be unassigned"
                )));
            }
        }
    }
    let wait = ctx.bool_param("wait_for_completion", true)?;
    if ctx.has_query("task_execution_timeout") {
        ctx.time_param("task_execution_timeout", crate::units::TimeValue::hours(1))?;
    }
    let (auth, aliases) = crate::api::indices::authorized_aliases(ctx, &mut req.aliases)?;
    let run = async {
        let (t, src_name) = (target.clone(), source.clone());
        ctx.cluster
            .update(move |st| {
                auth.check_new(st, &t, &aliases)?;
                resize(st, kind, &source, &t, req, now)
            })
            .await?;
        let st = ctx.state();
        if let (Some(s), Some(d)) = (st.metadata.indices.get(&src_name).cloned(), st.metadata.indices.get(&target).cloned()) {
            crate::write::copy_index(ctx.cluster, &s, &d)?;
        }
        Ok(obj! { "acknowledged" => true, "shards_acknowledged" => true, "index" => target.clone() })
    };
    if wait {
        return Reply::ok(run.await?);
    }
    let verb = match kind {
        ResizeType::Shrink => "shrink",
        ResizeType::Split => "split",
        ResizeType::Clone => "clone",
    };
    let description = format!("{verb} from [{}] to [{}]", ctx.path_param("index").unwrap_or_default(), ctx.path_param("target").unwrap_or_default());
    let headers = ctx.request.header("x-opaque-id").map(|v| vec![("X-Opaque-Id".to_string(), v.to_string())]).unwrap_or_default();
    let guard = ctx.cluster.tasks.start_stored("indices:admin/resize", &description, headers);
    let outcome = run.await;
    let id = ctx.cluster.tasks.finish(guard, outcome);
    Reply::ok(obj! { "task" => format!("{}:{id}", ctx.cluster.node.id) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_factors() {
        assert_eq!(routing_factor(4, 2).unwrap(), 2);
        assert_eq!(routing_factor(2, 8).unwrap(), 4);
        assert_eq!(routing_factor(3, 3).unwrap(), 1);
        assert_eq!(routing_factor(4, 3).unwrap_err().reason(), "the number of source shards [4] must be a multiple of [3]");
        assert_eq!(routing_factor(4, 6).unwrap_err().reason(), "the number of source shards [4] must be a factor of [6]");
    }
}
