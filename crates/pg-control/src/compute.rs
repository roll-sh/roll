//! Compute driver: runs unmodified Postgres containers via the Docker CLI.
//!
//! Computes are disposable. A branch's data directory is a local cache of what's durable in
//! object storage; waking an endpoint creates a fresh container over that directory, suspending
//! stops it. Everything that touches PGDATA runs inside the Postgres image, so file ownership is
//! right on any host. The same shape maps onto ECS/EC2 tasks.
//!
//! Computes are cut off from each other and from the host (docs/cloud/README.md, "Postgres
//! computes' networks"). Each
//! project has a network of its own ([`project_network`]): internal, with no address of the
//! host's on it, so its computes reach only each other (replicas their primary, a branch copy its
//! parent). Each compute has a front ([`front_name`], `socat`, roll's own code): on the project's
//! network and on [`EDGE_NETWORK`], where Docker publishes its port on the host's loopback for the
//! proxy and roll's own sessions; and, under the name [`WAL_HOST`], the one way out a compute has,
//! to this daemon's WAL route ([`WalRoute`]) for `restore_command`.
//!
//! On an image with a pooler (`sh.roll.pooler`: roll's, `deploy/postgres`) and with the pooled
//! URL on, the compute also runs PgBouncer on [`POOLER_PORT`], which its front publishes beside
//! Postgres' ([`Ports`]; docs/postgres/pooled-url.md, "Phase 2b").
//!
//! A compute that has to dial something outside (a subscription following a source, roll apps'
//! `data copy --follow`) gets a relay of its own for it, never a route ([`egress_name`],
//! [`DockerDriver::open_egress`]): `socat` on the project's network and on [`EGRESS_NETWORK`],
//! forwarding its one port to the one address roll checked, an IP literal, so nothing inside
//! resolves a name.

use anyhow::{Context, bail};
use pg_storage::{Lsn, Objects};
use roll_net::isolated;
use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tracing::{debug, warn};

/// Where every compute's front publishes its port: containers on it can't reach each other.
pub const EDGE_NETWORK: &str = "roll-edge";
/// What a compute names to fetch WAL (`restore_command`): its project's fronts answer to it.
pub const WAL_HOST: &str = "roll-wal";
pub const WAL_PORT: u16 = 8080;
/// Fronts: `socat` on Alpine, pinned (the same relay roll apps' links run).
const FRONT_IMAGE: &str = "alpine/socat:1.8.0.3@sha256:beb4a68d9e4fe6b0f21ea774a0fde6c31f580dde6368939ed70100c5385b015e";
/// Where relays reach out from: a route out, and no relay reaches another (`enable_icc=false`).
/// Not [`EDGE_NETWORK`], where the fronts publish. `roll-pgout`, like the relays: `roll-egress…`
/// is roll apps' egress proxies' and roll previews'.
pub const EGRESS_NETWORK: &str = "roll-pgout";
/// A relay forwards its port to `$ROLL_TO` (an IP literal and a port), a few connections at once.
const EGRESS_SCRIPT: &str = r#"exec socat TCP-LISTEN:5432,fork,reuseaddr,max-children=8 "$ROLL_TO,connect-timeout=10""#;
/// A front forwards Postgres and its pooler to its compute, and `roll-wal` to this daemon's WAL
/// route.
const FRONT_SCRIPT: &str = r#"socat TCP-LISTEN:5432,fork,reuseaddr "TCP:$ROLL_COMPUTE:5432" & socat TCP-LISTEN:6432,fork,reuseaddr "TCP:$ROLL_COMPUTE:6432" & exec socat TCP-LISTEN:8080,fork,reuseaddr "$ROLL_WAL""#;
/// The fronts [`FRONT_SCRIPT`] makes (`roll.front.v`): an older one is made again at its
/// compute's next start.
const FRONT_VERSION: &str = "2";
/// Where a compute's pooler listens (`deploy/postgres/pgbouncer.ini`).
pub const POOLER_PORT: u16 = 6432;
/// The label of an image whose computes can run a pooler: its value names it (`pgbouncer-1.25.2`).
pub const POOLER_LABEL: &str = "sh.roll.pooler";
/// A pooler's clients, and servers, a descriptor each.
const NOFILE: &str = "nofile=16384:16384";
/// Same on every compute: standbys require these to be >= the primary's.
const MAX_CONNECTIONS: u32 = 200;

/// The environment of every `psql` roll runs as the superuser: it runs as the superuser, only the
/// catalog's names resolve, and from Postgres 17 no event trigger fires
/// ([`crate::roles::catalog_only`]).
fn pgoptions(pg_version: u32) -> String {
    format!("PGOPTIONS={}", crate::roles::catalog_only(pg_version))
}

pub fn container_name(endpoint_id: &str) -> String {
    format!("roll-{endpoint_id}")
}

/// A compute's front: where its port is published and its WAL comes from.
pub fn front_name(endpoint_id: &str) -> String {
    format!("roll-front-{endpoint_id}")
}

/// The relay `id` (a subscription's name) dials out through, and the name its project's
/// computes dial it by: a host name (`_` isn't one's). Not `roll-egress-…`, roll apps' egress
/// proxies' prefix. Only ever found and removed by its labels ([`DockerDriver::close_egress`]).
pub fn egress_name(id: &str) -> String {
    format!("roll-pgout-{}", id.replace('_', "-"))
}

/// A project's network: its computes, their fronts and roll's helpers for it, nothing else.
pub fn project_network(project_id: &str) -> String {
    format!("roll-p-{project_id}")
}

/// The size of a project's network: 62 addresses, a compute and its front for each endpoint.
pub const PROJECT_PREFIX: u8 = roll_net::subnets::PREFIX;

/// Where projects' networks take their addresses (`ROLL_PG_COMPUTE_NETWORKS`): a /26 each from a
/// range of roll's own ([`roll_net::subnets`]). The range must be one the host doesn't route: the
/// default, [`NETWORKS`], holds 1,024 projects and is clear of Docker's pools and roll's AWS VPC
/// (`10.42.0.0/16`).
pub type NetworkPool = roll_net::subnets::Pool;

/// Postgres' range by default: `10.251.0.0/16` (apps take `10.252.0.0/16`, previews
/// `10.253.0.0/16`).
pub const NETWORKS: NetworkPool = NetworkPool::of([10, 251, 0, 0], 16);

fn mask(len: u8) -> u32 {
    if len == 0 { 0 } else { u32::MAX << (32 - len) }
}

/// The addresses of `subnet` (its first address and length) none of `taken` holds, from the top
/// down: not its broadcast address, its network address or its gateway (the first after it).
fn top_free(subnet: (u32, u8), taken: &[u32]) -> impl Iterator<Item = u32> + '_ {
    let (start, len) = (subnet.0 & mask(subnet.1), subnet.1);
    let last = start | !mask(len);
    (start.saturating_add(2)..last).rev().filter(move |a| !taken.contains(a))
}

/// Whether Postgres answers on `port` (a front's): it accepts a connection whether or not its
/// compute runs, so ask for SSL and wait for Postgres' one-byte answer.
pub async fn answers(port: u16) -> bool {
    let ask = async {
        let mut s = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        s.write_all(&[0, 0, 0, 8, 4, 210, 22, 47]).await?;
        let mut b = [0u8; 1];
        s.read_exact(&mut b).await?;
        Ok::<_, std::io::Error>(matches!(b[0], b'N' | b'S'))
    };
    matches!(tokio::time::timeout(Duration::from_millis(500), ask).await, Ok(Ok(true)))
}

/// Where fronts send a compute's WAL requests (`roll-wal:8080`).
#[derive(Clone, Debug)]
pub enum WalRoute {
    /// This daemon's WAL socket (`wal.sock` in this directory, mounted into each front): no
    /// address of the host's is involved, so no firewall sees it.
    Socket(PathBuf),
    /// `host:port` over TCP (Docker Desktop, which can't hand a host's socket to a container):
    /// `host.docker.internal` reaches the host through `host-gateway`, on the front only.
    Tcp(String),
}

impl WalRoute {
    /// From [`crate::Config::internal_url`]: empty for the socket under `home`.
    pub fn new(home: &Path, internal_url: &str) -> anyhow::Result<Self> {
        if internal_url.is_empty() {
            return Ok(WalRoute::Socket(home.join("run")));
        }
        let rest = internal_url.strip_prefix("http://").context("internal_url must be http://host:port")?;
        let host_port = rest.split('/').next().unwrap_or_default();
        let ok = host_port.rsplit_once(':').is_some_and(|(h, p)| {
            !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || b".-[]:".contains(&b)) && p.parse::<u16>().is_ok()
        });
        if !ok {
            bail!("internal_url must be http://host:port, not {internal_url}");
        }
        Ok(WalRoute::Tcp(host_port.to_string()))
    }

    /// The socket this daemon serves WAL on, if it does.
    pub fn socket(&self) -> Option<PathBuf> {
        match self {
            WalRoute::Socket(dir) => Some(dir.join("wal.sock")),
            WalRoute::Tcp(_) => None,
        }
    }
}

