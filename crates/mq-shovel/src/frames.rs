//! What another broker sends over a link, frame by frame: each is here as a whole, and known to be one that a link takes,
//! before lapin reads it. A link takes messages as large as this broker's own clients may send, as many as it asked for, and
//! reads on when there's room for more ([`crate::share`]).

use crate::share::{self, DELIVERY, Share};
use async_rs::traits::Reactor;
use async_rs::util::RuntimeParts;
use async_rs::{Runtime, Tokio};
use futures_util::Stream;
use futures_util::io::{AsyncRead, AsyncWrite};
use lapin::tcp::{AMQPUriTcpExt, AsyncTcpStream, TLSConfig};
use lapin::uri::AMQPUri;
use lapin::{Connection, ConnectionProperties, ErrorKind};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::future::Future;
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// A frame's kind, channel and length, and the byte after it.
const AROUND: usize = 8;
const FRAME_END: u8 = 0xce;
const HEARTBEAT: [u8; AROUND] = [8, 0, 0, 0, 0, 0, 0, FRAME_END];
/// How deep tables may be in each other, as in what clients send.
const DEPTH: usize = 64;
/// What the tables of one frame may take here, and about what an entry of a table and an element of an array do, their texts aside.
const TABLES: usize = 4 << 20;
const ENTRY: usize = 160;
const ELEMENT: usize = 80;
/// A text's own place.
const TEXT: usize = 16;

/// How long the other broker has to answer a link that leaves, and how long it may take until there's a connection.
const LEAVING: Duration = Duration::from_secs(30);
const REACHING: Duration = Duration::from_secs(30);

/// Between a link and what it reads.
pub struct Flow {
    state: Mutex<State>,
    /// The largest message.
    message: u64,
    /// A message is held.
    held: Notify,
}

#[derive(Default)]
struct State {
    /// Deliveries that aren't settled, and how many there may be (`None`: any number).
    open: u32,
    most: Option<u32>,
    settles: bool,
    /// The link waits for the broker's answer to its consumer.
    asking: bool,
    /// The deliveries that are here as a whole and aren't settled, by their tags, and which of them the link hasn't taken yet.
    has: share::Held,
    waiting: VecDeque<u64>,
    held: Option<Held>,
    /// The other broker doesn't speak as brokers do.
    broken: Option<String>,
    reader: Option<Waker>,
    /// When the link left: nobody takes messages any more.
    left: Option<Instant>,
    /// While nothing is read the connection isn't dead.
    beat: bool,
}

/// A message that a link doesn't take. What came before it is taken, and with acknowledgements it stays where it is.
#[derive(Clone, Debug, PartialEq)]
pub enum Held {
    /// Of so many bytes.
    TooLarge(u64),
    /// Its headers.
    Headers(&'static str),
}

impl State {
    /// Whether nothing more is read for now. (Who doesn't acknowledge has lost whatever is read and not taken. Else it's skipped, so
    /// that the answers behind it are heard.)
    fn stands(&self) -> bool {
        self.left.is_none()
            && match self.held {
                Some(_) => !self.settles,
                // (Whoever asks settles nothing until it's answered.)
                None => self.has.is_full() && !(self.asking && self.waiting.is_empty()),
            }
    }

    /// Whether a delivery is of no use to the link.
    fn skips(&self) -> bool {
        self.held.is_some() || self.left.is_some()
    }

    /// Another delivery that is to be settled.
    fn one_more(&mut self) -> Result<(), String> {
        if self.settles {
            self.open = self.open.saturating_add(1);
        }
        match self.most {
            Some(most) if self.open > most => Err("many more messages than the link asked for".into()),
            _ => Ok(()),
        }
    }

    fn wake(&mut self) {
        if let Some(w) = self.reader.take() {
            w.wake();
        }
    }
}

impl Flow {
    fn new(message: u64) -> Arc<Flow> {
        let flow = Arc::new(Flow { state: Mutex::default(), message, held: Notify::new() });
        let weak = Arc::downgrade(&flow);
        tokio::spawn(beats(weak));
        flow
    }

    /// A consumer is about to ask for deliveries: `prefetch` of them at a time beside those that are still open, 0 for any number.
    pub fn asks(&self, prefetch: u32, settles: bool) {
        let mut s = self.state.lock();
        s.settles = settles;
        s.asking = true;
        s.most = (settles && prefetch > 0).then(|| s.open.saturating_add(prefetch.saturating_mul(2)));
        s.wake();
    }

    /// The one with this tag is about to be settled.
    pub fn settles(&self, tag: u64) {
        let mut s = self.state.lock();
        s.open = s.open.saturating_sub(1);
        s.has.remove(tag);
        s.wake();
    }

    /// The link has taken the next delivery.
    pub fn taken(&self) {
        let mut s = self.state.lock();
        if let Some(tag) = s.waiting.pop_front()
            && !s.settles
        {
            s.has.remove(tag);
        }
        s.wake();
    }

