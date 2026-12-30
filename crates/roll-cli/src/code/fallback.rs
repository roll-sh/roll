//! When roll can't be reached, work on a connected repo isn't lost (docs/code/architecture.md,
//! "When roll is down"): `roll land -R` and `roll change create` push their files to a new
//! branch on the repo's host and open a pull request (merge request) there, with the user's own
//! credentials on this machine: for GitHub `agent_host::github` (`GH_TOKEN`/`GITHUB_TOKEN`,
//! `gh auth token`, or git's credential helper), for GitLab, Bitbucket, Gitea and Azure DevOps
//! [`super::host_login`] (`glab`'s or `tea`'s token, or git's credential helper). The credentials
//! go to the host only: never to roll, never to disk, never to a log. What was meant (land it, or
//! just open the change) is recorded in `<config>/roll/code/queued.json`; the next `roll code`
//! command or source-control verb that reaches roll finds the merge request's change (roll ingests it by webhook or
//! reconcile) and replays it: a land goes through roll's rules (on a queue repo, the merge
//! queue). The default branch stays roll's: nothing is ever pushed to it from here.
//!
//! Which repos are connected is remembered from roll's answers (`repos.json`): a repo this
//! machine hasn't seen, a native one, or one on a plain git remote (no merge requests) has no
//! fallback.

use super::{Client, Spec, enc};
use anyhow::{Context, bail};
use base64::Engine;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[cfg(unix)]
use agent_host::github;

/// agent-host (and its GitHub client) builds on Linux and macOS only: on Windows the fallback
/// says so where it would open the pull request.
#[cfg(not(unix))]
mod github {
    #[allow(dead_code)]
    pub struct PullRequest<'a> {
        pub web_url: &'a str,
        pub owner: &'a str,
        pub repo: &'a str,
        pub head: &'a str,
        pub base: &'a str,
        pub title: &'a str,
        pub body: &'a str,
    }

    pub fn host(web_url: &str) -> String {
        web_url.to_string()
    }

    pub async fn token(_: &str) -> anyhow::Result<String> {
        anyhow::bail!("queuing work on GitHub while roll is down runs on Linux and macOS (or WSL), not on Windows yet: try again once roll is back")
    }

    pub fn git_env(_: &str) -> Vec<(&'static str, String)> {
        vec![]
    }

    pub async fn open_pull_request(_: &str, _: &PullRequest<'_>) -> anyhow::Result<(u64, String)> {
        token("").await.map(|_| (0, String::new()))
    }
}

/// roll answered nothing useful within the retry budget (connection refused, 502/503/504).
#[derive(Debug)]
pub(super) struct Unreachable {
    pub api: String,
    pub why: String,
    /// Something took the request before that, and may have carried it out.
    pub taken: bool,
}

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "can't reach {} ({}; is rolld running?)", self.api, self.why)
    }
}

impl std::error::Error for Unreachable {}

pub(super) fn unreachable(e: &anyhow::Error) -> Option<&Unreachable> {
    e.downcast_ref::<Unreachable>()
}

/// A connected repo's host side, as roll last described it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Linked {
    /// `github`, or the host's kind (`gitlab`, `bitbucket`, `bitbucket-dc`, `gitea`, `azure`).
    #[serde(default = "github_kind")]
    kind: String,
    /// GitHub's owner and repository; empty for other hosts (their `path`).
    owner: String,
    repo: String,
    /// The repository's web page: `https://github.com/owner/repo`.
    url: String,
    default_branch: String,
    /// Other hosts: the host's address, the repository's path there, and where git reaches it.
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    clone_url: String,
}

fn github_kind() -> String {
    "github".into()
}

impl Linked {
    fn github(&self) -> bool {
        self.kind == "github"
    }

    /// The host's name for people: `GitHub`, `GitLab`, …
    fn host(&self) -> &'static str {
        code_forge::HostKind::parse(&self.kind).map_or("the host", |k| k.display())
    }

    /// What the host calls one: GitLab's are merge requests.
    fn noun(&self) -> &'static str {
        if self.kind == "gitlab" { "merge request" } else { "pull request" }
    }

    /// The repository as the host names it.
    fn name(&self) -> String {
        if self.github() { format!("{}/{}", self.owner, self.repo) } else { self.path.clone() }
    }
}

/// What a fallback queued on a host, to replay through roll.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Intent {
    pub id: String,
    pub api: String,
    /// roll's `owner/repo`.
    pub repo: String,
    /// The repository as its host names it (`owner/repo`, GitLab's `group/project`, …).
    pub github: String,
    /// The host, when it isn't GitHub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub branch: String,
    pub pr: u64,
    pub url: String,
    /// Land it once it's a change (`roll land -R`); otherwise opening the change was all.
    pub land: bool,
    pub title: String,
    pub created_at: i64,
}

