//! Computes that are roll's own engine (`crates/pg-engine`): a `roll-engine` process each, on
//! this node, with its data kept in object storage (`pg_remote`). A compute that stops leaves
//! nothing here: the next start, on any node, reads it back.
//!
//! - **A process each**, so a crash, a full memory or a fault in the engine stays with one
//!   database. It ends with this one (`PR_SET_PDEATHSIG`): what it had acknowledged is in object
//!   storage.
//! - **It holds nothing of roll's**: an empty environment, no credential, no route to object
//!   storage. It tells this process of its files over a socket and this one stores them.
//! - **Memory** is watched here, since a node's container is one for all: a compute over its limit
//!   is ended ([`Compute`]), and the kernel, out of memory, takes a compute before it takes rolld.

use crate::compute::Ports;
use anyhow::{Context, bail};
use pg_remote::{Options, Remote};
use pg_storage::Objects;
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};
use tracing::{info, warn};

/// How long a compute asked to stop has to end its sessions and write its files down.
const STOP: Duration = Duration::from_secs(60);
/// How often a compute's memory is looked at.
const WATCH: Duration = Duration::from_secs(1);
/// The last lines a compute wrote to its log, for when it doesn't start.
const LINES: usize = 40;
/// Sessions of one compute at once.
const MAX_CONNECTIONS: u32 = 200;

/// Where a branch's data is in object storage. `dir` changes when a restore or a reset gives the
/// branch other data ([`crate::store::Branch::dir_name`]).
pub fn prefix(dir: &str) -> String {
    format!("postgres/{dir}")
}

pub struct EngineSpec<'a> {
    pub endpoint_id: &'a str,
    /// [`prefix`] of the branch's data.
    pub prefix: String,
    pub password: &'a str,
    /// The most memory it may take before it's ended.
    pub mem_mb: u64,
    /// How far back its data stays readable.
    pub history: Duration,
}

/// A running compute, looked after by [`supervise`].
struct Compute {
    port: u16,
    pid: u32,
    remote: Arc<Remote>,
    /// The most memory it may take, in bytes.
    limit: u64,
    /// Asks it to stop.
    stop: watch::Sender<bool>,
    /// True once it's gone and its files with it.
    gone: watch::Receiver<bool>,
    /// The CPU time it had taken when last asked.
    cpu: Mutex<(Instant, f64)>,
}

type Computes = Arc<Mutex<HashMap<String, Arc<Compute>>>>;

pub struct EngineDriver {
    bin: PathBuf,
    /// `roll-engine@sha256:…`: what runs, as an image's reference names it.
    pub image: String,
    dir: PathBuf,
    objects: Objects,
    computes: Computes,
    spawner: std::sync::mpsc::Sender<(Command, oneshot::Sender<std::io::Result<Child>>)>,
    pub host_cpus: f64,
}

