//! The kinds roll secrets' syncs push to (docs/secrets.md, "Syncs"): `github` (Actions secrets
//! through roll's GitHub App), `webhook` (values sealed to a key of the team's own) and `notify`
//! (that something changed, no values); `vercel`, `cloudflare` and `aws-ssm` are in
//! [`platforms`]; `aws-acm`, `azure-keyvault-cert` and `cloudflare-cert` (a `pki` key's
//! certificate where TLS terminates) are in [`certs`]; `search-inference` (roll search's inference endpoints keyed by a secret) is in
//! [`search`]. roll-secrets knows no platform: each kind is a
//! [`SyncTarget`] registered here.
//!
//! Errors name keys and the target, never a value. URLs a tenant chose are fetched through the
//! `PublicOnly` resolver with no redirects, a literal-host check and a bounded read.

use super::Api;
use axum::http::Method;
use code_github::GitHub;
use roll_secrets::syncs::{Push, Resources, SyncField, SyncTarget, Syncs};
use roll_secrets::{Error, Result, Value};
use serde_json::{Value as Json, json};
use std::sync::Arc;
use std::time::Duration;

mod certs;
mod platforms;
pub(super) mod search;

/// Where every sync's outside host goes instead (`ROLL_SECRETS_SYNC_FAKE`, local development
/// only): set once at startup by [`check_fake`].
static FAKE: std::sync::OnceLock<url::Url> = std::sync::OnceLock::new();

/// `ROLL_SECRETS_SYNC_FAKE`, checked at startup: a loopback `http(s)://` base URL with a port
/// (`127.0.0.1`, `[::1]` or `localhost`), so it can never send a real deployment's syncs to another
/// machine. Set, every sync target's outside host (GitHub, Vercel, Cloudflare, ACM, Key Vault, the
/// rest, a webhook's) is replaced by it, the provider's path kept, so one fake answers them all;
/// rolld warns, and Health says so (`syncs_faked`).
pub fn check_fake() -> anyhow::Result<()> {
    let Some(raw) = std::env::var("ROLL_SECRETS_SYNC_FAKE").ok().filter(|v| !v.trim().is_empty()) else { return Ok(()) };
    let fake = fake_base(&raw).map_err(|why| anyhow::anyhow!("ROLL_SECRETS_SYNC_FAKE: {why}"))?;
    tracing::warn!(fake = %fake, "ROLL_SECRETS_SYNC_FAKE is set: every sync goes to this local fake, never to the real platforms (local development only)");
    let _ = FAKE.set(fake);
    Ok(())
}

