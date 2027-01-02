//! roll apps in rolld (docs/apps/README.md): `/v1/apps` on the API, the apps listener for
//! services' hostnames (`ROLL_APPS_LISTEN`), and each environment's own port in a range
//! (`ROLL_APPS_PORTS`, one node only). Instances and builds run in Docker on this host, or as
//! Fargate tasks and CodeBuild builds with `ROLL_APPS_RUNTIME=fargate`.
//!
//! What roll apps needs from the other products is adapted here: trees and the land log from
//! roll code, connection variables from roll postgres and roll redis, custom domains'
//! certificates from the edge (`ROLL_APPS_TLS`: Cloudflare for SaaS, or the active domains
//! handed to the edge's HTTP-01 orders and their state handed back).

use apps_control::integrations::{Branch, DomainTls, Doh, EdgeTls, Landing, Minted, NoTls, Resources, Revision, Sources};
use apps_control::model::{LinkKind, RestorePoint, TlsStatus};
use apps_control::store::{Sealer, Store};
use apps_control::{Apps, AppsConfig, Deps};
use async_trait::async_trait;
use clap::Args;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use tracing::{info, warn};

#[derive(Args, Clone, Debug)]
pub struct AppsArgs {
    /// Where services' hostnames (`<slug>.<ROLL_APPS_DOMAIN>`) and custom domains are served.
    #[arg(id = "apps_listen", long = "apps-listen", env = "ROLL_APPS_LISTEN", default_value = "127.0.0.1:7080")]
    pub listen: SocketAddr,
    /// Generated hostnames are `<slug>.<this>` (`up.roll.site` behind the edge).
    #[arg(id = "apps_domain", long = "apps-domain", env = "ROLL_APPS_DOMAIN")]
    pub domain: Option<String>,
    /// Give each environment a port of its own from this range (`58100-58199`), for machines
    /// without wildcard DNS. One node only.
    #[arg(id = "apps_ports", long = "apps-ports", env = "ROLL_APPS_PORTS")]
    pub ports: Option<String>,
    /// Where those ports listen (default: the apps listener's address).
    #[arg(id = "apps_ports_host", long = "apps-ports-host", env = "ROLL_APPS_PORTS_HOST")]
    pub ports_host: Option<std::net::IpAddr>,
    /// TCP services' ports (`run.tcp`): each environment of one gets a port from this range
    /// (`20000-20999`), on the apps listener's address; clients reach it at `ROLL_PUBLIC_HOST`.
    /// One node only.
    #[arg(id = "apps_tcp_ports", long = "apps-tcp-ports", env = "ROLL_APPS_TCP_PORTS")]
    pub tcp_ports: Option<String>,
    /// UDP services' ports (`run.udp`): each environment of one gets a UDP port from this range
    /// (`21000-21099`), on the apps listener's address. One node only.
    #[arg(id = "apps_udp_ports", long = "apps-udp-ports", env = "ROLL_APPS_UDP_PORTS")]
    pub udp_ports: Option<String>,
    /// DNS over HTTPS, for checking custom domains.
    #[arg(id = "apps_doh", long = "apps-doh", env = "ROLL_APPS_DOH", default_value = "https://cloudflare-dns.com/dns-query")]
    pub doh: String,
    /// Builds this node runs at once; more wait their turn (a build uses the CPUs and memory
    /// BuildKit asks for, which `docker build` can't limit per build).
    #[arg(id = "apps_builds", long = "apps-builds", env = "ROLL_APPS_BUILDS", default_value_t = 2)]
    pub builds: usize,
    /// The IPv4 range every Docker network of roll apps takes its subnet from (an environment's a
    /// /24: 256 environments in a /16). Not Postgres' nor previews' range, nor one the host routes
    /// (docs/apps/README.md, "Networks' addresses").
    #[arg(id = "apps_networks", long = "apps-networks", env = "ROLL_APPS_NETWORKS", default_value = "10.252.0.0/16", value_parser = apps_control::runtime::subnets::parse)]
    pub networks: apps_control::runtime::subnets::NetworkPool,
    /// The longest a build may take on this node, in minutes: a service's own `build.timeout_s`
    /// is held to it.
    #[arg(id = "apps_build_timeout", long = "apps-build-timeout", env = "ROLL_APPS_BUILD_TIMEOUT", default_value_t = 30)]
    pub build_timeout_min: u64,
    /// What an account (a person, or an org) may use of roll apps a month, in US dollars at roll's
    /// prices: past it its services stop until the month turns. roll's own have no limit. Unset: nobody has.
    #[arg(id = "apps_account_usd", long = "apps-account-usd", env = "ROLL_APPS_ACCOUNT_USD")]
    pub account_usd: Option<f64>,
    /// The most vCPUs a service may ask for, its CPU times its instances. Unset: no limit.
    #[arg(id = "apps_service_vcpus", long = "apps-service-vcpus", env = "ROLL_APPS_SERVICE_VCPUS")]
    pub service_vcpus: Option<f64>,
    /// Custom domains' certificates (docs/apps/README.md, "Networking").
    #[arg(id = "apps_tls", long = "apps-tls", env = "ROLL_APPS_TLS", value_enum, default_value_t = AppsTls::None)]
    pub tls: AppsTls,
    /// Plain SSH to instances: people's own `ssh`, `scp`, `sftp` and `rsync -e ssh`, signed in
    /// with an SSH key on their roll account (docs/apps/README.md, "Plain SSH, scp and rsync").
    /// Off unless set (`0.0.0.0:2222`).
    #[arg(id = "apps_ssh_listen", long = "apps-ssh-listen", env = "ROLL_APPS_SSH_LISTEN")]
    pub ssh_listen: Option<SocketAddr>,
    /// Where people reach it, `host[:port]`, when that isn't `ROLL_PUBLIC_HOST` and the
    /// listener's own port (a load balancer in front).
    #[arg(id = "apps_ssh_public", long = "apps-ssh-public", env = "ROLL_APPS_SSH_PUBLIC")]
    pub ssh_public: Option<String>,
    /// Load balancers in front of the SSH listener, as CIDRs or addresses, comma separated: their
    /// connections must start with a PROXY protocol v2 header, whose client address every limit,
    /// the sign-in throttle and the gate's network rules use. Without it a balancer must keep
    /// clients' addresses (AWS NLB's client IP preservation), or every client is the balancer.
    #[arg(id = "apps_ssh_proxy_from", long = "apps-ssh-proxy-from", env = "ROLL_APPS_SSH_PROXY_FROM", value_delimiter = ',')]
    pub ssh_proxy_from: Vec<String>,
    /// Where Docker builds keep their layers (docs/apps/README.md, "A layer cache every node
    /// reads"): `auto` reads and writes each project's in roll storage on a fleet whose nodes run
    /// storage, else only each builder's own; `remote` and `local` choose.
    #[arg(id = "apps_build_layers", long = "apps-build-layers", env = "ROLL_APPS_BUILD_LAYERS", value_enum, default_value_t = BuildLayers::Auto)]
    pub build_layers: BuildLayers,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum BuildLayers {
    /// In roll storage on a fleet (several nodes) that runs it; each builder's own on one node.
    #[default]
    Auto,
    /// In roll storage whenever this node runs it.
    Remote,
    /// Each builder's own only.
    Local,
}

/// roll storage's control routes, in process as roll's own work in the operator's account (on a
/// fleet they reach the metadata's owner): the layer cache's bucket, role, sessions and deletes.
struct StorageRoutes(crate::secrets::Api);

#[async_trait::async_trait]
impl apps_control::layer_cache::StorageControl for StorageRoutes {
    async fn call(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> anyhow::Result<(u16, serde_json::Value)> {
        let method = axum::http::Method::from_bytes(method.as_bytes())?;
        let (status, v) = self.0.call_async(method, path, body).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok((status.as_u16(), v))
    }
}

/// The layer cache's endpoint for this node's builds: its own S3 listener on loopback (every node
/// running storage answers there), or None when builds keep only their builders' layers.
fn layer_cache_endpoint(choice: BuildLayers, storage_here: bool, single: bool, listeners: &[(&'static str, std::net::SocketAddr)]) -> Option<String> {
    let wanted = match choice {
        BuildLayers::Local => false,
        BuildLayers::Remote => true,
        BuildLayers::Auto => !single,
    };
    let s3 = listeners.iter().find(|(n, _)| *n == "s3").map(|(_, a)| *a)?;
    (wanted && storage_here).then(|| {
        let ip = if s3.ip().is_unspecified() { std::net::IpAddr::from([127, 0, 0, 1]) } else { s3.ip() };
        format!("http://{}", std::net::SocketAddr::new(ip, s3.port()))
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum AppsTls {
    /// None: custom domains are served as the edge's certificates allow (or in the clear
    /// without the edge).
    #[default]
    None,
    /// The edge orders one per active custom domain over ACME HTTP-01: a node alone, with
    /// `ROLL_EDGE_HTTP` reachable on port 80 and `ROLL_ACME_DIRECTORY`.
    Acme,
    /// Cloudflare for SaaS custom hostnames on the site zone (`ROLL_CLOUDFLARE_API_TOKEN`), with
    /// `up.<site>` as the zone's fallback origin: the fleet.
    Cloudflare,
}

/// A customer's own Cloudflare, with their token for one call (`…/domains/{host}/configure`):
/// roll-edge's client, its host fixed, no redirects, its answers bounded.
struct CloudflareDns;

#[async_trait]
impl apps_control::integrations::DnsWriter for CloudflareDns {
    async fn put_record(&self, token: &str, kind: &str, name: &str, content: &str, replace: bool) -> anyhow::Result<Vec<String>> {
        anyhow::ensure!(!token.trim().is_empty(), "the secret holding the Cloudflare token is empty");
        let cf = roll_edge::acme::Cloudflare::new(token, self.api())?;
        cf.put_record(kind, name, content, "roll apps: this domain's record", replace).await
    }

    fn api(&self) -> &'static str {
        roll_edge::acme::Cloudflare::API
    }
}

/// Cloudflare for SaaS as roll apps' certificate provider.
struct SaasTls(roll_edge::saas::CustomHostnames);

#[async_trait]
impl DomainTls for SaasTls {
    async fn ensure(&self, host: &str) -> anyhow::Result<Option<(TlsStatus, Option<String>)>> {
        use roll_edge::saas::HostnameCert;
        Ok(Some(match self.0.ensure(host).await? {
            // Only an apex needs the record: any other name has its CNAME.
            HostnameCert::Pending(p) => match p.proof.filter(|_| apps_control::model::is_apex(host)) {
                Some((name, value)) if p.why.is_none() => (TlsStatus::Pending, Some(apps_control::model::proof_missing(&name, &value, host))),
                _ => (TlsStatus::Pending, p.why),
            },
            HostnameCert::Issued => (TlsStatus::Issued, None),
            HostnameCert::Failed(why) => (TlsStatus::Failed, Some(why)),
        }))
    }

    async fn remove(&self, host: &str) -> anyhow::Result<()> {
        self.0.delete(host).await
    }
}

/// roll apps' active custom domains, for the edge's HTTP-01 certificates, and their state back.
struct AppsDomains(Arc<Apps>);

impl roll_edge::domains::CustomDomains for AppsDomains {
    fn active(&self) -> futures::future::BoxFuture<'_, anyhow::Result<Vec<String>>> {
        Box::pin(async move { self.0.active_custom_domains().await.map_err(|e| anyhow::anyhow!("{e}")) })
    }

    fn report<'a>(&'a self, host: &'a str, state: &'a roll_edge::domains::CertState) -> futures::future::BoxFuture<'a, ()> {
        use roll_edge::domains::CertState;
        let (tls, error) = match state {
            CertState::Issued { .. } => (TlsStatus::Issued, None),
            CertState::Failed(why) => (TlsStatus::Failed, Some(why.clone())),
        };
        Box::pin(async move {
            if let Err(e) = self.0.set_domain_tls(host, tls, error).await {
                warn!(host, error = %e, "apps: a custom domain's certificate state wasn't kept");
            }
        })
    }
}

/// The certificate provider `ROLL_APPS_TLS` names.
fn domain_tls(args: &crate::Args, single: bool) -> anyhow::Result<Arc<dyn DomainTls>> {
    let e = &args.edge;
    Ok(match args.apps.tls {
        AppsTls::None => Arc::new(NoTls),
        AppsTls::Acme => {
            anyhow::ensure!(e.enabled, "ROLL_APPS_TLS=acme needs the edge (ROLL_EDGE=1), which serves the certificates");
            anyhow::ensure!(single, "ROLL_APPS_TLS=acme is for a node alone (the node holding an HTTP-01 token must answer it); on a fleet use cloudflare");
            Arc::new(EdgeTls)
        }
        AppsTls::Cloudflare => {
            anyhow::ensure!(e.enabled, "ROLL_APPS_TLS=cloudflare needs the edge (ROLL_EDGE=1), Cloudflare's fallback origin");
            let token = e.cloudflare_api_token.as_deref().ok_or_else(|| anyhow::anyhow!("ROLL_APPS_TLS=cloudflare needs ROLL_CLOUDFLARE_API_TOKEN (SSL and Certificates edit on the site zone)"))?;
            let cf = Arc::new(roll_edge::acme::Cloudflare::new(token, &e.cloudflare_api)?);
            let hosts = e.hostnames();
            Arc::new(SaasTls(roll_edge::saas::CustomHostnames::new(cf, &hosts.site_domain, vec![hosts.domain.clone(), hosts.site_domain.clone()])))
        }
    })
}

fn parse_ports(s: &str) -> anyhow::Result<(u16, u16)> {
    let (a, b) = s.split_once('-').ok_or_else(|| anyhow::anyhow!("ROLL_APPS_PORTS is a range like 58100-58199"))?;
    let (a, b): (u16, u16) = (a.trim().parse()?, b.trim().parse()?);
    anyhow::ensure!(a > 0 && a <= b && b - a < 2000, "ROLL_APPS_PORTS is a range of at most 2000 ports");
    Ok((a, b))
}

/// roll code's GitHub App for roll apps' Git URL services on its host: which installation sees a
/// repository, short-lived installation tokens, commit statuses.
struct CodeGitHub(Arc<code_control::Code>);

#[async_trait]
impl apps_control::integrations::GitHubApp for CodeGitHub {
    fn host(&self) -> Option<String> {
        self.0.github_host()
    }
    async fn installation_for(&self, owner: &str, repo: &str) -> anyhow::Result<Option<u64>> {
        Ok(self.0.github_installation_for(owner, repo).await?)
    }
    async fn git_login(&self, installation: u64, owner: &str, repo: &str) -> anyhow::Result<(String, String)> {
        Ok(self.0.github_git_login(installation, owner, repo).await?)
    }
    async fn status(&self, installation: u64, owner: &str, repo: &str, sha: &str, s: &apps_control::integrations::CommitStatus) -> anyhow::Result<()> {
        Ok(self.0.github_commit_status(installation, owner, repo, sha, s.state, &s.context, &s.description, s.target_url.as_deref()).await?)
    }
    async fn deployment(&self, installation: u64, owner: &str, repo: &str, sha: &str, environment: &str, production: bool, transient: bool) -> anyhow::Result<u64> {
        Ok(self.0.github_deployment(installation, owner, repo, sha, environment, "roll apps", production, transient).await?)
    }
    async fn deployment_status(&self, installation: u64, owner: &str, repo: &str, deployment: u64, state: &str, url: Option<&str>, description: &str) -> anyhow::Result<()> {
        Ok(self.0.github_deployment_status(installation, owner, repo, deployment, state, url, description).await?)
    }
    async fn ci(&self, installation: u64, owner: &str, repo: &str, sha: &str) -> anyhow::Result<apps_control::integrations::Ci> {
        use apps_control::integrations::Ci;
        Ok(match self.0.github_ci(installation, owner, repo, sha).await? {
            None => Ci::None,
            Some(Ok(true)) => Ci::Passed,
            Some(Ok(false)) => Ci::Pending,
            Some(Err(which)) => Ci::Failed(which),
        })
    }
}

/// roll code's model providers as roll apps' explainer: the repo's owner's provider (their own
/// key, else the server's within their cap), metered on their account as `explain`.
struct CodeExplainer(Arc<code_control::Code>);

#[async_trait]
impl apps_control::integrations::Explainer for CodeExplainer {
    async fn ask(&self, repo: &str, system: &str, user: &str, schema: &serde_json::Value) -> apps_control::Result<Option<(serde_json::Value, String)>> {
        use apps_control::Error as E;
        let ask = code_control::ai::ModelAsk { kind: "explain", system: system.into(), user: user.into(), schema: schema.clone(), schema_name: "explanation" };
        match self.0.ask_model(repo, &ask).await {
            Ok(a) => Ok(a.json.map(|j| (j, a.model))),
            Err(code_control::Error::Unprocessable(m) | code_control::Error::NotFound(m)) => Err(E::Conflict(m)),
            Err(code_control::Error::Moved(to)) => Err(E::Conflict(format!("the repository moved to {to}: point the service at it"))),
            Err(code_control::Error::Unavailable(m)) => Err(E::Unavailable(m)),
            Err(e) => Err(E::Internal(e.to_string())),
        }
    }
}

/// roll code as roll apps' source of trees and landings.
#[derive(Clone)]
struct CodeSources(Arc<code_control::Code>);

impl CodeSources {
    fn repo(&self, full: &str) -> anyhow::Result<code_control::model::RepoRow> {
        let (o, n) = full.split_once('/').ok_or_else(|| anyhow::anyhow!("a repo is owner/name"))?;
        self.0.find_repo(o, n).map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn revision_of(&self, repo: &code_control::model::RepoRow, cs: &code_store::ChangesetId) -> anyhow::Result<Revision> {
        let (commit, _) = self.0.store.derive_git(&repo.id, cs)?;
        let message = self.0.store.changeset(&repo.id, cs)?.map(|c| c.summary()).unwrap_or_default();
        Ok(Revision { sha: commit.to_string(), message })
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(f).await?
}

/// [`crate::secrets::Internal`] on this node's roll Postgres: a data copy's SQL as the project's
/// superuser, through pg-control's `SqlAs::Internal`, never the console's query route. Made on
/// the runtime, called from [`blocking`]'s thread.
fn copy_sql(c: Arc<pg_control::Control>) -> impl Fn(&str, &str) -> roll_secrets::Result<Option<crate::secrets::Rows>> + Send + 'static {
    let rt = tokio::runtime::Handle::current();
    move |endpoint, sql| match rt.block_on(c.query(endpoint, sql, pg_control::SqlAs::Internal)) {
        Ok(results) => Ok(Some(results.into_iter().flat_map(|r| r.rows).collect())),
        Err(pg_control::control::ControlError::NotFound(_)) => Ok(None),
        Err(e) => Err(roll_secrets::Error::Link(e.to_string())),
    }
}

#[async_trait]
impl Sources for CodeSources {
    fn listen_landings(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.0.store.listen_landings()
    }

    async fn resolve(&self, repo: &str, branch: Option<&str>) -> anyhow::Result<Revision> {
        let (this, repo, branch) = (self.clone(), repo.to_string(), branch.map(str::to_string));
        blocking(move || {
            let r = this.repo(&repo)?;
            let b = branch.unwrap_or_else(|| r.default_branch.clone());
            let cs = this.0.store.get_ref(&r.id, &code_store::full_ref(&b))?.ok_or_else(|| anyhow::anyhow!("nothing has landed on {b} yet"))?;
            this.revision_of(&r, &cs)
        })
        .await
    }

    async fn default_branch(&self, repo: &str) -> anyhow::Result<String> {
        let (this, repo) = (self.clone(), repo.to_string());
        blocking(move || Ok(this.repo(&repo)?.default_branch)).await
    }

    async fn revision(&self, repo: &str, rev: &str) -> anyhow::Result<Revision> {
        let (this, repo, rev) = (self.clone(), repo.to_string(), rev.to_string());
        blocking(move || {
            let r = this.repo(&repo)?;
            let rev = if rev == "HEAD" { r.default_branch.clone() } else { rev };
            let cs = this.0.store.resolve(&r.id, &rev)?.ok_or_else(|| anyhow::anyhow!("no revision {rev}"))?;
            this.revision_of(&r, &cs)
        })
        .await
    }

    async fn materialize(&self, repo: &str, revision: &str, dir: &Path) -> anyhow::Result<()> {
        let (this, repo_s, rev) = (self.clone(), repo.to_string(), revision.to_string());
        let (r, cs) = blocking(move || {
            let r = this.repo(&repo_s)?;
            let cs = this.0.store.resolve(&r.id, &rev)?.ok_or_else(|| anyhow::anyhow!("no revision {rev}"))?;
            Ok((r, cs))
        })
        .await?;
        self.0.store.materialize(&r.id, &cs, dir).await?;
        Ok(())
    }

    async fn landings(&self, after: i64, limit: usize) -> anyhow::Result<Vec<Landing>> {
        let this = self.clone();
        blocking(move || {
            let mut names: HashMap<String, Option<code_control::model::RepoRow>> = HashMap::new();
            let mut out = Vec::new();
            for (seq, l) in this.0.store.land_log(after, limit)? {
                let Some(branch) = l.ref_name.strip_prefix("refs/heads/") else {
                    // Tags and roll's own refs (`refs/roll/…`) never deploy.
                    out.push(Landing { seq, repo: String::new(), branch: String::new(), revision: Revision { sha: String::new(), message: String::new() }, author: None });
                    continue;
                };
                let row = names.entry(l.repo.clone()).or_insert_with(|| this.0.repo_by_id(&l.repo).ok()).clone();
                let Some(r) = row else { continue };
                // Who the deployment it makes names: the landed commit's author; and its whole
                // message (a `[skip ci]` is often in the body, not the summary).
                let cs = this.0.store.changeset(&l.repo, &l.changeset).ok().flatten();
                let author = cs.as_ref().map(|c| c.author.name()).filter(|n| !n.is_empty());
                let message = cs.map(|c| String::from_utf8_lossy(&c.message).into_owned()).filter(|m| !m.is_empty()).unwrap_or_else(|| l.summary.clone());
                out.push(Landing { seq, repo: r.full_name(), branch: branch.to_string(), revision: Revision { sha: l.git_commit.to_string(), message }, author });
            }
            Ok(out)
        })
        .await
    }

    async fn head(&self) -> anyhow::Result<i64> {
        let this = self.clone();
        blocking(move || this.0.store.land_log_head()).await
    }

    async fn gitlink(&self, repo: &str, revision: &str, path: &str) -> anyhow::Result<Option<String>> {
        let (this, repo_s, rev, path) = (self.clone(), repo.to_string(), revision.to_string(), path.to_string());
        blocking(move || {
            let r = this.repo(&repo_s)?;
            let cs = this.0.store.resolve(&r.id, &rev)?.ok_or_else(|| anyhow::anyhow!("no revision {rev}"))?;
            Ok(this.0.store.entry(&r.id, &cs, &path)?.filter(|e| e.file_mode() == Some(code_store::Mode::Gitlink)).map(|e| e.oid.to_string()))
        })
        .await
    }

    fn git_base(&self) -> Option<String> {
        Some(self.0.config.git_url.trim_end_matches('/').to_string())
    }

    async fn public(&self, repo: &str) -> anyhow::Result<bool> {
        let (this, repo) = (self.clone(), repo.to_string());
        blocking(move || Ok(this.repo(&repo).is_ok_and(|r| r.visibility == code_control::model::Visibility::Public))).await
    }

    async fn read_file(&self, repo: &str, revision: &str, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let (this, repo_s, rev) = (self.clone(), repo.to_string(), revision.to_string());
        let (r, cs) = blocking(move || {
            let r = this.repo(&repo_s)?;
            let cs = this.0.store.resolve(&r.id, &rev)?.ok_or_else(|| anyhow::anyhow!("no revision {rev}"))?;
            Ok((r, cs))
        })
        .await?;
        // A symlink or a submodule isn't a file here, and a big one isn't config.
        let f = self.0.store.read_file_within(&r.id, &cs, path, 64 << 10).await?.file();
        Ok(f.filter(|f| f.mode.is_file()).map(|f| f.data.to_vec()))
    }

    fn any_path_matches(&self, patterns: &[String], paths: &[String]) -> bool {
        let patterns: Vec<code_control::review::pattern::Pattern> = patterns.iter().filter_map(|p| code_control::review::pattern::Pattern::new(p)).collect();
        paths.iter().any(|p| code_control::review::pattern::any_match(&patterns, p))
    }

    async fn touches(&self, repo: &str, from: &str, to: &str, patterns: &[String]) -> anyhow::Result<bool> {
        let (this, repo, from, to) = (self.clone(), repo.to_string(), from.to_string(), to.to_string());
        let patterns: Vec<code_control::review::pattern::Pattern> = patterns.iter().filter_map(|p| code_control::review::pattern::Pattern::new(p)).collect();
        blocking(move || {
            let r = this.repo(&repo)?;
            let at = |rev: &str| this.0.store.resolve(&r.id, rev)?.ok_or_else(|| anyhow::anyhow!("no revision {rev}"));
            let (a, b) = (at(&from)?, at(&to)?);
            Ok(this.0.store.compare(&r.id, &a, &b)?.iter().any(|d| code_control::review::pattern::any_match(&patterns, d.path.as_str())))
        })
        .await
    }

    async fn commits(&self, repo: &str, from: &str, to: &str, limit: usize) -> anyhow::Result<Option<(Vec<apps_control::integrations::CommitInfo>, bool)>> {
        let (this, repo, from, to) = (self.clone(), repo.to_string(), from.to_string(), to.to_string());
        blocking(move || {
            let r = this.repo(&repo)?;
            let at = |rev: &str| this.0.store.resolve(&r.id, rev)?.ok_or_else(|| anyhow::anyhow!("no revision {rev}"));
            let (a, b) = (at(&from)?, at(&to)?);
            // One past the limit: whether there are more than it shows.
            let log = this.0.store.log(&r.id, &b, &code_store::LogQuery { limit: limit + 1, ..Default::default() })?;
            let mut out = Vec::new();
            let mut reached = false;
            for c in log {
                if c.id == a {
                    reached = true;
                    break;
                }
                if out.len() == limit {
                    break;
                }
                let sha = match c.git_commit {
                    Some(o) => o.to_string(),
                    None => this.0.store.derive_git(&r.id, &c.id)?.0.to_string(),
                };
                out.push(apps_control::integrations::CommitInfo { sha, summary: c.summary, author: c.author.name() });
            }
            Ok(Some((out, reached)))
        })
        .await
    }

    async fn set_status(&self, repo: &str, sha: &str, st: &apps_control::integrations::CommitStatus) -> anyhow::Result<()> {
        let (this, repo, sha) = (self.clone(), repo.to_string(), sha.to_string());
        let body = serde_json::json!({ "state": st.state, "context": st.context, "description": st.description, "target_url": st.target_url });
        blocking(move || {
            let r = this.repo(&repo)?;
            this.0.post_status(&code_control::Caller::Admin, &r, &sha, &body).map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(())
        })
        .await
    }

    /// Outside CI's commit statuses, and roll CI's own checks on the landed head (its post-merge
    /// run): a failure in either fails it, then either pending holds it.
    async fn ci(&self, repo: &str, sha: &str) -> anyhow::Result<apps_control::integrations::Ci> {
        use apps_control::integrations::Ci;
        use code_control::ci::Landed;
        let r = {
            let (this, repo) = (self.clone(), repo.to_string());
            blocking(move || this.repo(&repo)).await?
        };
        let ours = self.0.landed_ci(&r, sha).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let theirs = self.outside_statuses(r.clone(), sha.to_string()).await?;
        Ok(match (ours, theirs) {
            (Landed::Failed(which), _) => Ci::Failed(which),
            (_, f @ Ci::Failed(_)) => f,
            (Landed::Pending, _) | (_, Ci::Pending) => Ci::Pending,
            (Landed::Held(why), _) => Ci::Held(why),
            (_, h @ Ci::Held(_)) => h,
            (Landed::Passed, _) => Ci::Passed,
            // The covering head's outside statuses decide too.
            (Landed::Covered(head), _) => match self.outside_statuses(r, head.clone()).await? {
                Ci::Failed(ctx) => Ci::Held(format!("it has no checks of its own, and the head checked with it ({}) failed {ctx}", &head[..head.len().min(12)])),
                Ci::Pending => Ci::Pending,
                h @ Ci::Held(_) => h,
                _ => Ci::PassedAt(head),
            },
            (Landed::None, theirs) => theirs,
        })
    }

    /// Outside CI's commit statuses alone: a landing on a branch roll CI's post-merge run never
    /// checks (it runs on the default branch's).
    async fn statuses(&self, repo: &str, sha: &str) -> anyhow::Result<apps_control::integrations::Ci> {
        let r = {
            let (this, repo) = (self.clone(), repo.to_string());
            blocking(move || this.repo(&repo)).await?
        };
        self.outside_statuses(r, sha.to_string()).await
    }
}

impl CodeSources {
    /// What outside CI's commit statuses say of `sha`.
    async fn outside_statuses(&self, r: code_control::model::RepoRow, sha: String) -> anyhow::Result<apps_control::integrations::Ci> {
        use apps_control::integrations::Ci;
        let this = self.clone();
        blocking(move || {
            let v = this.0.get_statuses(&r, &sha).map_err(|e| anyhow::anyhow!("{e}"))?;
            // Deploy statuses aren't checks of the code: roll apps' own, and roll previews'
            // (`roll/preview`, about a preview environment: pending while it waits for a slot,
            // failed for roll's own reasons), which would otherwise hold production back.
            let check = |ctx: &str| !ctx.starts_with("roll/apps") && !ctx.starts_with("roll/preview");
            let theirs: Vec<&serde_json::Value> = v["statuses"].as_array().into_iter().flatten().filter(|s| check(s["context"].as_str().unwrap_or(""))).collect();
            Ok(if theirs.is_empty() {
                Ci::None
            } else if let Some(f) = theirs.iter().find(|s| matches!(s["state"].as_str(), Some("failure" | "error"))) {
                Ci::Failed(f["context"].as_str().unwrap_or("a check").to_string())
            } else if theirs.iter().any(|s| s["state"] == "pending") {
                Ci::Pending
            } else {
                Ci::Passed
            })
        })
        .await
    }
}

/// The data products' connection variables for links.
struct RollResources {
    postgres: Option<Arc<pg_control::Control>>,
    redis: Option<Arc<redis_control::Control>>,
    /// rolld's own API (its address and the operator's token): a stream's routes answer there
    /// on any node, forwarded to the stream's owner on a fleet.
    api: (String, Option<String>, reqwest::Client),
    /// The products' routes in process, for links that issue credentials of their own (a
    /// bucket's key, a stream's, a NoSQL database's): roll secrets' providers, as its managed
    /// links use them.
    products: crate::secrets::Api,
    /// rolld's own API as roll previews' branch adapters call it (on a fleet each call reaches
    /// the data's owner): an environment's own data (`data: "branch"`). None in tests.
    branches: Option<Arc<crate::previews::Api>>,
    /// What a search link reads and issues through: a cluster owned by someone outside the
    /// project it's at home in isn't linked (roll secrets' `SearchGuard`). None in tests.
    search_guard: Option<Arc<crate::secrets::SearchGuard>>,
    /// roll-access, once rolld has opened it (after roll apps): what decides whether a caller may
    /// rewind a database before a rollback with its data changes anything.
    access: Arc<std::sync::OnceLock<Arc<roll_access::Access>>>,
    /// roll previews, once rolld has started it (after roll apps): an environment's own data is
    /// branched as the project's previews say (their data mode and masks per resource).
    previews: Arc<std::sync::OnceLock<Arc<roll_previews::Engine>>>,
    /// Whether roll previews runs on this node (it does wherever roll code does): with it, a
    /// branch waits for its settings and masks; without it a branch is a full copy, unmasked and
    /// recorded so (protected for members).
    previews_here: bool,
}

/// A restore point's database: its product's restore route and the body that goes back to it.
/// How long a rollback with its data waits for one database's restore route.
const REWIND_WITHIN: std::time::Duration = std::time::Duration::from_secs(20 * 60);

/// `backup`: the name what it holds now is kept under (Postgres' backup branch, Redis' archive's
/// suffix), so a retry with the same name keeps that one rather than making another.
fn restore_call(p: &RestorePoint, backup: Option<&str>) -> anyhow::Result<(String, serde_json::Value)> {
    match p.kind {
        LinkKind::Postgres => {
            let branch = p.branch.as_deref().ok_or_else(|| anyhow::anyhow!("its restore point names no branch"))?;
            let lsn = p.lsn.as_deref().ok_or_else(|| anyhow::anyhow!("its restore point has no WAL position"))?;
            Ok((format!("/v1/projects/{}/branches/{branch}/restore", p.r#ref), serde_json::json!({ "lsn": lsn, "timeline": p.timeline, "backup_name": backup })))
        }
        LinkKind::Redis => Ok((format!("/v1/redis/databases/{}/restore", p.branch.as_deref().unwrap_or(&p.r#ref)), serde_json::json!({ "at": p.at, "archive": backup }))),
        k => anyhow::bail!("roll {} can't rewind it", k.as_str()),
    }
}

impl RollResources {
    /// The Postgres branch a link's restore point is on: the environment's own, else the main one.
    async fn postgres_branch(&self, r#ref: &str, branch: Option<&str>) -> anyhow::Result<(Arc<pg_control::Control>, String)> {
        match branch {
            Some(b) => Ok((self.postgres.clone().ok_or_else(|| anyhow::anyhow!("roll postgres isn't on this node"))?, b.to_string())),
            None => self.postgres_main(r#ref).await.map(|(c, main, _)| (c, main.id)),
        }
    }

    /// A Postgres project's main (root) branch and its primary endpoint's id, from roll
    /// postgres' own records: nothing here wakes the compute.
    async fn postgres_main(&self, r#ref: &str) -> anyhow::Result<(Arc<pg_control::Control>, pg_control::store::Branch, String)> {
        let c = self.postgres.clone().ok_or_else(|| anyhow::anyhow!("roll postgres isn't on this node"))?;
        let r = r#ref.to_string();
        blocking(move || {
            let project = c.store.project(&r)?.ok_or_else(|| anyhow::anyhow!("no Postgres project {r}"))?;
            let main = c.store.branches(&project.id)?.into_iter().find(|b| b.parent_id.is_none()).ok_or_else(|| anyhow::anyhow!("{r} has no main branch"))?;
            let ep = c.store.endpoints(&project.id)?.into_iter().find(|e| e.branch_id == main.id && e.is_primary()).ok_or_else(|| anyhow::anyhow!("{r} has no endpoint"))?;
            Ok((c, main, ep.id))
        })
        .await
    }

    /// The primary endpoint of a Postgres link's branch (the environment's own, else the main
    /// one), from roll postgres' own records and only among the linked project's: nothing wakes.
    async fn pg_endpoint(&self, r#ref: &str, branch: Option<&str>) -> anyhow::Result<String> {
        let c = self.postgres.clone().ok_or_else(|| anyhow::anyhow!("roll postgres isn't on this node"))?;
        let (r, b) = (r#ref.to_string(), branch.map(str::to_string));
        blocking(move || {
            let project = c.store.project(&r)?.ok_or_else(|| anyhow::anyhow!("no Postgres project {r}"))?;
            let b = match b {
                Some(b) => b,
                None => c.store.branches(&project.id)?.into_iter().find(|b| b.parent_id.is_none()).ok_or_else(|| anyhow::anyhow!("{r} has no main branch"))?.id,
            };
            let ep = c.store.endpoints(&project.id)?.into_iter().find(|e| e.branch_id == b && e.is_primary()).ok_or_else(|| anyhow::anyhow!("its branch has no endpoint"))?;
            Ok(ep.id)
        })
        .await
    }

    /// A followed copy's target: the project's main endpoint and its server's major version.
    /// None: the project, its main branch or its endpoint is gone.
    async fn follow_target(&self, r#ref: &str) -> anyhow::Result<Option<(Arc<pg_control::Control>, String, u32)>> {
        let c = self.postgres.clone().ok_or_else(|| anyhow::anyhow!("roll postgres isn't on this node"))?;
        let r = r#ref.to_string();
        blocking(move || {
            let Some(project) = c.store.project(&r)? else { return Ok(None) };
            let Some(main) = c.store.branches(&project.id)?.into_iter().find(|b| b.parent_id.is_none()) else { return Ok(None) };
            let Some(ep) = c.store.endpoints(&project.id)?.into_iter().find(|e| e.branch_id == main.id && e.is_primary()) else { return Ok(None) };
            Ok(Some((c, ep.id, project.pg_version)))
        })
        .await
    }

    /// roll previews' branch adapter for a link's kind: its own role for a Postgres branch (never
    /// the project's superuser), a parent check before adopting or deleting a name, the product's
    /// owner reached through the API.
    fn brancher(&self, kind: LinkKind) -> Option<Box<dyn roll_previews::ports::Brancher>> {
        use crate::previews::data;
        let api = (**self.branches.as_ref()?).clone();
        Some(match kind {
            LinkKind::Postgres => Box::new(data::Postgres(api, data::Su::Internal(self.postgres.clone()?))),
            LinkKind::Redis => Box::new(data::Redis(api)),
            LinkKind::Nosql => Box::new(data::Nosql(api)),
            LinkKind::Bucket => Box::new(data::Bucket(api)),
            LinkKind::Stream => Box::new(data::Stream(api)),
            LinkKind::Queue => Box::new(data::Queue(api)),
            LinkKind::Search => Box::new(data::Search(api)),
            _ => return None,
        })
    }

    /// What a link to `kind` sets through roll secrets' provider for it: each live field read
    /// now, and (`label`: the credential's name in the product) each credential issued once,
    /// its handles kept to revoke, and which variables those are. None: a kind that has no
    /// provider.
    async fn provided(&self, kind: LinkKind, r#ref: &str, label: Option<String>, options: apps_control::integrations::LinkOptions) -> anyhow::Result<Option<Provided>> {
        use roll_secrets::links::{Link, Mode};
        let Some(p) = crate::secrets::link_provider(&self.products, kind.as_str(), self.search_guard.clone()) else { return Ok(None) };
        let r = r#ref.to_string();
        blocking(move || {
            let fields = p.fields_for(&r);
            let mut vars = Vec::new();
            let mut issued_vars = Vec::new();
            let mut issued: Vec<(String, roll_secrets::links::Issued)> = Vec::new();
            let mut made = || -> anyhow::Result<()> {
                for (field, mode) in p.suggested_for(&r) {
                    let Some(f) = fields.iter().find(|f| f.field == field) else { continue };
                    let link = Link { kind: kind.as_str().to_string(), r#ref: r.clone(), field: field.to_string(), mode, options: options.clone() };
                    let value = match (mode, &label) {
                        (Mode::Live, _) => p.read(&r, field, &link)?,
                        // Listing what a link sets: only what's read, never a credential made.
                        (_, None) => continue,
                        (_, Some(label)) => {
                            let cred = f.credential.unwrap_or(field);
                            if !issued.iter().any(|(c, _)| c == cred) {
                                issued.push((cred.to_string(), p.issue(&r, cred, &link, label, None)?));
                            }
                            let parts = &issued.iter().find(|(c, _)| c == cred).expect("issued").1.parts;
                            issued_vars.push(f.suggest.to_string());
                            parts.get(field).cloned().ok_or_else(|| anyhow::anyhow!("{} issued no {field}", kind.as_str()))?
                        }
                    };
                    vars.push((f.suggest.to_string(), value.expose().to_string()));
                }
                Ok(())
            };
            let result = made();
            let handles = serde_json::Value::Array(issued.iter().map(|(_, i)| i.handle.clone()).collect());
            if let Err(e) = result {
                // What was issued before the failure goes again: nothing is left behind.
                for (_, i) in &issued {
                    let _ = p.revoke(&r, &i.handle);
                }
                return Err(e);
            }
            Ok(Some(Provided { vars, handles, issued: issued_vars }))
        })
        .await
    }
}

/// What a provider gave a link: every variable, the handles to revoke what it issued, and
/// which variables those issued credentials are.
struct Provided {
    vars: Vec<(String, String)>,
    handles: serde_json::Value,
    issued: Vec<String>,
}

/// The connection a followed copy's subscription dials its source with, through `relay`
/// (`RollResources::copy_subscribe`): always TLS (pg-control's `subscriptions::sslmode`). A
/// source named by a host name is dialed as that name at the relay's address, so TLS checks (and
/// SNI names) the real server; one named by an address, by the relay's name.
fn follow_conninfo(source: &apps_control::integrations::FollowSource, relay: &pg_control::Egress) -> anyhow::Result<String> {
    let named = source.host.trim_start_matches('[').trim_end_matches(']');
    // `prefer` would fall back to plain text across the internet.
    let sslmode = pg_control::subscriptions::sslmode(&source.sslmode).map_err(|e| anyhow::anyhow!(e))?;
    let addr = relay.addr.to_string();
    let mut parts = vec![("port", "5432"), ("user", source.user.as_str()), ("password", source.password.as_str()), ("dbname", source.database.as_str()), ("sslmode", sslmode), ("channel_binding", source.channel_binding.as_str()), ("application_name", "roll-data-copy"), ("connect_timeout", "10")];
    if named.parse::<std::net::IpAddr>().is_err() {
        parts.extend([("host", named), ("hostaddr", addr.as_str())]);
    } else {
        parts.push(("host", relay.host.as_str()));
    }
    if !source.options.is_empty() {
        parts.push(("options", source.options.as_str()));
    }
    // Verified against the server's own roots: there's no file of the tenant's on it.
    if matches!(sslmode, "verify-ca" | "verify-full") {
        parts.push(("sslrootcert", "system"));
    }
    pg_control::subscriptions::conninfo(&parts).map_err(|e| anyhow::anyhow!(e))
}

/// A roll tasks tenant's API under rolld's (the default tenant's is rolld's own `/v1/tasks`).
fn tasks_prefix(tenant: &str) -> String {
    if tenant == "default" { String::new() } else { format!("/t/{}", urlencoding::encode(tenant)) }
}

impl RollResources {
    /// The relay out the subscription `name` on `endpoint` (`ref`'s) dials `source` through,
    /// running (`Control::open_egress`): it forwards to the address the copy checked, else (one
    /// of roll's own, or private addresses allowed) the host's name resolved here. pg-control
    /// checks it again.
    async fn follow_relay(&self, c: &Arc<pg_control::Control>, endpoint: &str, r#ref: &str, name: &str, source: &apps_control::integrations::FollowSource) -> anyhow::Result<pg_control::Egress> {
        let named = source.host.trim_start_matches('[').trim_end_matches(']');
        let ip = match (source.hostaddr.parse::<std::net::IpAddr>(), named.parse::<std::net::IpAddr>()) {
            (Ok(ip), _) | (_, Ok(ip)) => ip,
            _ => {
                let mut found: Vec<SocketAddr> = tokio::net::lookup_host((named, source.port)).await.map_err(|_| anyhow::anyhow!("the source's host didn't resolve"))?.collect();
                found.sort_by_key(|a| !a.is_ipv4());
                found.first().map(|a| a.ip()).ok_or_else(|| anyhow::anyhow!("the source's host didn't resolve"))?
            }
        };
        let (c2, e) = (c.clone(), endpoint.to_string());
        let project = blocking(move || Ok(c2.endpoint_or_404(&e)?.project_id)).await?;
        c.open_egress(&project, name, SocketAddr::new(ip, source.port), source.allow_private).await.map_err(|e| anyhow::anyhow!("the source can't be followed from postgres {ref}: {e}"))
    }

    /// The subscription `name` made on `endpoint` (`ref`'s), dialing the source through `relay`
    /// ([`Resources::copy_subscribe`]): disabled, its tables checked, then enabled.
    #[allow(clippy::too_many_arguments)]
    async fn subscribe_through(&self, c: &Arc<pg_control::Control>, endpoint: &str, r#ref: &str, name: &str, publication: &str, source: &apps_control::integrations::FollowSource, relay: &pg_control::Egress) -> anyhow::Result<()> {
        let endpoint = endpoint.to_string();
        let conninfo = follow_conninfo(source, relay)?;
        let scrub = |e: String| if source.password.len() >= 4 { e.replace(&source.password, "<redacted>") } else { e };
        let make = pg_control::subscriptions::create_sql(name, publication, &conninfo).map_err(|e| anyhow::anyhow!(e))?;
        // One a try before this left goes first: a subscription's name is the database's once.
        let gone = pg_control::subscriptions::drop_sql(name).map_err(|e| anyhow::anyhow!(e))?;
        c.query(&endpoint, &gone, pg_control::SqlAs::Internal).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        // Its own batch goes first on the session: a statement is reported (pg_stat_activity) and
        // logged whole before any SET beside it runs.
        c.query_internal_after(&endpoint, pg_control::subscriptions::FIRST, &make).await.map_err(|e| anyhow::anyhow!("{}", scrub(e.to_string())))?;
        // Disabled until the tables it took are the app's own; whatever goes wrong from here, it goes.
        let checked = async {
            let refused = pg_control::subscriptions::refused_sql(name).map_err(|e| anyhow::anyhow!(e))?;
            let rows: Vec<Vec<Option<String>>> = c.query(&endpoint, &refused, pg_control::SqlAs::Internal).await.map_err(|e| anyhow::anyhow!("{e}"))?.into_iter().flat_map(|r| r.rows).filter(|r| r.len() == 4).collect();
            if !rows.is_empty() {
                // The target's own names, shown only as far as they're plain.
                let plain = |v: &Option<String>| v.as_deref().unwrap_or("").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(63).collect::<String>();
                let named: Vec<String> = rows
                    .iter()
                    .take(3)
                    .map(|r| {
                        let whose = match (r[2].as_deref(), r[3].as_deref()) {
                            (_, Some("true")) => "a superuser's".to_string(),
                            (None, _) => "no role's".to_string(),
                            _ => format!("{}'s", plain(&r[2])),
                        };
                        format!("{}.{} ({whose})", plain(&r[0]), plain(&r[1]))
                    })
                    .collect();
                anyhow::bail!(
                    "the source publishes {}{} that postgres {ref} has as a system table or as a role's other than the ones that own the app's tables, which a subscription must never write: publish only the app's tables (CREATE PUBLICATION … FOR TABLE …, then --publication)",
                    named.join(", "),
                    if rows.len() > 3 { ", …" } else { "" }
                );
            }
            // roll never runs REFRESH PUBLICATION: the tables checked above are all it ever writes.
            let enable = pg_control::subscriptions::enable_sql(name).map_err(|e| anyhow::anyhow!(e))?;
            c.query(&endpoint, &enable, pg_control::SqlAs::Internal).await.map(drop).map_err(|e| anyhow::anyhow!("{e}"))
        };
        if let Err(e) = checked.await {
            if let Err(dropped) = c.query(&endpoint, &gone, pg_control::SqlAs::Internal).await {
                warn!(endpoint = %endpoint, subscription = name, error = %dropped, "dropping a refused subscription");
            }
            return Err(e);
        }
        Ok(())
    }


    /// A tasks tenant's own call as the operator: its JSON answer, or why not (a tenant that
    /// isn't there is an error naming it).
    async fn tasks_call(&self, method: axum::http::Method, path: String, body: Option<serde_json::Value>) -> anyhow::Result<serde_json::Value> {
        let api = self.products.clone();
        blocking(move || {
            let (st, v) = api.call_status(method, &path, body).map_err(|e| anyhow::anyhow!("{e}"))?;
            anyhow::ensure!(st.is_success(), "roll tasks answered {st}: {}", v["error"].as_str().or(v["message"].as_str()).unwrap_or_default());
            Ok(v)
        })
        .await
    }

    /// Whether roll tasks' `tenant` has the API key `id`, asked as the operator. A tenant that's gone has none; tasks that is
    /// off on this node, or doesn't answer, is an error.
    async fn tasks_has_key(&self, tenant: &str, id: &str) -> anyhow::Result<bool> {
        let (api, path) = (self.products.clone(), format!("{}/v1/tasks/api-keys", tasks_prefix(tenant)));
        let (status, v) = blocking(move || api.call_status(axum::http::Method::GET, &path, None).map_err(|e| anyhow::anyhow!("{e}"))).await?;
        if crate::secrets::product_gone(status, &v) {
            return Ok(false);
        }
        let keys = v.as_array().filter(|_| status.is_success()).ok_or_else(|| anyhow::anyhow!("roll tasks' keys of {tenant} couldn't be listed: {status}"))?;
        Ok(keys.iter().any(|k| k["id"] == id))
    }

    /// A drain's data stream on a roll search cluster, through search's console as the operator
    /// (its owner node on a fleet): roll apps' index template `name` (put again each time, so
    /// it follows roll's), the stream (there already is fine) and its retention.
    async fn drain_stream(&self, cluster: &str, name: &'static str, template: serde_json::Value, stream: &str, retention_days: u32) -> anyhow::Result<()> {
        let (api, path, stream) = (self.products.clone(), format!("/v1/search/clusters/{cluster}/request"), stream.to_string());
        blocking(move || {
            let console = |method: &str, at: &str, body: serde_json::Value| -> anyhow::Result<(u64, String)> {
                let (st, v) = api.call_status(axum::http::Method::POST, &path, Some(serde_json::json!({ "method": method, "path": at, "body": body }))).map_err(|e| anyhow::anyhow!("{e}"))?;
                anyhow::ensure!(st.is_success(), "roll search answered {st}: {}", v["error"].as_str().unwrap_or_default());
                Ok((v["status"].as_u64().unwrap_or(0), v["body"].as_str().unwrap_or_default().chars().take(300).collect()))
            };
            let (s, b) = console("PUT", &format!("/_index_template/{name}"), template)?;
            anyhow::ensure!(s == 200, "its index template: {s} {b}");
            let (s, b) = console("PUT", &format!("/_data_stream/{stream}"), serde_json::Value::Null)?;
            anyhow::ensure!(s == 200 || b.contains("resource_already_exists_exception"), "the data stream: {s} {b}");
            let (s, b) = console("PUT", &format!("/_data_stream/{stream}/_lifecycle"), serde_json::json!({ "data_retention": format!("{retention_days}d") }))?;
            anyhow::ensure!(s == 200, "its retention: {s} {b}");
            Ok(())
        })
        .await
    }
}

#[async_trait]
impl Resources for RollResources {
    /// A group's lag on a stream, as the broker's `GET /v1/streams/{s}/groups/{g}` adds it up
    /// (committed offsets against high watermarks), asked of rolld's own API: on a fleet that
    /// forwards to the stream's owner, the only node whose numbers are right.
    async fn backlog(&self, stream: &str, group: &str) -> anyhow::Result<u64> {
        let (base, token, http) = &self.api;
        let enc = |s: &str| urlencoding::encode(s).into_owned();
        let mut req = http.get(format!("{base}/v1/streams/{}/groups/{}", enc(stream), enc(group)));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        anyhow::ensure!(resp.status().is_success(), "the stream answered {}", resp.status());
        let v: serde_json::Value = resp.json().await?;
        Ok(v["lag"].as_i64().unwrap_or(0).max(0) as u64)
    }

    /// A queue's messages, ready and unacknowledged, as roll queues' `GET
    /// /v1/queues/vhosts/{v}/queues/{q}` counts them, asked of rolld's own API (a queue another
    /// node runs is counted from its owner's stats).
    async fn depth(&self, vhost: &str, queue: &str) -> anyhow::Result<u64> {
        let (base, token, http) = &self.api;
        let enc = |s: &str| urlencoding::encode(s).into_owned();
        let mut req = http.get(format!("{base}/v1/queues/vhosts/{}/queues/{}", enc(vhost), enc(queue)));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        anyhow::ensure!(resp.status().is_success(), "the queue answered {}", resp.status());
        let v: serde_json::Value = resp.json().await?;
        v["messages"].as_u64().ok_or_else(|| anyhow::anyhow!("the queue answered no message count"))
    }

    /// A list's length or a sorted set's due members in a roll Redis, by roll Redis' own
    /// `POST /v1/redis/databases/{id}/command` on rolld's API (forwarded to the database's owner
    /// on a fleet). Only `LLEN` and `ZCOUNT` are ever sent; a key of another type is an error.
    async fn redis_length(&self, redis: &str, what: &apps_control::model::RedisLength) -> anyhow::Result<u64> {
        use apps_control::model::RedisLength;
        let (base, token, http) = &self.api;
        let command = match what {
            RedisLength::List(key) => serde_json::json!(["LLEN", key]),
            RedisLength::Due(key) => serde_json::json!(["ZCOUNT", key, "-inf", (code_sql::now_ms() / 1000).to_string()]),
        };
        let mut req = http.post(format!("{base}/v1/redis/databases/{}/command", urlencoding::encode(redis))).json(&serde_json::json!({ "command": command }));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        anyhow::ensure!(resp.status().is_success(), "the Redis answered {}", resp.status());
        let v: serde_json::Value = resp.json().await?;
        if let Some(e) = v["error"].as_str() {
            anyhow::bail!("{}", e.chars().take(200).collect::<String>());
        }
        v["result"].as_u64().ok_or_else(|| anyhow::anyhow!("the Redis answered no count"))
    }

    /// A server-managed group's next records (`GET …/topics/{t}/records?group=`, committed only
    /// by `commit`), keys, values and headers as base64 so bytes come back as they were.
    async fn read_group(&self, stream: &str, topic: &str, group: &str, consumer: &str, wait_ms: u64, limit: usize) -> anyhow::Result<Vec<apps_control::integrations::StreamRecord>> {
        use base64::Engine;
        let (base, token, http) = &self.api;
        let enc = |s: &str| urlencoding::encode(s).into_owned();
        let url = format!(
            "{base}/v1/streams/{}/topics/{}/records?group={}&consumer={}&commit=manual&lease_ms=60000&encoding=base64&wait_ms={wait_ms}&limit={limit}",
            enc(stream),
            enc(topic),
            enc(group),
            enc(consumer)
        );
        let mut req = http.get(url).timeout(std::time::Duration::from_millis(wait_ms + 30_000));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        anyhow::ensure!(resp.status().is_success(), "the stream answered {}", resp.status());
        let v: serde_json::Value = resp.json().await?;
        let b64 = |v: &serde_json::Value| v.as_str().and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok());
        Ok(v["records"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| apps_control::integrations::StreamRecord {
                partition: r["partition"].as_i64().unwrap_or(0) as i32,
                offset: r["offset"].as_i64().unwrap_or(0),
                timestamp: r["timestamp"].as_i64().unwrap_or(0),
                key: b64(&r["key"]),
                value: b64(&r["value"]),
                headers: r["headers"].as_array().into_iter().flatten().filter_map(|h| Some((h["key"].as_str()?.to_string(), b64(&h["value"]).unwrap_or_default()))).collect(),
            })
            .collect())
    }

    async fn commit(&self, stream: &str, topic: &str, group: &str, consumer: &str, partition: i32, offset: i64) -> anyhow::Result<()> {
        let (base, token, http) = &self.api;
        let enc = |s: &str| urlencoding::encode(s).into_owned();
        let body = serde_json::json!({ "consumer": consumer, "offsets": [{ "topic": topic, "partition": partition, "offset": offset }] });
        let mut req = http.post(format!("{base}/v1/streams/{}/groups/{}/commit", enc(stream), enc(group))).json(&body);
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        anyhow::ensure!(resp.status().is_success(), "the stream answered {}", resp.status());
        Ok(())
    }

    async fn leave(&self, stream: &str, group: &str, consumer: &str) -> anyhow::Result<()> {
        let (base, token, http) = &self.api;
        let enc = |s: &str| urlencoding::encode(s).into_owned();
        let mut req = http.delete(format!("{base}/v1/streams/{}/groups/{}/consumers/{}", enc(stream), enc(group), enc(consumer)));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        anyhow::ensure!(resp.status().is_success() || resp.status() == reqwest::StatusCode::NOT_FOUND, "the stream answered {}", resp.status());
        Ok(())
    }

    async fn produce(&self, stream: &str, topic: &str, r: &apps_control::integrations::StreamRecord) -> anyhow::Result<()> {
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let (base, token, http) = &self.api;
        let enc = |s: &str| urlencoding::encode(s).into_owned();
        let headers: Vec<serde_json::Value> = r.headers.iter().map(|(k, v)| serde_json::json!({ "key": k, "value_base64": b64(v) })).collect();
        let mut rec = serde_json::json!({ "headers": headers });
        if let Some(k) = &r.key {
            rec["key_base64"] = b64(k).into();
        }
        if let Some(v) = &r.value {
            rec["value_base64"] = b64(v).into();
        }
        let mut req = http.post(format!("{base}/v1/streams/{}/topics/{}/records", enc(stream), enc(topic))).json(&serde_json::json!({ "records": [rec] }));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        anyhow::ensure!(resp.status().is_success(), "the stream answered {}", resp.status());
        Ok(())
    }

    /// An environment's own branch of a linked resource, named `name` (apps' own, unguessable):
    /// made through roll previews' adapter for its kind, connected with the branch's own
    /// credentials. `kept`: what deletes it again, the branch's id and name and what it kept.
    /// Postgres: the branch's WAL position now, from its running compute (`pg_current_wal_lsn`, as
    /// the project's superuser through `SqlAs::Internal`), else where its WAL in object storage
    /// ends (a suspended compute writes nothing). Redis: the time now, which its point-in-time
    /// restore goes back to. Neither copies anything.
    async fn restore_point(&self, kind: LinkKind, r#ref: &str, branch: Option<&str>) -> anyhow::Result<Option<RestorePoint>> {
        let at = code_sql::now_ms() / 1000;
        match kind {
            LinkKind::Postgres => {
                let (c, b) = self.postgres_branch(r#ref, branch).await?;
                let history = c.history(&b).await.map_err(|e| anyhow::anyhow!("{e}"))?;
                let (c2, b2) = (c.clone(), b.clone());
                let ep = blocking(move || c2.store.endpoint_for_branch(&b2)).await?.ok_or_else(|| anyhow::anyhow!("its branch has no endpoint"))?;
                let live = match ep.state {
                    pg_control::store::EndpointState::Running => {
                        let r = c.query(&ep.id, "SELECT pg_catalog.pg_current_wal_lsn()::text", pg_control::SqlAs::Internal).await.map_err(|e| anyhow::anyhow!("{e}"))?;
                        r.last().and_then(|r| r.rows.first()).and_then(|r| r.first().cloned().flatten())
                    }
                    _ => None,
                };
                let lsn = live.or(history.flush_lsn).ok_or_else(|| anyhow::anyhow!("its branch has no history yet"))?;
                Ok(Some(RestorePoint { kind, r#ref: r#ref.to_string(), branch: Some(b), at, lsn: Some(lsn), timeline: history.timeline, error: None }))
            }
            LinkKind::Redis => {
                let c = self.redis.clone().ok_or_else(|| anyhow::anyhow!("roll redis isn't on this node"))?;
                let db = branch.unwrap_or(r#ref).to_string();
                blocking(move || c.get(&db).map(drop).map_err(|e| anyhow::anyhow!("{e}"))).await?;
                Ok(Some(RestorePoint { kind, r#ref: r#ref.to_string(), branch: branch.map(str::to_string), at, lsn: None, timeline: None, error: None }))
            }
            _ => Ok(None),
        }
    }

    /// Inside the product's history window: what its restore route would refuse, asked first.
    async fn rewindable(&self, p: &RestorePoint) -> anyhow::Result<()> {
        match p.kind {
            LinkKind::Postgres => {
                let (c, b) = self.postgres_branch(&p.r#ref, p.branch.as_deref()).await?;
                let history = c.history(&b).await.map_err(|e| anyhow::anyhow!("{e}"))?;
                match history.start {
                    Some(start) if start <= p.at => Ok(()),
                    Some(start) => anyhow::bail!("its history now starts at {start}, after the restore point"),
                    None => anyhow::bail!("it has no history to rewind through"),
                }
            }
            LinkKind::Redis => {
                let c = self.redis.clone().ok_or_else(|| anyhow::anyhow!("roll redis isn't on this node"))?;
                let db = p.branch.clone().unwrap_or_else(|| p.r#ref.clone());
                let (c2, db2) = (c.clone(), db.clone());
                let d = blocking(move || c2.get(&db2).map_err(|e| anyhow::anyhow!("{e}"))).await?;
                let oldest = (code_sql::now_ms() / 1000 - d.history_retention_s).max(d.created_at);
                anyhow::ensure!(p.at >= oldest, "its restore window now starts at {oldest}, after the restore point");
                // Nothing written to it yet: nothing to go back through (and nothing to undo).
                anyhow::ensure!(c.has_history(&db).await.map_err(|e| anyhow::anyhow!("{e}"))?, "it has no history yet (nothing has been written to it)");
                Ok(())
            }
            k => anyhow::bail!("roll {} can't rewind it", k.as_str()),
        }
    }

    /// roll-access decides it as it would `who`'s own request to the restore route (the
    /// catalogue's row: `delete` on the database, since a rewind drops what came since).
    async fn may_rewind(&self, who: &apps_control::integrations::Acting, p: &RestorePoint) -> bool {
        use apps_control::integrations::Acting as A;
        let (acting, agent) = match who {
            A::Operator => return true,
            A::Person(u) => (u.clone(), false),
            A::Grant(g) => (g.clone(), false),
            A::Agent(g) => (g.clone(), true),
        };
        let (Some(access), Ok((path, body))) = (self.access.get().cloned(), restore_call(p, None)) else { return false };
        access.acting_may(&acting, agent, "POST", &path, Some(&body)).await
    }

    /// roll Postgres' own query route with `read_only`, as `who` through rolld's gate (as their own
    /// request: `read` on the endpoint), bounded: never roll's superuser, never SQL of roll's own.
    async fn pg_read(&self, who: &apps_control::integrations::Acting, r#ref: &str, branch: Option<&str>, sql: &str, rows: usize, bytes: usize) -> apps_control::Result<apps_control::integrations::PgRows> {
        use apps_control::Error as E;
        let ep = self.pg_endpoint(r#ref, branch).await.map_err(|e| E::Conflict(format!("the linked Postgres can't be read: {e:#}")))?;
        let path = format!("/v1/endpoints/{ep}/query");
        let ms = apps_control::template_data::TIMEOUT.as_millis() as u64;
        let body = serde_json::json!({ "sql": sql, "read_only": true, "bound": { "rows": rows, "bytes": bytes, "ms": ms } });
        let tool = ("apps_template_query", serde_json::json!({ "endpoint": ep, "read_only": true }));
        // Read straight into rows from the answer's bytes (review 30, finding 4): its rows are held
        // once beside them, never as a parsed `Value` and a copy too.
        let (status, raw) = self.products.post_as_raw(&path, body, who, tool).await.map_err(|e| E::Conflict(format!("the linked Postgres didn't answer: {e}")))?;
        if status != axum::http::StatusCode::OK {
            let answer: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_default();
            let why = || answer["error"].as_str().unwrap_or("no reason given").to_string();
            return Err(match status.as_u16() {
                400 => E::BadRequest(why()),
                401 | 403 => E::Forbidden(why()),
                404 => E::NotFound(why()),
                429 => E::TooSoon(1, why()),
                s => E::Conflict(format!("the linked Postgres didn't answer ({s}): {}", why())),
            });
        }
        let answer: PgAnswer = serde_json::from_slice(&raw).map_err(|e| E::Conflict(format!("the linked Postgres' answer didn't read: {e}")))?;
        drop(raw);
        let last = answer.results.into_iter().rev().find(|r| !r.columns.is_empty()).unwrap_or_default();
        Ok(apps_control::integrations::PgRows { columns: last.columns, rows: last.rows, cut: answer.cut })
    }

    /// roll-access decides it as it would `who`'s own `read_only` request to the branch's query
    /// route (`read` on the endpoint), now.
    async fn pg_may_read(&self, who: &apps_control::integrations::Acting, r#ref: &str, branch: Option<&str>) -> bool {
        use apps_control::integrations::Acting as A;
        let Ok(ep) = self.pg_endpoint(r#ref, branch).await else { return false };
        let (acting, agent) = match who {
            A::Operator => return true,
            A::Person(u) => (u.clone(), false),
            A::Grant(g) => (g.clone(), false),
            A::Agent(g) => (g.clone(), true),
        };
        let Some(access) = self.access.get().cloned() else { return false };
        let body = serde_json::json!({ "sql": "", "read_only": true });
        access.acting_may(&acting, agent, "POST", &format!("/v1/endpoints/{ep}/query"), Some(&body)).await
    }

    /// The product's own restore route, as `who` through rolld's gate: Postgres keeps what the
    /// branch held as a branch named `backup`, Redis as an archive to branch from
    /// (`<database>.<backup>`). Asked again with the same name, each keeps the first.
    /// Waited for [`REWIND_WITHIN`] at most: the call goes on in its own task past that (a restore
    /// cut off midway could leave its branch suspended), and the rollback fails, in maintenance,
    /// naming the backup a retry keeps.
    async fn rewind(&self, who: &apps_control::integrations::Acting, p: &RestorePoint, backup: &str) -> anyhow::Result<String> {
        let (path, body) = restore_call(p, Some(backup))?;
        let (products, who) = (self.products.clone(), who.clone());
        let call = tokio::spawn(async move {
            let tool = ("apps_rollback", serde_json::json!({ "restore": path }));
            products.post_as(&path, body, &who, tool).await
        });
        let (status, answer) = match tokio::time::timeout(REWIND_WITHIN, call).await {
            Ok(Ok(answered)) => answered.map_err(|e| anyhow::anyhow!("{e}"))?,
            Ok(Err(e)) => anyhow::bail!("its restore call stopped: {e}"),
            Err(_) => anyhow::bail!("its product didn't answer within {} minutes (it may still finish; what it held is kept as {backup})", REWIND_WITHIN.as_secs() / 60),
        };
        anyhow::ensure!(status.is_success(), "its product answered {}: {}", status.as_u16(), answer["error"].as_str().unwrap_or("no reason given"));
        Ok(match p.kind {
            LinkKind::Postgres => format!("branch {} ({})", answer["backup_branch"]["name"].as_str().unwrap_or("?"), answer["backup_branch"]["id"].as_str().unwrap_or("?")),
            _ => format!("archive {} (branch from it to get it back)", answer["previous_state"].as_str().unwrap_or("?")),
        })
    }

    /// Made as the project's previews make a preview's (review 36, finding 1): their data mode
    /// for the resource, then roll previews' own [`roll_previews::Engine::masked_branch`] (branched
    /// or subset, masked by the project's rules and what looks like people's data, settled; deleted
    /// on any failure), before anything connects. Settings that can't be read (roll previews not
    /// started yet, or failing): no branch. A resource they leave out (`skip`, or a data mode its
    /// kind hasn't) is left out of the environment (review 37, finding 2), never a failure.
    ///
    /// The record counts as masked only by what roll previews reports (review 37, finding 1):
    /// `"masked": {"fields": <n>, "rules": "<digest>"}` (what `masked_branch` masked, counted, and
    /// the digest of the rules it masked under), read against [`Self::mask_digest`] now. A kind
    /// nothing masks (Redis, buckets, streams, queues) reports no fields, so it never counts, and
    /// a rule changed since makes it count as unmasked (`Store::env_protected`). On a node without
    /// roll previews (no roll code) nothing masks a copy: the record says nothing, a full copy, an
    /// admin's.
    async fn branch(&self, project: &str, kind: LinkKind, r#ref: &str, name: &str) -> anyhow::Result<Option<Branch>> {
        let Some(b) = self.brancher(kind) else { return Ok(None) };
        let (made, masked): (_, Option<serde_json::Value>) = match self.previews.get().cloned() {
            Some(engine) => {
                let (store, p) = (engine.store.clone(), project.to_string());
                let settings = blocking(move || store.settings(&p).map_err(|e| anyhow::anyhow!("the project's previews settings couldn't be read: {e}"))).await?;
                let Some(mode) = settings.mode_of(b.kind(), r#ref) else {
                    return Ok(Some(Branch::LeftOut(format!("the project's previews leave {} {ref} out (a skip, or a data mode a {} hasn't), so the environment gets no copy of it", kind.as_str(), kind.as_str()))));
                };
                // What roll previews masked in it (names only, counted) and under which rules:
                // what `Store::env_protected` reads against `Self::mask_digest` now.
                let m = engine.masked_branch(project, b.kind(), r#ref, name, mode).await?;
                let mut masked = serde_json::json!({ "fields": m.masked.len(), "rules": m.digest });
                if !m.masks_kept.is_empty() {
                    masked["kept"] = m.masks_kept.into();
                }
                (m.branched, Some(masked))
            }
            None if self.previews_here => anyhow::bail!("roll previews hasn't started yet, and a branch's data mode and masks are the project's previews settings"),
            None => (b.branch(r#ref, name, roll_previews::Mode::Branch).await?, None),
        };
        let vars = match b.connect(r#ref, &made.r#ref, made.kept.as_deref()).await {
            Ok(vars) => vars,
            // Made but never recorded: nothing would delete it later.
            Err(e) => {
                let gone = async {
                    b.retire(r#ref, &made.r#ref, made.kept.as_deref()).await?;
                    b.delete(r#ref, &made.r#ref, name).await
                };
                if let Err(d) = gone.await {
                    warn!(kind = kind.as_str(), r#ref, branch = %made.r#ref, error = %format!("{d:#}"), "apps: a branch that couldn't be connected to couldn't be deleted either");
                }
                return Err(e);
            }
        };
        let mut kept = serde_json::json!({ "id": made.r#ref, "name": name, "kept": made.kept.as_deref().and_then(|k| crate::previews::data::to_retire(b.kind() == roll_previews::Kind::Search, k)) });
        if let Some(m) = masked {
            kept["masked"] = m;
        }
        Ok(Some(Branch::Made(Minted { vars, kept: kept.to_string() })))
    }

    /// The digest of the rules a branch of the resource is masked under now: roll previews' own
    /// [`roll_previews::Engine::mask_digest`]. None (a node without roll previews, or an empty
    /// digest: nothing masks such a branch) means no branch of it counts as masked. `Err`: not
    /// known now (roll previews starts after roll apps, or its settings couldn't be read).
    fn mask_digest(&self, project: &str, kind: LinkKind, r#ref: &str) -> anyhow::Result<Option<String>> {
        let Some(engine) = self.previews.get() else {
            anyhow::ensure!(!self.previews_here, "roll previews is still starting");
            return Ok(None);
        };
        let Some(k) = self.brancher(kind).map(|b| b.kind()) else { return Ok(None) };
        Ok(Some(engine.mask_digest(project, k, r#ref)?).filter(|d| !d.is_empty()))
    }

    fn branch_record(&self, kind: LinkKind, kept: &str) -> anyhow::Result<Option<String>> {
        crate::previews::data::renewed(kind == LinkKind::Search, kept)
    }

    async fn unbranch(&self, kind: LinkKind, r#ref: &str, kept: &str) -> anyhow::Result<()> {
        let Some(b) = self.brancher(kind) else { return Ok(()) };
        let k: serde_json::Value = serde_json::from_str(kept)?;
        let (id, name) = (k["id"].as_str().unwrap_or_default(), k["name"].as_str().unwrap_or_default());
        anyhow::ensure!(!name.is_empty(), "a branch's record names no branch");
        if id.is_empty() {
            // A claim whose maker stopped (review 37, finding 3): the branch of its name, if it
            // got that far.
            return match b.find(r#ref, name).await? {
                Some(left) if left != r#ref => b.delete(r#ref, &left, name).await,
                _ => Ok(()),
            };
        }
        // What it handed out goes first (a kind that keeps a deleted branch restorable revokes
        // it here), as roll previews' deletes do.
        b.retire(r#ref, id, k["kept"].as_str()).await?;
        b.delete(r#ref, id, name).await
    }

    /// What ends a data copy's own role on a Postgres project, named before the role is made.
    async fn copy_login_reserve(&self, kind: LinkKind, r#ref: &str, app_roles: &[String]) -> anyhow::Result<Option<String>> {
        if kind != LinkKind::Postgres || self.postgres.is_none() {
            return Ok(None);
        }
        let (api, r, app_roles) = (self.products.clone(), r#ref.to_string(), app_roles.to_vec());
        blocking(move || crate::secrets::postgres_copy_handle(&api, &r, &app_roles).map(|h| Some(h.to_string())).map_err(|e| anyhow::anyhow!("{e}"))).await
    }

    /// The role made (roll secrets' provider makes it, as a managed link's: `CREATE ROLE … VALID
    /// UNTIL`, write and create, never the project's password), and the image of the tools at the
    /// server's major version: the one its computes are pinned to
    /// (`pg_control::config::IMAGES`), never a tag that moves.
    async fn copy_login(&self, kind: LinkKind, r#ref: &str, kept: &str, ttl_minutes: u64) -> anyhow::Result<apps_control::integrations::CopyLogin> {
        let (LinkKind::Postgres, Some(c)) = (kind, self.postgres.clone()) else { anyhow::bail!("{} issues no login for a copy", kind.as_str()) };
        let (api, r, handle, kept) = (self.products.clone(), r#ref.to_string(), serde_json::from_str::<serde_json::Value>(kept)?, kept.to_string());
        let internal = copy_sql(c.clone());
        blocking(move || {
            let project = c.store.project(&r)?.ok_or_else(|| anyhow::anyhow!("no Postgres project {r}"))?;
            let image = pg_control::config::IMAGES.iter().find(|(v, _)| *v == project.pg_version).map(|(_, i)| i.to_string());
            let url = crate::secrets::postgres_copy_role(&api, &internal, &r, &handle, ttl_minutes).map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(apps_control::integrations::CopyLogin { url: url.expose().to_string(), kept, image })
        })
        .await
    }

    /// The source's extensions made on the copy's endpoint as the project's owner, which the
    /// copy's role isn't.
    async fn copy_extensions(&self, kind: LinkKind, _ref: &str, kept: &str, extensions: &[(String, String)]) -> anyhow::Result<Option<Vec<(String, String)>>> {
        if kind != LinkKind::Postgres {
            return Ok(None);
        }
        let c = self.postgres.clone().ok_or_else(|| anyhow::anyhow!("roll postgres isn't on this node"))?;
        let (internal, handle, extensions) = (copy_sql(c), serde_json::from_str::<serde_json::Value>(kept)?, extensions.to_vec());
        blocking(move || crate::secrets::postgres_copy_extensions(&internal, &handle, &extensions).map(Some).map_err(|e| anyhow::anyhow!("{e}"))).await
    }

    /// The copy's role dropped, what it made given to the database's owner role (never the
    /// project's superuser: `crate::secrets::postgres_end_copy_role`).
    async fn end_copy_login(&self, kind: LinkKind, _ref: &str, kept: &str) -> anyhow::Result<()> {
        if kind != LinkKind::Postgres {
            return Ok(());
        }
        let c = self.postgres.clone().ok_or_else(|| anyhow::anyhow!("roll postgres isn't on this node"))?;
        let (internal, handle) = (copy_sql(c), serde_json::from_str::<serde_json::Value>(kept)?);
        blocking(move || crate::secrets::postgres_end_copy_role(&internal, &handle).map_err(|e| anyhow::anyhow!("{e}"))).await
    }

    /// A followed copy's subscription (roll apps' `data copy --follow`): made as the project's
    /// superuser through pg-control's internal path (`SqlAs::Internal`, its SQL starting with
    /// `NO_TRIGGERS`), so it's roll's, never the app's role's: that role can't read its
    /// connection (the source's password: `pg_subscription.subconninfo` is a superuser's to read
    /// on 16, 17 and 18) or alter it. Computes have no route out: the subscription dials a relay
    /// pg-control makes for it on the project's network (`Control::open_egress`), which forwards
    /// to the one address the copy checked (`hostaddr`; with private addresses allowed, local
    /// development, the host's name resolved here), an IP literal. A source named by a host
    /// name is dialed as that name at the relay's address (`host`, `hostaddr`), so TLS checks
    /// and names the real server; one named by an address, by the relay's name. The relay goes
    /// with the subscription. Nothing here logs the connection, and an error never holds the
    /// password.
    ///
    /// Only into Postgres 18 or later, and only onto the app's own tables: it's made disabled,
    /// and refused (dropped) if the source publishes a table the target has as a system one or
    /// as anyone's but the roles that own the app's objects (pg-control's `subscriptions`
    /// module says why), then enabled. roll never refreshes its publication.
    async fn copy_subscribe(&self, kind: LinkKind, r#ref: &str, name: &str, publication: &str, source: &apps_control::integrations::FollowSource) -> anyhow::Result<()> {
        anyhow::ensure!(kind == LinkKind::Postgres, "{} follows no source", kind.as_str());
        let (c, endpoint, version) = self.follow_target(r#ref).await?.ok_or_else(|| anyhow::anyhow!("postgres {ref} is gone"))?;
        anyhow::ensure!(
            version >= 18,
            "postgres {ref} runs Postgres {version}, and a copy follows its source only into Postgres 18 or later (before 18 a source could have the subscription write the system catalogs): copy once instead (without --follow), with the old app in maintenance"
        );
        let relay = self.follow_relay(&c, &endpoint, r#ref, name, source).await?;
        let made = self.subscribe_through(&c, &endpoint, r#ref, name, publication, source, &relay).await;
        if made.is_err()
            && let Err(e) = c.close_egress(name).await
        {
            warn!(subscription = name, error = %e, "removing a relay out");
        }
        made
    }

    /// The relay out the subscription `name` dials through, opened again (made if it's gone), and
    /// the subscription pointed at it again where its address moved (a relay made anew, its
    /// old address taken, or one from before relays' addresses were fixed): `ALTER SUBSCRIPTION … CONNECTION`, after the same QUIET batch as
    /// at create time. Whether the connection changed.
    async fn copy_redial(&self, kind: LinkKind, r#ref: &str, name: &str, source: &apps_control::integrations::FollowSource) -> anyhow::Result<bool> {
        if kind != LinkKind::Postgres || self.postgres.is_none() {
            return Ok(false);
        }
        let Some((c, endpoint, _)) = self.follow_target(r#ref).await? else { return Ok(false) };
        let relay = self.follow_relay(&c, &endpoint, r#ref, name, source).await?;
        let sql = pg_control::subscriptions::redial_sql(name, &follow_conninfo(source, &relay)?).map_err(|e| anyhow::anyhow!(e))?;
        let scrub = |e: String| if source.password.len() >= 4 { e.replace(&source.password, "<redacted>") } else { e };
        let results = c.query_internal_after(&endpoint, pg_control::subscriptions::FIRST, &sql).await.map_err(|e| anyhow::anyhow!("{}", scrub(e.to_string())))?;
        Ok(results.into_iter().flat_map(|r| r.rows).any(|r| r.len() == 1 && r[0].as_deref() == Some("true")))
    }

    async fn copy_unsubscribe(&self, kind: LinkKind, r#ref: &str, name: &str) -> anyhow::Result<()> {
        if kind != LinkKind::Postgres {
            return Ok(());
        }
        let Some(c) = self.postgres.clone() else { return Ok(()) };
        // A database that's gone took its subscription with it.
        if let Some((c, endpoint, _)) = self.follow_target(r#ref).await? {
            let sql = pg_control::subscriptions::drop_sql(name).map_err(|e| anyhow::anyhow!(e))?;
            match c.query(&endpoint, &sql, pg_control::SqlAs::Internal).await {
                Ok(_) | Err(pg_control::control::ControlError::NotFound(_)) => {}
                Err(e) => anyhow::bail!("{e}"),
            }
        }
        // Then its relay out, with nothing left to use it.
        c.close_egress(name).await.map_err(|e| anyhow::anyhow!("{e}"))
    }

    async fn copy_subscription(&self, kind: LinkKind, r#ref: &str, name: &str) -> anyhow::Result<Option<apps_control::integrations::Subscription>> {
        if kind != LinkKind::Postgres || self.postgres.is_none() {
            return Ok(None);
        }
        let Some((c, endpoint, _)) = self.follow_target(r#ref).await? else { return Ok(None) };
        let sql = pg_control::subscriptions::state_sql(name).map_err(|e| anyhow::anyhow!(e))?;
        let rows: Vec<Vec<Option<String>>> = match c.query(&endpoint, &sql, pg_control::SqlAs::Internal).await {
            Ok(results) => results.into_iter().flat_map(|r| r.rows).collect(),
            Err(pg_control::control::ControlError::NotFound(_)) => return Ok(None),
            Err(e) => anyhow::bail!("{e}"),
        };
        let Some(row) = rows.into_iter().find(|r| r.len() == 7) else { return Ok(None) };
        let int = |i: usize| row[i].as_deref().and_then(|v| v.parse::<i64>().ok());
        Ok(Some(apps_control::integrations::Subscription {
            enabled: row[0].as_deref() == Some("true"),
            worker: row[1].as_deref() == Some("true"),
            received_lsn: row[2].clone(),
            applied_lsn: row[3].clone(),
            behind_bytes: int(4),
            last_message_at: int(5).map(|s| s * 1000),
            apply_errors: int(6).unwrap_or(0),
        }))
    }

    async fn copy_sequences(&self, kind: LinkKind, r#ref: &str, values: &[(String, String, i64)]) -> anyhow::Result<apps_control::integrations::SequencesSet> {
        anyhow::ensure!(kind == LinkKind::Postgres, "{} follows no source", kind.as_str());
        let (c, endpoint, _) = self.follow_target(r#ref).await?.ok_or_else(|| anyhow::anyhow!("postgres {ref} is gone"))?;
        let results = c.query(&endpoint, &pg_control::subscriptions::setval_sql(values), pg_control::SqlAs::Internal).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let row = results.into_iter().flat_map(|r| r.rows).rfind(|r| r.len() == 3).ok_or_else(|| anyhow::anyhow!("postgres {ref} didn't say what it set"))?;
        let int = |i: usize| row[i].as_deref().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        Ok(apps_control::integrations::SequencesSet {
            set: int(0),
            skipped: int(1),
            skipped_names: row[2].as_deref().unwrap_or("").split(", ").filter(|n| !n.is_empty()).map(str::to_string).collect(),
        })
    }

    /// A URL that connects to one of this deployment's own endpoints, as `connection_uri` writes
    /// them (`<endpoint>.<domain>`, or the proxy's own host with `options=endpoint=<endpoint>`):
    /// the endpoint's project. The endpoint is read as the proxy reads it
    /// (`pg_proxy::protocol::take_endpoint_option`: the last one `options` names, `--endpoint=`
    /// and `-c endpoint=` too, before the host's), so both always mean the same database.
    async fn roll_database(&self, url: &url::Url) -> Option<String> {
        let c = self.postgres.clone()?;
        let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
        if url.port().unwrap_or(5432) != c.config.public_port {
            return None;
        }
        let named = c.config.public_domain.as_ref().and_then(|domain| host.strip_suffix(&format!(".{}", domain.to_ascii_lowercase())).map(str::to_string));
        if named.is_none() && host != c.config.public_host.to_ascii_lowercase() {
            return None;
        }
        let options = url.query_pairs().find(|(k, _)| k == "options").map(|(_, v)| v.into_owned()).unwrap_or_default();
        let endpoint = pg_proxy::protocol::take_endpoint_option(&options).0.or(named)?;
        blocking(move || Ok(c.store.endpoint(&endpoint)?.map(|e| e.project_id))).await.ok().flatten()
    }

    /// A Postgres link's owner role takes what was made since as the superuser (the SQL editor,
    /// a deployment from before the link handed out the owner role, a restore to before the role
    /// was): pg-control's `ensure_app_role` again, object by object in the app's own schemas.
    async fn before_deploy(&self, kind: LinkKind, r#ref: &str) -> anyhow::Result<()> {
        if kind != LinkKind::Postgres {
            return Ok(());
        }
        let (c, main, _) = self.postgres_main(r#ref).await?;
        c.ensure_app_role(&main.project_id, &main.id).await.map(drop).map_err(|e| {
            anyhow::anyhow!("its owner role couldn't take what was made as the superuser ({e}), so a migration that changes those objects fails; the next deploy tries again, and so does POST /v1/projects/{}/branches/{}/app-role", main.project_id, main.id)
        })
    }

    /// A Postgres project's `region`, from roll postgres' own records (nothing wakes).
    async fn region(&self, kind: LinkKind, r#ref: &str) -> Option<String> {
        let c = self.postgres.clone().filter(|_| kind == LinkKind::Postgres)?;
        let r = r#ref.to_string();
        blocking(move || Ok(c.store.project(&r)?.map(|p| p.region))).await.ok().flatten()
    }

    async fn link_vars(&self, kind: LinkKind, r#ref: &str) -> anyhow::Result<Vec<(String, String)>> {
        match kind {
            // A tasks tenant: where its API is (as roll previews' tenant branch names it). Its
            // signing keys only the link's own key reads ([`Resources::link_vars_as`]).
            LinkKind::Tasks => Ok(vec![("ROLL_TASKS_URL".into(), format!("{}{}", self.api.0.trim_end_matches('/'), tasks_prefix(r#ref)))]),
            // The main branch's owner role, never the project's superuser: the service's code
            // would run programs on the compute with that (`COPY … TO PROGRAM`). Made the first
            // time it's read, which wakes the compute; after that this reads roll's own records.
            LinkKind::Postgres => {
                let (c, main, ep) = self.postgres_main(r#ref).await?;
                let main = match main.app_password {
                    Some(_) => main,
                    None => c.ensure_app_role(&main.project_id, &main.id).await.map_err(|e| anyhow::anyhow!("giving Postgres project {ref} its owner role: {e}"))?,
                };
                let uri = c.app_connection_uri(&main, &ep).ok_or_else(|| anyhow::anyhow!("Postgres project {ref} has no owner role"))?;
                Ok(vec![("DATABASE_URL".into(), uri)])
            }
            LinkKind::Redis => {
                let c = self.redis.clone().ok_or_else(|| anyhow::anyhow!("roll redis isn't on this node"))?;
                let r = r#ref.to_string();
                blocking(move || {
                    let d = c.get(&r).map_err(|e| anyhow::anyhow!("{e}"))?;
                    let conn = c.connection(&d.id, &d.password);
                    let mut v = vec![("REDIS_URL".to_string(), conn["redis_url"].as_str().unwrap_or("").to_string())];
                    if let Some(u) = conn["rest_url"].as_str() {
                        v.push(("REDIS_REST_URL".into(), u.to_string()));
                        v.push(("REDIS_REST_TOKEN".into(), conn["rest_token"].as_str().unwrap_or("").to_string()));
                    }
                    Ok(v)
                })
                .await
            }
            LinkKind::Bucket | LinkKind::Stream | LinkKind::Nosql | LinkKind::Search | LinkKind::Queue | LinkKind::Sqlite | LinkKind::Mysql => match self.provided(kind, r#ref, None, Default::default()).await? {
                Some(p) => Ok(p.vars),
                None => anyhow::bail!("links to {} aren't wired on this node yet", kind.as_str()),
            },
            other => anyhow::bail!("links to {} aren't wired on this node yet", other.as_str()),
        }
    }

    /// A bucket's, a stream's or a search cluster's link gets credentials of its own (a key named
    /// for the service; a search key has data access only, never the cluster's password), made once, revoked when the link goes; only those are kept with the link, and
    /// what's read (an endpoint, NoSQL's login, a database's URL) is read again at each deploy.
    /// A tasks tenant's signing keys, read at each deploy as the tenant (its link's own key, over
    /// rolld's API: the tenant's routes take its own keys), so a rotation's next key goes out
    /// before it's used.
    async fn link_vars_as(&self, kind: LinkKind, r#ref: &str, minted: &[(String, String)]) -> anyhow::Result<Vec<(String, String)>> {
        let mut vars = self.link_vars(kind, r#ref).await?;
        if kind != LinkKind::Tasks {
            return Ok(vars);
        }
        let token = minted.iter().find(|(k, _)| k == "ROLL_TASKS_TOKEN").map(|(_, v)| v.clone()).ok_or_else(|| anyhow::anyhow!("the tasks link has no key of its own: link it again"))?;
        let (base, _, http) = &self.api;
        let resp = http.get(format!("{}{}/v1/tasks/keys", base.trim_end_matches('/'), tasks_prefix(r#ref))).bearer_auth(token).send().await?;
        anyhow::ensure!(resp.status().is_success(), "tasks tenant {}: its keys answered {}", r#ref, resp.status());
        let keys: serde_json::Value = resp.json().await?;
        vars.push(("ROLL_TASKS_SIGNING_KEY".into(), keys["current"].as_str().unwrap_or_default().to_string()));
        vars.push(("ROLL_TASKS_NEXT_SIGNING_KEY".into(), keys["next"].as_str().unwrap_or_default().to_string()));
        Ok(vars)
    }

    /// A managed kind's keys as roll secrets' provider suggests them, the same names
    /// [`Self::provided`] sets (docs/apps/links-in-secrets.md).
    async fn link_fields(&self, kind: LinkKind, r#ref: &str) -> anyhow::Result<Vec<apps_control::integrations::LinkField>> {
        let Some(p) = crate::secrets::link_provider(&self.products, kind.as_str(), self.search_guard.clone()) else { return Ok(Vec::new()) };
        let r = r#ref.to_string();
        blocking(move || {
            let fields = p.fields_for(&r);
            Ok(p.suggested_for(&r)
                .into_iter()
                .filter_map(|(field, mode)| {
                    let f = fields.iter().find(|f| f.field == field)?;
                    Some(apps_control::integrations::LinkField { name: f.suggest.to_string(), field: field.to_string(), managed: mode == roll_secrets::links::Mode::Managed })
                })
                .collect())
        })
        .await
    }

    async fn link(&self, kind: LinkKind, r#ref: &str, service: &str, options: &apps_control::integrations::LinkOptions) -> anyhow::Result<Option<apps_control::integrations::Minted>> {
        // A tasks tenant: an API key of the service's own, never the tenant's first one.
        if kind == LinkKind::Tasks {
            let k = self.tasks_call(axum::http::Method::POST, format!("/_roll/tenants/{}/keys", urlencoding::encode(r#ref)), Some(serde_json::json!({ "name": format!("roll apps {service}") }))).await?;
            let (Some(id), Some(token)) = (k["id"].as_str(), k["token"].as_str()) else { anyhow::bail!("roll tasks made no key") };
            // Kept (sealed, as every link's) with its token: the tenant's routes take its own keys.
            return Ok(Some(apps_control::integrations::Minted { vars: vec![("ROLL_TASKS_TOKEN".into(), token.to_string())], kept: serde_json::json!({ "tasks_key": id, "token": token }).to_string() }));
        }
        if !matches!(kind, LinkKind::Bucket | LinkKind::Stream | LinkKind::Nosql | LinkKind::Search | LinkKind::Queue | LinkKind::Sqlite | LinkKind::Mysql) {
            return Ok(None);
        }
        // Its options (a search key's indices and access) go to the product's provider as roll
        // secrets' links would give them.
        let Some(p) = self.provided(kind, r#ref, Some(format!("roll apps {service}")), options.clone()).await? else { return Ok(None) };
        if p.issued.is_empty() {
            return Ok(None);
        }
        let vars = p.vars.into_iter().filter(|(k, _)| p.issued.contains(k)).collect();
        Ok(Some(apps_control::integrations::Minted { vars, kept: p.handles.to_string() }))
    }

    /// A log drain's data stream on a roll search cluster, through search's console as the
    /// operator (its owner node on a fleet): roll apps' template for `logs-roll.apps-*` (ECS
    /// mappings without Elastic's `logs@settings`, so no ILM policy keeps them forever), the
    /// stream (there already is fine) and its retention.
    async fn log_stream(&self, cluster: &str, stream: &str, retention_days: u32) -> anyhow::Result<()> {
        let template = serde_json::json!({
            "index_patterns": ["logs-roll.apps-*"],
            "priority": 200,
            "data_stream": {},
            "composed_of": ["logs@mappings", "ecs@mappings"],
            "template": { "settings": { "index.codec": "best_compression", "index.mapping.ignore_malformed": true }, "lifecycle": { "data_retention": "30d" } },
            "_meta": { "managed_by": "roll apps" },
        });
        self.drain_stream(cluster, "roll-apps-logs", template, stream, retention_days).await
    }

    /// A search drain's metrics data stream, the same way: roll apps' template for
    /// `metrics-roll.apps.otel-*`, which is Elastic's `metrics-otel@template` (a time series
    /// stream with the mappings the OTLP intake's documents name) without `metrics@tsdb-settings`,
    /// whose ILM policy would keep the points forever and outrank the stream's own retention.
    async fn metric_stream(&self, cluster: &str, stream: &str, retention_days: u32) -> anyhow::Result<()> {
        let template = serde_json::json!({
            "index_patterns": ["metrics-roll.apps.otel-*"],
            "priority": 200,
            "data_stream": {},
            "composed_of": ["otel@mappings", "otel@settings", "metrics-otel@mappings", "semconv-resource-to-ecs@mappings", "ecs-tsdb@mappings"],
            "template": {
                "settings": { "index.mode": "time_series", "index.mapping.total_fields.ignore_dynamic_beyond_limit": true },
                "mappings": { "properties": { "data_stream.type": { "type": "constant_keyword", "value": "metrics" } } },
                "lifecycle": { "data_retention": "30d" },
            },
            "_meta": { "managed_by": "roll apps" },
        });
        self.drain_stream(cluster, "roll-apps-metrics", template, stream, retention_days).await
    }

    /// A Postgres link's owner role gets a new password (a leaked `DATABASE_URL`): pg-control's
    /// `rotate_app_role`, the one behind `POST …/app-role {"rotate": true}` (roll secrets' link
    /// hands out the same role, and reads its URL at each resolve). What ends the old one's
    /// sessions names the moment the role stopped taking it, on the compute's clock.
    async fn rotate(&self, kind: LinkKind, r#ref: &str) -> anyhow::Result<Option<apps_control::integrations::Rotated>> {
        if kind != LinkKind::Postgres {
            return Ok(None);
        }
        let (c, main, _) = self.postgres_main(r#ref).await?;
        let main = match main.app_password {
            Some(_) => main,
            None => c.ensure_app_role(&main.project_id, &main.id).await.map_err(|e| anyhow::anyhow!("giving Postgres project {ref} its owner role: {e}"))?,
        };
        let (rotated, from, at) = c.rotate_app_role(&main.project_id, &main.id).await.map_err(|e| anyhow::anyhow!("Postgres project {ref}'s owner role: {e}"))?;
        let to = rotated.app_password.ok_or_else(|| anyhow::anyhow!("Postgres project {ref} has no owner role"))?;
        Ok(Some(apps_control::integrations::Rotated {
            kept: serde_json::json!({ "branch": main.id, "before": at }).to_string(),
            undo: serde_json::json!({ "branch": main.id, "from": to, "to": from, "since": at }).to_string(),
        }))
    }

    /// The old password back, if the role still has the one [`Self::rotate`] gave it: then what
    /// ends the sessions that logged in with that one.
    async fn unrotate(&self, kind: LinkKind, r#ref: &str, undo: &str) -> anyhow::Result<Option<String>> {
        if kind != LinkKind::Postgres {
            return Ok(None);
        }
        let undo: serde_json::Value = serde_json::from_str(undo)?;
        let (Some(branch), Some(from), Some(to), Some(since)) = (undo["branch"].as_str(), undo["from"].as_str(), undo["to"].as_str(), undo["since"].as_i64()) else { anyhow::bail!("not a rotation of a Postgres owner role") };
        let (c, main, _) = self.postgres_main(r#ref).await?;
        let at = c.swap_app_password(&main.project_id, branch, from, to).await.map_err(|e| anyhow::anyhow!("Postgres project {ref}'s owner role: {e}"))?;
        Ok(at.map(|at| serde_json::json!({ "branch": branch, "after": since, "before": at }).to_string()))
    }

    async fn unlink(&self, kind: LinkKind, r#ref: &str, kept: &str) -> anyhow::Result<()> {
        // (What can't be read isn't nothing: its credentials may still work.)
        let unread = || anyhow::anyhow!("what is kept of a link to {} {ref} can't be read, so its credentials weren't ended", kind.as_str());
        // A rotated owner role's old password: its sessions from before the change end (one
        // that isn't running has none).
        if kind == LinkKind::Postgres {
            let kept: serde_json::Value = serde_json::from_str(kept).map_err(|_| unread())?;
            let (Some(branch), Some(before)) = (kept["branch"].as_str(), kept["before"].as_i64()) else { return Err(unread()) };
            let c = self.postgres.clone().ok_or_else(|| anyhow::anyhow!("roll postgres isn't on this node"))?;
            // (A project or branch that's gone has no sessions.)
            match c.end_app_sessions(r#ref, branch, kept["after"].as_i64(), before).await {
                Ok(_) | Err(pg_control::control::ControlError::NotFound(_)) => return Ok(()),
                Err(e) => anyhow::bail!("ending the Postgres owner role's old sessions: {e}"),
            }
        }
        if kind == LinkKind::Tasks {
            let kept: serde_json::Value = serde_json::from_str(kept).map_err(|_| unread())?;
            let id = kept["tasks_key"].as_str().ok_or_else(unread)?;
            let path = format!("{}/v1/tasks/api-keys/{}", tasks_prefix(r#ref), urlencoding::encode(id));
            // As the tenant, with the link's own key; a link kept before its token was, as the operator.
            let deleted = match kept["token"].as_str() {
                Some(token) => {
                    let (base, _, http) = &self.api;
                    let status = http.delete(format!("{}{path}", base.trim_end_matches('/'))).bearer_auth(token).send().await?.status();
                    if status.is_success() { Ok(()) } else { Err(anyhow::anyhow!("tasks tenant {}: deleting its key answered {status}", r#ref)) }
                }
                None => self.tasks_call(axum::http::Method::DELETE, path, None).await.map(|_| ()),
            };
            // Anything but a success leaves open what became of the key: a 401 says only that this token wasn't taken, which is
            // what a key that's gone gets, and one of a tenant that's gone. So the operator looks: ended is what isn't there.
            return match deleted {
                Err(e) if self.tasks_has_key(r#ref, id).await? => Err(e),
                _ => Ok(()),
            };
        }
        // Ending a credential always works: no guard.
        let Some(p) = crate::secrets::link_provider(&self.products, kind.as_str(), None) else { return Ok(()) };
        let handles: Vec<serde_json::Value> = serde_json::from_str(kept).map_err(|_| unread())?;
        let r = r#ref.to_string();
        // Each is tried: one that fails doesn't leave the rest alive.
        blocking(move || {
            let mut first = None;
            for h in &handles {
                if let Err(e) = p.revoke(&r, h) {
                    first.get_or_insert(e);
                }
            }
            first.map_or(Ok(()), |e| Err(e.into()))
        })
        .await
    }
}

pub struct AppsNode {
    pub apps: Arc<Apps>,
    listen: SocketAddr,
    ssh_listen: Option<SocketAddr>,
    ssh_proxy_from: Vec<ipnet::IpNet>,
    ports_host: std::net::IpAddr,
    /// roll-access for roll apps' links, set once rolld opens it.
    pub access: Arc<std::sync::OnceLock<Arc<roll_access::Access>>>,
    /// roll previews for environments' own data, set once rolld starts it.
    pub previews: Arc<std::sync::OnceLock<Arc<roll_previews::Engine>>>,
}

/// The variable-sealing key: the deployment key (`Args::deployment_key`, with a rotation's
/// previous and next keys), else, only on a node with no deployment key, a key of its own made
/// once. A node given the deployment key since (a key service's before roll-keyring, which apps
/// didn't read) still opens what its own key sealed, with it after the deployment's; values are
/// sealed with the deployment key when they're next written.
fn sealer(home: &Path, keys: Option<&roll_keyring::DeploymentKeys>) -> anyhow::Result<Sealer> {
    let path = home.join("apps").join("key");
    let former = match std::fs::read_to_string(&path) {
        Ok(k) => Some(k),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => anyhow::bail!("reading roll apps' key {}: {e}", path.display()),
    };
    if let Some(keys) = keys {
        let sealer = Sealer::with_keys(keys)?;
        let Some(k) = former else { return Ok(sealer) };
        tracing::info!(key = %path.display(), "apps: opening what the node's own key sealed too (before it had the deployment key); values are sealed with the deployment key when next written");
        return sealer.also_opening(&k).map_err(|e| anyhow::anyhow!("roll apps' key {}: {e}", path.display()));
    }
    if let Some(k) = former {
        return Sealer::new(&k);
    }
    std::fs::create_dir_all(path.parent().expect("a parent"))?;
    let key = apps_control::model::random(48);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    std::io::Write::write_all(&mut o.open(&path)?, key.as_bytes())?;
    Sealer::new(&key)
}

/// The ports rolld's listeners answer on this host's loopback (bound there, or on every address).
fn link_ports(listeners: &[(&'static str, std::net::SocketAddr)]) -> std::collections::BTreeSet<u16> {
    listeners.iter().filter(|(_, a)| a.ip().is_loopback() || a.ip().is_unspecified()).map(|(_, a)| a.port()).filter(|p| *p != 0).collect()
}

#[allow(clippy::too_many_arguments)]
pub async fn start(
    args: &crate::Args,
    home: &Path,
    storage: &pg_storage::StorageConfig,
    cluster: Arc<roll_cluster::Cluster>,
    workspace: Arc<roll_workspace::Workspace>,
    code: Option<Arc<code_control::Code>>,
    postgres: Option<Arc<pg_control::Control>>,
    redis: Option<Arc<redis_control::Control>>,
    secrets: crate::secrets::ForApps,
    products: crate::secrets::Api,
    search_guard: Option<Arc<crate::secrets::SearchGuard>>,
    open: bool,
    listeners: &[(&'static str, std::net::SocketAddr)],
    storage_here: bool,
) -> anyhow::Result<AppsNode> {
    let a = &args.apps;
    let single = cluster.backend_name() == "memory";
    let target = match args.code.cluster.system_database.as_deref().filter(|u| !u.is_empty()) {
        Some(url) => code_sql::Target::Postgres { url: url.to_string(), schema: "apps".into() },
        None => code_sql::Target::Sqlite(home.join("apps.db")),
    };
    let db = match &target {
        code_sql::Target::Sqlite(p) => code_sql::Db::open_sqlite(p, code_sql::SqliteOptions { readers: 4, cache_kib: 4 << 10 })?,
        code_sql::Target::Postgres { url, schema } => {
            let pg = code_sql::PgOptions { max_connections: args.db_budget()?.apps, ca: args.code.code_db_ca.clone(), ..Default::default() };
            steps::aside(|| code_sql::Db::connect(url, schema, pg))?
        }
    };
    let store = steps::aside(|| Store::new(db, sealer(home, args.deployment_key())?).map_err(|e| anyhow::anyhow!("{e}")))?;
    let mut cfg = AppsConfig::new(home.to_path_buf());
    cfg.build_timeout = std::time::Duration::from_secs(a.build_timeout_min.clamp(1, 24 * 60) * 60);
    // What uploads have in memory on their way to storage: an eighth of it for all at once, half of that for one project's.
    let room = ((crate::supervise::total_memory_mb().unwrap_or(16 << 10) as usize) << 17).clamp(256 << 20, 2 << 30);
    cfg.uploads = roll_uploads::Room::new(room);
    cfg.web_url = Some(args.web_url.trim_end_matches('/').to_string()).filter(|u| !u.is_empty());
    // Where a mail's one-click unsubscribe link reaches rolld (roll secrets' public API's too):
    // HTTPS only, as RFC 8058 needs (mail programs ignore anything else, and the token would
    // travel in the clear). Without one, mail carries no such link.
    cfg.api_url = args.code_public_url.as_deref().filter(|u| u.starts_with("https://")).map(|u| u.trim_end_matches('/').to_string());
    // Traces' address: `ROLL_APPS_OTLP_URL` (a fleet's public apps address), else the apps
    // listener on loopback, which the runtime makes reachable from instances. Never the API:
    // what an instance reaches through a relay is the node's, and the API's loopback is open.
    cfg.otlp_base = std::env::var("ROLL_APPS_OTLP_URL").ok().filter(|u| !u.trim().is_empty()).or_else(|| {
        let ip = if a.listen.ip().is_unspecified() { std::net::IpAddr::from([127, 0, 0, 1]) } else { a.listen.ip() };
        Some(format!("http://{}", std::net::SocketAddr::new(ip, a.listen.port())))
    });
    // Local development only: notification targets on this machine or a private network.
    cfg.allow_private = std::env::var("ROLL_APPS_ALLOW_PRIVATE").is_ok_and(|v| v == "1" || v == "true");
    cfg.open = open;
    for (name, v) in [("ROLL_APPS_ACCOUNT_USD", a.account_usd), ("ROLL_APPS_SERVICE_VCPUS", a.service_vcpus)] {
        anyhow::ensure!(v.is_none_or(|v| v.is_finite() && v > 0.0), "{name} is a number more than 0");
    }
    (cfg.account_usd, cfg.service_vcpus) = (a.account_usd, a.service_vcpus);
    // Built deployments each environment keeps to roll back to (older ones' images go).
    if let Some(n) = std::env::var("ROLL_APPS_KEEP_DEPLOYMENTS").ok().and_then(|v| v.parse::<usize>().ok()).filter(|n| *n > 0) {
        cfg.keep_deployments = n;
    }
    // A project's template previews open at once (each a database of its own; 0: none).
    if let Some(n) = std::env::var("ROLL_APPS_TEMPLATE_PREVIEWS").ok().and_then(|v| v.parse::<usize>().ok()) {
        cfg.template_previews = n;
    }
    // And across every project on this node's disk (the deployment's count: a volume's node isn't
    // in the catalog; 0: every new one refused).
    if let Some(n) = std::env::var("ROLL_APPS_TEMPLATE_PREVIEWS_NODE").ok().and_then(|v| v.parse::<usize>().ok()) {
        cfg.template_previews_node = n;
    }
    // Where services run: `ROLL_APPS_REGION`, else the edge's region, else `local` ("This
    // server"). `ROLL_APPS_REGION_ANY=1` (development only) takes any region as a label.
    let env_region = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    cfg.regions.here = env_region("ROLL_APPS_REGION").or_else(|| env_region("ROLL_EDGE_REGION")).or_else(|| args.edge.enabled.then(|| args.edge.region.clone())).unwrap_or_else(|| apps_control::region::LOCAL.into());
    anyhow::ensure!(apps_control::region::well_formed(&cfg.regions.here), "ROLL_APPS_REGION: {:?} isn't a region's id (1-32 of a-z, 0-9 and -)", cfg.regions.here);
    cfg.regions.any = std::env::var("ROLL_APPS_REGION_ANY").is_ok_and(|v| v == "1" || v == "true");
    // The addresses services' outbound connections leave from, as the operator names them
    // (never guessed by asking an outside service).
    cfg.egress_ips = apps_control::egress_ips::parse(&std::env::var("ROLL_APPS_EGRESS_IPS").unwrap_or_default()).map_err(|e| anyhow::anyhow!("ROLL_APPS_EGRESS_IPS: {e}"))?;
    let edge = crate::edge::Public::of(args);
    cfg.domain = a.domain.clone().unwrap_or_else(|| if edge.is_some() { format!("up.{}", args.edge.site_domain) } else { "apps.localhost".into() });
    if edge.is_some() {
        cfg.scheme = "https".into();
        cfg.url_port = None;
        cfg.reserved = vec![args.edge.domain.clone(), args.edge.site_domain.clone()];
        // Cloudflare for SaaS: customers point at the zone's fallback origin.
        if a.tls == AppsTls::Cloudflare {
            cfg.cname_target = Some(cfg.domain.clone());
        }
    } else {
        cfg.url_port = Some(a.listen.port());
    }
    if let Some(p) = &a.ports {
        anyhow::ensure!(single, "ROLL_APPS_PORTS is for a node alone: on a fleet services answer on their hostnames");
        cfg.ports = Some(parse_ports(p)?);
    }
    if let Some(p) = &a.tcp_ports {
        anyhow::ensure!(single, "ROLL_APPS_TCP_PORTS is for a node alone (a TCP service answers on its owner's port; the fleet's edge doesn't carry TCP yet)");
        let (lo, hi) = parse_ports(p).map_err(|e| anyhow::anyhow!("ROLL_APPS_TCP_PORTS: {e}"))?;
        anyhow::ensure!(!(lo..=hi).contains(&a.listen.port()), "ROLL_APPS_TCP_PORTS holds the apps listener's port {}", a.listen.port());
        if let Some((plo, phi)) = cfg.ports {
            anyhow::ensure!(hi < plo || lo > phi, "ROLL_APPS_TCP_PORTS overlaps ROLL_APPS_PORTS");
        }
        // Instances' host ports come from the kernel's ephemeral range: a TCP port there may be
        // taken when it's wanted.
        if let Some((elo, ehi)) = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").ok().and_then(|r| {
            let mut n = r.split_whitespace().filter_map(|x| x.parse::<u16>().ok());
            Some((n.next()?, n.next()?))
        }) && !(hi < elo || lo > ehi)
        {
            warn!(range = %p, ephemeral = %format!("{elo}-{ehi}"), "apps: ROLL_APPS_TCP_PORTS is inside the kernel's ephemeral ports (instances' host ports come from there): pick one below {elo}");
        }
        cfg.tcp_ports = Some((lo, hi));
        cfg.tcp_host = args.public_host.clone();
    }
    if let Some(p) = &a.udp_ports {
        anyhow::ensure!(single, "ROLL_APPS_UDP_PORTS is for a node alone (a UDP service answers on its owner's port; the fleet's edge doesn't carry UDP)");
        let (lo, hi) = parse_ports(p).map_err(|e| anyhow::anyhow!("ROLL_APPS_UDP_PORTS: {e}"))?;
        cfg.udp_ports = Some((lo, hi));
        cfg.tcp_host = args.public_host.clone();
    }
    let mut ssh_proxy_from = Vec::new();
    for entry in a.ssh_proxy_from.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
        let net = entry.parse::<ipnet::IpNet>().or_else(|_| entry.parse::<std::net::IpAddr>().map(ipnet::IpNet::from)).map_err(|_| anyhow::anyhow!("ROLL_APPS_SSH_PROXY_FROM: {entry:?} isn't an address or a CIDR"))?;
        ssh_proxy_from.push(net);
    }
    if let Some(l) = a.ssh_listen {
        if a.ssh_public.as_deref().is_some_and(|p| !p.trim().is_empty()) && ssh_proxy_from.is_empty() {
            warn!("apps: ROLL_APPS_SSH_PUBLIC names a load balancer but ROLL_APPS_SSH_PROXY_FROM is unset: unless the balancer keeps clients' addresses, every SSH client counts as the balancer (one address's limits and sign-in throttle for everyone); send PROXY protocol v2 and set ROLL_APPS_SSH_PROXY_FROM");
        }
        cfg.ssh = Some(match a.ssh_public.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => match p.rsplit_once(':').filter(|(h, _)| !h.contains(':') || h.ends_with(']')) {
                Some((h, port)) => (h.trim_matches(['[', ']']).to_string(), port.parse().map_err(|_| anyhow::anyhow!("ROLL_APPS_SSH_PUBLIC: {p:?} is host or host:port"))?),
                None => (p.trim_matches(['[', ']']).to_string(), l.port()),
            },
            None => (args.public_host.clone(), l.port()),
        });
    }
    let objects = match storage {
        // A local directory is this node's alone: logs stay with it.
        pg_storage::StorageConfig::Local(_) if !single => None,
        s => Some(pg_storage::Objects::new_durable(s)?),
    };
    // On the fleet (`ROLL_APPS_RUNTIME=fargate`): instances as Fargate tasks and builds in
    // CodeBuild, so no customer code runs on this node. Otherwise Docker on this host.
    let fleet = apps_control::runtime::aws::FleetConfig::from_lookup(|k| std::env::var(k).ok(), home.join("apps").join("builds"))?;
    let (runtime, builder): (Arc<dyn apps_control::runtime::Runtime>, Arc<dyn apps_control::runtime::Builder>) = match fleet {
        Some(f) => {
            cfg.regions.disks = false;
            info!(cluster = %f.cluster, project = %f.codebuild_project, "apps: instances run as Fargate tasks, builds in CodeBuild");
            (apps_control::runtime::fargate::Fargate::new(f.clone()).await?, apps_control::runtime::codebuild::CodeBuild::new(f).await?)
        }
        // Links to this host's loopback are served only on ports rolld's own listeners answer
        // there: a URL a tenant wrote never makes the node relay anything else.
        None => (
            Arc::new(apps_control::runtime::docker::Docker::new(home.join("apps").join("scratch")).with_link_ports(link_ports(listeners)).with_networks(a.networks)),
            Arc::new(apps_control::runtime::docker::DockerBuilder::new(a.builds.max(1)).with_layouts(apps_control::runtime::docker::layouts_beside(&home.join("apps").join("scratch")))),
        ),
    };
    let on_docker = runtime.name() == "docker";
    // A sandboxed runtime the daemon doesn't have refuses the start; the metadata endpoint is
    // probed in the background (`ROLL_APPS_METADATA_CHECK=0` skips it), after what a probe of a
    // process stopped mid-probe left is removed.
    runtime.check_node().await?;
    let access_slot = Arc::new(std::sync::OnceLock::new());
    let previews_slot = Arc::new(std::sync::OnceLock::new());
    // Swept for relays out once apps is up.
    let relays_of = postgres.clone();
    let products_for_layers = products.clone();
    let branch_routes = products.routes();
    let deps = Deps {
        runtime,
        builder,
        sources: code.clone().map(|c| Arc::new(CodeSources(c)) as Arc<dyn Sources>),
        // The project's secrets, once roll secrets is open (main.rs sets it).
        secrets: Arc::new(secrets),
        resources: Arc::new(RollResources {
            postgres,
            redis,
            api: {
                let ip = if args.api.ip().is_unspecified() { std::net::IpAddr::from([127, 0, 0, 1]) } else { args.api.ip() };
                let token = std::env::var("ROLL_ADMIN_TOKEN").ok().filter(|t| !t.trim().is_empty());
                (format!("http://{}", std::net::SocketAddr::new(ip, args.api.port())), token, reqwest::Client::builder().timeout(std::time::Duration::from_secs(5)).no_proxy().build()?)
            },
            products,
            // roll previews' branch adapters call the products' routes in process, as roll's own
            // work (search's and every product's): never a loopback request as the operator.
            branches: Some(Arc::new(crate::previews::Api::new(args.api).in_process(branch_routes))),
            search_guard,
            access: access_slot.clone(),
            previews: previews_slot.clone(),
            previews_here: code.is_some(),
        }),
        resolver: Arc::new(Doh::new(&a.doh)),
        tls: domain_tls(args, single)?,
        objects,
        cluster,
        workspace: Some(workspace),
    };
    let apps = Apps::new(cfg, store, deps);
    if let Some(endpoint) = layer_cache_endpoint(a.build_layers, storage_here, single, listeners).filter(|_| on_docker) {
        info!(endpoint, "apps: builds read and write their project's layers in roll storage");
        apps.set_layer_cache(apps_control::layer_cache::LayerCache::new(Arc::new(StorageRoutes(products_for_layers)), endpoint));
    }
    apps.set_dns_writer(Arc::new(CloudflareDns));
    apps.set_link_makers(Arc::new(LinkMakers(access_slot.clone())));
    // The issuers whose CI tokens open a preview (roll previews' `bypass_issuers`): their keys
    // through the guarded client roll secrets' identities use, as roll previews' runtime's are.
    apps.set_oidc_fetch(crate::secrets::oidc_fetch(args, open));
    if let Some(c) = code {
        apps.set_github_app(Arc::new(CodeGitHub(c.clone())));
        apps.set_explainer(Arc::new(CodeExplainer(c.clone())));
        // The App's verified pushes and pull requests reach the services connected to them
        // (queued here, run on each service's owner).
        let a = apps.clone();
        c.on_github_event(Arc::new(move |event: &str, body: &[u8]| a.github_event(event, body)));
    }
    apps.start();
    // Relays out a process before this left for subscriptions no follow holds any more.
    if let Some(pg) = relays_of {
        let a = apps.clone();
        tokio::spawn(async move {
            let keep = move |id: &str| a.store.copy_follows().map_or(true, |all| all.iter().any(|f| f.name == id));
            match pg.sweep_egress(&keep).await {
                Ok(0) => {}
                Ok(n) => info!(removed = n, "postgres: relays out no followed copy holds, removed"),
                Err(e) => warn!(error = %e, "postgres: relays out couldn't be swept"),
            }
        });
    }
    if on_docker && !apps_control::runtime::docker::available().await {
        warn!("apps: docker isn't reachable, so services can't build or run on this node");
    }
    info!(domain = %apps.cfg.domain, listen = %a.listen, "apps: services answer on <slug>.{}", apps.cfg.domain);
    Ok(AppsNode { apps, listen: a.listen, ssh_listen: a.ssh_listen, ssh_proxy_from, ports_host: a.ports_host.unwrap_or(a.listen.ip()), access: access_slot, previews: previews_slot })
}

/// Who pays for a project's services: who owns the project, but for roll's own accounts
/// (docs/billing.md), which nothing limits. With billing on, what an account with a plan uses is on
/// its bill.
pub struct Payers {
    pub workspace: Arc<roll_workspace::Workspace>,
    pub orgs: Arc<crate::billing::Orgs>,
    pub billing: Option<Arc<roll_billing::Billing>>,
}

/// What a project used on a day so far, as a line of its bill for each thing there's a price for.
fn metered(d: &apps_control::integrations::UsedDay, p: &apps_control::metrics::Prices, now: i64) -> Vec<roll_billing::Metered> {
    use apps_control::store::UsageAdd;
    let u = &d.used;
    [
        ("cpu", "CPU", u.cpu_seconds / 3600.0, "vCPU-hours", UsageAdd { cpu_seconds: u.cpu_seconds, ..UsageAdd::default() }),
        ("memory", "memory", u.gb_seconds / 3600.0, "GB-hours", UsageAdd { gb_seconds: u.gb_seconds, ..UsageAdd::default() }),
        ("egress", "network", u.egress_bytes as f64 / 1e9, "GB", UsageAdd { egress_bytes: u.egress_bytes, ..UsageAdd::default() }),
        ("build", "builds", u.build_seconds / 60.0, "minutes", UsageAdd { build_seconds: u.build_seconds, ..UsageAdd::default() }),
        ("stored", "kept logs and build caches", u.stored_gb_hours, "GB-hours", UsageAdd { stored_gb_hours: u.stored_gb_hours, ..UsageAdd::default() }),
    ]
    .into_iter()
    .filter(|(_, _, quantity, ..)| *quantity > 0.0)
    .map(|(kind, what, quantity, unit, of)| roll_billing::Metered {
        billed: d.billed,
        usage: roll_billing::Usage {
            key: format!("apps:{}:{kind}:{}", d.project, d.day),
            account: d.account.clone(),
            product: "apps".into(),
            resource: d.project.clone(),
            description: format!("{}: {what}", d.name),
            quantity,
            unit: unit.into(),
            amount_nanos: (p.cost(&of) * roll_billing::money::NANOS_PER_USD as f64).round() as i64,
            asleep_gb_ms: 0,
            at_ms: now.min((d.day + 1) * 86_400_000 - 1),
            floor: None,
        },
    })
    .collect()
}

#[async_trait::async_trait]
impl apps_control::integrations::Payers for Payers {
    fn bills(&self) -> bool {
        self.billing.is_some()
    }

    fn billed(&self, account: &str) -> Result<Option<bool>, String> {
        let Some(b) = &self.billing else { return Ok(None) };
        if !b.bills(account).map_err(|e| e.to_string())? {
            return Ok(None);
        }
        match b.check_spend(account) {
            Ok(()) => Ok(Some(true)),
            Err(roll_billing::Error::SpendCap(_)) => Ok(Some(false)),
            Err(e) => Err(e.to_string()),
        }
    }

    async fn used(&self, days: Vec<apps_control::integrations::UsedDay>, prices: apps_control::metrics::Prices) -> Result<(), String> {
        let Some(b) = &self.billing else { return Ok(()) };
        let now = b.now();
        let meters: Vec<_> = days.iter().flat_map(|d| metered(d, &prices, now)).collect();
        b.meter("apps", &meters).await.map_err(|e| e.to_string())
    }

    fn payer(&self, project: &str) -> Result<apps_control::integrations::Payer, String> {
        use apps_control::integrations::Payer;
        use roll_billing::Directory;
        use roll_workspace::orgs::Namespace;
        let account = match self.workspace.namespace(project) {
            Ok(Namespace::Operator) => return Ok(Payer::Roll),
            Ok(Namespace::Person(a) | Namespace::Org(a)) => a,
            Err(roll_workspace::Error::NotFound(_)) => return Ok(Payer::Gone),
            Err(e) => return Err(e.to_string()),
        };
        if self.orgs.internal(&account)?.is_some() {
            return Ok(Payer::Roll);
        }
        let billed = self.billing.as_ref().map_or(Ok(false), |b| b.bills(&account)).map_err(|e: roll_billing::Error| e.to_string())?;
        if billed {
            return Ok(Payer::Account(account));
        }
        // The allowance is the person's, shared by the orgs they made: another org is no second one.
        // (Not the person's own account: theirs may have a plan, which pays for none of it.)
        Ok(Payer::Account(format!("free:{}", self.orgs.maker(&account)?.unwrap_or(account))))
    }
}

impl AppsNode {
    pub fn router(&self) -> axum::Router {
        apps_control::api::router(self.apps.clone())
    }

    /// Services' hostnames and custom domains, for the edge's HTTPS listener.
    pub fn public_router(&self) -> axum::Router {
        apps_control::public::router(self.apps.clone())
    }

    /// The active custom domains, for the edge's HTTP-01 certificates (`ROLL_APPS_TLS=acme`).
    pub fn custom_domains(&self) -> Arc<dyn roll_edge::domains::CustomDomains> {
        Arc::new(AppsDomains(self.apps.clone()))
    }

    /// The apps listener, and each environment's own port as environments appear.
    pub async fn serve(&self) -> anyhow::Result<()> {
        let listener = crate::listen::bind(self.listen)?;
        let public = apps_control::public::router(self.apps.clone());
        let main = axum::serve(listener, roll_auth::from_outside(public).into_make_service_with_connect_info::<SocketAddr>()).into_future();
        let ports = self.serve_ports();
        tokio::spawn(self.apps.clone().serve_tcp_ports(self.listen.ip()));
        tokio::spawn(self.apps.clone().serve_udp_ports(self.listen.ip()));
        let ssh = async {
            match self.ssh_listen {
                Some(addr) => {
                    info!(listen = %addr, "apps: plain SSH to instances on {addr}");
                    self.apps.clone().serve_ssh(crate::listen::bind(addr)?, self.ssh_proxy_from.clone()).await
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            r = main => Ok(r?),
            r = ports => r,
            r = ssh => r,
        }
    }

    async fn serve_ports(&self) -> anyhow::Result<()> {
        if self.apps.cfg.ports.is_none() {
            return std::future::pending().await;
        }
        let mut bound: HashMap<u16, tokio::task::JoinHandle<()>> = HashMap::new();
        loop {
            let envs = self.apps.db(|s| s.all_environments()).await.unwrap_or_default();
            let want: HashMap<u16, (String, String)> = envs.into_iter().filter_map(|e| e.port.map(|p| (p, (e.service, e.name)))).collect();
            bound.retain(|p, h| {
                let keep = want.contains_key(p);
                if !keep {
                    h.abort();
                }
                keep
            });
            for (port, (svc, env)) in want {
                if bound.contains_key(&port) {
                    continue;
                }
                match tokio::net::TcpListener::bind((self.ports_host, port)).await {
                    Ok(l) => {
                        let r = apps_control::public::port_router(self.apps.clone(), svc, env);
                        bound.insert(port, tokio::spawn(async move {
                            let _ = axum::serve(l, roll_auth::from_outside(r).into_make_service_with_connect_info::<SocketAddr>()).await;
                        }));
                    }
                    Err(e) => warn!(port, error = %e, "apps: an environment's port couldn't be bound"),
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }

    pub async fn shutdown(&self) {
        self.apps.shutdown().await;
        self.apps.flush_meters(true).await;
    }
}

/// People's SSH keys, for roll apps' SSH listener: roll-accounts' keys (a person who can't sign
/// in has none) and its durable sign-in throttle.
pub struct AccountsSsh(pub Arc<roll_accounts::Accounts>);

#[async_trait]
impl apps_control::integrations::SshKeys for AccountsSsh {
    async fn person(&self, fingerprint: &str, used: bool) -> anyhow::Result<Option<String>> {
        let (a, f) = (self.0.clone(), fingerprint.to_string());
        Ok(tokio::task::spawn_blocking(move || a.ssh_key_person(&f, used)).await??)
    }

    async fn failed(&self, ip: std::net::IpAddr) -> bool {
        let a = self.0.clone();
        tokio::task::spawn_blocking(move || a.ssh_failed(ip)).await.ok().and_then(Result::ok).unwrap_or(false)
    }

    // Not known (the database didn't answer): refused.
    async fn allowed(&self, ip: std::net::IpAddr) -> bool {
        let a = self.0.clone();
        tokio::task::spawn_blocking(move || a.ssh_allowed(ip)).await.ok().and_then(Result::ok).unwrap_or(false)
    }
}

/// roll apps for the MCP gateway's stdio servers (docs/mcp.md, "stdio servers"): apps' own routes
/// in process as the operator (the gate decided who may register the upstream in its project),
/// but only the ones `narrow` lets through for that upstream's own service (the registry says
/// which), marked as the gateway's (`mcp_env::Gateway`: the only calls that change the `mcp`
/// environment), and its waking proxy, which reaches a closed instance through apps' ingress.
/// When another node owns the service, the mark and the operator's standing go there as a signed
/// forward attribute (`mcp_env::MARK`), which that node's `mcp_env::from_hop` and `guard` read.
pub struct ForMcp {
    apps: Arc<Apps>,
    api: axum::Router,
    access: Arc<roll_access::Access>,
}

impl ForMcp {
    pub fn new(apps: Arc<Apps>, access: Arc<roll_access::Access>) -> ForMcp {
        ForMcp { api: apps_control::api::router(apps.clone()), apps, access }
    }
}

impl roll_mcp::gateway::stdio::Apps for ForMcp {
    fn route(&self, upstream: String, req: axum::extract::Request) -> roll_mcp::gateway::stdio::BoxFuture<axum::response::Response> {
        use tower::ServiceExt;
        let (api, access) = (self.api.clone(), self.access.clone());
        Box::pin(async move {
            let mut req = match roll_mcp::gateway::stdio::narrow(access, upstream, req).await {
                Ok(r) => r,
                Err(refused) => return *refused,
            };
            req.extensions_mut().insert(roll_auth::Operator);
            req.extensions_mut().insert(apps_control::mcp_env::Gateway);
            api.oneshot(req).await.unwrap_or_else(|e| match e {})
        })
    }

    fn serve(&self, service: String, env: String, req: axum::extract::Request) -> roll_mcp::gateway::stdio::BoxFuture<axum::response::Response> {
        Box::pin(apps_control::public::serve(self.apps.clone(), service, env, None, req))
    }

    fn service(&self, service: String) -> roll_mcp::gateway::stdio::BoxFuture<Option<roll_mcp::gateway::stdio::AppService>> {
        let apps = self.apps.clone();
        Box::pin(async move { tokio::task::spawn_blocking(move || apps.store.service(&service).ok().map(for_mcp)).await.ok().flatten() })
    }

    fn services(&self, project: String) -> roll_mcp::gateway::stdio::BoxFuture<Result<Vec<roll_mcp::gateway::stdio::AppService>, String>> {
        let apps = self.apps.clone();
        Box::pin(async move {
            let read = tokio::task::spawn_blocking(move || apps.store.services(Some(&project)).map(|all| all.into_iter().map(for_mcp).collect()));
            read.await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
        })
    }

    fn live(&self, service: String, env: String) -> roll_mcp::gateway::stdio::BoxFuture<Result<Option<roll_mcp::gateway::stdio::Live>, String>> {
        let apps = self.apps.clone();
        Box::pin(async move {
            let read = tokio::task::spawn_blocking(move || apps.store.live_deployment(&service, &env));
            let live = read.await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
            Ok(live.map(|(id, key)| roll_mcp::gateway::stdio::Live { id, key }))
        })
    }
}

/// A service as the MCP gateway reads it for an upstream on one.
fn for_mcp(s: apps_control::store::ServiceRow) -> roll_mcp::gateway::stdio::AppService {
    roll_mcp::gateway::stdio::AppService { web: s.run.kind == apps_control::model::RunType::Web, id: s.id, project: s.project, name: s.name }
}

/// roll apps' email to a project's people: roll-accounts' mailer, to each account's own address.
pub struct AccountsMail(pub Arc<roll_accounts::Accounts>);

#[async_trait::async_trait]
impl apps_control::integrations::Mailbox for AccountsMail {
    fn on(&self) -> bool {
        self.0.mail_available()
    }

    async fn send(&self, user: &str, subject: &str, text: &str, unsubscribe: Option<&str>) -> anyhow::Result<()> {
        match unsubscribe {
            Some(url) => {
                let list = format!("<{url}>");
                self.0.mail_user_with(user, subject, text, &[("List-Unsubscribe", &list), ("List-Unsubscribe-Post", "List-Unsubscribe=One-Click")]).await
            }
            None => self.0.mail_user(user, subject, text).await,
        }
    }

    async fn github_account(&self, github_id: u64) -> Option<String> {
        let accounts = self.0.clone();
        tokio::task::spawn_blocking(move || accounts.user_by_github(github_id).ok().flatten()).await.ok().flatten()
    }
}

/// roll apps' cards in chat (docs/apps/README.md, "Answering from Slack or Discord"): roll code's
/// chat installs post them, and whoever binds one to a project administers it (the operator, or
/// the person whose roll code owner connected it).
pub struct CodeChat {
    pub code: Arc<code_control::Code>,
    pub accounts: Arc<roll_accounts::Accounts>,
}

fn product_card(c: &apps_control::integrations::ChatCard) -> code_control::chatops::product::ProductCard {
    code_control::chatops::product::ProductCard {
        product: "apps".into(),
        title: c.title.clone(),
        detail: c.detail.clone(),
        buttons: c.buttons.iter().map(|b| code_control::chatops::product::ProductButton { label: b.label.clone(), value: b.value.clone(), danger: b.danger, primary: b.primary }).collect(),
        decided: c.decided.clone(),
    }
}

fn chat_error(f: code_control::chatops::product::PressFailure) -> apps_control::integrations::ChatError {
    apps_control::integrations::ChatError { transient: f.transient, message: f.message }
}

#[async_trait::async_trait]
impl apps_control::integrations::ChatOps for CodeChat {
    async fn install(&self, install: &str, by: &apps_control::integrations::ChatBinder) -> anyhow::Result<Option<apps_control::integrations::ChatInstall>> {
        let Some(i) = self.code.chat_install(install).map_err(anyhow::Error::msg)? else { return Ok(None) };
        let theirs = match by {
            apps_control::integrations::ChatBinder::Operator => true,
            apps_control::integrations::ChatBinder::Person(user) => {
                let (accounts, user) = (self.accounts.clone(), user.clone());
                tokio::task::spawn_blocking(move || accounts.code_owner_id(&user)).await??.as_deref() == Some(i.owner.as_str())
            }
        };
        Ok(theirs.then(|| apps_control::integrations::ChatInstall { platform: i.platform.to_string(), team: i.team }))
    }

    async fn post(&self, install: &str, channel: &str, card: &apps_control::integrations::ChatCard) -> Result<String, apps_control::integrations::ChatError> {
        self.code.post_product_card(install, channel, &product_card(card)).await.map_err(chat_error)
    }

    async fn update(&self, install: &str, channel: &str, message: &str, card: &apps_control::integrations::ChatCard) -> Result<(), apps_control::integrations::ChatError> {
        self.code.update_product_card(install, channel, message, &product_card(card)).await.map_err(chat_error)
    }
}

/// roll apps and roll code's chat ops joined: apps posts its cards through roll code's installs,
/// and presses on them come back to apps as the person who pressed.
pub fn chat(apps: &Arc<apps_control::Apps>, code: &Arc<code_control::Code>, accounts: &Arc<roll_accounts::Accounts>) {
    apps.set_chat(Arc::new(CodeChat { code: code.clone(), accounts: accounts.clone() }));
    let apps = apps.clone();
    code.on_product_press(
        "apps",
        Arc::new(move |p: code_control::chatops::product::ProductPress| {
            let apps = apps.clone();
            Box::pin(async move {
                let press = apps_control::integrations::ChatPress { value: p.value, person: p.person, install: p.install, platform: p.platform.to_string(), user: p.user, mention: p.mention };
                apps.chat_press(press).await.map_err(|e| code_control::chatops::product::PressFailure { transient: e.transient, message: e.message })
            })
        }),
    );
}

/// Who may still open a sign-in-gated environment: an account that still signs in and may use
/// roll apps, which rolld's gate gives admins today (a disabled or deleted one is a no at once).
pub struct AccountsVisitors(pub Arc<roll_accounts::Accounts>);

impl apps_control::integrations::Visitors for AccountsVisitors {
    fn may_open(&self, user: &str, _project: &str) -> bool {
        matches!(self.0.user(user), Ok(u) if !u.disabled && u.admin)
    }

    /// The login is one of the person's live (unexpired, not signed out, not revoked) sessions.
    fn session_live(&self, user: &str, session: &str) -> bool {
        self.0.sessions_of(user, "").is_ok_and(|all| all.iter().any(|s| s.id == session))
    }
}

/// Whether a saved query's link's maker may still make it: roll-access decides it as it would the
/// maker's own request to make a link to that query now (`admin` on the service there, and
/// `reveal` before it's made, as making one needs), on every read of the link, never cached. A revoked or expired token, a person who can't sign in, or rules
/// that don't allow it outright any more end the link. Without roll-access, only the operator's.
struct LinkMakers(Arc<std::sync::OnceLock<Arc<roll_access::Access>>>);

#[async_trait::async_trait]
impl apps_control::integrations::LinkMakers for LinkMakers {
    async fn reaches(&self, maker: &apps_control::integrations::Acting, service: &str, env: &str, saved: &str) -> bool {
        use apps_control::integrations::Acting as A;
        let (acting, agent) = match maker {
            A::Operator => return true,
            A::Person(u) => (u.as_str(), false),
            A::Grant(g) => (g.as_str(), false),
            A::Agent(g) => (g.as_str(), true),
        };
        let Some(access) = self.0.get().cloned() else { return false };
        // Ids and environment names are path-safe (`svc_…`, a slug, `sq_…`), as roll apps made them.
        let path = format!("/v1/apps/services/{service}/environments/{env}/template/queries/{saved}/links");
        access.acting_may(acting, agent, "POST", &path, None).await
    }

    /// As their own deploy there would be decided now. `Err`: roll-access isn't up yet (rolld
    /// hands it over after roll apps started), or couldn't decide it.
    async fn deploys(&self, person: &str, service: &str, env: &str) -> anyhow::Result<bool> {
        let Some(access) = self.0.get().cloned() else { anyhow::bail!("roll is still starting") };
        Ok(access.try_acting_may(person, false, "POST", &format!("/v1/apps/services/{service}/environments/{env}/deploys"), None).await?)
    }
}

/// The tokens that name a service by its id, from roll-access (the one place tokens are decided):
/// what holds a service's transfer to another owner, and what's revoked as one lands.
pub struct AccessGrants(pub Arc<roll_access::Access>);

impl apps_control::integrations::ServiceGrants for AccessGrants {
    fn naming(&self, service: &str) -> anyhow::Result<Vec<String>> {
        Ok(self.0.naming("apps", service)?.into_iter().map(|g| format!("{} ({})", roll_access::plain(&g.name), g.id)).collect())
    }

    fn revoke_naming(&self, service: &str, why: &str) -> anyhow::Result<usize> {
        Ok(self.0.revoke_naming("apps", service, why)?.len())
    }
}

/// Where an `access.sso` environment's visitors start signing in: roll-accounts' sign-in as a
/// visit (no account of roll's comes of it).
pub struct AccountsSignIn(pub Arc<roll_accounts::Accounts>);

impl apps_control::integrations::VisitorSignIn for AccountsSignIn {
    fn start_url(&self, provider: &str, request: &str, orgs: bool) -> Option<String> {
        self.0.visit_url(provider, request, orgs)
    }

    fn vouches(&self, connection: &str, email: &str) -> bool {
        self.0.sso_vouches(connection, email)
    }
}

/// Where roll-accounts sends a visitor a provider vouched for: roll apps checks them against the
/// environment's `sso.allow` and opens their session.
pub struct AppsVisitGate(pub Arc<apps_control::Apps>);

#[async_trait::async_trait]
impl roll_accounts::VisitGate for AppsVisitGate {
    async fn admit(&self, request: &str, who: &roll_accounts::Visitor) -> Result<String, String> {
        let v = apps_control::integrations::SsoVisitor { provider: who.provider.clone(), subject: who.subject.clone(), email: who.email.clone(), orgs: who.orgs.clone(), hosted_domain: who.hosted_domain.clone(), groups: who.groups.clone() };
        self.0.admit_visitor(request, &v).await
    }

    async fn plausible(&self, request: &str) -> bool {
        self.0.visit_request_ok(request).await
    }
}

/// What pg-control's `POST /v1/projects/{id}/branches/{branch}/app-role {"rotate": true}` asks
/// before it changes a branch's role's password: roll apps' deployments log in with it, and the
/// role has one password, which stops working for new logins at once.
#[derive(Clone)]
pub struct AppRoleGuard {
    pub postgres: Arc<pg_control::Control>,
    pub apps: crate::secrets::AppsAt,
}

/// Refuses a direct rotation of a branch's role (409, as roll secrets' rotation of a Postgres
/// link refuses) while roll apps runs with it: a service linking the database (the root branch's
/// role; roll apps' own `…/links/postgres/{ref}/rotate` rotates it and redeploys them), an
/// environment whose own data is the branch, or roll apps on other nodes of the fleet only (this
/// one can't ask). roll apps' own rotation calls pg-control in process, never this route. Every
/// other request goes on as it came.
pub async fn guard_app_role_rotation(axum::extract::State(g): axum::extract::State<AppRoleGuard>, req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    use axum::response::IntoResponse;
    let named = {
        let p: Vec<&str> = req.uri().path().trim_matches('/').split('/').collect();
        match p.as_slice() {
            ["v1", "projects", project, "branches", branch, "app-role"] if req.method() == axum::http::Method::POST => Some((decode(project), decode(branch))),
            _ => None,
        }
    };
    let Some((project, branch)) = named else { return next.run(req).await };
    let (parts, body) = req.into_parts();
    // pg-control's body is one flag: anything bigger is refused there too.
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024).await else {
        return (axum::http::StatusCode::PAYLOAD_TOO_LARGE, axum::Json(serde_json::json!({ "error": "the body is larger than 64 KiB" }))).into_response();
    };
    let rotate = serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|v| v["rotate"] == true);
    let req = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes));
    if !rotate {
        return next.run(req).await;
    }
    let refused = |status: axum::http::StatusCode, code: &str, why: String| (status, axum::Json(serde_json::json!({ "error": why, "code": code }))).into_response();
    // A branch pg-control doesn't know is its own answer (404).
    let Ok(b) = g.postgres.branch_in(&project, &branch) else { return next.run(req).await };
    match &g.apps {
        crate::secrets::AppsAt::Here(apps) => {
            let asking = |e: apps_control::Error| refused(axum::http::StatusCode::SERVICE_UNAVAILABLE, "unavailable", format!("asking roll apps what runs with postgres {project}: {e}"));
            let held = match apps.environments_holding("postgres", &b.id).await {
                Ok(h) => h,
                Err(e) => return asking(e),
            };
            if !held.is_empty() {
                return refused(axum::http::StatusCode::CONFLICT, "conflict", apps_control::rotate::held_by_environments_refusal(&project, &b.name, &held));
            }
            // The root branch's role is what a service's link hands out.
            let services = match b.parent_id.is_none() {
                true => match apps.services_linking("postgres", &b.project_id).await {
                    Ok(s) => s,
                    Err(e) => return asking(e),
                },
                false => vec![],
            };
            if !services.is_empty() {
                return refused(axum::http::StatusCode::CONFLICT, "conflict", format!("postgres {project}'s branch {}'s role is what roll apps' services {} log in with: a new password here would cut their new connections; rotate it through roll apps (POST /v1/apps/services/{}/links/postgres/{}/rotate, or roll secrets' rotation of the link), which redeploys them with it", b.name, services.join(", "), services[0], b.project_id));
            }
        }
        crate::secrets::AppsAt::Not(cluster) => {
            let cluster = cluster.clone();
            match tokio::task::spawn_blocking(move || apps_control::rotate::runs_on(&cluster)).await {
                Ok(Ok(false)) => {}
                Ok(Ok(true)) => {
                    return refused(axum::http::StatusCode::CONFLICT, "conflict", apps_control::rotate::runs_elsewhere_refusal(&project));
                }
                Ok(Err(e)) => return refused(axum::http::StatusCode::SERVICE_UNAVAILABLE, "unavailable", e.to_string()),
                Err(e) => return refused(axum::http::StatusCode::SERVICE_UNAVAILABLE, "unavailable", e.to_string()),
            }
        }
    }
    next.run(req).await
}

/// A path segment as the router reads it (percent-decoded).
fn decode(s: &str) -> String {
    urlencoding::decode(s).map(|c| c.into_owned()).unwrap_or_else(|_| s.to_string())
}

/// roll Postgres' query route's answer, as a linked Postgres' read takes it: the statements'
/// columns and rows (a null is `None`), and whether rows were let go past the bound.
#[derive(serde::Deserialize)]
struct PgAnswer {
    #[serde(default)]
    results: Vec<PgResult>,
    #[serde(default)]
    cut: bool,
}

#[derive(serde::Deserialize, Default)]
struct PgResult {
    #[serde(default)]
    columns: Vec<String>,
    #[serde(default)]
    rows: Vec<Vec<Option<String>>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{delete, get, post};

    /// The apps allowance is a person's: the orgs they made without a plan share it, so making
    /// another org is no second one. Somebody else's is another.
    #[test]
    fn a_person_and_the_orgs_they_made_share_one_apps_allowance() {
        use apps_control::integrations::{Payer, Payers as _};
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let workspace = Arc::new(roll_workspace::Workspace::new(db).unwrap());
        let project = |owner: &str, name: &str| workspace.create(owner, name, "", None).unwrap().id;
        let org = |maker: &str, name: &str| workspace.create_org(&roll_workspace::Actor { id: maker.into(), user: Some(maker.into()), ..Default::default() }, Some(maker), name, None).unwrap().id;
        let (one, two) = (org("usr_ada", "ada-one"), org("usr_ada", "ada-two"));
        let hers = [project("usr_ada", "own"), project(&one, "a"), project(&two, "b")];
        let his = project("usr_bob", "own");
        let payers = Payers { workspace: workspace.clone(), orgs: Arc::new(crate::billing::Orgs::new(workspace.clone())), billing: None };
        for p in &hers {
            assert!(matches!(payers.payer(p).unwrap(), Payer::Account(a) if a == "free:usr_ada"), "{p}");
        }
        assert!(matches!(payers.payer(&his).unwrap(), Payer::Account(a) if a == "free:usr_bob"));
        assert_eq!(payers.billed("free:usr_ada").unwrap(), None);
    }

    /// A data copy's tools are never a tag that moves: the image roll apps falls back to is the
    /// one roll Postgres' newest computes are pinned to, by digest, and every version's is.
    #[test]
    fn a_data_copys_tools_are_the_computes_pinned_images() {
        let newest = pg_control::config::IMAGES.iter().max_by_key(|(v, _)| *v).unwrap().1;
        assert_eq!(apps_control::data_copy::DEFAULT_IMAGE, newest);
        assert!(pg_control::config::IMAGES.iter().all(|(_, i)| i.contains("@sha256:")));
    }

    /// `run.push` against the real broker's HTTP API: a group's records come back as they were
    /// sent (key, value and headers, through base64), a commit moves the group so a fresh consumer
    /// (the last one left) starts after it, the lag counts what isn't committed, and a dead letter
    /// lands in its topic with its headers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn push_reads_commits_and_dead_letters_through_the_broker() {
        use apps_control::integrations::{Resources, StreamRecord};
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut config = stream_broker::Config::local(dir.path().to_path_buf());
        config.http_url = base.clone();
        let broker = stream_broker::Broker::new(config).await.unwrap();
        let (stream, _, _) = broker.create_stream("events", Default::default()).unwrap();
        broker.create_topic(&stream, "orders", 2, 1, Default::default(), false).unwrap();
        broker.create_topic(&stream, "dead", 1, 1, Default::default(), false).unwrap();
        let sid = stream.id.clone();
        tokio::spawn(broker.clone().run());
        let router = stream_broker::http::router(broker.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = reqwest::Client::new();
        let sent = serde_json::json!({ "records": [
            { "partition": 0, "key": "k1", "value": { "id": 1 }, "headers": { "content-type": "application/json" } },
            { "partition": 1, "value": "two" },
        ] });
        let st = http.post(format!("{base}/v1/streams/{sid}/topics/orders/records")).json(&sent).send().await.unwrap().status();
        assert!(st.is_success(), "{st}");
        let r = RollResources { postgres: None, redis: None, api: (base.clone(), None, http.clone()), products: crate::secrets::Api::default(), branches: None, search_guard: None, access: Default::default(), previews: Default::default(), previews_here: false };
        let got = r.read_group(&sid, "orders", "web", "c1", 1000, 10).await.unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        let first = got.iter().find(|x| x.partition == 0).unwrap();
        assert_eq!((first.key.as_deref(), first.value.as_deref()), (Some(&b"k1"[..]), Some(&br#"{"id":1}"#[..])));
        assert!(first.headers.iter().any(|(k, v)| k == "content-type" && v == b"application/json"), "{first:?}");
        // Lag counts the partitions the group has committed on (Kafka's rule): none yet.
        assert_eq!(r.backlog(&sid, "web").await.unwrap(), 0, "nothing committed yet");
        r.commit(&sid, "orders", "web", "c1", 0, first.offset + 1).await.unwrap();
        r.leave(&sid, "web", "c1").await.unwrap();
        let again = r.read_group(&sid, "orders", "web", "c2", 1000, 10).await.unwrap();
        assert_eq!(again.iter().map(|x| x.partition).collect::<Vec<_>>(), [1], "a fresh consumer starts after the commit: {again:?}");
        let more = serde_json::json!({ "records": [{ "partition": 0, "value": "three" }] });
        http.post(format!("{base}/v1/streams/{sid}/topics/orders/records")).json(&more).send().await.unwrap();
        assert_eq!(r.backlog(&sid, "web").await.unwrap(), 1, "one past partition 0's commit");
        let dead = StreamRecord { value: Some(b"x".to_vec()), headers: vec![("x-roll-error".into(), b"/events answered 500 after 5 tries".to_vec())], ..Default::default() };
        r.produce(&sid, "dead", &dead).await.unwrap();
        let landed = r.read_group(&sid, "dead", "check", "c3", 1000, 10).await.unwrap();
        assert_eq!(landed.len(), 1, "{landed:?}");
        assert_eq!((landed[0].value.as_deref(), landed[0].headers.iter().find(|(k, _)| k == "x-roll-error").map(|(_, v)| v.as_slice())), (Some(&b"x"[..]), Some(&b"/events answered 500 after 5 tries"[..])));
    }

    /// A bucket's link gets a key of its own, named for the service and for that bucket only,
    /// with the storage's endpoint and region read as they are; unlinking revokes the key.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_buckets_link_gets_a_key_of_its_own_and_unlinking_revokes_it() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (s1, s2) = (seen.clone(), seen.clone());
        let router = axum::Router::new()
            .route("/v1/storage", get(|| async { axum::Json(serde_json::json!({ "endpoint": "http://s3.roll.test", "region": "eu-central-1" })) }))
            .route(
                "/v1/storage/keys",
                post(move |axum::Json(b): axum::Json<serde_json::Value>| async move {
                    s1.lock().unwrap().push(format!("key {} {} {}", b["name"].as_str().unwrap_or(""), b["permission"], b["buckets"]));
                    axum::Json(serde_json::json!({ "id": "AKIA1", "secret_access_key": "s3cr3t" }))
                })
                // The revoke reads the key first (#2036): an account key limited to this bucket.
                .get(|| async { axum::Json(serde_json::json!([{ "id": "AKIA1", "buckets": ["photos"], "user": null }])) }),
            )
            .route(
                "/v1/storage/keys/{id}",
                delete(move |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    s2.lock().unwrap().push(format!("revoked {id}"));
                    axum::http::StatusCode::NO_CONTENT
                }),
            );
        let products = crate::secrets::Api::default();
        products.set(router);
        let r = RollResources { postgres: None, redis: None, api: (String::new(), None, reqwest::Client::new()), products, branches: None, search_guard: None, access: Default::default(), previews: Default::default(), previews_here: false };
        let m = r.link(LinkKind::Bucket, "photos", "svc_a", &Default::default()).await.unwrap().expect("credentials of its own");
        // Only what it issued is kept with the link: the rest is read at each deploy.
        assert_eq!(m.vars.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"]);
        let mut vars: std::collections::BTreeMap<String, String> = r.link_vars(LinkKind::Bucket, "photos").await.unwrap().into_iter().collect();
        vars.extend(m.vars.iter().cloned());
        assert_eq!(vars.get("S3_BUCKET").map(String::as_str), Some("photos"));
        assert_eq!(vars.get("AWS_ENDPOINT_URL").map(String::as_str), Some("http://s3.roll.test"));
        assert_eq!(vars.get("AWS_REGION").map(String::as_str), Some("eu-central-1"));
        assert_eq!((vars.get("AWS_ACCESS_KEY_ID").map(String::as_str), vars.get("AWS_SECRET_ACCESS_KEY").map(String::as_str)), (Some("AKIA1"), Some("s3cr3t")));
        // Listing what a link sets reads; it never makes a credential.
        let listed = r.link_vars(LinkKind::Bucket, "photos").await.unwrap();
        assert!(listed.iter().all(|(k, _)| !k.starts_with("AWS_ACCESS")), "{listed:?}");
        assert!(r.unlink(LinkKind::Bucket, "photos", &m.kept[1..]).await.is_err(), "what can't be read isn't ended");
        r.unlink(LinkKind::Bucket, "photos", &m.kept).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), [r#"key roll apps svc_a "write" ["photos"]"#.to_string(), "revoked AKIA1".to_string()]);
    }

    /// A queue's link gets a vhost user of its own (roll secrets' queue provider): its
    /// `AMQP_URL` carries that user, never the vhost admin's; unlinking deletes the user.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_queues_link_gets_a_user_of_its_own_and_unlinking_deletes_it() {
        use axum::routing::put;
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (s1, s2, s3) = (seen.clone(), seen.clone(), seen.clone());
        let router = axum::Router::new()
            .route("/v1/queues/vhosts", get(|| async { axum::Json(serde_json::json!([{ "name": "orders", "id": "vh_1", "goes_by_name": true, "amqp_url": "amqp://admin:admin-pw@127.0.0.1:5672/orders" }])) }))
            .route("/v1/queues/users/{user}", put(move |axum::extract::Path(u): axum::extract::Path<String>| async move {
                s1.lock().unwrap().push(format!("user {}", u.starts_with("roll-")));
                axum::http::StatusCode::NO_CONTENT
            }).delete(move |axum::extract::Path(u): axum::extract::Path<String>| async move {
                s3.lock().unwrap().push(format!("deleted {}", u.starts_with("roll-")));
                axum::http::StatusCode::NO_CONTENT
            }))
            .route("/v1/queues/permissions/{vhost}/{user}", put(move |axum::extract::Path((v, _)): axum::extract::Path<(String, String)>, axum::Json(b): axum::Json<serde_json::Value>| async move {
                s2.lock().unwrap().push(format!("permissions {v} {}", b["configure"]));
                axum::http::StatusCode::NO_CONTENT
            }));
        let products = crate::secrets::Api::default();
        products.set(router);
        let r = RollResources { postgres: None, redis: None, api: (String::new(), None, reqwest::Client::new()), products, branches: None, search_guard: None, access: Default::default(), previews: Default::default(), previews_here: false };
        let m = r.link(LinkKind::Queue, "orders", "svc_a", &Default::default()).await.unwrap().expect("a user of its own");
        let url = &m.vars.iter().find(|(k, _)| k == "AMQP_URL").expect("AMQP_URL").1;
        assert!(url.starts_with("amqp://roll-") && url.ends_with("@127.0.0.1:5672/orders") && !url.contains("admin"), "{url}");
        r.unlink(LinkKind::Queue, "orders", &m.kept).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), ["user true", r#"permissions vh_1 ".*""#, "deleted true"]);
    }

    /// A worker following a queue reads its depth from roll queues' own route: the messages it
    /// holds; a queue that isn't there is an error, never a depth of 0.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_queues_depth_is_read_from_roll_queues() {
        use apps_control::integrations::Resources;
        let broker = mq_core::Broker::start(mq_core::BrokerConfig::default(), mq_core::meta::MemMeta::new(), mq_core::log::MemStore::new()).await.unwrap();
        let control = mq_control::QueuesControl::with_config(broker, Default::default(), mq_control::ControlConfig::default()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, mq_control::api::router(control)).await.unwrap() });
        let http = reqwest::Client::new();
        let post = |path: &str, body: serde_json::Value| http.post(format!("{base}{path}")).json(&body).send();
        assert!(post("/v1/queues/vhosts", serde_json::json!({ "name": "orders" })).await.unwrap().status().is_success());
        assert!(post("/v1/queues/vhosts/orders/queues", serde_json::json!({ "name": "jobs" })).await.unwrap().status().is_success());
        for i in 0..3 {
            let st = post("/v1/queues/vhosts/orders/publish", serde_json::json!({ "routing_key": "jobs", "body": format!("job {i}") })).await.unwrap().status();
            assert!(st.is_success(), "{st}");
        }
        let r = RollResources { postgres: None, redis: None, api: (base.clone(), None, http.clone()), products: crate::secrets::Api::default(), branches: None, search_guard: None, access: Default::default(), previews: Default::default(), previews_here: false };
        assert_eq!(r.depth("orders", "jobs").await.unwrap(), 3);
        assert!(r.depth("orders", "nope").await.is_err(), "no such queue");
    }

    /// A worker following a Redis queue reads a list's length, and Sidekiq's due jobs, from roll
    /// Redis' own route; a key of another type is an error, never a length of 0.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_redis_queues_length_is_read_from_roll_redis() {
        use apps_control::integrations::Resources;
        use apps_control::model::RedisLength;
        let home = tempfile::tempdir().unwrap();
        let control = redis_control::Control::new(redis_control::RedisConfig::local(home.path().to_path_buf()), redis_server::persist::test_objects("apps-scale")).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, redis_control::api::router(control)).await.unwrap() });
        let http = reqwest::Client::new();
        let db: serde_json::Value = http.post(format!("{base}/v1/redis/databases")).json(&serde_json::json!({ "name": "jobs" })).send().await.unwrap().json().await.unwrap();
        let id = db["id"].as_str().unwrap().to_string();
        let run = |cmd: serde_json::Value| http.post(format!("{base}/v1/redis/databases/{id}/command")).json(&serde_json::json!({ "command": cmd })).send();
        assert!(run(serde_json::json!(["RPUSH", "queue:default", "a", "b", "c"])).await.unwrap().status().is_success());
        assert!(run(serde_json::json!(["ZADD", "retry", "1", "due", "99999999999", "later"])).await.unwrap().status().is_success());
        let r = RollResources { postgres: None, redis: None, api: (base.clone(), None, http.clone()), products: crate::secrets::Api::default(), branches: None, search_guard: None, access: Default::default(), previews: Default::default(), previews_here: false };
        assert_eq!(r.redis_length(&id, &RedisLength::List("queue:default".into())).await.unwrap(), 3);
        assert_eq!(r.redis_length(&id, &RedisLength::List("queue:none".into())).await.unwrap(), 0, "an empty queue");
        assert_eq!(r.redis_length(&id, &RedisLength::Due("retry".into())).await.unwrap(), 1, "only the job whose time has come");
        assert!(r.redis_length(&id, &RedisLength::List("retry".into())).await.is_err(), "a sorted set isn't a list");
        assert!(r.redis_length("rd_none", &RedisLength::List("q".into())).await.is_err(), "no such Redis");
    }

    /// A roll tasks tenant's link gets an API key of its own (never the tenant's first), its URL
    /// as roll previews' tenant branch names it, and its signing keys read with that key (the
    /// tenant's routes take only its own keys); unlinking deletes the key.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tasks_link_gets_a_key_of_its_own_and_the_signing_keys() {
        use axum::response::IntoResponse;
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (s1, s2) = (seen.clone(), seen.clone());
        let router = axum::Router::new()
            .route("/_roll/tenants/{id}/keys", post(move |axum::extract::Path(t): axum::extract::Path<String>, axum::Json(b): axum::Json<serde_json::Value>| async move {
                s1.lock().unwrap().push(format!("key {t} {}", b["name"]));
                (axum::http::StatusCode::CREATED, axum::Json(serde_json::json!({ "id": "key_9", "name": b["name"], "token": "rtk_own" })))
            }))
            .route("/t/{id}/v1/tasks/keys", get(|h: axum::http::HeaderMap| async move {
                // As real roll tasks: the tenant's own key, or a 401.
                match h.get("authorization").and_then(|v| v.to_str().ok()) {
                    Some("Bearer rtk_own") => axum::Json(serde_json::json!({ "current": "whsec_now", "next": "whsec_next", "rotated_at": 1 })).into_response(),
                    _ => axum::http::StatusCode::UNAUTHORIZED.into_response(),
                }
            }))
            .route("/t/{id}/v1/tasks/api-keys/{key}", delete(move |axum::extract::Path((t, k)): axum::extract::Path<(String, String)>| async move {
                s2.lock().unwrap().push(format!("deleted {t} {k}"));
                axum::http::StatusCode::NO_CONTENT
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(axum::serve(listener, router.clone()).into_future());
        let products = crate::secrets::Api::default();
        products.set(router);
        let r = RollResources { postgres: None, redis: None, api: (base.clone(), None, reqwest::Client::new()), products, branches: None, search_guard: None, access: Default::default(), previews: Default::default(), previews_here: false };
        let m = r.link(LinkKind::Tasks, "shop", "svc_a", &Default::default()).await.unwrap().expect("a key of its own");
        assert_eq!(m.vars, [("ROLL_TASKS_TOKEN".to_string(), "rtk_own".to_string())]);
        let vars: std::collections::BTreeMap<String, String> = r.link_vars_as(LinkKind::Tasks, "shop", &m.vars).await.unwrap().into_iter().collect();
        assert_eq!(vars.get("ROLL_TASKS_URL"), Some(&format!("{base}/t/shop")));
        assert_eq!((vars.get("ROLL_TASKS_SIGNING_KEY").map(String::as_str), vars.get("ROLL_TASKS_NEXT_SIGNING_KEY").map(String::as_str)), (Some("whsec_now"), Some("whsec_next")));
        // Listing what it sets reads no key with anyone's credentials.
        assert_eq!(r.link_vars(LinkKind::Tasks, "shop").await.unwrap().len(), 1);
        r.unlink(LinkKind::Tasks, "shop", &m.kept).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), [r#"key shop "roll apps svc_a""#, "deleted shop key_9"]);
    }

    /// Unlinking a roll tasks tenant ends once its key is gone, whoever deleted it, and never while it works: against roll tasks
    /// itself, which answers a dead key, a wrong token and a tenant that isn't there alike.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tasks_key_counts_as_ended_only_once_its_gone() {
        use ::tasks::store::log::{Log, LogConfig};
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(LogConfig::new(Arc::new(object_store::memory::InMemory::new()), "tasks", dir.path().to_path_buf())).await.unwrap();
        let cell = ::tasks::tenants::Cell::start(log, Default::default()).await.unwrap();
        cell.create("shop").await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(axum::serve(listener, cell.clone().router()).into_future());
        let at = |router| {
            let products = crate::secrets::Api::default();
            products.set(router);
            RollResources { postgres: None, redis: None, api: (base.clone(), None, reqwest::Client::new()), products, branches: None, search_guard: None, access: Default::default(), previews: Default::default(), previews_here: false }
        };
        let (r, off) = (at(cell.clone().router()), at(axum::Router::new()));
        let key = async || r.link(LinkKind::Tasks, "shop", "svc_a", &Default::default()).await.unwrap().unwrap().kept;
        let unlink = async |r: &RollResources, kept: &str| r.unlink(LinkKind::Tasks, "shop", kept).await.is_ok();
        let (one, two) = (key().await, key().await);
        // Refused, though it is there: what was kept of its token doesn't open it.
        let mut refused: serde_json::Value = serde_json::from_str(&one).unwrap();
        refused["token"] = "rt_other".into();
        assert!(!unlink(&r, &refused.to_string()).await, "it still works");
        assert!(unlink(&r, &one).await);
        assert!(unlink(&r, &one).await, "gone already");
        assert!(!unlink(&off, &one).await, "nobody can say so where tasks is off");
        assert!(!unlink(&r, "{}").await, "which key it was can't be told");
        assert!(cell.delete("shop").await.unwrap());
        assert!(unlink(&r, &two).await, "gone with its tenant");
    }

    /// roll apps starts before roll-access and roll previews are handed to it: what it asks them
    /// until then has no answer, never a no it would keep.
    #[tokio::test]
    async fn what_isnt_up_yet_gives_no_answer() {
        use apps_control::integrations::LinkMakers as _;
        assert!(LinkMakers(Default::default()).deploys("usr_a", "svc_a", "staging").await.is_err());
        let of = |previews_here| RollResources { postgres: None, redis: None, api: (String::new(), None, reqwest::Client::new()), products: crate::secrets::Api::default(), branches: None, search_guard: None, access: Default::default(), previews: Default::default(), previews_here };
        assert!(of(true).mask_digest("prj_a", LinkKind::Postgres, "db").is_err());
        assert_eq!(of(false).mask_digest("prj_a", LinkKind::Postgres, "db").unwrap(), None, "a node without roll previews");
    }
}
