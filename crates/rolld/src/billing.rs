//! roll billing in rolld (docs/billing.md): always mounted, on when Stripe is set
//! (`ROLL_STRIPE_SECRET_KEY` and `ROLL_STRIPE_WEBHOOK_SECRET`); without it every billing route
//! answers 503 `billing_off`. Machines (`ROLL_MACHINES_URL`, `ROLL_MACHINES_API_KEY`) are its
//! first usage feed and where plan quotas and spend-cap suspensions go.
//!
//! On a node of its own the data is `billing.db` under `--home`; with the system database it's
//! that database's `billing` schema, shared by every node. Its background work (polling usage,
//! pushing quotas, settling months) runs on the cluster's singleton `billing` only.

use std::path::Path;
use std::sync::Arc;

pub struct Started {
    /// What other products ask before paid usage (`check_spend`): roll code's sandboxes on
    /// roll's machines.
    pub billing: Option<Arc<roll_billing::Billing>>,
    pub router: axum::Router,
}

/// Orgs by id or name, from the workspace.
struct Orgs(Arc<roll_workspace::Workspace>);

impl roll_billing::Directory for Orgs {
    fn org_id(&self, org: &str) -> Result<Option<String>, String> {
        self.0.org_id(org).map_err(|e| e.to_string())
    }
}

/// The cluster's singleton, off the async workers (it may wait on the backend).
struct Leader(Arc<roll_cluster::Cluster>);

#[async_trait::async_trait]
impl roll_billing::Leader for Leader {
    async fn singleton(&self, name: &str) -> bool {
        let (c, name) = (self.0.clone(), name.to_string());
        tokio::task::spawn_blocking(move || c.singleton(&name)).await.unwrap_or(false)
    }
}

pub fn start(args: &crate::Args, home: &Path, workspace: Arc<roll_workspace::Workspace>, cluster: Arc<roll_cluster::Cluster>) -> anyhow::Result<Started> {
    let env = |k: &str| std::env::var(k).ok();
    let Some(stripe) = roll_billing::stripe::StripeConfig::from_lookup(env).map_err(anyhow::Error::msg)? else {
        return Ok(Started { billing: None, router: roll_billing::api::off_router() });
    };
    let target = match args.code.cluster.system_database.as_deref().filter(|u| !u.is_empty()) {
        Some(url) => code_sql::Target::Postgres { url: url.to_string(), schema: "billing".into() },
        None => code_sql::Target::Sqlite(home.join("billing.db")),
    };
    let db = match &target {
        code_sql::Target::Sqlite(p) => code_sql::Db::open_sqlite(p, code_sql::SqliteOptions { readers: 2, cache_kib: 2 << 10 })?,
        code_sql::Target::Postgres { url, schema } => {
            let pg = code_sql::PgOptions { max_connections: args.db_budget()?.billing, ca: args.code.code_db_ca.clone(), ..Default::default() };
            tokio::task::block_in_place(|| code_sql::Db::connect(url, schema, pg))?
        }
    };
    let machines: Option<Arc<dyn roll_billing::machines::MachinesApi>> = match roll_billing::machines::MachinesConfig::from_lookup(env) {
        Some(c) => Some(Arc::new(roll_billing::machines::Http::new(c).map_err(anyhow::Error::msg)?)),
        None => None,
    };
    let api = roll_billing::stripe::Http::new(&stripe).map_err(anyhow::Error::msg)?;
    let setup = roll_billing::StripeSetup { api: Arc::new(api), webhook_secret: stripe.webhook_secret.clone(), prices: stripe.prices.clone() };
    let mut cfg = roll_billing::Config::new(setup, machines, &args.web_url);
    if let Some(path) = env("ROLL_BILLING_PLANS").filter(|p| !p.trim().is_empty()) {
        let text = std::fs::read_to_string(path.trim()).map_err(|e| anyhow::anyhow!("ROLL_BILLING_PLANS: {e}"))?;
        cfg.plans = roll_billing::plans::Plans::from_json(&text).map_err(anyhow::Error::msg)?;
    }
    let billing = tokio::task::block_in_place(|| roll_billing::Billing::open(db, cfg, Arc::new(Orgs(workspace)), Arc::new(Leader(cluster))))?;
    billing.spawn(std::time::Duration::from_secs(30));
    tracing::info!(machines = %env("ROLL_MACHINES_API_KEY").is_some_and(|k| !k.trim().is_empty()), "billing on (Stripe)");
    Ok(Started { router: roll_billing::api::router(billing.clone()), billing: Some(billing) })
}
