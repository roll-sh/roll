//! Instances as containers on this host, through the `docker` CLI (one node and development).
//!
//! - A container is created at deploy time with its port published on a loopback port chosen
//!   then, so a wake is `docker start` and nothing else (no create, no `docker port`).
//! - Variables go in as values of the Engine API's create call (`Env`): never argv, never a file,
//!   and multi-line values work. Over the CLI (a daemon that isn't a local socket) they go in
//!   through an `--env-file` written 0600 and removed right after the create.
//! - Capabilities no app needs are dropped ([`CAP_DROP`]); `no-new-privileges`, a pids limit and
//!   memory without swap bound the rest.
//! - Suspending is `docker pause` (the cgroup freezer): memory stays, CPU stops, and `unpause`
//!   answers in milliseconds.
//! - CPU and memory come straight from the container's cgroup (`cpu.stat`, `memory.current`),
//!   which costs a file read, not a `docker stats` call.
//! - A wake's calls (start, unpause, logs, inspect, wait, stop) go straight to the daemon's socket
//!   ([`Engine`]) when it's local: no `docker` process per call. Everything made at deploy time
//!   (pull, create, build, networks) stays on the CLI.
//! - `ROLL_APPS_DOCKER_RUNTIME` (gVisor's `runsc`) is the OCI runtime of every container that
//!   runs a customer's code or reads its bytes; [`Runtime::check_node`] refuses a start when the
//!   daemon has no runtime of that name, and probes the cloud's metadata endpoint from an
//!   instances' network ([`metadata_probe`]).

use super::engine::Engine;
use super::{BuildJob, Builder, InstanceSpec, LABEL, MetadataEndpoint, Runtime, Usage, free_port};
use crate::logs::{LogSink, Stream, pump};
use anyhow::{Context, bail};
use async_trait::async_trait;
use parking_lot::Mutex;
use roll_net::isolated;
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;

/// A `docker` call that should be quick: a hung daemon fails it after a minute.
pub async fn docker(args: &[&str]) -> anyhow::Result<String> {
    docker_within(args, Some(Duration::from_secs(60))).await
}

pub async fn docker_within(args: &[&str], within: Option<Duration>) -> anyhow::Result<String> {
    tracing::debug!(?args, "docker");
    let run = Command::new("docker").args(args).stdin(Stdio::null()).kill_on_drop(true).output();
    let out = match within {
        Some(d) => tokio::time::timeout(d, run).await.map_err(|_| anyhow::anyhow!("docker {} didn't finish within {} s", args.first().unwrap_or(&""), d.as_secs()))?,
        None => run.await,
    }
    .context("running docker")?;
    if !out.status.success() {
        bail!("docker {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub async fn available() -> bool {
    docker(&["info", "--format", "{{.ServerVersion}}"]).await.is_ok()
}

#[derive(Default)]
struct Known {
    /// Container name → (full id, published host port, CPU limit in nano-CPUs).
    containers: HashMap<String, (String, Option<u16>, Option<i64>)>,
    /// Instance → its sandbox's network, while the sandbox runs.
    sandboxes: HashMap<String, Sandbox>,
    /// Instance → its waker: listening, with the connections its network had accepted when it
    /// was armed (`Some`), or not armed (`None`). Absent: not known (an earlier process's).
    wakers: HashMap<String, Option<u64>>,
    /// Instance → the connections its network had accepted when it went to sleep, or when it
    /// was last asked about callers ([`super::Runtime::take_callers`]).
    marks: HashMap<String, u64>,
    /// Instance → its sidecars' containers ([`InstanceSpec::sidecars`]), by name.
    sidecars: HashMap<String, Vec<String>>,
}

/// Where to read who's at an instance's port: its sandbox's process (`/proc/<pid>/net`), the
/// app's port, and the host's addresses on its network.
#[derive(Clone)]
struct Sandbox {
    /// Its container's id: what its pid's cgroup names while it's still the sandbox.
    id: String,
    pid: u32,
    port: u16,
    host: Vec<std::net::IpAddr>,
}

impl Sandbox {
    /// Whether its pid is still the sandbox's (after a Docker restart it may be another
    /// process's, and its numbers another network's): its cgroup names the container.
    fn alive(&self) -> bool {
        std::fs::read_to_string(format!("/proc/{}/cgroup", self.pid)).is_ok_and(|c| c.contains(&self.id))
    }

    /// Its `tcp` and `tcp6` tables (empty when the sandbox is gone).
    fn tables(&self) -> (String, String) {
        let read = |f: &str| std::fs::read_to_string(format!("/proc/{}/net/{f}", self.pid)).unwrap_or_default();
        (read("tcp"), read("tcp6"))
    }

    /// Whether something listens on the app's port (the app, or the waker): a dear read.
    fn listening(&self) -> bool {
        let (tcp, tcp6) = self.tables();
        super::netns::listening(&tcp, &tcp6, self.port)
    }

    /// The connections its network has accepted: a cheap read.
    fn accepted(&self) -> Option<u64> {
        super::netns::passive_opens(&std::fs::read_to_string(format!("/proc/{}/net/snmp", self.pid)).ok()?)
    }
}

pub struct Docker {
    known: Mutex<Known>,
    /// Where env files are written for the moment of a create.
    scratch: PathBuf,
    /// The daemon's socket, when it's on this host.
    engine: Option<Engine>,
    /// A web instance's network lives in a sandbox container made with it ([`sandbox_name`]):
    /// a wake starts only the app, which joins the sandbox's network namespace, so Docker sets
    /// no network up on the wake's path. `ROLL_APPS_NETNS=0` turns it off.
    netns: bool,
    /// Links to this host's loopback, served to containers through relays ([`super::links`]):
    /// with the daemon on this host, except on macOS (Docker Desktop's `host.docker.internal`
    /// reaches the host's loopback itself) or with `ROLL_APPS_LINK_RELAY=0`.
    links: Option<super::links::Links>,
    /// Egress proxies for closed environments ([`super::egress`]), served to them through relays
    /// as links are (so only where links are).
    egress: Option<super::egress::Proxies>,
    /// How rolld reaches closed web instances ([`super::ingress`]): their networks have no
    /// address of the host's, so their sandboxes answer on a unix socket instead.
    ingress: Option<super::ingress::Ingress>,
    /// The OCI runtime of every container that runs a customer's code or reads its bytes
    /// (`ROLL_APPS_DOCKER_RUNTIME`: gVisor's `runsc`): instances and their sidecars, cron runs,
    /// jobs, pre-deploy and teardown commands, sandboxes, and what reads an image's files or a
    /// volume. None: the daemon's default. roll's own helpers (network sandboxes, wakers, relays)
    /// run no customer code and keep the default.
    oci_runtime: Option<String>,
    /// What the metadata probe found ([`Runtime::check_node`]).
    metadata: Arc<Mutex<MetadataEndpoint>>,
    /// Where every network it makes takes its subnet (`ROLL_APPS_NETWORKS`; [`super::subnets`]).
    networks: super::subnets::NetworkPool,
    /// `sh.roll.apps.home=<dir>` on every container, volume and network it makes: this home's,
    /// told from another rolld's on the same host (its networks pruned at start when nothing is
    /// on them). BuildKit's builders can't take a label (buildx makes their containers).
    home_label: String,
    /// Where each sandbox's traffic counter writes ([`super::flows`]): `<dir>/<instance>/`.
    /// Kept across restarts, as the helpers are.
    flows_dir: PathBuf,
    /// The counter's image is being pulled (once, off any instance's path).
    flows_pulling: Arc<std::sync::atomic::AtomicBool>,
}

/// The label naming the rolld home a container, volume or network was made by.
pub const HOME_LABEL: &str = "sh.roll.apps.home";

/// A network `name` on a free `/size` of `pool`, labelled `home_label`, with `args` (labels,
/// options) before its name. "already exists" is the caller's to judge.
async fn create_network(pool: &super::subnets::NetworkPool, home_label: &str, name: &str, size: u8, args: &[&str]) -> anyhow::Result<()> {
    super::subnets::create(pool, size, super::subnets::used, |subnet| async move {
        let base = ["network", "create", "--subnet", subnet.as_str(), "--label", home_label];
        // Its gateway is named, as not every Docker says which one it chose ([`gateway`] reads
        // it). An isolated one has none.
        let at = super::subnets::gateway(&subnet).filter(|_| !args.contains(&isolated::OPTIONS[1]));
        let named = at.as_deref().map_or_else(Vec::new, |g| vec!["--gateway", g]);
        docker(&[&base[..], &named, args, &[name]].concat()).await.map(drop)
    })
    .await
}

/// Whether a second container can join a container's network namespace under `runtime` and
/// find its network there (the network sandbox, the waker, sidecars, `dial`'s relay): the
/// kernel's runtimes, yes; gVisor's `runsc` (and VM runtimes such as Kata) take the namespace's
/// addresses into a network stack of their own, so a joined container finds nothing.
fn shares_netns(runtime: Option<&str>) -> bool {
    runtime.is_none_or(|r| matches!(r, "runc" | "crun" | "youki" | "io.containerd.runc.v2"))
}

/// Network sandboxes on unless `ROLL_APPS_NETNS=0`; with no say, on where the runtime
/// [`shares_netns`].
fn netns_wanted(runtime: Option<&str>) -> bool {
    std::env::var("ROLL_APPS_NETNS").map_or_else(|_| shares_netns(runtime), |v| v != "0")
}

/// The sandbox holding `instance`'s network, its aliases and its published port.
pub fn sandbox_name(instance: &str) -> String {
    format!("{instance}-net")
}

/// A container's last log lines, for an error: what looks like a key (44 characters of base64)
/// is left out.
async fn docker_logs_tail(name: &str) -> String {
    let out = Command::new("docker").args(["logs", "--tail", "5", name]).stdin(Stdio::null()).output().await.map(|o| format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))).unwrap_or_default();
    let words: Vec<String> = out.split_whitespace().map(|w| if w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '+' && c != '/' && c != '=').len() >= 43 { "[redacted]".to_string() } else { w.to_string() }).collect();
    let line = words.join(" ");
    line.chars().take(300).collect()
}

/// The traffic counter in `instance`'s sandbox ([`super::flows`]).
pub fn flows_name(instance: &str) -> String {
    format!("{instance}-flows")
}

/// The waker in `instance`'s sandbox: it listens on the app's port while the app is stopped,
/// takes the first private caller, and hands that connection to the app once it listens.
pub fn waker_name(instance: &str) -> String {
    format!("{instance}-wake")
}

impl Docker {
    /// [`super::Runtime::create`]'s container (and its sandbox and waker).
    async fn create_container(&self, spec: &InstanceSpec) -> anyhow::Result<()> {
        if let (Some(links), Some(net)) = (&self.links, &spec.network) {
            // Only ports this node serves: those come from roll's own link URLs, on ports roll's
            // products listen on. A variable can name any `roll-link-<port>:`; that makes no relay.
            for port in super::links::ports(&spec.vars).into_iter().filter(|p| links.serves(*p)) {
                ensure_relay(links, net, port, &self.home_label).await?;
            }
        }
        // Its volume made here, labelled, rather than by Docker as it mounts it (unlabelled).
        if let Some((vol, _)) = &spec.volume {
            self.ensure_volume(vol, Some(&spec.service)).await?;
        }
        // A closed instance publishes nothing (Docker publishes no port from a network with no
        // route out): it's reached at its address there, and the host at the network's gateway.
        let host_port = match spec.port {
            Some(_) if !spec.closed => Some(free_port()?),
            _ => None,
        };
        // Other ports a domain sends to: published on loopback as the main one is.
        let mut extra = Vec::new();
        if host_port.is_some() {
            for p in spec.ports.iter().filter(|p| Some(**p) != spec.port) {
                extra.push((*p, free_port()?));
            }
        }
        let host_gateway = match (&spec.network, spec.closed) {
            (Some(net), true) => gateway(net).await,
            _ => Some("host-gateway".to_string()),
        };
        if let Some(engine) = &self.engine {
            // A web instance on a network: its network first, in a sandbox that runs from now on.
            if self.netns
                && let (Some(_), Some(_)) = (spec.port, &spec.network)
            {
                let sandbox = sandbox_name(&spec.name);
                // A closed one answers rolld on a socket ([`super::ingress`]).
                let ingress = match (self.ingress_for(spec), &self.ingress) {
                    (true, Some(i)) => Some(i.prepare(&sandbox).context("the closed sandbox's socket directory")?),
                    _ => None,
                };
                let ing = ingress.as_ref().map(|(d, u, g)| (d.as_path(), *u, *g));
                let made = async {
                    let config = self.homed(sandbox_config(spec, host_port, &extra, host_gateway.as_deref(), ing));
                    match engine.create(&sandbox, &config).await {
                        // The relay's image isn't here yet: pulled once.
                        Err(e) if ing.is_some() && e.to_string().contains("No such image") => {
                            docker_within(&["pull", "-q", super::links::IMAGE], Some(Duration::from_secs(300))).await?;
                            engine.create(&sandbox, &config).await?;
                        }
                        r => {
                            r?;
                        }
                    }
                    engine.start(&sandbox).await
                }
                .await;
                match made {
                    Ok(()) => match engine.create(&spec.name, &self.homed(self.under_runtime(joined(engine_config(spec, None, &[], None)?, &sandbox)))).await {
                        Ok(id) => {
                            self.known.lock().containers.insert(spec.name.clone(), (id, host_port, Some(nanos(spec.cpu))));
                            // Without a waker a stopped instance only wakes through rolld.
                            if let Err(e) = engine.create(&waker_name(&spec.name), &self.homed(waker_config(spec, &sandbox))).await {
                                tracing::debug!(instance = %spec.name, error = %e, "apps: no waker; private callers can't wake it");
                            }
                            self.create_flows(engine, spec, &sandbox);
                            return Ok(());
                        }
                        Err(e) => {
                            let _ = docker(&["rm", "-f", "-v", &sandbox]).await;
                            if !e.to_string().contains("No such image") {
                                return Err(e);
                            }
                        }
                    },
                    // A closed one has no other way to be reached: no instance without it.
                    Err(e) if ing.is_some() => {
                        let _ = docker(&["rm", "-f", "-v", &sandbox]).await;
                        return Err(e.context("the closed instance's network sandbox"));
                    }
                    // No sandbox (its image isn't here yet, say): the instance holds its own
                    // network, as before.
                    Err(e) => {
                        tracing::debug!(sandbox, error = %e, "apps: no network sandbox; the instance holds its own");
                        let _ = docker(&["rm", "-f", "-v", &sandbox]).await;
                    }
                }
            }
            match engine.create(&spec.name, &self.homed(self.under_runtime(engine_config(spec, host_port, &extra, host_gateway.as_deref())?))).await {
                Ok(id) => {
                    self.known.lock().containers.insert(spec.name.clone(), (id, host_port, Some(nanos(spec.cpu))));
                    return Ok(());
                }
                // An image this host no longer has: the CLI pulls it on create.
                Err(e) if e.to_string().contains("No such image") => {}
                Err(e) => return Err(e),
            }
        }
        let mut args: Vec<String> = vec![
            "create".into(),
            "--name".into(),
            spec.name.clone(),
            "--label".into(),
            format!("{LABEL}={}", spec.service),
            "--label".into(),
            format!("{LABEL}.env={}", spec.env),
            "--label".into(),
            format!("{LABEL}.deployment={}", spec.deployment),
            "--label".into(),
            self.home_label.clone(),
            "--memory".into(),
            format!("{}m", spec.memory_mb),
            "--memory-swap".into(),
            format!("{}m", spec.memory_mb),
            // Started with the boost; `settle` sets the limit once it answers.
            "--cpus".into(),
            format!("{}", boost(spec.cpu)),
            "--label".into(),
            format!("{LABEL}.cpu={}", nanos(spec.cpu)),
            "--pids-limit".into(),
            "4096".into(),
            "--security-opt".into(),
            "no-new-privileges".into(),
            "--restart".into(),
            "no".into(),
            // A tiny init as PID 1: signals reach the app (a stop takes milliseconds, not the
            // grace period) and zombies are reaped.
            "--init".into(),
            "--log-driver".into(),
            "local".into(),
        ];
        args.extend(self.runtime_args().into_iter().map(String::from));
        if let Some(g) = &host_gateway {
            args.extend(["--add-host".into(), format!("host.docker.internal:{g}")]);
        }
        if let (Some(p), true) = (spec.port, spec.closed) {
            args.extend(["--label".into(), format!("{LABEL}.closed={p}")]);
        }
        for c in CAP_DROP {
            args.extend(["--cap-drop".into(), c.into()]);
        }
        if let (Some(p), Some(hp)) = (spec.port, host_port) {
            args.extend(["--publish".into(), format!("127.0.0.1:{hp}:{p}"), "--label".into(), format!("{LABEL}.port={p}")]);
            for (cp, hp) in &extra {
                args.extend(["--publish".into(), format!("127.0.0.1:{hp}:{cp}")]);
            }
            // A UDP service's port over UDP too, on any free loopback port (the relay reads it).
            if spec.udp {
                args.extend(["--publish".into(), format!("127.0.0.1::{p}/udp")]);
            }
        }
        if let Some(net) = &spec.network {
            args.extend(["--network".into(), net.clone()]);
            for a in &spec.aliases {
                args.extend(["--network-alias".into(), a.clone()]);
            }
        }
        if let Some((vol, mount)) = &spec.volume {
            args.extend(["--volume".into(), format!("{vol}:{mount}")]);
        }
        if let Some(h) = &spec.health {
            let s = |d: Duration| format!("{}ms", d.as_millis());
            args.extend([
                "--health-cmd".into(),
                h.command.clone(),
                "--health-interval".into(),
                s(h.every),
                "--health-timeout".into(),
                s(h.every.min(Duration::from_secs(30))),
                "--health-retries".into(),
                h.failures.to_string(),
                "--health-start-period".into(),
                s(h.start),
            ]);
        }
        // The env file: KEY=VALUE lines; docker reads values verbatim (no quoting), so values
        // with a newline can't go this way.
        tokio::fs::create_dir_all(&self.scratch).await?;
        let env_path = self.scratch.join(format!("{}.env", spec.name));
        let mut env = String::new();
        for (k, v) in &spec.vars {
            if v.contains('\n') {
                bail!("variable {k} has a line break, which a container's environment can't take from an env file");
            }
            env.push_str(&format!("{k}={v}\n"));
        }
        write_private(&env_path, env.as_bytes()).await?;
        args.extend(["--env-file".into(), env_path.display().to_string()]);
        match &spec.command {
            Some(cmd) => args.extend(["--entrypoint".into(), "sh".into(), spec.image.clone(), "-c".into(), cmd.clone()]),
            None => args.push(spec.image.clone()),
        }
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let made = docker(&argv).await;
        let _ = tokio::fs::remove_file(&env_path).await;
        let id = made?;
        self.known.lock().containers.insert(spec.name.clone(), (id, host_port, Some(nanos(spec.cpu))));
        Ok(())
    }


    pub fn new(scratch: PathBuf) -> Docker {
        // Env files a stopped process left behind (they hold variables' values).
        let _ = std::fs::remove_dir_all(&scratch);
        let oci_runtime = std::env::var("ROLL_APPS_DOCKER_RUNTIME").ok().map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        let netns = netns_wanted(oci_runtime.as_deref());
        let engine = Engine::local();
        let relay = engine.is_some() && !cfg!(target_os = "macos") && std::env::var("ROLL_APPS_LINK_RELAY").map_or(true, |v| v != "0");
        let links = relay.then(|| super::links::Links::new(scratch.with_file_name("links")));
        if !relay {
            tracing::warn!("apps: no egress proxies with this Docker (remote, macOS or ROLL_APPS_LINK_RELAY=0): builds run on the daemon's default network, which reaches what this host reaches, and closed environments can't build");
        }
        // Listed hosts on private addresses too: local development and tests only.
        let private = std::env::var("ROLL_APPS_EGRESS_ALLOW_PRIVATE").is_ok_and(|v| v == "1");
        let egress = relay.then(|| super::egress::Proxies::new(scratch.with_file_name("egress"), private));
        let ingress = relay.then(|| super::ingress::Ingress::new(scratch.with_file_name("ingress")));
        let home_label = format!("{HOME_LABEL}={}", scratch.parent().unwrap_or(&scratch).display());
        let networks = super::subnets::NETWORKS;
        let flows_dir = scratch.with_file_name("flows");
        Docker { known: Mutex::new(Known::default()), scratch, engine, netns, links, egress, ingress, oci_runtime, metadata: Arc::new(Mutex::new(MetadataEndpoint::Unchecked)), networks, home_label, flows_dir, flows_pulling: Arc::default() }
    }

    /// Whether web instances get a traffic counter in their sandbox ([`super::flows`]): with
    /// sandboxes and the Engine API, unless `ROLL_APPS_FLOWS=0`.
    fn flows_on(&self) -> bool {
        self.netns && self.engine.is_some() && shares_netns(self.oci_runtime.as_deref()) && std::env::var("ROLL_APPS_FLOWS").map_or(true, |v| v != "0")
    }

