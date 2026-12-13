//! A registry over SQLite (or Postgres with `ROLL_CODE_TEST_DATABASE`) and a local object
//! directory, with fake owners and credentials, driven through its router.
#![allow(dead_code)]

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use base64::Engine;
use http_body_util::BodyExt;
use packages_control::fake::{FakeCredentials, FakeOwners};
use packages_control::{Caller, Config, Packages, Perm, Subject};
use serde_json::{Value, json};
use roll_crypto::sha2::Digest as _;
use std::sync::Arc;
use tower::ServiceExt;

pub const T0: i64 = 1_800_000_000_000;
pub const HOUR: i64 = 3_600_000;
pub const DAY: i64 = 24 * HOUR;

pub struct Env {
    pub pk: Arc<Packages>,
    pub owners: Arc<FakeOwners>,
    pub creds: Arc<FakeCredentials>,
    pub router: axum::Router,
    pub acme: String,
    pub other: String,
    pub dir: Arc<tempfile::TempDir>,
}

/// `acme` (an org: `rlc_acme` manages it, `rlc_rita` reads it, `rlc_agent` is its agent) and
/// `other` (a person: `rlc_other` is theirs).
pub fn env() -> Env {
    env_with(|_| {})
}

pub fn env_with(f: impl FnOnce(&mut Config)) -> Env {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let owners = Arc::new(FakeOwners::new());
    let creds = Arc::new(FakeCredentials::new());
    let acme = owners.add_owner("acme", "org");
    let other = owners.add_owner("other", "user");
    creds.add("rlc_acme", owner_token(&acme, "acme", "ci"));
    creds.add("rlc_agent", owner_token(&acme, "acme", "agent:bot"));
    creds.add("rlc_other", owner_token(&other, "other", "laptop"));
    creds.add("rlc_rita", person("rita"));
    owners.allow("person:rita", &acme, Perm::Read);
    let pk = open(&dir, owners.clone(), creds.clone(), f);
    let router = pk.router();
    Env { pk, owners, creds, router, acme, other, dir }
}

pub fn owner_token(owner_id: &str, owner: &str, token: &str) -> Caller {
    Caller { subject: Subject::OwnerToken { owner_id: owner_id.into(), owner: owner.into(), token: token.into() }, grant: None, handle: Some(format!("code:{owner_id}:{token}")), internal: false }
}

pub fn person(handle: &str) -> Caller {
    let p = roll_auth::SignedIn { user: format!("usr_{handle}"), handle: handle.into(), admin: false, code_owner: None, fresh_until: 0, session: String::new() };
    Caller { subject: Subject::Person(p), grant: None, handle: Some(format!("person:{handle}")), internal: false }
}

/// Another registry over the same database and objects (a second node).
pub fn open(dir: &tempfile::TempDir, owners: Arc<FakeOwners>, creds: Arc<FakeCredentials>, f: impl FnOnce(&mut Config)) -> Arc<Packages> {
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("packages.db")), "packages").unwrap();
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let mut config = Config::new("http://registry.test", "https://roll.test");
    f(&mut config);
    let pk = Packages::open(config, db, objects, owners, creds).unwrap();
    pk.set_now(Some(T0));
    pk
}

pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: bytes::Bytes,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|_| panic!("not JSON ({}): {}", self.status, String::from_utf8_lossy(&self.body)))
    }
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name).map(|v| v.to_str().unwrap().to_string())
    }
    pub fn code(&self) -> String {
        self.json()["errors"][0]["code"].as_str().unwrap_or_default().to_string()
    }
}

pub fn digest(b: &[u8]) -> String {
    format!("sha256:{}", hex::encode(roll_crypto::sha2::Sha256::digest(b)))
}

pub fn basic(secret: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("x:{secret}")))
}

impl Env {
    pub async fn call(&self, method: Method, uri: &str, auth: Option<&str>, headers: &[(&str, &str)], body: impl Into<Body>) -> Answer {
        call(&self.router, method, uri, auth, headers, body).await
    }

