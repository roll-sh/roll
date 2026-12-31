//! Isolated work on Fargate (docs/cloud/README.md, "Isolated work"): every check and preview is
//! its own ECS task, a Firecracker microVM with a task role that can do nothing, in the isolated
//! security group (no way into the fleet's network; fleet nodes reach a preview on one port).
//!
//! A task is three containers, from a template task definition in the stack:
//!
//! - `fetch` (roll's small image): downloads the run's bundle (`roll_fetch`: the env and the tree
//!   from `Code::checkout`) through a presigned URL that lasts minutes, and unpacks it with the
//!   hostile-tree rules into a volume of the task's own storage. It holds no AWS credentials.
//! - `guard` (the same image): a check's deadline, or a preview's proxy on the fixed preview port
//!   that stops the task once the preview has been idle. Either way a task ends by itself if the
//!   node that started it is gone.
//! - `run`: the customer's image, starting once `fetch` succeeded, as `sh -c <run>` with the
//!   env sourced from the bundle.
//!
//! The image is the only thing a template can't take as an override, so a task definition is
//! registered per (template, image), named after both, and reused. Nothing secret goes into a
//! `RunTask` request (it shows in `DescribeTasks` and CloudTrail): the env travels in the bundle,
//! whose object is deleted when the run ends.
//!
//! A preview's `build` is kept when its service says the build stays in its tree
//! (docs/previews.md, "Build once, start fast"; [`Isolation::keep_build`]):
//!
//! - **The build's task** comes from a second copy of the preview template per image, in which
//!   `run` isn't essential (the task outlives the build's process) and `guard` reads the working
//!   directory. Its `guard` is `roll-fetch pack`: it waits on the preview port, the one port a
//!   node reaches a task on, and obeys only a line that carries the task's own token (random,
//!   made for this one task, on the guard's command line: it authorises nothing outside the
//!   task, and the build's own code, which shares the task's network, doesn't have it).
//! - **Keeping it.** Once `run` has exited 0, this node signs a PUT for a key of the build's own
//!   and sends it to the guard on that port with the token ([`roll_fetch::handoff`]). The guard
//!   packs the working directory (the files only: no env), uploads it and answers; the task ends.
//! - **A start of that revision** is the usual task whose bundle carries the env and, in place of
//!   a tree, where the build's files are (a presigned GET: in the bundle with the env, never in
//!   `RunTask`). `run` is only `run`.
//!
//! Builds are objects under [`FargateConfig::builds_prefix`],
//! `<preview>/<service>/<revision>/<when>-<random>.tgz`: the listing is the record (what it's a
//! build of, its bytes, when it was kept), a key is written once and never again, and every node
//! of the deployment starts from them.
//!
//! Both ends have to know how: this node (`ROLL_CODE_FARGATE_BUILDS=1`) and the template's
//! `fetch` image, which moves with the stack and not with deploys, so the template says so
//! itself ([`FETCH_BUILDS_LABEL`] on its `fetch` container). Builds are kept only when both do.
//!
//! A repo's package cache (docs/previews.md, "On the fleet", "The repo's package cache") is one
//! more object beside them, `repo.caches/<repo>/<when>-<random>.tgz`, and a build's task is
//! where it's read and written:
//!
//! - **Restored**: a build's bundle says where the repo's newest one is (a presigned GET, there
//!   with the env), and `fetch` unpacks it into a volume of the task's own at
//!   [`crate::isolation::CACHE_DIR`], where the build's environment points the package managers.
//! - **Saved**: once the build's files are kept, this node sends the guard a second line on the
//!   same connection, with the same token and a presigned PUT for a key of the cache's own.
//!   The newest replaces the last.
//! - **Only the repo's own code has it** ([`crate::isolation::Cache::repo`]): a build of code
//!   from outside the repo gets no cache here. Nothing in its bundle or its task speaks of one,
//!   and this node signs no URL and sends no line for one.
//!
//! The template says its `fetch` image knows how ([`FETCH_CACHES_LABEL`]), as it does of builds.
//!
//! A preview's browser (docs/previews.md, "Checks on the fleet"; [`Isolation::browse`]) is a
//! task of its own from the same copy of the preview template a build's is, with roll's browser
//! image as `run`:
//!
//! - **Its input** (the pages to take, roll's driver, the run's way into the preview) is the
//!   task's bundle: files of the working directory and the env, never in `RunTask`. The bundle's
//!   presigned GET is in `RunTask` (`fetch`'s command), so the bundle is deleted as soon as
//!   `fetch` has exited, while `run` goes on: as a preview's own task's is.
//! - **Its results** come back as a build's files do. Its guard is `roll-fetch pack` on the
//!   folder the driver writes ([`crate::isolation::BROWSE_OUT`]); once `run` has ended, this node
//!   sends it a presigned PUT for a key of the run's own under the runs' prefix, reads what was
//!   put there by the hostile tree's rules, within the run's bound, and deletes it.
//! - **It reaches nothing of the preview's from here**: a task can't reach another task's
//!   address, so the caller gives it the preview's public host and a way in through roll's proxy.
//!
//! Both ends say they can, as for builds: this node (`ROLL_CODE_FARGATE_BROWSER=1`) and the
//! preview template ([`FETCH_BROWSER_LABEL`]). Until this node has read the template once its
//! answer is [`Browser::Unknown`], never "no": a node that said "no" at its start would let go
//! of every rule a browser keeps (a required visual review) until something read the template.
//! The read is tried again, with backoff, until it's in ([`Fargate::read_template`]).
//!
//! A watched check (docs/code/proofs.md; [`Isolation::used`]) is a task from a copy of the check
//! template of its own ([`Variant::Watched`]): `fetch` writes roll's watcher beside the env,
//! `run` starts under it, and its report comes back as a browser's results do, from a folder of
//! its own. This node (`ROLL_CODE_FARGATE_WATCH=1`) and the check template ([`FETCH_WATCH_LABEL`])
//! both have to say they can; without both, or a report, the check runs as any other.
//!
//! A closed network (docs/previews.md, "Roll-only egress on the fleet"; [`Can::closed_egress`])
//! is the stack's, when it has one ([`ClosedEgress`]): a job on a network with no route out
//! runs in subnets of a VPC of their own, with no public IP, in a security group that reaches
//! only roll's egress proxy (on the nodes) and the endpoints a task needs to start, its names
//! resolved by a DNS firewall that answers only those endpoints'. Its image comes through the
//! stack's ECR pull-through cache ([`closed_image`]), its code is told the proxy
//! (`HTTPS_PROXY`), and its task carries the network's name in a tag ([`EGRESS_TAG`]) that the
//! proxy reads back from ECS by the task's address ([`Fargate::closed_at`]): the task can't
//! write its own tags, nor send from an address that isn't its own.

use crate::docker::Tail;
use crate::isolation::{BROWSE_OUT, Browse, Browsed, Browser, BuildRef, CACHE_DIR, CACHE_ENV, Cache, Can, Couldnt, Isolation, Job, Keeps, KeptBuild, KeptCache, Kind, Unkeepable, Watched};
use code_control::About;
use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use aws_sdk_ecs::types::{
    AssignPublicIp, AwsVpcConfiguration, CapacityProviderStrategyItem, Container, ContainerOverride, DesiredStatus, EphemeralStorage, MountPoint,
    NetworkConfiguration, Task, TaskDefinition, TaskOverride, TaskStopCode, Volume,
};
use object_store::aws::{AmazonS3, AmazonS3Builder};
use object_store::path::Path as ObjPath;
use object_store::signer::{Method, Signer};
use object_store::{ObjectStore, ObjectStoreExt, PutPayload, WriteMultipart};
use parking_lot::Mutex;
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tracing::{info, warn};

/// The containers of a template.
pub const FETCH: &str = "fetch";
pub const GUARD: &str = "guard";
pub const RUN: &str = "run";
/// Where `fetch` writes the env, on the `roll` volume.
pub const ENV_PATH: &str = "/roll/env";
/// How `run` starts: the env, then `sh -c <run>` (passed as `$0`).
pub const RUN_SCRIPT: &str = ". /roll/env && exec sh -c \"$0\"";
/// Where a build's `guard` packs the build's files before it uploads them, on the `roll` volume
/// (which `run` only reads).
pub const STAGE_PATH: &str = "/roll/build.tgz";
/// The `roll` volume's place in a task.
const ROLL_DIR: &str = "/roll";
/// The Docker label on a preview template's `fetch` container that says its image knows
/// `roll-fetch pack` and a bundle's `build` entry (`"1"`): set in the stack beside the image.
pub const FETCH_BUILDS_LABEL: &str = "sh.roll.fetch.builds";
/// The same for a repo's package cache (`"1"`): its `fetch` image knows a bundle's `cache` entry
/// and `--cache`, and its `pack` the handoff's second line.
pub const FETCH_CACHES_LABEL: &str = "sh.roll.fetch.caches";
/// The label that says the template's tasks can run roll's browser (`"1"`): its `fetch` image
/// hands a run's files back (`roll-fetch pack`), and its tasks can pull the browser's image.
/// rolld sees neither from a node, so the stack says so, beside the image.
pub const FETCH_BROWSER_LABEL: &str = "sh.roll.fetch.browser";
/// The label on the check template's `fetch` that says its image carries roll's watcher
/// (`fetch --watch`) and hands its report back (`"1"`).
pub const FETCH_WATCH_LABEL: &str = "sh.roll.fetch.watch";
/// Where `fetch` writes the watcher, on the `roll` volume (which `run` only reads), and the folder
/// the watcher writes its report in, a volume of the task's own.
pub const WATCH_PATH: &str = "/roll/watch";
pub const USED_DIR: &str = "/roll-used";
/// The report's name in [`USED_DIR`].
pub const USED_FILE: &str = "used";
const USED_VOLUME: &str = "roll-used";
/// How a watched check starts (its setup as `$0`, its run as `$1`, both in one as `$2`): under
/// the watcher when it's there and can run, as any check does when not.
pub const WATCH_SCRIPT: &str = ". /roll/env && if [ -x /roll/watch ]; then exec /roll/watch /roll-used/used /workspace \"$0\" \"$1\"; else exec sh -c \"$2\"; fi";
/// How long a finished check's report may take to come back. Its pass doesn't wait longer.
const USED_WITHIN: Duration = Duration::from_secs(60);
/// The group a browser's task runs in (a preview's is `roll-preview`).
pub const BROWSER_GROUP: &str = "roll-browser";
/// How long a browser's task may take to start (its image pulled, its bundle in) before its
/// process's own time begins.
pub const BROWSER_START: Duration = Duration::from_secs(300);
/// The most entries a browser's results may hold (its driver writes about thirty files).
pub const BROWSER_MAX_ENTRIES: u64 = 64;
/// The longest wait between two tries at reading the preview template.
const TEMPLATE_RETRY_MOST: Duration = Duration::from_secs(60);
/// Where a build's `guard` packs the cache before it uploads it, and where `fetch` notes what
/// the cache started with: on the `roll` volume, which `run` only reads.
pub const CACHE_STAGE_PATH: &str = "/roll/cache.tgz";
pub const CACHE_MARK_PATH: &str = "/roll/cache.restored";
/// The volume a build's task holds its cache in, added to the build's copy of the template.
const CACHE_VOLUME: &str = "roll-cache";
/// What caches are kept under, beside the builds: a name no build's key starts with
/// ([`key_part`] writes no `.` but in `x.`).
const CACHES: &str = "repo.caches";
/// What the builds a project's previews share ([`BuildRef::shared`]) are kept under, beside each
/// preview's own: `shared.builds/<project>/<key>/<service>/<revision>/…`, a name no preview's
/// key starts with, as [`CACHES`] is.
const SHARED: &str = "shared.builds";

/// The tag a closed job's task carries ([`ClosedEgress`]): its network's name, which roll's
/// egress proxy reads back from ECS by the task's address ([`Fargate::closed_at`]).
pub const EGRESS_TAG: &str = "roll:egress";
/// How long [`Fargate::closed_at`] trusts what it read of an address. An address a stopped
/// task let go of reaches another task only once that one has made its network interface and
/// pulled its image, which takes longer than this.
const CLOSED_SEEN_FOR: Duration = Duration::from_secs(10);
/// How long [`Fargate::closed_at`] waits for ECS: past it the connection gets no list.
const CLOSED_READ_WITHIN: Duration = Duration::from_secs(5);

/// Where a job on a closed network runs (docs/previews.md, "Roll-only egress on the fleet"): the
/// stack's closed subnets and security group, and roll's egress proxy, its only way out.
#[derive(Clone, Debug)]
pub struct ClosedEgress {
    pub subnets: Vec<String>,
    /// Out only to the proxy's port and the endpoints; in only from nodes on the preview port.
    pub security_group: String,
    /// What a closed job's code is told its proxy is (`HTTPS_PROXY`): `http://<node>:<port>`.
    pub proxy: String,
    /// The registry closed tasks pull from (the stack's ECR: `<account>.dkr.ecr.<region>.amazonaws.com`).
    pub mirror: String,
    /// Its pull-through cache rules: (its repositories' prefix, the registry it pulls from).
    pub registries: Vec<(String, String)>,
}

/// Whether Docker Hub goes by `registry` (it has three names).
fn hub(registry: &str) -> bool {
    matches!(registry, "docker.io" | "index.docker.io" | "registry-1.docker.io")
}

