//! Event notifications, replication and inventory reports through the AWS SDK: the event JSON,
//! filters, test events, delivery to a test sink and to a webhook (a local axum server),
//! retries, destination validation, replication end to end, and inventory output.

mod common;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{
    DeleteMarkerReplication, DeleteMarkerReplicationStatus, Destination, Event, FilterRule, FilterRuleName, InventoryConfiguration, InventoryDestination, InventoryFormat, InventoryFrequency,
    InventoryIncludedObjectVersions, InventoryOptionalField, InventoryS3BucketDestination, InventorySchedule, NotificationConfiguration, NotificationConfigurationFilter, QueueConfiguration,
    ReplicationConfiguration, ReplicationRule, ReplicationRuleFilter, ReplicationRuleStatus, S3KeyFilter, Tag, Tagging, TopicConfiguration, VersioningConfiguration,
};
use common::*;
use futures::future::BoxFuture;
use s3_server::{Delivery, EventSink, RollDestination, Server};
use s3_store::sends::Unsent;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn code<E: aws_sdk_s3::error::ProvideErrorMetadata>(e: &aws_sdk_s3::error::SdkError<E, aws_sdk_s3::config::http::HttpResponse>) -> String {
    aws_sdk_s3::error::ProvideErrorMetadata::code(e).unwrap_or_default().to_string()
}

/// roll queues and streams, as far as storage can tell: a set of destinations that exist, and
/// what was delivered to them. Fails the next `fail` deliveries.
#[derive(Default)]
struct TestSink {
    known: Vec<RollDestination>,
    got: Mutex<Vec<(RollDestination, Delivery)>>,
    fail: AtomicU32,
}

impl EventSink for TestSink {
    fn check<'a>(&'a self, dest: &'a RollDestination) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { if self.known.contains(dest) { Ok(()) } else { Err(format!("{dest:?} doesn't exist")) } })
    }

    fn deliver<'a>(&'a self, dest: &'a RollDestination, d: &'a Delivery) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if self.fail.load(Ordering::SeqCst) > 0 {
                self.fail.fetch_sub(1, Ordering::SeqCst);
                return Err("queue unavailable".into());
            }
            if !self.known.contains(dest) {
                return Err("no such queue".into());
            }
            self.got.lock().unwrap().push((dest.clone(), d.clone()));
            Ok(())
        })
    }
}

impl TestSink {
    fn take(&self) -> Vec<(RollDestination, Value)> {
        self.got.lock().unwrap().drain(..).map(|(d, x)| (d, serde_json::from_slice(&x.body).unwrap())).collect()
    }
}

fn queue(name: &str) -> RollDestination {
    RollDestination::Queue { vhost: "/".into(), queue: name.into() }
}

async fn setup(tweak: impl FnOnce(&mut s3_server::Config)) -> (TestServer, Arc<Server>, Arc<TestSink>) {
    setup_full(|_| {}, tweak).await
}

/// [`setup`] with the store's configuration tweaked too (its clock).
async fn setup_full(store_tweak: impl FnOnce(&mut s3_store::StoreConfig), tweak: impl FnOnce(&mut s3_server::Config)) -> (TestServer, Arc<Server>, Arc<TestSink>) {
    let (t, server) = start_full(
        store_tweak,
        |c| {
            c.notify.dispatch_interval = None;
            c.notify.inventory_interval = None;
            c.notify.backoff_base = Duration::from_millis(5);
            c.notify.backoff_max = Duration::from_millis(20);
            tweak(c);
        },
    )
    .await;
    let sink = Arc::new(TestSink { known: vec![queue("orders"), queue("other"), RollDestination::Stream { stream: "main".into(), topic: "s3".into() }], ..Default::default() });
    server.notifier.set_sink(sink.clone());
    (t, server, sink)
}

async fn bucket(t: &TestServer, name: &str) {
    t.client.create_bucket().bucket(name).send().await.unwrap();
}

async fn versioned(t: &TestServer, name: &str) {
    bucket(t, name).await;
    t.client
        .put_bucket_versioning()
        .bucket(name)
        .versioning_configuration(VersioningConfiguration::builder().status(aws_sdk_s3::types::BucketVersioningStatus::Enabled).build())
        .send()
        .await
        .unwrap();
}

async fn put(t: &TestServer, b: &str, k: &str, body: &[u8]) -> aws_sdk_s3::operation::put_object::PutObjectOutput {
    t.client.put_object().bucket(b).key(k).body(ByteStream::from(body.to_vec())).send().await.unwrap()
}

