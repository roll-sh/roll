//! The rest of the /v1/code contract (docs/code/http-api.md): the auth matrix, CORS, GitHub
//! without an App, error statuses, writes and binary content, blob caching, `/paths`
//! truncation, stats (merges_daily, languages, contributors), previews through a
//! backend, lookups by number and id, and state surviving a restart.

mod common;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use code_control::model::{Change, Preview, PreviewState, RepoRow};
use code_control::{Caller, PreviewBackend};
use common::{App, app, app_with, open_in};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

const ADMIN: &str = "admin-secret";

/// `acme` (with a token) owns a public and a private repo with one landing each; `other` has its
/// own token. Returns (acme token, other token).
async fn two_owners(a: &App) -> (String, String) {
    let admin = Some(ADMIN);
    let mut tokens = Vec::new();
    for owner in ["acme", "other"] {
        let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": owner, "kind": "org" })), admin).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        let (s, t) = a.req("POST", &format!("/v1/code/owners/{owner}/tokens"), Some(json!({ "name": "ci" })), admin).await;
        assert_eq!(s, StatusCode::CREATED, "{t}");
        assert_eq!(t["owner"], owner);
        assert_eq!(t["name"], "ci");
        tokens.push(t["token"].as_str().unwrap().to_string());
    }
    for (name, visibility) in [("pub", "public"), ("priv", "private")] {
        let (s, v) = a
            .req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": name, "visibility": visibility })), admin)
            .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        assert_eq!(v["visibility"], visibility);
        let (s, v) = a
            .req("POST", &format!("/v1/code/repos/acme/{name}/land"), Some(json!({ "message": "init", "files": { "a.txt": { "content": "a" } } })), admin)
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    (tokens.remove(0), tokens.remove(0))
}

#[tokio::test]
async fn auth_matrix() {
    let a = app(Some(ADMIN));
    let (acme, other) = two_owners(&a).await;
    let land = |n: usize| json!({ "message": format!("w{n}"), "files": { format!("f{n}.txt"): { "content": "x" } } });

    // (caller, read public, read private, write public, write private)
    let ok = StatusCode::OK;
    let cases: [(&str, Option<&str>, [StatusCode; 4]); 6] = [
        ("admin", Some(ADMIN), [ok, ok, ok, ok]),
        ("owner", Some(acme.as_str()), [ok, ok, ok, ok]),
        ("other owner", Some(other.as_str()), [ok, StatusCode::NOT_FOUND, StatusCode::FORBIDDEN, StatusCode::NOT_FOUND]),
        ("anonymous", None, [ok, StatusCode::NOT_FOUND, StatusCode::UNAUTHORIZED, StatusCode::NOT_FOUND]),
        ("unknown roll token", Some("rlc_0000"), [StatusCode::UNAUTHORIZED; 4]),
        ("garbage token", Some("hunter2"), [StatusCode::UNAUTHORIZED; 4]),
    ];
    let mut n = 0;
    for (who, token, [rp, rv, wp, wv]) in cases {
        let (s, _) = a.req("GET", "/v1/code/repos/acme/pub/tree/main", None, token).await;
        assert_eq!(s, rp, "{who} reads public");
        let (s, _) = a.req("GET", "/v1/code/repos/acme/priv/tree/main", None, token).await;
        assert_eq!(s, rv, "{who} reads private");
        n += 1;
        let (s, _) = a.req("POST", "/v1/code/repos/acme/pub/land", Some(land(n)), token).await;
        assert_eq!(s, wp, "{who} writes public");
        n += 1;
        let (s, _) = a.req("POST", "/v1/code/repos/acme/priv/land", Some(land(n)), token).await;
        assert_eq!(s, wv, "{who} writes private");
    }

    // The token also works as the password of HTTP Basic (what git sends).
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("anything:{acme}"));
    let req = Request::get("/v1/code/repos/acme/priv").header("authorization", format!("Basic {basic}")).body(Body::empty()).unwrap();
    assert_eq!(a.send(req).await.status(), StatusCode::OK);

    // Owner-scoped actions.
    let (s, _) = a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "x" })), Some(&other)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = a.req("PATCH", "/v1/code/owners/acme", Some(json!({ "bio": "x" })), Some(&other)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = a.req("PATCH", "/v1/code/owners/acme", Some(json!({ "bio": "ours" })), Some(&acme)).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = a.req("PATCH", "/v1/code/repos/acme/pub", Some(json!({ "description": "x" })), Some(&other)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = a.req("DELETE", "/v1/code/repos/acme/pub", None, Some(&other)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = a.req("POST", "/v1/code/owners", Some(json!({ "name": "mine" })), Some(&acme)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "only the admin creates owners");
    let (s, _) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "theirs" })), Some(&other)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = a.req("GET", "/v1/code/github/installations", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = a.req("GET", "/v1/code/github/installations", None, Some(&acme)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "installations span tenants: admin only");
    let (s, v) = a.req("GET", "/v1/code/github/installations", None, Some(ADMIN)).await;
    assert_eq!((s, v), (StatusCode::OK, json!([])));

    // A private repo's existence and new name stay hidden from callers who can't read it.
    for (token, taken) in [(None, false), (Some(other.as_str()), false), (Some(acme.as_str()), true), (Some(ADMIN), true)] {
        let (s, v) = a.req("GET", "/v1/code/names/acme/priv", None, token).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["available"], !taken, "{token:?}: {v}");
        let (_, owners) = a.req("GET", "/v1/code/owners", None, token).await;
        let count = owners.as_array().unwrap().iter().find(|o| o["name"] == "acme").unwrap()["repos_count"].clone();
        assert_eq!(count, if taken { 2 } else { 1 }, "{token:?}");
    }

    // Changes and work items in a private repo, by id.
    let (_, ch) = a
        .req("POST", "/v1/code/repos/acme/priv/changes", Some(json!({ "title": "t", "message": "t", "files": { "c.txt": { "content": "c" } } })), Some(&acme))
        .await;
    let cid = ch["id"].as_str().unwrap().to_string();
    let (_, w) = a.req("POST", "/v1/code/repos/acme/priv/work", Some(json!({ "title": "w" })), Some(&acme)).await;
    let wid = w["id"].as_str().unwrap().to_string();
    for (token, read, write) in [
        (None, StatusCode::NOT_FOUND, StatusCode::NOT_FOUND),
        (Some(other.as_str()), StatusCode::NOT_FOUND, StatusCode::NOT_FOUND),
        (Some(acme.as_str()), StatusCode::OK, StatusCode::OK),
    ] {
        assert_eq!(a.req("GET", &format!("/v1/code/changes/{cid}"), None, token).await.0, read);
        assert_eq!(a.req("GET", &format!("/v1/code/work/{wid}"), None, token).await.0, read);
        assert_eq!(a.req("POST", &format!("/v1/code/changes/{cid}/checks"), Some(json!({ "name": "t", "status": "running" })), token).await.0, write);
        assert_eq!(a.req("POST", &format!("/v1/code/work/{wid}/release"), Some(json!({})), token).await.0, write);
    }
    // On the public repo another owner can read but not write.
    let (_, ch) = a
        .req("POST", "/v1/code/repos/acme/pub/changes", Some(json!({ "title": "t", "message": "t", "files": { "c.txt": { "content": "c" } } })), Some(&acme))
        .await;
    let pid = ch["id"].as_str().unwrap();
    assert_eq!(a.req("GET", &format!("/v1/code/changes/{pid}"), None, Some(&other)).await.0, StatusCode::OK);
    assert_eq!(a.req("POST", &format!("/v1/code/changes/{pid}/land"), None, Some(&other)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(a.req("POST", &format!("/v1/code/changes/{pid}/close"), None, None).await.0, StatusCode::UNAUTHORIZED);

    // GET /v1/code says who a token is (the dashboard's sign-in), and never fails on a bad one.
    // `reviewer` is who it reviews and comments as.
    for (token, kind, owner, reviewer) in [
        (Some(ADMIN), "admin", Value::Null, json!({ "kind": "user", "name": "admin" })),
        (Some(acme.as_str()), "owner", json!("acme"), json!({ "kind": "user", "name": "acme" })),
        (None, "anonymous", Value::Null, Value::Null),
        (Some("rlc_nope"), "invalid", Value::Null, Value::Null),
    ] {
        let (s, v) = a.req("GET", "/v1/code", None, token).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["auth"]["required"], true);
        let mut caller = json!({ "kind": kind, "owner": owner, "reviewer": reviewer });
        // An owner's token also says its reach into orgs' owners (none here).
        if kind == "owner" {
            caller["orgs"] = json!({});
        }
        assert_eq!(v["auth"]["caller"], caller, "{token:?}");
    }

    // The default branch can move to another branch; landings and HEAD follow it.
    let (s, v) = a.req("POST", "/v1/code/repos/acme/pub/land", Some(json!({ "ref": "trunk", "message": "t", "files": { "t.txt": { "content": "t" } } })), Some(&acme)).await;
    assert_eq!((s, v["ref"].as_str()), (StatusCode::OK, Some("trunk")));
    let (_, r) = a.req("PATCH", "/v1/code/repos/acme/pub", Some(json!({ "default_branch": "refs/heads/trunk" })), Some(&acme)).await;
    assert_eq!(r["default_branch"], "trunk");
    let (_, v) = a.req("POST", "/v1/code/repos/acme/pub/land", Some(json!({ "message": "on trunk", "files": { "u.txt": { "content": "u" } } })), Some(&acme)).await;
    assert_eq!(v["ref"], "trunk");
    let (_, r) = a.req("GET", "/v1/code/repos/acme/pub", None, Some(&acme)).await;
    assert_eq!(r["head"], v["changeset"]);

    // Listings hide what the caller can't read.
    let (_, list) = a.req("GET", "/v1/code/repos", None, Some(&other)).await;
    assert_eq!(list.as_array().unwrap().iter().map(|r| r["full_name"].as_str().unwrap()).collect::<Vec<_>>(), ["acme/pub"]);
    let (_, list) = a.req("GET", "/v1/code/repos", None, Some(&acme)).await;
    assert_eq!(list.as_array().unwrap().len(), 2);
    let (s, _) = a.req("GET", "/v1/code/repos?owner=nobody", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn open_mode_makes_everyone_admin() {
    let a = app(None);
    assert_eq!(a.code.caller(None).unwrap(), Caller::Admin);
    assert_eq!(a.code.caller(Some("anything")).unwrap(), Caller::Admin);
    let info = a.ok("GET", "/v1/code", None).await;
    assert_eq!(info["auth"], json!({ "required": false, "operator": false, "caller": { "kind": "admin", "owner": null, "reviewer": { "kind": "user", "name": "admin" } } }));
    a.repo("acme", "x").await;
    a.ok("PATCH", "/v1/code/repos/acme/x", Some(json!({ "visibility": "private" }))).await;
    a.ok("GET", "/v1/code/repos/acme/x", None).await;
    let owners = a.ok("GET", "/v1/code/owners", None).await;
    assert_eq!(owners[0]["name"], "acme");
    assert_eq!(owners[0]["repos_count"], 1);
    // Without a GitHub App: GitHub isn't configured, and connecting a GitHub repo is refused.
    assert_eq!(a.ok("GET", "/v1/code/github", None).await, json!({ "configured": false, "app_slug": null, "install_url": null, "user_auth": false }));
    let (s, v) = a
        .req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "gh", "source": { "github": { "installation_id": 1, "owner": "o", "repo": "r" } } })), None)
        .await;
    assert!(s.is_client_error() && v["error"].is_string(), "{s} {v}");
}

