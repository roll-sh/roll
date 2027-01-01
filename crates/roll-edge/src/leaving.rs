//! How the edge of a node that leaves lets go of the clients of a protocol it only carries (Redis, Postgres):
//! each at a moment when it waits for nothing, one after the other, instead of all at once and in the middle of a command.
//!
//! The edge knows none of these protocols, only who spoke last. Once the listeners stopped accepting ([`Drain::refusing`]),
//! a client goes when the last that moved on its connection was an answer to it, all of it written, and nothing came from it
//! since for a while. To whoever serves the connection it looks as if the client had left: it reads its end, and the other
//! side, if there is one, ends in order. To the client it's an orderly end of the TLS stream and of the connection.
//!
//! - Clients begin to go spread over [`SPREAD`], so that they don't all connect again in one moment.
//! - Each has to be quiet for [`QUIET`]'s times, shorter the longer it is asked for: one that sends its next command a few
//!   milliseconds after an answer goes too.
//! - Who waits for an answer all the time (a blocking read, a stream of pipelined commands) stays until the edge closes what's
//!   left ([`Drain::closing`]), and is cut there. The stop gives them [`GO`].
//!
//! Right before it ends one, it looks at the socket once more for a command that is there and hasn't been read. One that is
//! still on its way then was never passed on: its client hears an end instead of an answer.
//!
//! Postgres says at the end of each answer whether a transaction is open (ReadyForQuery): there a client goes right after an answer
//! that leaves none open ([`Ends::Postgres`]). One in a transaction, or in the middle of a long answer, stays until that's over or the
//! edge closes what's left. One that asks again before it has its answer has to be quiet for a while as well.
//!
//! With several requests on one connection at once (Kafka, CQL) an answer doesn't say that nothing is waited for, but whoever serves it
//! knows ([`Ends::Several`]). There the edge stops reading from the client, in a quiet moment or after [`PATIENCE`] at any byte, and whoever
//! serves it reads an end (another node over its hop too). It does and answers what came whole, and ends its side; only then is the
//! client's connection ended. What the client sent after that moment was never passed on.
//!
//! What it can't see elsewhere: an answer that takes a break longer than that in the middle, a second command on the same
//! connection that is still being worked on (a Redis client that many callers share). For those it is as it was before, a
//! connection that ends.

use crate::drain::{Client, Drain};
use roll_sign_in::Place;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Instant, Sleep};

/// Over so long the clients of a node that leaves begin to go.
const SPREAD: Duration = Duration::from_secs(5);

/// How long a client has to be quiet to go: from its turn on, for so long at a time; the last for good.
const QUIET: [(Duration, Duration); 3] =
    [(Duration::from_secs(1), Duration::from_millis(50)), (Duration::from_secs(1), Duration::from_millis(10)), (Duration::MAX, Duration::from_millis(3))];

/// So long [`Ends::Several`] waits for a moment in which nothing moves, before it stops reading in the middle.
const PATIENCE: Duration = Duration::from_secs(1);

/// How long a stop waits for clients to go. Longer than [`SPREAD`] and the first steps of [`QUIET`]; as long as the queues'
/// clients get, which go beside it (rolld's `stop`).
pub(crate) const GO: Duration = Duration::from_secs(10);

/// How long a client gets to close its side too, once its connection was ended, from when it last took something of what is on its
/// way to it: a slow one gets the rest of its answers (until the edge closes what's left). What it still sends in that time is read
/// and dropped: a socket closed over it would answer with a reset, which can take the last answer from the client.
const GOODBYE: Duration = Duration::from_secs(1);

/// A stream that can say what its socket holds.
pub trait Unread {
    /// Whether something has come that nobody has read.
    fn unread(&self) -> bool;
    /// How much of what was written the client's machine hasn't taken yet, where the system tells.
    fn untaken(&self) -> Option<usize>;
}

impl Unread for tokio_rustls::server::TlsStream<TcpStream> {
    fn unread(&self) -> bool {
        // (Whatever the runtime last heard of the socket: the kernel is asked.)
        let mut b = [std::mem::MaybeUninit::uninit()];
        matches!(socket2::SockRef::from(self.get_ref().0).peek(&mut b), Ok(n) if n > 0)
    }