fn dir() -> anyhow::Result<PathBuf> {
    if let Some(p) = std::env::var_os("ROLL_CODE_STATE_DIR").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    Ok(crate::sys::config_base()?.join("roll").join("code"))
}

fn read<T: for<'de> Deserialize<'de> + Default>(name: &str) -> T {
    dir().ok().and_then(|d| std::fs::read(d.join(name)).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write<T: Serialize>(name: &str, v: &T) -> anyhow::Result<()> {
    let d = dir()?;
    std::fs::create_dir_all(&d).with_context(|| format!("creating {}", d.display()))?;
    let tmp = d.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(&tmp, d.join(name))?;
    Ok(())
}

fn key(api: &str, repo: &str) -> String {
    format!("{api} {repo}")
}

/// Remember whether a repo (roll's JSON for it) is connected to a host with merge requests.
pub(super) fn remember(api: &str, v: &Value) {
    let Some(full) = v["full_name"].as_str() else { return };
    let mut repos: BTreeMap<String, Option<Linked>> = read("repos.json");
    let (g, rm) = (&v["github"], &v["remote"]);
    let s = |v: &Value| v.as_str().unwrap_or_default().trim_end_matches('/').to_string();
    let default_branch = v["default_branch"].as_str().unwrap_or("main").to_string();
    let linked = if g["connected"] != false && g["owner"].is_string() {
        Some(Linked {
            kind: github_kind(),
            owner: s(&g["owner"]),
            repo: s(&g["repo"]),
            url: s(&g["url"]),
            default_branch,
            base_url: String::new(),
            path: String::new(),
            clone_url: String::new(),
        })
    } else if rm["connected"] != false && rm["kind"].as_str().is_some_and(|k| !matches!(k, "github" | "git")) {
        Some(Linked {
            kind: s(&rm["kind"]),
            owner: String::new(),
            repo: String::new(),
            url: s(&rm["web_url"]),
            default_branch,
            base_url: s(&rm["base_url"]),
            path: s(&rm["path"]),
            clone_url: rm["clone_url"].as_str().unwrap_or_default().to_string(),
        })
    } else {
        None
    };
    let k = key(api, full);
    if repos.get(&k) != Some(&linked) {
        repos.insert(k, linked);
        let _ = write("repos.json", &repos);
    }
}

/// Learn a repo's link once (after a publish that reached roll), so a later outage can fall back.
pub(super) async fn learn(c: &Client<'_>, spec: &Spec) {
    let repos: BTreeMap<String, Option<Linked>> = read("repos.json");
    if repos.contains_key(&key(&c.api.base, &spec.full())) {
        return;
    }
    if let Ok((status, v)) = c.send_once(Method::GET, &spec.path(), None).await
        && status.is_success()
    {
        remember(&c.api.base, &v);
    }
}

/// roll is unreachable: queue `body` (an edit: `{message, author?, files}`) on the repo's host as a
/// pull request (merge request), or explain why there's no fallback.
pub(super) async fn queue(c: &Client<'_>, json_out: bool, spec: &Spec, land: bool, title: &str, body: &Map<String, Value>, down: &Unreachable) -> anyhow::Result<()> {
    let repos: BTreeMap<String, Option<Linked>> = read("repos.json");
    let linked = match repos.get(&key(&c.api.base, &spec.full())) {
        Some(Some(l)) => l.clone(),
        Some(None) => bail!("{down}. {} is a native roll repo, so there's nothing to fall back to: try again once roll is back", spec.full()),
        None => bail!("{down}. This machine hasn't seen {} reach roll yet, so it doesn't know where else it's kept: try again once roll is back", spec.full()),
    };
    let mut b = [0u8; 4];
    roll_crypto::random(&mut b);
    let id = hex_id(b);
    let branch = format!("roll/queued-{id}");
    let message = body.get("message").and_then(Value::as_str).unwrap_or(title).to_string();
    let pr_body = |commit: &str| {
        format!(
            "roll ({}) was unreachable, so the roll CLI queued this here. It lands through roll once roll is back{}.\n\nCommit {commit}.",
            c.api.base,
            if land { "" } else { " and someone lands it" }
        )
    };
    // The user's login for the host, git's environment for it, then the branch and the pull
    // request; only the last step is the host's own.
    let (pr, url) = if linked.github() {
        let token = github::token(&github::host(&linked.url)).await?;
        let commit = push_branch(format!("{}.git", linked.url), github::git_env(&token), &linked.default_branch, &branch, &message, body).await?;
        let text = pr_body(&commit);
        let pr = github::PullRequest { web_url: &linked.url, owner: &linked.owner, repo: &linked.repo, head: &branch, base: &linked.default_branch, title, body: &text };
        github::open_pull_request(&token, &pr).await?
    } else {
        let kind = code_forge::HostKind::parse(&linked.kind).with_context(|| format!("{} is on a host this roll doesn't know ({})", spec.full(), linked.kind))?;
        let login = super::host_login::find(kind, &linked.base_url, &linked.clone_url).await?;
        let commit = push_branch(linked.clone_url.clone(), login.git_env(), &linked.default_branch, &branch, &message, body).await?;
        super::host_login::open(&login, &linked.base_url, &linked.path, &branch, &linked.default_branch, title, &pr_body(&commit)).await?
    };
    let intent = Intent {
        id,
        api: c.api.base.clone(),
        repo: spec.full(),
        github: linked.name(),
        host: (!linked.github()).then(|| linked.kind.clone()),
        branch: branch.clone(),
        pr,
        url: url.clone(),
        land,
        title: title.to_string(),
        created_at: super::now(),
    };
    let mut queued: Vec<Intent> = read("queued.json");
    queued.push(intent.clone());
    write("queued.json", &queued)?;
    if json_out {
        let status = if linked.github() { "queued_on_github" } else { "queued_on_host" };
        println!("{}", serde_json::to_string_pretty(&json!({ "status": status, "intent": intent }))?);
    } else {
        println!("⧗ {down}");
        println!("  queued on {} as {} #{pr} ({url}), branch {branch}", linked.host(), linked.noun());
        println!("  it {} through roll once roll is back · roll code queued", if land { "lands" } else { "becomes a change" });
    }
    Ok(())
}

/// Git, authenticated to the host by a header in its environment (`auth`: never its arguments or
/// a file), with no hooks and no prompts.
fn git(dir: &Path, auth: &[(&'static str, String)], args: &[&str], stdin: Option<&[u8]>, env: &[(&str, &str)]) -> anyhow::Result<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(dir).args(args).envs(auth.iter().map(|(k, v)| (*k, v.as_str()))).env("GIT_CONFIG_NOSYSTEM", "1").stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().context("running git (the fallback while roll is down needs it)")?;
    if let Some(data) = stdin {
        use std::io::Write as _;
        child.stdin.take().context("git's stdin")?.write_all(data)?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        // git's own message, which never contains the header.
        bail!("git {}: {}", args.first().copied().unwrap_or(""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Commit `body`'s files on the host's default branch and push it as `branch`, to `remote` with
/// git's environment `auth`. Built with git's plumbing in a scratch repository (no checkout,
/// blobs fetched lazily), so nothing is written to the user's working tree. Returns the commit.
async fn push_branch(remote: String, auth: Vec<(&'static str, String)>, default_branch: &str, branch: &str, message: &str, body: &Map<String, Value>) -> anyhow::Result<String> {
    let (default_branch, branch, message, body) = (default_branch.to_string(), branch.to_string(), message.to_string(), body.clone());
    tokio::task::spawn_blocking(move || {
        let scratch = dir()?.join("tmp");
        std::fs::create_dir_all(&scratch)?;
        let tmp = tempfile::tempdir_in(&scratch)?;
        let d = tmp.path();
        let auth = auth.as_slice();
        git(d, auth, &["init", "-q"], None, &[])?;
        git(d, auth, &["fetch", "-q", "--no-tags", "--filter=blob:none", &remote, &format!("refs/heads/{default_branch}")], None, &[])?;
        let base = git(d, auth, &["rev-parse", "FETCH_HEAD"], None, &[])?;
        git(d, auth, &["read-tree", &base], None, &[])?;
        let files = body.get("files").and_then(Value::as_object).context("files")?;
        for (path, f) in files {
            if f.is_null() || f["delete"] == true {
                git(d, auth, &["update-index", "--force-remove", "--", path], None, &[])?;
                continue;
            }
            let data = match (f["content"].as_str(), f["content_b64"].as_str()) {
                (Some(t), _) => t.as_bytes().to_vec(),
                (None, Some(b)) => base64::engine::general_purpose::STANDARD.decode(b).context("content_b64")?,
                _ => bail!("{path}: no content"),
            };
            let blob = git(d, auth, &["hash-object", "-w", "--stdin"], Some(&data), &[])?;
            let mode = f["mode"].as_str().unwrap_or("100644");
            git(d, auth, &["update-index", "--add", "--cacheinfo", &format!("{mode},{blob},{path}")], None, &[])?;
        }
        let tree = git(d, auth, &["write-tree"], None, &[])?;
        let author = body.get("author").cloned().unwrap_or_default();
        let (name, email) = match (author["name"].as_str(), author["email"].as_str()) {
            (Some(n), Some(e)) => (n.to_string(), e.to_string()),
            _ => {
                let cfg = |k: &str| std::process::Command::new("git").args(["config", "--global", k]).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty());
                (cfg("user.name").unwrap_or_else(|| "roll".into()), cfg("user.email").unwrap_or_else(|| "code@roll.sh".into()))
            }
        };
        let ident = [("GIT_AUTHOR_NAME", name.as_str()), ("GIT_AUTHOR_EMAIL", email.as_str()), ("GIT_COMMITTER_NAME", name.as_str()), ("GIT_COMMITTER_EMAIL", email.as_str())];
        let commit = git(d, auth, &["commit-tree", &tree, "-p", &base, "-F", "-"], Some(message.as_bytes()), &ident)?;
        git(d, auth, &["push", "-q", &remote, &format!("{commit}:refs/heads/{branch}")], None, &[])?;
        Ok(commit)
    })
    .await?
}

/// Replay what was queued on a host while roll was down, for the roll at `c` (best effort: if
/// roll can't be reached it waits for the next command). A pull request roll hasn't ingested yet
/// stays queued.
pub(super) async fn replay(c: &Client<'_>) {
    let queued: Vec<Intent> = read("queued.json");
    if !queued.iter().any(|i| i.api == c.api.base) {
        return;
    }
    let mut kept = Vec::new();
    let mut changed = false;
    for i in queued {
        if i.api != c.api.base {
            kept.push(i);
            continue;
        }
        match replay_one(c, &i).await {
            Ok(Some(done)) => {
                eprintln!("✓ {done}");
                changed = true;
            }
            Ok(None) => kept.push(i),
            Err(e) => {
                if unreachable(&e).is_none() {
                    eprintln!("! replaying {} #{} of {}: {e:#}", i.noun(), i.pr, i.repo);
                }
                kept.push(i);
            }
        }
    }
    if changed {
        let _ = write("queued.json", &kept);
    }
}

/// `Some(what happened)` once the intent is done with; `None` while roll hasn't ingested the PR.
async fn replay_one(c: &Client<'_>, i: &Intent) -> anyhow::Result<Option<String>> {
    let spec = Spec::parse(&i.repo)?;
    let (status, v) = c.send_once(Method::GET, &format!("{}/changes", spec.path()), None).await?;
    if !status.is_success() {
        return Ok(None);
    }
    let Some(ch) = v.as_array().into_iter().flatten().find(|ch| ch["github_pr"].as_u64() == Some(i.pr)) else { return Ok(None) };
    let label = format!("{} #{} (queued while roll was down) is {} #{}", i.noun(), i.pr, i.repo, ch["number"]);
    if !i.land || ch["state"] == "landed" || ch["state"] == "queued" {
        return Ok(Some(format!("{label} ({})", ch["state"].as_str().unwrap_or("open"))));
    }
    let id = ch["id"].as_str().unwrap_or_default();
    let (status, v) = c.send_once(Method::POST, &format!("/v1/code/changes/{}/land", enc(id)), Some(json!({}))).await?;
    Ok(Some(match status.as_u16() {
        200 => format!("{label}: landed"),
        202 => format!("{label}: queued for landing at position {}", v["position"]),
        s if s >= 500 => return Ok(None),
        _ => format!("{label}: not landed ({})", v["error"].as_str().unwrap_or("refused")),
    }))
}

/// `roll code queued`: what's waiting on hosts for roll.
pub(super) fn list(api: &str, json_out: bool) -> anyhow::Result<()> {
    let queued: Vec<Intent> = read::<Vec<Intent>>("queued.json").into_iter().filter(|i| i.api == api).collect();
    if json_out {
        println!("{}", serde_json::to_string_pretty(&queued)?);
        return Ok(());
    }
    if queued.is_empty() {
        println!("nothing queued");
    }
    for i in &queued {
        let what = if i.land { "lands" } else { "opens a change" };
        let short = if i.noun() == "merge request" { "MR" } else { "PR" };
        println!("{}  {short} #{}  {}  {what} when roll is back · {}", i.repo, i.pr, i.url, crate::ago(i.created_at));
    }
    Ok(())
}

impl Intent {
    fn noun(&self) -> &'static str {
        if self.host.as_deref() == Some("gitlab") { "merge request" } else { "pull request" }
    }
}

fn hex_id(b: [u8; 4]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
