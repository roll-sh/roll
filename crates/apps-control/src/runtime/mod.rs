//! Where instances run (docs/apps/README.md, "The runtime"): [`docker::Docker`] on this host (one
//! node and development), [`fargate::Fargate`] on the fleet (builds by [`codebuild::CodeBuild`],
//! settings in [`aws::FleetConfig`]) and [`fake::Fake`] in process (tests).
//!
//! An instance is made ahead of time ([`Runtime::create`]: the image pulled, the container
//! created, nothing running), so a wake is a start, not a pull. [`Runtime::suspend`] freezes a
//! running instance where the runtime can (memory kept, no CPU); [`Runtime::stop`] stops it and
//! keeps it created.

pub mod aws;
pub mod codebuild;
pub mod docker;
pub mod egress;
pub mod ingress;
pub mod layout;
pub mod engine;
pub mod fake;
pub mod fargate;
pub mod flows;
pub mod links;
pub mod netns;
pub mod scan;
pub mod subnets;

use crate::logs::LogSink;
use async_trait::async_trait;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

/// Every container, network, volume and image roll apps makes carries this label (the service
/// id), and every name starts with [`PREFIX`].
pub const LABEL: &str = "sh.roll.apps";
pub const PREFIX: &str = "roll-apps-";

/// Who holds each address on a network: the service and environment ([`Runtime::addresses`]).
pub type AddressMap = std::collections::HashMap<std::net::IpAddr, (String, String)>;

/// A Docker node's runtime and what its start found ([`Runtime::node`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct NodeStatus {
    /// The OCI runtime customer containers run under (`ROLL_APPS_DOCKER_RUNTIME`: `runsc`); none:
    /// the Docker daemon's default.
    pub oci_runtime: Option<String>,
    pub metadata_endpoint: MetadataEndpoint,
}

/// Whether a container on an instances' network can read the cloud's metadata endpoint
/// (169.254.169.254): the host's cloud credentials, when it can.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataEndpoint {
    /// The probe is running.
    Checking,
    /// Nothing answered with data (no route, IMDSv2 with hop limit 1, a firewall).
    Blocked,
    /// It answered: instances could read the host's credentials.
    Reachable,
    /// Not probed (`ROLL_APPS_METADATA_CHECK=0`), or the probe couldn't run.
    Unchecked,
}

#[derive(Clone)]
pub struct InstanceSpec {
    /// `roll-apps-<service>-<env>-<n>-<random>`.
    pub name: String,
    pub service: String,
    pub env: String,
    pub deployment: String,
    pub image: String,
    /// Run as `sh -c <command>` instead of the image's own command.
    pub command: Option<String>,
    pub vars: Vec<(String, String)>,
    /// The port the app listens on (none for workers and cron runs).
    pub port: Option<u16>,
    /// Other ports of the app a custom domain sends to (published as `port` is; never a closed
    /// instance's), each reached through [`Runtime::port_address`].
    pub ports: Vec<u16>,
    /// `port` speaks UDP (`run.udp`): published over UDP too, reached through
    /// [`Runtime::udp_address`].
    pub udp: bool,
    pub cpu: f64,
    pub memory_mb: u32,
    /// The project's private network for this environment, and the names it answers to there.
    pub network: Option<String>,
    /// Its network has no route out (`egress` `roll`): it's reached at its address there, never
    /// through a published port.
    pub closed: bool,
    pub aliases: Vec<String>,
    /// A named volume and where it's mounted.
    pub volume: Option<(String, String)>,
    /// After this long with no traffic the instance may end itself (Fargate's guard proxy: a
    /// task whose node went away still stops). None: never (min_instances, workers).
    pub idle_stop_s: Option<u32>,
    /// Variables kept as files (`files` on the environment's variables): (absolute path,
    /// contents), written into the instance before it starts. Never in `Debug`.
    pub files: Vec<(String, String)>,
    /// The private registry login its image pulls with, where the runtime pulls at each start
    /// (Fargate: the task's repository credentials). Never in `Debug`.
    pub registry: Option<RegistryLogin>,
    /// A worker's health check, run by the runtime in the instance ([`Runtime::unhealthy`]).
    pub health: Option<HealthCheck>,
    /// Containers beside it in its network namespace ([`crate::model::Run::sidecars`]),
    /// started after it and frozen, stopped and removed with it.
    pub sidecars: Vec<SidecarSpec>,
}

/// A sidecar as the runtime starts it: its image pinned, its variables resolved.
#[derive(Clone, PartialEq)]
pub struct SidecarSpec {
    pub name: String,
    pub image: String,
    pub command: Option<String>,
    /// Its env settings and the variables it named. Never in `Debug`.
    pub vars: Vec<(String, String)>,
    pub cpu: f64,
    pub memory_mb: u32,
}

impl std::fmt::Debug for SidecarSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SidecarSpec").field("name", &self.name).field("image", &self.image).field("vars", &self.vars.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>()).finish_non_exhaustive()
    }
}

impl InstanceSpec {
    /// What its sidecars are given, CPUs and MB: metered and scaled on with the instance.
    pub fn sidecars_size(&self) -> (f64, u32) {
        self.sidecars.iter().fold((0.0, 0), |(c, m), s| (c + s.cpu, m + s.memory_mb))
    }
}

/// A sidecar's container: `<instance>-sc-<name>`.
pub fn sidecar_name(instance: &str, sidecar: &str) -> String {
    format!("{instance}-sc-{sidecar}")
}

/// A command run in an instance every `every`, healthy on exit 0; `failures` in a row make it
/// unhealthy. `start` is the grace before failures count.
#[derive(Clone, Debug, PartialEq)]
pub struct HealthCheck {
    pub command: String,
    pub every: Duration,
    pub failures: u32,
    pub start: Duration,
}

