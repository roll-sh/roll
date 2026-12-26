//! A connection's allowance until it has signed in, for a protocol carried inside a WebSocket.
//! Bytes are counted as they're read from the socket; past the allowance, reading goes on after
//! the sign-in.

use parking_lot::Mutex;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker, ready};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The most that's read before the sign-in: a login and what carries it.
pub const ALLOWANCE: usize = 128 * 1024;

struct Allowance {
    /// What's left of it; `None` after the sign-in.
    left: Option<usize>,
    reader: Option<Waker>,
}

/// A connection with an [`ALLOWANCE`] until its [`SignedIn`] lifts it.
pub struct Early<S> {
    io: S,
    allowance: Arc<Mutex<Allowance>>,
}

/// Lifts the limit of an [`Early`] connection.
pub struct SignedIn(Arc<Mutex<Allowance>>);

impl<S> Early<S> {
    pub fn new(io: S) -> (Self, SignedIn) {
        let allowance = Arc::new(Mutex::new(Allowance { left: Some(ALLOWANCE), reader: None }));
        (Early { io, allowance: allowance.clone() }, SignedIn(allowance))
    }
}

impl SignedIn {
    pub fn now(self) {
        let mut a = self.0.lock();
        a.left = None;
        let reader = a.reader.take();
        drop(a);
        if let Some(w) = reader {
            w.wake();
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Early<S> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let left = {
            let mut a = this.allowance.lock();
            if a.left == Some(0) {
                a.reader = Some(cx.waker().clone());
                return Poll::Pending;
            }
            a.left
        };
        let Some(left) = left else { return Pin::new(&mut this.io).poll_read(cx, buf) };
        let room = left.min(buf.remaining());
        let mut part = ReadBuf::new(buf.initialize_unfilled_to(room));
        ready!(Pin::new(&mut this.io).poll_read(cx, &mut part))?;
        let n = part.filled().len();
        buf.advance(n);
        if let Some(left) = &mut this.allowance.lock().left {
            *left -= n;
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Early<S> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn what_is_beyond_the_allowance_waits_for_the_sign_in() {
        let (mut client, server) = tokio::io::duplex(1 << 20);
        let (mut conn, signed_in) = Early::new(server);
        client.write_all(&vec![7; ALLOWANCE + 1000]).await.unwrap();
        let mut got = vec![0; ALLOWANCE];
        conn.read_exact(&mut got).await.unwrap();
        // The rest is asked for before the sign-in, and comes with it.
        let rest = tokio::spawn(async move {
            let mut rest = vec![0; 1000];
            conn.read_exact(&mut rest).await.unwrap();
            rest
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!rest.is_finished(), "more than the allowance was read");
        signed_in.now();
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), rest).await.unwrap().unwrap(), vec![7; 1000]);
    }
}
