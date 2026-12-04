//! Runners as containers on this host. A runner is a long-lived container of the check's image,
//! hardened as single-use check containers are ([`crate::docker::Hardening`]), that runs nothing
//! but a shell waiting on its input; each job is a `docker exec` into it.
//!
//! The image is the user's: nothing is assumed in it but `sh`. What roll needs inside comes from
//! a read-only volume of its own at `/roll/tools`: a static busybox (tar, find, stat, awk), and
//! Docker's init (`/sbin/docker-init`, tini) starts each job as a child subreaper, so whatever a
//! job leaves running stays in its process tree, where its end (or its timeout) finds it.
//!
//! Nothing a job can write is believed. The host keeps each slot's changeset, the time its last
//! sync ended and its job's process (persisted under `<home>/code/runners` so a restarted node
//! adopts them); the container keeps nothing roll reads back. One exec per job, talking with the
//! host, scans the slot against that time, takes the host's answer (removals and the directories
//! to check, then a tar of what to write), and starts the job; the first lines it prints say
//! where the job runs and when its sync ended. After every job a second exec reads the kernel's
//! own view of the runner (`/proc`, the cgroup's counters): a process outside every live job's
//! tree means something escaped, and the runner isn't reused.

use super::sync::{self, Prunes, Scan, TarOut, Writes};
use super::{After, Backend, Exit, Key, PoolJob, Size, Started, Usage};
use crate::docker::{self as cli, Hardening, LABEL, docker, docker_reads, home_label, private_env_file};
use anyhow::{Context, bail};
use async_trait::async_trait;
use bytes::Bytes;
use code_control::{Stage, Tree};
use code_store::ChangesetId;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// The static busybox roll's scripts use, from its own image.
pub const TOOLS_IMAGE: &str = "busybox:1.37-musl";
const TOOLS_VOLUME: &str = "roll-code-tools-1.37-musl";
const BUSYBOX: &str = "/roll/tools/busybox";
/// Processes a runner may have, all its jobs together.
pub const PIDS: u32 = 4096;
/// The most of a removal or check list: past it, a fresh copy.
const LIST_MAX: usize = 32 << 20;
/// The host's answer to a scan: a fixed-size line.
const ANSWER: usize = 64;

/// Shared by the job's script and the stop: end a process tree (`$1`, sparing `$2` and what it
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
  return 1
}
starttime() { $B awk '{ r=$0; sub(/.*\) /, "", r); split(r, f, " "); print f[20] }' "/proc/$1/stat" 2>/dev/null; }
events() { echo "events $($B awk '$1=="oom_kill" { print $2; exit }' /sys/fs/cgroup/memory.events 2>/dev/null) $($B awk '$1=="max" { print $2; exit }' /sys/fs/cgroup/pids.events 2>/dev/null)"; }
"#;

/// A job. Arguments: slot, mode (`scan` against `stamp`, `all`, `fresh`), stamp, the command, the
/// token of its last line, then `find` arguments that skip directories. It prints where it runs,
/// scans, takes the host's answer on its input, syncs, prints when the sync ended and the
/// runner's counters, then `roll-sync ok`, and runs the job.
const RUN: &str = r#"
slot=$1 mode=$2 stamp=$3 run=$4 token=$5
shift 5
c=/workspace/.roll d=/workspace/$slot
export TZ=UTC0
refuse() { echo "roll-sync refused: $1"; exit 213; }
echo "pid $PPID $(starttime $PPID)"
$B mkdir -p "$c" || refuse "no control directory"
if [ "$mode" = fresh ] || [ -L "$d" ]; then $B rm -rf "$d" || refuse "couldn't empty the slot"; fi
if [ -d "$d" ]; then
  cd "$d" || refuse "no slot directory"
  if [ "$mode" != fresh ]; then
    s=
    [ "$mode" = scan ] && s=$stamp
    $B find . -xdev "$@" -exec $B stat -c '%z|%F|%n' {} + | $B awk -v s="$s" '{ i=index($0, "|"); z=substr($0, 1, i-1); r=substr($0, i+1); j=index(r, "|"); t=substr(r, 1, j-1); p=substr(r, j+1); d=p; sub(/\/[^\/]*$/, "", d); if (s == "" || z >= s) { print "C|" t "|" p; if (t == "directory") ch[p]=1 } else if (d in ch) print "E|" t "|" p }'
  fi
