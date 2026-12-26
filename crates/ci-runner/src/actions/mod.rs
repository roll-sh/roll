//! The machine of one GitHub Actions job with `runs-on: roll` (docs/code/ci-actions.md): a
//! virtual machine of roll's, booted for the job and gone with it.
//!
//! - It asks roll what to run ([`Task`]) with its own token, and waits until there is something:
//!   it may have booted before the job existed.
//! - It starts GitHub's own runner with that, as the image's `runner` user, for exactly one job.
//! - Beside it, [`proxy`] stands where the job looks for GitHub's results service: the cache's
//!   calls go to roll, their bytes straight to the object store ([`cache`]), and everything else
//!   to GitHub as it came. roll never sees the job's GitHub token.
//!
//! The job is root on its machine if it wants to be. All it can find there is its own: a runner
//! config GitHub takes once, and a token that reaches the cache as this job may, and nothing else.

mod cache;
mod proxy;

use anyhow::Context;
use serde::Deserialize;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

/// GitHub's results service, where the runner would send a job.
const GITHUB_RESULTS: &str = "https://results-receiver.actions.githubusercontent.com";

#[derive(Clone)]
pub struct Config {
    /// The roll API.
    pub api: String,
    /// This machine's id at roll (`ghr_…`) and its token (`rlca_…`).
    pub machine: String,
    pub token: String,
    /// Where the image has GitHub's runner.
    pub runner: PathBuf,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config").field("api", &self.api).field("machine", &self.machine).finish_non_exhaustive()
    }
}

/// What this machine is to run.
#[derive(Deserialize)]
struct Task {
    /// GitHub's just-in-time runner config: the runner it names takes one job.
    jit: String,
}

/// Run one job, then return: the machine goes with it.
pub async fn up(cfg: Config) -> anyhow::Result<()> {
    let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).read_timeout(Duration::from_secs(90)).build()?;
    // Ready before there's a job, so that nothing is left to do when one comes.
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    // Containers of the job reach it by the machine's address, not by loopback.
    let at = format!("http://{}", SocketAddr::from((address()?, listener.local_addr()?.port())));
    let app = results(http.clone(), &cfg.api, &cfg.token, &at, GITHUB_RESULTS);
    tokio::spawn(async move { axum::serve(listener, app).await });
    let Some(task) = task(&http, &cfg).await? else {
        eprintln!("roll has nothing for this machine any more");
        return Ok(());
    };
    eprintln!("starting GitHub's runner");
    // `docker` through its group, `sudo` as on GitHub's own machines. This machine's own
    // environment (its token) stays here.
    let status = tokio::process::Command::new("setpriv")
        .args(["--reuid=runner", "--regid=runner", "--init-groups", "--"])
        .arg(cfg.runner.join("run.sh"))
        .args(["--jitconfig", &task.jit])
        .env_clear()
        .envs(environment(&at))
        .current_dir(&cfg.runner)
        .stdin(Stdio::null())
        .status()
        .await
        .context("starting GitHub's runner")?;
    eprintln!("GitHub's runner ended: {status}");
    let _ = post(&http, &cfg, "done").await;
    Ok(())
}

/// What a job finds where it looks for GitHub's results service: at `at`, with `github` behind it.
pub fn results(http: reqwest::Client, api: &str, token: &str, at: &str, github: &str) -> axum::Router {
    proxy::router(http, api, token, at, github)
}

/// What the runner, and so its job, has in its environment.
fn environment(at: &str) -> Vec<(&'static str, String)> {
    let kept = |k: &'static str| std::env::var(k).ok().map(|v| (k, v));
    let mut out = vec![
        // With a runner that keeps this name to itself (`deploy/ci-runner/patch-runner.sh`).
        ("ACTIONS_RESULTS_URL", format!("{at}/")),
        ("ACTIONS_CACHE_SERVICE_V2", "True".into()),
        ("HOME", "/home/runner".into()),
        ("USER", "runner".into()),
    ];
    out.extend(["PATH", "LANG", "RUNNER_TOOL_CACHE", "AGENT_TOOLSDIRECTORY", "ACTIONS_RUNNER_HOOK_JOB_STARTED", "ImageOS", "ImageVersion"].into_iter().filter_map(kept));
    out
}

/// The machine's address on its network. Nothing is sent.
fn address() -> anyhow::Result<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
    match s.local_addr()? {
        SocketAddr::V4(a) => Ok(*a.ip()),
        a => anyhow::bail!("{a} isn't IPv4"),
    }
}

async fn post(http: &reqwest::Client, cfg: &Config, what: &str) -> reqwest::Result<reqwest::Response> {
    let url = format!("{}/v1/code/ci/actions/machines/{}/{what}", cfg.api.trim_end_matches('/'), cfg.machine);
    http.post(url).bearer_auth(&cfg.token).send().await
}

/// Wait for this machine's task. `None`: roll let the machine go.
async fn task(http: &reqwest::Client, cfg: &Config) -> anyhow::Result<Option<Task>> {
    let mut wait = Duration::from_millis(200);
    loop {
        // roll holds the call until there's a task, or for most of a minute.
        match post(http, cfg, "task").await {
            Ok(r) if r.status() == 200 => return Ok(Some(r.json().await.context("reading the task")?)),
            Ok(r) if r.status() == 204 => {
                wait = Duration::from_millis(200);
                continue;
            }
            Ok(r) if [401, 404, 410].contains(&r.status().as_u16()) => return Ok(None),
            Ok(r) => eprintln!("roll answered {}; asking again", r.status()),
            Err(e) => eprintln!("roll doesn't answer ({}); asking again", e.without_url()),
        }
        tokio::time::sleep(crate::jitter(wait)).await;
        wait = (wait * 2).min(Duration::from_secs(5));
    }
}