/// [`check_fake`]'s rule: `localhost` becomes `127.0.0.1`, so a guarded client (`PublicOnly`)
/// never resolves it.
fn fake_base(raw: &str) -> std::result::Result<url::Url, String> {
    let u = url::Url::parse(raw.trim()).map_err(|e| format!("{e}: it's a loopback http(s)://127.0.0.1:<port> URL"))?;
    let loopback = match u.host() {
        Some(url::Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    let bare = u.username().is_empty() && u.password().is_none() && u.query().is_none() && u.fragment().is_none() && u.path() == "/";
    if !matches!(u.scheme(), "http" | "https") || !loopback || u.port().is_none() || !bare {
        return Err("only a loopback http(s)://127.0.0.1:<port>, [::1]:<port> or localhost:<port> URL, with nothing after the port: it stands in for the platforms on this machine only".into());
    }
    let mut u = u;
    if matches!(u.host(), Some(url::Host::Domain(_))) {
        u.set_host(Some("127.0.0.1")).map_err(|e| e.to_string())?;
    }
    Ok(u)
}

/// A sync's request to `u`, sent to the fake instead when there is one: its path and query kept,
/// and the host it stood for in `x-roll-sync-host`.
fn faked(req: &mut reqwest::Request) {
    let Some(fake) = FAKE.get() else { return };
    let host = req.url().host_str().unwrap_or_default().to_string();
    let mut to = fake.clone();
    to.set_path(req.url().path());
    to.set_query(req.url().query());
    *req.url_mut() = to;
    if let Ok(h) = reqwest::header::HeaderValue::from_str(&host) {
        req.headers_mut().insert("x-roll-sync-host", h);
    }
}

/// The kinds rolld offers. `allow_private`: webhooks may go to private addresses and plain
/// `http` (`ROLL_CODE_WEBHOOK_ALLOW_PRIVATE`, local development only).
pub fn kinds(api: Api, allow_private: bool) -> Syncs {
    let github = match code_github::AppConfig::from_env() {
        Ok(Some(mut config)) => {
            if let Some(fake) = FAKE.get() {
                config.api_base = fake.as_str().trim_end_matches('/').to_string();
            }
            GitHub::new(config).map_err(|e| e.to_string())
        }
        Ok(None) => Err("roll's GitHub App isn't configured on this server (ROLL_GITHUB_APP_ID and the rest): connect it first".into()),
        Err(e) => Err(e.to_string()),
    };
    let mut hooks = Hooks::new(allow_private);
    hooks.sync = true;
    let mut s = Syncs::default();
    if let Some(fake) = FAKE.get() {
        s.faked(fake.as_str());
    }
    s.register(Arc::new(GitHubSync { api: api.clone(), github }));
    s.register(Arc::new(Webhook(hooks.clone())));
    s.register(Arc::new(Notify(hooks)));
    s.register(Arc::new(search::InferenceKeys(api)));
    let http = platforms::Http::new();
    s.register(Arc::new(platforms::Vercel(http.clone())));
    s.register(Arc::new(platforms::Cloudflare(http.clone())));
    s.register(Arc::new(platforms::Render(http.clone())));
    s.register(Arc::new(platforms::Netlify(http.clone())));
    s.register(Arc::new(platforms::Fly(http.clone())));
    s.register(Arc::new(platforms::Railway(http.clone())));
    s.register(Arc::new(platforms::Heroku(http.clone())));
    s.register(Arc::new(platforms::GoogleSecrets(http.clone())));
    s.register(Arc::new(platforms::AzureKeyVault(http.clone())));
    s.register(Arc::new(platforms::AzureDevOps(http.clone())));
    s.register(Arc::new(platforms::CircleCi(http.clone())));
    s.register(Arc::new(platforms::Bitbucket(http.clone())));
    s.register(Arc::new(platforms::TerraformCloud(http.clone())));
    s.register(Arc::new(platforms::DigitalOcean(http.clone())));
    s.register(Arc::new(platforms::SecretsManager(http.clone())));
    let guarded = platforms::Guarded::new(&http, allow_private);
    s.register(Arc::new(platforms::Supabase(guarded.clone())));
    s.register(Arc::new(platforms::CloudflarePages(guarded.clone())));
    s.register(Arc::new(platforms::AzureAppConfig(guarded.clone())));
    s.register(Arc::new(platforms::VaultKv(guarded)));
    s.register(Arc::new(certs::Acm(http.clone(), None)));
    s.register(Arc::new(certs::KeyVaultCert(http.clone(), certs::Azure::new())));
    s.register(Arc::new(certs::CloudflareCert(http.clone(), "https://api.cloudflare.com".into())));
    s.register(Arc::new(platforms::Ssm(http)));
    s.register(Arc::new(platforms::Kubernetes { allow_private }));
    s.register(Arc::new(platforms::GitLab { allow_private }));
    s
}

fn bad(m: impl Into<String>) -> Error {
    Error::BadRequest(m.into())
}

/// A target's string fields, in `names` order: `Some` if set. Unknown fields are refused.
fn target<const N: usize>(kind: &str, t: &Json, names: [(&str, bool); N]) -> Result<[Option<String>; N]> {
    let map = t.as_object().ok_or_else(|| bad(format!("a {kind} target is an object")))?;
    if let Some(k) = map.keys().find(|k| !names.iter().any(|(n, _)| n == k)) {
        return Err(bad(format!("a {kind} target has no field {k}")));
    }
    let mut out = [const { None }; N];
    for (i, (name, required)) in names.iter().enumerate() {
        out[i] = match map.get(*name) {
            None | Some(Json::Null) if !required => None,
            Some(Json::String(v)) if !v.trim().is_empty() => Some(v.trim().to_string()),
            _ => return Err(bad(format!("a {kind} target's {name} is a string"))),
        };
    }
    Ok(out)
}

/// A delivery id from what makes a request the same request: `dlv_` and 32 hex characters.
fn delivery_id(of: &str) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    format!("dlv_{}", Sha256::digest(of.as_bytes())[..16].iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// Run a future from the store's blocking threads.
fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Handle::current().block_on(f)
}

// ── github ──

/// Where a GitHub sync writes: a repo (its Actions secrets, one of its environments', or its
/// Dependabot secrets) or an organization (its Actions or Dependabot secrets, with the
/// repositories that may use them).
struct GitHubTarget {
    /// The GitHub repo, `owner/name` (`None`: an organization's secrets).
    repo: Option<String>,
    /// A GitHub organization's secrets instead of a repo's.
    org: Option<String>,
    /// A GitHub environment's secrets instead of the repo's.
    environment: Option<String>,
    /// Dependabot's secrets instead of Actions'.
    dependabot: bool,
    /// An organization's repositories that may use its secrets, by name: always `selected`, and
    /// only the project's own repos (at a push, those still trusted on its canvas).
    repos: Vec<String>,
}

impl GitHubTarget {
    fn label(&self) -> String {
        self.repo.clone().or_else(|| self.org.clone()).unwrap_or_default()
    }
}

struct GitHubSync {
    api: Api,
    github: std::result::Result<GitHub, String>,
}

/// GitHub's largest secret.
const GITHUB_VALUE_MAX: usize = 48 * 1024;

impl GitHubSync {
    fn github(&self) -> Result<&GitHub> {
        self.github.as_ref().map_err(|why| bad(why.clone()))
    }

    /// The target, and the App installation of a roll repo on the project's canvas whose GitHub
    /// repo it is (or, for an organization's secrets, that's in the organization, as is every
    /// selected repository): a project writes only through its own repos, never another
    /// tenant's that the App happens to reach. `resources` are the project's trusted ones
    /// (`Secrets::members`: `Workspace::trusts`). `strict` (making the sync): a listed repository
    /// that isn't one is refused; at a push, it's left out of the secrets' repositories instead.
    fn resolve(&self, resources: &Resources, t: &Json, strict: bool) -> Result<(GitHubTarget, u64)> {
        self.github()?;
        let mut rest = t.clone();
        let repos = rest.as_object_mut().and_then(|m| m.remove("repos"));
        let [repo, org, environment, secrets, visibility] = target("github", &rest, [("repo", false), ("org", false), ("environment", false), ("secrets", false), ("visibility", false)])?;
        let repos: Vec<String> = match repos {
            Some(Json::Array(a)) => a.into_iter().map(|v| v.as_str().map(|s| s.trim().to_string())).collect::<Option<_>>().unwrap_or_default(),
            Some(Json::String(s)) => s.split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect(),
            None | Some(Json::Null) => vec![],
            Some(_) => return Err(bad("repos lists the organization's repositories that may use the secrets")),
        };
        let dependabot = match secrets.as_deref() {
            None | Some("actions") => false,
            Some("dependabot") => true,
            Some(_) => return Err(bad("secrets is actions (the default) or dependabot")),
        };
        let mut t = GitHubTarget { repo, org, environment, dependabot, repos };
        let ok = |s: &str| !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        match (&t.repo, &t.org) {
            (Some(repo), None) => {
                if !repo.split_once('/').is_some_and(|(o, n)| ok(o) && ok(n)) {
                    return Err(bad("repo is the GitHub repo's owner/name"));
                }
                if visibility.is_some() || !t.repos.is_empty() {
                    return Err(bad("visibility and repos are an organization's secrets': a repo's are its own"));
                }
            }
            (None, Some(org)) => {
                if !ok(org) {
                    return Err(bad("org is a GitHub organization's login"));
                }
                if t.environment.is_some() {
                    return Err(bad("environment is a repo's: an organization's secrets have none"));
                }
                // Never `all` or `private`: those reach repos of the organization that aren't the
                // project's (other teams' workflows), and a canvas proves nothing about them.
                if visibility.as_deref().is_some_and(|v| v != "selected") {
                    return Err(bad("an org secret reaches only the project's own repos: list them in `repos` (visibility is selected)"));
                }
                if t.repos.is_empty() || t.repos.len() > 100 {
                    return Err(bad("an org secret reaches only the project's own repos: list them in `repos` (1–100)"));
                }
                if t.repos.iter().any(|r| !ok(r.rsplit('/').next().unwrap_or_default()) || r.split_once('/').is_some_and(|(o, _)| !o.eq_ignore_ascii_case(org))) {
                    return Err(bad(format!("repos are repositories of {org}, by name")));
                }
            }
            _ => return Err(bad("a github target names a repo (owner/name) or an org, one of them")),
        }
        if t.environment.as_ref().is_some_and(|e| e.is_empty() || e.len() > 255 || e.contains('/')) {
            return Err(bad("environment is a GitHub environment's name"));
        }
        if t.dependabot && t.environment.is_some() {
            return Err(bad("Dependabot's secrets have no environment"));
        }
        // The project's own repos on GitHub, with their installations.
        let mut canvas: Vec<(String, u64)> = vec![];
        for (_, r) in resources.iter().filter(|(k, _)| k == "repo") {
            let path = format!("/v1/code/repos/{}", r.split('/').map(|p| urlencoding::encode(p).into_owned()).collect::<Vec<_>>().join("/"));
            let Ok(repo) = self.api.call(Method::GET, &path, None) else { continue };
            let g = &repo["github"];
            if let Some(installation) = g["installation_id"].as_u64() {
                canvas.push((format!("{}/{}", g["owner"].as_str().unwrap_or_default(), g["repo"].as_str().unwrap_or_default()), installation));
            }
        }
        match (&t.repo, &t.org) {
            (Some(repo), _) => match canvas.iter().find(|(name, _)| name.eq_ignore_ascii_case(repo)) {
                Some((_, installation)) => Ok((t, *installation)),
                None => Err(bad(format!("{repo} isn't the GitHub repo of a roll repo on this project's canvas"))),
            },
            (None, Some(org)) => {
                let in_org: Vec<&(String, u64)> = canvas.iter().filter(|(name, _)| name.split_once('/').is_some_and(|(o, _)| o.eq_ignore_ascii_case(org))).collect();
                let Some((_, installation)) = in_org.first() else {
                    return Err(bad(format!("no roll repo on this project's canvas is in the GitHub organization {org}")));
                };
                let trusted = |r: &String| {
                    let name = r.rsplit('/').next().unwrap_or_default();
                    in_org.iter().any(|(full, _)| full.rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case(name)))
                };
                if strict && let Some(r) = t.repos.iter().find(|r| !trusted(r)) {
                    return Err(bad(format!("{r} isn't the GitHub repo of a roll repo on this project's canvas: an org secret reaches only the project's own repos")));
                }
                // At a push: a repo dropped from the canvas, or no longer trusted, leaves the list.
                let installation = *installation;
                t.repos.retain(|r| trusted(r));
                Ok((t, installation))
            }
            (None, None) => unreachable!("checked"),
        }
    }
}

/// The note an org sync keeps of the repository list its secrets have.
const REPOSITORIES: &str = "github.repositories";

/// A repository id list, as noted: the same ids in any order are the same list.
fn repositories_digest(ids: &[u64]) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    let joined = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    Sha256::digest(joined.as_bytes())[..12].iter().map(|b| format!("{b:02x}")).collect()
}

/// A name GitHub takes for a secret.
fn github_name(name: &str) -> Result<()> {
    let mut chars = name.chars();
    let ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok || name.to_ascii_uppercase().starts_with("GITHUB_") {
        return Err(bad(format!("{name} can't be a GitHub secret's name (GITHUB_ is reserved): leave it out with keys, or set a prefix")));
    }
    Ok(())
}

