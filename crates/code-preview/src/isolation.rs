//! Where customer code runs (docs/cloud/README.md, "Isolated work"). Checks and previews make
//! their container through an [`Isolation`]: [`crate::docker::Docker`] (the `docker` CLI on this
//! host: one node and development) or [`crate::fargate::Fargate`] (each run its own ECS task on
//! Fargate: the fleet, where no customer code runs on a node). `ROLL_CODE_RUNNER` picks one.
//!
//! What stays the same whichever runs it lives in the callers ([`crate::runner`],
//! [`crate::preview`]): a fork's code waits for `approve-run`, a check's timeout covers its run
//! and then everything it made is removed, and the tree comes from `Code::checkout`, read only
//! while [`Isolation::prepare`] copies it (never bind-mounted, never written into).

use crate::docker::Tail;
use async_trait::async_trait;
use code_control::{About, Cause};
use parking_lot::Mutex;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Check,
    Preview,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Check => "check",
            Kind::Preview => "preview",
        }
    }

    /// Where the tree goes in the container, and its working directory.
    pub fn workdir(self) -> &'static str {
        match self {
            Kind::Check => "/workspace",
            Kind::Preview => "/app",
        }
    }
}

/// One run of customer code: what `roll.toml` asked for, and what roll adds.
#[derive(Clone)]
pub struct Job {
    pub kind: Kind,
    /// Unique among the runs going on: `roll-check-<random>`, `roll-preview-<change>`.
    pub name: String,
    pub image: String,
    /// Run as `sh -c <run>` in [`Kind::workdir`].
    pub run: String,
    /// `roll.toml`'s env and roll's (data URLs hold passwords).
    pub env: Vec<(String, String)>,
    pub memory_mb: u32,
    pub cpus: f64,
    /// A preview's app port. None for a worker (and for a build): nothing is published or
    /// proxied, and it's started with [`Isolation::start_worker`].
    pub port: Option<u16>,
    /// The change a preview is for.
    pub change: Option<String>,
    /// The longest it may live, however its runner fares (a check's timeout plus preparing).
    pub deadline: Duration,
    /// A cache kept between runs (package downloads, build outputs), at [`CACHE_DIR`] where the
    /// isolation keeps one (Docker: a named volume; Fargate: an object a build's task starts
    /// with and may save).
    pub cache: Option<Cache>,
    /// Its preview's own network ([`crate::docker::preview_network`]): the job joins it,
    /// publishes nothing, and is reached at its address there; `host.docker.internal` is the
    /// network's gateway (roll's products). On Docker only a check of roll CI's has none (it
    /// joins the checks' network): anything of a preview's without one is refused, never put on
    /// Docker's default network, where every container reaches every other. One with no route
    /// out only where the isolation closes one ([`Can::closed_egress`]): any other refuses the job.
    pub network: Option<Network>,
    /// A check of roll CI's: hardened ([`crate::docker::Hardening`]). Others (previews, roll
    /// previews' seeds) get what a preview's containers get ([`crate::docker::preview_hardening`]).
    pub hardened: bool,
    /// The most bytes its own writable layer may hold (a preview's service), where the isolation
    /// bounds it: a quota on Docker where the storage driver has one, else what
    /// [`Isolation::over_disk`] is asked against.
    pub disk_bytes: Option<u64>,
    /// A preview's `build`: once it exits 0 its files may be kept ([`Isolation::keep_build`]), so
    /// what it ran in has to last until then.
    pub keep: bool,
    /// Its image is the service's own, built from its repo's Dockerfile
    /// ([`Isolation::build_image`]): it runs in the image's working directory, with the image's
    /// own command when `run` is empty (else `sh -c <run>`), and no cache is mounted in it.
    pub own_image: bool,
    /// Record what a check uses, where the isolation can ([`Isolation::used`]).
    pub watch: Option<Watched>,
}

/// The two parts of a watched check's [`Job::run`], which count differently: the network its
/// setup used costs its pass nothing (docs/code/proofs.md).
#[derive(Clone, Debug)]
pub struct Watched {
    pub setup: Option<String>,
    pub run: String,
}

