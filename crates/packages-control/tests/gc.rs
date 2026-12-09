//! Garbage collection: the link sweep, the quarantine, a revival racing the blob sweep, the
//! orphan scan by key age, retention, and the trash's purge.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use serde_json::json;

async fn objects(e: &Env) -> Vec<String> {
    e.pk.objects.list("packages/b/").await.unwrap().into_iter().map(|(k, _)| k).collect()
}

#[tokio::test]
async fn an_unused_link_waits_out_the_quarantine_and_then_its_blob_goes() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let d = e.push_blob(&tok, "acme/api", b"never used").await;
    e.push_image(&tok, "acme/api", "1", "amd64", &[b"used"]).await;
    let before = objects(&e).await.len();

    e.at(T0 + 23 * HOUR);
    let r = e.run_jobs().await;
    assert_eq!((r.links, r.blobs), (0, 0), "a push may still be on its way");
    e.at(T0 + 25 * HOUR);
    let r = e.run_jobs().await;
    assert_eq!((r.links, r.blobs), (1, 0), "the link goes; the blob waits a day");
    assert_eq!(e.get(&format!("/v2/acme/api/blobs/{d}"), Some(&e.push_token("rlc_acme", "acme/api").await)).await.status, StatusCode::NOT_FOUND);
    e.at(T0 + 50 * HOUR);
    let r = e.run_jobs().await;
    assert_eq!(r.blobs, 1);
    assert_eq!(objects(&e).await.len(), before - 1);
    // What the image uses stays.
    let tok = e.push_token("rlc_acme", "acme/api").await;
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&tok)).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_blob_linked_again_in_quarantine_is_revived() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let d = e.push_blob(&tok, "acme/api", b"comes back").await;
    e.push_image(&tok, "acme/api", "1", "amd64", &[b"other"]).await;
    e.at(T0 + 25 * HOUR);
    assert_eq!(e.run_jobs().await.links, 1);
    // Pushed again (to another package) before the blob sweep: the same object, revived.
    let tok = e.push_token("rlc_acme", "acme/web").await;
    assert_eq!(e.push_blob(&tok, "acme/web", b"comes back").await, d);
    e.push_image(&tok, "acme/web", "1", "amd64", &[b"comes back"]).await;
    e.at(T0 + 50 * HOUR);
    let r = e.run_jobs().await;
    assert_eq!(r.blobs, 0);
    let tok = e.push_token("rlc_acme", "acme/web").await;
    assert_eq!(e.get(&format!("/v2/acme/web/blobs/{d}"), Some(&tok)).await.body.as_ref(), b"comes back");
}

#[tokio::test]
async fn the_orphan_scan_goes_by_key_age_and_rows() {
    let e = env();
    let old = format!("packages/b/{:012x}{}", T0 - 2 * DAY, "0".repeat(20));
    let new = format!("packages/b/{:012x}{}", T0 - HOUR, "1".repeat(20));
    e.pk.objects.put(&old, bytes::Bytes::from_static(b"orphan")).await.unwrap();
    e.pk.objects.put(&new, bytes::Bytes::from_static(b"in flight")).await.unwrap();
    // A blob with a row, older than a day: kept.
    let tok = e.push_token("rlc_acme", "acme/api").await;
    e.at(T0 - 3 * DAY);
    e.push_image(&tok, "acme/api", "1", "amd64", &[b"kept"]).await;
    e.at(T0);
    let r = e.run_jobs().await;
    assert_eq!(r.orphans, 1);
    let left = objects(&e).await;
    assert!(!left.contains(&old) && left.contains(&new));
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&e.push_token("rlc_acme", "acme/api").await)).await.status, StatusCode::OK);
}