    pub async fn get(&self, uri: &str, auth: Option<&str>) -> Answer {
        self.call(Method::GET, uri, auth, &[], Body::empty()).await
    }

    /// A registry token for `scope` (`repository:<name>:<actions>`) with `secret` as the password.
    pub async fn token(&self, secret: Option<&str>, scope: &str) -> String {
        let auth = secret.map(basic);
        let a = self.get(&format!("/v2/token?service=registry.test&scope={scope}"), auth.as_deref()).await;
        assert_eq!(a.status, StatusCode::OK, "{}", String::from_utf8_lossy(&a.body));
        format!("Bearer {}", a.json()["token"].as_str().unwrap())
    }

    /// A token that may push and pull `name` as `secret`.
    pub async fn push_token(&self, secret: &str, name: &str) -> String {
        self.token(Some(secret), &format!("repository:{name}:pull,push")).await
    }

    /// Upload `data` to `name` in one request.
    pub async fn push_blob(&self, auth: &str, name: &str, data: &[u8]) -> String {
        let d = digest(data);
        let a = self.call(Method::POST, &format!("/v2/{name}/blobs/uploads/?digest={d}"), Some(auth), &[("content-length", &data.len().to_string())], data.to_vec()).await;
        assert_eq!(a.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&a.body));
        d
    }

    pub async fn put_manifest(&self, auth: &str, name: &str, reference: &str, m: &Value) -> Answer {
        let mt = m["mediaType"].as_str().unwrap().to_string();
        self.call(Method::PUT, &format!("/v2/{name}/manifests/{reference}"), Some(auth), &[("content-type", &mt)], serde_json::to_vec(m).unwrap()).await
    }

    /// Push an image (a config for `arch` and `layers`) tagged `tag`: its manifest's digest.
    pub async fn push_image(&self, auth: &str, name: &str, tag: &str, arch: &str, layers: &[&[u8]]) -> String {
        let m = self.image_manifest(auth, name, arch, layers, json!({})).await;
        let a = self.put_manifest(auth, name, tag, &m).await;
        assert_eq!(a.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&a.body));
        a.header("docker-content-digest").unwrap()
    }

    /// The blobs of an image pushed, and its manifest (not pushed).
    pub async fn image_manifest(&self, auth: &str, name: &str, arch: &str, layers: &[&[u8]], annotations: Value) -> Value {
        let config = serde_json::to_vec(&json!({ "architecture": arch, "os": "linux", "config": { "Labels": { "org.opencontainers.image.description": "an image" } }, "rootfs": { "type": "layers", "diff_ids": [] } })).unwrap();
        let cd = self.push_blob(auth, name, &config).await;
        let mut ls = Vec::new();
        for l in layers {
            let d = self.push_blob(auth, name, l).await;
            ls.push(json!({ "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": d, "size": l.len() }));
        }
        json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": cd, "size": config.len() },
            "layers": ls,
            "annotations": annotations,
        })
    }

    pub async fn api(&self, method: Method, uri: &str, auth: Option<&str>, body: Option<Value>) -> Answer {
        let auth = auth.map(|s| format!("Bearer {s}"));
        match body {
            Some(b) => self.call(method, uri, auth.as_deref(), &[("content-type", "application/json")], serde_json::to_vec(&b).unwrap()).await,
            None => self.call(method, uri, auth.as_deref(), &[], Body::empty()).await,
        }
    }

    pub async fn run_jobs(&self) -> packages_control::jobs::Report {
        packages_control::jobs::run(&self.pk).await.unwrap()
    }

    pub fn at(&self, ms: i64) {
        self.pk.set_now(Some(ms));
    }
}

pub async fn call(router: &axum::Router, method: Method, uri: &str, auth: Option<&str>, headers: &[(&str, &str)], body: impl Into<Body>) -> Answer {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(a) = auth {
        b = b.header("authorization", a);
    }
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let res = router.clone().oneshot(b.body(body.into()).unwrap()).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    Answer { status, headers, body }
}
