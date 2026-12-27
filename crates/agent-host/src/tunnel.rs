//! Relay-forwarded streams on the daemon's side (docs/code/bots.md §6.3 and gateway.md, "the relay-forwarded
//! port"; the wire is `agent_proto::tunnel`).
//!
//! - **[`Forwards`]** are the local listeners (127.0.0.1 only). A connection one accepts goes to
//!   the link's [`Session`] while there is one, and is closed at once while there isn't.
//! - **[`Session`]** is one link's streams. It opens a stream for each accepted connection, and
//!   connects a stream the relay opens to it to the port [`Daemon::tunnel_target`] names (never an
//!   address from the frame). Each stream has credit both ways: a reader sends only what its
//!   credit allows, a writer gives credit back as it writes to its socket, and a peer that sends
//!   past the window has its stream closed, so nothing waits in memory past the window. Dropping
//!   the session (the link ended) closes every stream.

use crate::Daemon;
use agent_proto::{TunnelFrame, TunnelOpen, TunnelTarget, tunnel_limits};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};
use tokio::task::AbortHandle;

/// Accepted connections waiting for the session to open their streams.
const ACCEPT_QUEUE: usize = 64;
const CONNECT_WAIT: Duration = Duration::from_secs(10);

/// An accepted connection, for the session.
type Accepted = (TunnelTarget, TcpStream);

/// The daemon's forwarded ports.
#[derive(Default)]
pub struct Forwards {
    listening: Mutex<HashMap<String, Listening>>,
    session: Mutex<Option<mpsc::Sender<Accepted>>>,
}

struct Listening {
    target: TunnelTarget,
    port: u16,
    task: AbortHandle,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Forwards {
    pub fn new() -> Arc<Forwards> {
        Arc::new(Forwards::default())
    }

    /// Listens for `id` on 127.0.0.1 (`port` when it's free, else one the system picks); the port.
    /// Already listening: its port.
    pub async fn listen(self: &Arc<Self>, id: &str, target: TunnelTarget, port: Option<u16>) -> std::io::Result<u16> {
        if let Some(l) = self.listening.lock().unwrap().get(id).filter(|l| l.target == target) {
            return Ok(l.port);
        }
        let listener = match port {
            Some(p) if p != 0 => match TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, p)).await {
                Ok(l) => l,
                Err(_) => TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?,
            },
            _ => TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?,
        };
        let port = listener.local_addr()?.port();
        let me = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let Some(me) = me.upgrade() else { return };
                let tx = me.session.lock().unwrap().clone();
                // No link (or a backlog): the connection closes, and the client tries again.
                if let Some(tx) = tx {
                    let _ = tx.try_send((target, sock));
                }
            }
        })
        .abort_handle();
        self.listening.lock().unwrap().insert(id.to_string(), Listening { target, port, task });
        Ok(port)
    }

    /// Stops listening for `id`; whether it was.
    pub fn close(&self, id: &str) -> bool {
        self.listening.lock().unwrap().remove(id).is_some()
    }

    pub fn port(&self, id: &str) -> Option<u16> {
        self.listening.lock().unwrap().get(id).map(|l| l.port)
    }

    /// The link's session takes the accepted connections from now on (an older one stops getting them).
    fn attach(&self) -> mpsc::Receiver<Accepted> {
        let (tx, rx) = mpsc::channel(ACCEPT_QUEUE);
        *self.session.lock().unwrap() = Some(tx);
        rx
    }
}

/// Credit to send: taken before a read, given back by the peer's `window`.
struct Credit {
    n: Mutex<u32>,
    notify: Notify,
}

impl Credit {
    fn new() -> Credit {
        Credit { n: Mutex::new(tunnel_limits::WINDOW), notify: Notify::new() }
    }

    /// Waits for some credit; takes at most `max`.
    async fn take(&self, max: u32) -> u32 {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut n = self.n.lock().unwrap();
                if *n > 0 {
                    let t = (*n).min(max);
                    *n -= t;
                    return t;
                }
            }
            notified.await;
        }
    }

    fn give(&self, k: u32) {
        let mut n = self.n.lock().unwrap();
        *n = n.saturating_add(k).min(tunnel_limits::WINDOW);
        self.notify.notify_one();
    }
}

enum Write {
    Data(Vec<u8>),
    End,
}

struct Leg {
    /// An opener's connection, until the relay says `opened`.
    waiting: Option<TcpStream>,
    tx: Option<mpsc::UnboundedSender<Write>>,
    /// Bytes received and not written yet: at most the window.
    queued: Arc<AtomicUsize>,
    credit: Arc<Credit>,
    tasks: Vec<AbortHandle>,
    /// Directions done: this side's read reached its end, the peer's `end` was written.
    done: u8,
}