impl EngineDriver {
    /// `bin`: a built `roll-engine`. `home`: where running computes' files go; what a process
    /// before this one left there is removed.
    pub fn new(bin: &Path, home: &Path, objects: Objects) -> anyhow::Result<Self> {
        let hash = Sha256::digest(std::fs::read(bin).with_context(|| format!("reading {}", bin.display()))?);
        let dir = home.join("engine");
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e).with_context(|| format!("clearing {}", dir.display())),
            _ => {}
        }
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        keep_environment_private();
        // Every compute is started by one thread that never ends: `PR_SET_PDEATHSIG` is about the
        // thread that started a process, and tokio's come and go.
        let (spawner, asked) = std::sync::mpsc::channel::<(Command, oneshot::Sender<std::io::Result<Child>>)>();
        let runtime = tokio::runtime::Handle::current();
        std::thread::Builder::new().name("roll-engines".into()).spawn(move || {
            let _entered = runtime.enter();
            for (mut command, answer) in asked {
                let _ = answer.send(command.spawn());
            }
        })?;
        Ok(EngineDriver {
            bin: bin.to_path_buf(),
            image: format!("roll-engine@sha256:{}", hex::encode(hash)),
            dir,
            objects,
            computes: Arc::default(),
            spawner,
            host_cpus: std::thread::available_parallelism().map_or(1.0, |n| n.get() as f64),
        })
    }

    fn compute(&self, endpoint_id: &str) -> Option<Arc<Compute>> {
        self.computes.lock().unwrap().get(endpoint_id).cloned()
    }

    /// Start a compute, once it answers and has its `main` database. Whoever had its data before
    /// (another node, a compute this one lost sight of) is refused from here on.
    pub async fn run(&self, spec: &EngineSpec<'_>, ready: Duration) -> anyhow::Result<Ports> {
        self.stop(spec.endpoint_id).await?;
        let dir = self.dir.join(crate::ids::new_id(spec.endpoint_id));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let started = async {
            let begun = Instant::now();
            let options = Options { history: spec.history, ..Options::default() };
            let remote = Remote::open(self.objects.clone(), &spec.prefix, &dir.join("data"), options).await?;
            let restored = begun.elapsed();
            let c = self.start(spec, &dir, remote.clone(), ready).await.inspect_err(|_| remote.fail("it didn't start"))?;
            let bytes = remote.bytes().await;
            info!(endpoint = spec.endpoint_id, bytes, restored_ms = restored.as_millis() as u64, ms = begun.elapsed().as_millis() as u64, "engine started");
            anyhow::Ok(c)
        }
        .await;
        match started {
            Ok(port) => Ok(Ports { direct: port, pooled: None }),
            Err(e) => {
                // (A compute that got as far as being looked after is gone by now, or going.)
                let _ = self.stop(spec.endpoint_id).await;
                let _ = std::fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }

    async fn start(&self, spec: &EngineSpec<'_>, dir: &Path, remote: Arc<Remote>, ready: Duration) -> anyhow::Result<u16> {
        let socket = dir.join("s");
        let serving = tokio::spawn(remote.clone().serve(tokio::net::UnixListener::bind(&socket).context("the compute's storage socket")?));
        let addr_file = dir.join("addr");
        let mut command = Command::new(&self.bin);
        command
            .env_clear()
            .env("ROLL_ENGINE_PASSWORD", spec.password)
            .env("ROLL_ENGINE_REMOTE", &socket)
            // The size it's ended over (`supervise`), which it can't see: the cgroup is all computes'. An older engine ignores it.
            .env("ROLL_ENGINE_MEMORY_MB", spec.mem_mb.to_string())
            // The files a large DELETE leaves are merged, not written anew as it reads. To be taken out with the next engine.
            .env("ROLL_SCAN_REWRITE", "0")
            .args(["--listen", "127.0.0.1:0", "--user", crate::control::SUPERUSER, "--shared-preload-libraries", "pg_stat_statements"])
            .args(["--memory-budget-mb", &(spec.mem_mb / 8).max(16).to_string(), "-c", &format!("max_connections={MAX_CONNECTIONS}")])
            .arg("--addr-file")
            .arg(&addr_file)
            .arg("--data")
            .arg(remote.root())
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe { command.pre_exec(end_with_parent) };
        let (answer, spawned) = oneshot::channel();
        self.spawner.send((command, answer)).ok().context("the thread that starts computes is gone")?;
        let mut child = spawned.await?.with_context(|| format!("starting {}", self.bin.display()))?;
        let pid = child.id().context("the compute ended at once")?;
        let lines = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(err) = child.stderr.take() {
            tokio::spawn(keep_lines(err, lines.clone()));
        }

        let (begun, mut pause) = (Instant::now(), Duration::from_millis(2));
        let mut first = goes_first(pid);
        let port = loop {
            if let Ok(addr) = std::fs::read_to_string(&addr_file) {
                break addr.parse::<SocketAddr>().context("the compute's address")?.port();
            }
            if let Some(status) = child.try_wait()? {
                bail!("the compute ended ({status}):\n{}", said(&lines));
            }
            if begun.elapsed() > ready {
                bail!("the compute isn't ready after {ready:?}:\n{}", said(&lines));
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(Duration::from_millis(50));
            // (The kernel hands its files over a moment after the exec that `spawn` waits for.)
            if first.is_err() {
                first = goes_first(pid);
            }
        };
        if let Err(e) = first {
            warn!(endpoint = spec.endpoint_id, error = %e, "the engine wouldn't go before roll when memory runs out");
        }
        make_main(port, spec.password).await?;

        let (stop, gone) = (watch::Sender::new(false), watch::Sender::new(false));
        let compute = Arc::new(Compute {
            port,
            pid,
            remote,
            limit: spec.mem_mb << 20,
            stop,
            gone: gone.subscribe(),
            cpu: Mutex::new((Instant::now(), 0.0)),
        });
        self.computes.lock().unwrap().insert(spec.endpoint_id.to_string(), compute.clone());
        tokio::spawn(supervise(spec.endpoint_id.to_string(), compute, child, dir.to_path_buf(), lines, serving, gone, self.computes.clone()));
        Ok(port)
    }

    /// Stop a compute: its sessions end, and its files are written down whole. None running is
    /// fine.
    pub async fn stop(&self, endpoint_id: &str) -> anyhow::Result<()> {
        let Some(c) = self.compute(endpoint_id) else { return Ok(()) };
        c.stop.send_replace(true);
        let _ = c.gone.clone().wait_for(|gone| *gone).await;
        Ok(())
    }

    /// Stop every compute of this node (it's going away).
    pub async fn stop_all(&self) {
        let ids: Vec<String> = self.computes.lock().unwrap().keys().cloned().collect();
        futures::future::join_all(ids.iter().map(|id| self.stop(id))).await;
    }

    /// End a compute at once: another node has its data from here on.
    pub fn abandon(&self, endpoint_id: &str, why: &str) {
        if let Some(c) = self.compute(endpoint_id) {
            c.remote.fail(why);
        }
    }

    pub fn ports(&self, endpoint_id: &str) -> Option<Ports> {
        self.compute(endpoint_id).map(|c| Ports { direct: c.port, pooled: None })
    }

    pub fn memory_in_use(&self, endpoint_id: &str) -> Option<u64> {
        resident(self.compute(endpoint_id)?.pid)
    }

    /// The cores each compute used since it was last asked.
    pub fn cpu_usage(&self) -> HashMap<String, f64> {
        let computes: Vec<_> = self.computes.lock().unwrap().iter().map(|(id, c)| (id.clone(), c.clone())).collect();
        let mut out = HashMap::new();
        for (id, c) in computes {
            let Some(now) = cpu_seconds(c.pid) else { continue };
            let mut last = c.cpu.lock().unwrap();
            let elapsed = last.0.elapsed().as_secs_f64();
            if elapsed > 0.0 {
                out.insert(id, (now - last.1).max(0.0) / elapsed);
            }
            *last = (Instant::now(), now);
        }
        out
    }
}

enum Next {
    Ended(std::io::Result<std::process::ExitStatus>),
    Stop,
    End(String),
}

async fn asked(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

/// Look after a compute until it's gone, whatever ends it, and clear what it leaves.
#[allow(clippy::too_many_arguments)]
async fn supervise(
    id: String,
    c: Arc<Compute>,
    mut child: Child,
    dir: PathBuf,
    lines: Arc<Mutex<VecDeque<String>>>,
    serving: tokio::task::JoinHandle<anyhow::Result<()>>,
    gone: watch::Sender<bool>,
    computes: Computes,
) {
    let mut stop = c.stop.subscribe();
    let mut tick = tokio::time::interval(WATCH);
    let mut deadline: Option<tokio::time::Instant> = None;
    let status = loop {
        let next = tokio::select! {
            status = child.wait() => Next::Ended(status),
            _ = asked(&mut stop), if deadline.is_none() => Next::Stop,
            why = c.remote.failed() => Next::End(format!("its data can't be kept any more: {why}")),
            _ = tokio::time::sleep_until(deadline.unwrap_or_else(tokio::time::Instant::now)), if deadline.is_some() => Next::End("it didn't stop in time".into()),
            _ = tick.tick() => match resident(c.pid) {
                Some(used) if used > c.limit => Next::End(format!("it took {} MB of memory, over its {} MB", used >> 20, c.limit >> 20)),
                _ => continue,
            },
        };
        match next {
            Next::Ended(status) => break status,
            Next::Stop => {
                // SIGINT: PostgreSQL's fast shutdown.
                // SAFETY: a plain kill(2) of our own child, which hasn't been waited for.
                unsafe { libc::kill(c.pid as i32, libc::SIGINT) };
                deadline = Some(tokio::time::Instant::now() + STOP);
            }
            Next::End(why) => {
                warn!(endpoint = %id, why, "ending a compute");
                let _ = child.start_kill();
                break child.wait().await;
            }
        }
    };
    let clean = status.as_ref().is_ok_and(|s| s.success());
    if clean {
        if let Err(e) = c.remote.close().await {
            // Nothing is lost: the log has every change; the next start reads more of it.
            warn!(endpoint = %id, error = format!("{e:#}"), "a stopped compute's checkpoint failed");
        }
    } else {
        // Its log's lines can hold a customer's SQL: only what a fault of the engine's own says.
        let fault: Vec<String> = lines.lock().unwrap().iter().filter(|l| l.contains("panicked at") || l.contains("PANIC:")).cloned().collect();
        warn!(endpoint = %id, status = ?status, fault = fault.join(" | "), "a compute ended");
        c.remote.fail("the compute ended");
    }
    serving.abort();
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir)).await;
    {
        let mut all = computes.lock().unwrap();
        if all.get(&id).is_some_and(|now| Arc::ptr_eq(now, &c)) {
            all.remove(&id);
        }
    }
    gone.send_replace(true);
}

/// The database every project has, as `POSTGRES_DB` makes it in the Docker image.
async fn make_main(port: u16, password: &str) -> anyhow::Result<()> {
    let mut config = tokio_postgres::Config::new();
    config.host("127.0.0.1").port(port).user(crate::control::SUPERUSER).password(password).dbname("postgres").connect_timeout(Duration::from_secs(10));
    let (client, connection) = config.connect(tokio_postgres::NoTls).await.context("connecting to the compute")?;
    let connection = tokio::spawn(connection);
    if client.query_opt("SELECT 1 FROM pg_catalog.pg_database WHERE datname = 'main'", &[]).await?.is_none() {
        client.batch_execute("CREATE DATABASE main").await.context("making the main database")?;
    }
    drop(client);
    let _ = connection.await;
    Ok(())
}

async fn keep_lines(from: impl tokio::io::AsyncRead + Unpin, lines: Arc<Mutex<VecDeque<String>>>) {
    let mut from = BufReader::new(from);
    let mut line = Vec::new();
    loop {
        line.clear();
        // (A line can be a whole statement: only its start is kept.)
        match read_line(&mut from, &mut line).await {
            Ok(true) => {}
            _ => return,
        }
        let mut l = lines.lock().unwrap();
        if l.len() == LINES {
            l.pop_front();
        }
        l.push_back(String::from_utf8_lossy(&line).trim_end().to_string());
    }
}

/// The next line, its first 1000 bytes. False: no more.
async fn read_line(from: &mut (impl tokio::io::AsyncBufRead + Unpin), line: &mut Vec<u8>) -> std::io::Result<bool> {
    loop {
        let data = from.fill_buf().await?;
        if data.is_empty() {
            return Ok(!line.is_empty());
        }
        let end = data.iter().position(|b| *b == b'\n');
        let n = end.map_or(data.len(), |i| i + 1);
        line.extend_from_slice(&data[..n.min(1000usize.saturating_sub(line.len()))]);
        from.consume(n);
        if end.is_some() {
            return Ok(true);
        }
    }
}

fn said(lines: &Mutex<VecDeque<String>>) -> String {
    lines.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n")
}

/// Another process of the same user (a compute is one) can't read this one's environment or
/// memory, which hold its credentials.
fn keep_environment_private() {
    #[cfg(target_os = "linux")]
    // SAFETY: only sets a flag of this process.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
}

/// In a compute's process before it's the engine: end when roll does.
fn end_with_parent() -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    // SAFETY: prctl is async-signal-safe and only sets a flag of this process.
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Compute `pid` goes first when the machine is out of memory. Set from here once it's the engine:
/// between fork and exec it's as private as roll is ([`keep_environment_private`]), so its files in
/// /proc are root's.
fn goes_first(pid: u32) -> std::io::Result<()> {
    match cfg!(target_os = "linux") {
        true => std::fs::write(format!("/proc/{pid}/oom_score_adj"), "1000"),
        false => Ok(()),
    }
}

/// The memory a process holds of its own, in bytes (what it maps of files isn't).
fn resident(pid: u32) -> Option<u64> {
    let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let mut n = statm.split_whitespace().skip(1).map(|v| v.parse::<u64>().ok());
    let (resident, shared) = (n.next()??, n.next()??);
    // SAFETY: sysconf only reads a constant of the system.
    let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    Some(resident.saturating_sub(shared) * page)
}

/// The CPU time a process has taken.
fn cpu_seconds(pid: u32) -> Option<f64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // (After the name, which may hold anything: state is field 3, utime and stime 14 and 15.)
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(11);
    let ticks: f64 = fields.next()?.parse::<f64>().ok()? + fields.next()?.parse::<f64>().ok()?;
    // SAFETY: as above.
    Some(ticks / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// roll's own files in /proc are kept from its user, and a process it starts is as private
    /// until it's the engine.
    #[test]
    fn a_compute_goes_before_roll_when_memory_runs_out() {
        keep_environment_private();
        let mut command = std::process::Command::new("sleep");
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe { std::os::unix::process::CommandExt::pre_exec(command.arg("60"), end_with_parent) };
        let mut compute = command.spawn().unwrap();
        let begun = Instant::now();
        while goes_first(compute.id()).is_err() && begun.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let score = std::fs::read_to_string(format!("/proc/{}/oom_score_adj", compute.id()));
        compute.kill().unwrap();
        compute.wait().unwrap();
        assert_eq!(score.unwrap().trim(), "1000");
    }
}
