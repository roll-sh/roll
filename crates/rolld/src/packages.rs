//! roll packages in rolld (docs/packages/README.md): its store, and who owners, callers and repos
//! are, from roll code, roll-access, accounts, the workspace and roll apps. Nothing about a caller
//! is cached: every request, and every use of a registry token, asks again here.

use packages_control::{Caller, OwnerInfo, Perm, RepoInfo, Subject};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use tracing::{info, warn};

/// What image names start with (`ROLL_PACKAGES_URL` unset): the edge's domain, else the
/// dashboard's URL when it's set (the dashboard proxies `/v2/` in development), else rolld's
/// public API address.
pub fn default_url(edge_domain: Option<&str>, web_url: &str, web_url_set: bool, api_public: &str) -> String {
    match edge_domain {
        Some(d) => format!("https://{d}"),
        None if web_url_set || web_url != crate::DEFAULT_WEB_URL => web_url.trim_end_matches('/').to_string(),
        None => api_public.trim_end_matches('/').to_string(),
    }
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn sha256_hex(s: &str) -> String {
    use roll_crypto::sha2::Digest;
    format!("{:x}", roll_crypto::sha2::Sha256::digest(s.as_bytes()))
}

pub struct PackagesNode {
    pub packages: Arc<packages_control::Packages>,
    /// roll apps, once it's up (trust for `apps:` handles).
    pub apps: Arc<OnceLock<Arc<apps_control::Apps>>>,
    owners: Arc<RollOwners>,
}

impl PackagesNode {
    /// Hand roll apps this registry: its images resolve in process, a trusted service pulls a
    /// private one with a login minted for it, and a moved tag checks the services following it
    /// now (README, "roll apps").
    pub fn connect_apps(&self, apps: Arc<apps_control::Apps>) {
        let _ = self.apps.set(apps.clone());
        apps.set_packages(Arc::new(AppsPulls { packages: self.packages.clone(), owners: self.owners.clone() }));
        let host = self.packages.config.host();
        self.packages.on_tag(Arc::new(move |full, _tag, _digest| {
            let (apps, repository) = (apps.clone(), format!("{host}/{full}"));
            tokio::spawn(async move {
                apps.roll_tag_moved(&repository).await;
            });
        }));
    }
}

/// roll apps' pulls from roll's own registry.
struct AppsPulls {
    packages: Arc<packages_control::Packages>,
    owners: Arc<RollOwners>,
}

/// `<host>/<owner>/<name>[:tag|@digest]` → (`owner/name`, the reference), the tag `latest` when
/// it names none.
fn split_image(image: &str) -> Option<(String, String)> {
    let (_, rest) = image.trim().split_once('/')?;
    let (name, reference) = match rest.split_once('@') {
        Some((n, d)) => (n, d),
        None => match rest.rsplit_once(':') {
            Some((n, t)) if !t.contains('/') => (n, t),
            _ => (rest, "latest"),
        },
    };
    (name.contains('/') && !reference.is_empty()).then(|| (name.to_ascii_lowercase(), reference.to_string()))
}

#[async_trait::async_trait]
impl apps_control::integrations::Packages for AppsPulls {
    fn host(&self) -> &str {
        self.packages.config.url.split_once("://").map_or(self.packages.config.url.as_str(), |(_, r)| r).split('/').next().unwrap_or_default()
    }

    async fn pull(&self, _project: &str, service: &str, image: &str) -> anyhow::Result<Option<apps_control::integrations::Pull>> {
        let host = self.packages.config.host();
        // One answer for "no such image" and "private to an owner this project doesn't stand
        // for": a project learns nothing about another owner's private packages.
        let why = format!("{image} isn't in roll's registry, or is private to an owner this service's project doesn't belong to: add a registry login for {host} to the service (a token of someone who can pull it)");
        let (packages, owners, service) = (self.packages.clone(), self.owners.clone(), service.to_string());
        // Whose the service's project is, said with every refusal alike (it's the caller's own
        // project, nothing of the package's): a project moved into an org stops pulling its
        // person's private packages, and a deploy after the move says why.
        let refused = {
            let (owners, service) = (owners.clone(), service.clone());
            move || anyhow::anyhow!("{why}{}", owners.project_note(&service))
        };
        let image = image.to_string();
        // (On the blocking pool: the note reads the apps store and the workspace.)
        tokio::task::spawn_blocking(move || {
            let Some((full, reference)) = split_image(&image) else { return Err(refused()) };
            let Some((digest, public)) = packages.resolve_image(&full, &reference) else { return Err(refused()) };
            let pinned = format!("{host}/{full}@{digest}");
            if public {
                return Ok(Some(apps_control::integrations::Pull { pinned, login: None }));
            }
            let owner = full.split('/').next().unwrap_or_default();
            let Some(o) = packages.owners.owner(owner).map_err(|e| anyhow::anyhow!(e))? else { return Err(refused()) };
            if !owners.service_trusted(&service, &o.id).map_err(|e| anyhow::anyhow!(e))? {
                return Err(refused());
            }
            let password = packages.mint_app_token(&service, &full)?;
            Ok(Some(apps_control::integrations::Pull { pinned, login: Some(apps_control::runtime::RegistryLogin { server: host.clone(), username: "roll-apps".into(), password }) }))
        })
        .await?
    }

    async fn push_login(&self, project: &str, service: &str, actor: Option<&str>) -> anyhow::Result<Result<apps_control::integrations::PushLogin, String>> {
        let (packages, owners, project, service, actor) = (self.packages.clone(), self.owners.clone(), project.to_string(), service.to_string(), actor.map(str::to_string));
        tokio::task::spawn_blocking(move || {
            let Some(apps) = owners.apps.get() else { return Ok(Err("roll apps isn't connected to roll's registry yet".into())) };
            let svc = apps.store.service(&service).map_err(|e| anyhow::anyhow!("{e}"))?;
            let p = owners.workspace.get(roll_workspace::Scope::All, &project).map_err(|e| anyhow::anyhow!("{e}"))?;
            let Some(owner_id) = owners.code_owner_of(&p.owner).map_err(|e| anyhow::anyhow!(e))? else {
                return Ok(Err(format!("the project {} is roll's own (or its person or org has no roll code owner), so no owner's packages hold its images", p.name)));
            };
            let Some(owner) = packages.owners.owner_by_id(&owner_id).map_err(|e| anyhow::anyhow!(e))? else { return Ok(Err("the project's roll code owner is gone".into())) };
            let full = format!("{}/{}/{}", owner.name, p.name, svc.name);
            if oci_proto::names::split_full_name(&full).is_none() {
                return Ok(Err(format!("{full} isn't a package name roll takes (a project or service named blobs, manifests, tags, referrers or uploads): rename it")));
            }
            // The rule the pull checks, asked once more: what's pushed here, the service pulls.
            if !owners.service_trusted(&service, &owner_id).map_err(|e| anyhow::anyhow!(e))? {
                return Ok(Err(format!("the project {} doesn't stand for {}", p.name, owner.name)));
            }
            let password = packages.mint_app_push_token(&service, &full, actor.as_deref())?;
            let host = packages.config.host();
            Ok(Ok(apps_control::integrations::PushLogin {
                repository: format!("{host}/{full}"),
                url: packages.config.url.trim_end_matches('/').to_string(),
                expires_in: packages_control::TOKEN_SECONDS as u64,
                login: apps_control::runtime::RegistryLogin { server: host, username: "roll-apps".into(), password },
            }))
        })
        .await?
    }
}

pub struct Deps {
    pub code: Arc<code_control::Code>,
    pub access: Arc<roll_access::Access>,
    pub accounts: Arc<roll_accounts::Accounts>,
    pub workspace: Arc<roll_workspace::Workspace>,
    pub billing: Option<Arc<roll_billing::Billing>>,
    pub cluster: Arc<roll_cluster::Cluster>,
}

/// Open roll packages: `packages.db` under `home` on a node alone, the system database's
/// `packages` schema in a cluster; blobs in the node's object storage.
pub async fn start(args: &crate::Args, home: &std::path::Path, storage: &pg_storage::StorageConfig, d: Deps) -> anyhow::Result<PackagesNode> {
    let single = d.cluster.backend_name() == "memory";
    // A fleet's nodes share one registry: a directory on one node isn't it.
    if !single && matches!(storage, pg_storage::StorageConfig::Local(_)) {
        anyhow::bail!("roll packages on a fleet needs shared object storage (ROLL_STORAGE_*), not a local directory: take `packages` out of ROLL_PRODUCTS or configure S3");
    }
    let db = match args.code.cluster.system_database.as_deref().filter(|u| !u.is_empty()) {
        Some(url) => {
            let pg = code_sql::PgOptions { max_connections: args.db_budget()?.packages, ca: args.code.code_db_ca.clone(), ..Default::default() };
            tokio::task::block_in_place(|| code_sql::Db::connect(url, "packages", pg))?
        }
        None => code_sql::Db::open_or_test(&code_sql::Target::Sqlite(home.join("packages.db")), "packages")?,
    };
    let objects = pg_storage::Objects::new_durable(storage)?;
    let web_set = std::env::var_os("ROLL_WEB_URL").is_some_and(|v| !v.is_empty());
    let api_public = args.code_public_url.clone().unwrap_or_else(|| format!("http://{}:{}", args.public_host, args.api.port()));
    let edge = crate::edge::Public::of(args).map(|p| p.hosts.domain);
    let url = env("ROLL_PACKAGES_URL").unwrap_or_else(|| default_url(edge.as_deref(), &args.web_url, web_set, &api_public));
    let mut config = packages_control::Config::new(&url, &args.web_url);
    config.data_url = env("ROLL_PACKAGES_DATA_URL").map(|u| u.trim_end_matches('/').to_string());
    let num = |k: &str| -> anyhow::Result<Option<u64>> { env(k).map(|v| v.parse::<u64>().map_err(|_| anyhow::anyhow!("{k}: {v:?} isn't a whole number"))).transpose() };
    if let Some(n) = num("ROLL_PACKAGES_MAX_BLOB_BYTES")? {
        config.max_blob_bytes = n.max(1);
    }
    if let Some(n) = num("ROLL_PACKAGES_MAX_UPLOADS")? {
        config.max_uploads = n.clamp(1, i64::MAX as u64) as i64;
    }
    if let Some(n) = num("ROLL_PACKAGES_ANON_RATE")? {
        config.anon_rate = n.clamp(1, u32::MAX as u64) as u32;
    }
    if let Some(n) = num("ROLL_PACKAGES_MINT_RATE")? {
        config.mint_rate = n.clamp(1, u32::MAX as u64) as u32;
    }
    info!(url = %config.url, data_url = ?config.data_url, "packages: the registry (ROLL_PACKAGES_URL)");
    let apps: Arc<OnceLock<Arc<apps_control::Apps>>> = Arc::default();
    let owners = Arc::new(RollOwners { code: d.code.clone(), workspace: d.workspace.clone(), accounts: d.accounts.clone(), apps: apps.clone() });
    // The tokens that open everything on this node: an admin handle holds while one still does.
    let admin_hashes: HashSet<String> = [env("ROLL_ADMIN_TOKEN"), d.code.config.admin_token.clone()].into_iter().flatten().map(|t| sha256_hex(t.trim())).collect();
    let credentials = Arc::new(RollCredentials { code: d.code.clone(), access: d.access.clone(), accounts: d.accounts.clone(), apps: apps.clone(), admin_hashes });
    let packages = tokio::task::block_in_place(|| packages_control::Packages::open(config, db, objects, owners.clone(), credentials))?;
    if let Some(b) = d.billing {
        packages.set_meter(b);
    }
    // Garbage collection, retention and metering on one node of a fleet at a time.
    let leader: Arc<dyn Fn() -> bool + Send + Sync> = {
        let cl = d.cluster.clone();
        Arc::new(move || single || cl.singleton("packages:jobs"))
    };
    packages_control::jobs::spawn(packages.clone(), leader);
    // Its registry tokens and upload capabilities found leaked (`rlpk_`) stop working.
    {
        let p = packages.clone();
        d.access.on_leaked(packages_control::TOKEN_PREFIX, move |secret, _why| p.revoke_leaked(secret).then(|| "a roll packages registry token".to_string()));
    }
    Ok(PackagesNode { packages, apps, owners })
}

/// Owners, repos and permissions from roll code; billing accounts from the workspace and
/// accounts; roll apps' services' trust from the workspace (README, "roll apps").
struct RollOwners {
    code: Arc<code_control::Code>,
    workspace: Arc<roll_workspace::Workspace>,
    accounts: Arc<roll_accounts::Accounts>,
    apps: Arc<OnceLock<Arc<apps_control::Apps>>>,
}

fn owner_info(o: code_control::model::Owner) -> OwnerInfo {
    OwnerInfo { id: o.id, name: o.name, kind: o.kind.as_str().to_string() }
}

fn repo_info(r: code_control::model::RepoRow) -> RepoInfo {
    let full_name = format!("{}/{}", r.owner, r.name);
    RepoInfo { id: r.id, owner_id: r.owner_id, name: r.name, full_name, public: r.visibility == code_control::model::Visibility::Public }
}

/// What a roll code caller may do to an owner's packages: its repo permission there, `Admin`
/// only when it manages the owner (never an agent's token).
fn perm_of(caller: &code_control::Caller, owner_id: &str) -> Perm {
    match code_control::Code::repo_permission(caller, owner_id) {
        Some(code_control::RepoPermission::Admin) if code_control::Code::manages(caller, owner_id) => Perm::Admin,
        Some(code_control::RepoPermission::Admin | code_control::RepoPermission::Write) => Perm::Write,
        Some(code_control::RepoPermission::Read) => Perm::Read,
        None => Perm::None,
    }
}

impl RollOwners {
    /// Whose `service`'s project is, for a refused pull (its own project only).
    fn project_note(&self, service: &str) -> String {
        let Some(apps) = self.apps.get() else { return String::new() };
        let Ok(s) = apps.store.service(service) else { return String::new() };
        match self.workspace.namespace(&s.project) {
            Ok(roll_workspace::Namespace::Org(org)) => format!(". Its project is in the org {org}: without a login its services pull only that org's private packages, not a person's (a project moved into an org since its last deploy stops pulling its person's)"),
            Ok(roll_workspace::Namespace::Person(_)) => ". Its project is a person's: without a login its services pull only that person's private packages, not an org's".to_string(),
            _ => String::new(),
        }
    }

    /// The roll code owner (`own_…`) a project's namespace stands for: a person's own (while they
    /// can sign in), an org's; none for the operator's projects, which stand for every owner and
    /// so for no one in particular.
    fn code_owner_of(&self, project_owner: &str) -> Result<Option<String>, String> {
        match roll_workspace::Namespace::of(project_owner) {
            roll_workspace::Namespace::Operator => Ok(None),
            roll_workspace::Namespace::Person(user) => {
                if self.accounts.person(&user).map_err(|e| e.to_string())?.is_none() {
                    return Ok(None);
                }
                self.accounts.code_owner_id(&user).map_err(|e| e.to_string())
            }
            roll_workspace::Namespace::Org(org) => match self.workspace.org(roll_workspace::Scope::All, &org) {
                Ok(o) => Ok(o.code_owner),
                Err(roll_workspace::Error::NotFound(_)) => Ok(None),
                Err(e) => Err(e.to_string()),
            },
        }
    }

    /// roll apps' trust rule (README, "roll apps"): a service's project stands for the package's
    /// owner when its namespace owns it: the operator's project, a person's whose own owner it
    /// is (and who can still sign in), or an org's whose code owner it is.
    fn service_trusted(&self, service: &str, owner_id: &str) -> Result<bool, String> {
        let Some(apps) = self.apps.get() else { return Ok(false) };
        let project = match apps.store.service(service) {
            Ok(s) => s.project,
            Err(_) => return Ok(false),
        };
        Ok(match self.workspace.namespace(&project) {
            Ok(roll_workspace::Namespace::Operator) => true,
            Ok(roll_workspace::Namespace::Person(user)) => {
                self.accounts.person(&user).map_err(|e| e.to_string())?.is_some() && self.accounts.code_owner_id(&user).map_err(|e| e.to_string())?.as_deref() == Some(owner_id)
            }
            Ok(roll_workspace::Namespace::Org(org)) => self.workspace.org_of_code_owner(owner_id).map_err(|e| e.to_string())?.as_deref() == Some(org.as_str()),
            Err(roll_workspace::Error::NotFound(_)) => false,
            Err(e) => return Err(e.to_string()),
        })
    }
}

#[async_trait::async_trait]
impl packages_control::Owners for RollOwners {
    fn owner(&self, name: &str) -> Result<Option<OwnerInfo>, String> {
        Ok(self.code.db.owner(name).map_err(|e| e.to_string())?.map(owner_info))
    }

    fn owner_by_id(&self, id: &str) -> Result<Option<OwnerInfo>, String> {
        Ok(self.code.db.owner_by_id(id).map_err(|e| e.to_string())?.map(owner_info))
    }

    fn moved(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self.code.db.owner_moved(name).map_err(|e| e.to_string())?.map(|o| o.name))
    }

    async fn permission(&self, who: &Subject, owner_id: &str) -> Result<Perm, String> {
        Ok(match who {
            Subject::Operator => Perm::Admin,
            Subject::Person(p) => perm_of(&self.code.session_caller(p).map_err(|e| e.to_string())?, owner_id),
            // Resolved on this request (a registry token's handle re-resolved): an owner token
            // reaches only its own owner, as roll code's do (no orgs).
            Subject::OwnerToken { owner_id: own, owner, token } => {
                perm_of(&code_control::Caller::Owner { id: own.clone(), name: owner.clone(), token: token.clone(), orgs: code_control::Orgs::default(), bot: None, repos: Default::default() }, owner_id)
            }
            // A pull login reads; a push login (`apps-push:`) writes, its token naming the
            // service's own package only.
            Subject::App { service, push } => match (self.service_trusted(service, owner_id)?, push) {
                (true, false) => Perm::Read,
                (true, true) => Perm::Write,
                (false, _) => Perm::None,
            },
            Subject::Anonymous => Perm::None,
        })
    }

    fn repo(&self, owner_id: &str, name: &str) -> Result<Option<RepoInfo>, String> {
        Ok(self.code.db.repo(owner_id, name).map_err(|e| e.to_string())?.map(repo_info))
    }

    fn repo_by_id(&self, id: &str) -> Result<Option<RepoInfo>, String> {
        Ok(self.code.db.repo_by_id(id).map_err(|e| e.to_string())?.map(repo_info))
    }

    /// As roll code's sandboxes bill (`workspace::SandboxNamespaces`): an org's owner is the
    /// org's account, a person's their own, anything else roll's (nothing recorded).
    fn account(&self, owner_id: &str) -> Result<Option<String>, String> {
        if let Some(org) = self.workspace.org_of_code_owner(owner_id).map_err(|e| e.to_string())? {
            return Ok(Some(org));
        }
        self.accounts.user_of_code_owner(owner_id).map_err(|e| e.to_string())
    }
}

