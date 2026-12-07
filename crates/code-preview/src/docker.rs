//! The Docker CLI, the same way pg-control drives Postgres computes, and [`Docker`]: checks and
//! previews as containers on this host (one node and development; the fleet uses
//! [`crate::fargate`]).

use crate::isolation::{Couldnt, Isolation, Job, Kind};
use code_control::About;
use anyhow::{Context, bail};
use async_trait::async_trait;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tracing::debug;

/// Every container roll code starts carries this label (`check` or `preview`), so leftovers
/// from a crash can be found and removed.
pub const LABEL: &str = "sh.roll.code";

pub async fn docker(args: &[&str]) -> anyhow::Result<String> {
    docker_with_env(args, &[]).await
}

/// `docker <args>` with `env` in the docker CLI's own environment, for `--env NAME` (no value)
/// to pass on: values never go on a command line (any user sees those in `ps`) or in logs.
pub async fn docker_with_env(args: &[&str], env: &[(String, String)]) -> anyhow::Result<String> {
    debug!(?args, "docker");
    let mut cmd = Command::new("docker");
    cmd.args(args).stdin(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().await.context("running docker")?;
    if !out.status.success() {
        bail!("docker {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Variables the docker CLI reads itself: a job's must not reach its environment.
pub(crate) fn docker_reads(k: &str) -> bool {
    let u = k.to_ascii_uppercase();
    ["DOCKER_", "XDG_", "LD_", "SSL_"].iter().any(|p| u.starts_with(p)) || ["PATH", "HOME", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "ALL_PROXY", "TMPDIR"].contains(&u.as_str())
}

/// An env file only this user reads, removed when dropped. Env files hold one line per value.
pub(crate) fn private_env_file(env: &[(String, String)]) -> anyhow::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut f = tempfile::Builder::new().prefix("roll-env-").tempfile()?;
    for (k, v) in env {
        if v.contains('\n') {
            bail!("{k} has several lines, which docker can't pass for this name");
        }
        writeln!(f, "{k}={v}")?;
    }
    f.flush()?;
    Ok(f)
}

pub async fn available() -> bool {
    docker(&["info", "--format", "{{.ServerVersion}}"]).await.is_ok()
}

pub async fn remove(name: &str) {
    let _ = docker(&["rm", "-fv", name]).await;
}

/// The daemon whose containers these are (`sh.roll.code.home=<its home>`): several daemons
/// share a host in development, and one must never remove another's containers.
static HOME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Label every container this process makes with its home, and clean up only those.
pub fn set_home(home: &Path) {
    let _ = HOME.set(home.display().to_string());
}

/// The home [`set_home`] named, if any.
pub fn home_dir() -> Option<std::path::PathBuf> {
    HOME.get().map(std::path::PathBuf::from)
}

/// `sh.roll.code.home=<home>` for containers this daemon makes, when [`set_home`] was called.
pub fn home_label() -> Option<String> {
    HOME.get().map(|h| format!("{LABEL}.home={h}"))
}

/// Remove containers of one kind left over from a previous run of the daemon (of this home,
/// when [`set_home`] was called).
pub async fn remove_leftovers(kind: &str) {
    let filter = format!("label={LABEL}={kind}");
    let mut args = vec!["ps".to_string(), "-aq".into(), "--filter".into(), filter];
    if let Some(h) = home_label() {
        args.extend(["--filter".into(), format!("label={h}")]);
    }
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Ok(ids) = docker(&argv).await {
        for id in ids.split_whitespace() {
            remove(id).await;
        }
    }
}

/// How check containers (single-use ones and runners) are hardened: an init, no new privileges, a
/// process limit, gVisor's `runsc` when Docker has it, a bridge network of their own with traffic
/// between its containers off, and only the capabilities a check needs (package managers
/// running as root: `apt-get` switches user, `chown`s and writes as root), not what CI never
/// does (raw sockets, device nodes, `chroot`, file capabilities, low ports, audit).
#[derive(Clone, Debug)]
pub struct Hardening {
    /// `None`: `runsc` when Docker has it, else Docker's default. `Some("")`: Docker's default.
    pub runtime: Option<String>,
    /// The capabilities kept; every other is dropped.
    pub caps: Vec<String>,
    pub network: String,
}

/// What check containers keep by default ([`Hardening::caps`]).
pub const CHECK_CAPS: [&str; 7] = ["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "SETUID", "SETGID", "KILL"];

impl Default for Hardening {
    fn default() -> Hardening {
        Hardening { runtime: None, caps: CHECK_CAPS.map(String::from).to_vec(), network: CHECKS_NETWORK.into() }
    }
}

/// The network checks join (unless a preview's own network is theirs).
pub const CHECKS_NETWORK: &str = "roll-code-checks";

static HARDENING: std::sync::OnceLock<Hardening> = std::sync::OnceLock::new();
static RUNTIME: tokio::sync::OnceCell<Option<String>> = tokio::sync::OnceCell::const_new();
static NETWORK: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

impl Hardening {
    /// `ROLL_CODE_RUNNER_RUNTIME` (`auto`, `default` or a runtime's name) and
    /// `ROLL_CODE_RUNNER_CAPS` (the capabilities kept, comma-separated, or `none`).
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Hardening> {
        let runtime = match get("ROLL_CODE_RUNNER_RUNTIME").map(|v| v.trim().to_string()).as_deref() {
            None | Some("") | Some("auto") => None,
            Some("default") | Some("runc") => Some(String::new()),
            Some(r) if r.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) => Some(r.to_string()),
            Some(r) => bail!("ROLL_CODE_RUNNER_RUNTIME is auto, default or a runtime's name, not {r:?}"),
        };
        let caps = match get("ROLL_CODE_RUNNER_CAPS").map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
            None => CHECK_CAPS.map(String::from).to_vec(),
            Some(v) if v.eq_ignore_ascii_case("none") => Vec::new(),
            Some(v) => {
                let mut caps = Vec::new();
                for c in v.split(',').map(str::trim).filter(|c| !c.is_empty()) {
                    let c = c.to_ascii_uppercase();
                    let c = c.strip_prefix("CAP_").unwrap_or(&c).to_string();
                    if c == "ALL" || !c.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
                        bail!("ROLL_CODE_RUNNER_CAPS names capabilities (CHOWN,SETUID…) or is none, not {c:?}");
                    }
                    // With either, a job could make what roll reads as overlayfs' own in its
                    // writable layer (a whiteout device, a `trusted.overlay.*` attribute), and a
                    // promotion would carry it into the repo's blessed state.
                    if c == "MKNOD" || c == "SYS_ADMIN" {
                        bail!("ROLL_CODE_RUNNER_CAPS can't keep {c}: with it a check could forge overlayfs' whiteouts or attributes in what roll CI keeps (docs/code/ci.md, \"Hardening\")");
                    }
                    caps.push(c);
                }
                caps
            }
        };
        Ok(Hardening { runtime, caps, ..Hardening::default() })
    }

    /// Use this for every check container this process makes (once, at startup).
    pub fn install(self) {
        let _ = HARDENING.set(self);
    }

    pub fn current() -> &'static Hardening {
        HARDENING.get_or_init(Hardening::default)
    }

    /// The `docker create`/`run` arguments, the checks' network made if it isn't there.
    /// `network`: false when the container joins a network of its own.
    pub async fn args(&self, network: bool) -> anyhow::Result<Vec<String>> {
        let mut a: Vec<String> = ["--init", "--security-opt", "no-new-privileges", "--cap-drop", "ALL"].map(String::from).to_vec();
        for c in &self.caps {
            a.extend(["--cap-add".into(), c.clone()]);
        }
        let runtime = match &self.runtime {
            Some(r) if r.is_empty() => None,
            Some(r) => Some(r.clone()),
            None => RUNTIME
                .get_or_init(|| async {
                    let runtimes = docker(&["info", "--format", "{{json .Runtimes}}"]).await.unwrap_or_default();
                    runtimes.contains("\"runsc\"").then(|| "runsc".to_string())
                })
                .await
                .clone(),
        };
        if let Some(r) = runtime {
            a.extend(["--runtime".into(), r]);
        }
        if network {
            let n = self.network.clone();
            NETWORK
                .get_or_try_init(|| async move {
                    if docker(&["network", "inspect", "-f", "{{.Name}}", &n]).await.is_ok() {
                        return Ok(());
                    }
                    let mut args = vec!["network".to_string(), "create".into(), "--driver".into(), "bridge".into(), "--opt".into(), "com.docker.network.bridge.enable_icc=false".into(), "--label".into(), format!("{LABEL}=network")];
                    args.push(n.clone());
                    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
                    match docker(&argv).await {
                        Ok(_) => Ok(()),
                        Err(e) if e.to_string().contains("already exists") => Ok(()),
                        Err(e) => Err(e),
                    }
                })
                .await?;
            a.extend(["--network".into(), self.network.clone()]);
        }
        Ok(a)
    }
}