impl std::fmt::Debug for InstanceSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstanceSpec")
            .field("name", &self.name)
            .field("image", &self.image)
            .field("vars", &self.vars.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// A volume's files as a tar stream.
pub type VolumeStream = Box<dyn tokio::io::AsyncRead + Send + Unpin>;

/// How an instance's process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i32>,
    pub oom: bool,
}

impl Exit {
    /// Why it stopped, for a person: `memory_mb` is its limit.
    pub fn reason(&self, memory_mb: u32) -> String {
        match (self.oom, self.code) {
            (true, _) => format!("it ran out of memory (its limit is {memory_mb} MB)"),
            (false, Some(137)) => "it was killed (exit 137: out of memory, or a SIGKILL)".to_string(),
            (false, Some(c)) => format!("it exited with code {c}"),
            (false, None) => "it stopped".to_string(),
        }
    }
}

/// A private registry's login for one pull; the password never shows in `Debug`.
#[derive(Clone)]
pub struct RegistryLogin {
    pub server: String,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for RegistryLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryLogin").field("server", &self.server).field("username", &self.username).finish_non_exhaustive()
    }
}

/// What an instance uses: CPU time since it started and memory resident now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub cpu_ns: u64,
    pub memory_bytes: u64,
}

#[async_trait]
pub trait Runtime: Send + Sync {
    /// `docker`, `fargate`, `fake`.
    fn name(&self) -> &'static str;
    /// The platform its instances run on (`linux/amd64`), when it knows: an uploaded image for
    /// another is refused before it's started.
    fn platform(&self) -> Option<String> {
        None
    }
    /// This node's checks at start (Docker: its OCI runtime is one the daemon has, and whether
    /// instances reach the cloud's metadata endpoint). An error refuses to start.
    async fn check_node(&self) -> anyhow::Result<()> {
        Ok(())
    }
    /// What [`Runtime::check_node`] found, for `GET /v1/apps`'s `node`. None where there's
    /// nothing of this node's to say (Fargate, the fake).
    fn node(&self) -> Option<NodeStatus> {
        None
    }
    /// Whether a sleeping web instance's network accepted a connection since it went to sleep
    /// (its stop or suspend) or since it was last asked ([`netns`]: cheap, asked often): a
    /// caller rolld didn't see, one of the project's other services. False where the runtime
    /// can't tell (then only rolld's requests wake it).
    async fn take_callers(&self, _name: &str) -> bool {
        false
    }
    /// The container whose network a helper on this host may join to reach the instance from
    /// inside (`--network container:<it>`: its sandbox, or the instance itself). None where
    /// there's no such thing (Fargate, the fake).
    async fn network_container(&self, _name: &str) -> Option<String> {
        None
    }

