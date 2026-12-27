use pg_storage::StorageConfig;
use std::path::PathBuf;

/// The compute images, by major version: exact minors, pinned by their multi-arch index digest.
/// Moving one is a deliberate change (`pnpm test:pg` checks the decoy against it).
pub const IMAGES: [(u32, &str); 3] = [
    (16, "postgres:16.15-alpine@sha256:f4610795587492cd4fb887c2dc3de301b813278bb6f616992061141b5f15ac36"),
    (17, "postgres:17.11-alpine@sha256:eee6c6e1b0894fa4fe0075eb054af9fd1cf39a35321c2d4110626cfe506411fb"),
    (18, "postgres:18.7-alpine@sha256:ff64c9e3bdf8e2120107d3559de8db314e8305f7e38c5105903c6295876738ff"),
];

#[derive(Clone, Debug)]
pub struct Config {
    /// Root for state (`state.db`), the local data cache and the WAL spool.
    pub home: PathBuf,
    /// Where the catalog is: the system database, shared by a cluster's nodes. `None`: `state.db`
    /// under `home`.
    pub database: Option<(code_sql::Target, code_sql::PgOptions)>,
    /// Only roll's admins may make projects: a product being tried out, before it's everyone's.
    pub trial: bool,
    /// Computes run this `roll-engine` (`crates/pg-engine`), a process each on this node, with
    /// their data in `storage` ([`crate::engine`]). `None`: PostgreSQL in Docker, from `image`.
    pub engine: Option<PathBuf>,
    /// Postgres image template for computes (`{v}` is the major version); empty: [`IMAGES`].
    /// A decoy role (roll secrets' Postgres decoys) is answered by the proxy only on an image
    /// whose answers before a password roll knows (`pg_proxy::decoy::learn`); on any other its
    /// logins go to Postgres, waking a suspended compute. Use a `tag@sha256:` reference: a tag
    /// that moves under a suspended endpoint is told apart only at its next start.
    pub image: String,
    /// Learn each image's answers before a password (decoy roles) at start, from a throwaway
    /// compute, so no decoy's login waits for them. Off only where that costs too much (tests).
    pub learn_answers_at_start: bool,
    /// Major version for new projects (16, 17 and 18 are supported).
    pub default_pg_version: u32,
    /// Host and port clients use to reach the proxy (written into connection strings).
    pub public_host: String,
    pub public_port: u16,
    /// Behind roll cloud's edge: connection strings name `<endpoint>.<domain>` over TLS (the
    /// server name picks the endpoint) instead of `public_host` and `options=endpoint=`.
    pub public_domain: Option<String>,
    /// Where computes' fronts reach this daemon's WAL route (restores and replicas): empty for a
    /// unix socket under `home` (no address of the host's involved), or `http://host:port` over
    /// TCP where a socket can't be mounted into a container (Docker Desktop).
    pub internal_url: String,
    /// Key for the WAL route's per-branch tokens.
    pub internal_token: String,
    /// Memory per compute unit. Neon/AWS sizing is 1 CU = 1 vCPU + 4 GiB; laptops get less.
    pub mem_mb_per_cu: u64,
    /// Durable storage: S3 (or compatible) in production, a local directory in dev.
    pub storage: StorageConfig,
    /// Drop a suspended branch's local data (keeping it in object storage) after this long.
    pub evict_after_s: i64,
    /// Take a fresh base image this often while a branch is active, to keep restores fast.
    pub base_every_s: i64,
    /// …or after this much WAL since the last one.
    pub base_every_wal_bytes: u64,
    pub defaults: EndpointDefaults,
    pub pricing: Pricing,
    /// Whether the people and tokens a project is for may hold its superuser: the SQL console's
    /// and `admin` grants' SQL run as it ([`crate::SqlAs::Owner`]), and its connection string
    /// logs in through the proxy. Off on roll's hosted fleet (rolld:
    /// `ROLL_POSTGRES_TENANT_SUPERUSER`, off by default behind the edge), where the superuser is
    /// a shell in the compute container (`COPY … TO PROGRAM`, the server's files): that SQL runs
    /// as the branch's own role ([`crate::SqlAs::AppOwner`]), and the proxy refuses the
    /// superuser's logins. roll's own SQL ([`crate::SqlAs::Internal`]) is unchanged.
    pub tenant_superuser: bool,
    /// Where projects' networks take their addresses, a /26 each (rolld:
    /// `ROLL_PG_COMPUTE_NETWORKS`; [`crate::compute::NetworkPool`]).
    pub compute_networks: crate::compute::NetworkPool,
    /// The pooled URL (`<endpoint>-pooler`, docs/postgres/pooled-url.md, "Phase 2b"): computes on
    /// an image with a pooler (`sh.roll.pooler`, `deploy/postgres`) run it, and the proxy routes
    /// `-pooler` to it. `None` while it's off (rolld: `ROLL_PG_POOLER`, off by default).
    pub pooler: Option<Pooler>,
}

