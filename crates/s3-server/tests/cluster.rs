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
    a_write_still_running_when_the_store_closes_is_written_once_by_the_next_owner,
    a_write_waiting_as_the_store_closes_slowly_is_written_once_by_the_next_owner,
    a_request_waiting_for_a_store_to_open_doesnt_keep_the_lease_there,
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
    held.blobs_go.send_replace(true);
    there.await.unwrap().unwrap();
    fresh.await.unwrap().unwrap();
    let e = taken.await.unwrap().expect_err("somebody wrote it first");
    assert_eq!(e.raw_response().unwrap().status().as_u16(), 412, "{e:?}");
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