/// Make a cache volume (once): world-writable, so an image that runs as another user can use it.
pub(crate) async fn ensure_cache(name: &str) -> anyhow::Result<()> {
    if docker(&["volume", "inspect", name]).await.is_ok() {
        return Ok(());
    }
    let mut labels = vec!["volume".to_string(), "create".into(), "--label".into(), format!("{LABEL}=cache")];
    if let Some(h) = home_label() {
        labels.extend(["--label".into(), h]);
    }
    labels.push(name.to_string());
    let argv: Vec<&str> = labels.iter().map(String::as_str).collect();
    docker(&argv).await?;
    let mount = format!("{name}:/c");
    // Its own name: two runners of a repo may make the volume at once (making it twice is
    // harmless).
    let helper = format!("{name}-init-{}", random_suffix());
    let r = docker(&["run", "--rm", "--name", &helper, "-v", &mount, "alpine:3", "chmod", "1777", "/c"]).await;
    if r.is_err() {
        remove(&helper).await;
    }
    r.map(|_| ())
}

pub async fn running(name: &str) -> bool {
    docker(&["inspect", "-f", "{{.State.Running}}", name]).await.is_ok_and(|s| s == "true")
}

/// A container's address when it publishes no port and sits on one network other than Docker's
/// default ones ([`crate::isolation::Job::network`]).
async fn own_network_address(name: &str) -> Option<std::net::IpAddr> {
    let out = docker(&["inspect", "-f", "{{len .HostConfig.PortBindings}} {{range $n, $c := .NetworkSettings.Networks}}{{$n}}={{$c.IPAddress}} {{end}}", name]).await.ok()?;
    let mut parts = out.split_whitespace();
    if parts.next()? != "0" {
        return None;
    }
    let nets: Vec<(&str, &str)> = parts.filter_map(|p| p.split_once('=')).filter(|(n, _)| !["bridge", "host", "none"].contains(n)).collect();
    match nets.as_slice() {
        [(_, ip)] => ip.parse().ok(),
        _ => None,
    }
}

