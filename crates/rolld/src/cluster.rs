//! The node's cluster settings and handle (docs/cloud/README.md, "Node settings"; docs/code/cluster.md).
//!
//! Every product takes its leases from one `roll_cluster::Cluster`: the one roll code joined when
//! the node is part of a cluster, one joined here when roll code is off (`ROLL_PRODUCTS`; the
//! dynamodb backend only, since postgres keeps leases in code's database), else a node alone on
//! the in-process backend, which owns whatever it asks for. The roll code flags (`--code-cluster-secret`, `--code-node-id`,
//! `--code-advertise-url`, `--code-drain-timeout`) stay as aliases of these, so deploy/code keeps
//! working.

use clap::{Args, ValueEnum};
use roll_cluster::{Cluster, ClusterConfig, DynamoDbConfig, Memory};
use std::sync::Arc;
use std::time::Duration;

/// Where membership and leases live.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum BackendKind {
    /// One node: everything is this node's.
    Memory,
    /// roll code's Postgres (`--code-database`).
    Postgres,
    /// A DynamoDB table (`--cluster-table`).
    Dynamodb,
}

#[derive(Args, Clone)]
pub struct ClusterArgs {
    /// Where membership and leases live (default: postgres with a cluster secret, else memory).
    #[arg(id = "roll_cluster_backend", long = "cluster-backend", env = "ROLL_CLUSTER_BACKEND", value_enum)]
    pub backend: Option<BackendKind>,
    /// The DynamoDB table of the dynamodb backend.
    #[arg(id = "roll_cluster_table", long = "cluster-table", env = "ROLL_CLUSTER_TABLE", default_value = "roll-cluster")]
    pub table: String,
    /// Another DynamoDB endpoint (DynamoDB Local); default is AWS in `AWS_REGION`.
    #[arg(id = "roll_cluster_dynamodb_endpoint", long = "cluster-dynamodb-endpoint", env = "ROLL_CLUSTER_DYNAMODB_ENDPOINT")]
    pub dynamodb_endpoint: Option<String>,
    /// Join a cluster: the secret every node signs internal hops with (at least 16 bytes, the
    /// same on every node). `--code-cluster-secret` is an alias.
    #[arg(id = "roll_cluster_secret", long = "cluster-secret", env = "ROLL_CLUSTER_SECRET", hide_env_values = true)]
    pub secret: Option<String>,
    /// This node's id (default: random per process). A restarted process with the same id waits
    /// until the previous one looks dead. `--code-node-id` is an alias.
    #[arg(id = "roll_cluster_node_id", long = "node-id", env = "ROLL_NODE_ID")]
    pub node_id: Option<String>,
    /// The availability zone this node runs in: recorded, and used to spread standbys.
    #[arg(id = "roll_cluster_zone", long = "zone", env = "ROLL_ZONE")]
    pub zone: Option<String>,
    /// Where the other nodes reach this one (`http://<private ip>:<API port>`).
    /// `--code-advertise-url` is an alias.
    #[arg(id = "roll_cluster_advertise_url", long = "advertise-url", env = "ROLL_ADVERTISE_URL")]
    pub advertise_url: Option<String>,
    /// A second listener serving the control API, for this process alone: what
    /// `--advertise-url` names when the API's own port is shared with another process on the
    /// host (`rolld supervise`, whose children take turns on it during a swap).
    #[arg(id = "roll_cluster_listen", long = "cluster-listen", env = "ROLL_CLUSTER_LISTEN")]
    pub listen: Option<std::net::SocketAddr>,
    /// Seconds a stopping node (SIGTERM) waits for its leases to move to other nodes.
    /// `--code-drain-timeout` is an alias.
    #[arg(id = "roll_cluster_drain_timeout", long = "drain-timeout", env = "ROLL_DRAIN_TIMEOUT")]
    pub drain_timeout_s: Option<u64>,
    /// The system database every node shares (a Postgres URL): catalogs and accounts for every
    /// product. roll code keeps its data there unless `--code-database` names another.
    #[arg(id = "roll_system_database", long = "system-database", env = "ROLL_SYSTEM_DATABASE", hide_env_values = true)]
    pub system_database: Option<String>,
    /// Connections this node may open to the system database, across every product on it: a
    /// hard cap ([`cap_system_db`]), and rolld splits it between the products' pools
    /// ([`DbBudget`]). Unset: each product's own default (about 59 with every product on). Size
    /// it so nodes × budget, with a deploy's extra nodes, stays under the database's
    /// `max_connections`.
    #[arg(long = "system-db-connections", env = "ROLL_SYSTEM_DB_CONNECTIONS")]
    pub system_db_connections: Option<usize>,
}

