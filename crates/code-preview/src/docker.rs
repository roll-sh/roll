//! The Docker CLI, the same way pg-control drives Postgres computes, and [`Docker`]: checks and
//! previews as containers on this host (one node and development; the fleet uses
//! [`crate::fargate`]).

use crate::isolation::{BuildRef, Can, Couldnt, ImageBuild, Isolation, Job, KeptBuild, Kind};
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

// What a check container gets, shared with runners on customers' machines (`ci_runner::docker`).
pub use ci_runner::docker::{CHECK_CAPS, CHECKS_NETWORK, Hardening, LABEL, WATCHED, WATCHER, docker, docker_reads, docker_with_env, image_refused, limits, private_env_file, random_suffix, watched_args, watcher_tar};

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
    if kind == "preview" {
        remove_leftover_networks().await;
    }
}

/// Previews' range by default: `10.253.0.0/16`, 1,024 networks on a node (Postgres takes
/// `10.251.0.0/16`, apps `10.252.0.0/16`), clear of Docker's own pools, which every network on
/// the host shares and which hold about 30.
pub const NETWORKS: roll_net::subnets::Pool = roll_net::subnets::Pool::of([10, 253, 0, 0], 16);

/// Where [`Isolation::network`] takes each network's subnet (`ROLL_PREVIEWS_NETWORKS`).
static POOL: std::sync::OnceLock<roll_net::subnets::Pool> = std::sync::OnceLock::new();

/// The range this process's previews' networks come from (once, at startup; [`NETWORKS`] else).
pub fn set_networks(pool: roll_net::subnets::Pool) {
    let _ = POOL.set(pool);
}

/// What every network of one preview's own is named under: a closed one (no route out) and an
/// open one. A preview of an open project has both while a run on a copy of a service is shut
/// in on the closed one. Leftovers are swept by these two prefixes only.
const CLOSED_NET: &str = "roll-previews-net-";
const OPEN_NET: &str = "roll-previews-open-";

/// The network of `of`'s own (a preview's id, a change's): the closed one or the open one.
pub fn network_name(of: &str, closed: bool) -> String {
    // The id as it is: a name Docker refuses fails the start, and no two ids share a network.
    format!("{}{}", if closed { CLOSED_NET } else { OPEN_NET }, of.trim_start_matches("pv_"))
}

/// The networks this process made or found in use ([`preview_network`]): the start's sweep of
/// leftovers never takes one of them from under a start that hasn't attached its container yet.
static NETWORKS_MADE: std::sync::LazyLock<Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

/// Every IPv4 subnet a Docker network on this host holds. A network removed since the listing
/// (another preview's, another product's) is "not found" and holds none: docker still prints the
/// others' and exits 1, and they count.
pub async fn used_subnets() -> anyhow::Result<Vec<(u32, u8)>> {
    let ids = docker(&["network", "ls", "-q"]).await?;
    let ids: Vec<&str> = ids.split_whitespace().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let out = Command::new("docker").args(["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Subnet}} {{end}}"]).args(&ids).stdin(Stdio::null()).output().await?;
    let errors = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && errors.lines().any(|l| !l.trim().is_empty() && !l.contains("not found")) {
        bail!("docker network inspect: {}", errors.trim());
    }
    Ok(roll_net::subnets::parse(&String::from_utf8_lossy(&out.stdout)))
}