    /// Connections to it now from the project's other services (not rolld's): dear, read only
    /// when it's about to sleep.
    async fn private_peers(&self, _name: &str) -> Option<u32> {
        None
    }
    /// Whether this runtime counts the traffic between a project's services ([`flows`]). Where
    /// it doesn't (Fargate, Docker without network sandboxes), nothing is shown rather than a
    /// count that misses calls.
    fn counts_flows(&self) -> bool {
        false
    }
    /// What each peer address sent the instance's ports and got back, counted in its network
    /// namespace since its helper started (cumulative: the caller takes differences). None when
    /// it isn't counted (no sandbox, no helper, or nothing written yet).
    async fn flows(&self, _name: &str) -> Option<Vec<flows::PeerFlow>> {
        None
    }
    /// Who holds each address on `network` now: the service and environment of its instances
    /// (a web instance's sandbox), workers, cron runs and jobs. Addresses of anything else there
    /// (the host, relays, proxies, peers) aren't in it.
    async fn addresses(&self, _network: &str) -> AddressMap {
        AddressMap::new()
    }
    /// Whether `host` is the registry roll keeps every service's images in, which its own roles
    /// read (Fargate: the account's ECR, by any of its names). A tenant never names an image
    /// there: the task's execution role would pull another tenant's.
    fn holds_images(&self, _host: &str) -> bool {
        false
    }
    /// Whether [`Runtime::suspend`] freezes (Docker's pause) rather than stops.
    fn can_suspend(&self) -> bool;
    /// Pull an image (with `login` for a private registry) and answer it pinned by digest
    /// (`repo@sha256:…`).
    async fn pull(&self, image: &str, log: &LogSink, login: Option<&RegistryLogin>) -> anyhow::Result<String>;
    /// What `image`'s tag points at now in its registry (`repo@sha256:…`), without pulling it:
    /// a manifest `HEAD` (watching a tag).
    async fn remote_digest(&self, image: &str, login: Option<&RegistryLogin>) -> anyhow::Result<String> {
        crate::registry::Registry::new(None)?.digest(image, login).await
    }
    /// A pinned image's cosign signature verified with one of `keys` (PEM public keys) from its
    /// registry ([`crate::registry::Registry::verify_cosign`]): which key, or why none.
    /// A local image's content digest (`sha256:…`, its config's), for provenance; None where the
    /// runtime can't say.
    async fn image_id(&self, _image: &str) -> Option<String> {
        None
    }
    /// A local image's size in bytes, where the runtime can say.
    async fn image_bytes(&self, _image: &str) -> Option<u64> {
        None
    }
    /// A pinned image as `docker save` writes it (what `docker load` reads), streamed: a
    /// deployment's image for its owner's own machine (`fly auth docker`'s). None where the
    /// runtime can't hand one out.
    async fn export_image(&self, _image: &str) -> anyhow::Result<Option<Box<dyn tokio::io::AsyncRead + Send + Unpin>>> {
        Ok(None)
    }
    /// The TCP ports a pulled image exposes (its `EXPOSE`), when the runtime can read them.
    async fn image_ports(&self, _image: &str) -> Vec<u16> {
        Vec::new()
    }
    async fn verify_signature(&self, pinned: &str, keys: &[String], login: Option<&RegistryLogin>) -> anyhow::Result<usize> {
        crate::registry::Registry::new(None)?.verify_cosign(pinned, keys, login).await
    }
    /// Make the instance, ready to start; nothing runs yet.
    async fn create(&self, spec: &InstanceSpec) -> anyhow::Result<()>;
    /// Start a created (or stopped) instance and say where its port answers. Its output goes
    /// to `log` until it stops. It may start with more CPU than its limit (a startup boost).
    async fn start(&self, name: &str, log: LogSink) -> anyhow::Result<Option<SocketAddr>>;
    /// Where a started instance answers on another of its ports ([`InstanceSpec::ports`]).
    async fn port_address(&self, _name: &str, _port: u16) -> Option<SocketAddr> {
        None
    }
    /// Where a UDP service's instance takes its datagrams on this host (its port published over
    /// UDP on loopback). None: not published so (a runtime without UDP).
    async fn udp_address(&self, _name: &str, _port: u16) -> Option<SocketAddr> {
        None
    }
    /// The instance is up: it runs within its CPU limit from here.
    async fn settle(&self, _name: &str) {}
    /// Freeze a running instance (memory kept). Only called when [`Runtime::can_suspend`].
    async fn suspend(&self, name: &str) -> anyhow::Result<()>;
    async fn resume(&self, name: &str) -> anyhow::Result<()>;
    /// Stop it within `grace` (SIGTERM, then SIGKILL); it stays created.
    async fn stop(&self, name: &str, grace: Duration) -> anyhow::Result<()>;
    /// Remove everything of the instance; idempotent.
    async fn remove(&self, name: &str);
    /// Wait for a started instance to exit: its exit code.
    async fn wait(&self, name: &str) -> anyhow::Result<i32>;
    async fn running(&self, name: &str) -> bool;
    /// Whether its health check ([`InstanceSpec::health`]) failed `failures` times in a row. A
    /// runtime that runs no checks answers false.
    async fn unhealthy(&self, _name: &str) -> bool {
        false
    }
    /// Take on `spec.name`, still running from another process (a node that died, rolld before
    /// a restart) and of `spec.deployment` (its label or tag says so), as this process's own,
    /// its output followed into `log` from now. None: not running here, another deployment's,
    /// or a runtime that can't (it's removed, and a fresh one made). For
    /// [`crate::live::EnvLive::adopt`].
    async fn adopt(&self, _spec: &InstanceSpec, _log: LogSink) -> Option<Adopted> {
        None
    }
    /// Whether a stopped instance starts again with what it was made with, whatever spec it was
    /// adopted by (a container keeps its own). Else each start is from the last spec it was given.
    fn starts_as_made(&self) -> bool {
        true
    }
    /// `spec.name` starts from `spec` the next time, where [`Runtime::starts_as_made`] says no: it
    /// was adopted before all of its variables could be read.
    async fn start_from(&self, _spec: &InstanceSpec) {}
    /// A service's registry login changed (`login`), or went (None: removed, its registry
    /// changed, or the service deleted), wherever the runtime keeps a copy (Fargate: its Secrets
    /// Manager secret, and the instances made with it).
    async fn registry_login_changed(&self, _service: &str, _login: Option<&RegistryLogin>) {}
    /// Everything the runtime keeps for a service beyond its instances (its registry login, its
    /// deployments' values), the service being deleted.
    async fn forget_service(&self, service: &str) {
        self.registry_login_changed(service, None).await;
    }
    /// Clean up what a node that died left behind outside its instances (Fargate: environment
    /// files no task will read), and what's kept for deployments outside `in_use` (the ids of
    /// those that may still run). Every ten minutes, on every node (it only deletes).
    async fn sweep(&self, _in_use: &std::collections::HashSet<String>) {}
    /// Where `name`'s app listens, when the runtime can see (Docker: its sandbox's sockets):
    /// what to tell a user whose app doesn't answer on its port.
    async fn listeners(&self, _name: &str) -> Option<Vec<SocketAddr>> {
        None
    }
    /// Forget `name` without stopping it: another node keeps it now ([`Self::shares_instances`]).
    async fn release(&self, _name: &str) {}
    /// Whether what one node made, another can see and run (Fargate; not one host's Docker per
    /// node): a node giving a service up then leaves its instances for the next to keep.
    fn shares_instances(&self) -> bool {
        false
    }
    /// How a stopped instance ended, when the runtime can say: its exit code, and whether it
    /// was killed for running out of memory.
    async fn exited(&self, _name: &str) -> Option<Exit> {
        None
    }
    async fn usage(&self, name: &str) -> Option<Usage>;
    /// Names of every instance this runtime has for `service` (or for every service), made by
    /// any process of this node.
    async fn list(&self, service: Option<&str>) -> Vec<String>;
    /// Names of everything this runtime has for `service`'s environment `env` (instances, their
    /// sandboxes and wakers, runs), whoever made them: what an environment's teardown removes
    /// before its network goes. None where a teardown of the live state is enough.
    async fn list_env(&self, _service: &str, _env: &str) -> Vec<String> {
        Vec::new()
    }
    /// Make the project's private network if it's missing; `closed`: one with no route out
    /// ([`Runtime::closes_egress`]).
    async fn ensure_network(&self, name: &str, service: &str, closed: bool) -> anyhow::Result<()>;
    /// What there's to say of a closed environment's `network` that's less closed than it should be.
    fn network_notice(&self, _network: &str) -> Option<String> {
        None
    }
    /// Whether it runs environments with no way out but roll (`egress` `roll`): a network with
    /// no route out, and [`Runtime::egress_proxy`] for the hosts they may still reach.
    fn closes_egress(&self) -> bool {
        false
    }
    /// The egress proxy for `hosts` serving closed `network`: the URL its instances use as
    /// `HTTP_PROXY`/`HTTPS_PROXY` ([`egress`]).
    async fn egress_proxy(&self, _network: &str, _service: &str, _hosts: &[String]) -> anyhow::Result<String> {
        anyhow::bail!("this runtime has no egress proxy")
    }
    /// Where a closed environment of `project` builds ([`BuildEgress`]): a network of the
    /// project's own with no route out and no way to the host, whose only way out is an egress
    /// proxy to public hosts. None: this runtime doesn't close builds.
    async fn build_egress(&self, _project: &str) -> anyhow::Result<Option<BuildEgress>> {
        Ok(None)
    }
    /// Where every other build of `project` runs ([`BuildEgress`]): a builder of the project's
    /// own on a network of its own, made alike, apart from its closed builds' (a fork's build
    /// never shares a cache or a network with a trusted one), with the node's build proxy on it.
    /// Neither a step nor what BuildKit fetches itself (a base image's `ONBUILD ADD <url>`)
    /// reaches the host, a private range or the metadata endpoint, and no other tenant's builds
    /// share its builder or its network. None: this runtime's
    /// builds run where its builder puts them (CodeBuild's VM, the daemon's default network
    /// without egress proxies).
    async fn open_build_egress(&self, _project: &str) -> anyhow::Result<Option<BuildEgress>> {
        Ok(None)
    }
    /// `url` (one of roll's own listeners, the layer cache's) as a build on `egress` reaches it,
    /// and the host it dials straight rather than through its proxy, if any. As it is where the
    /// proxy reaches it (a public address).
    async fn reach_from_build(&self, _egress: &BuildEgress, url: &str) -> anyhow::Result<(String, Option<String>)> {
        Ok((url.to_string(), None))
    }
    /// The interception (roll secrets' placeholders swapped for the hosts its keys are bound to)
    /// a closed network's egress proxies run for those hosts, or none.
    fn set_interception(&self, _network: &str, _i: Option<std::sync::Arc<dyn roll_intercept::Interception>>) {}
    /// The project's builders (its closed builds' and its other builds') and its closed builds'
    /// network, once it has no service left.
    async fn remove_build_egress(&self, _project: &str) {}
    /// Build networks nothing runs on any more (a process that stopped without deleting its
    /// projects left them, its proxy since stopped): gone with their builders, so they don't use
    /// up the host's address pools. A rolld still building has its proxy running on its
    /// network; one that builds again makes it again. And the open builders of projects with no
    /// service, with their networks (one moved away, or purged on another node). Never one of
    /// `projects` (the projects with a service: a build may be setting it up).
    async fn sweep_build_networks(&self, _projects: &std::collections::HashSet<String>) {}
    /// The hosts closed `network`'s egress proxy for `hosts` refused lately (none: it hasn't, or
    /// isn't here).
    /// What a closed network's interception did on this node (none: nothing, or no proxy here).
    fn intercepted(&self, _network: &str) -> Option<egress::Intercepted> {
        None
    }
    fn egress_refused(&self, _network: &str, _hosts: &[String]) -> Vec<egress::Refused> {
        Vec::new()
    }
    /// Closed networks' egress proxies (and their relays) that `used` doesn't name, unasked for
    /// a while: a list that changed, a service gone.
    async fn reap_egress(&self, _used: &egress::InUse) {}
    /// A project environment's network nothing uses any more (its last service there went):
    /// best effort, left if anything is still attached.
    async fn remove_network(&self, _name: &str) {}
    /// An environment's private network into the customer's own running as `spec` asks
    /// ([`crate::peering`]): made, or made again when it differs or stopped; nothing when it's
    /// already so.
    async fn ensure_peer(&self, _spec: &PeerSpec) -> anyhow::Result<()> {
        anyhow::bail!("this runtime can't run a private network")
    }
    /// A private network's peer and forwarders gone (`name` is [`PeerSpec::name`]; they're
    /// found by the environment's labels, never by a name another environment's could hold).
    async fn remove_peer(&self, _name: &str, _service: &str, _env: &str) {}
    /// Remove a volume (an environment's teardown), and roll apps' own helpers still mounting it
    /// first (the usage helper's `du`). `Ok(true)`: one was there and is gone; `Ok(false)`: none
    /// was there. An error: it's still there, and an environment of its name mustn't be made
    /// over it.
    async fn remove_volume(&self, name: &str) -> anyhow::Result<bool>;
    /// The files under `dir` in `image`, as a tar stream (a static site's, to serve without an
    /// instance).
    async fn export_files(&self, _image: &str, _dir: &str) -> anyhow::Result<VolumeStream> {
        anyhow::bail!("this runtime doesn't export files")
    }
    /// The bytes a volume's files take (how full it is), measured; none when this runtime can't
    /// say or the volume doesn't exist.
    async fn volume_used(&self, _name: &str) -> Option<u64> {
        None
    }
    /// What's at `path` in instance `name` (a file or a directory), as a tar stream (`roll apps
    /// cp`, Docker's `docker cp`).
    async fn copy_from(&self, _name: &str, _path: &str) -> anyhow::Result<VolumeStream> {
        anyhow::bail!("this runtime can't copy files out of an instance")
    }
    /// A tar's files written under `dir` in instance `name`.
    async fn copy_to(&self, _name: &str, _dir: &str, _tar: VolumeStream) -> anyhow::Result<()> {
        anyhow::bail!("this runtime can't copy files into an instance")
    }
    /// A volume's files as a tar stream, read-only (a backup).
    async fn read_volume(&self, _name: &str) -> anyhow::Result<VolumeStream> {
        anyhow::bail!("this runtime has no volume backups")
    }
    /// Replace a volume's files with a tar stream's (a restore): nothing may run on it meanwhile.
    async fn write_volume(&self, _name: &str, _tar: VolumeStream) -> anyhow::Result<()> {
        anyhow::bail!("this runtime has no volume backups")
    }
    /// A URL to a roll database as instances reach it.
    fn reach(&self, url: &str) -> String;
    /// An interactive shell in a running instance (`bash`, else `sh`) on a terminal of
    /// `cols`×`rows`: what's written is typed, what's read is the screen.
    /// A terminal in instance `name`: a login shell, or `command` (`sh -c`) when one is given.
    async fn shell(&self, _name: &str, _command: Option<&str>, _cols: u16, _rows: u16) -> anyhow::Result<Shell> {
        anyhow::bail!("this runtime has no shells")
    }
    /// `sh -c <command>` in a running container, without a terminal: its exit code and output,
    /// each stream kept to `max` bytes (the rest read and dropped), killed after `timeout`.
    async fn exec_output(&self, _name: &str, _command: &str, _timeout: std::time::Duration, _max: usize) -> anyhow::Result<ExecOutput> {
        anyhow::bail!("this runtime can't run a command in a container")
    }
    /// [`Runtime::exec_output`] with `env` in the command's environment: a value that must never be
    /// on a command line or in Docker's exec record (a template's new password), in a 0600 env file
    /// removed once it ran.
    async fn exec_output_env(&self, _name: &str, _command: &str, _env: &[(&str, &str)], _timeout: std::time::Duration, _max: usize) -> anyhow::Result<ExecOutput> {
        anyhow::bail!("this runtime can't run a command in a container")
    }
    /// [`Runtime::exec_output_env`] with its stdout handed back as it comes (at most `max` bytes),
    /// never held whole: what a data tab's download reads rows from. Its exit and stderr come once
    /// stdout has ended; dropping it kills the command's client here, and the command is killed in
    /// the instance at `timeout` as an [`Runtime::exec_output`]'s is. This default reads it all
    /// first (the fake's), then hands it back.
    async fn exec_stream_env(&self, name: &str, command: &str, env: &[(&str, &str)], timeout: std::time::Duration, max: usize) -> anyhow::Result<ExecStream> {
        let o = self.exec_output_env(name, command, env, timeout, max).await?;
        Ok(ExecStream { stdout: Box::new(std::io::Cursor::new(o.stdout)), ended: Box::pin(async move { (o.code, o.stderr) }) })
    }
    /// A connection to `port` inside a running instance (any port, any network: its own
    /// namespace's loopback), as a byte stream.
    async fn dial(&self, _name: &str, _port: u16) -> anyhow::Result<Box<dyn ShellStream>> {
        anyhow::bail!("this runtime can't reach an instance's other ports")
    }
    async fn resize_shell(&self, _shell: &str, _cols: u16, _rows: u16) -> anyhow::Result<()> {
        Ok(())
    }
    /// `sh -c <command>` in instance `name` without a terminal, streamed: what's written is its
    /// stdin (shut down: its end of input), its stdout and stderr come apart. What `ssh host cmd`,
    /// `scp` and `rsync -e ssh` run (roll apps' SSH listener).
    async fn exec(&self, _name: &str, _command: &str) -> anyhow::Result<Exec> {
        anyhow::bail!("this runtime can't run a command in a container")
    }
    /// The exit code of a [`Runtime::shell`]'s or an [`Runtime::exec`]'s command (its `id`),
    /// once it has exited.
    async fn exec_exit(&self, _id: &str) -> Option<i32> {
        None
    }
    /// Send `signal` to what a [`Runtime::shell`] or an [`Runtime::exec`] runs (its `id`): the
    /// command and what it started. Closing its streams doesn't end it.
    async fn exec_signal(&self, _id: &str, _signal: ExecSignal) -> anyhow::Result<()> {
        Ok(())
    }
    /// End what a [`Runtime::shell`] or an [`Runtime::exec`] runs (its `id`) once its session
    /// ended before it: SIGHUP, then after `grace` SIGKILL to the command and whatever it started,
    /// whether or not the command itself has exited by then (a child may ignore SIGHUP).
    async fn exec_hang_up(&self, id: &str, grace: std::time::Duration) -> anyhow::Result<()> {
        if let Err(e) = self.exec_signal(id, ExecSignal::Hup).await {
            tracing::debug!(error = %e, "apps: hanging up an exec");
        }
        tokio::time::sleep(grace).await;
        self.exec_signal(id, ExecSignal::Kill).await
    }
}

