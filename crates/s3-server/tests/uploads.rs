//! Uploads while the metadata moves to another node: they go on, and each is stored once.

mod common;

use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::types::{BucketVersioningStatus, CompletedMultipartUpload, CompletedPart, VersioningConfiguration};
use bytes::Bytes;
use common::fleet::{Fleet, Kind};
use common::held::Held;
use futures::StreamExt;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

const HALF: usize = 3 << 20;
const HOUR: Duration = Duration::from_secs(3600);

type Sent = tokio::task::JoinHandle<reqwest::Result<reqwest::Response>>;

/// A request that sends `first`, and `last` once `go`.
fn halves(req: reqwest::RequestBuilder, first: Vec<u8>, last: Vec<u8>, mut go: tokio::sync::watch::Receiver<bool>) -> Sent {
    let len = first.len() + last.len();
    let rest = futures::stream::once(async move {
        go.wait_for(|g| *g).await.unwrap();
        Ok::<_, std::io::Error>(Bytes::from(last))
    });
    let body = reqwest::Body::wrap_stream(futures::stream::iter([Ok(Bytes::from(first))]).chain(rest));
    tokio::spawn(req.header("content-length", len.to_string()).body(body).send())
}

/// PUT `2 * half` bytes to a presigned URL, the second half once `go`.
fn slow(url: &str, half: usize, go: tokio::sync::watch::Receiver<bool>) -> Sent {
    halves(reqwest::Client::new().put(url), vec![1; half], vec![2; half], go)
}

/// The owner hands the metadata over, in the background: it stays for what it has to answer.
async fn moves(f: &Fleet) -> usize {
    let owner = f.wait_owner().await;
    let cluster = f.nodes[owner].cluster.clone();
    tokio::spawn(async move { cluster.drain(Duration::from_secs(60)).await });
    f.wait_owner_not(Some(owner)).await
}

fn config() -> PresigningConfig {
    PresigningConfig::expires_in(HOUR).unwrap()
}

async fn versioned(f: &Fleet, bucket: &str) {
    let c = f.nodes[0].client();
    c.create_bucket().bucket(bucket).send().await.unwrap();
    c.put_bucket_versioning().bucket(bucket).versioning_configuration(VersioningConfiguration::builder().status(BucketVersioningStatus::Enabled).build()).send().await.unwrap();
}