/// `of`'s own network, made on a /26 of `pool` if it isn't there yet, with its gateway (where its
/// containers reach roll's products). Every preview has one, whatever its project's egress: on
/// Docker's default network every container reaches every other at its address, around roll's
/// gate (another project's private preview, on branched real data). A bridge of its own lets its
/// containers talk to each other (by name: Docker's embedded DNS) and to nothing of another
/// network's: Docker drops what's forwarded from one bridge to another. `closed`: `--internal`,
/// no route out; else it has the bridge's own way out.
pub async fn preview_network(of: &str, pool: roll_net::subnets::Pool, closed: bool) -> anyhow::Result<crate::isolation::Network> {
    let name = network_name(of, closed);
    NETWORKS_MADE.lock().insert(name.clone());
    // Where Docker doesn't say which one it chose (a network that was made without naming it): the
    // subnet's first address, which is the one it takes.
    let gateway = |name: String| async move {
        let said = docker(&["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Gateway}} {{.Subnet}} {{end}}", &name]).await.ok()?;
        let named = said.split_whitespace().find(|g| g.parse::<std::net::IpAddr>().is_ok()).map(str::to_string);
        named.or_else(|| said.split_whitespace().find_map(roll_net::subnets::gateway))
    };
    if let Some(g) = gateway(name.clone()).await {
        return Ok(crate::isolation::Network { name, gateway: g, closed });
    }
    // Another network (another node's, another product's) can take the subnet between the look
    // and the create: the next free one then. Two starts at once may both make this one: the
    // second's "already exists" is fine.
    for _ in 0..3 {
        let used = used_subnets().await?;
        let subnet = pool.free_for(of, &used).ok_or_else(|| anyhow::anyhow!("no /{} left in previews' range {pool} (ROLL_PREVIEWS_NETWORKS)", roll_net::subnets::PREFIX))?;
        // Traffic between its own containers is what it's for; said, not left to the daemon's
        // default.
        let mut args: Vec<String> = ["network", "create", "--driver", "bridge", "--opt", "com.docker.network.bridge.enable_icc=true", "--subnet", &subnet].map(String::from).to_vec();
        // Named: not every Docker says which one it chose, and it's read above.
        args.extend(roll_net::subnets::gateway(&subnet).into_iter().flat_map(|g| ["--gateway".to_string(), g]));
        if closed {
            args.push("--internal".into());
        }
        args.extend(["--label".into(), format!("{LABEL}=preview")]);
        if let Some(l) = home_label() {
            args.extend(["--label".into(), l]);
        }
        args.push(name.clone());
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        match docker(&argv).await {
            Err(e) if e.to_string().contains("overlaps") => tracing::debug!(network = %name, %subnet, "subnet taken meanwhile; another"),
            Err(e) if !e.to_string().contains("already exists") => return Err(e),
            _ => break,
        }
    }
    let g = gateway(name.clone()).await.ok_or_else(|| anyhow::anyhow!("couldn't make the preview's network {name}"))?;
    Ok(crate::isolation::Network { name, gateway: g, closed })
}

/// Remove `of`'s networks, once none of its containers is left on them (Docker refuses before).
pub async fn remove_preview_networks(of: &str) {
    for closed in [true, false] {
        let name = network_name(of, closed);
        if docker(&["network", "rm", &name]).await.is_ok() {
            NETWORKS_MADE.lock().remove(&name);
        }
    }
}

/// The previews' networks a previous process of this daemon left: this home's (with no home it
/// can't tell whose a network is, so none), under previews' two prefixes only, and none this
/// process made. One a container is still on stays (Docker refuses).
async fn remove_leftover_networks() {
    let Some(home) = home_label() else { return };
    let Ok(listed) = docker(&["network", "ls", "--filter", &format!("label={LABEL}=preview"), "--filter", &format!("label={home}"), "--format", "{{.Name}}"]).await else { return };
    for name in listed.lines().map(str::trim).filter(|n| n.starts_with(CLOSED_NET) || n.starts_with(OPEN_NET)) {
        if !NETWORKS_MADE.lock().contains(name) {
            let _ = docker(&["network", "rm", name]).await;
        }
    }
}

/// The network roll's own proxies of previews (a closed preview's egress proxy, the image
/// builds' proxy) take their way out on, made once: a bridge with traffic between its containers
/// off, so nothing on it reaches another proxy's port, and nothing of another network's reaches
/// it at all. Never Docker's default network, where any container on the host could use a
/// preview's proxy (and the keys it swaps in). On previews' range where a block is free, else on
/// one of Docker's own (it's one network a host).
pub const WAY_OUT: &str = "roll-previews-way-out";

pub async fn way_out(pool: roll_net::subnets::Pool) -> anyhow::Result<&'static str> {
    static MADE: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    MADE.get_or_try_init(|| async move {
        if docker(&["network", "inspect", "-f", "{{.Name}}", WAY_OUT]).await.is_ok() {
            return Ok(());
        }
        let used = used_subnets().await.unwrap_or_default();
        // Room for every proxy on the node: a /22 of previews' range, a /24 where that's taken.
        let mut subnets: Vec<Option<String>> = [22, 24].iter().filter_map(|size| pool.free(*size, None, &used)).map(Some).collect();
        subnets.push(None);
        let mut last = None;
        for subnet in subnets {
            let mut args: Vec<String> = ["network", "create", "--driver", "bridge", "--opt", "com.docker.network.bridge.enable_icc=false", "--label"].map(String::from).to_vec();
            args.push(format!("{LABEL}=preview-out"));
            if let Some(s) = subnet {
                args.extend(["--subnet".into(), s]);
            }
            args.push(WAY_OUT.into());
            let argv: Vec<&str> = args.iter().map(String::as_str).collect();
            match docker(&argv).await {
                Ok(_) => return Ok(()),
                Err(e) if e.to_string().contains("already exists") => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("couldn't make {WAY_OUT}")))
    })
    .await?;
    Ok(WAY_OUT)
}

