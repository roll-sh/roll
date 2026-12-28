//! `roll sandbox …`: machines roll runs for agents, from a terminal (docs/code/agents.md, "Running
//! commands"). `run` is the one-time kind: a new sandbox, this folder sent to it, one command, the
//! results fetched, and the sandbox deleted. The rest makes, uses and removes one that stays.
//!
//! Everything goes through `/v1/code/agents/{owner}/sandboxes…`. A command goes on whether or not
//! anyone reads it, and its output is read by offset, so a connection that breaks loses nothing.

use crate::apps::{secret_env_file, walk};
use crate::login::RollAuth as _;
use crate::{Api, ApiStatus, s, unreachable};
use anyhow::{Context, bail};
use base64::Engine;
use clap::Subcommand;
use reqwest::{Method, StatusCode};
use serde_json::{Map, Value, json};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a new sandbox has to come up.
const UP: Duration = Duration::from_secs(300);
/// How long roll may not answer before a command that's being followed is given up on.
const PATIENCE: Duration = Duration::from_secs(180);
/// How long one read waits for something new.
const WAIT_S: u32 = 20;
/// Output `--json` answers, from the end.
const JSON_TAIL: usize = 256 << 10;
/// What a sandbox made by `create` is given to live, unused.
const DELETE_AFTER: &str = "3d";
/// Idle minutes after which a `--temporary` one is deleted.
const TEMPORARY: u64 = 30;

/// What an agent that only has the command line needs to know.
pub const HELP: &str = "\
Once: `roll sandbox run --get dist -- npm run build` makes a sandbox, sends this folder, runs the
command, brings the results back and deletes the sandbox.
A whole task: make one with `create`, use it with `run --in` and `exec`, then `rm` it.
For one sitting: `create --temporary` makes one that's deleted after 30 idle minutes.
Any other sleeps when nothing goes on and is deleted after 3 days without use (--keep: never), but it
costs money while it's awake: delete yours as soon as its work is done.";