/// The BuildKit a Dockerfile is built on ([`ImageBuild::builder`]): one of the caller's own,
/// never the daemon's (whose fetches go out on the host's network, and whose layers and cache
/// mounts every build on the node shares).
#[derive(Clone, Debug)]
pub struct ImageBuilder {
    /// Its name (`docker buildx … --builder`).
    pub name: String,
    /// The only way out of its network (`http://<address>:3128`, public hosts only): its steps
    /// get it as the proxy variables, unless the build is closed.
    pub proxy: String,
    /// The Docker CLI's configuration the builder was made under (`DOCKER_CONFIG`): one with no
    /// registry login.
    pub config: std::path::PathBuf,
}

/// A repo's own Dockerfile built into the kept build `of` ([`Isolation::build_image`]). Nothing of
/// the preview's environment is in it: the build gets no variable, secret or SSH agent.
pub struct ImageBuild<'a> {
    pub of: &'a BuildRef,
    /// The builder it runs on. Docker refuses a build without one.
    pub builder: Option<&'a ImageBuilder>,
    /// The build's context: the caller's own copy of the service's folder, never a leased tree
    /// (the build reads it for as long as it runs).
    pub context: &'a Path,
    /// The Dockerfile to build, already checked and rewritten by the caller (outside `context`).
    pub dockerfile: &'a Path,
    /// roll's own build arguments, by name: a value goes in the build tool's environment, never
    /// on its command line.
    pub args: &'a [(String, String)],
    /// Its preview's code has no route out (a network of its own): its steps get no network.
    pub closed: bool,
    /// How long the build may run once it has started.
    pub timeout: Duration,
    /// The largest image it may leave: a larger one isn't kept.
    pub max_bytes: u64,
}

/// A job's own network ([`Job::network`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Network {
    pub name: String,
    /// Its gateway's address on the host.
    pub gateway: String,
    /// It has no route out (its project limits egress): names outside it resolve nowhere.
    pub closed: bool,
}

/// What an isolation can keep of what its callers are asked for ([`Isolation::can`]): one answer,
/// read before anything is made. A caller whose rule needs something it can't keep refuses the
/// rule (saved, or at a start); it never runs the job without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Can {
    /// A job on a network of its own with no route out ([`Job::network`]: a preview whose
    /// project limits egress). Docker makes one; a Fargate task has the internet, unless the
    /// stack has closed subnets (`PreviewsClosedEgress`), whose only way out is roll's proxy.
    pub closed_egress: bool,
    /// Where roll's browser runs for a preview ([`Browser`]): screenshots (and so a visual
    /// review), and, only beside the job, flows and an agent's `try`.
    pub browser: Browser,
    /// A repo's own Dockerfile built into a kept build ([`Isolation::build_image`]): Docker does,
    /// on its host; Fargate runs images and can't build one.
    pub images: bool,
    /// What it keeps of what a preview's `build` left: a `build` run once per [`BuildRef`] and
    /// started from (Docker: an image; Fargate: the working directory's files, in object
    /// storage, when this node and the template's `fetch` image both know how).
    pub builds: Keeps,
}

impl Can {
    /// Everything, as Docker on this host does.
    pub const ALL: Can = Can { closed_egress: true, browser: Browser::Beside, images: true, builds: Keeps::Image };
    /// Nothing beyond running a job: what an isolation that says no more can be asked for.
    pub const NOTHING: Can = Can { closed_egress: false, browser: Browser::No, images: false, builds: Keeps::Nothing };
}

/// Where roll's browser runs for a preview ([`Can::browser`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browser {
    /// Nowhere: no screenshot is taken.
    No,
    /// Not known yet: what says so hasn't been read (Fargate's preview template, at a start or
    /// while its API fails). Never an answer: a caller that reads it lets go of no rule and
    /// records nothing as tried, and asks again.
    Unknown,
    /// Inside a running job's own network, by roll's runtime on this host (Docker): it reaches
    /// the job at its own address, and only what the job reaches.
    Beside,
    /// As a job of its own ([`Isolation::browse`]; a Fargate task), which no job's network
    /// holds: it reaches a preview the way a visitor does, through roll's proxy, so its caller
    /// gives it a way in of its own.
    Apart,
}