/// Slow uploads, through the owner and another node, whole and as a part, large and small enough to be kept: the metadata moves at
/// once, and each is there once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upload_goes_on_while_the_metadata_moves() {
    let (_held, f) = Held::fleet(Kind::Memory, "uploads", Duration::from_secs(30)).await.unwrap();
    versioned(&f, "ups").await;
    let owner = f.wait_owner().await;
    let away = f.non_owner(&[]);
    let (go, wait) = tokio::sync::watch::channel(false);
    let mut puts = Vec::new();
    let mut parts = Vec::new();
    for (node, at) in [(owner, "owner"), (away, "away")] {
        let c = f.nodes[node].client();
        for (size, half) in [("large", HALF), ("small", 100 << 10)] {
            let key = format!("{size}-{at}");
            let url = c.put_object().bucket("ups").key(&key).presigned(config()).await.unwrap();
            puts.push((key, half, slow(url.uri(), half, wait.clone())));
        }
        let key = format!("part-{at}");
        let up = c.create_multipart_upload().bucket("ups").key(&key).send().await.unwrap().upload_id.unwrap();
        let url = c.upload_part().bucket("ups").key(&key).upload_id(&up).part_number(1).presigned(config()).await.unwrap();
        parts.push((key, up, slow(url.uri(), HALF, wait.clone())));
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let began = Instant::now();
    // (It stays in the cluster for the uploads' answers, but the metadata doesn't.)
    let cluster = f.nodes[owner].cluster.clone();
    let drain = tokio::spawn(async move { cluster.drain(Duration::from_secs(60)).await });
    let beside = f.nodes[away].client();
    let small = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        beside.head_bucket().bucket("ups").send().await.unwrap();
        began.elapsed()
    };
    let (new, small) = tokio::join!(f.wait_owner_not(Some(owner)), small);
    let moved = began.elapsed();
    assert!(moved < Duration::from_secs(5) && small < Duration::from_secs(5), "the metadata waited for bodies: {moved:?}, a small request {small:?}");
    assert!(!drain.is_finished(), "it left with uploads to answer");
    go.send(true).unwrap();
    let c = f.nodes[new].client();
    let mut wrong = Vec::new();
    for (key, half, sent) in puts {
        let r = sent.await.unwrap().unwrap();
        let (status, etag) = (r.status(), r.headers().get("etag").map(|e| e.to_str().unwrap().to_string()));
        let version = r.headers().get("x-amz-version-id").map(|e| e.to_str().unwrap().to_string());
        let there = c.get_object().bucket("ups").key(&key).send().await;
        let ok = match there {
            Ok(o) => {
                let same = o.e_tag == etag && o.version_id == version && version.is_some();
                let got = o.body.collect().await.unwrap().to_vec();
                same && got.len() == 2 * half && got[..half].iter().all(|b| *b == 1) && got[half..].iter().all(|b| *b == 2)
            }
            Err(_) => false,
        };
        if !status.is_success() || !ok {
            wrong.push(format!("{key}: {status}, {etag:?}, {version:?}, there: {ok}, {}", r.text().await.unwrap_or_default()));
        }
    }
    for (key, up, sent) in parts {
        let r = sent.await.unwrap().unwrap();
        let status = r.status();
        let Some(etag) = r.headers().get("etag").filter(|_| status.is_success()).map(|e| e.to_str().unwrap().to_string()) else {
            wrong.push(format!("{key}: {status}, {}", r.text().await.unwrap_or_default()));
            continue;
        };
        let all = CompletedMultipartUpload::builder().parts(CompletedPart::builder().part_number(1).e_tag(etag).build()).build();
        c.complete_multipart_upload().bucket("ups").key(&key).upload_id(&up).multipart_upload(all).send().await.unwrap();
        assert_eq!(c.head_object().bucket("ups").key(&key).send().await.unwrap().content_length, Some(2 * HALF as i64));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    let versions = c.list_object_versions().bucket("ups").send().await.unwrap();
    assert_eq!(versions.versions().len(), 6, "each once");
    tokio::time::timeout(Duration::from_secs(10), drain).await.expect("nothing is left to answer").unwrap();
    let s = f.store();
    s.flush_meter().unwrap();
    let id = s.bucket("ups").unwrap().id;
    let billed: u64 = s.usage(Some(&id), "2000-01-01").unwrap().iter().map(|u| u.bytes_in).sum();
    assert_eq!(billed as usize, 2 * (2 * HALF + (200 << 10)) + 2 * 2 * HALF, "billed once");
}

/// What the next owner took meanwhile stays: an upload from before that finds it there is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_newer_object_stays() {
    let (_held, f) = Held::fleet(Kind::Memory, "newer", Duration::from_secs(30)).await.unwrap();
    versioned(&f, "newer").await;
    let owner = f.wait_owner().await;
    let c = f.nodes[owner].client();
    let (go, wait) = tokio::sync::watch::channel(false);
    let plain = c.put_object().bucket("newer").key("plain").presigned(config()).await.unwrap();
    let plain = slow(plain.uri(), HALF, wait.clone());
    let absent = c.put_object().bucket("newer").key("absent").if_none_match("*").presigned(config()).await.unwrap();
    // (The condition is a signed header.)
    let absent = halves(reqwest::Client::new().put(absent.uri()).header("if-none-match", "*"), vec![1; HALF], vec![2; HALF], wait.clone());
    tokio::time::sleep(Duration::from_secs(1)).await;
    let new = moves(&f).await;
    let n = f.nodes[new].client();
    for key in ["plain", "absent"] {
        n.put_object().bucket("newer").key(key).body(Bytes::from_static(b"newer").into()).send().await.unwrap();
    }
    go.send(true).unwrap();
    let absent = absent.await.unwrap().unwrap().status().as_u16();
    let plain = plain.await.unwrap().unwrap().status().as_u16();
    for key in ["plain", "absent"] {
        let got = n.get_object().bucket("newer").key(key).send().await.unwrap().body.collect().await.unwrap().to_vec();
        assert_eq!(got, b"newer", "{key}");
    }
    assert_eq!(absent, 412);
    assert_eq!(plain, 503);
    assert_eq!(n.list_object_versions().bucket("newer").send().await.unwrap().versions().len(), 2);
}

fn versions(f: &Fleet, bucket: &str) -> usize {
    f.store().list_versions(bucket, &s3_store::VersionsQuery { max_keys: 100, ..Default::default() }).unwrap().versions.len()
}

