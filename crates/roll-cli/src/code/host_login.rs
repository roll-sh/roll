//! The user's own login to a git host other than GitHub, for `roll code`'s fallback while roll is
//! down ([`super::fallback`]): GitLab's from `GITLAB_TOKEN` or `glab`, Gitea's and Forgejo's
//! from `tea`, and git's credential helper for the host otherwise (what `git push` would use).
//! Nobody is asked for a token and none is stored: it's held in memory for one command, goes
//! only to the host it's for, and never to roll, a file or a log. The merge request is opened
//! with `code_forge`'s client for the host, as roll itself would.

use anyhow::{Context, bail};
use base64::Engine;
use code_forge::{HostKind, Login, NewChange, RepoPath, Secret};
use std::process::Stdio;

/// What the host takes as HTTP Basic, for git and (through `Login`) its API.
pub(super) struct HostLogin {
    kind: HostKind,
    username: String,
    password: String,
}

impl std::fmt::Debug for HostLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostLogin").field("kind", &self.kind).field("username", &self.username).finish_non_exhaustive()
    }
}

/// Where a login is for: scheme, host and port, as the credential tools key them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Origin {
    https: bool,
    host: String,
    port: u16,
}

impl Origin {
    /// An `https://` URL's origin, or plain HTTP on a loopback address (tests, a local host): a
    /// login never goes anywhere else.
    fn of(url: &str) -> anyhow::Result<Origin> {
        let u = url::Url::parse(url).with_context(|| format!("{url} isn't a URL"))?;
        let host = u.host_str().filter(|h| !h.is_empty()).with_context(|| format!("{url} has no host"))?.to_ascii_lowercase();
        let loopback = match u.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            None => false,
        };
        match u.scheme() {
            "https" => {}
            "http" if loopback => {}
            _ => bail!("{url} isn't an https:// address, so no login of this machine's goes there"),
        }
        Ok(Origin { https: u.scheme() == "https", port: u.port_or_known_default().unwrap_or(443), host })
    }

    /// `host` or `host:port`, as git's credential protocol names a host.
    fn authority(&self) -> String {
        if self.port == if self.https { 443 } else { 80 } { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }
}

/// The user's login for the host at `base_url`, whose repository git reaches at `clone_url`.
/// Both must be the same https origin (scheme, host and port); each source of a login is asked
/// for that origin only, and its answer used only when it's for that origin.
pub(super) async fn find(kind: HostKind, base_url: &str, clone_url: &str) -> anyhow::Result<HostLogin> {
    let origin = Origin::of(base_url)?;
    if Origin::of(clone_url)? != origin {
        bail!("the repository's git URL isn't on {}, so this machine's login for it can't go there", origin.authority());
    }
    let found = match kind {
        HostKind::GitLab => gitlab_token(&origin).await.map(|t| ("oauth2".to_string(), t)),
        HostKind::Gitea => tea_token(&origin).map(|t| ("roll".to_string(), t)),
        _ => None,
    };
    let (username, password) = match found {
        Some(f) => f,
        None => credential_fill(&origin).await.with_context(|| {
            let tools = match kind {
                HostKind::GitLab => "set GITLAB_TOKEN (with GITLAB_HOST), run `glab auth login`, or ",
                HostKind::Gitea => "run `tea login add`, or ",
                _ => "",
            };
            format!("no {} login for {} on this machine: {tools}store one in git's credential helper (a `git push` there would ask for one)", kind.display(), origin.authority())
        })?,
    };
    Ok(HostLogin { kind, username, password })
}

/// `GITLAB_TOKEN` is for one host, as `glab` reads it: `GITLAB_HOST` (a host or a URL), else
/// gitlab.com. `None` for any other origin.
fn env_token_for(origin: &Origin, token: Option<&str>, env_host: Option<&str>) -> Option<String> {
    let token = token.map(str::trim).filter(|t| !t.is_empty())?;
    let named = match env_host.map(str::trim).filter(|h| !h.is_empty()) {
        Some(h) if h.contains("://") => Origin::of(h).ok()?,
        Some(h) => Origin::of(&format!("https://{h}")).ok()?,
        None => Origin { https: true, host: "gitlab.com".into(), port: 443 },
    };
    (named == *origin).then(|| token.to_string())
}

