//! roll code from a checkout: `roll clone`, `status`, `commit`, `push`, `pull`, `land`, `log`,
//! `show`, `diff` and `roll change`, at the top level of `roll` (docs/code/README.md).
//!
//! A checkout is an ordinary git checkout of a roll repo, and these ride git's own transport (a
//! huge change sends only its new objects). What they add is what git lacks: roll's login, a
//! commit in one call, landing from a stale base (`refs/land/<branch>`, rebased on the server),
//! and the change's state. roll's side of it is `code-control/src/git.rs`.
//!
//! - The credential reaches git as a header in the child's environment, for the repo's URL only
//!   ([`auth_env`]): never a command line, a file or the checkout's config.
//! - Nothing uncommitted is ever overwritten: after a landing the checkout moves with
//!   `git reset --keep`, which refuses instead, and then it's left where it is.
//! - The user's hooks and config are git's to run and read, as plain git would; no remote is added
//!   and nothing is written to `.git/config`.

use super::{Change, Client, EditArgs, Spec, checks_summary, color, edit, enc, fallback, land_report, land_result, paint, pretty, print_files, print_log_line, short, when};
use crate::{Api, s};
use anyhow::{Context, bail};
use base64::Engine as _;
use clap::{Args, Subcommand};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[derive(Subcommand)]
pub enum Verb {
    /// Clone the default branch of a roll code repository (`owner/repo`), signed in as this CLI.
    Clone(CloneArgs),
    /// This checkout: its branch, how far it is from what's landed, what's uncommitted, and its
    /// change (state, checks, place in the merge queue).
    Status,
    /// Commit: everything that changed (new files too), the paths given, or what's staged.
    Commit(CommitArgs),
    /// Send this branch's commits: the default branch lands (even from a stale base), any other
    /// branch opens or revises its change. Exits 2 on a conflict.
    Push(PushArgs),
    /// Fetch, then rebase this branch's commits onto what roll has, keeping uncommitted work.
    Pull,
    /// Land this branch's change, a change (`chg_…`, `owner/repo#N`), or files with no checkout
    /// (`-R owner/repo -m … files`). On a queue repo it queues. Exits 2 on a conflict.
    Land(LandArgs),
    /// First-parent history: this checkout's (git's own), or `owner/repo[@rev] [path]` from roll.
    Log(LogArgs),
    /// A commit and its diff: this checkout's (git's own), or `owner/repo <changeset>` from roll.
    Show(ShowArgs),
    /// What's changed in this checkout: `git diff`, with its arguments.
    Diff(DiffArgs),
    /// Changes (≈ pull requests).
    #[command(subcommand)]
    Change(Change),
}

/// Whether `name` is one of the verbs (their usage errors exit 1, as `roll code`'s do).
pub fn is_verb(name: &str) -> bool {
    <Verb as Subcommand>::has_subcommand(name)
}

