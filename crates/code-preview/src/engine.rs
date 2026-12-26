//! The Docker Engine API over the daemon's own socket, for roll CI's checks (as roll apps'
//! `runtime/engine.rs` does for its wake path): images, a check's container from create to
//! remove, archives in, volumes, and short commands in roll's own helper container. Every error
//! carries Docker's HTTP status ([`DockerError`]), so whose a failure is comes from what Docker
//! said it was, never from matching text. Only when the daemon is a local socket (`DOCKER_HOST`
//! unset or `unix://…`).

use anyhow::Context;
use bytes::Bytes;
use futures::StreamExt;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full, Limited, StreamBody};
use hyper::body::Frame;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;
use tokio::net::UnixStream;

/// Bytes read from one ordinary answer.
const ANSWER_MAX: usize = 8 << 20;
/// The most of a job's output that goes on as one piece ([`Engine::logs`]).
const LOG_PIECE: usize = 256 << 10;
/// How long a call that should be quick may take.
const QUICK: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct Engine {
    socket: PathBuf,
}

/// Docker answered with an error status (or couldn't be reached: `status` 0).
#[derive(Debug)]
pub struct DockerError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for DockerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            0 => write!(f, "docker: {}", self.message),
            s => write!(f, "docker ({s}): {}", self.message),
        }
    }
}

impl std::error::Error for DockerError {}

/// A command printed more than the caller would read.
#[derive(Debug)]
pub struct TooMuch(pub usize);

impl std::fmt::Display for TooMuch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "more than {} bytes of output", self.0)
    }
}

impl std::error::Error for TooMuch {}

/// A container's state as a check needs it after it ended.
#[derive(Debug, Default)]
pub struct State {
    pub running: bool,
    pub exit_code: i64,
    pub oom_killed: bool,
    /// Why Docker couldn't start it, in Docker's own words.
    pub error: String,
}