/// The host port a container's `port/tcp` is published on. A container that already stopped
/// (its command exited at once) publishes nothing: that's said, with its exit code, rather than
/// Docker's "no public port".
pub async fn host_port(name: &str, port: u16) -> anyhow::Result<u16> {
    let out = match docker(&["port", name, &format!("{port}/tcp")]).await {
        Ok(out) => out,
        Err(e) => match docker(&["inspect", "-f", "{{.State.Running}} {{.State.ExitCode}}", name]).await.ok().as_deref().and_then(|s| s.strip_prefix("false ")) {
            Some(code) => anyhow::bail!("it exited with code {code} before listening on port {port}"),
            None => return Err(e),
        },
    };
    out.lines()
        .filter_map(|l| l.rsplit_once(':').and_then(|(_, p)| p.trim().parse().ok()))
        .next()
        .with_context(|| format!("container {name} doesn't publish port {port}"))
}

pub async fn logs_tail(name: &str, lines: usize) -> String {
    let n = lines.to_string();
    match Command::new("docker").args(["logs", "--tail", &n, name]).stdin(Stdio::null()).output().await {
        Ok(out) => {
            let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&out.stderr));
            s
        }
        Err(_) => String::new(),
    }
}

/// The longest line `follow` passes on; the rest of a longer one is dropped.
const FOLLOW_LINE_MAX: usize = 16 << 10;