#[derive(clap::Args)]
pub struct Sandbox {
    /// Whose sandboxes (your name or an organization's). Needed only when you have several.
    #[arg(long, env = "ROLL_OWNER", global = true)]
    owner: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run one command on a new sandbox with this folder on it, then delete the sandbox:
    /// `roll sandbox run --get dist -- npm run build`.
    ///
    /// The exit code is the command's (124: it ran past --timeout). When it fails, the sandbox stays
    /// asleep for an hour so you can look inside.
    Run {
        /// The folder to send. What .gitignore, .dockerignore and .rollignore leave out, .git, and .env files stay here.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Send no folder.
        #[arg(long, conflicts_with_all = ["dir", "get"])]
        no_files: bool,
        /// A file or folder to bring back, from the folder it ran in; again for more.
        #[arg(long, value_name = "PATH")]
        get: Vec<String>,
        /// Its size (`roll sandbox sizes`). Default: the first.
        #[arg(long)]
        size: Option<String>,
        /// Use this sandbox (name or id) instead of a new one, and leave it be: what an earlier run installed is still there.
        #[arg(long = "in", value_name = "SANDBOX", conflicts_with = "size")]
        within: Option<String>,
        /// Delete the new sandbox even when the command fails.
        #[arg(long, conflicts_with = "within")]
        rm: bool,
        #[command(flatten)]
        how: How,
        /// The command, after `--`. One argument is a shell line; several are run as they are.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Make a sandbox that stays until nobody has used it for 3 days (--temporary: 30 idle minutes; --keep: for good).
    Create {
        name: Option<String>,
        #[arg(long)]
        size: Option<String>,
        /// Delete it once nobody has used it this long: `12h`, `3d`.
        #[arg(long, default_value = DELETE_AFTER, conflicts_with = "keep")]
        delete_after: String,
        /// Delete it once nothing has gone on there for 30 minutes (or --sleep-after), instead of putting it to sleep.
        #[arg(long, conflicts_with_all = ["keep", "delete_after"])]
        temporary: bool,
        /// Keep it until someone deletes it.
        #[arg(long)]
        keep: bool,
        /// Put it to sleep after this long with nothing going on: `10m`, `2h` (at most a day). Asleep it costs next to nothing and wakes by itself.
        #[arg(long)]
        sleep_after: Option<String>,
    },
    /// Run a command on a sandbox: its output here, its exit code this one's.
    Exec {
        sandbox: String,
        /// The folder to run in (default: the home).
        #[arg(long)]
        cwd: Option<String>,
        /// Start it and return: `roll sandbox logs` follows it.
        #[arg(long, short)]
        detach: bool,
        #[command(flatten)]
        how: How,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// List the sandboxes.
    #[command(alias = "list")]
    Ls,
    /// The sizes there are, with their prices.
    Sizes,
    /// The commands run on a sandbox, newest first.
    Runs { sandbox: String },
    /// A command's output so far (-f: follow it to its end).
    Logs {
        sandbox: String,
        /// Which one (srn_…). Default: the newest.
        run: Option<String>,
        #[arg(long, short)]
        follow: bool,
    },
    /// Stop a command, and what it started.
    Kill { sandbox: String, run: String },
    /// Copy a file or folder into a folder there or here: `cp ./data box:~/app`, `cp box:~/app/dist .`.
    Cp { from: String, to: String },
    /// Put a sandbox to rest now: what runs on it ends, its files stay, and the next command starts it.
    Stop { sandbox: String },
    /// Start a stopped sandbox.
    Start { sandbox: String },
    /// Move a sandbox to roll's newest version: its files stay, what runs on it ends.
    Update { sandbox: String },
    /// Keep a temporary sandbox until someone deletes it.
    Keep { sandbox: String },
    /// Delete sandboxes with everything on them.
    #[command(alias = "delete")]
    Rm {
        #[arg(required = true)]
        sandboxes: Vec<String>,
    },
}

#[derive(clap::Args)]
struct How {
    /// A variable for the command: `NAME` takes its value from here (for a secret, so it isn't on a command line), `NAME=value` sets it. Again for more.
    #[arg(long = "env", short = 'e', value_name = "NAME[=value]")]
    env: Vec<String>,
    /// Stop it after this long: `90s`, `20m`, `3h` (at most 24h).
    #[arg(long, default_value = "1h")]
    timeout: String,
}

/// `90s`, `20m`, `3h` or `7d`, in seconds.
fn seconds(t: &str) -> anyhow::Result<u64> {
    let t = t.trim();
    let (n, unit) = t.split_at(t.len() - t.chars().last().map_or(0, char::len_utf8));
    let unit = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => bail!("{t:?}: say `90s`, `20m`, `3h` or `7d`"),
    };
    n.parse::<u64>().ok().filter(|n| *n > 0).and_then(|n| n.checked_mul(unit)).with_context(|| format!("{t:?}: say `90s`, `20m`, `3h` or `7d`"))
}

/// The command line the sandbox's shell runs: one argument as it is, several quoted.
fn line(command: &[String]) -> String {
    let plain = |a: &str| !a.is_empty() && a.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:=@%+,".contains(&b));
    match command {
        [one] => one.clone(),
        many => many.iter().map(|a| if plain(a) { a.clone() } else { format!("'{}'", a.replace('\'', r"'\''")) }).collect::<Vec<_>>().join(" "),
    }
}

impl How {
    /// The body of `POST …/runs`, with an id of its own, so sending it twice runs it once.
    fn ask(&self, command: &[String], cwd: Option<&str>) -> anyhow::Result<Value> {
        let mut env = Map::new();
        for e in &self.env {
            let (name, value) = match e.split_once('=') {
                Some((n, v)) => (n, v.to_string()),
                None => (e.as_str(), std::env::var(e).with_context(|| format!("--env {e}: it isn't set here"))?),
            };
            env.insert(name.to_string(), json!(value));
        }
        let mut id = [0u8; 12];
        roll_crypto::random(&mut id);
        let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
        Ok(json!({ "id": format!("srn_{id}"), "command": line(command), "cwd": cwd, "env": env, "timeout_s": seconds(&self.timeout)? }))
    }
}

/// `sandbox:path`, or a path here.
fn side(s: &str) -> (Option<&str>, &str) {
    match s.split_once(':') {
        // `C:\x` and `./a:b` are here.
        Some((b, p)) if !b.contains(['/', '\\']) && !b.is_empty() && !(cfg!(windows) && b.len() == 1) => (Some(b), p),
        _ => (None, s),
    }
}

/// Its last part: what a file or folder is called.
fn called(path: &Path) -> anyhow::Result<String> {
    let full = std::fs::canonicalize(path).with_context(|| path.display().to_string())?;
    Ok(full.file_name().with_context(|| format!("{}: name a file or a folder", path.display()))?.to_string_lossy().into_owned())
}

/// `dir` as a gzipped tar of what's in it (`whole`: with its own name around it, and nothing left
/// out), and the .env files that stayed here.
fn pack(path: &Path, whole: bool) -> anyhow::Result<(std::fs::File, Vec<String>)> {
    let mut kept = Vec::new();
    let mut t = tar::Builder::new(flate2::write::GzEncoder::new(tempfile::tempfile()?, flate2::Compression::fast()));
    t.follow_symlinks(false);
    if whole {
        let name = called(path)?;
        match std::fs::metadata(path)?.is_dir() {
            true => t.append_dir_all(name, path)?,
            false => t.append_file(name, &mut std::fs::File::open(path)?)?,
        }
    } else {
        for e in walk(path) {
            let e = e?;
            let rel = e.path().strip_prefix(path).unwrap_or(e.path());
            if rel.as_os_str().is_empty() {
                continue;
            }
            if secret_env_file(&e.file_name().to_string_lossy()) {
                kept.push(rel.display().to_string());
                continue;
            }
            // Sockets and the like stay.
            if e.file_type().is_some_and(|t| t.is_dir() || t.is_file() || t.is_symlink()) {
                t.append_path_with_name(e.path(), rel).with_context(|| rel.display().to_string())?;
            }
        }
    }
    let mut f = t.into_inner()?.finish()?;
    std::io::Seek::rewind(&mut f)?;
    Ok((f, kept))
}

/// Puts what `packed` holds in `into`: one file or folder, under its own name. A sandbox runs
/// anything, so nothing else that's in there, and nothing that would land elsewhere, is taken.
fn unpack(packed: std::fs::File, name: &str, into: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(into).with_context(|| into.display().to_string())?;
    let staged = tempfile::Builder::new().prefix(".roll-").tempdir_in(into)?;
    let mut t = tar::Archive::new(flate2::read::GzDecoder::new(packed));
    for e in t.entries()? {
        let mut e = e.context("the files didn't all arrive")?;
        let path = e.path()?.into_owned();
        let first = path.components().find(|c| !matches!(c, Component::CurDir));
        let kind = e.header().entry_type();
        if first == Some(Component::Normal(name.as_ref())) && (kind.is_file() || kind.is_dir() || kind.is_symlink() || kind.is_hard_link()) {
            // Refuses a path or a link that leaves the folder.
            e.unpack_in(staged.path()).with_context(|| path.display().to_string())?;
        }
    }
    let to = into.join(name);
    merge(&staged.path().join(name), &to, true)?;
    Ok(to)
}

/// Moves `from` over `to`: folders into folders, files over files. A link that's there already is
/// replaced, never written through, but for the one the person named (`top`).
fn merge(from: &Path, to: &Path, top: bool) -> anyhow::Result<()> {
    let is_dir = std::fs::symlink_metadata(from).context("nothing came back")?.is_dir();
    let there = std::fs::symlink_metadata(to).ok();
    let there_dir = there.as_ref().is_some_and(|m| m.is_dir()) || (top && to.is_dir());
    if !is_dir || !there_dir {
        if there_dir {
            bail!("{} is a folder here and a file there", to.display());
        }
        if there.is_some() {
            std::fs::remove_file(to)?;
        }
        return std::fs::rename(from, to).with_context(|| to.display().to_string());
    }
    for e in std::fs::read_dir(from)? {
        let e = e?;
        merge(&e.path(), &to.join(e.file_name()), false)?;
    }
    Ok(())
}

fn when(ms: i64) -> String {
    let left = chrono::DateTime::from_timestamp_millis(ms).map(|t| t - chrono::Utc::now()).unwrap_or_default();
    format!("in {}", crate::human_left(left))
}

/// Whether to ask again: nothing answered, or roll is busy or moving.
fn passing(e: &anyhow::Error) -> bool {
    match ApiStatus::status_of(e) {
        None => true,
        Some(s) => matches!(s, StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT | StatusCode::TOO_MANY_REQUESTS),
    }
}

struct Boxes<'a> {
    api: &'a Api,
    /// `/v1/code/agents/{owner}`.
    root: String,
}