impl SyncTarget for GitHubSync {
    fn kind(&self) -> &str {
        "github"
    }
    fn label(&self) -> &str {
        "GitHub Actions and Dependabot secrets"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "repo", label: "Repository (or an org below)", required: false, placeholder: "acme/web" },
            SyncField { name: "org", label: "Organization (its own secrets, instead of a repo's)", required: false, placeholder: "acme" },
            SyncField { name: "environment", label: "GitHub environment (optional, a repo's)", required: false, placeholder: "production" },
            SyncField { name: "secrets", label: "Secrets (actions or dependabot)", required: false, placeholder: "actions" },
            SyncField { name: "repos", label: "The org's repos that get them (the project's own)", required: false, placeholder: "web, api" },
        ];
        F
    }
    fn refuses(&self, name: &str) -> Option<String> {
        github_name(name).err().map(|e| e.to_string())
    }
    /// GitHub keeps secret names upper-case: `db_url` and `DB_URL` are one secret.
    fn fold(&self, name: &str) -> String {
        name.to_ascii_uppercase()
    }
    /// `github:repo:acme/web[:env:production][:dependabot]` or `github:org:acme[:dependabot]`:
    /// an org secret's `repos` (who may use it) aren't where it is.
    fn place(&self, t: &Json) -> String {
        let field = |k: &str| t[k].as_str().map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty());
        let mut place = match (field("repo"), field("org")) {
            (Some(repo), _) => format!("github:repo:{repo}"),
            (None, Some(org)) => format!("github:org:{org}"),
            (None, None) => "github:".into(),
        };
        if let Some(env) = field("environment") {
            place.push_str(&format!(":env:{env}"));
        }
        if field("secrets").as_deref() == Some("dependabot") {
            place.push_str(":dependabot");
        }
        place
    }
    fn check(&self, _: &str, resources: &Resources, t: &Json) -> Result<()> {
        self.resolve(resources, t, true).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (t, installation) = self.resolve(p.resources, t, false)?;
        let gh = self.github()?;
        let what = t.label();
        let at = |why: String| Error::Link(format!("github {what}: {why}"));
        for name in p.changed {
            github_name(name)?;
            if p.values.get(name).is_some_and(|v| v.expose().len() > GITHUB_VALUE_MAX) {
                return Err(bad(format!("{name} is longer than GitHub's 48 KB")));
            }
        }
        let place = match (&t.repo, &t.org) {
            (Some(repo), _) => {
                let (owner, repo) = repo.split_once('/').expect("checked");
                match t.dependabot {
                    true => code_github::SecretsAt::RepoDependabot { owner, repo },
                    false => code_github::SecretsAt::Repo { owner, repo, environment: t.environment.as_deref() },
                }
            }
            (None, Some(org)) => code_github::SecretsAt::Org { org, dependabot: t.dependabot },
            (None, None) => unreachable!("checked"),
        };
        block_on(async {
            // An organization's selected repositories (the project's own, trusted now), by the ids
            // GitHub takes.
            let mut ids = vec![];
            if let Some(org) = &t.org {
                for r in &t.repos {
                    let name = r.rsplit('/').next().unwrap_or_default();
                    ids.push(gh.repository(installation, org, name).await.map_err(|e| at(format!("{name}: {e}")))?.id);
                }
            }
            let visibility = t.org.as_ref().map(|_| code_github::OrgVisibility { visibility: "selected", repository_ids: &ids });
            // Only names this sync made: a secret of the name that roll didn't create (an org
            // owner's `NPM_TOKEN`) is never overwritten, narrowed or deleted. Asked before the
            // first write of each name; it's named under "not synced" until it's gone there.
            let theirs = match t.org {
                Some(_) => "an org secret of that name exists and roll didn't make it".to_string(),
                None => format!("a secret of that name exists in {what} and roll didn't make it"),
            };
            if !p.changed.is_empty() {
                let key = gh.secrets_public_key(installation, &place).await.map_err(|e| at(format!("the secrets key: {e}")))?;
                for name in p.changed {
                    let Some(v) = p.values.get(name) else { continue };
                    if !p.owned.owns(name) && gh.secret_exists(installation, &place, name).await.map_err(|e| at(format!("{name}: {e}")))? {
                        p.owned.refuse(name, theirs.clone());
                        continue;
                    }
                    gh.put_secret(installation, &place, &key, name, v.expose(), visibility).await.map_err(|e| at(format!("{name}: {e}")))?;
                    p.owned.made(name);
                }
            }
            // The rest of an organization's names take the list as it is now, so a repo that
            // left the canvas loses every one of them at this push, not only the changed ones;
            // only when the list changed since the last push that set it (the sync's note, by
            // digest), so a push spends no call of the App's rate limit per unchanged secret.
            if t.org.is_some() {
                let list = repositories_digest(&ids);
                if p.owned.note(REPOSITORIES).as_deref() != Some(list.as_str()) {
                    for name in p.values.keys().filter(|n| !p.changed.contains(n) && p.owned.owns(n)) {
                        gh.set_secret_repositories(installation, &place, name, &ids).await.map_err(|e| at(format!("{name}'s repositories: {e}")))?;
                    }
                    p.owned.set_note(REPOSITORIES, list);
                }
            }
            // A removed name that isn't the sync's stays: it was never roll's to delete.
            for name in p.removed.iter().filter(|n| p.owned.owns(n)) {
                gh.delete_secret(installation, &place, name).await.map_err(|e| at(format!("deleting {name}: {e}")))?;
                p.owned.deleted(name);
            }
            Ok(())
        })
    }
}

// ── webhook and notify ──

/// Requests to URLs tenants chose.
#[derive(Clone)]
struct Hooks {
    client: reqwest::Client,
    allow_private: bool,
    /// A sync's (webhook, notify): sent to `ROLL_SECRETS_SYNC_FAKE` when it's set.
    sync: bool,
}

/// The most of an answer read (and dropped).
const ANSWER_MAX: usize = 64 * 1024;

impl Hooks {
    fn new(allow_private: bool) -> Hooks {
        Hooks::with_agent(allow_private, "roll-secrets-sync")
    }

    fn with_agent(allow_private: bool, agent: &str) -> Hooks {
        let mut b = reqwest::Client::builder().timeout(Duration::from_secs(15)).redirect(reqwest::redirect::Policy::none()).user_agent(agent);
        if !allow_private {
            b = b.dns_resolver(roll_net::PublicOnly).no_proxy();
        }
        Hooks { client: b.build().expect("an HTTP client"), allow_private, sync: false }
    }

    fn url(&self, raw: &str) -> Result<url::Url> {
        let u = url::Url::parse(raw.trim()).map_err(|e| bad(format!("url: {e}")))?;
        let scheme_ok = u.scheme() == "https" || (self.allow_private && u.scheme() == "http");
        if !scheme_ok || raw.len() > 2048 || u.host_str().is_none() {
            return Err(bad("url is a public https:// URL"));
        }
        if !self.allow_private && roll_net::literal_private_host(&u) {
            return Err(bad(format!("{} is a private address", u.host_str().unwrap_or_default())));
        }
        Ok(u)
    }

    /// GET `url` (the same guards: https, public addresses, no redirects), a 2xx only, at most
    /// `limit` bytes: an OIDC issuer's discovery document and keys.
    fn get_bounded(&self, url: &str, limit: usize) -> Result<Vec<u8>> {
        self.get_accepting(url, limit, "application/json")
    }

    /// [`Hooks::get_bounded`], asking for `accept`.
    fn get_accepting(&self, url: &str, limit: usize, accept: &str) -> Result<Vec<u8>> {
        let u = self.url(url)?;
        let host = u.host_str().unwrap_or_default().to_string();
        block_on(async {
            let mut resp = self.client.get(u).header("accept", accept).send().await.map_err(|e| Error::Link(format!("{host}: {}", e.without_url())))?;
            if !resp.status().is_success() {
                return Err(Error::Link(format!("{host} answered {}", resp.status())));
            }
            let mut out = Vec::new();
            while let Some(c) = resp.chunk().await.map_err(|e| Error::Link(format!("{host}: {}", e.without_url())))? {
                if out.len() + c.len() > limit {
                    return Err(Error::Link(format!("{host}: an answer over {limit} bytes")));
                }
                out.extend_from_slice(&c);
            }
            Ok(out)
        })
    }

