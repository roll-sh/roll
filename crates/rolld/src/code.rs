//! roll code inside rolld: its database, its cluster and its git memory budget.
//!
//! Alone, roll code keeps both of its databases in SQLite under `--home`. With
//! `--code-database postgres://…` they live in Postgres (schemas `code_store` and
//! `code_control`); without it, in the system database (`ROLL_SYSTEM_DATABASE`) when there is
//! one, and with a cluster secret (`ROLL_CLUSTER_SECRET`, or
//! `--code-cluster-secret`) too the node joins a cluster of identical nodes that share that
//! database and S3 (docs/code/cluster.md). Leases and membership are in that database, or in
//! DynamoDB with `ROLL_CLUSTER_BACKEND=dynamodb` (crate::cluster); code's data stays in Postgres.

use clap::Args;
use pg_storage::StorageConfig;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Args, Clone)]
pub struct CodeArgs {
    /// Keep roll code's databases in this Postgres (schemas `code_store` and `code_control`)
    /// instead of SQLite under --home. Every node of a cluster uses the same one. Default: the
    /// system database (`ROLL_SYSTEM_DATABASE`), if set.
    #[arg(long = "code-database", env = "ROLL_CODE_DATABASE", hide_env_values = true)]
    pub code_database: Option<String>,
    /// Postgres connections roll code opens at most, per database.
    #[arg(long = "code-db-connections", env = "ROLL_CODE_DB_CONNECTIONS", default_value_t = 16)]
    pub code_db_connections: usize,
    /// More CA certificates (PEM) to verify roll code's Postgres with, besides the system roots
    /// (e.g. the RDS bundle). TLS itself follows the URL's `sslmode`.
    #[arg(long = "code-db-ca", env = "ROLL_CODE_DB_CA")]
    pub code_db_ca: Option<PathBuf>,
    /// Alias of `--cluster-secret` (`ROLL_CLUSTER_SECRET`). Needs --code-database and --s3-bucket.
    #[arg(long = "code-cluster-secret", env = "ROLL_CODE_CLUSTER_SECRET", hide_env_values = true)]
    pub code_cluster_secret: Option<String>,
    /// Alias of `--advertise-url` (default: http://<public host>:<API port>).
    #[arg(long = "code-advertise-url", env = "ROLL_CODE_ADVERTISE_URL")]
    pub code_advertise_url: Option<String>,
    /// Alias of `--node-id` (default: random per process).
    #[arg(long = "code-node-id", env = "ROLL_CODE_NODE_ID")]
    pub code_node_id: Option<String>,
    /// Alias of `--drain-timeout` (default 30 s).
    #[arg(long = "code-drain-timeout", env = "ROLL_CODE_DRAIN_TIMEOUT")]
    pub code_drain_timeout_s: Option<u64>,
    #[command(flatten)]
    pub cluster: crate::cluster::ClusterArgs,
    /// Prepare signed default-branch checkout roots in shadow mode.
    #[arg(long = "code-checkout-roots", env = "ROLL_CODE_CHECKOUT_ROOTS")]
    pub code_checkout_roots: bool,
    /// Memory every git request together may hold, in MiB.
    #[arg(long = "code-git-memory-budget", env = "ROLL_CODE_GIT_MEMORY_BUDGET", default_value_t = 1024)]
    pub code_git_memory_budget_mb: u64,
    /// Most one git request may hold, in MiB (default: three quarters of the budget).
    #[arg(long = "code-git-max-request-memory", env = "ROLL_CODE_GIT_MAX_REQUEST_MEMORY")]
    pub code_git_max_request_memory_mb: Option<u64>,
    /// How long a git request waits for memory before it fails as busy, in seconds.
    #[arg(long = "code-git-memory-wait-secs", env = "ROLL_CODE_GIT_MEMORY_WAIT_SECS", default_value_t = 30)]
    pub code_git_memory_wait_s: u64,
}

impl CodeArgs {
    /// Apply these flags to roll code's configuration.
    pub fn apply(&self, config: &mut code_control::Config, public_host: &str, api: SocketAddr) -> anyhow::Result<()> {
        if self.code_checkout_roots {
            config.checkout_roots = Some(crate::logs::checkout_root);
        }
        config.git_memory_budget_bytes = self.code_git_memory_budget_mb.max(1) << 20;
        config.git_max_request_memory_bytes = self.code_git_max_request_memory_mb.map(|m| m.max(1) << 20);
        config.git_memory_wait = Duration::from_secs(self.code_git_memory_wait_s);
        if let Some(url) = self.database() {
            let mut d = code_control::DatabaseConfig::new(url);
            d.connections = self.code_db_connections.max(1);
            d.ca = self.code_db_ca.clone();
            config.database = Some(d);
        }
        let r = self.cluster.resolve(self.code_cluster_secret.as_deref(), self.code_node_id.as_deref(), self.code_advertise_url.as_deref())?;
        let Some(secret) = r.secret else {
            anyhow::ensure!(
                self.code_advertise_url.is_none() && self.code_node_id.is_none(),
                "--code-advertise-url and --code-node-id need a cluster secret"
            );
            return Ok(());
        };
        anyhow::ensure!(config.database.is_some(), "a roll code cluster needs ROLL_SYSTEM_DATABASE or ROLL_CODE_DATABASE: code's data is in Postgres");
        let url = r.advertise_url.unwrap_or_else(|| self.default_url(public_host, api));
        let id = r.node_id.unwrap_or_else(roll_cluster::ClusterConfig::random_node_id);
        let mut cluster = roll_cluster::ClusterConfig::new(id, url.trim_end_matches('/'), secret.into_bytes());
        cluster.zone = self.cluster.zone();
        // The supervisor's next build: out of placement until it takes connections.
        cluster.held = crate::listen::held();
        cluster.validate()?;
        config.cluster = Some(cluster);
        config.cluster_backend = self.cluster.code_backend(r.backend);
        Ok(())
    }