/// Credentials: roll-access's grants (a roll token as a registry password), roll code's owner
/// tokens, the operator's token, roll apps' services.
struct RollCredentials {
    code: Arc<code_control::Code>,
    access: Arc<roll_access::Access>,
    accounts: Arc<roll_accounts::Accounts>,
    apps: Arc<OnceLock<Arc<apps_control::Apps>>>,
    admin_hashes: HashSet<String>,
}

const OPEN: &str = "admin:open";

impl RollCredentials {
    async fn grant(&self, id: &str, read_only: bool) -> Result<Option<Caller>, String> {
        let Some((grant, user, admin)) = self.access.grant_now(id, read_only).await.map_err(|e| e.to_string())? else { return Ok(None) };
        let subject = match user {
            // A person's own token acts as them, as they are now; an admin's is the operator's,
            // narrowed by its rules.
            Some(u) if !admin => match self.accounts.person(&u).map_err(|e| e.to_string())? {
                Some(p) => Subject::Person(p),
                None => return Ok(None),
            },
            _ => Subject::Operator,
        };
        let handle = if read_only { format!("grant-ro:{id}") } else { format!("grant:{id}") };
        Ok(Some(Caller { subject, grant: Some(grant), handle: Some(handle), internal: false }))
    }
}

#[async_trait::async_trait]
impl packages_control::Credentials for RollCredentials {
    async fn authenticate(&self, secret: Option<&str>) -> Result<Option<Caller>, String> {
        let secret = secret.map(str::trim).filter(|s| !s.is_empty());
        // A roll token as a registry password: the gate never saw it (Basic), so it's decided
        // here as the gate would.
        if let Some(s) = secret.filter(|s| roll_auth::is_grant_token(s)) {
            return match self.access.grant_of_secret(s).await.map_err(|e| e.to_string())? {
                Some((id, read_only)) => self.grant(&id, read_only).await,
                None => Ok(None),
            };
        }
        let code = self.code.clone();
        let s = secret.map(str::to_string);
        let caller = tokio::task::spawn_blocking(move || code.caller(s.as_deref())).await.map_err(|e| e.to_string())?;
        Ok(match caller {
            Ok(code_control::Caller::Admin) => Some(Caller::operator(Some(secret.map_or_else(|| OPEN.to_string(), |s| format!("admin:{}", sha256_hex(s)))))),
            // A bot's token (a turn's too) acts at the least of the bot's and its people's rights
            // per repo, and a turn's waits for its lowering before it's served: a registry login
            // carries neither, so it doesn't log in (as `resolve` refuses its handle).
            // (With roll lowering bots' turns; off, it logs in as it always did.)
            Ok(code_control::Caller::Owner { bot: Some(_), .. }) if self.code.lowers_turns() => None,
            Ok(code_control::Caller::Owner { id, name, token, .. }) => {
                let handle = format!("code:{id}:{}", sha256_hex(secret.unwrap_or_default()));
                Some(Caller { subject: Subject::OwnerToken { owner_id: id, owner: name, token }, grant: None, handle: Some(handle), internal: false })
            }
            // Review apps' tokens open no registry; nobody is nobody.
            Ok(_) | Err(code_control::Error::Unauthorized) => None,
            Err(e) => return Err(e.to_string()),
        })
    }