    /// POST `body`, signed with the sync's secret.
    fn post(&self, url: &url::Url, p: &Push<'_>, body: &Json) -> Result<()> {
        let secret = p.secret.ok_or_else(|| Error::Internal("a signed sync has no secret".into()))?;
        // The same push (sync, digest) is the same delivery, however often it's retried.
        let delivery = delivery_id(&format!("{}:{}", p.sync, p.digest));
        self.post_signed(url, ("x-roll-sync", p.sync), &delivery, secret, body)
    }

    /// POST `body` signed as every roll webhook is (roll code's, roll-access's): `X-Roll-Timestamp`,
    /// `X-Roll-Signature-256: sha256=HMAC(secret, "ts.body")` and `X-Roll-Delivery` (the same on
    /// every retry, for receivers that dedupe), and `who` naming the sender. Any 2xx is success;
    /// the answer is read up to [`ANSWER_MAX`] and dropped.
    fn post_signed(&self, url: &url::Url, who: (&str, &str), delivery: &str, secret: &Value, body: &Json) -> Result<()> {
        self.send_signed(url, who, delivery, secret, body, None).map(|_| ())
    }

    /// POST `body` as is with `headers` (a SIEM's own format and credential): the same guards, any
    /// 2xx is success, the answer drained up to [`ANSWER_MAX`].
    fn post_plain(&self, url: &url::Url, content_type: &str, headers: &[(&str, String)], body: Vec<u8>) -> Result<()> {
        let host = url.host_str().unwrap_or_default().to_string();
        block_on(async {
            let mut req = self.client.post(url.clone()).header("content-type", content_type);
            for (k, v) in headers {
                req = req.header(*k, v);
            }
            let mut resp = req.body(body).send().await.map_err(|e| Error::Link(format!("{host}: {}", e.without_url())))?;
            let status = resp.status();
            let wait = asked_to_wait(&resp);
            let mut read = 0;
            while read < ANSWER_MAX {
                match resp.chunk().await {
                    Ok(Some(c)) => read += c.len(),
                    _ => break,
                }
            }
            if !status.is_success() {
                return Err(refused(&host, status, wait));
            }
            Ok(())
        })
    }

    /// POST `body` signed; with `keep`, the 2xx answer (at most `keep` bytes), else it's drained.
    fn send_signed(&self, url: &url::Url, who: (&str, &str), delivery: &str, secret: &Value, body: &Json, keep: Option<usize>) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        use roll_crypto::hmac::Mac as _;
        let host = url.host_str().unwrap_or_default().to_string();
        let body = serde_json::to_vec(body).expect("JSON");
        let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs().to_string();
        let mut mac = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(secret.expose().as_bytes()).expect("any key length");
        mac.update(ts.as_bytes());
        mac.update(b".");
        mac.update(&body);
        let sig: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
        block_on(async {
            let mut req = self
                .client
                .post(url.clone())
                .header("content-type", "application/json")
                .header(who.0, who.1)
                .header("x-roll-timestamp", &ts)
                .header("x-roll-signature-256", format!("sha256={sig}"))
                .header("x-roll-delivery", delivery)
                .body(body)
                .build()
                .map_err(|e| Error::Link(format!("{host}: {}", e.without_url())))?;
            if self.sync {
                faked(&mut req);
            }
            let mut resp = self
                .client
                .execute(req)
                .await
                // Without the URL: it may carry a token of the receiver's.
                .map_err(|e| Error::Link(format!("{host}: {}", e.without_url())))?;
            let status = resp.status();
            let wait = asked_to_wait(&resp);
            if let (Some(limit), true) = (keep, status.is_success()) {
                // The answer may hold a value: zeroed when dropped, never in an error.
                let mut out = zeroize::Zeroizing::new(Vec::new());
                while let Some(c) = resp.chunk().await.map_err(|e| Error::Link(format!("{host}: {}", e.without_url())))? {
                    if out.len() + c.len() > limit {
                        return Err(Error::Link(format!("{host}: an answer over {limit} bytes")));
                    }
                    out.extend_from_slice(&c);
                }
                return Ok(out);
            }
            let mut read = 0;
            while read < ANSWER_MAX {
                match resp.chunk().await {
                    Ok(Some(c)) => read += c.len(),
                    _ => break,
                }
            }
            if !status.is_success() {
                return Err(refused(&host, status, wait));
            }
            Ok(Default::default())
        })
    }
}

/// How long a 429 or 503 asked the sender to wait (`Retry-After`), bounded by
/// [`roll_secrets::sinks::retry_after`]: never what the peer says past the longest backoff.
fn asked_to_wait(resp: &reqwest::Response) -> Option<i64> {
    if !matches!(resp.status().as_u16(), 429 | 503) {
        return None;
    }
    let v = resp.headers().get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    roll_secrets::sinks::retry_after(v, i64::try_from(now).ok()?)
}

/// A refusal from `host`: how long it asked to wait, when it did.
fn refused(host: &str, status: reqwest::StatusCode, wait: Option<i64>) -> Error {
    let m = format!("{host} answered {status}");
    match wait {
        Some(ms) => Error::Throttled(m, ms),
        None => Error::Link(m),
    }
}

/// An audit event with its project named (an index or a SIEM holds many projects' events).
fn with_project(e: &Json, project: &str) -> Json {
    let mut e = e.clone();
    e["project"] = Json::String(project.to_string());
    e
}

/// Audit sinks' deliveries (roll_secrets::sinks): the same client, signature and guards.
/// The products' routes too: a sink can be a roll bucket (`bucket:<name>`).
pub struct AuditDeliver(Hooks, Api, Arc<Trusting>);

impl AuditDeliver {
    pub fn new(allow_private: bool, api: Api) -> AuditDeliver {
        AuditDeliver(Hooks::new(allow_private), api, Arc::default())
    }
}

/// Clients that trust one Kubernetes cluster's own CA ([`AuditDeliver::request_trusting`]), by
/// the CA's PEM digest: one per CA on this node, reused across calls (its connections and TLS
/// sessions with it), so a lease's seven calls make one handshake, not seven. Each trusts only its
/// own CA, as one built per call did. Dropped once unused for [`TRUSTING_IDLE`]; [`TRUSTING_MAX`]
/// at most (the least recently used goes first).
#[derive(Default)]
pub(crate) struct Trusting(std::sync::Mutex<std::collections::HashMap<[u8; 32], (reqwest::Client, std::time::Instant)>>);

const TRUSTING_IDLE: Duration = Duration::from_secs(10 * 60);
const TRUSTING_MAX: usize = 64;

impl Trusting {
    /// The client for `pem`, built by `build` when there's none (an error is never kept).
    fn client(&self, pem: &str, build: impl FnOnce() -> Result<reqwest::Client>) -> Result<reqwest::Client> {
        use roll_crypto::sha2::Digest as _;
        let key: [u8; 32] = roll_crypto::sha2::Sha256::digest(pem.as_bytes()).into();
        let now = std::time::Instant::now();
        let mut m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        m.retain(|_, (_, used)| now.duration_since(*used) < TRUSTING_IDLE);
        if let Some((client, used)) = m.get_mut(&key) {
            *used = now;
            return Ok(client.clone());
        }
        let client = build()?;
        if m.len() >= TRUSTING_MAX
            && let Some(oldest) = m.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| *k)
        {
            m.remove(&oldest);
        }
        m.insert(key, (client.clone(), now));
        Ok(client)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

impl roll_secrets::Deliver for AuditDeliver {
    fn check(&self, url: &str) -> Result<()> {
        self.0.url(url).map(|_| ())
    }

    // Scheduled backups: a roll bucket's objects, through roll storage's own routes in process.
    fn put_object(&self, bucket: &str, key: &str, body: &Json) -> Result<()> {
        self.1.call(axum::http::Method::PUT, &format!("/v1/storage/buckets/{}/upload?key={}", urlencoding::encode(bucket), urlencoding::encode(key)), Some(body.clone())).map(|_| ())
    }