/// The pooled URL's settings ([`Config::pooler`]).
#[derive(Clone, Debug)]
pub struct Pooler {
    /// Prepared statements a pooler keeps on each server connection (PgBouncer's
    /// `max_prepared_statements`); a client may prepare more, and pays parses, not errors.
    pub max_prepared_statements: u32,
    /// Servers a pool keeps, whatever the compute's size: `None` follows the size
    /// ([`Config::pool_settings`]). Small in tests, so servers swap between clients.
    pub pool_size: Option<u32>,
}

impl Default for Pooler {
    fn default() -> Self {
        Self { max_prepared_statements: 100, pool_size: None }
    }
}

/// A compute's pooler settings at one size: PgBouncer's `default_pool_size` (each role and
/// database), `max_db_connections` (all of them together) and `max_prepared_statements`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolSettings {
    pub pool_size: u32,
    pub max_db_connections: u32,
    pub max_prepared_statements: u32,
}

#[derive(Clone, Debug)]
pub struct EndpointDefaults {
    pub min_cu: f64,
    pub max_cu: f64,
    pub suspend_timeout_s: i64,
    /// Point-in-time restore window for new projects.
    pub history_retention_s: i64,
}

/// AWS list prices used for the cost estimate (us-east-1, on-demand, Graviton).
#[derive(Clone, Debug, serde::Serialize)]
pub struct Pricing {
    /// m7g.large is 2 vCPU / 8 GiB at $0.0816/h → $0.0408 per (1 vCPU + 4 GiB).
    pub usd_per_cu_hour: f64,
    /// Local data of active branches on gp3 EBS, $/GB-month.
    pub usd_per_gb_month: f64,
    /// Everything durable (WAL, base images, evicted branches) on S3 Standard, $/GB-month.
    pub usd_per_gb_month_s3: f64,
}

impl Config {
    pub fn local(home: PathBuf) -> Self {
        Self {
            storage: StorageConfig::Local(home.join("objects")),
            home,
            database: None,
            trial: false,
            engine: None,
            image: String::new(),
            learn_answers_at_start: true,
            default_pg_version: 18,
            public_host: "127.0.0.1".into(),
            public_domain: None,
            public_port: 55432,
            internal_url: String::new(),
            internal_token: String::new(),
            mem_mb_per_cu: 1024,
            evict_after_s: 24 * 3600,
            base_every_s: 24 * 3600,
            base_every_wal_bytes: 1 << 30,
            defaults: EndpointDefaults {
                min_cu: 0.25,
                max_cu: 2.0,
                suspend_timeout_s: 300,
                history_retention_s: 7 * 86_400,
            },
            pricing: Pricing { usd_per_cu_hour: 0.0408, usd_per_gb_month: 0.08, usd_per_gb_month_s3: 0.023 },
            tenant_superuser: true,
            compute_networks: crate::compute::NETWORKS,
            pooler: None,
        }
    }

    /// A branch data directory (local cache of a primary), by directory name.
    pub fn data_path(&self, name: &str) -> PathBuf {
        self.home.join("data").join(name)
    }

    /// A read replica's data directory, by directory name.
    pub fn replica_path(&self, name: &str) -> PathBuf {
        self.home.join("replicas").join(name)
    }

    /// Local WAL spool for a branch.
    pub fn spool_dir(&self, branch_id: &str) -> PathBuf {
        self.home.join("wal").join(branch_id)
    }

    pub fn image(&self, pg_version: u32) -> String {
        if self.image.is_empty() {
            return IMAGES.iter().find(|(v, _)| *v == pg_version).map_or_else(|| format!("postgres:{pg_version}-alpine"), |(_, i)| i.to_string());
        }
        self.image.replace("{v}", &pg_version.to_string())
    }

    pub fn mem_mb(&self, cu: f64) -> u64 {
        (cu * self.mem_mb_per_cu as f64).round() as u64
    }

    /// The pooler's settings for a compute of `cu`, while the pooled URL is on. The pool is sized
    /// for Postgres' memory, not for clients: `max(5, round(20 × CU))` servers a pool, at most 100,
    /// and twice that for the compute, at most 100 (of `max_connections`' 200: the rest stay for
    /// direct connections and roll's own).
    pub fn pool_settings(&self, cu: f64) -> Option<PoolSettings> {
        let p = self.pooler.as_ref()?;
        let pool_size = p.pool_size.unwrap_or_else(|| ((20.0 * cu).round() as u32).max(5)).clamp(1, 100);
        Some(PoolSettings { pool_size, max_db_connections: (2 * pool_size).min(100), max_prepared_statements: p.max_prepared_statements })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_pool_follows_the_computes_size() {
        let mut c = super::Config::local("/tmp/x".into());
        assert_eq!(c.pool_settings(1.0), None, "off");
        c.pooler = Some(super::Pooler::default());
        let sizes = |cu| c.pool_settings(cu).map(|s| (s.pool_size, s.max_db_connections));
        assert_eq!([0.25, 0.5, 1.0, 2.0, 8.0].map(sizes), [Some((5, 10)), Some((10, 20)), Some((20, 40)), Some((40, 80)), Some((100, 100))]);
    }
}
