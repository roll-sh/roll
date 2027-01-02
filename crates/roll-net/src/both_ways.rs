//! Passing one connection on to another, both ways.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

/// How much was passed on so far, to `b` and to `a`. Anybody may look while it goes on, and it stays right however that ends.
#[derive(Debug, Default)]
pub struct Passed {
    to_b: AtomicU64,
    to_a: AtomicU64,
}

impl Passed {
    pub fn so_far(&self) -> (u64, u64) {
        (self.to_b.load(Relaxed), self.to_a.load(Relaxed))
    }
}

/// Counts what is written.
struct Counts<'a, W>(W, &'a AtomicU64);

impl<W: AsyncWrite + Unpin> AsyncWrite for Counts<'_, W> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        let n = ready!(Pin::new(&mut self.0).poll_write(cx, b))?;
        // (Nobody else writes here.)
        self.1.store(self.1.load(Relaxed) + n as u64, Relaxed);
        Poll::Ready(Ok(n))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// Passes what comes from `a` on to `b` and the other way round, until both have ended or one fails. How much went to `b`, and to `a`. Both
/// ways have their turn. When one side ends the other is told so, and may go on.
pub async fn both_ways<A, B>(a: &mut A, b: &mut B) -> io::Result<(u64, u64)>
where
    A: AsyncRead + AsyncWrite + Unpin + ?Sized,
    B: AsyncRead + AsyncWrite + Unpin + ?Sized,
{
    let passed = Passed::default();
    counted(a, b, &passed).await.map(|()| passed.so_far())
}

/// [`both_ways`], which counts in `passed` as it goes.
pub async fn counted<A, B>(a: &mut A, b: &mut B, passed: &Passed) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin + ?Sized,
    B: AsyncRead + AsyncWrite + Unpin + ?Sized,
{
    let ((mut from_a, to_a), (mut from_b, to_b)) = (tokio::io::split(a), tokio::io::split(b));
    let (mut to_a, mut to_b) = (Counts(to_a, &passed.to_a), Counts(to_b, &passed.to_b));
    let there = async {
        tokio::io::copy(&mut from_a, &mut to_b).await?;
        to_b.shutdown().await
    };
    let back = async {
        tokio::io::copy(&mut from_b, &mut to_a).await?;
        to_a.shutdown().await
    };
    // (Each time another one of them is first.)
    tokio::try_join!(there, back).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll, ready};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, ReadBuf, duplex};
    use tokio::task::coop::poll_proceed;

    /// Sends without an end. (As with a socket, each read counts for what the task may do at a time.)
    struct Floods<S>(S);

    impl<S: AsyncRead + Unpin> AsyncRead for Floods<S> {
        fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, b: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            ready!(poll_proceed(cx)).made_progress();
            b.put_slice(&[1; 1000]);
            Poll::Ready(Ok(()))
        }
    }

    impl<S: AsyncWrite + Unpin> AsyncWrite for Floods<S> {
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

    /// Takes all it's given, and has something to say.
    struct Takes<S>(S);

    impl<S: AsyncRead + Unpin> AsyncRead for Takes<S> {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, b)
        }
    }

    impl<S: Unpin> AsyncWrite for Takes<S> {
        fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
            ready!(poll_proceed(cx)).made_progress();
            Poll::Ready(Ok(b.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn who_sends_all_the_time_is_answered() {
        let ((client, near), (server, far)) = (duplex(1000), duplex(1000));
        let passes = tokio::spawn(async move { both_ways(&mut Floods(near), &mut Takes(far)).await });
        let (mut client, mut server) = (client, server);
        for n in 0..100 {
            server.write_all(&[n; 500]).await.unwrap();
            let mut b = [0; 500];
            tokio::time::timeout(Duration::from_secs(10), client.read_exact(&mut b)).await.expect("an answer").unwrap();
            assert_eq!(b, [n; 500]);
        }
        drop(server);
        assert_eq!(tokio::time::timeout(Duration::from_secs(10), client.read(&mut [0; 1])).await.expect("its end").unwrap(), 0);
        passes.abort();
    }

    #[tokio::test]
    async fn each_side_ends_by_itself() {
        let ((mut a, mut near), (mut b, mut far)) = (duplex(100), duplex(100));
        let passes = tokio::spawn(async move { both_ways(&mut near, &mut far).await });
        let mut all = Vec::new();
        a.write_all(b"asked").await.unwrap();
        a.shutdown().await.unwrap();
        b.read_to_end(&mut all).await.unwrap();
        assert_eq!(all, b"asked");
        b.write_all(b"and answered").await.unwrap();
        drop(b);
        all.clear();
        a.read_to_end(&mut all).await.unwrap();
        assert_eq!(all, b"and answered");
        assert_eq!(passes.await.unwrap().unwrap(), (5, 12));
    }

    /// One side is gone in the middle: what had gone through by then is known.
    #[tokio::test]
    async fn what_was_passed_on_is_counted_however_it_ends() {
        let ((mut a, mut near), (mut b, mut far)) = (duplex(100), duplex(100));
        let passed = std::sync::Arc::new(Passed::default());
        let passes = tokio::spawn({
            let passed = passed.clone();
            async move { counted(&mut near, &mut far, &passed).await }
        });
        a.write_all(b"asked").await.unwrap();
        b.read_exact(&mut [0; 5]).await.unwrap();
        b.write_all(b"and answered").await.unwrap();
        a.read_exact(&mut [0; 12]).await.unwrap();
        assert_eq!(passed.so_far(), (5, 12));
        drop(a);
        b.write_all(b"more").await.unwrap();
        assert!(passes.await.unwrap().is_err(), "nobody is there for that");
        assert_eq!(passed.so_far(), (5, 12));
    }
}
