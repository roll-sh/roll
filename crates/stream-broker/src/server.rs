//! The Kafka listener. Each connection reads frames in order and dispatches them; work that has
//! to wait (fsync for `acks=all`, long-poll fetches, rebalances) runs as its own task so later
//! pipelined requests aren't blocked, while responses are still written in request order as the
//! protocol requires.
//!
//! On the fleet (`fleet.rs`) the first request that needs the connection's stream decides where
//! it runs: here under the stream's lease, or spliced to the owner with what was read so far.
//! When the stream moves the connection closes (after a moment, on a handoff) and the client
//! reconnects to the same hostname, which reaches the new owner.
//!
//! Until a connection has its stream it may name only small requests ([`SIGN_IN_FRAME`]) and
//! has a limited time; how many may be at that point is limited too (`roll_sign_in`).

use crate::auth;
use crate::broker::{Broker, Stream};
use crate::fleet::{Hop, Io, Lease, Reached, Routed};
use crate::handlers::{self, Handled, Reply, fetch::Room};
use crate::open::{Cut, Opened};
use bytes::{BufMut, Bytes, BytesMut};
use futures::future::BoxFuture;
use kafka_protocol::messages::{ApiKey, RequestHeader, ResponseHeader, ResponseKind};
use kafka_protocol::protocol::{Decodable, Encodable};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::task::{Context, Poll};
use std::time::Duration;
use roll_sign_in::SigningIn;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

/// Per-connection state.
pub struct Session {
    pub peer: SocketAddr,
    pub client_id: String,
    /// The tenant: from SASL, or the default stream for unauthenticated listeners.
    pub stream: Option<Arc<Stream>>,
    pub principal: Option<String>,
    pub mechanism: Option<auth::Mechanism>,
    pub sasl: Option<auth::Session>,
    /// After SaslHandshake v0 the next frames are raw SASL tokens, not Kafka requests.
    pub raw_sasl: bool,
    /// Exchanges it began since it last signed in.
    pub handshakes: u8,
    pub tls: bool,
    /// The broker address (host, port) metadata gives this connection: the config's, or the
    /// hostname the client connected with (the edge: one virtual broker per tenant hostname).
    pub advertised: Arc<(String, u16)>,
    /// The fleet: the connection serves its stream on this node, under the stream's lease.
    pub lease: Option<Lease>,
    /// The stream can't change any more (the connection was routed or spliced for it): a SASL
    /// re-authentication as another stream's key fails.
    pub pinned: bool,
    /// The key it's recorded under in [`Broker::open`], so deleting that key ends it.
    pub opened: Option<(Option<String>, Opened)>,
}

#[allow(clippy::large_enum_variant)]
enum Out {
    /// (`_until` is let go once it's written.)
    Response { correlation_id: i32, api: ApiKey, version: i16, body: Body, _until: Option<Arc<()>> },
    /// A fetch's. Once it's `written` the connection's next one begins.
    Fetched { correlation_id: i32, version: i16, answer: Wanted<(ResponseKind, Option<Room>)>, written: oneshot::Sender<()> },
    Raw(Bytes),
    Close,
    /// Write what's queued and hand the transport back (the connection is spliced elsewhere).
    Detach,
}

/// An answer to come. One that's only `read` ends once nobody wants it any more.
struct Wanted<T> {
    answer: JoinHandle<T>,
    read: bool,
}