#[derive(Args)]
pub struct CloneArgs {
    /// owner/repo
    repo: String,
    /// Where to (default: the repository's name).
    dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct CommitArgs {
    #[arg(long, short)]
    message: String,
    /// `Name <email>`.
    #[arg(long, env = "ROLL_CODE_AUTHOR")]
    author: Option<String>,
    /// Only these paths (default: what's staged, else everything that changed).
    paths: Vec<String>,
}

#[derive(Args)]
pub struct PushArgs {
    /// Replace the branch on roll when it isn't an ancestor of this one (after a rebase): only if
    /// roll's is still what this checkout last fetched. Never the default branch.
    #[arg(long, short)]
    force: bool,
}

#[derive(Args)]
#[command(mut_arg("files", |a| a.value_name("CHANGE | FILES").help("A change (chg_… or owner/repo#N; default: this branch's). With -R, local files: `path` or `local=repo/path`")))]
pub struct LandArgs {
    /// Land files on this repository with no checkout: `-R owner/repo -m … files`.
    #[arg(short = 'R', long)]
    repo: Option<String>,
    #[command(flatten)]
    edit: EditArgs,
    /// With -R: the ref to land on (default: the repository's default branch).
    #[arg(long = "ref")]
    target: Option<String>,
    /// Land around the merge queue (admin token; recorded in the audit log).
    #[arg(long)]
    bypass: bool,
    /// With -R: this landing's name. Run again with the same name and the same files, it lands once (default: a new one each time).
    #[arg(long, value_name = "NAME", requires = "repo", value_parser = landing_name)]
    key: Option<String>,
}

#[derive(Args)]
pub struct LogArgs {
    /// `owner/repo[@rev] [path]`, or in a checkout `[path]`.
    #[arg(num_args = 0..=2)]
    args: Vec<String>,
    /// Read this repository from roll: `-R owner/repo[@rev]`.
    #[arg(short = 'R', long)]
    repo: Option<String>,
    #[arg(short = 'n', long)]
    limit: Option<usize>,
}

#[derive(Args)]
pub struct ShowArgs {
    /// `owner/repo <changeset>`, or in a checkout a revision (default: HEAD; a `cs_…` is roll's).
    #[arg(num_args = 0..=2)]
    args: Vec<String>,
    /// Read this repository from roll: `-R owner/repo`.
    #[arg(short = 'R', long)]
    repo: Option<String>,
}

#[derive(Args)]
pub struct DiffArgs {
    /// git diff's own arguments (`--staged`, a revision, `-- path`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

pub async fn verb(api: &Api, json_out: bool, v: Verb) -> anyhow::Result<()> {
    let c = Client { api, retry_after: Default::default() };
    // What was queued on a host while roll was down goes through roll now, if it's back.
    fallback::replay(&c).await;
    match v {
        Verb::Clone(a) => clone(&c, json_out, a).await,
        Verb::Status => status(&c, json_out).await,
        Verb::Commit(a) => commit(json_out, a),
        Verb::Push(a) => push(&c, json_out, a).await,
        Verb::Pull => pull(&c, json_out).await,
        Verb::Land(a) => land(&c, json_out, a).await,
        Verb::Log(a) => log(&c, json_out, a).await,
        Verb::Show(a) => show(&c, json_out, a).await,
        Verb::Diff(a) => diff(json_out, a),
        Verb::Change(cmd) => super::change(&c, json_out, cmd).await,
    }
}

// ── git ──

/// A child's environment, added to this process's.
type Env = Vec<(String, OsString)>;

fn command(dir: &Path, env: &Env, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args).envs(env.iter().map(|(k, v)| (k.as_str(), v.as_os_str())));
    cmd
}

/// `git <args>` in `dir`, its output and status (nothing shown).
fn output(dir: &Path, env: &Env, args: &[&str]) -> anyhow::Result<Output> {
    command(dir, env, args).stdin(Stdio::null()).output().context("running git (is it installed?)")
}

/// As [`git`], stdout as it is (`-z` and porcelain output).
fn git_raw(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = output(dir, &Env::new(), args)?;
    if !out.status.success() {
        bail!("git {}: {}", args.first().copied().unwrap_or(""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `git <args>` in `dir`: its trimmed stdout; a failure is its stderr.
fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    git_raw(dir, args).map(|s| s.trim().to_string())
}

/// Whether `git <args>` succeeds (`diff --quiet`, `merge-base --is-ancestor`).
fn git_ok(dir: &Path, args: &[&str]) -> bool {
    output(dir, &Env::new(), args).is_ok_and(|o| o.status.success())
}

/// `git <args>` with the user's terminal for what it says and asks (a hook's output, a signing
/// prompt): its stdout goes to stderr, so `--json` stays the only thing on stdout.
fn shown(dir: &Path, env: &Env, args: &[&str]) -> anyhow::Result<bool> {
    Ok(command(dir, env, args).stdout(std::io::stderr()).status().context("running git (is it installed?)")?.success())
}

/// `git <args>` with what it says on stderr passed on as it comes (a clone's progress), and kept:
/// whether it succeeded, and its words.
fn relayed(dir: &Path, env: &Env, args: &[&str]) -> anyhow::Result<(bool, Vec<u8>)> {
    use std::io::{Read as _, Write as _};
    let mut child = command(dir, env, args).stdin(Stdio::null()).stdout(std::io::stderr()).stderr(Stdio::piped()).spawn().context("running git (is it installed?)")?;
    let mut pipe = child.stderr.take().context("git's stderr")?;
    let (mut said, mut buf) = (Vec::new(), [0u8; 4096]);
    loop {
        let n = pipe.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let _ = std::io::stderr().write_all(&buf[..n]);
        said.extend_from_slice(&buf[..n]);
    }
    Ok((child.wait()?.success(), said))
}

/// `git <args>` as the user would run it, in their terminal (pager, colours); exits as git did.
fn passthrough(dir: &Path, args: &[&str]) -> anyhow::Result<()> {
    let status = command(dir, &Env::new(), args).status().context("running git (is it installed?)")?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// The checkout the current directory is in.
fn top() -> Option<PathBuf> {
    git(Path::new("."), &["rev-parse", "--show-toplevel"]).ok().filter(|t| !t.is_empty()).map(PathBuf::from)
}

fn need_top() -> anyhow::Result<PathBuf> {
    top().context("not in a git checkout: roll clone owner/repo makes one")
}

/// `rev` as a commit id, when it is one here.
fn rev(dir: &Path, rev: &str) -> Option<String> {
    git(dir, &["rev-parse", "-q", "--verify", &format!("{rev}^{{commit}}")]).ok().filter(|r| !r.is_empty())
}

fn count(dir: &Path, range: &str) -> u64 {
    git(dir, &["rev-list", "--count", range]).ok().and_then(|n| n.parse().ok()).unwrap_or(0)
}

fn short_sha(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

fn plural(n: u64, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

/// A URL's scheme, host and port, to compare two of them.
fn origin_of(u: &str) -> Option<(String, String, Option<u16>)> {
    let u = url::Url::parse(u).ok()?;
    Some((u.scheme().to_string(), u.host_str()?.to_ascii_lowercase(), u.port_or_known_default()))
}

/// git's environment for a network call to the repo at `url`: no prompts, and this CLI's
/// credential as a header for that URL only (`http.<url>.extraHeader`), so a submodule, an LFS
/// server or a redirect elsewhere never sees it (redirects aren't followed at all). It goes in the
/// environment (`GIT_CONFIG_COUNT`, after any the caller's own), never a command line, a file or
/// the checkout's config, and the user's credential helpers aren't asked: the header is the
/// credential. With no credential set (an open local roll), git is on its own.
async fn auth_env(api: &Api, url: &str) -> anyhow::Result<Env> {
    let mut env: Env = vec![("GIT_TERMINAL_PROMPT".into(), "0".into())];
    let Some(key) = api.key.as_deref().filter(|k| !k.trim().is_empty()) else { return Ok(env) };
    // A login's own token is bound to its key (DPoP), which git can't prove: a short-lived child.
    let token = crate::login::for_git(&api.base, key).await?;
    let header = format!("Authorization: Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}")));
    let scoped = format!("http.{url}.extraHeader");
    // An empty value first clears what the user's config has for a list.
    let config = [("credential.helper", String::new()), ("http.followRedirects", "false".into()), (scoped.as_str(), String::new()), (scoped.as_str(), header)];
    let first = std::env::var("GIT_CONFIG_COUNT").ok().and_then(|n| n.trim().parse::<usize>().ok()).unwrap_or(0);
    env.push(("GIT_CONFIG_COUNT".into(), (first + config.len()).to_string().into()));
    for (i, (k, v)) in config.iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{}", first + i), (*k).into()));
        env.push((format!("GIT_CONFIG_VALUE_{}", first + i), v.into()));
    }
    // An empty GIT_ASKPASS also stops core.askPass and SSH_ASKPASS from being asked.
    env.push(("GIT_ASKPASS".into(), "".into()));
    Ok(env)
}

/// git's own words for a network call that failed, with what to do when roll refused the
/// credential. They never contain the header.
fn net_error(what: &str, stderr: &[u8]) -> anyhow::Error {
    let err = String::from_utf8_lossy(stderr);
    let err = err.trim();
    if err.contains("terminal prompts disabled") || err.contains("Authentication failed") || err.contains("returned error: 401") {
        return anyhow::anyhow!("{what}: roll didn't accept this CLI's credential: roll login, or set ROLL_TOKEN (ROLL_CODE_TOKEN for an owner's token)");
    }
    anyhow::anyhow!("{what}: {err}")
}

// ── a checkout ──

/// A checkout of a roll repo: where it is, and the repo its `origin` is.
struct Here {
    top: PathBuf,
    spec: Spec,
    /// roll's record of the repo, as of now.
    repo: Value,
    /// `origin`'s URL, without credentials.
    url: String,
}

impl Here {
    /// The checkout the current directory is in, if its `origin` is a repo on this CLI's roll:
    /// the URL's last two path segments name it, and roll's own record of that repo must be
    /// served from the same place (its clone or web URL), never a guess.
    async fn open(c: &Client<'_>) -> anyhow::Result<Here> {
        let top = need_top()?;
        let url = git(&top, &["remote", "get-url", "origin"]).map_err(|_| anyhow::anyhow!("this checkout has no `origin`: roll works in a clone of a roll repo (roll clone owner/repo)"))?;
        if git(&top, &["remote", "get-url", "--push", "origin"]).ok().as_deref() != Some(url.as_str()) {
            bail!("origin pushes somewhere other than {url}: roll pushes where it fetches from");
        }
        let not_roll = || anyhow::anyhow!("origin is {url}, which isn't a repository on {} (roll's are https://…/owner/repo.git; to use another roll, set ROLL_API_URL or run `roll login <url>`)", c.api.base);
        let mut parsed = url::Url::parse(&url).ok().filter(|u| matches!(u.scheme(), "http" | "https")).ok_or_else(not_roll)?;
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);
        let clean = parsed.as_str().trim_end_matches('/').to_string();
        let mut segments = clean.rsplit('/');
        let (Some(name), Some(owner)) = (segments.next(), segments.next()) else { return Err(not_roll()) };
        let name = name.strip_suffix(".git").unwrap_or(name);
        if name.is_empty() || owner.is_empty() || owner.contains(':') {
            return Err(not_roll());
        }
        let repo = match c.send(Method::GET, &format!("/v1/code/repos/{}/{}", enc(owner), enc(name)), None).await? {
            (status, v) if status.is_success() => v,
            (StatusCode::NOT_FOUND, _) => return Err(not_roll()),
            (status, v) => bail!("{}", super::err(status, &v)),
        };
        let here = origin_of(&clean);
        if here.is_none() || ![&repo["clone_url"], &repo["web_url"]].iter().any(|u| u.as_str().and_then(origin_of) == here) {
            bail!("origin is {url}, but {} on {} is cloned from {}: this checkout is of another roll (set ROLL_API_URL or run `roll login <url>`)", s(&repo["full_name"]), c.api.base, s(&repo["clone_url"]));
        }
        fallback::remember(&c.api.base, &repo);
        let spec = Spec::parse(&s(&repo["full_name"]))?;
        Ok(Here { top, spec, repo, url: clean })
    }

    /// git's environment for a network call to `origin`, as this CLI: asked for once, by the
    /// commands that make one.
    async fn auth(&self, c: &Client<'_>) -> anyhow::Result<Env> {
        auth_env(c.api, &self.url).await
    }

    fn default_branch(&self) -> String {
        s(&self.repo["default_branch"])
    }

    /// The branch that's checked out; `None` on a detached HEAD.
    fn branch(&self) -> Option<String> {
        git(&self.top, &["symbolic-ref", "-q", "--short", "HEAD"]).ok().filter(|b| !b.is_empty())
    }

    fn need_branch(&self) -> anyhow::Result<String> {
        self.branch().context("HEAD is detached: switch to a branch first (git switch <branch>)")
    }

    /// HEAD's commit; `None` before the first one.
    fn head(&self) -> Option<String> {
        rev(&self.top, "HEAD")
    }

    /// origin's `branch` as last fetched.
    fn tracking(&self, branch: &str) -> Option<String> {
        rev(&self.top, &format!("refs/remotes/origin/{branch}"))
    }

    fn ancestor(&self, a: &str, b: &str) -> bool {
        git_ok(&self.top, &["merge-base", "--is-ancestor", a, b])
    }

    /// Uncommitted paths, as `git status --short` prints them.
    fn uncommitted(&self) -> anyhow::Result<Vec<String>> {
        Ok(git_raw(&self.top, &["status", "--porcelain"])?.lines().filter(|l| !l.is_empty()).map(str::to_string).collect())
    }

    /// Fetch origin's `branch`; its head, or `None` when origin has no such branch.
    fn fetch(&self, env: &Env, branch: &str) -> anyhow::Result<Option<String>> {
        let out = output(&self.top, env, &["fetch", "--quiet", "origin", &format!("+refs/heads/{branch}:refs/remotes/origin/{branch}")])?;
        if !out.status.success() {
            if String::from_utf8_lossy(&out.stderr).contains("couldn't find remote ref") {
                return Ok(None);
            }
            return Err(net_error("fetching from roll", &out.stderr));
        }
        Ok(rev(&self.top, "FETCH_HEAD"))
    }

    fn change_url(&self, number: &Value) -> String {
        format!("{}/changes/{}", s(&self.repo["web_url"]), s(number))
    }

    /// The change `branch` was pushed as: the one that's still going, else the last one.
    async fn change_of(&self, c: &Client<'_>, branch: &str) -> anyhow::Result<Option<Value>> {
        let list = c.get(&format!("{}/changes", self.spec.path())).await?;
        let mine: Vec<&Value> = list.as_array().into_iter().flatten().filter(|ch| ch["branch"] == branch).collect();
        Ok(mine.iter().find(|ch| !matches!(ch["state"].as_str(), Some("landed" | "closed"))).or(mine.first()).map(|ch| (*ch).clone()))
    }

    /// A change in a line or three: number, state, checks, where to read it; its place in the
    /// merge queue; what's in its way.
    fn print_change(&self, ch: &Value) {
        let on = color();
        let state = s(&ch["state"]);
        let code = match state.as_str() {
            "landed" => "32",
            "conflict" => "31",
            "queued" => "34",
            _ => "",
        };
        println!("change #{}  {}  checks {}  {}", s(&ch["number"]), if code.is_empty() { state.clone() } else { paint(on, code, &state) }, checks_summary(ch), self.change_url(&ch["number"]));
        let q = &ch["queue"];
        if state == "queued" && q["position"].is_number() {
            println!("  merge queue: position {} ({})", s(&q["position"]), s(&q["state"]));
        } else if let Some(e) = q["error"].as_str().filter(|_| state == "open") {
            println!("  left the merge queue: {}", e.lines().next().unwrap_or(""));
        }
        for p in ch["conflict"]["paths"].as_array().into_iter().flatten() {
            println!("  conflict: {}", s(p));
        }
        for b in ch["blockers"].as_array().into_iter().flatten().filter(|_| matches!(state.as_str(), "open" | "conflict")) {
            println!("  {}: {}", s(&b["kind"]), s(&b["message"]));
        }
    }
}

// ── clone ──

async fn clone(c: &Client<'_>, json_out: bool, a: CloneArgs) -> anyhow::Result<()> {
    let spec = Spec::parse(&a.repo)?;
    let repo = c.get(&spec.path()).await?;
    fallback::remember(&c.api.base, &repo);
    let url = s(&repo["clone_url"]);
    let dir = a.dir.unwrap_or_else(|| PathBuf::from(s(&repo["name"])));
    let dir_arg = dir.to_str().with_context(|| format!("{} is not UTF-8", dir.display()))?;
    let env = auth_env(c.api, &url).await?;
    #[cfg(unix)]
    let fast = repo["head"].is_string() && !dir.exists() && {
        use agent_host::git::{NETWORK_IDLE, snapshot};
        let request = c.request(Method::GET, &format!("{}/clone-snapshot", spec.path()));
        snapshot::try_clone(request, &url, &dir, snapshot::Auth::Cli { env: &env, authorize: &|req| c.authorize(req) }, NETWORK_IDLE, None).await
    };
    #[cfg(not(unix))]
    let fast = false;
    if !fast {
        // git's progress, where someone's watching.
        let progress = if json_out || !std::io::stderr().is_terminal() { "--quiet" } else { "--progress" };
        let (cloned, said) = relayed(Path::new("."), &env, &["clone", "--single-branch", progress, "--", url.as_str(), dir_arg])?;
        if !cloned {
            return Err(net_error(&format!("cloning {}", s(&repo["full_name"])), said.rsplit(|b| *b == b'\n').find(|l| !l.is_empty()).unwrap_or_default()));
        }
    }
    let default = s(&repo["default_branch"]);
    let empty = !repo["head"].is_string();
    if empty {
        // Nothing to check out yet: the first commit goes on the repo's default branch, whatever
        // this machine's `init.defaultBranch` is.
        let _ = git(&dir, &["symbolic-ref", "HEAD", &format!("refs/heads/{default}")]);
    }
    if json_out {
        return pretty(&json!({ "repo": repo["full_name"], "dir": dir_arg, "branch": default, "head_git": repo["head_git"], "empty": empty }));
    }
    let at = if empty { "empty: roll commit, then roll push".to_string() } else { format!("{default} @ {}", short_sha(&s(&repo["head_git"]))) };
    println!("{} cloned {} into {} ({at})", paint(color(), "32", "✓"), s(&repo["full_name"]), dir.display());
    Ok(())
}

// ── status ──

async fn status(c: &Client<'_>, json_out: bool) -> anyhow::Result<()> {
    let h = Here::open(c).await?;
    let (branch, head, default) = (h.branch(), h.head(), h.default_branch());
    let uncommitted = h.uncommitted()?;
    let tracking = branch.as_deref().and_then(|b| h.tracking(b));
    let (mut ahead, mut behind) = (0, 0);
    let relation = match (&branch, &head, &tracking) {
        (_, None, _) => "no commits yet".to_string(),
        (None, Some(head), _) => format!("detached at {}", short_sha(head)),
        (Some(b), Some(_), Some(_)) => {
            let counts = git(&h.top, &["rev-list", "--left-right", "--count", &format!("HEAD...refs/remotes/origin/{b}")]).unwrap_or_default();
            let mut counts = counts.split_whitespace().map(|n| n.parse::<u64>().unwrap_or(0));
            (ahead, behind) = (counts.next().unwrap_or(0), counts.next().unwrap_or(0));
            match (ahead, behind) {
                (0, 0) => format!("up to date with origin/{b}"),
                (a, 0) => format!("{a} ahead of origin/{b}"),
                (0, n) => format!("{n} behind origin/{b}"),
                (a, n) => format!("{a} ahead, {n} behind origin/{b}"),
            }
        }
        (Some(_), Some(_), None) => {
            ahead = if h.tracking(&default).is_some() { count(&h.top, &format!("refs/remotes/origin/{default}..HEAD")) } else { count(&h.top, "HEAD") };
            format!("not on roll yet ({}): roll push", plural(ahead, "commit"))
        }
    };
    // What's landed since the last fetch: only roll knows.
    let newer = branch.as_deref() == Some(default.as_str()) && h.repo["head_git"].as_str().is_some_and(|g| tracking.as_deref() != Some(g) && head.as_deref() != Some(g) && rev(&h.top, g).is_none());
    let change = match &branch {
        Some(b) if *b != default => h.change_of(c, b).await?,
        _ => None,
    };
    if json_out {
        let files: Vec<Value> = uncommitted.iter().map(|l| json!({ "status": l.get(..2).unwrap_or(""), "path": l.get(3..).unwrap_or("") })).collect();
        return pretty(&json!({
            "repo": h.spec.full(),
            "branch": branch,
            "default_branch": default,
            "head_git": head,
            "upstream": tracking.map(|t| json!({ "ref": format!("origin/{}", branch.as_deref().unwrap_or("")), "git_commit": t, "ahead": ahead, "behind": behind })),
            "roll_has_newer": newer,
            "uncommitted": files,
            "change": change,
        }));
    }
    let clean = if uncommitted.is_empty() { " · clean" } else { "" };
    println!("{}  {}  {relation}{clean}", h.spec.full(), branch.as_deref().unwrap_or("(detached)"));
    if newer {
        println!("  roll has landed more on {default} since the last fetch: roll pull");
    }
    for l in &uncommitted {
        println!("{l}");
    }
    if let Some(ch) = &change {
        h.print_change(ch);
    }
    Ok(())
}

// ── commit ──

fn commit(json_out: bool, a: CommitArgs) -> anyhow::Result<()> {
    let top = need_top()?;
    // Paths are the caller's, relative to where they stand.
    let cwd = Path::new(".");
    let nothing = |why: &str| -> anyhow::Result<()> {
        if json_out {
            return pretty(&json!({ "committed": false }));
        }
        println!("nothing to commit{why}");
        Ok(())
    };
    let mut args = vec!["commit", "--quiet", "-m", a.message.as_str()];
    let author;
    let mut env = Env::new();
    if let Some(who) = &a.author {
        let who = super::author(who)?;
        author = format!("--author={} <{}>", s(&who["name"]), s(&who["email"]));
        args.push(&author);
        // Where git knows nobody (a fresh sandbox), the author commits too.
        if git(&top, &["var", "GIT_COMMITTER_IDENT"]).is_err() {
            env.push(("GIT_COMMITTER_NAME".into(), s(&who["name"]).into()));
            env.push(("GIT_COMMITTER_EMAIL".into(), s(&who["email"]).into()));
        }
    }
    if !a.paths.is_empty() {
        let mut list = vec!["status", "--porcelain", "--"];
        list.extend(a.paths.iter().map(String::as_str));
        if git_raw(cwd, &list)?.trim().is_empty() {
            return nothing(" in those paths");
        }
        let mut add = vec!["add", "-A", "--"];
        add.extend(a.paths.iter().map(String::as_str));
        git(cwd, &add)?;
        args.push("--");
        args.extend(a.paths.iter().map(String::as_str));
    } else if git_ok(&top, &["diff", "--cached", "--quiet"]) {
        // Nothing staged: everything that changed, new files included (`.gitignore` holds).
        git(&top, &["add", "-A"])?;
        if git_ok(&top, &["diff", "--cached", "--quiet"]) {
            return nothing(": the working tree is clean");
        }
    }
    if !shown(cwd, &env, &args)? {
        let who = if a.author.is_none() { " (who commits is git's `user.name` and `user.email`, or --author \"Name <email>\")" } else { "" };
        bail!("git commit failed{who}");
    }
    let head = git(&top, &["rev-parse", "HEAD"])?;
    let files = git_raw(&top, &["diff-tree", "--no-commit-id", "--name-only", "-r", "--root", "-z", "HEAD"])?.split('\0').filter(|p| !p.is_empty()).count() as u64;
    let branch = git(&top, &["symbolic-ref", "-q", "--short", "HEAD"]).ok().filter(|b| !b.is_empty());
    if json_out {
        return pretty(&json!({ "committed": true, "git_commit": head, "branch": branch, "files": files }));
    }
    let on = branch.map(|b| format!(" on {b}")).unwrap_or_default();
    println!("{} committed {}{on} · {} changed", paint(color(), "32", "✓"), short_sha(&head), plural(files, "file"));
    Ok(())
}

// ── push ──

/// What `git push --porcelain` of one ref said.
struct Pushed {
    ok: bool,
    /// The ref's flag: ` ` updated, `*` new, `+` forced, `=` up to date, `!` refused.
    flag: char,
    /// Why it was refused (roll's own words for it, or git's).
    reason: String,
    /// What roll said along with it (`remote:` lines).
    remote: Vec<String>,
}

fn pushed(out: &Output) -> Pushed {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout.lines().find(|l| l.split('\t').count() >= 3).unwrap_or("");
    let summary = line.split('\t').nth(2).unwrap_or("");
    let reason = summary.split_once(" (").and_then(|(_, r)| r.strip_suffix(')')).unwrap_or(summary).to_string();
    // git pads a remote's lines to overwrite its own progress.
    let remote = String::from_utf8_lossy(&out.stderr).lines().filter_map(|l| l.strip_prefix("remote: ")).map(|l| l.trim_end_matches("\u{1b}[K").trim_end().to_string()).collect();
    Pushed { ok: out.status.success() && !line.is_empty(), flag: line.chars().next().unwrap_or('!'), reason, remote }
}

/// The number after `prefix` in `text` (`change #12 (open)…`).
fn number_after(text: &str, prefix: &str) -> Option<u64> {
    let rest = &text[text.find(prefix)? + prefix.len()..];
    rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())].parse().ok()
}

async fn push(c: &Client<'_>, json_out: bool, a: PushArgs) -> anyhow::Result<()> {
    let h = Here::open(c).await?;
    let branch = h.need_branch()?;
    let dirty = if h.uncommitted()?.is_empty() { "" } else { " (uncommitted changes stay here: roll commit takes them)" };
    let Some(head) = h.head() else {
        if json_out {
            return pretty(&json!({ "status": "up_to_date", "branch": branch }));
        }
        println!("nothing to push: {branch} has no commits yet{dirty}");
        return Ok(());
    };
    if branch == h.default_branch() { push_default(c, json_out, &h, &branch, &head, a.force, dirty).await } else { push_branch(c, json_out, &h, &branch, &head, a.force, dirty).await }
}

/// The default branch lands, through `refs/land/<branch>`: a ref roll never stores, so a base
/// that's behind what's landed is rebased on the server instead of refused by git.
async fn push_default(c: &Client<'_>, json_out: bool, h: &Here, branch: &str, head: &str, force: bool, dirty: &str) -> anyhow::Result<()> {
    if force {
        bail!("{branch} lands: there's nothing to force. roll pull rebases onto what's landed, then roll push");
    }
    let nothing = |why: String| -> anyhow::Result<()> {
        if json_out {
            return pretty(&json!({ "status": "up_to_date", "branch": branch, "head_git": head }));
        }
        println!("nothing to push: {why}{dirty}");
        Ok(())
    };
    if h.repo["head_git"].as_str() == Some(head) {
        return nothing(format!("{branch} is what's landed ({})", short_sha(head)));
    }
    if h.tracking(branch).is_some_and(|t| h.ancestor(head, &t)) {
        return nothing(format!("everything here has landed on {branch} (roll pull catches this checkout up)"));
    }
    let env = h.auth(c).await?;
    let out = output(&h.top, &env, &["push", "--porcelain", "origin", &format!("HEAD:refs/land/{branch}")])?;
    let p = pushed(&out);
    if !p.ok {
        // A queue repo answers a push to the default branch with where it went instead.
        if p.reason.starts_with("queued as change #")
            && let Some(number) = number_after(&p.reason, "change #")
        {
            let change = c.get(&format!("{}/changes/{number}", h.spec.path())).await?;
            let position = number_after(&p.reason, "(position ").map(Value::from).unwrap_or(change["queue"]["position"].clone());
            return land_result(json_out, StatusCode::ACCEPTED, &json!({ "status": "queued", "position": position, "queue_id": change["queue"]["id"], "change": change }));
        }
        if p.reason.starts_with("review required")
            && let Some(number) = number_after(&p.reason, "change #")
        {
            bail!("{branch} needs review before anything lands on it: opened change #{number} · {}", h.change_url(&number.into()));
        }
        if p.reason.starts_with("conflict") {
            // roll names each path on a line of its own; the reason has them in one.
            let start = p.remote.iter().position(|l| l.starts_with("conflict landing on")).map_or(p.remote.len(), |i| i + 1);
            let mut paths: Vec<String> = p.remote[start..].iter().take_while(|l| l.starts_with(' ')).filter_map(|l| l.trim_start().rsplit_once(" (").map(|(path, _)| path.to_string())).collect();
            if paths.is_empty() {
                paths = p.reason.trim_start_matches("conflict:").split(", ").map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
            }
            let now = c.get(&h.spec.path()).await.unwrap_or(Value::Null);
            land_report(json_out, StatusCode::CONFLICT, &json!({ "status": "conflict", "ref": branch, "head": now["head"], "head_git": now["head_git"], "paths": paths }))?;
            if !json_out {
                eprintln!("in this checkout: roll pull, resolve, then roll push");
            }
            std::process::exit(2);
        }
        if p.flag == '!' && !p.reason.is_empty() {
            bail!("roll refused the push: {}", p.reason);
        }
        return Err(net_error("pushing to roll", &out.stderr));
    }
    if p.remote.iter().any(|l| l.contains("is already on")) {
        return nothing(format!("{} is already on {branch} (roll pull catches this checkout up)", short_sha(head)));
    }
    // What landed: these commits as they are, or (rebased onto newer landings) the commit roll
    // names. roll's record of it gives the changeset.
    let rebased = p.remote.iter().find_map(|l| l.strip_prefix("landed ").and_then(|r| r.split_once(" as ")).and_then(|(_, r)| r.split_once(" on ")).map(|(sha, _)| sha.to_string()));
    let merged: Vec<&str> = p.remote.iter().find_map(|l| l.strip_prefix("merged server-side: ")).map(|l| l.split(", ").collect()).unwrap_or_default();
    let landed = rebased.clone().unwrap_or_else(|| head.to_string());
    let cs = c.get(&format!("{}/changesets/{}", h.spec.path(), enc(&landed))).await.unwrap_or(Value::Null);
    let moved = catch_up(h, &env, branch, head);
    let (state, note) = match &moved {
        Ok(None) => ("current", None),
        Ok(Some(to)) => ("moved", Some(format!("  this checkout is on it: {branch} @ {}", short_sha(to)))),
        Err(e) => ("kept", Some(format!("  this checkout stays at {}: {e:#}. roll pull finishes the move", short_sha(head)))),
    };
    let v = json!({
        "status": "landed",
        "changeset": cs["id"],
        "git_commit": cs["git_commit"].as_str().unwrap_or(&landed),
        "ref": branch,
        "generation": cs["generation"],
        "fast_forward": rebased.is_none(),
        "merged_paths": merged,
        "checkout": state,
    });
    land_report(json_out, StatusCode::OK, &v)?;
    if !json_out {
        if rebased.is_some() {
            let files = if merged.is_empty() { String::new() } else { format!(" (merged on the server: {})", merged.join(", ")) };
            println!("  rebased onto newer landings{files}");
        }
        if let Some(note) = note {
            println!("{note}");
        }
    }
    Ok(())
}

/// After a landing, put the checkout on what landed: `Some(commit)` when it moved, `None` when it
/// was already there. `git reset --keep` moves the branch and the files that differ, and refuses
/// (changing nothing) when one of them has uncommitted changes or an untracked file is in the
/// way: then it's an error, and the checkout is as it was.
fn catch_up(h: &Here, env: &Env, branch: &str, pushed: &str) -> anyhow::Result<Option<String>> {
    let to = h.fetch(env, branch)?.with_context(|| format!("origin has no {branch}"))?;
    if h.head().as_deref() != Some(pushed) {
        bail!("it moved on while this was landing");
    }
    if to == pushed {
        return Ok(None);
    }
    let out = output(&h.top, &Env::new(), &["reset", "--keep", "--quiet", &to])?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!("uncommitted changes are in the way ({})", why.lines().next().unwrap_or("git reset --keep refused").trim_start_matches("error: "));
    }
    Ok(Some(to))
}

