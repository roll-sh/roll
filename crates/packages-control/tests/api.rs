//! `/v1/packages`: visibility filtering, settings for managers only, linking (same owner, a
//! writer), following a repo, versions' shapes, pulls, renamed owners.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use serde_json::json;

async fn two_packages(e: &Env) {
    for name in ["acme/api", "acme/shop/web"] {
        let tok = e.push_token("rlc_acme", name).await;
        e.push_image(&tok, name, "1.0", "amd64", &[name.as_bytes()]).await;
    }
    let a = e.api(Method::PATCH, "/v1/packages/owners/acme/packages/shop%2Fweb", Some("rlc_acme"), Some(json!({ "visibility": "public", "description": "the shop" }))).await;
    assert_eq!(a.status, StatusCode::OK, "{}", String::from_utf8_lossy(&a.body));
}

#[tokio::test]
async fn lists_show_what_the_caller_can_read() {
    let e = env();
    two_packages(&e).await;
    let names = |v: serde_json::Value| v.as_array().unwrap().iter().map(|p| p["full_name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let a = e.api(Method::GET, "/v1/packages/owners/acme/packages?sort=name", None, None).await;
    assert_eq!(names(a.json()), ["acme/shop/web"]);
    let a = e.api(Method::GET, "/v1/packages/owners/acme/packages?sort=name", Some("rlc_rita"), None).await;
    assert_eq!(names(a.json()), ["acme/api", "acme/shop/web"]);
    let a = e.api(Method::GET, "/v1/packages/owners/acme/packages?visibility=private", Some("rlc_rita"), None).await;
    assert_eq!(names(a.json()), ["acme/api"]);
    let a = e.api(Method::GET, "/v1/packages/owners/acme/packages?q=SHOP", Some("rlc_rita"), None).await;
    assert_eq!(names(a.json()), ["acme/shop/web"]);
    // Pages by the header.
    let a = e.api(Method::GET, "/v1/packages/owners/acme/packages?limit=1", Some("rlc_rita"), None).await;
    let next = a.header("x-roll-next-after").unwrap();
    let b = e.api(Method::GET, &format!("/v1/packages/owners/acme/packages?limit=1&after={next}"), Some("rlc_rita"), None).await;
    assert!(b.header("x-roll-next-after").is_none());
    let mut all = names(a.json());
    all.extend(names(b.json()));
    all.sort();
    assert_eq!(all, ["acme/api", "acme/shop/web"]);
    // The owner: counts, and stored bytes only for managers.
    let o = e.api(Method::GET, "/v1/packages/owners/acme", None, None).await.json();
    assert_eq!((o["packages"].as_i64(), o["stored_bytes"].is_null(), o["can_manage"].as_bool()), (Some(1), true, Some(false)));
    let o = e.api(Method::GET, "/v1/packages/owners/acme", Some("rlc_acme"), None).await.json();
    assert_eq!((o["packages"].as_i64(), o["can_manage"].as_bool()), (Some(2), Some(true)));
    assert!(o["stored_bytes"].as_i64().unwrap() > 0);
    // A private package is a 404 to strangers; the trash is managers'.
    assert_eq!(e.api(Method::GET, "/v1/packages/owners/acme/packages/api", Some("rlc_other"), None).await.status, StatusCode::NOT_FOUND);
    assert_eq!(e.api(Method::GET, "/v1/packages/owners/acme/packages?deleted=true", Some("rlc_rita"), None).await.status, StatusCode::FORBIDDEN);
    assert_eq!(e.api(Method::GET, "/v1/packages/owners/nobody", None, None).await.status, StatusCode::NOT_FOUND);
    let info = e.api(Method::GET, "/v1/packages", None, None).await.json();
    assert_eq!(info["host"], "registry.test");
    assert_eq!(info["realm"], "http://registry.test/v2/token");
}

#[tokio::test]
async fn settings_are_managers_and_agents_never_manage() {
    let e = env();
    two_packages(&e).await;
    let body = Some(json!({ "visibility": "public" }));
    assert_eq!(e.api(Method::PATCH, "/v1/packages/owners/acme/packages/api", Some("rlc_rita"), body.clone()).await.status, StatusCode::FORBIDDEN);
    assert_eq!(e.api(Method::PATCH, "/v1/packages/owners/acme/packages/api", Some("rlc_other"), body.clone()).await.status, StatusCode::NOT_FOUND);
    assert_eq!(e.api(Method::PATCH, "/v1/packages/owners/acme/packages/api", Some("rlc_agent"), body.clone()).await.status, StatusCode::FORBIDDEN);
    assert_eq!(e.api(Method::DELETE, "/v1/packages/owners/acme/packages/api", Some("rlc_agent"), None).await.status, StatusCode::FORBIDDEN);
    // An agent writes: it untags.
    assert_eq!(e.api(Method::DELETE, "/v1/packages/owners/acme/packages/api/tags/1.0", Some("rlc_agent"), None).await.status, StatusCode::NO_CONTENT);
    assert_eq!(e.api(Method::DELETE, "/v1/packages/owners/acme/packages/api/tags/1.0", Some("rlc_agent"), None).await.status, StatusCode::NOT_FOUND);
    let a = e.api(Method::PATCH, "/v1/packages/owners/acme/packages/api", Some("rlc_acme"), Some(json!({ "visibility": "secret" }))).await;
    assert_eq!(a.json()["code"], "invalid");
    let p = e.api(Method::GET, "/v1/packages/owners/acme/packages/api", Some("rlc_agent"), None).await.json();
    assert_eq!(p["viewer"], json!({ "can_write": true, "can_manage": false }));
}

#[tokio::test]
async fn a_package_links_its_own_owners_repo_and_can_follow_it() {
    let e = env();
    two_packages(&e).await;
    let repo = e.owners.add_repo(&e.acme, "api", false);
    e.owners.add_repo(&e.other, "theirs", true);
    let patch = |b: serde_json::Value| e.api(Method::PATCH, "/v1/packages/owners/acme/packages/api", Some("rlc_acme"), Some(b));
    assert_eq!(patch(json!({ "follows_repo": true })).await.json()["code"], "not_linked");
    assert_eq!(patch(json!({ "repo": "other/theirs" })).await.json()["code"], "repo_not_owned");
    let p = patch(json!({ "repo": "api", "follows_repo": true })).await.json();
    assert_eq!((p["repo"]["full_name"].as_str(), p["visibility"].as_str()), (Some("acme/api"), Some("private")));
    assert_eq!(e.api(Method::GET, "/v1/packages/owners/acme/packages/api", None, None).await.status, StatusCode::NOT_FOUND);
    // The repo goes public: so does the package, at once.
    e.owners.set_repo_public(&repo, true);
    let p = e.api(Method::GET, "/v1/packages/owners/acme/packages/api", None, None).await.json();
    assert_eq!((p["visibility"].as_str(), p["visibility_set"].as_str()), (Some("public"), Some("private")));
    assert_eq!(e.get("/v2/acme/api/manifests/1.0", None).await.status, StatusCode::OK);
    let linked = e.api(Method::GET, "/v1/packages/repos/acme/api", None, None).await.json();
    assert_eq!(linked.as_array().unwrap().len(), 1);
    // Unlinking leaves it private.
    let p = patch(json!({ "repo": null })).await.json();
    assert_eq!((p["repo"].is_null(), p["follows_repo"].as_bool(), p["visibility"].as_str()), (true, Some(false), Some("private")));

    // A push naming a repo of the owner on the web host links it.
    let tok = e.push_token("rlc_acme", "acme/svc").await;
    e.owners.add_repo(&e.acme, "svc", false);
    let m = e.image_manifest(&tok, "acme/svc", "amd64", &[b"svc"], json!({ "org.opencontainers.image.source": "https://roll.test/acme/svc.git" })).await;
    assert_eq!(e.put_manifest(&tok, "acme/svc", "1", &m).await.status, StatusCode::CREATED);
    let p = e.api(Method::GET, "/v1/packages/owners/acme/packages/svc", Some("rlc_acme"), None).await.json();
    assert_eq!(p["repo"]["full_name"], "acme/svc");
}

#[tokio::test]
async fn versions_tags_and_pulls_have_their_shapes() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let m = e.image_manifest(&tok, "acme/api", "arm64", &[b"layer one", b"layer two"], json!({ "org.opencontainers.image.version": "2.0", "com.example.dropped": "x" })).await;
    let md = e.put_manifest(&tok, "acme/api", "2.0", &m).await.header("docker-content-digest").unwrap();
    assert_eq!(e.put_manifest(&tok, "acme/api", "stable", &m).await.status, StatusCode::CREATED);
    for _ in 0..3 {
        assert_eq!(e.get("/v2/acme/api/manifests/stable", Some(&tok)).await.status, StatusCode::OK);
    }
    packages_control::jobs::flush(&e.pk).unwrap();

    let v = e.api(Method::GET, "/v1/packages/owners/acme/packages/api/versions", Some("rlc_rita"), None).await.json();
    let v0 = &v[0];
    assert_eq!(v0["digest"], md.as_str());
    assert_eq!(v0["kind"], "image");
    assert_eq!(v0["tags"], json!(["2.0", "stable"]));
    assert_eq!(v0["platforms"], json!([{ "os": "linux", "architecture": "arm64" }]));
    assert_eq!(v0["annotations"], json!({ "org.opencontainers.image.version": "2.0", "org.opencontainers.image.description": "an image" }));
    assert_eq!(v0["pushed_by"], json!({ "kind": "person", "name": "acme" }));
    assert_eq!(v0["pulls"], 3);
    let detail = e.api(Method::GET, &format!("/v1/packages/owners/acme/packages/api/versions/{}", md.replace(':', "%3A")), Some("rlc_rita"), None).await.json();
    assert_eq!(detail["layers"].as_array().unwrap().len(), 2);
    assert_eq!(detail["config"]["media_type"], "application/vnd.oci.image.config.v1+json");
    assert_eq!(detail["pull_command"], format!("docker pull registry.test/acme/api@{md}"));
    let p = e.api(Method::GET, "/v1/packages/owners/acme/packages/api", Some("rlc_rita"), None).await.json();
    assert_eq!(p["latest"]["digest"], md.as_str());
    assert_eq!(p["description"], "an image");
    assert_eq!(p["pulls"], 3);
    assert!(p["pull_command"].as_str().unwrap().starts_with("docker pull registry.test/acme/api:"));
    let t = e.api(Method::GET, "/v1/packages/owners/acme/packages/api/tags?limit=1", Some("rlc_rita"), None).await;
    assert_eq!(t.json()[0]["tag"], "2.0");
    assert_eq!(t.header("x-roll-next-after").as_deref(), Some("2.0"));
    let pulls = e.api(Method::GET, "/v1/packages/owners/acme/packages/api/pulls?days=2", Some("rlc_rita"), None).await.json();
    assert_eq!(pulls["days"].as_array().unwrap().len(), 2);
    assert_eq!(pulls["days"][1]["pulls"], 3);
    // Deleting a version: managers.
    let path = format!("/v1/packages/owners/acme/packages/api/versions/{md}");
    assert_eq!(e.api(Method::DELETE, &path, Some("rlc_rita"), None).await.status, StatusCode::FORBIDDEN);
    assert_eq!(e.api(Method::DELETE, &path, Some("rlc_acme"), None).await.status, StatusCode::NO_CONTENT);
    assert_eq!(e.get("/v2/acme/api/manifests/stable", Some(&tok)).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_renamed_owner_redirects() {
    let e = env();
    two_packages(&e).await;
    e.owners.rename("acme", "acme-inc");
    let a = e.api(Method::GET, "/v1/packages/owners/acme/packages/shop%2Fweb", None, None).await;
    assert_eq!(a.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(a.json()["redirect"], "acme-inc");
    assert_eq!(a.header("location").as_deref(), Some("/v1/packages/owners/acme-inc/packages/shop%2Fweb"));
}
