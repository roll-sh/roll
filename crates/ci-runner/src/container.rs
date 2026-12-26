//! One job's container on the machine's Docker: made for the job, hardened exactly as roll's
//! nodes make a check's ([`crate::docker::Hardening`], [`crate::docker::limits`]), the tree
//! copied in (never bind-mounted), or on roll's own machines a private layer over it ([`layer`]),
//! run attached, and removed. What it reports comes from Docker
//! (its exit code, its state, its out-of-memory flag), never from anything the job wrote.

use crate::docker::{self, Hardening, docker, docker_reads, docker_with_env, private_env_file};
use agent_proto::ci::{About, Watch, Whose};
use anyhow::Context;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;

/// Every container a runner makes carries this label with its runner's id: a restarted runner
/// removes what its previous process left, and nothing else (another runner's, or roll's own
/// node's on the same machine).
pub const RUNNER_LABEL: &str = "sh.roll.ci-runner";

/// Why a job's process never started.
#[derive(Debug)]
pub struct Couldnt {
    pub whose: Whose,
    pub about: Option<About>,
    pub why: String,
}

impl Couldnt {
    fn runner(why: String) -> Couldnt {
        Couldnt { whose: Whose::Runner, about: None, why }
    }
}

impl From<anyhow::Error> for Couldnt {
    fn from(e: anyhow::Error) -> Couldnt {
        Couldnt::runner(format!("{e:#}"))
    }
}

/// What a job's container is made from.
pub struct Spec<'a> {
    pub name: &'a str,
    pub runner: &'a str,
    pub image: &'a str,
    pub run: &'a str,
    pub env: &'a [(String, String)],
    pub cpus: f64,
    pub memory_mb: u32,
    /// The same commands for roll's watcher, when what the job uses is recorded.
    pub watch: Option<&'a Watch>,
    /// A directory of the job's own on Docker's machine: its writes go to a layer kept there, over
    /// the tree, in place of a copy of it.
    pub layer: Option<&'a Path>,
}

/// The mount that shows `tree` at `/workspace`, with what the job writes kept in `dir`: an overlay
/// (its lower side read only, whatever the job does), made and removed with the container.
fn layer(tree: &Path, dir: &Path) -> anyhow::Result<String> {
    let (upper, work) = (dir.join("upper"), dir.join("work"));
    for d in [&upper, &work] {
        std::fs::create_dir_all(d).with_context(|| format!("making {}", d.display()))?;
    }
    let o = format!("lowerdir={},upperdir={},workdir={}", tree.display(), upper.display(), work.display());
    anyhow::ensure!(!o.contains(['"', ':', '\\']), "a state directory whose name an overlay can't take");
    Ok(format!("type=volume,dst=/workspace,volume-driver=local,volume-nocopy,volume-opt=type=overlay,volume-opt=device=overlay,\"volume-opt=o={o}\""))
}

/// roll's watcher, when Docker's machine runs what this `roll` was built for (a `DOCKER_HOST`
/// elsewhere may not).
async fn watcher() -> Option<&'static [u8]> {
    let w = ci_watch::watcher()?;
    let arch = docker(&["info", "--format", "{{.Architecture}}"]).await.ok()?;
    let same = match std::env::consts::ARCH {
        "x86_64" => ["x86_64", "amd64"].contains(&arch.as_str()),
        "aarch64" => ["aarch64", "arm64"].contains(&arch.as_str()),
        _ => false,
    };
    same.then_some(w)
}

/// The machine as Docker sees it: CPUs, memory (MiB) and the server's version.
pub async fn machine() -> anyhow::Result<(f64, u64, String)> {
    let out = docker(&["info", "--format", "{{.NCPU}} {{.MemTotal}} {{.ServerVersion}}"]).await?;
    let mut parts = out.split_whitespace();
    let cpus: f64 = parts.next().context("docker info")?.parse()?;
    let mem: u64 = parts.next().context("docker info")?.parse()?;
    Ok((cpus, mem >> 20, parts.next().unwrap_or("").to_string()))
}