/// `GITLAB_TOKEN` when it's for this origin, else `glab config get token --host <host>`.
async fn gitlab_token(origin: &Origin) -> Option<String> {
    if let Some(t) = env_token_for(origin, std::env::var("GITLAB_TOKEN").ok().as_deref(), std::env::var("GITLAB_HOST").ok().as_deref()) {
        return Some(t);
    }
    let host = origin.authority();
    tokio::task::spawn_blocking(move || {
        let out = std::process::Command::new("glab").args(["config", "get", "token", "--host", &host]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        let t = String::from_utf8(out.stdout).ok()?;
        (out.status.success() && !t.trim().is_empty()).then(|| t.trim().to_string())
    })
    .await
    .ok()
    .flatten()
}

/// `tea`'s login whose URL is this origin, from its config (`~/.config/tea/config.yml`).
fn tea_token(origin: &Origin) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Config {
        #[serde(default)]
        logins: Vec<TeaLogin>,
    }
    #[derive(serde::Deserialize)]
    struct TeaLogin {
        #[serde(default)]
        url: String,
        #[serde(default)]
        token: String,
    }
    let file = crate::sys::config_base().ok()?.join("tea").join("config.yml");
    let meta = std::fs::metadata(&file).ok()?;
    // A config is a few lines; never read something else that size.
    if meta.len() > 1 << 20 {
        return None;
    }
    let config: Config = serde_yaml_ng::from_slice(&std::fs::read(&file).ok()?).ok()?;
    config.logins.into_iter().find(|l| Origin::of(&l.url).ok().as_ref() == Some(origin) && !l.token.trim().is_empty()).map(|l| l.token.trim().to_string())
}

/// git's credential helper for the origin, as `git push` there would ask it (never prompting).
/// Its answer counts only when it's for the origin asked about: `git credential fill` echoes the
/// protocol and host it answered for.
async fn credential_fill(origin: &Origin) -> anyhow::Result<(String, String)> {
    let (protocol, host) = (if origin.https { "https" } else { "http" }, origin.authority());
    tokio::task::spawn_blocking(move || {
        let mut child = std::process::Command::new("git")
            .args(["credential", "fill"])
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("running git")?;
        use std::io::Write as _;
        child.stdin.take().context("git's stdin")?.write_all(format!("protocol={protocol}\nhost={host}\n\n").as_bytes())?;
        let out = child.wait_with_output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).map(str::to_string);
        if field("protocol").is_some_and(|p| p != protocol) || field("host").is_some_and(|h| !h.eq_ignore_ascii_case(&host)) {
            bail!("git's credential helper answered for another host than {host}");
        }
        match (field("username"), field("password")) {
            (u, Some(p)) if out.status.success() && !p.is_empty() => Ok((u.unwrap_or_default(), p)),
            _ => bail!("git's credential helper has nothing for {host}"),
        }
    })
    .await?
}

impl HostLogin {
    /// Environment that makes one git process authenticate with this login (a header, never in
    /// its arguments, a remote URL or a file) and run no hooks or prompts.
    pub(super) fn git_env(&self) -> Vec<(&'static str, String)> {
        let user = if self.username.is_empty() { "roll" } else { self.username.as_str() };
        let basic = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{}", self.password));
        vec![
            ("GIT_TERMINAL_PROMPT", "0".into()),
            ("GIT_CONFIG_COUNT", "3".into()),
            ("GIT_CONFIG_KEY_0", "http.extraHeader".into()),
            ("GIT_CONFIG_VALUE_0", format!("Authorization: Basic {basic}")),
            ("GIT_CONFIG_KEY_1", "core.hooksPath".into()),
            ("GIT_CONFIG_VALUE_1", "/dev/null".into()),
            // The header never follows a redirect to another host.
            ("GIT_CONFIG_KEY_2", "http.followRedirects".into()),
            ("GIT_CONFIG_VALUE_2", "false".into()),
        ]
    }