/// `image`'s registry (lowercase; Docker Hub's as `docker.io`) and its path there (Docker Hub's
/// single names under `library/`).
fn registry_of(image: &str) -> Result<(String, String), Couldnt> {
    // `[registry/]path[:tag][@digest]`: a first part that has a `.` or `:`, or is `localhost`,
    // names a registry; Docker Hub's otherwise, its single names under `library/`.
    let (registry, mut path) = match image.split_once('/') {
        Some((first, rest)) if first.contains(['.', ':']) || first == "localhost" => (first.to_ascii_lowercase(), rest.to_string()),
        Some(_) => ("docker.io".to_string(), image.to_string()),
        None => ("docker.io".to_string(), format!("library/{image}")),
    };
    if image.is_empty() || path.is_empty() {
        return Err(Couldnt::spec(About::Image, format!("{image:?} isn't an image")));
    }
    let registry = if hub(&registry) { "docker.io".to_string() } else { registry };
    if registry == "docker.io" && !path.contains('/') {
        path = format!("library/{path}");
    }
    Ok((registry, path))
}

/// Whether `registry` (a host, lowercase) is a private ECR registry: `<account>.dkr.ecr.<region>…`
/// (its FIPS name `dkr.ecr-fips` too) or `<account>.dkr-ecr.<region>.on.aws`.
fn private_ecr(registry: &str) -> bool {
    let mut parts = registry.split('.');
    let account = parts.next().unwrap_or_default();
    let (a, b) = (parts.next(), parts.next());
    !account.is_empty() && account.bytes().all(|c| c.is_ascii_digit()) && (a == Some("dkr") && b.is_some_and(|b| b.starts_with("ecr")) || a == Some("dkr-ecr"))
}

/// The image an open job's task pulls for `image`: as it is, but never one of a private ECR
/// registry (this account's own: roll's fleet image, the mirror's `roll-*` copies pulled with
/// the stack's own registry logins; or another account's that let roll's in). The task pulls
/// with roll's execution role, which reads any of the account's repositories: an image there
/// is roll's to run, never a job's to name (`mirror`: the stack's ECR, refused whatever its
/// name looks like).
pub fn open_image(mirror: Option<&str>, image: &str) -> Result<String, Couldnt> {
    let image = image.trim();
    let (registry, _) = registry_of(image)?;
    if private_ecr(&registry) || mirror.is_some_and(|m| m.eq_ignore_ascii_case(&registry)) {
        return Err(Couldnt::spec(
            About::Image,
            format!("{image} is in a private ECR registry, which a preview's task would pull as roll, not as you: use an image of a public registry (Docker Hub, ECR Public, ghcr.io, Quay)"),
        ));
    }
    Ok(image.to_string())
}

/// The image a closed job's task pulls for `image`: through the stack's ECR pull-through cache,
/// the only registry a closed task reaches. An image of that registry's own is pulled as it is;
/// one of a registry it has no rule for can't be pulled, and says so.
pub fn closed_image(c: &ClosedEgress, image: &str) -> Result<String, Couldnt> {
    let image = image.trim();
    let (registry, path) = registry_of(image)?;
    // The mirror's own images: only those its pull-through rules made, never another of this
    // account's repositories.
    if registry == c.mirror.to_ascii_lowercase() {
        return match c.registries.iter().any(|(prefix, _)| path.strip_prefix(prefix.as_str()).is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)) {
            true => Ok(image.to_string()),
            false => Err(Couldnt::spec(About::Image, format!("{image} is in roll's mirror outside what it mirrors, and a preview whose code is held to roll's products pulls only the mirror's copies of other registries' images"))),
        };
    }
    let same = |up: &str| {
        let up = up.to_ascii_lowercase();
        up == registry || (registry == "docker.io" && hub(&up))
    };
    match c.registries.iter().find(|(_, up)| same(up)) {
        Some((prefix, _)) => Ok(format!("{}/{prefix}/{path}", c.mirror)),
        None => {
            let have: Vec<&str> = c.registries.iter().map(|(_, up)| up.as_str()).collect();
            Err(Couldnt::spec(
                About::Image,
                format!("{image} is on {registry}, and a preview whose code is held to roll's products pulls its images through roll's mirror only, which has {}", if have.is_empty() { "no registry".to_string() } else { have.join(", ") }),
            ))
        }
    }
}

/// Keys for an endpoint of its own (tests, MinIO). `Debug` doesn't show them.
#[derive(Clone)]
pub struct Credentials {
    pub access_key: String,
    pub secret_key: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials(…)")
    }
}

/// Pages of a run's log read at most (`Fargate::log_into`).
const MAX_LOG_PAGES: usize = 1000;

#[derive(Clone, Debug)]
pub struct FargateConfig {
    /// The ECS cluster (name or ARN).
    pub cluster: String,
    pub subnets: Vec<String>,
    /// The isolated security group: egress to the internet, ingress only from fleet nodes on
    /// `preview_port`.
    pub security_group: String,
    /// Template task definitions (family or ARN).
    pub check_task: String,
    pub preview_task: String,
    pub sandbox_task: Option<String>,
    /// Give tasks a public IP: their only way out in subnets without a NAT gateway.
    pub public_ip: bool,
    /// Checks on Fargate Spot (one that's interrupted runs again on demand).
    pub spot: bool,
    /// The port a preview task's guard listens on, which nodes connect to.
    pub preview_port: u16,
    /// Where bundles go: `s3://<bucket>/<prefix><run>-<random>.tgz`, deleted when the run ends.
    pub bucket: String,
    pub prefix: String,
    pub region: Option<String>,
    /// ECS and CloudWatch Logs at another address (tests).
    pub endpoint: Option<String>,
    /// S3 at another address (tests, MinIO).
    pub s3_endpoint: Option<String>,
    /// Keys for those endpoints; otherwise the usual AWS chain (the node's task role).
    pub credentials: Option<Credentials>,
    /// Where bundles are packed before they're uploaded.
    pub scratch: PathBuf,
    /// How often a starting or running task is looked at.
    pub poll: Duration,
    /// How long a bundle's presigned URL works.
    pub url_expiry: Duration,
    pub limits: roll_fetch::Limits,
    /// Whether this node keeps a preview's `build` ([`Isolation::keeps_builds`];
    /// `ROLL_CODE_FARGATE_BUILDS=1`). The preview template has to say its `fetch` image can too
    /// ([`FETCH_BUILDS_LABEL`]): builds are kept only when both do.
    pub keeps_builds: bool,
    /// Where kept builds go: `s3://<bucket>/<builds_prefix><preview>/<service>/<revision>/…`.
    /// Never under [`FargateConfig::prefix`] (the bucket expires that in a day).
    pub builds_prefix: String,
    /// The most a build's files may hold, unpacked: a build that leaves more isn't kept, and its
    /// start fails saying so.
    pub build_max_bytes: u64,
    /// The most a repo's package cache may hold, unpacked: a build that leaves more saves none,
    /// and is kept all the same. 0: no cache is restored or saved.
    pub cache_max_bytes: u64,
    /// Whether this node runs a preview's browser as a task of its own ([`Isolation::browse`];
    /// `ROLL_CODE_FARGATE_BROWSER=1`). The preview template has to say its tasks can too
    /// ([`FETCH_BROWSER_LABEL`]): a browser runs only when both do.
    pub browser: bool,
    /// Whether this node records what trusted checks use ([`Isolation::used`];
    /// `ROLL_CODE_FARGATE_WATCH=1`). The check template has to say its `fetch` image can too
    /// ([`FETCH_WATCH_LABEL`]).
    pub watch: bool,
    /// Where a job on a closed network runs, when the stack has one (`PreviewsClosedEgress`):
    /// [`Can::closed_egress`] says yes only then.
    pub closed: Option<ClosedEgress>,
}

/// What `ROLL_PREVIEWS_BUILD_MAX_GB` is without one, and at most: a task's 20 GiB of storage
/// holds the image, the files and their bundle.
pub const BUILD_MAX_GB: u64 = 4;
pub const BUILD_MAX_GB_MOST: u64 = 6;
/// What `ROLL_PREVIEWS_CACHE_MAX_GB` is without one, and at most (0: no cache): the same
/// storage holds the cache beside the build's files, and its bundle on the way in and out.
pub const CACHE_MAX_GB: u64 = 2;
pub const CACHE_MAX_GB_MOST: u64 = 4;

impl FargateConfig {
    /// `None` unless `ROLL_CODE_RUNNER=fargate` (`docker`, the default, runs everything on this
    /// host). Settings (docs/cloud/README.md, "Node settings"): `ROLL_CODE_FARGATE_CLUSTER`,
    /// `_SUBNETS` (comma separated), `_SECURITY_GROUP`, `_CHECK_TASK`, `_PREVIEW_TASK`,
    /// `_SANDBOX_TASK`, `_PUBLIC_IP` (`1`), `_SPOT` (`1`), `_PREVIEW_PORT` (9970), `_BUCKET`
    /// (default `ROLL_S3_BUCKET`), `_PREFIX` (`code/runs/`), `_BUILDS` (`1`: keep previews' builds),
    /// `_BUILDS_PREFIX` (`code/builds/`), `ROLL_PREVIEWS_BUILD_MAX_GB` (4, at most 6),
    /// `ROLL_PREVIEWS_CACHE_MAX_GB` (2, at most 4; 0: no package cache), `_BROWSER` (`1`: a
    /// preview's browser as a task of its own), `_WATCH` (`1`: record what trusted checks use), `AWS_REGION`, and a closed network's
    /// (docs/previews.md, "Roll-only egress on the fleet"): `_CLOSED_SUBNETS`,
    /// `_CLOSED_SECURITY_GROUP`, `_CLOSED_MIRROR` and `_CLOSED_REGISTRIES`
    /// (`<prefix>=<registry>,…`), all or none, and `_CLOSED_PROXY`, else this node's own
    /// (`ROLL_ADVERTISE_URL`'s host and `ROLL_PREVIEWS_EGRESS`'s port).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>, scratch: PathBuf) -> anyhow::Result<Option<FargateConfig>> {
        match get("ROLL_CODE_RUNNER").as_deref().map(str::trim) {
            None | Some("") | Some("docker") => return Ok(None),
            Some("fargate") => {}
            Some(other) => bail!("ROLL_CODE_RUNNER is docker or fargate, not {other}"),
        }
        let need = |k: &str| get(k).filter(|v| !v.trim().is_empty()).ok_or_else(|| anyhow!("ROLL_CODE_RUNNER=fargate needs {k}"));
        let flag = |k: &str| get(k).is_some_and(|v| v == "1" || v == "true");
        let subnets: Vec<String> = need("ROLL_CODE_FARGATE_SUBNETS")?.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        let bucket = get("ROLL_CODE_FARGATE_BUCKET").or_else(|| get("ROLL_S3_BUCKET")).ok_or_else(|| anyhow!("ROLL_CODE_RUNNER=fargate needs ROLL_S3_BUCKET"))?;
        let preview_port = match get("ROLL_CODE_FARGATE_PREVIEW_PORT") {
            Some(p) => p.parse().map_err(|_| anyhow!("ROLL_CODE_FARGATE_PREVIEW_PORT is a port"))?,
            None => 9970,
        };
        let mut prefix = get("ROLL_CODE_FARGATE_PREFIX").unwrap_or_else(|| "code/runs/".into());
        if !prefix.is_empty() && !prefix.ends_with('/') {
            prefix.push('/');
        }
        let builds_prefix = get("ROLL_CODE_FARGATE_BUILDS_PREFIX").filter(|v| !v.trim().is_empty()).unwrap_or_else(|| "code/builds/".into());
        let mut builds_prefix = builds_prefix.trim_start_matches('/').to_string();
        if !builds_prefix.ends_with('/') {
            builds_prefix.push('/');
        }
        if !prefix.is_empty() && (builds_prefix.starts_with(&prefix) || prefix.starts_with(&builds_prefix)) {
            bail!("ROLL_CODE_FARGATE_BUILDS_PREFIX ({builds_prefix}) and ROLL_CODE_FARGATE_PREFIX ({prefix}) can't hold each other: runs' bundles expire, builds are kept");
        }
        let build_max_gb = match get("ROLL_PREVIEWS_BUILD_MAX_GB").filter(|v| !v.trim().is_empty()) {
            Some(v) => v.trim().parse::<u64>().ok().filter(|n| (1..=BUILD_MAX_GB_MOST).contains(n)).ok_or_else(|| anyhow!("ROLL_PREVIEWS_BUILD_MAX_GB is 1 to {BUILD_MAX_GB_MOST}"))?,
            None => BUILD_MAX_GB,
        };
        let cache_max_gb = match get("ROLL_PREVIEWS_CACHE_MAX_GB").filter(|v| !v.trim().is_empty()) {
            Some(v) => v.trim().parse::<u64>().ok().filter(|n| *n <= CACHE_MAX_GB_MOST).ok_or_else(|| anyhow!("ROLL_PREVIEWS_CACHE_MAX_GB is 0 to {CACHE_MAX_GB_MOST}"))?,
            None => CACHE_MAX_GB,
        };
        let closed = closed_from(&get)?;
        Ok(Some(FargateConfig {
            cluster: need("ROLL_CODE_FARGATE_CLUSTER")?,
            subnets,
            security_group: need("ROLL_CODE_FARGATE_SECURITY_GROUP")?,
            check_task: need("ROLL_CODE_FARGATE_CHECK_TASK")?,
            preview_task: need("ROLL_CODE_FARGATE_PREVIEW_TASK")?,
            sandbox_task: get("ROLL_CODE_FARGATE_SANDBOX_TASK").filter(|v| !v.trim().is_empty()),
            public_ip: flag("ROLL_CODE_FARGATE_PUBLIC_IP"),
            spot: flag("ROLL_CODE_FARGATE_SPOT"),
            preview_port,
            bucket,
            prefix,
            region: get("AWS_REGION").or_else(|| get("AWS_DEFAULT_REGION")),
            endpoint: None,
            s3_endpoint: None,
            credentials: None,
            scratch,
            poll: Duration::from_secs(2),
            url_expiry: Duration::from_secs(15 * 60),
            limits: roll_fetch::Limits::default(),
            keeps_builds: flag("ROLL_CODE_FARGATE_BUILDS"),
            builds_prefix,
            build_max_bytes: build_max_gb << 30,
            cache_max_bytes: cache_max_gb << 30,
            browser: flag("ROLL_CODE_FARGATE_BROWSER"),
            watch: flag("ROLL_CODE_FARGATE_WATCH"),
            closed,
        }))
    }
}

