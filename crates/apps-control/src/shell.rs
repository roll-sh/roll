//! A shell in a running instance (`GET …/environments/{env}/shell`, a WebSocket;
//! `roll apps ssh`), as `railway ssh` and `fly ssh console` are. A web service asleep is woken
//! and held awake for as long as the shell is open; a worker's running instance is used. Binary
//! messages are the terminal's bytes both ways; a text message `{"resize":[cols,rows]}` resizes
//! it. The session ends when either side closes.

use crate::live::Lease;
use crate::model::RunType;
use crate::{Apps, Code, Error, Result};
use axum::extract::ws::{Message, WebSocket};
use futures::{SinkExt, StreamExt};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Where a shell goes: the instance, and the lease that keeps a web service from going back to
/// sleep under it; or a console's own container, which goes when the target does.
pub struct Target {
    pub instance: String,
    /// What runs in the terminal (none: a login shell).
    pub command: Option<String>,
    _lease: Option<Lease>,
    console: Option<(Arc<crate::live::EnvLive>, Option<crate::live::ConsoleBox>)>,
}

impl Drop for Target {
    fn drop(&mut self) {
        // A console's container stops, is metered and goes when its terminal does.
        if let Some((live, Some(c))) = self.console.as_mut().map(|(l, c)| (l.clone(), c.take())) {
            tokio::spawn(async move { live.end_console(c).await });
        }
    }
}

/// A one-off console instead of a running instance (`roll apps run -it`): its own size, and what
/// runs in it.
#[derive(Clone, Debug, Default)]
pub struct ConsoleAsk {
    pub command: Option<String>,
    pub cpu: Option<f64>,
    pub memory_mb: Option<u32>,
    /// Another kept deployment's image and settings instead of the live one's (one that won't
    /// come up, to see why: Fly's `fly console --image`).
    pub deployment: Option<String>,
}

impl ConsoleAsk {
    pub fn check(&self) -> Result<()> {
        if self.command.as_deref().is_some_and(|c| c.trim().is_empty() || c.len() > 2000 || c.contains('\0')) {
            return Err(Error::BadRequest("command is a command of 1–2000 characters".into()));
        }
        if self.cpu.is_some_and(|c| !(0.25..=8.0).contains(&c)) {
            return Err(Error::BadRequest("cpu is 0.25–8 vCPU".into()));
        }
        if self.memory_mb.is_some_and(|m| !(256..=16384).contains(&m)) {
            return Err(Error::BadRequest("memory_mb is 256–16384".into()));
        }
        Ok(())
    }
}