/// Where the data directory is mounted, and where PGDATA lives inside it.
///
/// PGDATA is always a subdirectory (`<major>/docker`, the Postgres 18 image layout) rather than
/// the mount root: Docker Desktop doesn't reliably apply the entrypoint's `chown` to a bind-mount
/// root, which makes the first start fail. Older versions mount over the image's `VOLUME` so no
/// anonymous volume is created. Directories from before this layout keep working.
fn mount_and_pgdata(data_dir: &Path, pg_version: u32) -> (&'static str, String) {
    let mount = if pg_version >= 18 { "/var/lib/postgresql" } else { "/var/lib/postgresql/data" };
    if legacy_layout(data_dir, pg_version) {
        return (mount, mount.into());
    }
    (mount, format!("{mount}/{pg_version}/docker"))
}

/// A Postgres <18 cluster written directly at the mount root.
fn legacy_layout(data_dir: &Path, pg_version: u32) -> bool {
    pg_version < 18 && data_dir.join("PG_VERSION").exists()
}

/// PGDATA as seen from the host.
pub fn host_pgdata(data_dir: &Path, pg_version: u32) -> PathBuf {
    if legacy_layout(data_dir, pg_version) {
        return data_dir.to_path_buf();
    }
    data_dir.join(pg_version.to_string()).join("docker")
}

/// Whether a data directory holds an initialised cluster.
pub fn has_cluster(data_dir: &Path, pg_version: u32) -> bool {
    host_pgdata(data_dir, pg_version).join("PG_VERSION").exists()
}

/// Where a running compute is published on the host's loopback: Postgres, and its pooler when it
/// runs one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ports {
    pub direct: u16,
    pub pooled: Option<u16>,
}

/// A client of a compute's pooler (`SHOW CLIENTS`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolerClient {
    pub id: u64,
    pub user: String,
    /// When it connected, in unix seconds (PgBouncer's resolution).
    pub connected: i64,
}

pub struct RunSpec<'a> {
    pub endpoint_id: &'a str,
    /// Its network is the project's ([`project_network`]).
    pub project_id: &'a str,
    pub image: String,
    pub pg_version: u32,
    pub data_dir: &'a Path,
    pub password: &'a str,
    /// CPU limit right now (moved live by the autoscaler).
    pub cpus: f64,
    /// Memory limit right now (moved live with CPU).
    pub mem_mb: u64,
    /// Sized for the minimum so it always fits; the OS page cache uses the rest.
    pub shared_buffers_mb: u64,
    /// Planner hint, sized for the maximum.
    pub cache_mb: u64,
    /// The pooler's settings, when the pooled URL is on: an image with a pooler runs it.
    pub pooler: Option<crate::config::PoolSettings>,
}

pub struct BackupInfo {
    pub start: Lsn,
    pub end: Lsn,
    pub timeline: u32,
    pub bytes: u64,
}

pub struct SnapshotInfo {
    pub checkpoint: Lsn,
    pub redo: Lsn,
    pub timeline: u32,
    pub bytes: u64,
}

pub struct DockerDriver {
    init_dir: PathBuf,
    /// `roll.home=<dir>` on every container and project network, so one daemon's can be found
    /// (and cleaned up).
    home_label: String,
    networks: NetworkPool,
    home: String,
    pub wal: WalRoute,
    /// `uid:gid` that owns the home directory. Computes and helpers run as this user so data
    /// directories stay readable and removable by the daemon (on Linux; Docker Desktop maps it).
    user: String,
    pub host_cpus: f64,
}

/// Lets standbys and branch copies use the replication protocol over the network.
const INIT_SCRIPT: &str = r#"#!/bin/sh
echo "host replication all all scram-sha-256" >> "$PGDATA/pg_hba.conf"
"#;

/// Says in the log when a project's network has the host's address on it: once a network, and
/// nobody who starts a compute waits for it. Its computes run there all the same: a database that
/// ran on an older Docker still starts after roll's update.
fn say_unless_isolated(network: &str) {
    static ASKED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    if !ASKED.lock().unwrap().insert(network.to_string()) {
        return;
    }
    let network = network.to_string();
    tokio::spawn(async move {
        let (Ok(version), Ok(made)) = (docker(&isolated::VERSION).await, docker(&isolated::inspect(&network)).await) else {
            // The next start asks again.
            ASKED.lock().unwrap().remove(&network);
            return;
        };
        if let Err(why) = isolated::judge(&version, &made) {
            warn!(%network, "a Postgres project's network may have the host's address on it: {why}. Upgrade Docker to 28 or later and remove the network while its computes are stopped, and roll makes it again");
        }
    });
}