impl Boxes<'_> {
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
        self.api.call(method, &format!("{}{path}", self.root), body).await
    }

    /// [`Self::call`], again while roll doesn't answer. Only for what may be asked twice.
    async fn sure(&self, method: Method, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
        let since = Instant::now();
        let mut wait = Duration::from_millis(500);
        loop {
            match self.call(method.clone(), path, body.clone()).await {
                Err(e) if passing(&e) && since.elapsed() < PATIENCE => tokio::time::sleep(wait).await,
                r => return r,
            }
            wait = (wait * 2).min(Duration::from_secs(10));
        }
    }

    async fn all(&self) -> anyhow::Result<Value> {
        self.sure(Method::GET, "/sandboxes", None).await
    }

    /// The sandbox called `which`, or with that id.
    async fn find(&self, which: &str) -> anyhow::Result<Value> {
        let all = self.all().await?;
        let mut found = all["sandboxes"].as_array().into_iter().flatten().filter(|b| b["id"] == which || b["name"] == which);
        let one = found.next().with_context(|| format!("no sandbox {which:?} (`roll sandbox ls`)"))?;
        if found.next().is_some() {
            bail!("several sandboxes are called {which:?}: use its id");
        }
        Ok(one.clone())
    }

    /// Makes one and waits until it's up.
    async fn create(&self, body: Value) -> anyhow::Result<Value> {
        let made = self.call(Method::POST, "/sandboxes", Some(body)).await?["sandbox"].clone();
        let id = s(&made["id"]);
        let since = Instant::now();
        loop {
            let b = self.find(&id).await?;
            match b["status"].as_str() {
                Some("running") => return Ok(b),
                Some("failed") => {
                    let _ = self.call(Method::DELETE, &format!("/sandboxes/{id}"), None).await;
                    bail!("the sandbox didn't start: {}", s(&b["error"]));
                }
                _ if since.elapsed() > UP => bail!("the sandbox {id} is still starting after {} minutes: look with `roll sandbox ls`", UP.as_secs() / 60),
                _ => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
    }

    /// Unpacks a gzipped tar in the sandbox's folder `into`.
    async fn send(&self, id: &str, into: &str, packed: std::fs::File) -> anyhow::Result<()> {
        let len = packed.metadata()?.len();
        let path = format!("{}/sandboxes/{id}/files?path={}", self.root, urlencoding::encode(into));
        let since = Instant::now();
        loop {
            let mut f = packed.try_clone()?;
            std::io::Seek::rewind(&mut f)?;
            let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(tokio::fs::File::from_std(f)));
            let mut req = self.api.http.put(format!("{}{path}", self.api.base)).header("content-type", "application/gzip").header("content-length", len).body(body);
            if let Some(k) = &self.api.bearer().await? {
                req = req.roll_auth(k);
            }
            match self.done(req).await {
                Err(e) if passing(&e) && since.elapsed() < PATIENCE => tokio::time::sleep(Duration::from_secs(2)).await,
                r => return r.map(|_| ()),
            }
        }
    }

    async fn done(&self, req: reqwest::RequestBuilder) -> anyhow::Result<reqwest::Response> {
        let res = req.send().await.with_context(|| unreachable(&self.api.base))?;
        crate::refuse_redirect(&self.api.base, &res)?;
        let status = res.status();
        if !status.is_success() {
            let v: Value = res.json().await.unwrap_or(Value::Null);
            let message = v["error"].as_str().map_or_else(|| status.to_string(), str::to_string);
            return Err(ApiStatus { status, message, code: v["code"].as_str().map(str::to_string) }.into());
        }
        Ok(res)
    }

    /// Brings the sandbox's `path` into the folder `into` here.
    async fn fetch(&self, id: &str, path: &str, into: &Path) -> anyhow::Result<PathBuf> {
        let name = path.trim_end_matches('/').rsplit('/').next().filter(|n| !["", ".", "..", "~"].contains(n)).with_context(|| format!("{path:?}: name a file or a folder"))?;
        let mut req = self.api.http.get(format!("{}{}/sandboxes/{id}/files?path={}", self.api.base, self.root, urlencoding::encode(path)));
        if let Some(k) = &self.api.bearer().await? {
            req = req.roll_auth(k);
        }
        let mut res = self.done(req).await?;
        let mut packed = tempfile::tempfile()?;
        while let Some(c) = res.chunk().await.with_context(|| format!("{path} broke off on its way here"))? {
            packed.write_all(&c)?;
        }
        std::io::Seek::rewind(&mut packed)?;
        unpack(packed, name, into)
    }

    /// Follows a run from `after`: its output here as it comes, and the run once it ended.
    async fn follow(&self, id: &str, run: &str, mut after: u64, to_end: bool) -> anyhow::Result<Value> {
        let b64 = base64::engine::general_purpose::STANDARD;
        loop {
            let wait = if to_end { WAIT_S } else { 0 };
            let r = self.sure(Method::GET, &format!("/sandboxes/{id}/runs/{run}?after={after}&wait_s={wait}&base64=true"), None).await?;
            if let Some(n) = r["skipped"].as_u64().filter(|n| *n > 0) {
                eprintln!("[{n} bytes of older output are gone]");
            }
            for o in r["output"].as_array().into_iter().flatten() {
                let bytes = b64.decode(o["data"].as_str().unwrap_or_default())?;
                if o["stream"] == "stderr" {
                    std::io::stderr().write_all(&bytes)?;
                } else {
                    std::io::stdout().write_all(&bytes)?;
                }
            }
            std::io::stdout().flush()?;
            after = r["next"].as_u64().unwrap_or(after);
            if r["more"] != true && (!to_end || r["run"]["status"] != "running") {
                return Ok(r["run"].clone());
            }
        }
    }

    /// Runs `ask` on the sandbox to its end. Ctrl-C stops it there too (`None`). `quiet`: its
    /// output is in the answer instead of here.
    async fn exec(&self, id: &str, ask: Value, quiet: bool) -> anyhow::Result<Option<Value>> {
        let run = s(&ask["id"]);
        let go = async {
            self.sure(Method::POST, &format!("/sandboxes/{id}/runs"), Some(ask)).await?;
            if !quiet {
                return self.follow(id, &run, 0, true).await;
            }
            loop {
                let r = self.sure(Method::GET, &format!("/sandboxes/{id}/runs/{run}?until=end&wait_s={WAIT_S}&tail={JSON_TAIL}"), None).await?;
                if r["run"]["status"] != "running" {
                    let mut done = r["run"].clone();
                    for stream in ["stdout", "stderr"] {
                        done[stream] = json!(r["output"].as_array().into_iter().flatten().filter(|o| o["stream"] == stream).filter_map(|o| o["text"].as_str()).collect::<String>());
                    }
                    done["skipped"] = json!(r["skipped"].as_u64().unwrap_or(0));
                    return Ok(done);
                }
            }
        };
        tokio::select! {
            r = go => r.map(Some),
            _ = tokio::signal::ctrl_c() => {
                eprintln!("stopping it on the sandbox…");
                let _ = self.call(Method::POST, &format!("/sandboxes/{id}/runs/{run}/stop"), None).await;
                Ok(None)
            }
        }
    }

    async fn delete(&self, id: &str) -> anyhow::Result<()> {
        self.sure(Method::DELETE, &format!("/sandboxes/{id}"), None).await.map(|_| ())
    }
}

