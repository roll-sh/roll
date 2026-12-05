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

/// The host part of a URL.
fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase))
}

/// The user's login for the host at `base_url`, whose repository git reaches at `clone_url`
/// (which must be on the same host: the login goes nowhere else).
pub(super) async fn find(kind: HostKind, base_url: &str, clone_url: &str) -> anyhow::Result<HostLogin> {
    let host = host_of(base_url).with_context(|| format!("{} has no host", base_url))?;
    if host_of(clone_url).as_deref() != Some(host.as_str()) {
        bail!("the repository's git URL isn't on {host}, so this machine's login for {host} can't go there");
    }
    let found = match kind {
        HostKind::GitLab => gitlab_token(&host).await.map(|t| ("oauth2".to_string(), t)),
        HostKind::Gitea => tea_token(&host).map(|t| ("roll".to_string(), t)),
        _ => None,
    };
    let (username, password) = match found {
        Some(f) => f,
        None => credential_fill(&host).await.with_context(|| {
            let tools = match kind {
                HostKind::GitLab => "set GITLAB_TOKEN, run `glab auth login`, or ",
                HostKind::Gitea => "run `tea login add`, or ",
                _ => "",
            };
            format!("no {} login for {host} on this machine: {tools}store one in git's credential helper (a `git push` there would ask for one)", kind.display())
        })?,
    };
    Ok(HostLogin { kind, username, password })
}

/// `GITLAB_TOKEN` (glab's own variable), else `glab config get token --host <host>`.
async fn gitlab_token(host: &str) -> Option<String> {
    if let Ok(t) = std::env::var("GITLAB_TOKEN")
        && !t.trim().is_empty()
    {
        return Some(t.trim().to_string());
    }
    let host = host.to_string();
    tokio::task::spawn_blocking(move || {
        let out = std::process::Command::new("glab").args(["config", "get", "token", "--host", &host]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        let t = String::from_utf8(out.stdout).ok()?;
        (out.status.success() && !t.trim().is_empty()).then(|| t.trim().to_string())
    })
    .await
    .ok()
    .flatten()
}

/// `tea`'s login for `host` from its config (`~/.config/tea/config.yml`).
fn tea_token(host: &str) -> Option<String> {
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
    config.logins.into_iter().find(|l| host_of(&l.url).as_deref() == Some(host) && !l.token.trim().is_empty()).map(|l| l.token.trim().to_string())
}

/// git's credential helper for `https://<host>`, as `git push` would ask it (never prompting).
async fn credential_fill(host: &str) -> anyhow::Result<(String, String)> {
    let host = host.to_string();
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
        child.stdin.take().context("git's stdin")?.write_all(format!("protocol=https\nhost={host}\n\n").as_bytes())?;
        let out = child.wait_with_output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).map(str::to_string);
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
            ("GIT_CONFIG_COUNT", "2".into()),
            ("GIT_CONFIG_KEY_0", "http.extraHeader".into()),
            ("GIT_CONFIG_VALUE_0", format!("Authorization: Basic {basic}")),
            ("GIT_CONFIG_KEY_1", "core.hooksPath".into()),
            ("GIT_CONFIG_VALUE_1", "/dev/null".into()),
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
    let new = NewChange { title: title.into(), body: body.into(), head: head.into(), base: base.into(), draft: false };
    let made = forge.open_change(&RepoPath(path.to_string()), &new).await.with_context(|| format!("opening the merge request on {}", login.kind.display()))?;
    Ok((made.number, made.url.unwrap_or_default()))
}