async fn docker(args: &[&str]) -> anyhow::Result<String> {
    debug!(?args, "docker");
    let out = Command::new("docker").args(args).output().await.context("running docker")?;
    if !out.status.success() {
        bail!("docker {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// What daemons stopped mid-way left (a test's, killed before it removed its computes): each
/// Docker network a pg-control made (`roll-p-*`) with nothing on it, of this home or of a home
/// that's gone from this host; and before that, the stopped containers of a gone home (a compute,
/// a front, a decoy learner), which would otherwise hold their networks. A gone home's daemon
/// can't come back for them, and Docker refuses to remove a network something is on, so a live
/// daemon's never goes: a running front is always on its project's network, and a stopped
/// compute is made again over its data directory when it wakes. Without this they held Docker's
/// shared address pools until nothing else could make a network (2026-12-02: 305 containers and
/// 33 networks of gone test homes).
async fn sweep_orphans(home_label: &str) {
    let gone = |home: &str| !home.is_empty() && !Path::new(home).is_dir();
    let stopped = docker(&["ps", "-aq", "--filter", "label=roll.home", "--filter", "status=exited", "--filter", "status=dead"]).await.unwrap_or_default();
    for id in stopped.split_whitespace() {
        if docker(&["inspect", "-f", "{{index .Config.Labels \"roll.home\"}}", id]).await.is_ok_and(|home| gone(&home)) {
            let _ = docker(&["rm", id]).await;
        }
    }
    let mine = home_label.strip_prefix("roll.home=").unwrap_or_default();
    let networks = docker(&["network", "ls", "--filter", "label=roll.home", "--format", "{{.Name}} {{.Label \"roll.home\"}}"]).await.unwrap_or_default();
    for (name, home) in networks.lines().filter_map(|l| l.split_once(' ')) {
        let on = format!("network={name}");
        if name.starts_with("roll-p-") && (home == mine || gone(home)) && docker(&["ps", "-aq", "--filter", &on]).await.is_ok_and(|ids| ids.is_empty()) {
            let _ = docker(&["network", "rm", name]).await;
        }
    }
}

/// Every IPv4 subnet a Docker network on this host holds.
async fn used_subnets() -> anyhow::Result<Vec<(u32, u8)>> {
    let ids = docker(&["network", "ls", "-q"]).await?;
    let ids: Vec<&str> = ids.split_whitespace().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    // A network removed since the listing (another daemon's, a test's) is "not found" and holds
    // no subnet: the others' answers still count.
    let out = Command::new("docker").args(["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Subnet}} {{end}}"]).args(&ids).output().await.context("running docker")?;
    let errors = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && errors.lines().any(|l| !l.trim().is_empty() && !l.contains("not found")) {
        bail!("docker network inspect: {}", errors.trim());
    }
    Ok(roll_net::subnets::parse(&String::from_utf8_lossy(&out.stdout)))
}

fn after<'a>(text: &'a str, label: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.split_once(label).map(|(_, v)| v.trim()))
}

impl DockerDriver {
    pub async fn new(home: &Path, wal: WalRoute, networks: NetworkPool) -> anyhow::Result<Self> {
        let init_dir = home.join("initdb.d");
        std::fs::create_dir_all(&init_dir)?;
        let script = init_dir.join("10-roll-replication.sh");
        std::fs::write(&script, INIT_SCRIPT)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        }
        // Shared by every daemon on the host (fronts only, roll's own code), so never removed.
        if docker(&["network", "inspect", EDGE_NETWORK]).await.is_err()
            && let Err(e) = docker(&["network", "create", "--label", "roll.network=edge", "-o", "com.docker.network.bridge.enable_icc=false", EDGE_NETWORK]).await
            && !e.to_string().contains("already exists")
        {
            return Err(e); // losing a creation race to another daemon is fine
        }
        if let WalRoute::Socket(dir) = &wal {
            std::fs::create_dir_all(dir)?;
        }
        let home_label = format!("roll.home={}", home.display());
        sweep_orphans(&home_label).await;
        let host_cpus = docker(&["info", "--format", "{{.NCPU}}"]).await?.parse().unwrap_or(1.0);
        let user = {
            use std::os::unix::fs::MetadataExt;
            let meta = std::fs::metadata(home)?;
            format!("{}:{}", meta.uid(), meta.gid())
        };
        Ok(Self { init_dir, home_label, networks, home: home.display().to_string(), user, host_cpus, wal })
    }

    fn cpus(&self, cu: f64) -> String {
        format!("{:.2}", cu.clamp(0.1, self.host_cpus))
    }

    /// The project's network, made if it isn't there: internal, a /26 of [`NetworkPool`], and on
    /// Docker 28 or later with no address of the host's on it (an isolated gateway).
    async fn ensure_network(&self, project_id: &str) -> anyhow::Result<String> {
        let name = project_network(project_id);
        if let Ok(internal) = docker(&["network", "inspect", "-f", "{{.Internal}}", &name]).await {
            if internal != "true" {
                bail!("network {name} has a route out; a project's computes never join one that does");
            }
            say_unless_isolated(&name);
            return Ok(name);
        }
        // Another network (another daemon's) can take the subnet between the look and the create.
        for _ in 0..3 {
            let subnet = self.networks.free_for(project_id, &used_subnets().await?).with_context(|| format!("no /{PROJECT_PREFIX} left in the Postgres computes' range {} (ROLL_PG_COMPUTE_NETWORKS)", self.networks))?;
            match self.create_network(&name, project_id, &subnet).await {
                Err(e) if e.to_string().contains("overlaps") => debug!(network = %name, %subnet, "subnet taken meanwhile; another"),
                Err(e) if !e.to_string().contains("already exists") => return Err(e),
                _ => {
                    say_unless_isolated(&name);
                    return Ok(name);
                }
            }
        }
        bail!("couldn't find a free subnet for {name} in {}", self.networks)
    }

    async fn create_network(&self, name: &str, project_id: &str, subnet: &str) -> anyhow::Result<String> {
        let project = format!("roll.project={project_id}");
        let base = ["network", "create", "--internal", "--subnet", subnet, "--label", &self.home_label, "--label", &project];
        match docker(&[&base[..], &isolated::OPTIONS, &[name]].concat()).await {
            // (Docker 27 knows the option and not this value. What came of it is said by
            // [`say_unless_isolated`].)
            Err(e) if e.to_string().contains("gateway mode") || e.to_string().contains("gateway_mode") => {
                docker(&[&base[..], &[name]].concat()).await
            }
            r => r,
        }
    }

    /// A compute's front, running ([`front_name`]): made unless one for this project runs.
    async fn ensure_front(&self, endpoint_id: &str, network: &str, project_id: &str) -> anyhow::Result<()> {
        let name = front_name(endpoint_id);
        let want = format!("true {project_id}");
        let want = format!("{want} {FRONT_VERSION}");
        let state = docker(&["inspect", "-f", "{{.State.Running}} {{index .Config.Labels \"roll.project\"}} {{index .Config.Labels \"roll.front.v\"}}", &name]).await;
        if state.is_ok_and(|s| s == want) {
            return Ok(());
        }
        let _ = docker(&["rm", "-fv", &name]).await;
        let project = format!("roll.project={project_id}");
        let front = format!("roll.front={endpoint_id}");
        let version = format!("roll.front.v={FRONT_VERSION}");
        let inner = format!("name={network},alias={WAL_HOST}");
        let compute = format!("ROLL_COMPUTE={}", container_name(endpoint_id));
        let (wal, mount) = match &self.wal {
            WalRoute::Socket(dir) => ("ROLL_WAL=UNIX-CONNECT:/run/roll/wal.sock".to_string(), Some(format!("{}:/run/roll:ro", dir.display()))),
            WalRoute::Tcp(host_port) => (format!("ROLL_WAL=TCP:{host_port}"), None),
        };
        let mut args = vec![
            "run", "-d", "--name", &name, "--user", &self.user, "--label", &front, "--label", &version, "--label", &project, "--label", &self.home_label,
            "--network", EDGE_NETWORK, "--network", &inner, "-p", "127.0.0.1::5432", "-p", "127.0.0.1::6432",
            "--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "-e", &compute, "-e", &wal,
        ];
        match &mount {
            Some(m) => args.extend(["-v", m.as_str()]),
            // Only the front, never the compute, has the host's name.
            None => args.extend(["--add-host", "host.docker.internal:host-gateway"]),
        }
        args.extend(["--entrypoint", "sh", FRONT_IMAGE, "-c", FRONT_SCRIPT]);
        docker(&args).await.context("starting the compute's front").map(drop)
    }

    /// A relay for `project_id`'s computes to `to` and nothing else ([`egress_name`]`(id)`,
    /// port 5432), running; its address on the project's network. One already running for the
    /// same project and address is kept. `to` is checked by [`crate::Control::open_egress`].
    pub async fn open_egress(&self, project_id: &str, id: &str, to: SocketAddr) -> anyhow::Result<std::net::IpAddr> {
        let name = egress_name(id);
        let network = self.ensure_network(project_id).await?;
        let target = match to {
            SocketAddr::V4(a) => format!("TCP4:{}:{}", a.ip(), a.port()),
            SocketAddr::V6(a) => format!("TCP6:[{}]:{}", a.ip(), a.port()),
        };
        let want = format!("true {project_id} {target}");
        let ours = self.egress_ids(id).await?;
        let state = match ours.as_slice() {
            [one] => docker(&["inspect", "-f", "{{.State.Running}} {{index .Config.Labels \"roll.project\"}} {{index .Config.Labels \"roll.egress.to\"}}", one]).await.ok(),
            _ => None,
        };
        if state.is_none_or(|s| s != want) {
            // Ours only, by label: a container of that name that isn't stops the run below.
            self.close_egress(id).await?;
            if docker(&["network", "inspect", EGRESS_NETWORK]).await.is_err()
                && let Err(e) = docker(&["network", "create", "--label", "roll.network=egress", "-o", "com.docker.network.bridge.enable_icc=false", EGRESS_NETWORK]).await
                && !e.to_string().contains("already exists")
            {
                return Err(e);
            }
            let (project, egress, to) = (format!("roll.project={project_id}"), format!("roll.egress={id}"), format!("ROLL_TO={target}"));
            let labelled = format!("roll.egress.to={target}");
            // A fixed address, which Docker keeps across restarts: the subscription dials it.
            // Another container can take it between the look and the run: the next one down.
            let mut started = Err(anyhow::anyhow!("no address left for a relay on {network}"));
            for ip in self.relay_addresses(&network, project_id).await? {
                let inner = format!("name={network},alias={name},ip={ip}");
                let args = [
                    "run", "-d", "--name", &name, "--user", &self.user, "--label", &egress, "--label", &labelled, "--label", &project, "--label", &self.home_label,
                    "--network", EGRESS_NETWORK, "--network", &inner, "--restart", "unless-stopped",
                    "--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--pids-limit", "32", "--memory", "64m",
                    "-e", &to, "--entrypoint", "sh", FRONT_IMAGE, "-c", EGRESS_SCRIPT,
                ];
                started = docker(&args).await;
                match &started {
                    // The container was made but couldn't start: ours, by label, gone first.
                    Err(e) if e.to_string().to_lowercase().contains("address already in use") => self.close_egress(id).await?,
                    _ => break,
                }
            }
            started.context("starting the relay out")?;
        }
        let [relay] = self.egress_ids(id).await?.try_into().map_err(|_| anyhow::anyhow!("the relay out {name} isn't there, or is there twice"))?;
        let ip = docker(&["inspect", "-f", &format!("{{{{(index .NetworkSettings.Networks \"{network}\").IPAddress}}}}"), &relay]).await?;
        ip.parse().with_context(|| format!("the relay out has no address on {network}"))
    }

    /// Addresses a relay may take on its project's `network`, best first: from the top of the
    /// subnet down (Docker hands computes and fronts theirs from the bottom), none a running
    /// container holds or one of the project's relays has fixed, stopped or not. A few.
    async fn relay_addresses(&self, network: &str, project_id: &str) -> anyhow::Result<Vec<std::net::Ipv4Addr>> {
        let subnet = docker(&["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Subnet}} {{end}}", network]).await?;
        let subnet = subnet.split_whitespace().find_map(roll_net::subnets::cidr).with_context(|| format!("network {network} has no IPv4 subnet"))?;
        let mut taken: Vec<u32> = docker(&["network", "inspect", "-f", "{{range .Containers}}{{.IPv4Address}} {{end}}", network]).await?.split_whitespace().filter_map(roll_net::subnets::cidr).map(|(a, _)| a).collect();
        let (home, project) = (format!("label={}", self.home_label), format!("label=roll.project={project_id}"));
        let relays = docker(&["ps", "-aq", "--filter", &home, "--filter", &project, "--filter", "label=roll.egress"]).await?;
        let relays: Vec<&str> = relays.split_whitespace().collect();
        if !relays.is_empty() {
            let fixed = format!("{{{{with index .NetworkSettings.Networks \"{network}\"}}}}{{{{with .IPAMConfig}}}}{{{{.IPv4Address}}}}{{{{end}}}}{{{{end}}}}");
            let out = docker(&[&["inspect", "-f", fixed.as_str()][..], &relays[..]].concat()).await?;
            taken.extend(out.split_whitespace().filter_map(|a| a.parse::<std::net::Ipv4Addr>().ok()).map(u32::from));
        }
        Ok(top_free(subnet, &taken).take(3).map(std::net::Ipv4Addr::from).collect())
    }

    /// The containers of the relay `id`: this home's, labelled `roll.egress=<id>`, never by name.
    async fn egress_ids(&self, id: &str) -> anyhow::Result<Vec<String>> {
        let (home, egress) = (format!("label={}", self.home_label), format!("label=roll.egress={id}"));
        let out = docker(&["ps", "-aq", "--filter", &home, "--filter", &egress]).await?;
        Ok(out.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
    }

    /// The relay `id` dialed out through, removed (none is fine): only this home's containers
    /// labelled `roll.egress=<id>`.
    pub async fn close_egress(&self, id: &str) -> anyhow::Result<()> {
        for relay in self.egress_ids(id).await? {
            match docker(&["rm", "-fv", &relay]).await {
                Err(e) if !e.to_string().contains("No such container") => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// This daemon's relays out: each one's id.
    pub async fn egresses(&self) -> anyhow::Result<Vec<String>> {
        let home = format!("label={}", self.home_label);
        let out = docker(&["ps", "-a", "--filter", &home, "--filter", "label=roll.egress", "--format", "{{.Label \"roll.egress\"}}"]).await?;
        Ok(out.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
    }

    /// Remove a project's network once nothing is on it, stopped containers included (one's
    /// start would fail without it), but relays out, which serve only its computes and go with
    /// the last of them. Only ever this daemon's.
    pub async fn drop_network(&self, project_id: &str) {
        let name = project_network(project_id);
        match docker(&["network", "inspect", "-f", "{{index .Labels \"roll.home\"}}", &name]).await {
            Ok(home) if home == self.home => {}
            _ => return,
        }
        let (filter, home) = (format!("network={name}"), format!("label={}", self.home_label));
        let (Ok(on), Ok(relays)) = (docker(&["ps", "-aq", "--filter", &filter]).await, docker(&["ps", "-aq", "--filter", &filter, "--filter", &home, "--filter", "label=roll.egress"]).await) else { return };
        if on.lines().count() != relays.lines().count() {
            return;
        }
        for relay in relays.lines().filter(|r| !r.trim().is_empty()) {
            let _ = docker(&["rm", "-fv", relay.trim()]).await;
        }
        if docker(&["ps", "-aq", "--filter", &filter]).await.is_ok_and(|on| on.is_empty())
            && let Err(e) = docker(&["network", "rm", &name]).await
        {
            debug!(network = %name, error = %e, "project network not removed");
        }
    }

    /// Start a compute and return where it's published, once Postgres accepts queries and its
    /// pooler (if it runs one) answers.
    pub async fn run(&self, spec: &RunSpec<'_>, ready_timeout: Duration) -> anyhow::Result<Ports> {
        let name = container_name(spec.endpoint_id);
        let _ = docker(&["rm", "-fv", &name]).await;
        let network = self.ensure_network(spec.project_id).await?;
        self.ensure_front(spec.endpoint_id, &network, spec.project_id).await?;
        std::fs::create_dir_all(spec.data_dir)?;

        let (mount, pgdata) = mount_and_pgdata(spec.data_dir, spec.pg_version);
        let settings = [
            format!("shared_buffers={}MB", spec.shared_buffers_mb.max(16)),
            format!("effective_cache_size={}MB", spec.cache_mb.max(64)),
            format!("max_connections={MAX_CONNECTIONS}"),
            "jit=off".into(),
            "wal_level=replica".into(),
            "max_wal_senders=10".into(),
            "max_replication_slots=10".into(),
            "wal_compression=on".into(),
            // Segments are archived by the safekeeper; don't keep or recycle extra copies.
            "wal_recycle=off".into(),
            "min_wal_size=32MB".into(),
            "max_slot_wal_keep_size=4GB".into(),
            "hot_standby_feedback=on".into(),
            "random_page_cost=1.1".into(),
            "effective_io_concurrency=200".into(),
            "shared_preload_libraries=pg_stat_statements".into(),
        ];

        let volume = format!("{}:{mount}", spec.data_dir.display());
        let init = format!("{}:/docker-entrypoint-initdb.d:ro", self.init_dir.display());
        let password = format!("POSTGRES_PASSWORD={}", spec.password);
        let pgdata_env = format!("PGDATA={pgdata}");
        let memory = format!("{}m", spec.mem_mb.max(64));
        let cpus = self.cpus(spec.cpus);
        let mut args = vec![
            "run", "-d", "--user", &self.user, "--name", &name, "--network", &network, "--label", "roll.endpoint", "--label", &self.home_label,
            "--cpus", &cpus, "--memory", &memory, "--memory-swap", &memory, "--ulimit", NOFILE,
            "--shm-size", "256m", "--stop-signal", "SIGINT", "--stop-timeout", "60", "-v", &volume, "-v", &init,
            "-e", "POSTGRES_USER=roll", "-e", "POSTGRES_DB=main", "-e", &password, "-e", &pgdata_env,
        ];
        // An image without a pooler ignores these. `roll.pooled`: asked to run one.
        let pool_env = spec.pooler.map(|p| {
            [format!("ROLL_POOL_SIZE={}", p.pool_size), format!("ROLL_POOL_MAX_DB={}", p.max_db_connections), format!("ROLL_POOL_MAX_PREPARED={}", p.max_prepared_statements)]
        });
        if let Some(env) = &pool_env {
            args.extend(["--label", "roll.pooled=1", "-e", "ROLL_POOLER=1"]);
            for e in env {
                args.extend(["-e", e.as_str()]);
            }
        }
        args.push(&spec.image);
        let flags: Vec<String> = settings.iter().map(|s| format!("-c{s}")).collect();
        args.extend(flags.iter().map(String::as_str));

        // A brand-new cluster can fail its first start on Docker Desktop: the entrypoint's
        // `chown` of PGDATA isn't always visible yet when the server checks ownership. Retrying
        // as-is would skip initdb *and* the init scripts, so start the fresh cluster over.
        let fresh = !has_cluster(spec.data_dir, spec.pg_version);
        let mut attempt = 1;
        loop {
            docker(&args).await?;
            match self.wait_ready(&name, ready_timeout).await {
                Ok(()) => {
                    let ports = self.ports(spec.endpoint_id, spec.pooler.is_some()).await?;
                    if let Some(pooled) = ports.pooled {
                        self.wait_pooler(&name, pooled, ready_timeout).await?;
                    }
                    return Ok(ports);
                }
                Err(e) if fresh && attempt < 3 && e.to_string().contains("has wrong ownership") => {
                    warn!(container = %name, attempt, "fresh cluster hit the ownership race; initialising again");
                    let _ = docker(&["rm", "-fv", &name]).await;
                    let pgdata = host_pgdata(spec.data_dir, spec.pg_version);
                    std::fs::remove_dir_all(&pgdata).or_else(|e| match e.kind() {
                        std::io::ErrorKind::NotFound => Ok(()),
                        _ => Err(e),
                    })?;
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn wait_ready(&self, name: &str, timeout: Duration) -> anyhow::Result<()> {
        // `-h 127.0.0.1` skips the socket-only server the entrypoint runs during initdb.
        let deadline = Instant::now() + timeout;
        let mut delay = Duration::from_millis(50);
        loop {
            if docker(&["exec", name, "pg_isready", "-q", "-h", "127.0.0.1", "-U", "roll", "-d", "main"]).await.is_ok() {
                return Ok(());
            }
            if Instant::now() > deadline {
                let logs = self.logs(name).await.unwrap_or_default();
                bail!("compute {name} did not become ready:\n{logs}");
            }
            if !self.is_running(name).await {
                let logs = self.logs(name).await.unwrap_or_default();
                bail!("compute {name} exited:\n{logs}");
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_millis(500));
        }
    }

    /// Until the compute's pooler answers on `port` (its front's): PgBouncer starts before
    /// Postgres, so this is short; no client reaches it before.
    async fn wait_pooler(&self, name: &str, port: u16, timeout: Duration) -> anyhow::Result<()> {
        let deadline = Instant::now() + timeout;
        while !answers(port).await {
            if Instant::now() > deadline || !self.is_running(name).await {
                let logs = self.logs(name).await.unwrap_or_default();
                bail!("compute {name}'s pooler did not answer:\n{logs}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    }

    pub async fn logs(&self, name: &str) -> anyhow::Result<String> {
        let out = Command::new("docker").args(["logs", "--tail", "40", name]).output().await?;
        Ok(format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    /// Where an endpoint's compute is published on the host's loopback (its front's ports): its
    /// pooler's too, when `pooling` (the pooled URL is on) and the compute runs one (its image is
    /// labelled [`POOLER_LABEL`], and it was started with one).
    pub async fn ports(&self, endpoint_id: &str, pooling: bool) -> anyhow::Result<Ports> {
        let out = docker(&["port", &front_name(endpoint_id)]).await?;
        let published = |port: u16| {
            let want = format!("{port}/tcp ->");
            out.lines().filter(|l| l.starts_with(&want)).find_map(|l| l.rsplit(':').next()?.trim().parse::<u16>().ok())
        };
        let direct = published(5432).context("no published port")?;
        let mut pooled = None;
        if pooling {
            let format = format!("{{{{index .Config.Labels \"{POOLER_LABEL}\"}}}} {{{{index .Config.Labels \"roll.pooled\"}}}}");
            let labels = docker(&["inspect", "-f", &format, &container_name(endpoint_id)]).await?;
            if labels.split_once(' ').is_some_and(|(pooler, asked)| !pooler.is_empty() && pooler != "<no value>" && asked == "1") {
                pooled = published(POOLER_PORT);
            }
        }
        Ok(Ports { direct, pooled })
    }

    /// Whether `image` runs a pooler ([`POOLER_LABEL`]), as far as this host knows: `None` when it
    /// isn't here yet (a compute's start pulls it).
    pub async fn image_pools(&self, image: &str) -> Option<bool> {
        let format = format!("{{{{index .Config.Labels \"{POOLER_LABEL}\"}}}}");
        let label = docker(&["image", "inspect", "-f", &format, image]).await.ok()?;
        Some(!label.is_empty() && label != "<no value>")
    }

    /// `sql` on the compute's pooler's admin console: its socket inside the container, as the
    /// pooler's own user (`peer`). No credential. Bounded: the reconciler waits on it.
    async fn pooler_admin(&self, endpoint_id: &str, sql: &str) -> anyhow::Result<String> {
        let port = POOLER_PORT.to_string();
        let name = container_name(endpoint_id);
        let args = ["exec", "-u", self.pooler_user(), &name, "psql", "-h", "/tmp", "-p", &port, "-U", "postgres", "-d", "pgbouncer", "-qAX", "-F", "\t", "-c", sql];
        tokio::time::timeout(std::time::Duration::from_secs(10), docker(&args)).await.context("the pooler's admin console didn't answer within 10 s")?
    }

    /// Who the pooler runs as: the container's user, or the image's `postgres` when that's root
    /// (PgBouncer refuses root; roll-start.sh drops to it), whom the console's `peer` line admits.
    fn pooler_user(&self) -> &str {
        if self.user.split(':').next() == Some("0") { "postgres" } else { &self.user }
    }

    /// A running compute's pooler at a new size ([`crate::Config::pool_settings`]): written to
    /// its config, which a restart of it reads too, then reloaded (`roll-pool-size.sh` in the
    /// image). Its clients and servers stay.
    pub async fn set_pool_size(&self, endpoint_id: &str, p: crate::config::PoolSettings) -> anyhow::Result<()> {
        let (size, max) = (p.pool_size.to_string(), p.max_db_connections.to_string());
        docker(&["exec", "-u", self.pooler_user(), &container_name(endpoint_id), "roll-pool-size.sh", &size, &max]).await.map(drop)
    }

    /// Whether a running compute's pooler has work in hand: a server serving a client (a query or
    /// a transaction in progress), or a client waiting for one (`SHOW POOLS`). Idle clients don't
    /// count. A pooler that doesn't answer has none.
    pub async fn pooler_busy(&self, endpoint_id: &str) -> bool {
        match self.pooler_admin(endpoint_id, "SHOW POOLS").await {
            Ok(out) => pools_busy(&out),
            Err(e) => {
                debug!(endpoint = endpoint_id, error = %e, "the pooler didn't answer SHOW POOLS");
                false
            }
        }
    }

    /// The clients of a running compute's pooler.
    pub async fn pooler_clients(&self, endpoint_id: &str) -> anyhow::Result<Vec<PoolerClient>> {
        Ok(parse_clients(&self.pooler_admin(endpoint_id, "SHOW CLIENTS").await?))
    }

    /// End one of the pooler's clients (`admin forced disconnect`). One gone already is fine.
    pub async fn kill_pooler_client(&self, endpoint_id: &str, id: u64) -> anyhow::Result<()> {
        match self.pooler_admin(endpoint_id, &format!("KILL_CLIENT {id}")).await {
            Err(e) if e.to_string().contains("client not found") => Ok(()),
            r => r.map(drop),
        }
    }

    /// The image a container runs (its id, whatever reference started it).
    pub async fn image_id(&self, name: &str) -> anyhow::Result<String> {
        docker(&["inspect", "-f", "{{.Image}}", name]).await
    }

    pub async fn is_running(&self, name: &str) -> bool {
        docker(&["inspect", "-f", "{{.State.Running}}", name]).await.is_ok_and(|s| s == "true")
    }

    pub async fn stop(&self, endpoint_id: &str) -> anyhow::Result<()> {
        let name = container_name(endpoint_id);
        match docker(&["stop", "-t", "60", &name]).await {
            Err(e) if e.to_string().contains("No such container") => Ok(()),
            r => r.map(drop),
        }
    }

    /// Remove an endpoint's compute and its front ([`Self::drop_network`] then takes the
    /// project's network once it's the last).
    pub async fn remove(&self, endpoint_id: &str) -> anyhow::Result<()> {
        let _ = docker(&["rm", "-fv", &container_name(endpoint_id), &front_name(endpoint_id)]).await;
        Ok(())
    }

    /// Live resize of CPU and memory, without restart.
    pub async fn set_size(&self, endpoint_id: &str, cu: f64, mem_mb: u64) -> anyhow::Result<()> {
        let memory = format!("{}m", mem_mb.max(64));
        let name = container_name(endpoint_id);
        let cpus = self.cpus(cu);
        docker(&["update", "--cpus", &cpus, "--memory", &memory, "--memory-swap", &memory, &name]).await.map(drop)
    }

    /// Non-reclaimable memory (anonymous + shared buffers) of a running compute, in bytes.
    pub async fn memory_in_use(&self, endpoint_id: &str) -> Option<u64> {
        let stat = docker(&["exec", &container_name(endpoint_id), "cat", "/sys/fs/cgroup/memory.stat"]).await.ok()?;
        let get = |k: &str| {
            stat.lines().find_map(|l| l.strip_prefix(k).and_then(|v| v.trim().parse::<u64>().ok())).unwrap_or(0)
        };
        Some(get("anon ") + get("shmem "))
    }

    /// CPU use in cores for every running roll compute, keyed by endpoint id.
    pub async fn cpu_usage(&self) -> anyhow::Result<HashMap<String, f64>> {
        let filter = format!("label={}", self.home_label);
        let ids = docker(&["ps", "-q", "--filter", &filter, "--filter", "label=roll.endpoint"]).await?;
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut args = vec!["stats", "--no-stream", "--format", "{{.Name}}\t{{.CPUPerc}}"];
        args.extend(ids.lines());
        let out = docker(&args).await?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let (name, pct) = l.split_once('\t')?;
                let ep = name.strip_prefix("roll-")?;
                let cores = pct.trim_end_matches('%').parse::<f64>().ok()? / 100.0;
                Some((ep.to_string(), cores))
            })
            .collect())
    }

    /// Consistent copy of a running compute's data into `dest` with `pg_basebackup` (branching).
    pub async fn basebackup(
        &self,
        project_id: &str,
        source_endpoint: &str,
        image: &str,
        pg_version: u32,
        password: &str,
        dest: &Path,
    ) -> anyhow::Result<()> {
        std::fs::create_dir_all(dest)?;
        let (mount, pgdata) = mount_and_pgdata(dest, pg_version);
        let volume = format!("{}:{mount}", dest.display());
        let pw = format!("PGPASSWORD={password}");
        let host = container_name(source_endpoint);
        let network = project_network(project_id);
        docker(&[
            "run", "--rm", "--user", &self.user, "--network", &network, "--label", &self.home_label, "-v", &volume, "-e", &pw, image,
            "pg_basebackup", "-h", &host, "-U", "roll", "-D", &pgdata, "-X", "stream", "-c", "fast",
        ])
        .await
        .map(drop)
    }

    /// Consistent copy of a running compute's data directory into `dest` by the file system:
    /// `cp --reflink=auto` between `pg_backup_start` and `pg_backup_stop` (the low-level backup
    /// API), then the WAL up to the stop and its `backup_label`. On XFS or btrfs the copy shares
    /// every block with the parent (instant, nothing written); on other file systems it's a
    /// plain copy, as fast as the disk. The branch replays the WAL from the backup's start on
    /// its first start.
    pub async fn online_clone(&self, source_endpoint: &str, password: &str, src: &Path, dest: &Path, pg_version: u32) -> anyhow::Result<()> {
        let (mount, pgdata) = mount_and_pgdata(src, pg_version);
        let rel = pgdata.strip_prefix(mount).unwrap_or("").trim_start_matches('/').to_string();
        let pw = format!("PGPASSWORD={password}");
        let name = container_name(source_endpoint);
        // One session holds the backup from start to stop.
        let pgoptions = pgoptions(pg_version);
        let mut psql = Command::new("docker")
            .args(["exec", "-i", "-e", &pw, "-e", &pgoptions, &name, "psql", "-h", "127.0.0.1", "-U", "roll", "-d", "postgres", "-qAtX", "-v", "ON_ERROR_STOP=1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = psql.stdin.take().context("psql's stdin")?;
        let mut out = BufReader::new(psql.stdout.take().context("psql's stdout")?).lines();
        // A temporary slot, reserved now, holds every WAL segment from here until this session
        // ends (after the WAL is copied): a checkpoint during the copy can't recycle the start.
        let slot = crate::ids::new_id("roll_clone");
        stdin.write_all(format!("SELECT 1 FROM pg_create_physical_replication_slot('{slot}', true, true);\n").as_bytes()).await?;
        stdin.write_all(b"SELECT pg_backup_start('roll-branch', true);\n").await?;
        stdin.flush().await?;
        // The slot's line, then pg_backup_start's.
        let _ = tokio::time::timeout(Duration::from_secs(120), out.next_line()).await.context("making the slot timed out")??;
        let started = tokio::time::timeout(Duration::from_secs(120), out.next_line()).await.context("pg_backup_start timed out")??;
        if started.is_none() {
            let mut err = String::new();
            if let Some(mut e) = psql.stderr.take() {
                let _ = e.read_to_string(&mut err).await;
            }
            bail!("pg_backup_start: {}", err.trim());
        }
        let copied = clone_live(src, dest).await;
        stdin.write_all(b"SELECT labelfile FROM pg_backup_stop(false);\nSELECT 'roll-end';\n").await?;
        stdin.flush().await?;
        let mut label = String::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(120), out.next_line()).await.context("pg_backup_stop timed out")?? {
                Some(l) if l == "roll-end" => break,
                Some(l) => {
                    label.push_str(&l);
                    label.push('\n');
                }
                None => bail!("psql ended before pg_backup_stop answered"),
            }
        }
        let (src_pg, dest_pg) = (src.join(&rel), dest.join(&rel));
        // The WAL written while the copy ran, up to the backup's end, copied while the slot still
        // holds it; then the session (and its temporary slot) ends.
        let wal = match &copied {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(dest_pg.join("pg_wal"));
                clone_live(&src_pg.join("pg_wal"), &dest_pg.join("pg_wal")).await
            }
            Err(_) => Ok(()),
        };
        drop(stdin);
        let _ = psql.wait().await;
        copied?;
        wal?;
        // The backup starts in this segment: without it the branch can never start.
        let start_file = label
            .lines()
            .find_map(|l| l.strip_prefix("START WAL LOCATION:"))
            .and_then(|l| l.split("(file ").nth(1))
            .map(|f| f.trim_end_matches(')').trim().to_string())
            .context("backup_label has no start segment")?;
        if !dest_pg.join("pg_wal").join(&start_file).exists() {
            bail!("the copy lacks WAL segment {start_file}, where the backup starts");
        }
        std::fs::write(dest_pg.join("backup_label"), label.trim_end_matches('\n').to_string() + "\n")?;
        // Not the parent's: its process, its replication slots, its statistics' scratch.
        for f in ["postmaster.pid", "postmaster.opts"] {
            let _ = std::fs::remove_file(dest_pg.join(f));
        }
        for d in ["pg_replslot", "pg_stat_tmp"] {
            if let Ok(entries) = std::fs::read_dir(dest_pg.join(d)) {
                for e in entries.flatten() {
                    let _ = if e.path().is_dir() { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) };
                }
            }
        }
        Ok(())
    }

    /// Empty a stopped cluster's data directory of every row, offline: a throwaway server with no
    /// network (no TCP, its socket in the container's own `/tmp`, an HBA file of its own that lets
    /// only `roll` in there, never the data directory's) on `dir` truncates every user table and unlogged table, empties materialized views,
    /// unlinks large objects and drops user mappings (foreign tables can't reach anywhere), in
    /// every database but `template0`; then checkpoints, stops, and removes the WAL from before
    /// the checkpoint. Nothing that serves the branch, and no history, ever sees the rows.
    ///
    /// The data is another branch's, and what its app role left there must not run as the
    /// superuser that empties it, nor turn it into the app role (a database's `role` setting):
    /// each database's SQL starts with [`crate::roles::NO_TRIGGERS`], which runs it as the
    /// superuser or not at all, only the catalog's names resolve ([`pgoptions`]), and no trigger
    /// of the owner's fires on a `TRUNCATE` (it could keep the rows, or take the superuser's
    /// rights). Each trigger is disabled first and gets its own setting back in the same
    /// transaction. Rules don't apply to `TRUNCATE`, and a materialized view emptied `WITH NO DATA`
    /// runs no query. Event triggers are a superuser's to make, but one's function may be the
    /// owner's to rewrite: from Postgres 17 none fires ([`pgoptions`]), and before it the session
    /// is a replica's, where only one a superuser set `ENABLE ALWAYS` does. A statement the database's
    /// settings make fail (`default_transaction_read_only`) fails the whole step.
    pub async fn empty_offline(&self, dir: &Path, pg_version: u32, image: &str) -> anyhow::Result<()> {
        const SQL: &str = "DO $$ DECLARE r record; s text; restore text[]; BEGIN \
            restore := ARRAY(SELECT format('ALTER TABLE ONLY %I.%I %s TRIGGER %I', n.nspname, c.relname, \
                CASE g.tgenabled WHEN 'O' THEN 'ENABLE' WHEN 'R' THEN 'ENABLE REPLICA' WHEN 'A' THEN 'ENABLE ALWAYS' ELSE 'DISABLE' END, g.tgname) \
              FROM pg_trigger g JOIN pg_class c ON c.oid = g.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
              WHERE NOT g.tgisinternal AND c.relkind IN ('r', 'p', 'f')); \
            FOR r IN SELECT DISTINCT format('%I.%I', n.nspname, c.relname) AS t FROM pg_trigger g JOIN pg_class c ON c.oid = g.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
              WHERE NOT g.tgisinternal AND c.relkind IN ('r', 'p', 'f') \
            LOOP EXECUTE 'ALTER TABLE ' || r.t || ' DISABLE TRIGGER USER'; END LOOP; \
            FOR r IN SELECT format('%I.%I', n.nspname, c.relname) AS t FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
              WHERE c.relkind IN ('r', 'p') AND c.relpersistence <> 't' AND NOT c.relispartition \
              AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg_toast%' \
            LOOP EXECUTE 'TRUNCATE TABLE ' || r.t || ' RESTART IDENTITY CASCADE'; END LOOP; \
            FOR r IN SELECT format('%I.%I', n.nspname, c.relname) AS t FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
              WHERE c.relkind = 'm' LOOP EXECUTE 'REFRESH MATERIALIZED VIEW ' || r.t || ' WITH NO DATA'; END LOOP; \
            FOR r IN SELECT format('FOR %s SERVER %I', CASE WHEN m.umuser = 0 THEN 'PUBLIC' ELSE quote_ident(a.rolname) END, s.srvname) AS t \
              FROM pg_user_mapping m JOIN pg_foreign_server s ON s.oid = m.umserver LEFT JOIN pg_authid a ON a.oid = m.umuser \
            LOOP EXECUTE 'DROP USER MAPPING ' || r.t; END LOOP; \
            PERFORM lo_unlink(oid) FROM pg_largeobject_metadata; \
            FOREACH s IN ARRAY restore LOOP EXECUTE s; END LOOP; END $$";
        // The one `trust` line roll writes, and only because nothing else can reach this server:
        // its HBA file is the throwaway /tmp's, never written into PGDATA (a later start would read
        // it), and the container below must keep `--network none` with listen_addresses empty.
        const SCRIPT: &str = r#"set -eu
printf 'local all roll trust\n' > /tmp/hba
pg_ctl -D "$PGDATA" -l /tmp/log -o "-c listen_addresses= -c unix_socket_directories=/tmp -c hba_file=/tmp/hba -c archive_mode=off -c max_wal_senders=0 -c wal_level=minimal" -w start || { cat /tmp/log; exit 1; }
P="psql -h /tmp -U roll -qAtX -v ON_ERROR_STOP=1"
$P -d postgres -c "SELECT datname FROM pg_database WHERE datname <> 'template0' AND NOT datallowconn" > /tmp/closed
while IFS= read -r db; do $P -d postgres -c "ALTER DATABASE \"$db\" ALLOW_CONNECTIONS true"; done < /tmp/closed
$P -d postgres -c "SELECT datname FROM pg_database WHERE datname <> 'template0'" > /tmp/dbs
while IFS= read -r db; do $P -d "$db" -c "$ROLL_EMPTY_SQL"; done < /tmp/dbs
while IFS= read -r db; do $P -d postgres -c "ALTER DATABASE \"$db\" ALLOW_CONNECTIONS false"; done < /tmp/closed
$P -d postgres -c CHECKPOINT
pg_ctl -D "$PGDATA" -m fast -w stop
REDO=$(pg_controldata -D "$PGDATA" | sed -n "s/^Latest checkpoint's REDO WAL file: *//p")
[ -n "$REDO" ]
pg_archivecleanup "$PGDATA/pg_wal" "$REDO"
"#;
        let (mount, pgdata) = mount_and_pgdata(dir, pg_version);
        let volume = format!("{}:{mount}", dir.display());
        let name = format!("roll-pgempty-{}", crate::ids::new_id("x").trim_start_matches("x_"));
        let env_sql = format!("ROLL_EMPTY_SQL={}{SQL}", crate::roles::NO_TRIGGERS);
        let env_pgdata = format!("PGDATA={pgdata}");
        let out = docker(&[
            "run", "--rm", "--name", &name, "--user", &self.user, "--network", "none", "--label", &self.home_label, "-v", &volume,
            "-e", &env_pgdata, "-e", &env_sql, "-e", &pgoptions(pg_version), "--entrypoint", "sh", image, "-c", SCRIPT,
        ])
        .await;
        if out.is_err() {
            let _ = docker(&["rm", "-fv", &name]).await;
        }
        out.map(drop)
    }

    /// Online base image of a running compute, streamed to object storage (zstd tar of PGDATA).
    /// Recovery from it needs the WAL archived from `start` onward.
    pub async fn basebackup_upload(
        &self,
        endpoint_id: &str,
        password: &str,
        pg_version: u32,
        objects: &Objects,
        key: &str,
    ) -> anyhow::Result<BackupInfo> {
        let name = container_name(endpoint_id);
        // The password goes to the container from docker's own environment, not its command line.
        let mut child = Command::new("docker")
            .env("PGPASSWORD", password)
            .args(["exec", "-e", "PGPASSWORD", &name])
            .args(["pg_basebackup", "-h", "127.0.0.1", "-U", "roll", "-D", "-", "-Ft", "-X", "none", "-c", "fast", "--no-manifest"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let err_task = tokio::spawn(async move {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s).await;
            s
        });
        // backup_label is the first member of the archive; keep the head to read it.
        let mut head = Vec::with_capacity(64 * 1024);
        let uploaded = objects
            .upload_zstd(key, stdout, |chunk| {
                let room = (64 * 1024usize).saturating_sub(head.len());
                head.extend_from_slice(&chunk[..room.min(chunk.len())]);
            })
            .await;
        let status = child.wait().await?;
        let log = err_task.await.unwrap_or_default();
        if !status.success() || uploaded.is_err() {
            let _ = objects.delete(key).await;
            bail!("pg_basebackup failed ({status}): {} {:?}", log.trim(), uploaded.err());
        }
        let (_, bytes) = uploaded?;
        // "START WAL LOCATION: 0/2000028 (file 000000010000000000000002)" / "START TIMELINE: 1"
        let label = String::from_utf8_lossy(&head);
        let start = after(&label, "START WAL LOCATION:")
            .and_then(|v| v.split_whitespace().next())
            .context("no backup_label in base backup")?;
        let timeline = after(&label, "START TIMELINE:").context("no timeline in backup_label")?;
        // The backup is consistent no later than the WAL position right after it finished.
        let end = Command::new("docker")
            .env("PGPASSWORD", password)
            .args(["exec", "-e", "PGPASSWORD", "-e", &pgoptions(pg_version), &name, "psql", "-h", "127.0.0.1", "-U", "roll", "-d", "main", "-Atc", "select pg_current_wal_lsn()"])
            .output()
            .await
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let start: Lsn = start.parse()?;
        let end: Lsn = end.parse().unwrap_or(start);
        Ok(BackupInfo { start, end: end.max(start), timeline: timeline.trim().parse()?, bytes })
    }

    /// Cold image of a stopped compute's data directory, streamed to object storage.
    pub async fn snapshot_upload(
        &self,
        data_dir: &Path,
        pg_version: u32,
        image: &str,
        objects: &Objects,
        key: &str,
    ) -> anyhow::Result<SnapshotInfo> {
        let (mount, pgdata) = mount_and_pgdata(data_dir, pg_version);
        let volume = format!("{}:{mount}", data_dir.display());
        let env = format!("PGDATA={pgdata}");
        let script = r#"set -eo pipefail; pg_controldata -D "$PGDATA" >&2; cd "$PGDATA"; tar -cf - . | zstd -1 -q -T0"#;
        let mut child = Command::new("docker")
            .args(["run", "--rm", "--user", &self.user, "--network", "none", "--label", &self.home_label, "-v", &volume, "-e", &env, image, "sh", "-c", script])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let err_task = tokio::spawn(async move {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s).await;
            s
        });
        let uploaded = objects.upload(key, stdout).await;
        let status = child.wait().await?;
        let log = err_task.await.unwrap_or_default();
        if !status.success() {
            let _ = objects.delete(key).await;
            bail!("snapshot failed: {}", log.trim());
        }
        let state = after(&log, "Database cluster state:").unwrap_or_default();
        if !state.starts_with("shut down") {
            let _ = objects.delete(key).await;
            bail!("refusing to snapshot a cluster that wasn't shut down cleanly (state: {state})");
        }
        Ok(SnapshotInfo {
            checkpoint: after(&log, "Latest checkpoint location:").context("no checkpoint location")?.parse()?,
            redo: after(&log, "Latest checkpoint's REDO location:").context("no REDO location")?.parse()?,
            timeline: after(&log, "Latest checkpoint's TimeLineID:").context("no timeline")?.parse()?,
            bytes: uploaded?,
        })
    }

    /// Unpack a base image from object storage into an empty data directory. `conf` is appended to
    /// `postgresql.auto.conf`; `signal` (`recovery.signal` / `standby.signal`) is created.
    #[allow(clippy::too_many_arguments)]
    pub async fn restore_download(
        &self,
        data_dir: &Path,
        pg_version: u32,
        image: &str,
        objects: &Objects,
        key: &str,
        conf: Option<&str>,
        signal: Option<&str>,
    ) -> anyhow::Result<u64> {
        std::fs::create_dir_all(data_dir)?;
        let (mount, pgdata) = mount_and_pgdata(data_dir, pg_version);
        let volume = format!("{}:{mount}", data_dir.display());
        let env = [
            format!("PGDATA={pgdata}"),
            format!("ROLL_CONF={}", conf.unwrap_or_default()),
            format!("ROLL_SIGNAL={}", signal.unwrap_or_default()),
        ];
        let script = r#"set -e
mkdir -p "$PGDATA"; cd "$PGDATA"
find . -mindepth 1 -delete
zstd -d -q -c | tar -xf -
rm -f postmaster.pid
if [ -n "$ROLL_CONF" ]; then printf '\n# roll restore\n%s\n' "$ROLL_CONF" >> postgresql.auto.conf; fi
if [ -n "$ROLL_SIGNAL" ]; then touch "$ROLL_SIGNAL"; fi
chmod 700 "$PGDATA""#;
        let mut child = Command::new("docker")
            .args(["run", "--rm", "-i", "--user", &self.user, "--network", "none", "--label", &self.home_label, "-v", &volume, "-e", &env[0], "-e", &env[1], "-e", &env[2], image, "sh", "-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let err_task = tokio::spawn(async move {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s).await;
            s
        });
        let downloaded = objects.download(key, stdin).await; // dropping stdin closes the pipe
        let status = child.wait().await?;
        let log = err_task.await.unwrap_or_default();
        if !status.success() {
            bail!("restore failed: {}", log.trim());
        }
        downloaded
    }
}

/// Whether `SHOW POOLS` (as `psql -A -F '\t'` prints it) has a server serving a client, or a
/// client waiting, in a pool of a database clients use (not the admin console's).
fn pools_busy(out: &str) -> bool {
    let mut lines = out.lines();
    let Some(header) = lines.next() else { return false };
    let column = |name: &str| header.split('\t').position(|c| c == name);
    let (Some(db), Some(active), Some(waiting)) = (column("database"), column("sv_active"), column("cl_waiting")) else { return false };
    lines.any(|l| {
        let f: Vec<&str> = l.split('\t').collect();
        let n = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        f.get(db).is_some_and(|d| *d != "pgbouncer") && (n(active) > 0 || n(waiting) > 0)
    })
}

/// `SHOW CLIENTS` as `psql -A -F '\t'` prints it (a header, then a row each), by its columns'
/// names. A row whose time isn't PgBouncer's UTC is left out.
fn parse_clients(out: &str) -> Vec<PoolerClient> {
    let mut lines = out.lines();
    let Some(header) = lines.next() else { return Vec::new() };
    let column = |name: &str| header.split('\t').position(|c| c == name);
    let (Some(id), Some(user), Some(at)) = (column("id"), column("user"), column("connect_time")) else { return Vec::new() };
    lines
        .filter_map(|l| {
            let fields: Vec<&str> = l.split('\t').collect();
            let connected = humantime::parse_rfc3339_weak(fields.get(at)?.strip_suffix(" UTC")?).ok()?;
            Some(PoolerClient {
                id: fields.get(id)?.parse().ok()?,
                user: fields.get(user)?.to_string(),
                connected: connected.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64,
            })
        })
        .collect()
}

/// Copy-on-write clone of a stopped branch's data (APFS clonefile / Linux reflinks).
pub async fn clone_dir(src: &Path, dest: &Path) -> anyhow::Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut cmd = Command::new("cp");
    if cfg!(target_os = "macos") {
        cmd.args(["-c", "-Rp"]);
    } else {
        cmd.args(["-a", "--reflink=auto"]);
    }
    let out = cmd.arg(src).arg(dest).output().await?;
    if !out.status.success() {
        bail!("cp: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// [`clone_dir`] of a directory a running server writes to: a file that vanishes during the
/// copy (a WAL temp file, a statistics file) is fine, as it is for `pg_basebackup`; the WAL
/// replay from the backup's start makes the copy consistent.
async fn clone_live(src: &Path, dest: &Path) -> anyhow::Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let out = Command::new("cp").args(["-a", "--reflink=auto"]).arg(src).arg(dest).output().await?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let real: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty() && !l.contains("No such file or directory")).collect();
    if real.is_empty() && dest.exists() {
        return Ok(());
    }
    bail!("cp: {}", err.trim())
}

/// Logical size of a directory tree.
pub fn dir_size(path: &Path) -> u64 {
    fn walk(p: &Path) -> u64 {
        let Ok(entries) = std::fs::read_dir(p) else { return 0 };
        entries
            .flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path()),
                Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => 0,
            })
            .sum()
    }
    walk(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pgdata_is_a_subdirectory_for_every_version() {
        let dir = std::env::temp_dir().join(format!("roll-layout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(mount_and_pgdata(&dir, 18), ("/var/lib/postgresql", "/var/lib/postgresql/18/docker".into()));
        assert_eq!(mount_and_pgdata(&dir, 16), ("/var/lib/postgresql/data", "/var/lib/postgresql/data/16/docker".into()));
        assert_eq!(host_pgdata(&dir, 17), dir.join("17/docker"));
        assert!(!has_cluster(&dir, 16));

        // A cluster written at the mount root by an older roll keeps its layout.
        std::fs::write(dir.join("PG_VERSION"), "16\n").unwrap();
        assert_eq!(mount_and_pgdata(&dir, 16).1, "/var/lib/postgresql/data");
        assert_eq!(host_pgdata(&dir, 16), dir);
        assert!(has_cluster(&dir, 16));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod pooler {
    #[test]
    fn show_clients_is_read_by_its_columns() {
        let out = "type\tuser\tdatabase\tstate\tconnect_time\tid\nC\tbr_a\tmain\tactive\t2026-12-10 06:39:23 UTC\t7\nC\tpostgres\tpgbouncer\tactive\t2026-12-10 06:39:24 UTC\t9\n(2 rows)";
        let got = super::parse_clients(out);
        assert_eq!(got.iter().map(|c| (c.id, c.user.as_str(), c.connected)).collect::<Vec<_>>(), [(7, "br_a", 1_796_884_763), (9, "postgres", 1_796_884_764)]);
    }

    #[test]
    fn show_pools_is_busy_with_a_server_serving_or_a_client_waiting() {
        let head = "database\tuser\tcl_active\tcl_waiting\tsv_active\tsv_idle";
        let pools = |rows: &[&str]| super::pools_busy(&[head].iter().chain(rows).copied().collect::<Vec<_>>().join("\n"));
        assert!(!pools(&["pgbouncer\tpostgres\t1\t0\t0\t0", "main\tbr_a\t5\t0\t0\t2"]), "idle clients and the console");
        assert!(pools(&["main\tbr_a\t5\t0\t1\t1"]), "a query");
        assert!(pools(&["main\tbr_a\t5\t3\t0\t0"]), "a client waiting");
    }

    /// The image's build runs this check (deploy/postgres/Dockerfile): only `peer`,
    /// `scram-sha-256` and `reject`, and nothing from another file, however it's spelled.
    #[test]
    fn the_images_hba_files_allow_only_their_methods() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/postgres");
        let check = |files: &[&str]| std::process::Command::new("sh").arg(format!("{dir}/check-hba.sh")).args(files).output().unwrap().status.success();
        assert!(check(&[&format!("{dir}/pg_hba.conf"), &format!("{dir}/pgbouncer_hba.conf")]));
        let file = std::env::temp_dir().join(format!("roll-hba-{}", std::process::id()));
        let passes = |text: &str| {
            std::fs::write(&file, text).unwrap();
            check(&[file.to_str().unwrap()])
        };
        assert!(passes("# local all all trust\nlocal postgres x peer map=roll # trust\nhost all all all scram-sha-256\nhost all x all reject\n"));
        for bad in [
            "host all all 127.0.0.1/32 trust\n",
            "local all all \"trust\"\n",
            "local all all trust#glued\n",
            "local all all \\\n  trust\n",
            "local all all md5\n",
            "local all all password\n",
            "include other.conf\n",
            "include_if_exists other.conf\n",
            "include_dir conf.d\n",
            "local all @admins scram-sha-256\n",
            "local all all peer \\\n",
        ] {
            assert!(!passes(bad), "{bad:?} fails the build");
        }
        std::fs::remove_file(&file).unwrap();
    }
}

#[cfg(test)]
mod network_pool {
    #[test]
    fn postgres_takes_its_own_range() {
        assert_eq!("10.251.0.0/16".parse::<super::NetworkPool>().unwrap(), super::NETWORKS);
    }
}
