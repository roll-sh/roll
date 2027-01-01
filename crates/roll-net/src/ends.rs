//! How a server ends a connection on which its client may still be sending.
//!
//! A socket that is closed over bytes nobody read answers with a reset, and what was on its way to the client is gone: the last answers,
//! too. So whoever ends first shuts down its writing side, which TLS and a node that passes the connection on hand on to the client, and
//! reads until the client has ended as well.

use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

/// Ends a connection in order, within `most`. `said`: true once the last words are written and the writing side is shut down, false if
/// the client doesn't take them. What comes `from` it meanwhile, and until it ends its side too, is read and dropped: nothing of that is
/// begun. Then, or if this is dropped, the connection can be closed.
pub async fn in_order(said: impl Future<Output = bool>, mut from: impl AsyncRead + Unpin, most: Duration) {
    let mut said = std::pin::pin!(said);
    let read = async {
        let mut dropped = vec![0; 16 << 10];
        while matches!(from.read(&mut dropped).await, Ok(1..)) {
            // Not as fast as a client can send: a node that passes the connection on would be busy with that alone, and the last words and the
            // end would wait there.
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let both = async {
        let mut read = std::pin::pin!(read);
        // (While it says them, too: a client that can't send on may not read either.)
        let all = tokio::select! {
            all = &mut said => all,
            () = &mut read => {
                said.await;
                return;
            }
        };
        if all {
            read.await;
        }
    };
    let _ = tokio::time::timeout(most, both).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::{TcpListener, TcpStream};

    async fn pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (client, server) = tokio::join!(TcpStream::connect(l.local_addr().unwrap()), l.accept());
        (client.unwrap(), server.unwrap().0)
    }

    /// The client has asked on, and takes its time: it has all that was said to it, and its end.
    #[tokio::test]
    async fn a_client_that_sent_on_has_the_last_words() {
        let (mut client, server) = pair().await;
        client.write_all(&[1; 1000]).await.unwrap();
        let ends = tokio::spawn(async move {
            let (from, mut to) = server.into_split();
            let said = async { to.write_all(&[2; 3_000_000]).await.is_ok() && to.shutdown().await.is_ok() };
            in_order(said, from, Duration::from_secs(20)).await;
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        client.write_all(&[1; 1000]).await.unwrap();
        let mut all = Vec::new();
        client.read_to_end(&mut all).await.unwrap();
        assert_eq!(all.len(), 3_000_000);
        assert!(!ends.is_finished(), "it waits for the client's end");
        drop(client);
        ends.await.unwrap();
    }

    /// Who doesn't take what is said, never ends or sends for ever has its time, and no more.
    #[tokio::test(start_paused = true)]
    async fn nobody_has_longer_than_that() {
        let most = Duration::from_secs(30);
        let took = async |said: bool, from: Box<dyn AsyncRead + Unpin>| {
            let began = tokio::time::Instant::now();
            in_order(async { said }, from, most).await;
            began.elapsed()
        };
        let (_client, server) = tokio::io::duplex(10);
        assert_eq!(took(false, Box::new(server)).await, Duration::ZERO);
        let (_client, server) = tokio::io::duplex(10);
        assert_eq!(took(true, Box::new(server)).await, most);
        let (mut client, server) = tokio::io::duplex(10);
        tokio::spawn(async move { while client.write_all(&[1; 10]).await.is_ok() { tokio::time::sleep(Duration::from_millis(100)).await } });
        assert_eq!(took(true, Box::new(server)).await, most);
        assert_eq!(took(true, Box::new(tokio::io::empty())).await, Duration::ZERO);
    }
}
