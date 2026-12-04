//! Runners as containers on this host. A runner is a long-lived container of the check's image,
//! hardened as single-use check containers are ([`crate::docker::Hardening`]), that runs nothing
//! but a shell waiting on its input; each job is a `docker exec` into it.
//!
//! The image is the user's: nothing is assumed in it but `sh`. What roll needs inside comes from
//! a read-only volume of its own at `/roll/tools`: a static busybox (tar, find, stat, awk), and
//! Docker's init (`/sbin/docker-init`, tini) starts each job as a child subreaper, so whatever a
//! job leaves running stays in its process tree, where its end (or its timeout) finds it.
//!
//! One exec per job does its sync and starts it: the removals and the directories to check
//! come first on its input, then a tar of what to write; the first line it prints says the sync
//! is done. After the job a second exec scans its slot (off the job's critical path when it
//! passed). A slot's tree is at `/workspace/<n>`, its bookkeeping under `/workspace/.roll`.

use super::sync::{self, Plan, Prunes, Scan, TarOut, Writes};
use super::{After, Backend, Key, PoolJob, Size, Started, SyncKind};
use crate::docker::{self as cli, Hardening, LABEL, docker, docker_reads, home_label, private_env_file};
use anyhow::{Context, bail};
use async_trait::async_trait;
use bytes::Bytes;
use code_control::Tree;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// The static busybox roll's scripts use, from its own image.
pub const TOOLS_IMAGE: &str = "busybox:1.37-musl";
const TOOLS_VOLUME: &str = "roll-code-tools-1.37-musl";
const BUSYBOX: &str = "/roll/tools/busybox";
/// Processes a runner may have, all its jobs together.
const PIDS: u32 = 4096;
/// The most of a removal or check list: past it, a fresh copy.
const LIST_MAX: usize = 32 << 20;

/// Shared by the wrapper and the stop: end a process tree (`$1`, sparing `$2` and what it
/// runs). Everything in it is stopped first, until no new process appears, so nothing forks
/// past the kill. Pure busybox: `/proc`, `kill`.
const TREE: &str = r#"B=/roll/tools/busybox
kids() { $B cat /proc/[0-9]*/stat 2>/dev/null | $B awk -v root="$1" -v skip="$2" '{ r=$0; sub(/.*\) /, "", r); split(r, f, " "); par[$1]=f[2] } END { n=1; q[1]=root; for (i=1; i<=n; i++) for (c in par) if (par[c]==q[i] && c!=skip && !(c in seen)) { seen[c]=1; q[++n]=c; printf "%s ", c } }'; }
end_tree() {
  i=0
  while [ $i -lt 100 ]; do
    pids=$(kids "$1" "$2")
    [ -z "$pids" ] && return 0
    kill -STOP $pids 2>/dev/null
    new=0
    for p in $(kids "$1" "$2"); do case " $pids " in *" $p "*) ;; *) new=1 ;; esac; done
    if [ $new = 0 ]; then kill -KILL $pids 2>/dev/null; kill -CONT $pids 2>/dev/null; fi
    i=$((i+1))
  done
}
starttime() { $B awk '{ r=$0; sub(/.*\) /, "", r); split(r, f, " "); print f[20] }' "/proc/$1/stat" 2>/dev/null; }
"#;

