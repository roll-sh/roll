//! Signed links and the bucket they name (`bucketId`).

mod common;

use common::{As, start};
use reqwest::Method;
use s3_store::api::jwt;
use serde_json::{Value, json};

const THEIRS: &[u8] = b"another account's";

async fn sign(t: &common::T, path: &str, body: Value, upsert: bool) -> Value {
    let mut q = t.req(Method::POST, path, As::Service).json(&body);
    if upsert {
        q = q.header("x-upsert", "true");
    }
    let r = t.send(q).await;
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()
}

/// `name` goes, and another account makes a bucket of that name with an object of its own.
async fn hand_over(t: &common::T, name: &str) {
    t.store.delete_bucket(name, true).await.unwrap();
    let other = t.store.create_account(&format!("other-{name}"), None).await.unwrap();
    let b = t.store.create_bucket_in(&other.id, name, Default::default()).await.unwrap();
    s3_server::put_object(&t.store, &b, "k.txt", Default::default(), s3_store::bytes_body(bytes::Bytes::from_static(THEIRS)), THEIRS.len() as u64, &s3_store::WriteCondition::none()).await.unwrap();
}

#[tokio::test]
async fn download_links_end_with_their_bucket() {
    let t = start().await;
    t.bucket("dl-a", false).await;
    assert_eq!(t.upload("dl-a", "k.txt", As::Service, "text/plain", b"mine").await.status, 200);
    let one = sign(&t, "/object/sign/dl-a/k.txt", json!({ "expiresIn": 315_360_000 }), false).await["signedURL"].as_str().unwrap().to_string();
    let many = sign(&t, "/object/sign/dl-a", json!({ "expiresIn": 3600, "paths": ["k.txt"] }), false).await[0]["signedURL"].as_str().unwrap().to_string();
    let image = one.replacen("/object/sign/", "/render/image/sign/", 1);
    for l in [&one, &many] {
        assert_eq!(t.get(l, As::Nobody).await.body, b"mine");
    }
    hand_over(&t, "dl-a").await;
    let mut opened = Vec::new();
    for l in [&one, &many, &image] {
        let r = t.get(l, As::Nobody).await;
        if r.status != 400 || !r.text().contains("InvalidSignature") {
            opened.push(format!("{}: {} {}", l.split('?').next().unwrap(), r.status, r.text()));
        }
    }
    assert!(opened.is_empty(), "{opened:#?}");
    // The new owner's own.
    let b = t.store.bucket("dl-a").unwrap();
    let claims = json!({ "url": "dl-a/k.txt", "bucketId": b.id, "scope": "download", "iat": common::now_s(), "exp": common::now_s() + 60 });
    let own = format!("/object/sign/dl-a/k.txt?token={}", jwt::sign_hs256(&t.store.api_url_key().await.unwrap(), &claims));
    assert_eq!(t.get(&own, As::Nobody).await.body, THEIRS);
}

#[tokio::test]
async fn upload_links_end_with_their_bucket() {
    let t = start().await;
    t.bucket("ul-a", false).await;
    let token = sign(&t, "/object/upload/sign/ul-a/k.txt", json!({}), true).await["token"].as_str().unwrap().to_string();
    let put = || t.send(t.http.put(format!("{}/object/upload/sign/ul-a/k.txt?token={token}", t.url)).body("mine"));
    assert_eq!(put().await.status, 200);
    hand_over(&t, "ul-a").await;
    let r = put().await;
    let kept = t.store.get_object("ul-a", "k.txt").unwrap().size;
    assert_eq!((r.status, kept), (400, THEIRS.len() as u64), "{}", r.text());
    // A resumable one.
    use base64::Engine;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let r = t
        .send(t.http.post(format!("{}/upload/resumable/sign", t.url)).header("tus-resumable", "1.0.0").header("x-signature", &token).header("upload-length", "4").header("upload-metadata", format!("bucketName {},objectName {}", b64("ul-a"), b64("k.txt"))))
        .await;
    assert_eq!(r.status, 400, "{}", r.text());
    // Nor does it go on with one that the new owner began.
    let b = t.store.bucket("ul-a").unwrap();
    let claims = json!({ "url": "ul-a/k.txt", "bucketId": b.id, "scope": "upload", "upsert": true, "iat": common::now_s(), "exp": common::now_s() + 60 });
    let own = jwt::sign_hs256(&t.store.api_upload_keys().await.unwrap().signs, &claims);
    let begun = t
        .send(t.http.post(format!("{}/upload/resumable/sign", t.url)).header("tus-resumable", "1.0.0").header("x-signature", &own).header("upload-length", "4").header("upload-metadata", format!("bucketName {},objectName {}", b64("ul-a"), b64("k.txt"))))
        .await;
    assert_eq!(begun.status, 201, "{}", begun.text());
    let at = begun.h("location").unwrap().to_string();
    let head = |token: &str| t.send(t.http.head(&at).header("tus-resumable", "1.0.0").header("x-signature", token));
    let patch = |token: &str| t.send(t.http.patch(&at).header("tus-resumable", "1.0.0").header("x-signature", token).header("upload-offset", "0").header("content-type", "application/offset+octet-stream").body("mine"));
    assert_eq!((head(&token).await.status, patch(&token).await.status), (400, 400));
    assert_eq!((head(&own).await.status, patch(&own).await.status), (200, 204));
}

/// Tokens without a bucket's id, from before they had one.
#[tokio::test]
async fn links_from_before() {
    let t = start().await;
    t.bucket("old-a", false).await;
    t.upload("old-a", "k.txt", As::Service, "text/plain", b"mine").await;
    let made = t.store.bucket("old-a").unwrap().created_at.div_euclid(1000);
    let key = t.store.api_url_key().await.unwrap();
    let get = |iat: Option<i64>, id: Option<Value>| {
        let mut c = json!({ "url": "old-a/k.txt", "scope": "download", "exp": made + 86_400 });
        if let Some(iat) = iat {
            c["iat"] = json!(iat);
        }
        if let Some(id) = id {
            c["bucketId"] = id;
        }
        let url = format!("/object/sign/old-a/k.txt?token={}", jwt::sign_hs256(&key, &c));
        let t = &t;
        async move { t.get(&url, As::Nobody).await.status }
    };
    assert_eq!(get(Some(made + 1), None).await, 200, "signed for this bucket");
    assert_eq!(get(Some(made), None).await, 200, "in the second it was made");
    assert_eq!(get(Some(made - 1), None).await, 400, "signed before it was made");
    assert_eq!(get(None, None).await, 400, "nobody knows when");
    let id = t.store.bucket("old-a").unwrap().id;
    assert_eq!(get(None, Some(json!(id))).await, 200);
    assert_eq!(get(Some(made + 1), Some(json!("b-other"))).await, 400);
    assert_eq!(get(Some(made + 1), Some(Value::Null)).await, 400);
}
