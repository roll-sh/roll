//! The BuildKit a repo's own Dockerfile is built on (docs/previews.md, "A repo's own
//! Dockerfile"), where previews run in Docker. Never the daemon's own BuildKit: that one fetches
//! (base images, an `ADD` of a URL, a base image's `ONBUILD ADD`) from the host's network, shares
//! its layers and cache mounts between every build on the node, and holds its steps to no limit.
//!
//! A build gets a builder of its project's and its trust's (`docker buildx`, the
//! `docker-container` driver, as roll apps' builds have: apps-control's `isolated_builder`), made
//! for the build and removed after it, its cache kept in its volume:
//! - on a network of its own, made and removed with it: `--internal`, with no address of the
//!   host's on it (checked, not assumed), and nothing else on it but the node's egress proxy for
//!   any public host (`egress.js`, `ANY=1`), its one way out. BuildKit's own fetches and its
//!   steps reach public addresses only, never this host, a private network, the cloud's metadata
//!   service, or another project's builder (a step has `NET_RAW` in its builder's network);
//! - held to a memory, CPU and process limit, its steps with it; what it writes watched while it
//!   builds ([`Builders::guard`]), and its cache brought back under its size after each build;
//! - under a Docker configuration with no registry login.
//!
//! Code from outside the repo (a fork's) builds on a builder its project's own code never uses.
//! Within a builder, each repo's layers and cache mounts (and each fork's preview's) are kept
//! apart by a name made with a secret of this node's ([`Builders::cache_ns`]): nothing a
//! Dockerfile, or a base image's `ONBUILD`, can name.
//!
//! roll apps' builder isn't used as it is: it's private to apps-control's Docker runtime and
//! its roll apps images, it gives a builder no memory, CPU or process limit, and its sweep
//! removes any builder that isn't one of roll apps' projects'. The image, the buildkitd
//! configuration and the network are made the way it makes them.

use anyhow::Context as _;
use code_preview::docker::{LABEL, docker, home_label, tenant_cli};
use code_preview::isolation::ImageBuilder;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// The BuildKit a builder runs: roll apps' builders' release, by its digest (it runs privileged:
/// a tag moved under it would run whatever it then named).
pub const BUILDKIT_IMAGE: &str = "moby/buildkit:v0.34.0@sha256:b059f8d7226d0b326bc871af489a5dddf65e36af4d20d14251b072974d9ee87c";
/// The most processes a builder and its steps hold.
pub const BUILDER_PIDS: u32 = 4096;
/// The egress proxy's port.
const PROXY_PORT: u16 = 3128;
/// What the node's build network and its proxy are labelled ([`LABEL`]).
const KIND: &str = "preview-build";

#[derive(Clone, Debug)]
pub struct Config {
    /// What everything made here is named under: `roll-previews` (a test's: `roll-test-…`).
    pub prefix: String,
    /// rolld's directory for image builds (`<home>/previews/builds`): the build contexts' copies
    /// (`work/`, emptied when the daemon starts), the Docker configuration its builds run under
    /// (`docker/`) and the node's cache secret (`cache.key`). None: a temporary one, gone with
    /// the process.
    pub dir: Option<PathBuf>,
    /// Where the node's build network takes its /26 (previews' range).
    pub networks: roll_net::subnets::Pool,
    /// The image the proxy runs in: one with Node (previews' screenshot image, as a preview's
    /// own egress proxy).
    pub proxy_image: String,
    /// A builder's memory (MiB) and CPUs, its steps' with it.
    pub memory_mb: u32,
    pub cpus: f64,
    /// The most a builder's cache keeps (GB): BuildKit collects it back under this.
    pub cache_gb: u32,
    /// The least free space, where Docker keeps its images and where contexts are copied, a
    /// build starts with.
    pub free_disk_min: u64,
    /// The free space under which a running build is stopped.
    pub disk_floor: u64,
    /// The most a build adds to its builder's volume before it's stopped.
    pub build_disk_max: u64,
    /// How often a running build's volume is measured.
    pub usage_every: std::time::Duration,
}