/// A job: sync its slot, run it, end what it left running. Arguments: slot, mode (delta, full,
/// fresh), changeset, removal list bytes, check list bytes, whether a tar follows, the command.
const WRAPPER: &str = r#"
slot=$1 mode=$2 cs=$3 nrm=$4 nchk=$5 tar=$6 run=$7
c=/workspace/.roll d=/workspace/$1
refuse() { echo "roll-sync refused: $1"; exit 213; }
$B mkdir -p "$c" || refuse "no control directory"
$B rm -f "$c/$slot.cs" "$c/$slot.status" "$c/$slot.pid" || refuse "no control files"
if [ "$mode" = fresh ]; then $B rm -rf "$d" || refuse "couldn't empty the slot"; fi
$B mkdir -p "$d" && cd "$d" || refuse "no slot directory"
if [ "$nrm" -gt 0 ]; then $B dd bs="$nrm" count=1 iflag=fullblock 2>/dev/null > "$c/$slot.rm" || refuse "reading the removals"; fi
if [ "$nchk" -gt 0 ]; then
  $B dd bs="$nchk" count=1 iflag=fullblock 2>/dev/null > "$c/$slot.chk" || refuse "reading the checks"
  $B xargs -0 $B sh -c 'for p; do if [ -L "$p" ] || { [ -e "$p" ] && [ ! -d "$p" ]; }; then exit 1; fi; done' x < "$c/$slot.chk" || refuse "a directory on the way is a symlink or a file"
fi
if [ "$nrm" -gt 0 ]; then $B xargs -0 $B rm -rf -- < "$c/$slot.rm" || refuse "removing"; fi
if [ "$tar" = 1 ]; then $B tar -x -m -o -f - || refuse "writing"; fi
$B rm -f "$c/$slot.rm" "$c/$slot.chk"
# The stamp in a clock tick of its own (file times are tick-grained): what the sync wrote is
# older, whatever the job writes is as new or newer.
: > "$c/$slot.pre" && pre=$($B stat -c %z "$c/$slot.pre") || refuse "no stamp"
i=0
while [ $i -lt 100 ]; do
  $B rm -f "$c/$slot.stamp" && : > "$c/$slot.stamp" || refuse "no stamp"
  [ "$($B stat -c %z "$c/$slot.stamp")" != "$pre" ] && break
  i=$((i+1))
done
echo "$cs" > "$c/$slot.cs" || refuse "no stamp"
echo "$PPID $(starttime $PPID)" > "$c/$slot.pid"
oom() { $B awk '$1=="oom_kill" { print $2; exit }' /sys/fs/cgroup/memory.events 2>/dev/null || $B awk '$1=="oom_kill" { print $2; exit }' /sys/fs/cgroup/memory/memory.oom_control 2>/dev/null; }
before=$(oom)
echo "roll-sync ok"
sh -c "$run" < /dev/null
code=$?
end_tree "$PPID" "$$"
echo "$code $before $(oom)" > "$c/$slot.status"
exit $code
"#;

/// End the job in slot `$1`: the tree under its init, if that's still the one it recorded.
const STOP: &str = r#"
read -r root start < "/workspace/.roll/$1.pid" || exit 0
[ -n "$root" ] && [ "$(starttime "$root")" = "$start" ] || exit 0
end_tree "$root" ""
"#;

/// What changed in slot `$1` since its sync (everything with `$2` = 1), its last job's status,
/// its changeset; the rest of the arguments skip directories (`find` arguments).
const SCAN: &str = r#"B=/roll/tools/busybox
export TZ=UTC0
c=/workspace/.roll slot=$1 all=$2
shift 2
echo "status $($B cat "$c/$slot.status" 2>/dev/null)"
cs=$($B cat "$c/$slot.cs" 2>/dev/null)
echo "cs $cs"
cd "/workspace/$slot" 2>/dev/null || { echo noslot; echo end; exit 0; }
s=
if [ "$all" != 1 ] && [ -n "$cs" ]; then s=$($B stat -c %z "$c/$slot.stamp" 2>/dev/null) || s=; fi
$B find . -xdev "$@" -exec $B stat -c '%z|%F|%n' {} + | $B awk -v s="$s" '{ i=index($0, "|"); z=substr($0, 1, i-1); r=substr($0, i+1); j=index(r, "|"); t=substr(r, 1, j-1); p=substr(r, j+1); d=p; sub(/\/[^\/]*$/, "", d); if (s == "" || z >= s) { print "C|" t "|" p; if (t == "directory") ch[p]=1 } else if (d in ch) print "E|" t "|" p }'
echo end
"#;

