//! A connection's bytes: packets in, packets out, compressed or not, with a slow reader waited for.

use bytes::{Bytes, BytesMut};
use mysql_proto::compress::{self, Algorithm};
use mysql_proto::{Error, MAX_PAYLOAD, Packets, Writer};
use crate::node::Tenure;
use crate::peers::Counted;
use crate::socket::Link;
use budget::cores::Runs;
use budget::{Full, Hold};
use std::sync::{Arc, Weak};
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
/// Every awake connection has room for one read, uncounted.
const FREE: usize = READ + 4096;
/// Who has sent so much of a packet means it: less fits what every connection may have.
const MEANT: usize = READ / 2;
/// A place for a whole packet is held so long at most, and for so long without a byte.
const HURRY: Duration = Duration::from_secs(1);
const SILENT: Duration = Duration::from_millis(300);
/// After this long without a byte it is for nothing any more, until another comes.
const STOPPED: Duration = Duration::from_secs(2);
/// A client that sends nothing for so long in the middle of a packet is gone: `net_read_timeout`, unless it's set.
pub(crate) const QUIET: Duration = Duration::from_secs(30);
/// A command has longer to arrive by the time its bytes take at so many a second.
const STEADY: f64 = 16384.0;
/// Buffers larger than this aren't kept from one command to the next.
const KEEP: usize = 64 << 10;
/// How often it's looked whether a client that takes nothing of its answer is still there.
const LOOK: Duration = Duration::from_secs(15);
/// What is about to be sent counts from here on.
const LARGE: usize = 128 << 10;
/// So much takes some 10 ms to pack or to unpack, and so much to copy: more doesn't keep the thread from others.
const MUCH_TO_PACK: usize = 256 << 10;
pub(crate) const MUCH_TO_COPY: usize = MAX_PAYLOAD;

