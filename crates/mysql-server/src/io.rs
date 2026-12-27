//! A connection's bytes: packets in, packets out, compressed or not, with a slow reader waited for.

use bytes::{Bytes, BytesMut};
use mysql_proto::compress::{self, Algorithm};
use mysql_proto::{Error, MAX_PAYLOAD, Packets, Writer};
use crate::node::Tenure;
use crate::peers::Counted;
use crate::socket::Link;
use budget::{Full, Hold};
use std::sync::Weak;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// A byte stream to a client: a socket, TLS over one, a splice from another node.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Stream for T {}

pub type Io = Box<dyn Stream>;

/// How much is read at once while a session is awake.
const READ: usize = 16 << 10;
/// Buffers larger than this aren't kept from one command to the next.
const KEEP: usize = 64 << 10;
/// How often it's looked whether a client that takes nothing of its answer is still there.
const LOOK: Duration = Duration::from_secs(15);
/// What is about to be sent counts from here on.
const LARGE: usize = 128 << 10;

/// Why no payload came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Broken {
    /// The client left, or went quiet in the middle of a packet.
    Gone,
    Protocol(Error),
    /// There is no room for what it sends.
    Full(Full),
}

pub(crate) struct Input {
    r: ReadHalf<Io>,
    /// Compressed frames nobody has unpacked: that happens one at a time, when a command is wanted.
    pub raw: BytesMut,
    pub plain: BytesMut,
    pub packets: Packets,
    pub frames: u8,
    pub compression: Option<Algorithm>,
    /// What all of it takes of the database's memory; nothing before a login.
    pub share: Option<Counted>,
    /// The length of the command that runs: counted until [`Input::restart`], or until the next is read.
    pub taken: usize,
    /// The same of the command that runs, while others are read for it: the pieces of a file.
    pub runs: usize,
    /// The size of the buffer that `raw` is a part of, and of that `plain` is: what was taken from
    /// their fronts is there until all of it goes.
    whole: [usize; 2],
    /// The command that is read had its turn among its database's large ones ([`Input::turn`]), and its place
    /// there until it is over.
    turned: bool,
    place: Option<Hold>,
    /// Counted for the packet that comes, before it's here: what was let in finds its room.
    promised: usize,
    /// What came that the database wasn't told of ([`crate::engine::Session::traffic`]).
    pub came: u64,
}

/// A packet's, by its header.
fn length(header: &[u8]) -> usize {
    u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize
}

impl Input {
    /// Read what is there. `false`: the client has left. `small`: with no buffer worth speaking of,
    /// for a connection that may wait for days.
    pub async fn more(&mut self, small: bool) -> Result<bool, Broken> {
        let into = if self.compression.is_some() { &mut self.raw } else { &mut self.plain };
        let n = if small {
            let mut few = [0; 32];
            let n = self.r.read(&mut few).await;
            if let Ok(n) = n {
                into.extend_from_slice(&few[..n]);
            }
            n
        } else {
            // (Growing doubles it: a small command that comes in pieces shouldn't.)
            let free = into.capacity() - into.len();
            if free < READ / 4 {
                // The last time only by what is missing of the packet: whoever has it has all of its buffer.
                let missing = into.get(..4).filter(|_| self.compression.is_none()).map(|h| (4 + length(h)).saturating_sub(into.len()));
                match missing.filter(|m| *m > 0 && *m <= into.capacity() + READ) {
                    Some(m) if m <= free => {}
                    Some(m) if into.capacity() > KEEP => {
                        let mut exact = BytesMut::with_capacity(into.len() + m);
                        exact.extend_from_slice(into);
                        *into = exact;
                    }
                    _ => into.reserve(READ),
                }
            }
            self.r.read_buf(into).await
        };
        self.came += *n.as_ref().unwrap_or(&0) as u64;
        self.tidy();
        self.count(0)?;
        Ok(n.map_err(|_| Broken::Gone)? > 0)
    }