    #[cfg(target_os = "linux")]
    fn untaken(&self) -> Option<usize> {
        use std::os::fd::AsRawFd;
        let mut n: libc::c_int = 0;
        // SAFETY: the socket is open for as long as it is borrowed here, and the kernel writes one int.
        let asked = unsafe { libc::ioctl(self.get_ref().0.as_raw_fd(), libc::TIOCOUTQ, &mut n) };
        (asked == 0).then_some(n.max(0) as usize)
    }

    #[cfg(target_vendor = "apple")]
    fn untaken(&self) -> Option<usize> {
        use std::os::fd::AsRawFd;
        let (mut n, mut len): (libc::c_int, _) = (0, size_of::<libc::c_int>() as libc::socklen_t);
        // SAFETY: as above.
        let asked = unsafe { libc::getsockopt(self.get_ref().0.as_raw_fd(), libc::SOL_SOCKET, libc::SO_NWRITE, (&raw mut n).cast(), &mut len) };
        (asked == 0).then_some(n.max(0) as usize)
    }

    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    fn untaken(&self) -> Option<usize> {
        None
    }
}

/// Who ends a client's connection when the node leaves, and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ends {
    /// Whoever serves it (the queues tell their clients in their own protocol).
    Served,
    /// The edge, when it's quiet ([`QUIET`]). For a protocol whose clients ask and wait.
    Quiet,
    /// The edge stops reading, and whoever serves it answers what is open and ends it.
    Several,
    /// The edge, after an answer with no transaction open.
    Postgres,
}

/// ReadyForQuery, but for its last byte, which says `I` (idle), `T` (in a transaction) or `E` (in a failed one).
const READY: [u8; 5] = [b'Z', 0, 0, 0, 5];

/// A client's connection, which ends as the module says once its node leaves. Otherwise it is `S`.
pub struct Leaving<S> {
    io: S,
    /// `None`: [`Ends::Served`].
    turn: Option<Box<Turn>>,
    /// Its place among those that haven't signed in ([`crate::listener`]).
    place: Option<Place>,
}

struct Turn {
    /// Counted as long as it is here.
    client: Client,
    /// Returns when the listeners stopped accepting; then when the edge closes what's left.
    phase: Pin<Box<dyn Future<Output = ()> + Send>>,
    /// Its place in [`SPREAD`], and once the listeners stopped, the moment.
    place: Duration,
    begins: Option<Instant>,
    /// When something last moved, once the listeners stopped (before, nobody asks, and it would cost every command two looks at the
    /// clock); and whether what last moved was an answer, all of it.
    moved: Instant,
    answered: bool,
    ends: Ends,
    /// The last bytes for a Postgres client.
    last: [u8; READY.len() + 1],
    /// A Postgres client that has asked again before it had its answer: one ReadyForQuery doesn't say that it waits for nothing.
    several: bool,
    signed_in: bool,
    /// It has had a ReadyForQuery since it last spoke, whatever that says of a transaction.
    ready: bool,
    timer: Pin<Box<Sleep>>,
    /// In the goodbye: what the client hadn't taken when that was looked at last. Only what's written there can make it more.
    untaken: Option<usize>,
    /// Who reads, and is told of the phase: an answer written by another task makes it look again.
    reader: Option<Waker>,
    stage: Stage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Open,
    /// [`Ends::Several`]: who reads was told of the end, and still writes.
    Heard,
    /// The end is being sent: TLS's close_notify, then the socket's.
    Ending,
    /// The client is read until it closes too.
    Ended,
    Over,
}

impl<S> Leaving<S> {
    /// `io`, a client's connection, on a node with `drain`.
    pub(crate) fn new(io: S, drain: &Drain, ends: Ends) -> Self {
        let turn = (ends != Ends::Served).then(|| {
            let d = drain.clone();
            Box::new(Turn {
                client: drain.client(),
                phase: Box::pin(async move { d.clients_turn().await }),
                place: SPREAD.mul_f64(f64::from(u16::from_le_bytes(roll_crypto::random_array())) / f64::from(u16::MAX)),
                begins: None,
                moved: Instant::now(),
                // (It has asked nothing yet, and its first command may be on its way.)
                answered: false,
                ends,
                last: Default::default(),
                several: false,
                signed_in: false,
                ready: false,
                timer: Box::pin(tokio::time::sleep(Duration::ZERO)),
                untaken: None,
                reader: None,
                stage: Stage::Open,
            })
        });
        Self { io, turn, place: None }
    }

