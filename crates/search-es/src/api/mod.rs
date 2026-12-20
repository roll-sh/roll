//! API handlers, one module per family, and the dispatch from [`Api`] to them.
//!
//! Every API of the spec routes somewhere: the ones roll search implements run their handler,
//! the rest answer `unsupported_operation_exception` naming the API, so clients get a clear
//! error instead of a 404-style "no handler".

pub mod aliases;
pub mod analyze;
pub mod bulk;
mod bulk_ahead;
pub mod by_query;
pub mod by_query_request;
pub mod remote;
pub mod remote_page;
pub mod cat;
mod cat_columns;
mod cat_columns_os;
pub mod cluster;
pub mod data_stream_lifecycle;
pub mod data_streams;
pub mod desired_nodes;
pub mod disk_usage;
pub mod document;
pub mod field_caps;
pub mod geoip;
pub mod health;
pub mod indices;
pub mod ingest;
pub mod misc;
pub mod nodes;
pub mod rank_eval;
pub mod reroute;
pub mod resize;
pub mod rollover;
pub mod root;
pub mod scripts;
pub mod shards;
pub mod snapshots;
pub mod synonyms;
pub mod tasks;
pub mod templates;
pub mod update;

use crate::error::{EsError, EsResult};
use crate::meta::resolve::{self, IndicesOptions};
use crate::rest::{Ctx, Reply};
use crate::routes::Api;

/// Query parameters a handler reads that the spec doesn't list.
pub fn extra_params(api: Api) -> &'static [&'static str] {
    match api {
        Api::IndicesCreate => &["include_type_name"],
        Api::IndicesPutSettings => &["reopen"],
        Api::IndicesGetMapping | Api::IndicesGet | Api::IndicesGetSettings => &["include_type_name"],
        Api::IngestProcessorGrok => &["s", "ecs_compatibility"],
        // Read only to be rejected with a pointer to `dest.pipeline` (`RestReindexAction`).
        Api::Reindex => &["pipeline"],
        // Read only to be rejected (`RestUpdateAction`: versioning is not for updates).
        Api::Update => &["version", "version_type"],
        // Read only to be rejected (`RestSubmitAsyncSearchAction` parses it like `_search`).
        Api::AsyncSearchSubmit => &["scroll"],
        // `RestGetSourceAction` reads it though the spec leaves it out.
        Api::GetSource | Api::ExistsSource => &["_source_exclude_vectors"],
        Api::CatTasks => &["ts", "pri", "size", "detailed"],
        // roll's: an unfollow of a follower held by an operation it can't apply drops it.
        Api::CcrUnfollow => &["drop_held_operations"],
        // `RestIndicesAction` and `RestCatRecoveryAction` read `IndicesOptions.fromRequest`
        // though the spec leaves its parameters out (`local` only on indices).
        Api::CatIndices => &["ts", "pri", "size", "ignore_unavailable", "allow_no_indices", "ignore_throttled", "local"],
        Api::CatRecovery => &["ts", "pri", "size", "ignore_unavailable", "allow_no_indices", "ignore_throttled", "expand_wildcards"],
        // `RestCountAction` (cat) reads a query as `_count` does (`urlParamsToQueryBuilder`),
        // though the spec leaves its parameters out.
        Api::CatCount => &["ts", "pri", "size", "q", "df", "analyzer", "analyze_wildcard", "lenient", "default_operator"],
        a if a.name().starts_with("cat.") => &["ts", "pri", "size"],
        _ => &[],
    }
}

/// A running API handler ([`dispatch`]).
pub type Handler<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = EsResult<Reply>> + Send + 'a>>;

/// One arm of a dispatch table: `make` makes the handler's future in this function's frame, which
/// holds only that arm's.
pub(crate) fn handler<'a, F: std::future::Future<Output = EsResult<Reply>> + Send + 'a>(make: impl FnOnce() -> F) -> Handler<'a> {
    Box::pin(make())
}

