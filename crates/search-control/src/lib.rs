//! roll search control plane: the `/v1/search` API for the dashboard and the CLI.
//!
//! Clusters are served by a multi-tenant [`search_server::Node`]: loaded from object storage on
//! their first request, unloaded when idle. This crate owns what exists (SQLite,
//! [`store`]), credentials, branches (instant, or at a point in time), the request console,
//! metering ([`meter`]) and the cost estimate against Elastic Cloud and Amazon OpenSearch
//! Service ([`pricing`]). See `docs/search/architecture.md` and `docs/search/contracts.md`.
//!
//! ```ignore
//! let control = Control::new(SearchConfig::local(home), objects).await?;
//! search_server::serve(listener, control.node.clone(), ListenOptions::default());   // the ES REST port
//! let router = search_control::api::router(control.clone());                       // /v1/search on the API port
//! // on exit:
//! control.shutdown().await?;
//! ```

pub mod alerts;
pub mod analytics;
pub mod evaluate;
pub mod follows;
pub mod judgments;
pub mod api;
pub mod audit;
mod claims;
pub use claims::Clock;
pub mod cluster;
pub mod control;
pub mod exports;
pub mod meter;
pub mod migrate;
pub mod openmetrics;
pub mod pricing;
pub mod remotes;
pub mod roll_postgres;
pub mod reseal;
pub mod saas;
pub mod saved;
pub mod secret_refs;
pub mod sites;
pub mod spend;
pub mod store;
pub mod streams;
pub mod suggestions;
mod wake;

pub use control::{ClusterOptions, ConsoleAnswer, ConsoleRequest, ConsoleResponse, Control, ControlError, Defaults, SearchConfig, SqlCatalog};
pub use pricing::{Cost, Pricing};
pub use search_es::seal::Sealer;
/// Node setting that lets `s3` snapshot repositories reach private addresses (local development).
pub use search_es::api::snapshots::S3_ALLOW_PRIVATE;
/// Node setting: the most one cluster's `request` breaker may allow, whatever its tenant sets.
pub use search_es::breaker::REQUEST_MAX_LIMIT as SEARCH_REQUEST_MAX_LIMIT;
/// Checks a [`SEARCH_REQUEST_MAX_LIMIT`] value (`25%`, `512mb`, `-1`).
pub use search_es::breaker::request_max_limit;
/// Node setting that lets connectors reach databases and buckets at private addresses (local
/// development).
pub use search_es::xpack::entsearch::sync::ALLOW_PRIVATE as CONNECTORS_ALLOW_PRIVATE;
/// Node setting that lets inference endpoints reach private addresses (local development, tests).
pub use search_es::xpack::inference::http::ALLOW_PRIVATE as INFERENCE_ALLOW_PRIVATE;
pub use search_es::xpack::inference::semantic::UNEMBEDDED_HEADER;
/// The settings an inference service marks sensitive (its credentials), for rolld's endpoints whose
/// key is a roll secret.
pub use search_es::xpack::inference::services::sensitive_settings as inference_sensitive_settings;
pub use search_es::api::remote::ALLOW_PRIVATE as REINDEX_ALLOW_PRIVATE;
pub use search_es::api::remote::MAX_DURATION as REINDEX_MAX_DURATION;
/// Node setting: the URL roll calls for every Algolia application (tests; an operator's proxy).
pub use saas::ALGOLIA_URL as MIGRATE_ALGOLIA_URL;
/// Node settings naming the addresses and names no outbound call reaches (reindex from remote,
/// migration, connectors, inference, watches, snapshot repositories: [`search_es::egress`]).
pub use search_es::egress::{DENY_ADDRESSES as EGRESS_DENY_ADDRESSES, DENY_NAMES as EGRESS_DENY_NAMES};
pub use search_es::xpack::entsearch::sync::crawler::FLEET_NAMES as CRAWLER_FLEET_NAMES;

/// Whether `n` is an address or network the egress deny list takes.
pub fn egress_deny_net_ok(n: &str) -> bool {
    search_es::egress::Net::parse(n).is_some()
}

/// Checks a time value given to a flag (`24h`, `90m`), as Elasticsearch parses one.
pub fn check_time_value(v: &str, flag: &str) -> anyhow::Result<()> {
    search_es::units::TimeValue::parse(v, flag).map(|_| ()).map_err(|e| anyhow::anyhow!("{flag}: {}", e.reason()))
}
/// The node setting capping one search's time (`roll.search.max_time`).
pub use search_es::search::MAX_TIME as SEARCH_MAX_TIME;
