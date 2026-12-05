//! Runners as containers on this host. A runner is a long-lived container of the check's image,
//! hardened as single-use check containers are ([`crate::docker::Hardening`]), that runs nothing
//! but a shell waiting on its input; each job is a `docker exec` into it.
//!
//! The image is the user's: nothing is assumed in it but `sh`. What roll needs inside comes from
//! a read-only volume of its own at `/roll/tools`: a static busybox (tar, find, stat, sha1sum),
//! and Docker's init (`/sbin/docker-init`, tini) starts each job as a child subreaper.
//!
//! What decides that a runner is clean and that a slot is exactly its changeset is established
//! from the host, from data no job can shape, and anything unparsable or unexpected means the
//! runner is lost or the slot is copied fresh; never "accounted for":
//!
//! - The host keeps each slot's changeset, the time its last sync started and its prunes, and
//!   each live job's token and init (persisted under `<home>/code/runners` for a restarted node).
//!   The container keeps nothing roll reads back.
//! - A job's exec takes a new stamp before it looks at anything, then lists every entry of the
//!   slot with its ctime (which no job can set back) in framed, counted records with names ending
//!   in NUL ([`sync::parse_scan`]); the host flags what changed since its own stamp, has the
//!   runner hash the changed files the slot tracks, answers with what to remove and write, and
//!   only then is the job started.
//! - After every job the host freezes the runner and reads, through the Engine API, its processes
//!   as pid and parent pid only, and the host pid of every exec ([`DockerRunners::verify`]): a
//!   process is accounted for only as the runner's own init or sleeper, or by descent from the
//!   exec of a job the host knows is live (or of one of roll's own scripts). Anything else, and
//!   anything that doesn't parse, and the runner is lost.

use super::sync::{self, Prunes, Scan, TarOut, Writes};
use super::{After, Backend, Exit, Key, PoolJob, Size, Started, Usage};
use crate::docker::{self as cli, Hardening, LABEL, docker, docker_reads, home_label, private_env_file};
use crate::engine::Engine;
use anyhow::{Context, bail};
use async_trait::async_trait;
use bytes::Bytes;
use code_control::{Stage, Tree};
use code_store::ChangesetId;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
const INIT: &str = "/sbin/docker-init";
/// Processes a runner may have, all its jobs together.
pub const PIDS: u32 = 4096;
/// The most of a removal, check or hash list: past it, a fresh copy.
const LIST_MAX: usize = 32 << 20;
/// The host's answers: fixed-size lines.
const ANSWER: usize = 64;
/// The longest a job's exec may take to sync before its job starts.
const SYNC_TIMEOUT: Duration = Duration::from_secs(600);