/// A closed network's settings ([`FargateConfig::from_lookup`]): none without its subnets, and
/// an error for a half-set one (it would answer that a network closes where none does).
fn closed_from(get: &impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<ClosedEgress>> {
    let val = |k: &str| get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let Some(subnets) = val("ROLL_CODE_FARGATE_CLOSED_SUBNETS") else {
        if let Some(k) = ["ROLL_CODE_FARGATE_CLOSED_SECURITY_GROUP", "ROLL_CODE_FARGATE_CLOSED_MIRROR", "ROLL_CODE_FARGATE_CLOSED_PROXY"].into_iter().find(|k| val(k).is_some()) {
            bail!("{k} is set without ROLL_CODE_FARGATE_CLOSED_SUBNETS");
        }
        return Ok(None);
    };
    let need = |k: &str| val(k).ok_or_else(|| anyhow!("ROLL_CODE_FARGATE_CLOSED_SUBNETS needs {k}"));
    let subnets: Vec<String> = subnets.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let proxy = match val("ROLL_CODE_FARGATE_CLOSED_PROXY") {
        Some(p) => p,
        None => {
            // `http://<host>:<port>[/…]`: its host.
            let host = val("ROLL_ADVERTISE_URL").and_then(|u| {
                let authority = u.split_once("://").map_or(u.as_str(), |(_, rest)| rest).split('/').next()?.to_string();
                let host = match authority.strip_prefix('[') {
                    Some(v6) => format!("[{}]", v6.split(']').next()?),
                    None => authority.rsplit_once(':').map_or(authority.as_str(), |(h, _)| h).to_string(),
                };
                (!host.is_empty()).then_some(host)
            });
            let port = val("ROLL_PREVIEWS_EGRESS").and_then(|a| a.parse::<SocketAddr>().ok()).map(|a| a.port());
            match (host, port) {
                (Some(h), Some(p)) => format!("http://{h}:{p}"),
                _ => bail!("ROLL_CODE_FARGATE_CLOSED_SUBNETS needs ROLL_CODE_FARGATE_CLOSED_PROXY, or ROLL_ADVERTISE_URL and ROLL_PREVIEWS_EGRESS (this node's proxy)"),
            }
        }
    };
    let registries = need("ROLL_CODE_FARGATE_CLOSED_REGISTRIES")?
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|r| r.split_once('=').map(|(p, up)| (p.trim().to_string(), up.trim().to_string())).filter(|(p, up)| !p.is_empty() && !up.is_empty()).ok_or_else(|| anyhow!("ROLL_CODE_FARGATE_CLOSED_REGISTRIES: {r:?} isn't <prefix>=<registry>")))
        .collect::<anyhow::Result<_>>()?;
    Ok(Some(ClosedEgress { subnets, security_group: need("ROLL_CODE_FARGATE_CLOSED_SECURITY_GROUP")?, proxy, mirror: need("ROLL_CODE_FARGATE_CLOSED_MIRROR")?.trim_end_matches('/').to_string(), registries }))
}

/// The smallest Fargate size with at least `cpus` and `memory_mb`: (CPU units, MiB).
pub fn fargate_size(cpus: f64, memory_mb: u32) -> (u32, u32) {
    // (CPU units, smallest memory, largest, step), from the Fargate task size table.
    const SIZES: [(u32, u32, u32, u32); 7] = [
        (256, 512, 2048, 512),
        (512, 1024, 4096, 1024),
        (1024, 2048, 8192, 1024),
        (2048, 4096, 16384, 1024),
        (4096, 8192, 30720, 1024),
        (8192, 16384, 61440, 4096),
        (16384, 32768, 122880, 8192),
    ];
    let want = (cpus.max(0.0) * 1024.0).ceil() as u32;
    for (cpu, lo, hi, step) in SIZES {
        if cpu < want || memory_mb > hi {
            continue;
        }
        let mem = if memory_mb <= lo { lo } else { lo + (memory_mb - lo).div_ceil(step) * step };
        return (cpu, mem.min(hi));
    }
    (16384, 122880)
}

/// A template task definition and where its containers log.
struct Template {
    def: TaskDefinition,
    arn: String,
    fetched: Instant,
}

impl Template {
    /// The CloudWatch log group and stream of `container` in task `task_arn`.
    fn stream(&self, container: &str, task_arn: &str) -> Option<(String, String)> {
        let c = self.def.container_definitions().iter().find(|c| c.name() == Some(container))?;
        let opts = c.log_configuration()?.options()?;
        let group = opts.get("awslogs-group")?.clone();
        let prefix = opts.get("awslogs-stream-prefix")?;
        let id = task_arn.rsplit('/').next()?;
        Some((group, format!("{prefix}/{container}/{id}")))
    }

    /// Whether its `fetch` container carries `label` (`"1"`): what its image can do.
    fn says(&self, label: &str) -> bool {
        let fetch = self.def.container_definitions().iter().find(|c| c.name() == Some(FETCH));
        fetch.and_then(|c| c.docker_labels()).and_then(|l| l.get(label)).is_some_and(|v| v == "1")
    }
}

/// A job made ready by `prepare`: its bundle is uploaded.
#[derive(Clone)]
struct Prepared {
    kind: Kind,
    /// Its own, even for a preview whose name a previous owner used too.
    bundle: String,
    template: Arc<Template>,
    task_def: String,
    run: String,
    cpu: u32,
    memory: u32,
    deadline: Duration,
    /// A build whose files may be kept: its task waits for [`Isolation::keep_build`].
    keep: bool,
    /// A check whose use is recorded: its task waits for [`Isolation::used`].
    watch: Option<Watched>,
    /// The kept build its tree comes from (its object's key), instead of the bundle.
    files: Option<ObjPath>,
    /// The repo whose package cache a build's task has: restored into it, and saved from it.
    /// None for any other task, and for a build of code from outside the repo.
    cache: Option<String>,
    /// The closed network it's on ([`ClosedEgress`]): its name, which its task's tag carries.
    closed: Option<String>,
}

/// A task this node started for a job.
#[derive(Clone)]
struct Started {
    arn: String,
    bundle: String,
    template: Arc<Template>,
    /// The last look, for `running`.
    seen: Option<(Instant, bool)>,
    /// A build's task ([`Prepared::keep`]): the token its guard obeys, and its process's exit
    /// code once it has one.
    build: Option<(String, Option<i32>)>,
    /// The repo whose package cache its guard saves once the build is kept ([`Prepared::cache`]).
    cache: Option<String>,
    /// A watched check's task: the token its guard obeys, and where a node reaches it.
    watched: Option<(String, Option<SocketAddr>)>,
    /// A browser's or a watched check's task: where its results are put, which goes with its
    /// bundle.
    out: Option<ObjPath>,
    /// A closed job's task ([`Prepared::closed`]): its network's name, and its address and when
    /// it was last read RUNNING at it ([`Fargate::closed_at`]).
    closed: Option<(String, Option<(IpAddr, Instant)>)>,
}

/// Which copy of a template a job runs from.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Variant {
    /// The template with the job's image.
    Run,
    /// A preview's `build`: `run` isn't essential and `guard` mounts what `fetch` does (the
    /// working directory read only), so the guard can pack what the build left. A volume more
    /// is the repo's package cache, there for `fetch` to fill, `run` to use and `guard` to pack.
    /// A preview's browser runs from the same copy (with roll's browser image): its guard packs
    /// what the driver left, and it's told of no cache.
    Build,
    /// A watched check: `run` isn't essential, and one volume more holds the watcher's report,
    /// there for `fetch` to open, `run` to write and `guard` to hand back.
    Watched,
}

impl Variant {
    /// What tells its copies' family apart; changed whenever what the copy differs by does, so
    /// a family registered by an older rolld is never taken for the new one.
    fn tag(self) -> &'static str {
        match self {
            Variant::Run => "",
            Variant::Build => "\nbuild-2",
            Variant::Watched => "\nwatch-1",
        }
    }
}

/// A part of a build's key: the value itself when it's only letters, digits, `_` and `-`, else
/// `x.` and its bytes in hex. Never empty, never a path of its own, and read back exactly.
fn key_part(v: &str) -> String {
    if !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') { v.to_string() } else { format!("x.{}", hex::encode(v)) }
}

fn key_value(part: &str) -> Option<String> {
    match part.strip_prefix("x.") {
        Some(h) => String::from_utf8(hex::decode(h).ok()?).ok(),
        None => Some(part.to_string()),
    }
}

/// The build a key under the builds' prefix is of, and its file's name: a preview's own
/// (`<preview>/<service>/<revision>/<file>`) or one its project's previews share
/// ([`SHARED`]). None for anything else kept there (a repo's cache, a key of no such shape).
fn build_of_key(rest: &str) -> Option<(BuildRef, &str)> {
    let parts: Vec<&str> = rest.split('/').collect();
    match parts[..] {
        [SHARED, project, key, service, revision, file] => Some((BuildRef { change: key_value(project)?, service: key_value(service)?, revision: key_value(revision)?, shared: Some(key_value(key)?) }, file)),
        [change, service, revision, file] if change != SHARED && change != CACHES => Some((BuildRef { change: key_value(change)?, service: key_value(service)?, revision: key_value(revision)?, shared: None }, file)),
        _ => None,
    }
}

/// What a task launch needs (checks, previews and sandboxes).
pub(crate) struct Launch<'a> {
    pub name: &'a str,
    pub group: &'a str,
    pub task_def: &'a str,
    pub spot: bool,
    pub cpu: u32,
    pub memory: u32,
    pub disk_gib: Option<i32>,
    pub containers: Vec<ContainerOverride>,
    /// On a closed network ([`ClosedEgress`]), its name: the closed subnets and group, no
    /// public IP, and the name in the task's [`EGRESS_TAG`].
    pub closed: Option<&'a str>,
}

pub struct Fargate {
    pub(crate) cfg: FargateConfig,
    pub(crate) ecs: aws_sdk_ecs::Client,
    logs: aws_sdk_cloudwatchlogs::Client,
    s3: AmazonS3,
    templates: tokio::sync::Mutex<HashMap<String, Arc<Template>>>,
    /// Task definitions registered for (template ARN, image, variant).
    /// Held while one is registered, so runs of a new image at once register it once.
    derived: tokio::sync::Mutex<HashMap<(String, String, Variant), String>>,
    prepared: Mutex<HashMap<String, Prepared>>,
    started: Mutex<HashMap<String, Started>>,
    /// Whether the preview template, as last read, says its `fetch` image keeps builds.
    template_builds: std::sync::atomic::AtomicBool,
    /// And whether it says it restores and saves a repo's package cache.
    template_caches: std::sync::atomic::AtomicBool,
    /// And whether it says its tasks can run roll's browser.
    template_browser: std::sync::atomic::AtomicBool,
    /// Whether the preview template has been read at all: until then what it says isn't known.
    template_read: std::sync::atomic::AtomicBool,
    /// Closed tasks other than this process's by address, as last read from ECS
    /// ([`Fargate::closed_at`]): the task's ARN and network's name (none: no closed task there),
    /// and when it was read.
    closed_seen: Mutex<HashMap<IpAddr, (Option<ClosedTask>, Instant)>>,
    /// Held by the one reading ECS for [`Fargate::closed_at`]: an address it already knows
    /// never waits for it.
    closed_reading: tokio::sync::Mutex<()>,
}

/// A connection to a build's guard, a line at a time.
type Guard = tokio::io::BufReader<tokio::net::TcpStream>;

/// How long a template is used before it's read again (a stack update changes it).
const TEMPLATE_TTL: Duration = Duration::from_secs(600);
/// Bundles up to this size go up in one PUT.
const SINGLE_PUT: u64 = 64 << 20;

pub fn container_override(name: &str, command: Vec<String>) -> ContainerOverride {
    ContainerOverride::builder().name(name).set_command(Some(command)).build()
}

fn container<'a>(t: &'a Task, name: &str) -> Option<&'a Container> {
    t.containers().iter().find(|c| c.name() == Some(name))
}

/// Why a task stopped before its check's process started, and whose that is: the run
/// container's image refused by its registry (ECS's `CannotPullContainerError` with Docker's
/// refusal, [`crate::docker::image_refused`]) is the table's `image`; anything else (the fetch, the
/// guard, capacity, the network, a registry erroring) is roll's.
pub fn never_ran(t: &Task) -> Couldnt {
    let why = format!("the task stopped before the check ran: {}", stopped_reason(t));
    let pull = container(t, RUN).and_then(Container::reason).and_then(|r| r.strip_prefix("CannotPullContainerError: "));
    match pull {
        Some(r) if crate::docker::image_refused(r) || ecs_image_refused(r) => Couldnt::spec(About::Image, why),
        _ => Couldnt::roll(why),
    }
}

/// ECS's own words for a registry refusing an image (beyond Docker's): ECR's and containerd's.
/// Each phrase holds a space, which no image reference can.
fn ecs_image_refused(reason: &str) -> bool {
    reason.ends_with(": not found") || reason.contains(": 403 Forbidden") || reason.contains(": 401 Unauthorized") || reason.contains("pull access denied")
}

/// The largest task Fargate runs: 16 vCPU, 120 GiB.
const MAX_CPU: u32 = 16384;
const MAX_MEMORY_MB: u32 = 122880;

