//! What a node keeps of messages that no queue has yet: half messages, full mailboxes, open transactions. And what becomes of them
//! and of its clients when it drains. A raw client, since a library sends its messages whole.

use mq_amqp::method::{FRAME_BODY, FRAME_HEADER, FRAME_HEARTBEAT, FRAME_METHOD, Method, PROTOCOL_HEADER};
use mq_core::auth::{Permission, User};
use mq_core::log::FileStore;
use mq_core::meta::SqliteMeta;
use mq_core::{Broker, BrokerConfig, FieldTable};
use bytes::{Bytes, BytesMut};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

const MIB: usize = 1 << 20;
const FRAME: usize = 128 << 10;

/// Messages of up to 1 MiB: a connection may have ten of them under way, a vhost 64 MiB and the node 128.
async fn start(config: BrokerConfig) -> (Arc<Broker>, SocketAddr) {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let _ = tracing_subscriber::fmt().with_env_filter("mq_amqp=info").with_test_writer().try_init();
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("room-{}-{n}", std::process::id()));
    let logs = FileStore::with_wal(dir.join("logs"), 16 << 20).unwrap();
    let broker = Broker::start(BrokerConfig { max_message_size: MIB as u64, memory: 1 << 30, ..config }, SqliteMeta::open(&dir.join("meta.db")).unwrap(), logs).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let b = broker.clone();
    tokio::spawn(async move { mq_amqp::serve_listener(b, listener, mq_amqp::ServerConfig { listen: addr, amqp10: None }).await });
    (broker, addr)
}

struct Client {
    wr: OwnedWriteHalf,
    rd: Reader,
}

struct Reader {
    rd: OwnedReadHalf,
    buf: BytesMut,
    heartbeats: usize,
}

impl Reader {
    /// The next method, within so many seconds. None: nothing came, or the connection has ended.
    async fn within(&mut self, secs: u64) -> Option<(u16, Method)> {
        tokio::time::timeout(Duration::from_secs(secs), self.next()).await.ok()?
    }

    async fn next(&mut self) -> Option<(u16, Method)> {
        loop {
            if self.buf.len() >= 7 {
                let size = u32::from_be_bytes([self.buf[3], self.buf[4], self.buf[5], self.buf[6]]) as usize;
                if self.buf.len() >= size + 8 {
                    let f = self.buf.split_to(size + 8).freeze();
                    self.heartbeats += (f[0] == FRAME_HEARTBEAT) as usize;
                    if f[0] == FRAME_METHOD {
                        return Some((u16::from_be_bytes([f[1], f[2]]), Method::parse(f.slice(7..7 + size)).unwrap()));
                    }
                    continue;
                }
            }
            if self.rd.read_buf(&mut self.buf).await.unwrap_or(0) == 0 {
                return None;
            }
        }
    }
}

fn frame(kind: u8, channel: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![kind];
    f.extend(channel.to_be_bytes());
    f.extend((payload.len() as u32).to_be_bytes());
    f.extend(payload);
    f.push(0xCE);
    f
}

/// The frames before a body: publish to queue `key`, and a header with a content type of so many bytes.
fn head(channel: u16, key: &str, size: usize, props: usize) -> Vec<u8> {
    let mut out = BytesMut::new();
    Method::BasicPublish { ticket: 0, exchange: String::new(), routing_key: key.into(), mandatory: false, immediate: false }.frame(channel, &mut out);
    let mut h = Vec::new();
    h.extend(60u16.to_be_bytes());
    h.extend(0u16.to_be_bytes());
    h.extend((size as u64).to_be_bytes());
    if props == 0 {
        h.extend(0u16.to_be_bytes());
    } else {
        // A table with one long string.
        h.extend(0x2000u16.to_be_bytes());
        h.extend((props as u32 + 7).to_be_bytes());
        h.extend([1, b'x', b'S']);
        h.extend((props as u32).to_be_bytes());
        h.extend(vec![b'p'; props]);
    }
    out.extend_from_slice(&frame(FRAME_HEADER, channel, &h));
    out.to_vec()
}

/// All of a message's body.
fn body(channel: u16, size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut left = size;
    while left > 0 {
        let n = left.min(FRAME - 8);
        out.extend(frame(FRAME_BODY, channel, &vec![7; n]));
        left -= n;
    }
    out
}

