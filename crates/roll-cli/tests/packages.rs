//! `roll packages …` against roll packages' router in process (docs/packages/README.md), with its
//! fake owners and credentials: an image pushed over `/v2` as acme's owner token is listed, shown,
//! its versions and tags read, made public, given retention, untagged, deleted to the trash and
//! restored; `login` refuses the operator's token.
#![cfg(not(windows))]

use packages_control::fake::{FakeCredentials, FakeOwners};
use packages_control::{Caller, Config, Packages, Subject};
use serde_json::{Value, json};
use roll_crypto::sha2::Digest;
use std::sync::Arc;

struct Server {
    api: String,
    home: tempfile::TempDir,
    rt: tokio::runtime::Runtime,
}

fn server() -> Server {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().to_path_buf();
    let api = rt.block_on(async move {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let owners = Arc::new(FakeOwners::new());
        let creds = Arc::new(FakeCredentials::new());
        let acme = owners.add_owner("acme", "org");
        owners.add_repo(&acme, "site", true);
        creds.add("rlc_acme", Caller { subject: Subject::OwnerToken { owner_id: acme.clone(), owner: "acme".into(), token: "ci".into() }, grant: None, handle: Some(format!("code:{acme}:ci")), internal: false });
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("packages.db")), "packages").unwrap();
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.join("objects"))).unwrap();
        let pk = Packages::open(Config::new(&url, "https://roll.test"), db, objects, owners, creds).unwrap();
        tokio::spawn(async move { axum::serve(l, pk.router()).await });
        url
    });
    Server { api, home, rt }
}

fn digest(b: &[u8]) -> String {
    format!("sha256:{:x}", roll_crypto::sha2::Sha256::digest(b))
}

impl Server {
    fn run(&self, token: Option<&str>, args: &[&str]) -> (bool, String) {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        c.env("ROLL_API_URL", &self.api).env("HOME", self.home.path()).env_remove("ROLL_TOKEN").env_remove("ROLL_ADMIN_TOKEN").env_remove("ROLL_WEB_URL");
        if let Some(t) = token {
            c.env("ROLL_TOKEN", t);
        }
        let o = c.args(args).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }

    fn roll(&self, args: &[&str]) -> String {
        let (ok, out) = self.run(Some("rlc_acme"), args);
        assert!(ok, "roll {args:?}: {out}");
        out
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut a = vec!["--json"];
        a.extend_from_slice(args);
        let out = self.roll(&a);
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("roll {args:?}: {out}"))
    }

    /// Push a one-layer image to `name:tag` as acme's owner token, as a registry client does.
    fn push(&self, name: &str, tag: &str, layer: &[u8]) -> String {
        let base = self.api.clone();
        let (name, tag, layer) = (name.to_string(), tag.to_string(), layer.to_vec());
        self.rt.block_on(async move {
            let http = reqwest::Client::new();
            let t: Value = http.get(format!("{base}/v2/token?scope=repository:{name}:pull,push")).basic_auth("x", Some("rlc_acme")).send().await.unwrap().json().await.unwrap();
            let bearer = format!("Bearer {}", t["token"].as_str().unwrap());
            let config = serde_json::to_vec(&json!({ "architecture": "amd64", "os": "linux", "rootfs": { "type": "layers", "diff_ids": [] } })).unwrap();
            for blob in [&config, &layer] {
                let r = http.post(format!("{base}/v2/{name}/blobs/uploads/?digest={}", digest(blob))).header("authorization", &bearer).body(blob.clone()).send().await.unwrap();
                assert_eq!(r.status(), 201, "{}", r.text().await.unwrap());
            }
            let m = json!({
                "schemaVersion": 2,
                "mediaType": "application/vnd.oci.image.manifest.v1+json",
                "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": digest(&config), "size": config.len() },
                "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": digest(&layer), "size": layer.len() }],
            });
            let r = http.put(format!("{base}/v2/{name}/manifests/{tag}")).header("authorization", &bearer).header("content-type", "application/vnd.oci.image.manifest.v1+json").body(serde_json::to_vec(&m).unwrap()).send().await.unwrap();
            assert_eq!(r.status(), 201, "{}", r.text().await.unwrap());
            r.headers()["docker-content-digest"].to_str().unwrap().to_string()
        })
    }
}