/// Why a stopped task stopped, in a line.
fn stopped_reason(t: &Task) -> String {
    let mut why = t.stopped_reason().unwrap_or("it stopped").to_string();
    for c in t.containers() {
        if let Some(r) = c.reason() {
            why.push_str(&format!("; {}: {r}", c.name().unwrap_or("?")));
        }
    }
    why
}

impl Fargate {
    pub async fn new(mut cfg: FargateConfig) -> anyhow::Result<Arc<Fargate>> {
        // An object's key starts with no slash: a prefix written with one would match nothing.
        cfg.builds_prefix = cfg.builds_prefix.trim_start_matches('/').to_string();
        std::fs::create_dir_all(&cfg.scratch).with_context(|| format!("creating {}", cfg.scratch.display()))?;
        let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .retry_config(aws_config::retry::RetryConfig::standard().with_max_attempts(3))
            .timeout_config(aws_config::timeout::TimeoutConfig::builder().operation_timeout(Duration::from_secs(30)).connect_timeout(Duration::from_secs(5)).build());
        let region = cfg.region.clone().or_else(|| cfg.endpoint.as_ref().map(|_| "us-east-1".to_string()));
        if let Some(r) = &region {
            loader = loader.region(aws_config::Region::new(r.clone()));
        }
        if let Some(e) = &cfg.endpoint {
            loader = loader.endpoint_url(e);
        }
        if let Some(c) = &cfg.credentials {
            loader = loader.credentials_provider(aws_sdk_ecs::config::Credentials::new(&c.access_key, &c.secret_key, None, None, "roll"));
        }
        let sdk = loader.load().await;
        let mut b = AmazonS3Builder::from_env().with_bucket_name(&cfg.bucket);
        if let Some(r) = &region {
            b = b.with_region(r);
        }
        if let Some(e) = &cfg.s3_endpoint {
            b = b.with_endpoint(e).with_allow_http(e.starts_with("http://"));
        }
        if let Some(c) = &cfg.credentials {
            b = b.with_access_key_id(&c.access_key).with_secret_access_key(&c.secret_key);
        }
        let s3 = b.build().context("the bundle bucket")?;
        let f = Arc::new(Fargate {
            ecs: aws_sdk_ecs::Client::new(&sdk),
            logs: aws_sdk_cloudwatchlogs::Client::new(&sdk),
            s3,
            cfg,
            templates: tokio::sync::Mutex::default(),
            derived: tokio::sync::Mutex::default(),
            prepared: Mutex::default(),
            started: Mutex::default(),
            template_builds: Default::default(),
            template_caches: Default::default(),
            template_browser: Default::default(),
            template_read: Default::default(),
            closed_seen: Default::default(),
            closed_reading: Default::default(),
        });
        // What the preview template says of its `fetch` image, before the first start asks. One
        // that can't be read yet keeps no build until it can (every later read says again).
        if (f.cfg.keeps_builds || f.cfg.browser)
            && let Err(e) = f.template(&f.cfg.preview_task).await
        {
            warn!(error = %format!("{e:#}"), "reading the preview template; builds aren't kept until it's read, and whether a browser runs isn't known");
        }
        // A node told to run a browser keeps the template's word known (a failed read is no
        // answer, and nothing else reads it where no preview starts).
        if f.cfg.browser {
            tokio::spawn(Self::read_template(Arc::downgrade(&f)));
        }
        Ok(f)
    }