#[tokio::test]
async fn retention_deletes_old_untagged_versions_but_not_what_kept_ones_use() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let first = e.push_image(&tok, "acme/api", "latest", "amd64", &[b"v1"]).await;
    // An index child pushed by digest, kept by its tagged index.
    let child = {
        let m = e.image_manifest(&tok, "acme/api", "arm64", &[b"arm"], json!({})).await;
        let d = digest(&serde_json::to_vec(&m).unwrap());
        assert_eq!(e.put_manifest(&tok, "acme/api", &d, &m).await.status, StatusCode::CREATED);
        (d, serde_json::to_vec(&m).unwrap().len())
    };
    let index = json!({ "schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json", "manifests": [{ "mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": child.0, "size": child.1 }] });
    assert_eq!(e.put_manifest(&tok, "acme/api", "multi", &index).await.status, StatusCode::CREATED);
    // `latest` moves on: the first version is untagged.
    e.at(T0 + HOUR);
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let second = e.push_image(&tok, "acme/api", "latest", "amd64", &[b"v2"]).await;
    let a = e.api(Method::PUT, "/v1/packages/owners/acme/packages/api/retention", Some("rlc_acme"), Some(json!({ "untagged_days": 1 }))).await;
    assert_eq!(a.json(), json!({ "untagged_days": 1 }));
    assert_eq!(e.api(Method::PUT, "/v1/packages/owners/acme/packages/api/retention", Some("rlc_acme"), Some(json!({ "untagged_days": 0 }))).await.status, StatusCode::BAD_REQUEST);

    e.at(T0 + 12 * HOUR);
    assert_eq!(e.run_jobs().await.retained_out, 0, "not old enough");
    e.at(T0 + 2 * DAY);
    let r = e.run_jobs().await;
    // Its layer's link and its own bytes' were older than the quarantine already: swept in the
    // same run.
    assert_eq!((r.retained_out, r.links), (1, 2));
    let tok = e.push_token("rlc_acme", "acme/api").await;
    assert_eq!(e.get(&format!("/v2/acme/api/manifests/{first}"), Some(&tok)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(e.get(&format!("/v2/acme/api/manifests/{second}"), Some(&tok)).await.status, StatusCode::OK);
    assert_eq!(e.get(&format!("/v2/acme/api/manifests/{}", child.0), Some(&tok)).await.status, StatusCode::OK);
}

#[tokio::test]
async fn the_trash_keeps_a_package_a_week_then_purges_it() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    e.push_image(&tok, "acme/api", "1", "amd64", &[b"x"]).await;
    let a = e.api(Method::DELETE, "/v1/packages/owners/acme/packages/api", Some("rlc_acme"), None).await;
    assert_eq!(a.status, StatusCode::NO_CONTENT);
    // Pulls and pushes are refused while it's there.
    let tok = e.push_token("rlc_acme", "acme/api").await;
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&tok)).await.code(), "NAME_UNKNOWN");
    let a = e.call(Method::POST, "/v2/acme/api/blobs/uploads/", Some(&tok), &[], axum::body::Body::empty()).await;
    assert_eq!(a.code(), "DENIED");
    // Restored, then deleted again and left.
    assert_eq!(e.api(Method::POST, "/v1/packages/owners/acme/packages/api/restore", Some("rlc_acme"), None).await.status, StatusCode::OK);
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&tok)).await.status, StatusCode::OK);
    assert_eq!(e.api(Method::POST, "/v1/packages/owners/acme/packages/api/restore", Some("rlc_acme"), None).await.json()["code"], "not_in_trash");
    e.api(Method::DELETE, "/v1/packages/owners/acme/packages/api", Some("rlc_acme"), None).await;
    e.at(T0 + 6 * DAY);
    assert_eq!(e.run_jobs().await.purged, 0);
    e.at(T0 + 8 * DAY);
    assert_eq!(e.run_jobs().await.purged, 1);
    e.at(T0 + 9 * DAY + HOUR);
    let r = e.run_jobs().await;
    assert_eq!(r.blobs, 3, "the config, the layer and the manifest");
    assert!(objects(&e).await.is_empty());
    // The name is free again.
    let tok = e.push_token("rlc_acme", "acme/api").await;
    e.push_image(&tok, "acme/api", "1", "amd64", &[b"x"]).await;
}

#[tokio::test]
async fn an_upload_left_idle_goes_and_so_does_a_package_nothing_published() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/half").await;
    let loc = e.call(Method::POST, "/v2/acme/half/blobs/uploads/", Some(&tok), &[], axum::body::Body::empty()).await.header("location").unwrap();
    assert_eq!(e.call(Method::PATCH, &loc, Some(&tok), &[], b"part".to_vec()).await.status, StatusCode::ACCEPTED);
    assert_eq!(objects(&e).await.len(), 1);
    e.at(T0 + 25 * HOUR);
    let r = e.run_jobs().await;
    assert_eq!((r.uploads, r.unpublished), (1, 1));
    assert!(objects(&e).await.is_empty());
}