/// `f` works on `bytes`.
pub(crate) fn with<T>(bytes: usize, much: usize, f: impl FnOnce() -> T) -> T {
    if bytes < much { f() } else { steps::computes_aside(f) }
}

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
    /// The place of the command that is read among its database's large ones ([`Input::turn`]), until it is over.
    place: Option<Box<Hold>>,
    /// The place is for all of it, until then. After that it is for what has arrived.
    lapses: Option<Instant>,
    /// How long the client may send nothing in the middle of a packet.
    pub quiet: Duration,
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
        let size = self.larger();
        let into = if self.compression.is_some() { &mut self.raw } else { &mut self.plain };
        let n = if small {
            let mut few = [0; 32];
            let n = self.r.read(&mut few).await;
            if let Ok(n) = n {
                into.extend_from_slice(&few[..n]);
            }
            n
        } else {
            if let Some(size) = size {
                let mut larger = BytesMut::with_capacity(size);
                larger.extend_from_slice(into);
                *into = larger;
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

    /// The size of the buffer that the next read needs, if it isn't the one that is there.
    fn larger(&self) -> Option<usize> {
        let (into, header) = if self.compression.is_some() { (&self.raw, 7) } else { (&self.plain, 4) };
        let (len, size) = (into.len(), into.capacity());
        let missing = into.get(..4).map(|h| (header + length(h)).saturating_sub(len)).filter(|m| *m > 0);
        match missing {
            // (A small command that comes in pieces shouldn't make it larger.)
            _ if size - len >= READ / 4 => None,
            Some(m) if m <= size - len => None,
            // The last time only by what is missing: whoever has the packet has all of its buffer.
            Some(m) if size > KEEP && m <= size + READ => Some(len + m),
            _ => Some((2 * size).max(len + READ)),
        }
    }

    fn all(&self) -> usize {
        self.raw.capacity() + self.plain.capacity() + self.packets.held() + self.taken + self.runs
    }

    /// Count the buffers and `more`, unless they are small: every connection may have small ones.
    fn count(&mut self, more: usize) -> Result<(), Broken> {
        let n = self.all() + more;
        self.share.as_mut().map_or(Ok(()), |s| s.set(if n <= FREE { 0 } else { n })).map_err(Broken::Full)
    }

    /// Wait until there is room for `more`: so nothing is counted that isn't there, or about to be.
    async fn room(&mut self, more: usize, patience: Option<Duration>) -> Result<(), Broken> {
        let n = self.all() + more;
        match (patience, &mut self.share) {
            (Some(patience), Some(share)) if n > FREE => share.wait(n, Instant::now() + patience).await.map_err(Broken::Full),
            _ => Ok(()),
        }
    }

    /// Bytes of the command that are here.
    fn arrived(&self) -> usize {
        self.raw.len() + self.plain.len() + self.packets.held()
    }

    /// How long the packet is that comes, once its sender has sent more of it than a header: those cost nothing.
    fn coming(&self) -> Option<usize> {
        let by_header = |b: &BytesMut| b.get(..4).filter(|_| b.len() >= MEANT).map(length);
        let frame = self.compression.and_then(|_| compress::next_size(&self.raw).or_else(|| by_header(&self.raw)));
        by_header(&self.plain).max(frame).filter(|n| *n > KEEP)
    }

    /// Whether something was read that nobody has taken.
    pub fn waits(&self) -> bool {
        !self.plain.is_empty() || !self.raw.is_empty()
    }

    /// A large command isn't read on until it is its turn. The packets of a database's statements together have a
    /// quarter of its memory, so that the rest comes free again for what their statements work with: else each of
    /// many held its packet and waited for the others'. One that is larger goes alone. After `patience` it goes on
    /// all the same: those before it may be waiting for something else than memory.
    async fn turn(&mut self, patience: Option<Duration>) {
        let (Some(patience), Some(share), None, Some(n)) = (patience, &self.share, &self.place, self.coming()) else { return };
        // One this long goes on in the next packet, and nobody knows how far.
        let place = share.turn(if n < MAX_PAYLOAD { n } else { usize::MAX }, Instant::now() + patience).await;
        self.lapses = (place.size() > 0).then(|| Instant::now() + HURRY);
        self.place = Some(Box::new(place));
    }

    /// The place is for `n` bytes at least, which are here.
    fn has(&mut self, n: usize) {
        if let (None, Some(place)) = (self.lapses, &mut self.place) {
            place.must_grow(n.saturating_sub(place.size()));
        }
    }

    /// Read what is there, by `until`. A client that stops, or is slow, doesn't keep a place for what it hasn't
    /// sent: the others would wait for its line. One that says nothing more keeps none, and is given up after `quiet`.
    async fn read(&mut self, until: Instant) -> Result<bool, Broken> {
        let began = Instant::now();
        let until = if self.arrived() > 0 { until.min(began + self.quiet) } else { until };
        loop {
            let next = match (self.lapses, &self.place) {
                (Some(at), _) => at.min(began + SILENT),
                (None, Some(place)) if place.size() > 0 => began + STOPPED,
                _ => until,
            };
            let read = tokio::time::timeout_at(next.min(until), self.more(false)).await;
            if read.is_err() && Instant::now() >= until {
                return Err(Broken::Gone);
            }
            let keeps = if read.is_err() && self.lapses.is_none() { 0 } else { self.arrived() };
            if self.lapses.is_none_or(|at| read.is_err() || Instant::now() >= at) {
                self.lapses = None;
                self.place.iter_mut().for_each(|p| p.shrink_to(keeps));
            }
            if let Ok(read) = read {
                self.has(keeps);
                return read;
            }
        }
    }

    /// The next payload, of at most `max` bytes, whole by `until`, or later if it is long and comes steadily.
    /// `patience`: for a command, how long it may wait for its [`Input::turn`] and for room, which doesn't count.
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
                self.room(larger, patience).await?;
                self.count(larger)?;
            }
            if let Some(mut payload) = with(larger, MUCH_TO_COPY, || self.packets.next(&mut self.plain, max)).map_err(Broken::Protocol)? {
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
                self.lapses = None;
                self.has(size);
                // It is here already, and what held it was counted.
                let _ = self.count(0);
                return Ok(payload);
            }
            // The buffer of a packet that was one of several would be filled again otherwise, all 16 MB of it.
            self.tidy();
            let began = Instant::now();
            self.turn(patience).await;
            if let Some(algorithm) = self.compression {
                if let Some(size) = compress::next_size(&self.raw) {
                    self.room(size, patience).await?;
                    self.count(size)?;
                }
                let size = compress::next_size(&self.raw).unwrap_or(0);
                if with(size, MUCH_TO_PACK, || compress::decode(algorithm, &mut self.frames, &mut self.raw, &mut self.plain)).map_err(Broken::Protocol)? {
                    continue;
                }
            }
            if let Some(size) = self.larger() {
                let into = if self.compression.is_some() { &self.raw } else { &self.plain };
                self.room(size - into.capacity(), patience).await?;
            }
            until += began.elapsed();
            let came = self.came;
            if !self.read(until).await? {
                return Err(Broken::Gone);
            }
            // A thin line is no reason to give up, as long as something comes steadily.
            until += Duration::from_secs_f64((self.came - came) as f64 / STEADY);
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
        (self.taken, self.runs) = (0, 0);
        (self.place, self.lapses) = (None, None);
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
    /// What was collected, as frames, until all of them went.
    framed: Vec<u8>,
    /// So much was packed since others last had the thread for it.
    packed: usize,
    /// So much went of what is going: of `framed`, or of `packets` without compression.
    sent: usize,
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
    /// What its connection computes, while its session is awake or it has a command: sending isn't work.
    pub runs: Option<Arc<Runs>>,
    /// The number of the first packet that isn't sent yet.
    unsent: u8,
    /// The rows it is made of, which whoever sends them has until all are sent.
    pub beside: usize,
    /// What went, as [`Input::came`].
    pub went: u64,
}