/// `docker logs -f` of a container, stdout and stderr, as lines (each at most
/// [`FOLLOW_LINE_MAX`]). The process goes when the receiver is dropped or the container ends.
pub fn follow(name: &str, tail: usize) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
    followed(&["logs", "--follow", "--tail", &tail.to_string(), name], |stderr, l| (stderr, l))
}

/// `docker logs -f --timestamps --since <since>` of a container (`since` an RFC 3339 stamp or
/// Unix seconds, as Docker takes it), each line `(stderr, "<stamp> <text>")`, each at most
/// [`FOLLOW_LINE_MAX`]. The process goes when the receiver is dropped or the container ends.
pub fn follow_since(name: &str, since: &str) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
    followed(&["logs", "--follow", "--timestamps", "--since", since, name], |stderr, l| (stderr, l))
}

/// A `docker logs --follow` run's lines, each made by `tag` from whether it came on stderr.
fn followed<T: Send + 'static>(args: &[&str], tag: fn(bool, String) -> T) -> Option<tokio::sync::mpsc::Receiver<T>> {
    let mut child = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let (out, err) = (child.stdout.take()?, child.stderr.take()?);
    tokio::spawn(lines_to(out, tx.clone(), move |l| tag(false, l)));
    tokio::spawn(lines_to(err, tx.clone(), move |l| tag(true, l)));
    tokio::spawn(async move {
        tokio::select! {
            _ = child.wait() => {}
            _ = tx.closed() => { let _ = child.kill().await; }
        }
    });
    Some(rx)
}

/// Lines from `r` into `tx` (each through `f`), a long line cut at [`FOLLOW_LINE_MAX`], until
/// either end goes.
async fn lines_to<T>(mut r: impl AsyncRead + Unpin, tx: tokio::sync::mpsc::Sender<T>, f: impl Fn(String) -> T) {
    let (mut buf, mut line) = ([0u8; 8192], Vec::new());
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &b in &buf[..n] {
            if b == b'\n' {
                if tx.send(f(String::from_utf8_lossy(&line).trim_end_matches('\r').to_string())).await.is_err() {
                    return;
                }
                line.clear();
            } else if line.len() < FOLLOW_LINE_MAX {
                line.push(b);
            }
        }
    }
    if !line.is_empty() {
        let _ = tx.send(f(String::from_utf8_lossy(&line).into_owned())).await;
    }
}

/// Container-side resource limits: memory without swap, CPUs, and a process cap.
pub fn limits(memory_mb: u32, cpus: f64) -> Vec<String> {
    let mem = format!("{memory_mb}m");
    vec![
        "--memory".into(),
        mem.clone(),
        "--memory-swap".into(),
        mem,
        "--cpus".into(),
        format!("{cpus}"),
        "--pids-limit".into(),
        "1024".into(),
    ]
}

/// The last `cap` bytes of a stream: logs can be any size, a summary can't.
#[derive(Default)]
pub struct Tail {
    buf: VecDeque<u8>,
    cap: usize,
    dropped: bool,
    first: Option<std::time::Instant>,
    /// The whole output goes here too (a check's run log), as it comes.
    log: Option<code_control::ci::RunLog>,
}

impl Tail {
    pub fn new(cap: usize) -> Tail {
        Tail { buf: VecDeque::with_capacity(cap.min(64 << 10)), cap, dropped: false, first: None, log: None }
    }

    /// Everything pushed is written to `log` as well.
    pub fn logging(mut self, log: code_control::ci::RunLog) -> Tail {
        self.log = Some(log);
        self
    }

    /// Whether its start was cut (it holds the end of a longer output).
    pub fn cut(&self) -> bool {
        self.dropped
    }