/// A slot's sync state on this host.
#[derive(Clone, Debug)]
enum Slot {
    /// Never written (a runner this process made).
    Empty,
    /// What a scan after its last job found.
    Scanned(Scan, Prunes),
    /// A job is in it, or it went wrong: copy it fresh.
    Unknown,
}

/// Runners as Docker containers ([`super::Backend`]).
#[derive(Default)]
pub struct DockerRunners {
    slots: Mutex<HashMap<(String, usize), Slot>>,
    /// Runners this process made; others' slots are scanned before their first job.
    made: Mutex<HashSet<String>>,
    tools: tokio::sync::OnceCell<()>,
}

/// The cache volume of a repo's runners.
fn cache_volume(repo: &str) -> String {
    let safe: String = repo.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).take(60).collect();
    format!("roll-code-cache-{safe}")
}

/// `docker exec`: its process, stdin piped when asked, output piped. Values go in the CLI's
/// environment and are passed by name.
fn exec(runner: &str, env: &[(String, String)], stdin: bool, cmd: &[&str]) -> anyhow::Result<(tokio::process::Child, Option<tempfile::NamedTempFile>)> {
    let mut args: Vec<String> = vec!["exec".into()];
    if stdin {
        args.push("-i".into());
    }
    let (own, by_name): (Vec<_>, Vec<_>) = env.iter().cloned().partition(|(k, _)| docker_reads(k));
    let file = match own.is_empty() {
        true => None,
        false => Some(private_env_file(&own)?),
    };
    if let Some(f) = &file {
        args.extend(["--env-file".into(), f.path().display().to_string()]);
    }
    for (k, _) in &by_name {
        args.extend(["--env".into(), k.clone()]);
    }
    args.push(runner.into());
    args.extend(cmd.iter().map(|s| s.to_string()));
    let mut c = Command::new("docker");
    c.args(&args).stdin(if stdin { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    for (k, v) in &by_name {
        c.env(k, v);
    }
    Ok((c.spawn().context("running docker")?, file))
}

/// A quick exec's output (at most `max` bytes of stdout; more is an error) and exit code.
async fn exec_out(runner: &str, cmd: &[&str], max: usize) -> anyhow::Result<(String, i32)> {
    let (mut child, _env) = exec(runner, &[], false, cmd)?;
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let errs = tokio::spawn(async move {
        let mut b = Vec::new();
        let _ = (&mut err).take(16 << 10).read_to_end(&mut b).await;
        b
    });
    let mut buf = Vec::new();
    (&mut out).take(max as u64 + 1).read_to_end(&mut buf).await?;
    if buf.len() > max {
        let _ = child.kill().await;
        bail!("more than {max} bytes of output");
    }
    let status = child.wait().await?;
    let errs = errs.await.unwrap_or_default();
    let code = status.code().unwrap_or(-1);
    if code != 0 && buf.is_empty() {
        bail!("{}", String::from_utf8_lossy(&errs).trim());
    }
    Ok((String::from_utf8_lossy(&buf).into_owned(), code))
}

impl DockerRunners {
    pub fn new() -> DockerRunners {
        DockerRunners::default()
    }

    /// The tools volume, made once: the static busybox copied out of its image.
    async fn tools(&self) -> anyhow::Result<()> {
        self.tools
            .get_or_try_init(|| async {
                if docker(&["volume", "inspect", TOOLS_VOLUME]).await.is_ok() {
                    return Ok(());
                }
                docker(&["volume", "create", "--label", &format!("{LABEL}=tools"), TOOLS_VOLUME]).await?;
                let mount = format!("{TOOLS_VOLUME}:/t");
                let helper = format!("roll-code-tools-{}", cli::random_suffix());
                let r = docker(&["run", "--rm", "--name", &helper, "--network", "none", "-v", &mount, TOOLS_IMAGE, "cp", "/bin/busybox", "/t/busybox"]).await;
                if r.is_err() {
                    cli::remove(&helper).await;
                    let _ = docker(&["volume", "rm", "-f", TOOLS_VOLUME]).await;
                }
                r.map(|_| ())
            })
            .await
            .map(|_| ())
    }

    async fn running(runner: &str) -> bool {
        cli::running(runner).await
    }

    fn slot(&self, runner: &str, slot: usize) -> Slot {
        let key = (runner.to_string(), slot);
        match self.slots.lock().get(&key) {
            Some(s) => s.clone(),
            None if self.made.lock().contains(runner) => Slot::Empty,
            None => Slot::Unknown,
        }
    }

    fn set(&self, runner: &str, slot: usize, s: Slot) {
        self.slots.lock().insert((runner.to_string(), slot), s);
    }

    /// Scan a slot (`all`: every entry, not just what changed), skipping `prunes`.
    async fn scan(&self, runner: &str, slot: usize, all: bool, prunes: &Prunes) -> anyhow::Result<Scan> {
        let n = slot.to_string();
        let mut cmd: Vec<String> = vec![BUSYBOX.into(), "sh".into(), "-c".into(), SCAN.into(), "scan".into(), n, if all { "1" } else { "0" }.into()];
        cmd.extend(prunes.find_args());
        let argv: Vec<&str> = cmd.iter().map(String::as_str).collect();
        // A slot waits for its scan (the next job of its check too): never forever.
        let (out, _) = tokio::time::timeout(Duration::from_secs(120), exec_out(runner, &argv, sync::SCAN_MAX)).await.map_err(|_| anyhow::anyhow!("the scan took over 2 minutes"))??;
        sync::parse_scan(&out).context("a scan roll can't read")
    }

    /// What to do with a slot, from what's known of it.
    async fn plan(&self, runner: &str, slot: usize, tree: &Tree<'_>) -> anyhow::Result<Planned> {
        let (scan, prunes) = match self.slot(runner, slot) {
            Slot::Empty => return Ok(Planned::Fresh),
            Slot::Scanned(scan, prunes) => (scan, prunes),
            // Left by a previous process (or by a job that went wrong): the slot says which
            // changeset its last sync wrote (none while a sync is under way), and its stamp
            // when; what changed since is scanned as after any job.
            Slot::Unknown => match self.scan(runner, slot, false, &Prunes::default()).await {
                Ok(s) => (s, Prunes::default()),
                Err(_) => return Ok(Planned::Fresh),
            },
        };
        if scan.missing {
            return Ok(Planned::Fresh);
        }
        let Some(from) = scan.cs else { return Ok(Planned::Full(scan)) };
        if let Some(p) = sync::delta(tree, &from, &scan, &prunes).await? {
            return Ok(Planned::Ready(p));
        }
        // What the repo ignores changed: every entry looked at again.
        match self.scan(runner, slot, true, &Prunes::default()).await {
            Ok(s) if !s.missing => Ok(Planned::Full(s)),
            _ => Ok(Planned::Fresh),
        }
    }

    /// Start the wrapper with `plan`: the sync's outcome once its first line came, and the
    /// job's output and end.
    async fn launch(&self, runner: &str, slot: usize, tree: &Tree<'_>, job: &PoolJob, planned: Planned) -> anyhow::Result<Result<(Started, Prunes), String>> {
        // A whole tree comes from a work tree, leased only while it's read.
        let (checkout, plan) = match planned {
            Planned::Ready(p) => (None, p),
            whole => {
                let co = tree.checkout().await?;
                let dir = co.path().to_path_buf();
                let tracked = tokio::task::spawn_blocking(move || sync::walk(&dir)).await??;
                let p = match whole {
                    Planned::Full(scan) => sync::full(tree, &scan, &tracked).await?,
                    _ => sync::fresh(tree, &tracked).await?,
                };
                (Some(co), p)
            }
        };
        let list = |paths: &[String]| {
            let mut b = Vec::new();
            for p in paths {
                b.extend_from_slice(b"./");
                b.extend_from_slice(p.as_bytes());
                b.push(0);
            }
            b
        };
        let (rm, chk) = (list(&plan.remove), list(&plan.check));
        if rm.len() + chk.len() > LIST_MAX {
            return Ok(Err("too much to sync by difference".into()));
        }
        let mode = match plan.kind {
            SyncKind::Delta => "delta",
            SyncKind::Full => "full",
            SyncKind::Fresh => "fresh",
        };
        let has_tar = !matches!(plan.write, Writes::Nothing);
        let script = format!("{TREE}{WRAPPER}");
        let (cs, slot_s, nrm, nchk) = (code_control::cs_id(&tree.cs), slot.to_string(), rm.len().to_string(), chk.len().to_string());
        let cmd = ["/sbin/docker-init", "-s", "--", BUSYBOX, "sh", "-c", &script, "roll", &slot_s, mode, &cs, &nrm, &nchk, if has_tar { "1" } else { "0" }, &job.run];
        let (mut child, env_file) = exec(runner, &job.env, true, &cmd)?;
        let mut stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(64);
        let (marker_tx, marker_rx) = tokio::sync::oneshot::channel::<String>();
        let out = tokio::spawn(forward(stdout, tx.clone(), Some(marker_tx)));
        let err_buf = std::sync::Arc::new(Mutex::new(Vec::<u8>::new()));
        let err = tokio::spawn(forward_err(stderr, tx, err_buf.clone()));
        // Its input: the lists, then the tar.
        let mut files = 0;
        let wrote: anyhow::Result<()> = async {
            stdin.write_all(&rm).await?;
            stdin.write_all(&chk).await?;
            if has_tar {
                let mut t = TarOut::new(&mut stdin);
                match &plan.write {
                    Writes::Paths(p) => t.paths(tree, p).await?,
                    Writes::Tree => t.tree(checkout.as_ref().expect("a work tree").path()).await?,
                    Writes::Nothing => {}
                }
                files = t.files;
                t.finish().await?;
            }
            stdin.shutdown().await?;
            Ok(())
        }
        .await;
        drop(stdin);
        drop(checkout);
        let first = marker_rx.await.unwrap_or_default();
        if first != "roll-sync ok" {
            let _ = child.wait().await;
            let _ = out.await;
            let _ = err.await;
            let said = String::from_utf8_lossy(&err_buf.lock()).trim().to_string();
            let why = first.strip_prefix("roll-sync refused: ").map(str::to_string).unwrap_or_else(|| if said.is_empty() { first.clone() } else { said });
            if let Err(e) = wrote {
                return Ok(Err(format!("{why} ({e:#})")));
            }
            return Ok(Err(why));
        }
        if let Err(e) = wrote {
            // The wrapper read what it needed and started the job: whatever failed after is
            // the pipe's end.
            tracing::debug!(runner, slot, error = %format!("{e:#}"), "finishing a runner's sync input");
        }
        let synced = plan.synced(files);
        let exit = tokio::spawn(async move {
            let _env_file = env_file;
            let status = child.wait().await?;
            let _ = out.await;
            let _ = err.await;
            Ok(status.code().unwrap_or(-1))
        });
        Ok(Ok((Started { synced, output: rx, exit }, plan.prunes)))
    }
}

/// What a slot's sync will be: a plan ready to send, or a whole tree (fresh, or full over a
/// scanned slot) once the work tree is at hand.
enum Planned {
    Ready(Plan),
    Fresh,
    Full(Scan),
}

/// stdout: its first line to `marker`, the rest on.
async fn forward(mut r: tokio::process::ChildStdout, tx: tokio::sync::mpsc::Sender<Bytes>, mut marker: Option<tokio::sync::oneshot::Sender<String>>) {
    let mut first = Vec::new();
    let mut buf = vec![0u8; 32 << 10];
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let mut data = &buf[..n];
        if let Some(m) = marker.take() {
            match data.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    first.extend_from_slice(&data[..i]);
                    let _ = m.send(String::from_utf8_lossy(&first).into_owned());
                    data = &data[i + 1..];
                }
                None => {
                    if first.len() < 4096 {
                        first.extend_from_slice(data);
                    }
                    marker = Some(m);
                    continue;
                }
            }
        }
        if !data.is_empty() && tx.send(Bytes::copy_from_slice(data)).await.is_err() {
            return;
        }
    }
    if let Some(m) = marker {
        let _ = m.send(String::from_utf8_lossy(&first).into_owned());
    }
}

