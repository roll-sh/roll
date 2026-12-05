//! The Docker Engine API over the daemon's Unix socket, for the calls on a wake's path (start,
//! unpause, logs, inspect, wait, stop). Each `docker` CLI call is a process that loads its config
//! and dials the same socket; on a cold start that was most of the time roll spent.
//!
//! Only used when the daemon is a local socket: `DOCKER_HOST` unset (`/var/run/docker.sock`) or
//! `unix://…`. Anything else (tcp, ssh, a CLI context) stays on the CLI.

use crate::logs::LineWriter;
use anyhow::{Context, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use std::path::PathBuf;

/// What every exec's processes carry in their environment, with a value of the exec's own: how
/// [`Engine::sweep`] finds them in the container when rolld can't reach them from here.
const SESSION_VAR: &str = "ROLL_EXEC_SESSION";

/// An exec's id as [`super::Shell`] and [`super::Exec`] carry it: Docker's, and its marker.
fn exec_parts(id: &str) -> (&str, &str) {
    id.split_once('.').unwrap_or((id, ""))
}

/// An exec's processes as one inspect found them: whether it ran, its first process's pid (in
/// Docker's pid namespace) and its container.
struct Found {
    running: bool,
    pid: i32,
    container: String,
}

/// Whether the process `pid` on this host is in `container`'s cgroup: rolld in another pid
/// namespace (or on macOS) sees another process there, or none.
fn host_pid_in(pid: i32, container: &str) -> bool {
    if pid <= 1 || container.len() < 12 {
        return false;
    }
    std::fs::read_to_string(format!("/proc/{pid}/cgroup")).is_ok_and(|cgroup| cgroup.contains(container))
}

/// `signal` to the process group of `pid` on this host: whether rolld may and it went.
fn signal_host_group(pid: i32, signal: super::ExecSignal) -> bool {
    // SAFETY: kill(2) takes no pointers; a negative pid is the process group.
    unsafe { libc::kill(-pid, signal.number()) == 0 }
}

/// OCI runtimes whose containers' processes are this kernel's own, so an exec's `Pid` is the
/// command's process. Under gVisor (`runsc`) or a VM runtime it may be a helper of the sandbox's
/// on the host, in the container's cgroup.
const KERNEL_RUNTIMES: [&str; 5] = ["", "runc", "crun", "youki", "io.containerd.runc.v2"];

use std::time::Duration;
use tokio::net::UnixStream;

/// Bytes read from one non-streaming answer (an inspect is a few KiB).
const ANSWER_MAX: usize = 4 << 20;
/// How long a call that should be quick may take: a hung daemon fails a wake instead of holding
/// it (and every request behind it) forever.
const QUICK: Duration = Duration::from_secs(60);
const NAME: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.');

#[derive(Clone, Debug)]
pub struct Engine {
    socket: PathBuf,
}

/// What a wake needs from `GET /containers/{name}/json`.
#[derive(Debug, PartialEq)]
pub struct Inspect {
    pub id: String,
    pub running: bool,
    pub host_port: Option<u16>,
    /// The CPU limit roll gave it (`sh.roll.apps.cpu`, nano-CPUs), whatever it runs with now.
    pub cpu_nanos: Option<i64>,
    /// Its last exit: the code, and whether the kernel killed it for its memory limit.
    pub exit_code: Option<i32>,
    pub oom_killed: bool,
    /// Its main process on this host, while it runs (its network namespace is
    /// `/proc/<pid>/net`).
    pub pid: Option<u32>,
    /// The gateways of the networks it's on: where the host's own connections come from.
    pub gateways: Vec<std::net::IpAddr>,
    /// The first TCP port it exposes.
    pub exposed: Option<u16>,
    /// A closed instance's (`sh.roll.apps.closed`: its port) address on its network, which
    /// changes with each start.
    pub closed: Option<std::net::SocketAddr>,
    /// The (first) network it's on.
    pub network: Option<String>,
    /// Its health check's verdict (`starting`, `healthy`, `unhealthy`), when it has one.
    pub health: Option<String>,
    /// Each published container port and the host port it's on (the main one's is `host_port`).
    pub published: std::collections::BTreeMap<u16, u16>,
    /// The same over UDP (a UDP service's port).
    pub published_udp: std::collections::BTreeMap<u16, u16>,
}

impl Engine {
    /// The local socket the CLI would use, if it's a socket on this host.
    pub fn local() -> Option<Engine> {
        Self::for_host(std::env::var("DOCKER_HOST").ok().as_deref(), std::env::var_os("DOCKER_CONTEXT").is_some())
    }

    fn for_host(host: Option<&str>, context: bool) -> Option<Engine> {
        let socket = match host {
            Some(h) => PathBuf::from(h.strip_prefix("unix://")?),
            None if context => return None,
            None => PathBuf::from("/var/run/docker.sock"),
        };
        socket.exists().then_some(Engine { socket })
    }

    async fn send(&self, method: Method, path: &str, json: Option<Bytes>) -> anyhow::Result<Response<Incoming>> {
        let stream = UnixStream::connect(&self.socket).await.with_context(|| format!("connecting to {}", self.socket.display()))?;
        let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let mut req = Request::builder().method(method).uri(path).header("host", "docker");
        if json.is_some() {
            req = req.header("content-type", "application/json");
        }
        Ok(tx.send_request(req.body(Full::new(json.unwrap_or_default()))?).await?)
    }

    /// A quick call whose answer is small: its status and body. Errors carry the daemon's
    /// message.
    async fn call(&self, method: Method, path: &str) -> anyhow::Result<(StatusCode, Bytes)> {
        self.call_within(method, path, None, Some(QUICK)).await
    }

    async fn call_within(&self, method: Method, path: &str, json: Option<Bytes>, within: Option<Duration>) -> anyhow::Result<(StatusCode, Bytes)> {
        match within {
            Some(d) => tokio::time::timeout(d, self.call_unbounded(method, path, json)).await.map_err(|_| anyhow::anyhow!("docker didn't answer {path} within {} s", d.as_secs()))?,
            None => self.call_unbounded(method, path, json).await,
        }
    }

    async fn call_unbounded(&self, method: Method, path: &str, json: Option<Bytes>) -> anyhow::Result<(StatusCode, Bytes)> {
        let res = self.send(method, path, json).await?;
        let status = res.status();
        let body = Limited::new(res.into_body(), ANSWER_MAX).collect().await.map_err(|e| anyhow::anyhow!("reading {path}: {e}"))?.to_bytes();
        if !status.is_success() && status != StatusCode::NOT_MODIFIED {
            #[derive(Deserialize)]
            struct Message {
                message: String,
            }
            let msg = serde_json::from_slice::<Message>(&body).map(|m| m.message).unwrap_or_else(|_| String::from_utf8_lossy(&body).into_owned());
            bail!("{}", msg.trim());
        }
        Ok((status, body))
    }

    fn container(name: &str, action: &str) -> String {
        format!("/containers/{}/{action}", utf8_percent_encode(name, NAME))
    }

    /// Create a container from an Engine API config (`POST /containers/create`): its id. The
    /// config carries the environment as values, never through a file or argv.
    pub async fn create(&self, name: &str, config: &serde_json::Value) -> anyhow::Result<String> {
        #[derive(Deserialize)]
        struct Created {
            #[serde(rename = "Id")]
            id: String,
        }
        let path = format!("/containers/create?name={}", utf8_percent_encode(name, NAME));
        let (_, body) = self.call_within(Method::POST, &path, Some(Bytes::from(serde_json::to_vec(config)?)), Some(QUICK)).await?;
        Ok(serde_json::from_slice::<Created>(&body)?.id)
    }

    /// An exec of `cmd` with a TTY in a running container, its terminal stream (Docker hijacks
    /// the connection: `Upgrade: tcp`), and the exec's id for [`Engine::resize`].
    pub async fn exec_tty(&self, name: &str, cmd: &[&str], env: &[&str], cols: u16, rows: u16) -> anyhow::Result<(String, hyper::upgrade::Upgraded)> {
        self.exec_hijacked(name, cmd, env, Some((cols, rows))).await
    }

    /// An exec of `cmd` without a terminal: its stdin, its stdout and stderr apart (as
    /// [`super::Exec`] has them), and its id for [`Engine::exec_exit`]. Closing stdin half-closes
    /// the connection, which Docker passes on as the command's end of input.
    pub async fn exec_piped(&self, name: &str, cmd: &[&str]) -> anyhow::Result<super::Exec> {
        let (id, io) = self.exec_hijacked(name, cmd, &[], None).await?;
        let (mut out, stdin) = tokio::io::split(TokioIo::new(io));
        let (tx, output) = tokio::sync::mpsc::channel(16);
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            // Docker's stream without a TTY: frames of an 8-byte header (stream, 0, 0, 0, length
            // big-endian) and that many bytes, read in pieces of at most 32 KiB however long a
            // frame says it is.
            let mut header = [0u8; 8];
            while out.read_exact(&mut header).await.is_ok() {
                let stream = if header[0] == 2 { 2 } else { 1 };
                let mut left = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
                while left > 0 {
                    let mut buf = vec![0u8; left.min(32 << 10)];
                    if out.read_exact(&mut buf).await.is_err() {
                        return;
                    }
                    left -= buf.len();
                    if tx.send((stream, Bytes::from(buf))).await.is_err() {
                        return;
                    }
                }
            }
        });
        Ok(super::Exec { id, stdin: Box::new(stdin), output })
    }

    /// An exec's exit code, once it has exited (`GET /exec/{id}/json`).
    pub async fn exec_exit(&self, exec: &str) -> Option<i32> {
        let (exec, _) = exec_parts(exec);
        #[derive(Deserialize)]
        struct State {
            #[serde(rename = "Running")]
            running: bool,
            #[serde(rename = "ExitCode")]
            exit_code: Option<i32>,
        }
        let (_, body) = self.call(Method::GET, &format!("/exec/{}/json", utf8_percent_encode(exec, NAME))).await.ok()?;
        let s: State = serde_json::from_slice(&body).ok()?;
        s.exit_code.filter(|_| !s.running)
    }

    async fn exec_hijacked(&self, name: &str, cmd: &[&str], env: &[&str], tty: Option<(u16, u16)>) -> anyhow::Result<(String, hyper::upgrade::Upgraded)> {
        #[derive(Deserialize)]
        struct Created {
            #[serde(rename = "Id")]
            id: String,
        }
        // Its processes carry a marker of their own, by which [`Engine::sweep`] finds them in
        // the container; the id callers get carries it too.
        let mut marker = [0u8; 16];
        getrandom::fill(&mut marker).map_err(|e| anyhow::anyhow!("system randomness: {e}"))?;
        let marker = hex::encode(marker);
        let session = format!("{SESSION_VAR}={marker}");
        let env: Vec<&str> = env.iter().copied().chain([session.as_str()]).collect();
        let mut config = serde_json::json!({ "AttachStdin": true, "AttachStdout": true, "AttachStderr": true, "Tty": tty.is_some(), "Cmd": cmd, "Env": env });
        let mut start = serde_json::json!({ "Detach": false, "Tty": tty.is_some() });
        if let Some((cols, rows)) = tty {
            config["ConsoleSize"] = serde_json::json!([rows, cols]);
            start["ConsoleSize"] = serde_json::json!([rows, cols]);
        }
        let (_, body) = self.call_within(Method::POST, &Self::container(name, "exec"), Some(Bytes::from(serde_json::to_vec(&config)?)), Some(QUICK)).await?;
        let id = serde_json::from_slice::<Created>(&body)?.id;
        let stream = UnixStream::connect(&self.socket).await.with_context(|| format!("connecting to {}", self.socket.display()))?;
        let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn.with_upgrades());
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/exec/{}/start", utf8_percent_encode(&id, NAME)))
            .header("host", "docker")
            .header("content-type", "application/json")
            .header("connection", "Upgrade")
            .header("upgrade", "tcp")
            .body(Full::new(Bytes::from(serde_json::to_vec(&start)?)))?;
        let res = tx.send_request(req).await?;
        if res.status() != StatusCode::SWITCHING_PROTOCOLS {
            let status = res.status();
            let body = Limited::new(res.into_body(), ANSWER_MAX).collect().await.map(|b| b.to_bytes()).unwrap_or_default();
            bail!("starting the command: {status} {}", String::from_utf8_lossy(&body).trim());
        }
        Ok((format!("{id}.{marker}"), hyper::upgrade::on(res).await?))
    }

    pub async fn resize(&self, exec: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        let (exec, _) = exec_parts(exec);
        self.call(Method::POST, &format!("/exec/{}/resize?h={rows}&w={cols}", utf8_percent_encode(exec, NAME))).await.map(|_| ())
    }

    /// Send `signal` to an exec's processes (a client's signal): nothing once it has exited.
    pub async fn exec_signal(&self, exec: &str, signal: super::ExecSignal) -> anyhow::Result<()> {
        let (id, marker) = exec_parts(exec);
        let found = self.exec_find(id).await?;
        if !found.running {
            return Ok(());
        }
        self.signal_found(&found, marker, signal).await
    }

    /// End what an exec runs after its session ended before it: Docker doesn't end an exec when
    /// its attach closes. SIGHUP while it runs, then after `grace` SIGKILL whether or not it has
    /// exited (what it started may ignore SIGHUP: `nohup`), to the processes the first inspect
    /// found: the kernel doesn't give a new process the pid of a group that still has members,
    /// and the host path checks the pid's cgroup again.
    pub async fn exec_hang_up(&self, exec: &str, grace: Duration) -> anyhow::Result<()> {
        let (id, marker) = exec_parts(exec);
        let first = self.exec_find(id).await?;
        if first.running
            && let Err(e) = self.signal_found(&first, marker, super::ExecSignal::Hup).await
        {
            tracing::debug!(error = %e, "apps: hanging up an exec");
        }
        tokio::time::sleep(grace).await;
        let running = self.exec_find(id).await.is_ok_and(|f| f.running);
        self.signal_found(&Found { running, ..first }, marker, super::ExecSignal::Kill).await
    }

    /// Where an exec's processes are, as Docker says now (`GET /exec/{id}/json`).
    async fn exec_find(&self, id: &str) -> anyhow::Result<Found> {
        #[derive(Deserialize)]
        struct State {
            #[serde(rename = "Running")]
            running: bool,
            #[serde(rename = "Pid")]
            pid: i32,
            #[serde(rename = "ContainerID")]
            container: String,
        }
        let (_, body) = self.call(Method::GET, &format!("/exec/{}/json", utf8_percent_encode(id, NAME))).await?;
        let s: State = serde_json::from_slice(&body)?;
        Ok(Found { running: s.running, pid: s.pid, container: s.container })
    }

    /// `signal` to what `found` names: its process group on this host when rolld may signal it
    /// here (the same pid namespace, allowed to: Docker starts an exec as a session and group of
    /// its own, so the group is the command and what it started); else every process in the
    /// container carrying the exec's [`SESSION_VAR`] ([`Engine::sweep`]). A KILL always sweeps
    /// too, after the group: what left the group (`setsid`) still carries the marker.
    async fn signal_found(&self, found: &Found, marker: &str, signal: super::ExecSignal) -> anyhow::Result<()> {
        // The pid is checked to be the container's just before it's signalled, after Docker's
        // round trip: a pid reused meanwhile is never signalled.
        let host = found.running && self.kernel_runtime(&found.container).await && host_pid_in(found.pid, &found.container) && signal_host_group(found.pid, signal);
        if host && signal != super::ExecSignal::Kill {
            return Ok(());
        }
        let matched = self.sweep(&found.container, marker, signal).await?;
        if matched == 0 && found.running && !host && signal == super::ExecSignal::Kill {
            tracing::warn!(container = %found.container, "apps: an exec outlived its session and its KILL sweep matched no process (they dropped ROLL_EXEC_SESSION, or run as another user than the container's)");
        }
        Ok(())
    }

    /// Whether `container` runs under one of the [`KERNEL_RUNTIMES`] (its `HostConfig.Runtime`).
    async fn kernel_runtime(&self, container: &str) -> bool {
        #[derive(Deserialize)]
        struct Container {
            #[serde(rename = "HostConfig")]
            host: Host,
        }
        #[derive(Deserialize)]
        struct Host {
            #[serde(rename = "Runtime", default)]
            runtime: String,
        }
        match self.call(Method::GET, &Self::container(container, "json")).await {
            Ok((_, body)) => serde_json::from_slice::<Container>(&body).is_ok_and(|c| KERNEL_RUNTIMES.contains(&c.host.runtime.as_str())),
            Err(_) => false,
        }
    }

    /// `signal` to every process in `container` carrying an exec's `marker`, through a second
    /// exec there: how many it matched. It runs as the container's own user, never root: root
    /// without `CAP_SYS_PTRACE` (dropped) can't read another user's `/proc/<pid>/environ`, and the
    /// container's user can read its own processes'.
    async fn sweep(&self, container: &str, marker: &str, signal: super::ExecSignal) -> anyhow::Result<usize> {
        anyhow::ensure!(!marker.is_empty() && marker.bytes().all(|b| b.is_ascii_hexdigit()), "this exec has no session marker to find its processes by");
        // `/proc/*/environ` read as bytes: grep finds the marker between its NULs. Not this
        // shell's own (it carries a marker of its own), and a process gone meanwhile is skipped.
        let script = format!("n=0; for d in /proc/[0-9]*; do if grep -qF {SESSION_VAR}={marker} \"$d/environ\" 2>/dev/null; then n=$((n+1)); kill -s {} \"${{d#/proc/}}\" 2>/dev/null; fi; done; echo $n", signal.name());
        let mut sweep = self.exec_piped(container, &["sh", "-c", &script]).await?;
        drop(sweep.stdin);
        let mut said = Vec::new();
        tokio::time::timeout(QUICK, async {
            while let Some((stream, b)) = sweep.output.recv().await {
                if stream == 1 && said.len() < 64 {
                    said.extend_from_slice(&b);
                }
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("the signal's sweep didn't end within {} s", QUICK.as_secs()))?;
        String::from_utf8_lossy(&said).trim().parse().map_err(|_| anyhow::anyhow!("the signal's sweep didn't run (the image needs sh and grep): {:?}", String::from_utf8_lossy(&said)))
    }

    /// Pull `image` with a registry login (`X-Registry-Auth`), its progress to `log`.
    pub async fn pull(&self, image: &str, login: &super::RegistryLogin, log: &crate::logs::LogSink) -> anyhow::Result<()> {
        use base64::Engine as _;
        let auth = serde_json::json!({ "username": login.username, "password": login.password, "serveraddress": login.server });
        let header = base64::engine::general_purpose::URL_SAFE.encode(serde_json::to_vec(&auth)?);
        let stream = UnixStream::connect(&self.socket).await.with_context(|| format!("connecting to {}", self.socket.display()))?;
        let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/images/create?fromImage={}", utf8_percent_encode(image, NON_ALPHANUMERIC)))
            .header("host", "docker")
            .header("x-registry-auth", header)
            .body(Full::new(Bytes::new()))?;
        let res = tokio::time::timeout(QUICK, tx.send_request(req)).await.map_err(|_| anyhow::anyhow!("docker didn't start the pull"))??;
        let status = res.status();
        let mut body = res.into_body();
        let mut buf = Vec::new();
        let mut last = String::new();
        // A JSON object per line: `status`, or `error` (a failed pull still answers 200).
        while let Some(frame) = body.frame().await {
            let Ok(data) = frame?.into_data() else { continue };
            buf.extend_from_slice(&data);
            while let Some(i) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();
                let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line) else { continue };
                if let Some(e) = v["error"].as_str() {
                    bail!("pulling {image}: {e}");
                }
                if let Some(s) = v["status"].as_str() {
                    let s = match v["id"].as_str() {
                        Some(id) => format!("{id}: {s}"),
                        None => s.to_string(),
                    };
                    if s != last && !s.ends_with("Downloading") && !s.ends_with("Extracting") {
                        log.line(&s);
                        last = s;
                    }
                }
            }
            if buf.len() > ANSWER_MAX {
                buf.clear();
            }
        }
        if !status.is_success() {
            bail!("pulling {image}: {status}");
        }
        Ok(())
    }

    /// Start it; already running is fine (304).
    pub async fn start(&self, name: &str) -> anyhow::Result<()> {
        self.call(Method::POST, &Self::container(name, "start")).await.map(|_| ())
    }

    pub async fn pause(&self, name: &str) -> anyhow::Result<()> {
        self.call(Method::POST, &Self::container(name, "pause")).await.map(|_| ())
    }

    pub async fn unpause(&self, name: &str) -> anyhow::Result<()> {
        self.call(Method::POST, &Self::container(name, "unpause")).await.map(|_| ())
    }

    /// SIGKILL now; not running is fine.
    pub async fn kill(&self, name: &str) -> anyhow::Result<()> {
        match self.call(Method::POST, &format!("{}?signal=KILL", Self::container(name, "kill"))).await {
            Err(e) if e.to_string().contains("is not running") => Ok(()),
            r => r.map(|_| ()),
        }
    }

    /// SIGTERM, then SIGKILL after `secs`; already stopped is fine (304).
    pub async fn stop(&self, name: &str, secs: u64) -> anyhow::Result<()> {
        self.call_within(Method::POST, &format!("{}?t={secs}", Self::container(name, "stop")), None, Some(Duration::from_secs(secs) + QUICK)).await.map(|_| ())
    }

    /// Wait for it to exit: its exit code.
    pub async fn wait(&self, name: &str) -> anyhow::Result<i32> {
        #[derive(Deserialize)]
        struct Waited {
            #[serde(rename = "StatusCode")]
            status: i64,
        }
        let (_, body) = self.call_within(Method::POST, &Self::container(name, "wait"), None, None).await?;
        Ok(serde_json::from_slice::<Waited>(&body)?.status as i32)
    }

    /// Change a container's CPU cap (`NanoCpus`), running or not.
    pub async fn set_cpus(&self, name: &str, nanos: i64) -> anyhow::Result<()> {
        let body = Bytes::from(serde_json::to_vec(&serde_json::json!({ "NanoCpus": nanos }))?);
        self.call_within(Method::POST, &Self::container(name, "update"), Some(body), Some(QUICK)).await.map(|_| ())
    }

    /// The containers on `network` (`GET /containers/json`, running ones): each one's labels and
    /// its addresses there.
    pub async fn on_network(&self, network: &str) -> anyhow::Result<Vec<(std::collections::HashMap<String, String>, Vec<std::net::IpAddr>)>> {
        let filters = serde_json::json!({ "network": [network] }).to_string();
        let (_, body) = self.call(Method::GET, &format!("/containers/json?filters={}", utf8_percent_encode(&filters, NAME))).await?;
        Ok(parse_on_network(&body, network))
    }

    pub async fn inspect(&self, name: &str) -> anyhow::Result<Inspect> {
        let (_, body) = self.call(Method::GET, &Self::container(name, "json")).await?;
        parse_inspect(&body)
    }

    /// Follow its stdout and stderr from `since` (unix seconds and nanoseconds) until it stops.
    pub async fn follow(&self, name: &str, since: (i64, u32), mut out: LineWriter, mut err: LineWriter) -> anyhow::Result<()> {
        let path = format!("{}?follow=1&stdout=1&stderr=1&since={}.{:09}", Self::container(name, "logs"), since.0, since.1);
        let res = self.send(Method::GET, &path, None).await?;
        if !res.status().is_success() {
            bail!("logs: {}", res.status());
        }
        let mut body = res.into_body();
        let mut frames = Demux::default();
        while let Some(frame) = body.frame().await {
            let Ok(data) = frame?.into_data() else { continue };
            frames.push(&data, |stream, chunk| match stream {
                2 => err.push(chunk),
                _ => out.push(chunk),
            });
        }
        out.finish();
        err.finish();
        Ok(())
    }
}