impl Drop for Leg {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

struct Inner {
    daemon: Arc<dyn Daemon>,
    /// Unbounded, but never past the windows: data waits here only within its stream's credit,
    /// and the other frames are one per frame received or per stream.
    out: mpsc::UnboundedSender<Vec<u8>>,
    streams: Mutex<HashMap<u32, Leg>>,
    next: AtomicU32,
}

/// One link's streams. Dropping it closes them.
pub struct Session {
    inner: Arc<Inner>,
    accepting: Option<AbortHandle>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(a) = &self.accepting {
            a.abort();
        }
        self.inner.streams.lock().unwrap().clear();
    }
}

impl Session {
    /// A session for a link, and the frames it sends on it (binary messages, in order).
    pub fn start(daemon: Arc<dyn Daemon>) -> (Session, mpsc::UnboundedReceiver<Vec<u8>>) {
        let (out, rx) = mpsc::unbounded_channel();
        let forwards = daemon.forwards();
        let inner = Arc::new(Inner { daemon, out, streams: Mutex::new(HashMap::new()), next: AtomicU32::new(1) });
        let accepting = forwards.map(|f| {
            let mut accepted = f.attach();
            let weak = Arc::downgrade(&inner);
            tokio::spawn(async move {
                while let Some((target, sock)) = accepted.recv().await {
                    let Some(inner) = weak.upgrade() else { return };
                    inner.open(target, sock).await;
                }
            })
            .abort_handle()
        });
        (Session { inner, accepting }, rx)
    }

    /// A binary frame from the relay.
    pub fn incoming(&self, bytes: &[u8]) {
        match TunnelFrame::decode(bytes) {
            Ok(f) => self.inner.incoming(f),
            Err(bad) => {
                tracing::debug!("a stream frame that doesn't decode: {}", bad.why);
                if let Some(s) = bad.stream {
                    self.inner.close(s, &bad.why);
                }
            }
        }
    }

    /// Streams open now (tests).
    pub fn streams(&self) -> usize {
        self.inner.streams.lock().unwrap().len()
    }
}

impl Inner {
    /// False once the link is gone.
    fn send(&self, f: TunnelFrame) -> bool {
        self.out.send(f.encode()).is_ok()
    }

    /// Closes a stream here and tells the relay.
    fn close(&self, stream: u32, reason: &str) {
        let gone = self.streams.lock().unwrap().remove(&stream);
        if gone.is_some() {
            self.send(TunnelFrame::close(stream, reason));
        }
    }

    /// An accepted connection: a new stream, waiting for `opened`.
    async fn open(&self, target: TunnelTarget, sock: TcpStream) {
        let stream = {
            let mut streams = self.streams.lock().unwrap();
            if streams.len() >= tunnel_limits::PER_MACHINE {
                return;
            }
            let mut id = self.next.fetch_add(1, Ordering::Relaxed);
            while id == 0 || streams.contains_key(&id) {
                id = self.next.fetch_add(1, Ordering::Relaxed);
            }
            streams.insert(id, Leg { waiting: Some(sock), tx: None, queued: Default::default(), credit: Arc::new(Credit::new()), tasks: Vec::new(), done: 0 });
            id
        };
        if !self.send(TunnelFrame::Open { stream, open: TunnelOpen { target, from: None } }) {
            self.streams.lock().unwrap().remove(&stream);
        }
    }

    fn incoming(self: &Arc<Self>, f: TunnelFrame) {
        match f {
            TunnelFrame::Open { stream, open } => {
                if self.streams.lock().unwrap().contains_key(&stream) {
                    self.send(TunnelFrame::close(stream, "that stream is open already"));
                return;
                }
                let me = self.clone();
                tokio::spawn(async move { me.accept(stream, open.target).await });
            }
            TunnelFrame::Opened { stream } => {
                let sock = self.streams.lock().unwrap().get_mut(&stream).and_then(|l| l.waiting.take());
                match sock {
                    Some(s) => self.pump(stream, s),
                    None => self.close(stream, "no stream is waiting to open"),
                }
            }
            TunnelFrame::Data { stream, bytes } => {
                let mut streams = self.streams.lock().unwrap();
                let Some(leg) = streams.get(&stream) else { return };
                let n = bytes.len();
                let over = leg.queued.fetch_add(n, Ordering::AcqRel) + n > tunnel_limits::WINDOW as usize;
                let sent = !over && leg.tx.as_ref().is_some_and(|tx| tx.send(Write::Data(bytes)).is_ok());
                if !sent {
                    streams.remove(&stream);
                    drop(streams);
                    self.send(TunnelFrame::close(stream, if over { "data past the stream's window" } else { "the stream isn't open" }));
                }
            }
            TunnelFrame::Window { stream, bytes } => {
                if let Some(leg) = self.streams.lock().unwrap().get(&stream) {
                    leg.credit.give(bytes);
                }
            }
            TunnelFrame::End { stream } => {
                if let Some(tx) = self.streams.lock().unwrap().get(&stream).and_then(|l| l.tx.clone()) {
                    let _ = tx.send(Write::End);
                }
            }
            TunnelFrame::Close { stream, .. } => {
                self.streams.lock().unwrap().remove(&stream);
            }
        }
    }