#[tokio::test]
async fn errors_are_json_with_the_right_status() {
    let a = app(None);
    a.repo("acme", "x").await;
    let p = "/v1/code/repos/acme/x";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "a.txt": { "content": "a" } } }))).await;

    let bad_json = Request::post(format!("{p}/land")).header("content-type", "application/json").body(Body::from("{nope")).unwrap();
    let r = a.send(bad_json).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let v: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert!(v["error"].as_str().unwrap().contains("invalid JSON"), "{v}");

    let cases: Vec<(&str, String, Option<Value>, StatusCode)> = vec![
        ("GET", "/v1/code/owners/nobody".into(), None, StatusCode::NOT_FOUND),
        ("GET", "/v1/code/repos/acme/nope".into(), None, StatusCode::NOT_FOUND),
        ("GET", format!("{p}/tree/nope"), None, StatusCode::NOT_FOUND),
        ("GET", format!("{p}/blob/main/missing.txt"), None, StatusCode::NOT_FOUND),
        ("GET", format!("{p}/changesets/cs_ffffffff"), None, StatusCode::NOT_FOUND),
        ("GET", format!("{p}/compare/main"), None, StatusCode::BAD_REQUEST),
        ("GET", format!("{p}/compare/main...nope"), None, StatusCode::NOT_FOUND),
        ("GET", format!("{p}/readme/main"), None, StatusCode::NOT_FOUND),
        ("GET", format!("{p}/changes?state=bogus"), None, StatusCode::BAD_REQUEST),
        ("GET", format!("{p}/work?state=bogus"), None, StatusCode::BAD_REQUEST),
        ("GET", format!("{p}/changes/99"), None, StatusCode::NOT_FOUND),
        ("GET", format!("{p}/changes/abc"), None, StatusCode::NOT_FOUND),
        ("GET", format!("{p}/work/99"), None, StatusCode::NOT_FOUND),
        ("GET", "/v1/code/work/wi_missing".into(), None, StatusCode::NOT_FOUND),
        ("POST", format!("{p}/land"), Some(json!({ "files": { "a.txt": { "content": "b" } } })), StatusCode::BAD_REQUEST),
        ("POST", format!("{p}/land"), Some(json!({ "message": "m", "files": {} })), StatusCode::BAD_REQUEST),
        ("POST", format!("{p}/land"), Some(json!({ "message": "m" })), StatusCode::BAD_REQUEST),
        ("POST", format!("{p}/land"), Some(json!({ "message": "m", "files": { "../etc/passwd": { "content": "x" } } })), StatusCode::BAD_REQUEST),
        ("POST", format!("{p}/land"), Some(json!({ "message": "m", "files": { ".git/config": { "content": "x" } } })), StatusCode::BAD_REQUEST),
        ("POST", format!("{p}/land"), Some(json!({ "message": "m", "files": { "b": { "content_b64": "%%%" } } })), StatusCode::BAD_REQUEST),
        ("POST", format!("{p}/land"), Some(json!({ "message": "m", "files": { "b": { "content": "x", "content_b64": "eA==" } } })), StatusCode::BAD_REQUEST),
        ("POST", format!("{p}/land"), Some(json!({ "base": "nope", "message": "m", "files": { "b": { "content": "x" } } })), StatusCode::NOT_FOUND),
        ("POST", format!("{p}/land"), Some(json!({ "changeset": "cs_ffffffff" })), StatusCode::NOT_FOUND),
        ("POST", format!("{p}/changes"), Some(json!({ "body": "no title", "changeset": "main" })), StatusCode::BAD_REQUEST),
        ("POST", format!("{p}/changes"), Some(json!({ "title": "t", "work_item": "wi_missing", "message": "m", "files": { "b": { "content": "x" } } })), StatusCode::NOT_FOUND),
        ("POST", format!("{p}/work"), Some(json!({ "body": "no title" })), StatusCode::BAD_REQUEST),
        ("POST", format!("{p}/work"), Some(json!({ "title": "t", "labels": "notalist" })), StatusCode::BAD_REQUEST),
        ("POST", format!("{p}/work/claim"), Some(json!({})), StatusCode::BAD_REQUEST),
        ("POST", "/v1/code/owners".into(), Some(json!({ "name": "x", "kind": "robot" })), StatusCode::BAD_REQUEST),
        ("POST", "/v1/code/repos".into(), Some(json!({ "owner": "nobody", "name": "x" })), StatusCode::NOT_FOUND),
        ("POST", "/v1/code/repos".into(), Some(json!({ "owner": "acme", "name": "y", "default_branch": "a..b" })), StatusCode::BAD_REQUEST),
        ("PATCH", p.to_string(), Some(json!({ "visibility": "secret" })), StatusCode::BAD_REQUEST),
        ("PATCH", p.to_string(), Some(json!({ "land_policy": "yolo" })), StatusCode::BAD_REQUEST),
    ];
    for (method, path, body, want) in cases {
        let (s, v) = a.req(method, &path, body.clone(), None).await;
        assert_eq!(s, want, "{method} {path} {body:?}: {v}");
        assert!(v["error"].is_string(), "{method} {path}: errors carry a message: {v}");
    }

    // Change and work state rules.
    let ch = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "t", "message": "m", "files": { "c": { "content": "c" } } }))).await;
    let id = ch["id"].as_str().unwrap();
    let (s, _) = a.req("POST", &format!("/v1/code/changes/{id}/checks"), Some(json!({ "name": "t", "status": "great" })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = a.req("POST", &format!("/v1/code/changes/{id}/checks"), Some(json!({ "status": "success" })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = a.req("POST", &format!("/v1/code/changes/{id}/checks"), Some(json!({ "name": "x".repeat(101), "status": "success" })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = a.req("POST", &format!("/v1/code/changes/{id}/preview"), None, None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "no preview backend on this server");
    a.ok("POST", &format!("/v1/code/changes/{id}/close"), None).await;
    let (s, _) = a.req("POST", &format!("/v1/code/changes/{id}/revise"), Some(json!({ "message": "m", "files": { "c": { "content": "d" } } })), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = a.req("POST", &format!("/v1/code/changes/{id}/land"), None, None).await;
    assert_eq!(s, StatusCode::CONFLICT);

    let w = a.ok("POST", &format!("{p}/work"), Some(json!({ "title": "w" }))).await;
    let wid = w["id"].as_str().unwrap();
    let (s, _) = a.req("POST", &format!("/v1/code/work/{wid}/heartbeat"), Some(json!({ "agent": "a" })), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "an unclaimed item has no lease to renew");
    let (s, _) = a.req("PATCH", &format!("/v1/code/work/{wid}"), Some(json!({ "state": "claimed" })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = a.req("PATCH", &format!("/v1/code/work/{wid}"), Some(json!({ "state": "nope" })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = a.req("PATCH", &format!("/v1/code/work/{wid}"), Some(json!({ "title": "  " })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = a.req("PATCH", &format!("/v1/code/work/{wid}"), Some(json!({ "priority": -1 })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn writes_binary_content_deletes_and_blob_caching() {
    let a = app(None);
    a.repo("acme", "x").await;
    let p = "/v1/code/repos/acme/x";
    let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0, 1, 2, 255, 0];
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let v = a
        .ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "author": { "name": "Ada", "email": "ada@x.dev" }, "files": {
            "logo.png": { "content_b64": b64 },
            "bin/run": { "content": "#!/bin/sh\n", "mode": "100755" },
            "link": { "content": "bin/run", "mode": "120000" },
            "old.txt": { "content": "old" },
        } })))
        .await;
    let first = v["changeset"].as_str().unwrap().to_string();

    // Files past axum's 2 MB default body limit go through (the API takes up to 32 MiB a file).
    let big: Vec<u8> = (0..3 << 20).map(|i: u32| (i % 251) as u8).collect();
    let (s, v) = a
        .req("POST", &format!("{p}/changesets"), Some(json!({ "base": first, "message": "big", "files": { "big.bin": { "content_b64": base64::engine::general_purpose::STANDARD.encode(&big) } } })), None)
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");

    // A changeset written without landing: the ref doesn't move until it lands.
    let (s, cs) = a
        .req("POST", &format!("{p}/changesets"), Some(json!({ "base": first, "message": "rm old", "files": { "old.txt": { "delete": true }, "new.txt": { "content": "new" } } })), None)
        .await;
    assert_eq!(s, StatusCode::CREATED, "{cs}");
    let cs_id = cs["id"].as_str().unwrap().to_string();
    assert_eq!(cs["parents"], json!([first]));
    assert_eq!(cs["author"]["name"], "roll", "no author given: roll");
    let changes: Vec<(&str, &str)> = cs["files"].as_array().unwrap().iter().map(|f| (f["path"].as_str().unwrap(), f["change"].as_str().unwrap())).collect();
    assert_eq!(changes, [("new.txt", "added"), ("old.txt", "deleted")]);
    assert_eq!(a.ok("GET", p, None).await["head"], first);
    let t = a.ok("GET", &format!("{p}/tree/{cs_id}"), None).await;
    assert!(t["entries"].as_array().unwrap().iter().any(|e| e["name"] == "new.txt"));
    let v = a.ok("POST", &format!("{p}/land"), Some(json!({ "changeset": cs_id }))).await;
    assert_eq!(v["status"], "landed");
    assert_eq!(v["fast_forward"], true);
    assert_eq!(a.ok("GET", p, None).await["head"], cs_id);

    // Raw bytes, content types, kinds and modes.
    let r = a.send(Request::get(format!("{p}/blob/main/logo.png")).body(Body::empty()).unwrap()).await;
    assert_eq!(r.headers()["content-type"], "image/png");
    assert_eq!(r.headers()["cache-control"], "no-cache", "a branch moves");
    assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    let etag = r.headers()["etag"].to_str().unwrap().to_string();
    assert_eq!(etag.len(), 40);
    assert_eq!(axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap().to_vec(), png);
    // A HEAD says what the file is without its bytes: its size, its type, its changeset.
    let r = a.send(Request::head(format!("{p}/blob/main/logo.png")).body(Body::empty()).unwrap()).await;
    assert_eq!((r.status(), r.headers()["content-length"].to_str().unwrap()), (StatusCode::OK, png.len().to_string().as_str()));
    assert_eq!((r.headers()["content-type"].to_str().unwrap(), r.headers()["x-roll-changeset"].to_str().unwrap()), ("image/png", cs_id.as_str()));
    assert!(axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap().is_empty());
    assert_eq!(a.send(Request::head(format!("{p}/blob/main/nope.txt")).body(Body::empty()).unwrap()).await.status(), StatusCode::NOT_FOUND);
    let r = a.send(Request::get(format!("{p}/blob/{cs_id}/logo.png")).body(Body::empty()).unwrap()).await;
    // A full changeset id never moves, but a repo can close: a CDN asks again after a minute.
    assert_eq!(r.headers()["cache-control"], "public, max-age=31536000, s-maxage=60, proxy-revalidate, immutable");
    assert_eq!(r.headers()["etag"].to_str().unwrap(), etag);
    let tree = a.ok("GET", &format!("{p}/tree/main/"), None).await;
    let kinds: Vec<(&str, &str, &str)> =
        tree["entries"].as_array().unwrap().iter().map(|e| (e["name"].as_str().unwrap(), e["kind"].as_str().unwrap(), e["mode"].as_str().unwrap())).collect();
    assert_eq!(kinds, [("bin", "dir", "040000"), ("link", "symlink", "120000"), ("logo.png", "file", "100644"), ("new.txt", "file", "100644")]);
    let png_entry = tree["entries"].as_array().unwrap().iter().find(|e| e["name"] == "logo.png").unwrap();
    assert_eq!(png_entry["size"], png.len());
    let bin = a.ok("GET", &format!("{p}/tree/main/bin"), None).await;
    assert_eq!(bin["entries"][0]["mode"], "100755");
    let (s, _) = a.req("GET", &format!("{p}/blob/main/old.txt"), None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let diff = a.ok("GET", &format!("{p}/changesets/{first}"), None).await;
    let logo = diff["files"].as_array().unwrap().iter().find(|f| f["path"] == "logo.png").unwrap();
    assert_eq!(logo["binary"], true);
    assert_eq!(logo["patch"], Value::Null);
    assert_eq!(diff["author"]["name"], "Ada");
    assert_eq!(diff["author"]["email"], "ada@x.dev");
    assert!(diff["committer"]["time"].is_i64());
    assert_eq!(diff["git_commit"].as_str().unwrap().len(), 40);
    // Any unique prefix and the git commit id resolve to the same changeset.
    let git = diff["git_commit"].as_str().unwrap();
    assert_eq!(a.ok("GET", &format!("{p}/changesets/{git}"), None).await["id"], first);
    assert_eq!(a.ok("GET", &format!("{p}/changesets/{}", &first[3..13]), None).await["id"], first);
}

#[tokio::test]
async fn paths_are_capped() {
    let a = app_with(|c| c.max_paths = 3);
    a.repo("acme", "big").await;
    a.repo("acme", "fits").await;
    let files = |n: usize| (0..n).map(|i| (format!("d{}/f{i}.txt", i % 2), json!({ "content": "x" }))).collect::<serde_json::Map<_, _>>();
    a.ok("POST", "/v1/code/repos/acme/big/land", Some(json!({ "message": "m", "files": files(5) }))).await;
    a.ok("POST", "/v1/code/repos/acme/fits/land", Some(json!({ "message": "m", "files": files(3) }))).await;
    let v = a.ok("GET", "/v1/code/repos/acme/big/paths/main", None).await;
    assert_eq!(v["paths"].as_array().unwrap().len(), 3);
    assert_eq!(v["truncated"], true);
    assert!(v["changeset"].as_str().unwrap().starts_with("cs_"));
    let v = a.ok("GET", "/v1/code/repos/acme/fits/paths/main", None).await;
    assert_eq!(v["paths"], json!(["d0/f0.txt", "d0/f2.txt", "d1/f1.txt"]));
    assert_eq!(v["truncated"], false, "exactly the cap isn't truncated");
    let (s, _) = a.req("GET", "/v1/code/repos/acme/fits/paths/nope", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // A folder too big to look up its entries' last changes says so, rather than leaving them blank.
    let wide = (0..201).map(|i| (format!("w/f{i}.txt"), json!({ "content": "x" }))).collect::<serde_json::Map<_, _>>();
    a.ok("POST", "/v1/code/repos/acme/fits/land", Some(json!({ "message": "wide", "files": wide }))).await;
    let v = a.ok("GET", "/v1/code/repos/acme/fits/tree/main/w", None).await;
    assert_eq!((v["entries"][0]["last_change"].clone(), v["last_change_limit"].clone()), (json!(null), json!("entries")));
    let v = a.ok("GET", "/v1/code/repos/acme/fits/tree/main/d0", None).await;
    assert_eq!(v["last_change_limit"], json!(null), "every entry found");
    // A compare past its 1,000 files says so, in the JSON and at the end of the text diff.
    let before = a.ok("GET", "/v1/code/repos/acme/fits", None).await["head"].as_str().unwrap().to_string();
    let many = (0..1001).map(|i| (format!("m/f{i}.txt"), json!({ "content": format!("{i}\n") }))).collect::<serde_json::Map<_, _>>();
    a.ok("POST", "/v1/code/repos/acme/fits/land", Some(json!({ "message": "many", "files": many }))).await;
    let v = a.ok("GET", &format!("/v1/code/repos/acme/fits/compare/{before}...main"), None).await;
    assert_eq!((v["files"].as_array().unwrap().len(), v["files_total"].clone(), v["files_truncated"].clone()), (1000, json!(1001), json!(true)));
    let (_, text) = a.raw("GET", &format!("/v1/code/repos/acme/fits/compare/{before}...main?format=diff"), None, None).await;
    assert!(String::from_utf8(text).unwrap().ends_with("# roll: 1 more changed files aren't in this diff (a compare holds the first 1000)\n"));
}

#[tokio::test]
async fn stats_languages_and_contributors() {
    let a = app(None);
    a.repo("acme", "x").await;
    let p = "/v1/code/repos/acme/x";
    let empty = a.ok("GET", p, None).await;
    assert_eq!(empty["stats"]["merges_today"], 0);
    assert_eq!(empty["stats"]["merges_daily"], json!(vec![0; 30]));
    assert_eq!(empty["languages"], json!({}));
    assert_eq!(empty["readme"], Value::Null);
    assert_eq!(empty["generation"], 0);

    let lands = [
        ("Ada", "ada@x.dev", "src/a.rs", "fn a() {}\n"),
        ("Bob", "bob@x.dev", "web/b.ts", "export {}\n"),
        ("Ada Lovelace", "ADA@x.dev", "src/c.rs", "fn c() {}\n"),
        ("Cy", "cy@x.dev", "vendor/v.rs", "fn vendored() {}\n"),
        ("Cy", "cy@x.dev", "Cargo.lock", "# lock\n"),
    ];
    for (name, email, path, content) in lands {
        a.ok("POST", &format!("{p}/land"), Some(json!({ "message": path, "author": { "name": name, "email": email }, "files": { path: { "content": content } } }))).await;
    }
    let r = a.ok("GET", p, None).await;
    let daily = r["stats"]["merges_daily"].as_array().unwrap();
    assert_eq!(daily.len(), 30);
    assert_eq!(daily[29], 5, "today is last");
    assert!(daily[..29].iter().all(|d| d == 0));
    assert_eq!(r["stats"]["merges_today"], 5);
    assert_eq!(r["stats"]["contributors"], 3, "emails count once, case-insensitively");
    assert_eq!(r["languages"], json!({ "Rust": 20, "TypeScript": 10 }), "vendored and lock files don't count");
    assert_eq!(r["stats"]["open_changes"], 0);
    assert_eq!(r["stats"]["open_work"], 0);
    assert!(r["stats"]["merges_per_s"].as_f64().unwrap() >= 0.0);
    assert_eq!(r["stats"]["queue_depth"], 0);
    a.ok("POST", &format!("{p}/work"), Some(json!({ "title": "w" }))).await;
    a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "c", "message": "c", "files": { "z": { "content": "z" } } }))).await;
    let r = a.ok("GET", p, None).await;
    assert_eq!(r["stats"]["open_work"], 1);
    assert_eq!(r["stats"]["open_changes"], 1);
    assert_eq!(r["generation"], 4);

    // A new head answers with the last counts at once and recounts in the background, joining the
    // new changesets' authors onto the last count's.
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "d", "author": { "name": "Dee", "email": "dee@x.dev" }, "files": { "src/d.rs": { "content": "fn d() {}\n" } } }))).await;
    let mut seen = Value::Null;
    for _ in 0..100 {
        let r = a.ok("GET", p, None).await;
        if r["stats"]["contributors"] == 4 {
            seen = r;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(seen["stats"]["contributors"], 4, "Dee joins Ada, Bob and Cy");
    assert_eq!(seen["languages"], json!({ "Rust": 30, "TypeScript": 10 }));
}

/// A preview backend that hands out a URL and records deletes.
#[derive(Default)]
struct FakePreviews {
    deleted: parking_lot::Mutex<Vec<String>>,
    dirs: parking_lot::Mutex<Vec<bool>>,
    paths: parking_lot::Mutex<Vec<std::path::PathBuf>>,
}

#[async_trait]
impl PreviewBackend for FakePreviews {
    async fn create(&self, _repo: &RepoRow, change: &Change, dir: &Path) -> anyhow::Result<Preview> {
        self.dirs.lock().push(dir.join("c.txt").exists());
        self.paths.lock().push(dir.to_path_buf());
        Ok(Preview { state: PreviewState::Sleeping, url: Some(format!("http://{}.preview.test", change.id)), postgres: None, redis: None, error: None, created_at: 1, environment: None })
    }
    async fn delete(&self, _repo: &RepoRow, change: &Change) -> anyhow::Result<()> {
        self.deleted.lock().push(change.id.clone());
        Ok(())
    }
}

/// Previews read their tree from the repo's pooled work trees (moved by diff between changes),
/// not a full copy per change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previews_use_pooled_work_trees() {
    let a = app(None);
    let previews = Arc::new(FakePreviews::default());
    a.code.set_preview_backend(previews.clone());
    a.repo("acme", "pv").await;
    let p = "/v1/code/repos/acme/pv";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "a.txt": { "content": "a" } } }))).await;
    let mut ids = Vec::new();
    for n in 0..2 {
        let ch = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "c", "message": "c", "files": { "c.txt": { "content": format!("{n}") } } }))).await;
        ids.push(ch["id"].as_str().unwrap().to_string());
    }
    let before = a.code.checkout_counts();
    for id in &ids {
        a.ok("POST", &format!("/v1/code/changes/{id}/preview"), None).await;
    }
    let paths = previews.paths.lock().clone();
    assert_eq!(paths.len(), 2);
    let pool = a.dir.path().join("code").join("worktrees");
    assert!(paths.iter().all(|d| d.starts_with(&pool)), "{paths:?}");
    assert_eq!(paths[0], paths[1], "the same tree, moved to the second change");
    assert!(previews.dirs.lock().iter().all(|x| *x), "each saw its change's files");
    let after = a.code.checkout_counts();
    assert!(after.0 > before.0, "the second preview moved the tree by diff: {before:?} -> {after:?}");
    assert!(!a.dir.path().join("code").join("previews").exists(), "no per-change copies");
}