    /// When the first output came, if any did.
    pub fn first(&self) -> Option<std::time::Instant> {
        self.first
    }

    /// Whether the run's log takes nothing more (it reached its cap): reading the output on is
    /// only for the summary's end then.
    pub fn full(&self) -> bool {
        self.log.as_ref().is_some_and(code_control::ci::RunLog::full)
    }

    /// The run's log stops short of the job's output, for this reason (said in the log and its
    /// record).
    pub fn short(&self, why: &str) {
        if let Some(log) = &self.log {
            log.short(why);
        }
    }

    /// A person's stop of the run, when the output goes to a run's log.
    pub fn stopping(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        self.log.as_ref().map(code_control::ci::RunLog::stopping)
    }

    /// The output's true end, read apart from the stream when that wasn't read to its end: the
    /// summary's from now on. The log isn't given it (it has what it took, in order).
    pub fn end_with(&mut self, end: &[u8]) {
        if end.is_empty() {
            return;
        }
        // A fetched end starts at a line; cut to the cap, it may not.
        self.dropped = end.len() > self.cap;
        self.buf.clear();
        self.buf.extend(&end[end.len().saturating_sub(self.cap)..]);
    }

    pub fn push(&mut self, data: &[u8]) {
        if self.first.is_none() && !data.is_empty() {
            self.first = Some(std::time::Instant::now());
        }
        if let Some(log) = &self.log {
            log.write(data);
        }
        let data = if data.len() > self.cap {
            self.dropped = true;
            &data[data.len() - self.cap..]
        } else {
            data
        };
        let over = (self.buf.len() + data.len()).saturating_sub(self.cap);
        if over > 0 {
            self.dropped = true;
            self.buf.drain(..over);
        }
        self.buf.extend(data);
    }

    pub fn text(&self) -> String {
        let bytes: Vec<u8> = self.buf.iter().copied().collect();
        let s = String::from_utf8_lossy(&bytes);
        // Start at a line boundary when the beginning was cut.
        let s = if self.dropped { s.split_once('\n').map_or(&*s, |(_, rest)| rest) } else { &s };
        s.trim_end().to_string()
    }
}

/// Read a child's output into a shared tail until EOF. A read that fails first leaves the run's
/// log short, said so.
pub async fn drain(mut r: impl AsyncRead + Unpin, tail: std::sync::Arc<parking_lot::Mutex<Tail>>) {
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf).await {
            Ok(0) => return,
            Ok(n) => tail.lock().push(&buf[..n]),
            Err(e) => return tail.lock().short(&format!("reading the job's output from the docker CLI failed ({e})")),
        }
    }
}

/// Whether `docker pull`'s error output is the registry (or Docker) refusing the image itself (it
/// doesn't exist, it's denied, its name isn't one) rather than anything failing on the way. Only
/// Docker's own fixed messages count, and each phrase holds a space, which no image reference can,
/// so a tree can't word its way in; anything else (the daemon or a registry unreachable or
/// erroring) is roll's.
pub fn image_refused(stderr: &str) -> bool {
    stderr.lines().map(|l| l.trim().strip_prefix("Error response from daemon: ").unwrap_or(l.trim())).any(|l| {
        l.starts_with("pull access denied for ")
            || l.starts_with("invalid reference format")
            || (l.starts_with("failed to resolve reference ") && l.ends_with(": not found"))
            || (l.starts_with("manifest for ") && l.ends_with(": manifest unknown"))
            || l == "error from registry: denied"
            || l.starts_with("error from registry: unauthorized")
            || l.ends_with(": denied: requested access to the resource is denied")
    })
}

/// The job's image on this host, pulled when it's missing: a pull the registry refuses is the
/// table's `image` ([`Couldnt`]).
async fn ensure_image(image: &str) -> anyhow::Result<()> {
    if docker(&["image", "inspect", "--format", "{{.Id}}", image]).await.is_ok() {
        return Ok(());
    }
    let out = Command::new("docker").args(["pull", "--quiet", image]).stdin(Stdio::null()).output().await.context("running docker")?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let why = format!("pulling {image}: {}", stderr.trim());
    if image_refused(&stderr) {
        return Err(Couldnt::spec(About::Image, why).into());
    }
    bail!(why)
}

