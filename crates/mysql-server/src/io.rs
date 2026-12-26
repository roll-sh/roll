//! A connection's bytes: packets in, packets out, compressed or not, with a slow reader waited for.

use bytes::{Bytes, BytesMut};
use mysql_proto::compress::{self, Algorithm};
use mysql_proto::{Error, Packets, Writer};
use crate::peers::Share;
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

/// Why no payload came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Broken {
    /// The client left, or went quiet in the middle of a packet.
    Gone,
    Protocol(Error),
    /// The connections of its database hold too much already.
    Full,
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
    pub share: Option<Share>,
    /// The length of the command that runs: counted until [`Input::restart`], or until the next is read.
    pub taken: usize,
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
            into.reserve(READ);
            self.r.read_buf(into).await
        };
        self.count(0)?;
        Ok(n.map_err(|_| Broken::Gone)? > 0)
    }

    /// Count the buffers and `more`, unless they are small: every connection may have small ones.
    fn count(&mut self, more: usize) -> Result<(), Broken> {
        let n = self.raw.capacity() + self.plain.capacity() + self.packets.held() + self.taken + more;
        let counted = self.share.as_mut().is_none_or(|s| s.set(if n <= 3 * READ { 0 } else { n }));
        if counted { Ok(()) } else { Err(Broken::Full) }
    }

    /// Whether something was read that nobody has taken.
    pub fn waits(&self) -> bool {
        !self.plain.is_empty() || !self.raw.is_empty()
    }

    /// The next payload, of at most `max` bytes, whole by `until`.
    pub async fn recv(&mut self, max: usize, until: Instant) -> Result<Bytes, Broken> {
        loop {
            if self.compression.is_some()
                && let Some(seq) = self.plain.get(3)
            {
                // Frames have numbers of their own; clients count the packets in them as they like.
                self.packets.seq = *seq;
            }
            if let Some(payload) = self.packets.next(&mut self.plain, max).map_err(Broken::Protocol)? {
                self.taken = payload.len();
                // It is here already, and what held it was counted.
                let _ = self.count(0);
                return Ok(payload);
            }
            if let Some(algorithm) = self.compression {
                if let Some(size) = compress::next_size(&self.raw) {
                    self.count(size)?;
                }
                if compress::decode(algorithm, &mut self.frames, &mut self.raw, &mut self.plain).map_err(Broken::Protocol)? {
                    continue;
                }
            }
            if !tokio::time::timeout_at(until, self.more(false)).await.map_err(|_| Broken::Gone)?? {
                return Err(Broken::Gone);
            }
        }
    }

    /// A new command begins: numbers start again. (Not the frames', if it came in the last one's frame.)
    pub fn restart(&mut self) {
        self.packets.seq = 0;
        self.taken = 0;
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
    /// Nobody waits for a client that is being closed.
    pub close: CancellationToken,
    pub gone: bool,
}

impl Output {
    /// Send everything collected.
    pub async fn flush(&mut self) -> Result<(), crate::Gone> {
        if self.gone {
            return Err(crate::Gone);
        }
        let mut data = &self.packets.out[..];
        if let Some(algorithm) = self.compression {
            self.framed.clear();
            compress::encode(algorithm, &mut self.frames, data, &mut self.framed);
            data = &self.framed;
        }
        while !data.is_empty() {
            let sent = tokio::select! {
                biased;
                r = tokio::time::timeout(self.patience, self.w.write(data)) => r.ok().and_then(Result::ok).unwrap_or(0),
                _ = self.close.cancelled() => 0,
            };
            if sent == 0 {
                self.gone = true;
                return Err(crate::Gone);
            }
            data = &data[sent..];
        }
        if self.w.flush().await.is_err() {
            self.gone = true;
            return Err(crate::Gone);
        }
        self.packets.out.clear();
        Ok(())
    }

    /// Answer the command whose last packet had the number before `seq`, its last frame that before
    /// `frames`.
    pub fn answer(&mut self, seq: u8, frames: u8) {
        self.packets.seq = seq;
        self.frames = frames;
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
            input: Mutex::new(Input { r, raw: BytesMut::new(), plain: BytesMut::new(), packets: Packets::default(), frames: 0, compression: None, share: None, taken: 0 }),
            output: Output { w, packets: Writer::default(), frames: 0, compression: None, framed: Vec::new(), patience: Duration::from_secs(60), close, gone: false },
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
    }

    /// Send one payload and wait for the answer.
    pub async fn ask(&mut self, fill: impl FnOnce(&mut Vec<u8>), max: usize) -> Result<Bytes, Broken> {
        self.output.packets.packet(fill);
        self.output.flush().await.map_err(|_| Broken::Gone)?;
        let input = self.input.get_mut();
        input.packets.seq = self.output.packets.seq;
        input.frames = self.output.frames;
        let payload = tokio::select! {
            p = input.recv(max, Instant::now() + Duration::from_secs(30)) => p?,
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
        let _ = self.output.w.shutdown().await;
        let input = self.input.get_mut();
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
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
