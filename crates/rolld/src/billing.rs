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

impl Started {
    /// Its background work, once billing knows who is roll's own ([`Orgs::set_accounts`]): a pass
    /// before that holds an admin's own machines to free's limits, and puts them to sleep.
    pub fn run(billing: &Option<Arc<roll_billing::Billing>>) {
        if let Some(b) = billing {
            b.spawn(std::time::Duration::from_secs(30));
        }
    }
}

/// Orgs by id or name, from the workspace, and who is roll's own, from the workspace and the
/// people's accounts, as they are now.
pub struct Orgs {
    workspace: Arc<roll_workspace::Workspace>,
    accounts: OnceLock<Arc<roll_accounts::Accounts>>,
}

impl Orgs {
    pub fn new(workspace: Arc<roll_workspace::Workspace>) -> Self {
        Orgs { workspace, accounts: OnceLock::new() }
    }

    /// Accounts open after billing: until then nobody is an admin to billing.
    pub fn set_accounts(&self, accounts: Arc<roll_accounts::Accounts>) {
        let _ = self.accounts.set(accounts);
    }

    /// Whether `user` (`usr_…`) is an admin now, and still signs in.
    fn admin(&self, user: &str) -> Result<bool, String> {
        let Some(a) = self.accounts.get() else { return Ok(false) };
        match a.user(user) {
            Ok(u) => Ok(u.admin && !u.disabled),
            Err(roll_accounts::Error::NotFound(_)) => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }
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
        if code_control::names::ROLL_OWN.contains(&org.name.as_str()) {
            return Ok(Some(Internal::Roll));
        }
        let by = org.created_by.as_str();
        let operator = by == "operator" || by.starts_with("token:") || (by.starts_with("usr_") && self.admin(by)?);
        Ok(operator.then_some(Internal::Operator))
    }

    /// Whoever made an org, whether they're still in it: one that changes hands takes no second
    /// free month along.
    fn maker(&self, account: &str) -> Result<Option<String>, String> {
        if !account.starts_with("org_") {
            return Ok(account.starts_with("usr_").then(|| account.to_string()));
        }
        match self.workspace.org(roll_workspace::Scope::All, account) {
            Ok(o) => Ok(Some(o.created_by).filter(|by| by.starts_with("usr_"))),
            Err(roll_workspace::Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn payers(&self, account: &str) -> Result<Vec<roll_billing::Paid>, String> {
        let all = self.workspace.payers(account).map_err(|e| e.to_string())?;
        Ok(all.into_iter().map(|(payer, since, until)| roll_billing::Paid { payer, since, until }).collect())
    }

    fn pays_for(&self, account: &str) -> Result<Vec<String>, String> {
        self.workspace.pays_for(account).map_err(|e| e.to_string())
    }

    fn names(&self, org: &str) -> Result<Option<(String, String)>, String> {
        self.workspace.org_names(org).map_err(|e| e.to_string())
    }

    fn knows(&self, user: &str, payer: &str, org: &str) -> Result<bool, String> {
        self.workspace.knows_affiliation(user, payer, org).map_err(|e| e.to_string())
    }
}

/// Whether an org may be paid for by another (docs/orgs.md, "Affiliated organisations").
pub struct AffiliateRules(pub Arc<roll_billing::Billing>);

fn unread(e: roll_billing::Error) -> roll_workspace::Refusal {
    roll_workspace::Refusal { status: 503, code: "unavailable".into(), message: format!("reading billing: {e}") }
}

impl roll_workspace::AffiliateRules for AffiliateRules {
    fn may_be_paid_for(&self, org: &str) -> Result<(), roll_workspace::Refusal> {
        match self.0.bars_paying_for(org).map_err(unread)? {
            None => Ok(()),
            Some(why) => Err(roll_workspace::Refusal { status: 409, code: "has_plan".into(), message: format!("the organisation {why}") }),
        }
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
    let orgs = Arc::new(Orgs::new(workspace));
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
            steps::aside(|| code_sql::Db::connect(url, schema, pg))?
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
    let billing = steps::aside(|| roll_billing::Billing::open(db, cfg, orgs.clone(), Arc::new(Leader(cluster))))?;
    tracing::info!(machines = %env("ROLL_MACHINES_API_KEY").is_some_and(|k| !k.trim().is_empty()), "billing on (Stripe)");
    Ok(Started { router: roll_billing::api::router(billing.clone()), billing: Some(billing), orgs })
}