    pub(crate) fn with_place(self, place: Place) -> Self {
        Self { place: Some(place), ..self }
    }

    /// Whoever signs the client in says so here ([`Place::signed_in`]); before that its connection ends when its time is over, or when
    /// another needs the place more.
    pub fn place(&self) -> Option<Place> {
        self.place.clone()
    }

    pub fn get_ref(&self) -> &S {
        &self.io
    }
}

impl Turn {
    /// Nothing is there to read: whether the client is to go now. If not, whoever reads is woken when to ask again.
    fn is_now(&mut self, cx: &mut Context<'_>) -> bool {
        let same = self.reader.as_ref().is_some_and(|w| w.will_wake(cx.waker()));
        if !same {
            self.reader = Some(cx.waker().clone());
        }
        if self.begins.is_none() {
            // (At every read of every client, so without the drain's lock once it's known whom to wake.)
            if !self.client.is_refused() && (same || self.phase.as_mut().poll(cx).is_pending()) {
                return false;
            }
            self.begin();
        }
        // The edge closes what's left: at least it ends in order. (Once that has come, the phase isn't asked again.)
        if self.client.is_over() || self.phase.as_mut().poll(cx).is_ready() {
            return true;
        }
        let (now, begins) = (Instant::now(), self.begins.expect("set above"));
        let next = if now < begins {
            begins
        } else if self.ends == Ends::Several {
            let (quiet, latest) = (self.moved + QUIET[0].1, begins + PATIENCE);
            if now >= quiet.min(latest) {
                return true;
            }
            quiet.min(latest)
        } else if !self.answered {
            // It waits for an answer. When that is written, this is asked again.
            return false;
        } else {
            let at_once = self.ends == Ends::Postgres && !self.several;
            let (quiet, until) = if at_once { (Duration::ZERO, None) } else { quiet_at(now - begins) };
            if now - self.moved >= quiet {
                return true;
            }
            until.map_or(self.moved + quiet, |u| (self.moved + quiet).min(begins + u))
        };
        self.timer.as_mut().reset(next);
        if self.timer.as_mut().poll(cx).is_ready() {
            cx.waker().wake_by_ref();
        }
        false
    }

    /// The listeners stopped.
    fn begin(&mut self) {
        let drain = self.client.drain().clone();
        self.begins = Some(drain.refused_at().unwrap_or_else(Instant::now) + self.place);
        self.moved = Instant::now();
        self.phase = Box::pin(async move { drain.closing().await });
    }

    /// It has waited long enough for a quiet moment: whatever comes, nothing more is read.
    fn is_due(&mut self) -> bool {
        if self.ends != Ends::Several {
            return false;
        }
        // (One that sends all the time is never found with nothing to read.)
        if self.begins.is_none() && self.client.is_refused() {
            self.begin();
        }
        self.begins.is_some_and(|b| Instant::now() >= b + PATIENCE)
    }

    /// `b` came from the client.
    fn heard(&mut self, mut b: &[u8]) {
        // (Before its first ReadyForQuery it signs in, by turns.)
        if self.signed_in && !self.several {
            self.several = !self.ready;
            // Of an idle client this begins with a message: how many of them ask for a ReadyForQuery (Query, Sync, FunctionCall)?
            let mut asks = 0;
            while let [kind, l0, l1, l2, l3, ..] = *b {
                asks += usize::from(matches!(kind, b'Q' | b'S' | b'F'));
                b = b.get(1 + u32::from_be_bytes([l0, l1, l2, l3]) as usize..).unwrap_or_default();
            }
            self.several |= asks > 1;
        }
        (self.answered, self.ready) = (false, false);
        if self.begins.is_some() {
            self.moved = Instant::now();
        }
    }

