//! What connections cost while their database sleeps (docs/databases/README.md, "The budget"): each
//! stays open under 16 KB, and nothing is loaded.

mod common;

use common::*;
use mysql_server::{Config, tls_acceptor};
use std::alloc::{GlobalAlloc, Layout, System};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::time::Duration;

/// Counts the bytes that are allocated.
struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, SeqCst);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, SeqCst);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// Both ends of every connection are in this process.
fn open_files(n: u64) -> bool {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    unsafe {
        libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
        limit.rlim_cur = n.min(limit.rlim_max);
        libc::setrlimit(libc::RLIMIT_NOFILE, &limit) == 0 && limit.rlim_cur >= n
    }
}

/// Log in, ask something, and keep only the socket, so that the client's end costs no memory.
async fn connect(addr: SocketAddr, tls: Option<tokio_rustls::TlsConnector>, db: usize) -> std::net::TcpStream {
    let socket = tokio::net::TcpStream::connect(addr).await.unwrap();
    let user = format!("app.my-{db}");
    let ask = "set something-the-session-remembers";
    match tls {
        None => {
            let mut c = Client::with(socket, CAPS, &user, Some("shop")).await.unwrap();
            c.query(ask).await.unwrap();
            c.io.into_std().unwrap()
        }
        Some(connector) => {
            // The SSLRequest, by hand.
            let mut c = Client { io: socket, seq: 0, id: 0, caps: CAPS | mysql_proto::cap::SSL };
            let (_, nonce) = greeting(&c.recv().await.unwrap());
            let login = login(c.caps, &user, &scramble(PASSWORD, &nonce), Some("shop"), "caching_sha2_password");
            c.send(&login[..32]).await;
            let stream = connector.connect(format!("my-{db}.mysql.localhost").try_into().unwrap(), c.io).await.unwrap();
            let mut c = Client { io: stream, seq: c.seq, id: 0, caps: c.caps };
            c.send(&login).await;
            assert_eq!((c.recv().await.unwrap(), c.recv().await.unwrap()[0]), (vec![1, 3], 0));
            c.query(ask).await.unwrap();
            c.io.into_inner().0.into_std().unwrap()
        }
    }
}

async fn measure(connections: usize, databases: usize, tls: bool) -> f64 {
    let (acceptor, connector) = if tls {
        use tokio_rustls::rustls;
        let ck = rcgen::generate_simple_self_signed(vec!["*.mysql.localhost".into()]).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ck.cert.der().clone()).unwrap();
        let provider = roll_tls::provider(rustls::crypto::ring::default_provider);
        let client = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
        (Some(tls_acceptor(ck.cert.pem().as_bytes(), ck.signing_key.serialize_pem().as_bytes()).unwrap()), Some(tokio_rustls::TlsConnector::from(Arc::new(client))))
    } else {
        (None, None)
    };
    let s = server(Config { sleep_after: Duration::from_millis(300), unload_after: Duration::from_millis(100), ..quick() }, acceptor).await;
    // What is made once (tables, the TLS session cache) isn't the connections'.
    drop(connect(s.addr, connector.clone(), 0).await);
    until("the first is gone", || s.node.connections("my-0") == 0 && s.node.loaded() == 0).await;
    let before = LIVE.load(SeqCst);
    let mut sockets = Vec::with_capacity(connections);
    let each = 200;
    for from in (0..connections).step_by(each) {
        sockets.extend(futures::future::join_all((from..connections.min(from + each)).map(|i| connect(s.addr, connector.clone(), i % databases))).await);
    }
    until("all sleep", || s.node.loaded() == 0).await;
    let open: usize = (0..databases).map(|d| s.node.connections(&format!("my-{d}"))).sum();
    assert_eq!(open, connections);
    (LIVE.load(SeqCst) - before) as f64 / connections as f64
}

#[tokio::test(flavor = "multi_thread")]
async fn sleeping_connections_cost_little_and_keep_nothing_loaded() {
    if !open_files(21_000) {
        panic!("this test needs 21,000 open files (ulimit -Hn)");
    }
    let plain = measure(10_000, 100, false).await;
    println!("10,000 connections of 100 sleeping databases: {plain:.0} bytes each");
    let tls = measure(1000, 100, true).await;
    println!("1,000 connections over TLS: {tls:.0} bytes each");
    // Allocators and the kernel's side (not counted) need some of the 16 KB.
    assert!(plain < 4096.0 && tls < 12_288.0, "{plain:.0} and {tls:.0} bytes");
}
