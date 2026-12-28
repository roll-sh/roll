//! Commands run on a sandbox from outside it (docs/code/agents.md, "Running commands"): what
//! `roll sandbox exec` and the MCP tools start, read and stop, and the folders they send and
//! fetch. A small HTTP service on loopback that only the relay's own streams are meant for
//! ([`agent_proto::TunnelTarget::Runs`]); it starts with the first one.
//!
//! - **Who runs it.** Everything here is started as the agent user (`crate::user`), never the
//!   daemon's, so reaching this port from inside the sandbox gives a process nothing it doesn't
//!   have. A page in a browser there is something else: it's answered only for the one `Host` no
//!   page can name ([`run_limits::HOST`]).
//! - **A run outlives who asked for it.** Its output is kept (the newest [`run_limits::OUTPUT`])
//!   and read by offset, so a caller that lost its connection goes on where it was. One that reads
//!   along slows the command down instead of losing output, as a pipe does.
//! - **It ends.** Every run has a time limit. At it, or when it's stopped, its whole process group
//!   goes: asked first (SIGTERM), then killed.
//! - **It keeps the sandbox up** while it goes on ([`RUNNING`], in `MachineUsage.runs`); what it
//!   left in the background doesn't.

use crate::user;
use agent_proto::{RunAsk, RunOutput, RunRead, SandboxRunStatus, RunStream, SandboxRun, run_limits as limits};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::time::Instant;

/// Runs going on in this process.
pub(crate) static RUNNING: AtomicU32 = AtomicU32::new(0);

/// How long a run that's asked to end has before it's killed.
const GRACE: Duration = Duration::from_secs(5);
/// How long after its last read someone still counts as reading a run along.
const FOLLOWED: Duration = Duration::from_secs(60);
/// The longest a run that exited waits for what it left in the background to stop writing.
const LAST_WORDS: Duration = Duration::from_secs(5);

/// The runs of this sandbox.
#[derive(Default)]
pub struct Runs {
    /// Oldest first.
    runs: Mutex<Vec<Arc<Run>>>,
    port: tokio::sync::OnceCell<u16>,
}

struct Run {
    id: String,
    live: Mutex<Live>,
    /// Something new to read, or it ended.
    changed: watch::Sender<()>,
    /// A reader took some.
    taken: watch::Sender<()>,
    stop: watch::Sender<bool>,
}

struct Live {
    run: SandboxRun,
    out: Output,
    /// How far someone reading along got, and when they last asked.
    read_to: u64,
    followed: Option<Instant>,
    /// Its output waits for them.
    waiting: bool,
}

/// The newest output, in the order it came.
#[derive(Default)]
struct Output {
    chunks: VecDeque<(RunStream, Vec<u8>)>,
    /// The offset of the first byte kept, and how many are.
    start: u64,
    len: usize,
}

impl Output {
    fn end(&self) -> u64 {
        self.start + self.len as u64
    }

    fn push(&mut self, stream: RunStream, bytes: &[u8]) {
        self.len += bytes.len();
        match self.chunks.back_mut() {
            Some((s, last)) if *s == stream && last.len() < 16 << 10 => last.extend_from_slice(bytes),
            _ => self.chunks.push_back((stream, bytes.to_vec())),
        }
    }

    /// Lets go of what's before `to`.
    fn forget(&mut self, to: u64) {
        while self.start < to {
            let Some((_, first)) = self.chunks.front_mut() else { return };
            let n = first.len().min((to - self.start) as usize);
            if n == first.len() {
                self.chunks.pop_front();
            } else {
                first.drain(..n);
            }
            self.start += n as u64;
            self.len -= n;
        }
    }

    /// Up to `max` bytes from `from` on.
    fn read(&self, from: u64, max: usize) -> Vec<(RunStream, Vec<u8>)> {
        let mut skip = from.saturating_sub(self.start) as usize;
        let mut left = max;
        let mut out = Vec::new();
        for (stream, bytes) in &self.chunks {
            if left == 0 {
                break;
            }
            if skip >= bytes.len() {
                skip -= bytes.len();
                continue;
            }
            let piece = &bytes[skip..bytes.len().min(skip + left)];
            skip = 0;
            left -= piece.len();
            out.push((*stream, piece.to_vec()));
        }
        out
    }
}