/// The node's image builders ([module docs](self)).
pub struct Builders {
    cfg: Config,
    /// [`Config::dir`] made ready, once.
    dir: OnceLock<(PathBuf, Option<tempfile::TempDir>)>,
    key: OnceLock<[u8; 32]>,
    /// One image build a project at a time: a project's burst of pushes queues behind itself,
    /// never behind another project's.
    slots: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The node's proxy is made by one build at a time.
    shared: tokio::sync::Mutex<()>,
}

impl Builders {
    pub fn new(cfg: Config) -> Builders {
        Builders { cfg, dir: OnceLock::new(), key: OnceLock::new(), slots: Mutex::default(), shared: tokio::sync::Mutex::new(()) }
    }

    /// The builds' directory, made ready the first time: what a previous process left of
    /// contexts and of builders' records is gone.
    fn dir(&self) -> anyhow::Result<&Path> {
        if self.dir.get().is_none() {
            let (dir, hold) = match &self.cfg.dir {
                Some(d) => (d.clone(), None),
                None => {
                    let t = tempfile::Builder::new().prefix("roll-previews-builds-").tempdir().context("a directory for image builds")?;
                    (t.path().to_path_buf(), Some(t))
                }
            };
            for sub in ["work", "docker"] {
                let _ = std::fs::remove_dir_all(dir.join(sub));
            }
            std::fs::create_dir_all(dir.join("work")).with_context(|| format!("making {}", dir.display()))?;
            code_preview::docker::config_without_logins(&dir.join("docker")).context("the builds' Docker configuration")?;
            let config = format!("[worker.oci]\n  gc = true\n  reservedSpace = \"1GB\"\n  maxUsedSpace = \"{}GB\"\n", self.cfg.cache_gb);
            std::fs::write(dir.join("docker").join("buildkitd.toml"), config).context("the builders' buildkitd.toml")?;
            let _ = self.dir.set((dir, hold));
        }
        Ok(&self.dir.get().expect("set above").0)
    }

    /// A directory of one build's own under `work/`, removed when dropped.
    pub fn scratch(&self) -> anyhow::Result<tempfile::TempDir> {
        tempfile::Builder::new().prefix("b-").tempdir_in(self.dir()?.join("work")).context("a directory for the build's context")
    }

    /// The project's slot: held for a whole build, context copy and all.
    pub fn slot(&self, project: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut slots = self.slots.lock();
        slots.retain(|_, s| Arc::strong_count(s) > 1);
        slots.entry(project.to_string()).or_default().clone()
    }