/// A signal for an exec's processes ([`Runtime::exec_signal`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecSignal {
    Hup,
    Int,
    Term,
    Kill,
}

impl ExecSignal {
    /// One a client may send (SSH's `signal` request, `…/exec`'s `{"signal"}`): `HUP`, `INT` or
    /// `TERM`, without the `SIG`.
    pub fn from_client(name: &str) -> Option<Self> {
        match name {
            "HUP" => Some(Self::Hup),
            "INT" => Some(Self::Int),
            "TERM" => Some(Self::Term),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Hup => "HUP",
            Self::Int => "INT",
            Self::Term => "TERM",
            Self::Kill => "KILL",
        }
    }

    /// Its number on Linux (and in POSIX for these four).
    pub fn number(self) -> i32 {
        match self {
            Self::Hup => 1,
            Self::Int => 2,
            Self::Term => 15,
            Self::Kill => 9,
        }
    }
}

/// A command running in an instance without a terminal ([`Runtime::exec`]).
pub struct Exec {
    /// What [`Runtime::exec_exit`] takes.
    pub id: String,
    pub stdin: Box<dyn tokio::io::AsyncWrite + Unpin + Send>,
    /// What it writes, in order, as (1: stdout, 2: stderr; the bytes); it ends when the command
    /// does.
    pub output: tokio::sync::mpsc::Receiver<(u8, bytes::Bytes)>,
}