    /// All of a delivery is here.
    fn is_whole(&self, tag: u64, share: Share) {
        let mut s = self.state.lock();
        if s.left.is_none() {
            s.has.add(tag, share);
            s.waiting.push_back(tag);
        }
    }

    /// The consumer has ended: nothing of it is left to be taken.
    pub fn drained(&self) {
        let mut s = self.state.lock();
        for tag in std::mem::take(&mut s.waiting) {
            s.has.remove(tag);
        }
        s.wake();
    }

    /// The link takes nothing more. What still comes is skipped, so that the other broker's answer to its goodbye is heard.
    pub fn leaves(&self) {
        let mut s = self.state.lock();
        s.left.get_or_insert_with(Instant::now);
        s.waiting.clear();
        s.has = share::Held::default();
        s.wake();
    }

    /// The message that a link doesn't take, once all before it are taken.
    pub fn held(&self) -> Option<Held> {
        let s = self.state.lock();
        s.held.clone().filter(|_| s.waiting.is_empty())
    }

    /// Resolves when there may be one.
    pub async fn holds(&self) {
        self.held.notified().await
    }

    pub fn broken(&self) -> Option<String> {
        self.state.lock().broken.clone()
    }

    pub fn message(&self) -> u64 {
        self.message
    }
}

async fn beats(flow: Weak<Flow>) {
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let Some(flow) = flow.upgrade() else { return };
        let mut s = flow.state.lock();
        if s.left.is_some_and(|at| at.elapsed() >= LEAVING) {
            s.broken.get_or_insert_with(|| "the other broker didn't close the connection".into());
            s.wake();
        } else if s.stands() && s.reader.is_some() {
            s.beat = true;
            s.wake();
        }
    }
}

/// A link's hold on what it reads. Without it nobody takes messages, and the connection comes to its end.
pub struct Link(Arc<Flow>);

impl Deref for Link {
    type Target = Flow;
    fn deref(&self) -> &Flow {
        &self.0
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.leaves();
    }
}

/// Connect with lapin. `message`: the largest message a link takes.
pub async fn connect(uri: AMQPUri, props: ConnectionProperties, message: u64, frame: u32) -> lapin::Result<(Connection, Link)> {
    let flow = Link(Flow::new(message));
    let tokio = Tokio::current();
    let runtime = Runtime::new(RuntimeParts::new(tokio.clone(), Streams(tokio.clone())));
    let (its, limit, tokio) = (flow.0.clone(), tokio.clone(), Runtime::new(tokio));
    // (lapin calls it on a thread of its own.)
    let stream = async move |uri: AMQPUri, _: Runtime<RuntimeParts<Tokio, Streams>>| {
        let tcp = tokio::select! {
            tcp = AMQPUriTcpExt::connect_with_config_async(&uri, TLSConfig::default(), &tokio) => tcp,
            _ = limit.sleep(REACHING) => Err(io::ErrorKind::TimedOut.into()),
        };
        let tcp = tcp.map_err(|e| lapin::Error::from(ErrorKind::IOError(Arc::new(e))))?;
        Ok(AsyncTcpStream::Plain(Frames::new(Box::new(tcp), its.clone(), frame as usize)))
    };
    let conn = Connection::connector(uri, runtime, stream, props).await?;
    Ok((conn, flow))
}

trait Socket: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Socket for T {}

/// tokio's reactor, but for the streams lapin reads. (It gets each from [`connect`]'s closure.)
#[derive(Clone, Debug)]
struct Streams(Tokio);

fn elsewhere() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "a link's connections are made elsewhere")
}

impl Reactor for Streams {
    type TcpStream = Frames;
    type Sleep = <Tokio as Reactor>::Sleep;

    fn register<H: Read + Write + Send + 'static>(&self, _: H) -> io::Result<impl AsyncRead + AsyncWrite + Send + Unpin + 'static> {
        Err::<Frames, _>(elsewhere())
    }

    fn sleep(&self, dur: Duration) -> Self::Sleep {
        self.0.sleep(dur)
    }

    fn interval(&self, dur: Duration) -> impl Stream<Item = Instant> + Send + 'static {
        self.0.interval(dur)
    }

    fn tcp_connect_addr(&self, _: SocketAddr) -> impl Future<Output = io::Result<Self::TcpStream>> + Send + 'static {
        std::future::ready(Err(elsewhere()))
    }
}

/// A connection whose reading end gives whole frames.
pub struct Frames {
    socket: Box<dyn Socket>,
    flow: Arc<Flow>,
    /// The largest frame, without what is around it.
    frame: usize,
    /// What came, from `at` to `end`.
    buf: Box<[u8]>,
    at: usize,
    end: usize,
    /// Whole frames that were looked at, of which `given` bytes were given on.
    out: Vec<u8>,
    given: usize,
    /// The delivery that is under way, and its channel. (A link consumes on one.)
    content: Option<(u16, Content)>,
}

/// What of a delivery is still to come.
enum Content {
    /// Its message's header. The delivery itself waits for that.
    Header(Vec<u8>),
    /// So many bytes of its body.
    Body { left: u64, tag: u64, share: Share },
    /// The same of one that is skipped.
    Skipped(Option<u64>),
}

