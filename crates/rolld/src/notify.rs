//! Notifications in rolld (docs/notifications.md): always mounted. Its accounts are billing's (an
//! org, or a person's own), its people the org's as they are now, and its mail roll accounts'.
//!
//! On a node of its own the data is `notify.db` under `--home`; with the system database it's that
//! database's `notify` schema, shared by every node. The cluster's singleton `notify` sends.

use roll_notify::{Config, Mine, Notify, OnCall, Person, Sealer};
use roll_workspace::{Actor, Scope, Workspace, orgs::OrgRole};
use std::path::Path;
use std::sync::Arc;

struct People {
    workspace: Arc<Workspace>,
    accounts: Arc<roll_accounts::Accounts>,
}

#[async_trait::async_trait]
impl roll_notify::People for People {
    fn org_id(&self, org: &str) -> Result<Option<String>, String> {
        self.workspace.org_id(org).map_err(|e| e.to_string())
    }

    fn accounts_of(&self, user: &str) -> Result<Vec<Mine>, String> {
        let orgs = self.workspace.orgs(Scope::Member(user)).map_err(|e| e.to_string())?;
        let own = Mine { account: user.into(), org: None, admin: true };
        Ok(std::iter::once(own).chain(orgs.into_iter().map(|o| Mine { account: o.id, org: Some(o.name), admin: o.role.is_some_and(|r| r != OrgRole::Member) })).collect())
    }

    fn of(&self, account: &str) -> Result<Vec<Person>, String> {
        if !account.starts_with(roll_auth::roles::ORG_PREFIX) {
            return Ok(vec![Person { user: account.into(), admin: true }]);
        }
        let members = self.workspace.org_members(&Actor::operator(), account).map_err(|e| e.to_string())?;
        Ok(members.into_iter().filter(|m| !m.inactive).map(|m| Person { admin: m.role != OrgRole::Member, user: m.user }).collect())
    }

    fn mail_on(&self) -> bool {
        self.accounts.mail_available()
    }

    async fn mail(&self, user: &str, subject: &str, text: &str, unsubscribe: Option<&str>) -> Result<(), String> {
        let list = unsubscribe.map(|u| format!("<{u}>"));
        let headers: Vec<(&str, &str)> = list.iter().flat_map(|l| [("List-Unsubscribe", l.as_str()), ("List-Unsubscribe-Post", "List-Unsubscribe=One-Click")]).collect();
        let sent = self.accounts.mail_user_with(user, subject, text, &headers);
        match tokio::time::timeout(std::time::Duration::from_secs(20), sent).await {
            Ok(r) => r.map_err(|e| e.to_string()),
            Err(_) => Err("the mail server didn't answer in 20 s".into()),
        }
    }
}

/// The cluster's singleton, off the async workers (it may wait on the backend).
struct Leader(Arc<roll_cluster::Cluster>);

#[async_trait::async_trait]
impl roll_notify::Leader for Leader {
    async fn singleton(&self, name: &str) -> bool {
        let (c, name) = (self.0.clone(), name.to_string());
        tokio::task::spawn_blocking(move || c.singleton(&name)).await.unwrap_or(false)
    }
}

/// The deployment key; a node without one (a developer's) keeps a key of its own.
fn sealer(home: &Path, keys: Option<&roll_keyring::DeploymentKeys>) -> anyhow::Result<Sealer> {
    if let Some(k) = keys {
        return Ok(Sealer::new(k));
    }
    let path = home.join("notify.key");
    let key = match std::fs::read_to_string(&path) {
        Ok(k) => k,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key: String = roll_crypto::random_array::<32>().iter().map(|b| format!("{b:02x}")).collect();
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            std::io::Write::write_all(&mut o.open(&path)?, key.as_bytes())?;
            key
        }
        Err(e) => anyhow::bail!("reading notifications' key {}: {e}", path.display()),
    };
    Ok(Sealer::new(&roll_keyring::DeploymentKeys::new(key.into(), None, None).map_err(anyhow::Error::msg)?))
}

pub fn start(args: &crate::Args, home: &Path, workspace: Arc<Workspace>, accounts: Arc<roll_accounts::Accounts>, cluster: Arc<roll_cluster::Cluster>) -> anyhow::Result<Arc<Notify>> {
    let db = match args.code.cluster.system_database.as_deref().filter(|u| !u.is_empty()) {
        Some(url) => {
            let pg = code_sql::PgOptions { max_connections: args.db_budget()?.notify, ca: args.code.code_db_ca.clone(), ..Default::default() };
            tokio::task::block_in_place(|| code_sql::Db::connect(url, "notify", pg))?
        }
        None => code_sql::Db::open_sqlite(&home.join("notify.db"), code_sql::SqliteOptions { readers: 2, cache_kib: 2 << 10 })?,
    };
    let cfg = Config {
        web_url: args.web_url.trim_end_matches('/').to_string(),
        api_url: Some(accounts.config().api_url.clone()),
        on_call: OnCall::default(),
        allow_private: false,
    };
    let notify = tokio::task::block_in_place(|| Notify::open(db, cfg, sealer(home, args.deployment_key())?, Arc::new(People { workspace, accounts }), Arc::new(Leader(cluster))).map_err(anyhow::Error::from))?;
    // (A read region's replica writes nothing: the home sends.)
    if !crate::region::read_region(&args.region) {
        notify.spawn();
    }
    Ok(notify)
}