impl Apps {
    /// A console's target: a fresh container of the live deployment (any kind of service, a cron
    /// one too), made now and gone with the target.
    pub async fn console_target(self: &Arc<Self>, service: &str, env: &str, ask: ConsoleAsk) -> Result<Target> {
        ask.check()?;
        self.refuse_capped(service)?;
        let live = self.load_live(service, env).await?;
        if live.paused() {
            return Err(Error::Refused(Code::Paused, "this environment is paused: resume it to open a console".into()));
        }
        // Another kept deployment's: its image and settings, the environment's variables now.
        let of = match &ask.deployment {
            Some(dep) => {
                let (sid, e, d) = (service.to_string(), env.to_string(), dep.clone());
                let (svc, row, d) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?, s.deployment(&d)?))).await?;
                if d.service != service || d.environment != env {
                    return Err(Error::NotFound(format!("no deployment {dep} in {env}")));
                }
                if d.image.is_none() || d.pruned_at.is_some() || d.status == crate::model::DeployStatus::Removed {
                    return Err(Error::Refused(Code::ImageGone, format!("{dep} has no image to open a console in (never built, or cleaned up)")));
                }
                Some(Arc::new(self.template(&svc.for_env(&row)?, &row, &d).await?))
            }
            None if live.template().is_none() => return Err(Error::Refused(Code::NotDeployed, format!("nothing is deployed in {env} yet"))),
            None => None,
        };
        let c = live.start_console(of, ask.cpu, ask.memory_mb).await.map_err(|e| Error::Conflict(format!("the console didn't start: {e:#}")))?;
        Ok(Target { instance: c.name.clone(), command: ask.command, _lease: None, console: Some((live, Some(c))) })
    }

    pub async fn shell_target(self: &Arc<Self>, service: &str, env: &str, instance: Option<&str>) -> Result<Target> {
        let live = self.load_live(service, env).await?;
        let tpl = live.template().ok_or_else(|| Error::Refused(Code::NotDeployed, format!("nothing is deployed in {env} yet")))?;
        if tpl.run.kind == RunType::Cron {
            return Err(Error::Conflict("a cron service has no instance between runs: `roll apps run -- <cmd>` runs one".into()));
        }
        if let Some(name) = instance {
            let up = live.instances().into_iter().any(|i| i.name == name && i.state() == crate::model::InstanceState::Running);
            return if up { Ok(Target { instance: name.to_string(), command: None, _lease: None, console: None }) } else { Err(Error::NotFound(format!("no running instance {name}"))) };
        }
        if tpl.run.kind == RunType::Web {
            let lease = live.acquire().await.map_err(|e| Error::wake(&e, e.to_string()))?;
            return Ok(Target { instance: lease.inst.name.clone(), command: None, _lease: Some(lease), console: None });
        }
        live.instances()
            .into_iter()
            .find(|i| i.state() == crate::model::InstanceState::Running)
            .map(|i| Target { instance: i.name.clone(), command: None, _lease: None, console: None })
            .ok_or_else(|| Error::Conflict("no instance of this worker is running".into()))
    }

    /// A place for one more shell in an environment (its HTTP sessions and WebSocket shells
    /// together at most [`MAX_SESSIONS`]), held until the shell ends.
    pub fn shell_slot(&self, service: &str, env: &str) -> Result<Slot> {
        let open = self.sessions.lock().values().filter(|s| s.service == service && s.env == env).count();
        let count = self.ws_shells.lock().entry(crate::env_key(service, env)).or_default().clone();
        let n = count.fetch_add(1, Ordering::SeqCst) + 1;
        let slot = Slot(count);
        if open + n > MAX_SESSIONS {
            return Err(Error::Refused(Code::LimitReached, format!("{MAX_SESSIONS} shells are open in {env}: close one first")));
        }
        Ok(slot)
    }

    /// A place for one more of `person`'s execs in an environment (`…/exec`, what SSH runs): at
    /// most [`PER_PERSON_EXECS`] of its [`MAX_SESSIONS`] shell places, so one person can't take
    /// them all. Held until the exec ends, with its [`Apps::shell_slot`].
    pub fn person_exec_slot(&self, service: &str, env: &str, person: &str) -> Result<Slot> {
        let (count, n) = {
            let mut people = self.exec_people.lock();
            // Counters no slot holds any more go (under the lock, so none is being taken).
            people.retain(|_, c| Arc::strong_count(c) > 1);
            let count = people.entry((crate::env_key(service, env), person.to_string())).or_default().clone();
            let n = count.fetch_add(1, Ordering::SeqCst) + 1;
            (count, n)
        };
        let slot = Slot(count);
        if n > PER_PERSON_EXECS {
            return Err(Error::Refused(Code::LimitReached, format!("you have {PER_PERSON_EXECS} sessions open in {env} (of its {MAX_SESSIONS} shell places): close one first")));
        }
        Ok(slot)
    }

    /// Copy between the WebSocket and the shell until either closes, nothing crosses it for
    /// [`IDLE`], the service goes to another owner, or whoever opened it may not any more (`over`).
    pub async fn bridge_shell(self: Arc<Self>, socket: WebSocket, target: Target, slot: Slot, (cols, rows): (u16, u16), over: crate::open::End) {
        // Over before it began: nothing starts.
        if over.at.is_cancelled() {
            if let Some(why) = over.why() {
                crate::open::say(&mut socket.split().0, Some(format!("\r\n{why}\r\n")), why).await;
            }
            return;
        }
        let shell = match self.deps.runtime.shell(&target.instance, target.command.as_deref(), cols, rows).await {
            Ok(s) => s,
            Err(e) => {
                let (mut tx, _) = socket.split();
                let _ = tx.send(Message::Text(format!("\r\nthe shell didn't start: {e:#}\r\n").into())).await;
                return;
            }
        };
        let (mut ws_tx, mut ws_rx) = socket.split();
        let (mut out, mut inp) = tokio::io::split(shell.io);
        let used = parking_lot::Mutex::new(std::time::Instant::now());
        let screen = async {
            let mut buf = vec![0u8; 16 << 10];
            loop {
                match out.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        *used.lock() = std::time::Instant::now();
                        if ws_tx.send(Message::Binary(buf[..n].to_vec().into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = ws_tx.send(Message::Close(None)).await;
        };
        let (runtime, id) = (self.deps.runtime.clone(), shell.id.clone());
        let resizes = Resizes::new();
        let resizer = resizes.run(&runtime, &id, (cols, rows));
        let keys = async {
            while let Some(Ok(m)) = ws_rx.next().await {
                *used.lock() = std::time::Instant::now();
                match m {
                    Message::Binary(b) => {
                        if inp.write_all(&b).await.is_err() {
                            break;
                        }
                    }
                    Message::Text(t) => {
                        #[derive(serde::Deserialize)]
                        struct Resize {
                            resize: (u16, u16),
                        }
                        if let Ok(Resize { resize: (c, r) }) = serde_json::from_str(&t) {
                            resizes.ask(c, r);
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        };
        let idle = async {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                if used.lock().elapsed() > IDLE {
                    break;
                }
            }
        };
        tokio::select! {
            _ = screen => {}
            _ = keys => {}
            _ = resizer => {}
            _ = idle => {}
            _ = over.at.cancelled() => {}
        }
        self.hang_up(shell.id.clone());
        if let Some(why) = over.why() {
            crate::open::say(&mut ws_tx, Some(format!("\r\n{why}\r\n")), why).await;
        }
        drop((target, slot));
    }

    /// The end of a shell's or an exec's session (`id`) before its command's: SIGHUP to what it
    /// runs, then SIGKILL after [`HANG_UP_GRACE`] to whatever is left of it, children that
    /// ignored the SIGHUP too ([`crate::runtime::Runtime::exec_hang_up`]). Docker doesn't end an
    /// exec when its attach closes, so without this a command would outlive its session, its
    /// shell place and its limits.
    pub(crate) fn hang_up(&self, id: String) {
        let runtime = self.deps.runtime.clone();
        tokio::spawn(async move {
            if let Err(e) = runtime.exec_hang_up(&id, HANG_UP_GRACE).await {
                tracing::warn!(error = %e, "apps: an exec outlived its session and couldn't be killed");
            }
        });
    }
}

/// How long a session's command has between SIGHUP and SIGKILL once the session ended.
const HANG_UP_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

// ── a command streamed (`GET …/exec`, a WebSocket: what roll apps' SSH listener runs) ──

/// What starts an exec: its first message.
#[derive(serde::Deserialize)]
struct ExecStart {
    /// None: a login shell.
    command: Option<String>,
    #[serde(default)]
    tty: bool,
    cols: Option<u16>,
    rows: Option<u16>,
}

/// A client's message after the first one, as text.
#[derive(serde::Deserialize)]
struct ExecControl {
    resize: Option<(u16, u16)>,
    #[serde(default)]
    eof: bool,
    /// `HUP`, `INT` or `TERM` to the command (SSH's `signal` request).
    signal: Option<String>,
}

/// The most often a client's signals go to its command ([`Apps::bridge_exec`]).
const SIGNAL_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

/// The most often a terminal's size goes to the runtime ([`Resizes`]).
const RESIZE_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

/// A terminal's resizes, coalesced (each is a call to the node's Docker): the latest size wins,
/// one goes at most every [`RESIZE_EVERY`], and one the same as the last sent is dropped.
struct Resizes {
    next: parking_lot::Mutex<Option<(u16, u16)>>,
    wake: tokio::sync::Notify,
}

impl Resizes {
    fn new() -> Resizes {
        Resizes { next: parking_lot::Mutex::new(None), wake: tokio::sync::Notify::new() }
    }

    fn ask(&self, cols: u16, rows: u16) {
        *self.next.lock() = Some((cols.clamp(10, 1000), rows.clamp(2, 500)));
        self.wake.notify_one();
    }

    /// Sends them to shell `id`, whose size is `last`, until the session ends (never returns).
    async fn run(&self, runtime: &Arc<dyn crate::runtime::Runtime>, id: &str, mut last: (u16, u16)) {
        loop {
            self.wake.notified().await;
            let Some(size) = self.next.lock().take() else { continue };
            if size == last {
                continue;
            }
            if let Err(e) = runtime.resize_shell(id, size.0, size.1).await {
                tracing::debug!(error = %e, "apps: a terminal's resize");
            }
            last = size;
            tokio::time::sleep(RESIZE_EVERY).await;
        }
    }
}

/// The longest an exec runs, however busy it is.
pub const EXEC_MAX: std::time::Duration = std::time::Duration::from_secs(8 * 3600);
/// The most of a command's text an exec takes (a long `rsync --server` line fits many times).
const COMMAND_MAX: usize = 16 << 10;

/// How an exec ended, for its audit entry.
#[derive(Default)]
pub struct ExecEnd {
    pub tty: bool,
    pub command: bool,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub exit: Option<i32>,
}

impl Apps {
    /// An exec over a WebSocket (`GET …/exec`): its first text message says what runs
    /// ([`ExecStart`]); then binary messages are its stdin and `{"eof":true}` ends it,
    /// `{"resize":[cols,rows]}` resizes a terminal, `{"signal":"INT"}` (`HUP`, `TERM`) signals the
    /// command. What it writes comes as binary messages whose
    /// first byte is the stream (1 stdout, 2 stderr; a terminal's is all 1), and it ends with
    /// `{"exit":<code or null>}` (or `{"error":…}` when it didn't start). It ends when the client
    /// goes, after [`IDLE`] without a byte either way, after [`EXEC_MAX`], or when the service goes
    /// to another owner or whoever opened it may not any more (`over`; `{"error":…}` says why then,
    /// never an exit code); a command still running then is hung up ([`Apps::hang_up`]).
    pub async fn bridge_exec(self: Arc<Self>, socket: WebSocket, target: Target, over: crate::open::End) -> ExecEnd {
        let (mut ws_tx, mut ws_rx) = socket.split();
        let mut end = ExecEnd::default();
        let refuse = |why: String| serde_json::json!({ "error": why }).to_string();
        let first = tokio::select! {
            first = tokio::time::timeout(std::time::Duration::from_secs(30), ws_rx.next()) => first,
            _ = over.at.cancelled() => Ok(None),
        };
        // Over before it began: nothing starts.
        if over.at.is_cancelled() {
            if let Some(why) = over.why() {
                crate::open::say(&mut ws_tx, Some(refuse(why.into())), why).await;
            }
            return end;
        }
        let start = match first {
            Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<ExecStart>(&t).ok(),
            _ => None,
        };
        let Some(start) = start.filter(|s| s.command.as_deref().is_none_or(|c| !c.trim().is_empty() && c.len() <= COMMAND_MAX && !c.contains('\0'))) else {
            let _ = ws_tx.send(Message::Text(refuse(format!("the first message is {{\"command\":…,\"tty\":…}}, a command of at most {COMMAND_MAX} bytes")).into())).await;
            return end;
        };
        (end.tty, end.command) = (start.tty, start.command.is_some());
        let (cols, rows) = (start.cols.unwrap_or(80).clamp(10, 1000), start.rows.unwrap_or(24).clamp(2, 500));
        let runtime = self.deps.runtime.clone();
        // A terminal (a shell, or a command in one), else the command's streams apart.
        let (id, mut input, mut output): (String, Box<dyn tokio::io::AsyncWrite + Unpin + Send>, tokio::sync::mpsc::Receiver<(u8, bytes::Bytes)>) = if start.tty {
            match runtime.shell(&target.instance, start.command.as_deref(), cols, rows).await {
                Ok(sh) => {
                    let (mut out, inp) = tokio::io::split(sh.io);
                    let (tx, rx) = tokio::sync::mpsc::channel(16);
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 16 << 10];
                        while let Ok(n) = out.read(&mut buf).await {
                            if n == 0 || tx.send((1u8, bytes::Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                                break;
                            }
                        }
                    });
                    (sh.id, Box::new(inp), rx)
                }
                Err(e) => {
                    let _ = ws_tx.send(Message::Text(refuse(format!("the shell didn't start: {e:#}")).into())).await;
                    return end;
                }
            }
        } else {
            match runtime.exec(&target.instance, start.command.as_deref().unwrap_or("if command -v bash >/dev/null 2>&1; then exec bash -l; else exec sh -l; fi")).await {
                Ok(x) => (x.id, x.stdin, x.output),
                Err(e) => {
                    let _ = ws_tx.send(Message::Text(refuse(format!("the command didn't start: {e:#}")).into())).await;
                    return end;
                }
            }
        };
        let used = parking_lot::Mutex::new(std::time::Instant::now());
        let (bytes_in, bytes_out) = (std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0));
        // What it writes, to its end: then its exit code.
        let screen = async {
            loop {
                let wrote = tokio::select! {
                    wrote = output.recv() => wrote,
                    _ = over.at.cancelled() => return (ws_tx, false),
                };
                let Some((stream, b)) = wrote else { return (ws_tx, true) };
                *used.lock() = std::time::Instant::now();
                bytes_out.fetch_add(b.len() as u64, Ordering::Relaxed);
                let mut m = Vec::with_capacity(b.len() + 1);
                m.push(stream);
                m.extend_from_slice(&b);
                if ws_tx.send(Message::Binary(m.into())).await.is_err() {
                    return (ws_tx, false);
                }
            }
        };
        let resize_id = id.clone();
        let resizes = Resizes::new();
        let resizer = resizes.run(&runtime, &resize_id, (cols, rows));
        // A client's signals, one at a time and at most one each [`SIGNAL_EVERY`] (each is an
        // inspect and maybe an exec in the instance): one sent while another is on its way waits,
        // and a newer one waiting takes its place.
        let signal = (parking_lot::Mutex::new(None::<crate::runtime::ExecSignal>), tokio::sync::Notify::new());
        let signaller = async {
            loop {
                signal.1.notified().await;
                let Some(sig) = signal.0.lock().take() else { continue };
                if let Err(e) = runtime.exec_signal(&resize_id, sig).await {
                    tracing::debug!(error = %e, "apps: a client's signal");
                }
                tokio::time::sleep(SIGNAL_EVERY).await;
            }
        };
        let keys = async {
            // Whether the command still takes input: one that stopped reading (or exited) has the
            // rest dropped, and its output and exit still come.
            let mut taking = true;
            while let Some(Ok(m)) = ws_rx.next().await {
                *used.lock() = std::time::Instant::now();
                match m {
                    Message::Binary(b) => {
                        bytes_in.fetch_add(b.len() as u64, Ordering::Relaxed);
                        taking = taking && input.write_all(&b).await.is_ok();
                    }
                    Message::Text(t) => match serde_json::from_str::<ExecControl>(&t) {
                        Ok(ExecControl { eof: true, .. }) => {
                            let _ = input.shutdown().await;
                        }
                        Ok(ExecControl { resize: Some((c, r)), .. }) if start.tty => resizes.ask(c, r),
                        Ok(ExecControl { signal: Some(name), .. }) => {
                            if let Some(sig) = crate::runtime::ExecSignal::from_client(&name) {
                                *signal.0.lock() = Some(sig);
                                signal.1.notify_one();
                            }
                        }
                        _ => {}
                    },
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            // The client went: nobody reads its output or its exit, and its shell place is free.
        };
        let idle = async {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                if used.lock().elapsed() > IDLE {
                    break;
                }
            }
        };
        let mut outcome = tokio::select! {
            r = screen => Some(r),
            _ = keys => None,
            _ = signaller => None,
            _ = resizer => None,
            _ = idle => None,
            _ = tokio::time::sleep(EXEC_MAX) => None,
            // (`screen` ends with it too, and gives back what says why. Not when its client has
            // stopped reading.)
            _ = async { over.at.cancelled().await; tokio::time::sleep(crate::open::SAID_WITHIN).await } => None,
        };
        end.bytes_in = bytes_in.load(Ordering::Relaxed);
        end.bytes_out = bytes_out.load(Ordering::Relaxed);
        if let Some((ws_tx, true)) = &mut outcome {
            // The streams end a moment before the runtime says it exited.
            for _ in 0..20 {
                end.exit = runtime.exec_exit(&id).await;
                if end.exit.is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            let _ = ws_tx.send(Message::Text(serde_json::json!({ "exit": end.exit }).to_string().into())).await;
            let _ = ws_tx.send(Message::Close(None)).await;
        }
        if end.exit.is_none() {
            self.hang_up(id);
        }
        if let (Some((ws_tx, false)), Some(why)) = (&mut outcome, over.why()) {
            crate::open::say(ws_tx, Some(refuse(why.into())), why).await;
        }
        drop(target);
        end
    }
}

// ── shells over HTTP (the dashboard's terminal: browsers can't send the token on a WebSocket) ──

/// A shell's scrollback a reconnecting viewer gets first.
const SCROLLBACK: usize = 256 << 10;
/// Shells open at once per environment.
const MAX_SESSIONS: usize = 8;
/// Of those, one person's execs (`…/exec`, SSH's sessions) at once.
const PER_PERSON_EXECS: usize = 4;
/// A session nobody reads and nobody types in for this long is closed.
const IDLE: std::time::Duration = std::time::Duration::from_secs(600);

/// A WebSocket shell's place in its environment's [`MAX_SESSIONS`], given back when dropped.
pub struct Slot(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// An open shell (`POST …/shell/sessions`): its keys, its screen (scrollback and what comes),
/// and what keeps its instance up.
pub struct Session {
    service: String,
    env: String,
    exec: String,
    keys: tokio::sync::mpsc::Sender<Vec<u8>>,
    screen: tokio::sync::broadcast::Sender<bytes::Bytes>,
    scrollback: parking_lot::Mutex<std::collections::VecDeque<u8>>,
    last_used: parking_lot::Mutex<std::time::Instant>,
    closed: tokio_util::sync::CancellationToken,
    _target: Target,
    /// Closed when the person who opened it is cut off.
    _person: Option<crate::cut_off::PersonHold>,
}

impl Session {
    fn touch(&self) {
        *self.last_used.lock() = std::time::Instant::now();
    }
}

impl Apps {
    pub async fn open_session(self: &Arc<Self>, service: &str, env: &str, instance: Option<&str>, console: Option<ConsoleAsk>, (cols, rows): (u16, u16), person: Option<(&str, i64)>) -> Result<String> {
        let open = self.sessions.lock().values().filter(|s| s.service == service && s.env == env).count();
        let ws = self.ws_shells.lock().get(&crate::env_key(service, env)).map_or(0, |c| c.load(Ordering::SeqCst));
        if open + ws >= MAX_SESSIONS {
            return Err(Error::Refused(Code::LimitReached, format!("{MAX_SESSIONS} shells are open in {env}: close one first")));
        }
        let target = match console {
            Some(ask) => self.console_target(service, env, ask).await?,
            None => self.shell_target(service, env, instance).await?,
        };
        let shell = self.deps.runtime.shell(&target.instance, target.command.as_deref(), cols, rows).await.map_err(|e| Error::Conflict(format!("the shell didn't start: {e:#}")))?;
        let id = crate::model::new_id("sh");
        let (keys_tx, mut keys) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        let (screen, _) = tokio::sync::broadcast::channel(256);
        let closed = tokio_util::sync::CancellationToken::new();
        let s = Arc::new(Session {
            service: service.to_string(),
            env: env.to_string(),
            exec: shell.id.clone(),
            keys: keys_tx,
            screen: screen.clone(),
            scrollback: parking_lot::Mutex::new(std::collections::VecDeque::new()),
            last_used: parking_lot::Mutex::new(std::time::Instant::now()),
            _person: person.map(|(p, asked)| self.hold_person(p, asked, closed.clone())),
            closed,
            _target: target,
        });
        {
            // Counted again as it goes in: two opens may have passed the check above together.
            let mut sessions = self.sessions.lock();
            let open = sessions.values().filter(|x| x.service == service && x.env == env).count();
            let ws = self.ws_shells.lock().get(&crate::env_key(service, env)).map_or(0, |c| c.load(Ordering::SeqCst));
            if open + ws >= MAX_SESSIONS {
                return Err(Error::Refused(Code::LimitReached, format!("{MAX_SESSIONS} shells are open in {env}: close one first")));
            }
            sessions.insert(id.clone(), s.clone());
        }
        let (mut out, mut inp) = tokio::io::split(shell.io);
        let (this, sid, sess) = (self.clone(), id.clone(), s.clone());
        tokio::spawn(async move {
            let mut buf = vec![0u8; 16 << 10];
            let mut idle = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                tokio::select! {
                    n = out.read(&mut buf) => match n {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            // Kept and sent under one lock: a viewer that joins gets each chunk
                            // once, in its scrollback or from the stream, never both.
                            let mut sb = sess.scrollback.lock();
                            sb.extend(&buf[..n]);
                            let over = sb.len().saturating_sub(SCROLLBACK);
                            sb.drain(..over);
                            let _ = sess.screen.send(bytes::Bytes::copy_from_slice(&buf[..n]));
                        }
                    },
                    k = keys.recv() => match k {
                        Some(k) => {
                            if inp.write_all(&k).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    },
                    _ = idle.tick() => {
                        if sess.screen.receiver_count() == 0 && sess.last_used.lock().elapsed() > IDLE {
                            break;
                        }
                    }
                    _ = sess.closed.cancelled() => break,
                }
            }
            sess.closed.cancel();
            this.hang_up(sess.exec.clone());
            this.sessions.lock().remove(&sid);
        });
        Ok(id)
    }

    fn session(&self, service: &str, env: &str, id: &str) -> Result<Arc<Session>> {
        self.sessions.lock().get(id).filter(|s| s.service == service && s.env == env).cloned().ok_or_else(|| Error::NotFound(format!("no shell {id}")))
    }

    /// The scrollback, then the screen as it comes, until the shell closes.
    pub fn session_screen(&self, service: &str, env: &str, id: &str) -> Result<(Vec<u8>, tokio::sync::broadcast::Receiver<bytes::Bytes>, tokio_util::sync::CancellationToken)> {
        let s = self.session(service, env, id)?;
        s.touch();
        let sb = s.scrollback.lock();
        let rx = s.screen.subscribe();
        let first = sb.iter().copied().collect();
        drop(sb);
        Ok((first, rx, s.closed.clone()))
    }

    pub async fn session_keys(&self, service: &str, env: &str, id: &str, keys: Vec<u8>) -> Result<()> {
        let s = self.session(service, env, id)?;
        s.touch();
        s.keys.send(keys).await.map_err(|_| Error::NotFound(format!("shell {id} has closed")))
    }

    pub async fn session_resize(&self, service: &str, env: &str, id: &str, cols: u16, rows: u16) -> Result<()> {
        let s = self.session(service, env, id)?;
        s.touch();
        self.deps.runtime.resize_shell(&s.exec, cols.clamp(10, 1000), rows.clamp(2, 500)).await.map_err(|e| Error::Internal(e.to_string()))
    }

    pub fn close_sessions_of(&self, service: &str) {
        for s in self.sessions.lock().values().filter(|s| s.service == service) {
            s.closed.cancel();
        }
    }

    pub fn close_session(&self, service: &str, env: &str, id: &str) -> Result<()> {
        self.session(service, env, id)?.closed.cancel();
        Ok(())
    }
}

/// The largest tar `PUT …/files` takes (a seed database, a config): bigger goes another way.
pub const FILES_MAX: usize = 100 << 20;

/// A path in an instance: absolute, at most 1024 bytes, no NUL.
fn instance_path(p: &str) -> Result<&str> {
    if !p.starts_with('/') || p.len() > 1024 || p.contains('\0') {
        return Err(Error::BadRequest("path is an absolute path in the instance (at most 1024 characters)".into()));
    }
    Ok(p)
}

/// A stream that keeps the instance it reads held (awake) until it's read.
struct Held {
    _target: Target,
    inner: crate::runtime::VolumeStream,
}

impl tokio::io::AsyncRead for Held {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl Apps {
    /// `GET …/files?path=&instance=` (`roll apps cp :/path .`): what's at `path` in an instance
    /// (the one a shell would get without `instance`), as a tar.
    pub async fn read_files(self: &Arc<Self>, service: &str, env: &str, instance: Option<&str>, path: &str) -> Result<(String, crate::runtime::VolumeStream)> {
        let path = instance_path(path)?;
        let target = self.shell_target(service, env, instance).await?;
        let name = target.instance.clone();
        let mut inner = self.deps.runtime.copy_from(&name, path).await.map_err(|e| Error::Conflict(e.to_string()))?;
        // Its first bytes before the answer starts: a path that isn't there is a 404, not a
        // broken body after a 200.
        let mut first = vec![0u8; 8192];
        let n = tokio::io::AsyncReadExt::read(&mut inner, &mut first).await.map_err(|e| Error::Internal(e.to_string()))?;
        if n == 0 {
            return Err(Error::NotFound(format!("nothing at {path} in {name}")));
        }
        first.truncate(n);
        let inner: crate::runtime::VolumeStream = Box::new(tokio::io::AsyncReadExt::chain(std::io::Cursor::new(first), inner));
        Ok((name, Box::new(Held { _target: target, inner })))
    }

    /// `PUT …/files?path=&instance=` (`roll apps cp ./seed.db :/data/`): a tar's files written
    /// under `path` in an instance. Its name.
    pub async fn write_files(self: &Arc<Self>, service: &str, env: &str, instance: Option<&str>, dir: &str, tar: tempfile::TempPath) -> Result<String> {
        let dir = instance_path(dir)?;
        let target = self.shell_target(service, env, instance).await?;
        let file = tokio::fs::File::open(&tar).await.map_err(anyhow::Error::from)?;
        self.deps.runtime.copy_to(&target.instance, dir, Box::new(file)).await.map_err(|e| Error::Conflict(e.to_string()))?;
        Ok(target.instance.clone())
    }
}