impl Frames {
    fn new(socket: Box<dyn Socket>, flow: Arc<Flow>, frame: usize) -> Frames {
        Frames { socket, flow, frame, buf: vec![0; 2 * (frame + AROUND)].into(), at: 0, end: 0, out: vec![], given: 0, content: None }
    }

    /// Look at the frames that are here as a whole now.
    fn look(&mut self) -> Result<(), String> {
        loop {
            let rest = &self.buf[self.at..self.end];
            if rest.first() == Some(&b'A') {
                // A broker that speaks another version says which, and closes.
                if rest.len() < AROUND {
                    return Ok(());
                }
                self.out.extend_from_slice(&rest[..AROUND]);
                self.at += AROUND;
                continue;
            }
            let Some((kind, channel, size)) = rest.first_chunk::<7>().map(|h| (h[0], u16::from_be_bytes([h[1], h[2]]), u32::from_be_bytes([h[3], h[4], h[5], h[6]]) as usize)) else { return Ok(()) };
            if size > self.frame {
                return Err(format!("a frame of {size} bytes, more than the {} agreed on", self.frame));
            }
            let Some(whole) = rest.get(7..size + AROUND) else { return Ok(()) };
            let (payload, end) = whole.split_at(size);
            if end != [FRAME_END] {
                return Err("a frame without its end".into());
            }
            let all = &rest[..size + AROUND];
            frame(&self.flow, &mut self.content, kind, channel, payload, all, &mut self.out)?;
            self.at += size + AROUND;
        }
    }
}

impl AsyncRead for Frames {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut [u8]) -> Poll<io::Result<usize>> {
        let me = &mut *self;
        if out.is_empty() {
            return Poll::Ready(Ok(0));
        }
        loop {
            if me.given < me.out.len() {
                let n = out.len().min(me.out.len() - me.given);
                out[..n].copy_from_slice(&me.out[me.given..me.given + n]);
                me.given += n;
                return Poll::Ready(Ok(n));
            }
            me.out.clear();
            me.given = 0;
            {
                let mut s = me.flow.state.lock();
                if let Some(e) = &s.broken {
                    return Poll::Ready(Err(io::Error::new(io::ErrorKind::InvalidData, e.clone())));
                }
                s.reader = Some(cx.waker().clone());
                if s.stands() {
                    if std::mem::take(&mut s.beat) && out.len() >= AROUND {
                        out[..AROUND].copy_from_slice(&HEARTBEAT);
                        return Poll::Ready(Ok(AROUND));
                    }
                    return Poll::Pending;
                }
            }
            // (A whole frame fits behind any beginning of one.)
            me.buf.copy_within(me.at..me.end, 0);
            (me.end, me.at) = (me.end - me.at, 0);
            match Pin::new(&mut me.socket).poll_read(cx, &mut me.buf[me.end..]) {
                Poll::Ready(Ok(n)) if n > 0 => me.end += n,
                other => return other,
            }
            if let Err(e) = me.look() {
                me.flow.state.lock().broken = Some(format!("the other broker sent {e}"));
            }
        }
    }
}

impl AsyncWrite for Frames {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.socket).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_close(cx)
    }
}

const DELIVER: (u16, u16) = (60, 60);

/// What a broker says to a link, by class and method. A link publishes nothing as mandatory and doesn't get messages one by one,
/// so `basic.return` and `basic.get-ok` aren't among them.
const SAID: &[(u16, &[u16])] = &[
    // start, secure, tune, open-ok, close, close-ok, blocked, unblocked, update-secret-ok
    (10, &[10, 20, 30, 41, 50, 51, 60, 61, 71]),
    // open-ok, flow, flow-ok, close, close-ok
    (20, &[11, 20, 21, 40, 41]),
    (30, &[11]),
    // declare-ok, delete-ok, bind-ok, unbind-ok
    (40, &[11, 21, 31, 51]),
    // declare-ok, bind-ok, purge-ok, delete-ok, unbind-ok
    (50, &[11, 21, 31, 41, 51]),
    // qos-ok, consume-ok, cancel, cancel-ok, deliver, ack, recover-ok, nack
    (60, &[11, 21, 30, 31, 60, 80, 111, 120]),
    // select-ok
    (85, &[11]),
    // select-ok, commit-ok, rollback-ok
    (90, &[11, 21, 31]),
];