/// The image on this machine, pulled when it's missing: a pull the registry refuses is the
/// table's `image`.
async fn ensure_image(image: &str) -> Result<(), Couldnt> {
    if docker(&["image", "inspect", "--format", "{{.Id}}", image]).await.is_ok() {
        return Ok(());
    }
    let out = Command::new("docker").args(["pull", "--quiet", image]).env_remove(docker::TOKEN_ENV).stdin(Stdio::null()).output().await.context("running docker")?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let why = format!("pulling {image}: {}", stderr.trim());
    if docker::image_refused(&stderr) {
        return Err(Couldnt { whose: Whose::Spec, about: Some(About::Image), why });
    }
    Err(Couldnt::runner(why))
}

/// Make the job's container, `tree` in its `/workspace`. Nothing runs yet. Whether what it
/// uses will be recorded ([`used`]).
pub async fn prepare(s: &Spec<'_>, tree: &Path) -> Result<bool, Couldnt> {
    let (cpus, memory_mb, _) = machine().await?;
    if s.cpus > cpus || u64::from(s.memory_mb) > memory_mb {
        let why = format!("it asks for {} CPUs and {} MiB; this runner's machine has {cpus} CPUs and {memory_mb} MiB", s.cpus, s.memory_mb);
        return Err(Couldnt { whose: Whose::Spec, about: Some(About::Size), why });
    }
    ensure_image(s.image).await?;
    let mut args: Vec<String> = vec!["create".into(), "--name".into(), s.name.into(), "--label".into(), format!("{RUNNER_LABEL}={}", s.runner), "--workdir".into(), "/workspace".into()];
    // No `host.docker.internal`: a job on a customer's machine has no business with its host.
    args.extend(Hardening::current().args(true).await?);
    args.extend(docker::limits(s.memory_mb, s.cpus));
    if let Some(dir) = s.layer {
        args.extend(["--mount".into(), layer(tree, dir)?]);
    }
    // Values never go on the command line: names docker itself reads go in a private env file,
    // every other is passed by name with its value in the docker CLI's own environment.
    let (own, by_name): (Vec<_>, Vec<_>) = s.env.iter().cloned().partition(|(k, _)| docker_reads(k));
    let file = if own.is_empty() { None } else { Some(private_env_file(&own)?) };
    if let Some(f) = &file {
        args.extend(["--env-file".into(), f.path().display().to_string()]);
    }
    for (k, _) in &by_name {
        args.extend(["--env".into(), k.clone()]);
    }
    let watched = match s.watch {
        Some(w) => watcher().await.map(|bin| (w, bin)),
        None => None,
    };
    match watched {
        Some((w, _)) => {
            args.extend(["--entrypoint".into(), docker::WATCHER.into(), s.image.into()]);
            args.extend(docker::watched_args(w.setup.as_deref(), &w.run));
        }
        None => args.extend(["--entrypoint".into(), "sh".into(), s.image.into(), "-c".into(), s.run.into()]),
    }
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    docker_with_env(&argv, &by_name).await?;
    drop(file);
    if s.layer.is_none() {
        docker(&["cp", &format!("{}/.", tree.display()), &format!("{}:/workspace", s.name)]).await?;
    }
    if let Some((_, bin)) = watched {
        put(s.name, &docker::watcher_tar(bin)).await.context("copying roll's watcher in")?;
    }
    Ok(watched.is_some())
}