    fn get_object(&self, bucket: &str, key: &str, limit: usize) -> Result<Json> {
        self.1.get_bounded(&format!("/v1/storage/buckets/{}/download?key={}", urlencoding::encode(bucket), urlencoding::encode(key)), limit)
    }

    fn list_objects(&self, bucket: &str, prefix: &str) -> Result<Vec<String>> {
        let v = self.1.call(axum::http::Method::GET, &format!("/v1/storage/buckets/{}/objects?prefix={}&limit=1000", urlencoding::encode(bucket), urlencoding::encode(prefix)), None)?;
        Ok(v["objects"].as_array().into_iter().flatten().filter_map(|o| o["key"].as_str().map(str::to_string)).collect())
    }

    fn delete_object(&self, bucket: &str, key: &str) -> Result<()> {
        self.1.call(axum::http::Method::DELETE, &format!("/v1/storage/buckets/{}/object?key={}", urlencoding::encode(bucket), urlencoding::encode(key)), None).map(|_| ())
    }

    fn post(&self, url: &str, id: &str, secret: &Value, body: &Json) -> Result<()> {
        // A retried batch is the same delivery: the same object, written again.
        if let Some(bucket) = url.strip_prefix(roll_secrets::sinks::BUCKET) {
            let delivery = delivery_id(&format!("{id}:{body}"));
            let key = format!("roll-secrets/audit/{id}/{delivery}.json");
            return self.1.call(axum::http::Method::PUT, &format!("/v1/storage/buckets/{}/upload?key={}", urlencoding::encode(bucket), urlencoding::encode(&key)), Some(body.clone())).map(|_| ());
        }
        // A topic of a roll stream: one record per event, keyed by its audit id (a retried batch may
        // produce an event again: consumers dedupe by key).
        if let Some(rest) = url.strip_prefix(roll_secrets::sinks::STREAM) {
            let (stream, topic) = rest.split_once('/').ok_or_else(|| Error::BadRequest(format!("{url}: stream:<id>/<topic>")))?;
            let records: Vec<Json> = body["events"].as_array().into_iter().flatten().map(|e| serde_json::json!({ "key": e["id"].to_string(), "value": e })).collect();
            return self.1.call(axum::http::Method::POST, &format!("/v1/streams/{}/topics/{}/records", urlencoding::encode(stream), urlencoding::encode(topic)), Some(serde_json::json!({ "records": records }))).map(|_| ());
        }
        // An index of a roll search cluster: one document per event, its id the audit id, so a
        // retried batch writes the same documents again (bulk, in one request).
        if let Some(rest) = url.strip_prefix(roll_secrets::sinks::SEARCH) {
            let (cluster, index) = rest.split_once('/').ok_or_else(|| Error::BadRequest(format!("{url}: search:<cluster>/<index>")))?;
            let project = body["project"].as_str().unwrap_or_default();
            let mut ndjson = String::new();
            for e in body["events"].as_array().into_iter().flatten() {
                ndjson.push_str(&serde_json::json!({ "index": { "_id": e["id"].to_string() } }).to_string());
                ndjson.push('\n');
                ndjson.push_str(&with_project(e, project).to_string());
                ndjson.push('\n');
            }
            let path = format!("/v1/search/clusters/{}/indices/{}/bulk", urlencoding::encode(cluster), urlencoding::encode(index));
            let (status, v) = self.1.post_raw(&path, "application/x-ndjson", ndjson.into_bytes())?;
            if !status.is_success() {
                return Err(Error::Link(format!("search {cluster}/{index}: {} {}", status.as_u16(), v.get("error").map(|e| e.to_string()).unwrap_or_default())));
            }
            // Bulk answers 200 with per-document errors: any is a failed batch, sent again later.
            if v["errors"].as_bool() == Some(true) {
                let first = v["items"].as_array().into_iter().flatten().find_map(|i| i["index"]["error"]["reason"].as_str()).unwrap_or("a document was refused");
                return Err(Error::Link(format!("search {cluster}/{index}: {first}")));
            }
            return Ok(());
        }
        let u = self.0.url(url)?;
        // A retried batch (or notice) is the same body: the same delivery.
        let delivery = delivery_id(&format!("{id}:{body}"));
        self.0.post_signed(&u, ("x-roll-sink", id), &delivery, secret, body)
    }

    /// A batch as a SIEM takes it (roll_secrets::sinks::FORMATS): Splunk's HTTP Event Collector
    /// (one event per line), Datadog's Logs intake (a JSON array), or roll's JSON with a bearer
    /// token. Never a value: audit rows hold none, and the token goes only in its header.
    fn post_format(&self, url: &str, id: &str, secret: &Value, format: &str, token: Option<&Value>, body: &Json) -> Result<()> {
        if format == "roll" {
            return self.post(url, id, secret, body);
        }
        let token = token.ok_or_else(|| Error::BadRequest(format!("a {format} sink needs its token")))?;
        let u = self.0.url(url)?;
        let (project, events) = (body["project"].as_str().unwrap_or_default(), body["events"].as_array().cloned().unwrap_or_default());
        let (content_type, header, payload) = match format {
            "splunk" => {
                let lines: Vec<String> = events
                    .iter()
                    .map(|e| serde_json::json!({ "time": e["at"].as_i64().unwrap_or_default() as f64 / 1000.0, "host": "roll", "source": "roll-secrets", "sourcetype": "roll:audit", "event": with_project(e, project) }).to_string())
                    .collect();
                ("application/json", ("authorization", format!("Splunk {}", token.expose())), lines.join("\n").into_bytes())
            }
            "datadog" => {
                let logs: Vec<Json> = events
                    .iter()
                    .map(|e| serde_json::json!({ "ddsource": "roll", "service": "roll-secrets", "ddtags": format!("project:{project},action:{}", e["action"].as_str().unwrap_or_default()), "message": e["summary"], "roll": with_project(e, project) }))
                    .collect();
                ("application/json", ("dd-api-key", token.expose().to_string()), serde_json::to_vec(&logs).expect("JSON"))
            }
            "bearer" => ("application/json", ("authorization", format!("Bearer {}", token.expose())), serde_json::to_vec(body).expect("JSON")),
            f => return Err(Error::BadRequest(format!("no sink format {f}"))),
        };
        self.0.post_plain(&u, content_type, &[header, ("x-roll-sink", id.to_string())], payload)
    }

    /// A Kubernetes API server (roll_secrets::kubernetes): with its own CA, [`Self::request`]
    /// through a client of its own that trusts only that CA (kept for the next call: [`Trusting`]),
    /// with the same guards (HTTPS, public, no redirects, the timeout, a bounded answer). Nothing
    /// else's calls trust it.
    fn request_trusting(&self, ca: Option<&str>, method: &str, url: &str, headers: &[(&str, &Value)], body: Option<(&str, &Value)>, limit: usize) -> Result<(u16, zeroize::Zeroizing<Vec<u8>>)> {
        let Some(pem) = ca else { return self.request(method, url, headers, body, limit) };
        let host = self.0.url(url)?.host_str().unwrap_or_default().to_string();
        let allow_private = self.0.allow_private;
        let client = self.2.client(pem, || {
            let roots = reqwest::Certificate::from_pem_bundle(pem.as_bytes()).ok().filter(|c| !c.is_empty()).ok_or_else(|| bad(format!("the CA for {host} isn't PEM certificates")))?;
            let mut b = reqwest::Client::builder().timeout(Duration::from_secs(15)).redirect(reqwest::redirect::Policy::none()).user_agent("roll-secrets-sync").tls_certs_only(roots);
            if !allow_private {
                b = b.dns_resolver(roll_net::PublicOnly).no_proxy();
            }
            b.build().map_err(|_| bad(format!("the CA for {host} isn't one roll can use")))
        })?;
        AuditDeliver(Hooks { client, allow_private, sync: false }, self.1.clone(), self.2.clone()).request(method, url, headers, body, limit)
    }