    /// A stream the relay opened to this machine: to the target's local port, then `opened`.
    async fn accept(self: Arc<Self>, stream: u32, target: TunnelTarget) {
        let port = match self.daemon.tunnel_target(target).await {
            Ok(p) => p,
            Err(why) => {
                self.send(TunnelFrame::close(stream, &why));
                return;
            }
        };
        let connect = async {
            match TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await {
                // Many dev servers listen on `localhost`, which may be `::1` alone.
                Err(_) if matches!(target, TunnelTarget::Port(_)) => TcpStream::connect((std::net::Ipv6Addr::LOCALHOST, port)).await,
                r => r,
            }
        };
        let sock = match tokio::time::timeout(CONNECT_WAIT, connect).await {
            Ok(Ok(s)) => s,
            _ => {
                self.send(TunnelFrame::close(stream, &format!("{} isn't answering on its machine", target.label())));
                return;
            }
        };
        {
            let mut streams = self.streams.lock().unwrap();
            if streams.len() >= tunnel_limits::TO_HOST || streams.contains_key(&stream) {
                drop(streams);
                self.send(TunnelFrame::close(stream, "too many streams to this machine"));
                return;
            }
            streams.insert(stream, Leg { waiting: None, tx: None, queued: Default::default(), credit: Arc::new(Credit::new()), tasks: Vec::new(), done: 0 });
        }
        self.pump(stream, sock);
        self.send(TunnelFrame::Opened { stream });
    }

    /// One direction finished; both: the stream is done.
    fn finished(&self, stream: u32) {
        let mut streams = self.streams.lock().unwrap();
        if let Some(leg) = streams.get_mut(&stream) {
            leg.done += 1;
            if leg.done >= 2 {
                streams.remove(&stream);
            }
        }
    }

    /// Carries the socket both ways.
    fn pump(self: &Arc<Self>, stream: u32, sock: TcpStream) {
        let (mut rd, mut wr) = sock.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Write>();
        let Some((credit, queued)) = self.streams.lock().unwrap().get_mut(&stream).map(|l| {
            l.tx = Some(tx);
            (l.credit.clone(), l.queued.clone())
        }) else {
            return;
        };
        let weak: Weak<Inner> = Arc::downgrade(self);
        let reader = tokio::spawn({
            let weak = weak.clone();
            async move {
                let mut buf = vec![0u8; tunnel_limits::DATA];
                loop {
                    let allowed = credit.take(tunnel_limits::DATA as u32).await as usize;
                    let n = match rd.read(&mut buf[..allowed]).await {
                        Ok(n) => n,
                        Err(_) => {
                            if let Some(me) = weak.upgrade() {
                                me.close(stream, "the connection broke");
                            }
                            return;
                        }
                    };
                    credit.give((allowed - n) as u32);
                    let Some(me) = weak.upgrade() else { return };
                    if n == 0 {
                        me.send(TunnelFrame::End { stream });
                        me.finished(stream);
                        return;
                    }
                    if !me.send(TunnelFrame::Data { stream, bytes: buf[..n].to_vec() }) {
                        return;
                    }
                }
            }
        })
        .abort_handle();
        let writer = tokio::spawn(async move {
            while let Some(w) = rx.recv().await {
                match w {
                    Write::Data(b) => {
                        let n = b.len();
                        if wr.write_all(&b).await.is_err() {
                            if let Some(me) = weak.upgrade() {
                                me.close(stream, "the connection broke");
                            }
                            return;
                        }
                        queued.fetch_sub(n, Ordering::AcqRel);
                        let Some(me) = weak.upgrade() else { return };
                        me.send(TunnelFrame::Window { stream, bytes: n as u32 });
                    }
                    Write::End => {
                        let _ = wr.shutdown().await;
                        if let Some(me) = weak.upgrade() {
                            me.finished(stream);
                        }
                        return;
                    }
                }
            }
        })
        .abort_handle();
        if let Some(l) = self.streams.lock().unwrap().get_mut(&stream) {
            l.tasks.push(reader);
            l.tasks.push(writer);
        } else {
            reader.abort();
            writer.abort();
        }
    }
}