/// `GET /containers/json`'s list: each container's labels and its addresses on `network`.
fn parse_on_network(body: &[u8], network: &str) -> Vec<(std::collections::HashMap<String, String>, Vec<std::net::IpAddr>)> {
    let Ok(serde_json::Value::Array(list)) = serde_json::from_slice::<serde_json::Value>(body) else { return Vec::new() };
    list.iter()
        .filter_map(|c| {
            let labels = c.get("Labels")?.as_object()?.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect();
            let net = c.pointer("/NetworkSettings/Networks")?.get(network)?;
            let ips = ["IPAddress", "GlobalIPv6Address"].iter().filter_map(|k| net.get(*k)?.as_str()?.parse().ok()).collect();
            Some((labels, ips))
        })
        .collect()
}

fn parse_inspect(body: &[u8]) -> anyhow::Result<Inspect> {
    #[derive(Deserialize)]
    struct Container {
        #[serde(rename = "Id")]
        id: String,
        #[serde(rename = "State")]
        state: State,
        #[serde(rename = "HostConfig")]
        host: Host,
        #[serde(rename = "Config", default)]
        config: Option<Config>,
        #[serde(rename = "NetworkSettings", default)]
        net: Option<NetSettings>,
    }
    #[derive(Deserialize)]
    struct Config {
        #[serde(rename = "Labels", default)]
        labels: Option<std::collections::BTreeMap<String, String>>,
        #[serde(rename = "ExposedPorts", default)]
        exposed: Option<std::collections::BTreeMap<String, serde_json::Value>>,
    }
    #[derive(Deserialize)]
    struct NetSettings {
        #[serde(rename = "Networks", default)]
        networks: Option<std::collections::BTreeMap<String, Endpoint>>,
        /// The ports as Docker bound them (a port asked for as any free one has its number here).
        #[serde(rename = "Ports", default)]
        ports: Option<std::collections::BTreeMap<String, Option<Vec<Binding>>>>,
    }
    #[derive(Deserialize)]
    struct Endpoint {
        #[serde(rename = "Gateway", default)]
        gateway: String,
        #[serde(rename = "IPAddress", default)]
        ip: String,
    }
    #[derive(Deserialize)]
    struct State {
        #[serde(rename = "Running")]
        running: bool,
        #[serde(rename = "ExitCode", default)]
        exit_code: Option<i32>,
        #[serde(rename = "OOMKilled", default)]
        oom_killed: bool,
        #[serde(rename = "Pid", default)]
        pid: u32,
        #[serde(rename = "Health", default)]
        health: Option<Health>,
    }
    #[derive(Deserialize)]
    struct Health {
        #[serde(rename = "Status", default)]
        status: String,
    }
    #[derive(Deserialize)]
    struct Host {
        #[serde(rename = "PortBindings", default)]
        ports: Option<std::collections::BTreeMap<String, Option<Vec<Binding>>>>,
    }
    #[derive(Deserialize)]
    struct Binding {
        #[serde(rename = "HostPort", default)]
        port: String,
    }
    let c: Container = serde_json::from_slice(body).context("reading an inspect")?;
    let labels = c.config.as_ref().and_then(|c| c.labels.clone()).unwrap_or_default();
    // The app's own port (`sh.roll.apps.port`) among others a domain sends to; else the first.
    let main: Option<u16> = labels.get("sh.roll.apps.port").and_then(|p| p.parse().ok());
    let bound = |proto: &str| -> std::collections::BTreeMap<u16, u16> {
        c.host.ports.iter().flatten().filter_map(|(k, b)| Some((k.strip_suffix(proto)?.parse().ok()?, b.iter().flatten().find_map(|b| b.port.parse().ok())?))).collect()
    };
    let published = bound("/tcp");
    // UDP's are asked for as any free port: their numbers are where Docker bound them.
    let published_udp: std::collections::BTreeMap<u16, u16> = c
        .net
        .as_ref()
        .and_then(|n| n.ports.as_ref())
        .into_iter()
        .flatten()
        .filter_map(|(k, b)| Some((k.strip_suffix("/udp")?.parse().ok()?, b.iter().flatten().find_map(|b| b.port.parse().ok())?)))
        .collect();
    let host_port = main.and_then(|m| published.get(&m).copied()).or_else(|| published.values().next().copied());
    let exposed = main.or_else(|| c.config.as_ref().and_then(|c| c.exposed.as_ref()).and_then(|e| e.keys().find_map(|k| k.strip_suffix("/tcp")?.parse().ok())));
    let cpu_nanos = labels.get("sh.roll.apps.cpu").and_then(|v| v.parse().ok());
    let named: Vec<(String, Endpoint)> = c.net.and_then(|n| n.networks).into_iter().flatten().collect();
    let network = named.first().map(|(n, _)| n.clone());
    let networks: Vec<Endpoint> = named.into_iter().map(|(_, e)| e).collect();
    let gateways = networks.iter().filter_map(|e| e.gateway.parse().ok()).collect();
    let closed = labels.get("sh.roll.apps.closed").and_then(|p| p.parse::<u16>().ok()).and_then(|p| Some(std::net::SocketAddr::new(networks.iter().find_map(|e| e.ip.parse().ok())?, p)));
    let pid = (c.state.running && c.state.pid > 0).then_some(c.state.pid);
    let health = c.state.health.map(|h| h.status).filter(|s| !s.is_empty());
    Ok(Inspect { id: c.id, running: c.state.running, host_port, cpu_nanos, exit_code: c.state.exit_code, oom_killed: c.state.oom_killed, pid, gateways, exposed, closed, network, health, published, published_udp })
}

