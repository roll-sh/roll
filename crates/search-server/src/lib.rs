//! roll search node: HTTP listener, tenants, auth, wake-on-request, idle unload, TLS.
//!
//! - [`allow`]: a cluster's IP allowlist, checked before authentication, and how a listener
//!   decides a request's client address (PROXY protocol, a trusted proxy's header).
//! - [`cors`]: which web pages may call a cluster (`http.cors.*` per cluster), and
//!   [`browser`]: the rate limits of the keys those pages ship.
//! - [`node::Node`] holds the loaded clusters: it authenticates and routes requests
//!   ([`auth`]), wakes clusters from their [`catalog::StoreProvider`], enforces per-cluster
//!   limits and unloads idle clusters.
//! - [`http`] is the hyper HTTP/1.1 listener (keep-alive, pipelining, TLS with SNI routing,
//!   PROXY protocol, gzip); `http_head` answers malformed first request heads as Netty does.
//! - [`grpc`]: OTLP over gRPC on the same port (HTTP/2), a transport onto the OTLP/HTTP intake.
//! - [`store::ObjectStores`] keeps clusters on object storage through `search-store`: metadata
//!   as cluster states, shards through [`persist`] (WAL cut records, segments, manifests).
//!   [`catalog::MemoryStores`] keeps everything in memory.
//! - [`embed`]: the node's embedding pool (multilingual-e5-small for every cluster's E5
//!   inference endpoints): fair shares, caps, CPU metering, lazy load and idle drop.
//! - [`lease`]: cluster ownership for several nodes on one bucket (epochs fence deposed nodes).
//! - [`audit`]: each cluster's security audit log, kept next to its data.
//! - [`limits`]: per-tenant rate and byte budgets and the node-wide fair scheduler.
//! - [`passwords`]: what checking an unknown caller's password may cost.
//! - [`meta_guard`]: cluster states are saved only if they load again (no unwakeable clusters).
//! - [`process`]: allocator and kernel tuning so idle nodes stay small (`tune_memory`).
//! - `search-dev` (`src/bin`) serves one cluster without authentication for local use and the
//!   YAML test runner.
//!
//! See `docs/search/architecture.md` and `docs/search/contracts.md`.

pub mod allow;
pub mod audit;
pub mod auth;
pub mod browser;
pub mod catalog;
pub mod cors;
pub mod embed;
pub mod grpc;
pub mod http;
mod http_head;
pub mod lease;
pub mod limits;
pub mod meta_guard;
pub mod metrics;
pub mod net;
pub mod node;
pub mod passwords;
pub mod persist;
pub mod process;
pub mod store;

pub use allow::{ClientAddresses, IpAllowlist, Origin};
pub use catalog::{Catalog, ClusterSpec, Credential, MemoryStores, StaticCatalog, StoreProvider, secret_hash};
pub use http::{ListenOptions, Shutdown, serve, serve_until, spawn};
pub use lease::{Leases, MemoryLeases, Owner};
pub use node::{HANDED_OVER, Lineages, LifecycleHooks, Node, NodeConfig, Observed, Usage};
pub use store::ObjectStores;