else
  echo noslot
fi
echo end
h=$($B dd bs=64 count=1 iflag=fullblock 2>/dev/null) || refuse "no answer"
set -- $h
what=$1 nrm=$2 nchk=$3 tar=$4
[ -n "$tar" ] || refuse "no answer"
cd /
if [ "$what" = fresh ]; then $B rm -rf "$d" || refuse "couldn't empty the slot"; fi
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
# older, whatever the job writes is as new or newer. Only its time is kept, by the host.
: > "$c/$slot.pre" && pre=$($B stat -c %z "$c/$slot.pre") || refuse "no stamp"
i=0
while :; do
  $B rm -f "$c/$slot.stamp" && : > "$c/$slot.stamp" || refuse "no stamp"
  now=$($B stat -c %z "$c/$slot.stamp")
  [ "$now" != "$pre" ] && break
  i=$((i+1))
  [ $i -ge 100 ] && break
done
echo "stamp $now"
events
echo "roll-sync ok"
sh -c "$run" < /dev/null
code=$?
end_tree "$PPID" "$$"
echo "roll-job-end-$token $code"
exit $code
"#;

/// End the job whose init is `$1` (started at `$2`): its whole tree. Prints `ended` once nothing
/// of it is left.
const STOP: &str = r#"
[ "$(starttime "$1")" = "$2" ] || { echo ended; exit 0; }
end_tree "$1" "" || exit 0
i=0
while [ $i -lt 50 ]; do
  [ -z "$(kids "$1" "")" ] && { echo ended; exit 0; }
  i=$((i+1))
done
"#;

/// The runner's counters and every process in it (`p <pid> <ppid>`), as the kernel has them.
const PROCS: &str = r#"
events
for f in /proc/[0-9]*/stat; do
  read -r l < "$f" 2>/dev/null || continue
  r=${l##*) }
  set -- $r
  echo "p ${l%% *} $2"
done
echo end
"#;

/// A slot as the host knows it.
#[derive(Clone, Debug, Serialize, Deserialize)]
enum Slot {
    /// Never written (a runner this process made).
    Empty,
    /// Synced to `cs`, its sync ended at `stamp` (a ctime as the runner's `stat` prints it).
    Known { cs: String, stamp: String, prunes: Prunes },
}

/// A job's init in its runner, and the runner's counters when it started.
#[derive(Clone, Debug)]
struct Job {
    pid: u32,
    start: String,
    events: Option<(u64, u64)>,
}

#[derive(Default)]
struct Runner {
    slots: HashMap<usize, Slot>,
    jobs: HashMap<usize, Job>,
    /// Its own processes outside any job: its init and the shell it keeps running.
    own: Vec<u32>,
}

/// Runners as Docker containers ([`super::Backend`]).
pub struct DockerRunners {
    runners: Mutex<HashMap<String, Runner>>,
    tools: tokio::sync::OnceCell<()>,
    /// Where slots' state is kept for a restarted node to adopt (`<home>/code/runners`).
    dir: Option<PathBuf>,
    pids: u32,
}

impl Default for DockerRunners {
    fn default() -> DockerRunners {
        DockerRunners::new()
    }
}

/// The cache volume of a repo's runners of one stage.
fn cache_volume(repo: &str, stage: Stage) -> String {
    let safe: String = repo.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).take(60).collect();
    format!("roll-code-cache-{safe}-{}", stage.as_str())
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

/// A quick exec's output (at most `max` bytes of stdout; more is an error), within `within`.
async fn exec_out(runner: &str, cmd: &[&str], max: usize, within: Duration) -> anyhow::Result<String> {
    let run = async {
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
        if !status.success() && buf.is_empty() {
            bail!("{}", String::from_utf8_lossy(&errs).trim());
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    };
    tokio::time::timeout(within, run).await.map_err(|_| anyhow::anyhow!("docker exec took over {} s", within.as_secs()))?
}

fn script(body: &str) -> String {
    format!("{TREE}{body}")
}

/// `events <oom kills> <pids max>` (either may be missing).
fn parse_events(line: &str) -> Option<(u64, u64)> {
    let mut f = line.strip_prefix("events")?.split_whitespace();
    Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?))
}