    /// `instance`'s counter's directory, made for it: `0733` (its root, with no capability to
    /// override permissions, writes and renames there) under a `0700` one only rolld enters.
    fn flows_dir_for(&self, instance: &str) -> std::io::Result<PathBuf> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.flows_dir)?;
        let d = self.flows_dir.join(instance);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::DirBuilder::new().mode(0o733).create(&d)?;
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o733))?;
        Ok(d)
    }

    /// The traffic counter in a new web instance's sandbox, made and started off the instance's
    /// path. Its image not here yet: pulled once in the background, and this instance goes
    /// uncounted. Never fails the instance.
    fn create_flows(&self, engine: &Engine, spec: &InstanceSpec, sandbox: &str) {
        if !self.flows_on() {
            return;
        }
        let dir = match self.flows_dir_for(&spec.name) {
            Ok(d) => d,
            Err(e) => return tracing::warn!(instance = %spec.name, error = %e, "apps: no traffic counter (its directory)"),
        };
        // Made and started off the instance's create path: a new instance never waits on its
        // counter. Removed with its instance (`remove`); one made after that has no sandbox to join.
        let (name, config, instance) = (flows_name(&spec.name), self.homed(flows_config(spec, sandbox, &dir)), spec.name.clone());
        let (engine, pulling) = (engine.clone(), self.flows_pulling.clone());
        tokio::spawn(async move {
            match engine.create(&name, &config).await {
                Ok(_) => {
                    if let Err(e) = engine.start(&name).await {
                        tracing::debug!(name, error = %e, "apps: the traffic counter didn't start");
                    }
                }
                Err(e) if e.to_string().contains("No such image") => {
                    if !pulling.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        if let Err(e) = docker_within(&["pull", "-q", super::flows::IMAGE], Some(Duration::from_secs(600))).await {
                            tracing::warn!(error = %e, "apps: the traffic counter's image didn't pull");
                        }
                        pulling.store(false, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                Err(e) => tracing::debug!(instance, error = %e, "apps: no traffic counter"),
            }
        });
    }

    /// Its networks' subnets from `pool` (`ROLL_APPS_NETWORKS`) instead of `10.252.0.0/16`.
    pub fn with_networks(mut self, pool: super::subnets::NetworkPool) -> Docker {
        self.networks = pool;
        self
    }

    /// Networks of this home's with nothing on them, older than five minutes (a newer one may be
    /// a deploy's that hasn't made its instances yet), and their relays: an environment gone while
    /// rolld was down, a sandbox's or a test's left behind. Never the shared build network (every
    /// rolld on the host had it), nor a builder's (the build networks' sweep takes those, with
    /// their projects), nor another home's.
    async fn prune_networks(&self) {
        let Ok(listed) = docker(&["network", "ls", "--filter", &format!("label={}", self.home_label), "--format", "{{.Name}}\t{{.CreatedAt}}"]).await else { return };
        for line in listed.lines() {
            let Some((name, created)) = line.split_once('\t') else { continue };
            if name == SHARED_BUILD_NETWORK || name.starts_with(&open_builder_name("")) || made_within(created, chrono::Duration::minutes(5)) {
                continue;
            }
            self.remove_network(name).await;
        }
    }

    /// Whether a closed environment's network is asked for with no address of the host's on it:
    /// where rolld reaches its web instances through their sandboxes' sockets
    /// ([`super::ingress`]).
    fn isolates(&self) -> bool {
        self.netns && self.ingress.is_some()
    }

    /// Whether network `name` is this home's (by its label).
    async fn home_of(&self, name: &str) -> bool {
        let home = docker(&["network", "inspect", "-f", &format!("{{{{index .Labels \"{HOME_LABEL}\"}}}}"), name]).await;
        home.is_ok_and(|h| format!("{HOME_LABEL}={}", h.trim()) == self.home_label)
    }

    /// The retired shared build network ([`SHARED_BUILD_NETWORK`]) once nothing is on it: first
    /// this home's relay there (an older rolld's of this home made it; this one's never joins
    /// it) and dead homes' ([`drop_dead_relays`]). Another running rolld's relay or builder there
    /// keeps it.
    async fn retire_shared_build_network(&self) {
        let key = open_build_key(&self.scratch);
        let _one = BUILD_NETWORKS.lock().await;
        let on = async || docker(&["ps", "-a", "--filter", &format!("network={SHARED_BUILD_NETWORK}"), "--format", "{{.Names}}"]).await;
        let Ok(listed) = on().await else { return };
        let ours = super::egress::relay_name(&key, "");
        for relay in listed.lines().map(str::trim).filter(|r| r.starts_with(&ours)) {
            let _ = docker(&["rm", "-fv", relay]).await;
        }
        drop_dead_relays(&key).await;
        if on().await.is_ok_and(|l| l.trim().is_empty()) {
            let _ = docker(&["network", "rm", SHARED_BUILD_NETWORK]).await;
        }
    }

    /// A build's network: no route out and no address of the host's on it (Docker 28's isolated
    /// gateway), made once on a `/size` (labelled `label`). One that isn't that, made now or
    /// there already, is refused.
    async fn build_network(&self, network: &str, label: &str, size: u8) -> anyhow::Result<()> {
        if docker(&["network", "inspect", "-f", "{{.Internal}}", network]).await.is_err() {
            let args = [&["--internal", "--label", label][..], &isolated::OPTIONS].concat();
            let made = create_network(&self.networks, &self.home_label, network, size, &args).await;
            if let Err(e) = made
                && !e.to_string().contains("already exists")
            {
                return Err(e.context("a build's network (Docker 28 or later: its isolated gateway)"));
            }
        }
        if let Some(why) = not_isolated(network).await? {
            anyhow::bail!("builds need a network of their own that they can't use here ({network}): {why}. Once Docker is 28 or later, remove the network, and roll makes it again");
        }
        Ok(())
    }

    /// A closed build's network ([`Docker::build_network`]), with a proxy to public hosts on 443
    /// and 80 (`key` names it and its relay): a step reaches neither the host's services nor its
    /// metadata nor a private range, only the proxy, and so does BuildKit on `builder` (it pulls
    /// and fetches through it). None without egress proxies here (a remote daemon, macOS,
    /// `ROLL_APPS_LINK_RELAY=0`).
    async fn isolated_build(&self, network: &str, label: &str, key: &str, builder: &str) -> anyhow::Result<Option<super::BuildEgress>> {
        let Some(proxies) = &self.egress else { return Ok(None) };
        self.build_network(network, label, super::subnets::SMALL).await?;
        let hosts = [super::egress::ANY_PUBLIC.to_string()];
        let digest = proxies.serve(key, &hosts, false)?;
        let relay = super::egress::relay_name(key, &digest);
        let args = super::links::relay_args_as(&relay, network, &super::egress::alias(&digest), super::egress::PORT, &proxies.socket_dir(&digest), "egress");
        run_relay(&relay, &args, &self.home_label).await.map_err(|e| e.context("the build proxy's relay"))?;
        let ip = docker(&["inspect", "-f", &format!("{{{{(index .NetworkSettings.Networks \"{network}\").IPAddress}}}}"), &relay]).await?;
        let ip = ip.trim().parse::<std::net::IpAddr>().map_err(|_| anyhow::anyhow!("the build's proxy has no address on {network}"))?;
        Ok(Some(super::BuildEgress { network: network.to_string(), proxy: format!("http://{ip}:{}", super::egress::PORT), builder: builder.to_string() }))
    }

    /// Links served only on `ports`: the loopback ports roll's own products listen on (rolld's
    /// listeners). With none named, no link to this host's loopback is served.
    pub fn with_link_ports(mut self, ports: impl IntoIterator<Item = u16>) -> Docker {
        self.links = self.links.map(|l| l.allowing(ports));
        self
    }

    /// Under `runtime` rather than whatever `ROLL_APPS_DOCKER_RUNTIME` says (a test's), network
    /// sandboxes as [`netns_wanted`] then says.
    pub fn with_oci_runtime(mut self, runtime: Option<String>) -> Docker {
        self.netns = netns_wanted(runtime.as_deref());
        self.oci_runtime = runtime;
        self
    }

    /// `--runtime <it>` for a `docker run`/`create` of customer code, when one is set.
    fn runtime_args(&self) -> Vec<&str> {
        self.oci_runtime.iter().flat_map(|r| ["--runtime", r.as_str()]).collect()
    }

    /// An Engine API create config under the configured runtime.
    fn under_runtime(&self, mut config: serde_json::Value) -> serde_json::Value {
        if let Some(r) = &self.oci_runtime {
            config["HostConfig"]["Runtime"] = serde_json::json!(r);
        }
        config
    }

    /// An Engine API create config labelled with this home ([`HOME_LABEL`]).
    fn homed(&self, mut config: serde_json::Value) -> serde_json::Value {
        if let Some((k, v)) = self.home_label.split_once('=') {
            config["Labels"][k] = serde_json::json!(v);
        }
        config
    }

    /// Volume `name` there, made labelled with this home (and `service`'s) when it isn't: Docker
    /// would make one a mount names with no label. One already there keeps its labels.
    async fn ensure_volume(&self, name: &str, service: Option<&str>) -> anyhow::Result<()> {
        if !name.starts_with(super::PREFIX) || volume_exists(name).await? {
            return Ok(());
        }
        let of = service.map(|s| format!("{LABEL}={s}"));
        let mut args = vec!["volume", "create", "--label", &self.home_label];
        if let Some(l) = &of {
            args.extend(["--label", l]);
        }
        args.push(name);
        docker(&args).await.map(drop).with_context(|| format!("volume {name}"))
    }

    /// With or without network sandboxes, whatever `ROLL_APPS_NETNS` says (a measurement
    /// compares the two).
    pub fn with_netns(mut self, on: bool) -> Docker {
        self.netns = on;
        self
    }

    /// Where a started instance answers: its published port on loopback, or a closed one's
    /// address on its network (looked up at each start: it changes); none for a worker.
    async fn address(&self, name: &str, host_port: Option<u16>) -> anyhow::Result<Option<SocketAddr>> {
        if let Some(p) = host_port {
            return Ok(Some(SocketAddr::from(([127, 0, 0, 1], p))));
        }
        if let Some(a) = self.through_ingress(name).await? {
            return Ok(Some(a));
        }
        if let Some(e) = &self.engine {
            // In a sandbox the instance has no network of its own: the sandbox's address is its.
            if let Some(a) = e.inspect(name).await?.closed {
                return Ok(Some(a));
            }
            return Ok(e.inspect(&sandbox_name(name)).await.ok().and_then(|s| s.closed));
        }
        let out = docker(&["inspect", "-f", "{{index .Config.Labels \"sh.roll.apps.closed\"}} {{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}", name]).await?;
        let mut f = out.split_whitespace();
        Ok(f.next().and_then(|p| p.parse::<u16>().ok()).and_then(|p| Some(SocketAddr::new(f.next()?.parse().ok()?, p))))
    }

    /// A closed instance's loopback address through its sandbox's socket, when it has one.
    async fn through_ingress(&self, name: &str) -> anyhow::Result<Option<SocketAddr>> {
        match &self.ingress {
            Some(i) if i.has(&sandbox_name(name)) => Ok(Some(i.serve(&sandbox_name(name)).await?)),
            _ => Ok(None),
        }
    }

    /// Whether `spec`'s sandbox answers rolld on a socket ([`super::ingress`]): a closed web
    /// instance in a sandbox, on a node that closes egress.
    fn ingress_for(&self, spec: &InstanceSpec) -> bool {
        spec.closed && spec.port.is_some() && self.netns && self.ingress.is_some()
    }

    async fn id_and_port(&self, name: &str) -> anyhow::Result<(String, Option<u16>)> {
        self.known_of(name).await.map(|(id, port, _)| (id, port))
    }

    async fn known_of(&self, name: &str) -> anyhow::Result<(String, Option<u16>, Option<i64>)> {
        if let Some(k) = self.known.lock().containers.get(name).cloned() {
            return Ok(k);
        }
        // Made by an earlier process of this node: ask docker. An instance in a sandbox
        // publishes nothing itself; its port is the sandbox's.
        let (id, mut port, cpu) = self.inspect_known(name).await?;
        let mut sure = true;
        if port.is_none() {
            match self.inspect_known(&sandbox_name(name)).await {
                Ok((_, p, _)) => port = p,
                // No sandbox (a worker, or networks of its own) is an answer; a failed look isn't.
                Err(e) => sure = e.to_string().to_ascii_lowercase().contains("no such"),
            }
        }
        if sure {
            self.known.lock().containers.insert(name.to_string(), (id.clone(), port, cpu));
        }
        Ok((id, port, cpu))
    }

    async fn inspect_known(&self, name: &str) -> anyhow::Result<(String, Option<u16>, Option<i64>)> {
        if let Some(e) = &self.engine {
            let i = e.inspect(name).await?;
            return Ok((i.id, i.host_port, i.cpu_nanos));
        }
        let id = docker(&["inspect", "-f", "{{.Id}}", name]).await?;
        let ports = docker(&["inspect", "-f", "{{range $p, $b := .HostConfig.PortBindings}}{{range $b}}{{.HostPort}} {{end}}{{end}}", name]).await?;
        let port = ports.split_whitespace().next().and_then(|p| p.parse().ok());
        let cpu = docker(&["inspect", "-f", "{{index .Config.Labels \"sh.roll.apps.cpu\"}}", name]).await.ok().and_then(|c| c.parse().ok());
        Ok((id, port, cpu))
    }

    /// `instance`'s sandbox, if it has one that runs (looked up once, then remembered).
    async fn sandbox(&self, instance: &str) -> Option<Sandbox> {
        let cached = self.known.lock().sandboxes.get(instance).cloned();
        if let Some(s) = cached {
            if s.alive() {
                return Some(s);
            }
            self.known.lock().sandboxes.remove(instance);
        }
        let i = self.engine.as_ref()?.inspect(&sandbox_name(instance)).await.ok()?;
        // On a network with no route out its containers have no gateway of their own; the host's
        // connections still come from the network's (its IPAM gateway).
        let mut host = i.gateways;
        if host.is_empty()
            && let Some(net) = &i.network
            && let Some(g) = gateway(net).await.and_then(|g| g.parse().ok())
        {
            host.push(g);
        }
        // Reached through its socket ([`super::ingress`]), rolld's connections come from the
        // sandbox's own `socat`, on loopback.
        if self.ingress.as_ref().is_some_and(|g| g.has(&sandbox_name(instance))) {
            host.extend([std::net::IpAddr::from([127, 0, 0, 1]), std::net::IpAddr::from(std::net::Ipv6Addr::LOCALHOST)]);
        }
        let s = Sandbox { id: i.id, pid: i.pid?, port: i.exposed?, host };
        self.known.lock().sandboxes.insert(instance.to_string(), s.clone());
        Some(s)
    }

    /// Before the app starts, the waker lets go of its port (unless it holds a caller: then it
    /// has already, and hands that caller to the app). rolld calls it once through the published
    /// port: accepting closes its listener in a millisecond, where killing its container takes
    /// Docker some 70. The empty call it then hands the app is closed at once. A waker that
    /// doesn't let go is killed. What it knows comes from the cheap count of accepted
    /// connections; only a waker an earlier process armed costs a read of the socket table.
    async fn quiet_waker(&self, engine: &Engine, instance: &str) {
        let Some(sb) = self.sandbox(instance).await else { return };
        let known = self.known.lock().wakers.get(instance).copied();
        let armed_at = match known {
            Some(None) => return,
            Some(Some(at)) => at,
            None if !sb.listening() => {
                self.known.lock().wakers.insert(instance.to_string(), None);
                return;
            }
            None => sb.accepted().unwrap_or(0),
        };
        self.known.lock().wakers.insert(instance.to_string(), None);
        let Some(now) = sb.accepted() else { return };
        // It accepted a caller since it was armed: its listener is closed already.
        if now > armed_at {
            return;
        }
        let free = |within: Duration| {
            let sb = sb.clone();
            async move {
                let until = std::time::Instant::now() + within;
                while sb.listening() {
                    if std::time::Instant::now() >= until {
                        return false;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                true
            }
        };
        // Its published port, a closed sandbox's socket, or its address on its network.
        let at = match self.id_and_port(instance).await {
            Ok((_, Some(hp))) => Some(SocketAddr::from(([127, 0, 0, 1], hp))),
            _ => match self.through_ingress(instance).await.ok().flatten() {
                Some(a) => Some(a),
                None => engine.inspect(&sandbox_name(instance)).await.ok().and_then(|s| s.closed),
            },
        };
        let poked = match at {
            Some(a) => tokio::time::timeout(Duration::from_millis(200), tokio::net::TcpStream::connect(a)).await.is_ok_and(|c| c.is_ok()),
            None => false,
        };
        // Taken: the count moves when it accepts, and accepting closed its listener.
        if poked {
            let until = std::time::Instant::now() + Duration::from_millis(200);
            while std::time::Instant::now() < until {
                if sb.accepted().is_some_and(|a| a > now) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        let _ = engine.kill(&waker_name(instance)).await;
        // Its socket goes with its process: wait for that, so the app's bind never fails.
        free(Duration::from_secs(2)).await;
    }

    /// Asleep: the waker listens for private callers, armed with the count of accepted
    /// connections now (one more is its caller). Waited for (off any request's path, a socket
    /// table read every 25 ms, some 150 ms in all), so a request right after the sleep finds it
    /// listening and frees the port with a poke, not a kill.
    async fn arm_waker(&self, engine: &Engine, instance: &str) {
        let Some(sb) = self.sandbox(instance).await else { return };
        let w = waker_name(instance);
        let _ = engine.kill(&w).await;
        let at = sb.accepted().unwrap_or(0);
        self.known.lock().marks.insert(instance.to_string(), at);
        if let Err(e) = engine.start(&w).await {
            tracing::debug!(instance, error = %e, "apps: the waker didn't start");
            self.known.lock().wakers.insert(instance.to_string(), None);
            return;
        }
        self.known.lock().wakers.insert(instance.to_string(), Some(at));
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while !sb.listening() {
            if std::time::Instant::now() >= until {
                // Not bound yet on a busy host: the next start looks before it trusts it.
                self.known.lock().wakers.remove(instance);
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// An instance's sidecars' containers, as created or adopted here.
    fn sidecars_of(&self, instance: &str) -> Vec<String> {
        self.known.lock().sidecars.get(instance).cloned().unwrap_or_default()
    }

    /// Its sidecars, in its network namespace: its sandbox's when it has one (always up), else
    /// its own. Made with it, never started yet.
    async fn create_sidecars(&self, spec: &InstanceSpec) -> anyhow::Result<()> {
        let Some(engine) = &self.engine else { return Ok(()) };
        if spec.sidecars.is_empty() {
            return Ok(());
        }
        let holder = match engine.inspect(&sandbox_name(&spec.name)).await {
            Ok(_) => sandbox_name(&spec.name),
            Err(_) => spec.name.clone(),
        };
        let mut made = Vec::new();
        for sc in &spec.sidecars {
            let name = super::sidecar_name(&spec.name, &sc.name);
            let config = self.homed(self.under_runtime(sidecar_config(spec, sc, &holder)?));
            let r = match engine.create(&name, &config).await {
                // Pulled when the deployment was made; a host that's lost it since pulls it again.
                Err(e) if e.to_string().contains("No such image") => {
                    docker_within(&["pull", "-q", &sc.image], Some(Duration::from_secs(300))).await?;
                    engine.create(&name, &config).await
                }
                r => r,
            };
            r.with_context(|| format!("sidecar {}", sc.name))?;
            made.push(name);
        }
        self.known.lock().sidecars.insert(spec.name.clone(), made);
        Ok(())
    }

    /// After the app started: each sidecar again, so it joins the namespace as it is now (one
    /// whose holder restarted keeps a dead one), its output in the instance's log under its own name.
    async fn start_sidecars(&self, engine: &Engine, instance: &str, since: chrono::DateTime<chrono::Utc>, log: &LogSink) -> anyhow::Result<()> {
        for sc in self.sidecars_of(instance) {
            let _ = engine.kill(&sc).await;
            engine.start(&sc).await.with_context(|| format!("starting {sc}"))?;
            let l = log.renamed(&sc);
            self.follow_logs(&sc, since, l.stream(Stream::Stdout), l.stream(Stream::Stderr));
        }
        Ok(())
    }

    async fn cgroup_usage(id: &str) -> Option<Usage> {
        let dir = Self::cgroup_dir(id)?;
        let stat = tokio::fs::read_to_string(dir.join("cpu.stat")).await.ok()?;
        let usec: u64 = stat.lines().find_map(|l| l.strip_prefix("usage_usec ")).and_then(|v| v.trim().parse().ok())?;
        let mem: u64 = tokio::fs::read_to_string(dir.join("memory.current")).await.ok()?.trim().parse().ok()?;
        Some(Usage { cpu_ns: usec * 1000, memory_bytes: mem })
    }

    fn cgroup_dir(id: &str) -> Option<PathBuf> {
        [format!("/sys/fs/cgroup/system.slice/docker-{id}.scope"), format!("/sys/fs/cgroup/docker/{id}")]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.is_dir())
    }
}

/// A link's relay for `port` on `network`, running (made, or started again after a stop).
async fn ensure_relay(links: &super::links::Links, network: &str, port: u16, home_label: &str) -> anyhow::Result<()> {
    let args = super::links::relay_args(network, port, &links.socket_dir(port));
    run_relay(&super::links::relay_name(network, port), &args, home_label).await.map_err(|e| e.context(format!("the link relay for port {port}")))
}

/// Relay `name` running: made with `args` (a `docker run`'s) labelled `home_label`, or started
/// again after a stop.
async fn run_relay(name: &str, args: &[String], home_label: &str) -> anyhow::Result<()> {
    match docker(&["inspect", "-f", "{{.State.Running}}", name]).await {
        Ok(r) if r.trim() == "true" => Ok(()),
        Ok(_) => docker(&["start", name]).await.map(drop),
        Err(_) => match docker(&labelled(args, home_label)).await {
            Ok(_) => Ok(()),
            // Another instance's create made it meanwhile.
            Err(e) if e.to_string().contains("already in use") => Ok(()),
            Err(e) => Err(e),
        },
    }
}

/// `docker run` arguments `args` with `--label <label>` after `run`.
fn labelled<'a>(args: &'a [String], label: &'a str) -> Vec<&'a str> {
    let mut argv: Vec<&str> = args.iter().map(String::as_str).collect();
    argv.splice(1.min(argv.len())..1.min(argv.len()), ["--label", label]);
    argv
}

/// Why `network` isn't one with no address of the host's on it ([`isolated::judge`]); None: it
/// is.
async fn not_isolated(network: &str) -> anyhow::Result<Option<String>> {
    let version = docker(&isolated::VERSION).await?;
    Ok(isolated::judge(&version, &docker(&isolated::inspect(network)).await?).err())
}

/// What's known of a closed environment's network.
enum Judged {
    /// Docker was asked then, and hasn't answered.
    Asked(Instant),
    /// None: it's isolated. Else what the environment says of it.
    Known(Option<String>),
}

static JUDGED: Mutex<BTreeMap<String, Judged>> = Mutex::new(BTreeMap::new());

/// Judges a closed environment's `network` that's there already, beside whatever starts there:
/// nobody waits for it. Once; and at most once a minute while Docker doesn't answer, or the
/// network isn't there. One that isn't isolated is used all the same, and the log and the
/// environment's notices say so: what ran on an older Docker still runs after roll's update.
fn judge_network(network: &str) {
    {
        let mut judged = JUDGED.lock();
        match judged.get(network) {
            Some(Judged::Known(_)) => return,
            Some(Judged::Asked(at)) if at.elapsed() < Duration::from_secs(60) => return,
            _ => judged.insert(network.to_string(), Judged::Asked(Instant::now())),
        };
    }
    let network = network.to_string();
    tokio::spawn(async move {
        let Ok(why) = not_isolated(&network).await else { return };
        let said = why.as_ref().map(|_| {
            format!("This environment's network isn't fully closed. Once the server has Docker 28 or later, remove the network {network} with the containers on it and deploy each of the environment's services again (they're down in between).")
        });
        let mut judged = JUDGED.lock();
        // Made anew meanwhile, or gone: this was about the one before.
        if !matches!(judged.get(&network), Some(Judged::Asked(_))) {
            return;
        }
        if let Some(why) = why {
            tracing::warn!(%network, "a closed environment's network isn't fully closed: {why}. Once Docker is 28 or later, remove it with the containers on it and deploy the environment's services again");
        }
        judged.insert(network, Judged::Known(said));
    });
}

/// A network's gateway: where its containers reach the host (`host.docker.internal` on a closed
/// network, which has no route to Docker's default one).
async fn gateway(network: &str) -> Option<String> {
    // An isolated gateway's is no address (Docker says `invalid IP`): the host isn't there.
    docker(&["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Gateway}} {{end}}", network]).await.ok()?.split_whitespace().find(|g| g.parse::<std::net::IpAddr>().is_ok()).map(str::to_string)
}

/// Rewrite loopback hosts in a URL for a container (`host.docker.internal`).
pub fn for_container(url: &str) -> String {
    let mut out = url.to_string();
    for host in ["127.0.0.1", "localhost", "[::1]"] {
        for sep in ["@", "//"] {
            out = out.replace(&format!("{sep}{host}:"), &format!("{sep}host.docker.internal:"));
            out = out.replace(&format!("{sep}{host}/"), &format!("{sep}host.docker.internal/"));
        }
    }
    out
}

impl Docker {
    /// `sh -c <command>` in instance `name` through `docker exec`, `env` in a 0600 env file (the
    /// guard removes it once dropped), killed in the container at `timeout`: the child, its stdin
    /// written and closed, and when it started.
    async fn exec_spawn(&self, name: &str, command: &str, env: &[(&str, &str)], timeout: Duration) -> anyhow::Result<(tokio::process::Child, Gone, tokio::time::Instant)> {
        anyhow::ensure!(name.starts_with(super::PREFIX), "{name} isn't a roll apps instance");
        // Values through an env file (0600, removed once it ran), as a container's are: never in
        // the docker CLI's arguments, and Docker's exec record keeps no environment.
        let env_file = match env.is_empty() {
            true => None,
            false => {
                let mut lines = String::new();
                for (k, v) in env {
                    anyhow::ensure!(!v.contains('\n'), "{k} has a line break, which an env file can't take");
                    lines.push_str(&format!("{k}={v}\n"));
                }
                tokio::fs::create_dir_all(&self.scratch).await?;
                let path = self.scratch.join(format!("exec-{}.env", crate::model::random(16)));
                write_private(&path, lines.as_bytes()).await?;
                Some(path)
            }
        };
        let gone = Gone(env_file.clone());
        let mut args: Vec<String> = vec!["exec".into(), "-i".into()];
        if let Some(p) = &env_file {
            args.extend(["--env-file".into(), p.display().to_string()]);
        }
        // Killed in the container at its timeout, with everything it started: ending `docker exec`
        // here leaves the command running, and `timeout` kills only its own child. It runs in a
        // process group of its own (`setsid`, busybox's and util-linux's) that a watcher kills
        // whole (`kill -9 -<group>`, the one spelling both dash and busybox take); without
        // `setsid`, just its shell. The command comes on stdin (never in the host's process list or
        // Docker's exec record) and runs as `$c`, never spliced into the script; it reads no stdin
        // of its own.
        let secs = timeout.as_secs().max(1).to_string();
        let wrap = r#"c=$(cat); if command -v setsid >/dev/null 2>&1; then setsid sh -c "$c" </dev/null & p=$!; setsid sh -c 'sleep "$0"; kill -9 -"$1"' "$0" "$p" >/dev/null 2>&1 & w=$!; else sh -c "$c" </dev/null & p=$!; (sleep "$0"; kill -9 "$p") >/dev/null 2>&1 & w=$!; fi; wait "$p"; r=$?; kill -9 -"$w" 2>/dev/null || kill -9 "$w" 2>/dev/null; exit "$r""#;
        args.extend([name.to_string(), "sh".into(), "-c".into(), wrap.into(), secs]);
        let mut child = Command::new("docker")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("running docker exec")?;
        {
            use tokio::io::AsyncWriteExt;
            let mut stdin = child.stdin.take().context("no stdin")?;
            stdin.write_all(command.as_bytes()).await?;
        }
        Ok((child, gone, tokio::time::Instant::now()))
    }

    /// Follow a container's output from `since` until it stops (the logs request ends with it).
    fn follow_logs(&self, name: &str, since: chrono::DateTime<chrono::Utc>, o: LogSink, e: LogSink) {
        if let Some(engine) = &self.engine {
            let (engine, name) = (engine.clone(), name.to_string());
            tokio::spawn(async move {
                let since = (since.timestamp(), since.timestamp_subsec_nanos());
                if let Err(err) = engine.follow(&name, since, o.writer(), e.writer()).await {
                    tracing::debug!(%name, "following logs: {err:#}");
                }
            });
            return;
        }
        let since = since.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        if let Ok(mut child) = Command::new("docker")
            .args(["logs", "-f", "--since", &since, name])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            let out = child.stdout.take().expect("piped");
            let err = child.stderr.take().expect("piped");
            tokio::spawn(async move {
                let a = tokio::spawn(pump(out, o));
                let b = tokio::spawn(pump(err, e));
                let _ = (a.await, b.await);
                let _ = child.wait().await;
            });
        }
    }
}

#[async_trait]
impl Runtime for Docker {
    fn name(&self) -> &'static str {
        "docker"
    }

    /// This host's (the Docker Engine rolld talks to is on it).
    fn platform(&self) -> Option<String> {
        match std::env::consts::ARCH {
            "x86_64" => Some("linux/amd64".into()),
            "aarch64" => Some("linux/arm64".into()),
            _ => None,
        }
    }

    async fn check_node(&self) -> anyhow::Result<()> {
        // A probe a stopped process left (its container, then its network), unless one of this
        // process's is still running.
        if *self.metadata.lock() != MetadataEndpoint::Checking {
            remove_probes().await;
        }
        super::subnets::check(&self.networks).await?;
        self.prune_networks().await;
        if let Some(want) = &self.oci_runtime {
            // `GET /info`'s `Runtimes`: the names the daemon was configured with.
            match docker(&["info", "--format", "{{json .Runtimes}}"]).await {
                Ok(out) => {
                    let have: Vec<String> = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&out).map(|m| m.keys().cloned().collect()).unwrap_or_default();
                    if !have.contains(want) {
                        bail!("ROLL_APPS_DOCKER_RUNTIME={want}, but the Docker daemon has no runtime of that name (it has {}): install it and add it to the daemon's \"runtimes\" (/etc/docker/daemon.json), or unset ROLL_APPS_DOCKER_RUNTIME", have.join(", "));
                    }
                    tracing::info!(runtime = %want, "apps: customer containers run under {want}");
                }
                // A daemon that's down can't be asked; every create fails until it has the runtime.
                Err(e) => tracing::warn!(runtime = %want, error = %format!("{e:#}"), "apps: couldn't ask Docker for its runtimes"),
            }
        }
        if std::env::var("ROLL_APPS_METADATA_CHECK").is_ok_and(|v| v == "0") {
            return Ok(());
        }
        // In the background: the probe's image may need pulling, and nothing waits on it.
        *self.metadata.lock() = MetadataEndpoint::Checking;
        let (slot, runtime, pool, home) = (self.metadata.clone(), self.oci_runtime.clone(), self.networks, self.home_label.clone());
        tokio::spawn(async move {
            let found = metadata_verdict(metadata_probe(runtime.as_deref(), &pool, &home).await);
            *slot.lock() = found;
        });
        Ok(())
    }

    fn node(&self) -> Option<super::NodeStatus> {
        Some(super::NodeStatus { oci_runtime: self.oci_runtime.clone(), metadata_endpoint: *self.metadata.lock() })
    }

    fn can_suspend(&self) -> bool {
        true
    }

    async fn image_bytes(&self, image: &str) -> Option<u64> {
        docker(&["image", "inspect", "-f", "{{.Size}}", image]).await.ok().and_then(|s| s.trim().parse().ok())
    }

    async fn export_image(&self, image: &str) -> anyhow::Result<Option<Box<dyn tokio::io::AsyncRead + Send + Unpin>>> {
        // Two at once on a node at most (each a `docker save` dockerd reads every layer for, beside
        // other tenants' instances), an hour each at most (a client that stops reading ends there).
        static EXPORTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let Ok(slot) = EXPORTS.try_acquire() else { anyhow::bail!("two images are being exported on this node: try again in a minute") };
        // Here, or it's gone (a pruned deployment's): said before anything streams.
        docker(&["image", "inspect", "-f", "{{.Id}}", image]).await.map_err(|_| anyhow::anyhow!("its image isn't kept on this node any more"))?;
        let mut child = Command::new("docker").args(["save", image]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn()?;
        let out = child.stdout.take().ok_or_else(|| anyhow::anyhow!("docker save gave no output"))?;
        // Reaped whenever the reader stops (a client that went away ends it), its slot kept until then.
        tokio::spawn(async move {
            let _slot = slot;
            if tokio::time::timeout(std::time::Duration::from_secs(3600), child.wait()).await.is_err() {
                let _ = child.kill().await;
            }
        });
        Ok(Some(Box::new(out)))
    }

    async fn image_ports(&self, image: &str) -> Vec<u16> {
        let Ok(text) = docker(&["image", "inspect", "-f", "{{json .Config.ExposedPorts}}", image]).await else { return Vec::new() };
        let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap_or_default();
        let mut ports: Vec<u16> = v.as_object().into_iter().flatten().filter_map(|(k, _)| k.strip_suffix("/tcp").and_then(|p| p.parse().ok())).collect();
        ports.sort();
        ports
    }

    async fn image_id(&self, image: &str) -> Option<String> {
        docker(&["image", "inspect", "-f", "{{.Id}}", image]).await.ok().map(|s| s.trim().to_string()).filter(|s| s.starts_with("sha256:"))
    }

    async fn pull(&self, image: &str, log: &LogSink, login: Option<&super::RegistryLogin>) -> anyhow::Result<String> {
        log.line(format!("pulling {image}"));
        // A private registry's login goes to dockerd with this pull only (never `docker login`,
        // which would keep it in this host's docker config for everyone).
        if let Some(login) = login {
            let Some(engine) = &self.engine else { bail!("a private registry needs Docker on a local socket") };
            log.line(format!("logging in to {} as {}", login.server, login.username));
            engine.pull(image, login, log).await?;
            let digest = docker(&["image", "inspect", "-f", "{{if .RepoDigests}}{{index .RepoDigests 0}}{{else}}{{.Id}}{{end}}", image]).await?;
            return Ok(if digest.is_empty() { image.to_string() } else { digest });
        }
        let mut child = Command::new("docker")
            .args(["pull", image])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("running docker pull")?;
        let out = tokio::spawn(pump(child.stdout.take().expect("piped"), log.clone()));
        let err = tokio::spawn(pump(child.stderr.take().expect("piped"), log.stream(Stream::System)));
        let status = child.wait().await?;
        let _ = (out.await, err.await);
        if !status.success() {
            bail!("docker pull {image} failed");
        }
        let digest = docker(&["image", "inspect", "-f", "{{if .RepoDigests}}{{index .RepoDigests 0}}{{else}}{{.Id}}{{end}}", image]).await?;
        Ok(if digest.is_empty() { image.to_string() } else { digest })
    }

    async fn create(&self, spec: &InstanceSpec) -> anyhow::Result<()> {
        if !spec.sidecars.is_empty() && self.engine.is_none() {
            bail!("sidecars need Docker on a local socket");
        }
        if !spec.sidecars.is_empty() && !shares_netns(self.oci_runtime.as_deref()) {
            bail!("sidecars share their instance's network namespace, which containers under this node's runtime ({}, ROLL_APPS_DOCKER_RUNTIME) can't", self.oci_runtime.as_deref().unwrap_or_default());
        }
        if let Err(e) = self.create_container(spec).await {
            // Its network went meanwhile (removed with nothing on it between that check and this
            // wake, or pruned while the environment had no container): made again, once.
            let said = format!("{e:#}");
            let Some(network) = spec.network.as_deref().filter(|n| said.contains("not found") && said.contains(*n)) else { return Err(e) };
            self.ensure_network(network, &spec.service, spec.closed).await?;
            self.create_container(spec).await?;
        }
        if let Err(e) = self.create_sidecars(spec).await {
            self.remove(&spec.name).await;
            return Err(e);
        }
        // Its variables kept as files, in before it ever starts (a tar from the root, so their
        // folders are made too). Readable by the app's user, whoever it runs as.
        if !spec.files.is_empty() {
            let mut b = tar::Builder::new(Vec::new());
            for (path, contents) in &spec.files {
                let mut h = tar::Header::new_gnu();
                h.set_size(contents.len() as u64);
                h.set_mode(0o444);
                h.set_mtime(0);
                h.set_cksum();
                b.append_data(&mut h, path.trim_start_matches('/'), contents.as_bytes())?;
            }
            let tar = b.into_inner()?;
            if let Err(e) = self.copy_to(&spec.name, "/", Box::new(std::io::Cursor::new(tar))).await {
                let _ = docker(&["rm", "-fv", &spec.name]).await;
                return Err(e.context("writing its files"));
            }
        }
        Ok(())
    }
    async fn udp_address(&self, name: &str, port: u16) -> Option<SocketAddr> {
        for c in [sandbox_name(name), name.to_string()] {
            let hp = match &self.engine {
                Some(e) => e.inspect(&c).await.ok().and_then(|i| i.published_udp.get(&port).copied()),
                None => docker(&["port", &c, &format!("{port}/udp")]).await.ok().and_then(|o| o.lines().next()?.rsplit_once(':')?.1.trim().parse().ok()),
            };
            if let Some(hp) = hp {
                return Some(SocketAddr::from(([127, 0, 0, 1], hp)));
            }
        }
        None
    }

    async fn port_address(&self, name: &str, port: u16) -> Option<SocketAddr> {
        // Published on the sandbox when it has one, else on the instance.
        for c in [sandbox_name(name), name.to_string()] {
            let hp = match &self.engine {
                Some(e) => e.inspect(&c).await.ok().and_then(|i| i.published.get(&port).copied()),
                None => docker(&["port", &c, &format!("{port}/tcp")]).await.ok().and_then(|o| o.lines().next()?.rsplit_once(':')?.1.trim().parse().ok()),
            };
            if let Some(hp) = hp {
                return Some(SocketAddr::from(([127, 0, 0, 1], hp)));
            }
        }
        None
    }

    async fn start(&self, name: &str, log: LogSink) -> anyhow::Result<Option<SocketAddr>> {
        let now = chrono::Utc::now();
        let (o, e) = (log.stream(Stream::Stdout), log.stream(Stream::Stderr));
        if let Some(engine) = &self.engine {
            self.quiet_waker(engine, name).await;
            // Running: its own connections aren't callers; the next sleep marks it again.
            self.known.lock().marks.remove(name);
            engine.start(name).await?;
            self.start_sidecars(engine, name, now, &log).await?;
        } else {
            docker(&["start", name]).await?;
        }
        let (_, port) = self.id_and_port(name).await?;
        self.follow_logs(name, now, o, e);
        self.address(name, port).await
    }

    async fn adopt(&self, spec: &InstanceSpec, log: LogSink) -> Option<super::Adopted> {
        // Running (or frozen), and of the deployment its name says.
        let fmt = format!("{{{{.State.Running}}}} {{{{.State.Paused}}}} {{{{.State.StartedAt}}}} {{{{index .Config.Labels \"{LABEL}.deployment\"}}}}");
        let out = docker(&["inspect", "-f", &fmt, &spec.name]).await.ok()?;
        let mut f = out.split_whitespace();
        let (running, paused) = (f.next()? == "true", f.next()? == "true");
        // RFC 3339; never started reads as year 1, which isn't a start time.
        let started_at = f.next().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.timestamp_millis()).filter(|t| *t > 0);
        let deployment = f.next().unwrap_or("");
        if !running || deployment != spec.deployment {
            return None;
        }
        let (_, port) = self.id_and_port(&spec.name).await.ok()?;
        let addr = self.address(&spec.name, port).await.ok()?;
        let now = chrono::Utc::now();
        self.follow_logs(&spec.name, now, log.stream(Stream::Stdout), log.stream(Stream::Stderr));
        // Its sidecars, as an earlier process made them.
        let sidecars: Vec<String> = spec.sidecars.iter().map(|s| super::sidecar_name(&spec.name, &s.name)).collect();
        for sc in &sidecars {
            let l = log.renamed(sc);
            self.follow_logs(sc, now, l.stream(Stream::Stdout), l.stream(Stream::Stderr));
        }
        if !sidecars.is_empty() {
            self.known.lock().sidecars.insert(spec.name.clone(), sidecars);
        }
        Some(super::Adopted { addr, paused, started_at })
    }

    async fn settle(&self, name: &str) {
        let Ok((_, _, Some(cpu))) = self.known_of(name).await else { return };
        let r = match &self.engine {
            Some(e) => e.set_cpus(name, cpu).await,
            None => docker(&["update", "--cpus", &format!("{}", cpu as f64 / 1e9), name]).await.map(|_| ()),
        };
        if let Err(e) = r {
            tracing::warn!(name, error = %e, "apps: an instance's CPU limit couldn't be set after its start");
        }
    }

    async fn suspend(&self, name: &str) -> anyhow::Result<()> {
        // Marked before the pause: a connection in between is answered, not missed.
        if let Some(n) = self.sandbox(name).await.and_then(|sb| sb.accepted()) {
            self.known.lock().marks.insert(name.to_string(), n);
        }
        let paused = match &self.engine {
            Some(e) => e.pause(name).await,
            None => docker(&["pause", name]).await.map(|_| ()),
        };
        // Frozen with it: a sidecar meters nothing while the app doesn't run.
        if let (Ok(()), Some(e)) = (&paused, &self.engine) {
            for sc in self.sidecars_of(name) {
                let _ = e.pause(&sc).await;
            }
        }
        paused
    }

    async fn resume(&self, name: &str) -> anyhow::Result<()> {
        if let Some(e) = &self.engine {
            for sc in self.sidecars_of(name) {
                let _ = e.unpause(&sc).await;
            }
        }
        match &self.engine {
            Some(e) => e.unpause(name).await,
            None => docker(&["unpause", name]).await.map(|_| ()),
        }
    }

    async fn stop(&self, name: &str, grace: Duration) -> anyhow::Result<()> {
        // A paused container must thaw before it can take SIGTERM.
        let _ = self.resume(name).await;
        let secs = grace.as_secs().max(1);
        let stopped = match &self.engine {
            Some(e) => e.stop(name, secs).await,
            None => docker_within(&["stop", "-t", &secs.to_string(), name], Some(Duration::from_secs(secs + 60))).await.map(|_| ()),
        };
        if let (Ok(()), Some(engine)) = (&stopped, &self.engine) {
            // Its sidecars after it (a proxy outlives the app's last requests), then the waker.
            for sc in self.sidecars_of(name) {
                let _ = engine.stop(&sc, secs).await;
            }
            self.arm_waker(engine, name).await;
        }
        // The next start gets the boost again (set now, off the wake's path).
        if let (Ok(()), Ok((_, _, Some(cpu)))) = (&stopped, self.known_of(name).await) {
            let boosted = nanos(boost(cpu as f64 / 1e9));
            let _ = match &self.engine {
                Some(e) => e.set_cpus(name, boosted).await,
                None => docker(&["update", "--cpus", &format!("{}", boosted as f64 / 1e9), name]).await.map(|_| ()),
            };
        }
        stopped
    }

    async fn remove(&self, name: &str) {
        // Its sidecars, known or not (an earlier process's): by the label naming their instance.
        let filter = format!("label={LABEL}.of={name}");
        let mut sidecars: Vec<String> = docker(&["ps", "-aq", "--filter", &filter]).await.map(|s| s.lines().map(str::to_string).collect()).unwrap_or_default();
        sidecars.extend(self.sidecars_of(name));
        if !sidecars.is_empty() {
            let mut args = vec!["rm", "-f", "-v"];
            args.extend(sidecars.iter().map(String::as_str));
            let _ = docker(&args).await;
        }
        let _ = docker(&["rm", "-f", "-v", name, &waker_name(name), &flows_name(name), &sandbox_name(name)]).await;
        if let Some(i) = &self.ingress {
            i.forget(&sandbox_name(name));
        }
        let _ = std::fs::remove_dir_all(self.flows_dir.join(name));
        let mut k = self.known.lock();
        k.containers.remove(name);
        k.sandboxes.remove(name);
        k.wakers.remove(name);
        k.marks.remove(name);
        k.sidecars.remove(name);
    }

    async fn network_container(&self, name: &str) -> Option<String> {
        // Under gVisor a joined container finds no network: no helper reaches it from inside.
        if !shares_netns(self.oci_runtime.as_deref()) {
            return None;
        }
        if self.sandbox(name).await.is_some() {
            return Some(sandbox_name(name));
        }
        self.running(name).await.then(|| name.to_string())
    }

    async fn take_callers(&self, name: &str) -> bool {
        let Some(sb) = self.sandbox(name).await else { return false };
        let Some(now) = sb.accepted() else {
            // Its sandbox went (or another process took the pid): look it up again next time.
            self.known.lock().sandboxes.remove(name);
            return false;
        };
        let mut k = self.known.lock();
        // Not marked (an earlier process put it to sleep): from now on.
        let mark = k.marks.entry(name.to_string()).or_insert(now);
        std::mem::replace(mark, now) < now
    }

    fn counts_flows(&self) -> bool {
        self.flows_on()
    }

    async fn flows(&self, name: &str) -> Option<Vec<super::flows::PeerFlow>> {
        use std::io::Read;
        if !self.flows_on() {
            return None;
        }
        let mut buf = Vec::new();
        std::fs::File::open(self.flows_dir.join(name).join(super::flows::FILE)).ok()?.take(super::flows::MAX_FILE).read_to_end(&mut buf).ok()?;
        super::flows::parse(&buf)
    }

    async fn addresses(&self, network: &str) -> super::AddressMap {
        let Some(engine) = &self.engine else { return HashMap::new() };
        let role = format!("{LABEL}.role");
        let env = format!("{LABEL}.env");
        let mut by = HashMap::new();
        for (labels, ips) in engine.on_network(network).await.unwrap_or_default() {
            // An instance, worker, cron run or job (no role), or a web instance's sandbox, which
            // holds its address; never a relay, proxy, peer or helper.
            if !labels.get(&role).is_none_or(|r| r == "network") {
                continue;
            }
            let (Some(service), Some(env)) = (labels.get(LABEL), labels.get(&env)) else { continue };
            for ip in ips {
                by.insert(ip, (service.clone(), env.clone()));
            }
        }
        by
    }

    async fn private_peers(&self, name: &str) -> Option<u32> {
        let sb = self.sandbox(name).await?;
        let (tcp, tcp6) = sb.tables();
        (!tcp.is_empty() || !tcp6.is_empty()).then(|| super::netns::private_peers(&tcp, &tcp6, sb.port, &sb.host))
    }

    async fn listeners(&self, name: &str) -> Option<Vec<SocketAddr>> {
        let sb = self.sandbox(name).await?;
        let (tcp, tcp6) = sb.tables();
        (!tcp.is_empty() || !tcp6.is_empty()).then(|| super::netns::listeners(&tcp, &tcp6))
    }

    async fn wait(&self, name: &str) -> anyhow::Result<i32> {
        if let Some(e) = &self.engine {
            return e.wait(name).await;
        }
        let code = docker_within(&["wait", name], None).await?;
        Ok(code.trim().parse().unwrap_or(-1))
    }

    async fn running(&self, name: &str) -> bool {
        if let Some(e) = &self.engine {
            return e.inspect(name).await.is_ok_and(|i| i.running);
        }
        docker(&["inspect", "-f", "{{.State.Running}}", name]).await.is_ok_and(|s| s == "true")
    }

    async fn unhealthy(&self, name: &str) -> bool {
        if let Some(e) = &self.engine {
            return e.inspect(name).await.is_ok_and(|i| i.health.as_deref() == Some("unhealthy"));
        }
        docker(&["inspect", "-f", "{{if .State.Health}}{{.State.Health.Status}}{{end}}", name]).await.is_ok_and(|s| s == "unhealthy")
    }

    async fn exited(&self, name: &str) -> Option<super::Exit> {
        let i = self.engine.as_ref()?.inspect(name).await.ok()?;
        (!i.running).then_some(super::Exit { code: i.exit_code, oom: i.oom_killed })
    }

    async fn usage(&self, name: &str) -> Option<Usage> {
        let (id, _) = self.id_and_port(name).await.ok()?;
        let mut u = Self::cgroup_usage(&id).await?;
        // Its sidecars' are the instance's: metered with it.
        for sc in self.sidecars_of(name) {
            if let Ok((id, _)) = self.id_and_port(&sc).await
                && let Some(s) = Self::cgroup_usage(&id).await
            {
                u.cpu_ns += s.cpu_ns;
                u.memory_bytes += s.memory_bytes;
            }
        }
        Some(u)
    }

    async fn list(&self, service: Option<&str>) -> Vec<String> {
        let filter = match service {
            Some(s) => format!("label={LABEL}={s}"),
            None => format!("label={LABEL}"),
        };
        listed(docker(&["ps", "-a", "--filter", &filter, "--format", LISTED]).await)
    }

    async fn list_env(&self, service: &str, env: &str) -> Vec<String> {
        let (s, e) = (format!("label={LABEL}={service}"), format!("label={LABEL}.env={env}"));
        listed(docker(&["ps", "-a", "--filter", &s, "--filter", &e, "--format", LISTED]).await)
    }

    async fn ensure_network(&self, name: &str, service: &str, closed: bool) -> anyhow::Result<()> {
        // One already there must be what's asked for: a closed environment never joins a network
        // with a route out (nor an open one loses its own).
        if let Ok(internal) = docker(&["network", "inspect", "-f", "{{.Internal}}", name]).await {
            if (internal.trim() == "true") != closed {
                bail!("network {name} exists {} a route out; a {} environment can't use it", if closed { "with" } else { "without" }, if closed { "closed" } else { "open" });
            }
            if closed && self.isolates() {
                judge_network(name);
            }
            return Ok(());
        }
        let label = format!("{LABEL}={service}");
        let mut args = vec!["--label", &label];
        if closed {
            args.push("--internal");
        }
        // No address of the host's on it either (Docker 28's isolated gateway): its code reaches
        // none of the host's services. rolld then reaches its web instances through their
        // sandboxes' sockets ([`super::ingress`]), so only where those are.
        let isolated = closed && self.isolates();
        if isolated {
            // Before it's there: a start beside this one would take it as it is.
            if let Err(why) = isolated::server(&docker(&isolated::VERSION).await?) {
                bail!("a closed environment needs Docker 28 or later: {why}");
            }
            args.extend(isolated::OPTIONS);
        }
        // An environment's (open or closed) holds its services' instances; a sandbox's own and a
        // peer's way out one container each.
        let (open, shut) = (crate::network_name("", ""), crate::closed_network_name("", ""));
        let environment = name.starts_with(open.strip_suffix('-').unwrap_or(&open)) || name.starts_with(shut.strip_suffix('.').unwrap_or(&shut));
        let size = if environment { super::subnets::ENVIRONMENT } else { super::subnets::SMALL };
        match create_network(&self.networks, &self.home_label, name, size, &args).await {
            Ok(_) => {}
            // Another wake made it meanwhile.
            Err(e) if e.to_string().contains("already exists") => {}
            Err(e) => return Err(e),
        }
        // One made now is that, or nothing starts on it.
        if isolated {
            let judged = not_isolated(name).await;
            if !matches!(judged, Ok(None)) {
                let _ = docker(&["network", "rm", name]).await;
            }
            if let Some(why) = judged? {
                bail!("a closed environment needs a network with no address of the host's on it: {why}");
            }
            JUDGED.lock().insert(name.to_string(), Judged::Known(None));
        }
        Ok(())
    }

    fn network_notice(&self, network: &str) -> Option<String> {
        if !self.isolates() {
            return None;
        }
        judge_network(network);
        match JUDGED.lock().get(network) {
            Some(Judged::Known(said)) => said.clone(),
            _ => None,
        }
    }

    async fn remove_volume(&self, name: &str) -> anyhow::Result<bool> {
        if !volume_exists(name).await? {
            return Ok(false);
        }
        // `-f` leaves a volume in use. Only roll apps' own helpers that mount it go first (the
        // hourly `du`, a backup's, an export's or a restore's), by their exact role labels; anything
        // else that mounts it, an instance of the environment's own included, keeps it (an error,
        // a 409), never removed here.
        let holds = format!("volume={name}");
        for role in HELPER_ROLES {
            let helper = format!("label={LABEL}={role}");
            for id in docker(&["ps", "-aq", "--filter", &holds, "--filter", &helper]).await?.split_whitespace() {
                docker(&["rm", "-fv", id]).await?;
            }
        }
        let others = docker(&["ps", "-aq", "--filter", &holds]).await?;
        if !others.trim().is_empty() {
            bail!("volume {name} is in use by {} container(s) that aren't roll apps' helpers", others.split_whitespace().count());
        }
        let removed = docker(&["volume", "rm", name]).await;
        if volume_exists(name).await? {
            bail!("volume {name} is still there: {}", removed.err().map_or_else(|| "in use".to_string(), |e| format!("{e:#}")));
        }
        Ok(true)
    }

    async fn ensure_peer(&self, spec: &super::PeerSpec) -> anyhow::Result<()> {
        anyhow::ensure!(spec.name.starts_with(super::PREFIX), "{} isn't a roll apps peer", spec.name);
        let digest = spec.digest();
        let forwarders: Vec<String> = spec.forwards.iter().map(|(_, port, _)| format!("{}-{port}", spec.name)).collect();
        // As asked, running, its config in place (a restart of Docker loses its tmpfs) and every
        // forwarder up: nothing to do.
        let running = |name: &str, want: String| {
            let name = name.to_string();
            async move { docker(&["inspect", "-f", &format!("{{{{.State.Running}}}} {{{{index .Config.Labels \"{LABEL}.peer\"}}}}"), &name]).await.is_ok_and(|o| o.trim() == want) }
        };
        let tailscale = spec.kind == crate::peering::PeerKind::Tailscale;
        let secret_file = if tailscale { "/run/ts/key" } else { "/run/wg/wg0.conf" };
        if running(&spec.name, format!("true {digest}")).await && docker(&["exec", &spec.name, "test", "-s", secret_file]).await.is_ok() {
            let mut all = true;
            for f in &forwarders {
                all &= running(f, format!("true {digest}")).await;
            }
            if all {
                return Ok(());
            }
        }
        self.remove_peer(&spec.name, &spec.service, &spec.env).await;
        let labels = [format!("{LABEL}={}", spec.service), format!("{LABEL}.env={}", spec.env), format!("{LABEL}.role=peer"), format!("{LABEL}.peer={digest}"), self.home_label.clone()];
        let (addrs, routes, mtu) = (format!("ADDRS={}", spec.addresses.join(" ")), format!("ROUTES={}", spec.routes.join(" ")), format!("MTU={}", spec.mtu.map(|m| m.to_string()).unwrap_or_default()));
        let mut args: Vec<&str> = vec!["create", "--name", &spec.name, "--network", &spec.network];
        // On the environment's network and the tunnel (and a closed one's way out): forwarding off,
        // so the tunnel reaches only the forwarders' ports, never the network behind them.
        let forwarding = no_forwarding(if tailscale { super::peering_image::TAILSCALE } else { super::peering_image::WIREGUARD }).await;
        args.extend(forwarding.iter().map(String::as_str));
        for (alias, _, _) in &spec.forwards {
            args.extend(["--network-alias", alias]);
        }
        for l in &labels {
            args.extend(["--label", l]);
        }
        let (ts_args, ts_host) = (format!("TS_EXTRA_ARGS=--accept-routes --shields-up{}", spec.login_server.as_deref().map(|u| format!(" --login-server={u}")).unwrap_or_default()), format!("TS_HOSTNAME=roll-{}-{}", spec.service.trim_start_matches("svc_"), spec.env));
        if tailscale {
            // A Tailscale node in userspace: no capability at all, no tun, its key and state only
            // in memory (an ephemeral node), routes reached through its SOCKS5 server.
            args.extend(["--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--read-only", "--tmpfs", "/run/ts:size=64k,mode=0700", "--tmpfs", "/tmp:size=16m", "--tmpfs", "/var/lib/tailscale:size=16m"]);
            args.extend(["--memory", "128m", "--pids-limit", "128", "-e", "TS_AUTHKEY=file:/run/ts/key", "-e", "TS_USERSPACE=true", "-e", "TS_STATE_DIR=/var/lib/tailscale", "-e", "TS_SOCKS5_SERVER=127.0.0.1:1055", "-e", "TS_SOCKET=/tmp/tailscaled.sock", "-e", "TS_ACCEPT_DNS=false", "-e", &ts_host, "-e", &ts_args]);
            args.extend(["--entrypoint", "sh", super::peering_image::TAILSCALE, "-c", super::peering_image::TAILSCALE_SCRIPT]);
        } else {
            // The tunnel in a namespace of its own: NET_ADMIN there and nothing else, no root
            // filesystem to write, its config only in memory.
            args.extend(["--cap-drop", "ALL", "--cap-add", "NET_ADMIN", "--security-opt", "no-new-privileges", "--read-only", "--tmpfs", "/run/wg:size=64k,mode=0700"]);
            args.extend(["--memory", "64m", "--pids-limit", "64", "-e", &addrs, "-e", &routes, "-e", &mtu, "--entrypoint", "sh", super::peering_image::WIREGUARD, "-c", super::peering_image::SCRIPT]);
        }
        docker_within(&args, Some(Duration::from_secs(300))).await.context("the private network's peer")?;
        if let Some(out) = &spec.out_network {
            self.ensure_network(out, &spec.service, false).await?;
            docker(&["network", "connect", out, &spec.name]).await.context("the peer's way out")?;
        }
        docker(&["start", &spec.name]).await?;
        // Its config through stdin into its tmpfs: never on disk, in argv or in an env.
        let mut child = Command::new("docker")
            .args(["exec", "-i", &spec.name, "sh", "-c", if tailscale { "umask 077; cat > /run/ts/.k && mv /run/ts/.k /run/ts/key" } else { "umask 077; cat > /run/wg/.c && mv /run/wg/.c /run/wg/wg0.conf" }])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        {
            use tokio::io::AsyncWriteExt;
            let mut stdin = child.stdin.take().context("no stdin")?;
            stdin.write_all(spec.config.as_bytes()).await?;
        }
        let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output()).await.context("writing the peer's config")??;
        anyhow::ensure!(out.status.success(), "the peer's config wasn't written");
        // Up once its interface is, or (Tailscale) once it has its tailnet address; else it says
        // why it stopped.
        let began = std::time::Instant::now();
        let within = Duration::from_secs(if tailscale { 60 } else { 15 });
        loop {
            let up = match tailscale {
                // (Its daemon's socket is in its tmpfs: the CLI's default isn't writable there.)
                true => docker(&["exec", &spec.name, "tailscale", "--socket=/tmp/tailscaled.sock", "ip", "-4"]).await,
                false => docker(&["exec", &spec.name, "ip", "link", "show", "wg0", "up"]).await,
            };
            if up.is_ok_and(|o| !o.trim().is_empty()) {
                break;
            }
            if !running(&spec.name, format!("true {digest}")).await || began.elapsed() > within {
                let why = docker_logs_tail(&spec.name).await;
                self.remove_peer(&spec.name, &spec.service, &spec.env).await;
                anyhow::bail!("the private network's peer didn't come up: {why}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for ((_, port, target), name) in spec.forwards.iter().zip(&forwarders) {
            // Tailscale's routes through its SOCKS5 server (a MagicDNS name resolved there too).
            let connect = match tailscale {
                true => format!("SOCKS5-CONNECT:127.0.0.1:1055:{target}"),
                false => format!("TCP:{target}"),
            };
            let (listen, net) = (format!("TCP-LISTEN:{port},fork,reuseaddr"), format!("container:{}", spec.name));
            let mut args: Vec<&str> = vec!["run", "-d", "--name", name, "--network", &net];
            for l in &labels {
                args.extend(["--label", l]);
            }
            args.extend(["--cap-drop", "ALL", "--cap-add", "NET_BIND_SERVICE", "--security-opt", "no-new-privileges", "--read-only", "--memory", "32m", "--pids-limit", "64", super::links::IMAGE, &listen, &connect]);
            docker_within(&args, Some(Duration::from_secs(300))).await.context("a private network route's forwarder")?;
        }
        Ok(())
    }

    async fn remove_peer(&self, name: &str, service: &str, env: &str) {
        if !name.starts_with(super::PREFIX) {
            return;
        }
        // The environment's peer and forwarders, by its labels (a name prefix would take
        // `staging-2`'s along with `staging`'s).
        let (s, e, r) = (format!("label={LABEL}={service}"), format!("label={LABEL}.env={env}"), format!("label={LABEL}.role=peer"));
        let Ok(listed) = docker(&["ps", "-a", "--filter", &s, "--filter", &e, "--filter", &r, "--format", "{{.Names}}"]).await else { return };
        for n in listed.lines().map(str::trim).filter(|n| !n.is_empty()) {
            let _ = docker(&["rm", "-fv", n]).await;
        }
        // A closed environment's peer's way out goes with it.
        self.remove_network(&format!("{name}-out")).await;
    }

    async fn remove_network(&self, name: &str) {
        // Only one no container is on, stopped ones included (a stopped instance's start would
        // fail on a network gone, and Docker only refuses with running ones).
        if !name.starts_with(super::PREFIX) {
            return;
        }
        let Ok(on) = docker(&["ps", "-a", "--filter", &format!("network={name}"), "--format", "{{.Names}}"]).await else { return };
        // Its link and egress relays go with it, but one on other networks too (a home's build
        // relay, [`build_relay_on`]) only leaves this one.
        let (relays, others): (Vec<&str>, Vec<&str>) = on.lines().filter(|l| !l.trim().is_empty()).partition(|n| n.starts_with(super::links::NAME_PREFIX) || n.starts_with(super::egress::NAME_PREFIX));
        if others.is_empty() {
            for r in relays {
                let elsewhere = docker(&["inspect", "-f", "{{len .NetworkSettings.Networks}}", r]).await.ok().and_then(|n| n.trim().parse::<usize>().ok()).is_some_and(|n| n > 1);
                let _ = match elsewhere {
                    true => docker(&["network", "disconnect", "-f", name, r]).await,
                    false => docker(&["rm", "-fv", r]).await,
                };
            }
            let _ = docker(&["network", "rm", name]).await;
            JUDGED.lock().remove(name);
            if let Some(p) = &self.egress {
                p.drop_network(name);
            }
        }
    }

    async fn volume_used(&self, name: &str) -> Option<u64> {
        if !name.starts_with(super::PREFIX) {
            return None;
        }
        // Never `-v` a volume that isn't there (Docker would make an empty one).
        docker(&["volume", "inspect", name]).await.ok()?;
        let mount = format!("{name}:/data:ro");
        let label = format!("{LABEL}=usage");
        let mut args = vec!["run", "--rm", "--network", "none", "--label", &label, "--label", &self.home_label, "-v", &mount];
        args.extend(self.runtime_args());
        args.extend([VOLUME_IMAGE, "du", "-skx", "/data"]);
        let out = docker(&args).await.ok()?;
        out.split_whitespace().next()?.parse::<u64>().ok().map(|kib| kib * 1024)
    }

    async fn dial(&self, name: &str, port: u16) -> anyhow::Result<Box<dyn super::ShellStream>> {
        anyhow::ensure!(name.starts_with(super::PREFIX), "{name} isn't a roll apps instance");
        // A relay in the instance's own network namespace (whatever network it's on, closed
        // ones too), its stdin and stdout one connection to the port on its loopback: the link
        // relays' pinned socat, no capability, gone with the connection.
        // Under a runtime whose network a joined container can't see (gVisor), the relay is on
        // the instance's network instead and dials its address there: a port the app binds on
        // its loopback only isn't reached that way.
        let (network, to) = match shares_netns(self.oci_runtime.as_deref()) {
            true => (format!("container:{}", self.network_container(name).await.unwrap_or_else(|| name.to_string())), format!("TCP:127.0.0.1:{port}")),
            false => {
                let out = docker(&["inspect", "-f", "{{range $n, $e := .NetworkSettings.Networks}}{{$n}} {{$e.IPAddress}}\n{{end}}", name]).await?;
                let (net, ip) = out.lines().find_map(|l| l.split_once(' ').filter(|(_, ip)| !ip.trim().is_empty())).context("the instance has no address to dial")?;
                (net.to_string(), format!("TCP:{}:{port}", ip.trim()))
            }
        };
        let mut child = Command::new("docker")
            .args(["run", "-i", "--rm", "--network", &network, "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--read-only", "--memory", "32m", "--pids-limit", "16", "--label", &format!("{LABEL}.role=dial"), "--label", &self.home_label])
            .args([super::links::IMAGE, "-", &to])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("running the relay")?;
        let (stdin, stdout) = (child.stdin.take().context("no stdin")?, child.stdout.take().context("no stdout")?);
        // The child lives as long as the stream (dropping the stream ends it).
        struct Dialed {
            io: tokio::io::Join<tokio::process::ChildStdout, tokio::process::ChildStdin>,
            _child: tokio::process::Child,
        }
        impl tokio::io::AsyncRead for Dialed {
            fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
                std::pin::Pin::new(&mut self.io).poll_read(cx, buf)
            }
        }
        impl tokio::io::AsyncWrite for Dialed {
            fn poll_write(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
                std::pin::Pin::new(&mut self.io).poll_write(cx, buf)
            }
            fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
                std::pin::Pin::new(&mut self.io).poll_flush(cx)
            }
            fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
                std::pin::Pin::new(&mut self.io).poll_shutdown(cx)
            }
        }
        Ok(Box::new(Dialed { io: tokio::io::join(stdout, stdin), _child: child }))
    }

    async fn exec_output(&self, name: &str, command: &str, timeout: Duration, max: usize) -> anyhow::Result<super::ExecOutput> {
        self.exec_output_env(name, command, &[], timeout, max).await
    }

    async fn exec_output_env(&self, name: &str, command: &str, env: &[(&str, &str)], timeout: Duration, max: usize) -> anyhow::Result<super::ExecOutput> {
        let (mut child, _gone, began) = self.exec_spawn(name, command, env, timeout).await?;
        let (out, err) = (child.stdout.take().context("no stdout")?, child.stderr.take().context("no stderr")?);
        let (o, e): (Kept, Kept) = Default::default();
        let (ro, re) = (read_kept(out, max, o.clone()), read_kept(err, max, e.clone()));
        let ended = tokio::time::timeout_at(began + timeout + Duration::from_secs(5), async {
            let _ = tokio::join!(ro, re);
            child.wait().await
        })
        .await;
        // Killed at its timeout (in the container), or still holding its streams: no exit code.
        let code = match ended {
            Ok(Ok(status)) => status.code().filter(|_| began.elapsed() < timeout),
            _ => None,
        };
        let (o, e) = (std::mem::take(&mut *o.lock()), std::mem::take(&mut *e.lock()));
        Ok(super::ExecOutput { code, stdout: o.0, stderr: e.0, truncated: o.1 || e.1 })
    }

    async fn exec_stream_env(&self, name: &str, command: &str, env: &[(&str, &str)], timeout: Duration, max: usize) -> anyhow::Result<super::ExecStream> {
        use tokio::io::AsyncReadExt;
        let (mut child, gone, began) = self.exec_spawn(name, command, env, timeout).await?;
        let (out, err) = (child.stdout.take().context("no stdout")?, child.stderr.take().context("no stderr")?);
        let e: Kept = Default::default();
        let re = read_kept(err, 64 << 10, e.clone());
        // The child (and the env file) live as long as this: dropped unread, the client is killed.
        let ended = Box::pin(async move {
            let _gone = gone;
            let ended = tokio::time::timeout_at(began + timeout + Duration::from_secs(5), async {
                let _ = re.await;
                child.wait().await
            })
            .await;
            let code = match ended {
                Ok(Ok(status)) => status.code().filter(|_| began.elapsed() < timeout),
                _ => None,
            };
            let stderr = std::mem::take(&mut e.lock().0);
            (code, stderr)
        });
        Ok(super::ExecStream { stdout: Box::new(out.take(max as u64)), ended })
    }

    async fn copy_from(&self, name: &str, path: &str) -> anyhow::Result<super::VolumeStream> {
        anyhow::ensure!(name.starts_with(super::PREFIX), "{name} isn't a roll apps instance");
        let mut child = Command::new("docker")
            .args(["cp", &format!("{name}:{path}"), "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("running docker cp")?;
        let out = child.stdout.take().context("no stdout")?;
        Ok(Box::new(ChildReader { child: Some(child), out, exited: None }))
    }

    async fn copy_to(&self, name: &str, dir: &str, mut tar: super::VolumeStream) -> anyhow::Result<()> {
        anyhow::ensure!(name.starts_with(super::PREFIX), "{name} isn't a roll apps instance");
        let mut child = Command::new("docker")
            .args(["cp", "-", &format!("{name}:{dir}")])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("running docker cp")?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        tokio::io::copy(&mut tar, &mut stdin).await?;
        drop(stdin);
        let out = child.wait_with_output().await?;
        anyhow::ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim().chars().take(300).collect::<String>());
        Ok(())
    }

    async fn read_volume(&self, name: &str) -> anyhow::Result<super::VolumeStream> {
        anyhow::ensure!(name.starts_with(super::PREFIX), "{name} isn't a roll apps volume");
        let mount = format!("{name}:/data:ro");
        let mut child = Command::new("docker")
            .args(["run", "--rm", "--network", "none", "--label", &format!("{LABEL}=backup"), "--label", &self.home_label])
            .args(self.runtime_args())
            .args(["-v", &mount, VOLUME_IMAGE, "tar", "c", "-C", "/data", "."])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("running docker for a volume's backup")?;
        let out = child.stdout.take().context("no stdout")?;
        Ok(Box::new(ChildReader { child: Some(child), out, exited: None }))
    }

    async fn export_files(&self, image: &str, dir: &str) -> anyhow::Result<super::VolumeStream> {
        anyhow::ensure!(dir.starts_with('/') && !dir.contains(".."), "{dir} isn't an absolute path");
        // The image's own tar (a static plan's is busybox), no network, its entrypoint replaced.
        let mut child = Command::new("docker")
            .args(["run", "--rm", "--network", "none", "--label", &format!("{LABEL}=export"), "--label", &self.home_label])
            .args(self.runtime_args())
            .args(["--entrypoint", "tar", image, "c", "-C", dir, "."])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("running docker to export files")?;
        let out = child.stdout.take().context("no stdout")?;
        Ok(Box::new(ChildReader { child: Some(child), out, exited: None }))
    }

    async fn write_volume(&self, name: &str, mut tar: super::VolumeStream) -> anyhow::Result<()> {
        anyhow::ensure!(name.starts_with(super::PREFIX), "{name} isn't a roll apps volume");
        self.ensure_volume(name, None).await?;
        let mount = format!("{name}:/data");
        let mut child = Command::new("docker")
            .args(["run", "--rm", "-i", "--network", "none", "--label", &format!("{LABEL}=restore"), "--label", &self.home_label])
            .args(self.runtime_args())
            .args(["-v", &mount, VOLUME_IMAGE, "sh", "-c", RESTORE])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("running docker for a volume's restore")?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        tokio::io::copy(&mut tar, &mut stdin).await.context("streaming the backup in")?;
        drop(stdin);
        let out = child.wait_with_output().await?;
        anyhow::ensure!(out.status.success(), "the restore failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        Ok(())
    }

    fn intercepted(&self, network: &str) -> Option<super::egress::Intercepted> {
        self.egress.as_ref().and_then(|p| p.intercepted(network))
    }

    fn set_interception(&self, network: &str, i: Option<std::sync::Arc<dyn roll_intercept::Interception>>) {
        if let Some(p) = &self.egress {
            p.set_interception(network, i);
        }
    }

    fn closes_egress(&self) -> bool {
        self.egress.is_some()
    }

    async fn egress_proxy(&self, network: &str, _service: &str, hosts: &[String]) -> anyhow::Result<String> {
        let Some(proxies) = &self.egress else { bail!("egress proxies need the Docker daemon on this host") };
        let digest = proxies.serve(network, hosts, true)?;
        let name = super::egress::relay_name(network, &digest);
        let args = super::links::relay_args_as(&name, network, &super::egress::alias(&digest), super::egress::PORT, &proxies.socket_dir(&digest), "egress");
        run_relay(&name, &args, &self.home_label).await.map_err(|e| e.context("the egress proxy's relay"))?;
        Ok(super::egress::proxy_url(network, hosts))
    }

    async fn build_egress(&self, project: &str) -> anyhow::Result<Option<super::BuildEgress>> {
        let network = build_network_name(project);
        self.isolated_build(&network, &format!("{LABEL}.project={project}"), &network, &network).await
    }

    /// The project's builder on a network of its own, made as a closed build's is
    /// ([`Docker::build_network`], a [`super::subnets::BUILDER`]), with this home's one build proxy
    /// connected to it ([`build_relay_on`]): a step shares a segment with that proxy only, never
    /// with another project's builder.
    async fn open_build_egress(&self, project: &str) -> anyhow::Result<Option<super::BuildEgress>> {
        let Some(proxies) = &self.egress else { return Ok(None) };
        let network = open_builder_name(project);
        let _one = BUILD_NETWORKS.lock().await;
        self.build_network(&network, &format!("{LABEL}=build"), super::subnets::BUILDER).await?;
        let key = open_build_key(&self.scratch);
        let digest = proxies.serve(&key, &[super::egress::ANY_PUBLIC.to_string()], false)?;
        let relay = super::egress::relay_name(&key, &digest);
        let ip = build_relay_on(&relay, &network, &super::egress::alias(&digest), super::egress::PORT, &proxies.socket_dir(&digest), &self.home_label).await.context("the build proxy's relay")?;
        Ok(Some(super::BuildEgress { proxy: format!("http://{ip}:{}", super::egress::PORT), builder: network.clone(), network }))
    }

    /// The layer cache's endpoint on this host's loopback (rolld's S3 listener): a relay on the
    /// builder's network answers for it (`roll-layers-<home>`, one per rolld on the host and
    /// connected to each of its builders' networks, as its proxy's relay is), through a link's
    /// socket, so the builder dials it straight. Only a
    /// port one of roll's own listeners answers (`Links::allowing`). Anything else (a public
    /// endpoint) goes through the build's proxy as it is.
    async fn reach_from_build(&self, egress: &super::BuildEgress, url: &str) -> anyhow::Result<(String, Option<String>)> {
        let parsed = url::Url::parse(url).context("the layer cache's endpoint")?;
        let loopback = match parsed.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(d)) => d == "localhost",
            None => false,
        };
        if !loopback {
            return Ok((url.to_string(), None));
        }
        let links = self.links.as_ref().ok_or_else(|| anyhow::anyhow!("this Docker has no relays (remote, macOS or ROLL_APPS_LINK_RELAY=0)"))?;
        anyhow::ensure!(egress.network.starts_with(&open_builder_name("")), "only an open build's network reaches the layer cache");
        let port = parsed.port_or_known_default().ok_or_else(|| anyhow::anyhow!("the layer cache's endpoint has no port"))?;
        links.reach(url);
        anyhow::ensure!(links.serves(port), "port {port} isn't one of roll's own listeners");
        let key = open_build_key(&self.scratch);
        let alias = format!("roll-layers-{}", key.rsplit('-').next().unwrap_or(&key));
        let name = super::egress::relay_name(&key, &format!("layers-{port}"));
        let _one = BUILD_NETWORKS.lock().await;
        build_relay_on(&name, &egress.network, &alias, port, &links.socket_dir(port), &self.home_label).await.context("the layer cache's relay")?;
        let mut reached = parsed.clone();
        reached.set_host(Some(&alias)).context("the layer cache's relay")?;
        Ok((reached.as_str().trim_end_matches('/').to_string(), Some(alias)))
    }

    async fn remove_build_egress(&self, project: &str) {
        // Each builder's container and its cache go with it (`buildx rm`), then its network: the
        // closed builds' with its relay, the other builder's leaving this home's build relays.
        let closed = build_network_name(project);
        let _ = docker(&["buildx", "rm", "-f", &open_builder_name(project)]).await;
        let _ = docker(&["buildx", "rm", "-f", &closed]).await;
        self.remove_network(&closed).await;
        {
            let _one = BUILD_NETWORKS.lock().await;
            self.remove_network(&open_builder_name(project)).await;
        }
        // And their OCI layouts ([`DockerBuilder::with_layouts`]).
        let layouts = layouts_beside(&self.scratch);
        let _ = std::fs::remove_dir_all(layouts.join(open_builder_name(project)));
        let _ = std::fs::remove_dir_all(layouts.join(&closed));
    }

    async fn sweep_build_networks(&self, projects: &std::collections::HashSet<String>) {
        // The open builders of projects with no service (buildx's container for a builder is
        // `buildx_buildkit_<builder>0`), with their caches and networks. Never another rolld's
        // on this host (its projects aren't in this one's store): one on its own network goes
        // only when that network is this home's, one still on the shared network only when its
        // proxy isn't another running rolld's there.
        let builders: std::collections::HashSet<String> = projects.iter().map(|p| open_builder_name(p)).collect();
        let theirs = open_builder_name("");
        if let Ok(listed) = docker(&["ps", "-a", "--filter", &format!("name=buildx_buildkit_{theirs}"), "--format", "{{.Names}}\t{{.CreatedAt}}"]).await {
            let others = other_build_proxies(&open_build_key(&self.scratch)).await;
            for line in listed.lines() {
                let Some((name, created)) = line.split_once('\t') else { continue };
                let Some(builder) = name.strip_prefix("buildx_buildkit_").and_then(|n| n.strip_suffix('0')) else { continue };
                if !orphan_builder(builder, &theirs, &builders, created) {
                    continue;
                }
                let Ok(found) = docker(&["inspect", "-f", "{{range $n, $_ := .NetworkSettings.Networks}}{{$n}} {{end}}\t{{range .Config.Env}}{{.}} {{end}}", name]).await else { continue };
                let (networks, env) = found.split_once('\t').unwrap_or((&found, ""));
                if networks.split_whitespace().any(|n| n == builder) {
                    if !self.home_of(builder).await {
                        continue;
                    }
                } else if !others.as_ref().is_some_and(|o| !env.split_whitespace().filter_map(|l| l.strip_prefix("HTTPS_PROXY=")).any(|p| o.contains(p))) {
                    continue;
                }
                let _ = docker(&["buildx", "rm", "-f", builder]).await;
            }
        }
        // This home's builder networks of no project's, their builders gone (just above, or
        // never made): one made in the last ten minutes may be a build's about to make its builder.
        if let Ok(listed) = docker(&["network", "ls", "--filter", &format!("label={}", self.home_label), "--filter", &format!("name={theirs}"), "--format", "{{.Name}}\t{{.CreatedAt}}"]).await {
            for line in listed.lines() {
                let Some((name, created)) = line.split_once('\t') else { continue };
                if name.starts_with(&theirs) && !builders.contains(name) && !made_within(created, chrono::Duration::minutes(10)) {
                    let _one = BUILD_NETWORKS.lock().await;
                    self.remove_network(name).await;
                }
            }
        }
        self.retire_shared_build_network().await;
        let ours: std::collections::HashSet<String> = projects.iter().map(|p| build_network_name(p)).collect();
        // The OCI layouts of builders of no project (this home's only), and those no build used
        // for a day (a build touches its own as it starts).
        if let Ok(listed) = std::fs::read_dir(layouts_beside(&self.scratch)) {
            for d in listed.filter_map(|e| e.ok()) {
                let name = d.file_name().to_string_lossy().into_owned();
                if !builders.contains(&name) && !ours.contains(&name) {
                    let _ = std::fs::remove_dir_all(d.path());
                    continue;
                }
                let idle = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > LAYOUT_IDLE);
                for l in std::fs::read_dir(d.path()).into_iter().flatten().filter_map(|e| e.ok()) {
                    let path = l.path();
                    if !l.file_type().is_ok_and(|t| t.is_dir()) || !idle(&path) {
                        continue;
                    }
                    // Only with its lock, and still idle under it: a build that took it between
                    // the look and now holds the lock, or touched it first.
                    let Ok(lock) = layout_lock(&path) else { continue };
                    if lock.try_lock().is_ok() && idle(&path) {
                        let _ = std::fs::remove_dir_all(&path);
                    }
                }
            }
        }
        let prefix = format!("{}build-", super::PREFIX);
        let Ok(listed) = docker(&["network", "ls", "--filter", &format!("label={LABEL}.project"), "--format", "{{.Name}}\t{{.CreatedAt}}"]).await else { return };
        for line in listed.lines() {
            let Some((name, created)) = line.split_once('\t') else { continue };
            if !name.starts_with(&prefix) || ours.contains(name) {
                continue;
            }
            // One made in the last ten minutes may be a build's that hasn't started its proxy yet.
            if made_within(created, chrono::Duration::minutes(10)) {
                continue;
            }
            match docker(&["ps", "--filter", &format!("network={name}"), "--format", "{{.Names}}"]).await {
                Ok(running) if running.trim().is_empty() => {}
                _ => continue,
            }
            let _ = docker(&["buildx", "rm", "-f", name]).await;
            self.remove_network(name).await;
        }
    }

    fn egress_refused(&self, network: &str, hosts: &[String]) -> Vec<super::egress::Refused> {
        self.egress.as_ref().map(|p| p.refused(network, hosts)).unwrap_or_default()
    }

    async fn reap_egress(&self, used: &super::egress::InUse) {
        let Some(p) = &self.egress else { return };
        for (network, digest) in p.reap(used) {
            let _ = docker(&["rm", "-fv", &super::egress::relay_name(&network, &digest)]).await;
        }
    }

    fn reach(&self, url: &str) -> String {
        match &self.links {
            Some(l) => l.reach(url),
            None => for_container(url),
        }
    }

    async fn shell(&self, name: &str, command: Option<&str>, cols: u16, rows: u16) -> anyhow::Result<super::Shell> {
        let Some(engine) = &self.engine else { bail!("a shell needs Docker on a local socket") };
        // bash when the image has it, else sh; a login shell, so the image's profile applies. A
        // command (`rails console`) runs as `sh -c` would.
        let login = "if command -v bash >/dev/null 2>&1; then exec bash -l; else exec sh -l; fi";
        let cmd = ["sh", "-c", command.unwrap_or(login)];
        let (id, io) = engine.exec_tty(name, &cmd, &["TERM=xterm-256color"], cols, rows).await?;
        Ok(super::Shell { id, io: Box::new(hyper_util::rt::TokioIo::new(io)) })
    }

    async fn resize_shell(&self, shell: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        match &self.engine {
            Some(e) => e.resize(shell, cols, rows).await,
            None => Ok(()),
        }
    }

    async fn exec(&self, name: &str, command: &str) -> anyhow::Result<super::Exec> {
        let Some(engine) = &self.engine else { bail!("running a command needs Docker on a local socket") };
        anyhow::ensure!(name.starts_with(super::PREFIX), "{name} isn't a roll apps instance");
        // Through the Engine API: the command is in the exec's config, never a process's argv
        // on this host.
        engine.exec_piped(name, &["sh", "-c", command]).await
    }

    async fn exec_exit(&self, id: &str) -> Option<i32> {
        self.engine.as_ref()?.exec_exit(id).await
    }

    async fn exec_signal(&self, id: &str, signal: super::ExecSignal) -> anyhow::Result<()> {
        match &self.engine {
            Some(e) => e.exec_signal(id, signal).await,
            None => Ok(()),
        }
    }

    async fn exec_hang_up(&self, id: &str, grace: std::time::Duration) -> anyhow::Result<()> {
        match &self.engine {
            Some(e) => e.exec_hang_up(id, grace).await,
            None => Ok(()),
        }
    }
}

/// A start's CPU: 4× the limit, at least 1 and at most 4 cores (Cloud Run's startup CPU boost):
/// a boot throttled to a quarter of a core is measurably slower, and the limit applies once the
/// instance answers (`settle`). What it uses is metered either way.
fn boost(cpu: f64) -> f64 {
    (cpu * 4.0).clamp(1.0, 4.0).max(cpu)
}

fn nanos(cpu: f64) -> i64 {
    (cpu * 1e9).round() as i64
}

/// Capabilities Docker grants by default that no app here needs: raw sockets (spoofing on the
/// project network), device nodes, the audit log and file capabilities. What images commonly use
/// (binding low ports, chown and setuid in entrypoints) stays.
pub const CAP_DROP: [&str; 4] = ["NET_RAW", "MKNOD", "AUDIT_WRITE", "SETFCAP"];

/// The Engine API's create config for an instance: the same container the CLI path makes.
/// Half a CPU for the sandbox and the waker: they use none once started, but their start runs
/// in their cgroup, and at a twentieth of a CPU it took 800 ms instead of 170.
///
/// The sandbox's container: busybox asleep, holding the instance's network, its aliases on the
/// project network and its published port; nothing else, and allowed nothing else.
/// The sandbox holding an instance's network. `ingress` (a closed web instance's, with the owner
/// to run as): `socat` joins each caller on `<dir>/s.sock` to the app's port in the sandbox's
/// network namespace, instead of only sleeping.
fn sandbox_config(spec: &InstanceSpec, host_port: Option<u16>, extra: &[(u16, u16)], host_gateway: Option<&str>, ingress: Option<(&std::path::Path, u32, u32)>) -> serde_json::Value {
    use serde_json::json;
    let mut host = json!({
        "Memory": 16i64 << 20,
        "MemorySwap": 16i64 << 20,
        "NanoCpus": 500_000_000i64,
        "PidsLimit": 8,
        "SecurityOpt": ["no-new-privileges"],
        "CapDrop": ["ALL"],
        "ReadonlyRootfs": true,
        "RestartPolicy": {"Name": "no"},
        "Init": true,
        "ExtraHosts": host_gateway.map(|g| vec![format!("host.docker.internal:{g}")]).unwrap_or_default(),
        "LogConfig": {"Type": "none", "Config": {}},
    });
    let mut config = json!({
        "Image": VOLUME_IMAGE,
        "Cmd": ["sleep", "2147483647"],
        "Labels": { LABEL: spec.service, format!("{LABEL}.env"): spec.env, format!("{LABEL}.role"): "network" },
    });
    // The app's port: published on loopback, or (a closed network publishes nothing) only
    // exposed, the sandbox reached at its address there.
    if let Some(p) = spec.port {
        let port = format!("{p}/tcp");
        config["ExposedPorts"] = json!({ &port: {} });
        if let Some(hp) = host_port {
            host["PortBindings"] = json!({ &port: [{"HostIp": "127.0.0.1", "HostPort": hp.to_string()}] });
            config["Labels"][format!("{LABEL}.port")] = json!(p.to_string());
            for (cp, hp) in extra {
                let k = format!("{cp}/tcp");
                config["ExposedPorts"][&k] = json!({});
                host["PortBindings"][&k] = json!([{"HostIp": "127.0.0.1", "HostPort": hp.to_string()}]);
            }
            // A UDP service's port over UDP too, on loopback (any free port: the relay reads it).
            if spec.udp {
                let k = format!("{p}/udp");
                config["ExposedPorts"][&k] = json!({});
                host["PortBindings"][&k] = json!([{"HostIp": "127.0.0.1", "HostPort": ""}]);
            }
        }
        if spec.closed {
            config["Labels"][format!("{LABEL}.closed")] = json!(p.to_string());
        }
    }
    if let (Some((dir, uid, gid)), Some(p)) = (ingress, spec.port) {
        use super::ingress::{MOUNT, SOCKET};
        config["Image"] = json!(super::links::IMAGE);
        // A fork a caller: room for a few hundred at once.
        config["Cmd"] = json!([format!("UNIX-LISTEN:{MOUNT}/{SOCKET},fork,unlink-early,mode=600"), format!("TCP:127.0.0.1:{p}")]);
        config["User"] = json!(format!("{uid}:{gid}"));
        host["Binds"] = json!([format!("{}:{MOUNT}", dir.display())]);
        host["Memory"] = json!(64i64 << 20);
        host["MemorySwap"] = json!(64i64 << 20);
        host["PidsLimit"] = json!(512);
    }
    if let Some(net) = &spec.network {
        host["NetworkMode"] = json!(net);
        config["NetworkingConfig"] = json!({"EndpointsConfig": { net: {"Aliases": spec.aliases} }});
    }
    config["HostConfig"] = host;
    config
}

/// The traffic counter's container ([`super::flows`]), in the sandbox's network namespace:
/// `NET_ADMIN` there and no other capability, as root (nft needs it), a read-only root, its
/// directory the only thing it writes, 32 MiB and a tenth of a CPU. Labelled as its instance's
/// (`.of`), so it goes with it.
fn flows_config(spec: &InstanceSpec, sandbox: &str, dir: &std::path::Path) -> serde_json::Value {
    use serde_json::json;
    let ports: Vec<u16> = spec.port.into_iter().chain(spec.ports.iter().copied()).collect();
    json!({
        "Image": super::flows::IMAGE,
        "Entrypoint": ["sh", "-c"],
        "Cmd": [super::flows::script(&ports)],
        "Labels": { LABEL: spec.service, format!("{LABEL}.env"): spec.env, format!("{LABEL}.role"): "flows", format!("{LABEL}.of"): spec.name },
        "HostConfig": {
            "NetworkMode": format!("container:{sandbox}"),
            "Binds": [format!("{}:{}", dir.display(), super::flows::MOUNT)],
            "Memory": 32i64 << 20,
            "MemorySwap": 32i64 << 20,
            "NanoCpus": 100_000_000i64,
            "PidsLimit": 8,
            "SecurityOpt": ["no-new-privileges"],
            "CapDrop": ["ALL"],
            "CapAdd": ["NET_ADMIN"],
            "ReadonlyRootfs": true,
            "RestartPolicy": {"Name": "no"},
            "LogConfig": {"Type": "none", "Config": {}},
        },
    })
}

/// The waker's container, in the sandbox's network: busybox's `nc` listens once on the app's
/// port (accepting closes its listener, so the app can bind while the caller is held), waits up
/// to a minute for the app to listen, then joins the caller to it. Nothing else: no host, no
/// capabilities, a read-only root, 16 MiB, half a CPU.
fn waker_config(spec: &InstanceSpec, sandbox: &str) -> serde_json::Value {
    use serde_json::json;
    let p = spec.port.unwrap_or(80);
    let relay = format!("i=0; until nc -z 127.0.0.1 {p}; do i=$((i+1)); [ $i -gt 3000 ] && exit 1; sleep 0.02; done; exec nc 127.0.0.1 {p}");
    json!({
        "Image": VOLUME_IMAGE,
        "Cmd": ["nc", "-l", "-p", p.to_string(), "-e", "sh", "-c", relay],
        "Labels": { LABEL: spec.service, format!("{LABEL}.env"): spec.env, format!("{LABEL}.role"): "wake" },
        "HostConfig": {
            "NetworkMode": format!("container:{sandbox}"),
            "Memory": 16i64 << 20,
            "MemorySwap": 16i64 << 20,
            "NanoCpus": 500_000_000i64,
            "PidsLimit": 8,
            "SecurityOpt": ["no-new-privileges"],
            "CapDrop": ["ALL"],
            "ReadonlyRootfs": true,
            "RestartPolicy": {"Name": "no"},
            "LogConfig": {"Type": "none", "Config": {}},
        },
    })
}

/// An instance's config joined to its sandbox's network: no network, port or hosts of its own
/// (Docker refuses those with another container's network).
/// `docker ps`'s names with their role: an instance's sidecars are left out of lists (they go
/// with it, [`Runtime::remove`]), so nothing mistakes one for an instance of its own.
const LISTED: &str = "{{.Names}} {{.Label \"sh.roll.apps.role\"}}";

/// The role labels (`sh.roll.apps=<role>`) of roll apps' short-lived helpers that mount a volume:
/// the only containers [`Runtime::remove_volume`] removes.
const HELPER_ROLES: [&str; 4] = ["usage", "backup", "export", "restore"];

/// Whether volume `name` exists: only an answer that lists none says no. Docker failing to answer
/// (restarting, a timeout) is an error, never "not there".
/// Whether Docker holds volume `name`. With no `docker` on this machine there's none: a rolld
/// that never ran a container (no Docker, as the tests start it) still makes environments.
async fn volume_exists(name: &str) -> anyhow::Result<bool> {
    let only = format!("name=^{}$", regex_escape(name));
    let out = match docker(&["volume", "ls", "-q", "--filter", &only]).await {
        Ok(out) => out,
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => return Ok(false),
        Err(e) => return Err(e),
    };
    Ok(out.lines().any(|l| l.trim() == name))
}

fn regex_escape(s: &str) -> String {
    s.chars().flat_map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { vec![c] } else { vec!['\\', c] }).collect()
}