/// A shell's terminal stream.
pub trait ShellStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> ShellStream for T {}

/// What a private network's peer runs ([`crate::peering`]).
pub mod peering_image {
    /// Tailscale's own image, pinned: `tailscaled` in userspace (no capabilities, no tun) with a
    /// SOCKS5 server the forwarders connect through.
    pub const TAILSCALE: &str = "tailscale/tailscale@sha256:72c1e19e0aedca96b8533bbb0b4368564410ff20b17e53b804eb6c1f04a31be4";
    /// Waits for its auth key (written into its tmpfs after it starts; `tailscale up` reads it
    /// as `file:`), then runs the image's own entrypoint.
    pub const TAILSCALE_SCRIPT: &str = "while [ ! -s /run/ts/key ]; do sleep 0.1; done; exec /usr/local/bin/containerboot";
    /// WireGuard's tools (`wg`, `ip`), pinned; its own init is never run (`--entrypoint sh`).
    pub const WIREGUARD: &str = "linuxserver/wireguard@sha256:10db56ad834f94541307d5dfdbe87370e26d155bb341a5bf65789f970f24ab5c";
    /// Waits for its config (written into its tmpfs after it starts), makes the interface, its
    /// addresses (`ADDRS`), MTU and routes (`ROUTES`, CIDRs roll checked), then holds the
    /// namespace. `replace`: a route its address already covers isn't an error.
    pub const SCRIPT: &str = r#"set -e
while [ ! -s /run/wg/wg0.conf ]; do sleep 0.1; done
ip link add wg0 type wireguard
wg setconf wg0 /run/wg/wg0.conf
for a in $ADDRS; do ip addr add "$a" dev wg0; done
[ -z "$MTU" ] || ip link set wg0 mtu "$MTU"
ip link set wg0 up
for r in $ROUTES; do ip route replace "$r" dev wg0; done
exec sleep 2147483647"#;
}

