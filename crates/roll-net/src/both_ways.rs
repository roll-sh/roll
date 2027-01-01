//! Passing one connection on to another, both ways.

use std::io;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

/// Passes what comes from `a` on to `b` and the other way round, until both have ended or one fails. How much went to `b`, and to `a`. Both
/// ways have their turn. When one side ends the other is told so, and may go on.
pub async fn both_ways<A, B>(a: &mut A, b: &mut B) -> io::Result<(u64, u64)>
where
    A: AsyncRead + AsyncWrite + Unpin + ?Sized,
    B: AsyncRead + AsyncWrite + Unpin + ?Sized,
{
    let ((mut from_a, mut to_a), (mut from_b, mut to_b)) = (tokio::io::split(a), tokio::io::split(b));
    let there = async {
        let n = tokio::io::copy(&mut from_a, &mut to_b).await?;
        to_b.shutdown().await.map(|()| n)
    };
    let back = async {
        let n = tokio::io::copy(&mut from_b, &mut to_a).await?;
        to_a.shutdown().await.map(|()| n)
    };
    // (Each time another one of them is first.)
    tokio::try_join!(there, back)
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
}