/// Deleting a repo removes its changes' previews (containers and data branches), which nothing
/// else would ever stop.
#[tokio::test]
async fn deleting_a_repo_removes_its_previews() {
    let a = app(None);
    let previews = Arc::new(FakePreviews::default());
    a.code.set_preview_backend(previews.clone());
    a.repo("acme", "gone").await;
    let p = "/v1/code/repos/acme/gone";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "a.txt": { "content": "a" } } }))).await;
    let mut ids = Vec::new();
    for n in 0..2 {
        let ch = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "c", "message": "c", "files": { format!("c{n}.txt"): { "content": "c" } } }))).await;
        ids.push(ch["id"].as_str().unwrap().to_string());
    }
    a.ok("POST", &format!("/v1/code/changes/{}/preview", ids[0]), None).await;
    let (s, _) = a.req("DELETE", p, None, None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(previews.deleted.lock().as_slice(), std::slice::from_ref(&ids[0]), "only the change with a preview");
}

#[tokio::test]
async fn change_authors() {
    let a = app(Some(ADMIN));
    let (acme, _) = two_owners(&a).await;
    let p = "/v1/code/repos/acme/pub";
    let files = json!({ "x.txt": { "content": "x" } });
    let by = |author: Option<Value>| {
        let mut b = json!({ "title": "t", "message": "m", "files": files });
        if let Some(au) = author {
            b["author"] = au;
        }
        b
    };
    let (_, c) = a.req("POST", &format!("{p}/changes"), Some(by(None)), Some(ADMIN)).await;
    assert_eq!(c["author"], "roll", "an admin write without an author is roll's, not \"admin\"");
    let (_, c) = a.req("POST", &format!("{p}/changes"), Some(by(None)), Some(&acme)).await;
    assert_eq!(c["author"], "acme", "an owner token writes as the owner");
    let (_, c) = a.req("POST", &format!("{p}/changes"), Some(by(Some(json!("Grace")))), Some(ADMIN)).await;
    assert_eq!(c["author"], "Grace");
    let (_, c) = a.req("POST", &format!("{p}/changes"), Some(by(Some(json!({ "name": "Ada", "email": "ada@x.dev" })))), Some(&acme)).await;
    assert_eq!(c["author"], "Ada");
    let cs = c["head"].as_str().unwrap();
    let info = a.req("GET", &format!("{p}/changesets/{cs}"), None, Some(&acme)).await.1;
    assert_eq!(info["author"]["email"], "ada@x.dev");
    // A change from an existing changeset is by that changeset's author.
    let (_, c2) = a.req("POST", &format!("{p}/changes"), Some(json!({ "title": "again", "changeset": cs })), Some(ADMIN)).await;
    assert_eq!(c2["author"], "Ada");
}