/// One whole frame, `all` of it, whose payload is `p`: it goes `out`, or it's skipped.
fn frame(flow: &Flow, content: &mut Option<(u16, Content)>, kind: u8, channel: u16, p: &[u8], all: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
    match kind {
        1 => {
            let Some(id) = p.first_chunk::<4>().map(|b| (u16::from_be_bytes([b[0], b[1]]), u16::from_be_bytes([b[2], b[3]]))) else { return Err("a method without a name".into()) };
            if !SAID.iter().any(|(class, methods)| *class == id.0 && methods.contains(&id.1)) {
                return Err(format!("method {}.{}, which isn't for a link", id.0, id.1));
            }
            match id {
                // (The version, then the broker's properties: the only table in a method that a broker says.)
                (10, 10) => match table(p.get(6..).unwrap_or_default())? {
                    Ok(_) => {}
                    Err(what) => return Err(format!("properties of its own that are {what}")),
                },
                DELIVER => {
                    if all.len() > DELIVERY {
                        return Err(format!("a delivery of {} bytes before its message", all.len()));
                    }
                    let mut s = flow.state.lock();
                    let next = if s.skips() { Content::Skipped(None) } else { Content::Header(all.to_vec()) };
                    s.one_more()?;
                    if content.replace((channel, next)).is_some() {
                        return Err("a delivery before the last one was whole".into());
                    }
                    return Ok(());
                }
                (60, 21) => flow.state.lock().asking = false,
                (20, 40 | 41) => _ = content.take_if(|(c, _)| *c == channel),
                _ => {}
            }
        }
        2 => {
            let Some(size) = p.get(4..12).map(|b| u64::from_be_bytes(b.try_into().expect("8 bytes"))) else { return Err("a message's header without its size".into()) };
            let next = match content.take_if(|(c, _)| *c == channel).map(|(_, c)| c) {
                Some(Content::Header(delivery)) => {
                    let taken = if size > flow.message { Err(Held::TooLarge(size)) } else { properties(&p[12..])?.map_err(Held::Headers) };
                    let mut s = flow.state.lock();
                    match taken {
                        _ if s.left.is_some() => Content::Skipped(Some(size)),
                        Ok(takes) => {
                            let tag = tag(&delivery)?;
                            out.extend(delivery);
                            Content::Body { left: size, tag, share: Share::new(takes + p.len() + size as usize) }
                        }
                        Err(held) => {
                            s.held.get_or_insert(held);
                            flow.held.notify_one();
                            Content::Skipped(Some(size))
                        }
                    }
                }
                Some(Content::Skipped(None)) => Content::Skipped(Some(size)),
                _ => return Err("a message's header without a delivery".into()),
            };
            let skipped = matches!(next, Content::Skipped(_));
            if size > 0 {
                *content = Some((channel, next));
            } else if let Content::Body { tag, share, .. } = next {
                flow.is_whole(tag, share);
            }
            if skipped {
                return Ok(());
            }
        }
        3 => {
            let Some((_, Content::Body { left, .. } | Content::Skipped(Some(left)))) = content.as_mut().filter(|(c, _)| *c == channel) else { return Err("a message's body without its header".into()) };
            *left = left.checked_sub(p.len() as u64).ok_or("a message longer than its header says")?;
            let ends = *left == 0;
            let skipped = matches!(content, Some((_, Content::Skipped(_))));
            if ends && let Some((_, Content::Body { tag, share, .. })) = content.take() {
                flow.is_whole(tag, share);
            }
            if skipped {
                return Ok(());
            }
        }
        8 => {}
        _ => return Err(format!("a frame of kind {kind}")),
    }
    out.extend_from_slice(all);
    Ok(())
}

/// The tag of a delivery, a whole frame: it's behind the consumer's name.
fn tag(delivery: &[u8]) -> Result<u64, String> {
    let at = 12 + delivery.get(11).map_or(0, |n| *n as usize);
    delivery.get(at..at + 8).map(|b| u64::from_be_bytes(b.try_into().expect("8 bytes"))).ok_or("a delivery without its tag".into())
}

/// What a table takes here, or why it isn't taken.
type Takes = Result<usize, &'static str>;

/// A message's properties: what their headers take. The other properties have a length of 255 at most.
fn properties(p: &[u8]) -> Result<Takes, String> {
    const CUT: &str = "properties that end too early";
    let flags = p.first_chunk::<2>().map(|b| u16::from_be_bytes(*b)).ok_or(CUT)?;
    let mut p = &p[2..];
    // Its content type and encoding come before them.
    for bit in [15, 14] {
        if flags & 1 << bit != 0 {
            let n = *p.first().ok_or(CUT)? as usize;
            p = p.get(1 + n..).ok_or(CUT)?;
        }
    }
    if flags & 1 << 13 != 0 { table(p) } else { Ok(Ok(0)) }
}