    /// A rotator's call: the same guards and signature, and its answer. Each call is its own
    /// delivery: issuing twice makes two values.
    fn call(&self, url: &str, id: &str, secret: &Value, body: &Json, limit: usize) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        let u = self.0.url(url)?;
        let delivery = roll_secrets::names::new_id("dlv", 16);
        self.0.send_signed(&u, ("x-roll-rotator", id), &delivery, secret, body, Some(limit))
    }

    /// A vendor's API (roll_secrets::saas): the same guards (HTTPS, public, no redirects, the
    /// timeout), any status, at most `limit` bytes of answer. Headers, body and answer may hold
    /// credentials: an error names the host and what failed, never them.
    fn request(&self, method: &str, url: &str, headers: &[(&str, &Value)], body: Option<(&str, &Value)>, limit: usize) -> Result<(u16, zeroize::Zeroizing<Vec<u8>>)> {
        let u = self.0.url(url)?;
        let host = u.host_str().unwrap_or_default().to_string();
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| Error::Internal(format!("{method} isn't an HTTP method")))?;
        let mut req = self.0.client.request(method, u);
        for (name, value) in headers {
            let mut v = reqwest::header::HeaderValue::from_str(value.expose()).map_err(|_| bad(format!("a {name} header roll can't send to {host}")))?;
            v.set_sensitive(true);
            req = req.header(*name, v);
        }
        req = match body {
            Some((content_type, b)) => req.header("content-type", content_type).body(b.expose().as_bytes().to_vec()),
            None => req.header("content-length", "0"),
        };
        block_on(async {
            let mut resp = req.send().await.map_err(|e| Error::Link(format!("{host}: {}", e.without_url())))?;
            let status = resp.status().as_u16();
            let mut out = zeroize::Zeroizing::new(Vec::new());
            while let Some(c) = resp.chunk().await.map_err(|e| Error::Link(format!("{host}: {}", e.without_url())))? {
                if out.len() + c.len() > limit {
                    return Err(Error::Link(format!("{host}: an answer over {limit} bytes")));
                }
                out.extend_from_slice(&c);
            }
            Ok((status, out))
        })
    }

    /// An OIDC issuer's documents: the same guards, a 2xx only, at most `limit` bytes.
    fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>> {
        self.0.get_bounded(url, limit)
    }

    /// An AWS identity's signed `GetCallerIdentity`, sent on to STS: the URL is rebuilt from a
    /// host roll_secrets checked (checked again here), never the client's; any status comes back
    /// with at most `limit` bytes of the answer.
    fn sts(&self, host: &str, headers: &[(String, String)], body: &str, limit: usize) -> Result<(u16, Vec<u8>)> {
        if !roll_secrets::aws_identity::sts_host(host) {
            return Err(bad(format!("{host} isn't an STS endpoint")));
        }
        let u = self.0.url(&format!("https://{host}/"))?;
        block_on(async {
            let mut req = self.0.client.post(u).body(body.to_string());
            for (k, v) in headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let mut resp = req.send().await.map_err(|e| Error::Link(format!("{host}: {}", e.without_url())))?;
            let status = resp.status().as_u16();
            let mut out = Vec::new();
            while let Some(c) = resp.chunk().await.map_err(|e| Error::Link(format!("{host}: {}", e.without_url())))? {
                if out.len() + c.len() > limit {
                    return Err(Error::Link(format!("{host}: an answer over {limit} bytes")));
                }
                out.extend_from_slice(&c);
            }
            Ok((status, out))
        })
    }
}

/// The guarded client as roll-oidc's fetcher, for roll-access's trusted machine clients: the same
/// one roll secrets' identities fetch with.
pub struct OidcFetch(Hooks);

impl OidcFetch {
    pub fn new(allow_private: bool) -> OidcFetch {
        OidcFetch(Hooks::new(allow_private))
    }
}

impl roll_oidc::Fetch for OidcFetch {
    fn get(&self, url: &str, limit: usize) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        self.0.get_bounded(url, limit).map_err(|e| Box::new(e) as _)
    }
}

/// The guarded client for what a page names on another site (roll previews: a replay's fonts from
/// other sites, fetched once when the recording is kept): `https:` only, public addresses only
/// (the literal-host check, then `PublicOnly`), no redirects, 15 s, a 2xx, its body bounded by the
/// caller. Private addresses (and `http:`) only where webhooks may reach them.
pub struct PageFetch(Hooks);

impl PageFetch {
    pub fn new(allow_private: bool) -> PageFetch {
        PageFetch(Hooks::with_agent(allow_private, "roll-previews"))
    }
}

impl roll_oidc::Fetch for PageFetch {
    fn get(&self, url: &str, limit: usize) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        self.0.get_accepting(url, limit, "*/*").map_err(|e| Box::new(e) as _)
    }
}

struct Webhook(Hooks);

impl Webhook {
    /// The URL, and the recipient: a base64url seal key (X25519, or a P-256 point: roll-seal), whose holder alone opens the
    /// values.
    fn target(&self, t: &Json) -> Result<(url::Url, String)> {
        let [url, recipient] = target("webhook", t, [("url", true), ("recipient", true)])?;
        Ok((self.0.url(&url.unwrap_or_default())?, recipient.unwrap_or_default()))
    }
}

impl SyncTarget for Webhook {
    fn kind(&self) -> &str {
        "webhook"
    }
    fn label(&self) -> &str {
        "Webhook (sealed values)"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[
            SyncField { name: "url", label: "URL", required: true, placeholder: "https://deploy.example.com/roll" },
            SyncField { name: "recipient", label: "Recipient key (X25519, base64url)", required: true, placeholder: "the receiver's public key" },
        ];
        F
    }
    fn signed(&self) -> bool {
        true
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        let (_, recipient) = self.target(t)?;
        // Seal nothing to check the key is one.
        roll_secrets::crypto::seal_to(&recipient, "check", b"").map_err(|e| bad(format!("recipient: {e}")))?;
        Ok(())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let (url, recipient) = self.target(t)?;
        let values: serde_json::Map<String, Json> = p.values.iter().map(|(k, v)| (k.clone(), Json::String(v.expose().to_string()))).collect();
        // Zeroized on drop.
        let plain = roll_secrets::Value::new(serde_json::to_string(&values).expect("JSON"));
        drop(values);
        let context = format!("roll-secrets-sync:{}", p.sync);
        let sealed = roll_secrets::crypto::seal_to(&recipient, &context, plain.expose().as_bytes()).map_err(|e| bad(format!("recipient: {e}")))?;
        let body = json!({
            "sync": p.sync, "project": p.project, "environment": p.environment, "path": p.path, "digest": p.digest, "at": p.at,
            "changed": p.changed, "removed": p.removed, "context": context, "sealed": sealed,
        });
        self.0.post(&url, p, &body)
    }
}

struct Notify(Hooks);

impl Notify {
    fn url(&self, t: &Json) -> Result<url::Url> {
        let [url] = target("notify", t, [("url", true)])?;
        self.0.url(&url.unwrap_or_default())
    }
}

impl SyncTarget for Notify {
    fn kind(&self) -> &str {
        "notify"
    }
    fn label(&self) -> &str {
        "Deploy hook (no values)"
    }
    fn fields(&self) -> &[SyncField] {
        const F: &[SyncField] = &[SyncField { name: "url", label: "URL", required: true, placeholder: "https://api.example.com/deploy-hook" }];
        F
    }
    fn values(&self) -> bool {
        false
    }
    fn signed(&self) -> bool {
        true
    }
    fn check(&self, _: &str, _: &Resources, t: &Json) -> Result<()> {
        self.url(t).map(|_| ())
    }
    fn push(&self, t: &Json, p: &Push<'_>) -> Result<()> {
        let url = self.url(t)?;
        let body = json!({
            "sync": p.sync, "project": p.project, "environment": p.environment, "path": p.path, "digest": p.digest,
            "changed_keys": p.changed, "removed_keys": p.removed, "at": p.at,
        });
        self.0.post(&url, p, &body)
    }
}

#[cfg(test)]
mod search_sink {
    use roll_secrets::Deliver as _;
    use serde_json::{Value as Json, json};
    use std::sync::{Arc, Mutex};