    /// Keep what the preview template says known to a node that's told to run a browser: read
    /// it until it's read, waiting longer after each failure (from the poll's time to
    /// [`TEMPLATE_RETRY_MOST`]), and then again whenever it's due ([`TEMPLATE_TTL`]), so a label
    /// a stack update adds after this node read the template is seen without a preview having
    /// to start here. A later read that fails leaves the last answer.
    async fn read_template(this: std::sync::Weak<Fargate>) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(poll) = this.upgrade().map(|f| f.cfg.poll) else { return };
        let mut wait = poll;
        loop {
            let Some(f) = this.upgrade() else { return };
            let read = f.template_read.load(Relaxed);
            drop(f);
            tokio::time::sleep(if read { TEMPLATE_TTL + poll } else { wait }).await;
            let Some(f) = this.upgrade() else { return };
            match f.template(&f.cfg.preview_task).await {
                Ok(_) if !read => info!("read the preview template"),
                Ok(_) => {}
                Err(e) => warn!(error = %format!("{e:#}"), "reading the preview template again"),
            }
            wait = if f.template_read.load(Relaxed) { poll } else { (wait * 2).min(TEMPLATE_RETRY_MOST) };
        }
    }

    async fn template(&self, family: &str) -> anyhow::Result<Arc<Template>> {
        let mut cache = self.templates.lock().await;
        if let Some(t) = cache.get(family).filter(|t| t.fetched.elapsed() < TEMPLATE_TTL) {
            return Ok(t.clone());
        }
        let out = self.ecs.describe_task_definition().task_definition(family).send().await.with_context(|| format!("reading task definition {family}"))?;
        let def = out.task_definition.with_context(|| format!("task definition {family} not found"))?;
        let arn = def.task_definition_arn().unwrap_or(family).to_string();
        let t = Arc::new(Template { def, arn, fetched: Instant::now() });
        if family == self.cfg.preview_task {
            self.template_builds.store(t.says(FETCH_BUILDS_LABEL), std::sync::atomic::Ordering::Relaxed);
            self.template_caches.store(t.says(FETCH_CACHES_LABEL), std::sync::atomic::Ordering::Relaxed);
            self.template_browser.store(t.says(FETCH_BROWSER_LABEL), std::sync::atomic::Ordering::Relaxed);
            self.template_read.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        cache.insert(family.to_string(), t.clone());
        Ok(t)
    }

    /// The task definition for `image` from template `t`: registered once, then reused.
    async fn task_def(&self, t: &Template, image: &str, variant: Variant) -> anyhow::Result<String> {
        let key = (t.arn.clone(), image.to_string(), variant);
        let mut derived = self.derived.lock().await;
        if let Some(arn) = derived.get(&key) {
            return Ok(arn.clone());
        }
        let base = t.def.family().context("the template has no family")?;
        let hash = hex::encode(Sha256::digest(format!("{}\n{image}{}", t.arn, variant.tag())));
        let family = format!("{base}-{}", &hash[..16]);
        // Registered by this node before, or by another: same template, same image.
        let found = match self.ecs.describe_task_definition().task_definition(&family).send().await {
            Ok(out) => out
                .task_definition
                .filter(|d| d.container_definitions().iter().any(|c| c.name() == Some(RUN) && c.image() == Some(image)))
                .and_then(|d| d.task_definition_arn),
            Err(_) => None,
        };
        let arn = match found {
            Some(arn) => arn,
            None => {
                let mut containers = t.def.container_definitions().to_vec();
                let run = containers.iter_mut().find(|c| c.name() == Some(RUN)).with_context(|| format!("the template has no {RUN:?} container"))?;
                run.image = Some(image.to_string());
                let mut volumes = t.def.volumes().to_vec();
                // The volume more a copy has: the repo's package cache, which `fetch` fills and
                // the build's package managers are pointed into; or where the watcher reports.
                let more = match variant {
                    Variant::Run => None,
                    Variant::Build => Some((CACHE_VOLUME, CACHE_DIR)),
                    Variant::Watched => Some((USED_VOLUME, USED_DIR)),
                };
                if let Some((volume, dir)) = more {
                    run.essential = Some(false);
                    let more = MountPoint::builder().source_volume(volume).container_path(dir).read_only(false).build();
                    run.mount_points.get_or_insert_default().push(more.clone());
                    if !volumes.iter().any(|v| v.name() == Some(volume)) {
                        volumes.push(Volume::builder().name(volume).build());
                    }
                    let fetch = containers.iter_mut().find(|c| c.name() == Some(FETCH)).with_context(|| format!("the template has no {FETCH:?} container"))?;
                    fetch.mount_points.get_or_insert_default().push(more);
                    // What `fetch` wrote, for the guard to pack: the working directory and the
                    // volume more as they are (read only), and the `roll` volume to stage a bundle on.
                    let mounts: Vec<_> = containers.iter().find(|c| c.name() == Some(FETCH)).map(|c| c.mount_points().to_vec()).unwrap_or_default();
                    let mounts = mounts.into_iter().map(|mut m| {
                        m.read_only = Some(m.container_path() != Some(ROLL_DIR));
                        m
                    });
                    let guard = containers.iter_mut().find(|c| c.name() == Some(GUARD)).with_context(|| format!("the template has no {GUARD:?} container"))?;
                    guard.mount_points = Some(mounts.collect());
                }
                let d = &t.def;
                let out = self
                    .ecs
                    .register_task_definition()
                    .family(&family)
                    .set_task_role_arn(d.task_role_arn().map(str::to_string))
                    .set_execution_role_arn(d.execution_role_arn().map(str::to_string))
                    .set_network_mode(d.network_mode().cloned())
                    .set_container_definitions(Some(containers))
                    .set_volumes(Some(volumes))
                    .set_requires_compatibilities(Some(d.requires_compatibilities().to_vec()))
                    .set_cpu(d.cpu().map(str::to_string))
                    .set_memory(d.memory().map(str::to_string))
                    .set_runtime_platform(d.runtime_platform().cloned())
                    .set_ephemeral_storage(d.ephemeral_storage().cloned())
                    .send()
                    .await
                    .with_context(|| format!("registering a task definition for {image}"))?;
                let arn = out.task_definition.and_then(|d| d.task_definition_arn).context("RegisterTaskDefinition returned no ARN")?;
                info!(%family, %image, "registered a task definition for isolated work");
                arn
            }
        };
        derived.insert(key, arn.clone());
        Ok(arn)
    }

    pub(crate) fn s3(&self) -> &AmazonS3 {
        &self.s3
    }

    fn key(&self, bundle: &str) -> ObjPath {
        ObjPath::from(format!("{}{bundle}.tgz", self.cfg.prefix))
    }

    /// Pack `env` and `tree` as bundle `bundle` and upload it; with `cache`, the bundle says
    /// where the repo's package cache is (a build's).
    pub(crate) async fn upload(&self, bundle: &str, env: BTreeMap<String, String>, tree: Option<&Path>, cache: Option<roll_fetch::CacheFiles>) -> anyhow::Result<()> {
        let file = self.cfg.scratch.join(format!("{bundle}.tgz"));
        let (f, tree, limits) = (file.clone(), tree.map(Path::to_path_buf), self.cfg.limits);
        let packed = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let out = std::io::BufWriter::new(std::fs::File::create(&f)?);
            roll_fetch::pack_with_cache(out, &env, tree.as_deref(), limits, cache.as_ref())
        })
        .await?;
        let up = match packed {
            Ok(()) => self.put_file(bundle, &file).await,
            Err(e) => Err(e),
        };
        let _ = tokio::fs::remove_file(&file).await;
        up
    }

    /// Upload bundle `bundle` for a start whose tree is a kept build's: `env`, and where the
    /// build's files are.
    async fn upload_from_build(&self, bundle: &str, env: BTreeMap<String, String>, from: roll_fetch::BuildFiles) -> anyhow::Result<()> {
        let mut packed = Vec::new();
        roll_fetch::pack_from_build(&mut packed, &env, &from)?;
        self.s3.put(&self.key(bundle), PutPayload::from(packed)).await.context("uploading the bundle")?;
        Ok(())
    }

    async fn put_file(&self, bundle: &str, file: &Path) -> anyhow::Result<()> {
        let key = self.key(bundle);
        let size = tokio::fs::metadata(file).await?.len();
        if size <= SINGLE_PUT {
            let data = tokio::fs::read(file).await?;
            self.s3.put(&key, PutPayload::from(data)).await.context("uploading the bundle")?;
            return Ok(());
        }
        let mut writer = WriteMultipart::new_with_chunk_size(self.s3.put_multipart(&key).await?, 8 << 20);
        let mut f = tokio::fs::File::open(file).await?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            writer.wait_for_capacity(4).await?;
            writer.write(&buf[..n]);
        }
        writer.finish().await.context("uploading the bundle")?;
        Ok(())
    }

    /// A URL `fetch` can GET the bundle with for `url_expiry`.
    pub(crate) async fn bundle_url(&self, bundle: &str) -> anyhow::Result<String> {
        Ok(self.s3.signed_url(Method::GET, &self.key(bundle), self.cfg.url_expiry).await.context("signing the bundle's URL")?.to_string())
    }

    pub(crate) async fn delete_bundle(&self, bundle: &str) {
        match self.s3.delete(&self.key(bundle)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
            Err(e) => warn!(bundle, error = %e, "deleting a run's bundle"),
        }
    }

    /// The `fetch` container's command: the bundle into `tree`, the env to `ENV_PATH`.
    pub(crate) fn fetch_command(url: &str, tree: &str, chown: Option<u32>) -> Vec<String> {
        let mut c: Vec<String> = ["roll-fetch", "fetch", "--url", url, "--tree", tree, "--env", ENV_PATH].map(String::from).to_vec();
        if let Some(uid) = chown {
            c.extend(["--chown".to_string(), uid.to_string()]);
        }
        c
    }

    /// Start one task: its ARN.
    pub(crate) async fn launch(&self, l: Launch<'_>) -> anyhow::Result<String> {
        // A closed job's task: the closed subnets and group, and no public IP, whatever open
        // tasks get.
        let closed = match l.closed {
            Some(name) => Some((name, self.cfg.closed.as_ref().ok_or_else(|| anyhow!("{} is on a closed network, and this node has none", l.name))?)),
            None => None,
        };
        let (subnets, group, public) = match closed {
            Some((_, c)) => (c.subnets.clone(), c.security_group.as_str(), false),
            None => (self.cfg.subnets.clone(), self.cfg.security_group.as_str(), self.cfg.public_ip),
        };
        let vpc = AwsVpcConfiguration::builder()
            .set_subnets(Some(subnets))
            .security_groups(group)
            .assign_public_ip(if public { AssignPublicIp::Enabled } else { AssignPublicIp::Disabled })
            .build()?;
        let tags = closed.map(|(name, _)| vec![aws_sdk_ecs::types::Tag::builder().key(EGRESS_TAG).value(name).build()]);
        let provider = if l.spot { "FARGATE_SPOT" } else { "FARGATE" };
        let mut overrides = TaskOverride::builder().cpu(l.cpu.to_string()).memory(l.memory.to_string()).set_container_overrides(Some(l.containers));
        if let Some(gib) = l.disk_gib {
            overrides = overrides.ephemeral_storage(EphemeralStorage::builder().size_in_gib(gib).build());
        }
        let out = self
            .ecs
            .run_task()
            .cluster(&self.cfg.cluster)
            .task_definition(l.task_def)
            .count(1)
            .started_by(l.name)
            .group(l.group)
            .capacity_provider_strategy(CapacityProviderStrategyItem::builder().capacity_provider(provider).weight(1).build()?)
            .network_configuration(NetworkConfiguration::builder().awsvpc_configuration(vpc).build())
            .overrides(overrides.build())
            .set_tags(tags)
            .send()
            .await
            .context("RunTask")?;
        if let Some(f) = out.failures().first() {
            bail!("RunTask: {} {}", f.reason().unwrap_or("failed"), f.detail().unwrap_or(""));
        }
        out.tasks().first().and_then(|t| t.task_arn()).map(str::to_string).context("RunTask started no task")
    }

    pub(crate) async fn describe(&self, arn: &str) -> anyhow::Result<Option<Task>> {
        let out = self.ecs.describe_tasks().cluster(&self.cfg.cluster).tasks(arn).send().await.context("DescribeTasks")?;
        Ok(out.tasks.and_then(|t| t.into_iter().next()))
    }

    /// Describe many tasks (100 at a time, ECS's limit).
    pub(crate) async fn describe_all(&self, arns: &[String]) -> anyhow::Result<Vec<Task>> {
        let mut out = Vec::new();
        for chunk in arns.chunks(100) {
            let r = self.ecs.describe_tasks().cluster(&self.cfg.cluster).set_tasks(Some(chunk.to_vec())).send().await.context("DescribeTasks")?;
            out.extend(r.tasks.unwrap_or_default());
        }
        Ok(out)
    }

    /// Tasks meant to run: those started as `started_by`, or all of the cluster's.
    pub(crate) async fn list(&self, started_by: Option<&str>) -> anyhow::Result<Vec<String>> {
        let mut out = Vec::new();
        let mut token = None;
        loop {
            let r = self
                .ecs
                .list_tasks()
                .cluster(&self.cfg.cluster)
                .set_started_by(started_by.map(str::to_string))
                .desired_status(DesiredStatus::Running)
                .set_next_token(token)
                .send()
                .await
                .context("ListTasks")?;
            out.extend(r.task_arns.unwrap_or_default());
            token = r.next_token;
            if token.is_none() {
                return Ok(out);
            }
        }
    }

    pub(crate) async fn stop_task(&self, arn: &str, reason: &str) {
        // Its address is nobody's from now on, whatever ECS said of it a moment ago.
        self.closed_seen.lock().retain(|_, (t, _)| t.as_ref().is_none_or(|(a, _)| a != arn));
        if let Err(e) = self.ecs.stop_task().cluster(&self.cfg.cluster).task(arn).reason(reason).send().await {
            warn!(task = arn, error = %e, "StopTask");
        }
    }

    /// Stop every task started as `name`.
    pub(crate) async fn stop_named(&self, name: &str, reason: &str) {
        match self.list(Some(name)).await {
            Ok(arns) => {
                for arn in arns {
                    self.stop_task(&arn, reason).await;
                }
            }
            Err(e) => warn!(name, error = %format!("{e:#}"), "listing a run's tasks"),
        }
    }

    /// Look at a task until `done` says so or it stopped.
    pub(crate) async fn wait(&self, arn: &str, done: impl Fn(&Task) -> bool) -> anyhow::Result<Task> {
        loop {
            if let Some(t) = self.describe(arn).await?
                && (t.last_status() == Some("STOPPED") || done(&t))
            {
                return Ok(t);
            }
            tokio::time::sleep(self.cfg.poll).await;
        }
    }

    /// The last lines of a container's log (at most 10,000, CloudWatch's page).
    async fn log_lines(&self, template: &Template, container: &str, arn: &str, lines: usize) -> Vec<String> {
        let Some((group, stream)) = template.stream(container, arn) else { return Vec::new() };
        match self.logs.get_log_events().log_group_name(group).log_stream_name(stream).start_from_head(false).limit(lines.clamp(1, 10_000) as i32).send().await {
            Ok(out) => out.events().iter().filter_map(|e| e.message()).map(|m| m.trim_end_matches('\n').to_string()).collect(),
            Err(e) => {
                warn!(task = arn, error = %e, "reading a run's log");
                Vec::new()
            }
        }
    }

    /// A stopped container's whole log into `tail`, a page at a time from its start, until
    /// CloudWatch gives the same token back (its end) or the run's log is full. Then, or when a
    /// page can't be read (the log says it stops short), the summary takes the log's last lines.
    async fn log_into(&self, template: &Template, container: &str, arn: &str, tail: &Mutex<Tail>) {
        let Some((group, stream)) = template.stream(container, arn) else { return };
        let (mut token, mut read, mut waited) = (None::<String>, false, false);
        let mut whole = false;
        // A 16 MiB log is about 17 pages (CloudWatch's are up to 1 MB); this bounds a stream whose
        // token keeps moving with nothing in its pages.
        for _ in 0..MAX_LOG_PAGES {
            let page = self.logs.get_log_events().log_group_name(&group).log_stream_name(&stream).start_from_head(true).set_next_token(token.clone()).send().await;
            let out = match page {
                Ok(out) => out,
                Err(e) => {
                    warn!(task = arn, error = %e, "reading a run's log");
                    tail.lock().short("reading the job's output from CloudWatch Logs failed before its end");
                    break;
                }
            };
            let mut full = false;
            for m in out.events().iter().filter_map(|e| e.message()) {
                read = true;
                let mut t = tail.lock();
                t.push(m.trim_end_matches('\n').as_bytes());
                t.push(b"\n");
                if t.full() {
                    full = true;
                    break;
                }
            }
            if full {
                break;
            }
            let next = out.next_forward_token().map(str::to_string);
            if next.is_none() || next == token {
                // The last lines can reach CloudWatch a moment after the task stopped.
                if !read && !waited {
                    waited = true;
                    tokio::time::sleep(self.cfg.poll).await;
                    continue;
                }
                whole = true;
                break;
            }
            token = next;
        }
        if !whole {
            let end = self.log_lines(template, container, arn, 200).await;
            if !end.is_empty() {
                tail.lock().end_with(format!("{}\n", end.join("\n")).as_bytes());
            }
        }
    }

    fn prepared(&self, name: &str) -> anyhow::Result<Prepared> {
        self.prepared.lock().get(name).cloned().with_context(|| format!("{name} wasn't prepared"))
    }

    async fn launch_job(&self, name: &str, p: &Prepared, spot: bool, port: Option<u16>) -> anyhow::Result<String> {
        let url = self.bundle_url(&p.bundle).await?;
        let deadline = p.deadline.as_secs().max(60).to_string();
        // Made for this one task, and worth nothing outside it.
        let token = (p.keep || p.watch.is_some()).then(|| {
            let mut t = [0u8; 32];
            roll_crypto::random(&mut t);
            hex::encode(t)
        });
        let mut guard = match (p.kind, port) {
            // A build: the guard hands its files over, on the port a node reaches a task on, to
            // whoever says this task's token.
            _ if p.keep || p.watch.is_some() => vec![
                "roll-fetch".into(),
                "pack".into(),
                "--listen".into(),
                self.cfg.preview_port.to_string(),
                "--token".into(),
                token.clone().unwrap_or_default(),
                "--tree".into(),
                if p.watch.is_some() { USED_DIR } else { p.kind.workdir() }.into(),
                "--stage".into(),
                STAGE_PATH.into(),
                "--max-bytes".into(),
                if p.watch.is_some() { ci_watch::MAX_REPORT as u64 } else { self.cfg.build_max_bytes }.to_string(),
                "--deadline".into(),
                deadline,
            ],
            (Kind::Preview, Some(port)) => vec![
                "roll-fetch".into(),
                "proxy".into(),
                "--listen".into(),
                self.cfg.preview_port.to_string(),
                "--to".into(),
                port.to_string(),
                "--idle".into(),
                deadline,
            ],
            _ => vec!["roll-fetch".into(), "deadline".into(), deadline],
        };
        let mut fetch = Self::fetch_command(&url, p.kind.workdir(), None);
        // Only the task of a build of the repo's own code is told of a cache: any other's
        // `fetch` restores none, and its guard has nothing to pack one with, whatever it's sent.
        if p.cache.is_some() {
            fetch.extend(["--cache", CACHE_DIR, "--cache-mark", CACHE_MARK_PATH].map(String::from));
            guard.extend(["--cache", CACHE_DIR, "--cache-stage", CACHE_STAGE_PATH, "--cache-mark", CACHE_MARK_PATH, "--cache-max-bytes"].map(String::from));
            guard.push(self.cfg.cache_max_bytes.to_string());
        }
        let run = match &p.watch {
            Some(w) => {
                fetch.extend(["--watch", WATCH_PATH, "--used", USED_DIR].map(String::from));
                vec![WATCH_SCRIPT.to_string(), w.setup.clone().unwrap_or_default(), w.run.clone(), p.run.clone()]
            }
            None => vec![RUN_SCRIPT.to_string(), p.run.clone()],
        };
        let containers = vec![container_override(FETCH, fetch), container_override(GUARD, guard), container_override(RUN, run)];
        let group = format!("roll-{}", p.kind.as_str());
        let arn = self.launch(Launch { name, group: &group, task_def: &p.task_def, spot, cpu: p.cpu, memory: p.memory, disk_gib: None, containers, closed: p.closed.as_deref() }).await?;
        let closed = p.closed.clone().map(|n| (n, None));
        let (build, watched) = if p.watch.is_some() { (None, token.map(|t| (t, None))) } else { (token.map(|t| (t, None)), None) };
        self.started.lock().insert(name.to_string(), Started { arn: arn.clone(), bundle: p.bundle.clone(), template: p.template.clone(), seen: None, build, cache: p.cache.clone(), watched, out: None, closed });
        Ok(arn)
    }

    /// The template, task definition and size a job runs with, its image `image`.
    async fn sized(&self, job: &Job, image: &str, variant: Variant) -> anyhow::Result<(Arc<Template>, String, u32, u32)> {
        if job.kind == Kind::Preview && job.port == Some(self.cfg.preview_port) {
            bail!("port {} is roll's own in a preview task; use another", self.cfg.preview_port);
        }
        let family = match job.kind {
            Kind::Check => &self.cfg.check_task,
            Kind::Preview => &self.cfg.preview_task,
        };
        if (job.cpus.max(0.0) * 1024.0).ceil() > MAX_CPU as f64 || job.memory_mb > MAX_MEMORY_MB {
            let why = format!("it asks for {} CPUs and {} MiB; a Fargate task has at most {} and {MAX_MEMORY_MB}", job.cpus, job.memory_mb, MAX_CPU / 1024);
            return Err(Couldnt::spec(About::Size, why).into());
        }
        let template = self.template(family).await?;
        let task_def = self.task_def(&template, image, variant).await?;
        let (cpu, memory) = fargate_size(job.cpus, job.memory_mb);
        Ok((template, task_def, cpu, memory))
    }

    /// Make `p` the job's, dropping the bundle of one prepared under the name before.
    async fn set_prepared(&self, name: &str, p: Prepared) {
        let old = self.prepared.lock().insert(name.to_string(), p);
        if let Some(old) = old {
            self.delete_bundle(&old.bundle).await;
        }
    }

    /// Where the builds of `of` are kept: a preview's own under its preview, one its project's
    /// previews share under [`SHARED`], its project and its key.
    fn build_dir(&self, of: &BuildRef) -> String {
        let whose = match &of.shared {
            None => key_part(&of.change),
            Some(key) => format!("{SHARED}/{}/{}", key_part(&of.change), key_part(key)),
        };
        format!("{}{whose}/{}/{}/", self.cfg.builds_prefix, key_part(&of.service), key_part(&of.revision))
    }

    /// The kept builds under `prefix` (all of them, a preview's, one ref's), oldest first; none
    /// when the bucket can't be listed.
    async fn kept(&self, prefix: &str) -> Vec<KeptBuild> {
        use futures::TryStreamExt;
        let listed: Result<Vec<object_store::ObjectMeta>, _> = self.s3.list(Some(&ObjPath::from(prefix.trim_end_matches('/')))).try_collect().await;
        let listed = match listed {
            Ok(l) => l,
            Err(e) => {
                warn!(prefix, error = %e, "listing kept builds");
                return Vec::new();
            }
        };
        let mut out: Vec<KeptBuild> = listed
            .into_iter()
            .filter_map(|m| {
                let id = m.location.to_string();
                let (of, file) = build_of_key(id.strip_prefix(&self.cfg.builds_prefix)?)?;
                // When it was kept is in its name (to the millisecond), else the object's time.
                let named = file.strip_suffix(".tgz")?.split_once('-').and_then(|(at, _)| at.parse::<u128>().ok());
                Some(KeptBuild { id, of, current: true, bytes: m.size, made_ms: named.unwrap_or(m.last_modified.timestamp_millis().max(0) as u128) })
            })
            .collect();
        out.sort_by(|a, b| (a.made_ms, &a.id).cmp(&(b.made_ms, &b.id)));
        // One a later build of the same ref replaced (two nodes, a crash): not the one starts use.
        let mut newest = std::collections::HashSet::new();
        for b in out.iter_mut().rev() {
            b.current = newest.insert(b.of.clone());
        }
        out
    }

    /// The build a start of `of` runs from: the newest kept.
    async fn build_key(&self, of: &BuildRef) -> Option<ObjPath> {
        self.kept(&self.build_dir(of)).await.into_iter().rfind(|b| b.of == *of).map(|b| ObjPath::from(b.id))
    }

    /// Whether a build's task here restores and saves its repo's package cache: where builds are
    /// kept, a cache has a size, and the template's `fetch` image says it knows how.
    fn keeps_caches(&self) -> bool {
        self.cfg.cache_max_bytes > 0 && self.can().builds == Keeps::Tree && self.template_caches.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Where the caches of `repo` are kept: by the repo's exact name, so no two repos share one.
    fn cache_dir(&self, repo: &str) -> String {
        format!("{}{CACHES}/{}/", self.cfg.builds_prefix, key_part(repo))
    }

    /// The kept caches, every repo's or one's, oldest first; none when the bucket can't be listed.
    async fn kept_caches(&self, repo: Option<&str>) -> Vec<KeptCache> {
        use futures::TryStreamExt;
        let prefix = match repo {
            Some(r) => self.cache_dir(r),
            None => format!("{}{CACHES}/", self.cfg.builds_prefix),
        };
        let listed: Result<Vec<object_store::ObjectMeta>, _> = self.s3.list(Some(&ObjPath::from(prefix.trim_end_matches('/')))).try_collect().await;
        let listed = match listed {
            Ok(l) => l,
            Err(e) => {
                warn!(prefix, error = %e, "listing kept caches");
                return Vec::new();
            }
        };
        let mut out: Vec<KeptCache> = listed
            .into_iter()
            .filter_map(|m| {
                let id = m.location.to_string();
                let parts: Vec<&str> = id.strip_prefix(&self.cfg.builds_prefix)?.split('/').collect();
                let [CACHES, of, file] = parts[..] else { return None };
                let named = file.strip_suffix(".tgz")?.split_once('-').and_then(|(at, _)| at.parse::<u128>().ok());
                let of = key_value(of).filter(|of| repo.is_none_or(|r| r == of))?;
                Some(KeptCache { id, repo: of, current: true, bytes: m.size, made_ms: named.unwrap_or(m.last_modified.timestamp_millis().max(0) as u128) })
            })
            .collect();
        out.sort_by(|a, b| (a.made_ms, &a.id).cmp(&(b.made_ms, &b.id)));
        // One a later save replaced (two builds at once, a crash): not the one builds start with.
        let mut newest = std::collections::HashSet::new();
        for c in out.iter_mut().rev() {
            c.current = newest.insert(c.repo.clone());
        }
        out
    }

    /// Where a build of `repo` finds its package cache, when one is kept: its newest (a
    /// presigned GET), and the most it may hold.
    async fn cache_files(&self, repo: &str) -> Option<roll_fetch::CacheFiles> {
        let newest = self.kept_caches(Some(repo)).await.into_iter().rfind(|c| c.current)?;
        match self.s3.signed_url(Method::GET, &ObjPath::from(newest.id), self.cfg.url_expiry).await {
            Ok(url) => Some(roll_fetch::CacheFiles { url: url.to_string(), max_bytes: self.cfg.cache_max_bytes }),
            Err(e) => {
                warn!(repo, error = %e, "signing a cache's URL; the build starts without one");
                None
            }
        }
    }

    async fn delete_kept(&self, key: &ObjPath, what: &str) -> bool {
        match self.s3.delete(key).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => true,
            Err(e) => {
                warn!(key = %key, error = %e, "{what}");
                false
            }
        }
    }

    /// Reach the guard of the build's task at `addr`.
    async fn reach_guard(&self, addr: SocketAddr) -> anyhow::Result<Guard> {
        // The guard listens from the task's start; a moment for a connection refused meanwhile.
        let mut tries = 0;
        loop {
            match tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect(addr)).await {
                Ok(Ok(c)) => return Ok(tokio::io::BufReader::new(c)),
                Ok(Err(e)) if tries >= 5 => return Err(anyhow!("reaching the build's task: {e}")),
                Err(_) if tries >= 5 => bail!("reaching the build's task timed out"),
                _ => tries += 1,
            }
            tokio::time::sleep(self.cfg.poll).await;
        }
    }

    /// One line to a build's guard, and its one line back.
    async fn ask_guard(guard: &mut Guard, line: &str) -> anyhow::Result<String> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        guard.get_mut().write_all(line.as_bytes()).await?;
        let mut answer = String::new();
        (&mut *guard).take(roll_fetch::handoff::MAX_LINE).read_line(&mut answer).await?;
        Ok(answer)
    }

    /// Ask the build's task for its files, to be put at `key`: the bytes it kept. A refusal for
    /// what the build left is an [`Unkeepable`].
    async fn hand_over(&self, guard: &mut Guard, token: &str, key: &ObjPath) -> anyhow::Result<u64> {
        let url = self.s3.signed_url(Method::PUT, key, self.cfg.url_expiry).await.context("signing the build's URL")?.to_string();
        let asked = async {
            let line = Self::ask_guard(guard, &roll_fetch::handoff::ask(token, &url)).await?;
            // Its words are its own (a file's name, a size): never the URL or the token, which it
            // doesn't echo.
            let clean = |why: String| why.replace(&url, "…").replace(token, "…");
            roll_fetch::handoff::answered(&line).map_err(|r| match r {
                roll_fetch::handoff::Refusal::Files(why) => anyhow::Error::new(Unkeepable(clean(why))),
                roll_fetch::handoff::Refusal::Other(why) => anyhow!("{}", clean(why)),
            })
        };
        // Packing and uploading have as long as the URL works.
        tokio::time::timeout(self.cfg.url_expiry, asked).await.map_err(|_| anyhow!("its files weren't uploaded within {}s", self.cfg.url_expiry.as_secs()))?
    }

    /// Ask the guard of a kept build of `repo`'s own code for its package cache, under a key of
    /// its own, and make it the repo's: the newest replaces the last. Nothing here fails the
    /// build, which is kept already: a cache that isn't saved leaves the repo's last where it
    /// was, said in this node's log.
    async fn save_cache(&self, guard: &mut Guard, token: &str, repo: &str) {
        use roll_fetch::cache::Kept;
        let made = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let key = ObjPath::from(format!("{}{made:013}-{}.tgz", self.cache_dir(repo), crate::docker::random_suffix()));
        let asked = async {
            let url = self.s3.signed_url(Method::PUT, &key, self.cfg.url_expiry).await.context("signing the cache's URL")?.to_string();
            let line = Self::ask_guard(guard, &roll_fetch::handoff::ask_cache(token, &url)).await?;
            roll_fetch::handoff::answered_cache(&line).map_err(|r| anyhow!("{}", r.why().replace(&url, "…").replace(token, "…")))
        };
        let saved = match tokio::time::timeout(self.cfg.url_expiry, asked).await {
            Ok(Ok(Kept::Saved(bytes))) => self.s3.head(&key).await.map(|_| Kept::Saved(bytes)).context("the cache isn't in the bucket"),
            Ok(kept) => kept,
            Err(_) => Err(anyhow!("it wasn't uploaded within {}s", self.cfg.url_expiry.as_secs())),
        };
        match saved {
            Ok(Kept::Saved(bytes)) => {
                info!(repo, bytes, "saved a repo's package cache");
                for old in self.kept_caches(Some(repo)).await.into_iter().filter(|c| !c.current) {
                    self.delete_kept(&ObjPath::from(old.id), "deleting a cache a newer one replaced").await;
                }
            }
            Ok(Kept::Same(bytes)) => info!(repo, bytes, "a repo's package cache is as its build found it; not saved again"),
            // The next build starts a new one from what it downloads, instead of every build
            // starting from one that's never brought up to date.
            Ok(Kept::Over(bytes)) => {
                warn!(repo, bytes, max = self.cfg.cache_max_bytes, "a repo's package cache is past its size; not saved, and its last one dropped");
                self.drop_caches(repo).await;
            }
            Err(e) => {
                warn!(repo, error = %format!("{e:#}"), "a repo's package cache wasn't saved");
                // Nothing of one that wasn't saved whole stays (an upload that ended after its
                // answer was lost, too).
                self.delete_kept(&key, "deleting a cache that wasn't saved").await;
            }
        }
    }

    /// Every cache kept of `repo`.
    async fn drop_caches(&self, repo: &str) {
        for c in self.kept_caches(Some(repo)).await {
            self.delete_kept(&ObjPath::from(c.id), "dropping a repo's cache").await;
        }
    }
}

