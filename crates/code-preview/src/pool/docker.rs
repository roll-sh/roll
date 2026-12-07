//! The pool's [`Backend`] on this host's Docker, through the Engine API ([`Engine`]): every
//! error carries Docker's status, so whose a failure is comes from what Docker said.
//!
//! Layers and runs' writable layers are directories of one named volume (the store), written
//! only by roll's helper container: a long-lived `alpine` with no network that has the store at
//! `/s` and runs nothing a job wrote (tar extraction by Docker, `mknod` for whiteouts, `mv`,
//! `rm`, and `find` for listings). A run's workspace and cache are `local` volumes of type
//! `overlay` over directories of the store, so the kernel does the layering:
//!
//! ```text
//! /s/layers/<id>/{ws,cache}            a layer (sealed by /s/layers/<id>/ok)
//! /s/runs/<id>/{ws,cache}/{up,work}    a run's writable layer and overlayfs' work directory
//! ```
//!
//! A job's container is made per run and removed when it ends, with the checks' hardening
//! ([`Hardening`]) and the overlay volumes at `/workspace` and `/roll-cache`. A cold run gets the
//! tree extracted into its own container instead, and no cache.

use super::layers::{self, Listed, TarIn};
use super::{Backend, End, Finished, Fs, Host, Job, TooBig};
use crate::docker::{Hardening, LABEL, Tail, home_dir, home_label, random_suffix};
use crate::engine::{DockerError, Engine, TooMuch};
use crate::images::Images;
use crate::isolation::{CACHE_DIR, CACHE_ENV, Couldnt};
use async_trait::async_trait;
use bytes::Bytes;
use code_control::About;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The helper's image: a shell, `find`, `mknod`, `cp`, `stat`. Alpine 3 as of 2026-12, pinned by
/// digest: what writes every layer never changes under roll.
pub const HELPER_IMAGE: &str = "alpine@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf";
/// What the helper (and its throwaway containers) keep: `MKNOD` for whiteouts, and writing
/// layers whatever owns their files. Nothing else.
const HELPER_CAPS: [&str; 4] = ["MKNOD", "CHOWN", "DAC_OVERRIDE", "FOWNER"];
/// Every overlay mount's options beyond its directories, pinned rather than left to the host's
/// module defaults: with `redirect_dir=on` a job's `mv` of a directory leaves only a redirect in
/// its layer, which the listing can't see and a promotion would carry into the next generation;
/// `nofollow` makes the kernel copy the directory up instead. `metacopy=off`: a changed file's
/// data is always in the layer that changed it. `index=off`: nothing ties a layer to the inodes
/// of the stack it was made on, so it can sit under another run.
pub const MOUNT_OPTIONS: &str = "redirect_dir=nofollow,metacopy=off,index=off";
/// Where the helper has the store.
const S: &str = "/s";
/// The most a listing of a run's layer may print.
const LISTING_MAX: usize = 64 << 20;