/// Any other branch is pushed as it is: roll opens its change, or revises it.
async fn push_branch(c: &Client<'_>, json_out: bool, h: &Here, branch: &str, head: &str, force: bool, dirty: &str) -> anyhow::Result<()> {
    let refspec = format!("HEAD:refs/heads/{branch}");
    // A single-branch clone has no fetch mapping for a new branch. Supply it
    // for this push so Git reads the right lease and updates origin/<branch>.
    let mapping = format!("remote.origin.fetch=+refs/heads/{branch}:refs/remotes/origin/{branch}");
    let mut args = vec!["-c", &mapping, "push", "--porcelain"];
    if force {
        args.push("--force-with-lease");
    }
    args.extend(["origin", refspec.as_str()]);
    let out = output(&h.top, &h.auth(c).await?, &args)?;
    let p = pushed(&out);
    if !p.ok {
        if p.reason.contains("non-fast-forward") || p.reason.contains("fetch first") || p.reason.contains("stale info") {
            bail!("{branch} on roll has commits this checkout doesn't: roll pull, then roll push (roll push --force replaces them)");
        }
        if p.flag == '!' && !p.reason.is_empty() {
            bail!("roll refused the push: {}", p.reason);
        }
        return Err(net_error("pushing to roll", &out.stderr));
    }
    let named = p.remote.iter().find_map(|l| number_after(l, "change #"));
    let change = match named {
        Some(n) => Some(c.get(&format!("{}/changes/{n}", h.spec.path())).await?),
        None => h.change_of(c, branch).await?,
    };
    let fresh = p.flag != '=';
    if json_out {
        return pretty(&json!({ "status": if fresh { "pushed" } else { "up_to_date" }, "branch": branch, "head_git": head, "change": change }));
    }
    if fresh {
        println!("{} pushed {branch} ({})", paint(color(), "32", "✓"), short_sha(head));
    } else {
        println!("nothing to push: {branch} is on roll as it is{dirty}");
    }
    if let Some(ch) = &change {
        h.print_change(ch);
    }
    Ok(())
}

