//! A batch that unpacks to more than a broker takes: whoever would unpack it says so, and everybody else goes on.

mod common;

use bytes::Bytes;
use common::TestBroker;
use common::client::Conn;
use kafka_protocol::ResponseError;
use kafka_protocol::messages::*;
use kafka_protocol::protocol::StrBytes;
use kafka_protocol::records::Compression;
use std::time::{Duration, Instant};
use stream_log::batch::{self, NewRecord};

fn s(v: &str) -> StrBytes {
    StrBytes::from_string(v.to_string())
}

async fn create(c: &mut Conn, name: &str, configs: &[(&str, &str)]) {
    let topic = create_topics_request::CreatableTopic::default()
        .with_name(TopicName(s(name)))
        .with_num_partitions(1)
        .with_replication_factor(-1)
        .with_configs(configs.iter().map(|(k, v)| create_topics_request::CreatableTopicConfig::default().with_name(s(k)).with_value(Some(s(v)))).collect());
    let r = c.call(7, &CreateTopicsRequest::default().with_topics(vec![topic])).await;
    assert_eq!(r.topics[0].error_code, 0, "{:?}", r.topics[0].error_message);
}

/// One batch with one record of this time. `large`: of 80 MiB of zeros, packed.
fn batch_of(key: &str, value: Option<&str>, large: bool, at: i64) -> Bytes {
    let value = if large { Some(Bytes::from(vec![0; 80 << 20])) } else { value.map(|v| Bytes::from(v.to_string())) };
    let rec = NewRecord { key: Some(Bytes::from(key.to_string())), value, timestamp: Some(at), ..Default::default() };
    stream_broker::records::encode(&[rec], if large { Compression::Zstd } else { Compression::None }, at).unwrap()
}

async fn produce(c: &mut Conn, topic: &str, data: Bytes) -> (i16, i64) {
    let req = ProduceRequest::default().with_acks(-1).with_timeout_ms(10_000).with_topic_data(vec![
        produce_request::TopicProduceData::default()
            .with_name(TopicName(s(topic)))
            .with_partition_data(vec![produce_request::PartitionProduceData::default().with_index(0).with_records(Some(data))]),
    ]);
    let r = c.call(9, &req).await;
    let p = &r.responses[0].partition_responses[0];
    (p.error_code, p.base_offset)
}

/// The batches of a topic as they're handed to a consumer: `(base offset, bytes)`.
async fn batches(c: &mut Conn, topic: &str) -> Vec<(i64, Bytes)> {
    let (mut out, mut offset) = (vec![], 0);
    loop {
        let req = FetchRequest::default().with_replica_id(BrokerId(-1)).with_max_wait_ms(0).with_max_bytes(4 << 20).with_session_epoch(-1).with_topics(vec![
            fetch_request::FetchTopic::default()
                .with_topic(TopicName(s(topic)))
                .with_partitions(vec![fetch_request::FetchPartition::default().with_partition(0).with_fetch_offset(offset).with_partition_max_bytes(1 << 20).with_current_leader_epoch(-1)]),
        ]);
        let p = c.call(12, &req).await.responses[0].partitions[0].clone();
        assert_eq!(p.error_code, 0);
        if offset >= p.high_watermark {
            return out;
        }
        let data = p.records.unwrap();
        for (at, h) in batch::headers(&data) {
            if h.next_offset() > offset {
                out.push((h.base_offset, data.slice(at..at + h.size)));
                offset = h.next_offset();
            }
        }
    }
}