/// A private network's peer ([`Runtime::ensure_peer`]): a WireGuard interface in a namespace of
/// its own, and a forwarder a route answering its name on `network`.
#[derive(Clone, PartialEq)]
pub struct PeerSpec {
    /// `roll-apps-peer-<service>-<env>`; its forwarders are `<name>-<port>`.
    pub name: String,
    pub service: String,
    pub env: String,
    /// The project network the environment's instances are on.
    pub network: String,
    /// A closed environment's: a network of the peer's own with a route out, for its endpoint
    /// (the closed network has none; its instances still reach only the routes' names).
    pub out_network: Option<String>,
    pub kind: crate::peering::PeerKind,
    /// `wg setconf`'s config (keys, peers), or the Tailscale auth key. Never in `Debug`.
    pub config: String,
    /// A Tailscale node's control server when it isn't Tailscale's.
    pub login_server: Option<String>,
    /// The interface's addresses and the routes into the customer's network (CIDRs, checked).
    pub addresses: Vec<String>,
    pub routes: Vec<String>,
    pub mtu: Option<u16>,
    /// Each route: the name it answers on `network`, its port, and its target there.
    pub forwards: Vec<(String, u16, String)>,
}

impl PeerSpec {
    /// What it runs, as a digest (the config's too): one that changed is made again.
    pub fn digest(&self) -> String {
        use roll_crypto::sha2::Digest;
        let mut h = roll_crypto::sha2::Sha256::new();
        // How it's made counts too: a peer made before forwarding was off in it (review 31,
        // finding 5) is made again.
        h.update(b"no-forwarding\0");
        for part in [&format!("{:?} {:?}", self.kind, self.login_server), &self.network, &format!("{:?}", self.out_network), &self.config, &self.addresses.join(","), &self.routes.join(","), &format!("{:?}", self.mtu), &format!("{:?}", self.forwards)] {
            h.update(part.as_bytes());
            h.update([0]);
        }
        hex::encode(&h.finalize()[..16])
    }
}

impl std::fmt::Debug for PeerSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerSpec").field("name", &self.name).field("network", &self.network).field("out_network", &self.out_network).field("addresses", &self.addresses).field("routes", &self.routes).field("forwards", &self.forwards).finish_non_exhaustive()
    }
}

/// What [`Runtime::exec_output`] ran to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExecOutput {
    /// None: killed at its timeout.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// More than `max` bytes on a stream: the rest was dropped.
    pub truncated: bool,
}

/// What [`Runtime::exec_stream_env`] runs: its stdout as it comes, then how it ended.
pub struct ExecStream {
    pub stdout: VolumeStream,
    pub ended: ExecEnded,
}

/// An [`ExecStream`]'s exit code (none: killed at its timeout) and stderr (its first 64 KiB), once
/// its stdout has ended.
pub type ExecEnded = std::pin::Pin<Box<dyn std::future::Future<Output = (Option<i32>, Vec<u8>)> + Send>>;

pub struct Shell {
    /// What [`Runtime::resize_shell`] takes.
    pub id: String,
    pub io: Box<dyn ShellStream>,
}

/// One build: a tree with its Dockerfile, made into an image.
/// A build's network ([`Runtime::build_egress`], [`Runtime::open_build_egress`]): its builder runs there, and its steps
/// reach out only through `proxy` (an address, not a name: BuildKit's steps resolve with
/// public DNS, not the network's).
#[derive(Clone, Debug, PartialEq)]
pub struct BuildEgress {
    pub network: String,
    /// `http://<address>:3128`.
    pub proxy: String,
    /// The buildx builder that runs on `network` (the project's own, closed or not).
    pub builder: String,
}