/// This host's CPUs and memory as Docker sees them, read once.
async fn node_size() -> anyhow::Result<(f64, u64)> {
    static SIZE: tokio::sync::OnceCell<(f64, u64)> = tokio::sync::OnceCell::const_new();
    SIZE.get_or_try_init(|| async {
        let out = docker(&["info", "--format", "{{.NCPU}} {{.MemTotal}}"]).await?;
        let (cpus, mem) = out.split_once(' ').context("docker info")?;
        Ok((cpus.trim().parse()?, mem.trim().parse()?))
    })
    .await
    .copied()
}

/// Whether a started container's process ever started: Docker leaves `StartedAt` unset and says
/// why in `State.Error` when it couldn't (an exit code it then sets is its own, not the job's).
async fn never_started(name: &str) -> anyhow::Result<Option<Couldnt>> {
    let out = docker(&["inspect", "--format", "{{.State.StartedAt}} {{.State.ExitCode}} {{json .State.Error}}", name]).await?;
    let mut parts = out.splitn(3, ' ');
    let (started, code, error) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or("\"\""));
    let error: String = serde_json::from_str(error).unwrap_or_default();
    if error.is_empty() && !started.starts_with("0001-") {
        return Ok(None);
    }
    let why = format!("Docker couldn't start it: {}", if error.is_empty() { "it never started" } else { &error });
    Ok(Some(start_refused(code.parse().unwrap_or(-1), &error, why)))
}

/// Whose a start Docker refused is, from the container's state after it (both paths: the CLI's
/// and the pool's Engine API). 126 and 127 are Docker's codes for a command it can't execute:
/// the image has no usable `sh`. An image whose `USER` (or group) isn't in its `/etc/passwd` gets
/// Docker's default code (128), so its fixed words tell it apart; only the fixed parts are
/// compared, the name between them is the image's. Both are the table's `image`; anything else
/// is roll's.
pub fn start_refused(exit_code: i64, error: &str, why: String) -> Couldnt {
    let no_such_user = (error.starts_with("unable to find user ") && error.ends_with(": no matching entries in passwd file"))
        || (error.starts_with("unable to find group ") && error.ends_with(": no matching entries in group file"));
    match exit_code {
        126 | 127 => Couldnt::spec(About::Image, why),
        _ if no_such_user => Couldnt::spec(About::Image, why),
        _ => Couldnt::roll(why),
    }
}

/// Containers on this host through the `docker` CLI. A tree is copied in (`docker cp`, never
/// bind-mounted, so a run can't write to the host and leaves nothing root-owned behind); data
/// URLs on loopback are rewritten to `host.docker.internal`.
pub struct Docker;