/// `GET /runs/{id}`'s query.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Read {
    /// Go on from here (an earlier read's `next`).
    after: Option<u64>,
    /// Without `after`: the newest this many bytes.
    tail: Option<usize>,
    max: Option<usize>,
    /// Wait this long for something new.
    wait_s: u32,
    /// Wait for its end rather than its next output.
    until: Until,
    /// Output as base64 rather than text.
    base64: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Until {
    #[default]
    Output,
    End,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How many bytes at the end of `b` start a character that isn't whole yet.
fn unfinished(b: &[u8]) -> usize {
    match std::str::from_utf8(b) {
        Err(e) if e.error_len().is_none() => b.len() - e.valid_up_to(),
        // Bad bytes further up: only the last ones can still become a character.
        Err(_) => (1..=3.min(b.len())).find(|n| std::str::from_utf8(&b[b.len() - n..]).is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none())).unwrap_or(0),
        Ok(_) => 0,
    }
}

impl Run {
    /// Keeps some output; false while there's no room and someone who reads along is behind.
    fn push(&self, stream: RunStream, bytes: &[u8]) -> bool {
        {
            let mut l = lock(&self.live);
            // What it left in the background goes on writing: nobody reads that.
            if l.run.status != SandboxRunStatus::Running {
                return true;
            }
            let over = (l.out.len + bytes.len()).saturating_sub(limits::OUTPUT) as u64;
            let to = l.out.start + over;
            if over > 0 && to > l.read_to && l.followed.is_some_and(|t| t.elapsed() < FOLLOWED) {
                l.waiting = true;
                return false;
            }
            l.waiting = false;
            l.out.forget(to);
            l.out.push(stream, bytes);
        }
        self.changed.send_replace(());
        true
    }

    fn look(&self, q: &Read) -> RunRead {
        let mut l = lock(&self.live);
        let end = l.out.end();
        let running = l.run.status == SandboxRunStatus::Running;
        let asked = q.after.unwrap_or_else(|| q.tail.map_or(0, |n| end.saturating_sub(n as u64)));
        let from = asked.clamp(l.out.start, end);
        if follows(q) {
            l.followed = Some(Instant::now());
            l.read_to = l.read_to.max(from);
        }
        let mut pieces = l.out.read(from, q.max.unwrap_or(limits::READ).clamp(4, limits::READ));
        let mut next = from + pieces.iter().map(|(_, b)| b.len() as u64).sum::<u64>();
        // A character cut in two waits for its other half.
        if !q.base64
            && (running || next < end)
            && let Some((_, last)) = pieces.last_mut()
        {
            let n = unfinished(last);
            last.truncate(last.len() - n);
            next -= n as u64;
            if last.is_empty() {
                pieces.pop();
            }
        }
        let output = pieces
            .into_iter()
            .map(|(stream, b)| match q.base64 {
                true => RunOutput { stream, text: None, data: Some(base64::engine::general_purpose::STANDARD.encode(b)) },
                false => RunOutput { stream, text: Some(String::from_utf8_lossy(&b).into_owned()), data: None },
            })
            .collect();
        // With `after`, what was lost since; else all that came before.
        let skipped = from - q.after.unwrap_or(0).min(from);
        RunRead { run: l.run.clone(), output, next, skipped, more: next < end }
    }

    async fn read(&self, q: &Read) -> RunRead {
        let until = Instant::now() + Duration::from_secs(q.wait_s.min(limits::WAIT_S).into());
        let mut changed = self.changed.subscribe();
        loop {
            changed.mark_unchanged();
            let r = self.look(q);
            if follows(q) {
                self.taken.send_replace(());
            }
            if r.run.status != SandboxRunStatus::Running || (q.until == Until::Output && !r.output.is_empty()) || Instant::now() >= until {
                return r;
            }
            let _ = tokio::time::timeout_at(until, changed.changed()).await;
        }
    }