impl Browser {
    /// Whether one runs, somewhere. [`Browser::Unknown`] is no more a yes than a no: a caller
    /// rules it out first.
    pub fn any(self) -> bool {
        matches!(self, Browser::Beside | Browser::Apart)
    }
}

/// One run of roll's own browser as a job of its own ([`Isolation::browse`]). Its image and its
/// driver are roll's; the pages it loads are a preview's code. (No `Debug`: `files` and `env`
/// hold the run's way in.)
pub struct Browse {
    /// Unique among the runs going on (`roll-browser-<random>`).
    pub name: String,
    pub image: String,
    /// Run as `sh -c <run>` in the working directory `files` are in.
    pub run: String,
    pub env: Vec<(String, String)>,
    /// Its input, as files of its working directory: plain names, no folders.
    pub files: Vec<(String, Vec<u8>)>,
    pub memory_mb: u32,
    pub cpus: f64,
    /// The longest its process may run once it has started.
    pub timeout: Duration,
    /// The most the files it hands back may hold together: a run that leaves more hands back
    /// nothing.
    pub max_bytes: u64,
}

/// What a browser run left ([`Isolation::browse`]).
pub struct Browsed {
    /// Its process's exit code.
    pub code: i32,
    /// The regular files it left in [`BROWSE_OUT`], by name, within [`Browse::max_bytes`]: a
    /// page's code may have written any of them.
    pub files: Vec<(String, Vec<u8>)>,
    /// How long what ran it was up, in ms of [`Browsed::memory_mb`]: what it cost.
    pub ms: u64,
    /// The memory it was given (an isolation rounds [`Browse::memory_mb`] up to a size it has).
    pub memory_mb: u32,
}

/// The folder of a browser run's working directory its results are handed back from.
pub const BROWSE_OUT: &str = "out";

/// What an isolation keeps of what a preview's `build` left ([`Can::builds`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keeps {
    /// Nothing: a start builds again.
    Nothing,
    /// The container's whole filesystem, as an image on this node (Docker): whatever `build`
    /// installed, wherever. Another node has none of them, and they go from a node a preview
    /// moved away from.
    Image,
    /// The working directory's files only, in object storage, for every node (Fargate): a
    /// preview that moves starts from the same build. Whatever `build` put anywhere else (a
    /// system package, a global install) isn't there at the start, so only a build that says it
    /// stays in its tree (`roll.toml` `build_keeps = "tree"`) can be kept this way.
    Tree,
}

/// Why [`Isolation::keep_build`] couldn't keep a build that succeeded, when it's what the build
/// left that can't be kept (more than a build may hold, a file that can't be read): the same
/// build would be refused again. Returned inside its `anyhow::Error`; any other error (the
/// upload, the node) may not come back.
#[derive(Debug)]
pub struct Unkeepable(pub String);

impl std::fmt::Display for Unkeepable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unkeepable {}

/// Which build: one per preview, service and revision, or one a project's previews share
/// ([`BuildRef::shared`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BuildRef {
    /// The preview (what a job's [`Job::change`] is). Of a shared build, the project: it's no
    /// one preview's.
    pub change: String,
    pub service: String,
    pub revision: String,
    /// A build every preview of the project `change` may start from (`roll.toml` `build_env =
    /// "project"`): what it's keyed by beyond its service and revision, as its caller made it
    /// (lowercase hex: a keyed digest of its repo, its folder, whose code built it and the
    /// variables it was given, never a value). An isolation keeps it apart from every preview's
    /// own builds, under names and labels of its own, and lists it only among all builds
    /// ([`Isolation::builds`] with no preview). None: the preview's own.
    pub shared: Option<String>,
}

impl BuildRef {
    /// The build of `revision` of `service` that is `preview`'s own.
    pub fn own(preview: &str, service: &str, revision: &str) -> BuildRef {
        BuildRef { change: preview.to_string(), service: service.to_string(), revision: revision.to_string(), shared: None }
    }
}