#[test]
fn an_owners_packages_from_the_cli() {
    let s = server();
    let v1 = s.push("acme/shop/web", "v1", b"layer one");
    let v2 = s.push("acme/shop/web", "v2", b"layer two");
    let list = s.roll(&["packages", "list", "acme"]);
    assert!(list.contains("acme/shop/web") && list.contains("container") && list.contains("private"), "{list}");
    let p = s.json(&["packages", "show", "acme/shop/web"]);
    assert_eq!((p["versions"].as_i64(), p["latest"]["tag"].as_str()), (Some(2), Some("v2")), "{p}");
    let tags = s.json(&["packages", "tags", "acme/shop/web"]);
    assert_eq!(tags.as_array().unwrap().iter().map(|t| t["tag"].as_str().unwrap()).collect::<Vec<_>>(), ["v1", "v2"]);
    // As many as asked for.
    let versions = s.json(&["packages", "versions", "acme/shop/web", "--limit", "2"]);
    assert_eq!(versions.as_array().unwrap().len(), 2, "{versions}");
    // Untagging leaves the version, an untagged one.
    s.roll(&["packages", "delete", "acme/shop/web:v1"]);
    let untagged = s.json(&["packages", "versions", "acme/shop/web", "--untagged"]);
    assert_eq!(untagged.as_array().unwrap().iter().map(|v| v["digest"].as_str().unwrap()).collect::<Vec<_>>(), [v1.as_str()]);
    s.roll(&["packages", "delete", &format!("acme/shop/web@{v1}"), "--yes"]);
    assert_eq!(s.json(&["packages", "versions", "acme/shop/web"]).as_array().unwrap().len(), 1);
    // Settings.
    assert!(s.roll(&["packages", "visibility", "acme/shop/web", "public"]).contains("is public"));
    assert!(s.roll(&["packages", "retention", "acme/shop/web", "--untagged-days", "7"]).contains("after 7 days"));
    assert_eq!(s.json(&["packages", "show", "acme/shop/web"])["retention"]["untagged_days"], 7);
    assert!(s.roll(&["packages", "link", "acme/shop/web", "site"]).contains("linked to acme/site"));
    assert!(s.roll(&["packages", "visibility", "acme/shop/web", "repo"]).contains("following acme/site"));
    assert!(!s.run(Some("rlc_acme"), &["packages", "retention", "acme/shop/web", "--untagged-days", "0"]).0, "out of range");
    // The whole package: asked for (no terminal here: --yes), to the trash, and back.
    let (ok, out) = s.run(Some("rlc_acme"), &["packages", "delete", "acme/shop/web"]);
    assert!(!ok && out.contains("--yes"), "{out}");
    s.roll(&["packages", "delete", "acme/shop/web", "--yes"]);
    assert_eq!(s.json(&["packages", "list", "acme"]), json!([]));
    let trash = s.json(&["packages", "list", "acme", "--deleted"]);
    assert_eq!(trash[0]["full_name"], "acme/shop/web", "{trash}");
    assert!(s.roll(&["packages", "restore", "acme/shop/web"]).contains("restored acme/shop/web"));
    assert_eq!(s.json(&["packages", "show", "acme/shop/web"])["latest"]["digest"], json!(v2));
    // `login` is for a token: the operator's is refused, saying what to make.
    let (ok, out) = s.run(None, &["packages", "login"]);
    assert!(!ok && out.contains("roll login"), "{out}");
    let (ok, out) = s.run(Some("operator-secret"), &["packages", "login", "--print"]);
    assert!(!ok && out.contains("make a token"), "{out}");
    // A roll code token goes as it is.
    let out = s.roll(&["packages", "login", "--print"]);
    assert!(out.starts_with(&format!("{}\nrlc_acme", s.api.trim_start_matches("http://"))), "{out}");
}