/// Whiteouts under `$1` (each `$3…` made a character device 0:0, after its directories), then
/// `$2` touched when it's set. A path whose directory resolves outside `$1` stops it.
const APPLY: &str = r#"base=$1; seal=$2; shift 2
cd "$base" || exit 1
for p; do
  p="./$p"; d=$(dirname "$p")
  mkdir -p "$d" || exit 1
  case "$(cd "$d" && pwd -P)/" in "$base"/*) ;; *) exit 3 ;; esac
  rm -rf "$p" && mknod "$p" c 0 0 || exit 1
done
[ -z "$seal" ] || touch "$seal""#;

/// The probe's container: a write, a whiteout seen, a directory renamed, and the options the
/// kernel actually mounted with. The kernel shows an option only when it differs from the overlay
/// module's default, so each is in force when the mount says so or, when the mount says nothing,
/// when the module's default is it: `metacopy` and `index` off when their parameters are `N`;
/// `redirect_dir=nofollow` when both `redirect_dir` and `redirect_always_follow` are `N` (the
/// kernel's default then). Its exit code says what failed ([`probe_failure`]).
const PROBE: &str = r#"echo ok > /m/f && ! test -e /m/gone && mv /m/d /m/e && test -f /m/e/a || exit 2
o=",$(grep ' /m ' /proc/self/mountinfo | sed 's/.* - //'),"
p=/sys/module/overlay/parameters
case "$o" in
  *,redirect_dir=nofollow,*) ;;
  *,redirect_dir=*) exit 4 ;;
  *) [ "$(cat $p/redirect_dir)" = N ] && [ "$(cat $p/redirect_always_follow)" = N ] || exit 4 ;;
esac
for k in metacopy index; do
  case "$o" in *,$k=off,*) ;; *,$k=*) exit 5 ;; *) [ "$(cat $p/$k)" = N ] || exit 5 ;; esac
done"#;

/// What a failed probe means, for the log and [`super::Pool::cold_because`]: what an operator
/// fixes.
fn probe_failure(code: i64) -> String {
    match code {
        2 => "a write, a whiteout or a directory's rename through an overlay volume didn't behave as overlayfs does".into(),
        4 => format!("the kernel didn't mount overlay volumes with redirect_dir=nofollow (asked: {MOUNT_OPTIONS})"),
        5 => format!("the kernel didn't mount overlay volumes with metacopy=off and index=off (asked: {MOUNT_OPTIONS})"),
        c => format!("the probe container exited with {c}"),
    }
}

/// The apparent size (bytes) of every file under the roots given (what copying them writes, a
/// sparse file whole) and how many entries they hold. Only numbers are printed, never a name.
const APPARENT: &str = r#"set -o pipefail
b=$(find "$@" -type f -exec stat -c %s {} + | awk '{ s += $1 } END { printf "%.0f", s }') || exit 1
n=$(find "$@" | wc -l) || exit 1
echo "$b $n""#;

fn usage_of(out: &[u8]) -> anyhow::Result<super::Usage> {
    let text = String::from_utf8_lossy(out);
    let mut it = text.split_whitespace().map(str::parse::<u64>);
    match (it.next(), it.next()) {
        (Some(Ok(bytes)), Some(Ok(entries))) => Ok(super::Usage { bytes, entries }),
        _ => anyhow::bail!("the store's usage didn't parse"),
    }
}

/// The host probe's container: each port given (after the gateway's address) tried at once,
/// those that answer printed.
const HOST_PROBE: &str = r#"gw=$1; shift
for p; do (nc -z -w 2 "$gw" "$p" && echo "$p") & done
wait"#;
/// The most ports the host probe tries: roll's own listener and the host's listening ones.
const HOST_PROBE_PORTS: usize = 64;

/// Everything under the roots given (`-mindepth 1`, and `$1` more find arguments), each kind
/// after its marker, NUL-separated, ending in `@end` ([`layers::parse_listing`]).
const LIST: &str = r#"depth=$1; shift
for t in d f l c; do
  printf '@%s\0' "$t"; find "$@" -mindepth 1 $depth -type "$t" -print0 || exit 1
done
printf '@o\0'; find "$@" -mindepth 1 $depth ! -type d ! -type f ! -type l ! -type c -print0 || exit 1
printf '@end\0'"#;

pub struct DockerBackend {
    engine: Engine,
    prefix: String,
    drain: Drain,
    /// The store's directory on the daemon's host (what overlay options name).
    root: tokio::sync::OnceCell<String>,
    helper: tokio::sync::Mutex<bool>,
    runtime: tokio::sync::OnceCell<Option<String>>,
    network: tokio::sync::OnceCell<()>,
    /// What checks' `image`s run as ([`Images::pin`]).
    images: Arc<Images>,
}

impl DockerBackend {
    /// The backend of this roll home (its names carry a digest of the home's path).
    pub fn new(engine: Engine) -> Arc<DockerBackend> {
        use sha2::Digest;
        let home = home_dir().map(|h| h.display().to_string()).unwrap_or_default();
        let digest = hex::encode(&sha2::Sha256::digest(home.as_bytes())[..4]);
        Self::with_prefix(engine, &format!("roll-ci-{digest}"))
    }

    /// One whose volumes and containers are all named `<prefix>-…` (tests: one each).
    pub fn with_prefix(engine: Engine, prefix: &str) -> Arc<DockerBackend> {
        Self::with_drain(engine, prefix, Drain::default())
    }

    /// [`DockerBackend::with_prefix`], reading a job's output to its end for at most `drain`
    /// (tests: a daemon that stalls).
    pub fn with_drain(engine: Engine, prefix: &str, drain: Drain) -> Arc<DockerBackend> {
        Self::with_images(engine, prefix, drain, Images::current())
    }

    /// [`DockerBackend::with_drain`], checks' images resolved by `images` (tests: a registry of
    /// their own).
    pub fn with_images(engine: Engine, prefix: &str, drain: Drain, images: Arc<Images>) -> Arc<DockerBackend> {
        Arc::new(DockerBackend {
            engine,
            prefix: prefix.to_string(),
            drain,
            root: tokio::sync::OnceCell::new(),
            helper: tokio::sync::Mutex::new(false),
            runtime: tokio::sync::OnceCell::new(),
            network: tokio::sync::OnceCell::new(),
            images,
        })
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    fn store(&self) -> String {
        format!("{}-store", self.prefix)
    }

    fn helper_name(&self) -> String {
        // Versioned: a helper an older roll made (another image or flags) is a leftover.
        format!("{}-helper-2", self.prefix)
    }

    /// The helper's and its throwaways' host config: no network, a read-only root, only
    /// [`HELPER_CAPS`].
    fn helper_host(&self, mounts: Vec<Value>) -> Value {
        json!({
            "Init": true,
            "NetworkMode": "none",
            "ReadonlyRootfs": true,
            "Tmpfs": { "/tmp": "size=16m" },
            "SecurityOpt": ["no-new-privileges"],
            "CapDrop": ["ALL"],
            "CapAdd": HELPER_CAPS,
            "Mounts": mounts,
        })
    }

    fn labels(&self, kind: &str) -> Value {
        let mut l = json!({ LABEL: kind, format!("{LABEL}.ci"): self.prefix });
        if let Some((k, v)) = home_label().as_deref().and_then(|h| h.split_once('=')) {
            l[k] = v.into();
        }
        l
    }

    fn ours(&self) -> String {
        format!("{LABEL}.ci={}", self.prefix)
    }

    /// Whether the store volume is there: maintenance (adopting, measuring) asks this first, so a
    /// node that never ran a warm check gets no store or helper from it.
    async fn has_store(&self) -> anyhow::Result<bool> {
        match self.engine.volume_mountpoint(&self.store()).await {
            Ok(_) => Ok(true),
            Err(e) if e.downcast_ref::<DockerError>().is_some_and(|d| d.status == 404) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The store volume and the helper, made or started as needed.
    async fn helper(&self) -> anyhow::Result<String> {
        let mut up = self.helper.lock().await;
        let name = self.helper_name();
        if *up && self.engine.state(&name).await?.is_some_and(|s| s.running) {
            return Ok(name);
        }
        self.engine.volume_create(&self.store(), None, self.labels("ci")).await?;
        let root = self.engine.volume_mountpoint(&self.store()).await?;
        let _ = self.root.set(root);
        if !self.engine.image_present(HELPER_IMAGE).await? {
            self.engine.pull(HELPER_IMAGE).await?;
        }
        match self.engine.state(&name).await? {
            Some(s) if s.running => {}
            Some(_) => self.engine.start(&name).await?,
            None => {
                let mut host = self.helper_host(vec![json!({ "Type": "volume", "Source": self.store(), "Target": S })]);
                host["RestartPolicy"] = json!({ "Name": "unless-stopped" });
                let config = json!({ "Image": HELPER_IMAGE, "Cmd": ["sleep", "2147483647"], "Labels": self.labels("ci"), "HostConfig": host });
                self.engine.create(&name, &config).await?;
                self.engine.start(&name).await?;
            }
        }
        let (code, _) = self.engine.exec(&name, &["mkdir", "-p", "/s/layers", "/s/runs"], 0).await?;
        anyhow::ensure!(code == 0, "the helper couldn't make the store's directories");
        *up = true;
        Ok(name)
    }

    /// A shell script in the helper: its stdout.
    async fn sh(&self, script: &str, args: &[&str], max: usize) -> anyhow::Result<Vec<u8>> {
        let helper = self.helper().await?;
        let mut cmd = vec!["sh", "-c", script, "sh"];
        cmd.extend_from_slice(args);
        let (code, out) = self.engine.exec(&helper, &cmd, max).await?;
        anyhow::ensure!(code == 0, "the helper's command exited with {code}");
        Ok(out)
    }

    async fn root(&self) -> anyhow::Result<&str> {
        if self.root.get().is_none() {
            self.helper().await?;
        }
        self.root.get().map(String::as_str).ok_or_else(|| anyhow::anyhow!("the store has no mountpoint"))
    }

    /// Directories (with modes) extracted at `/s`.
    async fn dirs(&self, dirs: &[(String, u32)]) -> anyhow::Result<()> {
        let helper = self.helper().await?;
        let mut b = tar::Builder::new(Vec::new());
        for (p, mode) in dirs {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(*mode);
            h.set_size(0);
            h.set_mtime(0);
            b.append_data(&mut h, p, std::io::empty())?;
        }
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tx.send(Ok(Bytes::from(b.into_inner()?))).await.ok();
        drop(tx);
        self.engine.archive(&helper, S, rx).await
    }

    /// Whiteouts under `base` in batches the command line holds, then `seal`.
    async fn apply(&self, base: &str, whiteouts: &[String], seal: Option<&str>) -> anyhow::Result<()> {
        let mut batches: Vec<Vec<&str>> = vec![Vec::new()];
        let mut bytes = 0;
        for w in whiteouts {
            if bytes + w.len() > 256 << 10 {
                batches.push(Vec::new());
                bytes = 0;
            }
            bytes += w.len() + 1;
            batches.last_mut().expect("one at least").push(w);
        }
        let n = batches.len();
        for (i, batch) in batches.into_iter().enumerate() {
            let seal = if i + 1 == n { seal.unwrap_or("") } else { "" };
            let mut args = vec![base, seal];
            args.extend(batch);
            self.sh(APPLY, &args, 0).await?;
        }
        Ok(())
    }

    /// An overlay volume over `lowers` (bottom first) for `part` (`ws` or `cache`), with a run's
    /// writable layer when `upper` names one.
    async fn overlay(&self, name: &str, lowers: &[String], part: &str, upper: Option<&str>) -> anyhow::Result<()> {
        let root = self.root().await?;
        let lower = lowers.iter().rev().map(|l| format!("{root}/layers/{l}/{part}")).collect::<Vec<_>>().join(":");
        let mut o = format!("lowerdir={lower}");
        if let Some(run) = upper {
            o.push_str(&format!(",upperdir={root}/runs/{run}/{part}/up,workdir={root}/runs/{run}/{part}/work"));
        }
        o.push_str(&format!(",{MOUNT_OPTIONS}"));
        // The kernel takes mount options up to a page.
        anyhow::ensure!(o.len() < 4000, "{} layers don't fit one mount", lowers.len());
        self.engine.volume_create(name, Some(json!({ "type": "overlay", "device": "overlay", "o": o })), self.labels("ci")).await
    }

    fn run_volumes(&self, run: &str) -> [String; 2] {
        [format!("{}-run-{run}-ws", self.prefix), format!("{}-run-{run}-cache", self.prefix)]
    }

    async fn remove_volumes(&self, names: &[String]) {
        for v in names {
            if let Err(e) = self.engine.volume_remove(v).await {
                tracing::warn!(volume = %v, error = %format!("{e:#}"), "roll CI: couldn't remove a volume");
            }
        }
    }

    /// `/info`'s runtimes: `runsc` when Docker has it, unless the hardening names one.
    async fn runtime(&self) -> Option<String> {
        let h = Hardening::current();
        match &h.runtime {
            Some(r) if r.is_empty() => None,
            Some(r) => Some(r.clone()),
            None => self
                .runtime
                .get_or_init(|| async {
                    let info = self.engine.info().await.unwrap_or_default();
                    info.get("Runtimes").and_then(|r| r.get("runsc")).map(|_| "runsc".to_string())
                })
                .await
                .clone(),
        }
    }

    /// The checks' network, made if it isn't there: traffic between its containers off, and its
    /// bridge named as the network, which the deployer's rule names (docs/code/ci.md, "The
    /// host").
    async fn ensure_network(&self) -> anyhow::Result<()> {
        let net = Hardening::current().network.clone();
        self.network
            .get_or_try_init(|| async {
                let config = json!({
                    "Name": net,
                    "Driver": "bridge",
                    "Options": { "com.docker.network.bridge.enable_icc": "false", "com.docker.network.bridge.name": net },
                    "Labels": { LABEL: "network" },
                });
                self.engine.network_ensure(&config).await
            })
            .await
            .map(|_| ())
    }

    /// A job's container config: the hardening, its limits, its environment as values over the
    /// socket. No `host.docker.internal`: a check has no business with the node's host.
    async fn config(&self, job: &Job, mounts: Vec<Value>) -> anyhow::Result<Value> {
        let h = Hardening::current();
        let net = h.network.clone();
        self.ensure_network().await?;
        // The cache's variables first: the job's own env wins.
        let mut env: Vec<(String, String)> = CACHE_ENV.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        for (k, v) in &job.env {
            env.retain(|(o, _)| o != k);
            env.push((k.clone(), v.clone()));
        }
        let memory = i64::from(job.size.memory_mb) << 20;
        let mut host = json!({
            "Init": true,
            "SecurityOpt": ["no-new-privileges"],
            "CapDrop": ["ALL"],
            "CapAdd": h.caps,
            "NetworkMode": net,
            "Memory": memory,
            "MemorySwap": memory,
            "NanoCpus": i64::from(job.size.millicpus) * 1_000_000,
            "PidsLimit": 1024,
            "Mounts": mounts,
        });
        if let Some(r) = self.runtime().await {
            host["Runtime"] = r.into();
        }
        Ok(json!({
            "Image": job.image,
            "Entrypoint": ["sh"],
            "Cmd": ["-c", job.run],
            "Env": env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
            "WorkingDir": "/workspace",
            "Labels": self.labels("check"),
            "HostConfig": host,
        }))
    }

    /// Make, start and wait for a throwaway helper container with `mounts`, running `script`
    /// (a probe, flattening), and remove it.
    async fn throwaway(&self, what: &str, mounts: Vec<Value>, script: &str) -> anyhow::Result<()> {
        let code = self.throwaway_code(what, mounts, script).await?;
        anyhow::ensure!(code == 0, "{what} exited with {code}");
        Ok(())
    }

    /// [`DockerBackend::throwaway`]'s exit code.
    async fn throwaway_code(&self, what: &str, mounts: Vec<Value>, script: &str) -> anyhow::Result<i64> {
        let name = format!("{}-{what}-{}", self.prefix, random_suffix());
        let config = json!({ "Image": HELPER_IMAGE, "Cmd": ["sh", "-c", script], "Labels": self.labels("ci"), "HostConfig": self.helper_host(mounts) });
        let r = async {
            self.engine.create(&name, &config).await?;
            self.engine.start(&name).await?;
            self.engine.wait(&name).await
        }
        .await;
        let _ = self.engine.remove(&name).await;
        r
    }
}

/// How long a run reads its job's output to the end once the job has ended, before it removes the
/// container (which ends the stream, and with it whatever Docker hadn't sent yet).
///
/// Docker sends a frame per line, so its rate is in lines: a local daemon sent 2,000,000 lines
/// (26 MB) of a finished container's log in 8.3 s at load 30-40 (about 240,000 lines a second).
/// The log takes at most 16 MiB and the 64 KiB past it, and reading stops once it has them: about
/// 1.3 million lines of 13 bytes, under 6 s at that rate. 60 s covers a daemon ten times slower;
/// past it (or lines shorter still) the log says it stops short. A daemon that sends nothing for
/// `stall` is stuck, and a runner's slot isn't held for it.
#[derive(Clone, Copy, Debug)]
pub struct Drain {
    /// After the job exited.
    pub ended: Duration,
    /// After roll killed it (its timeout, a person's stop): what it printed up to the kill. A
    /// person waits on the stop's answer, so this is shorter.
    pub killed: Duration,
    /// Nothing more came for this long: the daemon is stuck.
    pub stall: Duration,
}

impl Default for Drain {
    fn default() -> Drain {
        Drain { ended: Duration::from_secs(60), killed: Duration::from_secs(10), stall: Duration::from_secs(10) }
    }
}

/// How far a job's output was read.
enum Drained {
    /// To its end: Docker sent all of it.
    End,
    /// Until the run's log was full: past that only the output's end matters (the summary's).
    Full,
    /// The stream broke (or couldn't be opened) before its end.
    Broke(String),
    /// It hadn't ended within the drain's bounds: why.
    Late(String),
}

/// The job's output into its tail (and run log) until the stream ends, breaks, or the log is
/// full. Docker's stream is read as fast as the log takes it; nothing is dropped on the way.
async fn forward(rx: Result<tokio::sync::mpsc::Receiver<anyhow::Result<Bytes>>, String>, tail: &Mutex<Tail>, read: &AtomicU64) -> Drained {
    let mut rx = match rx {
        Ok(rx) => rx,
        Err(e) => return Drained::Broke(e),
    };
    loop {
        match rx.recv().await {
            None => return Drained::End,
            Some(Err(e)) => return Drained::Broke(format!("{e:#}")),
            Some(Ok(b)) => {
                read.fetch_add(b.len() as u64, Ordering::Relaxed);
                let mut t = tail.lock();
                t.push(&b);
                if t.full() {
                    return Drained::Full;
                }
            }
        }
    }
}

/// Lines and bytes of an output's end read for a summary when the stream wasn't read to its end.
const END_LINES: usize = 200;
const END_BYTES: usize = 64 << 10;

fn volume(source: &str, target: &str, read_only: bool) -> Value {
    json!({ "Type": "volume", "Source": source, "Target": target, "ReadOnly": read_only, "VolumeOptions": { "NoCopy": true } })
}

fn status(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<DockerError>().map(|d| d.status)
}

/// The TCP ports the host listens on at `gateway` or on every address (`/proc/net/tcp`, and
/// `tcp6`'s, which take IPv4 too), lowest first, at most [`HOST_PROBE_PORTS`]: what a check could
/// reach there. Nothing where roll can't read them.
fn host_listeners(gateway: std::net::IpAddr) -> Vec<u16> {
    use std::io::Read;
    let gw4 = match gateway {
        std::net::IpAddr::V4(v) => format!("{:08X}", u32::from_le_bytes(v.octets())),
        std::net::IpAddr::V6(_) => String::new(),
    };
    let mut ports = Vec::new();
    for (file, any) in [("/proc/net/tcp", "00000000"), ("/proc/net/tcp6", "00000000000000000000000000000000")] {
        let mut text = String::new();
        // Bounded: a busy host's table can be long; the listening sockets come first in it.
        if std::fs::File::open(file).and_then(|f| f.take(16 << 20).read_to_string(&mut text)).is_err() {
            continue;
        }
        for line in text.lines().skip(1) {
            let mut f = line.split_whitespace();
            let (Some(_), Some(local), Some(_), Some(state)) = (f.next(), f.next(), f.next(), f.next()) else { continue };
            let Some((addr, port)) = local.split_once(':') else { continue };
            if state != "0A" || !(addr == any || (!gw4.is_empty() && addr == gw4)) {
                continue;
            }
            if let Ok(p) = u16::from_str_radix(port, 16) {
                ports.push(p);
            }
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports.truncate(HOST_PROBE_PORTS);
    ports
}

fn is_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[async_trait]
impl Backend for DockerBackend {
    fn name(&self) -> &'static str {
        "docker"
    }

    async fn ready(&self) -> anyhow::Result<()> {
        self.helper().await?;
        // A probe of everything a run needs, with the options runs get: an overlay volume over a
        // layer, a whiteout the helper makes hiding a file of it (under userns-remap containers
        // can't `mknod`), a container's write landing in the writable layer, and a directory it
        // renames copied up whole (a redirect would hide its children from the listing).
        let probe = format!("{}-probe", self.prefix);
        let id = format!("probe{}", &random_suffix()[..6]);
        self.dirs(&[(format!("runs/{id}/l/ws"), 0o755), (format!("runs/{id}/ws/up"), 0o755), (format!("runs/{id}/ws/work"), 0o700)]).await?;
        let r = async {
            let root = self.root().await?;
            let dir = format!("/s/runs/{id}");
            self.sh("touch \"$1/l/ws/gone\" && mkdir \"$1/l/ws/d\" && touch \"$1/l/ws/d/a\"", &[dir.as_str()], 0).await?;
            self.apply(&format!("/s/runs/{id}/ws/up"), &["gone".to_string()], None).await?;
            let o = format!("lowerdir={root}/runs/{id}/l/ws,upperdir={root}/runs/{id}/ws/up,workdir={root}/runs/{id}/ws/work,{MOUNT_OPTIONS}");
            self.engine.volume_create(&probe, Some(json!({ "type": "overlay", "device": "overlay", "o": o })), self.labels("ci")).await?;
            let code = self.throwaway_code("probe", vec![volume(&probe, "/m", false)], PROBE).await?;
            anyhow::ensure!(code == 0, "{}", probe_failure(code));
            self.sh("test -f \"$1/ws/up/f\" && test -f \"$1/ws/up/e/a\"", &[dir.as_str()], 0)
                .await
                .map_err(|_| anyhow::anyhow!("a write or a directory's rename through an overlay volume didn't land whole in its upper layer"))?;
            anyhow::Ok(())
        }
        .await;
        self.remove_volumes(&[probe]).await;
        let dir = format!("/s/runs/{id}");
        let _ = self.sh("rm -rf \"$1\"", &[dir.as_str()], 0).await;
        r
    }

    async fn prefetch(&self) -> anyhow::Result<()> {
        if !self.engine.image_present(HELPER_IMAGE).await? {
            self.engine.pull(HELPER_IMAGE).await?;
        }
        Ok(())
    }

    fn max_lowers(&self) -> usize {
        // Each lower is `<root>/layers/<16 hex>/cache:` in a page of options, with the upper's
        // and work directory's paths.
        let root = self.root.get().map_or(64, String::len);
        (4000 - 2 * (root + 48)) / (root + 32)
    }

    async fn ensure_image(&self, image: &str) -> Result<String, Couldnt> {
        // Never the name: what its registry gives anyone, by digest. Only then is the daemon
        // asked, so it never dials a host the node doesn't pull from.
        let pinned = self.images.pin(image).await?;
        let present = self.engine.image_present(&pinned).await.map_err(|e| Couldnt::roll(format!("{e:#}")))?;
        if present {
            return Ok(pinned);
        }
        match self.engine.pull(&pinned).await {
            Ok(()) => Ok(pinned),
            // The registry says it doesn't exist or isn't ours, or the name isn't one: Docker's
            // status, or the same refusals the CLI path reads (`docker::image_refused`).
            Err(e) if matches!(status(&e), Some(400 | 401 | 403 | 404)) || e.downcast_ref::<DockerError>().is_some_and(|d| crate::docker::image_refused(&d.message)) => {
                Err(Couldnt::spec(About::Image, format!("pulling {image}: {e:#}")))
            }
            Err(e) => Err(Couldnt::roll(format!("pulling {image}: {e:#}"))),
        }
    }

    async fn host_open(&self) -> anyhow::Result<Host> {
        self.ensure_network().await?;
        let net = Hardening::current().network.clone();
        let Some(gw) = self.engine.network_gateway(&net).await? else {
            return Ok(Host::Unknown(format!("the network {net} has no IPv4 gateway")));
        };
        let ip: std::net::IpAddr = gw.parse()?;
        // roll's own listener on the gateway: whether the host answers on a port nothing
        // allowed. It fails where roll doesn't share the daemon's host network.
        let listener = match tokio::net::TcpListener::bind((ip, 0)).await {
            Ok(l) => l,
            Err(e) => return Ok(Host::Unknown(format!("roll can't listen on the checks' gateway {gw} ({e}): it doesn't run in the Docker host's network"))),
        };
        let own = listener.local_addr()?.port();
        let accept = tokio::spawn(async move { while listener.accept().await.is_ok() {} });
        let mut ports = host_listeners(ip);
        ports.retain(|p| *p != own);
        ports.truncate(HOST_PROBE_PORTS - 1);
        ports.insert(0, own);
        let r = async {
            if !self.engine.image_present(HELPER_IMAGE).await? {
                self.engine.pull(HELPER_IMAGE).await?;
            }
            let name = format!("{}-hostprobe-{}", self.prefix, random_suffix());
            let args: Vec<String> = ports.iter().map(u16::to_string).collect();
            let mut cmd: Vec<&str> = vec!["sh", "-c", HOST_PROBE, "sh", &gw];
            cmd.extend(args.iter().map(String::as_str));
            // A check's network and nothing of the helper's: no capabilities, no mounts.
            let host = json!({ "Init": true, "NetworkMode": net, "ReadonlyRootfs": true, "SecurityOpt": ["no-new-privileges"], "CapDrop": ["ALL"] });
            let config = json!({ "Image": HELPER_IMAGE, "Cmd": cmd, "Labels": self.labels("ci"), "HostConfig": host });
            let out = async {
                self.engine.create(&name, &config).await?;
                self.engine.start(&name).await?;
                self.engine.wait(&name).await?;
                self.engine.logs_end(&name, HOST_PROBE_PORTS, 4096).await
            }
            .await;
            let _ = self.engine.remove(&name).await;
            out
        }
        .await;
        accept.abort();
        let mut open: Vec<u16> = String::from_utf8_lossy(&r?).lines().filter_map(|l| l.trim().parse().ok()).filter(|p| ports.contains(p)).collect();
        open.sort_unstable();
        open.dedup();
        Ok(match open.as_slice() {
            [] => Host::Closed,
            _ if open.contains(&own) => Host::Open(format!("any port of its address on the checks' network, {gw}: roll's own listener there answered")),
            [p] => Host::Open(format!("port {p} at {gw}")),
            ps => Host::Open(format!("ports {} at {gw}", ps.iter().map(u16::to_string).collect::<Vec<_>>().join(", "))),
        })
    }

    async fn abort(&self, name: &str) {
        if let Err(e) = self.engine.remove(name).await {
            tracing::warn!(container = %name, error = %format!("{e:#}"), "roll CI: couldn't remove a dropped run's container");
        }
    }

    async fn run(&self, name: &str, job: &Job, fs: Fs<'_>, tail: Arc<Mutex<Tail>>) -> Finished {
        let preparing = Instant::now();
        let failed = |c: Couldnt| Finished { end: End::Couldnt(c), prepare: preparing.elapsed(), run: Duration::ZERO };
        let (mounts, tar) = match fs {
            Fs::Layered { run, lowers } => {
                let [ws, cache] = self.run_volumes(run);
                let (a, b) = tokio::join!(self.overlay(&ws, &lowers, "ws", Some(run)), self.overlay(&cache, &lowers, "cache", Some(run)));
                if let Err(e) = a.and(b) {
                    return failed(Couldnt::roll(format!("making its volumes: {e:#}")));
                }
                (vec![volume(&ws, "/workspace", false), volume(&cache, CACHE_DIR, false)], None)
            }
            Fs::Copied(tar) => (Vec::new(), Some(tar)),
        };
        let config = match self.config(job, mounts).await {
            Ok(c) => c,
            Err(e) => return failed(Couldnt::roll(format!("{e:#}"))),
        };
        let id = match self.engine.create(name, &config).await {
            Ok(id) => id,
            Err(e) => return failed(Couldnt::roll(format!("creating its container: {e:#}"))),
        };
        if let Some(tar) = tar
            && let Err(e) = self.engine.archive(&id, "/workspace", tar).await
        {
            let _ = self.engine.remove(&id).await;
            return failed(Couldnt::roll(format!("copying the tree in: {e:#}")));
        }
        let prepare = preparing.elapsed();
        let running = Instant::now();
        if let Err(e) = self.engine.start(&id).await {
            // Docker says why in the container's state: 126 and 127 are its own codes for a
            // command it can't run (the image has no usable `sh`); anything else is roll's.
            let state = self.engine.state(&id).await.ok().flatten();
            let _ = self.engine.remove(&id).await;
            let why = format!("Docker couldn't start it: {e:#}");
            let c = match state {
                Some(s) => crate::docker::start_refused(s.exit_code, &s.error, why),
                None => Couldnt::roll(why),
            };
            return Finished { end: End::Couldnt(c), prepare, run: Duration::ZERO };
        }
        let stream = self.engine.logs(&id).await.map_err(|e| format!("roll couldn't open it: {e:#}"));
        let read = AtomicU64::new(0);
        let forward = forward(stream, &tail, &read);
        tokio::pin!(forward);
        // A person's stop, when the output goes to a run's log.
        let mut stopping = tail.lock().stopping();
        let stopped = async {
            if let Some(rx) = stopping.as_mut()
                && rx.wait_for(|s| *s).await.is_ok()
            {
                return;
            }
            std::future::pending::<()>().await
        };
        // The end comes from Docker's wait, never from the log stream; `true`: the container was
        // removed under it.
        let waited = async {
            let gone = || (End::Couldnt(Couldnt::roll("its container went away while it ran".into())), true);
            let ended = |s: crate::engine::State| (if s.oom_killed { End::OutOfMemory } else { End::Exited(s.exit_code) }, false);
            let waited = tokio::select! {
                w = tokio::time::timeout(job.timeout, self.engine.wait(&id)) => w,
                () = stopped => return (End::Stopped, false),
            };
            match waited {
                Ok(Ok(code)) => match self.engine.state(&id).await {
                    Ok(Some(s)) if s.oom_killed => (End::OutOfMemory, false),
                    // Removed under it: its code is Docker's kill, not the job's.
                    Ok(None) => gone(),
                    _ => (End::Exited(code), false),
                },
                Ok(Err(e)) => match self.engine.state(&id).await {
                    Ok(None) => gone(),
                    Ok(Some(s)) if !s.running => ended(s),
                    _ => (End::Couldnt(Couldnt::roll(format!("waiting for it: {e:#}"))), false),
                },
                // A timeout only when it was still running in its container.
                Err(_) => match self.engine.state(&id).await {
                    Ok(Some(s)) if s.running => (End::TimedOut, false),
                    Ok(Some(s)) => ended(s),
                    Ok(None) => gone(),
                    Err(e) => (End::Couldnt(Couldnt::roll(format!("reading its state: {e:#}"))), false),
                },
            }
        };
        tokio::pin!(waited);
        let mut drained = None;
        let (end, gone) = loop {
            tokio::select! {
                e = &mut waited => break e,
                d = &mut forward, if drained.is_none() => drained = Some(d),
            }
        };
        let run = running.elapsed();
        // Still running (its timeout, a person's stop): killed, so its stream ends with what it
        // printed up to the kill. Then the stream is read to its end before the container goes:
        // removing it ends the stream, and whatever Docker hadn't sent yet with it.
        let killed = matches!(end, End::TimedOut | End::Stopped);
        if killed && let Err(e) = self.engine.kill(&id).await {
            tracing::warn!(container = %name, error = %format!("{e:#}"), "roll CI: couldn't kill a check's container");
        }
        let drained = match drained {
            Some(d) => d,
            None => {
                let bound = if killed { self.drain.killed } else { self.drain.ended };
                let deadline = Instant::now() + bound;
                let mut seen = read.load(Ordering::Relaxed);
                loop {
                    let wait = self.drain.stall.min(deadline.saturating_duration_since(Instant::now()));
                    if let Ok(d) = tokio::time::timeout(wait, &mut forward).await {
                        break d;
                    }
                    let now = read.load(Ordering::Relaxed);
                    if now == seen {
                        break Drained::Late(format!("Docker sent nothing more of the job's output for {} s", self.drain.stall.as_secs_f64()));
                    }
                    if Instant::now() >= deadline {
                        break Drained::Late(format!("Docker hadn't sent all of the job's output {} s after it ended", bound.as_secs_f64()));
                    }
                    seen = now;
                }
            }
        };
        let short = match &drained {
            _ if gone => Some("the job's container went away while it ran, so what it printed after roll last read it is gone".to_string()),
            Drained::End | Drained::Full => None,
            Drained::Broke(e) => Some(format!("Docker's stream of the job's output broke before its end ({e})")),
            Drained::Late(why) => Some(why.clone()),
        };
        // Not read to its end: the summary takes the output's true end from Docker's copy.
        if !gone && (short.is_some() || matches!(drained, Drained::Full)) {
            match self.engine.logs_end(&id, END_LINES, END_BYTES).await {
                Ok(end) => tail.lock().end_with(&end),
                Err(e) => tracing::warn!(container = %name, error = %format!("{e:#}"), "roll CI: couldn't read the end of a check's output"),
            }
        }
        if let Some(why) = short {
            tracing::warn!(container = %name, why = %why, "roll CI: a check's log stops short of its output");
            tail.lock().short(&why);
        }
        if let Err(e) = self.engine.remove(&id).await {
            tracing::warn!(container = %name, error = %format!("{e:#}"), "roll CI: couldn't remove a check's container");
        }
        Finished { end, prepare, run }
    }

    async fn new_upper(&self, run: &str, files: TarIn, whiteouts: &[String]) -> anyhow::Result<()> {
        let r = format!("runs/{run}");
        // The cache's top is world-writable, for images that run as another user.
        self.dirs(&[(r.clone(), 0o755), (format!("{r}/ws/up"), 0o755), (format!("{r}/ws/work"), 0o700), (format!("{r}/cache/up"), 0o1777), (format!("{r}/cache/work"), 0o700)]).await?;
        let helper = self.helper().await?;
        let up = format!("{S}/{r}/ws/up");
        self.engine.archive(&helper, &up, files).await?;
        if !whiteouts.is_empty() {
            self.apply(&up, whiteouts, None).await?;
        }
        Ok(())
    }

    async fn list_upper(&self, run: &str) -> anyhow::Result<Vec<Listed>> {
        let root = format!("{S}/runs/{run}/ws/up");
        let out = self.sh(LIST, &["", root.as_str()], LISTING_MAX).await.map_err(|e| match e.downcast_ref::<TooMuch>() {
            Some(_) => TooBig(format!("its layer lists more than {} MiB of paths", LISTING_MAX >> 20)).into(),
            None => e,
        })?;
        layers::parse_listing(&out, &root).ok_or_else(|| anyhow::anyhow!("the run's layer holds names roll can't read"))
    }

    async fn upper_usage(&self, run: &str) -> anyhow::Result<super::Usage> {
        let (ws, cache) = (format!("{S}/runs/{run}/ws/up"), format!("{S}/runs/{run}/cache/up"));
        usage_of(&self.sh(APPARENT, &[ws.as_str(), cache.as_str()], 64).await?)
    }

    async fn list_merged(&self, run: &str, dirs: &[String]) -> anyhow::Result<Vec<Listed>> {
        anyhow::ensure!(dirs.iter().map(|d| d.len() + 4).sum::<usize>() < 1 << 20, "too many directories to list");
        let [ws, _] = self.run_volumes(run);
        let name = format!("{}-look-{}", self.prefix, random_suffix());
        let config = json!({ "Image": HELPER_IMAGE, "Cmd": ["sleep", "600"], "Labels": self.labels("ci"), "HostConfig": self.helper_host(vec![volume(&ws, "/m", true)]) });
        let r = async {
            self.engine.create(&name, &config).await?;
            self.engine.start(&name).await?;
            let roots: Vec<String> = dirs.iter().map(|d| format!("/m/{d}")).collect();
            let mut cmd = vec!["sh", "-c", LIST, "sh", "-maxdepth 1"];
            cmd.extend(roots.iter().map(String::as_str));
            let (code, out) = self.engine.exec(&name, &cmd, LISTING_MAX).await?;
            anyhow::ensure!(code == 0, "listing the run's workspace exited with {code}");
            layers::parse_listing(&out, "/m").ok_or_else(|| anyhow::anyhow!("the run's workspace holds names roll can't read"))
        }
        .await;
        let _ = self.engine.remove(&name).await;
        r
    }

    async fn keep_upper(&self, run: &str, layer: &str) -> anyhow::Result<()> {
        self.remove_volumes(&self.run_volumes(run)).await;
        let script = r#"set -e; r=/s/runs/$1; l=/s/layers/$2
mkdir "$l"; mv "$r/ws/up" "$l/ws"; mv "$r/cache/up" "$l/cache"; rm -rf "$r"; touch "$l/ok""#;
        self.sh(script, &[run, layer], 0).await.map(|_| ())
    }

    async fn drop_upper(&self, run: &str) {
        self.remove_volumes(&self.run_volumes(run)).await;
        if let Err(e) = self.sh("rm -rf \"/s/runs/$1\"", &[run], 0).await {
            tracing::warn!(run, error = %format!("{e:#}"), "roll CI: couldn't remove a run's layer");
        }
    }

    async fn put_layer(&self, layer: &str, files: TarIn, whiteouts: &[String]) -> anyhow::Result<()> {
        let l = format!("layers/{layer}");
        self.dirs(&[(l.clone(), 0o755), (format!("{l}/ws"), 0o755), (format!("{l}/cache"), 0o1777)]).await?;
        let helper = self.helper().await?;
        let ws = format!("{S}/{l}/ws");
        self.engine.archive(&helper, &ws, files).await?;
        let seal = format!("{S}/{l}/ok");
        self.apply(&ws, whiteouts, Some(seal.as_str())).await
    }

    async fn flatten(&self, lowers: &[String], layer: &str) -> anyhow::Result<()> {
        anyhow::ensure!(lowers.len() >= 2, "one layer is flat already");
        let tag = random_suffix();
        let vols = [format!("{}-flat-{tag}-ws", self.prefix), format!("{}-flat-{tag}-cache", self.prefix)];
        let r = async {
            self.overlay(&vols[0], lowers, "ws", None).await?;
            self.overlay(&vols[1], lowers, "cache", None).await?;
            let l = format!("/s/layers/{layer}");
            let script = format!("set -e; mkdir -p {l}/ws {l}/cache; cp -a /m/ws/. {l}/ws/; cp -a /m/cache/. {l}/cache/; chmod 1777 {l}/cache; touch {l}/ok");
            self.throwaway("flat", vec![volume(&self.store(), S, false), volume(&vols[0], "/m/ws", true), volume(&vols[1], "/m/cache", true)], &script).await
        }
        .await;
        self.remove_volumes(&vols).await;
        r
    }

    async fn drop_layer(&self, layer: &str) {
        if !is_id(layer) {
            return;
        }
        if let Err(e) = self.sh("rm -rf \"/s/layers/$1\"", &[layer], 0).await {
            tracing::warn!(layer, error = %format!("{e:#}"), "roll CI: couldn't remove a layer");
        }
    }

    async fn layers(&self) -> anyhow::Result<Vec<String>> {
        // No store yet (a node that never ran a warm check, as most of roll's own test daemons):
        // nothing to adopt, and nothing made to find that out.
        if !self.has_store().await? {
            return Ok(Vec::new());
        }
        let out = self.sh("cd /s/layers && for d in *; do [ -f \"$d/ok\" ] && printf '%s\\n' \"$d\"; done; true", &[], 1 << 20).await?;
        Ok(String::from_utf8_lossy(&out).lines().filter(|l| is_id(l)).map(str::to_string).collect())
    }

    async fn remove_leftovers(&self) {
        let helper = self.helper_name();
        let label = self.ours();
        for c in self.engine.containers(&label).await.unwrap_or_default().into_iter().filter(|c| *c != helper) {
            let _ = self.engine.remove(&c).await;
        }
        let store = self.store();
        let vols: Vec<String> = self.engine.volumes(&label).await.unwrap_or_default().into_iter().filter(|v| *v != store).collect();
        self.remove_volumes(&vols).await;
        if self.engine.state(&helper).await.ok().flatten().is_none() {
            return;
        }
        let script = "rm -rf /s/runs/*; for d in /s/layers/*; do [ -f \"$d/ok\" ] || rm -rf \"$d\"; done; true";
        if let Err(e) = self.sh(script, &[], 0).await {
            tracing::warn!(error = %format!("{e:#}"), "roll CI: couldn't clear what runs left");
        }
    }

    async fn usage(&self) -> Option<super::Usage> {
        // Nothing to measure, and nothing made to measure it, where no warm check ran yet.
        if !self.has_store().await.ok()? {
            return Some(super::Usage::default());
        }
        usage_of(&self.sh(APPARENT, &["/s"], 64).await.ok()?).ok()
    }
}