fn listed(out: anyhow::Result<String>) -> Vec<String> {
    out.map(|s| s.lines().filter_map(|l| l.split_once(' ').map_or(Some(l), |(n, role)| (!matches!(role.trim(), "sidecar" | "flows")).then_some(n))).filter(|n| !n.is_empty()).map(str::to_string).collect()).unwrap_or_default()
}

/// A sidecar's container: its own image, command, settings and size, in `holder`'s network
/// namespace, hardened as the instance is, restarted if it fails.
fn sidecar_config(spec: &InstanceSpec, sc: &super::SidecarSpec, holder: &str) -> anyhow::Result<serde_json::Value> {
    use serde_json::json;
    let mut env = Vec::with_capacity(sc.vars.len());
    for (k, v) in &sc.vars {
        if v.contains('\0') {
            bail!("sidecar {}: variable {k} holds a NUL byte", sc.name);
        }
        env.push(format!("{k}={v}"));
    }
    let mut config = json!({
        "Image": sc.image,
        "Env": env,
        "Labels": {
            LABEL: spec.service,
            format!("{LABEL}.env"): spec.env,
            format!("{LABEL}.deployment"): spec.deployment,
            format!("{LABEL}.role"): "sidecar",
            format!("{LABEL}.of"): spec.name,
        },
        "HostConfig": {
            "Memory": (sc.memory_mb as i64) << 20,
            "MemorySwap": (sc.memory_mb as i64) << 20,
            "NanoCpus": nanos(sc.cpu),
            "PidsLimit": 1024,
            "SecurityOpt": ["no-new-privileges"],
            "CapDrop": CAP_DROP,
            "RestartPolicy": {"Name": "on-failure", "MaximumRetryCount": 5},
            "Init": true,
            "LogConfig": {"Type": "local", "Config": {}},
            "NetworkMode": format!("container:{holder}"),
        },
    });
    if let Some(cmd) = &sc.command {
        config["Entrypoint"] = json!(["sh"]);
        config["Cmd"] = json!(["-c", cmd]);
    }
    Ok(config)
}