// ── pull ──

async fn pull(c: &Client<'_>, json_out: bool) -> anyhow::Result<()> {
    let h = Here::open(c).await?;
    let branch = h.need_branch()?;
    let done = |status: &str, head: Option<&str>, pulled: u64, local: u64, text: String| -> anyhow::Result<()> {
        if json_out {
            return pretty(&json!({ "status": status, "branch": branch, "head_git": head, "pulled": pulled, "local": local }));
        }
        println!("{text}");
        Ok(())
    };
    let Some(to) = h.fetch(&h.auth(c).await?, &branch)? else {
        return done("up_to_date", h.head().as_deref(), 0, 0, format!("nothing to pull: {branch} isn't on roll yet (roll push sends it)"));
    };
    let Some(head) = h.head() else {
        // An empty checkout takes what's there; untracked files in its way stop it.
        if !shown(&h.top, &Env::new(), &["merge", "--ff-only", "--quiet", &to])? {
            bail!("couldn't check out {branch}: files here are in its way");
        }
        return done("updated", Some(&to), count(&h.top, &to), 0, format!("{} {branch} is at {}", paint(color(), "32", "✓"), short_sha(&to)));
    };
    if head == to || h.ancestor(&to, &head) {
        let ahead = count(&h.top, &format!("{to}..{head}"));
        let mine = if ahead > 0 { format!(" · {} here to push", plural(ahead, "commit")) } else { String::new() };
        return done("up_to_date", Some(&head), 0, ahead, format!("up to date with roll: {branch} @ {}{mine}", short_sha(&head)));
    }
    let (pulled, local) = (count(&h.top, &format!("{head}..{to}")), count(&h.top, &format!("{to}..{head}")));
    if !shown(&h.top, &Env::new(), &["rebase", "--quiet", "--autostash", &to])? {
        let conflicts = git_raw(&h.top, &["diff", "--name-only", "--diff-filter=U", "-z"]).unwrap_or_default();
        let paths: Vec<&str> = conflicts.split('\0').filter(|p| !p.is_empty()).collect();
        if paths.is_empty() {
            bail!("git rebase onto {} failed", short_sha(&to));
        }
        if json_out {
            pretty(&json!({ "status": "conflict", "branch": branch, "onto": to, "paths": paths }))?;
        } else {
            eprintln!("✗ conflict rebasing {branch} onto {}", short_sha(&to));
            for p in &paths {
                eprintln!("  {p}");
            }
            eprintln!("resolve, git add, then git rebase --continue (git rebase --abort goes back)");
        }
        std::process::exit(2);
    }
    let now = h.head().unwrap_or(to);
    let mine = if local > 0 { format!(", {} of yours on top", plural(local, "commit")) } else { String::new() };
    done("updated", Some(&now), pulled, local, format!("{} {branch} is at {} · {} from roll{mine}", paint(color(), "32", "✓"), short_sha(&now), plural(pulled, "commit")))
}