/// Splits Docker's multiplexed log stream (a container without a TTY): frames of an 8-byte header
/// (stream, three zero bytes, a big-endian length) then that many bytes. Frames may cross reads.
#[derive(Default)]
struct Demux {
    buf: Vec<u8>,
}

impl Demux {
    fn push(&mut self, data: &[u8], mut each: impl FnMut(u8, &[u8])) {
        self.buf.extend_from_slice(data);
        let mut at = 0;
        while self.buf.len() - at >= 8 {
            let len = u32::from_be_bytes(self.buf[at + 4..at + 8].try_into().expect("4 bytes")) as usize;
            if self.buf.len() - at - 8 < len {
                break;
            }
            each(self.buf[at], &self.buf[at + 8..at + 8 + len]);
            at += 8 + len;
        }
        self.buf.drain(..at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_split_across_reads_come_out_whole_and_on_their_stream() {
        let mut wire = Vec::new();
        for (s, text) in [(1u8, &b"hello\n"[..]), (2, b"oops\n"), (1, b"bye\n")] {
            wire.extend([s, 0, 0, 0]);
            wire.extend((text.len() as u32).to_be_bytes());
            wire.extend(text);
        }
        let mut d = Demux::default();
        let mut got = Vec::new();
        for chunk in wire.chunks(3) {
            d.push(chunk, |s, b| got.push((s, b.to_vec())));
        }
        let joined: Vec<(u8, String)> = got.into_iter().map(|(s, b)| (s, String::from_utf8(b).unwrap())).collect();
        assert_eq!(joined, [(1, "hello\n".into()), (2, "oops\n".into()), (1, "bye\n".into())]);
        assert!(d.buf.is_empty());
        // Inspect reads the published ports (the main one is the labelled one) and an OOM kill.
        let two = br#"{"Id":"t","State":{"Running":true},"Config":{"Labels":{"sh.roll.apps.port":"8080"},"ExposedPorts":{"3000/tcp":{},"8080/tcp":{}}},"HostConfig":{"PortBindings":{"3000/tcp":[{"HostPort":"40001"}],"8080/tcp":[{"HostPort":"40002"}]}}}"#;
        let t = parse_inspect(two).unwrap();
        assert_eq!((t.host_port, t.exposed, t.published.get(&3000).copied()), (Some(40002), Some(8080), Some(40001)));
        let oom = br#"{"Id":"o","State":{"Running":false,"ExitCode":137,"OOMKilled":true},"HostConfig":{}}"#;
        let i = parse_inspect(oom).unwrap();
        assert_eq!((i.exit_code, i.oom_killed), (Some(137), true));
    }

    #[test]
    fn only_a_local_socket_is_used() {
        assert!(Engine::for_host(Some("tcp://10.0.0.1:2375"), false).is_none());
        assert!(Engine::for_host(Some("ssh://box"), false).is_none());
        assert!(Engine::for_host(None, true).is_none());
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("d.sock");
        let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        assert!(Engine::for_host(Some(&format!("unix://{}", sock.display())), false).is_some());
    }
}
