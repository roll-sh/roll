//! roll storage on several nodes in one process (docs/storage/architecture.md, "Many nodes"):
//! requests through any node reach the metadata's owner (and so does the flow guard's question
//! whether a bucket is public, and a call through roll's MCP server arrives marked), a standby takes over from a killed
//! owner with every acknowledged write, a drain hands the metadata off without failing a
//! request (nor one the owner still runs when its store closes), a deposed owner can't commit,
//! and events recorded before a crash reach their
//! destination from the next owner. Each runs on roll-cluster's memory backend and on DynamoDB
//! Local (`ROLL_CLUSTER_TEST_DYNAMODB`; skipped without it).

mod common;

use common::held::{HANDOFF, Held};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicUsize;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{CompletedMultipartUpload, CompletedPart, Event, NotificationConfiguration, QueueConfiguration};
use common::fleet::*;
use common::*;
use futures::future::BoxFuture;
use s3_server::{Delivery, EventSink, RollDestination};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

macro_rules! on_backends {
    ($($name:ident),* $(,)?) => {
        mod memory {
            $(#[tokio::test(flavor = "multi_thread")]
            async fn $name() {
                super::$name(super::Kind::Memory).await
            })*
        }
        mod dynamodb {
            $(#[tokio::test(flavor = "multi_thread")]
            async fn $name() {
                super::$name(super::Kind::DynamoDb).await
            })*
        }
    };
}

on_backends!(
    requests_through_any_node_reach_the_owner,
    the_owner_killed_a_standby_takes_over_with_every_acknowledged_write,
    a_drain_hands_the_metadata_off_without_failing_a_request,
    a_node_that_stops_stays_for_the_answers_it_sends,
    a_download_goes_on_while_the_metadata_moves,
    a_small_body_is_kept_only_for_a_known_caller_and_while_there_is_room,
    a_small_body_that_hardly_comes_is_passed_on_as_it_comes,
    a_refusal_reaches_whoever_still_sends_through_another_node,
    small_uploads_go_through_an_owner_from_before_the_question_and_its_handoff,
    a_sign_in_waits_while_the_metadata_moves_whoever_else_waits,
    a_write_still_running_when_the_store_closes_is_written_once_by_the_next_owner,
    a_write_waiting_as_the_store_closes_slowly_is_written_once_by_the_next_owner,
    a_request_waiting_for_a_store_to_open_doesnt_keep_the_lease_there,
    a_stopping_node_waits_for_the_requests_the_next_owner_has_to_answer,
    a_deposed_owner_cannot_commit,
    events_recorded_before_a_crash_reach_their_destination_from_the_next_owner,
);

/// A client that doesn't retry: whatever the nodes answer, the test sees.
fn strict(n: &Node) -> aws_sdk_s3::Client {
    let conf = client(&n.endpoint, ACCESS, SECRET).config().to_builder().retry_config(aws_sdk_s3::config::retry::RetryConfig::disabled()).build();
    aws_sdk_s3::Client::from_conf(conf)
}

async fn put(c: &aws_sdk_s3::Client, bucket: &str, key: &str, body: Vec<u8>) {
    c.put_object().bucket(bucket).key(key).body(ByteStream::from(body)).send().await.unwrap_or_else(|e| panic!("PUT {key}: {e:?}"));
}

async fn get(c: &aws_sdk_s3::Client, bucket: &str, key: &str) -> Vec<u8> {
    let r = c.get_object().bucket(bucket).key(key).send().await.unwrap_or_else(|e| panic!("GET {key}: {e:?}"));
    r.body.collect().await.unwrap().into_bytes().to_vec()
}