pub struct BuildJob {
    pub service: String,
    pub deployment: String,
    /// The build context (the source tree, with the Dockerfile written in).
    pub context: PathBuf,
    /// The Dockerfile: relative to the context, or a path outside it (a copy with its cache
    /// mounts namespaced, [`Builder::shares_caches`]).
    pub dockerfile: String,
    /// The image to make: `roll-apps-<service>:<deployment>`.
    pub tag: String,
    pub cpu: f64,
    pub memory_mb: u32,
    pub timeout: Duration,
    /// The environment's variables, for the build's steps: BuildKit secrets, and for the tree's
    /// own Dockerfile also the build arguments it declares ([`build_args`]). Never in argv, a
    /// layer or a log, and never in the environment of roll's own processes but as those
    /// declared build arguments.
    pub env: Vec<(String, String)>,
    /// A hash of `env` (`ROLL_BUILD_ENV`): a changed value rebuilds the steps that read it.
    pub env_hash: String,
    /// The tree's own Dockerfile (it reads variables with `ARG`), not a generated one.
    pub own_dockerfile: bool,
    /// Use no cached layer and pull base images again (`--no-cache --pull`).
    pub no_cache: bool,
    /// The Dockerfile's stage to build (`--target`; checked to be a stage's name).
    pub target: Option<String>,
    /// [`apps_build::LAYERS_ARG`]'s value on a builder that shares caches: a secret per service
    /// that keeps its `RUN` steps' cached layers its own. Never in argv or a log.
    pub layers: Option<String>,
    /// The network the build runs on, out only through its proxy: its project's closed builds'
    /// ([`Runtime::build_egress`]) or its builder's ([`Runtime::open_build_egress`]). None
    /// only where the runtime has neither (CodeBuild, the daemon's default network).
    pub egress: Option<BuildEgress>,
    /// Not a preview's (Vercel's prioritized production builds): a builder with a queue lets it
    /// past a burst of previews' builds.
    pub priority: bool,
    /// Its project's layers in roll storage, read and written ([`crate::layer_cache`]): never a
    /// closed environment's build.
    pub remote_layers: Option<RemoteLayers>,
}

/// A build's way into its project's layer cache ([`crate::layer_cache`]).
#[derive(Clone, Debug)]
pub struct RemoteLayers {
    /// Its endpoint as the build's builder reaches it ([`Runtime::reach_from_build`]).
    pub grant: crate::layer_cache::Grant,
    /// A host the builder reaches straight, not through its proxy (`NO_PROXY`).
    pub direct: Option<String>,
    /// The manifests read, in order (the environment's, then the service's).
    pub import: Vec<String>,
    /// The manifests written.
    pub export: Vec<String>,
}

impl std::fmt::Debug for BuildJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuildJob").field("tag", &self.tag).field("env", &self.env.iter().map(|(k, _)| k).collect::<Vec<_>>()).finish_non_exhaustive()
    }
}

/// Names that steer a process (the loader, glibc's tunables, Go's runtime, the shell and its
/// prompts, TLS trust, the docker CLI's own settings): never set in the environment of a process
/// of roll's, so never a build argument. Every value still reaches the build as a BuildKit
/// secret, which isn't an environment. Narrower than `roll run`'s list (roll-cli's
/// `steering.json`): that one guards a person's machine and refuses `NODE_`, `PYTHON` and the
/// like, which are ordinary `ARG`s in a Dockerfile.
///
/// Every `AWS_` name stays out: buildx reads AWS credentials and settings from its environment
/// for the layer cache (and would write them into BuildKit's history). Of `GIT_`, only the names
/// git itself never reads, which Dockerfiles use for the commit they build ([`GIT_NAMES`]), pass.
pub fn steers_a_process(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    if GIT_NAMES.contains(&n.as_str()) {
        return false;
    }
    const PREFIXES: [&str; 16] = ["DOCKER_", "BUILDKIT_", "BUILDX_", "COMPOSE_", "LD_", "DYLD_", "GCONV_", "MALLOC_", "SSL_", "XDG_", "BASH_FUNC_", "AWS_", "OTEL_", "GRPC_", "SSH_", "GIT_"];
    const NAMES: [&str; 49] = [
        "PATH", "HOME", "USER", "SHELL", "TMPDIR", "ENV", "BASH_ENV", "ZDOTDIR", "IFS", "CDPATH", "SHELLOPTS", "BASHOPTS", "PROMPT_COMMAND", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "ALL_PROXY",
        "PS0", "PS1", "PS2", "PS3", "PS4", "PROMPT", "PROMPT2", "PROMPT3", "PROMPT4", "RPROMPT", "RPROMPT2", "RPS1", "RPS2", "SPROMPT", "PROMPT_EOL_MARK", "GLIBC_TUNABLES",
        "HOSTALIASES", "LOCPATH", "LOCALDOMAIN", "NLSPATH", "RES_OPTIONS", "TZDIR", "GETCONF_DIR", "NIS_PATH", "RESOLV_HOST_CONF", "GODEBUG", "GOGC", "GOMAXPROCS", "GOMEMLIMIT", "GOTRACEBACK", "GORACE", "GOFLAGS",
    ];
    PREFIXES.iter().any(|p| n.starts_with(p)) || NAMES.contains(&n.as_str())
}

/// `GIT_` names git doesn't read (it reads only its documented ones), as Dockerfiles name the
/// commit they build: build arguments like any other.
const GIT_NAMES: [&str; 10] = ["GIT_SHA", "GIT_COMMIT", "GIT_COMMIT_SHA", "GIT_HASH", "GIT_REV", "GIT_REVISION", "GIT_BRANCH", "GIT_TAG", "GIT_VERSION", "GIT_REF"];

/// The build arguments of a tree's own Dockerfile: the job's variables its `ARG` lines declare,
/// minus names that steer a process, which are the second list (the build's log names them). A
/// generated Dockerfile takes none (it reads secrets).
pub fn build_args(job: &BuildJob) -> (Vec<String>, Vec<String>) {
    if !job.own_dockerfile {
        return (Vec::new(), Vec::new());
    }
    let text = match std::fs::File::open(job.context.join(&job.dockerfile)) {
        Ok(f) => {
            let mut buf = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::Read::take(f, 1 << 20), &mut buf);
            buf
        }
        Err(_) => return (Vec::new(), Vec::new()),
    };
    let declared = declared_args(&text);
    job.env.iter().map(|(k, _)| k).filter(|k| declared.contains(k.as_str())).cloned().partition(|k| !steers_a_process(k))
}