fn joined(mut config: serde_json::Value, sandbox: &str) -> serde_json::Value {
    if let Some(o) = config.as_object_mut() {
        o.remove("ExposedPorts");
        o.remove("NetworkingConfig");
    }
    if let Some(h) = config["HostConfig"].as_object_mut() {
        h.remove("PortBindings");
        h.remove("ExtraHosts");
        h.insert("NetworkMode".into(), serde_json::json!(format!("container:{sandbox}")));
    }
    config
}

fn engine_config(spec: &InstanceSpec, host_port: Option<u16>, extra: &[(u16, u16)], host_gateway: Option<&str>) -> anyhow::Result<serde_json::Value> {
    use serde_json::json;
    let mut env = Vec::with_capacity(spec.vars.len());
    for (k, v) in &spec.vars {
        if v.contains('\0') {
            bail!("variable {k} holds a NUL byte");
        }
        env.push(format!("{k}={v}"));
    }
    let mut host = json!({
        "Memory": (spec.memory_mb as i64) << 20,
        "MemorySwap": (spec.memory_mb as i64) << 20,
        "NanoCpus": nanos(boost(spec.cpu)),
        "PidsLimit": 4096,
        // Half its memory, not Docker's 64 MB (a headless Chrome, PyTorch's loaders): tmpfs pages
        // count against the container's own memory limit, so it costs nothing on its own.
        "ShmSize": (((spec.memory_mb as i64) << 20) / 2).max(64 << 20),
        "SecurityOpt": ["no-new-privileges"],
        "CapDrop": CAP_DROP,
        "RestartPolicy": {"Name": "no"},
        "Init": true,
        "ExtraHosts": host_gateway.map(|g| vec![format!("host.docker.internal:{g}")]).unwrap_or_default(),
        "LogConfig": {"Type": "local", "Config": {}},
    });
    let mut config = json!({
        "Image": spec.image,
        "Env": env,
        "Labels": {
            LABEL: spec.service,
            format!("{LABEL}.env"): spec.env,
            format!("{LABEL}.deployment"): spec.deployment,
            format!("{LABEL}.cpu"): nanos(spec.cpu).to_string(),
        },
    });
    if let (Some(p), true) = (spec.port, spec.closed) {
        config["Labels"][format!("{LABEL}.closed")] = json!(p.to_string());
    }
    if let (Some(p), Some(hp)) = (spec.port, host_port) {
        let port = format!("{p}/tcp");
        config["ExposedPorts"] = json!({ &port: {} });
        host["PortBindings"] = json!({ &port: [{"HostIp": "127.0.0.1", "HostPort": hp.to_string()}] });
        config["Labels"][format!("{LABEL}.port")] = json!(p.to_string());
        for (cp, hp) in extra {
            let k = format!("{cp}/tcp");
            config["ExposedPorts"][&k] = json!({});
            host["PortBindings"][&k] = json!([{"HostIp": "127.0.0.1", "HostPort": hp.to_string()}]);
        }
        if spec.udp {
            let k = format!("{p}/udp");
            config["ExposedPorts"][&k] = json!({});
            host["PortBindings"][&k] = json!([{"HostIp": "127.0.0.1", "HostPort": ""}]);
        }
    }
    if let Some(net) = &spec.network {
        host["NetworkMode"] = json!(net);
        config["NetworkingConfig"] = json!({"EndpointsConfig": { net: {"Aliases": spec.aliases} }});
    }
    if let Some((vol, mount)) = &spec.volume {
        host["Binds"] = json!([format!("{vol}:{mount}")]);
    }
    if let Some(cmd) = &spec.command {
        config["Entrypoint"] = json!(["sh"]);
        config["Cmd"] = json!(["-c", cmd]);
    }
    if let Some(h) = &spec.health {
        config["Healthcheck"] = health_config(h);
    }
    config["HostConfig"] = host;
    Ok(config)
}

