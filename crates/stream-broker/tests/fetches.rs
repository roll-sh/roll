//! What a fetch gets, however much it asks for, and what one connection's fetches hold.

mod common;

use bytes::{Bytes, BytesMut};
use common::TestBroker;
use common::client::Conn;
use kafka_protocol::ResponseError;
use kafka_protocol::messages::*;
use kafka_protocol::protocol::{Encodable, StrBytes};
use std::time::{Duration, Instant};
use stream_log::batch::{self, NewRecord};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn s(v: &str) -> StrBytes {
    StrBytes::from_string(v.to_string())
}

async fn create(c: &mut Conn, name: &str, partitions: i32) {
    let large = create_topics_request::CreatableTopicConfig::default().with_name(s("max.message.bytes")).with_value(Some(s("62914560")));
    let topic = create_topics_request::CreatableTopic::default().with_name(TopicName(s(name))).with_num_partitions(partitions).with_replication_factor(-1).with_configs(vec![large]);
    let r = c.call(7, &CreateTopicsRequest::default().with_topics(vec![topic])).await;
    assert_eq!(r.topics[0].error_code, 0);
}

async fn produce(c: &mut Conn, topic: &str, partition: i32, bytes: usize) {
    let value: Vec<u8> = (0..bytes).map(|i| (i * 31 % 251) as u8).collect();
    let data = batch::build(&[NewRecord { value: Some(Bytes::from(value)), ..Default::default() }], Default::default(), stream_broker::ids::now_ms());
    let req = ProduceRequest::default().with_acks(-1).with_timeout_ms(10_000).with_topic_data(vec![
        produce_request::TopicProduceData::default()
            .with_name(TopicName(s(topic)))
            .with_partition_data(vec![produce_request::PartitionProduceData::default().with_index(partition).with_records(Some(data))]),
    ]);
    assert_eq!(c.call(9, &req).await.responses[0].partition_responses[0].error_code, 0);
}

fn fetch(topic: &str, partitions: &[i32], max: i32, each: i32, min: i32, wait: i32) -> FetchRequest {
    let one = |p: &i32| fetch_request::FetchPartition::default().with_partition(*p).with_fetch_offset(0).with_partition_max_bytes(each).with_current_leader_epoch(-1);
    FetchRequest::default().with_replica_id(BrokerId(-1)).with_max_wait_ms(wait).with_min_bytes(min).with_max_bytes(max).with_session_epoch(-1).with_topics(vec![
        fetch_request::FetchTopic::default().with_topic(TopicName(s(topic))).with_partitions(partitions.iter().map(one).collect()),
    ])
}

fn sizes(r: &FetchResponse) -> Vec<(i16, usize)> {
    r.responses.iter().flat_map(|t| &t.partitions).map(|p| (p.error_code, p.records.as_ref().map_or(0, |r| r.len()))).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_has_a_limit_and_names_a_partition_once() {
    let tb = TestBroker::start("fetch-limit").await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "t", 3).await;
    for p in 0..3 {
        for _ in 0..30 {
            produce(&mut c, "t", p, 1_000_000).await;
        }
    }
    const LIMIT: usize = 55 << 20;
    // All of it is 90 MB.
    for max in [0, i32::MAX] {
        let r = sizes(&c.call(12, &fetch("t", &[0, 1, 2], max, i32::MAX, 1, 0)).await);
        let all: usize = r.iter().map(|(_, n)| n).sum();
        // (The last batch is whole.)
        assert!(all > LIMIT - 2_000_000 && all <= LIMIT + 1_000_100, "{r:?}");
        assert!(r.iter().all(|(e, _)| *e == 0) && r[0].1 > 29_000_000 && r[2].1 < 1_000_100, "{r:?}");
    }
    // The client's own limits hold below that, and a batch is always whole.
    let r = sizes(&c.call(12, &fetch("t", &[0, 1, 2], 5_000_000, 2_500_000, 1, 0)).await);
    assert_eq!(r.iter().map(|(_, n)| n / 1_000_000).collect::<Vec<_>>(), [2, 2, 1], "{r:?}");
    let r = sizes(&c.call(12, &fetch("t", &[0, 1], 1, 1, 1, 0)).await);
    assert_eq!(r.iter().map(|(_, n)| n / 1_000_000).collect::<Vec<_>>(), [1, 0], "{r:?}");
    let again = ResponseError::InvalidRequest.code();
    let r = sizes(&c.call(12, &fetch("t", &[0, 0, 1, 0], 10_000_000, 2_500_000, 1, 0)).await);
    assert_eq!(r.iter().map(|(e, n)| (*e, n / 1_000_000)).collect::<Vec<_>>(), [(0, 2), (again, 0), (0, 2), (again, 0)], "{r:?}");
    eventually("the room is given back", || tb.broker.answers.held() == 0).await;
}

