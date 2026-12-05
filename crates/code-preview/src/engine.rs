//! The few Docker Engine API calls roll CI's runners need from the host's side, over the daemon's
//! own socket (as roll apps' `runtime/engine.rs` does for its wake path): a runner's processes as
//! the kernel lists them for its cgroup (pids only, no names a job could shape), its execs and
//! their processes, and freezing it while those are read. Only when the daemon is a local socket
//! (`DOCKER_HOST` unset or `unix://…`).

use anyhow::{Context, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use std::path::PathBuf;
use std::time::Duration;
use tokio::net::UnixStream;

/// Bytes read from one answer (an inspect is a few KiB; a top a few per process).
const ANSWER_MAX: usize = 8 << 20;
const QUICK: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct Engine {
    socket: PathBuf,
}

/// What the host needs of a container.
#[derive(Debug)]
pub struct Container {
    pub running: bool,
    /// Its init's pid on the host.
    pub pid: u32,
    pub execs: Vec<String>,
}

/// One exec of a container: whether it runs, its process on the host, and what it was started as.
#[derive(Debug)]
pub struct Exec {
    pub running: bool,
    pub pid: u32,
    pub entrypoint: String,
    pub arguments: Vec<String>,
}

fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 128 && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

impl Engine {
    /// The local socket the CLI would use, if it's a socket on this host.
    pub fn local() -> Option<Engine> {
        let socket = match std::env::var("DOCKER_HOST").ok() {
            Some(h) => PathBuf::from(h.strip_prefix("unix://")?),
            None if std::env::var_os("DOCKER_CONTEXT").is_some() => return None,
            None => PathBuf::from("/var/run/docker.sock"),
        };
        socket.exists().then_some(Engine { socket })
    }

    async fn call(&self, method: Method, path: &str) -> anyhow::Result<Bytes> {
        match self.call_or_missing(method, path).await? {
            Some(b) => Ok(b),
            None => bail!("docker {path}: 404"),
        }
    }

    /// `None` for a 404.
    async fn call_or_missing(&self, method: Method, path: &str) -> anyhow::Result<Option<Bytes>> {
        let run = async {
            let stream = UnixStream::connect(&self.socket).await.with_context(|| format!("connecting to {}", self.socket.display()))?;
            let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
            tokio::spawn(conn);
            let req = Request::builder().method(method).uri(path).header("host", "docker").body(Full::new(Bytes::new()))?;
            let res = tx.send_request(req).await?;
            let status = res.status();
            let body = Limited::new(res.into_body(), ANSWER_MAX).collect().await.map_err(|e| anyhow::anyhow!("reading {path}: {e}"))?.to_bytes();
            if status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if !status.is_success() && status != StatusCode::NOT_MODIFIED {
                bail!("docker {path}: {status} {}", String::from_utf8_lossy(&body).trim());
            }
            Ok(Some(body))
        };
        tokio::time::timeout(QUICK, run).await.map_err(|_| anyhow::anyhow!("docker didn't answer {path} within {} s", QUICK.as_secs()))?
    }

    pub async fn container(&self, name: &str) -> anyhow::Result<Container> {
        anyhow::ensure!(name_ok(name), "not a container name: {name:?}");
        #[derive(Deserialize)]
        struct C {
            #[serde(rename = "State")]
            state: S,
            #[serde(rename = "ExecIDs", default)]
            execs: Option<Vec<String>>,
        }
        #[derive(Deserialize)]
        struct S {
            #[serde(rename = "Running")]
            running: bool,
            #[serde(rename = "Pid")]
            pid: u32,
        }
        let c: C = serde_json::from_slice(&self.call(Method::GET, &format!("/containers/{name}/json")).await?)?;
        Ok(Container { running: c.state.running, pid: c.state.pid, execs: c.execs.unwrap_or_default() })
    }

    /// `None` when Docker doesn't know it (any more).
    pub async fn exec(&self, id: &str) -> anyhow::Result<Option<Exec>> {
        anyhow::ensure!(name_ok(id), "not an exec id: {id:?}");
        #[derive(Deserialize)]
        struct E {
            #[serde(rename = "Running")]
            running: bool,
            #[serde(rename = "Pid")]
            pid: u32,
            #[serde(rename = "ProcessConfig")]
            process: P,
        }
        #[derive(Deserialize)]
        struct P {
            entrypoint: String,
            #[serde(default)]
            arguments: Vec<String>,
        }
        let Some(body) = self.call_or_missing(Method::GET, &format!("/exec/{id}/json")).await? else { return Ok(None) };
        let e: E = serde_json::from_slice(&body)?;
        Ok(Some(Exec { running: e.running, pid: e.pid, entrypoint: e.process.entrypoint, arguments: e.process.arguments }))
    }

    /// Every process in the container as (pid, parent's pid) on the host. Anything that isn't
    /// exactly that, two numbers a row, is an error.
    pub async fn top(&self, name: &str) -> anyhow::Result<Vec<(u32, u32)>> {
        anyhow::ensure!(name_ok(name), "not a container name: {name:?}");
        #[derive(Deserialize)]
        struct T {
            #[serde(rename = "Titles")]
            titles: Vec<String>,
            #[serde(rename = "Processes", default)]
            processes: Option<Vec<Vec<String>>>,
        }
        let t: T = serde_json::from_slice(&self.call(Method::GET, &format!("/containers/{name}/top?ps_args=-eo%20pid,ppid")).await?)?;
        anyhow::ensure!(t.titles == ["PID", "PPID"], "docker top answered columns {:?}", t.titles);
        t.processes
            .unwrap_or_default()
            .into_iter()
            .map(|row| match row.as_slice() {
                [p, pp] => Ok((p.trim().parse()?, pp.trim().parse()?)),
                _ => bail!("docker top answered a row of {} columns", row.len()),
            })
            .collect()
    }

    pub async fn pause(&self, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(name_ok(name), "not a container name: {name:?}");
        self.call(Method::POST, &format!("/containers/{name}/pause")).await.map(|_| ())
    }

    pub async fn unpause(&self, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(name_ok(name), "not a container name: {name:?}");
        self.call(Method::POST, &format!("/containers/{name}/unpause")).await.map(|_| ())
    }
}
