//! `roll ci runner login`, `up` and `status`: this machine as one of an owner's CI runners
//! (docs/code/ci-runners.md; the runner itself is `crates/ci-runner`).
//!
//! `login` is a device login, as `roll agent login` is: it prints a code, a person who manages the
//! owner confirms it in the dashboard, and the runner's token goes straight into a new 0600 file
//! (never the terminal), which `up --token-file` reads.
//!
//! The token comes from `--token-file` (one line, a file only the runner's user reads) or the
//! environment (`ROLL_CI_RUNNER_TOKEN`), never a flag (any user sees those in `ps`); it never
//! reaches `docker` or a job. The runner needs the Docker CLI
//! and a daemon its user may use (the `docker` group, or rootless Docker), never root. On Windows
//! it says to run it in WSL or on a Linux machine: its jobs are Linux containers driven through
//! paths and signals this build doesn't have there.
//!
//! `ROLL_CI_RUNNER_FAKE=1` is for tests only: nothing runs (`ci_runner::Engine::Fake`).

use anyhow::Context;
use clap::Args;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Args)]
pub struct TokenArgs {
    /// A file holding the runner's token (what `roll ci runner add` printed); without it, the
    /// token comes from ROLL_CI_RUNNER_TOKEN.
    #[arg(long, value_name = "FILE")]
    token_file: Option<PathBuf>,
}

#[derive(Args)]
#[cfg_attr(not(unix), allow(dead_code))]
pub struct Up {
    #[command(flatten)]
    token: TokenArgs,
    /// Jobs at once (roll leases it at most 16).
    #[arg(long, default_value_t = 2)]
    slots: u32,
    /// Where jobs' trees go while they run (default: ~/.local/state/roll/ci-runner).
    #[arg(long, value_name = "DIR")]
    state: Option<PathBuf>,
}

#[derive(Args)]
pub struct Login {
    /// What to call the runner (default: this machine's hostname): letters, digits, dots, dashes,
    /// underscores. Whoever confirms the code may rename it.
    #[arg(long)]
    name: Option<String>,
    /// A new file for the runner's token, made readable by this user only (default:
    /// ~/.config/roll/ci-runner.token): what `roll ci runner up --token-file` reads.
    #[arg(long, value_name = "FILE")]
    token_file: Option<PathBuf>,
}

/// This machine's name as a runner's: what isn't a letter, digit, dot, dash or underscore becomes a
/// dash.
fn runner_name_of(host: &str) -> String {
    let host = host.trim().trim_end_matches(".local");
    let name: String = host.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).take(64).collect();
    if name.is_empty() { "runner".into() } else { name }
}

async fn post(http: &reqwest::Client, url: &str, body: Value) -> anyhow::Result<Value> {
    let res = http.post(url).json(&body).send().await.with_context(|| format!("can't reach {url}"))?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    anyhow::ensure!(status.is_success(), "{}", v["error"].as_str().map(str::to_string).unwrap_or_else(|| status.to_string()));
    Ok(v)
}

/// A new file holding `token`, readable by this user only: never one that's there already (it may
/// hold another runner's token).
fn write_token(path: &std::path::Path, token: &str) -> anyhow::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(path).with_context(|| format!("making {}", path.display()))?;
    f.write_all(format!("{token}\n").as_bytes())?;
    f.sync_all()?;
    Ok(())
}

/// `roll ci runner login`: a device login for a runner, its token kept in `--token-file`.
pub async fn login(api: &str, json_out: bool, l: Login) -> anyhow::Result<()> {
    let api = api.trim_end_matches('/').to_string();
    let path = match l.token_file {
        Some(p) => p,
        None => std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| anyhow::anyhow!("no HOME: say where the token goes with --token-file"))?.join(".config/roll/ci-runner.token"),
    };
    // Checked before asking for a code; the file is made only with create_new, so a token there
    // is never overwritten either way.
    anyhow::ensure!(!path.exists(), "{} exists already (another runner's token?): remove it, or pass --token-file <a new file>", path.display());
    let host = crate::sys::hostname().unwrap_or_default();
    let name = l.name.unwrap_or_else(|| runner_name_of(&host));
    let http = reqwest::Client::new();
    let about = json!({ "name": name, "hostname": host, "os": std::env::consts::OS });
    let start: agent_proto::DeviceLogin = serde_json::from_value(post(&http, &format!("{api}/v1/code/ci/runners/login"), about).await?)?;
    if json_out {
        // Never the device code: whoever holds it takes the runner's token.
        println!("{}", json!({ "status": "pending", "user_code": start.user_code, "verification_uri": start.verification_uri, "expires_in": start.expires_in }));
    } else {
        println!("To register {name} as a CI runner, open\n\n  {}\n\nand confirm the code {}", start.verification_uri, start.user_code);
    }
    let interval = Duration::from_secs(u64::from(start.interval.clamp(1, 60)));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(u64::from(start.expires_in) + 5);
    loop {
        tokio::time::sleep(interval).await;
        let polled = post(&http, &format!("{api}/v1/code/ci/runners/login/poll"), json!({ "device_code": start.device_code })).await?;
        match serde_json::from_value(polled)? {
            agent_proto::ci::RunnerLoginPoll::Pending if tokio::time::Instant::now() < deadline => continue,
            agent_proto::ci::RunnerLoginPoll::Pending | agent_proto::ci::RunnerLoginPoll::Expired => anyhow::bail!("the code expired before it was confirmed: run `roll ci runner login` again"),
            agent_proto::ci::RunnerLoginPoll::Denied => anyhow::bail!("the login was denied"),
            agent_proto::ci::RunnerLoginPoll::Refused { error } => anyhow::bail!("roll couldn't register the runner: {error}"),
            agent_proto::ci::RunnerLoginPoll::Approved { token, runner, name, owner } => {
                write_token(&path, &token)?;
                let file = path.display().to_string();
                if json_out {
                    println!("{}", json!({ "status": "approved", "runner": runner, "name": name, "owner": owner, "token_file": file }));
                } else {
                    println!("Registered runner {name} ({runner}) of {owner}; its token is in {file}.");
                    println!("Start it: roll ci runner up --token-file {file}");
                    println!("Then enable it for a repository: roll ci runner enable {owner}/<repo> {name}");
                }
                return Ok(());
            }
        }
    }
}