/// Unpack a tar into a container's `/`.
async fn put(name: &str, tar: &[u8]) -> anyhow::Result<()> {
    let mut child = Command::new("docker")
        .args(["cp", "-", &format!("{name}:/")])
        .env_remove(docker::TOKEN_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("running docker")?;
    let mut stdin = child.stdin.take().expect("piped");
    // A docker that gives up closes the pipe: what it says is the reason, not the broken pipe.
    let _ = stdin.write_all(tar).await;
    drop(stdin);
    let out = child.wait_with_output().await.context("running docker")?;
    anyhow::ensure!(out.status.success(), "docker cp: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

/// The report a watched job left, as it wrote it: `None` when there's no whole one. Anything in
/// the container could have written it, so it's only ever a regular file of at most
/// [`ci_watch::MAX_REPORT`].
pub async fn used(name: &str) -> Option<Vec<u8>> {
    const HEADERS: u64 = 64 << 10;
    let mut child = Command::new("docker")
        .args(["cp", &format!("{name}:{}", docker::WATCHED), "-"])
        .env_remove(docker::TOKEN_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut tar = Vec::new();
    child.stdout.take()?.take(ci_watch::MAX_REPORT as u64 + HEADERS).read_to_end(&mut tar).await.ok()?;
    drop(child);
    let mut archive = tar::Archive::new(&tar[..]);
    let mut entry = archive.entries().ok()?.next()?.ok()?;
    if !entry.header().entry_type().is_file() || entry.size() > ci_watch::MAX_REPORT as u64 {
        return None;
    }
    let mut report = Vec::with_capacity((entry.size() as usize).min(tar.len()));
    std::io::Read::read_to_end(&mut entry, &mut report).ok()?;
    Some(report)
}

/// Run a prepared container to its end, its output (stdout and stderr, as they come) sent to
/// `out`: its exit code, only when its process started.
pub async fn attach(name: &str, out: mpsc::Sender<Vec<u8>>) -> Result<i32, Couldnt> {
    let mut child = Command::new("docker")
        .args(["start", "--attach", name])
        .env_remove(docker::TOKEN_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("running docker")?;
    let pump = |mut r: Box<dyn tokio::io::AsyncRead + Unpin + Send>, out: mpsc::Sender<Vec<u8>>| async move {
        let mut buf = vec![0u8; 32 << 10];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if out.send(buf[..n].to_vec()).await.is_err() {
                        return;
                    }
                }
            }
        }
    };
    let a = tokio::spawn(pump(Box::new(child.stdout.take().expect("piped")), out.clone()));
    let b = tokio::spawn(pump(Box::new(child.stderr.take().expect("piped")), out));
    let status = child.wait().await.context("waiting for docker")?;
    let _ = a.await;
    let _ = b.await;
    if status.success() {
        return Ok(0);
    }
    // A non-zero exit is the job's own only when its process started; otherwise it's Docker's.
    let state = docker(&["inspect", "--format", "{{.State.StartedAt}} {{.State.ExitCode}} {{json .State.Error}}", name]).await.context("reading the container's state")?;
    let mut parts = state.splitn(3, ' ');
    let (started, code, error) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or("\"\""));
    let error: String = serde_json::from_str(error).unwrap_or_default();
    if !error.is_empty() || started.starts_with("0001-") {
        let why = format!("Docker couldn't start it: {}", if error.is_empty() { "it never started" } else { &error });
        let image = docker::start_refused_by_image(code.parse().unwrap_or(-1), &error);
        return Err(Couldnt { whose: if image { Whose::Spec } else { Whose::Runner }, about: image.then_some(About::Image), why });
    }
    Ok(status.code().unwrap_or(-1))
}

pub async fn oom_killed(name: &str) -> bool {
    docker(&["inspect", "-f", "{{.State.OOMKilled}}", name]).await.is_ok_and(|s| s == "true")
}

/// Kill a job's container now (its timeout, a stop): its attach then ends with what it printed.
pub async fn kill(name: &str) {
    let _ = docker(&["kill", name]).await;
}

/// Stop and remove a job's container, with every process in it; idempotent.
pub async fn remove(name: &str) {
    let _ = docker(&["rm", "-f", "-v", name]).await;
}

/// Remove every container a previous process of this runner left.
pub async fn remove_leftovers(runner: &str) {
    let filter = format!("label={RUNNER_LABEL}={runner}");
    if let Ok(ids) = docker(&["ps", "-aq", "--filter", &filter]).await {
        for id in ids.split_whitespace() {
            remove(id).await;
        }
    }
}