    /// This node's cache secret: 32 random bytes kept in the builds' directory (0600), made once.
    fn key(&self) -> anyhow::Result<&[u8; 32]> {
        if self.key.get().is_none() {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let path = self.dir()?.join("cache.key");
            let key = match std::fs::read(&path).ok().and_then(|k| <[u8; 32]>::try_from(k).ok()) {
                Some(k) => k,
                None => {
                    let mut k = [0u8; 32];
                    roll_crypto::random(&mut k);
                    let _ = std::fs::remove_file(&path);
                    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).context("keeping the node's build cache secret")?;
                    f.write_all(&k).context("keeping the node's build cache secret")?;
                    k
                }
            };
            let _ = self.key.set(key);
        }
        Ok(self.key.get().expect("set above"))
    }

    /// Whose a build's cache mounts and cached layers are within its builder: a repo's own code
    /// shares them across its previews, and a fork's preview (`fork`, its id) has its own. An
    /// HMAC of those under this node's secret, never something made of ids alone: a Dockerfile
    /// (or a base image's `ONBUILD`) that could name another's would read and write it.
    pub fn cache_ns(&self, project: &str, repo: &str, fork: Option<&str>) -> anyhow::Result<String> {
        let mut msg = b"roll previews image cache".to_vec();
        for part in [project, repo, fork.unwrap_or("")] {
            msg.extend((part.len() as u64).to_be_bytes());
            msg.extend(part.as_bytes());
        }
        Ok(format!("rp{}", hex::encode(&roll_crypto::hmac::sha256(self.key()?, &msg)[..12])))
    }

    /// This daemon's part of every name: two rollds on one host (a test's, a developer's) never
    /// share a network, a proxy or a builder.
    fn home(&self) -> anyhow::Result<String> {
        use roll_crypto::sha2::{Digest as _, Sha256};
        let at = self.cfg.dir.clone().unwrap_or(self.dir()?.to_path_buf());
        Ok(hex::encode(&Sha256::digest(at.to_string_lossy().as_bytes())[..4]))
    }

    /// The builder of a project's own code, or of the code from outside its repos.
    fn builder_name(&self, project: &str, untrusted: bool) -> anyhow::Result<String> {
        use roll_crypto::sha2::{Digest as _, Sha256};
        Ok(format!("{}-bk-{}-{}-{}", self.cfg.prefix, self.home()?, hex::encode(&Sha256::digest(project.as_bytes())[..6]), if untrusted { "u" } else { "t" }))
    }

    /// buildx's container for a builder; its cache is the volume of that name with `_state`.
    fn container(builder: &str) -> String {
        format!("buildx_buildkit_{builder}0")
    }

    /// Where a build's bytes go: where contexts are copied, and where Docker keeps its images
    /// (when that's a directory of this host).
    async fn places(&self) -> anyhow::Result<Vec<PathBuf>> {
        let mut places = vec![self.dir()?.to_path_buf()];
        if let Ok(root) = docker(&["info", "--format", "{{.DockerRootDir}}"]).await
            && Path::new(root.trim()).is_dir()
        {
            places.push(PathBuf::from(root.trim()));
        }
        Ok(places)
    }

    /// Whether there's room to start a build.
    pub async fn room(&self) -> anyhow::Result<()> {
        for at in self.places().await? {
            let free = disk_free(&at);
            anyhow::ensure!(free >= self.cfg.free_disk_min, "this node has {} GiB free at {}, less than the {} an image build starts with", free >> 30, at.display(), self.cfg.free_disk_min >> 30);
        }
        Ok(())
    }

    /// A builder's own network. One a previous build left under the name goes first.
    fn network_name(builder: &str) -> String {
        format!("{builder}-net")
    }

    /// The node's proxy's container.
    pub fn proxy_name(&self) -> anyhow::Result<String> {
        Ok(format!("{}-build-egress-{}", self.cfg.prefix, self.home()?))
    }

    /// Make `builder`'s network: `--internal`, and with no address of the host's on it (the
    /// isolated gateway of Docker 28 and later), so nothing on it reaches this host. That's
    /// checked on the network Docker made, not taken from the options it was asked with: a
    /// Docker that doesn't know the option makes a network with the host as its gateway.
    async fn network(&self, builder: &str) -> anyhow::Result<String> {
        let name = Self::network_name(builder);
        for _ in 0..3 {
            let used = crate::runtime::used_subnets().await?;
            let subnet = self.cfg.networks.free_for(&name, &used).ok_or_else(|| anyhow::anyhow!("no /{} left in previews' range {} (ROLL_PREVIEWS_NETWORKS)", roll_net::subnets::PREFIX, self.cfg.networks))?;
            let mut args: Vec<String> = ["network", "create", "--internal", "--subnet", &subnet, "-o", "com.docker.network.bridge.gateway_mode_ipv4=isolated", "-o", "com.docker.network.bridge.gateway_mode_ipv6=isolated"].map(String::from).to_vec();
            args.extend(["--label".into(), format!("{LABEL}={KIND}")]);
            if let Some(l) = home_label() {
                args.extend(["--label".into(), l]);
            }
            args.push(name.clone());
            let argv: Vec<&str> = args.iter().map(String::as_str).collect();
            match docker(&argv).await {
                Err(e) if e.to_string().contains("overlaps") => continue,
                Err(e) => return Err(e.context("the image builder's network (Docker 28 or later: its isolated gateway)")),
                Ok(_) => {}
            }
            // As JSON: a network with no gateway has no `Gateway` at all in its IPAM.
            let made = docker(&["network", "inspect", "-f", "{{.Internal}} {{json .IPAM.Config}}", &name]).await?;
            let (internal, ipam) = made.trim().split_once(' ').unwrap_or((made.trim(), "null"));
            let gateways: Vec<String> = serde_json::from_str::<Option<Vec<serde_json::Value>>>(ipam)
                .ok()
                .flatten()
                .map(|configs| configs.iter().filter_map(|c| c["Gateway"].as_str().filter(|g| !g.is_empty()).map(str::to_string)).collect())
                .unwrap_or_else(|| vec![ipam.to_string()]);
            if internal != "true" || !gateways.is_empty() {
                let _ = docker(&["network", "rm", &name]).await;
                anyhow::bail!("this Docker gave the image builder's network an address of the host's ({}): image builds need Docker 28 or later (an isolated gateway)", gateways.join(", "));
            }
            return Ok(name);
        }
        anyhow::bail!("couldn't make the image builder's network {name}")
    }

    /// The node's proxy (any host, at its public addresses only), on the proxies' own network
    /// ([`code_preview::docker::WAY_OUT`]: no container on it reaches another), its way out, with
    /// IP forwarding off in it: made again when it isn't running, isn't this `egress.js` or
    /// wasn't made with these sysctls on that network.
    async fn proxy(&self) -> anyhow::Result<String> {
        use roll_crypto::sha2::{Digest as _, Sha256};
        let name = self.proxy_name()?;
        // On every builder's network and on its way out: never a router between them
        // ([`crate::runtime::no_forwarding`]). What it's made with is part of its version.
        let sysctls = crate::runtime::no_forwarding();
        let out = code_preview::docker::way_out(self.cfg.networks).await?;
        let version = format!("any-{}", hex::encode(&Sha256::digest(format!("{}\n{}\n{out}", crate::runtime::EGRESS_JS, sysctls.join(" ")).as_bytes())[..8]));
        let running = docker(&["inspect", "-f", "{{.State.Running}} {{index .Config.Labels \"sh.roll.egress\"}}", &name]).await.ok();
        if running.as_deref().map(str::trim) != Some(format!("true {version}").as_str()) {
            code_preview::docker::remove(&name).await;
            let mut args: Vec<String> = ["run", "-d", "--name", &name, "--network", out, "--label"].map(String::from).to_vec();
            args.extend([format!("{LABEL}={KIND}"), "--label".into(), format!("sh.roll.egress={version}")]);
            if let Some(l) = home_label() {
                args.extend(["--label".into(), l]);
            }
            args.extend(["--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--read-only", "--tmpfs", "/tmp:rw,size=16m"].map(String::from));
            args.extend(sysctls);
            args.extend(code_preview::docker::limits(256, 0.5));
            args.extend(["--env".into(), "HOSTS=[]".into(), "--env".into(), "ANY=1".into(), "--env".into(), format!("ROLL_EGRESS_JS={}", crate::runtime::EGRESS_JS), self.cfg.proxy_image.clone(), "sh".into(), "-c".into(), r#"node -e "$ROLL_EGRESS_JS""#.into()]);
            let argv: Vec<&str> = args.iter().map(String::as_str).collect();
            docker(&argv).await.context("the image builds' proxy")?;
        }
        Ok(name)
    }

    /// Make and start the builder of `project`'s builds at this trust, on its own network with
    /// the proxy, held to its limits. What a previous build left under its name (a process that
    /// stopped mid-build) goes first; its cache stays.
    pub async fn start(&self, project: &str, untrusted: bool) -> anyhow::Result<ImageBuilder> {
        let name = self.builder_name(project, untrusted)?;
        let config = self.dir()?.join("docker");
        let mut builder = ImageBuilder { name: name.clone(), proxy: String::new(), config: config.clone() };
        self.stop(&builder).await;
        let started = async {
            let network = self.network(&name).await?;
            let proxy = {
                let _turn = self.shared.lock().await;
                let proxy = self.proxy().await?;
                docker(&["network", "connect", &network, &proxy]).await.context("the proxy on the image builder's network")?;
                let ip = docker(&["inspect", "-f", &format!("{{{{(index .NetworkSettings.Networks \"{network}\").IPAddress}}}}"), &proxy]).await?;
                let ip = ip.trim().parse::<std::net::IpAddr>().map_err(|_| anyhow::anyhow!("the image builds' proxy has no address on {network}"))?;
                format!("http://{ip}:{PROXY_PORT}")
            };
            let memory = format!("{}m", self.cfg.memory_mb);
            let opts = [
                format!("network={network}"),
                format!("image={BUILDKIT_IMAGE}"),
                format!("env.HTTPS_PROXY={proxy}"),
                format!("env.HTTP_PROXY={proxy}"),
                format!("memory={memory}"),
                format!("memory-swap={memory}"),
                "cpu-period=100000".to_string(),
                format!("cpu-quota={}", (self.cfg.cpus * 100_000.0) as u64),
            ];
            let mut create = tenant_cli(&config).await;
            create.args(["buildx", "create", "--name", &name, "--driver", "docker-container", "--buildkitd-config"]).arg(config.join("buildkitd.toml"));
            for o in &opts {
                create.args(["--driver-opt", o]);
            }
            ran(create, "making the image builder").await?;
            let mut boot = tenant_cli(&config).await;
            boot.args(["buildx", "inspect", "--bootstrap", &name]);
            ran(boot, "starting the image builder").await?;
            // The driver takes no process limit: set on its container, before anything builds.
            docker(&["update", "--pids-limit", &BUILDER_PIDS.to_string(), &Self::container(&name)]).await.context("the image builder's process limit")?;
            anyhow::Ok(proxy)
        };
        match started.await {
            Ok(proxy) => {
                builder.proxy = proxy;
                Ok(builder)
            }
            Err(e) => {
                self.stop(&builder).await;
                Err(e)
            }
        }
    }

    /// Remove a builder: its cache brought back under its size first (BuildKit collects only
    /// as a builder starts, and this one won't be there), then its container, buildx's record
    /// of it and its network. Its cache (its volume) stays for the next build.
    pub async fn stop(&self, b: &ImageBuilder) {
        let mut prune = tenant_cli(&b.config).await;
        prune.args(["buildx", "prune", "--builder", &b.name, "--force", "--max-used-space", &format!("{}gb", self.cfg.cache_gb)]);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(120), prune.output()).await;
        let mut rm = tenant_cli(&b.config).await;
        rm.args(["buildx", "rm", "--keep-state", "--force", &b.name]);
        let _ = rm.output().await;
        // (`-v` takes a container's anonymous volumes only: its cache is a named one.)
        let _ = docker(&["rm", "-fv", &Self::container(&b.name)]).await;
        self.remove_network(&Self::network_name(&b.name)).await;
    }

    /// Remove a builder's network, the proxy taken off it first.
    async fn remove_network(&self, network: &str) {
        if let Ok(proxy) = self.proxy_name() {
            let _ = docker(&["network", "disconnect", "--force", network, &proxy]).await;
        }
        let _ = docker(&["network", "rm", network]).await;
    }

    /// What a builder's volume holds now (bytes), measured in its container. None: not known.
    async fn used(&self, b: &ImageBuilder) -> Option<u64> {
        let container = Self::container(&b.name);
        let du = ["exec", container.as_str(), "du", "-sk", "/var/lib/buildkit"];
        let out = tokio::time::timeout(std::time::Duration::from_secs(30), docker(&du)).await.ok()?.ok()?;
        out.split_whitespace().next()?.parse::<u64>().ok().map(|kib| kib << 10)
    }

    /// Run `build` (a build on `b`) to its end, stopping it (its future dropped) when `stopped`
    /// says so, when this node's free space falls under its floor, or when the build has added
    /// more than a build may to its builder's volume: a step can write for as long as its build
    /// runs, and the image's own size is known only once it's loaded. Without a builder (an
    /// isolation that builds elsewhere) only `stopped` is asked.
    pub async fn guard<F: Future<Output = anyhow::Result<i32>>>(&self, b: Option<&ImageBuilder>, build: F, stopped: impl Fn() -> bool) -> anyhow::Result<i32> {
        tokio::pin!(build);
        let places = match b {
            Some(_) => self.places().await?,
            None => Vec::new(),
        };
        let before = match b {
            Some(b) => self.used(b).await,
            None => None,
        };
        let mut measured = std::time::Instant::now();
        loop {
            tokio::select! {
                code = &mut build => return code,
                _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {
                    // A stop (a sleep, a new deploy) isn't held behind a whole build.
                    anyhow::ensure!(!stopped(), "stopped while building");
                    let Some(b) = b else { continue };
                    if let Some((free, at)) = places.iter().map(|p| (disk_free(p), p)).min_by_key(|(free, _)| *free)
                        && free < self.cfg.disk_floor
                    {
                        anyhow::bail!("stopped: this node is down to {} MiB free at {}, under the {} an image build may leave", free >> 20, at.display(), self.cfg.disk_floor >> 20);
                    }
                    if measured.elapsed() >= self.cfg.usage_every {
                        if let (Some(before), Some(now)) = (before, self.used(b).await)
                            && now.saturating_sub(before) > self.cfg.build_disk_max
                        {
                            anyhow::bail!("stopped: it wrote more than the {} MiB an image build may", self.cfg.build_disk_max >> 20);
                        }
                        measured = std::time::Instant::now();
                    }
                }
            }
        }
    }

    /// What a previous process of this daemon left: its builders' containers and their networks
    /// (their caches stay). Once, when the daemon starts.
    pub async fn remove_leftovers(&self) {
        let Ok(home) = self.home() else { return };
        let builders = format!("{}-bk-{home}-", self.cfg.prefix);
        let ours = format!("buildx_buildkit_{builders}");
        if let Ok(listed) = docker(&["ps", "-a", "--filter", &format!("name={ours}"), "--format", "{{.Names}}"]).await {
            for name in listed.lines().map(str::trim).filter(|n| n.starts_with(&ours)) {
                let _ = docker(&["rm", "-fv", name]).await;
            }
        }
        if let Ok(listed) = docker(&["network", "ls", "--filter", &format!("name={builders}"), "--format", "{{.Name}}"]).await {
            for name in listed.lines().map(str::trim).filter(|n| n.starts_with(&builders) && n.ends_with("-net")) {
                self.remove_network(name).await;
            }
        }
    }

    /// The caches of builders of projects that have no preview left (`projects`: the ones that
    /// do): their volumes go. A volume a builder still has mounted stays (Docker refuses).
    pub async fn sweep(&self, projects: &HashSet<String>) {
        let Ok(home) = self.home() else { return };
        let ours = format!("buildx_buildkit_{}-bk-{home}-", self.cfg.prefix);
        let kept: HashSet<String> = projects.iter().flat_map(|p| [false, true].map(|u| self.builder_name(p, u).ok())).flatten().map(|b| format!("{}_state", Self::container(&b))).collect();
        if let Ok(listed) = docker(&["volume", "ls", "-q", "--filter", &format!("name={ours}")]).await {
            for volume in listed.lines().map(str::trim).filter(|v| v.starts_with(&ours) && !kept.contains(*v)) {
                let _ = docker(&["volume", "rm", volume]).await;
            }
        }
    }

    /// Everything this made on the node, its caches too (a test's end; an operator's by hand).
    pub async fn remove_all(&self) {
        self.remove_leftovers().await;
        self.sweep(&HashSet::new()).await;
        if let Ok(proxy) = self.proxy_name() {
            code_preview::docker::remove(&proxy).await;
        }
    }
}