/// Send a fetch, and take no answer.
async fn ask(io: &mut tokio::net::TcpStream, id: i32, req: &FetchRequest) {
    let mut b = BytesMut::new();
    RequestHeader::default().with_request_api_key(ApiKey::Fetch as i16).with_request_api_version(12).with_correlation_id(id).encode(&mut b, 2).unwrap();
    req.encode(&mut b, 12).unwrap();
    io.write_u32(b.len() as u32).await.unwrap();
    io.write_all(&b).await.unwrap();
}

/// Its answer begins to arrive: it's encoded, and there once.
async fn begins(io: &tokio::net::TcpStream) {
    tokio::time::timeout(Duration::from_secs(30), io.peek(&mut [0; 1])).await.expect("no answer").unwrap();
}

async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Clients that take no answers: each connection has one made, and all together have their bound. Who takes theirs isn't held up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_that_nobody_takes_have_a_bound() {
    let tb = TestBroker::start("fetch-held").await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "t", 1).await;
    for _ in 0..60 {
        produce(&mut c, "t", 0, 1_000_000).await;
    }
    let mut idle = vec![];
    for connection in 0..6 {
        let mut io = tokio::net::TcpStream::connect(&tb.addr).await.unwrap();
        for id in 0..20 {
            ask(&mut io, id, &fetch("t", &[0], i32::MAX, i32::MAX, 1, 0)).await;
        }
        begins(&io).await;
        idle.push(io);
        let held = || tb.broker.answers.held();
        tokio::time::sleep(Duration::from_millis(500)).await;
        // (One answer of 55 MiB at first, then less and less.)
        assert!(held() <= (128 << 20) + connection * (2 << 20), "{connection}: {}", held());
        if connection == 0 {
            assert!(held() < 58 << 20, "one of twenty: {}", held());
        }
        let r = sizes(&c.call(12, &fetch("t", &[0], i32::MAX, i32::MAX, 1, 10_000)).await);
        assert!(r[0].0 == 0 && r[0].1 >= 1_000_000, "{connection}: {r:?}");
    }
    // One of them takes its answers after all: all twenty, in order.
    let mut io = idle.remove(0);
    for id in 0..20 {
        let n = io.read_u32().await.unwrap() as usize;
        let mut b = vec![0; n];
        io.read_exact(&mut b).await.unwrap();
        assert_eq!(i32::from_be_bytes(b[..4].try_into().unwrap()), id);
        assert!(n >= 1_000_000, "{id}: {n}");
    }
    // The others go. What they still had in line isn't read for nobody.
    let out = || tb.broker.find_stream("test").unwrap().usage.total_out.load(std::sync::atomic::Ordering::Relaxed);
    let before = out();
    drop((io, idle));
    eventually("the room is given back", || tb.broker.answers.held() == 0).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!((out(), tb.broker.answers.held()), (before, 0));
}

/// A fetch that waits for more than there is counts what it gets, not what it looked at meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bytes_out_count_once() {
    let tb = TestBroker::start("fetch-count").await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "t", 1).await;
    produce(&mut c, "t", 0, 100_000).await;
    let addr = tb.addr.clone();
    let waiting = tokio::spawn(async move { Conn::connect(&addr).await.call(12, &fetch("t", &[0], i32::MAX, i32::MAX, 1_000_000, 20_000)).await });
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        produce(&mut c, "t", 0, 100_000).await;
    }
    let got = sizes(&waiting.await.unwrap())[0].1 as u64;
    let out = tb.broker.find_stream("test").unwrap().usage.total_out.load(std::sync::atomic::Ordering::Relaxed);
    assert!(got >= 1_000_000 && out == got, "{got} {out}");
}