impl<T> Drop for Wanted<T> {
    fn drop(&mut self) {
        if self.read {
            self.answer.abort();
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum Body {
    Now(ResponseKind),
    Later(Wanted<ResponseKind>),
}

/// How far a connection is when its requests start.
enum Entry {
    /// Nobody signs in on this listener: its default stream.
    Open(Arc<Stream>),
    /// Signed in on the node that spliced it here, with this key (an older node doesn't say which).
    Spliced(Arc<Stream>, Option<String>),
    /// Has to sign in.
    New(SigningIn),
}

pub async fn serve(broker: Arc<Broker>) -> anyhow::Result<()> {
    let listener = TcpListener::bind(broker.config.listen).await?;
    serve_on(broker, listener).await
}

pub async fn serve_on(broker: Arc<Broker>, listener: TcpListener) -> anyhow::Result<()> {
    let tls = match &broker.config.tls {
        Some(files) => Some(crate::tls::acceptor(files)?),
        None => None,
    };
    info!(addr = %listener.local_addr()?, tls = tls.is_some(), "kafka listener up");
    loop {
        let (sock, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                warn!(error = %e, "accept failed");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let _ = sock.set_nodelay(true);
        let b = broker.clone();
        let tls = tls.clone();
        tokio::spawn(async move {
            match tls {
                Some(acceptor) => {
                    let signing_in = b.sign_ins.enter(peer.ip(), b.config.sign_in_timeout);
                    match signing_in.during(acceptor.accept(sock)).await {
                        Some(Ok(s)) => {
                            let entry = default_stream(&b).map_or(Entry::New(signing_in), Entry::Open);
                            run(b, s, peer, true, None, entry).await
                        }
                        Some(Err(e)) => debug!(%peer, error = %e, "TLS handshake failed"),
                        None => debug!(%peer, "no TLS handshake in time"),
                    }
                }
                None => serve_connection(b, sock, peer, false, None).await,
            }
        });
    }
}

/// Serve one connection whose transport is already set up (a TLS stream from the edge, a
/// socket). `advertised`: the broker address to give the client instead of the config's.
pub async fn serve_connection<S: Io>(b: Arc<Broker>, io: S, peer: SocketAddr, tls: bool, advertised: Option<(String, u16)>) {
    let entry = match default_stream(&b) {
        Some(stream) => Entry::Open(stream),
        None => {
            // Whoever did the TLS handshake gave it a time of its own: a third of the whole.
            let time = b.config.sign_in_timeout;
            let time = if tls { time * 2 / 3 } else { time };
            Entry::New(b.sign_ins.enter(peer.ip(), time))
        }
    };
    run(b, io, peer, tls, advertised, entry).await
}

/// The stream of connections that don't sign in, on a listener that has one.
fn default_stream(b: &Broker) -> Option<Arc<Stream>> {
    b.config.default_stream.as_deref().and_then(|s| b.find_stream(s))
}

/// Serve a connection another node accepted and spliced here (the fleet): it authenticated as
/// `hop.stream` with `hop.key` there, and the client was told `hop.advertised`.
pub async fn serve_spliced<S: Io>(b: Arc<Broker>, io: S, hop: Hop) {
    let Some(stream) = b.stream(&hop.stream) else {
        debug!(peer = %hop.peer, stream = hop.stream, "a spliced connection for a stream that doesn't exist");
        return;
    };
    run(b, io, hop.peer, true, hop.advertised, Entry::Spliced(stream, hop.key)).await
}

/// `f`'s answer, or `None` once a connection that's signing in is out of time or lost its place.
async fn in_time<F: Future>(signing_in: &Option<SigningIn>, f: F) -> Option<F::Output> {
    match signing_in {
        Some(s) => s.during(f).await,
        None => Some(f.await),
    }
}

/// The next `len` bytes. The peer named that length, so memory is taken as they arrive: what's
/// here already, once more, up to `len` in the end.
async fn read_frame(r: &mut (impl AsyncRead + Unpin), len: usize) -> std::io::Result<Bytes> {
    let mut r = r.take(len as u64);
    let mut buf = Vec::with_capacity(len.min(FIRST_READ));
    while buf.len() < len {
        if buf.len() == buf.capacity() {
            buf.reserve_exact(buf.len().min(len - buf.len()));
        }
        if r.read_buf(&mut buf).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(buf.into())
}

/// The largest request before a connection has signed in: Apache Kafka's default
/// `sasl.server.max.receive.size`.
pub const SIGN_IN_FRAME: usize = 512 * 1024;
const FIRST_READ: usize = 64 * 1024;

/// Returns when the client closed its connection, if it said nothing before that which nobody has read yet. (Not in the
/// first second: mostly the owner has the connection by then, and one who wants no answer may be gone already.)
async fn left(r: &mut (impl AsyncBufRead + Unpin)) {
    tokio::time::sleep(Duration::from_secs(1)).await;
    if matches!(r.fill_buf().await, Ok(more) if !more.is_empty()) {
        std::future::pending().await
    }
}

async fn run<S: Io>(b: Arc<Broker>, io: S, peer: SocketAddr, tls: bool, advertised: Option<(String, u16)>, entry: Entry) {
    let advertised = Arc::new(advertised.unwrap_or_else(|| (b.config.advertised_host.clone(), b.config.advertised_port)));
    let (r, w) = tokio::io::split(io);
    let mut reader = BufReader::with_capacity(64 * 1024, r);
    let (tx, rx) = mpsc::channel::<Out>(b.config.max_in_flight.max(1));
    let taken = Arc::new(Taken::default());
    let ends = Arc::new(Notify::new());
    // Its key was deleted, or it takes none of its answers: nothing more is read or written, whatever is on its way.
    let cut = Cut::default();
    let mut writer = tokio::spawn(write_out(BufWriter::with_capacity(64 * 1024, Counted(w, taken.clone())), rx, ends.clone(), b.config.takes_nothing_timeout, cut.clone()));
    let was_spliced = matches!(entry, Entry::Spliced(..));
    let (stream, principal, mut signing_in) = match entry {
        Entry::Open(s) => (Some(s), None, None),
        Entry::Spliced(s, key) => (Some(s), key, None),
        Entry::New(s) => (None, None, Some(s)),
    };
    let mut session = Session {
        peer,
        client_id: String::new(),
        stream,
        principal,
        mechanism: None,
        sasl: None,
        raw_sasl: false,
        handshakes: 0,
        tls,
        advertised,
        lease: None,
        pinned: was_spliced,
        opened: None,
    };
    // Resolves when the stream moves off this node: the connection then closes.
    let mut leaving: BoxFuture<'static, ()> = Box::pin(std::future::pending());
    // Resolves once this node no longer serves the stream: what's still unanswered then won't be.
    let mut over: BoxFuture<'static, ()> = Box::pin(std::future::pending());
    let mut moving = false;
    // Held by every produce whose answer isn't known yet, and by every one whose answer isn't written yet.
    let (unknown, unwritten) = (Arc::new(()), Arc::new(()));
    // Hears once the last fetch's answer is written, and nothing if it never is. (There was none yet.)
    let (none, mut fetched) = oneshot::channel();
    let _ = none.send(());
    // An answer that found no place in the queue before the stream began to move.
    let mut last = None;
    loop {
        let max = match session.stream {
            Some(_) => {
                signing_in = None;
                b.config.max_request_bytes
            }
            None => b.config.max_request_bytes.min(SIGN_IN_FRAME),
        };
        let len = tokio::select! {
            biased;
            _ = &mut leaving => {
                moving = true;
                break;
            }
            r = cut.or(in_time(&signing_in, reader.read_u32())) => match r {
                Some(Some(Ok(len))) => len as usize,
                Some(_) => break,
                None => return writer.abort(),
            },
        };
        // Raw SASL tokens can be short; Kafka request headers are at least 8 bytes.
        if len > max || len < if session.raw_sasl { 1 } else { 8 } {
            debug!(%peer, len, "rejecting frame size");
            break;
        }
        let raw = tokio::select! {
            r = cut.or(in_time(&signing_in, read_frame(&mut reader, len))) => r,
            // Half a request isn't done.
            _ = &mut leaving => {
                moving = true;
                break;
            }
        };
        let raw = match raw {
            Some(Some(Ok(raw))) => raw,
            Some(_) => break,
            None => return writer.abort(),
        };
        let mut frame = raw.clone();

        if session.raw_sasl {
            let Some(resp) = in_time(&signing_in, handlers::sasl::raw_token(&b, &mut session, &frame)).await else { return writer.abort() };
            match resp {
                Some(resp) => match cut.or(in_time(&signing_in, tx.send(Out::Raw(resp)))).await {
                    Some(Some(Ok(()))) => continue,
                    Some(_) => break,
                    None => return writer.abort(),
                },
                None => break,
            }
        }

        let api_key = i16::from_be_bytes([frame[0], frame[1]]);
        let version = i16::from_be_bytes([frame[2], frame[3]]);
        let Ok(api) = ApiKey::try_from(api_key) else {
            debug!(%peer, api_key, "unknown api key; closing");
            break;
        };
        let header = match RequestHeader::decode(&mut frame, api.request_header_version(version)) {
            Ok(h) => h,
            Err(e) => {
                debug!(%peer, error = %e, "bad request header");
                break;
            }
        };
        if let Some(c) = &header.client_id {
            session.client_id.clear();
            session.client_id.push_str(c);
        }
        let correlation_id = header.correlation_id;

        if !handlers::supported(api, version) {
            if api == ApiKey::ApiVersions {
                // Answer at v0 with what we support so the client can pick a version.
                let resp = handlers::api_versions_unsupported();
                let out = Out::Response { correlation_id, api, version: 0, body: Body::Now(resp), _until: None };
                tokio::select! {
                    r = cut.or(in_time(&signing_in, tx.reserve())) => match r {
                        Some(Some(Ok(place))) => {
                            place.send(out);
                            continue;
                        }
                        Some(_) => break,
                        None => return writer.abort(),
                    },
                    _ = &mut leaving => {
                        (moving, last) = (true, Some(out));
                        break;
                    }
                }
            }
            debug!(%peer, ?api, version, "unsupported version; closing");
            break;
        }
        let needs_stream = !matches!(api, ApiKey::ApiVersions | ApiKey::SaslHandshake | ApiKey::SaslAuthenticate);
        if session.stream.is_none() && needs_stream {
            debug!(%peer, ?api, "request before authentication; closing");
            break;
        }

        if b.fleet.is_some() && needs_stream && session.lease.is_none() {
            let stream = session.stream.clone().expect("checked above");
            let reached = if was_spliced {
                // It never moves on again: the client reconnects instead.
                match b.route_stream(&stream).await {
                    Routed::Local(lease) => Reached::Here(lease),
                    Routed::Forward(_) | Routed::Unavailable => Reached::Nowhere,
                }
            } else {
                let hop = Hop { stream: stream.id.clone(), key: session.principal.clone(), peer, advertised: Some((*session.advertised).clone()) };
                tokio::select! {
                    biased;
                    reached = b.reach_owner(&stream, hop) => reached,
                    () = left(&mut reader) => {
                        debug!(%peer, stream = %stream.id, "the client left before its stream had an owner");
                        break;
                    }
                }
            };
            match reached {
                Reached::Here(lease) => {
                    leaving = leave_when_moving(&b, &lease);
                    let ended = lease.tenure_ended();
                    over = Box::pin(async move {
                        ended.await;
                        tokio::time::sleep(LAST_ANSWERS).await;
                    });
                    session.lease = Some(lease);
                    session.pinned = true;
                }
                Reached::Owner(node, mut owner) => {
                    let _ = tx.send(Out::Detach).await;
                    drop(tx);
                    let Ok(Some(w)) = writer.await else { return };
                    let mut first = BytesMut::with_capacity(4 + raw.len() + reader.buffer().len());
                    first.put_u32(len as u32);
                    first.put_slice(&raw);
                    first.put_slice(reader.buffer());
                    let mut io = reader.into_inner().unsplit(w.into_inner().0);
                    debug!(%peer, stream = %stream.id, to = %node.id, "splicing the connection to the stream's owner");
                    // From the first byte on the connection is this owner's: when that fails it closes, and nothing is sent to another.
                    let spliced = async {
                        owner.write_all(&first).await?;
                        owner.flush().await?;
                        roll_net::both_ways::both_ways(&mut io, &mut owner).await
                    };
                    if let Err(e) = spliced.await {
                        debug!(%peer, stream = %stream.id, to = %node.id, error = %e, "a spliced connection ended with an error");
                    }
                    return;
                }
                Reached::Nowhere => {
                    debug!(%peer, stream = %stream.id, "the stream has no owner that can serve it; closing");
                    break;
                }
            }
        }

        if let Some(stream) = &session.stream
            && needs_stream
            && (session.principal.is_some() || was_spliced)
            && session.opened.as_ref().is_none_or(|(key, _)| *key != session.principal)
        {
            let key = session.principal.clone();
            let opened = b.open.add(&stream.id, key.as_deref(), &cut);
            // Deleted since it signed in, before it was recorded. Who can't be looked up is cut too, and
            // reconnects.
            if key.as_deref().is_some_and(|k| !matches!(b.credential(k), Ok(Some(_)))) {
                return writer.abort();
            }
            session.opened = Some((key, opened));
        }

        let Some(Handled { reply, throttle_ms }) = in_time(&signing_in, handlers::handle(&b, &mut session, &header, api, version, frame)).await else { return writer.abort() };
        if let Some(s) = &session.stream {
            s.usage.requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let close = matches!(reply, Reply::Last(_) | Reply::Close);
        let out = match reply {
            Reply::Now(r) | Reply::Last(r) => Out::Response { correlation_id, api, version, body: Body::Now(r), _until: None },
            Reply::Later(f) => {
                let produce = api == ApiKey::Produce;
                let until = produce.then(|| unknown.clone());
                let answer = tokio::spawn(async move {
                    let answer = f.await;
                    drop(until);
                    answer
                });
                Out::Response { correlation_id, api, version, body: Body::Later(Wanted { answer, read: api == ApiKey::ListOffsets }), _until: produce.then(|| unwritten.clone()) }
            }
            // One after the other, in the order they came. Else a client that takes no answers has many of them made.
            // (What comes after them on the connection is answered after them: a produce behind three fetches that
            // wait is stored at once, and its answer waits for all three. Kafka's clients fetch on their own one.)
            Reply::Fetch(f) => {
                let (written, next) = oneshot::channel();
                let before = std::mem::replace(&mut fetched, next);
                let answer = tokio::spawn(async move {
                    match before.await {
                        Ok(()) => f.await,
                        // The connection is over: nothing is read for nobody.
                        Err(_) => (ResponseKind::Fetch(Default::default()), None),
                    }
                });
                Out::Fetched { correlation_id, version, answer: Wanted { answer, read: true }, written }
            }
            Reply::None => continue,
            Reply::Close => Out::Close,
        };
        tokio::select! {
            r = cut.or(in_time(&signing_in, tx.reserve())) => match r {
                Some(Some(Ok(place))) => place.send(out),
                Some(_) => break,
                None => return writer.abort(),
            },
            // As many as may wait do already.
            _ = &mut leaving => {
                (moving, last) = (true, Some(out));
                break;
            }
        }
        if close {
            break;
        }
        if throttle_ms > 0 {
            // KIP-219: the response carries the throttle time; stop reading for that long.
            tokio::select! {
                _ = cut.or(tokio::time::sleep(Duration::from_millis(throttle_ms as u64))) => {}
                _ = &mut leaving => {
                    moving = true;
                    break;
                }
            }
        }
    }
    match last {
        // (Ends with the writer.)
        Some(out) => drop(tokio::spawn(async move { tx.send(out).await })),
        None => drop(tx),
    }
    // What was answered still goes out, but nobody who never signed in is waited for past their
    // time, and nobody whose key was deleted at all. When the stream moves, requests that may wait for
    // anything (a group's other members, say) hold up neither the move nor what the client has sent
    // since, which nobody reads any more: it asks the next owner. A produce is waited for as long as the
    // stream is here: a producer that isn't idempotent writes twice if it isn't answered. Once its answer
    // is known the stream's other clients don't wait long for this one to take it.
    let waited = async {
        if !moving {
            // Its client's side ended before, and the stream may move yet.
            (&mut leaving).await;
        }
        tokio::time::sleep(LEAVES_WITHIN).await;
        while Arc::strong_count(&unknown) > 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = tokio::time::timeout(WRITTEN_WITHIN, taken.all_of(&unwritten, GOODBYE)).await;
    };
    let (mut answered, mut late) = (false, false);
    tokio::select! {
        r = cut.or(in_time(&signing_in, &mut writer)) => answered = matches!(r, Some(Some(_))),
        () = &mut over => {}
        () = waited => late = Arc::strong_count(&unwritten) > 1,
    }
    // Requests in flight are answered before the lease's guard goes (a handoff waits for it).
    drop(session);
    if moving || late {
        let said = async {
            // Its client is slow, or takes nothing. It has a while more, and the stream doesn't wait for that.
            if late && !taken.all_of(&unwritten, LAST_PAUSE).await {
                return false;
            }
            ends.notify_one();
            answered || tokio::select! {
                _ = &mut writer => true,
                () = taken.nothing(LAST_PAUSE) => false,
            }
        };
        let _ = cut.or(roll_net::ends::in_order(said, reader.into_inner(), LAST_GOODBYE)).await;
    }
    if !answered {
        writer.abort();
    }
}

/// What a client takes of its answers.
#[derive(Default)]
struct Taken {
    bytes: AtomicU64,
    /// Something waits for the client to take it.
    waits: AtomicBool,
}

impl Taken {
    /// True once nothing is `unwritten` any more, or false after [`Taken::nothing`].
    async fn all_of(&self, unwritten: &Arc<()>, pause: Duration) -> bool {
        let written = async {
            while Arc::strong_count(unwritten) > 1 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::select! {
            biased;
            () = written => true,
            () = self.nothing(pause) => false,
        }
    }

    /// Resolves once something has waited for the client for so long as `pause`, and it took nothing at all meanwhile.
    async fn nothing(&self, pause: Duration) {
        let (mut had, mut since) = (self.bytes.load(Relaxed), tokio::time::Instant::now());
        while since.elapsed() < pause {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let has = self.bytes.load(Relaxed);
            if has != had || !self.waits.load(Relaxed) {
                (had, since) = (has, tokio::time::Instant::now());
            }
        }
    }
}

struct Counted<W>(W, Arc<Taken>);

impl<W: AsyncWrite + Unpin> AsyncWrite for Counted<W> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<std::io::Result<usize>> {
        let r = Pin::new(&mut self.0).poll_write(cx, b);
        self.1.waits.store(r.is_pending(), Relaxed);
        if let Poll::Ready(Ok(n)) = &r {
            self.1.bytes.fetch_add(*n as u64, Relaxed);
        }
        r
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let r = Pin::new(&mut self.0).poll_flush(cx);
        self.1.waits.store(r.is_pending(), Relaxed);
        r
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let r = Pin::new(&mut self.0).poll_shutdown(cx);
        self.1.waits.store(r.is_pending(), Relaxed);
        r
    }
}

/// So long a stream that moves waits for a client to take the answers of its produces,
const WRITTEN_WITHIN: Duration = Duration::from_secs(5);
/// and only so long if it takes nothing at all.
const GOODBYE: Duration = Duration::from_secs(1);
/// And so long it may still take some of them after that (or until this node is gone: one that stops gives its clients some 10 s),
const LAST_GOODBYE: Duration = Duration::from_secs(30);
/// with pauses as long as this. (Through a node that passes the connection on, what a client takes shows here a MB or two at a time: of one
/// that reads 0.3 MB/s, every five seconds. The socket's count of what isn't acknowledged says no more.)
const LAST_PAUSE: Duration = Duration::from_secs(10);

/// How long a connection stays for its answers when its stream moves to another node. (Longer for a
/// produce.)
const LEAVES_WITHIN: Duration = Duration::from_secs(2);

/// How long requests have to say that the stream moved, once it has.
const LAST_ANSWERS: Duration = Duration::from_millis(200);

/// Resolves when the connection should close because its stream is leaving this node: at once
/// if the lease is lost, or at a random moment within a short spread on a handoff, so the
/// stream's clients don't all reconnect at the same instant. The owner keeps serving meanwhile.
fn leave_when_moving(b: &Arc<Broker>, lease: &Lease) -> BoxFuture<'static, ()> {
    let ending = lease.guard.ending();
    let ended = lease.tenure_ended();
    let cluster = b.fleet().cluster.clone();
    let key = lease.guard.key().to_string();
    Box::pin(async move {
        tokio::select! {
            _ = ending => {}
            // Fenced, or given up: no point in waiting.
            _ = ended => return,
        }
        if cluster.owns(&key) {
            let spread = (cluster.config().handoff_timeout / 4).min(Duration::from_secs(1));
            let r = u16::from_be_bytes(crate::ids::random_bytes::<2>()) as f64 / u16::MAX as f64;
            tokio::time::sleep(spread.mul_f64(r)).await;
        }
    })
}

/// Writes what comes, until there is no more or it `ends`, and then the connection's own end. The writer comes back after [`Out::Detach`].
async fn write_out<W: AsyncWrite + Unpin>(mut w: BufWriter<W>, rx: mpsc::Receiver<Out>, ends: Arc<Notify>, stalled: Duration, cut: Cut) -> Option<BufWriter<W>> {
    let detached = tokio::select! {
        biased;
        () = ends.notified() => false,
        detached = write_loop(&mut w, rx, stalled, &cut) => detached,
    };
    if detached {
        return Some(w);
    }
    let _ = w.shutdown().await;
    None
}

/// Write it all. If the client takes nothing for so long as `stalled`, the connection is cut.
async fn takes<W: AsyncWrite + Unpin>(w: &mut BufWriter<W>, buf: &[u8], stalled: Duration, cut: &Cut) -> bool {
    for part in buf.chunks(64 * 1024) {
        match tokio::time::timeout(stalled, w.write_all(part)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return false,
            Err(_) => {
                cut.now();
                return false;
            }
        }
    }
    let flushed = tokio::time::timeout(stalled, w.flush()).await;
    if flushed.is_err() {
        cut.now();
    }
    matches!(flushed, Ok(Ok(())))
}

/// Whether the connection goes on elsewhere.
async fn write_loop<W: AsyncWrite + Unpin>(w: &mut BufWriter<W>, mut rx: mpsc::Receiver<Out>, stalled: Duration, cut: &Cut) -> bool {
    // Of a produce, and of a fetch, whose answer is encoded and not written yet.
    let mut has = None;
    let mut fetched: Option<(Option<Room>, oneshot::Sender<()>)> = None;
    let mut buf = BytesMut::with_capacity(64 * 1024);
    let mut detach = false;
    while let Some(out) = rx.recv().await {
        match out {
            Out::Close => break,
            Out::Detach => {
                detach = true;
                break;
            }
            Out::Raw(data) => {
                buf.put_u32(data.len() as u32);
                buf.put_slice(&data);
            }
            Out::Fetched { correlation_id, version, mut answer, written } => {
                // What's ready doesn't wait for what isn't.
                if !answer.answer.is_finished() && !buf.is_empty() {
                    if !takes(w, &buf, stalled, cut).await {
                        return false;
                    }
                    buf.clear();
                    has = None;
                }
                let (resp, mut room) = match (&mut answer.answer).await {
                    Ok(r) => r,
                    Err(e) => {
                        warn!(error = %e, "a fetch failed");
                        break;
                    }
                };
                // (There twice until it's encoded.)
                let size = room.as_ref().map_or(0, |r| r.size());
                if let Some(r) = &mut room {
                    r.holds(2 * size);
                }
                let partitions = match &resp {
                    ResponseKind::Fetch(r) => r.responses.iter().map(|t| t.partitions.len() + 1).sum(),
                    _ => 0,
                };
                buf.reserve(size + 4096 + 128 * partitions);
                if let Err(e) = encode_response(&mut buf, correlation_id, ApiKey::Fetch, version, &resp) {
                    warn!(error = %e, version, "encoding a fetch's answer");
                    break;
                }
                drop(resp);
                if let Some(r) = &mut room {
                    r.holds(size);
                }
                fetched = Some((room, written));
            }
            Out::Response { correlation_id, api, version, body, _until } => {
                let resp = match body {
                    Body::Now(r) => r,
                    Body::Later(mut h) => {
                        // What's ready doesn't wait for what isn't.
                        if !h.answer.is_finished() && !buf.is_empty() {
                            if !takes(w, &buf, stalled, cut).await {
                                return false;
                            }
                            buf.clear();
                            has = None;
                        }
                        match (&mut h.answer).await {
                            Ok(r) => r,
                            Err(e) => {
                                warn!(error = %e, ?api, "request handler failed");
                                break;
                            }
                        }
                    }
                };
                has = _until.or(has);
                if let Err(e) = encode_response(&mut buf, correlation_id, api, version, &resp) {
                    warn!(error = %e, ?api, version, "encoding response");
                    break;
                }
            }
        }
        // Coalesce pipelined responses into one write.
        if rx.is_empty() || buf.len() > 1 << 20 || fetched.is_some() {
            if !takes(w, &buf, stalled, cut).await {
                return false;
            }
            buf.clear();
            // (A large answer's memory isn't the connection's for good.)
            if buf.capacity() > 2 << 20 {
                buf = BytesMut::with_capacity(64 * 1024);
            }
            has = None;
            if let Some((hold, written)) = fetched.take() {
                drop(hold);
                let _ = written.send(());
            }
        }
    }
    if !takes(w, &buf, stalled, cut).await {
        return false;
    }
    detach
}

/// Append one framed response. On failure nothing is appended, so a bad response can never
/// leave a torn frame on the wire.
pub fn encode_response(buf: &mut BytesMut, correlation_id: i32, api: ApiKey, version: i16, resp: &ResponseKind) -> anyhow::Result<()> {
    let start = buf.len();
    let result = (|| {
        buf.put_u32(0);
        let mut header = ResponseHeader::default();
        header.correlation_id = correlation_id;
        header.encode(buf, api.response_header_version(version))?;
        resp.encode(buf, version)
    })();
    if let Err(e) = result {
        buf.truncate(start);
        return Err(e);
    }
    let len = (buf.len() - start - 4) as u32;
    buf[start..start + 4].copy_from_slice(&len.to_be_bytes());
    Ok(())
}
