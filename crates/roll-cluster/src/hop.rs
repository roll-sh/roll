//! A client's connection that this node passes on to the owner of what it's for (`roll_edge::splice`): the
//! products open the hop, and this is what they share around it. Forwarded requests go by the same (`forward.rs`).
//!
//! A machine that dies says nothing. What was on its way to it the kernel sends again for a quarter of an hour, and a
//! connection on which nobody says anything stays for good. The cluster knows sooner: the node's heartbeats stop, and
//! its leases run out. So a stream to another node ends once that is so and the node doesn't answer either
//! ([`Cluster::attach`]), and with it the client's, which comes back and reaches the next owner. (A node that left in
//! order is no member any more, and still carries what it has until it ends.)

use crate::cluster::{Cluster, Inner, Stay};
use axum::body::{Body, HttpBody};
use axum::response::Response;
use bytes::{Bytes, BytesMut};
use hyper::body::{Frame, SizeHint};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::pin::{Pin, pin};
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use tokio::sync::watch;

/// The nodes that streams of this one's go to, each looked after once for all of them, for as long as there are any.
/// The value: it is gone.
#[derive(Default)]
pub(crate) struct Looked(Mutex<HashMap<String, Weak<watch::Sender<bool>>>>);

/// How long a node that isn't among the members may take to answer.
const ANSWERS_WITHIN: Duration = Duration::from_secs(2);

impl Inner {
    /// Whether anything at `url` answers a request, whatever it says.
    async fn answers(&self, url: &str) -> bool {
        self.http.get(format!("{}/healthz", url.trim_end_matches('/'))).timeout(ANSWERS_WITHIN).send().await.is_ok()
    }

    /// Hears when the node at `url` is gone: it has been missing among the members, and hasn't answered, for so long that
    /// its leases ran out.
    fn look_after(self: &Arc<Self>, url: &str) -> Arc<watch::Sender<bool>> {
        let mut all = self.looked.0.lock();
        if let Some(tell) = all.get(url).and_then(Weak::upgrade).filter(|tell| !*tell.borrow()) {
            return tell;
        }
        let tell = Arc::new(watch::Sender::new(false));
        all.insert(url.to_string(), Arc::downgrade(&tell));
        drop(all);
        let (inner, its, url) = (Arc::downgrade(self), Arc::downgrade(&tell), url.to_string());
        let (every, long) = (self.cfg.heartbeat, self.cfg.lease_ttl.saturating_sub(self.cfg.node_ttl));
        tokio::spawn(async move {
            // Since when, and how many questions it left unanswered.
            let mut missing: Option<(Instant, u32)> = None;
            loop {
                tokio::time::sleep(every).await;
                // (Neither is kept by this.)
                let Some(inner) = inner.upgrade() else { return };
                let Some(tell) = its.upgrade() else { break };
                let asked = Instant::now();
                // (It may be back among them by the time that a question has gone unanswered.)
                if inner.has_member(&url) || inner.answers(&url).await || inner.has_member(&url) {
                    missing = None;
                    continue;
                }
                let (since, questions) = missing.get_or_insert((asked, 0));
                *questions += 1;
                // One question alone may have met a machine that was busy for a moment.
                if *questions > 1 && since.elapsed() >= long {
                    tracing::info!(node = url, connections = tell.receiver_count(), "a node is gone: the connections passed on to it end");
                    tell.send_replace(true);
                    break;
                }
            }
            let Some(inner) = inner.upgrade() else { return };
            let mut all = inner.looked.0.lock();
            // (There may be another by now.)
            if all.get(&url).is_some_and(|w| w.ptr_eq(&its)) {
                all.remove(&url);
            }
        });
        tell
    }
}

/// A request that is answered sooner than this needs nobody to look after the node that answers it.
const SOON: Duration = Duration::from_secs(2);

impl Inner {
    /// Returns once the node at `url` is gone, as [`Cluster::attach`] says it. It isn't looked after at first: most of what
    /// is asked of a node is over by then.
    pub(crate) fn gone(self: &Arc<Self>, url: &str) -> impl Future<Output = ()> + Send + 'static {
        let (inner, url) = (Arc::downgrade(self), url.to_string());
        async move {
            tokio::time::sleep(SOON).await;
            let Some(node) = inner.upgrade().map(|inner| inner.look_after(&url)) else { return std::future::pending().await };
            let mut hears = node.subscribe();
            let _ = hears.wait_for(|gone| *gone).await;
        }
    }

    pub(crate) fn attach<S>(self: &Arc<Self>, url: &str, io: S) -> Attached<S> {
        let node = self.look_after(url);
        let mut hears = node.subscribe();
        let gone = Box::pin(async move { _ = hears.wait_for(|gone| *gone).await });
        Attached { io, node, gone }
    }
}