fn billed(f: &Fleet, bucket: &str) -> usize {
    let s = f.store();
    s.flush_meter().unwrap();
    s.usage(Some(&s.bucket(bucket).unwrap().id), "2000-01-01").unwrap().iter().map(|u| u.bytes_in as usize).sum()
}

/// The next owner took the commit, and its answer never arrived: asked again it says the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_answer_is_asked_for_again() {
    let (_held, f) = Held::fleet(Kind::Memory, "lost", Duration::from_secs(30)).await.unwrap();
    versioned(&f, "lost").await;
    let mut cfg: s3_store::NotificationConfig = serde_json::from_value(serde_json::json!({ "configurations": [{ "id": "q", "type": "queue", "destination": "arn:roll:queues:/:q", "events": ["s3:ObjectCreated:*"] }] })).unwrap();
    cfg.validate().unwrap();
    f.store().set_notifications("lost", Some(&cfg)).await.unwrap();
    for n in &f.nodes {
        n.before.lost.store(2, SeqCst);
    }
    let owner = f.wait_owner().await;
    let url = f.nodes[owner].client().put_object().bucket("lost").key("k").presigned(config()).await.unwrap();
    let (go, wait) = tokio::sync::watch::channel(false);
    let put = slow(url.uri(), HALF, wait);
    tokio::time::sleep(Duration::from_secs(1)).await;
    moves(&f).await;
    go.send(true).unwrap();
    let r = put.await.unwrap().unwrap();
    let status = r.status();
    assert_eq!(status, 200, "{}", r.text().await.unwrap());
    assert_eq!(f.nodes.iter().map(|n| n.before.were_lost.load(SeqCst)).sum::<usize>(), 2);
    assert_eq!((versions(&f, "lost"), billed(&f, "lost")), (1, 2 * HALF));
    let events: Vec<_> = f.store().pending_events(None, 100).unwrap().iter().map(|e| e.record().unwrap()).collect();
    assert_eq!(events.len(), 1);
    // Who asked, as if it had been committed where it was sent.
    assert_eq!((events[0].name.as_str(), events[0].source_ip.as_deref()), ("ObjectCreated:Put", Some("127.0.0.1")));
    assert!(events[0].principal.is_some() && events[0].request_id.is_some(), "{:?}", events[0]);
}

/// A next owner from before it took commits: the client sends a large upload again, and nothing is stored; a small one is sent again
/// for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_next_owner_from_before_takes_no_commit() {
    let (_held, f) = Held::fleet(Kind::Memory, "older", Duration::from_secs(30)).await.unwrap();
    versioned(&f, "older").await;
    for n in &f.nodes {
        n.before.no_commits.store(true, SeqCst);
    }
    let owner = f.wait_owner().await;
    let url = f.nodes[owner].client().put_object().bucket("older").key("k").presigned(config()).await.unwrap();
    let small = f.nodes[f.non_owner(&[])].client().put_object().bucket("older").key("small").presigned(config()).await.unwrap();
    let (go, wait) = tokio::sync::watch::channel(false);
    let put = slow(url.uri(), HALF, wait.clone());
    let small = slow(small.uri(), 100 << 10, wait);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let new = moves(&f).await;
    go.send(true).unwrap();
    let r = tokio::time::timeout(Duration::from_secs(10), put).await.expect("it needn't be asked again").unwrap().unwrap();
    assert_eq!(r.status(), 503, "{}", r.text().await.unwrap());
    assert_eq!(small.await.unwrap().unwrap().status(), 200);
    assert_eq!(versions(&f, "older"), 1, "only the small one");
    f.nodes[new].client().put_object().bucket("older").key("k").body(Bytes::from_static(b"again").into()).send().await.unwrap();
}