/// The handler of every implemented API. [`dispatch`] runs them and [`implemented`] (which
/// `_capabilities` reports) is generated from the same table, so they can't drift apart.
///
/// The table only picks the handler: each arm makes its handler's future in a function of its
/// own ([`handler`]) and returns it boxed, and it runs after the table has returned. As one
/// `async fn` matching on the API, an unoptimized build's poll frame held every arm's
/// temporaries at once (378 KiB here, 408 KiB for the x-pack table), and an internal call (an
/// SLM run writing its history) stacked those frames again under its own, past a worker's 2 MiB
/// stack.
macro_rules! handlers {
    ($ctx:ident; $( $($api:ident)|+ => $e:expr, )*) => {
        pub fn dispatch<'a>($ctx: &'a Ctx<'_>) -> Handler<'a> {
            match $ctx.api {
                $( $(Api::$api)|+ => handler(move || async move { $e }), )*
                // The x-pack APIs have their own table (`crate::xpack`).
                other if crate::xpack::implemented(other) => crate::xpack::dispatch($ctx),
                // The APIs only the opensearch dialect has (`crate::opensearch`).
                other if crate::opensearch::implemented(other) => Box::pin(crate::opensearch::dispatch($ctx)),
                other => Box::pin(std::future::ready(Err(EsError::not_implemented(other.name())))),
            }
        }

        /// Whether roll implements an API (the others answer `unsupported_operation_exception`).
        pub fn implemented(api: Api) -> bool {
            matches!(api, $( $(Api::$api)|+ )|*) || crate::xpack::implemented(api) || crate::opensearch::implemented(api)
        }
    };
}