/// The build log's line for a declared `ARG` that isn't passed.
pub fn dropped_arg_line(name: &str) -> String {
    format!("ARG {name} gets no value: the name steers the build's own tools, so it's never a build argument; its value is a secret mount (RUN --mount=type=secret,id={name},env={name} …)")
}

/// The names a Dockerfile's `ARG` lines declare (`ARG A`, `ARG B=default C`).
pub fn declared_args(dockerfile: &str) -> std::collections::HashSet<&str> {
    dockerfile
        .lines()
        .filter_map(|l| {
            let l = l.trim_start();
            (l.len() > 4 && l[..4].eq_ignore_ascii_case("ARG ")).then(|| &l[4..])
        })
        .flat_map(|rest| rest.split_whitespace())
        .map(|t| t.split('=').next().unwrap_or(t))
        .filter(|n| !n.is_empty() && n != &"\\")
        .collect()
}

/// An instance [`Runtime::adopt`] took on: where it answers (None for a worker), whether
/// it's frozen (suspended, asleep), and when its process started (unix ms; None: the runtime
/// couldn't say), which `run.restart_every_h` counts its age from.
#[derive(Clone, Copy, Debug)]
pub struct Adopted {
    pub addr: Option<SocketAddr>,
    pub paused: bool,
    pub started_at: Option<i64>,
}

/// What a build made.
#[derive(Clone, Debug, Default)]
pub struct Built {
    /// The image reference instances run.
    pub image: String,
    /// The images it was built on, each as its Dockerfile named it (`node:22-slim`) and the
    /// digest the builder resolved it to (`sha256:…`, what the tag's registry served then), read
    /// from the builder's own record of the build, never from what its steps print. Empty where
    /// the builder can't say.
    pub resolved: Vec<(String, String)>,
}

#[async_trait]
pub trait Builder: Send + Sync {
    fn name(&self) -> &'static str;
    /// Build the image, its output going to `log`.
    async fn build(&self, job: &BuildJob, log: &LogSink, cancel: tokio_util::sync::CancellationToken) -> anyhow::Result<Built>;
    /// Remove an image no deployment needs any more.
    async fn remove_image(&self, image: &str);
    /// A service deleted for good: whatever its builds keep of their own (a registry repository
    /// and its build cache).
    async fn forget_service(&self, _service: &str) {}
    /// An image built elsewhere, its archive's names already taken out
    /// ([`crate::image_upload`]), loaded and tagged `tag`: the image reference.
    async fn load(&self, _archive: crate::image_upload::Archive, _tag: &str, _log: &LogSink) -> anyhow::Result<String> {
        anyhow::bail!("this node's builder can't take an uploaded image yet: push it to a registry and deploy it by name")
    }
    /// The known vulnerabilities in an image this node has (a pinned scanner, offline, with no
    /// access to anything but the image): None when this builder doesn't scan.
    async fn scan(&self, _image: &str, _service: &str, _log: &LogSink) -> anyhow::Result<Option<Scanned>> {
        Ok(None)
    }
    /// Whether its builds share one BuildKit, cache mounts and all (one node's Docker): then
    /// each service's mounts are namespaced (`apps_build::isolate_caches`).
    fn shares_caches(&self) -> bool {
        false
    }
    /// Whether a build gets the CPU and memory its job asks (`build.size`), so its minutes are
    /// metered by that size; one node's BuildKit takes no per-build limit.
    fn sizes_builds(&self) -> bool {
        false
    }
    /// Whether it reads and writes a project's layers in roll storage ([`BuildJob::remote_layers`]):
    /// one node's BuildKit, whose own cache only that node has. CodeBuild's builds share theirs
    /// in the service's registry.
    fn takes_remote_layers(&self) -> bool {
        false
    }
}

/// What a scan found, and what scanned it (`trivy 0.76.1`).
pub struct Scanned {
    pub scanner: String,
    pub found: Vec<crate::model::Vulnerability>,
    /// Its CycloneDX SBOM (JSON), when the scanner makes one.
    pub sbom: Option<Vec<u8>>,
}

/// A free TCP port on loopback (to publish an instance's port on).
pub fn free_port() -> anyhow::Result<u16> {
    Ok(std::net::TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_declared_build_arguments_that_steer_nothing_reach_the_cli() {
        let dir = std::env::temp_dir().join(format!("roll-apps-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Dockerfile"), "FROM x\narg NPM_TOKEN\nARG A=1 LD_PRELOAD\nRUN echo $UNDECLARED\n").unwrap();
        let vars = ["NPM_TOKEN", "A", "LD_PRELOAD", "UNDECLARED"].map(|k| (k.to_string(), "v".to_string())).to_vec();
        let mut job = BuildJob {
            service: "svc".into(),
            deployment: "dep".into(),
            tag: "t".into(),
            context: dir.clone(),
            dockerfile: "Dockerfile".into(),
            cpu: 1.0,
            memory_mb: 512,
            timeout: Duration::from_secs(60),
            env: vars,
            env_hash: String::new(),
            own_dockerfile: true,
            no_cache: false,
            target: None,
            layers: None,
            egress: None,
            priority: true,
            remote_layers: None,
        };
        assert_eq!(build_args(&job), (vec!["NPM_TOKEN".to_string(), "A".to_string()], vec!["LD_PRELOAD".to_string()]));
        job.own_dockerfile = false;
        assert_eq!(build_args(&job), (Vec::new(), Vec::new()));
        std::fs::remove_dir_all(dir).unwrap();
        for n in ["BASH_ENV", "ld_preload", "GODEBUG", "DOCKER_HOST", "SSL_CERT_FILE", "PATH", "glibc_tunables", "PS0", "Prompt"] {
            assert!(steers_a_process(n), "{n}");
        }
        for n in ["NPM_TOKEN", "GOOGLE_API_KEY", "LOCATION", "DATABASE_URL", "GIT_SHA", "git_commit"] {
            assert!(!steers_a_process(n), "{n}");
        }
    }
}