#[async_trait]
impl Isolation for Docker {
    fn name(&self) -> &'static str {
        "docker"
    }

    async fn prepare(&self, job: &Job, tree: &Path) -> anyhow::Result<()> {
        let (cpus, memory) = node_size().await?;
        if job.cpus > cpus || u64::from(job.memory_mb) << 20 > memory {
            let why = format!("it asks for {} CPUs and {} MiB; this node has {cpus} CPUs and {} MiB", job.cpus, job.memory_mb, memory >> 20);
            return Err(Couldnt::spec(About::Size, why).into());
        }
        ensure_image(&job.image).await?;
        let workdir = job.kind.workdir();
        let mut args: Vec<String> = vec!["create".into(), "--name".into(), job.name.clone(), "--label".into(), format!("{LABEL}={}", job.kind.as_str())];
        if let Some(c) = &job.change {
            args.extend(["--label".into(), format!("{LABEL}.change={c}")]);
        }
        if let Some(h) = home_label() {
            args.extend(["--label".into(), h]);
        }
        // The app's port, said on the container: on a network of its own nothing is published,
        // and what the image exposes may be more than the app.
        if let (Kind::Preview, Some(port)) = (job.kind, job.port) {
            args.extend(["--label".into(), format!("{LABEL}.port={port}")]);
        }
        match &job.network {
            // Its own network, no route out: nothing published (the host reaches it at its
            // address there), roll's products at the network's gateway. Its resolver is
            // TEST-NET-1 (RFC 5737, never routed): Docker's embedded DNS still answers the
            // network's own names, and an outside name (`<secret>.attacker.example`) is never
            // forwarded anywhere it could be read, whatever the Docker version (from 26 Docker
            // doesn't forward from an internal network; before, it did, from the host).
            Some(n) => args.extend([
                "--network".into(),
                n.name.clone(),
                "--dns".into(),
                "192.0.2.1".into(),
                "--workdir".into(),
                workdir.into(),
                "--add-host".into(),
                format!("host.docker.internal:{}", n.gateway),
            ]),
            None => {
                if let (Kind::Preview, Some(port)) = (job.kind, job.port) {
                    args.extend(["--publish".into(), format!("127.0.0.1::{port}")]);
                }
                args.extend(["--workdir".into(), workdir.into(), "--add-host".into(), "host.docker.internal:host-gateway".into()]);
            }
        }
        if job.hardened {
            args.extend(Hardening::current().args(job.network.is_none()).await?);
        }
        args.extend(limits(job.memory_mb, job.cpus));
        let mut env: Vec<(String, String)> = Vec::new();
        if let Some(cache) = &job.cache {
            ensure_cache(cache).await?;
            args.extend(["--volume".into(), format!("{cache}:{}", crate::isolation::CACHE_DIR)]);
            // The cache's variables first: the job's own env wins.
            env.extend(crate::isolation::CACHE_ENV.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        }
        env.extend(job.env.iter().cloned());
        // Values never go on the command line. Names docker itself reads (DOCKER_HOST, PATH,
        // proxies…) go in a private env file; every other is passed by name, its value in the
        // docker CLI's environment (which keeps multi-line values, as env files can't).
        let (own, by_name): (Vec<_>, Vec<_>) = env.into_iter().partition(|(k, _)| docker_reads(k));
        let file = match own.is_empty() {
            true => None,
            false => Some(private_env_file(&own)?),
        };
        if let Some(f) = &file {
            args.extend(["--env-file".into(), f.path().display().to_string()]);
        }
        for (k, _) in &by_name {
            args.push("--env".into());
            args.push(k.clone());
        }
        args.extend(["--entrypoint".into(), "sh".into(), job.image.clone(), "-c".into(), job.run.clone()]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        // The name can still be taken by a container whose removal is under way (a stop just
        // before this start: `rm -f` returns while Docker is still removing it): removed again
        // and tried twice more, a moment apart, before the start fails.
        let mut tries = 0;
        loop {
            match docker_with_env(&argv, &by_name).await {
                Ok(_) => break,
                Err(e) if tries < 2 && e.to_string().contains("is already in use") => {
                    tries += 1;
                    remove(&job.name).await;
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
                Err(e) => return Err(e),
            }
        }
        drop(file);
        docker(&["cp", &format!("{}/.", tree.display()), &format!("{}:{workdir}", job.name)]).await?;
        Ok(())
    }

    async fn attach(&self, name: &str, tail: Arc<Mutex<Tail>>) -> anyhow::Result<i32> {
        let mut child = Command::new("docker")
            .args(["start", "--attach", name])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let out = tokio::spawn(drain(child.stdout.take().expect("piped"), tail.clone()));
        let err = tokio::spawn(drain(child.stderr.take().expect("piped"), tail));
        let status = child.wait().await?;
        let _ = out.await;
        let _ = err.await;
        if status.success() {
            return Ok(0);
        }
        // A non-zero exit is the job's own only when its process started; else it's Docker's
        // (the CLI says 1 for a daemon or OCI error).
        if let Some(c) = never_started(name).await.context("reading the container's state")? {
            return Err(c.into());
        }
        Ok(status.code().unwrap_or(-1))
    }

    async fn stop(&self, name: &str) -> bool {
        // `docker start --attach` passes on what the job printed up to the kill, then exits.
        docker(&["kill", name]).await.is_ok()
    }

    async fn start(&self, name: &str, port: u16) -> anyhow::Result<SocketAddr> {
        docker(&["start", name]).await?;
        // On a network of its own nothing is published: its address there.
        if let Some(ip) = own_network_address(name).await {
            return Ok(SocketAddr::new(ip, port));
        }
        Ok(SocketAddr::from(([127, 0, 0, 1], host_port(name, port).await?)))
    }

    async fn running(&self, name: &str) -> bool {
        running(name).await
    }

    async fn logs_tail(&self, name: &str, lines: usize) -> String {
        logs_tail(name, lines).await
    }

    async fn follow(&self, name: &str, tail: usize) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
        follow(name, tail)
    }

    async fn follow_since(&self, name: &str, since: &str) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
        follow_since(name, since)
    }

    async fn remove(&self, name: &str) {
        remove(name).await
    }

    /// Containers are this host's: the same as [`Isolation::remove`].
    async fn release(&self, name: &str) {
        remove(name).await
    }

    async fn remove_leftovers(&self, kind: Kind) {
        remove_leftovers(kind.as_str()).await
    }

    fn reach(&self, url: &str) -> String {
        crate::data::for_container(url)
    }

    async fn drop_cache(&self, name: &str) {
        let _ = docker(&["volume", "rm", "-f", name]).await;
    }

    async fn oom_killed(&self, name: &str) -> bool {
        docker(&["inspect", "-f", "{{.State.OOMKilled}}", name]).await.is_ok_and(|s| s == "true")
    }
}

