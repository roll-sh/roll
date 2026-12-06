//! `roll ci runner up` and `status`: this machine as one of an owner's CI runners
//! (docs/code/ci-runners.md; the runner itself is `crates/ci-runner`).
//!
//! The token comes from `--token-file` (one line, a file only the runner's user reads) or
//! `ROLL_CI_RUNNER_TOKEN`; it never reaches `docker` or a job. The runner needs the Docker CLI
//! and a daemon its user may use (the `docker` group, or rootless Docker), never root. On Windows
//! it says to run it in WSL or on a Linux machine: its jobs are Linux containers driven through
//! paths and signals this build doesn't have there.
//!
//! `ROLL_CI_RUNNER_FAKE=1` is for tests only: nothing runs (`ci_runner::Engine::Fake`).

use clap::Args;
use std::path::PathBuf;

#[derive(Args)]
pub struct TokenArgs {
    /// The runner's token (`rlci_…`): prefer --token-file, which keeps it out of `ps`.
    #[arg(long, env = "ROLL_CI_RUNNER_TOKEN", hide_env_values = true, value_name = "rlci_…")]
    token: Option<String>,
    /// A file holding the runner's token (what `roll ci runner add` printed).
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

impl TokenArgs {
    fn token(&self) -> anyhow::Result<String> {
        let t = match (&self.token_file, &self.token) {
            (Some(f), _) => std::fs::read_to_string(f).map_err(|e| anyhow::anyhow!("reading {}: {e}", f.display()))?,
            (None, Some(t)) => t.clone(),
            (None, None) => anyhow::bail!("no runner token: --token-file <file> (what `roll ci runner add` printed), or ROLL_CI_RUNNER_TOKEN"),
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
