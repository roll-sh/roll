//! A request keeps to the bucket that it found first by a name (`s3_store::named`): S3, access logs and roll's own links.

mod common;

use aws_sdk_s3::presigning::PresigningConfig;
use bytes::Bytes;
use common::{TestServer, client, start};
use s3_store::{ListQuery, Permission};
use std::time::Duration;

/// A body of `parts`, the last of which waits for `go`.
fn slow(go: tokio::sync::oneshot::Receiver<()>, first: &'static [u8], last: &'static [u8]) -> reqwest::Body {
    use futures::StreamExt;
    let rest = futures::stream::once(async move {
        go.await.unwrap();
        Ok::<_, std::io::Error>(Bytes::from_static(last))
    });
    reqwest::Body::wrap_stream(futures::stream::iter([Ok(Bytes::from_static(first))]).chain(rest))
}

/// Another account's bucket and client.
async fn takes_over(t: &TestServer, name: &str) -> aws_sdk_s3::Client {
    t.store.delete_bucket(name, true).await.unwrap();
    let a = t.store.create_account(&format!("other-{name}"), None).await.unwrap();
    let k = t.store.create_key_in(&a.id, "root", Permission::Admin, None).await.unwrap();
    let c = client(&t.endpoint, &k.id, &k.secret);
    c.create_bucket().bucket(name).send().await.unwrap();
    c
}

fn keys(t: &TestServer, name: &str) -> Vec<String> {
    t.store.list_objects(name, &ListQuery { max_keys: 100, ..Default::default() }).unwrap().objects.into_iter().map(|o| o.key).collect()
}

const HOUR: Duration = Duration::from_secs(3600);

#[tokio::test]
async fn a_slow_put_ends_with_its_bucket() {
    let t = start().await;
    t.client.create_bucket().bucket("slow-put").send().await.unwrap();
    let url = t.client.put_object().bucket("slow-put").key("k").presigned(PresigningConfig::expires_in(HOUR).unwrap()).await.unwrap().uri().to_string();
    let (go, wait) = tokio::sync::oneshot::channel();
    let put = tokio::spawn(reqwest::Client::new().put(url).header("content-length", "8").body(slow(wait, b"mine", b"mine")).send());
    tokio::time::sleep(Duration::from_millis(700)).await;
    takes_over(&t, "slow-put").await;
    go.send(()).unwrap();
    let r = put.await.unwrap().unwrap();
    let (status, body) = (r.status().as_u16(), r.text().await.unwrap());
    assert_eq!(keys(&t, "slow-put"), Vec::<String>::new(), "{status} {body}");
    assert!(status == 404 && body.contains("NoSuchBucket"), "{status} {body}");
}

#[tokio::test]
async fn a_slow_form_ends_with_its_bucket() {
    let t = start().await;
    t.client.create_bucket().bucket("slow-form").send().await.unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let date = s3_proto::time::amz_date(now);
    let credential = format!("{}/{}/{}/s3/aws4_request", common::ACCESS, &date[..8], common::REGION);
    let conditions = serde_json::json!([{ "bucket": "slow-form" }, { "key": "k" }, { "x-amz-algorithm": "AWS4-HMAC-SHA256" }, { "x-amz-credential": credential }, { "x-amz-date": date }]);
    let policy = s3_proto::checksum::b64(serde_json::json!({ "expiration": s3_proto::time::iso8601_ms((now + 600) * 1000), "conditions": conditions }).to_string().as_bytes());
    let signature = s3_proto::sigv4::sign(&s3_proto::sigv4::signing_key(common::SECRET, &date[..8], common::REGION, "s3"), &policy);
    let mut first = String::new();
    for (k, v) in [("key", "k"), ("x-amz-algorithm", "AWS4-HMAC-SHA256"), ("x-amz-credential", &credential), ("x-amz-date", &date), ("policy", &policy), ("x-amz-signature", &signature)] {
        first.push_str(&format!("--b\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"));
    }
    first.push_str("--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"f\"\r\n\r\nmine");
    let (go, wait) = tokio::sync::oneshot::channel();
    let body = slow(wait, first.leak().as_bytes(), b"mine\r\n--b--\r\n");
    let post = tokio::spawn(reqwest::Client::new().post(format!("{}/slow-form", t.endpoint)).header("content-type", "multipart/form-data; boundary=b").body(body).send());
    tokio::time::sleep(Duration::from_millis(700)).await;
    takes_over(&t, "slow-form").await;
    go.send(()).unwrap();
    let r = post.await.unwrap().unwrap();
    let (status, body) = (r.status().as_u16(), r.text().await.unwrap());
    assert_eq!(keys(&t, "slow-form"), Vec::<String>::new(), "{status} {body}");
    assert!(status == 404 && body.contains("NoSuchBucket"), "{status} {body}");
}