handlers! { ctx;

    Info => root::info(ctx),

    Index => document::index(ctx, false).await,
    Create => document::index(ctx, true).await,
    Delete => document::delete(ctx).await,
    Get => document::get(ctx, false),
    Exists => document::get(ctx, true),
    GetSource => document::get_source(ctx, false),
    ExistsSource => document::get_source(ctx, true),
    Mget => document::mget(ctx),
    Update => update::update(ctx).await,
    Bulk => bulk::bulk(ctx).await,
    DeleteByQuery => by_query::delete_by_query(ctx).await,
    UpdateByQuery => by_query::update_by_query(ctx).await,
    Reindex => by_query::reindex(ctx).await,
    DeleteByQueryRethrottle | UpdateByQueryRethrottle | ReindexRethrottle => by_query::rethrottle(ctx),
    Search => crate::search::search(ctx).await,
    IndicesDiskUsage => disk_usage::disk_usage(ctx),
    IndicesFieldUsageStats => disk_usage::field_usage_stats(ctx),
    RankEval => rank_eval::rank_eval(ctx),
    KnnSearch => crate::search::knn::knn_search(ctx).await,
    Count => Box::pin(crate::search::count_route(ctx)).await,
    Msearch => crate::search::msearch(ctx).await,
    Explain => crate::search::explain(ctx),
    IndicesValidateQuery => crate::search::misc::validate_query(ctx),
    ScriptsPainlessExecute => crate::search::painless_execute::execute(ctx),
    RenderSearchTemplate => crate::search::misc::render_template_api(ctx),
    SearchTemplate => crate::search::misc::search_template(ctx).await,
    MsearchTemplate => crate::search::misc::msearch_template(ctx).await,
    Termvectors => crate::search::misc::termvectors(ctx),
    Mtermvectors => crate::search::misc::mtermvectors(ctx),
    // Boxed: those over linked remote clusters fan out to them.
    Scroll => Box::pin(crate::remote::contexts::scroll(ctx)).await,
    ClearScroll => Box::pin(crate::remote::contexts::clear_scroll(ctx)).await,
    OpenPointInTime => Box::pin(crate::remote::contexts::open_pit(ctx)).await,
    ClosePointInTime => Box::pin(crate::remote::contexts::close_pit(ctx)).await,
    Ping => root::ping(ctx),
    Capabilities => root::capabilities(ctx),

    IndicesCreate => indices::create(ctx).await,
    IndicesDelete => indices::delete(ctx).await,
    // Elasticsearch answers these HEAD APIs with the matching GET's response (body dropped).
    IndicesExists => indices::get(ctx),
    IndicesGet => indices::get(ctx),
    IndicesGetMapping => indices::get_mapping(ctx),
    IndicesPutMapping => indices::put_mapping(ctx).await,
    IndicesGetFieldMapping => indices::get_field_mapping(ctx),
    IndicesGetSettings => indices::get_settings(ctx),
    IndicesPutSettings => indices::put_settings(ctx).await,
    IndicesOpen => indices::open(ctx).await,
    IndicesClose => indices::close(ctx).await,
    IndicesAddBlock => indices::add_block(ctx).await,
    IndicesRemoveBlock => indices::remove_block(ctx).await,
    IndicesStats => indices::stats(ctx),
    // Boxed: they may fan out to linked remote clusters, and the request path's stack is tight.
    IndicesResolveIndex => Box::pin(indices::resolve_index(ctx)).await,
    IndicesRefresh => indices::refresh(ctx),
    IndicesFlush => indices::flush(ctx),
    IndicesForcemerge => indices::forcemerge(ctx),

    IndicesAnalyze => analyze::analyze(ctx),
    FieldCaps => Box::pin(field_caps::field_caps(ctx)).await,

    SearchShards => shards::search_shards(ctx),
    IndicesShardStores => shards::shard_stores(ctx),
    IndicesSegments => shards::segments(ctx),
    NodesReloadSecureSettings => shards::reload_secure_settings(ctx),
    DanglingIndicesListDanglingIndices => shards::list_dangling(ctx),
    DanglingIndicesImportDanglingIndex | DanglingIndicesDeleteDanglingIndex => shards::import_or_delete_dangling(ctx),
    NodesGetRepositoriesMeteringInfo | NodesClearRepositoriesMeteringArchive => shards::repositories_metering(ctx),

    TasksList => tasks::list(ctx).await,
    TasksGet => tasks::get(ctx).await,
    TasksCancel => tasks::cancel(ctx),
    ReindexGet => tasks::reindex_get(ctx).await,
    ReindexList => tasks::reindex_list(ctx).await,
    ReindexCancel => tasks::reindex_cancel(ctx).await,

    IndicesGetAlias => aliases::get_alias(ctx),
    IndicesExistsAlias => aliases::get_alias(ctx),
    IndicesPutAlias => aliases::put_alias(ctx).await,
    IndicesDeleteAlias => aliases::delete_alias(ctx).await,
    IndicesUpdateAliases => aliases::update_aliases(ctx).await,

    IndicesPutIndexTemplate => templates::put_index_template(ctx).await,
    IndicesGetIndexTemplate => templates::get_index_template(ctx),
    IndicesDeleteIndexTemplate => templates::delete_index_template(ctx).await,
    IndicesExistsIndexTemplate => templates::get_index_template(ctx),
    IndicesSimulateIndexTemplate => templates::simulate_index(ctx),
    IndicesSimulateTemplate => templates::simulate_template(ctx),
    ClusterPutComponentTemplate => templates::put_component_template(ctx).await,
    ClusterGetComponentTemplate => templates::get_component_template(ctx),
    ClusterDeleteComponentTemplate => templates::delete_component_template(ctx).await,
    ClusterExistsComponentTemplate => templates::get_component_template(ctx),
    IndicesPutTemplate => templates::put_template(ctx).await,
    IndicesGetTemplate => templates::get_template(ctx),
    IndicesDeleteTemplate => templates::delete_template(ctx).await,
    IndicesExistsTemplate => templates::get_template(ctx),

    IndicesGetDataStream => data_streams::get(ctx),
    IndicesDeleteDataStream => data_streams::delete(ctx).await,
    IndicesCreateDataStream => data_streams::create(ctx).await,
    IndicesDataStreamsStats => data_streams::stats(ctx),
    IndicesMigrateToDataStream => data_streams::migrate(ctx).await,
    IndicesPromoteDataStream => data_streams::promote(ctx).await,
    IndicesModifyDataStream => data_streams::modify(ctx).await,
    IndicesGetDataLifecycle => data_streams::get_lifecycle(ctx),
    IndicesPutDataLifecycle => data_streams::put_lifecycle(ctx).await,
    IndicesDeleteDataLifecycle => data_streams::delete_lifecycle(ctx).await,
    IndicesExplainDataLifecycle => data_streams::explain_lifecycle(ctx),
    IndicesGetDataLifecycleStats => data_streams::lifecycle_stats(ctx),
    IndicesGetDataStreamOptions => data_streams::get_options(ctx),
    IndicesPutDataStreamOptions => data_streams::put_options(ctx).await,
    IndicesDeleteDataStreamOptions => data_streams::delete_options(ctx).await,
    IndicesGetDataStreamSettings => data_streams::get_settings(ctx),
    IndicesGetDataStreamMappings => data_streams::get_mappings(ctx),
    IndicesPutDataStreamSettings => data_streams::put_settings(ctx).await,
    IndicesPutDataStreamMappings => data_streams::put_mappings(ctx).await,
    IndicesRollover => rollover::rollover(ctx).await,
    IndicesShrink => resize::handle(ctx, resize::ResizeType::Shrink).await,
    IndicesSplit => resize::handle(ctx, resize::ResizeType::Split).await,
    IndicesClone => resize::handle(ctx, resize::ResizeType::Clone).await,

    ClusterHealth => cluster::health(ctx).await,
    ClusterState => match crate::xpack::ccr::authorize_leader(ctx).await {
        Some(r) => r,
        None => cluster::state(ctx),
    },
    ClusterStats => cluster::stats(ctx),
    ClusterGetSettings => cluster::get_settings(ctx),
    ClusterPutSettings => cluster::put_settings(ctx).await,
    ClusterAllocationExplain => cluster::allocation_explain(ctx),
    ClusterPendingTasks => cluster::pending_tasks(ctx),
    ClusterInfo => cluster::info(ctx),

    NodesInfo => nodes::info(ctx),
    NodesStats => nodes::stats(ctx),
    NodesUsage => nodes::usage(ctx),

    PutScript => scripts::put(ctx).await,
    GetScript => scripts::get(ctx),
    DeleteScript => scripts::delete(ctx).await,
    GetScriptLanguages => scripts::languages(ctx),
    GetScriptContext => scripts::contexts(ctx),

    IngestPutPipeline => ingest::put(ctx).await,
    IngestGetPipeline => ingest::get(ctx),
    IngestDeletePipeline => ingest::delete(ctx).await,
    IngestProcessorGrok => ingest::grok(ctx),
    IngestGeoIpStats => geoip::stats(ctx),
    IngestPutGeoipDatabase | IngestPutIpLocationDatabase => geoip::put(ctx).await,
    IngestGetGeoipDatabase | IngestGetIpLocationDatabase => geoip::get(ctx),
    IngestDeleteGeoipDatabase | IngestDeleteIpLocationDatabase => geoip::delete(ctx).await,
    IngestSimulate => {
        crate::xpack::enrich::warm(ctx.cluster).await;
        crate::ingest::pipeline::simulate(ctx)
    },
    SimulateIngest => {
        crate::xpack::enrich::warm(ctx.cluster).await;
        crate::ingest::simulate::simulate_ingest(ctx)
    },

    SynonymsPutSynonym => synonyms::put_set(ctx).await,
    SynonymsGetSynonym => synonyms::get_set(ctx),
    SynonymsDeleteSynonym => synonyms::delete_set(ctx).await,
    SynonymsGetSynonymsSets => synonyms::list_sets(ctx),
    SynonymsPutSynonymRule => synonyms::put_rule(ctx).await,
    SynonymsGetSynonymRule => synonyms::get_rule(ctx),
    SynonymsDeleteSynonymRule => synonyms::delete_rule(ctx).await,
    IndicesReloadSearchAnalyzers => synonyms::reload_search_analyzers(ctx).await,

    CatIndices => cat::indices(ctx),
    CatAliases => cat::aliases(ctx),
    CatHealth => cat::health(ctx),
    CatNodes => cat::nodes(ctx),
    CatShards => cat::shards(ctx),
    CatTemplates => cat::templates(ctx),
    CatCount => cat::count(ctx),
    CatMaster | CatClusterManager => cat::master(ctx),
    CatSegmentReplication => cat::segment_replication(ctx),
    CatAllocation => cat::allocation(ctx),
    CatHelp => cat::help(ctx),
    CatPendingTasks => cat::pending_tasks(ctx),
    CatSegments => cat::segments(ctx),
    CatRecovery => cat::recovery(ctx),
    CatThreadPool => cat::thread_pool(ctx),
    CatPlugins => cat::plugins(ctx),
    CatNodeattrs => cat::nodeattrs(ctx),
    CatFielddata => cat::fielddata(ctx),
    CatTasks => cat::tasks(ctx),
    CatComponentTemplates => cat::component_templates(ctx),
    CatCircuitBreaker => cat::circuit_breaker(ctx),
    CatRepositories => cat::repositories(ctx),
    CatSnapshots => cat::snapshots(ctx),

    IndicesClearCache => misc::clear_cache(ctx),
    IndicesRecovery => misc::recovery(ctx),
    ClusterRemoteInfo => Box::pin(misc::remote_info(ctx)).await,
    ClusterReroute => reroute::reroute(ctx),
    FeaturesGetFeatures => misc::get_features(ctx),
    FeaturesResetFeatures => misc::reset_features(ctx).await,
    ClusterPostVotingConfigExclusions => misc::post_voting_exclusions(ctx).await,
    ClusterDeleteVotingConfigExclusions => misc::delete_voting_exclusions(ctx).await,
    NodesHotThreads => misc::hot_threads(ctx),
    IndicesResolveCluster => Box::pin(misc::resolve_cluster(ctx)).await,
    SnapshotCreateRepository => snapshots::put_repository(ctx).await,
    SnapshotGetRepository => snapshots::get_repository(ctx),
    SnapshotDeleteRepository => snapshots::delete_repository(ctx).await,
    SnapshotVerifyRepository => snapshots::verify_repository(ctx).await,
    SnapshotRepositoryAnalyze => snapshots::analyze_repository(ctx).await,
    SnapshotRepositoryVerifyIntegrity => snapshots::verify_integrity(ctx).await,
    SnapshotCleanupRepository => snapshots::cleanup_repository(ctx).await,
    SnapshotCreate => snapshots::create(ctx).await,
    SnapshotGet => snapshots::get(ctx).await,
    SnapshotDelete => snapshots::delete(ctx).await,
    SnapshotStatus => snapshots::status(ctx),
    SnapshotClone => snapshots::clone(ctx).await,
    SnapshotRestore => snapshots::restore(ctx).await,

    HealthReport => health::health_report(ctx),
    InternalGetDesiredBalance => health::desired_balance(ctx),
    InternalDeleteDesiredBalance => health::reset_desired_balance(ctx),
    InternalPrevalidateNodeRemoval => health::prevalidate_node_removal(ctx),

    InternalUpdateDesiredNodes => desired_nodes::update(ctx).await,
    InternalGetDesiredNodes => desired_nodes::get_latest(ctx),
    InternalDeleteDesiredNodes => desired_nodes::delete(ctx).await,
}