    /// An index of a roll search cluster gets each event as a document through its bulk route, its
    /// id the audit id (a retried batch writes the same ones); per-document errors fail the batch.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_search_sink_bulk_indexes_events_by_their_audit_id() {
        let seen: Arc<Mutex<Vec<(String, String, String)>>> = Arc::default();
        let refuse = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (s, r) = (seen.clone(), refuse.clone());
        let router = axum::Router::new().route(
            "/v1/search/clusters/{id}/indices/{index}/bulk",
            axum::routing::post(move |axum::extract::Path((id, index)): axum::extract::Path<(String, String)>, h: axum::http::HeaderMap, body: String| async move {
                s.lock().unwrap().push((format!("{id}/{index}"), h["content-type"].to_str().unwrap().to_string(), body));
                if r.load(std::sync::atomic::Ordering::SeqCst) {
                    return axum::Json(json!({ "errors": true, "items": [{ "index": { "error": { "reason": "mapper_parsing_exception" } } }] }));
                }
                axum::Json(json!({ "errors": false, "items": [] }))
            }),
        );
        let api = super::super::Api::default();
        api.set(router);
        let d = Arc::new(super::AuditDeliver::new(false, api));
        let body = json!({ "sink": "snk_1", "project": "prj_a", "events": [{ "id": 7, "at": 1, "action": "secrets.write" }, { "id": 8, "at": 2, "action": "secrets.export" }] });
        let send = |d: Arc<super::AuditDeliver>, body: Json| tokio::task::spawn_blocking(move || d.post("search:cl_1/roll-audit", "snk_1", &roll_secrets::Value::new("whsec_x"), &body));
        send(d.clone(), body.clone()).await.unwrap().unwrap();
        let (target, ct, ndjson) = seen.lock().unwrap()[0].clone();
        let lines: Vec<Json> = ndjson.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!((target.as_str(), ct.as_str(), lines.len()), ("cl_1/roll-audit", "application/x-ndjson", 4));
        assert_eq!((lines[0]["index"]["_id"].as_str(), lines[1]["action"].as_str(), lines[3]["project"].as_str()), (Some("7"), Some("secrets.write"), Some("prj_a")));
        refuse.store(true, std::sync::atomic::Ordering::SeqCst);
        let err = send(d, body).await.unwrap().unwrap_err();
        assert!(err.to_string().contains("mapper_parsing_exception"), "{err}");
    }
}

#[cfg(test)]
mod tests {
    use roll_secrets::Deliver as _;
    use serde_json::{Value as Json, json};
    use std::sync::{Arc, Mutex};

    /// A SIEM sink gets the batch as that SIEM takes it, with its token in its own header (and no
    /// roll signature): Splunk's events one per line, Datadog's logs as an array.
    #[tokio::test(flavor = "multi_thread")]
    async fn siem_sinks_get_their_own_format_and_header() {
        type Seen = Arc<Mutex<Vec<(String, Option<String>, Option<String>, String)>>>;
        let seen: Seen = Arc::default();
        let s = seen.clone();
        let app = axum::Router::new().fallback(move |h: axum::http::HeaderMap, body: String| {
            let s = s.clone();
            async move {
                let get = |k: &str| h.get(k).map(|v| v.to_str().unwrap().to_string());
                s.lock().unwrap().push((get("authorization").or(get("dd-api-key")).unwrap_or_default(), get("x-roll-signature-256"), get("x-roll-sink"), body));
                "ok"
            }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/ingest", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let d = Arc::new(super::AuditDeliver::new(true, super::super::Api::default()));
        let body = json!({ "sink": "snk_1", "project": "prj_a", "events": [{ "id": 1, "at": 1_700_000_000_000i64, "action": "secrets.write", "summary": "set A" }, { "id": 2, "at": 1_700_000_001_000i64, "action": "secrets.export", "summary": "read" }] });
        for (format, token) in [("splunk", "hec-1"), ("datadog", "dd-key")] {
            let (d, url, body) = (d.clone(), url.clone(), body.clone());
            tokio::task::spawn_blocking(move || d.post_format(&url, "snk_1", &roll_secrets::Value::new("whsec_x"), format, Some(&roll_secrets::Value::new(token)), &body)).await.unwrap().unwrap();
        }
        let seen = seen.lock().unwrap().clone();
        let (auth, signature, sink, splunk) = &seen[0];
        assert_eq!((auth.as_str(), signature, sink.as_deref()), ("Splunk hec-1", &None, Some("snk_1")));
        let events: Vec<Json> = splunk.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!((events.len(), events[0]["time"].as_f64(), events[0]["sourcetype"].as_str(), events[1]["event"]["project"].as_str()), (2, Some(1_700_000_000.0), Some("roll:audit"), Some("prj_a")));
        let (key, _, _, datadog) = &seen[1];
        let logs: Json = serde_json::from_str(datadog).unwrap();
        assert_eq!((key.as_str(), logs[0]["message"].as_str(), logs[1]["ddtags"].as_str()), ("dd-key", Some("set A"), Some("project:prj_a,action:secrets.export")));
    }
    /// A vendor's or a validity check's request (`request`) never follows a redirect: the 3xx
    /// comes back, and the credential goes nowhere else.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_redirect_is_answered_never_followed() {
        let followed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let f = followed.clone();
        let app = axum::Router::new()
            .route("/user", axum::routing::get(|| async { (axum::http::StatusCode::FOUND, [("location", "/elsewhere")], "") }))
            .route("/elsewhere", axum::routing::get(move || async move { f.store(true, std::sync::atomic::Ordering::SeqCst); "got it" }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/user", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let d = super::AuditDeliver::new(true, super::super::Api::default());
        let token = roll_secrets::Value::new("Bearer not-a-real-token");
        let (status, _) = tokio::task::spawn_blocking(move || d.request("GET", &url, &[("authorization", &token)], None, 1024)).await.unwrap().unwrap();
        assert_eq!(status, 302);
        assert!(!followed.load(std::sync::atomic::Ordering::SeqCst), "the redirect was followed");
    }
}

/// A cluster's own CA (`request_trusting`).
#[cfg(test)]
mod cluster_ca_tests {
    use super::*;
    use roll_secrets::Deliver;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::rustls;

    /// A CA, and a TLS server on localhost with a certificate it signed that answers `{}`.
    async fn tls_server() -> (String, u16) {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = rcgen::CertifiedIssuer::self_signed(ca_params, ca_key).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["localhost".to_string()]).unwrap().signed_by(&key, &ca).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()))
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    // A client that doesn't trust the certificate ends the handshake: nothing to answer.
                    let Ok(mut tls) = acceptor.accept(tcp).await else { return };
                    let mut buf = [0u8; 4096];
                    let _ = tls.read(&mut buf).await;
                    let _ = tls.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}").await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        (ca.pem(), port)
    }

    /// A Kubernetes cluster's own CA (roll secrets' `kubernetes` links) is trusted for that
    /// cluster's calls, and only for them: neither another CA nor the system roots take it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_clusters_own_ca_is_trusted_for_its_calls_only() {
        let (ca, port) = tls_server().await;
        let (other, _) = tls_server().await;
        // Private addresses allowed: the server is on localhost.
        let d = AuditDeliver::new(true, Api::default());
        let url = format!("https://localhost:{port}/api");
        let (own, with_other, with_roots, again, clients) = tokio::task::spawn_blocking(move || {
            let call = |ca: Option<&str>| d.request_trusting(ca, "GET", &url, &[], None, 1024).map(|(s, b)| (s, b.to_vec()));
            (call(Some(&ca)), call(Some(&other)), call(None), call(Some(&ca)), d.2.len())
        })
        .await
        .unwrap();
        assert_eq!(own.unwrap(), (200, b"{}".to_vec()));
        assert!(with_other.is_err(), "another CA");
        assert!(with_roots.is_err(), "the system roots");
        // Its client is kept for the next call (one per CA), and still trusts only its own.
        assert_eq!((again.unwrap(), clients), ((200, b"{}".to_vec()), 2));
    }
}

