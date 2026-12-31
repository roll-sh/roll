//! A request keeps to the bucket that it found first by a name (`s3_store::named`): the developer API.

mod common;

use bytes::Bytes;
use common::{As, start};
use futures::StreamExt;
use reqwest::Method;

#[tokio::test]
async fn a_slow_upload_ends_with_its_bucket() {
    let t = start().await;
    t.bucket("slow-api", false).await;
    let (go, wait) = tokio::sync::oneshot::channel::<()>();
    let rest = futures::stream::once(async move {
        wait.await.unwrap();
        Ok::<_, std::io::Error>(Bytes::from_static(b"mine"))
    });
    let body = reqwest::Body::wrap_stream(futures::stream::iter([Ok(Bytes::from_static(b"mine"))]).chain(rest));
    let req = t.req(Method::POST, "/object/slow-api/k", As::Service).header("content-type", "text/plain").header("content-length", "8").body(body);
    let put = tokio::spawn(req.send());
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    t.store.delete_bucket("slow-api", true).await.unwrap();
    let other = t.store.create_account("other", None).await.unwrap();
    t.store.create_bucket_in(&other.id, "slow-api", Default::default()).await.unwrap();
    go.send(()).unwrap();
    let r = put.await.unwrap().unwrap();
    let (status, text) = (r.status().as_u16(), r.text().await.unwrap());
    let there = t.store.list_objects("slow-api", &s3_store::ListQuery { max_keys: 10, ..Default::default() }).unwrap().objects.len();
    assert_eq!(there, 0, "{status} {text}");
    assert!(text.contains("NoSuchBucket"), "{status} {text}");
}

/// Settings whose request is still being read when the name changes hands.
#[tokio::test]
async fn slow_settings_end_with_their_bucket() {
    let t = start().await;
    t.bucket("slow-set", false).await;
    let (go, wait) = tokio::sync::oneshot::channel::<()>();
    let rest = futures::stream::once(async move {
        wait.await.unwrap();
        Ok::<_, std::io::Error>(Bytes::from_static(b"true}"))
    });
    let body = reqwest::Body::wrap_stream(futures::stream::iter([Ok(Bytes::from_static(b"{\"public\":"))]).chain(rest));
    let req = t.req(Method::PUT, "/bucket/slow-set", As::Service).header("content-type", "application/json").header("content-length", "15").body(body);
    let put = tokio::spawn(req.send());
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    t.store.delete_bucket("slow-set", true).await.unwrap();
    let other = t.store.create_account("other", None).await.unwrap();
    t.store.create_bucket_in(&other.id, "slow-set", Default::default()).await.unwrap();
    go.send(()).unwrap();
    let r = put.await.unwrap().unwrap();
    let (status, text) = (r.status().as_u16(), r.text().await.unwrap());
    assert!(!t.store.bucket("slow-set").unwrap().public, "{status} {text}");
    assert!(text.contains("NoSuchBucket"), "{status} {text}");
}