/// What a preview's containers keep of Docker's default capabilities: a check's
/// ([`CHECK_CAPS`]: a package manager or an entrypoint running as root that `chown`s and switches
/// user), and a port under 1024 (nginx's 80). Not raw sockets (`NET_RAW`: no forged packets on
/// its network), device nodes, `chroot`, file capabilities or audit.
pub const PREVIEW_CAPS: [&str; 8] = ["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "SETUID", "SETGID", "KILL", "NET_BIND_SERVICE"];

/// What a preview's container (a service, its build, a seed or another job of its) is made with,
/// as a check's is ([`Hardening::args`]): no new privileges, every capability dropped but
/// [`PREVIEW_CAPS`], and an init. Two of a check's are left off, each because a normal web app
/// would break:
/// - gVisor (`runsc`): it keeps a container's writes in the sandbox's own overlay, so a kept
///   build (`docker commit`) would hold none of what `build` installed and the disk bound would
///   see none of them, and a server's system calls and network run several times slower in it;
/// - the init under an image's own entrypoint (a repo's Dockerfile with no `run`): an image
///   with a supervisor of its own (s6-overlay) only starts as process 1.
///
/// The checks' network isn't theirs either: a preview has its own.
pub fn preview_hardening(job: &Job) -> Vec<String> {
    let mut a: Vec<String> = ["--security-opt", "no-new-privileges", "--cap-drop", "ALL"].map(String::from).to_vec();
    for c in PREVIEW_CAPS {
        a.extend(["--cap-add".into(), c.into()]);
    }
    if !(job.own_image && job.run.trim().is_empty()) {
        a.push("--init".into());
    }
    a
}

/// Docker's storage drivers that hold a container's writable layer to `--storage-opt size=`, or
/// refuse the option where they can't (overlay2 anywhere but xfs mounted with `pquota`). The
/// containerd image store (`overlayfs`, Docker 29's own for a new install) takes the option and
/// holds nothing to it (measured: 64 MiB written under `size=16M`), so it's never passed there.
const QUOTA_DRIVERS: [&str; 3] = ["overlay2", "btrfs", "zfs"];

/// How this node holds a container's own disk to [`Job::disk_bytes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskBound {
    /// The storage driver's quota (`--storage-opt size=`): a write past it fails in the container.
    Quota,
    /// No quota here: its size is read on the runtime's tick ([`Isolation::over_disk`]), and one
    /// past its bound is stopped.
    Watched,
}

/// Which, once known: from the storage driver, then from the first container made with a quota.
static DISK_BOUND: tokio::sync::OnceCell<DiskBound> = tokio::sync::OnceCell::const_new();

/// This node's storage driver, read once.
async fn storage_driver() -> Option<&'static str> {
    static DRIVER: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    DRIVER.get_or_try_init(|| async { docker(&["info", "--format", "{{.Driver}}"]).await }).await.ok().map(String::as_str)
}

/// How this node bounds a container's disk, when it's known already.
pub fn disk_bound() -> Option<DiskBound> {
    DISK_BOUND.get().copied()
}