    /// The first `n` bytes of `bufs` went to a Postgres client, and may end an answer that leaves no transaction open.
    fn said(&mut self, bufs: &[io::IoSlice<'_>], mut n: usize) {
        for b in bufs {
            let b = &b[..n.min(b.len())];
            n -= b.len();
            let end = &b[b.len().saturating_sub(self.last.len())..];
            let at = self.last.len() - end.len();
            self.last.copy_within(end.len().., 0);
            self.last[at..].copy_from_slice(end);
        }
        // (What comes after it without a question is a notice, and the client as idle as before.)
        if self.last.starts_with(&READY) {
            self.answered = self.last[READY.len()] == b'I';
            (self.signed_in, self.ready) = (true, true);
        }
    }

    /// Something for the client was written.
    fn wrote(&mut self) {
        if self.begins.is_none() {
            return;
        }
        self.moved = Instant::now();
        if let Some(reader) = &self.reader {
            reader.wake_by_ref();
        }
    }

    fn writes(&self) -> bool {
        matches!(self.stage, Stage::Open | Stage::Heard)
    }

    /// Ready once the client has taken nothing for [`GOODBYE`]. Where the system doesn't tell, it has until the edge closes what's left.
    fn poll_patience(&mut self, io: &impl Unread, cx: &mut Context<'_>) -> Poll<()> {
        let (before, now) = (self.untaken, io.untaken());
        self.untaken = now;
        if now.is_none() {
            return Poll::Pending;
        }
        if now < before {
            self.timer.as_mut().reset(Instant::now() + GOODBYE);
        }
        self.timer.as_mut().poll(cx)
    }

    fn go(&mut self, stage: Stage) {
        self.stage = stage;
        if stage == Stage::Ending {
            self.client.went();
            self.timer.as_mut().reset(Instant::now() + GOODBYE);
        }
    }
}

/// How quiet a client has to be `after` its turn came, and when that changes.
fn quiet_at(after: Duration) -> (Duration, Option<Duration>) {
    let mut until = Duration::ZERO;
    for (lasts, quiet) in QUIET {
        until = until.saturating_add(lasts);
        if after < until {
            return (quiet, (lasts != Duration::MAX).then_some(until));
        }
    }
    (QUIET[QUIET.len() - 1].1, None)
}

fn over() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "this node leaves, and has ended the client's connection")
}