/// stderr: on to the job's output, and the start of it kept (why a sync was refused).
async fn forward_err(mut r: tokio::process::ChildStderr, tx: tokio::sync::mpsc::Sender<Bytes>, keep: std::sync::Arc<Mutex<Vec<u8>>>) {
    let mut buf = vec![0u8; 32 << 10];
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        {
            let mut k = keep.lock();
            if k.len() < 4096 {
                k.extend_from_slice(&buf[..n.min(4096)]);
            }
        }
        if tx.send(Bytes::copy_from_slice(&buf[..n])).await.is_err() {
            return;
        }
    }
}

#[async_trait]
impl Backend for DockerRunners {
    fn name(&self) -> &'static str {
        "docker"
    }

    async fn create(&self, name: &str, key: &Key, size: Size) -> anyhow::Result<()> {
        self.tools().await?;
        let cache = cache_volume(&key.repo);
        crate::docker::ensure_cache(&cache).await?;
        let mem = format!("{}m", size.memory_mb);
        let mut a: Vec<String> = vec!["run".into(), "-d".into(), "-i".into(), "--name".into(), name.into(), "--label".into(), format!("{LABEL}=runner")];
        if let Some(h) = home_label() {
            a.extend(["--label".into(), h]);
        }
        a.extend(["--label".into(), format!("{LABEL}.repo={}", key.repo), "--label".into(), format!("{LABEL}.image={}", key.image)]);
        if let Some(s) = &key.secrets {
            a.extend(["--label".into(), format!("{LABEL}.secrets={s}")]);
        }
        a.extend(["--label".into(), format!("{LABEL}.size={}:{}", size.millicpus, size.memory_mb)]);
        a.extend(Hardening::current().args(true).await?);
        a.extend(["--pids-limit".into(), PIDS.to_string(), "--memory".into(), mem.clone(), "--memory-swap".into(), mem, "--cpus".into(), format!("{}", size.cpus())]);
        a.extend(["--add-host".into(), "host.docker.internal:host-gateway".into()]);
        a.extend(["--volume".into(), format!("{TOOLS_VOLUME}:/roll/tools:ro"), "--volume".into(), format!("{cache}:{}", crate::isolation::CACHE_DIR)]);
        a.extend(["--workdir".into(), "/workspace".into(), "--entrypoint".into(), BUSYBOX.into(), key.image.clone(), "sh".into(), "-c".into(), "while read -r _; do :; done".into()]);
        let argv: Vec<&str> = a.iter().map(String::as_str).collect();
        docker(&argv).await?;
        // Root made /workspace; an image whose user isn't root makes its slots in it too.
        docker(&["exec", "-u", "0", name, BUSYBOX, "chmod", "1777", "/workspace"]).await?;
        self.made.lock().insert(name.to_string());
        Ok(())
    }

    async fn wake(&self, name: &str) -> anyhow::Result<()> {
        docker(&["start", name]).await.map(|_| ())
    }

    async fn sleep(&self, name: &str) -> anyhow::Result<()> {
        docker(&["stop", "-t", "2", name]).await.map(|_| ())
    }

    async fn remove(&self, name: &str) {
        cli::remove(name).await;
        self.slots.lock().retain(|(r, _), _| r != name);
        self.made.lock().remove(name);
    }

    async fn adopt(&self) -> Vec<(String, Key, Size)> {
        let mut args = vec!["ps".to_string(), "-a".into(), "--filter".into(), format!("label={LABEL}=runner"), "--format".into(), "{{.Names}}".into()];
        if let Some(h) = home_label() {
            args.extend(["--filter".into(), format!("label={h}")]);
        }
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let names = docker(&argv).await.unwrap_or_default();
        let mut out = Vec::new();
        for name in names.split_whitespace() {
            let fmt = format!("{{{{index .Config.Labels \"{LABEL}.repo\"}}}}|{{{{index .Config.Labels \"{LABEL}.image\"}}}}|{{{{index .Config.Labels \"{LABEL}.secrets\"}}}}|{{{{index .Config.Labels \"{LABEL}.size\"}}}}");
            let labels = docker(&["inspect", "-f", &fmt, name]).await.unwrap_or_default();
            let f: Vec<&str> = labels.split('|').collect();
            let size = f.get(3).and_then(|s| s.split_once(':')).and_then(|(c, m)| Some(Size { millicpus: c.parse().ok()?, memory_mb: m.parse().ok()? }));
            match (f.as_slice(), size) {
                ([repo, image, secrets, _], Some(size)) if !repo.is_empty() && !image.is_empty() => {
                    // Whatever it ran died with the process that started it.
                    if self.sleep(name).await.is_err() {
                        cli::remove(name).await;
                        continue;
                    }
                    let secrets = (!secrets.is_empty() && *secrets != "<no value>").then(|| secrets.to_string());
                    out.push((name.to_string(), Key { repo: repo.to_string(), image: image.to_string(), secrets }, size));
                }
                _ => cli::remove(name).await,
            }
        }
        out
    }

    async fn start(&self, runner: &str, slot: usize, tree: &Tree<'_>, job: &PoolJob) -> anyhow::Result<Started> {
        let planned = self.plan(runner, slot, tree).await?;
        self.set(runner, slot, Slot::Unknown);
        let first = self.launch(runner, slot, tree, job, planned).await?;
        let (started, prunes) = match first {
            Ok(s) => s,
            Err(why) => {
                // Something on disk wasn't what it should be: the slot copied fresh.
                tracing::debug!(runner, slot, why, "a runner's sync was refused; copying the slot fresh");
                match self.launch(runner, slot, tree, job, Planned::Fresh).await? {
                    Ok(s) => s,
                    Err(why) => bail!("its tree couldn't be written: {why}"),
                }
            }
        };
        self.set(runner, slot, Slot::Scanned(Scan { cs: Some(tree.cs), ..Scan::default() }, prunes));
        Ok(started)
    }

    async fn stop(&self, runner: &str, slot: usize) {
        let script = format!("{TREE}{STOP}");
        let n = slot.to_string();
        let _ = tokio::time::timeout(Duration::from_secs(60), exec_out(runner, &[BUSYBOX, "sh", "-c", &script, "stop", &n], 4096)).await;
    }

    async fn release(&self, runner: &str, slot: usize) -> After {
        let prunes = match self.slot(runner, slot) {
            Slot::Scanned(_, p) => p,
            _ => Prunes::default(),
        };
        match self.scan(runner, slot, false, &prunes).await {
            Ok(scan) => {
                let oom = match scan.status {
                    Some((_, Some(before), Some(after))) => Some(after > before),
                    _ => None,
                };
                self.set(runner, slot, Slot::Scanned(scan, prunes));
                After { oom, gone: false }
            }
            Err(e) => {
                self.set(runner, slot, Slot::Unknown);
                let gone = !Self::running(runner).await;
                if !gone {
                    tracing::debug!(runner, slot, error = %format!("{e:#}"), "scanning a runner's slot; it's copied fresh next time");
                }
                After { oom: None, gone }
            }
        }
    }

    async fn drop_cache(&self, repo: &str) {
        let _ = docker(&["volume", "rm", "-f", &cache_volume(repo)]).await;
    }
}