/// Processes of a runner (`p <pid> <ppid>` lines) that are neither its own nor in a tree an exec
/// started (a job's init, roll's own scripts: their parent is outside the container, ppid 0).
fn strays(procs: &str, own: &[u32]) -> Vec<u32> {
    let parent: HashMap<u32, u32> = procs
        .lines()
        .filter_map(|l| {
            let mut f = l.strip_prefix("p ")?.split_whitespace();
            Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?))
        })
        .collect();
    let mut out = Vec::new();
    for &p in parent.keys() {
        if p == 1 || own.contains(&p) {
            continue;
        }
        // Up the tree: an exec's root (ppid 0) accounts for it; the container's init (1) only
        // through its own processes.
        let mut at = p;
        let accounted = loop {
            match parent.get(&at) {
                Some(0) => break true,
                Some(1) => break own.contains(&at),
                Some(&up) if up != at => at = up,
                _ => break true, // gone meanwhile
            }
        };
        if !accounted {
            out.push(p);
        }
    }
    out.sort_unstable();
    out
}

impl DockerRunners {
    pub fn new() -> DockerRunners {
        let dir = cli::home_dir().map(|h| h.join("code").join("runners"));
        DockerRunners { runners: Mutex::default(), tools: tokio::sync::OnceCell::new(), dir, pids: PIDS }
    }