/// A build an isolation keeps ([`Isolation::builds`]).
#[derive(Clone, Debug, PartialEq)]
pub struct KeptBuild {
    /// What removes it ([`Isolation::remove_build`]), whatever else is kept of its ref.
    pub id: String,
    pub of: BuildRef,
    /// Whether it's the one a start of its ref runs from: not one a later build of the same ref
    /// replaced (a crash's leftover).
    pub current: bool,
    /// What it takes to keep (Docker: what it adds to its base image; Fargate: its object).
    pub bytes: u64,
    /// When it was kept (Unix ms).
    pub made_ms: u128,
}

/// A job's cache ([`Job::cache`]): a repo's package cache, shared by the previews of the repo's
/// own code, or one of a preview's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cache {
    /// Its name where it's a volume of this node's (Docker): one name, one volume.
    pub name: String,
    /// The repo whose package cache it is, exactly: what it's kept by where every node and every
    /// project share one store (Fargate), so that no two repos ever share one.
    ///
    /// None: it isn't the repo's. Code from outside the repo (a fork's) never touches the
    /// repo's cache, to read (it can hold a private registry's packages) or to write (what it
    /// left there is what the repo's own builds would install next): its preview has a cache of
    /// its own where one is a volume, and none where caches are kept by repo.
    pub repo: Option<String>,
}

/// A cache an isolation keeps outside its jobs ([`Isolation::caches`]).
#[derive(Clone, Debug, PartialEq)]
pub struct KeptCache {
    /// What removes it ([`Isolation::remove_cache`]).
    pub id: String,
    pub repo: String,
    /// Whether it's the one the repo's next build starts with: not one a later save replaced.
    pub current: bool,
    pub bytes: u64,
    /// When it was saved (Unix ms).
    pub made_ms: u128,
}

