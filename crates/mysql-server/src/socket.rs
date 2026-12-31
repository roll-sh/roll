//! A client's socket, and whether anybody is still at its other end.
//!
//! A client that vanished without a word (its machine or network gone) is noticed by keepalive within two
//! minutes, but only while nothing is on its way to it. With an answer on its way TCP sends that again and
//! again, for a quarter of an hour, and meanwhile its session keeps its transaction and its locks. So
//! whoever holds something for a client looks now and then ([`Link::heard`]). `TCP_USER_TIMEOUT` is no
//! help: it also ends a connection whose client is there and reads slowly.

use parking_lot::Mutex;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

/// A client's system says something at least every 60 seconds while it is there ([`crate::prepare_socket`]). When it has
/// no room for more it is asked again less and less often, in the end every 120 seconds, which is the most Linux waits
/// (`TCP_RTO_MAX`), and a little: 120.8 seconds of silence were measured from a client that was there. So this is
/// more than that, with something to spare for a slow network and a busy machine.
const SILENCE: Duration = Duration::from_secs(150);
/// Questions without an answer. (One may just be on its way, and one may get lost.)
const PROBES: u8 = 3;

/// What the client at the other end has acknowledged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// All that was sent to it.
    All,
    /// Not everything yet.
    Waiting,
    /// Not everything, and it says nothing at all any more.
    Gone,
}

trait Look: Send + Sync {
    fn look(&self) -> Heard;
    fn has_closed(&self) -> bool;
    fn has_unread(&self) -> bool;
}

/// What a [`Link`] is told by somebody else.
struct Told<H, C, U>(H, C, U);

impl<H: Fn() -> Heard + Send + Sync, C: Fn() -> bool + Send + Sync, U: Fn() -> bool + Send + Sync> Look for Told<H, C, U> {
    fn look(&self) -> Heard {
        self.0()
    }

    fn has_closed(&self) -> bool {
        self.1()
    }

    fn has_unread(&self) -> bool {
        self.2()
    }
}

/// Tells of a connection's other end, without asking it.
#[derive(Clone, Default)]
pub struct Link(Option<Arc<dyn Look>>);

impl Link {
    /// `heard`, `has_closed` and `has_unread` are what the functions of these names say.
    pub fn new(heard: impl Fn() -> Heard + Send + Sync + 'static, has_closed: impl Fn() -> bool + Send + Sync + 'static, has_unread: impl Fn() -> bool + Send + Sync + 'static) -> Link {
        Link(Some(Arc::new(Told(heard, has_closed, has_unread))))
    }

    /// One of which nothing is known says that all is well: whoever is at its end watches over it.
    pub fn heard(&self) -> Heard {
        self.0.as_ref().map_or(Heard::All, |l| l.look())
    }

    pub fn is_gone(&self) -> bool {
        self.heard() == Heard::Gone
    }

    /// The other end has closed the connection, or its half: what whoever reads finds out at the end of what was sent.
    /// This is for a statement that computes, when nobody reads: it asks the kernel, and takes nothing. One that is
    /// silent, or slow, or has sent more than was read hasn't closed. Nor has it yet when it sent more than the sockets
    /// take: its end waits behind that. (A reset doesn't.) `false` if nothing is known.
    pub fn has_closed(&self) -> bool {
        self.0.as_ref().is_some_and(|l| l.has_closed())
    }

    /// Something it sent is here, and nobody has read it yet: on a busy machine that takes a while, and who closes the
    /// connection meanwhile leaves a command without an answer. `false` if nothing is known.
    pub fn has_unread(&self) -> bool {
        self.0.as_ref().is_some_and(|l| l.has_unread())
    }
}

/// A client's TCP connection that a [`Link`] can look at while it is somewhere under TLS, in two halves.
pub struct Socket {
    io: TcpStream,
    open: Arc<Open>,
}

/// A socket's number, for as long as it is open: it may be another's after that.
struct Open(Mutex<Option<std::os::fd::RawFd>>);

impl Look for Open {
    fn look(&self) -> Heard {
        self.0.lock().map_or(Heard::Gone, look)
    }

    fn has_closed(&self) -> bool {
        // SAFETY: it is open while its number is locked.
        self.0.lock().is_none_or(|fd| has_closed(unsafe { BorrowedFd::borrow_raw(fd) }))
    }

    fn has_unread(&self) -> bool {
        // SAFETY: it is open while its number is locked.
        self.0.lock().is_some_and(|fd| has_unread(unsafe { BorrowedFd::borrow_raw(fd) }))
    }
}

impl Socket {
    /// It is set up as [`crate::prepare_socket`] says.
    pub fn new(io: TcpStream) -> (Socket, Link) {
        crate::prepare_socket(&io);
        let open = Arc::new(Open(Mutex::new(Some(io.as_raw_fd()))));
        let link = Link(Some(open.clone()));
        (Socket { io, open }, link)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        // Before `io` goes, and not while somebody looks.
        *self.open.0.lock() = None;
    }
}

/// [`Link::has_closed`] of a TCP connection: a FIN came, or a reset, or keepalive gave it up.
#[cfg(target_os = "linux")]
pub fn has_closed(fd: BorrowedFd<'_>) -> bool {
    let mut asked = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLRDHUP, revents: 0 };
    // SAFETY: one `pollfd`, which is written to; it doesn't wait.
    unsafe { libc::poll(&mut asked, 1, 0) == 1 && asked.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0 }
}

#[cfg(not(target_os = "linux"))]
pub fn has_closed(_: BorrowedFd<'_>) -> bool {
    false
}

