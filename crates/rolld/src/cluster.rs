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
    /// ([`DbBudget`]). Unset: each product's own default (about 61 with every product on). Size
    /// it so nodes × budget, with a deploy's extra nodes, stays under the database's
    /// `max_connections`.
    #[arg(long = "system-db-connections", env = "ROLL_SYSTEM_DB_CONNECTIONS")]
    pub system_db_connections: Option<usize>,
    /// About how many seconds old one of those gets before it's closed, once nobody uses it: what Postgres keeps for a session grows
    /// with its age. Each goes at a moment between three quarters of that and five. 0: never.
    #[arg(long, env = "ROLL_SYSTEM_DB_SESSION_SECONDS", default_value_t = 0)]
    pub system_db_session_seconds: u64,
    #[command(flatten)]
    pub patience: PatienceArgs,
}

/// How long this node waits for a system database that says nothing (docs/cloud/README.md, "Shared state").
#[derive(clap::Args, Clone, Debug)]
pub struct PatienceArgs {
    /// Milliseconds a call waits, with no answer to any other either, before one asks whether the database is there.
    #[arg(long, env = "ROLL_SYSTEM_DB_SUSPECT_MS", default_value_t = ms(code_sql::Patience::DEFAULT.suspect))]
    pub system_db_suspect_ms: u64,
    /// Milliseconds it has then to log in and answer. After two in a row without an answer nobody waits for it.
    #[arg(long, env = "ROLL_SYSTEM_DB_CHECK_MS", default_value_t = ms(code_sql::Patience::DEFAULT.check))]
    pub system_db_check_ms: u64,
    /// Milliseconds between two questions from then on, until it answers.
    #[arg(long, env = "ROLL_SYSTEM_DB_AGAIN_MS", default_value_t = ms(code_sql::Patience::DEFAULT.again))]
    pub system_db_again_ms: u64,
    /// Calls that may wait for it at a time once it's asked whether it's there. One more is refused.
    #[arg(long, env = "ROLL_SYSTEM_DB_WAITING", default_value_t = code_sql::Patience::DEFAULT.waiting)]
    pub system_db_waiting: usize,
    /// Milliseconds a statement is waited for beyond what it may take there (a minute).
    #[arg(long, env = "ROLL_SYSTEM_DB_BEYOND_MS", default_value_t = ms(code_sql::Patience::DEFAULT.beyond))]
    pub system_db_beyond_ms: u64,
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

impl PatienceArgs {
    fn patience(&self) -> code_sql::Patience {
        let ms = |n: u64| Duration::from_millis(n.max(1));
        code_sql::Patience { suspect: ms(self.system_db_suspect_ms), check: ms(self.system_db_check_ms), again: ms(self.system_db_again_ms), waiting: self.system_db_waiting.max(1), beyond: ms(self.system_db_beyond_ms) }
    }
}

/// A child starts with the smaller share. Once the other process exits it
/// takes the larger one too, and keeps that one through the next swap. The
/// incoming child holds "request" until the serving one has shrunk and given
/// back the small share. The kernel releases both locks on exit, even on a
/// failed start or a killed drain. No stale ready file can grant capacity.
struct SwapBudget {
    small: std::fs::File,
    large: std::fs::File,
    request: std::fs::File,
    held: Share,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Share {
    Small,
    Large,
    Both,
}

impl Share {
    fn connections(self, total: usize) -> usize {
        match self {
            Self::Small => total / 2,
            Self::Large => total.div_ceil(2),
            Self::Both => total,
        }
    }
}

impl SwapBudget {
    fn acquire(dir: &std::path::Path) -> std::io::Result<Self> {
        let open = |name| std::fs::File::options().create(true).truncate(false).read(true).write(true).open(dir.join(name));
        let (small, large, request) = (open("db-small")?, open("db-large")?, open("db-request")?);
        request.lock()?;
        small.lock()?;
        request.unlock()?;
        Ok(Self { small, large, request, held: Share::Small })
    }

    fn update(&mut self, mut resize: impl FnMut(Share)) -> std::io::Result<()> {
        use std::fs::TryLockError;
        let take = |file: &std::fs::File| match file.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(e)) => Err(e),
        };
        match self.held {
            Share::Small if take(&self.large)? => {
                self.held = Share::Both;
                resize(self.held);
            }
            Share::Small => {}
            _ if take(&self.request)? => {
                if self.held == Share::Large && take(&self.small)? {
                    self.held = Share::Both;
                    resize(self.held);
                }
                self.request.unlock()?;
            }
            Share::Both => {
                resize(Share::Large);
                self.small.unlock()?;
                self.held = Share::Large;
            }
            Share::Large => {}
        }
        Ok(())
    }
}