/// Cap the connections this node opens to the system database at `ROLL_SYSTEM_DB_CONNECTIONS`,
/// across every pool and LISTEN connection of every product (`code_sql::limit_connections`):
/// one with every pool at its [`DbBudget`] share would go over it, since each pool keeps at least
/// one. roll queues' metadata client isn't a code-sql pool, so its connection comes off the top.
/// Before any product connects.
pub fn cap_system_db(args: &ClusterArgs, on: crate::products::Products) -> anyhow::Result<()> {
    let (Some(total), Some(url)) = (args.system_db_connections, args.system_database.as_deref().filter(|u| !u.is_empty())) else { return Ok(()) };
    let queues = usize::from(on.on(crate::products::Product::Queues));
    code_sql::limit_connections(url, total.saturating_sub(queues).max(1))?;
    Ok(())
}

/// How many system-database connections each product's pool may open on this node: each pool's
/// own ceiling. Together they may add up to more than the budget; [`cap_system_db`] holds the
/// node to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DbBudget {
    /// Each of roll code's two pools (its store and its control plane).
    pub code: usize,
    pub nosql: usize,
    pub redis: usize,
    pub streams: usize,
    /// The search catalog (`search_control::store`).
    pub search: usize,
    /// Workspace projects (always on; docs/workspace.md).
    pub workspace: usize,
    /// roll secrets (always on; docs/secrets.md).
    pub secrets: usize,
    /// roll apps' store (its deploy queue, meters and event log).
    pub apps: usize,
    /// roll packages' store (its manifests, tags, uploads and registry tokens).
    pub packages: usize,
    /// Accounts and sessions (always on; docs/accounts.md).
    pub accounts: usize,
    /// roll previews' store (on with roll code; docs/previews.md).
    pub previews: usize,
    /// Billing (on with Stripe; docs/billing.md).
    pub billing: usize,
}

impl DbBudget {
    /// Each product's own default when no budget is set.
    pub const DEFAULT: DbBudget = DbBudget { code: 16, nosql: 16, redis: 8, streams: 8, search: 8, workspace: 2, secrets: 4, apps: 4, packages: 4, accounts: 4, previews: 2, billing: 2 };

    /// Split `total` between the pools of the products that are on. Queues keeps one
    /// connection of its own, roll code one for `LISTEN` and one for roll previews, and workspace
    /// projects, roll secrets, accounts and billing (always mounted) one each: they come off the top. The rest
    /// is shared by weight (roll code's two pools 3 each, nosql 2, redis, streams, search, apps and
    /// packages 1), at least one connection per pool.
    pub fn split(total: Option<usize>, on: crate::products::Products) -> DbBudget {
        use crate::products::Product;
        let Some(total) = total else { return DbBudget::DEFAULT };
        let weight = |p: Product, w: usize| if on.on(p) { w } else { 0 };
        let reserved = weight(Product::Queues, 1) + weight(Product::Code, 2) + 4;
        let weights = [weight(Product::Code, 3), weight(Product::Code, 3), weight(Product::Nosql, 2), weight(Product::Redis, 1), weight(Product::Streams, 1), weight(Product::Search, 1), weight(Product::Apps, 1), weight(Product::Packages, 1)];
        let sum: usize = weights.iter().sum::<usize>().max(1);
        let left = total.saturating_sub(reserved);
        let share = |w: usize| (left * w / sum).max(1);
        DbBudget { code: share(3), nosql: share(2), redis: share(1), streams: share(1), search: share(1), workspace: 1, secrets: 1, apps: share(1), packages: share(1), accounts: 1, previews: 1, billing: 1 }
    }
}