async fn by_time(c: &mut Conn, topic: &str, ts: i64) -> (i16, i64) {
    let req = ListOffsetsRequest::default().with_replica_id(BrokerId(-1)).with_topics(vec![
        list_offsets_request::ListOffsetsTopic::default()
            .with_name(TopicName(s(topic)))
            .with_partitions(vec![list_offsets_request::ListOffsetsPartition::default().with_partition_index(0).with_current_leader_epoch(-1).with_timestamp(ts)]),
    ]);
    let p = c.call(7, &req).await.topics[0].partitions[0].clone();
    (p.error_code, p.offset)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_compacted_topic_refuses_it() {
    let tb = TestBroker::start("unpacked-produce").await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "state", &[("cleanup.policy", "compact")]).await;
    let large = ResponseError::MessageTooLarge.code();
    assert_eq!(produce(&mut c, "state", batch_of("a", None, true, 1000)).await.0, large);
    // Too large as it is.
    let rec = NewRecord { key: Some(Bytes::from_static(b"a")), value: Some(Bytes::from(vec![7; 2 << 20])), ..Default::default() };
    assert_eq!(produce(&mut c, "state", batch::build(&[rec], Default::default(), 1000)).await.0, large);
    assert_eq!(produce(&mut c, "state", batch_of("a", Some("1"), false, 1000)).await, (0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_says_so_and_goes_on_after_it() {
    let tb = TestBroker::start("unpacked-read").await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "plain", &[("retention.ms", "-1")]).await;
    for (at, b) in [batch_of("a", Some("1"), false, 1000), batch_of("b", None, true, 2000), batch_of("a", Some("2"), false, 3000)].into_iter().enumerate() {
        assert_eq!(produce(&mut c, "plain", b).await, (0, at as i64), "an ordinary topic never looks into it");
    }
    assert_eq!(by_time(&mut c, "plain", 500).await, (0, 0));
    assert_ne!(by_time(&mut c, "plain", 1500).await.0, 0);
    let read = async |from: i64| {
        let r = reqwest::get(format!("{}/v1/streams/test/topics/plain/partitions/0/records?offset={from}", tb.http)).await.unwrap();
        (r.status().as_u16(), r.json::<serde_json::Value>().await.unwrap())
    };
    let (status, r) = read(0).await;
    assert_eq!((status, r["records"].as_array().unwrap().len(), &r["next_offset"]), (200, 1, &1.into()), "what's before it: {r}");
    let (status, r) = read(1).await;
    assert!(status == 400 && r.to_string().contains("from offset 2"), "{status} {r}");
    let (status, r) = read(2).await;
    assert_eq!((status, &r["records"][0]["value"]), (200, &"2".into()), "{r}");
    // The whole topic: as far as it goes, and then it says so.
    let all = reqwest::get(format!("{}/v1/streams/test/topics/plain/records", tb.http)).await.unwrap().json::<serde_json::Value>().await.unwrap();
    assert_eq!((all["records"].as_array().unwrap().len(), &all["cursor"]), (1, &"0.1".into()), "{all}");
}

/// It was stored in an ordinary topic, which is then compacted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compaction_goes_around_it() {
    let tb = TestBroker::start_with("unpacked-compact", |c| c.compaction_grace_ms = 0).await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "state", &[("segment.bytes", "1024"), ("retention.ms", "-1")]).await;
    let (now, large) = (stream_broker::ids::now_ms(), batch_of("x", None, true, 1000));
    // `x` has a value before it and is deleted after it, long ago.
    for b in [batch_of("x", Some("1"), false, 1000), batch_of("a", Some("1"), false, 1000), large.clone(), batch_of("x", None, false, 1000)] {
        assert_eq!(produce(&mut c, "state", b).await.0, 0);
    }
    let filler = "-".repeat(600);
    for i in 0..10 {
        produce(&mut c, "state", batch_of("a", Some(&format!("{i}{filler}")), false, now)).await;
    }
    let topic = tb.broker.find_stream("test").unwrap().topic("state").unwrap();
    let part = topic.partition(0).unwrap();
    let configs = [("cleanup.policy", "compact"), ("segment.bytes", "1024"), ("min.cleanable.dirty.ratio", "0.01"), ("delete.retention.ms", "0"), ("retention.ms", "-1")];
    tb.broker.set_topic_configs(&topic, configs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), false).unwrap();
    for round in 0..3 {
        let until = Instant::now() + Duration::from_secs(30);
        let to = part.loaded().map_or(0, |l| l.high_watermark()) - 3;
        while part.loaded().is_none_or(|l| l.cleaned_to() < to) {
            assert!(Instant::now() < until, "round {round}: no pass came to its end");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let there = batches(&mut c, "state").await;
        let at = |o: i64| there.iter().find(|(b, _)| *b == o).map(|(_, b)| b.clone());
        // (A batch's first twelve bytes and its epoch are the log's own.)
        assert_eq!(at(2).expect("it's still there")[21..], large[21..], "round {round}");
        assert!(at(0).is_none() && at(1).is_none(), "round {round}: older values of what's after it are gone");
        assert!(at(3).is_some(), "round {round}: `x` stays deleted");
        for i in 0..4 {
            produce(&mut c, "state", batch_of("a", Some(&format!("{round}.{i}{filler}")), false, now)).await;
        }
    }
}