    async fn resolve(&self, handle: &str) -> Result<Option<Caller>, String> {
        if handle == OPEN {
            // Still open: roll code asks for no token.
            return Ok((!self.code.config.locked()).then(|| Caller::operator(Some(OPEN.into()))));
        }
        if let Some(h) = handle.strip_prefix("admin:") {
            return Ok(self.admin_hashes.contains(h).then(|| Caller::operator(Some(handle.to_string()))));
        }
        if let Some(id) = handle.strip_prefix("grant-ro:") {
            return self.grant(id, true).await;
        }
        if let Some(id) = handle.strip_prefix("grant:") {
            return self.grant(id, false).await;
        }
        if let Some(rest) = handle.strip_prefix("code:") {
            let Some((owner_id, hash)) = rest.split_once(':') else { return Ok(None) };
            let (code, hash, owner_id) = (self.code.clone(), hash.to_string(), owner_id.to_string());
            return tokio::task::spawn_blocking(move || -> Result<Option<Caller>, String> {
                let Some(t) = code.db.token_owner(&hash).map_err(|e| e.to_string())? else { return Ok(None) };
                // A bot's token (docs/code/bots.md §4.1) acts at the least of the bot's and its
                // people's rights per repo, which a registry login can't carry: it doesn't log in.
                if t.owner_id != owner_id || t.bot_id.is_some() || t.name.starts_with("agent:") || t.expires_at.is_some() {
                    return Ok(None);
                }
                let (own, token) = (t.owner_id, t.name);
                let Some(o) = code.db.owner_by_id(&own).map_err(|e| e.to_string())? else { return Ok(None) };
                Ok(Some(Caller { subject: Subject::OwnerToken { owner_id: o.id, owner: o.name, token }, grant: None, handle: Some(format!("code:{own}:{hash}")), internal: false }))
            })
            .await
            .map_err(|e| e.to_string())?;
        }
        // A push login's handle names who asked for it after the service (`apps-push:<svc>:<actor>`).
        let app = match (handle.strip_prefix("apps:"), handle.strip_prefix("apps-push:")) {
            (Some(s), _) => Some((s, false)),
            (_, Some(s)) => Some((s.split_once(':').map_or(s, |(svc, _)| svc), true)),
            _ => None,
        };
        if let Some((service, push)) = app {
            // The service still exists; whether its project trusts the package's owner is
            // `Owners::permission`'s, on every request. A pull is roll's own traffic (not egress);
            // a push is the person's image going up.
            let Some(apps) = self.apps.get() else { return Ok(None) };
            if apps.store.service(service).is_err() {
                return Ok(None);
            }
            return Ok(Some(Caller { subject: Subject::App { service: service.to_string(), push }, grant: None, handle: Some(handle.to_string()), internal: !push }));
        }
        warn!(handle = %handle.split(':').next().unwrap_or_default(), "packages: a credential handle of no known kind");
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::{default_url, split_image};

    #[test]
    fn an_image_splits_into_its_package_and_reference() {
        let s = |i: &str| split_image(i).map(|(a, b)| format!("{a} {b}"));
        assert_eq!(s("oci.roll.sh/Acme/shop/web:v1").as_deref(), Some("acme/shop/web v1"));
        assert_eq!(s("localhost:7171/acme/web").as_deref(), Some("acme/web latest"));
        assert_eq!(s("localhost:7171/acme/web@sha256:abc").as_deref(), Some("acme/web sha256:abc"));
        assert_eq!(s("localhost:7171/web"), None);
    }

    #[test]
    fn the_registry_url_follows_the_edge_then_the_dashboard_then_the_api() {
        let api = "http://127.0.0.1:7171";
        assert_eq!(default_url(Some("roll.sh"), "https://roll.sh", true, api), "https://roll.sh");
        assert_eq!(default_url(None, "http://localhost:3000/", true, api), "http://localhost:3000");
        assert_eq!(default_url(None, crate::DEFAULT_WEB_URL, false, api), api);
    }
}