/// How long a stopping cluster node keeps serving after its health check starts failing, so the
/// load balancer stops sending to it first (two failed checks 5 s apart, plus margin).
pub const DEREGISTER: Duration = Duration::from_secs(15);

/// The cluster settings as roll code applies them: `secret`, node id and URL from these flags or
/// their roll code aliases.
pub struct Resolved {
    pub backend: BackendKind,
    pub secret: Option<String>,
    pub node_id: Option<String>,
    pub advertise_url: Option<String>,
}

impl ClusterArgs {
    /// Merge with roll code's aliases (these flags win when both are set).
    pub fn resolve(&self, code_secret: Option<&str>, code_node_id: Option<&str>, code_url: Option<&str>) -> anyhow::Result<Resolved> {
        let nonempty = |s: Option<&str>| s.filter(|s| !s.is_empty()).map(str::to_string);
        let secret = nonempty(self.secret.as_deref()).or(nonempty(code_secret));
        let backend = self.backend.unwrap_or(if secret.is_some() { BackendKind::Postgres } else { BackendKind::Memory });
        match (backend, &secret) {
            (BackendKind::Memory, Some(_)) => anyhow::bail!("ROLL_CLUSTER_BACKEND=memory is a single node; it takes no cluster secret"),
            (BackendKind::Postgres | BackendKind::Dynamodb, None) => anyhow::bail!("a cluster (ROLL_CLUSTER_BACKEND={backend:?}) needs ROLL_CLUSTER_SECRET"),
            _ => {}
        }
        Ok(Resolved {
            backend,
            secret,
            node_id: nonempty(self.node_id.as_deref()).or(nonempty(code_node_id)),
            advertise_url: nonempty(self.advertise_url.as_deref()).or(nonempty(code_url)),
        })
    }

    /// The backend roll code's cluster runs on.
    pub fn code_backend(&self, kind: BackendKind) -> code_control::ClusterBackend {
        match kind {
            BackendKind::Dynamodb => {
                let mut c = DynamoDbConfig::new(self.table.clone());
                c.endpoint = self.dynamodb_endpoint.clone().filter(|e| !e.is_empty());
                code_control::ClusterBackend::DynamoDb(c)
            }
            BackendKind::Memory | BackendKind::Postgres => code_control::ClusterBackend::Database,
        }
    }

    pub fn zone(&self) -> Option<String> {
        self.zone.clone().filter(|z| !z.is_empty())
    }
}