#[cfg(test)]
mod github_org {
    use super::*;
    use roll_secrets::syncs::Owned;
    use axum::extract::{Path, State};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;

    /// Every request GitHub got: method, path and JSON body.
    type Seen = Arc<Mutex<Vec<(String, String, Json)>>>;

    /// GitHub as an organization's App installation sees it: a token for the installation, the
    /// organization's secrets key, its repositories `web` (id 1) and `api` (id 2), an org secret
    /// `NPM_TOKEN` an org owner made (no other exists before roll writes it), and every request
    /// kept.
    async fn github() -> (String, Seen) {
        async fn any(State(seen): State<Seen>, method: Method, uri: axum::http::Uri, body: axum::body::Bytes) -> (axum::http::StatusCode, axum::Json<Json>) {
            use base64::Engine as _;
            let path = uri.path().to_string();
            seen.lock().unwrap().push((method.to_string(), path.clone(), serde_json::from_slice(&body).unwrap_or(Json::Null)));
            let ok = axum::http::StatusCode::OK;
            match path.as_str() {
                p if p.ends_with("/access_tokens") => (axum::http::StatusCode::CREATED, axum::Json(json!({ "token": "ghs_fake", "expires_at": "2030-01-01T00:00:00Z" }))),
                p if p.ends_with("/public-key") => (ok, axum::Json(json!({ "key_id": "fake-key-1", "key": base64::engine::general_purpose::STANDARD.encode([9u8; 32]) }))),
                "/repos/acme/web" => (ok, axum::Json(json!({ "id": 1, "name": "web", "full_name": "acme/web" }))),
                "/repos/acme/api" => (ok, axum::Json(json!({ "id": 2, "name": "api", "full_name": "acme/api" }))),
                "/orgs/acme/actions/secrets/NPM_TOKEN" if method == Method::GET => (ok, axum::Json(json!({ "name": "NPM_TOKEN", "visibility": "all" }))),
                _ if method == Method::GET => (axum::http::StatusCode::NOT_FOUND, axum::Json(json!({ "message": "Not Found" }))),
                _ => (axum::http::StatusCode::NO_CONTENT, axum::Json(Json::Null)),
            }
        }
        let seen: Seen = Default::default();
        let app = axum::Router::new().fallback(any).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen)
    }

    /// An organization's secrets reach only the project's own repos: `all` and `private` are
    /// refused, a listed repo off the canvas is refused when the sync is made, and one that left it
    /// since is dropped from every secret's repositories at the next push, never pushed to. And a
    /// sync writes only secrets it made: an org owner's `NPM_TOKEN` is neither overwritten nor
    /// deleted, while the sync's own are updated and deleted.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_org_secret_reaches_only_the_projects_trusted_repos() {
        use rsa::pkcs1::EncodeRsaPrivateKey;
        let (base, seen) = github().await;
        // roll code's repos `team/web` and `team/api` are acme/web and acme/api, installation 7.
        let api = Api::default();
        api.set(axum::Router::new().route(
            "/v1/code/repos/{owner}/{name}",
            axum::routing::get(|Path((_, name)): Path<(String, String)>| async move { axum::Json(json!({ "github": { "owner": "acme", "repo": name, "installation_id": 7 } })) }),
        ));
        // A key made now: the repository holds none.
        let pem = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap().to_pkcs1_pem(rsa::pkcs1::LineEnding::LF).unwrap().to_string();
        let mut config = code_github::AppConfig::new(1, pem, "whsec_fake", "roll-fake");
        config.api_base = base;
        let sync = GitHubSync { api, github: GitHub::new(config).map_err(|e| e.to_string()) };
        let repo = |r: &str| ("repo".to_string(), r.to_string());
        let (both, web_only): (Resources, Resources) = (BTreeSet::from([repo("team/web"), repo("team/api")]), BTreeSet::from([repo("team/web")]));
        let target = json!({ "org": "acme", "repos": ["web", "api"] });
        tokio::task::spawn_blocking(move || {
            for wide in ["all", "private"] {
                let e = sync.check("prj_1", &both, &json!({ "org": "acme", "visibility": wide })).unwrap_err().to_string();
                assert!(e.contains("an org secret reaches only the project's own repos: list them in `repos`"), "{e}");
            }
            sync.check("prj_1", &both, &target).unwrap();
            assert!(sync.check("prj_1", &web_only, &target).unwrap_err().to_string().contains("api isn't the GitHub repo"));
            // `api` left the canvas since: the changed name and the unchanged one get `web` alone.
            let values = BTreeMap::from([("NEW".to_string(), Value::new("fake-new")), ("STAY".to_string(), Value::new("fake-stay"))]);
            // `STAY` the sync made at an earlier push.
            let owned = Owned::new(["STAY".to_string()]);
            let push = |values: &BTreeMap<String, Value>, changed: &[&str], removed: &[&str]| {
                let (changed, removed): (Vec<String>, Vec<String>) = (changed.iter().map(|n| n.to_string()).collect(), removed.iter().map(|n| n.to_string()).collect());
                let p = Push {
                    sync: "syn_1",
                    project: "prj_1",
                    resources: &web_only,
                    environment: "production",
                    path: "/",
                    digest: "d",
                    at: 0,
                    values,
                    changed: &changed,
                    removed: &removed,
                    secret: None,
                    credentials: &BTreeMap::new(),
                    aws: None,
                    cloud_token: None,
                    owned: &owned,
                    mark: "",
                };
                sync.push(&target, &p).unwrap();
            };
            push(&values, &["NEW"], &[]);
            // The list is the same at the next push: the unchanged secret's isn't set again.
            push(&values, &["NEW"], &[]);
            // A key named like the org owner's secret: refused, the sync's own updated and deleted.
            let values = BTreeMap::from([("NEW".to_string(), Value::new("fake-new-2")), ("NPM_TOKEN".to_string(), Value::new("fake-npm"))]);
            push(&values, &["NEW", "NPM_TOKEN"], &["STAY"]);
            assert!(!owned.owns("NPM_TOKEN"));
            push(&BTreeMap::new(), &[], &["NEW", "NPM_TOKEN"]);
        })
        .await
        .unwrap();
        let seen = seen.lock().unwrap().clone();
        let put = seen.iter().find(|s| s.0 == "PUT" && s.1 == "/orgs/acme/actions/secrets/NEW").unwrap();
        assert_eq!((&put.2["visibility"], &put.2["selected_repository_ids"]), (&json!("selected"), &json!([1])), "{put:?}");
        let stay: Vec<_> = seen.iter().filter(|s| s.1 == "/orgs/acme/actions/secrets/STAY/repositories").collect();
        assert_eq!((stay.len(), &stay[0].2["selected_repository_ids"]), (1, &json!([1])), "set once, when the list changed");
        assert!(!seen.iter().any(|s| s.1 == "/repos/acme/api"), "never looked up, never pushed to");
        let to = |method: &str, name: &str| seen.iter().filter(|s| s.0 == method && s.1 == format!("/orgs/acme/actions/secrets/{name}")).count();
        assert_eq!((to("PUT", "NEW"), to("DELETE", "NEW"), to("DELETE", "STAY")), (3, 1, 1), "the sync's own: made, updated, deleted");
        assert_eq!((to("GET", "NPM_TOKEN"), to("PUT", "NPM_TOKEN"), to("DELETE", "NPM_TOKEN")), (1, 0, 0), "the org owner's: never written or deleted");
    }
}

#[cfg(test)]
mod fake {
    /// `ROLL_SECRETS_SYNC_FAKE` takes a loopback URL with a port only: never another machine.
    #[test]
    fn a_sync_fake_off_this_machine_is_refused() {
        let refused = ["http://10.0.0.5:8080", "https://fake.example.com:443", "http://127.0.0.1", "ftp://127.0.0.1:21", "http://127.0.0.1:9/path", "http://169.254.169.254:80"];
        assert!(refused.iter().all(|v| super::fake_base(v).is_err()) && super::fake_base("http://localhost:5199").is_ok_and(|u| u.as_str() == "http://127.0.0.1:5199/"));
    }
}
