//! The OCI Distribution API: pushing and pulling (streamed, chunked, monolithic), indexes, tags,
//! referrers, mounts, a lying digest, uploads across nodes, and limits.

mod common;

use axum::body::Body;
use axum::http::{Method, StatusCode};
use common::*;
use serde_json::json;

#[tokio::test]
async fn an_image_pushes_and_pulls_chunked_and_monolithic() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    // A chunked upload: POST, two PATCHes, PUT.
    let layer: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    let a = e.call(Method::POST, "/v2/acme/api/blobs/uploads/", Some(&tok), &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::ACCEPTED);
    assert_eq!(a.header("range").as_deref(), Some("0-0"));
    let loc = a.header("location").unwrap();
    assert!(loc.starts_with("/v2/acme/api/blobs/uploads/"), "{loc}");
    let a = e.call(Method::PATCH, &loc, Some(&tok), &[("content-range", "0-9999"), ("content-length", "10000")], layer[..10_000].to_vec()).await;
    assert_eq!(a.status, StatusCode::ACCEPTED);
    assert_eq!(a.header("range").as_deref(), Some("0-9999"));
    let a = e.call(Method::PATCH, &loc, Some(&tok), &[], layer[10_000..].to_vec()).await;
    assert_eq!(a.status, StatusCode::ACCEPTED);
    assert_eq!(a.header("range").as_deref(), Some("0-19999"));
    let a = e.call(Method::GET, &loc, Some(&tok), &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::NO_CONTENT);
    let d = digest(&layer);
    let a = e.call(Method::PUT, &format!("{loc}?digest={d}"), Some(&tok), &[("content-length", "0")], Body::empty()).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&a.body));
    assert_eq!(a.header("docker-content-digest").as_deref(), Some(d.as_str()));

    // The manifest, with that layer and a monolithic one.
    let mut m = e.image_manifest(&tok, "acme/api", "amd64", &[b"small layer"], json!({ "org.opencontainers.image.version": "1.0" })).await;
    m["layers"].as_array_mut().unwrap().push(json!({ "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": d, "size": layer.len() }));
    let a = e.put_manifest(&tok, "acme/api", "1.0", &m).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&a.body));
    let md = a.header("docker-content-digest").unwrap();
    assert_eq!(md, digest(&serde_json::to_vec(&m).unwrap()));

    // Pulls: by tag, by digest, HEAD, a blob and a range of it.
    let a = e.get("/v2/acme/api/manifests/1.0", Some(&tok)).await;
    assert_eq!(a.status, StatusCode::OK);
    assert_eq!(a.header("content-type").as_deref(), Some("application/vnd.oci.image.manifest.v1+json"));
    assert_eq!(digest(&a.body), md);
    let a = e.call(Method::HEAD, &format!("/v2/acme/api/manifests/{md}"), Some(&tok), &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::OK);
    assert!(a.body.is_empty());
    let a = e.get(&format!("/v2/acme/api/blobs/{d}"), Some(&tok)).await;
    assert_eq!(a.status, StatusCode::OK);
    assert_eq!(&a.body[..], &layer[..]);
    let a = e.call(Method::GET, &format!("/v2/acme/api/blobs/{d}"), Some(&tok), &[("range", "bytes=10-19")], Body::empty()).await;
    assert_eq!(a.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(&a.body[..], &layer[10..20]);
    assert_eq!(a.header("content-range").unwrap(), format!("bytes 10-19/{}", layer.len()));
    let a = e.call(Method::GET, &format!("/v2/acme/api/blobs/{d}"), Some(&tok), &[("range", "bytes=99999-")], Body::empty()).await;
    assert_eq!(a.status, StatusCode::RANGE_NOT_SATISFIABLE);
    // A blob of no package of this one's is unknown here.
    let a = e.get(&format!("/v2/acme/api/blobs/{}", digest(b"nope")), Some(&tok)).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::NOT_FOUND, "BLOB_UNKNOWN"));
    let a = e.get("/v2/acme/api/manifests/2.0", Some(&tok)).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::NOT_FOUND, "MANIFEST_UNKNOWN"));
}