fn enc(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn refused(status: u16, message: impl Into<String>) -> anyhow::Error {
    DockerError { status, message: message.into() }.into()
}

type Body = BoxBody<Bytes, std::io::Error>;

fn empty() -> Body {
    Empty::<Bytes>::new().map_err(|never| match never {}).boxed()
}

fn json_body(v: &Value) -> Body {
    Full::new(Bytes::from(serde_json::to_vec(v).unwrap_or_default())).map_err(|never| match never {}).boxed()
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

    /// An engine at this socket (tests: a fake daemon).
    pub fn at(socket: PathBuf) -> Engine {
        Engine { socket }
    }

    /// One request: its status and streaming body. Connection failures are [`DockerError`]s of
    /// status 0.
    async fn send(&self, method: Method, path: &str, body: Body, content_type: Option<&str>) -> anyhow::Result<hyper::Response<hyper::body::Incoming>> {
        let stream = UnixStream::connect(&self.socket).await.map_err(|e| refused(0, format!("connecting to {}: {e}", self.socket.display())))?;
        let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(|e| refused(0, e.to_string()))?;
        tokio::spawn(conn);
        let mut req = Request::builder().method(method).uri(path).header("host", "docker");
        if let Some(ct) = content_type {
            req = req.header("content-type", ct);
        }
        tx.send_request(req.body(body)?).await.map_err(|e| refused(0, e.to_string()))
    }

    /// A quick call: its status and (bounded) body; an error status is a [`DockerError`].
    async fn call(&self, method: Method, path: &str, body: Body, content_type: Option<&str>) -> anyhow::Result<(StatusCode, Bytes)> {
        let run = async {
            let res = self.send(method, path, body, content_type).await?;
            let status = res.status();
            let body = Limited::new(res.into_body(), ANSWER_MAX).collect().await.map_err(|e| refused(0, format!("reading {path}: {e}")))?.to_bytes();
            if !status.is_success() && status != StatusCode::NOT_MODIFIED {
                #[derive(Deserialize)]
                struct M {
                    message: String,
                }
                let msg = serde_json::from_slice::<M>(&body).map(|m| m.message).unwrap_or_else(|_| String::from_utf8_lossy(&body).trim().to_string());
                return Err(refused(status.as_u16(), msg));
            }
            Ok((status, body))
        };
        tokio::time::timeout(QUICK, run).await.map_err(|_| refused(0, format!("no answer to {path} within {} s", QUICK.as_secs())))?
    }

    pub async fn image_present(&self, image: &str) -> anyhow::Result<bool> {
        match self.call(Method::GET, &format!("/images/{}/json", enc(image)), empty(), None).await {
            Ok(_) => Ok(true),
            Err(e) if e.downcast_ref::<DockerError>().is_some_and(|d| d.status == 404) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Pull an image. A registry that says the image doesn't exist or isn't the caller's is
    /// Docker's 404, 401 or 403; anything else (the network, the registry erroring) isn't.
    pub async fn pull(&self, image: &str) -> anyhow::Result<()> {
        let path = format!("/images/create?fromImage={}", enc(image));
        let res = tokio::time::timeout(Duration::from_secs(1800), async {
            let res = self.send(Method::POST, &path, empty(), None).await?;
            let status = res.status();
            let body = Limited::new(res.into_body(), 64 << 20).collect().await.map_err(|e| refused(0, format!("pulling {image}: {e}")))?.to_bytes();
            anyhow::Ok((status, body))
        })
        .await
        .map_err(|_| refused(0, format!("pulling {image} took over 30 minutes")))??;
        let (status, body) = res;
        if !status.is_success() {
            let msg = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v.get("message")?.as_str().map(str::to_string)).unwrap_or_else(|| String::from_utf8_lossy(&body).trim().to_string());
            return Err(refused(status.as_u16(), msg));
        }
        // An error after the pull started comes in the progress stream, untyped: the registry's
        // or the network's, not the image name's (that's refused before anything streams).
        for line in body.split(|b| *b == b'\n') {
            if let Ok(v) = serde_json::from_slice::<Value>(line)
                && let Some(e) = v.get("error").and_then(Value::as_str)
            {
                return Err(refused(500, e.to_string()));
            }
        }
        Ok(())
    }

    /// Create a container from an Engine API config: its id. The config carries the environment as
    /// values, over the socket only (never a command line).
    pub async fn create(&self, name: &str, config: &Value) -> anyhow::Result<String> {
        #[derive(Deserialize)]
        struct Created {
            #[serde(rename = "Id")]
            id: String,
        }
        let (_, body) = self.call(Method::POST, &format!("/containers/create?name={}", enc(name)), json_body(config), Some("application/json")).await?;
        Ok(serde_json::from_slice::<Created>(&body)?.id)
    }

    /// Extract a tar, streamed from `tar`, at `path` in a container (made, or running). A chunk
    /// that's an error fails the upload: the producer never leaves a shorter tree.
    pub async fn archive(&self, container: &str, path: &str, tar: tokio::sync::mpsc::Receiver<std::io::Result<Bytes>>) -> anyhow::Result<()> {
        let stream = tokio_stream_from(tar).map(|b| b.map(Frame::data));
        let body = BodyExt::boxed(StreamBody::new(stream));
        let path = format!("/containers/{}/archive?path={}&noOverwriteDirNonDir=true", enc(container), enc(path));
        let res = tokio::time::timeout(Duration::from_secs(1800), self.send(Method::PUT, &path, body, Some("application/x-tar"))).await.map_err(|_| refused(0, "an archive took over 30 minutes"))??;
        let status = res.status();
        let body = Limited::new(res.into_body(), ANSWER_MAX).collect().await.map(|b| b.to_bytes()).unwrap_or_default();
        if !status.is_success() {
            return Err(refused(status.as_u16(), String::from_utf8_lossy(&body).trim().to_string()));
        }
        Ok(())
    }

    /// One regular file of a container (running or ended), at most `max` bytes. Whatever ran in
    /// the container could have put something else there: anything but a file is an error.
    pub async fn file(&self, container: &str, path: &str, max: usize) -> anyhow::Result<Vec<u8>> {
        let read = async {
            let res = self.send(Method::GET, &format!("/containers/{}/archive?path={}", enc(container), enc(path)), empty(), None).await?;
            let status = res.status();
            // The tar's own blocks around the file.
            let body = Limited::new(res.into_body(), max + 4096).collect().await.map_err(|e| refused(0, format!("reading {path}: {e}")))?.to_bytes();
            if !status.is_success() {
                return Err(refused(status.as_u16(), String::from_utf8_lossy(&body[..body.len().min(500)]).trim().to_string()));
            }
            let mut tar = tar::Archive::new(&body[..]);
            let mut e = tar.entries()?.next().ok_or_else(|| anyhow::anyhow!("{path} isn't there"))??;
            anyhow::ensure!(e.header().entry_type().is_file(), "{path} isn't a file");
            // Bounded by the bytes that came, whatever its header says.
            let mut out = Vec::new();
            std::io::Read::read_to_end(&mut e, &mut out)?;
            Ok(out)
        };
        tokio::time::timeout(Duration::from_secs(60), read).await.map_err(|_| refused(0, format!("no answer to {path} within 60 s")))?
    }

    pub async fn start(&self, id: &str) -> anyhow::Result<()> {
        self.call(Method::POST, &format!("/containers/{}/start", enc(id)), empty(), None).await.map(|_| ())
    }

    /// A container's stdout and stderr as they come. Docker ends the stream once the container
    /// has ended and its whole log was sent: the channel closes then. A stream that breaks first
    /// (the daemon, a frame cut short) gives one error and closes: what came before it is all
    /// there is.
    pub async fn logs(&self, id: &str) -> anyhow::Result<tokio::sync::mpsc::Receiver<anyhow::Result<Bytes>>> {
        let res = self.send(Method::GET, &format!("/containers/{}/logs?follow=1&stdout=1&stderr=1", enc(id)), empty(), None).await?;
        if !res.status().is_success() {
            return Err(refused(res.status().as_u16(), "logs"));
        }
        // Bounded: a reader that falls behind holds the daemon's stream back (nothing is dropped).
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let mut body = res.into_body();
        tokio::spawn(async move {
            use futures::FutureExt;
            let mut demux = Demux::default();
            let mut next = body.frame().await;
            loop {
                // Docker writes a line at a time, often a chunk each: what has already come goes
                // on as one piece (up to `LOG_PIECE`), not a send, a lock and a write per line.
                let mut piece = Vec::new();
                let mut ended = false;
                loop {
                    match next {
                        None => {
                            ended = true;
                            break;
                        }
                        Some(Err(e)) => {
                            if !piece.is_empty() {
                                let _ = tx.send(Ok(piece.into())).await;
                            }
                            let _ = tx.send(Err(refused(0, format!("its log stream broke: {e}")))).await;
                            return;
                        }
                        Some(Ok(f)) => {
                            if let Ok(d) = f.into_data() {
                                demux.push_into(&d, &mut piece);
                            }
                        }
                    }
                    if piece.len() >= LOG_PIECE {
                        next = body.frame().await;
                        break;
                    }
                    match body.frame().now_or_never() {
                        Some(f) => next = f,
                        None => {
                            if !piece.is_empty() && tx.send(Ok(std::mem::take(&mut piece).into())).await.is_err() {
                                return;
                            }
                            next = body.frame().await;
                        }
                    }
                }
                if !piece.is_empty() && tx.send(Ok(piece.into())).await.is_err() {
                    return;
                }
                if ended {
                    break;
                }
            }
            if !demux.buf.is_empty() {
                let _ = tx.send(Err(refused(0, "its log stream ended inside a frame"))).await;
            }
        });
        Ok(rx)
    }

    /// The last `lines` lines of a container's stdout and stderr, at most the last `keep` bytes of
    /// them: the end of an output that wasn't read to its end.
    pub async fn logs_end(&self, id: &str, lines: usize, keep: usize) -> anyhow::Result<Vec<u8>> {
        let path = format!("/containers/{}/logs?stdout=1&stderr=1&tail={lines}", enc(id));
        let run = async {
            let res = self.send(Method::GET, &path, empty(), None).await?;
            if !res.status().is_success() {
                return Err(refused(res.status().as_u16(), "logs"));
            }
            let mut body = res.into_body();
            let mut demux = Demux::default();
            let mut out: Vec<u8> = Vec::new();
            while let Some(frame) = body.frame().await {
                let Ok(data) = frame.map_err(|e| refused(0, e.to_string()))?.into_data() else { continue };
                out.extend_from_slice(&demux.push(&data));
                if out.len() > 2 * keep.max(1) {
                    out.drain(..out.len() - keep);
                }
            }
            if out.len() > keep {
                out.drain(..out.len() - keep);
            }
            anyhow::Ok(out)
        };
        tokio::time::timeout(QUICK, run).await.map_err(|_| refused(0, format!("no answer to {path} within {} s", QUICK.as_secs())))?
    }

    /// Wait for a container to end: its exit code.
    pub async fn wait(&self, id: &str) -> anyhow::Result<i64> {
        #[derive(Deserialize)]
        struct W {
            #[serde(rename = "StatusCode")]
            status: i64,
        }
        let res = self.send(Method::POST, &format!("/containers/{}/wait", enc(id)), empty(), None).await?;
        let status = res.status();
        let body = Limited::new(res.into_body(), ANSWER_MAX).collect().await.map_err(|e| refused(0, e.to_string()))?.to_bytes();
        if !status.is_success() {
            return Err(refused(status.as_u16(), String::from_utf8_lossy(&body).trim().to_string()));
        }
        Ok(serde_json::from_slice::<W>(&body)?.status)
    }

    /// `None` when Docker doesn't know it.
    pub async fn state(&self, id: &str) -> anyhow::Result<Option<State>> {
        #[derive(Deserialize)]
        struct C {
            #[serde(rename = "State")]
            state: S,
        }
        #[derive(Deserialize)]
        struct S {
            #[serde(rename = "Running")]
            running: bool,
            #[serde(rename = "ExitCode")]
            exit_code: i64,
            #[serde(rename = "OOMKilled")]
            oom_killed: bool,
            #[serde(rename = "Error", default)]
            error: String,
        }
        match self.call(Method::GET, &format!("/containers/{}/json", enc(id)), empty(), None).await {
            Ok((_, body)) => {
                let c: C = serde_json::from_slice(&body)?;
                Ok(Some(State { running: c.state.running, exit_code: c.state.exit_code, oom_killed: c.state.oom_killed, error: c.state.error }))
            }
            Err(e) if e.downcast_ref::<DockerError>().is_some_and(|d| d.status == 404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn kill(&self, id: &str) -> anyhow::Result<()> {
        match self.call(Method::POST, &format!("/containers/{}/kill", enc(id)), empty(), None).await {
            Err(e) if e.downcast_ref::<DockerError>().is_some_and(|d| d.status == 409 || d.status == 404) => Ok(()),
            r => r.map(|_| ()),
        }
    }

    /// Remove a container, whatever it ran and the anonymous volumes its image's `VOLUME`s made;
    /// idempotent.
    pub async fn remove(&self, id: &str) -> anyhow::Result<()> {
        match self.call(Method::DELETE, &format!("/containers/{}?force=1&v=1", enc(id)), empty(), None).await {
            Err(e) if e.downcast_ref::<DockerError>().is_some_and(|d| d.status == 404) => Ok(()),
            r => r.map(|_| ()),
        }
    }

    /// Containers carrying a label (`key=value`): their names.
    pub async fn containers(&self, label: &str) -> anyhow::Result<Vec<String>> {
        let filters = serde_json::json!({ "label": [label] }).to_string();
        let (_, body) = self.call(Method::GET, &format!("/containers/json?all=1&filters={}", enc(&filters)), empty(), None).await?;
        let list: Vec<Value> = serde_json::from_slice(&body)?;
        Ok(list.iter().filter_map(|c| c.get("Names")?.as_array()?.first()?.as_str().map(|n| n.trim_start_matches('/').to_string())).collect())
    }

    pub async fn volume_create(&self, name: &str, driver_opts: Option<Value>, labels: Value) -> anyhow::Result<()> {
        let mut v = serde_json::json!({ "Name": name, "Labels": labels });
        if let Some(o) = driver_opts {
            v["Driver"] = "local".into();
            v["DriverOpts"] = o;
        }
        self.call(Method::POST, "/volumes/create", json_body(&v), Some("application/json")).await.map(|_| ())
    }

    /// Where a volume's data is on the daemon's host.
    pub async fn volume_mountpoint(&self, name: &str) -> anyhow::Result<String> {
        let (_, body) = self.call(Method::GET, &format!("/volumes/{}", enc(name)), empty(), None).await?;
        serde_json::from_slice::<Value>(&body)?.get("Mountpoint").and_then(Value::as_str).map(str::to_string).context("a volume without a mountpoint")
    }

    pub async fn volume_remove(&self, name: &str) -> anyhow::Result<()> {
        match self.call(Method::DELETE, &format!("/volumes/{}?force=1", enc(name)), empty(), None).await {
            Err(e) if e.downcast_ref::<DockerError>().is_some_and(|d| d.status == 404) => Ok(()),
            r => r.map(|_| ()),
        }
    }

    /// Volumes carrying a label: their names.
    pub async fn volumes(&self, label: &str) -> anyhow::Result<Vec<String>> {
        let filters = serde_json::json!({ "label": [label] }).to_string();
        let (_, body) = self.call(Method::GET, &format!("/volumes?filters={}", enc(&filters)), empty(), None).await?;
        let v: Value = serde_json::from_slice(&body)?;
        Ok(v.get("Volumes").and_then(Value::as_array).map(|l| l.iter().filter_map(|x| x.get("Name")?.as_str().map(str::to_string)).collect()).unwrap_or_default())
    }

    /// The daemon's `/info`.
    pub async fn info(&self) -> anyhow::Result<Value> {
        let (_, body) = self.call(Method::GET, "/info", empty(), None).await?;
        Ok(serde_json::from_slice(&body)?)
    }

    /// Make a network from `config` (`/networks/create`'s body) unless one of its name is there.
    pub async fn network_ensure(&self, config: &Value) -> anyhow::Result<()> {
        let name = config.get("Name").and_then(Value::as_str).context("a network without a name")?;
        match self.call(Method::GET, &format!("/networks/{}", enc(name)), empty(), None).await {
            Ok(_) => return Ok(()),
            Err(e) if e.downcast_ref::<DockerError>().is_some_and(|d| d.status == 404) => {}
            Err(e) => return Err(e),
        }
        match self.call(Method::POST, "/networks/create", json_body(config), Some("application/json")).await {
            Err(e) if e.downcast_ref::<DockerError>().is_some_and(|d| d.status == 409) => Ok(()),
            r => r.map(|_| ()),
        }
    }

    /// Run a short command in a running container (roll's own helper): its exit code and stdout
    /// (at most `max` bytes; stderr is dropped).
    pub async fn exec(&self, container: &str, cmd: &[&str], max: usize) -> anyhow::Result<(i64, Vec<u8>)> {
        #[derive(Deserialize)]
        struct Created {
            #[serde(rename = "Id")]
            id: String,
        }
        let cfg = serde_json::json!({ "AttachStdout": true, "AttachStderr": true, "Cmd": cmd });
        let (_, body) = self.call(Method::POST, &format!("/containers/{}/exec", enc(container)), json_body(&cfg), Some("application/json")).await?;
        let id = serde_json::from_slice::<Created>(&body)?.id;
        let run = async {
            let res = self.send(Method::POST, &format!("/exec/{}/start", enc(&id)), json_body(&serde_json::json!({ "Detach": false, "Tty": false })), Some("application/json")).await?;
            if !res.status().is_success() {
                return Err(refused(res.status().as_u16(), "starting a command"));
            }
            let mut body = res.into_body();
            let mut demux = Demux::default();
            let mut out = Vec::new();
            while let Some(frame) = body.frame().await {
                let Ok(data) = frame.map_err(|e| refused(0, e.to_string()))?.into_data() else { continue };
                for (stream, chunk) in demux.push_tagged(&data) {
                    if stream == 1 {
                        if out.len() + chunk.len() > max {
                            return Err(TooMuch(max).into());
                        }
                        out.extend_from_slice(&chunk);
                    }
                }
            }
            anyhow::Ok(out)
        };
        let out = tokio::time::timeout(Duration::from_secs(600), run).await.map_err(|_| refused(0, "a command took over 10 minutes"))??;
        #[derive(Deserialize)]
        struct E {
            #[serde(rename = "ExitCode")]
            exit_code: Option<i64>,
        }
        let (_, body) = self.call(Method::GET, &format!("/exec/{}/json", enc(&id)), empty(), None).await?;
        Ok((serde_json::from_slice::<E>(&body)?.exit_code.unwrap_or(-1), out))
    }
}

fn tokio_stream_from<T: Send>(mut rx: tokio::sync::mpsc::Receiver<T>) -> impl futures::Stream<Item = T> + Send {
    futures::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

/// Docker's stream without a TTY: frames of an 8-byte header (stream, 0, 0, 0, length big-endian)
/// and that many bytes, arriving in any pieces.
#[derive(Default)]
struct Demux {
    buf: Vec<u8>,
}

impl Demux {
    /// Every whole frame's payload in `data` (and what came before it), stdout and stderr in the
    /// order they came, as one piece. Docker sends a frame per line: per-frame work here is what
    /// bounds how fast a job's output is read.
    fn push(&mut self, data: &[u8]) -> Bytes {
        let mut out = Vec::with_capacity(data.len());
        self.push_into(data, &mut out);
        out.into()
    }

    /// [`Demux::push`] onto the end of `out`.
    fn push_into(&mut self, data: &[u8], out: &mut Vec<u8>) {
        self.frames(data, |_, payload| out.extend_from_slice(payload));
    }

    fn push_tagged(&mut self, data: &[u8]) -> Vec<(u8, Bytes)> {
        let mut out = Vec::new();
        self.frames(data, |stream, payload| out.push((stream, Bytes::copy_from_slice(payload))));
        out
    }

    /// Each whole frame's stream and payload; a frame's start that hasn't all come yet is kept.
    fn frames(&mut self, data: &[u8], mut each: impl FnMut(u8, &[u8])) {
        self.buf.extend_from_slice(data);
        let mut at = 0;
        while self.buf.len() - at >= 8 {
            let h = &self.buf[at..at + 8];
            let len = u32::from_be_bytes([h[4], h[5], h[6], h[7]]) as usize;
            if self.buf.len() - at - 8 < len {
                break;
            }
            each(h[0], &self.buf[at + 8..at + 8 + len]);
            at += 8 + len;
        }
        // Once per piece, not per frame.
        self.buf.drain(..at);
    }
}