impl Output {
    /// Send everything collected. A statement that is stopped drops this wherever it waits for the client: what went
    /// by then is kept count of with each write, and the next flush goes on from there.
    pub async fn flush(&mut self) -> Result<(), crate::Gone> {
        match self.runs.clone() {
            Some(runs) => runs.apart(self.send()).await,
            None => self.send().await,
        }
    }

    async fn send(&mut self) -> Result<(), crate::Gone> {
        if self.gone || self.lost {
            return Err(crate::Gone);
        }
        if !(self.packets.out.is_empty() && self.framed.is_empty()) && !self.is_ours() {
            return Err(crate::Gone);
        }
        loop {
            // Frames have numbers: they are made once, and all of them go before the next.
            if let Some(algorithm) = self.compression && self.framed.is_empty() {
                let size = self.packets.out.len();
                with(size, MUCH_TO_PACK, || compress::encode(algorithm, &mut self.frames, &self.packets.out, &mut self.framed));
                self.packets.out.clear();
                // (A client that takes each piece at once never makes it wait.)
                self.packed += size;
                if self.packed >= MUCH_TO_PACK {
                    self.packed = 0;
                    tokio::task::yield_now().await;
                }
            }
            let data = if self.compression.is_some() { &mut self.framed } else { &mut self.packets.out };
            while self.sent < data.len() {
                let Some(n @ 1..) = taken(self.w.write(&data[self.sent..]), &self.close, self.patience, &self.link).await else {
                    self.gone = true;
                    return Err(crate::Gone);
                };
                self.sent += n;
                self.went += n as u64;
            }
            data.clear();
            self.sent = 0;
            if self.packets.out.is_empty() {
                break;
            }
        }
        self.unsent = self.packets.seq;
        // (TLS has taken the last tens of kilobytes of it, and they may still be here.)
        if taken(self.w.flush(), &self.close, self.patience, &self.link).await.is_none() {
            self.gone = true;
            return Err(crate::Gone);
        }
        // What stays is what isn't counted: compressed, a buffer counts twice.
        let stays = if self.compression.is_some() { LARGE / 2 } else { LARGE };
        for b in [&mut self.packets.out, &mut self.framed] {
            if b.capacity() > stays {
                *b = Vec::new();
            }
        }
        let _ = self.count();
        Ok(())
    }