fn queue_config(id: &str, arn: &str, events: &[&str], prefix: Option<&str>, suffix: Option<&str>) -> QueueConfiguration {
    let mut rules = Vec::new();
    if let Some(p) = prefix {
        rules.push(FilterRule::builder().name(FilterRuleName::Prefix).value(p).build());
    }
    if let Some(s) = suffix {
        rules.push(FilterRule::builder().name(FilterRuleName::Suffix).value(s).build());
    }
    let mut b = QueueConfiguration::builder().id(id).queue_arn(arn);
    for e in events {
        b = b.events(Event::from(*e));
    }
    if !rules.is_empty() {
        b = b.filter(NotificationConfigurationFilter::builder().key(S3KeyFilter::builder().set_filter_rules(Some(rules)).build()).build());
    }
    b.build().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn configuration_round_trip_test_event_and_records() {
    let (t, server, sink) = setup(|_| {}).await;
    bucket(&t, "notes").await;
    let c = &t.client;
    let cfg = NotificationConfiguration::builder()
        .queue_configurations(queue_config("images", "arn:roll:queues:/:orders", &["s3:ObjectCreated:*"], Some("img/"), Some(".jpg")))
        .topic_configurations(TopicConfiguration::builder().id("gone").topic_arn("arn:roll:streams:main:s3").events(Event::from("s3:ObjectRemoved:*")).build().unwrap())
        .build();
    c.put_bucket_notification_configuration().bucket("notes").notification_configuration(cfg).send().await.unwrap();
    // S3 sends each destination a test event when the configuration is put.
    let tests = sink.take();
    assert_eq!(tests.len(), 2);
    for (_, v) in &tests {
        assert_eq!(v["Event"], "s3:TestEvent");
        assert_eq!(v["Bucket"], "notes");
        assert_eq!(v["Service"], "Amazon S3");
    }
    let got = c.get_bucket_notification_configuration().bucket("notes").send().await.unwrap();
    let q = &got.queue_configurations()[0];
    assert_eq!((q.id(), q.queue_arn()), (Some("images"), "arn:roll:queues:/:orders"));
    let rules = q.filter().unwrap().key().unwrap().filter_rules();
    assert_eq!(rules.len(), 2);
    assert_eq!(got.topic_configurations()[0].topic_arn(), "arn:roll:streams:main:s3");

    let out = put(&t, "notes", "img/red flower.jpg", b"petals").await;
    put(&t, "notes", "img/a.png", b"x").await;
    put(&t, "notes", "doc/a.jpg", b"x").await;
    c.delete_object().bucket("notes").key("img/a.png").send().await.unwrap();
    assert!(sink.take().is_empty(), "nothing is delivered before the dispatcher runs");
    server.dispatch_events().await.unwrap();
    let got = sink.take();
    assert_eq!(got.len(), 2, "{got:?}");
    let (dest, v) = &got[0];
    assert_eq!(*dest, queue("orders"));
    let r = &v["Records"][0];
    assert_eq!(r["eventVersion"], "2.1");
    assert_eq!(r["eventSource"], "aws:s3");
    assert_eq!(r["awsRegion"], "us-east-1");
    assert_eq!(r["eventName"], "ObjectCreated:Put");
    assert_eq!(r["userIdentity"]["principalId"], ACCESS);
    assert_eq!(r["requestParameters"]["sourceIPAddress"], "127.0.0.1");
    assert!(r["responseElements"]["x-amz-request-id"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(r["eventTime"].as_str().unwrap().ends_with('Z'));
    let s3 = &r["s3"];
    assert_eq!(s3["s3SchemaVersion"], "1.0");
    assert_eq!(s3["configurationId"], "images");
    assert_eq!(s3["bucket"]["name"], "notes");
    assert_eq!(s3["bucket"]["arn"], "arn:aws:s3:::notes");
    assert_eq!(s3["bucket"]["ownerIdentity"]["principalId"], t.store.owner_id());
    assert_eq!(s3["object"]["key"], "img/red+flower.jpg", "keys are URL-encoded like S3's");
    assert_eq!(s3["object"]["size"], 6);
    assert_eq!(format!("\"{}\"", s3["object"]["eTag"].as_str().unwrap()), out.e_tag().unwrap());
    assert!(s3["object"].get("versionId").is_none(), "an unversioned bucket");
    assert_eq!(s3["object"]["sequencer"].as_str().unwrap().len(), 18);
    let (dest, v) = &got[1];
    assert_eq!(*dest, RollDestination::Stream { stream: "main".into(), topic: "s3".into() });
    assert_eq!(v["Records"][0]["eventName"], "ObjectRemoved:Delete");
    assert!(v["Records"][0]["s3"]["object"].get("size").is_none());
    assert_eq!(t.store.events_backlog().unwrap(), 0, "delivered rows are gone");
    assert_eq!(server.notifier.stats().delivered, 2, "test events are sent while validating, not by the dispatcher");
}

#[tokio::test(flavor = "multi_thread")]
async fn destinations_are_validated_like_s3() {
    let (t, _server, sink) = setup(|_| {}).await;
    bucket(&t, "val").await;
    let c = &t.client;
    let put_cfg = |arn: &str| NotificationConfiguration::builder().queue_configurations(queue_config("q", arn, &["s3:ObjectCreated:*"], None, None)).build();
    for arn in ["arn:roll:queues:/:missing", "arn:aws:sqs:us-east-1:123456789012:q", "arn:roll:webhook:http://127.0.0.1:9/hook", "not-an-arn"] {
        let e = c.put_bucket_notification_configuration().bucket("val").notification_configuration(put_cfg(arn)).send().await.unwrap_err();
        assert_eq!(code(&e), "InvalidArgument", "{arn}");
        let body = String::from_utf8_lossy(e.raw_response().unwrap().body().bytes().unwrap()).to_string();
        assert!(body.contains("<ArgumentName1>") && body.contains(arn), "{body}");
    }
    assert!(c.get_bucket_notification_configuration().bucket("val").send().await.unwrap().queue_configurations().is_empty(), "nothing was stored");
    // x-amz-skip-destination-validation: stored without checks or test events.
    c.put_bucket_notification_configuration()
        .bucket("val")
        .notification_configuration(put_cfg("arn:roll:queues:/:missing"))
        .skip_destination_validation(true)
        .send()
        .await
        .unwrap();
    assert!(sink.take().is_empty());
    // S3's own rules.
    let overlap = NotificationConfiguration::builder()
        .queue_configurations(queue_config("a", "arn:roll:queues:/:orders", &["s3:ObjectCreated:*"], Some("x/"), None))
        .queue_configurations(queue_config("b", "arn:roll:queues:/:other", &["s3:ObjectCreated:Put"], Some("x/y"), None))
        .build();
    let e = c.put_bucket_notification_configuration().bucket("val").notification_configuration(overlap).send().await.unwrap_err();
    assert_eq!(code(&e), "InvalidArgument");
    let bad_event = put_cfg("arn:roll:queues:/:orders");
    let mut r = Raw::new("PUT", "/val");
    r.query = "notification";
    r.body = b"<NotificationConfiguration><QueueConfiguration><Queue>arn:roll:queues:/:orders</Queue><Event>s3:Bogus</Event></QueueConfiguration></NotificationConfiguration>".to_vec();
    assert_eq!(r.send(&t).await.status(), 400);
    let _ = bad_event;
    // An empty configuration removes it.
    c.put_bucket_notification_configuration().bucket("val").notification_configuration(NotificationConfiguration::builder().build()).send().await.unwrap();
    assert!(t.store.notifications("val").unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_deliveries_are_retried_in_order_then_dropped() {
    // The store's clock is moved by hand: backoff and retention are measured on it, so neither
    // depends on how fast the machine runs the test.
    let offset = Arc::new(AtomicI64::new(0));
    let clock_offset = offset.clone();
    let (t, server, sink) = setup_full(
        move |c| {
            let sys = s3_store::system_clock();
            c.clock = Arc::new(move || sys() + clock_offset.load(Ordering::SeqCst));
        },
        |c| c.notify.retention = Duration::from_secs(60),
    )
    .await;
    // Past any backoff (at most 20 ms plus jitter), well within the retention.
    let step = || offset.fetch_add(100, Ordering::SeqCst);
    bucket(&t, "retry").await;
    let cfg = NotificationConfiguration::builder().queue_configurations(queue_config("q", "arn:roll:queues:/:orders", &["s3:ObjectCreated:*"], None, None)).build();
    t.client.put_bucket_notification_configuration().bucket("retry").notification_configuration(cfg).send().await.unwrap();
    sink.take();
    put(&t, "retry", "k", b"1").await;
    put(&t, "retry", "k", b"22").await;
    sink.fail.store(2, Ordering::SeqCst);
    server.dispatch_events().await.unwrap();
    assert!(sink.take().is_empty(), "the first event failed, and the second waits behind it");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while t.store.events_backlog().unwrap() > 0 {
        assert!(std::time::Instant::now() < deadline, "not delivered within 30 s");
        step();
        server.dispatch_events().await.unwrap();
    }
    let got = sink.take();
    let sizes: Vec<i64> = got.iter().map(|(_, v)| v["Records"][0]["s3"]["object"]["size"].as_i64().unwrap()).collect();
    assert_eq!(sizes, [1, 2], "delivered after retries, in order");
    assert!(server.notifier.stats().retried >= 2);
    assert_eq!(server.notifier.stats().dropped, 0);
    // A destination that never works: kept within the retention window …
    sink.fail.store(u32::MAX, Ordering::SeqCst);
    put(&t, "retry", "doomed", b"x").await;
    for _ in 0..5 {
        step();
        server.dispatch_events().await.unwrap();
    }
    assert_eq!(t.store.events_backlog().unwrap(), 1);
    // … then dropped once past it, and counted.
    offset.fetch_add(61_000, Ordering::SeqCst);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while t.store.events_backlog().unwrap() > 0 {
        assert!(std::time::Instant::now() < deadline, "not dropped within 30 s");
        step();
        server.dispatch_events().await.unwrap();
    }
    assert_eq!(server.notifier.stats().dropped, 1);
}

/// What a webhook receiver got: headers and body of each request.
type Received = Arc<Mutex<Vec<(axum::http::HeaderMap, bytes::Bytes)>>>;

#[derive(Clone)]
struct Hook {
    got: Received,
    statuses: Arc<Mutex<Vec<u16>>>,
}

async fn hook(axum::extract::State(h): axum::extract::State<Hook>, headers: axum::http::HeaderMap, body: bytes::Bytes) -> axum::http::StatusCode {
    h.got.lock().unwrap().push((headers, body));
    let mut s = h.statuses.lock().unwrap();
    let code = if s.is_empty() { 200 } else { s.remove(0) };
    axum::http::StatusCode::from_u16(code).unwrap()
}

/// A local webhook receiver: records requests, answers with the next status from `statuses`
/// (then 200).
async fn webhook_server(statuses: Vec<u16>) -> (String, Received) {
    let got: Received = Default::default();
    let app = axum::Router::new().route("/hook", axum::routing::post(hook)).with_state(Hook { got: got.clone(), statuses: Arc::new(Mutex::new(statuses)) });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}/hook", l.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, got)
}

#[tokio::test(flavor = "multi_thread")]
async fn webhooks_are_signed_and_retried() {
    let (t, server, _sink) = setup(|c| c.notify.webhook_allow_private = true).await;
    versioned(&t, "hooks").await;
    let (url, got) = webhook_server(vec![200, 500, 503]).await;
    let arn = format!("arn:roll:webhook:{url}");
    let cfg = NotificationConfiguration::builder()
        .topic_configurations(TopicConfiguration::builder().id("wh").topic_arn(&arn).events(Event::from("s3:ObjectCreated:*")).events(Event::from("s3:ObjectTagging:*")).build().unwrap())
        .build();
    t.client.put_bucket_notification_configuration().bucket("hooks").notification_configuration(cfg).send().await.unwrap();
    let secret = t.store.webhook_secret("hooks", false).await.unwrap();
    let out = put(&t, "hooks", "a.txt", b"abc").await;
    t.client
        .put_object_tagging()
        .bucket("hooks")
        .key("a.txt")
        .tagging(aws_sdk_s3::types::Tagging::builder().tag_set(aws_sdk_s3::types::Tag::builder().key("k").value("v").build().unwrap()).build().unwrap())
        .send()
        .await
        .unwrap();
    for _ in 0..100 {
        server.dispatch_events().await.unwrap();
        if t.store.events_backlog().unwrap() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let got = got.lock().unwrap().clone();
    // The test event, two failed attempts of the PUT's event, then both events.
    assert_eq!(got.len(), 5, "{got:?}");
    for (headers, body) in &got {
        let sig = headers.get("x-roll-signature").unwrap().to_str().unwrap();
        let t_s: i64 = sig.split(',').next().unwrap().strip_prefix("t=").unwrap().parse().unwrap();
        assert_eq!(sig, s3_server::notify::webhook_signature(&secret, t_s, body), "signed with the bucket's secret");
        assert_eq!(headers.get("content-type").unwrap(), "application/json");
    }
    let names: Vec<String> = got.iter().map(|(h, _)| h.get("x-roll-event").unwrap().to_str().unwrap().to_string()).collect();
    assert_eq!(names, ["s3:TestEvent", "s3:ObjectCreated:Put", "s3:ObjectCreated:Put", "s3:ObjectCreated:Put", "s3:ObjectTagging:Put"]);
    let ids: Vec<&str> = got[1..4].iter().map(|(h, _)| h.get("x-roll-delivery").unwrap().to_str().unwrap()).collect();
    assert!(ids.iter().all(|i| *i == ids[0]), "retries keep the delivery id");
    let v: Value = serde_json::from_slice(&got[3].1).unwrap();
    assert_eq!(v["Records"][0]["s3"]["object"]["versionId"], out.version_id().unwrap(), "versioned buckets name the version");
    let tag: Value = serde_json::from_slice(&got[4].1).unwrap();
    assert_eq!(tag["Records"][0]["eventVersion"], "2.3");
}

fn replication_rule(dest: &str, prefix: &str, markers: bool) -> ReplicationRule {
    let status = if markers { DeleteMarkerReplicationStatus::Enabled } else { DeleteMarkerReplicationStatus::Disabled };
    ReplicationRule::builder()
        .id("r1")
        .priority(1)
        .status(ReplicationRuleStatus::Enabled)
        .filter(ReplicationRuleFilter::builder().prefix(prefix).build())
        .delete_marker_replication(DeleteMarkerReplication::builder().status(status).build())
        .destination(Destination::builder().bucket(format!("arn:aws:s3:::{dest}")).build().unwrap())
        .build()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn replication_end_to_end() {
    let (t, server, _sink) = setup(|_| {}).await;
    let c = &t.client;
    versioned(&t, "rsrc").await;
    bucket(&t, "rdst").await;
    let cfg = |dest: &str| ReplicationConfiguration::builder().role("arn:aws:iam::123456789012:role/replication").rules(replication_rule(dest, "", true)).build().unwrap();
    // Like S3: versioning on both sides, and the destination must exist (a bucket outside roll
    // needs a replication target: tests/targets.rs).
    let e = c.put_bucket_replication().bucket("rsrc").replication_configuration(cfg("rdst")).send().await.unwrap_err();
    assert_eq!(code(&e), "InvalidRequest");
    let e = c.put_bucket_replication().bucket("rsrc").replication_configuration(cfg("some-aws-bucket")).send().await.unwrap_err();
    assert_eq!(code(&e), "InvalidRequest");
    c.put_bucket_versioning()
        .bucket("rdst")
        .versioning_configuration(VersioningConfiguration::builder().status(aws_sdk_s3::types::BucketVersioningStatus::Enabled).build())
        .send()
        .await
        .unwrap();
    c.put_bucket_replication().bucket("rsrc").replication_configuration(cfg("rdst")).send().await.unwrap();
    let got = c.get_bucket_replication().bucket("rsrc").send().await.unwrap();
    let rc = got.replication_configuration().unwrap();
    assert_eq!(rc.role(), "arn:aws:iam::123456789012:role/replication");
    assert_eq!(rc.rules()[0].destination().unwrap().bucket(), "arn:aws:s3:::rdst");

    let blobs = t.store.stats().unwrap().blobs;
    let v1 = put(&t, "rsrc", "doc.txt", b"version one").await;
    let head = c.head_object().bucket("rsrc").key("doc.txt").send().await.unwrap();
    assert_eq!(head.replication_status().map(|s| s.as_str()), Some("PENDING"));
    server.dispatch_events().await.unwrap();
    let head = c.head_object().bucket("rsrc").key("doc.txt").send().await.unwrap();
    assert_eq!(head.replication_status().map(|s| s.as_str()), Some("COMPLETED"));
    let replica = c.get_object().bucket("rdst").key("doc.txt").send().await.unwrap();
    assert_eq!(replica.replication_status().map(|s| s.as_str()), Some("REPLICA"));
    assert_eq!(replica.version_id(), v1.version_id(), "same version id as the source");
    assert_eq!(replica.e_tag(), v1.e_tag());
    assert_eq!(replica.body.collect().await.unwrap().into_bytes().as_ref(), b"version one");
    assert_eq!(t.store.stats().unwrap().blobs, blobs + 1, "the replica shares the source's blob");

    // A delete marker replicates; a version delete doesn't.
    let marker = c.delete_object().bucket("rsrc").key("doc.txt").send().await.unwrap();
    server.dispatch_events().await.unwrap();
    let e = c.head_object().bucket("rdst").key("doc.txt").send().await.unwrap_err();
    assert_eq!(e.raw_response().unwrap().headers().get("x-amz-delete-marker"), Some("true"));
    c.delete_object().bucket("rsrc").key("doc.txt").version_id(v1.version_id().unwrap()).send().await.unwrap();
    server.dispatch_events().await.unwrap();
    let vs = c.list_object_versions().bucket("rdst").send().await.unwrap();
    assert_eq!(vs.versions().len(), 1, "the replica's version stays");
    assert_eq!(vs.delete_markers()[0].version_id(), marker.version_id());
    // Deleting the configuration stops replication.
    c.delete_bucket_replication().bucket("rsrc").send().await.unwrap();
    assert_eq!(code(&c.get_bucket_replication().bucket("rsrc").send().await.unwrap_err()), "ReplicationConfigurationNotFoundError");
    put(&t, "rsrc", "later.txt", b"x").await;
    server.dispatch_events().await.unwrap();
    assert!(c.head_object().bucket("rdst").key("later.txt").send().await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn inventory_reports() {
    let (t, server, _sink) = setup(|_| {}).await;
    let c = &t.client;
    versioned(&t, "stock").await;
    bucket(&t, "reports").await;
    put(&t, "stock", "a b.txt", b"1").await;
    put(&t, "stock", "a b.txt", b"22").await;
    put(&t, "stock", "c.txt", b"333").await;
    let dest = InventoryDestination::builder()
        .s3_bucket_destination(InventoryS3BucketDestination::builder().bucket("arn:aws:s3:::reports").format(InventoryFormat::Csv).prefix("inv").build().unwrap())
        .build();
    let inv = InventoryConfiguration::builder()
        .id("all")
        .is_enabled(true)
        .destination(dest.clone())
        .included_object_versions(InventoryIncludedObjectVersions::All)
        .schedule(InventorySchedule::builder().frequency(InventoryFrequency::Daily).build().unwrap())
        .optional_fields(InventoryOptionalField::Size)
        .optional_fields(InventoryOptionalField::ETag)
        .optional_fields(InventoryOptionalField::IsMultipartUploaded)
        .optional_fields(InventoryOptionalField::ChecksumAlgorithm)
        .build()
        .unwrap();
    c.put_bucket_inventory_configuration().bucket("stock").id("all").inventory_configuration(inv).send().await.unwrap();
    // Parquet and ORC aren't written.
    let parquet = InventoryConfiguration::builder()
        .id("pq")
        .is_enabled(true)
        .destination(InventoryDestination::builder().s3_bucket_destination(InventoryS3BucketDestination::builder().bucket("arn:aws:s3:::reports").format(InventoryFormat::Parquet).build().unwrap()).build())
        .included_object_versions(InventoryIncludedObjectVersions::Current)
        .schedule(InventorySchedule::builder().frequency(InventoryFrequency::Weekly).build().unwrap())
        .build()
        .unwrap();
    assert_eq!(code(&c.put_bucket_inventory_configuration().bucket("stock").id("pq").inventory_configuration(parquet).send().await.unwrap_err()), "NotImplemented");

    assert_eq!(server.run_inventory(false).await, 1, "a new configuration is due");
    assert_eq!(server.run_inventory(false).await, 0, "and then not until tomorrow");
    let listed = c.list_objects_v2().bucket("reports").prefix("inv/stock/all/").send().await.unwrap();
    let keys: Vec<&str> = listed.contents().iter().filter_map(|o| o.key()).collect();
    let manifest_key = keys.iter().find(|k| k.ends_with("/manifest.json")).unwrap().to_string();
    assert!(keys.iter().any(|k| k.ends_with("/manifest.checksum")));
    assert!(keys.iter().any(|k| k.contains("/hive/dt=") && k.ends_with("/symlink.txt")));
    let folder = manifest_key.strip_prefix("inv/stock/all/").unwrap().strip_suffix("/manifest.json").unwrap();
    assert_eq!(folder.len(), "2024-01-01T00-00Z".len(), "{folder}");
    let get = |k: String| async move { c.get_object().bucket("reports").key(k).send().await.unwrap().body.collect().await.unwrap().into_bytes() };
    let manifest_bytes = get(manifest_key.clone()).await;
    let checksum = get(manifest_key.replace("manifest.json", "manifest.checksum")).await;
    assert_eq!(String::from_utf8_lossy(&checksum), md5_hex(&manifest_bytes));
    let manifest: Value = serde_json::from_slice(&manifest_bytes).unwrap();
    assert_eq!(manifest["sourceBucket"], "stock");
    assert_eq!(manifest["destinationBucket"], "arn:aws:s3:::reports");
    assert_eq!(manifest["fileFormat"], "CSV");
    assert_eq!(manifest["fileSchema"], "Bucket, Key, VersionId, IsLatest, IsDeleteMarker, Size, ETag, IsMultipartUploaded, ChecksumAlgorithm");
    let file = &manifest["files"][0];
    let data_key = file["key"].as_str().unwrap().to_string();
    assert!(data_key.starts_with("inv/stock/all/data/") && data_key.ends_with(".csv.gz"), "{data_key}");
    let gz = get(data_key).await;
    assert_eq!(file["MD5checksum"], md5_hex(&gz));
    assert_eq!(file["size"], gz.len());
    let mut csv = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&gz[..]), &mut csv).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 3, "{csv}");
    assert!(lines[0].starts_with("\"stock\",\"a+b.txt\","), "{}", lines[0]);
    assert!(lines[0].contains(",\"true\",\"false\",\"2\","), "{}", lines[0]);
    assert!(lines[1].contains(",\"false\",\"false\",\"1\","), "{}", lines[1]);
    assert!(lines[2].ends_with(",\"false\",\"CRC32\""), "{}", lines[2]);
    // The next bucket of the destination's name gets none.
    t.store.delete_bucket("reports", true).await.unwrap();
    bucket(&t, "reports").await;
    assert_eq!(server.run_inventory(true).await, 0);
    assert!(c.list_objects_v2().bucket("reports").send().await.unwrap().contents().is_empty());
}

/// A rule with Replication Time Control (and the metrics it needs).
fn rtc_rule(id: &str, dest: &str) -> ReplicationRule {
    use aws_sdk_s3::types::{Metrics, MetricsStatus, ReplicationTime, ReplicationTimeStatus, ReplicationTimeValue};
    let d = Destination::builder()
        .bucket(format!("arn:aws:s3:::{dest}"))
        .replication_time(ReplicationTime::builder().status(ReplicationTimeStatus::Enabled).time(ReplicationTimeValue::builder().minutes(15).build()).build().unwrap())
        .metrics(Metrics::builder().status(MetricsStatus::Enabled).event_threshold(ReplicationTimeValue::builder().minutes(15).build()).build().unwrap())
        .build()
        .unwrap();
    ReplicationRule::builder()
        .id(id)
        .priority(1)
        .status(ReplicationRuleStatus::Enabled)
        .filter(ReplicationRuleFilter::builder().prefix("").build())
        .delete_marker_replication(DeleteMarkerReplication::builder().status(DeleteMarkerReplicationStatus::Enabled).build())
        .destination(d)
        .build()
        .unwrap()
}

/// Replication Time Control: a version not replicated within 15 minutes reports
/// `OperationMissedThreshold` (once), and `OperationReplicatedAfterThreshold` when it gets
/// there, through the notification outbox; metrics count it. The store's clock is moved by hand.
#[tokio::test(flavor = "multi_thread")]
async fn replication_time_control_thresholds() {
    use aws_sdk_s3::types::{ReplicationTime, ReplicationTimeStatus, ReplicationTimeValue};
    use std::sync::atomic::AtomicI64;
    let clock = Arc::new(AtomicI64::new(now_s() * 1000));
    let c2 = clock.clone();
    let (t, server) = start_full(
        move |s| s.clock = Arc::new(move || c2.load(Ordering::SeqCst)),
        |c| {
            c.notify.dispatch_interval = None;
            c.notify.inventory_interval = None;
        },
    )
    .await;
    let sink = Arc::new(TestSink { known: vec![queue("orders")], ..Default::default() });
    server.notifier.set_sink(sink.clone());
    let c = &t.client;
    versioned(&t, "rtc-src").await;
    versioned(&t, "rtc-dst").await;
    let rtc = |minutes: i32| ReplicationTime::builder().status(ReplicationTimeStatus::Enabled).time(ReplicationTimeValue::builder().minutes(minutes).build()).build().unwrap();
    // RTC needs metrics, and S3 only takes 15 minutes.
    let mut bad = rtc_rule("r", "rtc-dst");
    bad.destination = Some(Destination::builder().bucket("arn:aws:s3:::rtc-dst").replication_time(rtc(15)).build().unwrap());
    let e = c.put_bucket_replication().bucket("rtc-src").replication_configuration(ReplicationConfiguration::builder().role("r").rules(bad).build().unwrap()).send().await.unwrap_err();
    assert_eq!(code(&e), "InvalidRequest");
    let mut thirty = rtc_rule("r", "rtc-dst");
    if let Some(d) = thirty.destination.as_mut() {
        d.replication_time = Some(rtc(30));
    }
    let e = c.put_bucket_replication().bucket("rtc-src").replication_configuration(ReplicationConfiguration::builder().role("r").rules(thirty).build().unwrap()).send().await.unwrap_err();
    assert_eq!(code(&e), "InvalidArgument");

    c.put_bucket_replication().bucket("rtc-src").replication_configuration(ReplicationConfiguration::builder().role("r").rules(rtc_rule("rtc", "rtc-dst")).build().unwrap()).send().await.unwrap();
    let cfg = NotificationConfiguration::builder().queue_configurations(queue_config("repl", "arn:roll:queues:/:orders", &["s3:Replication:*"], None, None)).build();
    c.put_bucket_notification_configuration().bucket("rtc-src").notification_configuration(cfg).send().await.unwrap();
    sink.take();
    // In time: no threshold events.
    put(&t, "rtc-src", "quick", b"q").await;
    server.dispatch_events().await.unwrap();
    assert!(sink.take().is_empty());
    // Late: written, then 16 minutes pass before replication runs.
    let late = put(&t, "rtc-src", "late", b"l").await;
    put(&t, "rtc-src", "missed", b"m").await;
    clock.fetch_add(16 * 60_000, Ordering::SeqCst);
    // The threshold check finds both, once.
    assert_eq!(t.store.replication_missed_threshold().await.unwrap(), 2);
    assert_eq!(t.store.replication_missed_threshold().await.unwrap(), 0, "reported once");
    server.dispatch_events().await.unwrap();
    let got = sink.take();
    let names: Vec<(String, String)> = got.iter().map(|(_, v)| (v["Records"][0]["eventName"].as_str().unwrap().to_string(), v["Records"][0]["s3"]["object"]["key"].as_str().unwrap().to_string())).collect();
    for key in ["late", "missed"] {
        assert_eq!(names.iter().filter(|(n, k)| n == "Replication:OperationMissedThreshold" && k == key).count(), 1, "{names:?}");
        assert_eq!(names.iter().filter(|(n, k)| n == "Replication:OperationReplicatedAfterThreshold" && k == key).count(), 1, "{names:?}");
    }
    let rec = got.iter().map(|(_, v)| &v["Records"][0]).find(|r| r["eventName"] == "Replication:OperationReplicatedAfterThreshold" && r["s3"]["object"]["key"] == "late").unwrap();
    assert_eq!(rec["eventVersion"], "2.2");
    assert_eq!(rec["s3"]["object"]["versionId"].as_str(), late.version_id());
    assert_eq!(rec["replicationEventData"]["replicationRuleId"], "rtc");
    assert_eq!(rec["replicationEventData"]["destinationBucket"], "arn:aws:s3:::rtc-dst");
    assert!(rec["replicationEventData"].get("failureReason").is_none());
    let src = t.store.bucket("rtc-src").unwrap();
    let m = server.notifier.replication_metrics(&src.id);
    assert_eq!(m["rtc"].replicated, 3);
    assert_eq!(m["rtc"].late, 2);
    assert!(m["rtc"].max_ms >= 16 * 60_000);
    // A version replicated late without the check having run reports both at once.
    clock.fetch_sub(16 * 60_000, Ordering::SeqCst);
    put(&t, "rtc-src", "unchecked", b"u").await;
    clock.fetch_add(36 * 60_000, Ordering::SeqCst);
    let row = t.store.pending_events(Some(&src.id), 10).unwrap().into_iter().find(|e| e.kind == "replicate").unwrap();
    t.store.replicate(&row, Some(&t.store.bucket("rtc-dst").unwrap().id)).await.unwrap();
    server.dispatch_events().await.unwrap();
    let names: Vec<String> = sink.take().iter().map(|(_, v)| v["Records"][0]["eventName"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["Replication:OperationMissedThreshold", "Replication:OperationReplicatedAfterThreshold"]);
}

/// Metadata changes replicate: a replicated version's tags and ACL go to its replica, and with
/// `ReplicaModifications` a change made to a replica goes back to its source (two-way
/// replication), without bouncing.
#[tokio::test(flavor = "multi_thread")]
async fn replica_modifications_two_way() {
    use aws_sdk_s3::types::{ReplicaModifications, ReplicaModificationsStatus, SourceSelectionCriteria};
    let (t, server, _sink) = setup(|_| {}).await;
    let c = &t.client;
    versioned(&t, "east").await;
    versioned(&t, "west").await;
    let to = |dest: &str, modifications: bool| {
        let mut r = replication_rule(dest, "", true);
        if modifications {
            r.source_selection_criteria = Some(SourceSelectionCriteria::builder().replica_modifications(ReplicaModifications::builder().status(ReplicaModificationsStatus::Enabled).build().unwrap()).build());
        }
        ReplicationConfiguration::builder().role("r").rules(r).build().unwrap()
    };
    c.put_bucket_replication().bucket("east").replication_configuration(to("west", true)).send().await.unwrap();
    c.put_bucket_replication().bucket("west").replication_configuration(to("east", false)).send().await.unwrap();
    let got = c.get_bucket_replication().bucket("east").send().await.unwrap();
    let ssc = got.replication_configuration().unwrap().rules()[0].source_selection_criteria().unwrap();
    assert_eq!(ssc.replica_modifications().unwrap().status(), &ReplicaModificationsStatus::Enabled);
    let v = put(&t, "east", "doc", b"d").await;
    let vid = v.version_id().unwrap().to_string();
    server.dispatch_events().await.unwrap();
    let tags = |k: &str, val: &str| Tagging::builder().tag_set(Tag::builder().key(k).value(val).build().unwrap()).build().unwrap();
    let tag_of = |b: &'static str| {
        let vid = vid.clone();
        async move { c.get_object_tagging().bucket(b).key("doc").version_id(vid).send().await.unwrap().tag_set().iter().map(|t| format!("{}={}", t.key(), t.value())).collect::<Vec<_>>() }
    };
    // The source's change goes to the replica.
    c.put_object_tagging().bucket("east").key("doc").version_id(&vid).tagging(tags("team", "a")).send().await.unwrap();
    server.dispatch_events().await.unwrap();
    assert_eq!(tag_of("west").await, ["team=a"]);
    // A change to the replica only goes back with ReplicaModifications on the replica's
    // bucket's rule (west's has none yet).
    c.put_object_tagging().bucket("west").key("doc").version_id(&vid).tagging(tags("team", "b")).send().await.unwrap();
    server.dispatch_events().await.unwrap();
    assert_eq!(tag_of("east").await, ["team=a"]);
    c.put_bucket_replication().bucket("west").replication_configuration(to("east", true)).send().await.unwrap();
    c.put_object_tagging().bucket("west").key("doc").version_id(&vid).tagging(tags("team", "c")).send().await.unwrap();
    server.dispatch_events().await.unwrap();
    assert_eq!(tag_of("east").await, ["team=c"]);
    assert_eq!(tag_of("west").await, ["team=c"]);
    assert_eq!(t.store.events_backlog().unwrap(), 0, "no ping-pong");
    // Statuses stay what they were.
    assert_eq!(c.head_object().bucket("east").key("doc").send().await.unwrap().replication_status().map(|s| s.as_str()), Some("COMPLETED"));
    assert_eq!(c.head_object().bucket("west").key("doc").send().await.unwrap().replication_status().map(|s| s.as_str()), Some("REPLICA"));
}

/// As on S3, a source with Object Lock needs destinations with Object Lock: retention and legal
/// holds replicate, and so do later changes to them.
#[tokio::test(flavor = "multi_thread")]
async fn replication_with_object_lock() {
    use aws_sdk_s3::types::{ObjectLockLegalHold, ObjectLockLegalHoldStatus, ObjectLockMode, ObjectLockRetentionMode};
    let (t, server, _sink) = setup(|_| {}).await;
    let c = &t.client;
    for b in ["lock-src", "lock-dst"] {
        c.create_bucket().bucket(b).object_lock_enabled_for_bucket(true).send().await.unwrap();
    }
    versioned(&t, "plain-dst").await;
    let cfg = |dest: &str| ReplicationConfiguration::builder().role("r").rules(replication_rule(dest, "", true)).build().unwrap();
    let e = c.put_bucket_replication().bucket("lock-src").replication_configuration(cfg("plain-dst")).send().await.unwrap_err();
    assert_eq!(code(&e), "InvalidRequest");
    c.put_bucket_replication().bucket("lock-src").replication_configuration(cfg("lock-dst")).send().await.unwrap();
    let until = aws_sdk_s3::primitives::DateTime::from_secs(now_s() + 86_400);
    let v = c
        .put_object()
        .bucket("lock-src")
        .key("held")
        .object_lock_mode(ObjectLockMode::Governance)
        .object_lock_retain_until_date(until)
        .object_lock_legal_hold_status(ObjectLockLegalHoldStatus::On)
        .checksum_algorithm(aws_sdk_s3::types::ChecksumAlgorithm::Crc32)
        .body(ByteStream::from_static(b"locked"))
        .send()
        .await
        .unwrap();
    server.dispatch_events().await.unwrap();
    let vid = v.version_id().unwrap();
    let r = c.get_object_retention().bucket("lock-dst").key("held").version_id(vid).send().await.unwrap();
    assert_eq!(r.retention().unwrap().mode(), Some(&ObjectLockRetentionMode::Governance));
    assert_eq!(r.retention().unwrap().retain_until_date().map(|d| d.secs()), Some(until.secs()));
    let h = c.get_object_legal_hold().bucket("lock-dst").key("held").version_id(vid).send().await.unwrap();
    assert_eq!(h.legal_hold().unwrap().status(), Some(&ObjectLockLegalHoldStatus::On));
    // Lifting the hold on the source lifts it on the replica.
    c.put_object_legal_hold().bucket("lock-src").key("held").version_id(vid).legal_hold(ObjectLockLegalHold::builder().status(ObjectLockLegalHoldStatus::Off).build()).send().await.unwrap();
    server.dispatch_events().await.unwrap();
    let h = c.get_object_legal_hold().bucket("lock-dst").key("held").version_id(vid).send().await.unwrap();
    assert_eq!(h.legal_hold().unwrap().status(), Some(&ObjectLockLegalHoldStatus::Off));
}

/// Another account's root user, with a versioned bucket of its own.
async fn neighbour(t: &TestServer, name: &str) -> aws_sdk_s3::Client {
    let a = t.store.create_account("neighbour", None).await.unwrap();
    let k = t.store.create_key_in(&a.id, "root", s3_store::Permission::Admin, None).await.unwrap();
    let c = client(&t.endpoint, &k.id, &k.secret);
    c.create_bucket().bucket(name).send().await.unwrap();
    let v = VersioningConfiguration::builder().status(aws_sdk_s3::types::BucketVersioningStatus::Enabled).build();
    c.put_bucket_versioning().bucket(name).versioning_configuration(v).send().await.unwrap();
    c
}

fn replicating(rules: Vec<ReplicationRule>) -> ReplicationConfiguration {
    ReplicationConfiguration::builder().role("r").set_rules(Some(rules)).build().unwrap()
}

/// The answer to a rule that isn't taken: its code, and its message with `dest` left out.
async fn not_taken(c: &aws_sdk_s3::Client, from: &str, dest: &str, rules: Vec<ReplicationRule>) -> (String, String) {
    let e = c.put_bucket_replication().bucket(from).replication_configuration(replicating(rules)).send().await.unwrap_err();
    (code(&e), aws_sdk_s3::error::ProvideErrorMetadata::message(&e).unwrap_or_default().replace(dest, "<bucket>"))
}

/// A destination's policy decides what roll replicates into it: in another account it must allow
/// it, and it's asked for every version. A rule from before goes on until a policy denies it.
#[tokio::test(flavor = "multi_thread")]
async fn a_destination_decides_what_is_replicated_into_it() {
    let (t, server, _sink) = setup(|_| {}).await;
    let c = &t.client;
    versioned(&t, "mine").await;
    let them = neighbour(&t, "theirs").await;
    let me = t.store.default_account_id();
    let status = |k: &'static str| async move { c.head_object().bucket("mine").key(k).send().await.unwrap().replication_status().map(|s| s.as_str().to_string()) };

    assert_eq!(not_taken(c, "mine", "theirs", vec![replication_rule("theirs", "", false)]).await.0, "InvalidRequest", "no policy lets it in");
    let policy = |bucket: &str, rest: Value| {
        let mut all = vec![json!({"Effect": "Allow", "Principal": {"AWS": me}, "Action": ["s3:ReplicateObject", "s3:ReplicateTags"], "Resource": format!("arn:aws:s3:::{bucket}/*")})];
        all.extend(rest.as_array().unwrap().clone());
        json!({"Version": "2012-10-17", "Statement": all}).to_string()
    };
    them.put_bucket_policy().bucket("theirs").policy(policy("theirs", json!([]))).send().await.unwrap();
    assert_eq!(not_taken(c, "mine", "theirs", vec![replication_rule("theirs", "", true)]).await.0, "InvalidRequest", "delete markers aren't allowed");
    c.put_bucket_replication().bucket("mine").replication_configuration(replicating(vec![replication_rule("theirs", "", false)])).send().await.unwrap();
    put(&t, "mine", "first", b"1").await;
    server.dispatch_events().await.unwrap();
    assert_eq!(status("first").await.as_deref(), Some("COMPLETED"));
    them.get_object().bucket("theirs").key("first").send().await.unwrap();

    // A later change of its metadata is one of the object too, not of its tags alone.
    let listed = || s3_server::sends::listed(&t.store, None).unwrap().0.iter().map(|l| (l.from.clone(), l.to.clone(), l.why)).collect::<Vec<_>>();
    assert_eq!(listed(), []);
    let keep = json!([{"Sid": "Keep", "Effect": "Deny", "Principal": "*", "Action": "s3:ReplicateObject", "Resource": "arn:aws:s3:::theirs/first"}]);
    them.put_bucket_policy().bucket("theirs").policy(policy("theirs", keep)).send().await.unwrap();
    let tags = Tagging::builder().tag_set(Tag::builder().key("k").value("v").build().unwrap()).build().unwrap();
    c.put_object_tagging().bucket("mine").key("first").tagging(tags).send().await.unwrap();
    server.dispatch_events().await.unwrap();
    assert!(them.get_object_tagging().bucket("theirs").key("first").send().await.unwrap().tag_set().is_empty());
    assert_eq!(listed(), [("mine".into(), "theirs".into(), s3_server::sends::Why::PartlyAllowed)]);

    // The policy goes, and so does the rule's way in, however old the rule is.
    them.delete_bucket_policy().bucket("theirs").send().await.unwrap();
    put(&t, "mine", "second", b"2").await;
    server.dispatch_events().await.unwrap();
    assert_eq!(status("second").await.as_deref(), Some("FAILED"));
    assert!(them.head_object().bucket("theirs").key("second").send().await.is_err());
    assert_eq!(listed(), [("mine".into(), "theirs".into(), s3_server::sends::Why::Unsent(Unsent::NotAllowed))]);

    // A rule from before, within one account: it goes on, and stops where the policy says no.
    versioned(&t, "own").await;
    let deny = json!({"Version": "2012-10-17", "Statement": [{"Effect": "Deny", "Principal": "*", "Action": "s3:ReplicateObject", "Resource": "arn:aws:s3:::own/*"}]});
    let mut cfg = t.store.replication("mine").unwrap().unwrap();
    cfg.rules[0].destination = "own".into();
    t.store.set_replication("mine", Some(&cfg)).await.unwrap();
    put(&t, "mine", "third", b"3").await;
    server.dispatch_events().await.unwrap();
    assert_eq!(status("third").await.as_deref(), Some("COMPLETED"));
    let why = || s3_server::sends::listed(&t.store, None).unwrap().0[0].why;
    assert_eq!(why(), s3_server::sends::Why::Before);
    c.put_bucket_policy().bucket("own").policy(deny.to_string()).send().await.unwrap();
    put(&t, "mine", "fourth", b"4").await;
    server.dispatch_events().await.unwrap();
    assert_eq!(status("fourth").await.as_deref(), Some("FAILED"));
    assert_eq!(why(), s3_server::sends::Why::Unsent(Unsent::NotAllowed));
    assert_eq!(not_taken(c, "mine", "own", vec![replication_rule("own", "logs/", false)]).await.0, "InvalidRequest");

    // A denial of some keys under the rule's prefix is enough, and says which it is.
    let some = json!({"Version": "2012-10-17", "Statement": [{"Sid": "NoCopies", "Effect": "Deny", "Principal": "*", "Action": "s3:Replicate*", "Resource": "arn:aws:s3:::own/logs/2025/*"}]});
    c.put_bucket_policy().bucket("own").policy(some.to_string()).send().await.unwrap();
    let (code, why) = not_taken(c, "mine", "own", vec![replication_rule("own", "logs/", false)]).await;
    assert!(code == "InvalidRequest" && why.contains("statement \"NoCopies\""), "{why}");
    c.put_bucket_replication().bucket("mine").replication_configuration(replicating(vec![replication_rule("own", "img/", false)])).send().await.unwrap();
}

/// Whoever sets a rule must be allowed to write to its destination too. The rules that are there
/// already aren't asked about again.
#[tokio::test(flavor = "multi_thread")]
async fn a_rule_needs_its_setters_right_to_the_destination() {
    let (t, _server, _sink) = setup(|_| {}).await;
    for b in ["src", "near", "far"] {
        versioned(&t, b).await;
    }
    let me = t.store.default_account_id();
    let k = t.store.create_key_in(&me, "ci", s3_store::Permission::Admin, Some(vec!["src".into(), "near".into()])).await.unwrap();
    let ci = client(&t.endpoint, &k.id, &k.secret);
    let far = not_taken(&ci, "src", "far", vec![replication_rule("far", "", false)]).await;
    assert_eq!(far.0, "InvalidRequest");
    assert_eq!(far, not_taken(&ci, "src", "nowhere", vec![replication_rule("nowhere", "", false)]).await, "nothing says that the bucket is there");

    // One the account's root user set stays while the key changes its own.
    t.client.put_bucket_replication().bucket("src").replication_configuration(replicating(vec![replication_rule("far", "", false)])).send().await.unwrap();
    let mut near = replication_rule("near", "img/", true);
    (near.id, near.priority) = (Some("r2".into()), Some(2));
    ci.put_bucket_replication().bucket("src").replication_configuration(replicating(vec![replication_rule("far", "", false), near.clone()])).send().await.unwrap();
    assert_eq!(not_taken(&ci, "src", "far", vec![replication_rule("far", "", true), near.clone()]).await.0, "InvalidRequest", "delete markers are more than it sent");
    // A denial of theirs for some of the keys is enough; the bucket's its admin's, who hears which.
    let deny = json!({"Version": "2012-10-17", "Statement": [{"Effect": "Deny", "Principal": {"AWS": k.id}, "Action": "s3:ReplicateObject", "Resource": "arn:aws:s3:::near/doc/private/*"}]});
    t.client.put_bucket_policy().bucket("near").policy(deny.to_string()).send().await.unwrap();
    let mut doc = replication_rule("near", "doc/", false);
    (doc.id, doc.priority) = (Some("r3".into()), Some(3));
    let (_, why) = not_taken(&ci, "src", "near", vec![replication_rule("far", "", false), near.clone(), doc]).await;
    assert!(why.contains("statement 1 of its policy denies it to you"), "{why}");
    let src = t.store.bucket("src").unwrap().id;
    let by = |id: &str, to: &str| t.store.set_by(&src, "replication", id, to, None).unwrap().unwrap();
    assert!(by("r1", "far").ends_with(ACCESS), "{}", by("r1", "far"));
    assert!(by("r2", "near").ends_with(&k.id), "{}", by("r2", "near"));

    // 64 KiB of prefixes, not more. A configuration from before that has more can stay, and shrink.
    let many = |n: usize| {
        let rule = |i: usize| {
            let mut r = replication_rule("near", &format!("{i:0>1024}"), false);
            (r.id, r.priority) = (Some(format!("p{i}")), Some(i as i32));
            r
        };
        replicating((0..n).map(rule).collect())
    };
    let put = |n: usize| t.client.put_bucket_replication().bucket("src").replication_configuration(many(n)).send();
    let e = put(65).await.unwrap_err();
    assert_eq!((code(&e).as_str(), aws_sdk_s3::error::ProvideErrorMetadata::message(&e).unwrap()), ("InvalidRequest", "The prefixes of a bucket's replication rules can be 64 KiB together at most"));
    put(64).await.unwrap();
    let mut cfg = t.store.replication("src").unwrap().unwrap();
    for i in 64..70 {
        let mut r = cfg.rules[0].clone();
        (r.id, r.priority, r.filter.as_mut().unwrap().prefix) = (format!("p{i}"), Some(i), Some(format!("{i:0>1024}")));
        cfg.rules.push(r);
    }
    t.store.set_replication("src", Some(&cfg)).await.unwrap();
    put(70).await.unwrap();
    put(66).await.unwrap();
    assert_eq!(code(&put(67).await.unwrap_err()), "InvalidRequest");
}

/// Inventory reports are written as the service S3 writes them as: into another account's bucket
/// only while its policy allows that for the source.
#[tokio::test(flavor = "multi_thread")]
async fn a_destination_decides_which_reports_it_takes() {
    let (t, server, _sink) = setup(|_| {}).await;
    let c = &t.client;
    versioned(&t, "stock").await;
    bucket(&t, "own").await;
    let them = neighbour(&t, "theirs").await;
    let me = t.store.default_account_id();
    let under = |to: &str, prefix: &str| {
        let to = InventoryS3BucketDestination::builder().bucket(format!("arn:aws:s3:::{to}")).format(InventoryFormat::Csv).prefix(prefix).build().unwrap();
        InventoryConfiguration::builder()
            .id("all")
            .is_enabled(true)
            .destination(InventoryDestination::builder().s3_bucket_destination(to).build())
            .included_object_versions(InventoryIncludedObjectVersions::All)
            .schedule(InventorySchedule::builder().frequency(InventoryFrequency::Daily).build().unwrap())
            .build()
            .unwrap()
    };
    let inv = |to: &str| under(to, "inv");
    let long = c.put_bucket_inventory_configuration().bucket("stock").id("all").inventory_configuration(under("own", &"x".repeat(1025))).send().await.unwrap_err();
    assert_eq!(code(&long), "InvalidArgument");
    let put = |c: aws_sdk_s3::Client, to: &'static str| async move { c.put_bucket_inventory_configuration().bucket("stock").id("all").inventory_configuration(inv(to)).send().await.map(|_| ()).map_err(|e| code(&e)) };
    let refused = Err("InvalidRequest".to_string());
    assert_eq!(put(c.clone(), "theirs").await, refused);
    assert_eq!(put(c.clone(), "nowhere").await, refused);
    let k = t.store.create_key_in(&me, "ci", s3_store::Permission::Admin, Some(vec!["stock".into()])).await.unwrap();
    assert_eq!(put(client(&t.endpoint, &k.id, &k.secret), "own").await, refused, "not the key's to write to");

    // As AWS's documentation has the destination allow it.
    let allow = |from: &str| {
        let when = json!({"ArnLike": {"aws:SourceArn": format!("arn:aws:s3:::{from}")}, "StringEquals": {"aws:SourceAccount": me, "s3:x-amz-acl": "bucket-owner-full-control"}});
        json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": {"Service": "s3.amazonaws.com"}, "Action": "s3:PutObject", "Resource": "arn:aws:s3:::theirs/*", "Condition": when}]}).to_string()
    };
    them.put_bucket_policy().bucket("theirs").policy(allow("another")).send().await.unwrap();
    assert_eq!(put(c.clone(), "theirs").await, refused);
    them.put_bucket_policy().bucket("theirs").policy(allow("stock")).send().await.unwrap();
    put(c.clone(), "theirs").await.unwrap();
    assert_eq!(server.run_inventory(true).await, 1);
    let files = || async { them.list_objects_v2().bucket("theirs").send().await.unwrap().key_count().unwrap_or_default() };
    let there = files().await;
    assert!(there > 0);
    them.delete_bucket_policy().bucket("theirs").send().await.unwrap();
    assert_eq!(server.run_inventory(true).await, 0);
    assert_eq!(files().await, there);
}