#[tokio::test]
async fn a_slow_part_ends_with_its_bucket() {
    let t = start().await;
    t.client.create_bucket().bucket("slow-part").send().await.unwrap();
    let up = t.client.create_multipart_upload().bucket("slow-part").key("k").send().await.unwrap().upload_id.unwrap();
    let url = t.client.upload_part().bucket("slow-part").key("k").upload_id(&up).part_number(1).presigned(PresigningConfig::expires_in(HOUR).unwrap()).await.unwrap().uri().to_string();
    let (go, wait) = tokio::sync::oneshot::channel();
    let put = tokio::spawn(reqwest::Client::new().put(url).header("content-length", "8").body(slow(wait, b"mine", b"mine")).send());
    tokio::time::sleep(Duration::from_millis(700)).await;
    let c = takes_over(&t, "slow-part").await;
    go.send(()).unwrap();
    let r = put.await.unwrap().unwrap();
    assert!(!r.status().is_success(), "{}", r.status());
    assert!(c.list_multipart_uploads().bucket("slow-part").send().await.unwrap().uploads().is_empty());
}

/// A bucket's access log goes only where its own setting says.
#[tokio::test]
async fn log_targets_end_with_their_bucket() {
    use aws_sdk_s3::types::{BucketLoggingStatus, LoggingEnabled};
    let (t, server) = common::start_full(|_| {}, |_| {}).await;
    for b in ["logged", "logs"] {
        t.client.create_bucket().bucket(b).send().await.unwrap();
    }
    let on = BucketLoggingStatus::builder().logging_enabled(LoggingEnabled::builder().target_bucket("logs").target_prefix("l/").build().unwrap()).build();
    t.client.put_bucket_logging().bucket("logged").bucket_logging_status(on).send().await.unwrap();
    t.client.list_objects_v2().bucket("logged").send().await.unwrap();
    server.flush_access_logs().await;
    let before = keys(&t, "logs").len();
    assert_eq!(before, 1);
    let c = takes_over(&t, "logged").await;
    c.put_object().bucket("logged").key("private-name").body(Bytes::from_static(b"x").into()).send().await.unwrap();
    server.flush_access_logs().await;
    let mut text = String::new();
    for k in keys(&t, "logs") {
        text += &String::from_utf8(t.client.get_object().bucket("logs").key(k).send().await.unwrap().body.collect().await.unwrap().to_vec()).unwrap();
    }
    assert!(!text.contains("private-name"), "{text}");
}

/// What roll presigns with a key of its own is for the bucket that was there.
#[tokio::test]
async fn rolls_own_links_end_with_their_bucket() {
    let t = start().await;
    t.store.ensure_key(s3_server::CONTROL_KEY_ID, "a-secret-for-links-in-tests", "control").await.unwrap();
    let c = client(&t.endpoint, s3_server::CONTROL_KEY_ID, "a-secret-for-links-in-tests");
    let make = async || {
        t.client.create_bucket().bucket("own-links").send().await.unwrap();
        t.client.put_object().bucket("own-links").key("k").body(Bytes::from_static(b"x").into()).send().await.unwrap();
    };
    make().await;
    let url = c.get_object().bucket("own-links").key("k").presigned(PresigningConfig::expires_in(HOUR).unwrap()).await.unwrap().uri().to_string();
    assert_eq!(reqwest::get(&url).await.unwrap().status(), 200, "signed in the second it was made");
    t.store.delete_bucket("own-links", true).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    make().await;
    assert_eq!(reqwest::get(&url).await.unwrap().status(), 403);
}