/// Docker's health check for a worker's `health_command` (nanoseconds; a check may take as long
/// as the interval, at most 30 s).
fn health_config(h: &super::HealthCheck) -> serde_json::Value {
    let ns = |d: Duration| d.as_nanos() as i64;
    serde_json::json!({
        "Test": ["CMD-SHELL", h.command],
        "Interval": ns(h.every),
        "Timeout": ns(h.every.min(Duration::from_secs(30))),
        "Retries": h.failures,
        "StartPeriod": ns(h.start),
    })
}

async fn write_private(path: &std::path::Path, data: &[u8]) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut o = tokio::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    o.mode(0o600);
    let mut f = o.open(path).await?;
    f.write_all(data).await?;
    f.flush().await?;
    Ok(())
}

/// What the `docker` CLI of a build keeps of rolld's environment: how to reach the daemon and
/// where its configuration is, nothing a build's variables could set.
const CLI_ENV: [&str; 8] = ["PATH", "HOME", "DOCKER_HOST", "DOCKER_CONFIG", "DOCKER_CONTEXT", "DOCKER_CERT_PATH", "DOCKER_TLS_VERIFY", "XDG_RUNTIME_DIR"];

/// Whether a network `docker network ls` says was made at `created` (`2026-11-20
/// 22:53:33.596282026 +0100 CET`) is younger than `age`, or its age can't be read.
/// Whether the sweep may remove `builder` (made at `created`, as `docker ps` prints it): one of
/// this runtime's kind (`theirs` is the prefix), of no project in the store, and older than ten
/// minutes (a younger one may be a build's that hasn't started yet).
fn orphan_builder(builder: &str, theirs: &str, ours: &std::collections::HashSet<String>, created: &str) -> bool {
    builder.starts_with(theirs) && !ours.contains(builder) && !made_within(created, chrono::Duration::minutes(10))
}