// ── land ──

async fn land(c: &Client<'_>, json_out: bool, a: LandArgs) -> anyhow::Result<()> {
    if let Some(repo) = &a.repo {
        return land_files(c, json_out, &Spec::parse(repo)?, a).await;
    }
    let e = &a.edit;
    if e.files.len() > 1 || e.message.is_some() || e.base.is_some() || !e.deletes.is_empty() || e.stdin_json || a.target.is_some() {
        bail!("landing files takes the repository: roll land -R owner/repo -m \"…\" <files> (in a checkout: roll commit, then roll push)");
    }
    let path = match e.files.first() {
        Some(change) => c.item("changes", change).await?.0,
        None => {
            let h = Here::open(c).await?;
            let branch = h.need_branch()?;
            if branch == h.default_branch() {
                bail!("{branch} has no change to land: roll push lands its commits (or name one: roll land owner/repo#N)");
            }
            let change = h.change_of(c, &branch).await?.filter(|ch| !matches!(ch["state"].as_str(), Some("landed" | "closed")));
            let Some(change) = change else { bail!("{branch} has no open change: roll push opens one") };
            // What lands is what roll has, so it has to be what's here.
            if let Some(head) = h.head()
                && !h.tracking(&branch).is_some_and(|t| t == head || h.ancestor(&head, &t))
            {
                bail!("{branch} has commits roll hasn't seen: roll push, then roll land");
            }
            format!("/v1/code/changes/{}", enc(&s(&change["id"])))
        }
    };
    let body = if a.bypass { json!({ "bypass": true }) } else { json!({}) };
    let (status, v) = c.send(Method::POST, &format!("{path}/land"), Some(body)).await?;
    land_result(json_out, status, &v)
}

