//! A reproduction of a review: what should hold.

use mysql_server::{Heard, Socket};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A client that is there, reads nothing for some minutes, and whose system has no room for what is on its way to it:
/// it drops that, and says so each time it comes again, in the end every 120 seconds and a little more. Five
/// minutes, on a real kernel (gVisor doesn't tell): `unshare -Urn sh -c 'ip link set lo up; <binary> --ignored --nocapture'`.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore]
async fn a_client_without_room_is_still_there() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
    let (mut socket, link) = Socket::new(listener.accept().await.unwrap().0);
    socket.write_all(&[7; 1000]).await.unwrap();
    client.read_exact(&mut [0; 1000]).await.unwrap();
    socket2::SockRef::from(&client).set_recv_buffer_size(2048).unwrap();
    while tokio::time::timeout(Duration::from_millis(300), socket.write_all(&[7; 1400])).await.is_ok() {}
    let (began, mut gone) = (Instant::now(), Vec::new());
    while began.elapsed() < Duration::from_secs(365) {
        if link.heard() == Heard::Gone {
            gone.push(began.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut all = 0;
    while let Ok(Ok(n @ 1..)) = tokio::time::timeout(Duration::from_secs(130), client.read(&mut [0; 4096])).await {
        all += n;
        if all > 100 {
            break;
        }
    }
    assert!(all > 0, "it isn't there");
    assert!(gone.is_empty(), "a client that reads again later is said to be gone {} times, from {:?} to {:?}", gone.len(), gone[0], gone.last().unwrap());
}