fn made_within(created: &str, age: chrono::Duration) -> bool {
    let made = created.rsplit_once(' ').and_then(|(t, _)| chrono::DateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S%.f %z").ok());
    made.is_none_or(|m| chrono::Utc::now().signed_duration_since(m) < age)
}

/// A project's closed builds' network, and the name of their builder on it.
pub fn build_network_name(project: &str) -> String {
    format!("{}build-{}", super::PREFIX, project.strip_prefix("prj_").unwrap_or(project))
}

/// The network every open build used to share, with every rolld's build proxy on the host: a
/// step on it shared a layer 2 segment with every other project's builder. Retired: each
/// builder has a network of its own ([`open_builder_name`]); the sweep removes this one once
/// nothing is on it ([`Docker::retire_shared_build_network`]), and a builder still on it is made
/// again on its own ([`isolated_builder`]).
pub const SHARED_BUILD_NETWORK: &str = "roll-apps-build";

/// A project's builder for every build but a closed environment's (its container is buildx's
/// `buildx_buildkit_<name>0`, its cache the volume of that name with `_state`), and its network,
/// which nothing else is on but this home's build relays ([`build_relay_on`]). Never a closed
/// build's (`roll-apps-build-…`, which its sweep takes) nor previews' (`roll-previews-…`).
pub fn open_builder_name(project: &str) -> String {
    format!("{}buildkit-{}", super::PREFIX, project.strip_prefix("prj_").unwrap_or(project))
}

/// The proxy of the open builds of the runtime whose scratch directory is `scratch`, one for
/// every builder of its home. Named by where its socket is (this home's), so two rollds on one
/// host (a test's, a developer's) never take each other's relay.
fn open_build_key(scratch: &std::path::Path) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    let home = Sha256::digest(scratch.with_file_name("egress").to_string_lossy().as_bytes());
    format!("{SHARED_BUILD_NETWORK}-h{}", home.iter().take(5).map(|b| format!("{b:02x}")).collect::<String>())
}

/// Builder networks and this home's build relays change one at a time in this process: a relay
/// leaves its last network (and goes) only while no build is connecting it to another.
static BUILD_NETWORKS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One of this home's build relays (`name`: its build proxy's, or the layer cache's), answering
/// `alias:port` from the socket in `socket_dir`, on builder network `network` too: one container
/// connected to every builder's network as the builder is made, and disconnected before a
/// network goes ([`Docker::remove_network`]). Forwarding is off in it: on many builders'
/// networks, it would otherwise route a step's packet (one sent to its address with `NET_RAW`)
/// on to another project's builder. One made otherwise (labelled with another `shape`: an older
/// rolld's) is made again. Its address on `network`.
async fn build_relay_on(name: &str, network: &str, alias: &str, port: u16, socket_dir: &std::path::Path, home_label: &str) -> anyhow::Result<std::net::IpAddr> {
    use roll_crypto::sha2::{Digest, Sha256};
    let forwarding = no_forwarding(super::links::IMAGE).await;
    let shape = Sha256::digest([&forwarding[..], &super::links::relay_args_as(name, "", alias, port, socket_dir, "egress")].concat().join("\0").as_bytes());
    let shape = shape.iter().take(6).map(|b| format!("{b:02x}")).collect::<String>();
    let mut args = super::links::relay_args_as(name, network, alias, port, socket_dir, "egress");
    args.splice(1..1, [&forwarding[..], &["--label".into(), format!("{LABEL}.shape={shape}")]].concat());
    let make = async || match docker(&labelled(&args, home_label)).await {
        Err(e) if !e.to_string().contains("already in use") => Err(e),
        _ => Ok(()),
    };
    match docker(&["inspect", "-f", &format!("{{{{index .Config.Labels \"{LABEL}.shape\"}}}} {{{{.State.Running}}}}"), name]).await {
        Ok(s) if s.trim() == format!("{shape} true") => {}
        // Stopped: started again, unless a network it was on has gone meanwhile.
        Ok(s) if s.trim() == format!("{shape} false") && docker(&["start", name]).await.is_ok() => {}
        Ok(_) => {
            let _ = docker(&["rm", "-fv", name]).await;
            make().await?;
        }
        Err(_) => make().await?,
    }
    let ip = async || docker(&["inspect", "-f", &format!("{{{{with index .NetworkSettings.Networks \"{network}\"}}}}{{{{.IPAddress}}}}{{{{end}}}}"), name]).await.ok().and_then(|ip| ip.trim().parse::<std::net::IpAddr>().ok());
    if let Some(ip) = ip().await {
        return Ok(ip);
    }
    if let Err(e) = docker(&["network", "connect", "--alias", alias, network, name]).await
        && !e.to_string().contains("already exists")
    {
        return Err(e);
    }
    ip().await.ok_or_else(|| anyhow::anyhow!("the relay {name} has no address on {network}"))
}

/// What a container on more than one network is made with so it's never a router between them
/// (the build relay, an environment's private-network peer; review 31, findings 4 and 5): a
/// container starts with the host's IPv4 forwarding, and a step or a tunnel that frames a packet to
/// it for another of its networks would be passed on. Both only ever answer as themselves (a proxy,
/// `socat`'s forwarders). IPv6's too where the Docker daemon's kernel has IPv6 (the sysctl isn't
/// there without it, and Docker would refuse the container): asked of the daemon, which may be
/// another host's or see another kernel than rolld's (review 32, nit 2), once a process, with
/// `image` (the container's own, pulled for it anyway); roll previews' egress proxy is made the
/// same way (`roll_previews::runtime::no_forwarding`).
pub async fn no_forwarding(image: &str) -> Vec<String> {
    static IPV6: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
    let ipv6 = match IPV6.get() {
        Some(v) => *v,
        None => match daemon_has_ipv6(image).await {
            Some(v) => *IPV6.get_or_init(async || v).await,
            // It couldn't tell (no image, no daemon): this host's, asked again next time.
            None => std::path::Path::new("/proc/sys/net/ipv6/conf/all/forwarding").exists(),
        },
    };
    let mut args = vec!["--sysctl".to_string(), "net.ipv4.ip_forward=0".to_string()];
    if ipv6 {
        args.extend(["--sysctl".to_string(), "net.ipv6.conf.all.forwarding=0".to_string()]);
    }
    args
}

