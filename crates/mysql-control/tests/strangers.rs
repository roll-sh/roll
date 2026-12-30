//! Who doesn't notice strangers that log in as fast as they are refused: customers who log in, sessions that wake, and other products on
//! the same system database. A measurement, on a Postgres of its own: `ROLL_CODE_TEST_DATABASE=postgres://… cargo test -p mysql-control
//! --test strangers -- --ignored --nocapture`.

mod common;

use common::Shared;
use mysql_async::prelude::Queryable;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// One packet's payload.
async fn packet(io: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let n = io.read_u32_le().await? & 0xff_ffff;
    let mut p = vec![0; n as usize];
    io.read_exact(&mut p).await?;
    Ok(p)
}

/// Says that it is `app` of database `id`, with a password that is wrong.
async fn stranger(addr: SocketAddr, id: &str) -> std::io::Result<()> {
    let mut io = TcpStream::connect(addr).await?;
    packet(&mut io).await?;
    let caps = 0x200u32 | 0x8000 | 0x8_0000;
    let user = format!("app.{id}\0");
    let body = [&caps.to_le_bytes()[..], &(1u32 << 24).to_le_bytes(), &[255], &[0; 23], user.as_bytes(), &[32], &[7; 32], b"caching_sha2_password\0"].concat();
    io.write_all(&[&(body.len() as u32 | 1 << 24).to_le_bytes()[..], &body].concat()).await?;
    packet(&mut io).await.map(drop)
}

type Took = Arc<Mutex<Vec<Duration>>>;

fn say(what: &str, took: &Took) -> Duration {
    let mut t = std::mem::take(&mut *took.lock().unwrap());
    t.sort();
    let at = |p: usize| t.get((t.len().max(1) - 1) * p / 100).copied().unwrap_or(Duration::MAX);
    println!("STRANGERS   {what:34} median {:>9.1?}, p99 {:>9.1?}, longest {:>9.1?}, of {}", at(50), at(99), at(100), t.len());
    at(99)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement, on a Postgres of its own"]
async fn strangers_slow_nobody_else_down() {
    let url = std::env::var(code_sql::TEST_DATABASE_ENV).expect("ROLL_CODE_TEST_DATABASE");
    // As on the fleet: seven sessions for all products, and one for this.
    let _cap = code_sql::limit_connections(&url, 7).unwrap();
    let pool = |name: &str| code_sql::Db::connect(&url, &format!("strangers_{name}_{}", std::process::id()), code_sql::PgOptions { max_connections: 1, ..Default::default() }).unwrap();
    let (shared, other) = (Shared::on(pool("mysql")), pool("other"));
    let n = Arc::new(shared.node("test", None).await);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let front = n.front.clone();
    tokio::spawn(async move {
        // (Whose connection it is the load balancer says on the fleet: here they take turns.)
        for i in 0usize.. {
            let Ok((io, _)) = listener.accept().await else { return };
            let (front, peer) = (front.clone(), SocketAddr::from(([198, 51, 100, (i % 16) as u8], 1)));
            tokio::spawn(async move { front.accept(io, peer, None).await });
        }
    });
    let (id, login) = n.create("shop").await;
    let mut sleepers = Vec::new();
    for i in 0..20 {
        let (_, url) = n.create(&format!("s{i}")).await;
        sleepers.push(n.connect(&url).await.unwrap());
    }
    let (over, attack, refused) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let [logins, wakes, others]: [Took; 3] = Default::default();
    let mut all = Vec::new();
    for (i, mut c) in sleepers.into_iter().enumerate() {
        let (wakes, over) = (wakes.clone(), over.clone());
        all.push(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(i as u64 * 70)).await;
            while !over.load(Relaxed) {
                let began = Instant::now();
                c.query_drop("DO 1").await.unwrap();
                wakes.lock().unwrap().push(began.elapsed());
                tokio::time::sleep(Duration::from_millis(1400)).await;
            }
        }));
    }
    let (node, took, end) = (n.clone(), logins.clone(), over.clone());
    all.push(tokio::spawn(async move {
        while !end.load(Relaxed) {
            let began = Instant::now();
            match node.connect(&login).await {
                Ok(c) => drop(c.disconnect().await),
                Err(e) => println!("STRANGERS   a customer's login failed after {:.1?}: {e}", began.elapsed()),
            }
            took.lock().unwrap().push(began.elapsed());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }));
    let (took, end) = (others.clone(), over.clone());
    let asks = std::thread::spawn(move || {
        while !end.load(Relaxed) {
            let began = Instant::now();
            other.query_row("SELECT COUNT(*) FROM pg_class", (), |r| r.get::<_, i64>(0)).unwrap();
            took.lock().unwrap().push(began.elapsed());
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    for _ in 0..16 * 64 {
        let (over, attack, refused, id) = (over.clone(), attack.clone(), refused.clone(), id.clone());
        all.push(tokio::spawn(async move {
            while !over.load(Relaxed) {
                match attack.load(Relaxed) {
                    true => _ = stranger(addr, &id).await.inspect(|_| _ = refused.fetch_add(1, Relaxed)),
                    false => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        }));
    }
    let mut p99 = Vec::new();
    for (what, on) in [("quiet", false), ("1,024 strangers of 16 networks", true)] {
        attack.store(on, Relaxed);
        tokio::time::sleep(Duration::from_secs(2)).await;
        [&logins, &wakes, &others].iter().for_each(|t| t.lock().unwrap().clear());
        let had = refused.load(Relaxed);
        tokio::time::sleep(Duration::from_secs(12)).await;
        println!("STRANGERS {what}: {} refused a second", (refused.load(Relaxed) - had) / 12);
        p99.push([say("a customer logs in", &logins), say("a sleeping session's statement", &wakes), say("another product's question", &others)]);
    }
    over.store(true, Relaxed);
    asks.join().unwrap();
    for t in all {
        t.await.unwrap();
    }
    let most = [Duration::from_millis(500), Duration::from_millis(500), Duration::from_millis(100)];
    assert!(p99[1].iter().zip(most).all(|(p, most)| *p < most), "{p99:?}");
}