/// How a run ended, in words, when it isn't by itself with 0.
fn ended(run: &Value, timeout: &str) -> Option<String> {
    match (run["status"].as_str(), run["exit_code"].as_i64()) {
        (Some("timed_out"), _) => Some(format!("it was stopped after {timeout}, its time limit (--timeout)")),
        (Some("stopped"), _) => Some("someone stopped it".into()),
        (_, Some(0)) => None,
        (_, Some(137)) => Some("it was killed (137): most often it ran out of memory, so try a larger --size".into()),
        (_, code) => Some(format!("it failed with exit code {}", code.unwrap_or(-1))),
    }
}

fn exit(code: i64) -> ! {
    let _ = std::io::stdout().flush();
    std::process::exit(i32::try_from(code).unwrap_or(1))
}

/// Whose sandboxes: the one asked for, else the only owner there is.
async fn owner(api: &Api, asked: Option<String>) -> anyhow::Result<String> {
    if let Some(o) = asked.filter(|o| !o.trim().is_empty()) {
        return Ok(o);
    }
    let all = api.get("/v1/code/owners").await?;
    let names: Vec<&str> = all.as_array().into_iter().flatten().filter_map(|o| o["name"].as_str()).collect();
    match names[..] {
        [one] => Ok(one.to_string()),
        [] => bail!("there's no one here to have sandboxes: sign in with `roll login`"),
        _ => bail!("say whose sandbox with --owner (or ROLL_OWNER): {}", names.join(", ")),
    }
}