/// Where a job's cache is mounted, and the package managers' variables that point into it.
pub const CACHE_DIR: &str = "/roll-cache";
pub const CACHE_ENV: [(&str, &str); 9] = [
    ("npm_config_cache", "/roll-cache/npm"),
    ("npm_config_store_dir", "/roll-cache/pnpm"),
    ("YARN_CACHE_FOLDER", "/roll-cache/yarn"),
    ("BUN_INSTALL_CACHE_DIR", "/roll-cache/bun"),
    ("PIP_CACHE_DIR", "/roll-cache/pip"),
    ("UV_CACHE_DIR", "/roll-cache/uv"),
    ("CARGO_HOME", "/roll-cache/cargo"),
    ("GOMODCACHE", "/roll-cache/go/mod"),
    ("GOCACHE", "/roll-cache/go/build"),
];

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("image", &self.image)
            .field("env", &self.env.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Why a job couldn't be prepared or started, as far as the isolation can tell from typed
/// information (an exit code Docker set, an ECS stop reason, a registry's refusal): returned
/// inside the `anyhow::Error` of [`Isolation::prepare`] or [`Isolation::attach`]. Any other error
/// is roll's.
#[derive(Debug)]
pub struct Couldnt {
    pub cause: Cause,
    pub about: Option<About>,
    pub why: String,
}

impl Couldnt {
    pub fn roll(why: String) -> Couldnt {
        Couldnt { cause: Cause::Roll, about: None, why }
    }

    /// The part of the job's `roll.toml` table that can't run.
    pub fn spec(about: About, why: String) -> Couldnt {
        Couldnt { cause: Cause::Spec, about: Some(about), why }
    }

    /// What an isolation's error says: its own [`Couldnt`], else roll's.
    pub fn of(e: anyhow::Error) -> Couldnt {
        match e.downcast::<Couldnt>() {
            Ok(c) => c,
            Err(e) => Couldnt::roll(format!("{e:#}")),
        }
    }
}

impl std::fmt::Display for Couldnt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for Couldnt {}

#[async_trait]
pub trait Isolation: Send + Sync {
    /// `docker` or `fargate`.
    fn name(&self) -> &'static str;
    /// What it can keep ([`Can`]). No default: an isolation says what it enforces, and a job that
    /// asks for more ([`Job::network`] where no network can be closed) is refused by
    /// [`Isolation::prepare`] and [`Isolation::create`], never run without it.
    fn can(&self) -> Can;
    /// Make the job's container and copy `tree` into its working directory. Nothing runs yet, and
    /// once this returns the tree isn't needed any more. An image the registry refuses, or a size
    /// this isolation can never give, is a [`Couldnt`] about the table.
    async fn prepare(&self, job: &Job, tree: &Path) -> anyhow::Result<()>;
    /// Run a prepared check to its end, its output going into `tail`: the exit code of its
    /// process, only when that process started (else an error, never a code). A caller that
    /// gives up (a timeout) drops this and calls [`Isolation::remove`].
    async fn attach(&self, name: &str, tail: Arc<Mutex<Tail>>) -> anyhow::Result<i32>;
    /// Stop a running job ([`Isolation::attach`] going on) so that its attach returns soon with
    /// what it printed up to then: whether it will. Where it can't, the caller drops the attach.
    async fn stop(&self, _name: &str) -> bool {
        false
    }
    /// Start a prepared preview whose app listens on `port`: where this node reaches it.
    async fn start(&self, name: &str, port: u16) -> anyhow::Result<SocketAddr>;
    /// Start a prepared preview job that listens nowhere (a worker: [`Job::port`] is None). It's
    /// reached by nothing, so there's no address: it's up while [`Isolation::running`] says so.
    async fn start_worker(&self, _name: &str) -> anyhow::Result<()> {
        anyhow::bail!("this runtime starts no workers")
    }
    async fn running(&self, name: &str) -> bool;
    /// What a check with [`Job::watch`] used, once its [`Isolation::attach`] returned 0 and before
    /// it's removed. `None`: nothing is known of it, and its pass stands for nothing.
    async fn used(&self, _name: &str) -> Option<ci_watch::Report> {
        None
    }
    /// The end of a job's output (why a preview didn't start).
    async fn logs_tail(&self, name: &str, lines: usize) -> String;
    /// Stop and remove everything made for the job of this name, prepared or running, by any
    /// node; idempotent.
    async fn remove(&self, name: &str);
    /// Stop and remove what this node made for the job, leaving what another node runs under
    /// the same name (a preview whose repo moved: its new owner may already run one).
    async fn release(&self, name: &str);
    /// What runs under this name and isn't this node's ([`Isolation::release`] leaves it), each
    /// for [`Isolation::end`]; nothing where nodes don't see each other's jobs.
    async fn others(&self, _name: &str) -> Vec<String> {
        Vec::new()
    }
    /// Stop one of [`Isolation::others`]; nothing if it has stopped.
    async fn end(&self, _id: &str) {}
    /// Remove what a previous process of this node left of one kind.
    async fn remove_leftovers(&self, kind: Kind);
    /// A data URL (Postgres, Redis) as the job's container reaches it.
    fn reach(&self, url: &str) -> String;
    /// Drop a job cache ([`Job::cache`]), all of it; nothing where caches aren't kept.
    async fn drop_cache(&self, _cache: &Cache) {}
    /// The caches it keeps outside its jobs, where they take room that's counted (Fargate: an
    /// object a repo); none where a cache is a volume of the node's, or when it can't tell.
    async fn caches(&self) -> Vec<KeptCache> {
        Vec::new()
    }
    /// Remove a kept cache ([`KeptCache::id`]): whether it went.
    async fn remove_cache(&self, _id: &str) -> bool {
        false
    }
    /// Keep what the finished job `name` (one with [`Job::keep`], which exited 0) left as the
    /// build `of`. The environment's values it ran with aren't kept: an image's are reset to its
    /// base's or blank, a bundle holds the files only. A build that isn't kept whole isn't kept;
    /// one that can't be, for what it left, is an [`Unkeepable`].
    ///
    /// Where a cache is saved from a job (Fargate), this is when: after the build's files are
    /// kept, only for a job with its repo's cache ([`Cache::repo`]), and whatever becomes of the
    /// cache the build is kept.
    async fn keep_build(&self, _name: &str, _of: &BuildRef) -> anyhow::Result<()> {
        anyhow::bail!("{} keeps no build", self.name())
    }
    /// Whether it keeps a build of `of`.
    async fn has_build(&self, _of: &BuildRef) -> bool {
        false
    }
    /// Build `b`'s Dockerfile and keep the image as the build `b.of`, as [`Isolation::keep_build`]
    /// keeps one (the same name, labels and eviction), its output going into `tail`: the build
    /// tool's exit code (0: built and kept). It runs on `b.builder`, whose BuildKit has none of
    /// this host's images, network or registry logins. The image has its kept name only once
    /// it's whole and within `b.max_bytes`. Dropping this stops the build.
    async fn build_image(&self, _b: &ImageBuild<'_>, _tail: Arc<Mutex<Tail>>) -> anyhow::Result<i32> {
        anyhow::bail!("{} builds no image", self.name())
    }
    /// Make a job's container from the build of `from` it keeps, as [`Isolation::prepare`] does
    /// but with no tree copied in (the build holds it, and what `build` made of it).
    async fn create(&self, _job: &Job, _from: &BuildRef) -> anyhow::Result<()> {
        anyhow::bail!("{} keeps no build", self.name())
    }
    /// The builds it keeps, all of them or one preview's own (never one its project's previews
    /// share: [`BuildRef::shared`]): none when it can't tell which are its.
    async fn builds(&self, _change: Option<&str>) -> Vec<KeptBuild> {
        Vec::new()
    }
    /// Remove a kept build ([`KeptBuild::id`]), unless something running still needs it there:
    /// whether it went.
    async fn remove_build(&self, _id: &str) -> bool {
        false
    }
    /// Whether a finished job's container was killed for its memory limit.
    async fn oom_killed(&self, _name: &str) -> bool {
        false
    }
    /// The network of `of`'s own (a preview, a change) its containers join, made if it isn't
    /// there, `closed` with no route out. `None` where the isolation makes none (its tasks
    /// aren't on a network they share).
    async fn network(&self, _of: &str, _closed: bool) -> anyhow::Result<Option<Network>> {
        Ok(None)
    }
    /// The network's name ([`Network::name`]) of the closed job running at `ip`, as this
    /// isolation's own records say, never as anything the job sends: how roll's egress proxy on
    /// the fleet knows whose allow-list a connection gets. `None`: no closed job of its is there.
    async fn closed_at(&self, _ip: std::net::IpAddr) -> Option<String> {
        None
    }
    /// Remove `of`'s networks ([`Isolation::network`]), once none of its containers is left.
    async fn remove_network(&self, _of: &str) {}
    /// The bytes a running container's own writable layer holds, when that's more than `max` and
    /// nothing on the node holds it to it (Docker with no quota for it): the caller stops it.
    /// `None`: within it, bounded some other way, or unknown.
    async fn over_disk(&self, _name: &str, _max: u64) -> Option<u64> {
        None
    }
    /// Run roll's browser as a job of its own, where [`Can::browser`] is [`Browser::Apart`]:
    /// `b.files` and `b.env` reach it the way a job's tree and env do (never where a request to
    /// start it is recorded), and what it left in [`BROWSE_OUT`] comes back bounded, read by the
    /// hostile tree's rules. Everything made for it is removed before this returns; a caller
    /// that gives up (a timeout) drops this and calls [`Isolation::remove`] with its name.
    async fn browse(&self, _b: &Browse) -> anyhow::Result<Browsed> {
        anyhow::bail!("{} runs no browser as a job of its own", self.name())
    }
    /// A running job's output as it comes, after its last `tail` lines: `None` where it can't be
    /// followed (the caller reads [`Isolation::logs_tail`] again instead). Dropping the receiver
    /// stops following.
    async fn follow(&self, _name: &str, _tail: usize) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
        None
    }
    /// A running job's output from `since` (an RFC 3339 stamp or Unix seconds) as it comes, each
    /// line `(stderr, "<stamp> <text>")` with its RFC 3339 stamp: `None` where it can't be
    /// followed. Dropping the receiver stops following.
    async fn follow_since(&self, _name: &str, _since: &str) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
        None
    }
}