/// What an `Idempotency-Key` can hold.
fn landing_name(s: &str) -> Result<String, String> {
    match (1..=200).contains(&s.len()) && s.bytes().all(|b| (b' '..=b'~').contains(&b)) && s.trim() == s {
        true => Ok(s.to_string()),
        false => Err("1 to 200 printable ASCII characters, with none of them a space at either end".into()),
    }
}

/// Files, with no checkout at all: one request, and while roll can't be reached a connected
/// repo's land waits on its host as a pull request ([`fallback`]).
async fn land_files(c: &Client<'_>, json_out: bool, spec: &Spec, a: LandArgs) -> anyhow::Result<()> {
    let mut body = edit(&a.edit, None)?;
    let to_default = a.target.is_none();
    if let Some(r) = a.target {
        body.insert("ref".into(), r.into());
    }
    if a.bypass {
        body.insert("bypass".into(), true.into());
    }
    // One for the whole command: what's sent again is the same landing. One that was given may have landed in an earlier run.
    let again = a.key.is_some();
    let key = a.key.unwrap_or_else(|| {
        let mut b = [0u8; 16];
        roll_crypto::random(&mut b);
        b.iter().map(|x| format!("{x:02x}")).collect()
    });
    let (status, v) = match c.send_named(Method::POST, &format!("{}/land", spec.path()), Some(Value::Object(body.clone())), Some(&key)).await {
        Err(ref e) if let Some(down) = fallback::unreachable(e).filter(|d| d.taken || again) => {
            bail!("{down}. It may have landed all the same, so nothing was opened anywhere else. Run it again with --key {key}: it lands once, and says where");
        }
        Err(ref e) if to_default && let Some(down) = fallback::unreachable(e) => {
            let title = body.get("message").and_then(Value::as_str).unwrap_or("").lines().next().unwrap_or("").to_string();
            return fallback::queue(c, json_out, spec, true, &title, &body, down).await;
        }
        r => r?,
    };
    fallback::learn(c, spec).await;
    land_result(json_out, status, &v)
}