#[tokio::test]
async fn a_multi_arch_index_needs_its_children_here() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/web").await;
    let amd = e.push_image(&tok, "acme/web", "amd", "amd64", &[b"a"]).await;
    let arm = e.push_image(&tok, "acme/web", "arm", "arm64", &[b"b"]).await;
    let child = |d: &str, arch: &str| json!({ "mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": d, "size": 1, "platform": { "os": "linux", "architecture": arch } });
    // Sizes must be the children's own.
    let size = |d: &str| {
        let e = &e;
        let tok = tok.clone();
        let d = d.to_string();
        async move { e.get(&format!("/v2/acme/web/manifests/{d}"), Some(&tok)).await.body.len() }
    };
    let (sa, sb) = (size(&amd).await, size(&arm).await);
    let mut index = json!({ "schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json", "manifests": [child(&amd, "amd64"), child(&arm, "arm64")] });
    index["manifests"][0]["size"] = json!(sa);
    index["manifests"][1]["size"] = json!(sb);
    let a = e.put_manifest(&tok, "acme/web", "latest", &index).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&a.body));
    let a = e.get("/v2/acme/web/manifests/latest", Some(&tok)).await;
    assert_eq!(a.header("content-type").as_deref(), Some("application/vnd.oci.image.index.v1+json"));

    // An index naming a manifest that isn't in the package.
    let mut bad = index.clone();
    bad["manifests"][1]["digest"] = json!(digest(b"elsewhere"));
    let a = e.put_manifest(&tok, "acme/web", "bad", &bad).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::BAD_REQUEST, "MANIFEST_BLOB_UNKNOWN"));

    // The API: the index is the version, its platforms the children's.
    let a = e.api(Method::GET, "/v1/packages/owners/acme/packages/web/versions?tagged=true", Some("rlc_acme"), None).await;
    let vs = a.json();
    let idx = vs.as_array().unwrap().iter().find(|v| v["kind"] == "index").unwrap();
    assert_eq!(idx["platforms"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn tags_list_in_pages() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let m = e.image_manifest(&tok, "acme/api", "amd64", &[b"x"], json!({})).await;
    for t in ["v1", "v2", "v3", "a", "b"] {
        assert_eq!(e.put_manifest(&tok, "acme/api", t, &m).await.status, StatusCode::CREATED);
    }
    let a = e.get("/v2/acme/api/tags/list?n=2", Some(&tok)).await;
    assert_eq!(a.json()["tags"], json!(["a", "b"]));
    let link = a.header("link").unwrap();
    assert!(link.contains("last=b") && link.contains("rel=\"next\""), "{link}");
    let a = e.get("/v2/acme/api/tags/list?n=2&last=b", Some(&tok)).await;
    assert_eq!(a.json()["tags"], json!(["v1", "v2"]));
    let a = e.get("/v2/acme/api/tags/list?last=v2", Some(&tok)).await;
    assert_eq!(a.json()["tags"], json!(["v3"]));
    assert!(a.header("link").is_none());
}

#[tokio::test]
async fn referrers_list_with_a_filter() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let subject = e.push_image(&tok, "acme/api", "1", "amd64", &[b"x"]).await;
    let size = e.get(&format!("/v2/acme/api/manifests/{subject}"), Some(&tok)).await.body.len();
    let empty = e.push_blob(&tok, "acme/api", b"{}").await;
    for (kind, payload) in [("application/vnd.dev.cosign.artifact.sig.v1+json", &b"sig"[..]), ("application/spdx+json", &b"sbom"[..])] {
        let l = e.push_blob(&tok, "acme/api", payload).await;
        let m = json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "artifactType": kind,
            "config": { "mediaType": "application/vnd.oci.empty.v1+json", "digest": empty, "size": 2 },
            "layers": [{ "mediaType": "application/octet-stream", "digest": l, "size": payload.len() }],
            "subject": { "mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": subject, "size": size },
            "annotations": { "org.example": "kept for referrers" },
        });
        let d = digest(&serde_json::to_vec(&m).unwrap());
        let a = e.put_manifest(&tok, "acme/api", &d, &m).await;
        assert_eq!(a.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&a.body));
        assert_eq!(a.header("oci-subject").as_deref(), Some(subject.as_str()));
    }
    let a = e.get(&format!("/v2/acme/api/referrers/{subject}"), Some(&tok)).await;
    assert_eq!(a.status, StatusCode::OK);
    let all = a.json();
    assert_eq!(all["manifests"].as_array().unwrap().len(), 2);
    assert_eq!(all["manifests"][0]["annotations"]["org.example"], "kept for referrers");
    let a = e.get(&format!("/v2/acme/api/referrers/{subject}?artifactType=application/spdx%2Bjson"), Some(&tok)).await;
    assert_eq!(a.header("oci-filters-applied").as_deref(), Some("artifactType"));
    let only = a.json();
    assert_eq!(only["manifests"].as_array().unwrap().len(), 1);
    assert_eq!(only["manifests"][0]["artifactType"], "application/spdx+json");
    // A page ends early once its manifests are large, and the filter goes along to the next.
    let m = |i: usize, fill: usize| {
        json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "artifactType": "application/x-many",
            "config": { "mediaType": "application/vnd.oci.empty.v1+json", "digest": empty, "size": 2 },
            "layers": [{ "mediaType": "application/octet-stream", "digest": empty, "size": 2 }],
            "subject": { "mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": subject, "size": size },
            "annotations": { "n": i.to_string() },
            "unknown": "x".repeat(fill),
        })
    };
    let pages = async |kind: &str| {
        let (mut at, mut pages, mut seen) = (format!("/v2/acme/api/referrers/{subject}?artifactType={kind}"), Vec::new(), std::collections::BTreeSet::new());
        loop {
            let a = e.get(&at, Some(&tok)).await;
            let list = a.json()["manifests"].as_array().unwrap().clone();
            pages.push(list.len());
            seen.extend(list.iter().map(|m| m["digest"].as_str().unwrap().to_string()));
            match a.header("link") {
                Some(l) => at = l.trim_start_matches('<').split('>').next().unwrap().to_string(),
                None => return (pages, seen.len()),
            }
        }
    };
    for (kind, n, fill, want) in [("application/x-many", 101, 0, vec![101]), ("application/x-large", 5, 4_000_000, vec![5]), ("application/x-large", 7, 4_000_000, vec![5, 2])] {
        for i in 0..n {
            let mut m = m(i, fill);
            m["artifactType"] = json!(kind);
            let d = digest(&serde_json::to_vec(&m).unwrap());
            assert_eq!(e.put_manifest(&tok, "acme/api", &d, &m).await.status, StatusCode::CREATED);
        }
        assert_eq!(pages(&kind.replace('/', "%2F")).await, (want, n), "{kind}");
    }
    // A referrer isn't a version.
    let v = e.api(Method::GET, "/v1/packages/owners/acme/packages/api/versions", Some("rlc_acme"), None).await.json();
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(v[0]["referrers"].as_array().unwrap().len(), 4, "by kind");
}