/// Queues has its own persistent session. The rest, including the shared
/// LISTEN session, is capped inside code-sql. And how long each waits is said there.
pub fn cap_system_db(code: &crate::code::CodeArgs, on: crate::products::Products) -> anyhow::Result<()> {
    let args = &code.cluster;
    code_sql::set_patience(args.patience.patience());
    let (Some(total), Some(url)) = (args.system_db_connections, args.system_database.as_deref().filter(|u| !u.is_empty())) else { return Ok(()) };
    let queues = usize::from(on.on(crate::products::Product::Queues));
    let age = Some(Duration::from_secs(args.system_db_session_seconds)).filter(|age| !age.is_zero());
    if !crate::listen::supervised() {
        anyhow::ensure!(total > queues, "ROLL_SYSTEM_DB_CONNECTIONS needs room for SQL after queues");
        code_sql::limit_connections(url, total - queues)?.close_after(age);
        return Ok(());
    }
    let dir = std::env::var_os("ROLL_SWAP_DB_DIR").ok_or_else(|| anyhow::anyhow!("missing supervisor database budget directory"))?;
    let membership = args.resolve(code.code_cluster_secret.as_deref(), None, None)?.backend == BackendKind::Postgres;
    let minimum = 2 * (queues + usize::from(membership) + 2);
    anyhow::ensure!(total >= minimum, "ROLL_SYSTEM_DB_CONNECTIONS needs at least {minimum} to run two slots with these products and cluster backend");
    let mut budget = SwapBudget::acquire(dir.as_ref())?;
    let cap = code_sql::limit_connections(url, budget.held.connections(total) - queues)?;
    cap.close_after(age);
    let resize = move |share: Share| {
        let limit = share.connections(total);
        cap.resize(limit - queues);
        tracing::info!(limit, ?share, "system database connection budget");
    };
    budget.update(&resize)?;
    std::thread::Builder::new().name("db-budget".into()).spawn(move || loop {
        std::thread::sleep(Duration::from_millis(100));
        if let Err(e) = budget.update(&resize) {
            tracing::error!(error = %e, "lost the system database budget");
            std::process::exit(1);
        }
    })?;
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
    /// roll postgres' catalog (`pg_control::store`).
    pub postgres: usize,
    pub redis: usize,
    /// Each of roll sqlite's and roll mysql's catalogs.
    pub databases: usize,
    pub streams: usize,
    /// The search catalog (`search_control::store`).
    pub search: usize,
    /// Workspace projects (always on; docs/workspace.md).
    pub workspace: usize,
    /// Who may do what (`roll_access`, always on): nearly every request asks it.
    pub access: usize,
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
    /// Notifications (always on; docs/notifications.md).
    pub notify: usize,
    /// What each Tasks server is called (`tasks::servers`).
    pub tasks: usize,
}

impl DbBudget {
    /// Each product's own default when no budget is set.
    pub const DEFAULT: DbBudget = DbBudget { code: 16, nosql: 16, postgres: 8, redis: 8, databases: 4, streams: 8, search: 8, workspace: 2, access: 4, secrets: 4, apps: 4, packages: 4, accounts: 4, previews: 2, billing: 2, notify: 2, tasks: 2 };