impl Cluster {
    /// `io`, a stream to the node at `url`: it fails once that node is gone, whatever is on its way. That is when it has been no
    /// member and hasn't answered for about a lease.
    pub fn attach<S>(&self, url: &str, io: S) -> Attached<S> {
        self.inner.attach(url, io)
    }
}

/// See [`Cluster::attach`].
pub struct Attached<S> {
    io: S,
    /// Looked after as long as somebody has this.
    node: Arc<watch::Sender<bool>>,
    gone: Pin<Box<dyn Future<Output = ()> + Send>>,
}

/// An answer from another node: it fails once that node is gone, or whoever reads it would wait for more of it for good.
struct Answer {
    body: Body,
    gone: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

/// `body`, an [`Answer`] of a node about which `gone` returns when it is.
pub(crate) fn answer(body: Body, gone: impl Future<Output = ()> + Send + 'static) -> Body {
    Body::new(Answer { body, gone: Some(Box::pin(gone)) })
}

impl HttpBody for Answer {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        match Pin::new(&mut self.body).poll_frame(cx) {
            Poll::Pending if self.gone.as_mut().is_none_or(|gone| gone.as_mut().poll(cx).is_ready()) => {
                self.gone = None;
                Poll::Ready(Some(Err(axum::Error::new(lost()))))
            }
            r => r,
        }
    }
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Stay {
    /// `resp`, for which this is kept until the last of it is handed over to be sent (some MB may still be on their way) or it's dropped.
    /// A node that drains waits for it no longer than a handoff may take (`handoff_timeout`, from the drain's start), so an answer that
    /// doesn't end by itself (an event stream) holds the node for that long.
    pub fn until_sent(self, resp: Response) -> Response {
        if resp.body().is_end_stream() {
            return resp;
        }
        resp.map(|body| Body::new(Sending { body, stay: Some(self) }))
    }
}

struct Sending {
    body: Body,
    stay: Option<Stay>,
}

impl HttpBody for Sending {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let r = Pin::new(&mut self.body).poll_frame(cx);
        if matches!(r, Poll::Ready(None)) {
            self.stay = None;
        }
        r
    }
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

fn lost() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "the node this was passed on to is gone")
}

impl<S: AsyncRead + Unpin> AsyncRead for Attached<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        // (What came before that is still read. Once it was ready, the future isn't asked again.)
        match Pin::new(&mut self.io).poll_read(cx, out) {
            Poll::Pending if *self.node.borrow() || self.gone.as_mut().poll(cx).is_ready() => Poll::Ready(Err(lost())),
            r => r,
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Attached<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        // (Whoever waits here for room hears of it by reading: both are done by one task.)
        if *self.node.borrow() {
            return Poll::Ready(Err(lost()));
        }
        Pin::new(&mut self.io).poll_write(cx, b)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// So long nobody asks whether the client is still there: mostly the owner has the connection by then.
const AT_FIRST: Duration = Duration::from_secs(1);
/// So much of what a client goes on to say is kept for the owner. (More of it stays where it is, and then nobody hears it leave.)
const AHEAD: usize = 16 << 10;

/// `looks` for an owner, unless the client leaves before: `None`. What the client said meanwhile is added to `read`,
/// which the owner gets first.
pub async fn while_client_is_there<T>(client: &mut (impl AsyncRead + Unpin), read: &mut BytesMut, looks: impl Future<Output = T>) -> Option<T> {
    let most = read.len() + AHEAD;
    let left = async {
        tokio::time::sleep(AT_FIRST).await;
        while read.len() < most {
            // (Nothing is lost if this isn't waited for to the end.)
            match (&mut *client).take((most - read.len()) as u64).read_buf(read).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
        std::future::pending().await
    };
    let looks = pin!(looks);
    tokio::select! {
        biased;
        found = looks => Some(found),
        () = left => None,
    }
}