/// A browser's form, whose file is spooled and then stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_form_goes_on_while_the_metadata_moves() {
    let (_held, f) = Held::fleet(Kind::Memory, "forms", Duration::from_secs(30)).await.unwrap();
    versioned(&f, "forms").await;
    let owner = f.wait_owner().await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let amz_date = s3_proto::time::amz_date(now);
    let date = &amz_date[..8];
    let credential = format!("{}/{date}/{}/s3/aws4_request", common::ACCESS, common::REGION);
    let policy = serde_json::json!({ "expiration": s3_proto::time::iso8601_ms((now + 600) * 1000), "conditions": [
        { "bucket": "forms" }, { "key": "k" }, { "x-amz-algorithm": "AWS4-HMAC-SHA256" }, { "x-amz-credential": credential }, { "x-amz-date": amz_date },
    ] });
    let policy = s3_proto::checksum::b64(policy.to_string().as_bytes());
    let signature = s3_proto::sigv4::sign(&s3_proto::sigv4::signing_key(common::SECRET, date, common::REGION, "s3"), &policy);
    let mut first = Vec::new();
    for (k, v) in [("key", "k"), ("x-amz-algorithm", "AWS4-HMAC-SHA256"), ("x-amz-credential", &credential), ("x-amz-date", &amz_date), ("policy", &policy), ("x-amz-signature", &signature)] {
        first.extend_from_slice(format!("--rollform\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes());
    }
    first.extend_from_slice(b"--rollform\r\nContent-Disposition: form-data; name=\"file\"; filename=\"f\"\r\n\r\n");
    first.extend(vec![1; HALF]);
    let mut last = vec![2; HALF];
    last.extend_from_slice(b"\r\n--rollform--\r\n");
    let (go, wait) = tokio::sync::watch::channel(false);
    let req = reqwest::Client::new().post(format!("{}/forms", f.nodes[owner].endpoint)).header("content-type", "multipart/form-data; boundary=rollform");
    let sent = halves(req, first, last, wait);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let began = Instant::now();
    moves(&f).await;
    assert!(began.elapsed() < Duration::from_secs(5), "the metadata waited for the form: {:?}", began.elapsed());
    go.send(true).unwrap();
    let r = sent.await.unwrap().unwrap();
    assert_eq!(r.status(), 204, "{}", r.text().await.unwrap());
    assert_eq!(f.store().get_object("forms", "k").unwrap().size as usize, 2 * HALF);
    assert_eq!((versions(&f, "forms"), billed(&f, "forms")), (1, 2 * HALF));
}

/// A replica from another deployment keeps its place, and a move waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_waits_for_a_replica() {
    let (_held, f) = Held::fleet(Kind::Memory, "replica", Duration::from_secs(30)).await.unwrap();
    versioned(&f, "replica").await;
    let c = f.nodes[f.wait_owner().await].client();
    let made = c.put_object().bucket("replica").key("source").body(Bytes::from_static(b"x").into()).send().await.unwrap().version_id.unwrap();
    let url = c.put_object().bucket("replica").key("k").presigned(config()).await.unwrap();
    let (go, wait) = tokio::sync::watch::channel(false);
    let req = reqwest::Client::new().put(url.uri()).header("x-roll-replica-version-id", &made).header("x-roll-replica-last-modified", "1700000000000");
    let put = halves(req, vec![1; HALF], vec![2; HALF], wait);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (_, ()) = tokio::join!(moves(&f), async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(f.nodes.iter().filter(|n| n.owns()).count(), 1, "it's still where the replica is");
        go.send(true).unwrap();
    });
    let r = put.await.unwrap().unwrap();
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    let there = f.store().get_object("replica", "k").unwrap();
    assert_eq!((there.version_id, there.modified_at, there.size as usize), (made, 1_700_000_000_000, 2 * HALF));
}

/// What an answer sends after its store has closed is counted by the next owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn late_traffic_is_counted() {
    let (_held, f) = Held::fleet(Kind::Memory, "late", Duration::from_secs(30)).await.unwrap();
    versioned(&f, "late").await;
    let c = f.nodes[f.wait_owner().await].client();
    let size = 40 << 20;
    c.put_object().bucket("late").key("k").body(vec![7u8; size].into()).send().await.unwrap();
    let mut body = c.get_object().bucket("late").key("k").send().await.unwrap().body;
    let mut got = body.next().await.unwrap().unwrap().len();
    moves(&f).await;
    while let Some(b) = body.next().await {
        got += b.unwrap().len();
    }
    assert_eq!(got, size);
    let sent = || {
        let s = f.store();
        s.flush_meter().unwrap();
        s.usage(Some(&s.bucket("late").unwrap().id), "2000-01-01").unwrap().iter().map(|u| (u.egress_internet + u.egress_internal) as usize).sum::<usize>()
    };
    for _ in 0..100 {
        if sent() >= size {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(sent(), size);
}
