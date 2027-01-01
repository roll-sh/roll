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
    use tokio::io::{AsyncReadExt, duplex};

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