impl Fargate {
    /// Launch a prepared preview job's task and wait until it runs with its tree in: the task.
    /// With a `port` its guard is the proxy nodes reach it through; without one (a worker) it's
    /// the task's deadline, as a check's is, and nothing reaches it.
    async fn launched(&self, name: &str, port: Option<u16>) -> anyhow::Result<Task> {
        let p = self.prepared(name)?;
        let arn = self.launch_job(name, &p, false, port).await?;
        // Running, and the tree is in (the app waits for `fetch` to succeed).
        let t = self.wait(&arn, |t| t.last_status() == Some("RUNNING") && container(t, FETCH).is_some_and(|c| c.exit_code().is_some())).await?;
        let fetched = container(&t, FETCH).and_then(Container::exit_code);
        if t.last_status() == Some("STOPPED") || fetched != Some(0) {
            let log = self.log_lines(&p.template, FETCH, &arn, 20).await.join("\n");
            // Its kept build went meanwhile (its push did, or the cap took it): said, so the next
            // start, which builds again, isn't a surprise.
            let gone = match &p.files {
                Some(key) => matches!(self.s3.head(key).await, Err(object_store::Error::NotFound { .. })),
                None => false,
            };
            let why = if gone { "its kept build went while it started (the next start builds again)".to_string() } else { format!("the preview's task stopped: {}", stopped_reason(&t)) };
            bail!("{why}{}", if log.is_empty() { String::new() } else { format!("\n\n{log}") });
        }
        self.delete_bundle(&p.bundle).await;
        Ok(t)
    }
}

/// A file's name with nothing of a path in it.
fn plain_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && n.len() <= 200 && !n.contains(['/', '\\', '\0'])
}

impl Fargate {
    /// A browser's task from its launch to its results: its process's exit code and the files it
    /// left, read by the hostile tree's rules within `b.max_bytes`.
    async fn browsed(&self, b: &Browse, template: &Arc<Template>, task_def: &str, bundle: &str, out: &ObjPath, (cpu, memory): (u32, u32)) -> anyhow::Result<(i32, Vec<(String, Vec<u8>)>)> {
        let url = self.bundle_url(bundle).await?;
        let workdir = Kind::Preview.workdir();
        // Made for this one task, and worth nothing outside it.
        let mut token = [0u8; 32];
        roll_crypto::random(&mut token);
        let token = hex::encode(token);
        let within = b.timeout + BROWSER_START;
        // The guard hands back only the folder the driver writes: never the run's input.
        let guard: Vec<String> = [
            "roll-fetch",
            "pack",
            "--listen",
            &self.cfg.preview_port.to_string(),
            "--token",
            &token,
            "--tree",
            &format!("{workdir}/{BROWSE_OUT}"),
            "--stage",
            STAGE_PATH,
            "--max-bytes",
            &b.max_bytes.to_string(),
            "--deadline",
            // Past its run's time and this node's reading of it the task ends by itself.
            &(within.as_secs() + 300).to_string(),
        ]
        .map(String::from)
        .to_vec();
        let containers = vec![
            container_override(FETCH, Self::fetch_command(&url, workdir, None)),
            container_override(GUARD, guard),
            container_override(RUN, vec![RUN_SCRIPT.to_string(), b.run.clone()]),
        ];
        let arn = self.launch(Launch { name: &b.name, group: BROWSER_GROUP, task_def, spot: false, cpu, memory, disk_gib: None, containers, closed: None }).await?;
        if let Some(s) = self.started.lock().get_mut(&b.name) {
            s.arn = arn.clone();
        }
        let began = Instant::now();
        let late = || anyhow!("the browser's task didn't finish within {} s", within.as_secs());
        // First its bundle in: the bundle holds the run's way in (and a sign-in), and the URL
        // that opens it is in `RunTask`, so it goes the moment `fetch` has it, not when the
        // run ends.
        let fetched = |t: &Task| container(t, FETCH).is_some_and(|c| c.exit_code().is_some());
        let t = tokio::time::timeout(within, self.wait(&arn, fetched)).await.map_err(|_| late())??;
        self.delete_bundle(bundle).await;
        if container(&t, FETCH).and_then(Container::exit_code) != Some(0) {
            let log = self.log_lines(template, FETCH, &arn, 20).await.join("\n");
            bail!("the browser's task stopped before it ran: {}{}", stopped_reason(&t), if log.is_empty() { String::new() } else { format!("\n\n{log}") });
        }
        // Then its run, to its exit code.
        let ran = |t: &Task| container(t, RUN).is_some_and(|c| c.exit_code().is_some());
        let t = tokio::time::timeout(within.saturating_sub(began.elapsed()), self.wait(&arn, ran)).await.map_err(|_| late())??;
        let Some(code) = container(&t, RUN).and_then(Container::exit_code) else { bail!("the browser's task stopped before it ran: {}", stopped_reason(&t)) };
        if t.last_status() == Some("STOPPED") {
            bail!("the browser's task stopped before its results were read: {}", stopped_reason(&t));
        }
        let ip = t.containers().iter().flat_map(|c| c.network_interfaces()).find_map(|n| n.private_ipv4_address()).context("the browser's task has no private address")?;
        let addr = SocketAddr::new(ip.parse::<IpAddr>().context("the browser's task address")?, self.cfg.preview_port);
        let mut guard = self.reach_guard(addr).await?;
        self.hand_over(&mut guard, &token, out).await.context("the browser's results")?;
        Ok((code, self.handed_back(out, bundle, b.max_bytes).await.context("the browser's results")?))
    }