impl Client {
    async fn open(addr: SocketAddr, user: &str, vhost: &str, heartbeat: u16, channels: u16) -> Client {
        let sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        sock.set_nodelay(true).unwrap();
        let (rd, wr) = sock.into_split();
        let mut c = Client { wr, rd: Reader { rd, buf: BytesMut::new(), heartbeats: 0 } };
        c.wr.write_all(PROTOCOL_HEADER).await.unwrap();
        c.rd.next().await;
        let capabilities: FieldTable = [("connection.blocked".to_string(), mq_core::FieldValue::Bool(true))].into_iter().collect();
        let client_properties: FieldTable = [("capabilities".to_string(), mq_core::FieldValue::Table(capabilities))].into_iter().collect();
        c.method(0, Method::ConnectionStartOk { client_properties, mechanism: "PLAIN".into(), response: Bytes::from(format!("\0{user}\0{user}")), locale: "en_US".into() }).await;
        c.rd.next().await;
        c.method(0, Method::ConnectionTuneOk { channel_max: 0, frame_max: FRAME as u32, heartbeat }).await;
        c.method(0, Method::ConnectionOpen { virtual_host: vhost.into(), capabilities: String::new(), insist: false }).await;
        assert!(matches!(c.rd.next().await, Some((0, Method::ConnectionOpenOk { .. }))));
        for n in 1..=channels {
            c.method(n, Method::ChannelOpen { out_of_band: String::new() }).await;
            assert!(matches!(c.rd.next().await, Some((_, Method::ChannelOpenOk { .. }))));
        }
        c
    }

    async fn method(&mut self, channel: u16, m: Method) {
        let mut out = BytesMut::new();
        m.frame(channel, &mut out);
        self.wr.write_all(&out).await.unwrap();
    }

    async fn declare(&mut self, queue: &str) {
        self.method(1, Method::QueueDeclare { ticket: 0, queue: queue.into(), passive: false, durable: false, exclusive: false, auto_delete: false, nowait: false, arguments: FieldTable::new() }).await;
        assert!(matches!(self.rd.within(10).await, Some((1, Method::QueueDeclareOk { .. }))));
    }

    async fn confirms(&mut self, channel: u16) {
        self.method(channel, Method::ConfirmSelect { nowait: false }).await;
        assert!(matches!(self.rd.within(10).await, Some((_, Method::ConfirmSelectOk {}))));
    }

    /// Whether it's written at all within so many seconds.
    async fn write(&mut self, bytes: &[u8], secs: u64) -> bool {
        matches!(tokio::time::timeout(Duration::from_secs(secs), self.wr.write_all(bytes)).await, Ok(Ok(())))
    }
}

/// A user and a vhost of that name.
async fn tenant(broker: &Arc<Broker>, name: &str) {
    broker.put_user(User::new(name, name, vec![])).await.unwrap();
    broker.create_vhost(mq_core::vhost::VHostInfo { name: name.into(), ..Default::default() }).await.unwrap();
    broker.set_permission(&broker.of(name).unwrap(), name, Permission { configure: ".*".into(), write: ".*".into(), read: ".*".into() }).await.unwrap();
}