/// Ends a client's connection in order. Ready once the client has closed its side too, or had its time for it.
fn poll_goodbye<S: AsyncRead + AsyncWrite + Unread + Unpin>(io: &mut S, turn: &mut Turn, cx: &mut Context<'_>) -> Poll<()> {
    loop {
        match turn.stage {
            Stage::Open | Stage::Heard => {
                turn.go(Stage::Ending);
                turn.untaken = io.untaken();
            }
            // What was written before goes first, also what TLS still has of it. So that can fill the socket up again as fast as the
            // client takes it: what it took is looked at before.
            Stage::Ending => {
                let over = turn.poll_patience(io, cx);
                let sent = Pin::new(&mut *io).poll_shutdown(cx);
                turn.untaken = io.untaken();
                if sent.is_pending() {
                    ready!(over);
                }
                turn.go(Stage::Ended);
            }
            Stage::Ended => {
                // (Before it's read: one that sends all the time has no more time than others.)
                if turn.poll_patience(io, cx).is_ready() {
                    turn.go(Stage::Over);
                    continue;
                }
                let mut dropped = [0; 1024];
                let mut dropped = ReadBuf::new(&mut dropped);
                match ready!(Pin::new(&mut *io).poll_read(cx, &mut dropped)) {
                    Ok(()) if !dropped.filled().is_empty() => {}
                    _ => turn.go(Stage::Over),
                }
            }
            Stage::Over => return Poll::Ready(()),
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unread + Unpin> AsyncRead for Leaving<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let Self { io, turn, .. } = &mut *self;
        let Some(turn) = turn else { return Pin::new(io).poll_read(cx, out) };
        let ending = if turn.ends == Ends::Several { Stage::Heard } else { Stage::Ending };
        loop {
            let due = turn.is_due();
            match turn.stage {
                // Nothing is taken any more that might not be done.
                Stage::Open if turn.client.is_over() || due => turn.go(ending),
                Stage::Open => {
                    let had = out.filled().len();
                    let read = Pin::new(&mut *io).poll_read(cx, out);
                    if read.is_ready() {
                        if out.filled().len() > had {
                            turn.heard(&out.filled()[had..]);
                        }
                        return read;
                    }
                    if !turn.is_now(cx) {
                        return Poll::Pending;
                    }
                    if !turn.client.is_over() && !due && io.unread() {
                        // (The runtime tells of it any moment, and then it's read.)
                        turn.timer.as_mut().reset(Instant::now() + Duration::from_millis(1));
                        if turn.timer.as_mut().poll(cx).is_ready() {
                            cx.waker().wake_by_ref();
                        }
                        return Poll::Pending;
                    }
                    turn.go(ending);
                }
                // (The rest is for who writes, once it has nothing more to say.)
                _ if turn.ends == Ends::Several => return Poll::Ready(Ok(())),
                _ => return poll_goodbye(io, turn, cx).map(Ok),
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Leaving<S> {
    fn write(&mut self, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>], write: impl FnOnce(Pin<&mut S>, &mut Context<'_>) -> Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        if self.turn.as_ref().is_some_and(|t| !t.writes()) {
            return Poll::Ready(Err(over()));
        }
        let wrote = write(Pin::new(&mut self.io), cx);
        if let Some(turn) = &mut self.turn {
            match &wrote {
                Poll::Ready(Ok(n)) => {
                    if turn.ends == Ends::Postgres {
                        turn.said(bufs, *n);
                    } else {
                        turn.answered = *n == bufs.iter().map(|b| b.len()).sum::<usize>();
                    }
                    turn.wrote();
                }
                // The client doesn't take it yet.
                Poll::Pending => turn.answered &= turn.ends == Ends::Postgres,
                Poll::Ready(Err(_)) => {}
            }
        }
        wrote
    }
}

impl<S: AsyncRead + AsyncWrite + Unread + Unpin> AsyncWrite for Leaving<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        self.write(cx, &[io::IoSlice::new(b)], |io, cx| io.poll_write(cx, b))
    }
    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        self.write(cx, bufs, |io, cx| io.poll_write_vectored(cx, bufs))
    }
    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &self.turn {
            Some(t) if !t.writes() => Poll::Ready(Ok(())),
            _ => Pin::new(&mut self.io).poll_flush(cx),
        }
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Self { io, turn, .. } = &mut *self;
        match turn {
            // All is answered, or whoever serves it ends it by itself on a node that leaves. (The client has nearly always sent something
            // meanwhile that nobody read.)
            Some(t) if t.ends == Ends::Several && (t.stage != Stage::Open || t.client.is_refused()) => poll_goodbye(io, t, cx).map(Ok),
            Some(t) if t.stage != Stage::Open => Poll::Ready(Ok(())),
            _ => Pin::new(io).poll_shutdown(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

    /// A client's connection in memory, whose socket may have something that nobody has read yet.
    struct Mem(DuplexStream, Arc<AtomicBool>);

    impl Unread for Mem {
        fn unread(&self) -> bool {
            self.1.load(Ordering::SeqCst)
        }
        fn untaken(&self) -> Option<usize> {
            Some(0)
        }
    }
    impl AsyncRead for Mem {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, out)
        }
    }
    impl AsyncWrite for Mem {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, b)
        }
        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(cx)
        }
        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    fn pair(drain: &Drain) -> (Leaving<Mem>, DuplexStream, Arc<AtomicBool>) {
        pair_of(drain, Ends::Quiet)
    }

    fn pair_of(drain: &Drain, ends: Ends) -> (Leaving<Mem>, DuplexStream, Arc<AtomicBool>) {
        let (near, far) = tokio::io::duplex(1 << 10);
        let unread = Arc::new(AtomicBool::new(false));
        (Leaving::new(Mem(near, unread.clone()), drain, ends), far, unread)
    }

    /// A client that asked for something and has its answer.
    async fn had_an_answer(drain: &Drain) -> (Leaving<Mem>, DuplexStream, Arc<AtomicBool>) {
        let (mut io, mut client, unread) = pair(drain);
        client.write_all(b"?").await.unwrap();
        io.read_u8().await.unwrap();
        io.write_all(b"!").await.unwrap();
        client.read_u8().await.unwrap();
        (io, client, unread)
    }

    /// Stops a drain whose products have nothing to do; how long that took.
    async fn stop(drain: Drain) -> Duration {
        let began = Instant::now();
        drain.stop(Duration::ZERO, Duration::ZERO, async {}).await;
        began.elapsed()
    }

    /// Commands a few milliseconds after the last answer, each worked on for longer than that, or answered in two halves with a pause
    /// between them, and passed on to another node: every client goes, at a time of its own, with an answer to all that was passed on.
    #[tokio::test(start_paused = true)]
    async fn clients_go_one_by_one_between_two_commands() {
        for (work, pause, think) in [(20, 0, 5), (1, 30, 200)] {
            let drain = Drain::new();
            let mut ends = Vec::new();
            for _ in 0..50 {
                let (mut io, mut client, _) = pair(&drain);
                let (mut hop, mut owner) = tokio::io::duplex(1 << 10);
                tokio::spawn(async move { roll_net::both_ways::both_ways(&mut io, &mut hop).await });
                let taken = tokio::spawn(async move {
                    let mut taken = 0;
                    while owner.read_u8().await.is_ok() {
                        taken += 1;
                        for (after, half) in [(work, b"a"), (pause, b"b")] {
                            tokio::time::sleep(Duration::from_millis(after)).await;
                            let _ = owner.write_all(half).await;
                        }
                    }
                    taken
                });
                ends.push(tokio::spawn(async move {
                    let mut answered = 0;
                    while client.write_all(b"?").await.is_ok() && client.read_exact(&mut [0; 2]).await.is_ok() {
                        answered += 1;
                        tokio::time::sleep(Duration::from_millis(think)).await;
                    }
                    let at = Instant::now();
                    drop(client);
                    (at, answered, taken.await.unwrap())
                }));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            let (began, stopped) = (Instant::now(), tokio::spawn(stop(drain)));
            let mut at = Vec::new();
            for e in ends {
                let (end, answered, taken) = e.await.unwrap();
                assert_eq!(answered, taken, "answered, and passed on");
                at.push((end - began).as_secs_f64());
            }
            at.sort_by(f64::total_cmp);
            assert!(at[49] < GO.as_secs_f64(), "none is left for the end: {at:?}");
            assert!(at[40] - at[10] > 1.0, "not all in one moment: {at:?}");
            assert!(stopped.await.unwrap() < GO, "nobody is waited for any longer");
        }
    }

    /// Who waits for an answer all the time stays to the end, and hears of it then; also a client that hasn't asked for anything yet. So
    /// does one whose next command is there and hasn't been read, until it is.
    #[tokio::test(start_paused = true)]
    async fn who_waits_for_an_answer_stays() {
        let drain = Drain::new();
        let (mut io, mut client, _) = pair(&drain);
        client.write_all(b"?").await.unwrap();
        assert_eq!(io.read_u8().await.unwrap(), b'?');
        let waits = tokio::spawn(async move { (io.read(&mut [0; 1]).await.unwrap(), Instant::now()) });
        let (mut other, _client, unread) = had_an_answer(&drain).await;
        unread.store(true, Ordering::SeqCst);
        let has_more = tokio::spawn(async move { (other.read(&mut [0; 1]).await.unwrap(), Instant::now()) });
        let (mut new, _new, _) = pair(&drain);
        let is_new = tokio::spawn(async move { new.read(&mut [0; 1]).await.unwrap() });
        // (And one where something comes in the very moment of the end.)
        let (mut third, _third, unread_to_the_end) = had_an_answer(&drain).await;
        unread_to_the_end.store(true, Ordering::SeqCst);
        let at_the_end = tokio::spawn(async move { third.read(&mut [0; 1]).await.unwrap() });
        let began = Instant::now();
        let stopped = tokio::spawn(stop(drain));
        tokio::time::sleep(SPREAD + Duration::from_secs(3)).await;
        assert!(!waits.is_finished() && !has_more.is_finished() && !is_new.is_finished());
        unread.store(false, Ordering::SeqCst);
        let (n, at) = has_more.await.unwrap();
        assert!(n == 0 && at - began < GO);
        let mut end = Vec::new();
        client.read_to_end(&mut end).await.expect("an end in order");
        drop(client);
        let (n, at) = waits.await.unwrap();
        assert!(n == 0 && end.is_empty() && at - began >= GO, "{:?}", at - began);
        assert_eq!(at_the_end.await.expect("it is told too"), 0);
        assert_eq!(is_new.await.unwrap(), 0);
        assert!(stopped.await.unwrap() < GO + Duration::from_secs(1));
    }

    const DONE: &[u8] = b"C\0\0\0\x0bUPDATE\0Z\0\0\0\x05";

    /// Asks, and is answered with `answer`, written in two parts.
    async fn ask(io: &mut Leaving<Mem>, client: &mut DuplexStream, answer: &[u8], cut: usize) {
        client.write_all(b"Q").await.unwrap();
        io.read_u8().await.unwrap();
        io.write_all(&answer[..cut]).await.unwrap();
        io.write_all(&answer[cut..]).await.unwrap();
    }

    /// A Postgres client goes after an answer that leaves no transaction open, wherever its bytes are cut in two, and not before.
    #[tokio::test(start_paused = true)]
    async fn a_postgres_client_goes_when_no_transaction_is_open() {
        for cut in 1..=DONE.len() {
            let drain = Drain::new();
            let (mut io, mut client, _) = pair_of(&drain, Ends::Postgres);
            ask(&mut io, &mut client, &[DONE, b"T"].concat(), cut).await;
            let began = Instant::now();
            let stopped = tokio::spawn(stop(drain));
            let mut b = [0; 1];
            assert!(tokio::time::timeout(SPREAD * 3 / 2, io.read(&mut b)).await.is_err(), "it went with a transaction open");
            ask(&mut io, &mut client, &[DONE, b"I"].concat(), cut).await;
            assert!(!io.turn.as_ref().unwrap().several, "it asks and waits");
            assert!(io.read(&mut b).await.unwrap() == 0 && began.elapsed() < GO, "it is idle, and stays");
            drop((io, client));
            stopped.await.unwrap();
        }
    }

    /// Rows that come slowly, with breaks longer than any quiet moment, all arrive, and then the client goes.
    #[tokio::test(start_paused = true)]
    async fn a_postgres_client_gets_all_of_a_slow_answer() {
        let drain = Drain::new();
        let (mut io, mut client, _) = pair_of(&drain, Ends::Postgres);
        let (mut hop, mut owner) = tokio::io::duplex(1 << 10);
        client.write_all(b"Q").await.unwrap();
        let passes = tokio::spawn(async move { roll_net::both_ways::both_ways(&mut io, &mut hop).await });
        let began = Instant::now();
        let stopped = tokio::spawn(stop(drain));
        owner.read_u8().await.unwrap();
        for _ in 0..70 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            owner.write_all(b"D\0\0\0\x0a\0\x01\0\0\0").await.unwrap();
        }
        owner.write_all(&[DONE, b"I"].concat()).await.unwrap();
        let mut got = Vec::new();
        client.read_to_end(&mut got).await.unwrap();
        assert!(got.len() == 70 * 10 + DONE.len() + 1 && got.ends_with(b"I") && began.elapsed() < GO, "{}", got.len());
        drop((client, owner));
        let _ = passes.await.unwrap();
        stopped.await.unwrap();
    }

    /// An idle client goes at its turn also where the node fails its health check long before, and whoever reads from it isn't in the
    /// task that waits for the end of the time.
    #[tokio::test(start_paused = true)]
    async fn an_idle_client_hears_of_its_turn_after_a_delay() {
        let drain = Drain::new();
        let (mut io, _client, _) = had_an_answer(&drain).await;
        let reads = tokio::spawn(async move { io.read(&mut [0; 1]).await.unwrap() });
        tokio::time::sleep(Duration::from_secs(1)).await;
        let began = Instant::now();
        let delay = Duration::from_secs(40);
        let stopped = tokio::spawn({
            let drain = drain.clone();
            async move { drain.stop(delay, Duration::ZERO, async {}).await }
        });
        assert_eq!(reads.await.unwrap(), 0);
        assert!(began.elapsed() < delay + SPREAD + Duration::from_secs(3), "{:?}", began.elapsed());
        stopped.await.unwrap();
    }

    /// A Postgres client with two queries under way gets both answers, whether they came together or one after the other.
    #[tokio::test(start_paused = true)]
    async fn a_postgres_client_with_two_queries_gets_both_answers() {
        const QUERY: &[u8] = b"Q\0\0\0\x0bCOMMIT\0";
        for together in [true, false] {
            let drain = Drain::new();
            let (mut io, mut client, _) = pair_of(&drain, Ends::Postgres);
            let done = [DONE, b"I"].concat();
            ask(&mut io, &mut client, &done, 1).await;
            let (mut hop, mut owner) = tokio::io::duplex(1 << 10);
            let passes = tokio::spawn(async move { roll_net::both_ways::both_ways(&mut io, &mut hop).await });
            let stopped = tokio::spawn(stop(drain));
            let (mut asked, mut got) = (0, vec![0; done.len()]);
            client.read_exact(&mut got).await.unwrap();
            // Two at a time, again and again: the second is worked on for a while after the first is answered.
            while client.write_all(&[QUERY, if together { QUERY } else { b"" }].concat()).await.is_ok() {
                if !together {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    client.write_all(QUERY).await.unwrap();
                }
                let mut b = vec![0; 2 * QUERY.len()];
                if owner.read_exact(&mut b).await.is_err() {
                    break;
                }
                asked += 2;
                for _ in 0..2 {
                    owner.write_all(&done).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                client.read_exact(&mut got).await.expect("the first answer");
                client.read_exact(&mut got).await.expect("the second answer");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(asked > 2, "{asked}");
            drop((client, owner));
            let _ = passes.await.unwrap();
            stopped.await.unwrap();
        }
    }

    /// Clients with up to eight requests open all the time, sometimes a slow one, of a node that passes them on: each ends in its time, with
    /// an answer to every request that was passed on, though it goes on sending all along.
    #[tokio::test(start_paused = true)]
    async fn clients_with_several_requests_open_get_every_answer() {
        for every in [Duration::from_millis(5), Duration::ZERO] {
            let drain = Drain::new();
            let mut all = Vec::new();
            for _ in 0..20 {
                let (mut io, client, _) = pair_of(&drain, Ends::Several);
                let (mut hop, owner) = tokio::io::duplex(1 << 10);
                tokio::spawn(async move { roll_net::both_ways::both_ways(&mut io, &mut hop).await });
                // Answers in order, each 30 ms after it came, the slow one after 2 s. At the end of what comes it answers what it has, and ends.
                let taken = tokio::spawn(async move {
                    let (mut from, mut to) = tokio::io::split(owner);
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                    let answers = tokio::spawn(async move {
                        while let Some((at, b)) = rx.recv().await {
                            tokio::time::sleep_until(at).await;
                            to.write_u8(b).await.unwrap();
                        }
                        to.shutdown().await.unwrap();
                    });
                    let mut taken = 0u32;
                    while let Ok(b) = from.read_u8().await {
                        taken += 1;
                        tx.send((Instant::now() + Duration::from_millis(if b == b's' { 2000 } else { 30 }), b)).unwrap();
                    }
                    drop(tx);
                    answers.await.unwrap();
                    taken
                });
                let (mut answers, mut asks) = tokio::io::split(client);
                let free = Arc::new(tokio::sync::Semaphore::new(8));
                let may = free.clone();
                let sends = tokio::spawn(async move {
                    let mut n = 0u32;
                    loop {
                        may.acquire().await.unwrap().forget();
                        if asks.write_all(if n % 1000 == 999 { b"s" } else { b"q" }).await.is_err() {
                            return;
                        }
                        n += 1;
                        if !every.is_zero() {
                            tokio::time::sleep(every).await;
                        }
                    }
                });
                all.push(tokio::spawn(async move {
                    let mut answered = 0u32;
                    while answers.read_u8().await.is_ok() {
                        answered += 1;
                        free.add_permits(1);
                    }
                    let at = Instant::now();
                    sends.abort();
                    (at, answered, taken.await.unwrap())
                }));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            let (began, stopped) = (Instant::now(), tokio::spawn(stop(drain)));
            for one in all {
                let (at, answered, taken) = one.await.unwrap();
                assert!(taken > 10 && answered == taken, "{answered} answered of {taken}");
                assert!(at - began < SPREAD + PATIENCE + Duration::from_millis(2500), "{:?}", at - began);
            }
            assert!(stopped.await.unwrap() < GO);
        }
    }

    /// One whose requests rest for a moment goes then, and one that whoever serves it never answers is cut with the rest.
    #[tokio::test(start_paused = true)]
    async fn a_client_with_a_request_that_takes_for_ever_is_cut_at_the_end() {
        let drain = Drain::new();
        let (mut io, mut client, _) = pair_of(&drain, Ends::Several);
        let served = tokio::spawn({
            let drain = drain.clone();
            async move {
                let conn = async {
                    let mut b = [0; 8];
                    while io.read(&mut b).await.unwrap() > 0 {}
                    std::future::pending::<()>().await
                };
                drain.until_cut(conn).await
            }
        });
        client.write_all(b"?").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let took = stop(drain).await;
        assert!(served.await.unwrap().is_none() && took >= GO && took < GO + Duration::from_secs(1), "{took:?}");
        assert_eq!(client.read(&mut [0; 1]).await.unwrap(), 0);
    }
}