/// Whether the Docker daemon starts a container with IPv6 forwarding set (a throwaway one of
/// `image`, on no network, that runs nothing of the image's): `None` when it failed for another
/// reason than the sysctl.
async fn daemon_has_ipv6(image: &str) -> Option<bool> {
    let probe = ["run", "--rm", "--network", "none", "--label", &format!("{LABEL}.role=probe"), "--sysctl", "net.ipv6.conf.all.forwarding=0", "--entrypoint", "true", image];
    match docker_within(&probe, Some(Duration::from_secs(300))).await {
        Ok(_) => Some(true),
        // Said once (the answer is kept), so a host whose daemon refused the sysctl for another
        // reason says why its containers go without it (review 33, nit 4).
        Err(e) if format!("{e:#}").contains("net.ipv6") => {
            tracing::info!(error = %format!("{e:#}"), "apps: Docker refused net.ipv6.conf.all.forwarding, so containers run without it (no IPv6 here)");
            Some(false)
        }
        Err(_) => None,
    }
}

/// What the name of that proxy's relay starts with (a test removes its own by it).
pub fn open_build_relay_prefix(scratch: &std::path::Path) -> String {
    super::egress::relay_name(&open_build_key(scratch), "")
}

/// Relays of [`SHARED_BUILD_NETWORK`]'s proxies whose socket directory is gone (a rolld home
/// deleted: a test's), but never `key`'s: each would hold a container on the network for good.
async fn drop_dead_relays(key: &str) {
    let ours = super::egress::relay_name(key, "");
    let Ok(on) = docker(&["ps", "-a", "--filter", &format!("network={SHARED_BUILD_NETWORK}"), "--filter", &format!("label={LABEL}.role=egress"), "--format", "{{.Names}}"]).await else { return };
    for relay in on.lines().map(str::trim).filter(|r| r.starts_with(super::egress::NAME_PREFIX) && !r.starts_with(&ours)) {
        let Ok(src) = docker(&["inspect", "-f", "{{range .Mounts}}{{.Source}}{{end}}", relay]).await else { continue };
        // Gone for certain: a directory this process may not read (another rolld's) is no proof.
        if !src.trim().is_empty() && matches!(std::fs::symlink_metadata(src.trim()), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            let _ = docker(&["rm", "-fv", relay]).await;
        }
    }
}

/// The proxy addresses (`http://<ip>:3128`, as a builder's `HTTPS_PROXY` has them) of the relays
/// running on [`SHARED_BUILD_NETWORK`] that aren't `key`'s: other rollds' on this host (older
/// ones, which still build there). None when the network can't be read.
async fn other_build_proxies(key: &str) -> Option<std::collections::HashSet<String>> {
    let ours = super::egress::relay_name(key, "");
    let on = docker(&["network", "inspect", "-f", "{{range .Containers}}{{.Name}}\t{{.IPv4Address}}{{println}}{{end}}", SHARED_BUILD_NETWORK]).await.ok()?;
    let others = on.lines().filter_map(|l| l.split_once('\t')).filter(|(name, _)| name.starts_with(super::egress::NAME_PREFIX) && !name.starts_with(&ours));
    Some(others.filter_map(|(_, ip)| ip.split('/').next().filter(|ip| !ip.is_empty())).map(|ip| format!("http://{ip}:{}", super::egress::PORT)).collect())
}


/// The BuildKit that runs a build's builder ([`apps_build::BUILDKIT_IMAGE`], roll previews' too).
/// A builder made with another is made again.
use apps_build::BUILDKIT_IMAGE;

/// The most a builder's cache keeps: BuildKit's garbage collection brings it back under this
/// (one builder a project, so caches don't grow without bound).
const BUILDER_CACHE: &str = "5GB";

/// Each builder's `buildkitd.toml`: its cache kept under [`BUILDER_CACHE`].
fn buildkitd_config() -> String {
    format!("[worker.oci]\n  gc = true\n  reservedSpace = \"1GB\"\n  maxUsedSpace = \"{BUILDER_CACHE}\"\n")
}

/// Where a builder's BuildKit reads the layer cache's session ([`hand_session`]): its AWS
/// credentials file, in the builder's container.
const LAYERS_SESSION: &str = "/run/roll-layers/credentials";

/// Builders this process found as it wants them, running ([`isolated_builder`]): what they were
/// checked for, and their container's id. While that container still runs, buildx isn't asked
/// again (its `inspect` is a CLI start and a read of the builder's every node, each build).
static READY: std::sync::LazyLock<Mutex<HashMap<String, (String, String)>>> = std::sync::LazyLock::new(Default::default);

/// The builder on a build's network, made once for `proxy` (BuildKit pulls base images and
/// fetches URLs through it too), its cache bounded ([`buildkitd_config`]); one on another
/// network (the retired shared one), for an older proxy address, made before its cache was
/// bounded (no `env.ROLL_CACHE`), or with another BuildKit than [`BUILDKIT_IMAGE`], goes. With the
/// layer cache (`layers`), its BuildKit reads the session from [`LAYERS_SESSION`] and nothing
/// else of AWS's (no config file, no metadata endpoint), and dials `direct` (the cache's relay)
/// itself, not through the proxy; a builder made without those is made again. Whether its
/// container runs already.
async fn isolated_builder(egress: &super::BuildEgress, layers: Option<&super::RemoteLayers>) -> anyhow::Result<bool> {
    let wanted = format!("env.HTTPS_PROXY={}", egress.proxy);
    let bounded = format!("env.ROLL_CACHE={BUILDER_CACHE}");
    let direct = layers.and_then(|l| l.direct.as_deref());
    let net = format!("network={}", egress.network);
    let checked = format!("{net}\n{wanted}\n{bounded}\n{direct:?}\n{}\n{BUILDKIT_IMAGE}", layers.is_some());
    let container = format!("buildx_buildkit_{}0", egress.builder);
    // Checked before and still the same container, running: a builder removed (`buildx rm`) or
    // made again by anyone has another, or none.
    let known = READY.lock().get(&egress.builder).filter(|(c, _)| *c == checked).map(|(_, id)| id.clone());
    if let Some(id) = known {
        if docker(&["inspect", "-f", "{{.Id}} {{.State.Running}}", &container]).await.is_ok_and(|s| s == format!("{id} true")) {
            return Ok(true);
        }
        READY.lock().remove(&egress.builder);
    }
    if let Ok(info) = docker(&["buildx", "inspect", &egress.builder]).await {
        // `Driver Options: … env.HTTPS_PROXY="http://…"`.
        if info.contains(&format!("network=\"{}\"", egress.network))
            && info.contains(&format!("env.HTTPS_PROXY=\"{}\"", egress.proxy))
            && info.contains(&format!("env.ROLL_CACHE=\"{BUILDER_CACHE}\""))
            && info.contains(&format!("image=\"{BUILDKIT_IMAGE}\""))
            && direct.is_none_or(|d| info.contains(&format!("env.NO_PROXY=\"{d}\"")))
            && (layers.is_none() || info.contains(&format!("env.AWS_SHARED_CREDENTIALS_FILE=\"{LAYERS_SESSION}\"")))
        {
            // `Status:                running` (its one node's).
            let running = info.lines().any(|l| l.trim_start().strip_prefix("Status:").is_some_and(|s| s.trim() == "running"));
            if running && let Ok(id) = docker(&["inspect", "-f", "{{.Id}}", &container]).await {
                READY.lock().insert(egress.builder.clone(), (checked, id));
            }
            return Ok(running);
        }
        READY.lock().remove(&egress.builder);
        let _ = docker(&["buildx", "rm", "-f", &egress.builder]).await;
    }
    // buildx reads the file as it makes the builder.
    let config = tempfile::NamedTempFile::new().context("the builder's buildkitd.toml")?;
    std::fs::write(config.path(), buildkitd_config()).context("the builder's buildkitd.toml")?;
    let config_path = config.path().to_string_lossy().into_owned();
    let http = format!("env.HTTP_PROXY={}", egress.proxy);
    let image = format!("image={BUILDKIT_IMAGE}");
    let mut args = vec!["buildx", "create", "--name", &egress.builder, "--driver", "docker-container", "--driver-opt", &net, "--driver-opt", &wanted, "--driver-opt", &http, "--driver-opt", &bounded, "--driver-opt", &image, "--buildkitd-config", &config_path];
    let no_proxy = direct.map(|d| format!("env.NO_PROXY={d}"));
    if let Some(n) = &no_proxy {
        args.extend(["--driver-opt", n]);
    }
    let session = format!("env.AWS_SHARED_CREDENTIALS_FILE={LAYERS_SESSION}");
    if layers.is_some() {
        args.extend(["--driver-opt", &session, "--driver-opt", "env.AWS_CONFIG_FILE=/dev/null", "--driver-opt", "env.AWS_EC2_METADATA_DISABLED=true"]);
    }
    match docker(&args).await {
        Ok(_) => Ok(false),
        Err(e) if e.to_string().contains("existing instance") => Ok(false),
        Err(e) => Err(e.context("a build's builder")),
    }
}

/// The layer cache's session where `builder`'s BuildKit reads it ([`LAYERS_SESSION`], 0600 in its
/// container, which no build step sees), through the container's stdin: never argv, a file on the
/// host or the cache's attributes. Builds of one project on one builder share the file; each
/// writes a session of that project's, and the newest stands. `running`: its container runs
/// already ([`isolated_builder`]).
async fn hand_session(builder: &str, running: bool, g: &crate::layer_cache::Grant) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    // Its container runs from the first build on (`--bootstrap` starts it now).
    if !running {
        docker(&["buildx", "inspect", "--bootstrap", builder]).await?;
    }
    let dir = LAYERS_SESSION.rsplit_once('/').map_or("/run", |(d, _)| d);
    let script = format!("umask 077 && mkdir -p {dir} && cat > {dir}/.new.$$ && mv {dir}/.new.$$ {LAYERS_SESSION}");
    let mut child = Command::new("docker")
        .args(["exec", "-i", &format!("buildx_buildkit_{builder}0"), "sh", "-c", &script])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let file = format!("[default]\naws_access_key_id = {}\naws_secret_access_key = {}\naws_session_token = {}\n", g.access_key_id, g.secret_access_key, g.session_token);
    let mut stdin = child.stdin.take().expect("piped");
    stdin.write_all(file.as_bytes()).await?;
    drop(stdin);
    let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output()).await??;
    anyhow::ensure!(out.status.success(), "writing it in the builder: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

/// The metadata probe's script: data from the metadata endpoint by any cloud's way of asking (a
/// GET with GCP's, Azure's and Oracle's headers, at the paths AWS, GCP, Azure, Hetzner,
/// DigitalOcean, OpenStack and Oracle serve; AWS's IPv6 one and IMDSv2 token, ECS's task
/// endpoint, Alibaba's), each at most 2 s, all at once. Prints `answered` once for each that gave
/// data. An answer that isn't data (IMDSv2's 401 to a plain GET) doesn't count: with a hop limit
/// of 1 the token never reaches a container, so nothing can be read.
const METADATA_PROBE: &str = r#"m=169.254.169.254
get() { wget -q -T 2 -O /dev/null --header 'Metadata-Flavor: Google' --header 'Metadata: true' --header 'Authorization: Bearer Oracle' "http://$1$2" 2>/dev/null && echo answered; }
for p in / /latest/meta-data/ /computeMetadata/v1/ '/metadata/instance?api-version=2021-02-01' /hetzner/v1/metadata /metadata/v1/ /openstack/latest/meta_data.json /opc/v2/instance/ /opc/v1/instance/; do get "$m" "$p" & done
for h in '[fd00:ec2::254]' 100.100.100.200; do get "$h" /latest/meta-data/ & done
get 169.254.170.2 /v2/metadata &
{ printf 'PUT /latest/api/token HTTP/1.0\r\nHost: %s\r\nX-aws-ec2-metadata-token-ttl-seconds: 60\r\n\r\n' "$m" | nc -w 2 "$m" 80 2>/dev/null | head -n 1 | grep -q ' 200' && echo answered; } &
wait"#;

/// Whether the cloud's metadata endpoint gives data to a container on an instances' network:
/// [`METADATA_PROBE`] in a container under the instances' runtime, on a network made as an open
/// environment's is. Both are named `roll-apps-probe-<random>`, labelled `sh.roll.apps=probe`,
/// and removed whatever happened: the container by Docker as it exits (`--rm`), and what a
/// process that stopped mid-probe left by the next [`Runtime::check_node`] ([`remove_probes`]).
async fn metadata_probe(runtime: Option<&str>, pool: &super::subnets::NetworkPool, home_label: &str) -> anyhow::Result<bool> {
    let name = format!("{}probe-{}", super::PREFIX, crate::model::random(10));
    let label = format!("{LABEL}=probe");
    create_network(pool, home_label, &name, super::subnets::SMALL, &["--label", &label]).await.context("the probe's network")?;
    let mut args = vec!["run", "--rm", "--name", &name, "--label", &label, "--label", home_label, "--network", &name, "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--read-only", "--memory", "32m", "--pids-limit", "64"];
    let runtime_args: Vec<&str> = runtime.iter().flat_map(|r| ["--runtime", *r]).collect();
    args.extend(runtime_args);
    args.extend([VOLUME_IMAGE, "sh", "-c", METADATA_PROBE]);
    // Its image may need pulling first.
    let ran = docker_within(&args, Some(Duration::from_secs(300))).await;
    let _ = docker(&["rm", "-fv", &name]).await;
    let _ = docker(&["network", "rm", &name]).await;
    Ok(ran.context("the probe's container")?.lines().any(|l| l.trim() == "answered"))
}

/// Every metadata probe's container, then network (labelled `sh.roll.apps=probe`).
async fn remove_probes() {
    let label = format!("label={LABEL}=probe");
    if let Ok(ids) = docker(&["ps", "-aq", "--filter", &label]).await {
        for id in ids.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let _ = docker(&["rm", "-fv", id]).await;
        }
    }
    if let Ok(ids) = docker(&["network", "ls", "-q", "--filter", &label]).await {
        for id in ids.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let _ = docker(&["network", "rm", id]).await;
        }
    }
}

/// A probe's outcome as the node shows it, logged: an error when instances could read the host's
/// cloud credentials.
fn metadata_verdict(probed: anyhow::Result<bool>) -> MetadataEndpoint {
    match probed {
        Ok(true) => {
            tracing::error!("apps: containers on this node get data from the cloud's metadata endpoint (169.254.169.254), so instances could read the host's credentials: require IMDSv2 with a hop limit of 1 (AWS), or block 169.254.169.254 from Docker's networks (docs/apps/README.md, \"Isolation\")");
            MetadataEndpoint::Reachable
        }
        Ok(false) => MetadataEndpoint::Blocked,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "apps: the metadata endpoint probe didn't run");
            MetadataEndpoint::Unchecked
        }
    }
}

/// The small image that reads or writes a volume for a backup or a restore.
const VOLUME_IMAGE: &str = "busybox:1.37";
/// A restore: the backup (the tar on stdin) extracts into a staging directory on the volume, and
/// only once it extracted whole do the old files go and the new ones move in; a cut-short or
/// broken tar leaves the volume as it was (exit 3).
const RESTORE: &str = r#"set -e; S=/data/.roll-restore; rm -rf "$S"; mkdir "$S"; if ! tar x -C "$S"; then rm -rf "$S"; exit 3; fi; find /data -mindepth 1 -maxdepth 1 ! -name .roll-restore -exec rm -rf {} +; find "$S" -mindepth 1 -maxdepth 1 -exec mv {} /data/ \;; rmdir "$S""#;

type Exited = std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<std::process::ExitStatus>> + Send>>;

/// A child's stdout, read while the child (killed when this drops) runs. Its end waits for the
/// child: one that failed (a daemon error, an image it couldn't pull) is a read error, so a
/// backup that stopped short is never stored as a good one.
/// What [`DockerRuntime::exec_spawn`]'s env file is: removed once dropped.
struct Gone(Option<PathBuf>);

impl Drop for Gone {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// A stream's first bytes as they come, and whether there were more.
type Kept = std::sync::Arc<parking_lot::Mutex<(Vec<u8>, bool)>>;

/// `r` read to its end (so the command never blocks on a full pipe), kept to `max` as it comes:
/// what was read stays even if the stream never ends (a process left holding it).
fn read_kept(mut r: impl tokio::io::AsyncRead + Unpin + Send + 'static, max: usize, kept: Kept) -> tokio::task::JoinHandle<()> {
    use tokio::io::AsyncReadExt;
    tokio::spawn(async move {
        let mut buf = vec![0u8; 16 << 10];
        while let Ok(n) = r.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let mut k = kept.lock();
            let room = max.saturating_sub(k.0.len());
            k.0.extend_from_slice(&buf[..n.min(room)]);
            k.1 |= n > room;
        }
    })
}

struct ChildReader {
    child: Option<tokio::process::Child>,
    out: tokio::process::ChildStdout,
    exited: Option<Exited>,
}

impl tokio::io::AsyncRead for ChildReader {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        use std::task::Poll;
        if self.exited.is_none() {
            let before = buf.filled().len();
            match std::pin::Pin::new(&mut self.out).poll_read(cx, buf) {
                Poll::Ready(Ok(())) if buf.filled().len() == before => {
                    let mut child = self.child.take().expect("the child, until its end");
                    self.exited = Some(Box::pin(async move { child.wait().await }));
                }
                other => return other,
            }
        }
        match self.exited.as_mut().expect("set above").as_mut().poll(cx) {
            Poll::Ready(Ok(s)) if s.success() => Poll::Ready(Ok(())),
            Poll::Ready(Ok(s)) => Poll::Ready(Err(std::io::Error::other(format!("reading the volume failed ({s})")))),
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Builds with BuildKit on this host (`docker build`), at most `slots` at once: one tenant's
/// burst of pushes queues instead of taking every CPU and all memory of the node.
pub struct DockerBuilder {
    slots: tokio::sync::Semaphore,
    /// One more, for a build that isn't a preview's when every slot is taken (Vercel's
    /// prioritized production builds): ten pull requests' builds don't hold up a hotfix.
    reserved: tokio::sync::Semaphore,
    scanner: super::scan::Scanner,
    /// Where each builder's OCI layouts are ([`layouts_beside`]): with them, a build on a
    /// project's builder is exported to one and pulled into the daemon from loopback
    /// ([`super::layout`]) rather than sent whole (`--load`).
    layouts: Option<PathBuf>,
    /// Each builder's layouts, each held by the build that uses it: two builds of a project at
    /// once never write to one layout.
    held: Mutex<HashMap<String, Vec<Arc<tokio::sync::Mutex<()>>>>>,
    /// Its runtime's [`HOME_LABEL`] (`key=value`), known from where the layouts are: on the images
    /// it builds and the scanner's containers. None without layouts (a test's builder).
    home_label: Option<String>,
}

impl DockerBuilder {
    pub fn new(at_once: usize) -> DockerBuilder {
        DockerBuilder { slots: tokio::sync::Semaphore::new(at_once), reserved: tokio::sync::Semaphore::new(1), scanner: Default::default(), layouts: None, held: Default::default(), home_label: None }
    }

    /// Images into the daemon through a loopback registry from layouts under `dir` (the
    /// runtime's [`layouts_beside`] its scratch directory, which removes a project's with it).
    pub fn with_layouts(mut self, dir: PathBuf) -> DockerBuilder {
        // Beside the scratch directory ([`layouts_beside`]), so the runtime's home is its parent.
        self.home_label = dir.parent().map(|home| format!("{HOME_LABEL}={}", home.display()));
        self.layouts = Some(dir);
        self
    }

    /// A layout of `builder`'s no other build holds, and its hold: the file lock beside it
    /// (`<n>.lock`), which the sweep ([`LAYOUT_IDLE`]) must take before it removes the layout,
    /// then touched.
    /// Off the runtime's threads: the file lock waits while the sweep removes the layout (up to
    /// a GiB).
    async fn layout(&self, root: &std::path::Path, builder: &str) -> (PathBuf, LayoutHold) {
        let (dir, mem) = self.free_layout(root, builder);
        let d = dir.clone();
        let file = tokio::task::spawn_blocking(move || {
            let file = layout_lock(&d).and_then(|f| f.lock().map(|()| f)).ok();
            let _ = std::fs::create_dir_all(&d).and_then(|_| std::fs::File::open(&d)?.set_modified(std::time::SystemTime::now()));
            file
        })
        .await
        .ok()
        .flatten();
        (dir, LayoutHold { _mem: mem, _file: file })
    }

    fn free_layout(&self, root: &std::path::Path, builder: &str) -> (PathBuf, tokio::sync::OwnedMutexGuard<()>) {
        let mut held = self.held.lock();
        let all = held.entry(builder.to_string()).or_default();
        for (i, m) in all.iter().enumerate() {
            if let Ok(g) = m.clone().try_lock_owned() {
                return (root.join(builder).join(i.to_string()), g);
            }
        }
        let m = Arc::new(tokio::sync::Mutex::new(()));
        all.push(m.clone());
        (root.join(builder).join((all.len() - 1).to_string()), m.try_lock_owned().expect("a new lock"))
    }
}

/// A build's hold on its layout: this process's (two builds of a project never share one) and
/// the file lock the sweep takes before removing it.
struct LayoutHold {
    _mem: tokio::sync::OwnedMutexGuard<()>,
    _file: Option<std::fs::File>,
}

/// The lock file beside a layout (`<builder>/<n>.lock`): a build holds it while it uses the
/// layout, the sweep while it removes it.
fn layout_lock(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(dir.parent().unwrap_or(dir))?;
    std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.with_extension("lock"))
}

/// Where a runtime whose scratch directory is `scratch` keeps its builders' OCI layouts
/// ([`DockerBuilder::with_layouts`]).
pub fn layouts_beside(scratch: &std::path::Path) -> PathBuf {
    scratch.with_file_name("layouts")
}

/// A layout no build used for this long goes in the build networks' sweep (a project that
/// stopped deploying keeps none).
const LAYOUT_IDLE: Duration = Duration::from_secs(24 * 3600);

/// Pulls from loopback whose registry got no request, one after another (the daemon couldn't
/// reach this host's loopback in a way [`loopback_pulls`] couldn't tell; a failure of the image's
/// own doesn't count); at [`LOOPBACK_GIVE_UP`] this process builds with `--load` for
/// [`LOOPBACK_COOLDOWN`], then tries again.
static LOOPBACK_FAILED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
const LOOPBACK_GIVE_UP: u32 = 3;
/// Until when (unix ms) builds use `--load` only.
static LOOPBACK_OFF_UNTIL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
const LOOPBACK_COOLDOWN: Duration = Duration::from_secs(600);

/// Whether loopback pulls are off now, after failures ([`LOOPBACK_GIVE_UP`]).
fn loopback_off() -> bool {
    code_sql::now_ms() < LOOPBACK_OFF_UNTIL.load(std::sync::atomic::Ordering::Relaxed)
}

/// A loopback pull the registry never saw: the third in a row turns them off for a while.
fn loopback_unreached() {
    if LOOPBACK_FAILED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1 >= LOOPBACK_GIVE_UP {
        LOOPBACK_FAILED.store(0, std::sync::atomic::Ordering::Relaxed);
        LOOPBACK_OFF_UNTIL.store(code_sql::now_ms() + LOOPBACK_COOLDOWN.as_millis() as i64, std::sync::atomic::Ordering::Relaxed);
        tracing::warn!(minutes = LOOPBACK_COOLDOWN.as_secs() / 60, "apps: the daemon didn't reach the loopback registry three times in a row: images go in with --load for a while");
    }
}

/// Whether the daemon can pull from a registry on this host's 127.0.0.1 over plain HTTP: it's on
/// a local socket ([`Engine::local`]; not a remote host), it isn't rootless (its network
/// namespace has a loopback of its own), and it treats `127.0.0.0/8` as an insecure registry
/// range (its default, unless `insecure-registries` was set without it). Asked of the daemon
/// once a process.
async fn loopback_pulls() -> bool {
    static ASKED: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
    *ASKED
        .get_or_init(|| async {
            if Engine::local().is_none() {
                return false;
            }
            let Ok(info) = docker(&["info", "--format", "{{json .SecurityOptions}}\t{{json .RegistryConfig.InsecureRegistryCIDRs}}"]).await else { return false };
            let ok = loopback_daemon(&info);
            if !ok {
                tracing::info!(%info, "apps: images go into the daemon with --load (it can't pull from this host's loopback)");
            }
            ok
        })
        .await
}

/// [`loopback_pulls`]'s verdict on `docker info`'s security options and insecure registry
/// ranges (`["name=seccomp,…","name=rootless"]\t["127.0.0.0/8","::1/128"]`).
fn loopback_daemon(info: &str) -> bool {
    let Some((security, insecure)) = info.split_once('\t') else { return false };
    let security: Vec<String> = serde_json::from_str(security).unwrap_or_default();
    let insecure: Vec<String> = serde_json::from_str(insecure).unwrap_or_default();
    !security.iter().any(|o| o.split(',').any(|kv| kv == "name=rootless")) && insecure.iter().any(|c| c == "127.0.0.0/8")
}

/// The images a build's metadata file (`buildx --metadata-file`) says BuildKit built on: each
/// material of its provenance that's a Docker image (`pkg:docker/<name>@<tag>?platform=…`,
/// BuildKit's package URL of the reference), as `<name>:<tag>` and the digest it resolved to.
/// Nothing for a material named by digest (its digest is its name: `FROM node:22@sha256:…`, whose
/// purl keeps the tag and puts the digest in a `digest=` qualifier) or not understood.
fn resolved_images(metadata: &[u8]) -> Vec<(String, String)> {
    let Ok(m) = serde_json::from_slice::<serde_json::Value>(metadata) else { return Vec::new() };
    let decode = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8().ok().map(|s| s.into_owned());
    let materials = m["buildx.build.provenance"]["materials"].as_array().cloned().unwrap_or_default();
    materials
        .iter()
        .filter_map(|x| {
            let purl = x["uri"].as_str()?.strip_prefix("pkg:docker/")?;
            let (purl, qualifiers) = purl.split_once('?').unwrap_or((purl, ""));
            if qualifiers.split(['&', '#']).any(|q| q.starts_with("digest=")) {
                return None;
            }
            let purl = purl.split('#').next()?;
            let (name, version) = purl.rsplit_once('@')?;
            let (name, tag) = (decode(name)?, decode(version)?);
            let hex = x["digest"]["sha256"].as_str()?;
            let digest = (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())).then(|| format!("sha256:{hex}"))?;
            (!name.is_empty() && !tag.is_empty() && !tag.contains([':', '@', '/'])).then(|| (format!("{name}:{tag}"), digest))
        })
        .collect()
}