impl TokenArgs {
    fn token(&self) -> anyhow::Result<String> {
        let t = match &self.token_file {
            Some(f) => std::fs::read_to_string(f).map_err(|e| anyhow::anyhow!("reading {}: {e}", f.display()))?,
            None => match std::env::var("ROLL_CI_RUNNER_TOKEN") {
                Ok(t) => t,
                Err(_) => anyhow::bail!("no runner token: --token-file <file> (what `roll ci runner add` printed), or ROLL_CI_RUNNER_TOKEN"),
            },
        };
        let t = t.trim().to_string();
        anyhow::ensure!(t.starts_with("rlci_"), "that isn't a runner token (rlci_…)");
        Ok(t)
    }
}

/// Which runner the token is, as roll answers it.
pub async fn status(api: &str, json_out: bool, t: TokenArgs) -> anyhow::Result<()> {
    let token = t.token()?;
    let r = reqwest::Client::new().get(format!("{}/v1/code/ci/connect", api.trim_end_matches('/'))).bearer_auth(&token).send().await?;
    anyhow::ensure!(r.status() != reqwest::StatusCode::UNAUTHORIZED, "roll refuses this token: the runner was revoked, or never existed");
    anyhow::ensure!(r.status().is_success(), "roll answered {}", r.status());
    let v: serde_json::Value = r.json().await?;
    if json_out {
        println!("{v}");
    } else {
        println!("runner {} ({}) of {}", crate::s(&v["name"]), crate::s(&v["runner"]), crate::s(&v["owner"]));
    }
    Ok(())
}

#[cfg(not(unix))]
pub async fn up(_api: &str, _up: Up) -> anyhow::Result<()> {
    anyhow::bail!("`roll ci runner up` runs on Linux and macOS (or in WSL on Windows), with Docker: run it there")
}

#[cfg(unix)]
pub async fn up(api: &str, up: Up) -> anyhow::Result<()> {
    let token = up.token.token()?;
    let state = match up.state {
        Some(s) => s,
        None => {
            let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| anyhow::anyhow!("no HOME: say where jobs go with --state"))?;
            home.join(".local/state/roll/ci-runner")
        }
    };
    std::fs::create_dir_all(&state)?;
    let engine = if std::env::var("ROLL_CI_RUNNER_FAKE").as_deref() == Ok("1") { ci_runner::Engine::Fake } else { ci_runner::Engine::Docker };
    let cfg = ci_runner::Config { api: api.to_string(), token, slots: up.slots.clamp(1, 16), state, version: env!("CARGO_PKG_VERSION").into(), engine };
    let on = |e: ci_runner::Event| match e {
        ci_runner::Event::Connecting => eprintln!("connecting to roll"),
        ci_runner::Event::Connected { runner, name, owner } => eprintln!("connected: runner {name} ({runner}) of {owner}; waiting for jobs"),
        ci_runner::Event::Disconnected { error, retry } => eprintln!("link down ({error}); trying again in {:.0}s", retry.as_secs_f64()),
        ci_runner::Event::Notice { message } => eprintln!("roll: {message}"),
        ci_runner::Event::Job { repo, check, job, said } => eprintln!("{repo} {check} ({job}): {said}"),
    };
    let stop = async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
        eprintln!("stopping: tearing down the jobs going here (roll runs them again)");
    };
    ci_runner::up(cfg, on, stop).await?;
    Ok(())
}