/// The cluster every product on this node takes its leases from: roll code's when the node is
/// part of a cluster, one of its own when roll code is off, else a node alone in memory.
pub fn handle(code: Option<&code_control::Code>, args: &crate::code::CodeArgs, default_url: &str) -> anyhow::Result<Arc<Cluster>> {
    if let Some(c) = code.and_then(|c| c.cluster()) {
        return Ok(c.clone());
    }
    let r = args.cluster.resolve(args.code_cluster_secret.as_deref(), args.code_node_id.as_deref(), args.code_advertise_url.as_deref())?;
    if let (None, Some(secret)) = (code, r.secret) {
        anyhow::ensure!(
            r.backend == BackendKind::Dynamodb,
            "ROLL_CLUSTER_BACKEND={:?} keeps leases in roll code's database: with code off (ROLL_PRODUCTS), use dynamodb",
            r.backend
        );
        let url = r.advertise_url.unwrap_or_else(|| default_url.to_string());
        let mut cfg = ClusterConfig::new(r.node_id.unwrap_or_else(ClusterConfig::random_node_id), url.trim_end_matches('/'), secret.into_bytes());
        cfg.zone = args.cluster.zone();
        cfg.held = crate::listen::held();
        let code_control::ClusterBackend::DynamoDb(d) = args.cluster.code_backend(r.backend) else { unreachable!("dynamodb") };
        // Joining blocks on the backend.
        return Ok(tokio::task::block_in_place(|| Cluster::join(Box::new(roll_cluster::DynamoDb::connect(d)?), cfg))?);
    }
    let id = r.node_id.unwrap_or_else(ClusterConfig::random_node_id);
    // Nothing is forwarded on one node; the secret only has to be valid.
    let mut cfg = ClusterConfig::new(id, default_url.trim_end_matches('/'), ClusterConfig::random_node_id().into_bytes());
    cfg.zone = args.cluster.zone();
    Ok(Cluster::join(Box::new(Memory::solo()), cfg)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct T {
        #[command(flatten)]
        c: ClusterArgs,
    }

    #[test]
    fn secrets_pick_the_backend_and_code_flags_are_aliases() {
        let t = T::parse_from(["t"]);
        assert_eq!(t.c.resolve(None, None, None).unwrap().backend, BackendKind::Memory);
        let r = t.c.resolve(Some("0123456789abcdef"), Some("n1"), Some("http://h:1")).unwrap();
        assert_eq!((r.backend, r.node_id.as_deref(), r.advertise_url.as_deref()), (BackendKind::Postgres, Some("n1"), Some("http://h:1")));
        let t = T::parse_from(["t", "--cluster-backend", "dynamodb", "--cluster-secret", "0123456789abcdef", "--node-id", "i-1", "--drain-timeout", "90"]);
        let r = t.c.resolve(None, Some("ignored"), None).unwrap();
        assert_eq!((r.backend, r.node_id.as_deref(), t.c.drain_timeout_s), (BackendKind::Dynamodb, Some("i-1"), Some(90)));
        assert!(matches!(t.c.code_backend(r.backend), code_control::ClusterBackend::DynamoDb(d) if d.table == "roll-cluster"));
        assert!(T::parse_from(["t", "--cluster-backend", "dynamodb"]).c.resolve(None, None, None).is_err(), "a cluster needs a secret");
        assert!(T::parse_from(["t", "--cluster-backend", "memory"]).c.resolve(Some("0123456789abcdef"), None, None).is_err());
    }
}

#[cfg(test)]
mod db_budget_tests {
    use super::DbBudget;
    use crate::products::{Product, Products};

    #[test]
    fn a_budget_is_split_between_the_pools_of_the_products_that_are_on() {
        assert_eq!(DbBudget::split(None, Products::all()), DbBudget::DEFAULT);
        // With every product on, 17: less queues', code's LISTEN, previews', workspace's, secrets'
        // accounts' and billing's connections, over code 3+3, nosql 2, redis, streams, search, apps
        // and packages 1 each
        // (each pool gets at least one, so a smaller budget is overrun).
        let all = DbBudget::split(Some(17), Products::all());
        assert_eq!(all, DbBudget { code: 2, nosql: 1, redis: 1, streams: 1, search: 1, workspace: 1, secrets: 1, apps: 1, packages: 1, accounts: 1, previews: 1, billing: 1 });
        assert!(2 * all.code + all.nosql + all.redis + all.streams + all.search + all.workspace + all.secrets + all.apps + all.packages + all.accounts + all.previews + all.billing + 2 <= 17);
        let code_only = DbBudget::split(Some(12), Products::from_iter([Product::Code]));
        assert_eq!(code_only.code, 3, "code's two pools share what's left after LISTEN, previews, projects, secrets and accounts");
        assert_eq!(DbBudget::split(Some(1), Products::all()).redis, 1, "every pool gets at least one");
    }
}