pub async fn run(api: &Api, json_out: bool, a: Sandbox) -> anyhow::Result<()> {
    let b = Boxes { api, root: format!("/v1/code/agents/{}", urlencoding::encode(&owner(api, a.owner).await?)) };
    let show = |v: &Value| -> anyhow::Result<()> {
        println!("{}", serde_json::to_string_pretty(v)?);
        Ok(())
    };
    match a.cmd {
        Cmd::Run { dir, no_files, get, size, within, rm, how, command } => {
            // Everything that can be wrong here is, before a sandbox is made.
            let packed = match no_files {
                true => None,
                false => {
                    let (f, kept) = pack(&dir, false)?;
                    if !kept.is_empty() {
                        eprintln!("not sent: {} (give the command what it needs with --env NAME)", kept.join(", "));
                    }
                    Some((f, format!("~/{}", called(&dir)?)))
                }
            };
            let ask = how.ask(&command, packed.as_ref().map(|(_, at)| at.as_str()))?;
            let (made, new) = match &within {
                Some(w) => (b.find(w).await?, false),
                None => {
                    let mut name = [0u8; 3];
                    roll_crypto::random(&mut name);
                    eprintln!("starting a sandbox…");
                    let mut body = json!({ "name": format!("run-{:02x}{:02x}{:02x}", name[0], name[1], name[2]), "temporary": { "idle_hours": 1 }, "idle_minutes": 5 });
                    if let Some(size) = &size {
                        body["size"] = json!(size);
                    }
                    let made = tokio::select! {
                        r = b.create(body) => r?,
                        _ = tokio::signal::ctrl_c() => bail!("stopped while the sandbox was starting: it deletes itself in an hour (`roll sandbox ls`)"),
                    };
                    (made, true)
                }
            };
            let (id, name) = (s(&made["id"]), s(&made["name"]));
            let work = async {
                if let Some((f, at)) = packed {
                    eprintln!("sending {} ({} packed) to {name}…", dir.display(), crate::bytes(f.metadata()?.len() as f64));
                    b.send(&id, &at, f).await?;
                }
                let Some(run) = b.exec(&id, ask, json_out).await? else { return Ok(None) };
                let ok = run["exit_code"] == 0;
                for g in &get {
                    let from = if g.starts_with(['/', '~']) { g.clone() } else { format!("{}/{g}", s(&run["cwd"])) };
                    // Beside where it was: `--get packages/app/dist` lands in `packages/app` here.
                    let inside = Path::new(g).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
                    let into = if inside { dir.join(Path::new(g).parent().unwrap_or(Path::new(""))) } else { dir.clone() };
                    match b.fetch(&id, &from, &into).await {
                        Ok(at) => eprintln!("brought back {}", at.display()),
                        // A build that failed often has nothing to show.
                        Err(e) if !ok => eprintln!("{g} didn't come back: {e:#}"),
                        Err(e) => return Err(e.context(format!("bringing back {g}"))),
                    }
                }
                anyhow::Ok(Some(run))
            }
            .await;
            let failed = matches!(&work, Ok(Some(r)) if r["exit_code"] != 0);
            if let Ok(Some(r)) = &work
                && let Some(why) = ended(r, &how.timeout)
            {
                eprintln!("{why}");
            }
            if new && failed && !rm {
                // Its files are worth a look, its hours aren't.
                let _ = b.call(Method::POST, &format!("/sandboxes/{id}/stop"), None).await;
                eprintln!("{name} is kept for an hour with everything on it: `roll sandbox exec {name} -- <command>` looks inside, `roll sandbox rm {name}` deletes it now");
            } else if new && let Err(e) = b.delete(&id).await {
                eprintln!("{name} couldn't be deleted now ({e:#}): it deletes itself in an hour");
            }
            let Some(mut run) = work? else { exit(130) };
            if json_out {
                run["sandbox"] = json!({ "id": id, "name": name, "kept": !new || (failed && !rm) });
                show(&run)?;
            }
            exit(run["exit_code"].as_i64().unwrap_or(1))
        }
        Cmd::Create { name, size, delete_after, temporary, keep, sleep_after } => {
            let mut body = Map::new();
            for (k, v) in [("name", name), ("size", size)] {
                if let Some(v) = v {
                    body.insert(k.into(), json!(v));
                }
            }
            let idle = sleep_after.map(|t| anyhow::Ok(seconds(&t)?.div_ceil(60))).transpose()?;
            if temporary {
                body.insert("temporary".into(), json!({ "idle_minutes": idle.unwrap_or(TEMPORARY) }));
            } else {
                if !keep {
                    body.insert("temporary".into(), json!({ "idle_hours": seconds(&delete_after)?.div_ceil(3600) }));
                }
                if let Some(m) = idle {
                    body.insert("idle_minutes".into(), json!(m));
                }
            }
            let made = b.create(Value::Object(body)).await?;
            if json_out {
                return show(&made);
            }
            let (name, id) = (s(&made["name"]), s(&made["id"]));
            println!("{name} is up ({id})");
            if temporary {
                println!("it's deleted after {} idle minutes (`roll sandbox keep {name}` keeps it); `roll sandbox rm {name}` when you're done", idle.unwrap_or(TEMPORARY));
                return Ok(());
            }
            if let Some(m) = made["idle_minutes"].as_u64() {
                println!("it sleeps after {m} minutes with nothing going on, and wakes for the next command");
            }
            match made["expires_at"].as_i64() {
                Some(_) => println!("it's deleted once nobody has used it for {delete_after} (`roll sandbox keep {name}` keeps it); `roll sandbox rm {name}` when you're done"),
                None => println!("it stays until you delete it: `roll sandbox rm {name}`"),
            }
            Ok(())
        }
        Cmd::Exec { sandbox, cwd, detach, how, command } => {
            let id = s(&b.find(&sandbox).await?["id"]);
            let ask = how.ask(&command, cwd.as_deref())?;
            if detach {
                let run = b.sure(Method::POST, &format!("/sandboxes/{id}/runs"), Some(ask)).await?;
                if json_out {
                    return show(&run);
                }
                println!("{}", s(&run["id"]));
                eprintln!("`roll sandbox logs -f {sandbox} {}` follows it", s(&run["id"]));
                return Ok(());
            }
            let Some(run) = b.exec(&id, ask, json_out).await? else { exit(130) };
            if json_out {
                show(&run)?;
            } else if let Some(why) = ended(&run, &how.timeout).filter(|_| run["status"] != "exited" || run["exit_code"] == 137) {
                eprintln!("{why}");
            }
            exit(run["exit_code"].as_i64().unwrap_or(1))
        }
        Cmd::Ls => {
            let all = b.all().await?;
            if json_out {
                return show(&all["sandboxes"]);
            }
            for x in all["sandboxes"].as_array().into_iter().flatten() {
                let goes = x["expires_at"].as_i64().map_or("kept".into(), |at| format!("deleted {} unless it's used", when(at)));
                println!("{}  {:<20} {:<9} {:<10} {goes}", s(&x["id"]), s(&x["name"]), s(&x["status"]), s(&x["size"]["name"]));
            }
            Ok(())
        }
        Cmd::Sizes => {
            let all = b.all().await?;
            if json_out {
                return show(&all["sizes"]);
            }
            for x in all["sizes"].as_array().into_iter().flatten() {
                println!("{:<10} {:>3} vCPU {:>4} GB memory {:>5} GB disk   ${}/hour running", s(&x["name"]), s(&x["cpu"]), s(&x["memory_gb"]), s(&x["disk_gb"]), s(&x["hourly"]["running"]["price_usd"]));
            }
            Ok(())
        }
        Cmd::Runs { sandbox } => {
            let id = s(&b.find(&sandbox).await?["id"]);
            let all = b.sure(Method::GET, &format!("/sandboxes/{id}/runs"), None).await?;
            if json_out {
                return show(&all["runs"]);
            }
            for r in all["runs"].as_array().into_iter().flatten() {
                let how = r["exit_code"].as_i64().map(|c| format!(" ({c})")).unwrap_or_default();
                let command: String = s(&r["command"]).lines().next().unwrap_or_default().chars().take(100).collect();
                println!("{}  {:<16} {command}", s(&r["id"]), format!("{}{how}", s(&r["status"])));
            }
            Ok(())
        }
        Cmd::Logs { sandbox, run, follow } => {
            let id = s(&b.find(&sandbox).await?["id"]);
            let run = match run {
                Some(r) => r,
                None => {
                    let all = b.sure(Method::GET, &format!("/sandboxes/{id}/runs"), None).await?;
                    s(all["runs"].get(0).map(|r| &r["id"]).with_context(|| format!("nothing has run on {sandbox} since it started"))?)
                }
            };
            if json_out {
                return show(&b.sure(Method::GET, &format!("/sandboxes/{id}/runs/{run}?tail={JSON_TAIL}"), None).await?);
            }
            b.follow(&id, &run, 0, follow).await.map(|_| ())
        }
        Cmd::Kill { sandbox, run } => {
            let id = s(&b.find(&sandbox).await?["id"]);
            let r = b.sure(Method::POST, &format!("/sandboxes/{id}/runs/{run}/stop"), None).await?;
            if json_out {
                return show(&r);
            }
            println!("{run}: {}", s(&r["status"]));
            Ok(())
        }
        Cmd::Cp { from, to } => match (side(&from), side(&to)) {
            ((None, here), (Some(name), there)) => {
                let id = s(&b.find(name).await?["id"]);
                let (f, _) = pack(Path::new(here), true)?;
                b.send(&id, if there.is_empty() { "~" } else { there }, f).await
            }
            ((Some(name), there), (None, here)) => {
                let id = s(&b.find(name).await?["id"]);
                let at = b.fetch(&id, there, Path::new(here)).await?;
                eprintln!("{}", at.display());
                Ok(())
            }
            _ => bail!("one side is the sandbox's, as `name:path` (roll sandbox cp ./data box:~/app)"),
        },
        Cmd::Stop { sandbox } => state(&b, &sandbox, "stop", json_out).await,
        Cmd::Start { sandbox } => state(&b, &sandbox, "start", json_out).await,
        Cmd::Update { sandbox } => {
            let id = s(&b.find(&sandbox).await?["id"]);
            let v = b.sure(Method::POST, &format!("/sandboxes/{id}/update"), None).await?;
            if json_out {
                return show(&v);
            }
            println!("{sandbox} is on roll's newest version, its files are as they were");
            Ok(())
        }
        Cmd::Keep { sandbox } => {
            let x = b.find(&sandbox).await?;
            b.sure(Method::PATCH, &format!("/machines/{}", s(&x["machine"])), Some(json!({ "temporary": null }))).await?;
            println!("{sandbox} stays until you delete it");
            Ok(())
        }
        Cmd::Rm { sandboxes } => {
            for x in sandboxes {
                let id = s(&b.find(&x).await?["id"]);
                b.delete(&id).await?;
                println!("deleted {x}");
            }
            Ok(())
        }
    }
}