    /// Whatever is left of a buffer that is gone for the most part gets one of its own.
    fn tidy(&mut self) {
        for (b, whole) in [&mut self.raw, &mut self.plain].into_iter().zip(&mut self.whole) {
            *whole = (*whole).max(b.capacity());
            if *whole > READ + 4096 && b.capacity() < *whole / 2 {
                *b = BytesMut::from(&b[..]);
                *whole = b.capacity();
            }
        }
    }

    /// Count the buffers and `more`, unless they are small: every connection may have small ones.
    fn count(&mut self, more: usize) -> Result<(), Broken> {
        let n = self.raw.capacity() + self.plain.capacity() + self.packets.held() + self.taken + self.runs + more;
        let n = n.max(self.promised);
        // Every awake connection has room for one read.
        self.share.as_mut().map_or(Ok(()), |s| s.set(if n <= READ + 4096 { 0 } else { n })).map_err(Broken::Full)
    }

    /// Whether something was read that nobody has taken.
    pub fn waits(&self) -> bool {
        !self.plain.is_empty() || !self.raw.is_empty()
    }

    /// A large command isn't read on until it is its turn, and there is room for all of it. The packets of a
    /// database's statements together have a quarter of its memory, so that the rest comes free again for what
    /// their statements work with: else each of many held its packet and waited for the others'. One that is larger
    /// goes alone. After `patience` it goes on without a place, if there is room: those before it may be waiting for
    /// something else than memory.
    async fn turn(&mut self, n: usize, patience: Option<Duration>) -> Result<(), Broken> {
        let (Some(patience), Some(share), false, true) = (patience, &mut self.share, self.turned, n > KEEP) else { return Ok(()) };
        self.turned = true;
        let until = Instant::now() + patience;
        // One this long goes on in the next packet, and nobody knows how far.
        self.place = share.turn(if n < MAX_PAYLOAD { n } else { usize::MAX }, until).await;
        share.wait(n + READ, until).await.map_err(Broken::Full)?;
        self.promised = n + READ;
        Ok(())
    }

    /// The next payload, of at most `max` bytes, whole by `until`. `patience`: for a command, how long it may wait
    /// for its [`Input::turn`], which `until` doesn't count.
    pub async fn recv(&mut self, max: usize, mut until: Instant, patience: Option<Duration>) -> Result<Bytes, Broken> {
        loop {
            if self.compression.is_some()
                && let Some(seq) = self.plain.get(3)
            {
                // Frames have numbers of their own; clients count the packets in them as they like.
                self.packets.seq = *seq;
            }
            self.tidy();
            let whole = self.whole[1];
            // For a moment the parts of a payload over 16 MB are there twice.
            let larger = self.packets.larger(&self.plain);
            if larger > 0 {
                self.count(larger)?;
            }
            if let Some(mut payload) = self.packets.next(&mut self.plain, max).map_err(Broken::Protocol)? {
                // One of several packets was put together in a buffer of its own.
                let mut size = payload.len();
                if size < whole / 2 {
                    // Else a few bytes would hold all that came with them.
                    payload = Bytes::copy_from_slice(&payload);
                } else if size > KEEP && size < MAX_PAYLOAD {
                    size = whole.max(size);
                }
                self.tidy();
                self.taken = size;
                // It is here already, and what held it was counted.
                let _ = self.count(0);
                return Ok(payload);
            }
            // The buffer of a packet that was one of several would be filled again otherwise, all 16 MB of it.
            self.tidy();
            let began = Instant::now();
            if let Some(n) = self.plain.get(..4).map(length) {
                self.turn(n, patience).await?;
            }
            if let Some(algorithm) = self.compression {
                if let Some(size) = compress::next_size(&self.raw) {
                    self.turn(size, patience).await?;
                    self.count(size)?;
                }
                if compress::decode(algorithm, &mut self.frames, &mut self.raw, &mut self.plain).map_err(Broken::Protocol)? {
                    continue;
                }
            }
            until += began.elapsed();
            if !tokio::time::timeout_at(until, self.more(false)).await.map_err(|_| Broken::Gone)?? {
                return Err(Broken::Gone);
            }
        }
    }