// ── log, show, diff ──

/// Whether `arg` names something in the working tree (so it's a path, not `owner/repo`).
fn on_disk(arg: &str) -> bool {
    std::fs::symlink_metadata(arg).is_ok()
}

async fn log(c: &Client<'_>, json_out: bool, a: LogArgs) -> anyhow::Result<()> {
    let mut args = a.args.into_iter();
    let (first, second) = (args.next(), args.next());
    let here = top().is_some();
    // `owner/repo [path]` reads roll; in a checkout a lone argument that's a file here is a path.
    let (repo, path) = match (a.repo, first, second) {
        (Some(_), Some(_), Some(_)) => bail!("-R names the repository: roll log -R owner/repo [path]"),
        (Some(r), path, _) => (Some(r), path),
        (None, Some(r), Some(path)) => (Some(r), Some(path)),
        (None, Some(x), None) if !here || (!on_disk(&x) && Spec::parse(&x).is_ok()) => (Some(x), None),
        (None, path, _) => (None, path),
    };
    let Some(repo) = repo else {
        if !here {
            bail!("which repository? roll log owner/repo[@rev] [path] (or run it in a checkout)");
        }
        let n = a.limit.map(|n| n.to_string());
        let mut git_args = vec!["log", "--first-parent"];
        if let Some(n) = &n {
            git_args.extend(["-n", n.as_str()]);
        }
        if json_out {
            git_args.push(COMMIT_FORMAT);
        }
        if let Some(p) = &path {
            git_args.extend(["--", p.as_str()]);
        }
        if json_out {
            return pretty(&json!({ "items": commits(&git_raw(Path::new("."), &git_args)?) }));
        }
        return passthrough(Path::new("."), &git_args);
    };
    let spec = Spec::parse(&repo)?;
    let mut q = format!("?limit={}", a.limit.unwrap_or(20));
    if let Some(r) = &spec.rev {
        q += &format!("&rev={}", enc(r));
    }
    if let Some(p) = &path {
        q += &format!("&path={}", enc(p));
    }
    let v = c.get(&format!("{}/log{q}", spec.path())).await?;
    if json_out {
        return pretty(&v);
    }
    for item in v["items"].as_array().into_iter().flatten() {
        print_log_line(item);
    }
    Ok(())
}

/// One record per commit for `--json`: fields end with 0x1f, the record with 0x1e.
const COMMIT_FORMAT: &str = "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%cn%x1f%ce%x1f%B%x1e";

fn commits(out: &str) -> Vec<Value> {
    out.split('\u{1e}')
        .filter_map(|rec| {
            let f: Vec<&str> = rec.trim_start_matches('\n').split('\u{1f}').collect();
            (f.len() >= 8).then(|| {
                json!({
                    "git_commit": f[0],
                    "parents": f[1].split_whitespace().collect::<Vec<_>>(),
                    "author": { "name": f[2], "email": f[3], "time": f[4].parse::<i64>().unwrap_or(0) },
                    "committer": { "name": f[5], "email": f[6] },
                    "message": f[7].trim_end(),
                })
            })
        })
        .collect()
}

/// `git … --name-status -z` as `[{path, change, old_path?}]`.
fn name_status(out: &str) -> Vec<Value> {
    let mut parts = out.split('\0').filter(|p| !p.is_empty());
    let mut files = Vec::new();
    while let Some(st) = parts.next() {
        let change = match st.trim().chars().next() {
            Some('A') => "added",
            Some('D') => "deleted",
            Some('R') => "renamed",
            Some('C') => "copied",
            _ => "modified",
        };
        let old = matches!(change, "renamed" | "copied").then(|| parts.next()).flatten();
        let Some(path) = parts.next() else { break };
        files.push(json!({ "path": path, "change": change, "old_path": old }));
    }
    files
}

async fn show(c: &Client<'_>, json_out: bool, a: ShowArgs) -> anyhow::Result<()> {
    let mut args = a.args.into_iter();
    let (first, second) = (args.next(), args.next());
    let here = top();
    let (repo, what) = match (a.repo, first, second) {
        (Some(_), Some(_), Some(_)) => bail!("-R names the repository: roll show -R owner/repo <changeset>"),
        (Some(r), cs, _) => (Some(r), cs),
        (None, Some(r), Some(cs)) => (Some(r), Some(cs)),
        (None, cs, _) => (None, cs),
    };
    let spec = match (repo, &here, &what) {
        (Some(r), _, _) => Spec::parse(&r)?,
        // A changeset id is roll's name for it: this checkout's repo knows it.
        (None, Some(_), Some(cs)) if cs.starts_with("cs_") => Here::open(c).await?.spec,
        (None, Some(_), _) => {
            let what = what.as_deref().unwrap_or("HEAD");
            if !json_out {
                return passthrough(Path::new("."), &["show", what]);
            }
            let dir = Path::new(".");
            let mut commit = commits(&git_raw(dir, &["show", "--no-patch", COMMIT_FORMAT, what])?).into_iter().next().with_context(|| format!("{what} isn't a commit"))?;
            commit["files"] = name_status(&git_raw(dir, &["show", "--first-parent", "--format=", "--name-status", "-z", what])?).into();
            return pretty(&commit);
        }
        (None, None, _) => bail!("which repository? roll show owner/repo <changeset> (or run it in a checkout)"),
    };
    let changeset = what.context("which changeset? roll show owner/repo <changeset>")?;
    let v = c.get(&format!("{}/changesets/{}", spec.path(), enc(&changeset))).await?;
    if json_out {
        return pretty(&v);
    }
    println!("{}", paint(color(), "1", &format!("changeset {}", s(&v["id"]))));
    println!("git        {}", s(&v["git_commit"]));
    let parents: Vec<String> = v["parents"].as_array().into_iter().flatten().map(short).collect();
    println!("parents    {}", if parents.is_empty() { "-".into() } else { parents.join(" ") });
    println!("generation {}", s(&v["generation"]));
    println!("author     {} <{}>  {}", s(&v["author"]["name"]), s(&v["author"]["email"]), when(&v["author"]["time"]));
    if v["committer"]["name"] != v["author"]["name"] {
        println!("committer  {} <{}>", s(&v["committer"]["name"]), s(&v["committer"]["email"]));
    }
    println!();
    for line in s(&v["message"]).lines() {
        println!("    {line}");
    }
    println!();
    print_files(&v["files"], true);
    Ok(())
}