/// Resolves the `{index}` path part (or all indices when absent).
pub fn resolve_indices(ctx: &Ctx, defaults: IndicesOptions) -> EsResult<Vec<String>> {
    let opts = ctx.indices_options(defaults)?;
    let exprs = ctx.param("index").map(resolve::split_expressions).unwrap_or_default();
    resolve::resolve(&ctx.state(), &exprs, &opts, ctx.now_ms)
}

/// Elasticsearch's deprecation warning for requests that reach system indices directly
/// (`IndexNameExpressionResolver.checkSystemIndexAccess`), names sorted.
pub fn warn_system_access(ctx: &Ctx, names: &[String]) {
    let st = ctx.state();
    let mut system: Vec<&str> = names.iter().filter(|n| st.metadata.indices.get(n.as_str()).is_some_and(|i| i.system)).map(String::as_str).collect();
    if system.is_empty() {
        return;
    }
    system.sort_unstable();
    ctx.warn(format!(
        "this request accesses system indices: [{}], but in a future major version, direct access to system indices will be prevented by default",
        system.join(", ")
    ));
}

/// The `{index}` expressions of the path.
pub fn index_expressions(ctx: &Ctx) -> Vec<String> {
    ctx.param("index").map(resolve::split_expressions).unwrap_or_default()
}