#[tokio::test]
async fn lookups_by_number_and_id() {
    let a = app(None);
    a.repo("acme", "x").await;
    a.repo("acme", "y").await;
    let p = "/v1/code/repos/acme/x";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "a": { "content": "a" } } }))).await;
    let w = a.ok("POST", &format!("{p}/work"), Some(json!({ "title": "w" }))).await;
    let c = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "c", "message": "c", "files": { "b": { "content": "b" } } }))).await;
    assert_eq!((w["number"].as_u64(), c["number"].as_u64()), (Some(1), Some(2)), "one counter per repo");
    let (wid, cid) = (w["id"].as_str().unwrap(), c["id"].as_str().unwrap());
    assert_eq!(a.ok("GET", &format!("{p}/changes/2"), None).await["id"], cid);
    assert_eq!(a.ok("GET", &format!("{p}/changes/%232"), None).await["id"], cid);
    assert_eq!(a.ok("GET", &format!("{p}/changes/{cid}"), None).await["id"], cid);
    assert_eq!(a.ok("GET", &format!("{p}/work/1"), None).await["id"], wid);
    assert_eq!(a.ok("GET", &format!("{p}/work/{wid}"), None).await["id"], wid);
    // Numbers belong to their repo: another repo's ids and numbers don't resolve here.
    assert_eq!(a.req("GET", &format!("/v1/code/repos/acme/y/changes/{cid}"), None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.req("GET", &format!("/v1/code/repos/acme/y/work/{wid}"), None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.req("GET", "/v1/code/repos/acme/y/changes/2", None, None).await.0, StatusCode::NOT_FOUND);
    // A change number isn't a work item number.
    assert_eq!(a.req("GET", &format!("{p}/work/2"), None, None).await.0, StatusCode::NOT_FOUND);

    // Release hands the item back; release by another agent is refused.
    let claimed = a.ok("POST", &format!("{p}/work/claim"), Some(json!({ "agent": "a1" }))).await;
    assert_eq!(claimed["id"], wid);
    assert!(claimed["lease_until"].as_i64().unwrap() > 0);
    let (s, _) = a.req("POST", &format!("/v1/code/work/{wid}/release"), Some(json!({ "agent": "a2" })), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = a.req("POST", &format!("/v1/code/work/{wid}/complete"), Some(json!({ "agent": "a2" })), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let r = a.ok("POST", &format!("/v1/code/work/{wid}/release"), Some(json!({ "agent": "a1" }))).await;
    assert_eq!(r["state"], "open");
    assert_eq!(r["claimed_by"], Value::Null);
    assert_eq!(r["lease_until"], Value::Null);
    // Labels: trimmed, de-duplicated case-insensitively.
    let l = a.ok("PATCH", &format!("/v1/code/work/{wid}"), Some(json!({ "labels": [" ui ", "UI", "api", ""], "priority": 0, "body": "details" }))).await;
    assert_eq!(l["labels"], json!(["ui", "api"]));
    assert_eq!(l["priority"], 0);
    assert_eq!(l["body"], "details");
    let list = a.ok("GET", &format!("{p}/work?state=open"), None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let list = a.ok("GET", &format!("{p}/changes?state=open"), None).await;
    assert_eq!(list[0]["repo"], "acme/x");
}

#[tokio::test]
async fn state_survives_a_restart() {
    let (cid, wid, head);
    let dir = {
        let a = app(None);
        a.repo("acme", "x").await;
        let p = "/v1/code/repos/acme/x";
        head = a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "a": { "content": "a" } } }))).await["changeset"].clone();
        wid = a.ok("POST", &format!("{p}/work"), Some(json!({ "title": "w" }))).await["id"].clone();
        let c = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "c", "message": "c", "files": { "b": { "content": "b" } } }))).await;
        cid = c["id"].clone();
        a.ok("POST", &format!("/v1/code/changes/{}/checks", cid.as_str().unwrap()), Some(json!({ "name": "t", "status": "success" }))).await;
        a.ok("PATCH", p, Some(json!({ "name": "renamed", "description": "kept" }))).await;
        assert_eq!(a.ok("GET", "/v1/code/repos/acme/renamed", None).await["languages"], json!({}));
        let App { code, router, dir } = a;
        drop((code, router));
        dir
    };
    let code = open_in(dir.path(), |_| {});
    // A node that just started answers from the summary the last one saved, without recounting.
    code.db.sql().execute("UPDATE repo_summaries SET languages = '{\"Saved\":1}'", ()).unwrap();
    let a = App { router: code_control::api::router(code.clone()), code, dir };
    let r = a.ok("GET", "/v1/code/repos/acme/renamed", None).await;
    assert_eq!(r["head"], head);
    assert_eq!(r["languages"], json!({ "Saved": 1 }));
    assert_eq!(r["description"], "kept");
    let r = a.send(Request::get("/v1/code/repos/acme/x/tree/main").body(Body::empty()).unwrap()).await;
    assert_eq!(r.status(), StatusCode::MOVED_PERMANENTLY, "redirects persist");
    assert_eq!(r.headers()["location"], "/v1/code/repos/acme/renamed");
    let c = a.ok("GET", &format!("/v1/code/changes/{}", cid.as_str().unwrap()), None).await;
    assert_eq!(c["checks"][0]["status"], "success");
    assert_eq!(a.ok("GET", &format!("/v1/code/work/{}", wid.as_str().unwrap()), None).await["title"], "w");
    let raw = a.raw("GET", "/v1/code/repos/acme/renamed/blob/main/a", None, None).await;
    assert_eq!(raw.1, b"a");
    // The counter continues.
    let w = a.ok("POST", "/v1/code/repos/acme/renamed/work", Some(json!({ "title": "w2" }))).await;
    assert_eq!(w["number"], 3);
}