#[tokio::test]
async fn a_mount_needs_read_on_the_source_now() {
    let e = env();
    let acme = e.push_token("rlc_acme", "acme/base").await;
    let d = e.push_blob(&acme, "acme/base", b"shared layer").await;
    e.push_image(&acme, "acme/base", "1", "amd64", &[b"shared layer"]).await;
    // Same owner: mounted at once.
    let tok = e.token(Some("rlc_acme"), "repository:acme/app:pull,push&scope=repository:acme/base:pull").await;
    let a = e.call(Method::POST, &format!("/v2/acme/app/blobs/uploads/?mount={d}&from=acme/base"), Some(&tok), &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::CREATED);
    assert_eq!(e.get(&format!("/v2/acme/app/blobs/{d}"), Some(&tok)).await.body.as_ref(), b"shared layer");
    // Another owner who can't read acme/base: an ordinary upload, saying nothing.
    let tok = e.token(Some("rlc_other"), "repository:other/app:pull,push&scope=repository:acme/base:pull").await;
    let a = e.call(Method::POST, &format!("/v2/other/app/blobs/uploads/?mount={d}&from=acme/base"), Some(&tok), &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::ACCEPTED);
    assert_eq!(e.get(&format!("/v2/other/app/blobs/{d}"), Some(&tok)).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_out_of_order_chunk_is_416_and_a_lying_digest_is_refused() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let loc = e.call(Method::POST, "/v2/acme/api/blobs/uploads/", Some(&tok), &[], Body::empty()).await.header("location").unwrap();
    let a = e.call(Method::PATCH, &loc, Some(&tok), &[("content-range", "5-9")], b"hello".to_vec()).await;
    assert_eq!(a.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(a.header("range").as_deref(), Some("0-0"));
    assert_eq!(e.call(Method::PATCH, &loc, Some(&tok), &[("content-range", "0-4")], b"hello".to_vec()).await.status, StatusCode::ACCEPTED);
    let a = e.call(Method::PUT, &format!("{loc}?digest={}", digest(b"goodbye")), Some(&tok), &[], Body::empty()).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::BAD_REQUEST, "DIGEST_INVALID"));
    // The upload is gone with it.
    assert_eq!(e.call(Method::GET, &loc, Some(&tok), &[], Body::empty()).await.status, StatusCode::NOT_FOUND);
    // Monolithic, lying.
    let a = e.call(Method::POST, &format!("/v2/acme/api/blobs/uploads/?digest={}", digest(b"x")), Some(&tok), &[], b"y".to_vec()).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::BAD_REQUEST, "DIGEST_INVALID"));
    // A manifest by a digest it doesn't hash to.
    let m = e.image_manifest(&tok, "acme/api", "amd64", &[b"l"], json!({})).await;
    let a = e.put_manifest(&tok, "acme/api", &digest(b"other"), &m).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::BAD_REQUEST, "DIGEST_INVALID"));
}