/// [`Link::has_unread`] of a TCP connection.
pub fn has_unread(fd: BorrowedFd<'_>) -> bool {
    let mut unread: libc::c_int = 0;
    // SAFETY: the socket is open, and this writes one number.
    unsafe { libc::ioctl(fd.as_raw_fd(), libc::FIONREAD, &mut unread) == 0 && unread > 0 }
}

#[cfg(target_os = "linux")]
fn look(fd: std::os::fd::RawFd) -> Heard {
    use std::mem::{offset_of, size_of, zeroed};
    // SAFETY: the socket is open for as long as its number is locked ([`Open`]); both calls write into what they are
    // given, of the size that is said.
    let (queued, info, len) = unsafe {
        let mut queued: libc::c_int = 0;
        if libc::ioctl(fd, libc::TIOCOUTQ, &mut queued) != 0 {
            return Heard::All;
        }
        let mut info: libc::tcp_info = zeroed();
        let mut len = size_of::<libc::tcp_info>() as libc::socklen_t;
        if libc::getsockopt(fd, libc::IPPROTO_TCP, libc::TCP_INFO, (&raw mut info).cast(), &mut len) != 0 {
            len = 0;
        }
        (queued, info, len as usize)
    };
    // (A kernel may know less than this asks for: then nobody is said to be gone.)
    let silent = if len < offset_of!(libc::tcp_info, tcpi_last_ack_recv) + 4 { 0 } else { info.tcpi_last_ack_recv };
    judge(queued > 0, info.tcpi_unacked, info.tcpi_probes, Duration::from_millis(silent.into()))
}

#[cfg(not(target_os = "linux"))]
fn look(_: std::os::fd::RawFd) -> Heard {
    Heard::All
}

/// `queued`: some of what was written isn't acknowledged. `unacked`: segments on their way. There are none while the
/// client takes no more, nor when this machine itself can't send: then it is asked with `probes`, which are those
/// without an answer. `silent`: since it last said anything.
#[cfg(any(target_os = "linux", test))]
fn judge(queued: bool, unacked: u32, probes: u8, silent: Duration) -> Heard {
    match queued {
        false => Heard::All,
        true if silent > SILENCE && (unacked > 0 || probes >= PROBES) => Heard::Gone,
        true => Heard::Waiting,
    }
}

impl AsyncRead for Socket {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, out)
    }
}

impl AsyncWrite for Socket {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, b)
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[std::io::IoSlice<'_>]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, b)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// What Linux 6.12 said of real connections, one after another (two network namespaces, the way between
    /// them cut or not).
    #[test]
    fn only_who_says_nothing_is_gone() {
        let s = Duration::from_secs;
        // An answer to a client whose network is gone; and one that this machine can't even send.
        assert_eq!((judge(true, 1, 0, s(60)), judge(true, 1, 0, s(151))), (Heard::Waiting, Heard::Gone));
        assert_eq!((judge(true, 0, 7, s(60)), judge(true, 0, 8, s(151))), (Heard::Waiting, Heard::Gone));
        // One that reads slowly is asked every two minutes in the end, and answers.
        assert_eq!((judge(true, 0, 0, s(119)), judge(true, 0, 1, s(151))), (Heard::Waiting, Heard::Waiting));
        // Its system had no room for what came, and dropped it.
        assert_eq!(judge(true, 1, 0, s(121)), Heard::Waiting);
        // One that owes nothing, for however long: keepalive asks that one.
        assert_eq!(judge(false, 0, 3, s(4000)), Heard::All);
    }

    #[tokio::test]
    async fn what_a_client_has_acknowledged() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (mut socket, link) = Socket::new(listener.accept().await.unwrap().0);
        assert_eq!(link.heard(), Heard::All);
        socket.write_all(b"an answer").await.unwrap();
        client.read_exact(&mut [0; 9]).await.unwrap();
        let all = async { while link.heard() != Heard::All { tokio::time::sleep(Duration::from_millis(5)).await } };
        tokio::time::timeout(Duration::from_secs(5), all).await.expect("it has all of it");
        // It takes no more.
        while tokio::time::timeout(Duration::from_millis(300), socket.write_all(&[0; 1 << 16])).await.is_ok() {}
        // (gVisor doesn't tell.)
        if !std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|v| v.contains("gvisor")) {
            assert_eq!(link.heard(), Heard::Waiting);
        }
        assert!(!link.has_closed());
        drop(socket);
        assert_eq!(link.heard(), Heard::Gone);
    }

    /// Who only says nothing, or has sent what nobody read yet, is there; who closed isn't, whatever is unread.
    #[tokio::test]
    async fn who_has_closed_and_who_is_only_silent() {
        for (sends, how) in [(0, "close"), (0, "half"), (0, "reset"), (100_000, "close"), (100_000, "half")] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
            let (_socket, link) = Socket::new(listener.accept().await.unwrap().0);
            client.write_all(&vec![7; sends]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!link.has_closed(), "{how} after {sends}");
            let kept = match how {
                "half" => {
                    client.shutdown().await.unwrap();
                    Some(client)
                }
                how => {
                    if how == "reset" {
                        socket2::SockRef::from(&client).set_linger(Some(Duration::ZERO)).unwrap();
                    }
                    drop(client);
                    None
                }
            };
            let heard = async { while !link.has_closed() { tokio::time::sleep(Duration::from_millis(1)).await } };
            tokio::time::timeout(Duration::from_secs(5), heard).await.unwrap_or_else(|_| panic!("{how} after {sends}"));
            drop(kept);
        }
        assert!(!Link::default().has_closed());
    }
}