    /// The same login as the host's API takes it.
    fn forge_login(&self, path: &str) -> Login {
        let token = Secret::new(self.password.clone());
        let user = self.username.as_str();
        match self.kind {
            // A personal access token or an OAuth token: GitLab takes either as a Bearer.
            HostKind::GitLab => Login { scheme: Some("oauth".into()), token, ..Default::default() },
            HostKind::Bitbucket => {
                let workspace = path.split('/').next().map(str::to_string);
                match user {
                    "x-token-auth" => Login { scheme: Some("access".into()), token, workspace, ..Default::default() },
                    u if u.contains('@') => Login { scheme: Some("api".into()), username: Some(u.to_string()), token, workspace },
                    _ => Login { scheme: Some("api".into()), token, workspace, ..Default::default() },
                }
            }
            // A project's or a repository's token signs git in as `x-token-auth`; a person's as them.
            HostKind::BitbucketDc => Login { username: Some(user.to_string()).filter(|u| !u.is_empty() && u != "x-token-auth"), token, ..Default::default() },
            // Git Credential Manager keeps a Microsoft Entra token (a JWT) for Azure DevOps.
            HostKind::Azure if self.password.starts_with("eyJ") => Login { scheme: Some("entra".into()), token, ..Default::default() },
            _ => Login { token, ..Default::default() },
        }
    }
}

/// Open a merge request on the host from `head`, a branch already pushed there: its number and
/// web URL. The host's client follows no redirects.
pub(super) async fn open(login: &HostLogin, base_url: &str, path: &str, head: &str, base: &str, title: &str, body: &str) -> anyhow::Result<(u64, String)> {
    let http = reqwest::Client::builder().user_agent("roll").timeout(std::time::Duration::from_secs(30)).redirect(reqwest::redirect::Policy::none()).build()?;
    let forge = code_forge::connect(login.kind, http, base_url, Some(login.forge_login(path)))?;
    // roll's own words (the fallback's note), through the same body every host's comment takes.
    let new = NewChange { title: title.into(), body: code_forge::body::Body::new().roll(body), head: head.into(), base: base.into(), draft: false };
    let made = forge.open_change(&RepoPath(path.to_string()), &new).await.with_context(|| format!("opening the merge request on {}", login.kind.display()))?;
    Ok((made.number, made.url.unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `GITLAB_TOKEN` goes only to the host `glab` would send it to, and nothing goes anywhere but
    /// an https:// origin (plain HTTP only on loopback).
    #[test]
    fn a_login_goes_only_to_its_own_https_host() {
        let gl = Origin::of("https://gitlab.com").unwrap();
        let other = Origin::of("https://gitlab.evil.example").unwrap();
        assert_eq!(env_token_for(&gl, Some("glpat-1"), None).as_deref(), Some("glpat-1"));
        assert_eq!(env_token_for(&other, Some("glpat-1"), None), None, "a repo's description chose this host");
        assert_eq!(env_token_for(&other, Some("glpat-1"), Some("gitlab.evil.example")).as_deref(), Some("glpat-1"));
        let port = Origin::of("https://gitlab.example:8443").unwrap();
        assert_eq!(env_token_for(&port, Some("glpat-1"), Some("https://gitlab.example")), None, "another port is another origin");
        assert!(Origin::of("http://git.example.com/a.git").is_err());
        assert!(Origin::of("ssh://git.example.com/a.git").is_err());
        assert!(Origin::of("http://127.0.0.1:9/a.git").is_ok());
        assert_eq!(port.authority(), "gitlab.example:8443");
    }
}