    /// The regular files a task's guard put at `out`, by name. Its job's code may have written
    /// them: no more than `max` is read (a gzip of that much, with its headers), and nothing is
    /// followed.
    async fn handed_back(&self, out: &ObjPath, bundle: &str, max: u64) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
        // The size is the answer's own, of the object whose bytes are read: not an earlier look's.
        let most = max + max / 8 + (1 << 20);
        let got = self.s3.get(out).await.context("they aren't in the bucket")?;
        let size = got.meta.size;
        if size > most {
            bail!("{size} bytes, more than a run may hand back");
        }
        let packed = got.bytes().await.context("reading them")?;
        let dir = self.cfg.scratch.join(format!("{bundle}.out"));
        let d = dir.clone();
        let read = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<(String, Vec<u8>)>> {
            std::fs::create_dir(&d)?;
            // A driver's few files, never a tree: a page that wrote a million empty ones is
            // refused at the sixty-fifth.
            roll_fetch::unpack_files(&packed[..], &d, roll_fetch::Limits { max_entries: BROWSER_MAX_ENTRIES, ..roll_fetch::files_limits(max) })?;
            let mut files = Vec::new();
            for e in std::fs::read_dir(&d)? {
                let e = e?;
                // Only a regular file, never through a link.
                let (Ok(meta), Some(name)) = (std::fs::symlink_metadata(e.path()), e.file_name().to_str().map(str::to_string)) else { continue };
                if meta.is_file() {
                    files.push((name, std::fs::read(e.path())?));
                }
            }
            files.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(files)
        })
        .await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
        read?
    }

    /// A finished watched check's report, from its task's guard.
    async fn report(&self, name: &str) -> anyhow::Result<ci_watch::Report> {
        let (bundle, token, addr, out) = {
            let mut started = self.started.lock();
            let s = started.get_mut(name).context("it isn't running")?;
            let (token, addr) = s.watched.clone().context("it wasn't watched")?;
            // Known before it's there: `release` removes it, whoever calls it.
            let out = ObjPath::from(format!("{}{}.used.tgz", self.cfg.prefix, s.bundle));
            s.out = Some(out.clone());
            (s.bundle.clone(), token, addr.context("its task has no private address")?, out)
        };
        let mut guard = self.reach_guard(addr).await?;
        self.hand_over(&mut guard, &token, &out).await?;
        let files = self.handed_back(&out, &bundle, ci_watch::MAX_REPORT as u64).await?;
        let (_, report) = files.iter().find(|(n, _)| n == USED_FILE).context("the watcher left none")?;
        ci_watch::Report::parse(report).context("it isn't whole")
    }
}

/// A closed task as read from ECS: its ARN and its network's name.
type ClosedTask = (String, String);

/// The private addresses of a task's network interfaces.
fn task_addresses(t: &Task) -> impl Iterator<Item = IpAddr> + '_ {
    t.containers().iter().flat_map(|c| c.network_interfaces()).filter_map(|n| n.private_ipv4_address()?.parse::<IpAddr>().ok())
}

/// What [`Fargate::closed_for`] says of a job: its closed network's name (none: it's open), the
/// image its task pulls, and the env that tells its code of the proxy.
type ClosedFor = (Option<String>, String, Vec<(String, String)>);

impl Fargate {
    /// The closed network a job asks for ([`Job::network`]), its image and the env its code gets
    /// there. Without the stack's closed subnets ([`FargateConfig::closed`]) a job that asks for
    /// one isn't run: a task has the internet ([`Can::closed_egress`]), and running it open would
    /// be the rule ignored.
    fn closed_for(&self, job: &Job) -> anyhow::Result<ClosedFor> {
        let Some(n) = &job.network else { return Ok((None, open_image(self.cfg.closed.as_ref().map(|c| c.mirror.as_str()), &job.image)?, Vec::new())) };
        let Some(c) = self.cfg.closed.as_ref().filter(|_| n.closed) else {
            return Err(Couldnt::roll(format!("{} asks for a network with no route out, which a Fargate task can't have without the stack's closed subnets: it wasn't started", job.name)).into());
        };
        let image = closed_image(c, &job.image)?;
        // Its one way out, after the job's own env (a job's value of these never wins).
        let mut env: Vec<(String, String)> = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"].map(|k| (k.to_string(), c.proxy.clone())).to_vec();
        env.extend(["NO_PROXY", "no_proxy"].map(|k| (k.to_string(), "localhost,127.0.0.1".to_string())));
        Ok((Some(n.name.clone()), image, env))
    }

    /// The closed network of the task at `ip` ([`Isolation::closed_at`]). A task is told its own
    /// node's proxy, so first among this process's closed tasks ([`Started::closed`]): the one
    /// read RUNNING at that address within [`CLOSED_SEEN_FOR`]; past it, or for an address none
    /// of them has, all of them are read again (one stopped or removed has none, so an address a
    /// task let go of is never another's list). Then, for a task a previous process on this node
    /// started (a swap), what its [`EGRESS_TAG`] says, read from ECS for a running task of the
    /// cluster with that address, at most once a poll for an address nothing answered for.
    /// ECS is read under [`CLOSED_READ_WITHIN`], by one caller at a time, with no lock held that
    /// an address already known waits for.
    async fn closed_lookup(&self, ip: IpAddr) -> Option<String> {
        self.cfg.closed.as_ref()?;
        if let Some(own) = self.own_closed_at(ip) {
            return Some(own);
        }
        let _reading = self.closed_reading.lock().await;
        if let Some(own) = self.own_closed_at(ip) {
            return Some(own);
        }
        self.read_own_closed().await;
        if let Some(own) = self.own_closed_at(ip) {
            return Some(own);
        }
        if let Some((t, at)) = self.closed_seen.lock().get(&ip)
            && at.elapsed() < if t.is_some() { CLOSED_SEEN_FOR } else { self.cfg.poll }
        {
            return t.as_ref().map(|(_, name)| name.clone());
        }
        let read = async {
            let arns = self.list(None).await?;
            self.describe_tagged(&arns).await
        };
        let tasks = match tokio::time::timeout(CLOSED_READ_WITHIN, read).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                warn!(error = %format!("{e:#}"), "reading which closed task an address is");
                return None;
            }
            Err(_) => {
                warn!("reading which closed task an address is: ECS didn't answer in time");
                return None;
            }
        };
        let own: Vec<String> = self.started.lock().values().filter(|s| s.closed.is_some()).map(|s| s.arn.clone()).collect();
        let now = Instant::now();
        let mut seen = self.closed_seen.lock();
        // What this read says replaces every address it could have answered for.
        seen.retain(|_, (t, at)| t.is_none() && at.elapsed() < self.cfg.poll);
        for t in tasks.iter().filter(|t| t.last_status() == Some("RUNNING")) {
            let Some(arn) = t.task_arn().filter(|a| !own.iter().any(|o| o == a)) else { continue };
            let Some(name) = t.tags().iter().find(|g| g.key() == Some(EGRESS_TAG)).and_then(|g| g.value()) else { continue };
            for a in task_addresses(t) {
                seen.insert(a, (Some((arn.to_string(), name.to_string())), now));
            }
        }
        seen.entry(ip).or_insert((None, now)).0.as_ref().map(|(_, name)| name.clone())
    }

    /// The network of this process's closed task read RUNNING at `ip` within [`CLOSED_SEEN_FOR`].
    fn own_closed_at(&self, ip: IpAddr) -> Option<String> {
        let started = self.started.lock();
        started.values().filter_map(|s| s.closed.as_ref()).find(|(_, at)| at.is_some_and(|(a, read)| a == ip && read.elapsed() < CLOSED_SEEN_FOR)).map(|(name, _)| name.clone())
    }

    /// Read this process's closed tasks' addresses from ECS: a task not RUNNING has none.
    async fn read_own_closed(&self) {
        let arns: Vec<String> = self.started.lock().values().filter(|s| s.closed.is_some() && !s.arn.is_empty()).map(|s| s.arn.clone()).collect();
        if arns.is_empty() {
            return;
        }
        let tasks = match tokio::time::timeout(CLOSED_READ_WITHIN, self.describe_all(&arns)).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => return warn!(error = %format!("{e:#}"), "reading this node's closed tasks' addresses"),
            Err(_) => return warn!("reading this node's closed tasks' addresses: ECS didn't answer in time"),
        };
        let now = Instant::now();
        let mut started = self.started.lock();
        for s in started.values_mut().filter(|s| arns.contains(&s.arn)) {
            let Some((_, addr)) = s.closed.as_mut() else { continue };
            // RUNNING at its address; anything else (not yet, stopped, not in ECS's answer) at none.
            let task = tasks.iter().find(|t| t.task_arn() == Some(s.arn.as_str()) && t.last_status() == Some("RUNNING"));
            *addr = task.and_then(|t| task_addresses(t).next()).map(|a| (a, now));
        }
    }

    /// [`Fargate::describe_all`] with each task's tags.
    async fn describe_tagged(&self, arns: &[String]) -> anyhow::Result<Vec<Task>> {
        let mut out = Vec::new();
        for chunk in arns.chunks(100) {
            let r = self.ecs.describe_tasks().cluster(&self.cfg.cluster).set_tasks(Some(chunk.to_vec())).include(aws_sdk_ecs::types::TaskField::Tags).send().await.context("DescribeTasks")?;
            out.extend(r.tasks.unwrap_or_default());
        }
        Ok(out)
    }
}