/// Records as JSON over HTTP, whatever is in them: each read answers, and goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_as_json_whatever_is_in_them() {
    let tb = TestBroker::start("unpacked-json").await;
    let mut c = Conn::connect(&tb.addr).await;
    create(&mut c, "json", &[("max.message.bytes", "100000000"), ("retention.ms", "-1")]).await;
    let deep = "[".repeat(5000) + &"]".repeat(5000);
    let long = format!("[{}0]", "0, ".repeat(5 << 20));
    for v in [r#"{"b": 1, "a": [1.0]}"#, &deep, &long] {
        assert_eq!(produce(&mut c, "json", batch_of("k", Some(v), false, 1000)).await.0, 0);
    }
    // Over 32 MiB once they're written: zeros are six bytes each.
    let zeros = NewRecord { value: Some(Bytes::from(vec![0; 6 << 20])), ..Default::default() };
    assert_eq!(produce(&mut c, "json", batch::build(&[zeros], Default::default(), 1000)).await.0, 0);
    assert_eq!(produce(&mut c, "json", batch_of("k", Some("last"), false, 1000)).await.0, 0);
    let read = async |path: &str| {
        let r = reqwest::get(format!("{}/v1/streams/test/topics/json/{path}", tb.http)).await.unwrap();
        assert!(r.headers()["content-type"] == "application/json");
        (r.status().as_u16(), r.text().await.unwrap())
    };
    let (status, first) = read("partitions/0/records?limit=1").await;
    assert!(status == 200 && first.contains(r#""value":{"a":[1.0],"b":1}"#), "{}", &first[..first.len().min(300)]);
    let (status, r) = read("partitions/0/records?offset=1&limit=1").await;
    assert!(status == 200 && r.contains(&format!(r#""value":"{deep}""#)), "as text");
    let (status, r) = read("partitions/0/records?offset=2&limit=1").await;
    assert!(status == 200 && r.contains(&long), "as it was produced");
    let (status, r) = read("partitions/0/records?offset=3").await;
    assert!(status == 400 && r.contains("from offset 4"), "{status} {}", &r[..r.len().min(300)]);
    assert!(read("partitions/0/records?offset=4").await.1.contains(r#""value":"last""#));
    // A group over HTTP gets past the deep one, and past the refused one once somebody has committed that.
    let group = "records?group=g&consumer=c&limit=3";
    let (status, r) = read(group).await;
    assert!(status == 200 && r.starts_with(r#"{"commit":[{"offset":3,"partition":0,"topic":"json"}],"consumer":"c","group":"g","lease_ms":30000,"partitions":[0],"records":[{"#), "{}", &r[..r.len().min(300)]);
    for _ in 0..2 {
        assert_eq!(read(group).await.0, 400);
    }
    let commit = async |offset: i64| {
        let body = serde_json::json!({ "consumer": "c", "offsets": [{ "topic": "json", "partition": 0, "offset": offset }] });
        let r = reqwest::Client::new().post(format!("{}/v1/streams/test/groups/g/commit", tb.http)).json(&body).send().await.unwrap();
        assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    };
    // (Never back.)
    for offset in [1, 4, 2] {
        commit(offset).await;
    }
    let (status, r) = read(group).await;
    assert!(status == 200 && r.contains(r#""value":"last""#), "{}", &r[..r.len().min(300)]);
}