    /// Code's Postgres: `--code-database`, else the system database.
    fn database(&self) -> Option<&str> {
        [&self.code_database, &self.cluster.system_database].into_iter().find_map(|s| s.as_deref().filter(|u| !u.is_empty()))
    }

    /// Where other nodes reach this one unless told: the API on the public host.
    pub fn default_url(&self, public_host: &str, api: SocketAddr) -> String {
        format!("http://{public_host}:{}", api.port())
    }

    /// `ROLL_DRAIN_TIMEOUT` (or its alias `ROLL_CODE_DRAIN_TIMEOUT`), 30 s by default.
    pub fn drain_timeout(&self) -> Duration {
        Duration::from_secs(self.cluster.drain_timeout_s.or(self.code_drain_timeout_s).unwrap_or(30))
    }
}

/// Ends roll code's own unfinished uploads (a clone pack, a release file, a run's bundle whose server
/// went away in the middle), a day after they began: an hour after this node starts and then once a
/// day, on one node. Only under `code/`; roll storage's are its customers' and its own to end.
pub fn end_unfinished_uploads(code: &Arc<code_control::Code>, storage: &StorageConfig) {
    const HOUR: Duration = Duration::from_secs(3600);
    // A directory's unfinished files go by themselves.
    let StorageConfig::S3 { bucket, region, endpoint, prefix } = storage.clone() else { return };
    let weak = Arc::downgrade(code);
    tokio::spawn(async move {
        let mut wait = HOUR;
        loop {
            tokio::time::sleep(wait).await;
            wait = 24 * HOUR;
            let Some(code) = weak.upgrade() else { return };
            if !code.singleton("code-unfinished-uploads") {
                continue;
            }
            let ended = async {
                let s3 = s3_store::S3Backend::new(&bucket, region.as_deref(), endpoint.as_deref(), prefix.as_deref(), None).await?;
                s3.abort_uploads("code/", code_sql::now_ms() - 24 * HOUR.as_millis() as i64).await
            };
            match ended.await {
                Ok(0) => {}
                Ok(n) => tracing::info!(uploads = n, "ended roll code's unfinished uploads"),
                Err(e) => tracing::warn!(error = format!("{e:#}"), "ending roll code's unfinished uploads"),
            }
        }
    });
}

/// Whose account an address in a commit is (docs/code/http-api.md, `Author`): roll accounts'.
pub struct AccountsAddresses(pub std::sync::Arc<roll_accounts::Accounts>);

impl code_control::authors::Addresses for AccountsAddresses {
    fn owners(&self, emails: &[String]) -> anyhow::Result<std::collections::HashMap<String, String>> {
        self.0.code_owners_by_email(emails).map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn of(&self, owner_id: &str) -> anyhow::Result<Vec<String>> {
        self.0.emails_of_code_owner(owner_id).map_err(|e| anyhow::anyhow!("{e}"))
    }
}

/// roll code's email to people (their inbox, as their settings choose): roll-accounts' mailer, to
/// the account behind the roll code owner, at its own address only.
pub struct AccountsMail(pub std::sync::Arc<roll_accounts::Accounts>);

#[async_trait::async_trait]
impl code_control::mail::Mailbox for AccountsMail {
    fn on(&self) -> bool {
        self.0.mail_available()
    }

    async fn send(&self, owner_id: &str, subject: &str, text: &str, unsubscribe: &str) -> anyhow::Result<()> {
        let accounts = self.0.clone();
        let owner = owner_id.to_string();
        let user = tokio::task::spawn_blocking(move || accounts.user_of_code_owner(&owner)).await?.map_err(|e| anyhow::anyhow!("{e}"))?;
        let user = user.ok_or_else(|| anyhow::anyhow!("no account owns this roll code owner"))?;
        let list = format!("<{unsubscribe}>");
        self.0.mail_user_with(&user, subject, text, &[("List-Unsubscribe", &list), ("List-Unsubscribe-Post", "List-Unsubscribe=One-Click")]).await
    }
}