#[tokio::test]
async fn an_upload_continues_on_a_second_node() {
    let e = env();
    let second = open(&e.dir, e.owners.clone(), e.creds.clone(), |_| {}).router();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let loc = e.call(Method::POST, "/v2/acme/api/blobs/uploads/", Some(&tok), &[], Body::empty()).await.header("location").unwrap();
    assert_eq!(e.call(Method::PATCH, &loc, Some(&tok), &[], b"first ".to_vec()).await.status, StatusCode::ACCEPTED);
    let a = call(&second, Method::PATCH, &loc, Some(&tok), &[], b"second".to_vec()).await;
    assert_eq!(a.status, StatusCode::ACCEPTED);
    assert_eq!(a.header("range").as_deref(), Some("0-11"));
    let d = digest(b"first second");
    let a = call(&second, Method::PUT, &format!("{loc}?digest={d}"), Some(&tok), &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&a.body));
    assert_eq!(e.get(&format!("/v2/acme/api/blobs/{d}"), Some(&tok)).await.body.as_ref(), b"first second");
}

#[tokio::test]
async fn limits_and_lies_in_manifests() {
    let e = env_with(|c| c.max_blob_bytes = 1000);
    let tok = e.push_token("rlc_acme", "acme/api").await;
    // A blob over the limit.
    let a = e.call(Method::POST, &format!("/v2/acme/api/blobs/uploads/?digest={}", digest(&[0u8; 2000])), Some(&tok), &[], vec![0u8; 2000]).await;
    assert_eq!(a.status, StatusCode::PAYLOAD_TOO_LARGE);
    // A manifest over 4 MiB.
    let big = vec![b' '; (4 << 20) + 1];
    let a = e.call(Method::PUT, "/v2/acme/api/manifests/big", Some(&tok), &[("content-type", "application/vnd.oci.image.manifest.v1+json")], big).await;
    assert_eq!(a.status, StatusCode::PAYLOAD_TOO_LARGE);
    // A descriptor whose size lies.
    let mut m = e.image_manifest(&tok, "acme/api", "amd64", &[b"layer"], json!({})).await;
    m["layers"][0]["size"] = json!(6);
    let a = e.put_manifest(&tok, "acme/api", "lie", &m).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::BAD_REQUEST, "MANIFEST_INVALID"));
    // A blob of the package can't be deleted while a manifest references it.
    let m = e.image_manifest(&tok, "acme/api", "amd64", &[b"kept"], json!({})).await;
    let md = { let a = e.put_manifest(&tok, "acme/api", "1", &m).await; a.header("docker-content-digest").unwrap() };
    let layer = m["layers"][0]["digest"].as_str().unwrap().to_string();
    let del = e.token(Some("rlc_acme"), "repository:acme/api:pull,push,delete").await;
    let a = e.call(Method::DELETE, &format!("/v2/acme/api/blobs/{layer}"), Some(&del), &[], Body::empty()).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::METHOD_NOT_ALLOWED, "UNSUPPORTED"));
    assert_eq!(e.call(Method::DELETE, &format!("/v2/acme/api/manifests/{md}"), Some(&del), &[], Body::empty()).await.status, StatusCode::ACCEPTED);
    assert_eq!(e.call(Method::DELETE, &format!("/v2/acme/api/blobs/{layer}"), Some(&del), &[], Body::empty()).await.status, StatusCode::ACCEPTED);
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&tok)).await.status, StatusCode::NOT_FOUND);
    // Names and the catalog.
    let a = e.get("/v2/acme/API/tags/list", Some(&tok)).await;
    assert_eq!(a.code(), "NAME_INVALID");
    assert_eq!(e.get("/v2/_catalog", Some(&tok)).await.code(), "UNSUPPORTED");
}