async fn state(b: &Boxes<'_>, sandbox: &str, to: &str, json_out: bool) -> anyhow::Result<()> {
    let id = s(&b.find(sandbox).await?["id"]);
    let v = b.sure(Method::POST, &format!("/sandboxes/{id}/{to}"), None).await?;
    match json_out {
        true => println!("{}", serde_json::to_string_pretty(&v)?),
        false => println!("{sandbox}: {}", s(&v["status"])),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_line_keeps_its_arguments() {
        let words = |w: &[&str]| line(&w.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(words(&["npm ci && npm test"]), "npm ci && npm test");
        assert_eq!(words(&["echo", "it's here", "$HOME", "--a=b"]), r"echo 'it'\''s here' '$HOME' --a=b");
        assert_eq!((seconds("90s").unwrap(), seconds("2h").unwrap(), seconds("7d").unwrap()), (90, 7200, 604_800));
        for bad in ["", "5", "h", "0m", "1é"] {
            assert!(seconds(bad).is_err(), "{bad}");
        }
        assert_eq!((side("box:~/a"), side("./a:b"), side("dist")), ((Some("box"), "~/a"), (None, "./a:b"), (None, "dist")));
    }

    /// What a sandbox answers is unpacked under the name asked for and nowhere else.
    #[test]
    fn only_what_was_asked_for_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = tar::Builder::new(flate2::write::GzEncoder::new(tempfile::tempfile().unwrap(), flate2::Compression::fast()));
        let mut put = |path: &str, bytes: &[u8]| {
            let mut h = tar::Header::new_gnu();
            h.set_size(bytes.len() as u64);
            h.set_mode(0o644);
            t.append_data(&mut h, path, bytes).unwrap();
        };
        put("./dist/a.js", b"new");
        put("./dist/sub/b.js", b"b");
        put("./.git/hooks/pre-commit", b"bad");
        let mut f = t.into_inner().unwrap().finish().unwrap();
        std::io::Seek::rewind(&mut f).unwrap();
        std::fs::create_dir(dir.path().join("dist")).unwrap();
        std::fs::write(dir.path().join("dist/a.js"), "old").unwrap();
        std::fs::write(dir.path().join("dist/mine"), "mine").unwrap();
        unpack(f, "dist", dir.path()).unwrap();
        let read = |p: &str| std::fs::read_to_string(dir.path().join(p)).unwrap();
        assert_eq!((read("dist/a.js").as_str(), read("dist/sub/b.js").as_str(), read("dist/mine").as_str()), ("new", "b", "mine"));
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["dist"]);
    }
}