    /// Runners with this process limit (tests).
    pub fn with_pids(mut self, pids: u32) -> DockerRunners {
        self.pids = pids;
        self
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

    fn slot(&self, runner: &str, slot: usize) -> Option<Slot> {
        self.runners.lock().get(runner).and_then(|r| r.slots.get(&slot).cloned())
    }

    fn set_slot(&self, runner: &str, slot: usize, s: Option<Slot>) {
        let all = {
            let mut rs = self.runners.lock();
            let r = rs.entry(runner.to_string()).or_default();
            match s {
                Some(s) => r.slots.insert(slot, s),
                None => r.slots.remove(&slot),
            };
            r.slots.clone()
        };
        self.persist(runner, Some(&all));
    }

    /// Keep a runner's slots where a restarted node finds them (`None`: forget them).
    fn persist(&self, runner: &str, slots: Option<&HashMap<usize, Slot>>) {
        let Some(dir) = &self.dir else { return };
        let path = dir.join(format!("{runner}.json"));
        match slots {
            None => {
                let _ = std::fs::remove_file(path);
            }
            Some(s) => {
                let known: HashMap<usize, &Slot> = s.iter().filter(|(_, v)| matches!(v, Slot::Known { .. })).map(|(k, v)| (*k, v)).collect();
                let tmp = dir.join(format!("{runner}.json.tmp"));
                let ok = std::fs::create_dir_all(dir).is_ok() && serde_json::to_vec(&known).ok().is_some_and(|b| std::fs::write(&tmp, b).is_ok()) && std::fs::rename(&tmp, &path).is_ok();
                if !ok {
                    tracing::debug!(runner, "keeping a runner's slots on disk failed; a restart copies them fresh");
                }
            }
        }
    }

    fn restore(&self, runner: &str) -> HashMap<usize, Slot> {
        let Some(dir) = &self.dir else { return HashMap::new() };
        std::fs::read(dir.join(format!("{runner}.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Note a runner's own processes (its init's children), once it's started.
    async fn note_own(&self, runner: &str) -> anyhow::Result<()> {
        let out = exec_out(runner, &[BUSYBOX, "sh", "-c", &script(PROCS)], 1 << 20, Duration::from_secs(60)).await?;
        let own: Vec<u32> = out
            .lines()
            .filter_map(|l| {
                let mut f = l.strip_prefix("p ")?.split_whitespace();
                let (p, pp): (u32, u32) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
                (pp == 1).then_some(p)
            })
            .collect();
        anyhow::ensure!(!own.is_empty(), "the runner's shell isn't running");
        let mut rs = self.runners.lock();
        let r = rs.entry(runner.to_string()).or_default();
        r.own = own;
        r.jobs.clear();
        Ok(())
    }

    /// One exec: scan the slot, answer from what the host knows, sync, start the job. `Ok(Err)`:
    /// the sync was refused (something on disk isn't what it should be).
    async fn launch(&self, runner: &str, slot: usize, tree: &Tree<'_>, job: &PoolJob, fresh: bool) -> anyhow::Result<Result<(Started, Slot, Job), String>> {
        let known = if fresh { Some(Slot::Empty) } else { self.slot(runner, slot) };
        // What the scan compares against: the host's stamp, never anything in the container.
        let (mode, stamp, from, prunes) = match &known {
            Some(Slot::Empty) => ("fresh", String::new(), None, Prunes::default()),
            Some(Slot::Known { cs, stamp, prunes }) => match cs.parse::<ChangesetId>() {
                Ok(from) if !sync::ignores_changed(tree, &from)? => ("scan", stamp.clone(), Some(from), prunes.clone()),
                // What the repo ignores changed: every entry looked at.
                _ => ("all", String::new(), None, Prunes::default()),
            },
            None => ("all", String::new(), None, Prunes::default()),
        };
        let token = cli::random_suffix();
        let slot_s = slot.to_string();
        let script = script(RUN);
        let mut cmd: Vec<String> = ["/sbin/docker-init", "-s", "--", BUSYBOX, "sh", "-c", &script, "roll", &slot_s, mode, &stamp, &job.run, &token].iter().map(|s| s.to_string()).collect();
        cmd.extend(prunes.find_args());
        let argv: Vec<&str> = cmd.iter().map(String::as_str).collect();
        let (mut child, env_file) = exec(runner, &job.env, true, &argv)?;
        let mut stdin = child.stdin.take().expect("piped");
        let mut out = BufReader::new(child.stdout.take().expect("piped"));
        let stderr = child.stderr.take().expect("piped");
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(64);
        // stderr is the job's from its start; before that, it's kept to say why a sync failed.
        let started_flag = Arc::new(AtomicBool::new(false));
        let err_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        let err = tokio::spawn(forward_err(stderr, tx.clone(), err_buf.clone(), started_flag.clone()));
        let refused = |child: &mut tokio::process::Child, err_buf: &Arc<Mutex<Vec<u8>>>, line: String| {
            let _ = child.start_kill();
            let said = String::from_utf8_lossy(&err_buf.lock()).trim().to_string();
            line.strip_prefix("roll-sync refused: ").map(str::to_string).unwrap_or_else(|| if said.is_empty() { format!("the runner said {line:?}") } else { said })
        };
        // Where the job runs.
        let first = read_line(&mut out, 4096).await?;
        let Some((pid, start)) = first.strip_prefix("pid ").and_then(|r| r.split_once(' ')).and_then(|(p, s)| Some((p.parse::<u32>().ok()?, s.to_string()))) else {
            return Ok(Err(refused(&mut child, &err_buf, first)));
        };
        // The scan, to its end.
        let mut scan_text = String::new();
        loop {
            let l = read_line(&mut out, 1 << 20).await?;
            // Nothing (its end) or a refusal: no scan to go on.
            if l.is_empty() || l.starts_with("roll-sync refused") {
                return Ok(Err(refused(&mut child, &err_buf, l)));
            }
            let end = l == "end";
            // Past the bound it's still read to its end (the runner waits on it), not kept: too
            // much to account for means a fresh copy.
            if scan_text.len() <= sync::SCAN_MAX || end {
                scan_text.push_str(&l);
                scan_text.push('\n');
            }
            if end {
                break;
            }
        }
        let scan: Option<Scan> = if scan_text.len() > sync::SCAN_MAX { None } else { sync::parse_scan(&scan_text) };
        // The answer.
        enum Whole {
            No,
            Fresh,
            Full(Scan),
        }
        let (plan, whole) = match (mode, scan) {
            ("fresh", _) => (None, Whole::Fresh),
            (_, Some(s)) if s.missing => (None, Whole::Fresh),
            ("scan", Some(s)) => match sync::delta(tree, &from.expect("a scan has its changeset"), &s, &prunes).await? {
                Some(p) => (Some(p), Whole::No),
                None => (None, Whole::Fresh),
            },
            ("all", Some(s)) => (None, Whole::Full(s)),
            // Anything the scan can't account for: a fresh copy.
            _ => (None, Whole::Fresh),
        };
        // A whole tree comes from a work tree, leased only while it's read.
        let (checkout, plan, emptied) = match (plan, whole) {
            (Some(p), _) => (None, p, false),
            (None, whole) => {
                let co = tree.checkout().await?;
                let dir = co.path().to_path_buf();
                let tracked = tokio::task::spawn_blocking(move || sync::walk(&dir)).await??;
                match whole {
                    Whole::Full(s) => (Some(co), sync::full(tree, &s, &tracked).await?, false),
                    _ => (Some(co), sync::fresh(tree, &tracked).await?, true),
                }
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
            let _ = child.start_kill();
            return Ok(Err("too much to sync by difference".into()));
        }
        let has_tar = !matches!(plan.write, Writes::Nothing);
        let answer = format!("{} {} {} {}", if emptied { "fresh" } else { "apply" }, rm.len(), chk.len(), u8::from(has_tar));
        let mut header = answer.into_bytes();
        header.resize(ANSWER, b' ');
        let mut files = 0;
        let wrote: anyhow::Result<()> = async {
            stdin.write_all(&header).await?;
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
        // When the sync ended, the runner's counters, then the job.
        let (mut stamp, mut events) = (None, None);
        loop {
            let l = read_line(&mut out, 4096).await?;
            if let Some(s) = l.strip_prefix("stamp ") {
                stamp = Some(s.to_string());
            } else if l.starts_with("events") {
                events = parse_events(&l);
            } else if l == "roll-sync ok" {
                break;
            } else {
                let why = refused(&mut child, &err_buf, l);
                return Ok(Err(match wrote {
                    Err(e) => format!("{why} ({e:#})"),
                    Ok(()) => why,
                }));
            }
        }
        let Some(stamp) = stamp.filter(|s| !s.is_empty()) else {
            let _ = child.start_kill();
            return Ok(Err("no stamp".into()));
        };
        if let Err(e) = wrote {
            // The runner took what it needed and started the job: whatever failed after is the
            // pipe's end.
            tracing::debug!(runner, slot, error = %format!("{e:#}"), "finishing a runner's sync input");
        }
        started_flag.store(true, Ordering::SeqCst);
        let synced = plan.synced(files);
        let marker = format!("roll-job-end-{token} ");
        let out_task = tokio::spawn(forward(out, tx, marker));
        let exit = tokio::spawn(async move {
            let _env_file = env_file;
            let status = child.wait().await?;
            let clean = out_task.await.unwrap_or(false);
            let _ = err.await;
            Ok(Exit { code: status.code().unwrap_or(-1), clean })
        });
        let known = Slot::Known { cs: code_control::cs_id(&tree.cs), stamp, prunes: plan.prunes };
        Ok(Ok((Started { synced, output: rx, exit }, known, Job { pid, start, events })))
    }
}

/// A line of the runner's own output (before the job's), at most `max` bytes.
async fn read_line(r: &mut BufReader<tokio::process::ChildStdout>, max: usize) -> anyhow::Result<String> {
    let mut buf = Vec::new();
    (&mut *r).take(max as u64).read_until(b'\n', &mut buf).await?;
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// The job's stdout on to `tx`, but for the line its script ends with (`marker`): whether it
/// came. Whole lines are passed on as they end; a line longer than 16 KiB goes in pieces.
async fn forward(mut r: BufReader<tokio::process::ChildStdout>, tx: tokio::sync::mpsc::Sender<Bytes>, marker: String) -> bool {
    let mut clean = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = match (&mut r).take(16 << 10).read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return clean,
            Ok(n) => n,
        };
        if line.starts_with(marker.as_bytes()) && line.ends_with(b"\n") {
            clean = true;
            continue;
        }
        if tx.send(Bytes::copy_from_slice(&line[..n])).await.is_err() {
            // Nobody follows: keep reading, for the marker.
            continue;
        }
    }
}

/// stderr: kept (bounded) until the job starts, then on to its output.
async fn forward_err(mut r: tokio::process::ChildStderr, tx: tokio::sync::mpsc::Sender<Bytes>, keep: Arc<Mutex<Vec<u8>>>, started: Arc<AtomicBool>) {
    let mut buf = vec![0u8; 32 << 10];
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if !started.load(Ordering::SeqCst) {
            let mut k = keep.lock();
            if k.len() < 4096 {
                k.extend_from_slice(&buf[..n.min(4096)]);
            }
            continue;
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
        let cache = cache_volume(&key.repo, key.stage);
        crate::docker::ensure_cache(&cache).await?;
        let mem = format!("{}m", size.memory_mb);
        let mut a: Vec<String> = vec!["run".into(), "-d".into(), "-i".into(), "--name".into(), name.into(), "--label".into(), format!("{LABEL}=runner")];
        if let Some(h) = home_label() {
            a.extend(["--label".into(), h]);
        }
        // Every label roll reads back is set (empty when there's nothing), so the image's own
        // `LABEL`s never stand in for one.
        a.extend(["--label".into(), format!("{LABEL}.repo={}", key.repo), "--label".into(), format!("{LABEL}.stage={}", key.stage.as_str())]);
        a.extend(["--label".into(), format!("{LABEL}.image={}", key.image), "--label".into(), format!("{LABEL}.secrets={}", key.secrets.as_deref().unwrap_or(""))]);
        a.extend(["--label".into(), format!("{LABEL}.size={}:{}", size.millicpus, size.memory_mb)]);
        a.extend(Hardening::current().args(true).await?);
        a.extend(["--pids-limit".into(), self.pids.to_string(), "--memory".into(), mem.clone(), "--memory-swap".into(), mem, "--cpus".into(), format!("{}", size.cpus())]);
        a.extend(["--add-host".into(), "host.docker.internal:host-gateway".into()]);
        a.extend(["--volume".into(), format!("{TOOLS_VOLUME}:/roll/tools:ro"), "--volume".into(), format!("{cache}:{}", crate::isolation::CACHE_DIR)]);
        a.extend(["--workdir".into(), "/workspace".into(), "--entrypoint".into(), BUSYBOX.into(), key.image.clone(), "sh".into(), "-c".into(), "while read -r _; do :; done".into()]);
        let argv: Vec<&str> = a.iter().map(String::as_str).collect();
        docker(&argv).await?;
        // Root made /workspace; an image whose user isn't root makes its slots in it too.
        docker(&["exec", "-u", "0", name, BUSYBOX, "chmod", "1777", "/workspace"]).await?;
        self.runners.lock().insert(name.to_string(), Runner::default());
        self.note_own(name).await
    }

    async fn wake(&self, name: &str) -> anyhow::Result<()> {
        docker(&["start", name]).await?;
        self.note_own(name).await
    }

    async fn sleep(&self, name: &str) -> anyhow::Result<()> {
        docker(&["stop", "-t", "2", name]).await.map(|_| ())
    }

    async fn remove(&self, name: &str) {
        cli::remove(name).await;
        self.runners.lock().remove(name);
        self.persist(name, None);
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
            let label = |k: &str| format!("{{{{index .Config.Labels \"{LABEL}.{k}\"}}}}");
            let fmt = ["repo", "stage", "image", "secrets", "size"].map(label).join("|");
            let labels = docker(&["inspect", "-f", &fmt, name]).await.unwrap_or_default();
            let f: Vec<&str> = labels.split('|').collect();
            let size = f.get(4).and_then(|s| s.split_once(':')).and_then(|(c, m)| Some(Size { millicpus: c.parse().ok()?, memory_mb: m.parse().ok()? }));
            let stage = f.get(1).and_then(|s| Stage::parse(s));
            match (f.as_slice(), size, stage) {
                ([repo, _, image, secrets, _], Some(size), Some(stage)) if !repo.is_empty() && !image.is_empty() && *secrets != "<no value>" => {
                    // Whatever it ran died with the process that started it.
                    if self.sleep(name).await.is_err() {
                        self.remove(name).await;
                        continue;
                    }
                    let slots = self.restore(name);
                    self.runners.lock().insert(name.to_string(), Runner { slots, ..Runner::default() });
                    let secrets = (!secrets.is_empty()).then(|| secrets.to_string());
                    out.push((name.to_string(), Key { repo: repo.to_string(), stage, image: image.to_string(), secrets }, size));
                }
                _ => self.remove(name).await,
            }
        }
        out
    }

    async fn start(&self, runner: &str, slot: usize, tree: &Tree<'_>, job: &PoolJob) -> anyhow::Result<Started> {
        let first = self.launch(runner, slot, tree, job, false).await;
        // Unknown until the sync says otherwise.
        self.set_slot(runner, slot, None);
        let (started, known, j) = match first? {
            Ok(s) => s,
            Err(why) => {
                // Something on disk wasn't what it should be: the slot copied fresh.
                tracing::debug!(runner, slot, why, "a runner's sync was refused; copying the slot fresh");
                match self.launch(runner, slot, tree, job, true).await? {
                    Ok(s) => s,
                    Err(why) => bail!("its tree couldn't be written: {why}"),
                }
            }
        };
        self.set_slot(runner, slot, Some(known));
        self.runners.lock().entry(runner.to_string()).or_default().jobs.insert(slot, j);
        Ok(started)
    }

    async fn stop(&self, runner: &str, slot: usize) -> bool {
        let Some(j) = self.runners.lock().get(runner).and_then(|r| r.jobs.get(&slot).cloned()) else { return false };
        let (pid, script) = (j.pid.to_string(), script(STOP));
        exec_out(runner, &[BUSYBOX, "sh", "-c", &script, "stop", &pid, &j.start], 4096, Duration::from_secs(60)).await.is_ok_and(|o| o.lines().any(|l| l == "ended"))
    }

    async fn release(&self, runner: &str, slot: usize) -> After {
        let (job, own) = {
            let mut rs = self.runners.lock();
            let r = rs.entry(runner.to_string()).or_default();
            (r.jobs.remove(&slot), r.own.clone())
        };
        match exec_out(runner, &[BUSYBOX, "sh", "-c", &script(PROCS)], 4 << 20, Duration::from_secs(120)).await {
            Ok(out) if out.lines().any(|l| l == "end") => {
                let now = out.lines().find(|l| l.starts_with("events")).and_then(parse_events);
                let limit = match (job.and_then(|j| j.events), now) {
                    (Some((oom0, pids0)), Some((oom1, pids1))) => Some(oom1 > oom0 || pids1 > pids0),
                    _ => None,
                };
                let strays = strays(&out, &own);
                if !strays.is_empty() {
                    tracing::warn!(runner, ?strays, "a runner holds processes outside every job; it's removed");
                }
                After { limit, gone: false, stray: !strays.is_empty() }
            }
            _ => {
                self.set_slot(runner, slot, None);
                let gone = !cli::running(runner).await;
                // A runner that answers nothing about itself isn't reused either.
                After { limit: None, gone, stray: !gone }
            }
        }
    }

    async fn usage(&self, runner: &str) -> Option<Usage> {
        let s = "cd /workspace 2>/dev/null && for d in [0-9]*; do [ -d \"$d\" ] && /roll/tools/busybox du -sk \"$d\"; done; /roll/tools/busybox du -sk /roll-cache";
        let out = exec_out(runner, &[BUSYBOX, "sh", "-c", s], 1 << 20, Duration::from_secs(300)).await.ok()?;
        let mut u = Usage::default();
        for l in out.lines() {
            let Some((kb, path)) = l.split_once(char::is_whitespace) else { continue };
            let Ok(kb) = kb.trim().parse::<u64>() else { continue };
            match path.trim() {
                "/roll-cache" => u.cache = kb << 10,
                p => {
                    if let Ok(n) = p.parse::<usize>() {
                        u.slots.push((n, kb << 10));
                    }
                }
            }
        }
        Some(u)
    }

    async fn evict(&self, runner: &str, slot: usize) {
        let d = format!("/workspace/{slot}");
        let _ = exec_out(runner, &[BUSYBOX, "rm", "-rf", &d], 4096, Duration::from_secs(300)).await;
        self.set_slot(runner, slot, Some(Slot::Empty));
    }

    async fn clear_cache(&self, runner: &str) {
        let s = "/roll/tools/busybox find /roll-cache -mindepth 1 -maxdepth 1 -exec /roll/tools/busybox rm -rf {} +";
        let _ = exec_out(runner, &[BUSYBOX, "sh", "-c", s], 4096, Duration::from_secs(300)).await;
    }

    async fn drop_cache(&self, repo: &str) {
        for stage in [Stage::Change, Stage::Landing] {
            let _ = docker(&["volume", "rm", "-f", &cache_volume(repo, stage)]).await;
        }
    }
}