/// Run a Docker CLI command to its end: its error is its stderr.
async fn ran(mut cmd: tokio::process::Command, what: &str) -> anyhow::Result<()> {
    let out = cmd.output().await.with_context(|| format!("{what}: running docker"))?;
    anyhow::ensure!(out.status.success(), "{what}: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

/// The bytes free for this process at `path` (0 when it can't be read).
fn disk_free(path: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return 0 };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` is a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return 0;
    }
    (st.f_bavail as u64).saturating_mul(st.f_frsize as u64)
}

/// Whether a tenant's Dockerfile `file` is one a preview builds, or why not:
/// - no `#!` first line and no JSON where its instructions start: BuildKit drops a leading `#!`
///   line and reads JSON after it (or after comments) as a frontend's input, fetching and running
///   the frontend it names, which reads the file its own way;
/// - no `# syntax=` line: a frontend is an image BuildKit fetches and runs to read the file, and
///   an older one reads it differently from roll (no heredocs), so roll's own reading of the
///   file would miss what gets built;
/// - no `ONBUILD`: its instruction runs in whatever builds on the stage, unread by roll. The
///   word can't appear outside a comment at all, however it's split over continued lines;
/// - nothing BuildKit fetches itself, and no base at a private address, as roll apps refuses
///   them ([`apps_build::check_fetches`], [`apps_build::check_base`]);
/// - no base that is one of roll's own images on a node (another preview's kept build).
pub fn dockerfile_ok(file: &str, text: &str) -> Result<(), String> {
    let text = text.trim_start_matches('\u{feff}');
    let frontend = "names a frontend for BuildKit to fetch and run; a preview's Dockerfile is built with the builder's own";
    if text.lines().map(str::trim_start).find(|l| !l.is_empty()).is_some_and(|l| l.starts_with("#!")) {
        return Err(format!("{file}: its first line is a `#!` line, which BuildKit drops before reading what follows, so what follows {frontend} (remove the line)"));
    }
    if text.lines().map(str::trim_start).find(|l| !l.is_empty() && !l.starts_with('#')).is_some_and(|l| l.starts_with('{')) {
        return Err(format!("{file}: it starts with JSON, a frontend's input, not a Dockerfile's instructions: it {frontend}"));
    }
    for line in text.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix('#').or_else(|| t.strip_prefix("//")) else { continue };
        if rest.trim_start().to_ascii_lowercase().strip_prefix("syntax").is_some_and(|r| r.trim_start().starts_with('=')) {
            return Err(format!("{file}: a `# syntax=` line {frontend} (remove the line)"));
        }
    }
    // Its instructions with every continuation joined, whichever escape character it names:
    // more joins than BuildKit makes, so a word BuildKit reads whole is whole here too.
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#')).collect();
    let (bytes, mut joined) = (lines.join("\n").to_ascii_lowercase().into_bytes(), Vec::new());
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\\' | b'`') {
            let mut j = i + 1;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\r') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'\n' {
                i = j + 1;
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                continue;
            }
        }
        joined.push(bytes[i]);
        i += 1;
    }
    if String::from_utf8_lossy(&joined).contains("onbuild") {
        return Err(format!("{file}: ONBUILD isn't built in a preview (its instruction runs in whatever builds on the stage); the word can't appear in the file outside a comment"));
    }
    apps_build::check_fetches(text).map_err(|e| format!("{file}: {e}"))?;
    for image in apps_build::build_images(text) {
        apps_build::check_base(file, &image)?;
        if code_preview::config::rolls_own_image(&image) {
            return Err(format!("{file}: {image} is one of roll's own names on a node (roll-…), never a base"));
        }
    }
    Ok(())
}