#[async_trait]
impl Isolation for Fargate {
    fn name(&self) -> &'static str {
        "fargate"
    }

    async fn prepare(&self, job: &Job, tree: &Path) -> anyhow::Result<()> {
        let (closed, image, way_out) = self.closed_for(job)?;
        // A build is kept only from a preview's own task, and only where builds are kept.
        let keep = job.keep && job.kind == Kind::Preview && self.can().builds == Keeps::Tree;
        // Only where the template's image has the watcher too.
        let watch = match &job.watch {
            Some(w) if self.cfg.watch && job.kind == Kind::Check && self.template(&self.cfg.check_task).await?.says(FETCH_WATCH_LABEL) => Some(w.clone()),
            _ => None,
        };
        let variant = match (&watch, keep) {
            (Some(_), _) => Variant::Watched,
            (None, true) => Variant::Build,
            (None, false) => Variant::Run,
        };
        let (template, task_def, cpu, memory) = self.sized(job, &image, variant).await?;
        // The repo's package cache is a build's task's, and only a job that has the repo's
        // (`Cache::repo`: the repo's own code) gets one here: restored before `build`, saved
        // after a green one. Code from outside the repo builds with none.
        let cache = job.cache.as_ref().and_then(|c| c.repo.clone()).filter(|_| keep && self.keeps_caches());
        // The cache's variables first: the job's own env wins.
        let mut env: BTreeMap<String, String> = cache.iter().flat_map(|_| CACHE_ENV).map(|(k, v)| (k.to_string(), v.to_string())).collect();
        env.extend(job.env.iter().cloned());
        env.extend(way_out);
        let from = match &cache {
            Some(repo) => self.cache_files(repo).await,
            None => None,
        };
        let bundle = format!("{}-{}", job.name, crate::docker::random_suffix());
        self.upload(&bundle, env, Some(tree), from).await?;
        let p = Prepared { kind: job.kind, bundle, template, task_def, run: job.run.clone(), cpu, memory, deadline: job.deadline, keep, watch, files: None, cache, closed };
        self.set_prepared(&job.name, p).await;
        Ok(())
    }

    /// A task is on the isolated subnets with the internet (docs/cloud/README.md, "Isolated
    /// work"), or on the closed ones where the stack has them ([`ClosedEgress`]): no network a
    /// job shares, no browser beside it, no image built. A build's
    /// working directory's files are kept when this node and the template's `fetch` image both
    /// can; a browser runs as a task of its own when this node and the template both say so.
    fn can(&self) -> Can {
        let builds = if self.cfg.keeps_builds && self.template_builds.load(std::sync::atomic::Ordering::Relaxed) { Keeps::Tree } else { Keeps::Nothing };
        use std::sync::atomic::Ordering::Relaxed;
        // A node told to run one doesn't know whether it does until the template says: that's
        // no answer, and never "no".
        let browser = match (self.cfg.browser, self.template_read.load(Relaxed), self.template_browser.load(Relaxed)) {
            (false, ..) | (true, true, false) => Browser::No,
            (true, false, _) => Browser::Unknown,
            (true, true, true) => Browser::Apart,
        };
        Can { builds, browser, closed_egress: self.cfg.closed.is_some(), ..Can::NOTHING }
    }

    /// A closed network is the stack's, one for every job that asks: its name is `of` (what
    /// the job's task is tagged with), its gateway the proxy its code is told of. An open job has
    /// none: a task shares no network.
    async fn network(&self, of: &str, closed: bool) -> anyhow::Result<Option<crate::isolation::Network>> {
        Ok(match &self.cfg.closed {
            Some(c) if closed => Some(crate::isolation::Network { name: of.to_string(), gateway: c.proxy.clone(), closed: true }),
            _ => None,
        })
    }

    async fn closed_at(&self, ip: IpAddr) -> Option<String> {
        self.closed_lookup(ip).await
    }

    async fn browse(&self, b: &Browse) -> anyhow::Result<Browsed> {
        // Read again when it's due: a stack update takes the label away as it gives it.
        let template = self.template(&self.cfg.preview_task).await?;
        if self.can().browser != Browser::Apart {
            bail!("no browser runs here: this node (ROLL_CODE_FARGATE_BROWSER) and the preview template ({FETCH_BROWSER_LABEL}) don't both say it can");
        }
        if let Some((name, _)) = b.files.iter().find(|(n, _)| !plain_name(n)) {
            bail!("a browser's file is a plain name, not {name:?}");
        }
        let task_def = self.task_def(&template, &b.image, Variant::Build).await?;
        let (cpu, memory) = fargate_size(b.cpus, b.memory_mb);
        let bundle = format!("{}-{}", b.name, crate::docker::random_suffix());
        // Its files as a tree of this node's own, there only while it's packed.
        let dir = self.cfg.scratch.join(format!("{bundle}.in"));
        let (d, files) = (dir.clone(), b.files.clone());
        let written = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            std::fs::DirBuilder::new().mode(0o700).create(&d)?;
            for (name, data) in files {
                use std::io::Write;
                std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(d.join(name))?.write_all(&data)?;
            }
            Ok(())
        })
        .await?;
        let env: BTreeMap<String, String> = b.env.iter().cloned().collect();
        let uploaded = match written {
            Ok(()) => self.upload(&bundle, env, Some(&dir), None).await,
            Err(e) => Err(anyhow!("writing the browser's files: {e}")),
        };
        let _ = tokio::fs::remove_dir_all(&dir).await;
        uploaded?;
        let out = ObjPath::from(format!("{}{bundle}.out.tgz", self.cfg.prefix));
        // From here on what's made for it goes with `release`, whoever calls it.
        self.started.lock().insert(b.name.clone(), Started { arn: String::new(), bundle: bundle.clone(), template: template.clone(), seen: None, build: None, cache: None, watched: None, out: Some(out.clone()), closed: None });
        let began = Instant::now();
        let ran = self.browsed(b, &template, &task_def, &bundle, &out, (cpu, memory)).await;
        self.release(&b.name).await;
        let (code, files) = ran?;
        Ok(Browsed { code, files, ms: began.elapsed().as_millis() as u64, memory_mb: memory })
    }

    async fn has_build(&self, of: &BuildRef) -> bool {
        self.build_key(of).await.is_some()
    }

    /// The job's task takes its tree from the build's files: its own bundle carries the env and
    /// where they are (a presigned GET, there with the env's values and never in `RunTask`).
    async fn create(&self, job: &Job, from: &BuildRef) -> anyhow::Result<()> {
        let (closed, image, way_out) = self.closed_for(job)?;
        let files = self.build_key(from).await.context("the build isn't kept any more")?;
        let (template, task_def, cpu, memory) = self.sized(job, &image, Variant::Run).await?;
        let env: BTreeMap<String, String> = job.env.iter().cloned().chain(way_out).collect();
        let bundle = format!("{}-{}", job.name, crate::docker::random_suffix());
        let url = self.s3.signed_url(Method::GET, &files, self.cfg.url_expiry).await.context("signing the build's URL")?.to_string();
        self.upload_from_build(&bundle, env, roll_fetch::BuildFiles { url, max_bytes: self.cfg.build_max_bytes }).await?;
        let p = Prepared { kind: job.kind, bundle, template, task_def, run: job.run.clone(), cpu, memory, deadline: job.deadline, keep: false, watch: None, files: Some(files), cache: None, closed };
        self.set_prepared(&job.name, p).await;
        Ok(())
    }

    async fn keep_build(&self, name: &str, of: &BuildRef) -> anyhow::Result<()> {
        let s = self.started.lock().get(name).cloned().with_context(|| format!("{name} isn't running"))?;
        // Only what a build that succeeded left is kept, whoever asks.
        let token = match &s.build {
            Some((token, Some(0))) => token.clone(),
            Some(_) => bail!("the build didn't exit 0"),
            None => bail!("{name}'s task wasn't made to hand its files over"),
        };
        let t = self.describe(&s.arn).await?.context("the build's task is gone")?;
        if t.last_status() == Some("STOPPED") {
            bail!("the build's task stopped before its files were kept: {}", stopped_reason(&t));
        }
        let ip = t.containers().iter().flat_map(|c| c.network_interfaces()).find_map(|n| n.private_ipv4_address()).context("the build's task has no private address")?;
        let addr = SocketAddr::new(ip.parse::<IpAddr>().context("the build's task address")?, self.cfg.preview_port);
        // A key of its own: one written before is never written again.
        let made = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let key = ObjPath::from(format!("{}{made:013}-{}.tgz", self.build_dir(of), crate::docker::random_suffix()));
        let mut guard = self.reach_guard(addr).await?;
        let kept = match self.hand_over(&mut guard, &token, &key).await {
            // It's there, whole (a PUT is), before the build counts as kept.
            Ok(bytes) => self.s3.head(&key).await.map(|m| (bytes, m.size)).context("the build's files aren't in the bucket"),
            Err(e) => Err(e),
        };
        match kept {
            Ok((bytes, stored)) => {
                info!(change = %of.change, service = %of.service, revision = %of.revision, bytes, stored, "kept a preview's build");
                // The repo's package cache, from a build of the repo's own code only: no URL
                // is signed and no line sent for any other.
                if let Some(repo) = &s.cache {
                    self.save_cache(&mut guard, &token, repo).await;
                }
                Ok(())
            }
            Err(e) => {
                // Nothing of a build that wasn't kept whole stays (an upload that ended after its
                // answer was lost, too).
                match self.s3.delete(&key).await {
                    Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
                    Err(d) => warn!(key = %key, error = %d, "deleting a build that wasn't kept"),
                }
                Err(e)
            }
        }
    }

    async fn builds(&self, change: Option<&str>) -> Vec<KeptBuild> {
        match change {
            Some(c) => self.kept(&format!("{}{}/", self.cfg.builds_prefix, key_part(c))).await.into_iter().filter(|b| b.of.shared.is_none() && b.of.change == c).collect(),
            None => self.kept(&self.cfg.builds_prefix).await,
        }
    }

    /// Only a key [`Isolation::builds`] gave: a build's object under the builds' prefix.
    async fn remove_build(&self, id: &str) -> bool {
        let shaped = id.strip_prefix(&self.cfg.builds_prefix).is_some_and(|rest| build_of_key(rest).is_some() && rest.ends_with(".tgz") && !rest.split('/').any(|p| p.is_empty() || p == "." || p == ".."));
        if !shaped {
            return false;
        }
        match self.s3.delete(&ObjPath::from(id)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => true,
            Err(e) => {
                warn!(id, error = %e, "removing a kept build");
                false
            }
        }
    }

    async fn drop_cache(&self, cache: &Cache) {
        if let Some(repo) = &cache.repo {
            self.drop_caches(repo).await;
        }
    }

    async fn caches(&self) -> Vec<KeptCache> {
        self.kept_caches(None).await
    }

    /// Only a key [`Isolation::caches`] gave: a cache's object under the caches' own name.
    async fn remove_cache(&self, id: &str) -> bool {
        let shaped = id.strip_prefix(&self.cfg.builds_prefix).is_some_and(|rest| {
            let parts: Vec<&str> = rest.split('/').collect();
            parts.len() == 3 && parts[0] == CACHES && rest.ends_with(".tgz") && !parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..")
        });
        shaped && self.delete_kept(&ObjPath::from(id), "removing a kept cache").await
    }

    async fn attach(&self, name: &str, tail: Arc<Mutex<Tail>>) -> anyhow::Result<i32> {
        let p = self.prepared(name)?;
        let mut spot = self.cfg.spot;
        loop {
            let arn = self.launch_job(name, &p, spot, None).await?;
            // A build's task outlives its process (its guard waits to hand the files over), and so
            // does a watched check's: it's done when `run` has an exit code, or when `fetch` failed
            // and `run` never will. Not while the task is being stopped: whether Spot took it is
            // known once it has.
            let ended = |t: &Task| (p.keep || p.watch.is_some()) && t.desired_status() != Some("STOPPED") && (container(t, RUN).is_some_and(|c| c.exit_code().is_some()) || container(t, FETCH).is_some_and(|c| c.exit_code().is_some_and(|code| code != 0)));
            let t = self.wait(&arn, ended).await?;
            if spot && t.stop_code() == Some(&TaskStopCode::SpotInterruption) {
                spot = false;
                tail.lock().push(b"(Fargate Spot took the capacity back; running it again on demand)\n");
                continue;
            }
            if let Some(code) = container(&t, RUN).and_then(Container::exit_code) {
                self.log_into(&p.template, RUN, &arn, &tail).await;
                if let Some((_, built)) = self.started.lock().get_mut(name).filter(|s| s.arn == arn).and_then(|s| s.build.as_mut()) {
                    *built = Some(code);
                }
                if let Some((_, addr)) = self.started.lock().get_mut(name).filter(|s| s.arn == arn).and_then(|s| s.watched.as_mut()) {
                    *addr = t.containers().iter().flat_map(|c| c.network_interfaces()).find_map(|n| n.private_ipv4_address()?.parse().ok()).map(|ip| SocketAddr::new(ip, self.cfg.preview_port));
                }
                return Ok(code);
            }
            // It never ran: the fetch's log says why, or the task's reason.
            self.log_into(&p.template, FETCH, &arn, &tail).await;
            return Err(never_ran(&t).into());
        }
    }

    async fn used(&self, name: &str) -> Option<ci_watch::Report> {
        if self.started.lock().get(name).is_none_or(|s| s.watched.is_none()) {
            return None;
        }
        match tokio::time::timeout(USED_WITHIN, self.report(name)).await {
            Ok(Ok(r)) => Some(r),
            Ok(Err(e)) => {
                warn!(run = name, error = %format!("{e:#}"), "what a check used wasn't read back: its pass stands for nothing");
                None
            }
            Err(_) => {
                warn!(run = name, "what a check used didn't come back in time: its pass stands for nothing");
                None
            }
        }
    }

    async fn start(&self, name: &str, port: u16) -> anyhow::Result<SocketAddr> {
        let t = self.launched(name, Some(port)).await?;
        let ip = t
            .containers()
            .iter()
            .flat_map(|c| c.network_interfaces())
            .find_map(|n| n.private_ipv4_address())
            .context("the preview's task has no private address")?;
        let ip: IpAddr = ip.parse().context("the preview's task address")?;
        Ok(SocketAddr::new(ip, self.cfg.preview_port))
    }

    /// A worker is a task of its own, as each of a preview's services is. It has no port for a
    /// proxy guard to watch, so its guard is the task's deadline ([`Job::deadline`]): past it the
    /// task ends by itself, whatever became of the node that started it.
    async fn start_worker(&self, name: &str) -> anyhow::Result<()> {
        self.launched(name, None).await.map(drop)
    }

    async fn running(&self, name: &str) -> bool {
        let Some(s) = self.started.lock().get(name).cloned() else { return false };
        if let Some((at, up)) = s.seen
            && at.elapsed() < self.cfg.poll
        {
            return up;
        }
        let up = match self.describe(&s.arn).await {
            Ok(Some(t)) => t.last_status() == Some("RUNNING") && container(&t, RUN).is_none_or(|c| c.last_status() != Some("STOPPED")),
            Ok(None) => false,
            // A failed look isn't a stopped task.
            Err(_) => return s.seen.is_none_or(|(_, up)| up),
        };
        if let Some(e) = self.started.lock().get_mut(name) {
            e.seen = Some((Instant::now(), up));
        }
        up
    }

    async fn logs_tail(&self, name: &str, lines: usize) -> String {
        let Some(s) = self.started.lock().get(name).cloned() else { return String::new() };
        self.log_lines(&s.template, RUN, &s.arn, lines).await.join("\n")
    }

    async fn remove(&self, name: &str) {
        self.release(name).await;
        // Any other task of the name: a launch whose answer was lost, a previous owner's preview.
        self.stop_named(name, "roll: the run ended").await;
    }

    async fn others(&self, name: &str) -> Vec<String> {
        let mine = self.started.lock().get(name).map(|s| s.arn.clone());
        match self.list(Some(name)).await {
            Ok(mut arns) => {
                arns.retain(|a| Some(a) != mine.as_ref());
                arns
            }
            Err(e) => {
                warn!(name, error = %format!("{e:#}"), "listing a preview's other tasks");
                Vec::new()
            }
        }
    }

    async fn end(&self, arn: &str) {
        self.stop_task(arn, "roll: the preview runs elsewhere").await;
    }

    async fn release(&self, name: &str) {
        let prepared = self.prepared.lock().remove(name);
        let started = self.started.lock().remove(name);
        if let Some(s) = &started {
            // A browser's is known before its task is: nothing to stop until it has one.
            if !s.arn.is_empty() {
                self.stop_task(&s.arn, "roll: the run ended").await;
            }
            self.delete_bundle(&s.bundle).await;
            if let Some(out) = &s.out {
                self.delete_kept(out, "deleting a browser's results").await;
            }
        }
        if let Some(p) = prepared.filter(|p| started.as_ref().is_none_or(|s| s.bundle != p.bundle)) {
            self.delete_bundle(&p.bundle).await;
        }
    }

    /// Nothing to do: every task ends by itself (a check's deadline, a preview's idle guard), and
    /// a preview's next start stops older tasks of its name (in a cluster once they've had time to
    /// send what they were sending, [`crate::leaving`]).
    async fn remove_leftovers(&self, _kind: Kind) {}

    /// Data URLs are public names on the fleet (the edge's): reached as they are.
    fn reach(&self, url: &str) -> String {
        url.to_string()
    }
}