/// A revision downloads as one archive (GitHub's "Download ZIP" and source archives): every file
/// under `<repo>-<rev>/`, an executable's mode and a symlink kept, in a zip and a tar.gz alike.
/// Generated release notes (GitHub's): the pull requests landed since the previous release, newest
/// first, then what landed without one, and the range; nothing before the previous tag.
#[tokio::test]
async fn release_notes_list_what_landed_since_the_last_release() {
    let a = app(Some("root"));
    let root = Some("root");
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), root).await;
    a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "x", "visibility": "public" })), root).await;
    let p = "/v1/code/repos/acme/x";
    a.req("POST", &format!("{p}/land"), Some(json!({ "message": "before v1", "files": { "a.txt": { "content": "1" } } })), root).await;
    let v1 = a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v1" })), root).await.1;
    // A hotfix released from a branch off v1: newer, but not in main's history.
    let fix = a.req("POST", &format!("{p}/changesets"), Some(json!({ "base": v1["changeset"], "message": "hotfix", "files": { "h.txt": { "content": "h" } } })), root).await.1;
    let (s, v) = a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v1.0.1", "target": fix["id"] })), root).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    for (title, file) in [("Add b", "b.txt"), ("Add c", "c.txt")] {
        let (s, c) = a.req("POST", &format!("{p}/changes"), Some(json!({ "title": title, "message": title, "files": { file: { "content": "x" } } })), root).await;
        assert_eq!(s, StatusCode::CREATED, "{c}");
        let (s, v) = a.req("POST", &format!("/v1/code/changes/{}/land", c["id"].as_str().unwrap()), None, root).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    a.req("POST", &format!("{p}/land"), Some(json!({ "message": "direct fix\n\nmore words", "files": { "d.txt": { "content": "d" } } })), root).await;
    let (s, notes) = a.req("POST", &format!("{p}/releases/notes"), Some(json!({ "tag": "v2" })), root).await;
    assert_eq!(s, StatusCode::OK, "{notes}");
    let body = notes["body"].as_str().unwrap();
    assert_eq!(notes["name"], "v2");
    let (c, b) = (body.find("- Add c by @").unwrap(), body.find("- Add b by @").unwrap());
    assert!(c < b && body.contains("in #2") && body.contains("in #1"), "newest first: {body}");
    assert!(body.contains("## Landed without a pull request") && body.contains("- direct fix ("), "{body}");
    assert!(!body.contains("before v1") && body.contains("**Full changelog**: v1...v2"), "the nearest release in its history: {body}");
    assert!(!body.contains("Only the newest") && !body.contains("hotfix"), "{body}");
    let (s, v) = a.req("POST", &format!("{p}/releases/notes"), Some(json!({ "tag": "v2", "previous": "v1.0.1" })), root).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("not_an_ancestor")), "{v}");
    // A previous tag that isn't one is a 404; a reader can't ask.
    assert_eq!(a.req("POST", &format!("{p}/releases/notes"), Some(json!({ "tag": "v2", "previous": "v0" })), root).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.req("POST", &format!("{p}/releases/notes"), Some(json!({ "tag": "v2" })), None).await.0, StatusCode::UNAUTHORIZED);
    // Each release read says the one before it as its notes take it: v2 follows v1 (not the newer
    // hotfix, off its history), the hotfix follows v1, and v1 none; on its own and in the list.
    a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v2" })), root).await;
    for (tag, previous) in [("v2", json!("v1")), ("v1.0.1", json!("v1")), ("v1", json!(null))] {
        assert_eq!(a.req("GET", &format!("{p}/releases/tags/{tag}"), None, None).await.1["previous"], previous, "{tag}");
    }
    // A second release of v2's changeset follows v2; v2 still follows v1 (not the later one).
    a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "stable", "target": "v2" })), root).await;
    let list = a.req("GET", &format!("{p}/releases"), None, None).await.1;
    let pairs: Vec<(&str, Value)> = list.as_array().unwrap().iter().map(|r| (r["tag"].as_str().unwrap(), r["previous"].clone())).collect();
    assert_eq!(pairs, [("stable", json!("v2")), ("v2", json!("v1")), ("v1.0.1", json!("v1")), ("v1", json!(null))]);
    // A release published later at v1's changeset doesn't become v2's previous (it came after v2).
    a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v1-lts", "target": "v1" })), root).await;
    assert_eq!(a.req("GET", &format!("{p}/releases/tags/v2"), None, None).await.1["previous"], json!("v1"));
}