    /// The payload read last is a command, which runs from now on. (Long data's own packet as well: it is
    /// copied into its parameter, and let go at the next [`Input::restart`].)
    pub fn run(&mut self) {
        self.runs = std::mem::take(&mut self.taken);
    }

    /// A new command begins: numbers start again. (Not the frames', if it came in the last one's frame.)
    pub fn restart(&mut self) {
        self.packets.seq = 0;
        (self.taken, self.runs, self.promised) = (0, 0, 0);
        (self.turned, self.place) = (false, None);
        if self.plain.is_empty() {
            self.frames = 0;
        }
        let _ = self.count(0);
    }
}

pub(crate) struct Output {
    w: WriteHalf<Io>,
    pub packets: Writer,
    pub frames: u8,
    pub compression: Option<Algorithm>,
    framed: Vec<u8>,
    /// A client that takes nothing for this long is gone.
    pub patience: Duration,
    /// Whether it is.
    pub link: Link,
    /// Nobody waits for a client that is being closed.
    pub close: CancellationToken,
    pub gone: bool,
    /// What waits to be sent, if it is much.
    pub share: Option<Counted>,
    /// Whose the database is while the session is awake: what it answered is sent only if it is this
    /// node's still. `lost`: it wasn't, and nothing was sent since.
    pub tenure: Option<Weak<dyn Tenure>>,
    pub lost: bool,
    /// The number of the first packet that isn't sent yet.
    unsent: u8,
    /// The rows it is made of, which whoever sends them has until all are sent.
    pub beside: usize,
    /// What went, as [`Input::came`].
    pub went: u64,
}

impl Output {
    /// Send everything collected.
    pub async fn flush(&mut self) -> Result<(), crate::Gone> {
        if self.gone || self.lost {
            return Err(crate::Gone);
        }
        if !self.packets.out.is_empty() && !self.is_ours() {
            return Err(crate::Gone);
        }
        let mut data = &self.packets.out[..];
        if let Some(algorithm) = self.compression {
            self.framed.clear();
            compress::encode(algorithm, &mut self.frames, data, &mut self.framed);
            data = &self.framed;
        }
        while !data.is_empty() {
            let Some(sent @ 1..) = taken(self.w.write(data), &self.close, self.patience, &self.link).await else {
                self.gone = true;
                return Err(crate::Gone);
            };
            self.went += sent as u64;
            data = &data[sent..];
        }
        // (TLS has taken the last tens of kilobytes of it, and they may still be here.)
        if taken(self.w.flush(), &self.close, self.patience, &self.link).await.is_none() {
            self.gone = true;
            return Err(crate::Gone);
        }
        self.packets.out.clear();
        self.unsent = self.packets.seq;
        for b in [&mut self.packets.out, &mut self.framed] {
            if b.capacity() > LARGE {
                *b = Vec::new();
            }
        }
        let _ = self.count();
        Ok(())
    }

    /// Count what waits to be sent.
    pub fn count(&mut self) -> Result<(), Full> {
        let n = self.packets.out.capacity().max(self.packets.out.len());
        // Compressed, it is there twice.
        let n = if self.compression.is_some() { 2 * n } else { n };
        self.share.as_mut().map_or(Ok(()), |s| s.set(if n + self.beside <= LARGE { 0 } else { n + self.beside }))
    }

    /// Answer the command whose last packet had the number before `seq`, its last frame that before
    /// `frames`.
    pub fn answer(&mut self, seq: u8, frames: u8) {
        self.packets.seq = seq;
        self.frames = frames;
        self.unsent = seq;
    }

    /// Whether what the database answered may be told.
    pub fn is_ours(&mut self) -> bool {
        self.lost |= self.tenure.as_ref().is_some_and(|t| t.upgrade().is_none_or(|t| !t.holds()));
        !self.lost
    }

    /// Whether the database was lost before all of an answer was sent. What is left of it is taken back:
    /// an error may follow in its place.
    pub fn take_lost(&mut self) -> bool {
        if self.lost {
            self.packets.out.clear();
            self.packets.seq = self.unsent;
            self.tenure = None;
        }
        std::mem::take(&mut self.lost)
    }
}