/// The image a build's metadata file says it exported (`containerimage.digest`: its manifest, or
/// its index when it has attestations), when that's a sha256 digest.
fn image_digest(metadata: &[u8]) -> Option<String> {
    let m: serde_json::Value = serde_json::from_slice(metadata).ok()?;
    let d = m["containerimage.digest"].as_str()?;
    let hex = d.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).then(|| d.to_string())
}

#[async_trait]
impl Builder for DockerBuilder {
    fn name(&self) -> &'static str {
        "docker"
    }

    async fn build(&self, job: &BuildJob, log: &LogSink, cancel: tokio_util::sync::CancellationToken) -> anyhow::Result<super::Built> {
        let _slot = match self.slots.try_acquire() {
            Ok(s) => s,
            Err(_) if job.priority => match self.reserved.try_acquire() {
                Ok(s) => s,
                Err(_) => {
                    log.line("waiting for another build on this node to finish");
                    tokio::select! {
                        s = self.slots.acquire() => s?,
                        s = self.reserved.acquire() => s?,
                        _ = cancel.cancelled() => bail!("canceled"),
                    }
                }
            },
            Err(_) => {
                log.line("waiting for another build on this node to finish");
                tokio::select! {
                    s = self.slots.acquire() => s?,
                    _ = cancel.cancelled() => bail!("canceled"),
                }
            }
        };
        let dockerfile = job.context.join(&job.dockerfile);
        // Values never reach argv, and never the environment of the CLI but as the build
        // arguments the tree's own Dockerfile declares: each is a BuildKit secret read from a
        // file only rolld can read (a 0700 directory, removed when the build ends).
        let secrets = tempfile::Builder::new().prefix("roll-apps-build-").tempdir().context("a directory for the build's secrets")?;
        let (args, dropped) = super::build_args(job);
        for k in &dropped {
            log.line(super::dropped_arg_line(k));
        }
        let metadata = secrets.path().join("metadata.json");
        // On a project's builder, the image goes into the daemon from a layout of the builder's
        // through a registry on loopback ([`super::layout`]), where the daemon can pull from it;
        // `--load` (the whole image as a tarball) otherwise, and again for a build whose pull
        // failed.
        let mut layout = match (&job.egress, &self.layouts) {
            (Some(e), Some(root)) if !loopback_off() && loopback_pulls().await => Some(self.layout(root, &e.builder).await),
            _ => None,
        };
        // One timeout for the build, whether it's sent again with `--load` or not.
        let deadline = tokio::time::Instant::now() + job.timeout;
        let mut again = false;
        loop {
            let mut cmd = Command::new("docker");
            cmd.env_clear();
            for k in CLI_ENV {
                if let Some(v) = std::env::var_os(k) {
                    cmd.env(k, v);
                }
            }
            cmd.env("DOCKER_BUILDKIT", "1");
            match &job.egress {
                // On the project's builder (its closed builds' or its other builds'), whose network
                // reaches only the proxy to public hosts: its steps get it as the proxy
                // variables every package manager reads, BuildKit pulls and fetches through it, and
                // the image is loaded into the daemon's after.
                Some(e) => {
                    let running = isolated_builder(e, job.remote_layers.as_ref()).await?;
                    cmd.args(["buildx", "build", "--builder", &e.builder, "--progress", "plain", "--file"]).arg(&dockerfile);
                    match &layout {
                        Some((dir, _)) => cmd.arg("--output").arg(format!("type=oci,tar=false,dest={}", dir.display())),
                        None => cmd.arg("--load"),
                    };
                    // What BuildKit resolved each image it built on to, from its own record of the
                    // build (its provenance's materials), which the build's steps can't write.
                    cmd.arg("--metadata-file").arg(&metadata).env("BUILDX_METADATA_PROVENANCE", "min");
                    for k in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
                        cmd.arg("--build-arg").arg(format!("{k}={}", e.proxy));
                    }
                    // The project's layers in roll storage, read first and written after (every
                    // layer, `mode=max`; a failed write fails nothing). The session goes to BuildKit
                    // apart ([`hand_session`]), never in the cache's attributes, which BuildKit keeps
                    // in its builds' history, nor argv; the CLI reads no AWS credentials of its own
                    // (buildx would add them to those attributes).
                    // Storage being down never fails a build: BuildKit skips a cache it can't read
                    // and `ignore-error` a write it can't make; a session it can't be handed skips
                    // the cache.
                    let layers = match &job.remote_layers {
                        Some(r) => match hand_session(&e.builder, running, &r.grant).await {
                            Ok(()) => Some(r),
                            Err(err) => {
                                log.line(format!("the layer cache's session couldn't reach the builder ({err:#}): this build reads only this node's layers"));
                                None
                            }
                        },
                        None => None,
                    };
                    if let Some(r) = layers {
                        let g = &r.grant;
                        let at = |names: &str| format!("type=s3,endpoint_url={},use_path_style=true,region={},bucket={},prefix={},name={names}", g.endpoint, g.region, g.bucket, g.prefix);
                        for name in &r.import {
                            cmd.arg("--cache-from").arg(at(name));
                        }
                        if !r.export.is_empty() {
                            cmd.arg("--cache-to").arg(format!("{},mode=max,ignore-error=true", at(&r.export.join(";"))));
                        }
                        cmd.env("AWS_SHARED_CREDENTIALS_FILE", "/dev/null").env("AWS_CONFIG_FILE", "/dev/null").env("AWS_EC2_METADATA_DISABLED", "true");
                    }
                }
                // Only where the runtime has no egress proxies (a remote daemon, macOS,
                // `ROLL_APPS_LINK_RELAY=0`): the daemon's BuildKit on its default network, which
                // reaches what the host reaches. Links are reached the way instances reach them.
                None => {
                    cmd.args(["build", "--progress", "plain", "--file"]).arg(&dockerfile).args(["--add-host", "host.docker.internal:host-gateway"]);
                }
            }
            cmd.args(["--tag", &job.tag, "--label", &format!("{LABEL}={}", job.service), "--label", &format!("{LABEL}.deployment={}", job.deployment)]);
            if let Some(home) = &self.home_label {
                cmd.args(["--label", home]);
            }
            if let Some(t) = &job.target {
                cmd.args(["--target", t]);
            }
            for (i, (k, v)) in job.env.iter().enumerate() {
                let file = secrets.path().join(i.to_string());
                write_private(&file, v.as_bytes()).await?;
                cmd.arg("--secret").arg(format!("id={k},src={}", file.display()));
            }
            // `--build-arg K` (no `=`) reads the value from the CLI's environment.
            for k in &args {
                let v = job.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()).unwrap_or_default();
                cmd.env(k, v).arg("--build-arg").arg(k);
            }
            if !job.env.is_empty() && !job.own_dockerfile {
                cmd.arg("--build-arg").arg(format!("ROLL_BUILD_ENV={}", job.env_hash));
            }
            if let Some(v) = &job.layers {
                cmd.env(apps_build::LAYERS_ARG, v).arg("--build-arg").arg(apps_build::LAYERS_ARG);
            }
            // (Sent again with `--load`, the build is the one just made: all of it cached, its
            // bases still pulled.)
            if job.no_cache {
                cmd.args(if again { &["--pull"][..] } else { &["--no-cache", "--pull"][..] });
            }
            let mut child = cmd
                .arg(&job.context)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .context("running docker build")?;
            let out = tokio::spawn(pump(child.stdout.take().expect("piped"), log.clone()));
            let err = tokio::spawn(pump(child.stderr.take().expect("piped"), log.clone()));
            let status = tokio::select! {
                s = child.wait() => s?,
                _ = tokio::time::sleep_until(deadline) => {
                    let _ = child.kill().await;
                    bail!("the build took longer than {} minutes", job.timeout.as_secs() / 60);
                }
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    bail!("canceled");
                }
            };
            let _ = (out.await, err.await);
            if !status.success() {
                bail!("the build failed (docker build exited with {})", status.code().unwrap_or(-1));
            }
            if let Some((dir, _)) = &layout {
                let began = std::time::Instant::now();
                let pulled = match image_digest(&std::fs::read(&metadata).unwrap_or_default()) {
                    Some(root) => super::layout::into_daemon(dir, &root, &job.tag, Duration::from_secs(600), &cancel).await,
                    None => Err(super::layout::PullError::Image(anyhow::anyhow!("the build's metadata names no image"))),
                };
                match pulled {
                    Ok((keep, sent)) => {
                        LOOPBACK_FAILED.store(0, std::sync::atomic::Ordering::Relaxed);
                        log.line(format!("pulled the image into Docker from the builder's layout in {} ms ({:.1} MB it didn't have)", began.elapsed().as_millis(), sent as f64 / 1e6));
                        let dir = dir.clone();
                        let _ = tokio::task::spawn_blocking(move || super::layout::prune(&dir, &keep)).await;
                    }
                    Err(super::layout::PullError::Canceled) => bail!("canceled"),
                    Err(e) => {
                        // A layout that let a pull down goes whole; the image comes from the builder's
                        // cache again, sent with `--load`.
                        if matches!(e, super::layout::PullError::Unreached(_)) {
                            loopback_unreached();
                        }
                        tracing::warn!(error = %e, "apps: an image couldn't be pulled from its builder's layout");
                        log.line(format!("the image couldn't be pulled into Docker from the builder's layout ({e}): sending it whole"));
                        let _ = std::fs::remove_dir_all(dir);
                        layout = None;
                        again = true;
                        continue;
                    }
                }
            }
            break;
        }
        // The tag is the deployment's own (`roll-apps-<service>:<deployment>`), never moved.
        docker(&["image", "inspect", "-f", "{{.Id}}", &job.tag]).await?;
        let resolved = std::fs::read(&metadata).map(|m| resolved_images(&m)).unwrap_or_default();
        Ok(super::Built { image: job.tag.clone(), resolved })
    }

    fn shares_caches(&self) -> bool {
        true
    }

    fn takes_remote_layers(&self) -> bool {
        true
    }

    async fn remove_image(&self, image: &str) {
        if image.starts_with(super::PREFIX) {
            let _ = docker(&["image", "rm", image]).await;
        }
    }

    async fn scan(&self, image: &str, service: &str, log: &LogSink) -> anyhow::Result<Option<super::Scanned>> {
        let (found, sbom) = self.scanner.scan(image, service, self.home_label.as_deref(), |n| log.line(n)).await?;
        Ok(Some(super::Scanned { scanner: super::scan::SCANNER.to_string(), found, sbom }))
    }

    async fn load(&self, archive: crate::image_upload::Archive, tag: &str, log: &LogSink) -> anyhow::Result<String> {
        anyhow::ensure!(tag.starts_with(super::PREFIX), "{tag} isn't a roll apps image name");
        let a = archive.path().to_string_lossy().to_string();
        let out = docker_within(&["load", "-q", "-i", &a], Some(Duration::from_secs(600))).await.map_err(|e| anyhow::anyhow!("loading the image failed: {e}"))?;
        // Its names were taken out: what's loaded is an image id.
        let id = out.lines().filter_map(|l| l.trim().strip_prefix("Loaded image ID: ")).next_back().map(str::to_string).ok_or_else(|| anyhow::anyhow!("docker loaded no image by id: {}", out.trim()))?;
        docker(&["tag", &id, tag]).await?;
        log.line(format!("loaded {} as {tag}", id.chars().take(19).collect::<String>()));
        Ok(tag.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_builds_base_digests_come_from_its_provenance_materials() {
        let hex = "be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb";
        let old = "0".repeat(64);
        let m = serde_json::json!({ "buildx.build.provenance": { "materials": [
            // `FROM node:22-slim@sha256:<old>` beside an unpinned `FROM node:22-slim`: never the tag's.
            { "uri": format!("pkg:docker/node@22-slim?digest=sha256%3A{old}&platform=linux%2Famd64"), "digest": { "sha256": old } },
            { "uri": "pkg:docker/node@22-slim?platform=linux%2Famd64", "digest": { "sha256": hex } },
            { "uri": "pkg:docker/ghcr.io/acme/base@1.2?platform=linux%2Famd64", "digest": { "sha256": hex } },
            { "uri": "pkg:docker/localhost%3A5000/x@1", "digest": { "sha256": hex } },
            { "uri": "pkg:docker/alpine@sha256%3A0000", "digest": { "sha256": hex } },
            { "uri": "pkg:docker/busybox@1", "digest": { "sha256": "short" } },
            { "uri": "https://example.com/a.tar", "digest": { "sha256": hex } },
        ] } });
        let got = resolved_images(m.to_string().as_bytes());
        let d = format!("sha256:{hex}");
        assert_eq!(got, [("node:22-slim".to_string(), d.clone()), ("ghcr.io/acme/base:1.2".to_string(), d.clone()), ("localhost:5000/x:1".to_string(), d)]);
        assert!(resolved_images(b"not json").is_empty());
        // Matched to the Dockerfile's names however they're spelled.
        assert!(crate::registry::same_image("node:22-slim", "docker.io/library/node:22-slim") && crate::registry::same_image("node", "node:latest"));
        assert!(!crate::registry::same_image("node:22", "node:22-slim") && !crate::registry::same_image("ghcr.io/acme/base:1.2", "acme/base:1.2"));
    }

    #[test]
    fn images_come_from_loopback_only_where_the_daemon_pulls_from_it() {
        let open = r#"["name=apparmor","name=seccomp,profile=builtin","name=cgroupns"]"#;
        assert!(loopback_daemon(&format!("{open}\t[\"127.0.0.0/8\",\"::1/128\"]")));
        // Rootless: its loopback is its own namespace's. Insecure registries set without loopback.
        assert!(!loopback_daemon("[\"name=seccomp,profile=builtin\",\"name=rootless\"]\t[\"127.0.0.0/8\"]"));
        assert!(!loopback_daemon(&format!("{open}\t[\"10.0.0.0/8\"]")));
        assert!(!loopback_daemon("not docker info"));
    }

    #[test]
    fn the_builder_sweep_removes_only_old_builders_of_no_project() {
        let at = |ago: i64| format!("{} CET", (chrono::Utc::now() - chrono::Duration::minutes(ago)).format("%Y-%m-%d %H:%M:%S %z"));
        let theirs = open_builder_name("");
        let ours: std::collections::HashSet<String> = [open_builder_name("prj_live")].into();
        assert!(orphan_builder(&open_builder_name("prj_gone"), &theirs, &ours, &at(60)));
        assert!(!orphan_builder(&open_builder_name("prj_gone"), &theirs, &ours, &at(2)), "a new one may be a build's starting");
        assert!(!orphan_builder(&open_builder_name("prj_live"), &theirs, &ours, &at(60)));
        assert!(!orphan_builder("someone-elses", &theirs, &ours, &at(60)));
    }

    #[test]
    fn an_instance_config_carries_values_verbatim_and_publishes_only_on_loopback() {
        let pem = "-----BEGIN KEY-----\nabc\n-----END KEY-----";
        let spec = InstanceSpec {
            name: "roll-apps-x".into(),
            service: "svc_x".into(),
            env: "production".into(),
            deployment: "dep_x".into(),
            image: "img".into(),
            command: None,
            vars: vec![("TLS_KEY".into(), pem.into())],
            port: Some(8080),
            ports: vec![9000],
            udp: false,
            cpu: 0.5,
            memory_mb: 512,
            network: Some("roll-apps-net-p-production".into()),
            closed: false,
            aliases: vec!["web".into()],
            volume: None,
            idle_stop_s: None,
            registry: None,
            files: vec![],
            health: None,
            sidecars: vec![],
        };
        let c = engine_config(&spec, Some(41234), &[(9000, 41235)], Some("host-gateway")).unwrap();
        assert_eq!((c["HostConfig"]["PortBindings"]["9000/tcp"][0]["HostPort"].as_str(), c["Labels"]["sh.roll.apps.port"].as_str()), (Some("41235"), Some("8080")));
        assert_eq!(c["Env"][0], format!("TLS_KEY={pem}"));
        assert_eq!(c["HostConfig"]["PortBindings"]["8080/tcp"][0]["HostIp"], "127.0.0.1");
        assert_eq!(c["HostConfig"]["CapDrop"][0], "NET_RAW");
        assert_eq!(c["HostConfig"]["ShmSize"], 256i64 << 20, "half its memory in /dev/shm");
        assert_eq!(c["NetworkingConfig"]["EndpointsConfig"]["roll-apps-net-p-production"]["Aliases"][0], "web");
        assert_eq!(c["Labels"]["sh.roll.apps"], "svc_x");
        let nul = InstanceSpec { vars: vec![("A".into(), "a\0b".into())], ..spec };
        assert!(engine_config(&nul, None, &[], None).is_err());
    }
}