/// A release file in parts (each its own request, under a proxy's body limit): parts in any order,
/// one sent again, each exactly its length; finished only once all are there, then served whole
/// and in ranges across parts, with the whole file's SHA-256. Cancelled, its name is free at once.
#[tokio::test]
async fn a_release_file_goes_up_in_parts() {
    let a = app(Some("root"));
    let root = Some("root");
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), root).await;
    a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "x", "visibility": "public" })), root).await;
    let p = "/v1/code/repos/acme/x";
    a.req("POST", &format!("{p}/land"), Some(json!({ "message": "one", "files": { "a.txt": { "content": "1" } } })), root).await;
    let id = a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v1" })), root).await.1["id"].as_str().unwrap().to_string();
    let (s, up) = a.req("POST", &format!("{p}/releases/{id}/assets/uploads?name=big.bin&size=10&part_size=4"), None, root).await;
    assert_eq!((s, up["parts"].as_u64()), (StatusCode::CREATED, Some(3)), "{up}");
    let aid = up["id"].as_str().unwrap().to_string();
    let put = |n: u64, bytes: &'static [u8]| a.send(Request::put(format!("{p}/releases/{id}/assets/{aid}/parts/{n}")).header("authorization", "Bearer root").body(Body::from(bytes)).unwrap());
    let done_path = format!("{p}/releases/{id}/assets/{aid}/complete");
    let complete = || a.req("POST", &done_path, None, root);
    // Out of order, one sent again, and a part of the wrong length refused.
    assert_eq!(put(1, b"4567").await.status(), StatusCode::NO_CONTENT);
    assert_eq!(put(0, b"0123").await.status(), StatusCode::NO_CONTENT);
    assert_eq!(put(2, b"89x").await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(put(3, b"").await.status(), StatusCode::BAD_REQUEST);
    let (s, v) = complete().await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::CONFLICT, Some("parts_missing")), "{v}");
    assert_eq!(put(1, b"4567").await.status(), StatusCode::NO_CONTENT);
    assert_eq!(put(2, b"89").await.status(), StatusCode::NO_CONTENT);
    // Not listed until it's whole.
    assert_eq!(a.req("GET", &format!("{p}/releases/tags/v1"), None, None).await.1["assets"], json!([]));
    let (s, done) = complete().await;
    let big_id = done["id"].as_str().unwrap_or_default().to_string();
    assert_eq!(s, StatusCode::CREATED, "{done}");
    assert_eq!((done["size"].as_u64(), done["digest"].as_str()), (Some(10), Some("sha256:84d89877f0d4041efb6bf91a16f0248f2fd573e6af05c19f96bedb9f882f7882")));
    assert_eq!(a.raw("GET", &format!("{p}/releases/download/v1/big.bin"), None, None).await, (StatusCode::OK, b"0123456789".to_vec()));
    let res = a.send(Request::get(format!("{p}/releases/download/v1/big.bin")).header("range", "bytes=3-8").body(Body::empty()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()[..], b"345678");
    // Begun and cancelled: its name is free again at once.
    let up = a.req("POST", &format!("{p}/releases/{id}/assets/uploads?name=later.bin&size=5&part_size=4"), None, root).await.1;
    assert_eq!(a.req("DELETE", &format!("{p}/releases/{id}/assets/{}", up["id"].as_str().unwrap()), None, root).await.0, StatusCode::NO_CONTENT);
    // In order, the hash is carried part to part (nothing read again), and comes out the same.
    let up = a.req("POST", &format!("{p}/releases/{id}/assets/uploads?name=later.bin&size=5&part_size=4"), None, root).await.1;
    let later = up["id"].as_str().unwrap().to_string();
    for (n, bytes) in [(0, &b"abcd"[..]), (1, &b"e"[..])] {
        let res = a.send(Request::put(format!("{p}/releases/{id}/assets/{later}/parts/{n}")).header("authorization", "Bearer root").body(Body::from(bytes)).unwrap()).await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
    }
    let done = a.req("POST", &format!("{p}/releases/{id}/assets/{later}/complete"), None, root).await.1;
    assert_eq!(done["digest"].as_str(), Some("sha256:36bbe50ed96841d10443bcb670d6554f0a34b761be67ec9c4a8ad2c0c44ca42c"), "{done}");
    // In parts in another's place: the same swap when it's finished.
    let up = a.req("POST", &format!("{p}/releases/{id}/assets/uploads?name=big.bin&size=2&part_size=4&replaces={big_id}"), None, root).await.1;
    let rid = up["id"].as_str().unwrap().to_string();
    assert_eq!(a.send(Request::put(format!("{p}/releases/{id}/assets/{rid}/parts/0")).header("authorization", "Bearer root").body(Body::from(&b"zz"[..])).unwrap()).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(a.raw("GET", &format!("{p}/releases/download/v1/big.bin"), None, None).await.1, b"0123456789".to_vec(), "the old one meanwhile");
    assert_eq!(a.req("POST", &format!("{p}/releases/{id}/assets/{rid}/complete"), None, root).await.0, StatusCode::CREATED);
    assert_eq!(a.raw("GET", &format!("{p}/releases/download/v1/big.bin"), None, None).await, (StatusCode::OK, b"zz".to_vec()));
    // Finishing waits while a part is still going up (a retry racing its first try): nothing of a
    // finished file is overwritten or deleted after it's ready.
    let held = a.req("POST", &format!("{p}/releases/{id}/assets/uploads?name=held.bin&size=4&part_size=4"), None, root).await.1;
    let hid = held["id"].as_str().unwrap().to_string();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(1);
    let stream = futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|c| (c, rx)) });
    let going = a.send(Request::put(format!("{p}/releases/{id}/assets/{hid}/parts/0")).header("authorization", "Bearer root").body(Body::from_stream(stream)).unwrap());
    let finish_path = format!("{p}/releases/{id}/assets/{hid}/complete");
    let (put, early) = tokio::join!(going, async {
        tx.send(Ok(axum::body::Bytes::from_static(b"ab"))).await.unwrap();
        // Taken only once the part's handler read the first: it's going up now.
        tx.send(Ok(axum::body::Bytes::from_static(b"cd"))).await.unwrap();
        let early = a.req("POST", &finish_path, None, root).await;
        drop(tx);
        early
    });
    assert_eq!((early.0, early.1["code"].as_str()), (StatusCode::CONFLICT, Some("parts_in_flight")), "{}", early.1);
    assert_eq!(put.status(), StatusCode::NO_CONTENT);
    assert_eq!(a.req("POST", &finish_path, None, root).await.0, StatusCode::CREATED);
    assert_eq!(a.raw("GET", &format!("{p}/releases/download/v1/held.bin"), None, None).await, (StatusCode::OK, b"abcd".to_vec()));
    // Past a file's limit, or too many parts: refused before a byte.
    assert_eq!(a.req("POST", &format!("{p}/releases/{id}/assets/uploads?name=huge.iso&size={}", 3u64 << 30), None, root).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(a.req("POST", &format!("{p}/releases/{id}/assets/uploads?name=tiny.bin&size=20000&part_size=1"), None, root).await.0, StatusCode::BAD_REQUEST);
}

/// A private repo's bytes are never a shared cache's: a CDN in front caches by a URL's extension
/// and keeps no cookie in its key, so whatever a session reads says `private` (an immutable blob
/// too), and only a public repo's immutable blob is `public`.
#[tokio::test]
async fn a_private_repos_bytes_are_never_a_shared_caches() {
    let a = app(Some("root"));
    let root = Some("root");
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), root).await;
    a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "secret", "visibility": "private" })), root).await;
    let p = "/v1/code/repos/acme/secret";
    let landed = a.req("POST", &format!("{p}/land"), Some(json!({ "message": "one", "files": { "app.js": { "content": "let x = 1;\n" } } })), root).await.1;
    let cs = landed["changeset"].as_str().unwrap().to_string();
    let rel = a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v1" })), root).await.1;
    let res = a.send(Request::post(format!("{p}/releases/{}/assets?name=app.zip", rel["id"].as_str().unwrap())).header("authorization", "Bearer root").body(Body::from(&b"zip"[..])).unwrap()).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let a = &a;
    let cache = |path: String| async move {
        let res = a.send(Request::get(&path).header("authorization", "Bearer root").body(Body::empty()).unwrap()).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        res.headers()["cache-control"].to_str().unwrap().to_string()
    };
    assert_eq!(cache(format!("{p}/blob/{cs}/app.js")).await, "private, max-age=31536000, immutable");
    for path in [format!("{p}/blob/main/app.js"), format!("{p}/blame/main/app.js"), format!("{p}/archive/v1.zip"), format!("{p}/releases/download/v1/app.zip")] {
        assert_eq!(cache(path.clone()).await, "private, no-cache", "{path}");
    }
}