/// What `io` says once the client has taken it; `None` if it doesn't, or nobody waits for it any more.
async fn taken<T>(io: impl Future<Output = std::io::Result<T>>, close: &CancellationToken, patience: Duration, link: &Link) -> Option<T> {
    tokio::select! {
        biased;
        r = io => r.ok(),
        _ = close.cancelled() => None,
        _ = given_up(patience, link) => None,
    }
}

/// Returns after `patience`, or once nobody is there any more.
async fn given_up(patience: Duration, link: &Link) {
    let until = Instant::now() + patience;
    while Instant::now() < until && !link.is_gone() {
        tokio::time::sleep_until(until.min(Instant::now() + LOOK)).await;
    }
}

/// Both directions of a connection. They are apart so that a statement can send its rows while
/// somebody listens for the client leaving.
pub(crate) struct Wire {
    pub input: Mutex<Input>,
    pub output: Output,
}

impl Wire {
    pub fn new(io: Io, close: CancellationToken) -> Wire {
        let (r, w) = tokio::io::split(io);
        Wire {
            input: Mutex::new(Input { r, raw: BytesMut::new(), plain: BytesMut::new(), packets: Packets::default(), frames: 0, compression: None, share: None, taken: 0, runs: 0, whole: [0; 2], turned: false, place: None, promised: 0, came: 0 }),
            output: Output { w, packets: Writer::default(), frames: 0, compression: None, framed: Vec::new(), patience: Duration::from_secs(60), link: Link::default(), close, gone: false, share: None, tenure: None, lost: false, unsent: 0, beside: 0, went: 0 },
        }
    }

    pub fn into_io(self) -> (Io, Unread) {
        let input = self.input.into_inner();
        (input.r.unsplit(self.output.w), Unread { raw: input.raw, plain: input.plain })
    }

    pub fn compress(&mut self, algorithm: Option<Algorithm>) {
        self.input.get_mut().compression = algorithm;
        self.output.compression = algorithm;
    }

    /// Let large buffers go; all of them, when the session `sleeps`.
    pub fn shrink(&mut self, sleeps: bool) {
        let keep = if sleeps { 0 } else { KEEP };
        let input = self.input.get_mut();
        for b in [&mut input.raw, &mut input.plain] {
            if b.is_empty() && b.capacity() > keep {
                *b = BytesMut::new();
            }
        }
        for b in [&mut self.output.packets.out, &mut self.output.framed] {
            if b.capacity() > keep {
                *b = Vec::new();
            }
        }
        self.output.beside = 0;
        let _ = self.output.count();
    }

    /// Send one payload and wait for the answer.
    pub async fn ask(&mut self, fill: impl FnOnce(&mut Vec<u8>), max: usize) -> Result<Bytes, Broken> {
        self.output.packets.packet(fill);
        self.output.flush().await.map_err(|_| Broken::Gone)?;
        let input = self.input.get_mut();
        input.packets.seq = self.output.packets.seq;
        input.frames = self.output.frames;
        let payload = tokio::select! {
            p = input.recv(max, Instant::now() + Duration::from_secs(30), None) => p?,
            _ = self.output.close.cancelled() => return Err(Broken::Gone),
        };
        self.output.answer(input.packets.seq, input.frames);
        Ok(payload)
    }

    /// The last words to a client that may still be sending: it gets to read them, since a socket
    /// closed with bytes unread would take them back.
    pub async fn farewell(&mut self) {
        if self.output.flush().await.is_err() {
            return;
        }
        let input = self.input.get_mut();
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            let _ = self.output.w.shutdown().await;
            let mut sink = [0; 4096];
            while input.r.read(&mut sink).await.is_ok_and(|n| n > 0) {}
        })
        .await;
    }
}

/// What was read of a connection and not used yet.
pub(crate) struct Unread {
    pub raw: BytesMut,
    pub plain: BytesMut,
}
