//! `/v1/storage/accounts` and account scoping: every endpoint acts in the account named by
//! `x-roll-account` (or `?account=`), the default account otherwise; usage per account with
//! Requester Pays.

use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use reqwest::{Client, StatusCode};
use s3_control::{Control, ControlConfig};
use s3_store::{Store, StoreConfig};
use serde_json::{Value, json};
use std::sync::Arc;

struct T {
    api: String,
    s3: String,
    store: Arc<Store>,
    control: Arc<Control>,
    http: Client,
    _dir: tempfile::TempDir,
}

async fn start() -> T {
    let dir = tempfile::tempdir().unwrap();
    let backend = s3_store::test_backend("s3-control-accounts").await;
    let store = Store::open(StoreConfig::new(dir.path().join("meta")).manual(), backend).await.unwrap();
    let s3_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s3 = format!("http://127.0.0.1:{}", s3_listener.local_addr().unwrap().port());
    let server = s3_server::Server::new(store.clone(), s3_server::Config { spool_dir: dir.path().to_path_buf(), ..Default::default() });
    tokio::spawn(async move { s3_server::serve(s3_listener, server).await.unwrap() });
    let control = Control::new(store.clone(), ControlConfig::local(s3.clone())).await.unwrap();
    let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://127.0.0.1:{}", api_listener.local_addr().unwrap().port());
    let router = s3_control::api::router(control.clone()).layer(axum::Extension(roll_auth::Unheld));
    tokio::spawn(async move { axum::serve(api_listener, router).await.unwrap() });
    T { api, s3, store, control, http: Client::new(), _dir: dir }
}

impl T {
    async fn call(&self, method: &str, path: &str, account: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = self.http.request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), format!("{}{path}", self.api));
        if let Some(a) = account {
            req = req.header("x-roll-account", a);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or_else(|_| panic!("{method} {path}: not JSON: {text}")))
    }

    async fn ok(&self, method: &str, path: &str, account: Option<&str>, body: Option<Value>) -> Value {
        let (s, v) = self.call(method, path, account, body).await;
        assert_eq!(s, StatusCode::OK, "{method} {path}: {v}");
        v
    }

    fn s3_client(&self, key: &Value) -> aws_sdk_s3::Client {
        let creds = Credentials::new(key["id"].as_str().unwrap(), key["secret_access_key"].as_str().unwrap(), None, None, "control");
        let conf = aws_sdk_s3::Config::builder().behavior_version(BehaviorVersion::latest()).region(Region::new("us-east-1")).endpoint_url(&self.s3).credentials_provider(creds).force_path_style(true).build();
        aws_sdk_s3::Client::from_conf(conf)
    }
}