    /// Where the next packet begins, and its number.
    pub fn end(&self) -> (usize, u8) {
        (self.packets.out.len(), self.packets.seq)
    }

    /// Take back what was collected since the [`Output::end`] was `end`. What has begun to go stays.
    pub fn cut(&mut self, (at, seq): (usize, u8)) {
        if (self.sent..=self.packets.out.len()).contains(&at) {
            self.packets.out.truncate(at);
            self.packets.seq = seq;
        }
    }

    /// Count what waits to be sent.
    pub fn count(&mut self) -> Result<(), Full> {
        let n = self.packets.out.capacity().max(self.packets.out.len());
        // Compressed, it is there twice.
        let n = if self.compression.is_some() { n + n.max(self.framed.len()) } else { n };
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
    /// an error may follow in its place. But not in the middle of a packet: then nothing more goes.
    pub fn take_lost(&mut self) -> bool {
        if self.lost && (self.sent > 0 || !self.framed.is_empty()) {
            self.gone = true;
            return false;
        }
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
            input: Mutex::new(Input { r, raw: BytesMut::new(), plain: BytesMut::new(), packets: Packets::default(), frames: 0, compression: None, share: None, taken: 0, runs: 0, whole: [0; 2], place: None, lapses: None, quiet: QUIET, came: 0 }),
            output: Output { w, packets: Writer::default(), frames: 0, compression: None, framed: Vec::new(), packed: 0, sent: 0, patience: Duration::from_secs(60), link: Link::default(), close, gone: false, share: None, tenure: None, lost: false, runs: None, unsent: 0, beside: 0, went: 0 },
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

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use std::sync::Arc;

    struct Gone;

    impl Tenure for Gone {
        fn ending(&self) -> BoxFuture<'static, ()> {
            Box::pin(std::future::pending())
        }

        fn holds(&self) -> bool {
            false
        }
    }

    /// A database is lost while an answer is on its way: an error follows what went, but not half a packet.
    #[tokio::test]
    async fn no_error_follows_half_a_packet() {
        for (compression, room, follows) in [(None, 3000, true), (None, 10, false), (Some(Algorithm::Zlib), 10, false)] {
            let (mut client, server) = tokio::io::duplex(room);
            let mut wire = Wire::new(Box::new(server), CancellationToken::new());
            wire.compress(compression);
            let output = &mut wire.output;
            output.packets.packet(|o| o.extend_from_slice(b"some that isn't sent in one piece"));
            let went = tokio::time::timeout(Duration::from_millis(20), output.flush()).await.is_ok();
            assert_eq!(went, follows);
            output.packets.packet(|o| o.extend_from_slice(b"more"));
            let tenure: Arc<dyn Tenure> = Arc::new(Gone);
            output.tenure = Some(Arc::downgrade(&tenure));
            assert!(output.flush().await.is_err() && !output.is_ours());
            assert_eq!(output.take_lost(), follows);
            output.packets.packet(|o| o.extend_from_slice(b"an error"));
            assert_eq!(output.flush().await.is_ok(), follows);
            drop(wire);
            let mut got = Vec::new();
            client.read_to_end(&mut got).await.unwrap();
            assert!(if follows { got.ends_with(b"\x08\0\0\x01an error") && !got.ends_with(b"morean error") } else { got.len() == room }, "{got:?}");
        }
    }
}
