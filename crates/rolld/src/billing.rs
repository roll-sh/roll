//! roll billing in rolld (docs/billing.md): always mounted, on when Stripe is set
//! (`ROLL_STRIPE_SECRET_KEY` and `ROLL_STRIPE_WEBHOOK_SECRET`); without it every billing route
//! answers 503 `billing_off`. Machines (`ROLL_MACHINES_URL`, `ROLL_MACHINES_API_KEY`) are its
//! first usage feed and where plan quotas and spend-cap suspensions go.
//!
//! On a node of its own the data is `billing.db` under `--home`; with the system database it's
//! that database's `billing` schema, shared by every node. Its background work (polling usage,
//! pushing quotas, settling months) runs on the cluster's singleton `billing` only.
//!
//! roll's own accounts are billed nothing and held to no plan (docs/billing.md, "roll's own
//! accounts"): billing asks [`Orgs`] who they are on every read.

use roll_billing::Internal;
use std::path::Path;
use std::sync::{Arc, OnceLock};

pub struct Started {
    /// What other products ask before paid usage (`check_spend`): roll code's sandboxes on
    /// roll's machines.
    pub billing: Option<Arc<roll_billing::Billing>>,
    pub router: axum::Router,
    /// Who billing's accounts are; it learns the people once accounts are open
    /// ([`Orgs::set_accounts`]).
    pub orgs: Arc<Orgs>,
}

/// Orgs by id or name, from the workspace, and who is roll's own, from the workspace and the
/// people's accounts, as they are now.
pub struct Orgs {
    workspace: Arc<roll_workspace::Workspace>,
    accounts: OnceLock<Arc<roll_accounts::Accounts>>,
}

impl Orgs {
    /// Accounts open after billing: until then nobody is an admin to billing.
    pub fn set_accounts(&self, accounts: Arc<roll_accounts::Accounts>) {
        let _ = self.accounts.set(accounts);
    }

    /// Whether `user` (`usr_…`) is an admin now, and still signs in.
    fn admin(&self, user: &str) -> Result<bool, String> {
        self.accounts.get().map_or(Ok(false), |a| admin_now(a, user))
    }
}

/// Whether `user` (`usr_…`) is an admin now, and still signs in.
pub(crate) fn admin_now(accounts: &roll_accounts::Accounts, user: &str) -> Result<bool, String> {
    match accounts.user(user) {
        Ok(u) => Ok(u.admin && !u.disabled),
        Err(roll_accounts::Error::NotFound(_)) => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

/// Whether `org` is roll's own, and why: it holds roll's own names (`names::ROLL_OWN`), or the
/// operator made it (its token, or an admin's session: whoever made it an admin now, `admin`).
/// Billing's answer, and the orgs an admin's person owns in roll code (`workspace::OrgReach`).
pub(crate) fn roll_own_org(org: &roll_workspace::Org, admin: impl Fn(&str) -> Result<bool, String>) -> Result<Option<Internal>, String> {
    if code_control::names::ROLL_OWN.contains(&org.name.as_str()) {
        return Ok(Some(Internal::Roll));
    }
    let by = org.created_by.as_str();
    let operator = by == "operator" || by.starts_with("token:") || (by.starts_with("usr_") && admin(by)?);
    Ok(operator.then_some(Internal::Operator))
}

impl roll_billing::Directory for Orgs {
    fn org_id(&self, org: &str) -> Result<Option<String>, String> {
        self.workspace.org_id(org).map_err(|e| e.to_string())
    }

    /// roll's own: the org holding roll's own names (`names::ROLL_OWN`; the others lead to it), an
    /// org the operator made (its token, or an admin's session: whoever made it an admin now), and
    /// an admin's own namespace.
    fn internal(&self, account: &str) -> Result<Option<Internal>, String> {
        if account.starts_with("usr_") {
            return Ok(self.admin(account)?.then_some(Internal::Admin));
        }
        if !account.starts_with("org_") {
            return Ok(None);
        }
        let org = match self.workspace.org(roll_workspace::Scope::All, account) {
            Ok(o) => o,
            Err(roll_workspace::Error::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        roll_own_org(&org, |u| self.admin(u))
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
    let orgs = Arc::new(Orgs { workspace, accounts: OnceLock::new() });
    let Some(stripe) = roll_billing::stripe::StripeConfig::from_lookup(env).map_err(anyhow::Error::msg)? else {
        return Ok(Started { billing: None, router: roll_billing::api::off_router(), orgs });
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
    let billing = tokio::task::block_in_place(|| roll_billing::Billing::open(db, cfg, orgs.clone(), Arc::new(Leader(cluster))))?;
    billing.spawn(std::time::Duration::from_secs(30));
    tracing::info!(machines = %env("ROLL_MACHINES_API_KEY").is_some_and(|k| !k.trim().is_empty()), "billing on (Stripe)");
    Ok(Started { router: roll_billing::api::router(billing.clone()), billing: Some(billing), orgs })
}