async fn requests_through_any_node_reach_the_owner(kind: Kind) {
    let Some(f) = Fleet::start(kind, "route", 3).await else { return };
    let tenures = f.tenures();
    let via = f.non_owner(&[]);
    let c = strict(&f.nodes[via]);
    c.create_bucket().bucket("route").send().await.unwrap();
    // A small body (kept by the forwarder), a big one (streamed through), and a multipart upload.
    put(&c, "route", "small", b"hello".to_vec()).await;
    let big = data(9 << 20, 3);
    put(&c, "route", "big", big.clone()).await;
    let up = c.create_multipart_upload().bucket("route").key("multi").send().await.unwrap();
    let id = up.upload_id().unwrap();
    let (one, two) = (data(6 << 20, 1), data(1000, 2));
    let mut parts = Vec::new();
    for (n, body) in [(1, &one), (2, &two)] {
        let p = c.upload_part().bucket("route").key("multi").upload_id(id).part_number(n).body(ByteStream::from(body.clone())).send().await.unwrap();
        parts.push(CompletedPart::builder().part_number(n).e_tag(p.e_tag().unwrap()).build());
    }
    c.complete_multipart_upload().bucket("route").key("multi").upload_id(id).multipart_upload(CompletedMultipartUpload::builder().set_parts(Some(parts)).build()).send().await.unwrap();
    // Read back through every node.
    for n in &f.nodes {
        let c = strict(n);
        assert_eq!(get(&c, "route", "small").await, b"hello");
        assert_eq!(get(&c, "route", "big").await, big);
        assert_eq!(get(&c, "route", "multi").await, [one.clone(), two.clone()].concat());
    }
    let listed = c.list_objects_v2().bucket("route").send().await.unwrap();
    assert_eq!(listed.contents().iter().filter_map(|o| o.key()).collect::<Vec<_>>(), ["big", "multi", "small"]);
    // Whether anyone reads a bucket (roll's flow guard asks before a write) is answered on a node
    // without the metadata too, by its owner: so a private bucket's write isn't held there.
    let asks = &f.nodes[via].storage;
    assert!(asks.store().is_none(), "asked away from the metadata");
    assert_eq!(asks.readers("route").await, Ok(Some(s3_server::Readers::Account)));
    assert_eq!(asks.readers("nobody-made-this").await, Ok(None));
    assert_eq!(asks.default_account().await, Ok(f.store().default_account_id()), "the gate asks it on every node");
    let policy = serde_json::json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::route/*"}]});
    assert_eq!(asks.policy_lets_others_read("route", &policy.to_string()).await, Ok(Some(true)), "asked before it's put");
    c.put_bucket_policy().bucket("route").policy(policy.to_string()).send().await.unwrap();
    assert_eq!(asks.readers("route").await, Ok(Some(s3_server::Readers::Anyone)));
    c.delete_bucket_policy().bucket("route").send().await.unwrap();
    // A tool call through roll's MCP server (an agent's too) reaches the owner still marked as
    // one, as roll secrets and the flow guard read it there (#3016); a plain request arrives
    // unmarked. Unsigned, so S3 refuses it there: only the mark is looked at.
    let http = reqwest::Client::new();
    for (kind, mark) in [(Some("mcp"), "mcp"), (Some("agent"), "agent"), (None, "none")] {
        let mut req = http.get(format!("{}/route", f.nodes[via].endpoint));
        if let Some(k) = kind {
            req = req.header("x-test-mcp", k);
        }
        let r = req.send().await.unwrap();
        assert_eq!(r.headers().get("x-test-hop").and_then(|v| v.to_str().ok()), Some(mark), "{kind:?}: {}", r.status());
    }
    // The metadata never moved meanwhile; a standby's copy keeps up with the log.
    assert_eq!(f.tenures(), tenures);
    let seq = f.store().stats().unwrap().log.seq;
    eventually(10, "a standby to follow the log", || f.nodes.iter().any(|n| n.storage.status().following.is_some_and(|s| s >= seq))).await;
}

async fn the_owner_killed_a_standby_takes_over_with_every_acknowledged_write(kind: Kind) {
    let Some(f) = Fleet::start(kind, "kill", 3).await else { return };
    let old = f.wait_owner().await;
    let via = f.non_owner(&[]);
    let c = strict(&f.nodes[via]);
    c.create_bucket().bucket("kill").send().await.unwrap();
    for i in 0..20 {
        put(&c, "kill", &format!("k{i}"), format!("value {i}").into_bytes()).await;
    }
    let seq = f.store().stats().unwrap().log.seq;
    eventually(10, "a standby to follow the log", || f.nodes.iter().any(|n| n.storage.status().following.is_some_and(|s| s >= seq))).await;
    let killed = Instant::now();
    f.nodes[old].kill();
    let tenures = f.tenures();
    let new = f.wait_owner_not(Some(old)).await;
    assert!(killed.elapsed() < Duration::from_secs(10), "took over in {:?}", killed.elapsed());
    // Every acknowledged write is there, through a node that never owned the metadata.
    let c = strict(&f.nodes[f.non_owner(&[old])]);
    for i in 0..20 {
        assert_eq!(get(&c, "kill", &format!("k{i}")).await, format!("value {i}").into_bytes());
    }
    put(&c, "kill", "after", b"x".to_vec()).await;
    assert_eq!(f.nodes[new].storage.status().tenures, tenures[new] + 1);
}

async fn a_drain_hands_the_metadata_off_without_failing_a_request(kind: Kind) {
    let Some(f) = Fleet::start(kind, "drain", 3).await else { return };
    let owner = f.wait_owner().await;
    let via = f.non_owner(&[owner]);
    let c = strict(&f.nodes[via]);
    c.create_bucket().bucket("drain").send().await.unwrap();
    let (stop, written) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let writer = {
        let (c, stop, written) = (c.clone(), stop.clone(), written.clone());
        tokio::spawn(async move {
            let mut failed = Vec::new();
            while !stop.load(Ordering::SeqCst) {
                let key = format!("w{:04}", written.load(Ordering::SeqCst));
                match c.put_object().bucket("drain").key(&key).body(ByteStream::from(key.clone().into_bytes())).send().await {
                    Ok(_) => _ = written.fetch_add(1, Ordering::SeqCst),
                    Err(e) => failed.push(format!("{key}: {e:?}")),
                }
                if let Err(e) = c.head_object().bucket("drain").key("w0000").send().await {
                    failed.push(format!("HEAD: {e:?}"));
                }
            }
            failed
        })
    };
    // Writes before it, through it and after it, however fast the machine is.
    let more = async |by: usize| {
        let want = written.load(Ordering::SeqCst) + by;
        eventually(20, "more writes", || written.load(Ordering::SeqCst) >= want).await;
    };
    more(5).await;
    let tenures = f.tenures();
    let handoffs = handoff_entries(&f).await;
    let (old, new) = f.drain_owner().await;
    assert_eq!(old, owner);
    more(5).await;
    stop.store(true, Ordering::SeqCst);
    let failed = writer.await.unwrap();
    assert!(failed.is_empty(), "requests failed during the handoff: {failed:#?}");
    let listed = c.list_objects_v2().bucket("drain").max_keys(1000).send().await.unwrap();
    assert_eq!(listed.contents().len(), written.load(Ordering::SeqCst));
    assert_eq!(f.nodes[new].storage.status().tenures, tenures[new] + 1);
    // The old owner's last entry in the log says it handed off.
    assert_eq!(handoff_entries(&f).await, handoffs + 1);
}

/// An answer that a stopping node still sends, through another node, comes whole, also when the node waits for object storage in the
/// middle of it. The metadata moves at once all the same, and the node is gone as soon as the answer is sent.
async fn a_node_that_stops_stays_for_the_answers_it_sends(kind: Kind) {
    const SIZE: usize = 40 << 20;
    let Some((held, f)) = Held::fleet(kind, "stays", Duration::from_secs(30)).await else { return };
    let owner = f.wait_owner().await;
    let away = f.non_owner(&[]);
    let c = strict(&f.nodes[away]);
    c.create_bucket().bucket("stays").send().await.unwrap();
    let bytes = data(SIZE, 5);
    put(&c, "stays", "k", bytes.clone()).await;
    held.reads.store(true, Ordering::SeqCst);
    let mut body = c.get_object().bucket("stays").key("k").send().await.unwrap().body;
    let mut got = body.next().await.unwrap().unwrap().to_vec();
    let read = async {
        // (The metadata moves first: an owner that waited for the answer would never let it go.)
        f.wait_owner_not(Some(owner)).await;
        // Longer than it takes the others to call a node gone. (They end what they pass on from one when there is nothing of it to read.)
        let storage = async {
            tokio::time::sleep(Duration::from_secs(8)).await;
            assert!(held.reads_waiting.load(Ordering::SeqCst) > 0, "the answer didn't wait for object storage");
            held.reads_go.send_replace(true);
        };
        let rest = async {
            while let Some(b) = body.next().await {
                got.extend_from_slice(&b.unwrap_or_else(|e| panic!("cut after {} of {SIZE} bytes: {e}", got.len())));
            }
            Instant::now()
        };
        tokio::join!(storage, rest).1
    };
    let stop = async {
        f.nodes[owner].stop().await;
        Instant::now()
    };
    let (sent, gone) = tokio::join!(read, stop);
    assert!(got == bytes, "{} of {SIZE} bytes, or others", got.len());
    let after = gone.saturating_duration_since(sent);
    assert!(after < Duration::from_secs(15), "the node stayed for {after:?} after its last answer");
}

/// Downloads that began before a handoff and are read slowly get their every byte after it, through the owner and through
/// another node: of an object that the gateway's cache reads in runs, of a range of it, and of one too large for the cache.
async fn a_download_goes_on_while_the_metadata_moves(kind: Kind) {
    const CHUNK: usize = 256 << 10;
    const CACHED: usize = 40 << 20;
    let cache = |c: &mut s3_server::Config| {
        // (Room for few of its chunks: they come from object storage.)
        c.cache = s3_server::CacheConfig { memory_bytes: 1 << 20, chunk_bytes: CHUNK as u64, max_object_bytes: CACHED as u64, run_chunks: 4, ..Default::default() };
    };
    let Some(f) = Fleet::start_with(kind, "slow", 3, cache, None).await else { return };
    let owner = f.wait_owner().await;
    let away = f.non_owner(&[]);
    let c = strict(&f.nodes[away]);
    c.create_bucket().bucket("slow").send().await.unwrap();
    let bytes = data(CACHED + 1, 3);
    put(&c, "slow", "cached", bytes[..CACHED].to_vec()).await;
    put(&c, "slow", "large", bytes.clone()).await;
    let mut downloads = Vec::new();
    for node in [owner, away] {
        for (key, range) in [("cached", 0..CACHED), ("cached", 1000..CACHED - 1000), ("large", 0..CACHED + 1)] {
            let whole = range.len() == bytes.len() || range.len() == CACHED;
            let get = strict(&f.nodes[node]).get_object().bucket("slow").key(key).set_range((!whole).then(|| format!("bytes={}-{}", range.start, range.end - 1)));
            let mut body = get.send().await.unwrap().body;
            let first = body.next().await.unwrap().unwrap();
            downloads.push((format!("{key} {range:?} through {}", if node == owner { "the owner" } else { "another node" }), range, first, body));
        }
    }
    let (old, _) = f.drain_owner().await;
    assert_eq!(old, owner);
    let mut cut = Vec::new();
    for (what, range, first, mut body) in downloads {
        let mut got = first.to_vec();
        let end = loop {
            match body.next().await {
                Some(Ok(b)) => got.extend_from_slice(&b),
                Some(Err(e)) => break Some(e.to_string()),
                None => break None,
            }
        };
        if end.is_some() || got != bytes[range.clone()] {
            cut.push(format!("{what}: {} of {} bytes, {end:?}", got.len(), range.len()));
        }
    }
    assert!(cut.is_empty(), "cut: {cut:#?}");
}

/// Send a request's head and `body`, however much of it that is, and leave the connection open.
async fn begin(t: &TestServer, head: &str, body: &[u8]) -> tokio::net::TcpStream {
    use tokio::io::AsyncWriteExt;
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", t.port)).await.unwrap();
    s.write_all(format!("{head}\r\n").as_bytes()).await.unwrap();
    s.write_all(body).await.unwrap();
    s
}

/// The answer on a connection, up to its `end` (its last bytes), if it comes within `wait`.
async fn answer(s: &mut tokio::net::TcpStream, end: &str, wait: Duration) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let mut got = Vec::new();
    let read = async {
        while !String::from_utf8_lossy(&got).contains(end) {
            if s.read_buf(&mut got).await.unwrap() == 0 {
                break;
            }
        }
    };
    tokio::time::timeout(wait, read).await.ok()?;
    Some(String::from_utf8_lossy(&got).into_owned())
}

/// A signed PUT's head for `body`, whose length it tells.
fn put_head(t: &TestServer, path: &str, body: &[u8], access: &str, secret: &str) -> String {
    let mut raw = Raw::new("PUT", path);
    raw.payload_hash = Some(sha256_hex(body));
    let (auth, headers) = raw.sign(t, access, secret);
    let mut head = format!("PUT {path} HTTP/1.1\r\nauthorization: {auth}\r\ncontent-length: {}\r\n", body.len());
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head
}

/// Who's asking is judged by the owner from the headers, through any node, before any of a small
/// body is read. Known callers' bodies are kept while there's room; without any, a request goes on
/// as one with a big body does.
async fn a_small_body_is_kept_only_for_a_known_caller_and_while_there_is_room(kind: Kind) {
    let Some(f) = Fleet::start(kind, "small", 2).await else { return };
    let owner = f.wait_owner().await;
    let away = f.non_owner(&[]);
    let c = strict(&f.nodes[away]);
    c.create_bucket().bucket("small").send().await.unwrap();
    let soon = Duration::from_secs(5);
    let mib = data(1 << 20, 7);
    for i in [owner, away] {
        let t = f.server(i);
        // Their bodies never come, and nobody waits for them.
        let unsigned = format!("PUT /small/a HTTP/1.1\r\nhost: 127.0.0.1:{}\r\ncontent-length: {}\r\n", t.port, mib.len());
        for (head, code) in [(put_head(&t, "/small/a", &mib, "nobody", SECRET), "InvalidAccessKeyId"), (put_head(&t, "/small/a", &mib, ACCESS, "wrong"), "SignatureDoesNotMatch"), (unsigned, "AccessDenied")] {
            let mut s = begin(&t, &head, b"").await;
            let text = answer(&mut s, "</Error>", soon).await.unwrap_or_else(|| panic!("node {i}: {code} waits for the body"));
            assert!(text.starts_with("HTTP/1.1 403") && error_code(&text) == code, "node {i}: {text}");
        }
        // Nor for one to the CDN's reports, which take a POST only.
        let mut s = begin(&t, &format!("PUT /_roll/cdn/usage HTTP/1.1\r\nhost: 127.0.0.1:{}\r\ncontent-length: {}\r\n", t.port, mib.len()), b"").await;
        let text = answer(&mut s, "\r\n\r\n", soon).await.unwrap_or_else(|| panic!("node {i}: a report's method waits for the body"));
        assert!(text.starts_with("HTTP/1.1 405"), "node {i}: {text}");
        // One that sends its body all the same reads the same answer.
        let r = Raw { body: mib.clone(), ..Raw::new("PUT", "/small/a") }.send_as(&t, "nobody", SECRET).await;
        assert_eq!(status_code(r).await, (403, "InvalidAccessKeyId".into()));
        // So does one that sends it once told to (a forward asks for the body at once).
        let four = data(4 << 20, 9);
        let mut s = begin(&t, &format!("{}expect: 100-continue\r\n", put_head(&t, "/small/a", &four, "nobody", SECRET)), b"").await;
        let mut text = answer(&mut s, "\r\n\r\n", soon).await.expect("an answer");
        assert!(i == away || text.starts_with("HTTP/1.1 403"), "the owner doesn't tell it to send: {text}");
        if text.starts_with("HTTP/1.1 100") {
            tokio::io::AsyncWriteExt::write_all(&mut s, &four).await.expect("the connection stays open");
        }
        if !text.contains("</Error>") {
            text += &answer(&mut s, "</Error>", soon).await.expect("an answer");
        }
        assert!(text.contains("HTTP/1.1 403") && error_code(&text) == "InvalidAccessKeyId", "node {i}: {text}");
        // A URL signed beforehand, and one who asks whether to send (told to, being known).
        let presigned = s3_proto::sigv4::presign_url(&s3_proto::sigv4::Presign { method: "PUT", endpoint: &t.endpoint, path: "/small/presigned", query: &[], access_key: ACCESS, secret: SECRET, region: REGION, now: now_s(), expires_s: 600 });
        assert_eq!(reqwest::Client::new().put(presigned).body(mib.clone()).send().await.unwrap().status(), 200);
        assert_eq!(get(&c, "small", "presigned").await, mib);
        let mut s = begin(&t, &format!("{}expect: 100-continue\r\n", put_head(&t, "/small/told", &mib, ACCESS, SECRET)), b"").await;
        let told = answer(&mut s, "\r\n\r\n", soon).await.expect("told to send");
        assert!(told.starts_with("HTTP/1.1 100"), "{told}");
        tokio::io::AsyncWriteExt::write_all(&mut s, &mib).await.unwrap();
        let done = answer(&mut s, "\r\n\r\n", soon).await.expect("an answer");
        assert!(done.starts_with("HTTP/1.1 200"), "{done}");
        // A form, whose signature is in its body.
        let day = &s3_proto::time::amz_date(now_s())[..8];
        let (credential, date) = (format!("{ACCESS}/{day}/{REGION}/s3/aws4_request"), s3_proto::time::amz_date(now_s()));
        let conditions = serde_json::json!([{"bucket": "small"}, {"key": "form"}, {"x-amz-algorithm": "AWS4-HMAC-SHA256"}, {"x-amz-credential": credential}, {"x-amz-date": date}]);
        let policy = s3_proto::checksum::b64(serde_json::json!({"expiration": s3_proto::time::iso8601_ms((now_s() + 600) * 1000), "conditions": conditions}).to_string().as_bytes());
        let signature = s3_proto::sigv4::sign(&s3_proto::sigv4::signing_key(SECRET, day, REGION, "s3"), &policy);
        let mut form = String::new();
        for (k, v) in [("key", "form"), ("x-amz-algorithm", "AWS4-HMAC-SHA256"), ("x-amz-credential", &credential), ("x-amz-date", &date), ("policy", &policy), ("x-amz-signature", &signature)] {
            form.push_str(&format!("--b\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"));
        }
        form.push_str("--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"f\"\r\n\r\nfrom a form\r\n--b--\r\n");
        let r = reqwest::Client::new().post(format!("{}/small", t.endpoint)).header("content-type", "multipart/form-data; boundary=b").body(form).send().await.unwrap();
        assert_eq!(r.status(), 204, "{}", r.text().await.unwrap());
        assert_eq!(get(&c, "small", "form").await, b"from a form");
        // Two slow uploads take all the room there is. Another write goes on, and so do they.
        let mut slow = Vec::new();
        for key in ["slow-1", "slow-2"] {
            let path = format!("/small/{key}");
            slow.push(begin(&t, &put_head(&t, &path, &four, ACCESS, SECRET), &four[..1000]).await);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        put(&strict(&f.nodes[i]), "small", "meanwhile", mib.clone()).await;
        assert_eq!(get(&c, "small", "meanwhile").await, mib);
        for (mut s, key) in slow.into_iter().zip(["slow-1", "slow-2"]) {
            tokio::io::AsyncWriteExt::write_all(&mut s, &four[1000..]).await.unwrap();
            let done = answer(&mut s, "\r\n\r\n", Duration::from_secs(20)).await.expect("an answer");
            assert!(done.starts_with("HTTP/1.1 200"), "{key}: {done}");
            assert_eq!(get(&c, "small", key).await, four);
        }
        for key in ["presigned", "told", "form", "meanwhile", "slow-1", "slow-2"] {
            c.delete_object().bucket("small").key(key).send().await.unwrap();
        }
    }
}

/// A known caller's small body is waited for at first. One that takes long gives its place to others, and the node that keeps it needn't
/// stay for it; it arrives whole all the same.
async fn a_small_body_that_hardly_comes_is_passed_on_as_it_comes(kind: Kind) {
    let Some(f) = Fleet::start(kind, "hardly", 2).await else { return };
    let (owner, away) = (f.wait_owner().await, f.non_owner(&[]));
    let c = strict(&f.nodes[away]);
    c.create_bucket().bucket("hardly").send().await.unwrap();
    let body = data(300_000, 5);
    for i in [owner, away] {
        let (t, node) = (f.server(i), &f.nodes[i].storage);
        // One sends as it likes, the other once it's told to.
        let mut slow = Vec::new();
        for (key, expects) in [("likes", ""), ("told", "expect: 100-continue\r\n")] {
            let head = format!("{}{expects}", put_head(&t, &format!("/hardly/{key}"), &body, ACCESS, SECRET));
            let mut s = begin(&t, &head, b"").await;
            if !expects.is_empty() {
                let told = answer(&mut s, "\r\n\r\n", Duration::from_secs(5)).await.expect("told to send");
                assert!(told.starts_with("HTTP/1.1 100"), "{told}");
            }
            tokio::io::AsyncWriteExt::write_all(&mut s, &body[..1000]).await.unwrap();
            slow.push((key, s));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let began = Instant::now();
        node.finish(Duration::from_secs(1)).await;
        assert!(began.elapsed() >= Duration::from_secs(1), "node {i}: nobody waits for the bodies");
        node.finish(Duration::from_secs(20)).await;
        assert!(began.elapsed() < Duration::from_secs(10), "node {i}: they keep their places: {:?}", began.elapsed());
        for (key, mut s) in slow {
            tokio::io::AsyncWriteExt::write_all(&mut s, &body[1000..]).await.unwrap();
            let done = answer(&mut s, "\r\n\r\n", Duration::from_secs(20)).await.expect("an answer");
            assert!(done.starts_with("HTTP/1.1 200"), "node {i}, {key}: {done}");
            assert!(get(&c, "hardly", key).await == body, "node {i}, {key}: it arrives whole");
            c.delete_object().bucket("hardly").key(key).send().await.unwrap();
        }
    }
}

/// The owner answers before a body has come, and the node in between is still sending it: every
/// client gets that answer, never one about the connection.
async fn a_refusal_reaches_whoever_still_sends_through_another_node(kind: Kind) {
    let Some(f) = Fleet::start(kind, "refused", 2).await else { return };
    f.wait_owner().await;
    let away = f.non_owner(&[]);
    strict(&f.nodes[away]).create_bucket().bucket("refused").send().await.unwrap();
    let t = f.server(away);
    let http = reqwest::Client::new();
    let day = &s3_proto::time::amz_date(now_s())[..8];
    let mut form = String::new();
    for (k, v) in [("key", "form".to_string()), ("x-amz-algorithm", "AWS4-HMAC-SHA256".into()), ("x-amz-credential", format!("nobody/{day}/{REGION}/s3/aws4_request")), ("x-amz-date", s3_proto::time::amz_date(now_s())), ("policy", "e30=".into()), ("x-amz-signature", "0".repeat(64))] {
        form.push_str(&format!("--b\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"));
    }
    form.push_str(&format!("--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"f\"\r\n\r\n{}\r\n--b--\r\n", "x".repeat(200_000)));
    let (t, http, form) = (&t, &http, bytes::Bytes::from(form));
    let bodies = [data(200_000, 1), data(1 << 20, 2), data(4 << 20, 3)].map(|b| (sha256_hex(&b), bytes::Bytes::from(b)));
    let sent = futures::StreamExt::buffer_unordered(
        futures::stream::iter((0..600).map(|n| {
            let (form, (hash, body)) = (form.clone(), &bodies[[0, 0, 0, 1, 0, 0, 0, 2][n % 8]]);
            async move {
                let r = if n % 5 == 4 {
                    http.post(format!("{}/refused", t.endpoint)).header("content-type", "multipart/form-data; boundary=b").body(form).send().await.unwrap()
                } else {
                    Raw { payload_hash: Some(hash.clone()), ..Raw::new("PUT", "/refused/a") }.request(t, "nobody", SECRET).body(body.clone()).send().await.unwrap()
                };
                (n, status_code(r).await)
            }
        })),
        16,
    );
    let wrong: Vec<_> = futures::StreamExt::collect::<Vec<_>>(sent).await.into_iter().filter(|(_, got)| *got != (403, "InvalidAccessKeyId".to_string())).collect();
    assert!(wrong.is_empty(), "{} of 600 got another answer: {:?}", wrong.len(), &wrong[..wrong.len().min(5)]);
}

/// An owner from before the question refuses it at its gate: no upload of a node that asks fails for
/// that, nor as the metadata goes on to a node that knows it.
async fn small_uploads_go_through_an_owner_from_before_the_question_and_its_handoff(kind: Kind) {
    let Some(f) = Fleet::start(kind, "before", 3).await else { return };
    let owner = f.wait_owner().await;
    let via = f.non_owner(&[]);
    let before = f.nodes[owner].before.clone();
    before.on.store(true, Ordering::SeqCst);
    let c = strict(&f.nodes[via]);
    c.create_bucket().bucket("before").send().await.unwrap();
    // The refusal is the request's own.
    let r = Raw { body: data(1000, 1), ..Raw::new("PUT", "/before/a") }.send_as(&f.server(via), "nobody", SECRET).await;
    assert_eq!(status_code(r).await, (403, "InvalidAccessKeyId".into()));
    let stop = AtomicBool::new(false);
    let puts = async {
        let mut n = 0;
        while !stop.load(Ordering::SeqCst) {
            put(&c, "before", &format!("k{n}"), data([1, 5000, 1 << 20][n % 3], n as u8)).await;
            n += 1;
        }
        n
    };
    let (written, ()) = tokio::join!(puts, async {
        eventually(20, "uploads through the old owner", || before.asked.load(Ordering::SeqCst) > 5).await;
        assert_eq!(f.drain_owner().await.0, owner);
        tokio::time::sleep(Duration::from_millis(500)).await;
        stop.store(true, Ordering::SeqCst);
    });
    for n in 0..written {
        assert_eq!(get(&c, "before", &format!("k{n}")).await, data([1, 5000, 1 << 20][n % 3], n as u8), "k{n}");
    }
}

/// A body of a length it tells that never comes.
struct Never(u64);

impl http_body::Body for Never {
    type Data = bytes::Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<Option<Result<http_body::Frame<bytes::Bytes>, Self::Error>>> {
        std::task::Poll::Pending
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.0)
    }
}

/// Signing in to the control plane, which nobody vouched for yet: kept in a room of its own while the
/// metadata moves, and once that's full of ones that never come it goes on all the same.
async fn a_sign_in_waits_while_the_metadata_moves_whoever_else_waits(kind: Kind) {
    let Some(f) = Fleet::start(kind, "door", 3).await else { return };
    f.wait_owner().await;
    let router = f.nodes[f.non_owner(&[])].storage.router(s3_server::cluster::Surface::Control);
    let send = |body: axum::body::Body| {
        let req = axum::http::Request::post("/v1/storage/console/signin").header("host", "roll").body(body).unwrap();
        tower::ServiceExt::oneshot(router.clone(), req)
    };
    let sign_in = async |n: usize| {
        let sent = format!("{{\"n\":{n}}}");
        let r = tokio::time::timeout(Duration::from_secs(30), send(sent.clone().into())).await.expect("an answer").unwrap();
        let status = r.status();
        let text = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        assert_eq!((status.as_u16(), &text[..]), (200, sent.as_bytes()), "sign-in {n}: {}", String::from_utf8_lossy(&text));
    };
    let stop = AtomicBool::new(false);
    tokio::join!(
        async {
            let mut n = 0;
            while !stop.load(Ordering::SeqCst) {
                sign_in(n).await;
                n += 1;
                // Once the metadata is on this node, a sign-in ends without waiting for anything.
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        },
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            f.drain_owner().await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            stop.store(true, Ordering::SeqCst);
        }
    );
    // More than the room takes.
    let waiting: Vec<_> = (0..300).map(|_| tokio::spawn(send(axum::body::Body::new(Never(64 << 10))))).collect();
    tokio::time::sleep(Duration::from_millis(500)).await;
    sign_in(0).await;
    assert!(waiting.iter().all(|w| !w.is_finished()));
    // Nor do they take what known callers have.
    let c = strict(&f.nodes[f.non_owner(&[])]);
    c.create_bucket().bucket("door").send().await.unwrap();
    put(&c, "door", "a", data(1 << 20, 3)).await;
    waiting.iter().for_each(|w| w.abort());
}

/// A bucket that keeps every version, so a write made twice shows.
async fn versioned(c: &aws_sdk_s3::Client, bucket: &str) {
    c.create_bucket().bucket(bucket).send().await.unwrap();
    let on = aws_sdk_s3::types::VersioningConfiguration::builder().status(aws_sdk_s3::types::BucketVersioningStatus::Enabled).build();
    c.put_bucket_versioning().bucket(bucket).versioning_configuration(on).send().await.unwrap();
}

/// How many versions each key has.
async fn versions(c: &aws_sdk_s3::Client, bucket: &str) -> BTreeMap<String, usize> {
    let mut n = BTreeMap::new();
    for v in c.list_object_versions().bucket(bucket).send().await.unwrap().versions() {
        *n.entry(v.key().unwrap().to_string()).or_default() += 1;
    }
    n
}

/// The owner still stores three writes' bytes when its patience ends: its store closes, the
/// metadata moves, and the next owner writes each once, judging their conditions as it finds
/// things. Whoever arrives meanwhile waits for it, however long the old owner was patient.
async fn a_write_still_running_when_the_store_closes_is_written_once_by_the_next_owner(kind: Kind) {
    // The old owner waits 6 s of these, longer than a lease lasts. Then the metadata moves: a
    // handoff isn't held up, or counted as failed, by what still runs. The other 4 s are for
    // closing the store, on a slow disk too.
    let Some((held, f)) = Held::fleet(kind, "running", Duration::from_secs(10)).await else { return };
    let old = f.wait_owner().await;
    let c = strict(&f.nodes[f.non_owner(&[])]);
    versioned(&c, "running").await;
    let first = c.put_object().bucket("running").key("there").body(ByteStream::from_static(b"one")).send().await.unwrap();
    held.blobs.store(3, Ordering::SeqCst);
    let write = |key: &'static str, if_match: Option<String>| {
        let new_only = if_match.is_none().then(|| "*".to_string());
        tokio::spawn(c.put_object().bucket("running").key(key).set_if_match(if_match).set_if_none_match(new_only).body(ByteStream::from_static(b"two")).send())
    };
    let (there, fresh, taken) = (write("there", first.e_tag().map(str::to_string)), write("fresh", None), write("taken", None));
    eventually(10, "the owner to store three blobs", || held.blobs_waiting.load(Ordering::SeqCst) == 3).await;
    let drain = {
        let cluster = f.nodes[old].cluster.clone();
        tokio::spawn(async move { cluster.drain(Duration::from_secs(20)).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    let big = data(9 << 20, 5);
    let arrived = {
        let (c, big) = (c.clone(), big.clone());
        tokio::spawn(async move {
            tokio::join!(put(&c, "running", "big", big), put(&c, "running", "small", b"small".to_vec()), get(&c, "running", "there")).2
        })
    };
    // They're served by the next owner, while the old one's three writes still run.
    assert_eq!(arrived.await.unwrap(), b"one");
    f.wait_owner_not(Some(old)).await;
    put(&c, "running", "taken", b"first".to_vec()).await;
    // Told to stop, it stays for them: the node they came through can't tell whether they were written.
    let stop = {
        let node = f.nodes[old].storage.clone();
        tokio::spawn(async move { node.finish(Duration::from_secs(60)).await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!stop.is_finished(), "gone while writes run");
    held.blobs_go.send_replace(true);
    there.await.unwrap().unwrap();
    fresh.await.unwrap().unwrap();
    let e = taken.await.unwrap().expect_err("somebody wrote it first");
    assert_eq!(e.raw_response().unwrap().status().as_u16(), 412, "{e:?}");
    tokio::time::timeout(Duration::from_secs(5), stop).await.expect("the old owner to go").unwrap();
    drain.await.unwrap();
    assert_eq!(f.nodes[old].cluster.stats().handoff_failures, 0);
    assert_eq!(get(&c, "running", "there").await, b"two");
    assert_eq!(get(&c, "running", "taken").await, b"first");
    assert_eq!(get(&c, "running", "big").await, big);
    let want = [("big", 1), ("fresh", 1), ("small", 1), ("taken", 1), ("there", 2)];
    assert_eq!(versions(&c, "running").await, BTreeMap::from(want.map(|(k, n)| (k.to_string(), n))));
}

/// The store closes so slowly that the metadata has moved before it's through. A write it still
/// let in, but no longer into the log, is the next owner's.
async fn a_write_waiting_as_the_store_closes_slowly_is_written_once_by_the_next_owner(kind: Kind) {
    let Some((held, f)) = Held::fleet(kind, "slowly", Duration::from_millis(1500)).await else { return };
    let old = f.wait_owner().await;
    let c = strict(&f.nodes[f.non_owner(&[])]);
    versioned(&c, "slowly").await;
    held.blobs.store(1, Ordering::SeqCst);
    held.handoff.store(true, Ordering::SeqCst);
    let write = tokio::spawn(c.put_object().bucket("slowly").key("late").if_none_match("*").body(ByteStream::from_static(b"late")).send());
    eventually(10, "the owner to store the blob", || held.blobs_waiting.load(Ordering::SeqCst) == 1).await;
    let drain = {
        let cluster = f.nodes[old].cluster.clone();
        tokio::spawn(async move { cluster.drain(Duration::from_secs(20)).await })
    };
    eventually(10, "the store to close", || held.handoff_waiting.load(Ordering::SeqCst)).await;
    held.blobs_go.send_replace(true);
    eventually(10, "the next owner", || (0..f.nodes.len()).any(|i| i != old && f.nodes[i].owns())).await;
    assert!(!write.is_finished(), "answered before the store closed");
    held.handoff_go.send_replace(true);
    write.await.unwrap().unwrap();
    drain.await.unwrap();
    assert_eq!(get(&c, "slowly", "late").await, b"late");
    assert_eq!(versions(&c, "slowly").await, BTreeMap::from([("late".to_string(), 1)]));
}

/// The metadata moves on while its new owner's store still opens, with a request waiting for that:
/// the lease goes once the store is through, and the request to the owner after it.
async fn a_request_waiting_for_a_store_to_open_doesnt_keep_the_lease_there(kind: Kind) {
    // Far apart: were the lease kept for the request, the handoff's 20 s would run out.
    let Some((held, f)) = Held::fleet_opening(kind, "opening", Duration::from_secs(20), Duration::from_secs(60)).await else { return };
    let old = f.wait_owner().await;
    strict(&f.nodes[old]).create_bucket().bucket("opening").send().await.unwrap();
    put(&strict(&f.nodes[old]), "opening", "there", b"one".to_vec()).await;
    held.takeover.store(true, Ordering::SeqCst);
    f.nodes[old].cluster.drain(Duration::from_secs(30)).await;
    eventually(20, "the next store to open", || held.takeover_waiting.load(Ordering::SeqCst)).await;
    let next = (0..f.nodes.len()).find(|i| f.nodes[*i].cluster.owns(lease_key())).expect("a node with the lease");
    let last = 3 - old - next;
    let read = {
        let c = strict(&f.nodes[last]);
        tokio::spawn(async move { get(&c, "opening", "there").await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    let drain = {
        let cluster = f.nodes[next].cluster.clone();
        tokio::spawn(async move { cluster.drain(Duration::from_secs(30)).await })
    };
    eventually(10, "the handoff to start", || f.nodes[next].cluster.guard(lease_key()).is_none()).await;
    held.takeover_go.send_replace(true);
    drain.await.unwrap();
    assert_eq!(f.nodes[next].cluster.stats().handoff_failures, 0);
    assert_eq!(read.await.unwrap(), b"one");
    assert_eq!(f.wait_owner().await, last);
}

/// A node that handed the metadata over stays for the requests its clients still wait for, until the
/// next owner's store is open, and no longer than it's given. That one opens meanwhile.
async fn a_stopping_node_waits_for_the_requests_the_next_owner_has_to_answer(kind: Kind) {
    let Some((held, f)) = Held::fleet_opening(kind, "stopping", Duration::from_secs(20), Duration::from_secs(60)).await else { return };
    let old = f.wait_owner().await;
    let c = strict(&f.nodes[old]);
    c.create_bucket().bucket("stopping").send().await.unwrap();
    held.takeover.store(true, Ordering::SeqCst);
    f.nodes[old].cluster.drain(Duration::from_secs(30)).await;
    eventually(20, "the next store to open", || held.takeover_waiting.load(Ordering::SeqCst)).await;
    let node = f.nodes[old].storage.clone();
    tokio::time::timeout(Duration::from_secs(5), node.finish(Duration::from_secs(60))).await.expect("nothing to wait for");
    // One whose client goes away is nobody's to wait for.
    let left = {
        let (c, node) = (c.clone(), node.clone());
        let read = tokio::spawn(async move { get(&c, "stopping", "late").await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        let stop = tokio::spawn(async move { node.finish(Duration::from_secs(60)).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!stop.is_finished(), "gone while a client waits");
        read.abort();
        stop
    };
    tokio::time::timeout(Duration::from_secs(5), left).await.expect("the node to go: its client did").unwrap();
    let write = tokio::spawn(async move { put(&c, "stopping", "late", b"late".to_vec()).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t = Instant::now();
    node.finish(Duration::from_millis(500)).await;
    assert!(t.elapsed() >= Duration::from_millis(500) && !write.is_finished(), "it waits as long as it's given");
    let stop = tokio::spawn(async move { node.finish(Duration::from_secs(60)).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!stop.is_finished(), "gone while a request waits");
    held.takeover_go.send_replace(true);
    tokio::time::timeout(Duration::from_secs(30), stop).await.expect("the node to go").unwrap();
    tokio::time::timeout(Duration::from_secs(1), write).await.expect("answered before the node goes").unwrap();
    assert_eq!(get(&strict(&f.nodes[f.wait_owner().await]), "stopping", "late").await, b"late");
}

/// Entries in the metadata log that end a tenure with a handoff.
async fn handoff_entries(f: &Fleet) -> usize {
    let mut n = 0;
    for l in s3_store::backend::list_all(&*f.backend, "s3/meta/wal/").await.unwrap() {
        let b = f.backend.get_bytes(&l.key).await.unwrap().unwrap();
        n += usize::from(b.windows(HANDOFF.len()).any(|w| w == HANDOFF));
    }
    n
}

async fn a_deposed_owner_cannot_commit(kind: Kind) {
    let Some(f) = Fleet::start(kind, "fence", 2).await else { return };
    let old = f.wait_owner().await;
    let stale = f.nodes[old].storage.store().unwrap();
    let c = strict(&f.nodes[f.non_owner(&[])]);
    c.create_bucket().bucket("fence").send().await.unwrap();
    // The owner stalls (no renewals) and is killed mid-tenure: its store is still open, as in a
    // process that kept running without its lease.
    f.nodes[old].cluster.fault_freeze(true);
    f.nodes[old].storage.fault_kill();
    let new = f.wait_owner_not(Some(old)).await;
    put(&c, "fence", "after", b"new owner".to_vec()).await;
    // Acting as if it still owned the metadata, it can't commit anything.
    let r = stale.create_bucket("stale", s3_store::BucketOptions::default()).await;
    assert!(matches!(r, Err(s3_store::StoreError::Unavailable(_))), "{r:?}");
    assert!(!stale.is_open());
    assert!(c.head_bucket().bucket("stale").send().await.is_err());
    assert_eq!(get(&c, "fence", "after").await, b"new owner");
    assert!(f.nodes[new].owns());
}

/// Delivers for every node but `refuse` (an owner that dies before its deliveries go out).
struct Sink {
    node: String,
    refuse: Arc<Mutex<Option<String>>>,
    got: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl EventSink for Sink {
    fn check<'a>(&'a self, _dest: &'a RollDestination) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn deliver<'a>(&'a self, _dest: &'a RollDestination, d: &'a Delivery) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if self.refuse.lock().unwrap().as_deref() == Some(self.node.as_str()) {
                return Err("unreachable".into());
            }
            self.got.lock().unwrap().push((self.node.clone(), d.event_name.clone(), d.key.clone()));
            Ok(())
        })
    }
}

async fn events_recorded_before_a_crash_reach_their_destination_from_the_next_owner(kind: Kind) {
    let refuse = Arc::new(Mutex::new(None::<String>));
    let got = Arc::new(Mutex::new(Vec::new()));
    let (r, g) = (refuse.clone(), got.clone());
    let sinks: OnOwner =
        Arc::new(move |node, server| server.notifier.set_sink(Arc::new(Sink { node: node.to_string(), refuse: r.clone(), got: g.clone() })));
    let Some(f) = Fleet::start_with(kind, "events", 3, |_| {}, Some(sinks)).await else { return };
    let old = f.wait_owner().await;
    let c = strict(&f.nodes[f.non_owner(&[])]);
    c.create_bucket().bucket("events").send().await.unwrap();
    let q = QueueConfiguration::builder().queue_arn("arn:roll:queues:%2F:uploads").events(Event::from("s3:ObjectCreated:*")).build().unwrap();
    c.put_bucket_notification_configuration().bucket("events").notification_configuration(NotificationConfiguration::builder().queue_configurations(q).build()).send().await.unwrap();
    *refuse.lock().unwrap() = Some(f.nodes[old].id.clone());
    put(&c, "events", "a.txt", b"a".to_vec()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let created = |got: &Mutex<Vec<(String, String, String)>>| got.lock().unwrap().iter().filter(|(_, e, _)| e.contains("ObjectCreated")).cloned().collect::<Vec<_>>();
    assert!(created(&got).is_empty(), "the owner couldn't deliver it");
    f.nodes[old].kill();
    let new = f.wait_owner_not(Some(old)).await;
    eventually(20, "the event from the new owner", || !created(&got).is_empty()).await;
    let delivered: Vec<(String, String, String)> = created(&got).into_iter().map(|(n, e, k)| (n, e.trim_start_matches("s3:").to_string(), k)).collect();
    assert_eq!(delivered, [(f.nodes[new].id.clone(), "ObjectCreated:Put".to_string(), "a.txt".to_string())]);
}

/// With nothing to follow a standby looks less and less often; with the first new entry it's as often as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_standby_looks_less_often_while_nothing_comes() {
    let (held, f) = Held::fleet(Kind::Memory, "beat", Duration::from_secs(2)).await.unwrap();
    let caught_up = async || {
        let seq = f.store().stats().unwrap().log.seq;
        eventually(10, "a standby to follow the log", || f.nodes.iter().any(|n| n.storage.status().following.is_some_and(|s| s >= seq))).await;
    };
    let quiet = async || {
        caught_up().await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let before = held.entries.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(4)).await;
        held.entries.load(Ordering::SeqCst) - before
    };
    let asked = quiet().await;
    assert!((3..=7).contains(&asked), "{asked} times in four seconds");
    let c = strict(&f.nodes[0]);
    c.create_bucket().bucket("beat").send().await.unwrap();
    caught_up().await;
    let before = held.entries.load(Ordering::SeqCst);
    for n in 0..10 {
        put(&c, "beat", &format!("k{n}"), b"x".to_vec()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let asked = held.entries.load(Ordering::SeqCst) - before;
    assert!(asked >= 10, "{asked} times in a second");
    let asked = quiet().await;
    assert!(asked <= 7, "{asked} times in four seconds");
}