/// Whether a container may be made with a quota: not once the node is known to have none.
async fn tries_quota() -> bool {
    match DISK_BOUND.get() {
        Some(b) => *b == DiskBound::Quota,
        None => match storage_driver().await {
            Some(d) if QUOTA_DRIVERS.contains(&d) => true,
            // Known not to hold it; with the driver unread nothing is decided yet.
            Some(_) => {
                let _ = DISK_BOUND.set(DiskBound::Watched);
                false
            }
            None => false,
        },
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

/// Whoever takes a job's whole output as it comes (roll previews' kept and followed job output),
/// each chunk as read: called with the tail's lock held, so it only copies.
pub type Watch = std::sync::Arc<dyn Fn(&[u8]) + Send + Sync>;

/// The last `cap` bytes of a stream: logs can be any size, a summary can't.
#[derive(Default)]
pub struct Tail {
    buf: VecDeque<u8>,
    cap: usize,
    dropped: bool,
    first: Option<std::time::Instant>,
    /// The whole output goes here too (a check's run log), as it comes.
    log: Option<code_control::ci::RunLog>,
    /// The whole output goes here too, as it comes ([`Watch`]).
    watch: Option<Watch>,
}

impl Tail {
    pub fn new(cap: usize) -> Tail {
        Tail { buf: VecDeque::with_capacity(cap.min(64 << 10)), cap, dropped: false, first: None, log: None, watch: None }
    }

    /// Everything pushed is given to `watch` as well.
    pub fn watching(mut self, watch: Option<Watch>) -> Tail {
        self.watch = watch;
        self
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
        if let Some(w) = &self.watch {
            w(data);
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

/// What the `docker` CLI of a tenant's pull or build keeps of rolld's environment: how to reach
/// the daemon, nothing else (no variable of roll's, and no `HOME` whose `.docker` holds logins).
const TENANT_CLI_ENV: [&str; 5] = ["PATH", "DOCKER_HOST", "DOCKER_CERT_PATH", "DOCKER_TLS_VERIFY", "XDG_RUNTIME_DIR"];

/// A Docker CLI configuration directory with no registry login in it, at `dir` (made here):
/// what a tenant's pulls and builds run under, so the node's own logins (an ECR login, a
/// credential helper) never fetch a tenant's image. Only the CLI's plugins are carried over
/// (buildx, where it's installed for the user rather than the system).
pub fn config_without_logins(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let own = std::env::var_os("DOCKER_CONFIG").map(std::path::PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".docker")));
    let (plugins, link) = (own.map(|d| d.join("cli-plugins")), dir.join("cli-plugins"));
    if let Some(p) = plugins.filter(|p| p.is_dir())
        && std::fs::symlink_metadata(&link).is_err()
    {
        std::os::unix::fs::symlink(p, link)?;
    }
    Ok(())
}

/// A configuration without logins of this process's own, for pulls.
fn no_logins() -> anyhow::Result<&'static Path> {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    if DIR.get().is_none() {
        let dir = tempfile::Builder::new().prefix("roll-docker-no-logins-").tempdir().context("a Docker configuration without logins")?;
        config_without_logins(dir.path())?;
        let _ = DIR.set(dir);
    }
    Ok(DIR.get().expect("set above").path())
}

/// The daemon this process's `docker` reaches, as a `DOCKER_HOST`: the CLI's current context
/// names it in the configuration a tenant's commands don't read. None: the default socket (or
/// `DOCKER_HOST`, passed on with its `DOCKER_CERT_PATH`: a context's own TLS material isn't).
async fn daemon_host() -> Option<String> {
    static HOST: tokio::sync::OnceCell<Option<String>> = tokio::sync::OnceCell::const_new();
    HOST.get_or_init(|| async {
        if std::env::var_os("DOCKER_HOST").is_some() {
            return None;
        }
        docker(&["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).await.ok().map(|h| h.trim().to_string()).filter(|h| !h.is_empty())
    })
    .await
    .clone()
}

/// `docker` for a tenant's image under `config` ([`config_without_logins`]): the same daemon,
/// none of rolld's environment, none of the host's registry logins.
pub async fn tenant_cli(config: &Path) -> Command {
    let mut cmd = Command::new("docker");
    cmd.env_clear();
    for k in TENANT_CLI_ENV {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    if let Some(host) = daemon_host().await {
        cmd.env("DOCKER_HOST", host);
    }
    cmd.env("DOCKER_CONFIG", config).env("HOME", config).stdin(Stdio::null());
    cmd
}

/// The images this process pulled with no login: the ones a job may run. An image that's only
/// on this host proves nothing about who may have it (another preview's kept build, an image a
/// login of the node's once pulled).
static PULLED: std::sync::LazyLock<Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

/// The job's image on this host, pulled with no login the first time this process runs it (a
/// copy that's only here is never trusted): a pull the registry refuses is the table's `image`
/// ([`Couldnt`]), and so is one of roll's own names.
async fn ensure_image(image: &str) -> anyhow::Result<()> {
    if crate::config::rolls_own_image(image) {
        return Err(Couldnt::spec(About::Image, format!("{image} is one of roll's own names on a node, never an image to run")).into());
    }
    if PULLED.lock().contains(image) && docker(&["image", "inspect", "--format", "{{.Id}}", image]).await.is_ok() {
        return Ok(());
    }
    let out = tenant_cli(no_logins()?).await.args(["pull", "--quiet", image]).output().await.context("running docker")?;
    if out.status.success() {
        PULLED.lock().insert(image.to_string());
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
    if ci_runner::docker::start_refused_by_image(exit_code, error) { Couldnt::spec(About::Image, why) } else { Couldnt::roll(why) }
}

/// Make a job's container (nothing copied in yet): its image pulled when `pull` and missing, else
/// only one this host has.
async fn create(job: &Job, pull: bool) -> anyhow::Result<()> {
    let (cpus, memory) = node_size().await?;
    if job.cpus > cpus || u64::from(job.memory_mb) << 20 > memory {
        let why = format!("it asks for {} CPUs and {} MiB; this node has {cpus} CPUs and {} MiB", job.cpus, job.memory_mb, memory >> 20);
        return Err(Couldnt::spec(About::Size, why).into());
    }
    if pull {
        ensure_image(&job.image).await?;
    }
    // Where the tree is; an image built from the repo's own Dockerfile keeps its own.
    let workdir: Vec<String> = if job.own_image { Vec::new() } else { vec!["--workdir".into(), job.kind.workdir().into()] };
    // Never pulled here (with the node's logins): the image is on this host already, pulled
    // with none or built by roll.
    let mut args: Vec<String> = vec!["create".into(), "--name".into(), job.name.clone(), "--pull".into(), "never".into(), "--label".into(), format!("{LABEL}={}", job.kind.as_str())];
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
        // Its preview's own network: nothing published (the host reaches it at its address
        // there), roll's products at the network's gateway.
        Some(n) => {
            args.extend(["--network".into(), n.name.clone(), "--add-host".into(), format!("host.docker.internal:{}", n.gateway)]);
            // No route out: its resolver is TEST-NET-1 (RFC 5737, never routed). Docker's
            // embedded DNS still answers the network's own names, and an outside name
            // (`<secret>.attacker.example`) is never forwarded anywhere it could be read,
            // whatever the Docker version (from 26 Docker doesn't forward from an internal
            // network; before, it did, from the host).
            if n.closed {
                args.extend(["--dns".into(), "192.0.2.1".into()]);
            }
        }
        // A check of roll CI's: the checks' network, below.
        None if job.hardened => args.extend(["--add-host".into(), "host.docker.internal:host-gateway".into()]),
        // Never Docker's default network: every container on it reaches every other at its
        // address, so one project's code would read another's private preview around roll.
        None => bail!("{} was given no network of its own: a preview's container is never made on Docker's default network", job.name),
    }
    args.extend(workdir);
    match job.hardened {
        true => args.extend(Hardening::current().args(job.network.is_none()).await?),
        false => args.extend(preview_hardening(job)),
    }
    args.extend(limits(job.memory_mb, job.cpus));
    // Its own disk, where the storage driver holds a container to a size.
    let quota = match job.disk_bytes {
        Some(bytes) if tries_quota().await => Some(format!("size={bytes}")),
        _ => None,
    };
    let mut env: Vec<(String, String)> = Vec::new();
    // The volume the caller named: the repo's for the repo's own code, a preview's own for code
    // from outside it (docs/previews.md, "Shared images and caches"). None in an image built from
    // the repo's own Dockerfile.
    if let Some(cache) = job.cache.as_ref().filter(|_| !job.own_image).map(|c| &c.name) {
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
    if job.own_image && job.run.trim().is_empty() {
        // The image's own ENTRYPOINT and CMD.
        args.push(job.image.clone());
    } else {
        args.extend(["--entrypoint".into(), "sh".into(), job.image.clone(), "-c".into(), job.run.clone()]);
    }
    // The quota goes right after `create`: the first container made with one says whether this
    // node's driver has it (overlay2 refuses it anywhere but xfs with `pquota`).
    let with_quota: Option<Vec<String>> = quota.map(|q| args[..1].iter().cloned().chain(["--storage-opt".to_string(), q]).chain(args[1..].iter().cloned()).collect());
    let made = match &with_quota {
        Some(with) => match create_named(job, with, &by_name).await {
            Ok(()) => {
                let _ = DISK_BOUND.set(DiskBound::Quota);
                Ok(())
            }
            // Refused with it and made without: no quota here, and its size is watched instead.
            // Refused both ways: the error is the container's own, and nothing is decided.
            Err(_) if DISK_BOUND.get().is_none() => {
                let made = create_named(job, &args, &by_name).await;
                if made.is_ok() {
                    tracing::info!("this node's storage driver has no quota for a container's disk (--storage-opt size=): previews' services are watched instead");
                    let _ = DISK_BOUND.set(DiskBound::Watched);
                }
                made
            }
            Err(e) => Err(e),
        },
        None => create_named(job, &args, &by_name).await,
    };
    drop(file);
    made
}

/// `docker create` for `job` with `args`. The name can still be taken by a container whose
/// removal is under way (a stop just before this start: `rm -f` returns while Docker is still
/// removing it): removed again and tried twice more, a moment apart, before the start fails.
async fn create_named(job: &Job, args: &[String], by_name: &[(String, String)]) -> anyhow::Result<()> {
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut tries = 0;
    loop {
        match docker_with_env(&argv, by_name).await {
            Ok(_) => return Ok(()),
            Err(e) if tries < 2 && e.to_string().contains("is already in use") => {
                tries += 1;
                remove(&job.name).await;
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// What a committed image keeps of its container's environment (`docker commit --change`): each
/// variable the job set back to the base image's value, or blank where the base has none. A value
/// a start was given (a secret, a branch's password) never stays in the image, and a variable
/// dropped since reads as empty rather than as its old value in later starts.
fn kept_env(base: &[(String, String)], own: &[(String, String)]) -> Vec<String> {
    own.iter()
        .filter_map(|(k, v)| match base.iter().find(|(b, _)| b == k) {
            Some((_, b)) if b == v => None,
            Some((_, b)) if !b.contains('\n') => Some(format!("ENV {k}={}", dockerfile_quoted(b))),
            _ => Some(format!("ENV {k}=\"\"")),
        })
        .collect()
}

/// A value in a Dockerfile instruction: double-quoted, with no variable substituted.
fn dockerfile_quoted(v: &str) -> String {
    let mut out = String::from("\"");
    for c in v.chars() {
        if matches!(c, '"' | '\\' | '$') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// What a kept build's image is labelled ([`LABEL`]), with its preview (`.change`), service,
/// revision, bytes and when it was made. One a project's previews share ([`BuildRef::shared`])
/// has no `.change`: its project (`.project`), its key (`.shared`) and whose code built it
/// (`.trust`: `repo`, the only code a shared build is ever made from).
pub const BUILD_KIND: &str = "preview-image";

/// Whose a kept build is, as its image's labels say it ([`build_label`]).
fn build_owner(of: &BuildRef) -> Vec<(String, String)> {
    match &of.shared {
        None => vec![(build_label("change"), of.change.clone())],
        Some(key) => vec![(build_label("project"), of.change.clone()), (build_label("shared"), key.clone()), (build_label("trust"), "repo".into())],
    }
}

fn build_label(k: &str) -> String {
    format!("{LABEL}.{k}")
}

/// A part of an image's name: lowercase letters and digits, anything else a single `-`, at most
/// `max` long.
fn name_part(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let mut out: String = out.chars().take(max).collect();
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// The image a build is kept as: every one starts with `roll-previews-build-`. One a project's
/// previews share is named for its key, whole (`roll-previews-build-shared-<key>-…`: no
/// preview's id reads so), never for a preview.
pub fn build_image(of: &BuildRef) -> String {
    let tag = name_part(&of.revision, 100);
    let whose = match &of.shared {
        None => name_part(&of.change, 40),
        Some(key) => format!("shared-{}", name_part(key, 64)),
    };
    format!("roll-previews-build-{whose}-{}:{}", name_part(&of.service, 40), if tag.is_empty() { "none".into() } else { tag })
}

/// A build context past what one may hold ([`copy_context`]).
#[derive(Debug)]
pub struct ContextTooLarge(pub String);

impl std::fmt::Display for ContextTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ContextTooLarge {}

/// The most files, folders and links a build context holds.
pub const CONTEXT_MAX_ENTRIES: usize = 1_000_000;

/// `from` copied into `to` (made here) as a Dockerfile build's context: folders, regular files
/// (with their modes) and links as links, never followed. A pushed tree is hostile, and a link
/// followed here would put a file of the host in the context. At most `max_bytes` of files and
/// [`CONTEXT_MAX_ENTRIES`] entries: past either it stops, a [`ContextTooLarge`].
pub fn copy_context(from: &Path, to: &Path, max_bytes: u64) -> std::io::Result<()> {
    let too_large = |what: String| std::io::Error::other(ContextTooLarge(what));
    std::fs::create_dir_all(to)?;
    let (mut bytes, mut entries) = (0u64, 0usize);
    let mut dirs = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((src, dst)) = dirs.pop() {
        for entry in std::fs::read_dir(&src)? {
            let entry = entry?;
            let (kind, at) = (entry.file_type()?, dst.join(entry.file_name()));
            entries += 1;
            if entries > CONTEXT_MAX_ENTRIES {
                return Err(too_large(format!("its build context holds more than {CONTEXT_MAX_ENTRIES} files")));
            }
            if kind.is_symlink() {
                std::os::unix::fs::symlink(std::fs::read_link(entry.path())?, &at)?;
            } else if kind.is_dir() {
                std::fs::create_dir(&at)?;
                dirs.push((entry.path(), at));
            } else if kind.is_file() {
                bytes = bytes.saturating_add(entry.metadata()?.len());
                if bytes > max_bytes {
                    return Err(too_large(format!("its build context is larger than {} MiB", max_bytes >> 20)));
                }
                std::fs::copy(entry.path(), &at)?;
            }
        }
    }
    Ok(())
}

/// The names images are being built under by this process ([`Isolation::build_image`]): between
/// its load and its kept name an image is nobody's kept build yet, and a sweep that took it for a
/// stopped build's leftover would remove it under the build. One left by a process that's gone
/// is in no such list, and goes.
static BUILDING: std::sync::LazyLock<Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

/// A name in [`BUILDING`] for as long as its build is held.
struct Building(String);

impl Building {
    fn new(name: &str) -> Building {
        BUILDING.lock().insert(name.to_string());
        Building(name.to_string())
    }
}

impl Drop for Building {
    fn drop(&mut self) {
        BUILDING.lock().remove(&self.0);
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
        create(job, true).await?;
        docker(&["cp", &format!("{}/.", tree.display()), &format!("{}:{}", job.name, job.kind.workdir())]).await?;
        Ok(())
    }

    fn can(&self) -> Can {
        Can::ALL
    }

    async fn keep_build(&self, name: &str, of: &BuildRef) -> anyhow::Result<()> {
        // The bytes it adds: the container's own layer.
        let bytes = docker(&["container", "inspect", "--size", "--format", "{{.SizeRw}}", name]).await?;
        let (own, base) = (docker(&["container", "inspect", "--format", "{{json .Config.Env}}", name]).await?, docker(&["container", "inspect", "--format", "{{.Config.Image}}", name]).await?);
        let base_env = docker(&["image", "inspect", "--format", "{{json .Config.Env}}", &base]).await?;
        let parse = |j: &str| -> Vec<(String, String)> {
            serde_json::from_str::<Option<Vec<String>>>(j).ok().flatten().unwrap_or_default().into_iter().filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_string(), v.to_string()))).collect()
        };
        let made = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let mut labels = vec![(LABEL.to_string(), BUILD_KIND.to_string()), (build_label("service"), of.service.clone()), (build_label("revision"), of.revision.clone())];
        labels.extend(build_owner(of));
        let mut changes: Vec<String> = labels.iter().map(|(k, v)| format!("LABEL {k}={}", dockerfile_quoted(v))).collect();
        changes.push(format!("LABEL {}={made}", build_label("made")));
        changes.push(format!("LABEL {}={}", build_label("bytes"), bytes.trim()));
        changes.extend(kept_env(&parse(&base_env), &parse(&own)));
        let mut args: Vec<&str> = vec!["commit"];
        for c in &changes {
            args.extend(["--change", c]);
        }
        let image = build_image(of);
        args.extend([name, &image]);
        docker(&args).await.map(|_| ())
    }

    async fn has_build(&self, of: &BuildRef) -> bool {
        docker(&["image", "inspect", "--format", "{{.Id}}", &build_image(of)]).await.is_ok()
    }

    /// From the build's image, nothing pulled.
    async fn create(&self, job: &Job, from: &BuildRef) -> anyhow::Result<()> {
        create(&Job { image: build_image(from), ..job.clone() }, false).await
    }

    /// This daemon's only: with no home ([`set_home`]) it can't tell whose an image is, so none.
    /// A preview's are the ones labelled with it: a shared build has no such label.
    async fn builds(&self, change: Option<&str>) -> Vec<KeptBuild> {
        let Some(home) = home_label() else { return Vec::new() };
        let mut args = vec!["image".to_string(), "ls".into(), "-q".into(), "--no-trunc".into(), "--filter".into(), format!("label={LABEL}={BUILD_KIND}"), "--filter".into(), format!("label={home}")];
        if let Some(c) = change {
            args.extend(["--filter".into(), format!("label={}={c}", build_label("change"))]);
        }
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let Ok(ids) = docker(&argv).await else { return Vec::new() };
        let mut ids: Vec<&str> = ids.split_whitespace().collect();
        ids.dedup();
        if ids.is_empty() {
            return Vec::new();
        }
        let mut argv = vec!["image", "inspect", "--format", "{{.Id}} {{.Size}} {{json .RepoTags}} {{json .Config.Labels}}"];
        argv.extend(&ids);
        let Ok(out) = docker(&argv).await else { return Vec::new() };
        out.lines()
            .filter_map(|l| {
                let mut parts = l.splitn(4, ' ');
                let (id, size, names, labels) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
                let names: Vec<String> = serde_json::from_str::<Option<_>>(names).ok().flatten().unwrap_or_default();
                // A build of this process's under way: not a kept build yet, nor a leftover.
                if names.iter().any(|n| BUILDING.lock().contains(n)) {
                    return None;
                }
                let labels: std::collections::BTreeMap<String, String> = serde_json::from_str::<Option<_>>(labels).ok().flatten().unwrap_or_default();
                let of = |k: &str| labels.get(&build_label(k)).cloned().unwrap_or_default();
                let shared = labels.get(&build_label("shared")).cloned();
                let build = BuildRef { change: of(if shared.is_some() { "project" } else { "change" }), service: of("service"), revision: of("revision"), shared };
                let name = build_image(&build);
                Some(KeptBuild {
                    id: id.to_string(),
                    // Not under its ref's name: a later image of that name replaced it, or it
                    // never got it (a build that stopped before its image was checked).
                    current: names.iter().any(|n| *n == name || n.ends_with(&format!("/{name}"))),
                    of: build,
                    // What a build added to its base image; an image built from a Dockerfile
                    // counts whole (which of its layers another image shares isn't known).
                    bytes: of("bytes").parse().unwrap_or_else(|_| size.parse().unwrap_or(0)),
                    made_ms: of("made").parse().unwrap_or(0),
                })
            })
            .collect()
    }

    async fn remove_build(&self, id: &str) -> bool {
        // Never forced: an image a container still uses stays.
        docker(&["image", "rm", id]).await.is_ok()
    }

    /// `docker buildx build` on the caller's builder ([`ImageBuilder`]: a BuildKit of its own,
    /// on a network whose only way out is a proxy to public hosts), the context sent to it (a
    /// copy, nothing mounted), no secret, SSH agent or entitlement, every base image pulled from
    /// its registry with no login (the builder has none of this host's images). The image is
    /// loaded under a name of the build's own, and gets its kept name only once it's whole and
    /// within the bound: a build that stops in between leaves no image a start would run.
    async fn build_image(&self, b: &ImageBuild<'_>, tail: Arc<Mutex<Tail>>) -> anyhow::Result<i32> {
        let Some(on) = b.builder else { bail!("a Dockerfile is never built on the daemon's own BuildKit: no builder was given") };
        let image = build_image(b.of);
        let building = format!("roll-previews-building-{}:{}", random_suffix(), image.rsplit(':').next().unwrap_or("none"));
        let _held = Building::new(&building);
        let made = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        // Said on the command line, so they win over the Dockerfile's own and its bases' labels.
        // `bytes` isn't a number: the image counts whole ([`Isolation::builds`]).
        let mut labels = vec![
            format!("{LABEL}={BUILD_KIND}"),
            format!("{}={}", build_label("service"), b.of.service),
            format!("{}={}", build_label("revision"), b.of.revision),
            format!("{}={made}", build_label("made")),
            format!("{}=image", build_label("bytes")),
        ];
        labels.extend(build_owner(b.of).into_iter().map(|(k, v)| format!("{k}={v}")));
        labels.extend(home_label());
        let mut cmd = tenant_cli(&on.config).await;
        cmd.env("BUILDX_NO_DEFAULT_ATTESTATIONS", "1");
        cmd.args(["buildx", "build", "--builder", &on.name, "--progress", "plain", "--pull", "--load", "--network", if b.closed { "none" } else { "default" }, "--tag", &building, "--file"]).arg(b.dockerfile);
        for l in &labels {
            cmd.args(["--label", l]);
        }
        // Its steps' only way out, as the variables every package manager reads. A closed
        // build's steps have no network at all.
        if !b.closed {
            for k in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
                cmd.arg("--build-arg").arg(format!("{k}={}", on.proxy));
            }
        }
        // `--build-arg K` (no `=`) reads the value from the CLI's environment.
        for (k, v) in b.args {
            cmd.env(k, v).args(["--build-arg", k]);
        }
        let mut child = cmd.arg(b.context).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().context("running docker buildx build")?;
        let out = tokio::spawn(drain(child.stdout.take().expect("piped"), tail.clone()));
        let err = tokio::spawn(drain(child.stderr.take().expect("piped"), tail));
        let status = match tokio::time::timeout(b.timeout, child.wait()).await {
            Ok(s) => s?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = docker(&["image", "rm", &building]).await;
                bail!("it didn't finish within {}s", b.timeout.as_secs());
            }
        };
        let _ = (out.await, err.await);
        if !status.success() {
            return Ok(status.code().unwrap_or(-1));
        }
        let sized = docker(&["image", "inspect", "--format", "{{.Size}}", &building]).await.and_then(|s| s.trim().parse::<u64>().context("the built image's size"));
        let kept = match sized {
            Ok(bytes) if bytes > b.max_bytes => Err(anyhow::anyhow!("its image is {} MiB, more than a preview's image may be ({} MiB)", bytes >> 20, b.max_bytes >> 20)),
            Ok(_) => docker(&["tag", &building, &image]).await.map(|_| ()),
            Err(e) => Err(e),
        };
        // Its own name goes either way: the image stays only under its kept name.
        let _ = docker(&["image", "rm", &building]).await;
        kept.map(|()| 0)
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

    /// A worker's container was made with no port published (its job has none): it only starts.
    async fn start_worker(&self, name: &str) -> anyhow::Result<()> {
        docker(&["start", name]).await.map(drop)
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

    async fn drop_cache(&self, cache: &crate::isolation::Cache) {
        let _ = docker(&["volume", "rm", "-f", &cache.name]).await;
    }

    async fn oom_killed(&self, name: &str) -> bool {
        docker(&["inspect", "-f", "{{.State.OOMKilled}}", name]).await.is_ok_and(|s| s == "true")
    }

    async fn network(&self, of: &str, closed: bool) -> anyhow::Result<Option<crate::isolation::Network>> {
        preview_network(of, POOL.get().copied().unwrap_or(NETWORKS), closed).await.map(Some)
    }

    async fn remove_network(&self, of: &str) {
        remove_preview_networks(of).await
    }

    /// Nothing to watch where the storage driver's quota holds it ([`DiskBound::Quota`]); else
    /// the size of the container's own layer, as Docker measures it.
    async fn over_disk(&self, name: &str, max: u64) -> Option<u64> {
        if disk_bound() == Some(DiskBound::Quota) {
            return None;
        }
        let bytes: u64 = docker(&["container", "inspect", "--size", "--format", "{{.SizeRw}}", name]).await.ok()?.trim().parse().ok()?;
        (bytes > max).then_some(bytes)
    }
}