/// Who asks for more than an answer may be gets what there is at once, and who asks for more than there is waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_waits_for_more_than_fits() {
    let tb = TestBroker::start("fetch-min").await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "t", 1).await;
    for _ in 0..8 {
        produce(&mut c, "t", 0, 1_000_000).await;
    }
    let began = Instant::now();
    let r = sizes(&c.call(12, &fetch("t", &[0], 4_500_000, i32::MAX, 4_500_000, 5_000)).await);
    assert!(began.elapsed() < Duration::from_secs(2) && r[0].1 > 4_000_000, "{r:?} after {:?}", began.elapsed());
    let began = Instant::now();
    let r = sizes(&c.call(12, &fetch("t", &[0], i32::MAX, i32::MAX, 20_000_000, 1_000)).await);
    assert!(began.elapsed() >= Duration::from_secs(1) && r[0].1 > 8_000_000, "{r:?} after {:?}", began.elapsed());
}

/// Batches that are large each: an answer has one whole, and all that nobody takes have their bound all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_batch_waits_for_room() {
    let tb = TestBroker::start("fetch-large").await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "t", 1).await;
    produce(&mut c, "t", 0, 50_000_000).await;
    produce(&mut c, "t", 0, 50_000_000).await;
    let held = || tb.broker.answers.held();
    let mut idle = vec![];
    for id in 0..10 {
        let mut io = tokio::net::TcpStream::connect(&tb.addr).await.unwrap();
        ask(&mut io, id, &fetch("t", &[0], i32::MAX, i32::MAX, 1, 500)).await;
        begins(&io).await;
        idle.push(io);
        // (Two have room, and one goes beyond it. The others hear after half a second that there's none.)
        assert!(held() <= 151_000_000, "{id}: {}", held());
    }
    assert!(held() >= 150_000_000, "{}", held());
    // No room is no error: the client asks again.
    let began = Instant::now();
    let r = c.call(12, &fetch("t", &[0], i32::MAX, i32::MAX, 1, 1_000)).await;
    assert_eq!((sizes(&r), r.responses[0].partitions[0].high_watermark), (vec![(0, 0)], 2));
    assert!(began.elapsed() >= Duration::from_secs(1), "{:?}", began.elapsed());
    // And gets it once there is some.
    let addr = tb.addr.clone();
    let waits = tokio::spawn(async move { Conn::connect(&addr).await.call(12, &fetch("t", &[0], 1, 1, 1, 30_000)).await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!waits.is_finished());
    // (The node has such places too. Without one it goes on waiting, whatever the stream has.)
    let taken = tokio::spawn(tb.broker.beyond.clone().acquire_many_owned(2));
    tokio::time::sleep(Duration::from_millis(100)).await;
    idle.remove(2);
    let taken = taken.await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!waits.is_finished() && held() <= 101_000_000, "{}", held());
    drop(taken);
    let r = sizes(&waits.await.unwrap());
    assert!(r[0].0 == 0 && r[0].1 > 50_000_000, "{r:?}");
    drop(idle);
    eventually("the room is given back", || held() == 0).await;
}

/// Who takes nothing for a while is disconnected, and who is only slow isn't.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_takes_nothing_is_disconnected() {
    let tb = TestBroker::start_with("fetch-stalled", |c| c.takes_nothing_timeout = Duration::from_secs(3)).await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "t", 1).await;
    for _ in 0..40 {
        produce(&mut c, "t", 0, 1_000_000).await;
    }
    let (mut stalled, mut slow) = (tokio::net::TcpStream::connect(&tb.addr).await.unwrap(), tokio::net::TcpStream::connect(&tb.addr).await.unwrap());
    // (So much that there's room for both, twice while they're encoded.)
    for io in [&mut stalled, &mut slow] {
        for id in 0..3 {
            ask(io, id, &fetch("t", &[0], 20_500_000, i32::MAX, 1, 0)).await;
        }
    }
    let began = Instant::now();
    let n = slow.read_u32().await.unwrap() as usize;
    assert!(n > 20_000_000, "{n}");
    let mut part = vec![0; n / 20];
    for _ in 0..20 {
        slow.read_exact(&mut part).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(began.elapsed() > Duration::from_secs(9));
    // (The other answers come too.)
    let mut rest = vec![0; n % 20 + 4 + n];
    slow.read_exact(&mut rest).await.unwrap();
    drop(slow);
    eventually("the room is given back", || tb.broker.answers.held() == 0).await;
    let mut got = vec![];
    let _ = tokio::time::timeout(Duration::from_secs(5), stalled.read_to_end(&mut got)).await.expect("it's still connected");
    assert!(got.len() < n, "{} of {n}", got.len());
}