    /// Reads one of its outputs to the end.
    async fn pump(self: Arc<Self>, mut from: impl AsyncRead + Unpin, stream: RunStream) {
        let mut buf = vec![0u8; 16 << 10];
        let mut taken = self.taken.subscribe();
        while let Ok(n @ 1..) = from.read(&mut buf).await {
            while !self.push(stream, &buf[..n]) {
                let _ = tokio::time::timeout(Duration::from_secs(1), taken.changed()).await;
            }
        }
    }

    /// Sees it to its end.
    async fn supervise(self: Arc<Self>, mut child: Child, limit: Duration) {
        let _running = Counted::new();
        let group = child.id().map(|p| p as i32).unwrap_or(0);
        let pumps = [
            child.stdout.take().map(|o| tokio::spawn(self.clone().pump(o, RunStream::Stdout))),
            child.stderr.take().map(|e| tokio::spawn(self.clone().pump(e, RunStream::Stderr))),
        ];
        let mut stop = self.stop.subscribe();
        let (status, exited) = tokio::select! {
            s = child.wait() => (SandboxRunStatus::Exited, s.ok()),
            _ = tokio::time::sleep(limit) => (SandboxRunStatus::TimedOut, None),
            _ = stop.wait_for(|s| *s) => (SandboxRunStatus::Stopped, None),
        };
        if status != SandboxRunStatus::Exited {
            signal(group, libc::SIGTERM);
            let _ = tokio::time::timeout(GRACE, child.wait()).await;
            // What it started too, whether or not it went itself.
            signal(group, libc::SIGKILL);
            let _ = child.wait().await;
        }
        // Its last output, but never what a server it left in the background writes forever.
        let last_words = async {
            for p in pumps.into_iter().flatten() {
                let _ = p.await;
            }
        };
        tokio::pin!(last_words);
        let since = Instant::now();
        let mut seen = None;
        loop {
            tokio::select! {
                _ = &mut last_words => break,
                _ = tokio::time::sleep(Duration::from_millis(500)) => {
                    let (end, waiting) = { let l = lock(&self.live); (l.out.end(), l.waiting) };
                    if !waiting && (seen == Some(end) || since.elapsed() > LAST_WORDS) {
                        break;
                    }
                    seen = Some(end);
                }
            }
        }
        {
            use std::os::unix::process::ExitStatusExt;
            let mut l = lock(&self.live);
            l.run.status = status;
            l.run.exit_code = Some(match status {
                SandboxRunStatus::TimedOut => limits::TIMED_OUT,
                SandboxRunStatus::Stopped => limits::STOPPED,
                _ => exited.and_then(|s| s.code().or_else(|| s.signal().map(|n| 128 + n))).unwrap_or(-1),
            });
            l.run.ended_at = Some(now());
        }
        self.changed.send_replace(());
    }
}

/// Whether a read goes along with the output as it comes.
fn follows(q: &Read) -> bool {
    q.until == Until::Output && q.after.is_some()
}

struct Counted;

impl Counted {
    fn new() -> Counted {
        RUNNING.fetch_add(1, Ordering::Relaxed);
        Counted
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::Relaxed);
    }
}

fn signal(group: i32, signal: libc::c_int) {
    if group > 0 {
        // SAFETY: kill(2) on the process group the run leads (it called setsid).
        unsafe { libc::kill(-group, signal) };
    }
}

/// An answer that isn't what was asked for.
struct No(StatusCode, String);

impl IntoResponse for No {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn bad(why: impl Into<String>) -> No {
    No(StatusCode::BAD_REQUEST, why.into())
}

/// A path on the sandbox: absolute, or in the home (`~/app` too).
fn place(path: &str) -> Result<PathBuf, No> {
    if path.contains('\0') {
        return Err(bad("a path is text"));
    }
    let home = user::home().ok_or_else(|| No(StatusCode::INTERNAL_SERVER_ERROR, "the sandbox has no home".into()))?;
    let rest = path.strip_prefix("~/").unwrap_or(if path == "~" { "" } else { path });
    Ok(if rest.is_empty() { home } else { home.join(rest) })
}

impl Runs {
    /// The service's port on loopback, starting it the first time.
    pub async fn port(self: &Arc<Self>) -> std::io::Result<u16> {
        self.port
            .get_or_try_init(|| async {
                let l = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
                let port = l.local_addr()?.port();
                let app = self.router();
                tokio::spawn(async move {
                    if let Err(e) = axum::serve(l, app).await {
                        tracing::warn!("the service that runs commands stopped: {e}");
                    }
                });
                Ok(port)
            })
            .await
            .copied()
    }

    fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/runs", get(list).post(start))
            .route("/runs/{id}", get(read))
            .route("/runs/{id}/stop", post(stop))
            .route("/files", get(fetch).put(send))
            .layer(axum::extract::DefaultBodyLimit::max(1 << 20))
            .layer(axum::middleware::from_fn(only_the_relay))
            .with_state(self.clone())
    }

    fn find(&self, id: &str) -> Result<Arc<Run>, No> {
        let found = lock(&self.runs).iter().find(|r| r.id == id).cloned();
        found.ok_or_else(|| No(StatusCode::NOT_FOUND, format!("there's no run {id} here: the sandbox keeps the last {}, and forgets them when it restarts", limits::KEPT)))
    }

    /// Starts `ask`, or answers the run its id names already.
    async fn start(&self, ask: RunAsk) -> Result<(StatusCode, SandboxRun), No> {
        ask.check().map_err(bad)?;
        let cwd = place(ask.cwd.as_deref().unwrap_or("~"))?;
        let dir = cwd.clone();
        if !user::as_agent_blocking(move || std::fs::metadata(&dir)).await.is_ok_and(|m| m.is_dir()) {
            return Err(No(StatusCode::NOT_FOUND, format!("there's no folder {} on the sandbox", cwd.display())));
        }
        let mut runs = lock(&self.runs);
        if let Some(r) = ask.id.as_ref().and_then(|id| runs.iter().find(|r| r.id == *id)) {
            return Ok((StatusCode::OK, lock(&r.live).run.clone()));
        }
        let going = runs.iter().filter(|r| lock(&r.live).run.status == SandboxRunStatus::Running).count();
        if going >= limits::LIVE {
            return Err(No(StatusCode::TOO_MANY_REQUESTS, format!("{going} commands are running on this sandbox, as many as may at once: wait for one, or stop one")));
        }
        let timeout_s = ask.timeout_s.unwrap_or(limits::TIMEOUT_S);
        let mut cmd = Command::new(crate::terminal::shell());
        cmd.arg("-lc").arg(&ask.command).current_dir(&cwd).envs(&ask.env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        user::confine_tokio(&mut cmd);
        // SAFETY: only an async-signal-safe call between fork and exec.
        unsafe {
            cmd.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
        }
        let child = cmd.spawn().map_err(|e| No(StatusCode::INTERNAL_SERVER_ERROR, format!("the command couldn't be started: {e}")))?;
        let id = ask.id.unwrap_or_else(|| {
            let mut b = [0u8; 12];
            roll_crypto::random(&mut b);
            format!("srn_{}", hex::encode(b))
        });
        let run = SandboxRun { id: id.clone(), command: ask.command, cwd: cwd.to_string_lossy().into_owned(), status: SandboxRunStatus::Running, exit_code: None, timeout_s, started_at: now(), ended_at: None };
        let live = Live { run: run.clone(), out: Output::default(), read_to: 0, followed: None, waiting: false };
        let one = Arc::new(Run { id, live: Mutex::new(live), changed: watch::Sender::new(()), taken: watch::Sender::new(()), stop: watch::Sender::new(false) });
        tokio::spawn(one.clone().supervise(child, Duration::from_secs(timeout_s.into())));
        runs.push(one);
        self.tidy(&mut runs);
        Ok((StatusCode::CREATED, run))
    }

    /// Keeps the newest finished runs, with less of their output.
    fn tidy(&self, runs: &mut Vec<Arc<Run>>) {
        let mut kept = 0;
        for i in (0..runs.len()).rev() {
            let mut l = lock(&runs[i].live);
            if l.run.status == SandboxRunStatus::Running {
                continue;
            }
            kept += 1;
            // Unless someone is still reading it along.
            if l.followed.is_none_or(|t| t.elapsed() >= FOLLOWED) {
                let to = l.out.end().saturating_sub(limits::OUTPUT_DONE as u64);
                l.out.forget(to);
            }
            drop(l);
            if kept > limits::KEPT {
                runs.remove(i);
            }
        }
    }
}

async fn only_the_relay(req: Request, next: Next) -> Response {
    if req.headers().get(header::HOST).is_none_or(|h| h.as_bytes() != limits::HOST.as_bytes()) {
        return No(StatusCode::FORBIDDEN, "only roll itself asks this".into()).into_response();
    }
    next.run(req).await
}

type S = State<Arc<Runs>>;

async fn list(State(runs): S) -> Response {
    let all: Vec<SandboxRun> = lock(&runs.runs).iter().rev().map(|r| lock(&r.live).run.clone()).collect();
    Json(json!({ "runs": all })).into_response()
}

async fn start(State(runs): S, ask: Result<Json<RunAsk>, axum::extract::rejection::JsonRejection>) -> Result<Response, No> {
    let Json(ask) = ask.map_err(|e| bad(e.body_text()))?;
    let (status, run) = runs.start(ask).await?;
    Ok((status, Json(run)).into_response())
}

async fn read(State(runs): S, Path(id): Path<String>, q: Result<Query<Read>, axum::extract::rejection::QueryRejection>) -> Result<Response, No> {
    let Query(q) = q.map_err(|e| bad(e.body_text()))?;
    Ok(Json(runs.find(&id)?.read(&q).await).into_response())
}

/// Stops it and answers it once it ended.
async fn stop(State(runs): S, Path(id): Path<String>) -> Result<Response, No> {
    let run = runs.find(&id)?;
    run.stop.send_replace(true);
    let r = run.read(&Read { wait_s: GRACE.as_secs() as u32 + 10, until: Until::End, tail: Some(0), ..Default::default() }).await;
    Ok(Json(r.run).into_response())
}

#[derive(Deserialize)]
struct At {
    path: String,
}

/// `tar` as the agent user, so what it writes is that user's and it reads what that user can.
fn tar() -> Command {
    let mut cmd = Command::new("tar");
    // A Mac's own `tar` adds a `._` file beside each one with attributes.
    cmd.env("COPYFILE_DISABLE", "1").kill_on_drop(true).stderr(Stdio::piped());
    cmd
}

/// What `tar` said went wrong, on one line.
async fn complaint(mut e: tokio::process::ChildStderr) -> String {
    let mut said = Vec::new();
    let _ = (&mut e).take(4096).read_to_end(&mut said).await;
    let _ = tokio::io::copy(&mut e, &mut tokio::io::sink()).await;
    String::from_utf8_lossy(&said).lines().find(|l| !l.trim().is_empty()).unwrap_or("tar failed").chars().take(300).collect()
}

/// `PUT /files?path=…`: the body, a gzipped tar, unpacked in the folder `path` (made if it isn't
/// there; files of the same name are replaced, others stay).
async fn send(State(_): S, Query(at): Query<At>, body: Body) -> Result<Response, No> {
    let dir = place(&at.path)?;
    user::create_dir_all(&dir).await.map_err(|e| bad(format!("{} can't be made: {e}", dir.display())))?;
    let mut cmd = tar();
    cmd.arg("-xzf").arg("-").arg("-C").arg(&dir).stdin(Stdio::piped()).stdout(Stdio::null());
    user::confine_tokio(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| No(StatusCode::INTERNAL_SERVER_ERROR, format!("tar: {e}")))?;
    let (Some(mut to), Some(err)) = (child.stdin.take(), child.stderr.take()) else { return Err(No(StatusCode::INTERNAL_SERVER_ERROR, "tar has no input".into())) };
    let said = tokio::spawn(complaint(err));
    let mut body = body.into_data_stream();
    let mut bytes = 0u64;
    while let Some(chunk) = body.next().await {
        // Cut short: what came is unpacked, but it isn't all there.
        let chunk = chunk.map_err(|_| bad("the files didn't all arrive: send them again"))?;
        bytes += chunk.len() as u64;
        if to.write_all(&chunk).await.is_err() {
            break;
        }
    }
    drop(to);
    let done = child.wait().await.is_ok_and(|s| s.success());
    if !done {
        return Err(bad(format!("the files couldn't all be unpacked: {}", said.await.unwrap_or_default())));
    }
    Ok(Json(json!({ "path": dir.to_string_lossy(), "bytes": bytes })).into_response())
}

/// `GET /files?path=…`: the file or folder `path` as a gzipped tar, under its own name.
async fn fetch(State(_): S, Query(at): Query<At>) -> Result<Response, No> {
    let path = place(&at.path)?;
    let missing = || No(StatusCode::NOT_FOUND, format!("there's no {} on the sandbox", at.path));
    let real = path.clone();
    let real = user::as_agent_blocking(move || std::fs::canonicalize(&real)).await.map_err(|_| missing())?;
    let (Some(parent), Some(name)) = (real.parent(), real.file_name()) else { return Err(bad("name a file or a folder in it")) };
    let mut cmd = tar();
    cmd.arg("-czf").arg("-").arg("-C").arg(parent).arg(std::path::Path::new(".").join(name)).stdin(Stdio::null()).stdout(Stdio::piped());
    user::confine_tokio(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| No(StatusCode::INTERNAL_SERVER_ERROR, format!("tar: {e}")))?;
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else { return Err(No(StatusCode::INTERNAL_SERVER_ERROR, "tar has no output".into())) };
    let said = tokio::spawn(complaint(err));
    // An answer that breaks off when `tar` failed: never a short one that looks whole.
    let body = futures_util::stream::unfold(Some((out, child, said)), |s| async move {
        let (mut out, mut child, said) = s?;
        let mut buf = vec![0u8; 64 << 10];
        match out.read(&mut buf).await {
            Ok(0) => match child.wait().await {
                Ok(s) if s.success() => None,
                _ => Some((Err(std::io::Error::other(said.await.unwrap_or_default())), None)),
            },
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Bytes::from(buf)), Some((out, child, said))))
            }
            Err(e) => Some((Err(e), None)),
        }
    });
    Ok(([(header::CONTENT_TYPE, "application/gzip")], Body::from_stream(body)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn until_end(runs: &Runs, ask: serde_json::Value) -> RunRead {
        let (_, run) = runs.start(serde_json::from_value(ask).unwrap()).await.map_err(|n| n.1).unwrap();
        runs.find(&run.id).map_err(|n| n.1).unwrap().read(&Read { wait_s: 30, until: Until::End, ..Default::default() }).await
    }

    fn text(r: &RunRead, of: RunStream) -> String {
        r.output.iter().filter(|o| o.stream == of).filter_map(|o| o.text.clone()).collect()
    }

    #[tokio::test]
    async fn a_run_says_what_it_wrote_and_how_it_ended() {
        let runs = Runs::default();
        let r = until_end(&runs, json!({ "command": "echo out; echo err >&2; echo \"$X\"; exit 3", "env": { "X": "é" }, "cwd": "/tmp" })).await;
        assert_eq!((r.run.status, r.run.exit_code, r.more), (SandboxRunStatus::Exited, Some(3), false));
        assert_eq!((text(&r, RunStream::Stdout).as_str(), text(&r, RunStream::Stderr).as_str()), ("out\né\n", "err\n"));

        // At its time limit it goes, with what it started; what it left behind doesn't hold it.
        let r = until_end(&runs, json!({ "command": "sleep 60 & echo up; wait", "timeout_s": 1 })).await;
        assert_eq!((r.run.status, r.run.exit_code, text(&r, RunStream::Stdout).as_str()), (SandboxRunStatus::TimedOut, Some(124), "up\n"));
        let r = until_end(&runs, json!({ "command": "sleep 5 & echo done" })).await;
        assert_eq!((r.run.status, r.run.exit_code), (SandboxRunStatus::Exited, Some(0)));

        // The same id is the same run.
        let ask = json!({ "command": "echo once", "id": "srn_0123456789abcdef" });
        until_end(&runs, ask.clone()).await;
        assert_eq!(runs.start(serde_json::from_value(ask).unwrap()).await.map_err(|n| n.1).unwrap().0, StatusCode::OK);
    }

    #[tokio::test]
    async fn output_past_what_is_kept_waits_for_a_reader_and_else_drops_the_oldest() {
        let runs = Runs::default();
        let big = 3 * limits::OUTPUT;
        let command = format!("head -c {big} /dev/zero | tr '\\0' x; echo end");
        // Read along: every byte, however slow.
        let (_, run) = runs.start(serde_json::from_value(json!({ "command": command })).unwrap()).await.map_err(|n| n.1).unwrap();
        let run = runs.find(&run.id).map_err(|n| n.1).unwrap();
        let (mut at, mut got) = (0, 0);
        loop {
            let r = run.read(&Read { after: Some(at), wait_s: 30, ..Default::default() }).await;
            assert_eq!(r.skipped, 0);
            got += r.output.iter().filter_map(|o| o.text.as_ref()).map(String::len).sum::<usize>();
            at = r.next;
            if r.run.status != SandboxRunStatus::Running && !r.more {
                break;
            }
        }
        assert_eq!(got, big + 4);
        // Nobody reads: it ends all the same, with its newest output.
        let r = until_end(&runs, json!({ "command": command })).await;
        assert_eq!(r.run.exit_code, Some(0));
        let run = runs.find(&r.run.id).map_err(|n| n.1).unwrap();
        let r = run.look(&Read { tail: Some(6), ..Default::default() });
        assert_eq!((text(&r, RunStream::Stdout).as_str(), r.skipped), ("xxend\n", big as u64 - 2));
    }

    #[test]
    fn a_character_cut_in_two_waits() {
        assert_eq!(unfinished("né".as_bytes()), 0);
        assert_eq!(unfinished(&"né".as_bytes()[..2]), 1);
        assert_eq!(unfinished(&[0xff, b'a', 0xe2, 0x82]), 2);
        assert_eq!(unfinished(&[0xff, b'a']), 0);
    }

    /// Over HTTP, as the relay asks: a folder there and back, and nothing for anyone else.
    #[tokio::test]
    async fn folders_go_there_and_back() {
        let runs = Arc::new(Runs::default());
        let base = format!("http://127.0.0.1:{}", runs.port().await.unwrap());
        let http = reqwest::Client::new();
        let dir = tempfile::tempdir().unwrap();
        let mut packed = Vec::new();
        {
            let mut t = tar::Builder::new(flate2::write::GzEncoder::new(&mut packed, flate2::Compression::fast()));
            let mut h = tar::Header::new_gnu();
            h.set_size(5);
            h.set_mode(0o755);
            t.append_data(&mut h, "bin/tool", &b"hello"[..]).unwrap();
            t.into_inner().unwrap().finish().unwrap();
        }
        let at = |p: &str| format!("{base}/files?path={}", urlencoding::encode(&dir.path().join(p).to_string_lossy()));
        assert_eq!(http.put(at("app")).body(packed.clone()).send().await.unwrap().status(), 403, "another Host");
        let put = http.put(at("app")).header("host", limits::HOST).body(packed).send().await.unwrap();
        assert_eq!(put.status(), 200, "{}", put.text().await.unwrap());
        assert_eq!(std::fs::read(dir.path().join("app/bin/tool")).unwrap(), b"hello");
        let got = http.get(at("app/bin")).header("host", limits::HOST).send().await.unwrap().bytes().await.unwrap();
        let mut t = tar::Archive::new(flate2::read::GzDecoder::new(&got[..]));
        let names: Vec<String> = t.entries().unwrap().map(|e| e.unwrap().path().unwrap().to_string_lossy().trim_start_matches("./").to_string()).collect();
        assert_eq!(names, ["bin/", "bin/tool"]);
        assert_eq!(http.get(at("nope")).header("host", limits::HOST).send().await.unwrap().status(), 404);
        assert_eq!(http.put(at("bad")).header("host", limits::HOST).body("not a tar").send().await.unwrap().status(), 400);
    }
}