    /// Split `total` between the pools of the products that are on. Queues keeps one
    /// connection of its own, roll tasks one, roll code one for `LISTEN` and one for roll previews, and workspace
    /// projects, roll secrets, accounts, billing and notifications (always mounted) one each, and access two: they come off the top. The rest
    /// is shared by weight (roll code's two pools 3 each, nosql 2, postgres, redis, streams, search, apps,
    /// packages, sqlite and mysql 1). Let each code pool borrow a second connection even at a
    /// small budget: one slow query must not serialize all the other requests. Access' background work has one of its two at a
    /// time (`roll_access::Access::in_background`), and the other is for requests.
    /// These are ceilings. The shared cap still bounds their sum in use.
    pub fn split(total: Option<usize>, on: crate::products::Products) -> DbBudget {
        use crate::products::Product;
        let Some(total) = total else { return DbBudget::DEFAULT };
        let weight = |p: Product, w: usize| if on.on(p) { w } else { 0 };
        let reserved = weight(Product::Queues, 1) + weight(Product::Tasks, 1) + weight(Product::Code, 2) + 7;
        let weights = [weight(Product::Code, 3), weight(Product::Code, 3), weight(Product::Nosql, 2), weight(Product::Postgres, 1), weight(Product::Redis, 1), weight(Product::Streams, 1), weight(Product::Search, 1), weight(Product::Apps, 1), weight(Product::Packages, 1), weight(Product::Sqlite, 1), weight(Product::Mysql, 1)];
        let sum: usize = weights.iter().sum::<usize>().max(1);
        let left = total.saturating_sub(reserved);
        let share = |w: usize| (left * w / sum).max(1);
        DbBudget { code: share(3).max(2), nosql: share(2), postgres: share(1), redis: share(1), databases: share(1), streams: share(1), search: share(1), workspace: 1, access: 2, secrets: 1, apps: share(1), packages: share(1), accounts: 1, previews: 1, billing: 1, notify: 1, tasks: 1 }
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
        return Ok(steps::aside(|| Cluster::join(Box::new(roll_cluster::DynamoDb::connect(d)?), cfg))?);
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
    fn a_swap_returns_the_other_slots_share_only_after_shrinking() {
        use super::{Share, SwapBudget};
        use std::sync::mpsc;
        use std::time::Duration;

        assert_eq!((Share::Large.connections(7), Share::Small.connections(7)), (4, 3));
        assert_eq!(Share::Large.connections(6) + Share::Small.connections(6), 6);
        assert_eq!(DbBudget::split(Some(7), Products::all()).code, 2);
        let dir = tempfile::tempdir().unwrap();
        let mut serving = SwapBudget::acquire(dir.path()).unwrap();
        serving.update(|share| assert_eq!(share, Share::Both)).unwrap();
        assert_eq!(serving.held, Share::Both);
        // First cancel a staged start. Then promote a new child, letting
        // the retiring process exit. Both paths restore the survivor.
        for cancel in [true, false, false] {
            let (tx, rx) = mpsc::channel();
            let path = dir.path().to_owned();
            let child = std::thread::spawn(move || {
                let staged = SwapBudget::acquire(&path).unwrap();
                tx.send(staged).unwrap();
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while serving.held == Share::Both {
                assert!(std::time::Instant::now() < deadline);
                serving.update(|share| {
                    assert_eq!(share, Share::Large);
                    assert!(rx.try_recv().is_err(), "the incoming child is still waiting");
                }).unwrap();
                std::thread::yield_now();
            }
            let mut staged = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            child.join().unwrap();
            staged.update(|_| panic!("the old child still holds its share")).unwrap();
            if cancel {
                drop(staged);
            } else {
                serving = staged;
            }
            serving.update(|share| assert_eq!(share, Share::Both)).unwrap();
            assert_eq!(serving.held, Share::Both);
        }
    }

    #[test]
    fn a_budget_is_split_between_the_pools_of_the_products_that_are_on() {
        assert_eq!(DbBudget::split(None, Products::all()), DbBudget::DEFAULT);
        // With every product on, 24: less queues', tasks', code's LISTEN, previews', workspace's, access', secrets',
        // accounts', billing's and notifications' connections, over code 3+3, nosql 2, postgres, redis, streams, search,
        // apps, packages, sqlite and mysql 1 each
        // (each pool gets at least one, so a smaller budget is overrun).
        let all = DbBudget::split(Some(24), Products::all());
        assert_eq!(all, DbBudget { code: 2, nosql: 1, postgres: 1, redis: 1, databases: 1, streams: 1, search: 1, workspace: 1, access: 2, secrets: 1, apps: 1, packages: 1, accounts: 1, previews: 1, billing: 1, notify: 1, tasks: 1 });
        assert!(2 * all.code + all.nosql + all.postgres + all.redis + 2 * all.databases + all.streams + all.search + all.workspace + all.access + all.secrets + all.apps + all.packages + all.accounts + all.previews + all.billing + all.notify + all.tasks + 2 <= 24);
        let code_only = DbBudget::split(Some(15), Products::from_iter([Product::Code]));
        assert_eq!(code_only.code, 3, "code's two pools share what's left after LISTEN, previews, projects, access, secrets, accounts, billing and notifications");
        assert_eq!(DbBudget::split(Some(1), Products::all()).redis, 1, "every pool gets at least one");
    }
}