#[tokio::test]
async fn a_revision_downloads_as_an_archive() {
    use std::io::Read;
    let a = app(None);
    a.repo("acme", "x").await;
    let p = "/v1/code/repos/acme/x";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "files", "files": {
        "a/b.txt": { "content": "bee\n" },
        "bin/run": { "content": "#!/bin/sh\n", "mode": "100755" },
        "link": { "content": "bin/run", "mode": "120000" },
    } }))).await;

    let (s, gz) = a.raw("GET", &format!("{p}/archive/main.tar.gz"), None, None).await;
    assert_eq!(s, StatusCode::OK);
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(&gz[..]));
    let mut seen = Vec::new();
    for e in tar.entries().unwrap() {
        let mut e = e.unwrap();
        let path = e.path().unwrap().to_string_lossy().into_owned();
        let (mode, link) = (e.header().mode().unwrap(), e.link_name().unwrap().map(|l| l.to_string_lossy().into_owned()));
        let mut body = String::new();
        e.read_to_string(&mut body).unwrap();
        seen.push((path, mode, link, body));
    }
    assert_eq!(
        seen,
        vec![
            ("x-main/a/b.txt".into(), 0o644, None, "bee\n".into()),
            ("x-main/bin/run".into(), 0o755, None, "#!/bin/sh\n".into()),
            ("x-main/link".into(), 0o777, Some("bin/run".into()), String::new()),
        ]
    );

    let (s, zip) = a.raw("GET", &format!("{p}/archive/main.zip"), None, None).await;
    assert_eq!(s, StatusCode::OK);
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(zip)).unwrap();
    let mut body = String::new();
    z.by_name("x-main/a/b.txt").unwrap().read_to_string(&mut body).unwrap();
    assert_eq!(body, "bee\n");
    assert_eq!(z.by_name("x-main/bin/run").unwrap().unix_mode().map(|m| m & 0o777), Some(0o755));

    assert_eq!(a.raw("GET", &format!("{p}/archive/main.rar"), None, None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(a.raw("GET", &format!("{p}/archive/nope.zip"), None, None).await.0, StatusCode::NOT_FOUND);
}

/// Releases (GitHub's): a release makes its tag at a target when the tag is new, a draft is its
/// writers' until published, "latest" is the newest published that isn't a prerelease, and
/// deleting a release keeps its tag.
#[tokio::test]
async fn releases_tag_publish_and_stay_tagged() {
    let a = app(Some("root"));
    let root = Some("root");
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), root).await;
    let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "x", "visibility": "public" })), root).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let p = "/v1/code/repos/acme/x";
    let first = a.req("POST", &format!("{p}/land"), Some(json!({ "message": "one", "files": { "a.txt": { "content": "1" } } })), root).await.1;
    a.req("POST", &format!("{p}/land"), Some(json!({ "message": "two", "files": { "a.txt": { "content": "2" } } })), root).await;
    let at_first = first["changeset"].as_str().unwrap();

    // A new tag at a target; the release names its changeset and has no title but the tag.
    let (s, v1) = a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v1.0.0", "target": at_first, "body": "First." })), root).await;
    assert_eq!(s, StatusCode::CREATED, "{v1}");
    assert_eq!((v1["name"].as_str(), v1["changeset"].as_str(), v1["draft"].as_bool(), v1["latest"].as_bool()), (Some("v1.0.0"), Some(at_first), Some(false), Some(true)), "{v1}");
    let refs = a.req("GET", &format!("{p}/refs"), None, root).await.1;
    assert!(refs.as_array().unwrap().iter().any(|r| r["name"] == "refs/tags/v1.0.0" && r["changeset"] == at_first), "{refs}");
    // One release a tag; an existing tag isn't moved by another target; names follow git's rules.
    assert_eq!(a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v1.0.0" })), root).await.1["code"], "release_exists");
    assert_eq!(a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "bad..tag" })), root).await.0, StatusCode::BAD_REQUEST);

    // A draft and a prerelease: anonymous readers see neither the draft nor it as latest. A draft
    // makes no tag (it announces nothing): it says where its tag goes when it's published.
    let draft = a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v2.0.0", "name": "Two", "draft": true })), root).await.1;
    let tagged = |refs: &Value, name: &str| refs.as_array().unwrap().iter().any(|r| r["name"] == name);
    assert!(!tagged(&a.req("GET", &format!("{p}/refs"), None, root).await.1, "refs/tags/v2.0.0"));
    assert!(draft["target"].is_string() && draft["changeset"].is_null(), "{draft}");
    a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v2.0.0-rc.1", "prerelease": true })), root).await;
    let tags = |v: &Value| v.as_array().unwrap().iter().map(|r| r["tag"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(tags(&a.req("GET", &format!("{p}/releases"), None, None).await.1), ["v2.0.0-rc.1", "v1.0.0"]);
    assert_eq!(tags(&a.req("GET", &format!("{p}/releases"), None, root).await.1), ["v2.0.0-rc.1", "v2.0.0", "v1.0.0"]);
    assert_eq!(a.req("GET", &format!("{p}/releases/tags/v2.0.0"), None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.req("GET", &format!("{p}/releases/latest"), None, None).await.1["tag"], "v1.0.0");
    // Paging: after the newest, the rest.
    let rc = a.req("GET", &format!("{p}/releases?limit=1"), None, None).await.1;
    let rest = a.req("GET", &format!("{p}/releases?before={}", rc[0]["id"].as_str().unwrap()), None, None).await.1;
    assert_eq!(tags(&rest), ["v1.0.0"]);

    // Publishing the draft dates it and makes it latest; its writers only.
    let id = draft["id"].as_str().unwrap();
    assert_eq!(a.req("PATCH", &format!("{p}/releases/{id}"), Some(json!({ "draft": false })), None).await.0, StatusCode::UNAUTHORIZED);
    let published = a.req("PATCH", &format!("{p}/releases/{id}"), Some(json!({ "draft": false, "body": "Two." })), root).await.1;
    assert!(published["published_at"].is_number(), "{published}");
    // Published, its tag is made where the draft said.
    assert_eq!((published["changeset"].as_str(), published["target"].is_null()), (draft["target"].as_str(), true), "{published}");
    let latest = a.req("GET", &format!("{p}/releases/latest"), None, None).await.1;
    assert_eq!((latest["tag"].as_str(), latest["name"].as_str(), latest["body"].as_str()), (Some("v2.0.0"), Some("Two"), Some("Two.")));

    // Deleting a release keeps its tag.
    assert_eq!(a.req("DELETE", &format!("{p}/releases/{id}"), None, root).await.0, StatusCode::NO_CONTENT);
    assert_eq!(a.req("GET", &format!("{p}/releases/tags/v2.0.0"), None, root).await.0, StatusCode::NOT_FOUND);
    // An edit of a release that's gone is a 404, never a 200 for nothing.
    assert_eq!(a.req("PATCH", &format!("{p}/releases/{id}"), Some(json!({ "body": "late" })), root).await.0, StatusCode::NOT_FOUND);
    let refs = a.req("GET", &format!("{p}/refs"), None, root).await.1;
    assert!(refs.as_array().unwrap().iter().any(|r| r["name"] == "refs/tags/v2.0.0"), "{refs}");
}

/// A release's files (GitHub's release assets): uploaded as a body of bytes and streamed back,
/// counted when served; one name a release, writers only; deleting the file, or the release,
/// takes its bytes.
#[tokio::test]
async fn release_assets_upload_download_and_go_with_their_release() {
    let a = app(Some("root"));
    let root = Some("root");
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), root).await;
    a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "x", "visibility": "public" })), root).await;
    let p = "/v1/code/repos/acme/x";
    a.req("POST", &format!("{p}/land"), Some(json!({ "message": "one", "files": { "a.txt": { "content": "1" } } })), root).await;
    let rel = a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v1.0.0" })), root).await.1;
    let id = rel["id"].as_str().unwrap();
    let upload = |name: &str, bytes: &'static [u8], token: Option<&str>| {
        let mut b = Request::builder().method("POST").uri(format!("{p}/releases/{id}/assets?name={name}")).header("content-type", "application/zip");
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        a.send(b.body(Body::from(bytes)).unwrap())
    };
    let res = upload("tool-linux.zip", b"zip bytes", root).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    // Sent again with its key (its answer lost): the file it stored, not a 409.
    let keyed = |token: &'static str| {
        a.send(Request::post(format!("{p}/releases/{id}/assets?name=keyed.bin&key=k-123")).header("authorization", format!("Bearer {token}")).body(Body::from(&b"keyed"[..])).unwrap())
    };
    let first = keyed("root").await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first: Value = serde_json::from_slice(&axum::body::to_bytes(first.into_body(), 1 << 20).await.unwrap()).unwrap();
    let again = keyed("root").await;
    assert_eq!(again.status(), StatusCode::CREATED);
    let again_v: Value = serde_json::from_slice(&axum::body::to_bytes(again.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(again_v["id"], first["id"]);
    assert_eq!(upload("keyed.bin", b"other", root).await.status(), StatusCode::CONFLICT, "without the key it's another file of the name");
    a.req("DELETE", &format!("{p}/releases/{id}/assets/{}", first["id"].as_str().unwrap()), None, root).await;
    let asset: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!((asset["name"].as_str(), asset["size"].as_u64(), asset["content_type"].as_str()), (Some("tool-linux.zip"), Some(9), Some("application/zip")), "{asset}");
    // A reader downloads it (anonymous, a public repo); each download counts.
    let aid = asset["id"].as_str().unwrap();
    let (s, bytes) = a.raw("GET", &format!("{p}/releases/{id}/assets/{aid}"), None, None).await;
    assert_eq!((s, bytes.as_slice()), (StatusCode::OK, &b"zip bytes"[..]));
    let shown = a.req("GET", &format!("{p}/releases/tags/v1.0.0"), None, None).await.1;
    assert_eq!((shown["assets"][0]["name"].as_str(), shown["assets"][0]["downloads"].as_u64()), (Some("tool-linux.zip"), Some(1)), "{shown}");
    // Its digest is the bytes' SHA-256 (GitHub's `digest`), its ETag the same.
    let sha = "sha256:5b7a2754b389130e138d57ba83f1eae7f05a41c66becacfa2dd2060143ae66db";
    assert_eq!((asset["digest"].as_str(), shown["assets"][0]["digest"].as_str()), (Some(sha), Some(sha)));
    // By tag and name, and as the latest release's, the same file: links that stay the same.
    for path in [format!("{p}/releases/download/v1.0.0/tool-linux.zip"), format!("{p}/releases/latest/download/tool-linux.zip")] {
        assert_eq!(a.raw("GET", &path, None, None).await, (StatusCode::OK, b"zip bytes".to_vec()), "{path}");
    }
    assert_eq!(a.raw("GET", &format!("{p}/releases/download/v1.0.0/other.zip"), None, None).await.0, StatusCode::NOT_FOUND);
    // A broken download resumes from a byte (206), past the end is a 416, and a copy it has is a 304.
    let get = |path: String, h: (&'static str, String)| a.send(Request::builder().uri(path).header(h.0, h.1).body(Body::empty()).unwrap());
    let res = get(format!("{p}/releases/{id}/assets/{aid}"), ("range", "bytes=4-".into())).await;
    let etag = res.headers()["etag"].to_str().unwrap().to_string();
    assert_eq!((res.status(), res.headers()["content-range"].to_str().unwrap()), (StatusCode::PARTIAL_CONTENT, "bytes 4-8/9"));
    assert_eq!(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()[..], b"bytes");
    assert_eq!(etag, format!("\"{}\"", &sha[7..]));
    assert_eq!(get(format!("{p}/releases/{id}/assets/{aid}"), ("range", "bytes=9-".into())).await.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(get(format!("{p}/releases/download/v1.0.0/tool-linux.zip"), ("if-none-match", etag)).await.status(), StatusCode::NOT_MODIFIED);
    // A HEAD answers the headers alone; neither it nor a part of the file counts.
    let res = a.send(Request::head(format!("{p}/releases/{id}/assets/{aid}")).body(Body::empty()).unwrap()).await;
    assert_eq!((res.status(), res.headers()["content-length"].to_str().unwrap()), (StatusCode::OK, "9"));
    assert!(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().is_empty());
    assert_eq!(get(format!("{p}/releases/{id}/assets/{aid}"), ("range", "bytes=0-0".into())).await.status(), StatusCode::PARTIAL_CONTENT);
    // A file that says it's too big is refused before its bytes come.
    let res = a
        .send(Request::post(format!("{p}/releases/{id}/assets?name=huge.iso")).header("authorization", "Bearer root").header("content-length", (3u64 << 30).to_string()).body(Body::from(&b"x"[..])).unwrap())
        .await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    // Only whole downloads count.
    let shown = a.req("GET", &format!("{p}/releases/tags/v1.0.0"), None, None).await.1;
    assert_eq!(shown["assets"][0]["downloads"].as_u64(), Some(3), "{shown}");
    // One name a release; only writers upload; a name with a slash is no file name.
    assert_eq!(upload("tool-linux.zip", b"again", root).await.status(), StatusCode::CONFLICT);
    assert_eq!(upload("other.zip", b"x", None).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(upload("a%2Fb.zip", b"x", root).await.status(), StatusCode::BAD_REQUEST);
    // Deleted, its download is gone.
    assert_eq!(a.req("DELETE", &format!("{p}/releases/{id}/assets/{aid}"), None, root).await.0, StatusCode::NO_CONTENT);
    assert_eq!(a.raw("GET", &format!("{p}/releases/{id}/assets/{aid}"), None, None).await.0, StatusCode::NOT_FOUND);
    // Its name is free again once it's gone.
    let res = upload("tool-linux.zip", b"new", root).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let again: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
    // Renamed (GitHub's asset name): its bytes stay, its link follows the name; a name another file
    // has, or one a release can't hold, is refused; a reader can't.
    let rename_path = format!("{p}/releases/{id}/assets/{}", again["id"].as_str().unwrap());
    let rename = |to: &str, token: Option<&'static str>| a.req("PATCH", &rename_path, Some(json!({ "name": to })), token);
    let (s, v) = rename("tool-linux-x64.zip", root).await;
    assert_eq!((s, v["name"].as_str(), v["size"].as_u64()), (StatusCode::OK, Some("tool-linux-x64.zip"), Some(3)), "{v}");
    assert_eq!(a.raw("GET", &format!("{p}/releases/download/v1.0.0/tool-linux-x64.zip"), None, None).await, (StatusCode::OK, b"new".to_vec()));
    let res = upload("other.zip", b"o", root).await;
    let again_other: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(rename("other.zip", root).await.0, StatusCode::CONFLICT);
    assert_eq!(rename("CON", root).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(rename("x.zip", None).await.0, StatusCode::UNAUTHORIZED);
    // Replaced (`replaces`): the new bytes go up while the old stay downloadable, then take their
    // place in one write; the old file and its bytes go, and the name lists once.
    let res = a
        .send(Request::post(format!("{p}/releases/{id}/assets?name=other.zip&replaces={}", again_other["id"].as_str().unwrap())).header("authorization", "Bearer root").body(Body::from(&b"newer"[..])).unwrap())
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let fresh: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!((fresh["name"].as_str(), fresh["size"].as_u64()), (Some("other.zip"), Some(5)), "{fresh}");
    assert_eq!(a.raw("GET", &format!("{p}/releases/download/v1.0.0/other.zip"), None, None).await, (StatusCode::OK, b"newer".to_vec()));
    assert_eq!(a.raw("GET", &format!("{p}/releases/{id}/assets/{}", again_other["id"].as_str().unwrap()), None, None).await.0, StatusCode::NOT_FOUND);
    let listed = a.req("GET", &format!("{p}/releases/tags/v1.0.0"), None, None).await.1;
    assert_eq!(listed["assets"].as_array().unwrap().iter().filter(|f| f["name"] == "other.zip").count(), 1, "{listed}");
    // A draft's files are its writers': a reader gets a 404.
    let draft = a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "v2.0.0", "draft": true })), root).await.1;
    let did = draft["id"].as_str().unwrap().to_string();
    let res = a.send(Request::builder().method("POST").uri(format!("{p}/releases/{did}/assets?name=secret.bin")).header("authorization", "Bearer root").body(Body::from(&b"s"[..])).unwrap()).await;
    let secret: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(a.raw("GET", &format!("{p}/releases/{did}/assets/{}", secret["id"].as_str().unwrap()), None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.raw("GET", &format!("{p}/releases/download/v2.0.0/secret.bin"), None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.raw("GET", &format!("{p}/releases/download/v2.0.0/secret.bin"), None, root).await.0, StatusCode::OK);
    // A tag may hold a slash; a file's name never does.
    let nightly = a.req("POST", &format!("{p}/releases"), Some(json!({ "tag": "nightly/2026-12-13", "prerelease": true })), root).await.1;
    let nid = nightly["id"].as_str().unwrap();
    let res = a.send(Request::builder().method("POST").uri(format!("{p}/releases/{nid}/assets?name=n.bin")).header("authorization", "Bearer root").body(Body::from(&b"n"[..])).unwrap()).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert_eq!(a.raw("GET", &format!("{p}/releases/download/nightly/2026-12-13/n.bin"), None, None).await, (StatusCode::OK, b"n".to_vec()));
    // A release deleted takes its files.
    let res = upload("notes.txt", b"n", root).await;
    let kept: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(a.req("DELETE", &format!("{p}/releases/{id}"), None, root).await.0, StatusCode::NO_CONTENT);
    assert_eq!(a.raw("GET", &format!("{p}/releases/{id}/assets/{}", kept["id"].as_str().unwrap()), None, None).await.0, StatusCode::NOT_FOUND);
}

/// Who asks is known before a body is read whole, and a body becomes at most so much when it's decoded, however short it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_body_is_read_as_far_as_its_caller_may_send_one() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let a = app(Some(ADMIN));
    let (acme, _) = two_owners(&a).await;
    let post = |path: &str, token: Option<&str>, body: Body| {
        let mut r = Request::post(path).header("content-type", "application/json").header("accept", "application/json");
        if let Some(t) = token {
            r = r.header("authorization", format!("Bearer {t}"));
        }
        a.send(r.body(body).unwrap())
    };
    for path in ["/v1/code/owners", "/v1/code/mcp"] {
        let taken = Arc::new(AtomicUsize::new(0));
        let (piece, counts) = (axum::body::Bytes::from(" ".repeat(16 << 10)), taken.clone());
        let pieces = futures::stream::iter((0..1024).map(move |_| {
            counts.fetch_add(piece.len(), SeqCst);
            Ok::<_, std::io::Error>(piece.clone())
        }));
        assert_eq!(post(path, Some("rlc_unknown"), Body::from_stream(pieces)).await.status(), StatusCode::UNAUTHORIZED, "{path}");
        // (Some of what is left is read and dropped, so that the client reads its answer.)
        assert!(taken.load(SeqCst) < 5 << 20, "{path}: {} bytes", taken.load(SeqCst));
    }
    let changes = "/v1/code/repos/acme/pub/changesets";
    let long = json!({ "message": "long", "files": { "a.txt": { "content": "{[,:".repeat(2 << 20) } } });
    assert_eq!(post(changes, Some(&acme), Body::from(long.to_string())).await.status(), StatusCode::CREATED);
    let many = format!("{{\"files\":{{}},\"x\":[{}0]}}", r#"{"a":0},"#.repeat(1 << 20));
    assert_eq!(post(changes, Some(&acme), Body::from(many)).await.status(), StatusCode::PAYLOAD_TOO_LARGE);
}