/// Connections of two vhosts that leave no room on the node, all in halves.
async fn fill(broker: &Arc<Broker>, addr: SocketAddr) -> Vec<Client> {
    let mut all = Vec::new();
    for t in ["t1", "t2"] {
        tenant(broker, t).await;
        for _ in 0..8 {
            let mut c = Client::open(addr, t, t, 0, 9).await;
            for ch in 1..=9 {
                // (All but the last two frames.)
                let all = body(ch, MIB);
                c.write(&head(ch, "nowhere", MIB, 0), 1).await;
                if !c.write(&all[..7 * FRAME], 1).await {
                    break;
                }
            }
            all.push(c);
        }
    }
    all
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_messages_on_many_channels_all_arrive() {
    let (broker, addr) = start(BrokerConfig::default()).await;
    let _full = fill(&broker, addr).await;
    println!("others hold {} MiB, {} wait", broker.inflow.held() / MIB, broker.inflow.waiting());
    assert!(broker.inflow.held() > 80 * MIB && broker.inflow.waiting() > 0);
    // Eight messages of the largest size at once, a frame of each in turns.
    let mut c = Client::open(addr, "guest", "/", 2, 8).await;
    c.declare("q").await;
    for ch in 1..=8 {
        c.confirms(ch).await;
    }
    let bodies: Vec<_> = (1..=8).map(|ch| body(ch, MIB)).collect();
    let began = std::time::Instant::now();
    for ch in 1..=8 {
        assert!(c.write(&head(ch, "q", MIB, 0), 10).await);
    }
    let whole = FRAME;
    for at in (0..bodies[0].len()).step_by(whole) {
        for b in &bodies {
            assert!(c.write(&b[at..(at + whole).min(b.len())], 60).await, "it isn't read on");
        }
    }
    let mut confirmed = 0;
    while confirmed < 8 {
        match c.rd.within(60).await {
            Some((_, Method::BasicAck { .. })) => confirmed += 1,
            Some((0, Method::ConnectionBlocked { .. } | Method::ConnectionUnblocked {})) => {}
            other => panic!("{other:?} after {confirmed}, {:?}", began.elapsed()),
        }
    }
    println!("all there after {:?}", began.elapsed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transaction_that_is_too_large_ends_its_channel_only() {
    let (broker, addr) = start(BrokerConfig::default()).await;
    let mut c = Client::open(addr, "guest", "/", 0, 2).await;
    c.declare("q").await;
    c.method(1, Method::TxSelect {}).await;
    assert!(matches!(c.rd.within(10).await, Some((1, Method::TxSelectOk {}))));
    // One that fits is committed as ever.
    for _ in 0..8 {
        c.write(&[head(1, "q", MIB, 0), body(1, MIB)].concat(), 10).await;
    }
    c.method(1, Method::TxCommit {}).await;
    assert!(matches!(c.rd.within(10).await, Some((1, Method::TxCommitOk {}))));
    for _ in 0..12 {
        c.write(&[head(1, "q", MIB, 0), body(1, MIB)].concat(), 10).await;
    }
    let closed = c.rd.within(10).await;
    assert!(matches!(&closed, Some((1, Method::ChannelClose { reply_code: 406, .. }))), "{closed:?}");
    c.method(1, Method::ChannelCloseOk {}).await;
    // The other channel, and the connection, go on. What it held is gone.
    c.confirms(2).await;
    c.write(&[head(2, "q", 5, 0), body(2, 5)].concat(), 10).await;
    assert!(matches!(c.rd.within(10).await, Some((2, Method::BasicAck { .. }))));
    drop(c);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(broker.inflow.held(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_alarm_stops_who_publishes_and_nobody_else() {
    let (broker, addr) = start(BrokerConfig::default()).await;
    let mut consumer = Client::open(addr, "guest", "/", 0, 1).await;
    consumer.declare("q").await;
    let mut c = Client::open(addr, "guest", "/", 1, 2).await;
    c.confirms(1).await;
    c.write(&[head(1, "q", 5, 0), body(1, 5)].concat(), 10).await;
    assert!(matches!(c.rd.within(10).await, Some((1, Method::BasicAck { .. }))));
    broker.set_alarm(false, true);
    // It isn't read on from its next message, and is told so once.
    let whole = [head(1, "q", MIB, 0), body(1, MIB)].concat();
    let written = async {
        for _ in 0..64 {
            if !c.write(&whole, 1).await {
                return false;
            }
        }
        true
    };
    assert!(!written.await, "everything was read");
    assert!(matches!(c.rd.within(5).await, Some((0, Method::ConnectionBlocked { .. }))));
    // Longer than its heartbeats would allow: they go on from here, and its silence isn't its own.
    assert!(c.rd.within(4).await.is_none());
    assert!(c.rd.heartbeats >= 3, "{} heartbeats", c.rd.heartbeats);
    // One that only reads goes on.
    let get = Method::BasicGet { ticket: 0, queue: "q".into(), no_ack: true };
    consumer.method(1, get).await;
    assert!(matches!(consumer.rd.within(5).await, Some((1, Method::BasicGetOk { .. }))));
    broker.set_alarm(false, false);
    assert!(matches!(c.rd.within(5).await, Some((0, Method::ConnectionUnblocked {}))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_blocked_channel_has_waiting_is_bounded() {
    // The vhost takes 1 MiB a second.
    let (broker, addr) = start(BrokerConfig { vhost_publish_bytes_rate: MIB as u64, ..Default::default() }).await;
    let mut c = Client::open(addr, "guest", "/", 0, 1).await;
    c.declare("q").await;
    let whole = [head(1, "q", MIB, 0), body(1, MIB)].concat();
    // However long it goes on sending: what it's ahead of the queue by is what may wait, and what the sockets hold.
    let passed_on = || broker.vhost("/").unwrap().queue("q").unwrap().shared.ready.load(std::sync::atomic::Ordering::Relaxed) as usize;
    let (began, mut sent, mut ahead, mut held) = (std::time::Instant::now(), 0, 0, 0);
    while began.elapsed() < Duration::from_secs(5) && c.write(&whole, 5).await {
        sent += 1;
        ahead = ahead.max(sent - passed_on().min(sent));
        held = held.max(broker.inflow.held() / MIB);
    }
    println!("{sent} MiB sent, up to {ahead} ahead and {held} held");
    assert!((5..30).contains(&ahead) && held <= 12, "{sent} MiB sent, up to {ahead} ahead and {held} held");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn headers_without_a_body_are_bounded() {
    let (broker, addr) = start(BrokerConfig::default()).await;
    let mut c = Client::open(addr, "guest", "/", 0, 400).await;
    for ch in 1..=400 {
        if !c.write(&[head(ch, "q", 100, 100_000), frame(FRAME_BODY, ch, b"x")].concat(), 5).await {
            break;
        }
    }
    let mut refused = 0;
    while let Some((_, m)) = c.rd.within(1).await {
        assert!(matches!(m, Method::ChannelClose { reply_code: 406, .. }), "{m:?}");
        refused += 1;
    }
    println!("{refused} refused, {} MiB held", broker.inflow.held() / MIB);
    assert!((280..310).contains(&refused), "{refused}");
    assert!(broker.inflow.held() < 12 * MIB);
}

/// A client that never pauses, but gets on with nothing: its transaction has to go when others wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_never_pauses_gives_way_too() {
    let (broker, addr) = start(BrokerConfig::default()).await;
    let mut c = Client::open(addr, "guest", "/", 0, 1).await;
    c.method(1, Method::TxSelect {}).await;
    assert!(matches!(c.rd.within(10).await, Some((1, Method::TxSelectOk {}))));
    for _ in 0..8 {
        assert!(c.write(&[head(1, "nowhere", MIB, 0), body(1, MIB)].concat(), 10).await);
    }
    let Client { mut wr, mut rd } = c;
    let beats = frame(FRAME_HEARTBEAT, 0, &[]).repeat(20_000);
    let writes = tokio::spawn(async move { while wr.write_all(&beats).await.is_ok() {} });
    let _full = fill(&broker, addr).await;
    let began = std::time::Instant::now();
    let closed = rd.within(60).await;
    println!("{closed:?} after {:?}", began.elapsed());
    assert!(matches!(closed, Some((1, Method::ChannelClose { reply_code: 406, .. }))) && !writes.is_finished(), "{closed:?}");
    writes.abort();
}

/// Answers once it's asked to close, and says after how long that was, and how many publishes were confirmed by then.
fn answers(mut c: Client, began: std::time::Instant) -> tokio::task::JoinHandle<(Duration, u64)> {
    tokio::spawn(async move {
        let mut confirmed = 0;
        loop {
            match c.rd.next().await {
                Some((0, Method::ConnectionClose { .. })) => break,
                Some((_, Method::BasicAck { delivery_tag, multiple })) => confirmed = if multiple { delivery_tag } else { confirmed + 1 },
                Some(_) => {}
                None => panic!("the connection ended without a word"),
            }
        }
        let asked = began.elapsed();
        c.method(0, Method::ConnectionCloseOk {}).await;
        (asked, confirmed)
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drain_is_over_once_the_clients_are_gone() {
    // (Each on a broker of its own: one that drains takes no more clients.)
    let one = async {
        let (broker, addr) = start(BrokerConfig::default()).await;
        let began = std::time::Instant::now();
        let c = answers(Client::open(addr, "guest", "/", 0, 1).await, began);
        broker.drain(Duration::from_secs(10)).await;
        assert!(began.elapsed() < Duration::from_secs(1), "{:?} for one client", began.elapsed());
        c.await.unwrap();
    };
    let silent = async {
        let (broker, addr) = start(BrokerConfig::default()).await;
        let _c = Client::open(addr, "guest", "/", 0, 1).await;
        let began = std::time::Instant::now();
        broker.drain(Duration::from_secs(10)).await;
        assert!((Duration::from_millis(2500)..Duration::from_millis(5500)).contains(&began.elapsed()), "{:?} for a silent one", began.elapsed());
    };
    let short = async {
        let (broker, addr) = start(BrokerConfig::default()).await;
        let _c = Client::open(addr, "guest", "/", 0, 1).await;
        let began = std::time::Instant::now();
        broker.drain(Duration::from_secs(1)).await;
        assert!((Duration::from_millis(900)..Duration::from_millis(1500)).contains(&began.elapsed()), "{:?} in a window of 1 s", began.elapsed());
    };
    let many = async |clients: usize, window: Duration, spread: Duration| {
        let (broker, addr) = start(BrokerConfig::default()).await;
        let mut open = Vec::new();
        for _ in 0..clients {
            open.push(Client::open(addr, "guest", "/", 0, 1).await);
        }
        let began = std::time::Instant::now();
        let open: Vec<_> = open.into_iter().map(|c| answers(c, began)).collect();
        broker.drain(window).await;
        let took = began.elapsed();
        let mut asked = Vec::new();
        for c in open {
            asked.push(c.await.unwrap().0);
        }
        asked.sort();
        let half = asked[clients / 2];
        assert!(half >= spread / 3 && *asked.last().unwrap() >= spread * 9 / 10, "asked after {asked:?}");
        assert!(took < window + Duration::from_millis(500) && took < spread + Duration::from_secs(1), "{clients} clients took {took:?}");
    };
    tokio::join!(one, silent, short, many(20, Duration::from_secs(10), Duration::from_millis(950)), many(60, Duration::from_secs(1), Duration::from_millis(780)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_node_has_read_is_passed_on_before_its_drain_is_over() {
    // Slow enough that the channel still has most of them when the client has gone.
    let (broker, addr) = start(BrokerConfig { vhost_publish_rate: 200, ..Default::default() }).await;
    let ready = |q: &str| broker.vhost("/").unwrap().queue(q).unwrap().shared.ready.load(std::sync::atomic::Ordering::Relaxed);
    let (mut open, mut gone) = (Vec::new(), None);
    for (q, confirms) in [("confirmed", true), ("sent", false), ("left", false)] {
        let mut c = Client::open(addr, "guest", "/", 0, 1).await;
        c.declare(q).await;
        if confirms {
            c.confirms(1).await;
        }
        for _ in 0..200 {
            c.wr.write_all(&[head(1, q, 5, 0), body(1, 5)].concat()).await.unwrap();
        }
        if q == "left" {
            // It closes by itself, and isn't among the connections any more.
            c.method(0, Method::ConnectionClose { reply_code: 200, reply_text: String::new(), class_id: 0, method_id: 0 }).await;
            assert!(matches!(c.rd.within(10).await, Some((0, Method::ConnectionCloseOk {}))));
            gone = Some(c);
        } else {
            open.push(c);
        }
    }
    while broker.connections().len() > 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let read = || broker.connections().iter().map(|c| c.recv_cnt.load(std::sync::atomic::Ordering::Relaxed)).min().unwrap();
    while read() < 600 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let now = || (ready("confirmed"), ready("sent"), ready("left"));
    let before = now();
    let began = std::time::Instant::now();
    let open: Vec<_> = open.into_iter().map(|c| answers(c, began)).collect();
    broker.drain(Duration::from_secs(10)).await;
    let after = now();
    println!("{before:?} before, {after:?} after {:?}", began.elapsed());
    assert!(before.1 < 200 && before.2 < 200, "nothing was left to do");
    assert_eq!(after, (200, 200, 200));
    let mut confirmed = Vec::new();
    for c in open {
        confirmed.push(c.await.unwrap().1);
    }
    assert!(confirmed[0] <= 200 && confirmed[1] == 0, "{confirmed:?}");
    drop(gone);
}