fn diff(json_out: bool, a: DiffArgs) -> anyhow::Result<()> {
    need_top()?;
    let mut args = vec!["diff"];
    if json_out {
        args.extend(["--name-status", "-z"]);
    }
    args.extend(a.args.iter().map(String::as_str));
    if json_out {
        return pretty(&json!({ "files": name_status(&git_raw(Path::new("."), &args)?) }));
    }
    passthrough(Path::new("."), &args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct T {
        #[command(subcommand)]
        cmd: Verb,
    }

    fn parse(args: &[&str]) -> Verb {
        T::try_parse_from(std::iter::once("roll").chain(args.iter().copied())).unwrap().cmd
    }

    #[test]
    fn args() {
        match parse(&["land", "-R", "acme/api", "--base", "main", "-m", "msg", "a.rs", "src=b.rs", "--delete", "c.rs"]) {
            Verb::Land(LandArgs { repo: Some(repo), edit, target: None, bypass: false, key: None }) => {
                assert_eq!(repo, "acme/api");
                assert_eq!(edit.files, vec!["a.rs", "src=b.rs"]);
                assert_eq!(edit.deletes, vec!["c.rs"]);
                assert_eq!(edit.base.as_deref(), Some("main"));
            }
            _ => panic!("land -R"),
        }
        assert!(matches!(parse(&["land"]), Verb::Land(LandArgs { repo: None, bypass: false, .. })));
        match parse(&["land", "acme/api#3", "--bypass"]) {
            Verb::Land(LandArgs { repo: None, edit, bypass: true, .. }) => assert_eq!(edit.files, vec!["acme/api#3"]),
            _ => panic!("land a change"),
        }
        assert!(matches!(parse(&["commit", "-m", "x", "a.rs", "b.rs"]), Verb::Commit(CommitArgs { paths, .. }) if paths.len() == 2));
        assert!(T::try_parse_from(["roll", "commit"]).is_err(), "a commit has a message");
        assert!(matches!(parse(&["diff", "--staged", "--", "a.rs"]), Verb::Diff(DiffArgs { args }) if args == ["--staged", "--", "a.rs"]));
        assert!(matches!(parse(&["log", "acme/api@main", "src/a.rs", "-n", "5"]), Verb::Log(LogArgs { args, limit: Some(5), .. }) if args.len() == 2));
        assert!(T::try_parse_from(["roll", "change", "create", "a/b", "-t", "t", "--changeset", "cs_1", "x.rs"]).is_err());
        assert!(matches!(parse(&["change", "land", "acme/api#3"]), Verb::Change(Change::Land { bypass: false, .. })));
        assert!(matches!(parse(&["change", "land", "acme/api#3", "--bypass"]), Verb::Change(Change::Land { bypass: true, .. })));
        assert!(matches!(parse(&["change", "enqueue", "acme/api#3", "--urgent"]), Verb::Change(Change::Enqueue { urgent: true, .. })));
        assert!(matches!(parse(&["change", "dequeue", "chg_1"]), Verb::Change(Change::Dequeue { .. })));
        assert!(matches!(parse(&["change", "approve", "chg_1"]), Verb::Change(Change::Approve { .. })));
        assert!(matches!(parse(&["change", "draft", "chg_1"]), Verb::Change(Change::Draft { .. })));
        assert!(matches!(parse(&["change", "ready", "chg_1"]), Verb::Change(Change::Ready { .. })));
        assert!(is_verb("push") && is_verb("change") && !is_verb("code") && !is_verb("logs"));
    }

    /// What `git push --porcelain` and roll's words along with it say about one ref.
    #[test]
    fn push_answers() {
        #[cfg(unix)]
        fn status(code: i32) -> std::process::ExitStatus {
            std::os::unix::process::ExitStatusExt::from_raw(code << 8)
        }
        #[cfg(windows)]
        fn status(code: i32) -> std::process::ExitStatus {
            std::os::windows::process::ExitStatusExt::from_raw(code as u32)
        }
        let out = |code: i32, stdout: &str, stderr: &str| Output { status: status(code), stdout: stdout.into(), stderr: stderr.into() };
        let p = pushed(&out(1, "To http://x/git/a/b.git\n!\tHEAD:refs/land/main\t[remote rejected] (queued as change #12 (position 3))\nDone\n", "remote: main goes through the merge queue        \n"));
        assert!(!p.ok && p.flag == '!');
        assert_eq!(p.reason, "queued as change #12 (position 3)");
        assert_eq!((number_after(&p.reason, "change #"), number_after(&p.reason, "(position ")), (Some(12), Some(3)));
        assert_eq!(p.remote, ["main goes through the merge queue"]);
        let p = pushed(&out(0, "To http://x\n*\tHEAD:refs/land/main\t[new reference]\nDone\n", "remote: landed 1 commit as 0123456789ab on main (rebased onto newer changes; run `git pull --rebase`)\n"));
        assert!(p.ok && p.flag == '*');
        let p = pushed(&out(0, "To http://x\n=\tHEAD:refs/heads/x\t[up to date]\nDone\n", ""));
        assert!(p.ok && p.flag == '=');
        assert!(!pushed(&out(128, "", "fatal: unable to access\n")).ok);
        assert_eq!(number_after("change #7 (open): http://x/changes/7", "change #"), Some(7));
    }

    #[test]
    fn git_output_as_json() {
        let c = commits("abc\u{1f}p1 p2\u{1f}Ada\u{1f}ada@x.dev\u{1f}17\u{1f}Bo\u{1f}bo@x.dev\u{1f}Title\n\nBody\n\u{1e}\ndef\u{1f}\u{1f}A\u{1f}a@x\u{1f}1\u{1f}A\u{1f}a@x\u{1f}m\u{1e}\n");
        assert_eq!(c.len(), 2);
        assert_eq!(c[0]["parents"], json!(["p1", "p2"]));
        assert_eq!(c[0]["message"], "Title\n\nBody");
        assert_eq!(c[1]["git_commit"], "def");
        let f = name_status("M\0a.rs\0R100\0old.rs\0new.rs\0A\0b.rs\0");
        assert_eq!(f[1], json!({ "path": "new.rs", "change": "renamed", "old_path": "old.rs" }));
        assert_eq!((f[0]["change"].as_str(), f[2]["change"].as_str()), (Some("modified"), Some("added")));
    }
}