#[tokio::test]
async fn accounts_and_scoping() {
    let t = start().await;
    let default = t.store.default_account_id();
    let list = t.ok("GET", "/v1/storage/accounts", None, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!((list[0]["id"].as_str(), list[0]["default"].as_bool()), (Some(default.as_str()), Some(true)));

    // A new account, with its root user's key.
    let a = t.ok("POST", "/v1/storage/accounts", None, Some(json!({"name": "acme", "email": "Ops@Acme.example"}))).await;
    let acme = a["id"].as_str().unwrap().to_string();
    assert_eq!((a["email"].as_str(), a["default"].as_bool(), a["canonical"].as_str().map(str::len)), (Some("ops@acme.example"), Some(false), Some(64)));
    let root = a["root_key"].clone();
    assert_eq!((root["account"].as_str(), root["permission"].as_str(), root["buckets"].is_null()), (Some(acme.as_str()), Some("admin"), true));
    assert_eq!(t.call("POST", "/v1/storage/accounts", None, Some(json!({"name": "x", "email": "ops@acme.example"}))).await.0, StatusCode::CONFLICT);
    assert_eq!(t.call("POST", "/v1/storage/accounts", None, Some(json!({"name": "x", "nope": 1}))).await.0, StatusCode::BAD_REQUEST);
    let renamed = t.ok("PATCH", &format!("/v1/storage/accounts/{acme}"), None, Some(json!({"name": "Acme Inc"}))).await;
    assert_eq!((renamed["name"].as_str(), renamed["email"].as_str()), (Some("Acme Inc"), Some("ops@acme.example")));
    assert_eq!(t.call("GET", "/v1/storage/accounts/123", None, None).await.0, StatusCode::NOT_FOUND);

    // Each account sees its own buckets, keys and roles; the default one without a header.
    t.ok("POST", "/v1/storage/buckets", None, Some(json!({"name": "home-bucket"}))).await;
    t.ok("POST", "/v1/storage/buckets", Some(&acme), Some(json!({"name": "acme-bucket"}))).await;
    let names = |v: &Value| v.as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(names(&t.ok("GET", "/v1/storage/buckets", None, None).await), vec!["home-bucket"]);
    assert_eq!(names(&t.ok("GET", "/v1/storage/buckets", Some(&acme), None).await), vec!["acme-bucket"]);
    assert_eq!(names(&t.ok("GET", &format!("/v1/storage/buckets?account={acme}"), None, None).await), vec!["acme-bucket"], "or ?account=");
    assert_eq!(t.call("GET", "/v1/storage/buckets/acme-bucket", None, None).await.0, StatusCode::NOT_FOUND, "another account's bucket");
    assert_eq!(t.call("GET", "/v1/storage/buckets/acme-bucket/objects", None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(t.call("DELETE", "/v1/storage/buckets/acme-bucket", None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(t.call("POST", "/v1/storage/buckets", Some(&acme), Some(json!({"name": "home-bucket"}))).await.0, StatusCode::CONFLICT, "names are global");
    assert_eq!(t.call("GET", "/v1/storage/buckets", Some("999999999999"), None).await.0, StatusCode::NOT_FOUND, "an unknown account");
    let info = t.ok("GET", "/v1/storage", Some(&acme), None).await;
    assert_eq!((info["account_id"].as_str(), info["owner_id"].as_str(), info["buckets"].as_u64()), (Some(acme.as_str()), a["canonical"].as_str(), Some(1)));
    assert_eq!(info["deployment"]["accounts"], 2);
    let k = t.ok("POST", "/v1/storage/keys", Some(&acme), Some(json!({"name": "ci", "permission": "read"}))).await;
    assert_eq!(k["account"].as_str(), Some(acme.as_str()));
    assert_eq!(t.ok("GET", "/v1/storage/keys", Some(&acme), None).await.as_array().unwrap().len(), 2, "its root key and ci");
    assert_eq!(t.call("DELETE", &format!("/v1/storage/keys/{}", k["id"].as_str().unwrap()), None, None).await.0, StatusCode::NOT_FOUND, "not the default account's");
    t.ok("POST", "/v1/storage/roles", Some(&acme), Some(json!({"name": "uploader", "permission": "write"}))).await;
    assert_eq!(t.ok("GET", "/v1/storage/roles", None, None).await, json!([]));
    let r = t.ok("GET", "/v1/storage/roles/uploader", Some(&acme), None).await;
    assert_eq!(r["arn"].as_str(), Some(format!("arn:aws:iam::{acme}:role/uploader").as_str()));
    let s = t.ok("POST", "/v1/storage/roles/uploader/sessions", Some(&acme), Some(json!({}))).await;
    assert_eq!(s["assumed_role_arn"].as_str(), Some(format!("arn:aws:sts::{acme}:assumed-role/uploader/roll-control-plane").as_str()));

    // The account's root key works on its buckets through the S3 API, not on others'.
    let c = t.s3_client(&root);
    c.put_object().bucket("acme-bucket").key("k").body(aws_sdk_s3::primitives::ByteStream::from_static(b"x")).send().await.unwrap();
    assert!(c.get_object().bucket("home-bucket").key("k").send().await.is_err());
    let listed = c.list_buckets().send().await.unwrap();
    assert_eq!(listed.buckets().iter().filter_map(|b| b.name()).collect::<Vec<_>>(), vec!["acme-bucket"]);

    // Requester Pays: the requester's account pays; usage shows both sides.
    let home = t.store.bucket("home-bucket").unwrap();
    t.store.set_bucket_config("home-bucket", s3_store::config::kind::REQUEST_PAYMENT, "", Some("Requester"), None).await.unwrap();
    let policy = json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": {"AWS": acme}, "Action": "s3:GetObject", "Resource": "arn:aws:s3:::home-bucket/*"}]});
    t.ok("PATCH", "/v1/storage/buckets/home-bucket", None, Some(json!({"policy": policy}))).await;
    t.store.meter.request(&home.id, s3_store::Class::A);
    t.store.meter.request_by(&home.id, Some(&acme), s3_store::Class::B);
    t.store.meter.egress_by(&home.id, Some(&acme), 1_000_000_000, false);
    t.store.flush_meter().unwrap();
    let mine = t.ok("GET", "/v1/storage/usage", None, None).await;
    assert_eq!(mine["account"].as_str(), Some(default.as_str()));
    assert_eq!(mine["billed_to_requesters"]["class_b"], 1);
    assert_eq!(mine["billed_to_requesters"]["accounts"], json!([acme]));
    assert!(mine["as_requester"].is_null());
    let theirs = t.ok("GET", "/v1/storage/usage", Some(&acme), None).await;
    assert_eq!(theirs["as_requester"]["egress_internet_bytes"], 1_000_000_000_u64);
    assert!(theirs["cost"]["egress_usd"].as_f64().unwrap() > 0.08, "a GB of egress is on the requester's bill: {theirs}");
    assert_eq!(mine["cost"]["egress_usd"].as_f64(), Some(0.0), "not on the owner's");
    let bucket = t.ok("GET", "/v1/storage/buckets/home-bucket/usage", None, None).await;
    assert_eq!((bucket["class_a"].as_u64(), bucket["class_b"].as_u64()), (Some(1), Some(0)), "the bucket's own requests only");
    assert_eq!(bucket["billed_to_requesters"]["class_b"], 1);
    let all = t.ok("GET", "/v1/storage/usage?accounts=true", None, None).await;
    assert_eq!(all["accounts"].as_array().unwrap().len(), 2);

    // MFA Delete keeps the control plane from deleting versions.
    t.ok("PATCH", "/v1/storage/buckets/home-bucket", None, Some(json!({"versioning": "Enabled"}))).await;
    t.store.set_bucket_config("home-bucket", s3_store::config::kind::MFA_DELETE, "", Some("Enabled"), None).await.unwrap();
    let up = t.http.put(format!("{}/v1/storage/buckets/home-bucket/upload?key=v", t.api)).body("v1").send().await.unwrap();
    let vid = up.json::<Value>().await.unwrap()["version_id"].as_str().unwrap().to_string();
    assert_eq!(t.call("DELETE", &format!("/v1/storage/buckets/home-bucket/object?key=v&version_id={vid}"), None, None).await.0, StatusCode::CONFLICT);
    assert_eq!(t.call("PATCH", "/v1/storage/buckets/home-bucket", None, Some(json!({"versioning": "Suspended"}))).await.0, StatusCode::CONFLICT);

    // Deleting an account: not while it owns buckets; never the default one.
    assert_eq!(t.call("DELETE", &format!("/v1/storage/accounts/{acme}"), None, None).await.0, StatusCode::CONFLICT);
    t.ok("DELETE", "/v1/storage/buckets/acme-bucket?force=true", Some(&acme), None).await;
    t.ok("DELETE", &format!("/v1/storage/accounts/{acme}"), None, None).await;
    assert!(c.list_buckets().send().await.is_err(), "its keys went with it");
    assert_eq!(t.call("DELETE", &format!("/v1/storage/accounts/{default}"), None, None).await.0, StatusCode::BAD_REQUEST);
}

/// Replication sends into a bucket of another account, or one the token has no right to, only when
/// both that bucket and the token's rules allow it; the list names what was set before.
#[tokio::test]
async fn replication_asks_for_the_destination_too() {
    let mut t = start().await;
    let acme = t.ok("POST", "/v1/storage/accounts", None, Some(json!({"name": "acme"}))).await["id"].as_str().unwrap().to_string();
    let on = json!({"versioning": "Enabled"});
    for (b, account) in [("src", None), ("near", None), ("far", None), ("kept", None), ("theirs", Some(acme.as_str()))] {
        t.ok("POST", "/v1/storage/buckets", account, Some(json!({"name": b}))).await;
        t.ok("PATCH", &format!("/v1/storage/buckets/{b}"), account, Some(on.clone())).await;
    }
    let rules = |to: &[&str]| json!({"replication": {"rules": to.iter().enumerate().map(|(i, b)| json!({"id": b, "priority": i, "destination": b})).collect::<Vec<_>>()}});
    let (s, v) = t.call("PATCH", "/v1/storage/buckets/src", None, Some(rules(&["theirs"]))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "not even the operator's, without the other account's policy: {v}");
    t.ok("PATCH", "/v1/storage/buckets/src", None, Some(rules(&["far"]))).await;

    // A token with rules for two buckets, and the gate's answer about another than the route's: its
    // rules, and what the policy keeps from everyone (`kept`).
    let rule = json!([{"product": "storage", "resources": [{"id": "src"}, {"id": "near"}, {"id": "kept"}], "actions": {"read": "allow", "admin": "allow"}}]);
    let grant = roll_auth::Grant { id: "tok_ci".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(serde_json::from_value(rule).unwrap()), user: None, ask_otherwise: false, consented: false };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let operator = std::mem::replace(&mut t.api, format!("http://{}", listener.local_addr().unwrap()));
    let g = grant.clone();
    let reach = roll_auth::Reach(Arc::new(move |id: &str, act: roll_auth::scope::Action| {
        id != "kept" && g.allows(&roll_auth::scope::Resource::new("storage", id), act) == roll_auth::scope::Outcome::Allow
    }));
    let router = s3_control::api::router(t.control.clone()).layer(axum::Extension(grant)).layer(axum::Extension(reach));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    t.ok("PATCH", "/v1/storage/buckets/src", None, Some(rules(&["far", "near"]))).await;
    t.ok("PATCH", "/v1/storage/buckets/src", None, Some(rules(&["near"]))).await;
    let mut said = Vec::new();
    for b in ["far", "nowhere", "kept"] {
        let (s, v) = t.call("PATCH", "/v1/storage/buckets/src", None, Some(rules(&["near", b]))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        said.push(v["error"].as_str().unwrap().replace(b, "<bucket>"));
    }
    assert!(said.iter().all(|s| *s == said[0]), "nothing says that the bucket is there: {said:?}");
    // Nor does it send on to a new bucket of a name it may not write to.
    let tokens = std::mem::replace(&mut t.api, operator.clone());
    t.ok("PATCH", "/v1/storage/buckets/src", None, Some(rules(&["far", "near"]))).await;
    t.ok("DELETE", "/v1/storage/buckets/far?force=true", None, None).await;
    let now = t.ok("POST", "/v1/storage/buckets", None, Some(json!({"name": "far"}))).await["id"].clone();
    t.ok("PATCH", "/v1/storage/buckets/far", None, Some(on)).await;
    t.api = tokens;
    let (s, _) = t.call("PATCH", "/v1/storage/buckets/src", None, Some(json!({"send_to_new": {"kind": "replication", "bucket": "far", "now": now}}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    t.ok("PATCH", "/v1/storage/buckets/src", None, Some(rules(&["near"]))).await;
    let src = t.store.bucket("src").unwrap().id;
    assert_eq!(t.store.set_by(&src, "replication", "near", "near", None).unwrap().as_deref(), Some("tok_ci"));

    // A request no gate said anything about isn't taken for the operator's.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    t.api = format!("http://{}", listener.local_addr().unwrap());
    let router = s3_control::api::router(t.control.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (s, v) = t.call("PATCH", "/v1/storage/buckets/src", None, Some(rules(&["near", "far"]))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");

    // One from before: nobody is kept with it, and the operator finds it in the list.
    t.api = operator;
    assert_eq!(t.ok("GET", "/v1/storage/sends", None, None).await, json!({"sends": [], "next": null}));
    let mut cfg = t.store.replication("src").unwrap().unwrap();
    (cfg.rules[0].id, cfg.rules[0].destination) = ("old".into(), "far".into());
    t.store.set_replication("src", Some(&cfg)).await.unwrap();
    let home = t.store.default_account_id();
    let row = json!({"kind": "replication", "id": "old", "from": "src", "from_account": home, "to": "far", "to_account": home, "why": "before"});
    assert_eq!(t.ok("GET", "/v1/storage/sends", None, None).await["sends"], json!([row]));

    // A prefix no key can have, from before that was checked: it takes nothing along.
    let long = "x".repeat(1025);
    (cfg.rules[0].filter, cfg.rules[0].legacy_prefix) = (None, Some(long.clone()));
    t.store.set_bucket_config("src", "replication", "", Some(&serde_json::to_string(&cfg).unwrap()), None).await.unwrap();
    assert_eq!(t.ok("GET", "/v1/storage/sends", None, None).await["sends"][0]["why"], "not_allowed");
    let (s, v) = t.call("PATCH", "/v1/storage/buckets/src", None, Some(json!({"replication": {"rules": [{"destination": "far", "prefix": long}]}}))).await;
    assert!(s == StatusCode::BAD_REQUEST && v["error"].as_str().unwrap().contains("at most 1024 bytes"), "{v}");

    // 64 KiB of prefixes together.
    let many = |n: usize| json!({"replication": {"rules": (0..n).map(|i| json!({"id": format!("p{i}"), "priority": i, "destination": "far", "prefix": format!("{i:0>1024}")})).collect::<Vec<_>>()}});
    let (s, v) = t.call("PATCH", "/v1/storage/buckets/src", None, Some(many(65))).await;
    assert!(s == StatusCode::BAD_REQUEST && v["error"].as_str().unwrap().contains("64 KiB together"), "{v}");
    t.ok("PATCH", "/v1/storage/buckets/src", None, Some(many(64))).await;
}

/// Reports go on to a new bucket of their destination's name only as a token's own rules allow, also
/// when that bucket's policy takes them: that's for who sets one over S3.
#[tokio::test]
async fn reports_go_on_to_a_new_bucket_as_the_rules_allow() {
    use aws_sdk_s3::types::{InventoryConfiguration, InventoryDestination, InventoryFormat, InventoryFrequency, InventoryIncludedObjectVersions, InventoryS3BucketDestination, InventorySchedule};
    let mut t = start().await;
    let acme = t.ok("POST", "/v1/storage/accounts", None, Some(json!({"name": "acme"}))).await["id"].as_str().unwrap().to_string();
    t.ok("POST", "/v1/storage/buckets", None, Some(json!({"name": "stock"}))).await;
    let policy = json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": {"Service": "s3.amazonaws.com"}, "Action": "s3:PutObject", "Resource": "arn:aws:s3:::theirs/*"}]});
    let theirs = || async {
        t.ok("POST", "/v1/storage/buckets", Some(&acme), Some(json!({"name": "theirs"}))).await;
        t.ok("PATCH", "/v1/storage/buckets/theirs", Some(&acme), Some(json!({"policy": policy}))).await;
    };
    theirs().await;
    let to = InventoryS3BucketDestination::builder().bucket("arn:aws:s3:::theirs").format(InventoryFormat::Csv).build().unwrap();
    let daily = InventoryConfiguration::builder()
        .id("all")
        .is_enabled(true)
        .destination(InventoryDestination::builder().s3_bucket_destination(to).build())
        .included_object_versions(InventoryIncludedObjectVersions::All)
        .schedule(InventorySchedule::builder().frequency(InventoryFrequency::Daily).build().unwrap())
        .build()
        .unwrap();
    let key = t.ok("POST", "/v1/storage/keys", None, Some(json!({"name": "ci", "permission": "admin"}))).await;
    t.s3_client(&key).put_bucket_inventory_configuration().bucket("stock").id("all").inventory_configuration(daily).send().await.unwrap();
    t.ok("DELETE", "/v1/storage/buckets/theirs?force=true", Some(&acme), None).await;
    theirs().await;
    let not = t.ok("GET", "/v1/storage/buckets/stock", None, None).await["not_sent"][0].clone();
    assert_eq!((not["kind"].as_str(), not["why"].as_str()), (Some("inventory"), Some("replaced")), "{not}");
    assert_eq!(t.ok("GET", "/v1/storage/buckets", None, None).await[0]["not_sent"][0], not, "a list says it too");

    let send = json!({"send_to_new": {"kind": "inventory", "id": "all", "bucket": "theirs", "now": not["now"]}});
    for (buckets, status) in [(vec!["stock".to_string()], StatusCode::BAD_REQUEST), (vec!["stock".into(), format!("{acme}/theirs")], StatusCode::OK)] {
        let rule = json!([{"product": "storage", "resources": buckets.iter().map(|b| json!({"id": b})).collect::<Vec<_>>(), "actions": {"read": "allow", "write": "allow", "admin": "allow"}}]);
        let grant = roll_auth::Grant { id: "tok_ci".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(serde_json::from_value(rule).unwrap()), user: None, ask_otherwise: false, consented: false };
        let g = grant.clone();
        let reach = roll_auth::Reach(Arc::new(move |id: &str, act: roll_auth::scope::Action| g.allows(&roll_auth::scope::Resource::new("storage", id), act) == roll_auth::scope::Outcome::Allow));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        t.api = format!("http://{}", listener.local_addr().unwrap());
        let router = s3_control::api::router(t.control.clone()).layer(axum::Extension(grant)).layer(axum::Extension(reach));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let (s, v) = t.call("PATCH", "/v1/storage/buckets/stock", None, Some(send.clone())).await;
        assert_eq!(s, status, "{buckets:?}: {v}");
    }
}