/// About what the table at the front of `b` takes here. Its form is what lapin reads.
fn table(b: &[u8]) -> Result<Takes, String> {
    let cut = || "a table that ends too early".to_string();
    let length = |at: usize| b.get(at..at + 4).map(|n| u32::from_be_bytes(n.try_into().expect("4 bytes")) as usize).ok_or_else(cut);
    let end = 4 + length(0)?;
    if end > b.len() {
        return Err(cut());
    }
    // Where each that is begun ends, and whether it has names.
    let (mut begun, mut at, mut takes) = (vec![(end, true)], 4, 0);
    while let Some(&(end, named)) = begun.last() {
        if at == end {
            begun.pop();
            continue;
        }
        takes += ELEMENT;
        if named {
            let n = b[at] as usize;
            at += 1 + n;
            takes += ENTRY - ELEMENT + n;
        }
        if at >= end {
            return Err(cut());
        }
        let kind = b[at];
        at += 1;
        at += match kind {
            b'V' => 0,
            b't' | b'b' | b'B' => 1,
            b's' | b'U' | b'u' => 2,
            b'I' | b'i' | b'f' => 4,
            b'D' => 5,
            b'L' | b'l' | b'd' | b'T' => 8,
            b'S' | b'x' => {
                let n = length(at)?;
                takes += TEXT + n;
                4 + n
            }
            b'F' | b'A' => {
                let inner = at + 4 + length(at)?;
                if inner > end {
                    return Err(cut());
                }
                if begun.len() > DEPTH {
                    return Ok(Err("nested too deeply"));
                }
                begun.push((inner, kind == b'F'));
                4
            }
            _ => return Err(format!("a value of type {:?}", kind as char)),
        };
        if at > end && !matches!(kind, b'F' | b'A') {
            return Err(cut());
        }
        if takes > TABLES {
            return Ok(Err("of too many values"));
        }
    }
    Ok(Ok(takes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::AsyncReadExt;
    use lapin::types::parsing::parse_field_table;

    /// What a broker sent, `step` bytes at a time.
    struct Sent(bytes::Bytes, usize);

    impl AsyncRead for Sent {
        fn poll_read(mut self: Pin<&mut Self>, _: &mut Context<'_>, out: &mut [u8]) -> Poll<io::Result<usize>> {
            let n = out.len().min(self.1).min(self.0.len());
            out[..n].copy_from_slice(&self.0.split_to(n));
            Poll::Ready(Ok(n))
        }
    }

    impl AsyncWrite for Sent {
        fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn put(kind: u8, channel: u16, p: &[u8]) -> Vec<u8> {
        [&[kind][..], &channel.to_be_bytes(), &(p.len() as u32).to_be_bytes(), p, &[FRAME_END]].concat()
    }

    fn method(class: u16, id: u16) -> Vec<u8> {
        static TAG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let more = match (class, id) {
            (10, 10) => vec![0, 9, 0, 0, 0, 0],
            DELIVER => [&b"\x01c"[..], &TAG.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_be_bytes(), b"\0\x01x\x01q"].concat(),
            _ => vec![],
        };
        put(1, 1, &[&class.to_be_bytes()[..], &id.to_be_bytes(), &more].concat())
    }

    /// So many, each made anew: a tag comes once.
    fn times(n: usize, one: impl Fn() -> Vec<u8>) -> Vec<u8> {
        (0..n).flat_map(|_| one()).collect()
    }

    /// A table of one entry.
    fn entry(value: &[u8]) -> Vec<u8> {
        [&(value.len() as u32 + 2).to_be_bytes()[..], b"\x01k", value].concat()
    }

    fn header(size: u64, table: Option<&[u8]>) -> Vec<u8> {
        let flags: u16 = if table.is_some() { 0b1110 << 12 } else { 0 };
        let kinds: &[u8] = if table.is_some() { b"\x02ab\0" } else { b"" };
        put(2, 1, &[&[0, 60, 0, 0], &size.to_be_bytes()[..], &flags.to_be_bytes(), kinds, table.unwrap_or_default()].concat())
    }

    const FRAME: usize = 128 << 10;

    async fn read(flow: &Arc<Flow>, sent: &[u8], step: usize) -> Result<Vec<u8>, String> {
        let mut all = vec![];
        Frames::new(Box::new(Sent(sent.iter().copied().collect(), step)), flow.clone(), FRAME).read_to_end(&mut all).await.map(|_| all).map_err(|e| e.to_string())
    }

    #[tokio::test]
    async fn whole_frames_come_through_as_they_were_sent() {
        let message = |n: usize| [method(60, 60), header(n as u64, Some(&entry(b"S\0\0\0\x02hi"))), put(3, 1, &vec![7; n])].concat();
        let all = [b"AMQP\0\0\x09\x01".to_vec(), method(10, 10), message(10), put(8, 0, b""), message(FRAME), method(60, 60), header(0, None), message(1)].concat();
        for step in [1, 7, 1000, usize::MAX] {
            let flow = Flow::new(1 << 20);
            flow.asks(4, true);
            assert!(read(&flow, &all, step).await.unwrap() == all, "{step}");
            assert_eq!(flow.state.lock().waiting.len(), 4);
        }
        let flow = Flow::new(1 << 20);
        for (bad, why) in [
            (put(3, 1, &[0; FRAME + 1]), "more than"),
            ([put(8, 0, b"")[..AROUND - 1].to_vec(), vec![0]].concat(), "without its end"),
            (put(5, 0, b""), "kind 5"),
            (header(1, None), "without a delivery"),
            ([method(60, 60), method(60, 60)].concat(), "before the last"),
            ([method(60, 60), put(3, 1, b"x")].concat(), "without its header"),
            ([method(60, 60), header(1, None), put(3, 1, b"xy")].concat(), "longer than"),
        ] {
            for step in [1, usize::MAX] {
                let e = read(&flow, &bad, step).await.unwrap_err();
                assert!(e.contains(why), "{why}: {e}");
            }
            flow.state.lock().broken = None;
        }
    }

    #[tokio::test]
    async fn a_message_that_isnt_taken_is_held_and_answers_still_pass() {
        let one = |n: usize| [method(60, 60), header(n as u64, None), if n > 0 { put(3, 1, &vec![7; n]) } else { vec![] }].concat();
        let deep = (0..70).fold(b"V".to_vec(), |v, _| [b"A", &(v.len() as u32).to_be_bytes()[..], &v].concat());
        let many = [b"A", &100_000u32.to_be_bytes()[..], &[b'V'; 100_000]].concat();
        for (bad, held) in [
            ([method(60, 60), header(1001, None), put(3, 1, &[1; 1001])].concat(), Held::TooLarge(1001)),
            ([method(60, 60), header(3, Some(&entry(&deep))), put(3, 1, b"abc")].concat(), Held::Headers("nested too deeply")),
            ([method(60, 60), header(0, Some(&entry(&many)))].concat(), Held::Headers("of too many values")),
        ] {
            let (ok, cancel) = (method(20, 21), method(60, 31));
            for step in [1, usize::MAX] {
                // With acknowledgements what follows is skipped, but not what else the broker says.
                let flow = Flow::new(1000);
                flow.asks(10, true);
                let before = [one(5), one(1000)].concat();
                let got = read(&flow, &[before.clone(), bad.clone(), ok.clone(), one(0), one(7), cancel.clone()].concat(), step).await.unwrap();
                assert!(got == [before, ok.clone(), cancel.clone()].concat());
                assert_eq!(flow.held(), None, "two are to be taken first");
                flow.taken();
                flow.taken();
                assert_eq!(flow.held(), Some(held.clone()));
                tokio::time::timeout(Duration::from_secs(1), flow.holds()).await.unwrap();

                // Without, nothing more is read.
                let flow = Flow::new(1000);
                flow.asks(10, false);
                let before = one(5);
                let mut frames = Frames::new(Box::new(Sent([before.clone(), bad.clone(), one(6)].concat().into(), step)), flow.clone(), FRAME);
                let (mut got, mut buf) = (vec![], [0; 1000]);
                while let Ok(n) = tokio::time::timeout(Duration::from_millis(50), frames.read(&mut buf)).await {
                    got.extend_from_slice(&buf[..n.unwrap()]);
                }
                assert!(got == before && !frames.buf.is_empty());
                flow.taken();
                assert_eq!(flow.held(), Some(held.clone()));
            }
        }
        // Skipping has an end, too.
        let flow = Flow::new(10);
        flow.asks(3, true);
        assert!(read(&flow, &[one(11), times(6, || one(0))].concat(), usize::MAX).await.unwrap_err().contains("many more"));
    }

    #[tokio::test]
    async fn what_a_broker_says_passes_and_what_a_client_says_doesnt() {
        let flow = Flow::new(1);
        for class in [10, 20, 30, 40, 50, 60, 85, 90, 7] {
            for id in 0..130 {
                let passes = read(&flow, &method(class, id), usize::MAX).await.is_ok();
                flow.state.lock().broken = None;
                assert_eq!(passes, SAID.iter().any(|(c, all)| *c == class && all.contains(&id)), "{class}.{id}");
            }
        }
        // Each that lapin's own names say comes from a broker.
        use lapin::protocol::{basic, channel, confirm, connection, exchange, queue};
        for (class, id) in [
            (10, connection::Blocked::default().get_amqp_method_id()),
            (10, connection::Unblocked::default().get_amqp_method_id()),
            (10, connection::Secure::default().get_amqp_method_id()),
            (10, connection::UpdateSecretOk::default().get_amqp_method_id()),
            (20, channel::Flow::default().get_amqp_method_id()),
            (40, exchange::UnbindOk::default().get_amqp_method_id()),
            (50, queue::PurgeOk::default().get_amqp_method_id()),
            (60, basic::Cancel::default().get_amqp_method_id()),
            (60, basic::Ack::default().get_amqp_method_id()),
            (60, basic::Nack::default().get_amqp_method_id()),
            (85, confirm::SelectOk::default().get_amqp_method_id()),
        ] {
            assert!(SAID.iter().any(|(c, all)| *c == class && all.contains(&id)), "{class}.{id}");
        }
    }

    #[test]
    fn tables_are_read_as_lapin_reads_them() {
        let nested = |n: usize| (0..n).fold(b"V".to_vec(), |v, i| if i % 2 == 0 { [b"A", &(v.len() as u32).to_be_bytes()[..], &v].concat() } else { [b"F", &entry(&v)[..]].concat() });
        assert!(table(&entry(&nested(DEPTH))).unwrap().is_ok());
        assert_eq!(table(&entry(&nested(DEPTH + 1))).unwrap(), Err("nested too deeply"));
        assert!(table(&entry(&nested(5_000))).unwrap().is_err());
        let voids = |n: usize| entry(&[b"A", &(n as u32).to_be_bytes()[..], &vec![b'V'; n]].concat());
        assert!(table(&voids(TABLES / ELEMENT / 2)).unwrap().is_ok());
        assert_eq!(table(&voids(FRAME - 20)).unwrap(), Err("of too many values"));

        // Whatever is in it, both read it or neither does, but for texts that aren't UTF-8 (which lapin refuses later).
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as usize % n
        };
        fn value(next: &mut impl FnMut(usize) -> usize, deep: usize) -> Vec<u8> {
            let kinds = b"tbBsUuIilLfdDTSxVAF";
            let kind = kinds[next(if deep < 5 { kinds.len() } else { kinds.len() - 2 })];
            let some = |next: &mut dyn FnMut(usize) -> usize, n: usize| (0..n).map(|_| next(128) as u8).collect::<Vec<u8>>();
            let body = match kind {
                b'V' => vec![],
                b't' | b'b' | b'B' => some(next, 1),
                b's' | b'U' | b'u' => some(next, 2),
                b'I' | b'i' | b'f' => some(next, 4),
                b'D' => some(next, 5),
                b'S' | b'x' => {
                    let n = next(20);
                    [&(n as u32).to_be_bytes()[..], &some(next, n)].concat()
                }
                b'A' | b'F' => {
                    let mut all = vec![];
                    for _ in 0..next(5) {
                        if kind == b'F' {
                            let n = next(4);
                            all.push(n as u8);
                            all.extend(some(next, n));
                        }
                        all.extend(value(next, deep + 1));
                    }
                    [&(all.len() as u32).to_be_bytes()[..], &all].concat()
                }
                _ => some(next, 8),
            };
            [&[kind][..], &body].concat()
        }
        let (mut both, mut neither) = (0, 0);
        for round in 0..20_000 {
            let mut b = entry(&value(&mut next, 0));
            if round % 2 == 1 {
                for _ in 0..1 + next(3) {
                    let at = next(b.len());
                    b[at] = next(256) as u8;
                }
            }
            match (table(&b).is_ok_and(|t| t.is_ok()), parse_field_table(&b[..]).is_ok()) {
                (true, true) => both += 1,
                (false, false) => neither += 1,
                (ours, _) => assert!(ours && b.iter().any(|b| *b >= 128), "{ours}: {b:?}"),
            }
        }
        assert!(both > 10_000 && neither > 2_000);
    }

    #[tokio::test]
    async fn a_link_that_left_hears_the_goodbye_and_nothing_else() {
        let one = |n: usize| [method(60, 60), header(n as u64, None), put(3, 1, &vec![7; n])].concat();
        let bye = method(10, 51);
        for settles in [true, false] {
            // With as much waiting as there may be, in the middle of a message, and with one that is held.
            let flow = Flow::new(16 << 20);
            flow.asks(0, settles);
            let sent = [times(700, || one(FRAME)), bye.clone()].concat();
            let mut frames = Frames::new(Box::new(Sent(sent.into(), usize::MAX)), flow.clone(), FRAME);
            let (mut got, mut buf) = (vec![], vec![0; 1 << 20]);
            while let Ok(n) = tokio::time::timeout(Duration::from_millis(300), frames.read(&mut buf)).await {
                got.extend_from_slice(&buf[..n.unwrap()]);
            }
            // (Each counts for a little more than it has.)
            assert!(got.len() >= (64 << 20) - (1 << 20) && got.len() < (64 << 20) + (1 << 20), "{}", got.len());
            flow.leaves();
            let mut rest = vec![];
            frames.read_to_end(&mut rest).await.unwrap();
            assert!(rest.len() < 3 * FRAME && rest.ends_with(&bye), "{}", rest.len());

            let flow = Flow::new(10);
            flow.asks(0, settles);
            let mut frames = Frames::new(Box::new(Sent([one(11), one(1), bye.clone()].concat().into(), 5)), flow.clone(), FRAME);
            let mut got = vec![];
            let stood = tokio::time::timeout(Duration::from_millis(100), frames.read_to_end(&mut got)).await.is_err();
            assert_eq!(stood, !settles);
            flow.leaves();
            frames.read_to_end(&mut got).await.unwrap();
            assert!(got == bye);
        }
        // A message that was begun goes on to its end.
        let flow = Flow::new(10);
        let mut content = None;
        let mut out = vec![];
        let (first, second) = (method(60, 60), header(5, None));
        frame(&flow, &mut content, 1, 1, &first[7..first.len() - 1], &first, &mut out).unwrap();
        frame(&flow, &mut content, 2, 1, &second[7..second.len() - 1], &second, &mut out).unwrap();
        flow.leaves();
        let body = put(3, 1, &[7; 5]);
        frame(&flow, &mut content, 3, 1, &body[7..body.len() - 1], &body, &mut out).unwrap();
        assert!(out == [first, second, body].concat());
    }

    #[tokio::test]
    async fn a_delivery_is_short() {
        let of = |n: usize| [put(1, 1, &[&[0, 60, 0, 60][..], &vec![1; n]].concat()), header(0, None)].concat();
        assert!(read(&Flow::new(1), &of(3 * 256 + 9), usize::MAX).await.is_ok());
        assert!(read(&Flow::new(1), &of(DELIVERY), usize::MAX).await.unwrap_err().contains("before its message"));
    }

    /// What `frames` gives until it stands still.
    async fn until_it_stands(frames: &mut Frames) -> Vec<u8> {
        let (mut got, mut buf) = (vec![], vec![0; 1 << 20]);
        while let Ok(Ok(n @ 1..)) = tokio::time::timeout(Duration::from_millis(500), frames.read(&mut buf)).await {
            got.extend_from_slice(&buf[..n]);
        }
        got
    }

    /// A message of `n` MiB with this tag.
    fn tagged(tag: u64, n: usize) -> Vec<u8> {
        let d = put(1, 1, &[&[0, 60, 0, 60, 1, b'c'][..], &tag.to_be_bytes(), &[0, 0, 0]].concat());
        [d, header((n << 20) as u64, None), put(3, 1, &vec![7; FRAME]).repeat((n << 20) / FRAME)].concat()
    }

    #[tokio::test]
    async fn what_is_taken_counts_until_its_settled() {
        let flow = Flow::new(128 << 20);
        flow.asks(1000, true);
        let sent = [method(60, 21), (1..=14).map(|t| tagged(t, 8)).collect::<Vec<_>>().concat()].concat();
        let mut frames = Frames::new(Box::new(Sent(sent.into(), usize::MAX)), flow.clone(), FRAME);
        let here = |n: usize| assert_eq!(flow.state.lock().waiting.len(), n);
        until_it_stands(&mut frames).await;
        here(8);
        // Taking them makes no room, settling them does, in any order.
        for _ in 0..8 {
            flow.taken();
        }
        until_it_stands(&mut frames).await;
        here(0);
        for t in [5, 2, 99, 5] {
            flow.settles(t);
        }
        until_it_stands(&mut frames).await;
        here(2);
        for t in 1..=10 {
            flow.settles(t);
        }
        until_it_stands(&mut frames).await;
        here(6);
        // Without acknowledgements what is taken is settled.
        let flow = Flow::new(128 << 20);
        flow.asks(1000, false);
        let sent = [method(60, 21), (1..=12).map(|t| tagged(t, 8)).collect::<Vec<_>>().concat()].concat();
        let mut frames = Frames::new(Box::new(Sent(sent.into(), usize::MAX)), flow.clone(), FRAME);
        until_it_stands(&mut frames).await;
        for _ in 0..3 {
            flow.taken();
        }
        until_it_stands(&mut frames).await;
        assert_eq!(flow.state.lock().waiting.len(), 8);
    }

    /// A connection on which something comes now and then: who waits for it is woken then, and only then.
    struct Live(tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>, bytes::Bytes);

    impl AsyncRead for Live {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut [u8]) -> Poll<io::Result<usize>> {
            if self.1.is_empty() {
                let Poll::Ready(more) = self.0.poll_recv(cx) else { return Poll::Pending };
                self.1 = more.unwrap_or_default().into();
            }
            let n = out.len().min(self.1.len());
            out[..n].copy_from_slice(&self.1.split_to(n));
            Poll::Ready(Ok(n))
        }
    }

    impl AsyncWrite for Live {
        fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn who_asks_to_consume_wakes_the_reader() {
        let flow = Flow::new(128 << 20);
        flow.asks(1000, true);
        let answer = method(60, 21);
        let (to, from) = tokio::sync::mpsc::unbounded_channel();
        let mut frames = Frames::new(Box::new(Live(from, Default::default())), flow.clone(), FRAME);
        let (heard, mut hears) = tokio::sync::mpsc::unbounded_channel();
        let reads = tokio::spawn(async move {
            let mut buf = vec![0; 1 << 20];
            while let Ok(n @ 1..) = frames.read(&mut buf).await {
                heard.send(buf[..n].to_vec()).unwrap();
            }
        });
        let first = [answer.clone(), (1..=8).map(|t| tagged(t, 8)).collect::<Vec<_>>().concat()].concat();
        to.send(first.clone()).unwrap();
        let mut got = 0;
        while got < first.len() {
            got += hears.recv().await.unwrap().len();
        }
        for _ in 0..8 {
            flow.taken();
        }
        // Nobody but the reader's own task polls it from here on.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(flow.state.lock().stands() && flow.state.lock().reader.is_some());
        to.send(answer.clone()).unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), hears.recv()).await.is_err(), "it stands");
        flow.asks(1000, true);
        let heard = tokio::time::timeout(Duration::from_secs(1), hears.recv()).await.expect("nobody woke it").unwrap();
        assert!(heard == answer);
        assert!(flow.state.lock().stands());
        reads.abort();
    }

}