/// roll apps' push login only adds (review 27, finding 2): a new tag, and the same image under it
/// again, but never a tag moved or deleted, so a staging deploy's login can't untag what
/// production runs; what it pushes names the service and who asked apps for it.
#[tokio::test]
async fn an_apps_push_login_only_adds() {
    use packages_control::{Caller, Perm, Subject, fake::subject_key};
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let prod = e.push_image(&tok, "acme/api", "prod", "amd64", &[b"production's"]).await;
    let (handle, who) = ("apps-push:svc_1:token:ci", Subject::App { service: "svc_1".into(), push: true });
    e.owners.allow(&subject_key(&who), &e.acme, Perm::Write);
    e.creds.add_handle(handle, Caller { subject: who, grant: None, handle: Some(handle.into()), internal: false });
    let app = format!("Bearer {}", e.pk.mint_app_push_token("svc_1", "acme/api", Some("token:ci")).unwrap());
    let m = e.image_manifest(&app, "acme/api", "amd64", &[b"staging's"], json!({})).await;
    assert_eq!(e.put_manifest(&app, "acme/api", "staging", &m).await.status, StatusCode::CREATED);
    assert_eq!(e.put_manifest(&app, "acme/api", "staging", &m).await.status, StatusCode::CREATED, "the same image again");
    let moved = e.put_manifest(&app, "acme/api", "prod", &m).await;
    assert_eq!((moved.status, moved.code().as_str()), (StatusCode::FORBIDDEN, "DENIED"));
    let untag = e.call(Method::DELETE, "/v2/acme/api/manifests/prod", Some(&app), &[], Body::empty()).await;
    assert_eq!((untag.status, untag.code().as_str()), (StatusCode::FORBIDDEN, "DENIED"));
    assert_eq!(e.pk.resolve_image("acme/api", "prod").map(|(d, _)| d), Some(prod));
    let tags = e.api(Method::GET, "/v1/packages/owners/acme/packages/api/tags", Some("rlc_acme"), None).await.json();
    let staging = tags.as_array().unwrap().iter().find(|t| t["tag"] == "staging").unwrap();
    assert_eq!(staging["updated_by"], json!({ "kind": "roll", "name": "apps-push:svc_1 (token:ci)" }), "{tags}");
}