/// A fetch that waits is over once its connection is cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_waits_for_a_connection_that_is_gone() {
    let tb = TestBroker::start("fetch-gone").await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "t", 1).await;
    let stream = tb.broker.find_stream("test").unwrap();
    let before = std::sync::Arc::strong_count(&stream);
    let mut waiting = vec![];
    for _ in 0..20 {
        let mut c = Conn::connect(&tb.addr).await;
        assert_eq!(c.call(1, &SaslHandshakeRequest::default().with_mechanism(s("PLAIN"))).await.error_code, 0);
        let login = format!("\0{}\0{}", tb.username, tb.secret);
        assert_eq!(c.call(1, &SaslAuthenticateRequest::default().with_auth_bytes(Bytes::from(login))).await.error_code, 0);
        c.send(12, &fetch("t", &[0], i32::MAX, i32::MAX, 1, i32::MAX)).await;
        waiting.push(c);
    }
    eventually("the fetches", || std::sync::Arc::strong_count(&stream) >= before + 20).await;
    assert!(tb.broker.delete_key(&stream, &tb.username).unwrap());
    eventually("their end", || std::sync::Arc::strong_count(&stream) <= before).await;
}

/// A request that names far more partitions than there are isn't answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fetch_names_so_many_partitions() {
    let tb = TestBroker::start("fetch-names").await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "t", 1).await;
    let names = |n: i32| fetch("t", &(0..n).collect::<Vec<_>>(), i32::MAX, i32::MAX, 1, 0);
    let r = sizes(&c.call(12, &names(10_001)).await);
    assert!(r.len() == 10_001 && r[0].0 == 0 && r[1].0 == ResponseError::UnknownTopicOrPartition.code());
    c.send(12, &names(10_002)).await;
    assert!(c.closed_within(Duration::from_secs(5)).await);
}

/// Many want the same chunk of object storage at once: it's loaded once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chunk_is_loaded_once() {
    let tb = TestBroker::start_with("fetch-chunk", |c| c.remote_cache_bytes = 1 << 20).await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "t", 1).await;
    for _ in 0..8 {
        produce(&mut c, "t", 0, 20_000_000).await;
    }
    let stream = tb.broker.find_stream("test").unwrap();
    let log = stream.topic("t").unwrap().partition(0).unwrap().loaded().unwrap();
    eventually("a chunk", || !log.chunks().is_empty()).await;
    let chunk = log.chunks()[0].clone();
    let gets = || stream.usage.gets.load(std::sync::atomic::Ordering::Relaxed);
    let before = gets();
    let all = futures::future::join_all((0..50).map(|_| tb.broker.chunk(&stream, &chunk))).await;
    assert!(all.iter().all(|r| r.as_ref().unwrap().len() as u64 == chunk.bytes));
    assert_eq!(gets() - before, 1);
    // (It doesn't fit in the cache. Who comes later loads it again.)
    tb.broker.chunk(&stream, &chunk).await.unwrap();
    assert_eq!(gets() - before, 2);
    // So many wait as don't fit, by the size that the catalog has. Who gives up isn't in the way.
    let claims = |mib: u64| stream_log::Chunk { bytes: mib << 20, ..chunk.clone() };
    let some = stream.loads.acquire_many(40).await.unwrap();
    for _ in 0..3 {
        assert!(tokio::time::timeout(Duration::from_millis(200), tb.broker.chunk(&stream, &claims(100))).await.is_err(), "it doesn't wait");
    }
    assert_eq!(gets() - before, 2);
    drop(some);
    tb.broker.chunk(&stream, &claims(100)).await.unwrap();
    tb.broker.chunk(&stream, &claims(10_000)).await.unwrap();
    assert_eq!(gets() - before, 4);
    // All hear of an error, from one try.
    let nowhere = stream_log::Chunk { key: "nowhere".into(), ..chunk.clone() };
    let all = futures::future::join_all((0..50).map(|_| tb.broker.chunk(&stream, &nowhere))).await;
    assert!(all.iter().all(|r| r.is_err()));
    assert_eq!(gets() - before, 5);
}