pub fn random_suffix() -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut b = [0u8; 10];
    getrandom::fill(&mut b).expect("system randomness");
    b.iter().map(|x| ALPHABET[(*x as usize) % ALPHABET.len()] as char).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn caps_that_could_forge_overlayfs_entries_are_refused() {
        let with = |v: &'static str| super::Hardening::from_env(move |k| (k == "ROLL_CODE_RUNNER_CAPS").then(|| v.to_string()));
        for v in ["CHOWN,MKNOD", "cap_sys_admin", "SYS_ADMIN"] {
            assert!(with(v).unwrap_err().to_string().contains("can't keep"), "{v}");
        }
        assert_eq!(with("chown,cap_kill").unwrap().caps, ["CHOWN", "KILL"]);
    }

    use super::image_refused;

    // Docker 29's own words, as `docker pull` prints them.

    #[test]
    fn a_repository_that_doesnt_exist_is_refused() {
        assert!(image_refused("Error response from daemon: pull access denied for nope, repository does not exist or may require 'docker login'\n"));
    }

    #[test]
    fn a_tag_that_doesnt_exist_is_refused() {
        assert!(image_refused("Error response from daemon: failed to resolve reference \"docker.io/library/alpine:3.99\": docker.io/library/alpine:3.99: not found\n"));
        assert!(image_refused("Error response from daemon: manifest for alpine:3.99 not found: manifest unknown: manifest unknown\n"));
    }

    #[test]
    fn a_registry_denying_it_is_refused() {
        assert!(image_refused("Error response from daemon: error from registry: denied\ndenied\n"));
        assert!(image_refused("Error response from daemon: error from registry: unauthorized: authentication required\n"));
    }

    #[test]
    fn a_name_that_isnt_a_reference_is_refused() {
        assert!(image_refused("invalid reference format: repository name (library/Bad) must be lowercase\n"));
    }

    #[test]
    fn anything_on_the_way_is_not() {
        assert!(!image_refused("Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?\n"));
        assert!(!image_refused("Error response from daemon: Get \"https://registry-1.docker.io/v2/\": dial tcp: lookup registry-1.docker.io: i/o timeout\n"));
        assert!(!image_refused("Error response from daemon: error from registry: internal server error\n"));
        // An image named for the words still has no space in it.
        assert!(!image_refused("Error response from daemon: Get \"https://r.example/v2/denied/not-found/manifests/x\": EOF\n"));
    }
}