/// Shared by the job's script and the stop: end a process tree (`$1`, sparing `$2` and what it
/// runs), parents read from `/proc/<pid>/status` (`PPid:`; a name there is escaped). Everything
/// in it is stopped first, until no new process appears, so nothing forks past the kill.
const TREE: &str = r#"B=/roll/tools/busybox
kids() { $B grep -H '^PPid:' /proc/[0-9]*/status 2>/dev/null | $B awk -v root="$1" -v skip="$2" '{ p=$1; sub(/^\/proc\//, "", p); sub(/\/.*/, "", p); par[p]=$2 } END { n=1; q[1]=root; for (i=1; i<=n; i++) for (c in par) if (par[c]==q[i] && c!=skip && !(c in seen)) { seen[c]=1; q[++n]=c; printf "%s ", c } }'; }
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
starttime() { r=$($B cat "/proc/$1/stat" 2>/dev/null) || return 0; r=${r##*) }; set -- $r; echo "${20}"; }
events() { echo "events $($B awk '$1=="oom_kill" { print $2; exit }' /sys/fs/cgroup/memory.events 2>/dev/null) $($B awk '$1=="max" { print $2; exit }' /sys/fs/cgroup/pids.events 2>/dev/null)"; }
"#;

/// A job. Arguments: slot, mode (`scan`, `all`, `fresh`), the command, the token of its own
/// lines, then `find` arguments that skip directories. It prints where it runs and its new stamp
/// (taken before anything is looked at), the slot's entries, then reads the host's answers on its
/// input (files to hash; then what to remove, check and write), syncs, prints the runner's
/// counters and `roll-sync ok`, and runs the job.
const RUN: &str = r#"
slot=$1 mode=$2 run=$3 token=$4
shift 4
c=/workspace/.roll d=/workspace/$slot
export TZ=UTC0
set -o pipefail
refuse() { echo "roll-sync refused: $1"; exit 213; }
answer() { $B dd bs=64 count=1 iflag=fullblock 2>/dev/null; }
echo "pid $PPID $(starttime $PPID)"
$B mkdir -p "$c" || refuse "no control directory"
s="$c/$slot.stamp.$token"
: > "$s" && now=$($B stat -c %z "$s")
$B rm -f "$s"
[ -n "$now" ] || refuse "no stamp"
echo "stamp $now"
if [ "$mode" = fresh ] || [ -L "$d" ]; then $B rm -rf "$d" || refuse "couldn't empty the slot"; fi
if [ ! -d "$d" ]; then
  echo noslot
elif [ "$mode" != fresh ]; then
  cd "$d" || refuse "no slot directory"
  $B find . -xdev "$@" -print0 | $B xargs -0 $B sh -c 'printf "B %d\n" $#; /roll/tools/busybox stat -c "%z|%F|%a" "$@" || exit 255; printf "%s\0" "$@"' x || { echo "E$token failed"; exit 213; }
fi
echo "E$token ok"
set -- $(answer)
[ "$1" = hash ] || refuse "no answer"
cd "$d" 2>/dev/null || cd /
if [ "$2" -gt 0 ]; then
  $B dd bs="$2" count=1 iflag=fullblock 2>/dev/null | $B xargs -0 $B sh -c 'for f; do if [ -f "$f" ] && [ ! -L "$f" ]; then /roll/tools/busybox sha1sum < "$f" | /roll/tools/busybox cut -c1-40; else echo x; fi; done' x || refuse "hashing"
fi
echo "E$token hashed"
set -- $(answer)
what=$1 nchk=$2 nrm=$3 tar=$4
[ -n "$tar" ] || refuse "no answer"
cd /
if [ "$what" = fresh ]; then $B rm -rf "$d" || refuse "couldn't empty the slot"; fi
$B mkdir -p "$d" && cd "$d" || refuse "no slot directory"
if [ "$nchk" -gt 0 ]; then
  $B dd bs="$nchk" count=1 iflag=fullblock 2>/dev/null | $B xargs -0 $B sh -c 'for p; do if [ -L "$p" ] || { [ -e "$p" ] && [ ! -d "$p" ]; }; then exit 1; fi; done' x || refuse "a directory on the way is a symlink or a file"
fi
if [ "$nrm" -gt 0 ]; then $B dd bs="$nrm" count=1 iflag=fullblock 2>/dev/null | $B xargs -0 $B rm -rf || refuse "removing"; fi
if [ "$tar" = 1 ]; then $B tar -x -m -o -f - || refuse "writing"; fi
events
echo "roll-sync ok"
sh -c "$run" < /dev/null
code=$?
end_tree "$PPID" "$$" || exit 214
echo "roll-job-end-$token $code"
exit $code
"#;

/// End the job whose init is `$1` (started at `$2`): its whole tree. Prints `ended` once nothing
/// of it is left.
const STOP: &str = r#"
[ "$(starttime "$1")" = "$2" ] || { echo ended; exit 0; }
end_tree "$1" "" || exit 1
i=0
while [ $i -lt 50 ]; do
  [ -z "$(kids "$1" "")" ] && { echo ended; exit 0; }
  i=$((i+1))
done
"#;

/// A slot as the host knows it.
#[derive(Clone, Debug, Serialize, Deserialize)]
enum Slot {
    /// Never written (a runner this process made).
    Empty,
    /// Synced to `cs`; its sync started at `stamp` (a ctime as the runner's `stat` prints it).
    Known { cs: String, stamp: String, prunes: Prunes },
}

/// A live job: its token (in its exec's arguments), its init in the container, and the runner's
/// counters when it started.
#[derive(Clone, Debug)]
struct Job {
    token: String,
    pid: u32,
    start: String,
    events: Option<(u64, u64)>,
}

#[derive(Default)]
struct Runner {
    slots: HashMap<usize, Slot>,
    jobs: HashMap<usize, Job>,
    /// Tokens of job execs the host has started whose jobs aren't recorded yet (syncing).
    starting: HashSet<String>,
    /// Its own processes on the host: its init and the shell it keeps running.
    own: Vec<u32>,
}

/// Runners as Docker containers ([`super::Backend`]).
pub struct DockerRunners {
    runners: Mutex<HashMap<String, Runner>>,
    /// One writer of the kept state at a time.
    persisting: Mutex<()>,
    tools: tokio::sync::OnceCell<()>,
    /// Where slots' state is kept for a restarted node to adopt (`<home>/code/runners`).
    dir: Option<PathBuf>,
    pids: u32,
    engine: Engine,
    /// Per runner: held exclusively while it's frozen and looked at ([`DockerRunners::verify`]),
    /// shared while an exec is being started in it (an exec can't start in a frozen container).
    gates: Mutex<HashMap<String, Arc<tokio::sync::RwLock<()>>>>,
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

/// A fixed-size answer line.
fn answer(s: &str) -> Vec<u8> {
    let mut b = s.as_bytes().to_vec();
    b.resize(ANSWER, b' ');
    b
}

/// NUL-terminated `./path`s.
fn list(paths: &[String]) -> Vec<u8> {
    let mut b = Vec::new();
    for p in paths {
        b.extend_from_slice(b"./");
        b.extend_from_slice(p.as_bytes());
        b.push(0);
    }
    b
}

/// The processes of a runner (pid, parent, on the host) that nothing accounts for: neither its
/// own (`own`), nor descended by parent from one of `roots` (the execs of live jobs and of
/// roll's own scripts). A process whose parent isn't in the listing (and isn't a root itself)
/// isn't accounted for either.
fn strays(procs: &[(u32, u32)], own: &[u32], roots: &HashSet<u32>) -> Vec<u32> {
    let parent: HashMap<u32, u32> = procs.iter().copied().collect();
    let mut out = Vec::new();
    for &(p, _) in procs {
        if own.contains(&p) {
            continue;
        }
        let mut at = p;
        let mut steps = 0;
        let accounted = loop {
            if roots.contains(&at) {
                break true;
            }
            steps += 1;
            match parent.get(&at) {
                Some(up) if !own.contains(up) && steps <= procs.len() => at = *up,
                // Under the runner's init (it was orphaned there), or a parent not listed.
                _ => break false,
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
    /// Runners on the local Docker daemon, checked through its socket.
    pub fn new(engine: Engine) -> DockerRunners {
        let dir = cli::home_dir().map(|h| h.join("code").join("runners"));
        DockerRunners { runners: Mutex::default(), persisting: Mutex::new(()), tools: tokio::sync::OnceCell::new(), dir, pids: PIDS, engine, gates: Mutex::default() }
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

    fn gate(&self, runner: &str) -> Arc<tokio::sync::RwLock<()>> {
        self.gates.lock().entry(runner.to_string()).or_default().clone()
    }

    /// [`exec_out`] with the runner's gate held shared: never while it's frozen.
    async fn helper(&self, runner: &str, cmd: &[&str], max: usize, within: Duration) -> anyhow::Result<String> {
        let gate = self.gate(runner);
        let _open = gate.read().await;
        exec_out(runner, cmd, max, within).await
    }

    fn slot(&self, runner: &str, slot: usize) -> Option<Slot> {
        self.runners.lock().get(runner).and_then(|r| r.slots.get(&slot).cloned())
    }

    fn set_slot(&self, runner: &str, slot: usize, s: Option<Slot>) {
        {
            let mut rs = self.runners.lock();
            let r = rs.entry(runner.to_string()).or_default();
            match s {
                Some(s) => r.slots.insert(slot, s),
                None => r.slots.remove(&slot),
            };
        }
        self.persist(runner, true);
    }

    /// Keep a runner's known slots where a restarted node finds them (`keep: false`: forget
    /// them). One writer at a time, each through a temporary file of its own, renamed into place.
    fn persist(&self, runner: &str, keep: bool) {
        let Some(dir) = &self.dir else { return };
        let _one = self.persisting.lock();
        let path = dir.join(format!("{runner}.json"));
        if !keep {
            let _ = std::fs::remove_file(path);
            return;
        }
        let known: HashMap<usize, Slot> = match self.runners.lock().get(runner) {
            Some(r) => r.slots.iter().filter(|(_, v)| matches!(v, Slot::Known { .. })).map(|(k, v)| (*k, v.clone())).collect(),
            None => return,
        };
        let tmp = dir.join(format!("{runner}.json.{}", cli::random_suffix()));
        let ok = std::fs::create_dir_all(dir).is_ok() && serde_json::to_vec(&known).ok().is_some_and(|b| std::fs::write(&tmp, b).is_ok()) && std::fs::rename(&tmp, &path).is_ok();
        if !ok {
            let _ = std::fs::remove_file(&tmp);
            tracing::debug!(runner, "keeping a runner's slots on disk failed; a restart copies them fresh");
        }
    }

    fn restore(&self, runner: &str) -> HashMap<usize, Slot> {
        let Some(dir) = &self.dir else { return HashMap::new() };
        std::fs::read(dir.join(format!("{runner}.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Note a runner's own processes once it's started: its init, and the one shell under it.
    async fn note_own(&self, runner: &str) -> anyhow::Result<()> {
        let c = self.engine.container(runner).await?;
        anyhow::ensure!(c.running && c.pid > 0, "the runner isn't running");
        let procs = self.engine.top(runner).await?;
        let under: Vec<u32> = procs.iter().filter(|(_, pp)| *pp == c.pid).map(|(p, _)| *p).collect();
        anyhow::ensure!(under.len() == 1, "the runner's init has {} processes under it, not its one shell", under.len());
        let mut rs = self.runners.lock();
        let r = rs.entry(runner.to_string()).or_default();
        r.own = vec![c.pid, under[0]];
        r.jobs.clear();
        Ok(())
    }

    /// Whether the runner holds only what accounts for itself, read with it frozen: `Ok(true)`
    /// when clean. `except`: the slot whose job just ended (its exec must be gone).
    async fn verify(&self, runner: &str, except: Option<usize>) -> anyhow::Result<bool> {
        let (own, live): (Vec<u32>, HashSet<String>) = {
            let rs = self.runners.lock();
            let r = rs.get(runner).context("a runner roll doesn't know")?;
            let jobs = r.jobs.iter().filter(|(s, _)| Some(**s) != except).map(|(_, j)| j.token.clone());
            (r.own.clone(), jobs.chain(r.starting.iter().cloned()).collect())
        };
        anyhow::ensure!(own.len() == 2, "the runner's own processes aren't known");
        // One look at a time, and no exec starting while it's frozen.
        let gate = self.gate(runner);
        let _frozen = gate.write().await;
        self.engine.pause(runner).await?;
        let read = async {
            let c = self.engine.container(runner).await?;
            let procs = self.engine.top(runner).await?;
            let mut roots = HashSet::new();
            let mut ended_running = false;
            for id in &c.execs {
                // Gone since the container listed it: it isn't running (whatever of it were left
                // would be in the listing, unaccounted for).
                let Some(e) = self.engine.exec(id).await? else { continue };
                if !e.running {
                    continue;
                }
                let token = e.arguments.iter().find_map(|a| live.iter().find(|t| a == *t)).is_some();
                match e.entrypoint.as_str() {
                    // roll's own scripts (only the host starts execs).
                    BUSYBOX => {
                        roots.insert(e.pid);
                    }
                    INIT if token => {
                        roots.insert(e.pid);
                    }
                    // A job's exec the host doesn't hold live: the job that just ended, still running.
                    _ => ended_running = true,
                }
            }
            anyhow::Ok((c.pid == own[0], procs, roots, ended_running))
        }
        .await;
        let unpaused = self.engine.unpause(runner).await;
        let (same_init, procs, roots, ended_running) = read?;
        unpaused?;
        let strays = strays(&procs, &own, &roots);
        if !strays.is_empty() || ended_running || !same_init {
            tracing::warn!(runner, ?strays, ended_running, "a runner holds what no live job accounts for; it's removed");
            return Ok(false);
        }
        Ok(true)
    }

    /// One exec: a new stamp, a scan of the slot, the host's answers, the sync, the job.
    /// `Ok(Err)`: the sync was refused before the job started (something on disk isn't what it
    /// should be).
    async fn launch(&self, runner: &str, slot: usize, tree: &Tree<'_>, job: &PoolJob, known: Option<Slot>) -> anyhow::Result<Result<(Started, Slot, Job), String>> {
        let token = cli::random_suffix();
        // Live from the moment its exec is asked for: its processes are accounted for while it
        // syncs, before its job is recorded.
        self.runners.lock().entry(runner.to_string()).or_default().starting.insert(token.clone());
        let launched = self.launch_as(runner, slot, tree, job, known, &token).await;
        // From starting to recorded in one step: never neither.
        if let Some(r) = self.runners.lock().get_mut(runner) {
            if let Ok(Ok((_, _, j))) = &launched {
                r.jobs.insert(slot, j.clone());
            }
            r.starting.remove(&token);
        }
        launched
    }

    async fn launch_as(&self, runner: &str, slot: usize, tree: &Tree<'_>, job: &PoolJob, known: Option<Slot>, token: &str) -> anyhow::Result<Result<(Started, Slot, Job), String>> {
        let (mode, stamp, from, prunes) = match &known {
            Some(Slot::Empty) => ("fresh", String::new(), None, Prunes::default()),
            Some(Slot::Known { cs, stamp, prunes }) => match cs.parse::<ChangesetId>() {
                Ok(from) if !sync::ignores_changed(tree, &from)? => ("scan", stamp.clone(), Some(from), prunes.clone()),
                // What the repo ignores changed: every entry looked at.
                _ => ("all", String::new(), None, Prunes::default()),
            },
            None => ("all", String::new(), None, Prunes::default()),
        };
        let token = token.to_string();
        let slot_s = slot.to_string();
        let script = script(RUN);
        let mut cmd: Vec<String> = [INIT, "-s", "--", BUSYBOX, "sh", "-c", &script, "roll", &slot_s, mode, &job.run, &token].iter().map(|s| s.to_string()).collect();
        cmd.extend(prunes.find_args());
        let argv: Vec<&str> = cmd.iter().map(String::as_str).collect();
        // Held until the exec says where it runs: it has started by then.
        let gate = self.gate(runner);
        let starting = gate.read().await;
        let (mut child, env_file) = exec(runner, &job.env, true, &argv)?;
        // Closed (dropped) once the tar is written: busybox's tar reads to the end of its input.
        let mut stdin = Some(child.stdin.take().expect("piped"));
        let mut out = BufReader::new(child.stdout.take().expect("piped"));
        let stderr = child.stderr.take().expect("piped");
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(64);
        // stderr is the job's from its start; before that, it's kept to say why a sync failed.
        let started_flag = Arc::new(AtomicBool::new(false));
        let err_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        let err = tokio::spawn(forward_err(stderr, tx.clone(), err_buf.clone(), started_flag.clone()));
        let refused = |child: &mut tokio::process::Child, line: String| {
            let _ = child.start_kill();
            let said = String::from_utf8_lossy(&err_buf.lock()).trim().to_string();
            line.strip_prefix("roll-sync refused: ").map(str::to_string).unwrap_or_else(|| if said.is_empty() { format!("the runner said {line:?}") } else { said })
        };
        let synced = tokio::time::timeout(SYNC_TIMEOUT, async {
            // Where the job runs, and the new stamp.
            let first = read_line(&mut out, 4096).await?;
            drop(starting);
            let Some((pid, start)) = first.strip_prefix("pid ").and_then(|r| r.split_once(' ')).and_then(|(p, s)| Some((p.parse::<u32>().ok()?, s.to_string()))) else {
                return Ok(Err(first));
            };
            let l = read_line(&mut out, 4096).await?;
            let Some(new_stamp) = l.strip_prefix("stamp ").filter(|s| !s.is_empty()).map(str::to_string) else { return Ok(Err(l)) };
            // The slot's entries, to its end line.
            let Some(raw) = read_scan(&mut out, &token).await? else { return Ok(Err("the scan failed".to_string())) };
            let mut scan = if raw.is_empty() { None } else { sync::parse_scan(&raw, &token) };
            if let Some(s) = &mut scan {
                s.flag(&stamp);
            }
            // Which changed files are still byte for byte what the tree has.
            let candidates = match (mode, &scan, &from) {
                ("scan", Some(s), Some(from)) if !s.missing => sync::hash_candidates(tree, from, s).await?,
                _ => Vec::new(),
            };
            let paths: Vec<String> = candidates.iter().map(|(p, _, _)| p.clone()).collect();
            let hl = list(&paths);
            if hl.len() > LIST_MAX {
                return Ok(Err("too much to compare".into()));
            }
            let w = stdin.as_mut().expect("open until the tar is written");
            w.write_all(&answer(&format!("hash {}", hl.len()))).await?;
            w.write_all(&hl).await?;
            w.flush().await?;
            let mut same = HashSet::new();
            for (p, want, exec_bit) in &candidates {
                let got = read_line(&mut out, 64).await?;
                let entry_exec = scan.as_ref().and_then(|s| s.entries.iter().find(|e| &e.path == p)).is_some_and(|e| e.exec);
                if got.len() == 40 && hex::decode(&got).ok().as_deref() == Some(&want[..]) && entry_exec == *exec_bit {
                    same.insert(p.clone());
                }
            }
            let l = read_line(&mut out, 4096).await?;
            if l != format!("E{token} hashed") {
                return Ok(Err(l));
            }
            // The answer.
            enum Whole {
                No,
                Fresh,
                Full(Scan),
            }
            let (plan, whole) = match (mode, scan) {
                ("fresh", _) => (None, Whole::Fresh),
                (_, Some(s)) if s.missing => (None, Whole::Fresh),
                ("scan", Some(s)) => match sync::delta(tree, from.as_ref().expect("a scan has its changeset"), &s, &prunes, &same).await? {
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
            let (chk, rm) = (list(&plan.check), list(&plan.remove));
            if rm.len() + chk.len() > LIST_MAX {
                return Ok(Err("too much to sync by difference".into()));
            }
            let has_tar = !matches!(plan.write, Writes::Nothing);
            let what = if emptied { "fresh" } else { "apply" };
            let mut files = 0;
            let wrote: anyhow::Result<()> = async {
                let mut w = stdin.take().expect("open until the tar is written");
                w.write_all(&answer(&format!("{what} {} {} {}", chk.len(), rm.len(), u8::from(has_tar)))).await?;
                w.write_all(&chk).await?;
                w.write_all(&rm).await?;
                if has_tar {
                    let mut t = TarOut::new(&mut w);
                    match &plan.write {
                        Writes::Paths(p) => t.paths(tree, p).await?,
                        Writes::Tree => t.tree(checkout.as_ref().expect("a work tree").path()).await?,
                        Writes::Nothing => {}
                    }
                    files = t.files;
                    t.finish().await?;
                }
                w.flush().await?;
                Ok(())
            }
            .await;
            drop(checkout);
            // The runner's counters, then the job.
            let mut events = None;
            loop {
                let l = read_line(&mut out, 4096).await?;
                if l.starts_with("events") {
                    events = parse_events(&l);
                } else if l == "roll-sync ok" {
                    break;
                } else {
                    return Ok(Err(match wrote {
                        Err(e) => format!("{l} ({e:#})"),
                        Ok(()) => l,
                    }));
                }
            }
            if let Err(e) = wrote {
                // The runner took what it needed and started the job: whatever failed after is
                // the pipe's end.
                tracing::debug!(runner, slot, error = %format!("{e:#}"), "finishing a runner's sync input");
            }
            anyhow::Ok(Ok((plan, files, new_stamp, Job { token: token.clone(), pid, start, events })))
        })
        .await;
        let (plan, files, new_stamp, j) = match synced {
            Ok(Ok(Ok(v))) => v,
            Ok(Ok(Err(line))) => {
                // The runner refused before any job started and ends the exec itself: it's
                // waited for, so it's never seen running once its token isn't live any more.
                drop(stdin);
                let _ = tokio::time::timeout(Duration::from_secs(30), child.wait()).await;
                return Ok(Err(refused(&mut child, line)));
            }
            Ok(Err(e)) => {
                let _ = child.start_kill();
                return Err(e);
            }
            Err(_) => {
                let _ = child.start_kill();
                bail!("its sync took over {} s", SYNC_TIMEOUT.as_secs());
            }
        };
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
        let known = Slot::Known { cs: code_control::cs_id(&tree.cs), stamp: new_stamp, prunes: plan.prunes };
        Ok(Ok((Started { synced, output: rx, exit }, known, j)))
    }
}

/// A line of the runner's own output (before the job's), at most `max` bytes. Empty at its end.
async fn read_line(r: &mut BufReader<tokio::process::ChildStdout>, max: usize) -> anyhow::Result<String> {
    let mut buf = Vec::new();
    (&mut *r).take(max as u64).read_until(b'\n', &mut buf).await?;
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// A scan's bytes up to and with its end line (`E<token> ok`); `None` when it failed or the exec
/// ended. Past [`sync::SCAN_MAX`] it's still read to its end (the runner waits on it) but not
/// kept: an empty answer, a fresh copy.
async fn read_scan(r: &mut BufReader<tokio::process::ChildStdout>, token: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let (ok, failed) = (format!("E{token} ok\n"), format!("E{token} failed\n"));
    let mut buf: Vec<u8> = Vec::new();
    let mut over = false;
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        let n = r.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.ends_with(ok.as_bytes()) {
            return Ok(Some(if over { Vec::new() } else { buf }));
        }
        if buf.ends_with(failed.as_bytes()) {
            return Ok(None);
        }
        if buf.len() > sync::SCAN_MAX {
            // Keep only what the end line could straddle.
            over = true;
            let keep = buf.split_off(buf.len() - 128);
            buf = keep;
        }
    }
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
        // Nobody follows any more: keep reading, for the marker.
        let _ = tx.send(Bytes::copy_from_slice(&line[..n])).await;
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
        self.gates.lock().remove(name);
        self.persist(name, false);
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
                // A label roll didn't set reads `<no value>`: not one of roll's runners.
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
        // A slot is never synced while the host still holds a job live in it.
        if self.runners.lock().get(runner).is_some_and(|r| r.jobs.contains_key(&slot)) {
            bail!("a job is still recorded in this slot");
        }
        // What the host knows of the slot decides the sync; it's unknown until the sync says
        // otherwise.
        let known = self.slot(runner, slot);
        self.set_slot(runner, slot, None);
        let (started, known, _job) = match self.launch(runner, slot, tree, job, known).await? {
            Ok(s) => s,
            Err(why) => {
                // Something on disk wasn't what it should be; refused before any job started:
                // the slot copied fresh, by a second exec that's the only one to start the job.
                tracing::debug!(runner, slot, why, "a runner's sync was refused; copying the slot fresh");
                match self.launch(runner, slot, tree, job, Some(Slot::Empty)).await? {
                    Ok(s) => s,
                    Err(why) => bail!("its tree couldn't be written: {why}"),
                }
            }
        };
        self.set_slot(runner, slot, Some(known));
        Ok(started)
    }

    async fn stop(&self, runner: &str, slot: usize) -> bool {
        let Some(j) = self.runners.lock().get(runner).and_then(|r| r.jobs.get(&slot).cloned()) else { return false };
        let (pid, script) = (j.pid.to_string(), script(STOP));
        self.helper(runner, &[BUSYBOX, "sh", "-c", &script, "stop", &pid, &j.start], 4096, Duration::from_secs(60)).await.is_ok_and(|o| o.lines().any(|l| l == "ended"))
    }

    async fn release(&self, runner: &str, slot: usize) -> After {
        let job = self.runners.lock().get(runner).and_then(|r| r.jobs.get(&slot).cloned());
        let clean = self.verify(runner, Some(slot)).await;
        // Its job's record goes only once the runner is seen without it.
        if let Some(r) = self.runners.lock().get_mut(runner) {
            r.jobs.remove(&slot);
        }
        let clean = match clean {
            Ok(c) => c,
            Err(e) => {
                let gone = !cli::running(runner).await;
                if !gone {
                    tracing::warn!(runner, error = %format!("{e:#}"), "a runner couldn't be looked at; it's removed");
                }
                self.set_slot(runner, slot, None);
                return After { limit: None, gone, stray: !gone };
            }
        };
        let now = self.helper(runner, &[BUSYBOX, "sh", "-c", &script("events")], 4096, Duration::from_secs(60)).await.ok().and_then(|o| o.lines().find_map(parse_events));
        let limit = match (job.and_then(|j| j.events), now) {
            (Some((oom0, pids0)), Some((oom1, pids1))) => Some(oom1 > oom0 || pids1 > pids0),
            _ => None,
        };
        After { limit, gone: false, stray: !clean }
    }

    async fn usage(&self, runner: &str) -> Option<Usage> {
        let s = "cd /workspace 2>/dev/null && for d in [0-9]*; do [ -d \"$d\" ] && /roll/tools/busybox du -sk \"$d\"; done; /roll/tools/busybox du -sk /roll-cache";
        let out = self.helper(runner, &[BUSYBOX, "sh", "-c", s], 1 << 20, Duration::from_secs(300)).await.ok()?;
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
        let _ = self.helper(runner, &[BUSYBOX, "rm", "-rf", &d], 4096, Duration::from_secs(300)).await;
        self.set_slot(runner, slot, Some(Slot::Empty));
    }

    async fn clear_cache(&self, runner: &str) {
        let s = "/roll/tools/busybox find /roll-cache -mindepth 1 -maxdepth 1 -exec /roll/tools/busybox rm -rf {} +";
        let _ = self.helper(runner, &[BUSYBOX, "sh", "-c", s], 4096, Duration::from_secs(300)).await;
    }

    async fn drop_cache(&self, repo: &str, stage: Option<Stage>) {
        let stages = match stage {
            Some(s) => vec![s],
            None => vec![Stage::Change, Stage::Landing],
        };
        for s in stages {
            let _ = docker(&["volume", "rm", "-f", &cache_volume(repo, s)]).await;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_process_nothing_accounts_for_is_a_stray() {
        // Host pids: 100 the init, 101 its shell; 200 a live job's exec with 201 under it; 300
        // orphaned under the init; 400 whose parent isn't listed.
        let procs = [(100, 90), (101, 100), (200, 95), (201, 200), (300, 100), (301, 300), (400, 999)];
        let roots = [200].into_iter().collect();
        assert_eq!(super::strays(&procs, &[100, 101], &roots), [300, 301, 400]);
    }
}
