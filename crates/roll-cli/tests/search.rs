//! `roll search …` end to end: the real `roll` binary against an in-process search control
//! plane (the `/v1/search` API and the Elasticsearch listener rolld serves). Object storage is a
//! temp directory, or S3 with `ROLL_E2E_S3_BUCKET`.

use search_control::{Control, SearchConfig};
use serde_json::Value;
use std::process::Output;
use std::sync::Arc;

struct Env {
    control: Arc<Control>,
    api: String,
    home: std::path::PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

async fn env() -> Env {
    env_with(|_| {}).await
}

async fn env_with(tune: impl FnOnce(&mut SearchConfig)) -> Env {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let home = std::env::temp_dir().join(format!("roll-cli-search-{}-{n}", std::process::id()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = SearchConfig::local(home.clone());
    cfg.http_port = listener.local_addr().unwrap().port();
    cfg.gc_interval = None;
    // Elasticsearch's test inference services (`inference test` without a model), whose key is
    // kept as given on a node without a sealer.
    cfg.node_settings.push(("roll.inference.test_services".into(), "true".into()));
    cfg.unsealed_secrets = true;
    tune(&mut cfg);
    let control = Control::new(cfg, search_store::test_objects("cli")).await.unwrap();
    tokio::spawn(search_server::serve(listener, control.node.clone(), search_server::ListenOptions::default()));
    let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", api_listener.local_addr().unwrap());
    let router = search_control::api::router(control.clone());
    tokio::spawn(async move { axum::serve(api_listener, router).await });
    Env { control, api, home }
}

impl Env {
    /// Runs `roll --api <api> <args>` off the runtime's threads.
    async fn roll_with(&self, args: &[&str], stdin: Option<&str>) -> Output {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        cmd.arg("--api").arg(&self.api).args(args).env_remove("ROLL_API_URL");
        let stdin = stdin.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            use std::process::Stdio;
            cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = cmd.spawn().expect("run roll");
            if let Some(text) = stdin {
                child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
            }
            child.wait_with_output().unwrap()
        })
        .await
        .unwrap()
    }

    /// Runs `roll` and expects success; returns stdout.
    async fn roll(&self, args: &[&str]) -> String {
        let out = self.roll_with(args, None).await;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.status.success(), "roll {args:?} failed: {stdout}{}", String::from_utf8_lossy(&out.stderr));
        stdout
    }

    async fn roll_json(&self, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let out = self.roll(&all).await;
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("roll {args:?}: {e}: {out}"))
    }
}

/// The value printed after `label` on its own line (`password  abc   (shown once)`).
fn field(out: &str, label: &str) -> String {
    out.lines()
        .find_map(|l| l.strip_prefix(label).map(|r| r.split_whitespace().next().unwrap_or_default().to_string()))
        .unwrap_or_else(|| panic!("no {label} in {out}"))
}

#[tokio::test]
async fn clusters_and_requests() {
    let e = env().await;

    // create: the password is printed once, with a curl line.
    let out = e.roll(&["search", "clusters", "create", "app", "--max-in-flight", "8", "--destructive-requires-name", "false"]).await;
    let pw = field(&out, "password");
    assert_eq!(pw.len(), 32, "{out}");
    assert_eq!(field(&out, "username"), "app");
    assert!(out.contains(&format!("curl -u app:{pw} http://127.0.0.1:")), "{out}");
    assert!(out.contains("(shown once)"));
    let c = e.control.get("app").await.unwrap();
    assert_eq!((c.password.as_str(), c.max_in_flight, c.destructive_requires_name), (pw.as_str(), 8, false));

    // A failing API call exits non-zero with the API's reason.
    let out = e.roll_with(&["search", "clusters", "create", "app"], None).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("a search cluster named app already exists"), "{out:?}");
    let out = e.roll_with(&["search", "clusters", "show", "nope"], None).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no search cluster nope"), "{out:?}");

    // list / show (alias `es`, `ls`), the password never reappears.
    let out = e.roll(&["es", "clusters", "ls"]).await;
    assert!(out.starts_with("app "), "{out}");
    assert!(out.contains("asleep") && !out.contains(&pw), "{out}");
    let out = e.roll(&["search", "clusters", "show", "app"]).await;
    assert!(out.contains("limits    8 in flight, 100 MiB bodies"), "{out}");
    assert!(out.contains("idle      300s") && !out.contains(&pw), "{out}");
    let shown = e.roll_json(&["search", "clusters", "show", "app"]).await;
    assert_eq!(shown["name"], "app");
    assert!(shown.get("password").is_none());

    // request: inline JSON, @file NDJSON, stdin; pretty printed by Elasticsearch.
    let out = e.roll(&["search", "request", "app", "PUT", "/books", r#"{"mappings":{"properties":{"title":{"type":"text"}}}}"#]).await;
    assert!(out.contains("\"acknowledged\" : true"), "{out}");
    let bulk = e.home.join("bulk.ndjson");
    std::fs::write(&bulk, "{\"index\":{\"_index\":\"books\",\"_id\":\"1\"}}\n{\"title\":\"dune\"}\n{\"index\":{\"_index\":\"books\",\"_id\":\"2\"}}\n{\"title\":\"emma\"}\n").unwrap();
    let out = e.roll(&["search", "request", "app", "POST", "/_bulk?refresh=true", &format!("@{}", bulk.display())]).await;
    assert!(out.contains("\"errors\" : false"), "{out}");
    // Bodies over axum's 2 MB default go through (the cluster allows 100 MiB).
    let big = e.home.join("big.ndjson");
    let blob = "x".repeat(10_000);
    let lines: String = (0..300).map(|i| format!("{{\"index\":{{\"_index\":\"books\",\"_id\":\"big-{i}\"}}}}\n{{\"blob\":\"{blob}\"}}\n")).collect();
    assert!(lines.len() > 2 << 20);
    std::fs::write(&big, &lines).unwrap();
    let out = e.roll(&["search", "request", "app", "POST", "/_bulk", &format!("@{}", big.display())]).await;
    assert!(out.contains("\"errors\" : false"), "{}", &out[..out.len().min(400)]);
    let out = e.roll_with(&["search", "request", "app", "PUT", "/books/_doc/3", "-"], Some(r#"{"title":"ulysses","author":"joyce"}"#)).await;
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"result\" : \"created\""));
    // The body goes out byte for byte: `_source` keeps its key order.
    let out = e.roll(&["search", "request", "app", "GET", "/books/_doc/3?filter_path=_source"]).await;
    let (t, a) = (out.find("\"title\"").unwrap_or_else(|| panic!("{out}")), out.find("\"author\"").unwrap_or_else(|| panic!("{out}")));
    assert!(t < a, "{out}");
    // The leading slash is optional; text APIs print as text.
    let out = e.roll(&["search", "request", "app", "GET", "_cat/indices?h=index,status"]).await;
    assert_eq!(out.trim(), "books open");
    let out = e.roll(&["search", "request", "app", "GET", "/books/_doc/2"]).await;
    assert!(out.contains("\"title\" : \"emma\""), "{out}");
    // Non-2xx: Elasticsearch's error on stdout, the status on stderr, exit 1.
    let out = e.roll_with(&["search", "request", "app", "GET", "/missing"], None).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("index_not_found_exception"));
    assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), "HTTP 404");
    // --json returns the console envelope untouched.
    let v = e.roll_json(&["search", "request", "app", "HEAD", "/books"]).await;
    assert_eq!((v["status"].as_u64(), v["body"].as_str()), (Some(200), Some("")));

    // indices
    let out = e.roll(&["search", "clusters", "indices", "app"]).await;
    let row = out.lines().find(|l| l.contains("books")).unwrap_or_else(|| panic!("{out}"));
    assert!(row.contains("open"), "{out}");
    assert!(out.starts_with("health"), "{out}");

    // index and docs: the per-index routes, Elasticsearch's answers printed as they come.
    let out = e.roll(&["search", "index", "create", "app", "films", r#"{"mappings":{"properties":{"year":{"type":"integer"}}}}"#]).await;
    assert!(out.contains("\"acknowledged\" : true"), "{out}");
    let out = e.roll(&["search", "docs", "put", "app", "films", "1", r#"{"title":"alien","year":1979}"#, "--refresh"]).await;
    assert!(out.contains("\"result\" : \"created\""), "{out}");
    e.roll(&["search", "index", "bulk", "app", "films", "{\"index\":{\"_id\":\"2\"}}\n{\"title\":\"heat\",\"year\":1995}\n", "--refresh"]).await;
    let v = e.roll_json(&["search", "index", "search", "app", "films", "--q", "year:1995"]).await;
    assert_eq!(v["hits"]["hits"][0]["_id"], "2", "{v}");
    let out = e.roll(&["search", "docs", "get", "app", "films", "1"]).await;
    assert!(out.contains("\"title\" : \"alien\""), "{out}");
    let out = e.roll_with(&["search", "docs", "get", "app", "films", "9"], None).await;
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"found\" : false"));
    e.roll(&["search", "index", "delete", "app", "films"]).await;

    // url
    let out = e.roll(&["search", "clusters", "url", "app"]).await;
    let url = out.trim().to_string();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    let out = e.roll(&["search", "clusters", "url", "app", "--password", "p@ss"]).await;
    assert_eq!(out.trim(), url.replace("http://", "http://app:p%40ss@"));

    // set
    let out = e.roll(&["search", "clusters", "set", "app", "--idle", "0", "--max-body-mb", "5"]).await;
    assert!(out.starts_with("app "), "{out}");
    let c = e.control.get("app").await.unwrap();
    assert_eq!((c.idle_timeout_s, c.max_body_mb), (0, 5));
    let out = e.roll(&["search", "clusters", "show", "app"]).await;
    assert!(out.contains("idle      always loaded"), "{out}");
    let out = e.roll_with(&["search", "clusters", "set", "app", "--flavor", "solr"], None).await;
    assert!(!out.status.success());
    // An IP allowlist through `update`, shown, then cleared.
    let out = e.roll(&["search", "clusters", "update", "app", "--allow", "203.0.113.9/24=office", "--allow", "2001:db8::/32"]).await;
    assert!(out.contains("allowed   203.0.113.0/24  office") && out.contains("2001:db8::/32"), "{out}");
    let c = e.control.get("app").await.unwrap();
    assert_eq!(c.ip_allowlist.iter().map(|r| r.cidr.as_str()).collect::<Vec<_>>(), ["203.0.113.0/24", "2001:db8::/32"]);
    e.roll(&["search", "clusters", "update", "app", "--allow-any"]).await;
    assert!(e.control.get("app").await.unwrap().ip_allowlist.is_empty());
    // Over the cluster's body limit (now 5 MiB): the API's reason, not a JSON parse error.
    std::fs::write(&big, lines.repeat(5)).unwrap();
    let out = e.roll_with(&["search", "request", "app", "POST", "/_bulk", &format!("@{}", big.display())], None).await;
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("max_body_mb"), "{out:?}");

    // branch (now and --at), visible in show.
    let out = e.roll(&["search", "clusters", "branch", "app", "app-dev"]).await;
    assert!(out.starts_with("branch app-dev (srch_"), "{out}");
    let bpw = field(&out, "password");
    assert_ne!(bpw, pw);
    assert_eq!(e.control.get("app-dev").await.unwrap().password, bpw);
    let v = e.roll_json(&["search", "clusters", "branch", "app", "app-past", "--at", "0s"]).await;
    assert_eq!(v["parent_name"], "app");
    assert!(v["password"].is_string());
    let out = e.roll_with(&["search", "clusters", "branch", "app", "too-old", "--at", "30d"], None).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("outside the history window"), "{out:?}");
    // A duration too long to compute is an error, not a panic.
    let out = e.roll_with(&["search", "clusters", "branch", "app", "too-far", "--at", "999999999999999d"], None).await;
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("bad time"), "{out:?}");
    let out = e.roll(&["search", "clusters", "show", "app"]).await;
    assert!(out.contains("branch app-dev") && out.contains("branch app-past"), "{out}");
    let out = e.roll(&["search", "clusters", "list"]).await;
    assert!(out.lines().any(|l| l.starts_with("app-dev ") && l.contains("branch of app")), "{out}");
    let out = e.roll(&["search", "request", "app-dev", "GET", "/_cat/indices?h=index"]).await;
    assert_eq!(out.trim(), "books");

    // reset in place: to a moment (now), keeping an undo copy, then back from that copy; the
    // cluster's own history window.
    let out = e.roll(&["search", "reset", "app", "--at", "0s"]).await;
    assert!(out.starts_with("reset app (srch_") && out.contains("kept as app-undo-"), "{out}");
    let undo = out.split("kept as ").nth(1).and_then(|r| r.split_whitespace().next()).unwrap().to_string();
    let out = e.roll(&["search", "reset", "app", "--from", &undo]).await;
    assert!(out.starts_with("reset app (srch_"), "{out}");
    let out = e.roll(&["search", "clusters", "update", "app", "--history", "12h"]).await;
    assert!(out.starts_with("app "), "{out}");
    assert!(e.roll(&["search", "clusters", "show", "app"]).await.contains("history   12h;"));

    // password
    let out = e.roll(&["search", "clusters", "password", "app"]).await;
    let pw2 = field(&out, "password");
    assert_ne!(pw2, pw);
    assert_eq!(e.control.get("app").await.unwrap().password, pw2);

    // unload
    let out = e.roll(&["search", "clusters", "unload", "app"]).await;
    assert_eq!(out.trim(), "app is asleep");
    assert!(!e.control.node.loaded().contains(&"app".to_string()));

    // usage
    e.control.sample().await.unwrap();
    let out = e.roll(&["search", "clusters", "usage", "app", "--days", "7"]).await;
    assert!(out.starts_with("app — last 7 days"), "{out}");
    for label in ["loaded", "memory", "requests", "model tokens", "storage", "total", "Elastic Cloud", "Amazon OpenSearch Service", "OpenSearch Serverless"] {
        assert!(out.contains(&format!("  {label} ")), "{label}: {out}");
    }
    let u = e.roll_json(&["search", "clusters", "usage", "app"]).await;
    assert_eq!(u["days"], 30);
    // Every request the node admitted (`Node::take_request_counts`): nine console requests, the
    // indices listing and seven per-index calls. The one over the body limit never reached the
    // cluster.
    assert_eq!(u["requests"], 17, "the node's request counts are metered: {u}");
    assert!(u["loaded_seconds"].as_i64().unwrap() >= 1, "{u}");

    // health alerts: a rule made here gets a webhook secret made here, shown once and never again
    let out = e.roll(&["search", "alerts", "create", "app", "--metric", "p99_ms", "--op", ">", "--threshold", "500", "--window", "5m", "--webhook", "https://hooks.example.test/roll/T0"]).await;
    let secret = out.lines().find_map(|l| l.split_once("it): ").map(|(_, s)| s.to_string())).unwrap_or_else(|| panic!("{out}"));
    assert_eq!(secret.len(), 48, "{out}");
    let list = e.roll(&["search", "alerts", "list", "app"]).await;
    assert!(list.contains("ok      p99_ms > 500 over 5m") && !list.contains(&secret), "{list}");
    let rules = e.roll_json(&["search", "alerts", "list", "app"]).await;
    assert_eq!(rules["rules"][0]["targets"][0]["url"], "https://hooks.example.test/…", "{rules}");

    // delete
    let out = e.roll(&["search", "clusters", "delete", "app-past"]).await;
    assert!(out.starts_with("deleted app-past"), "{out}");
    assert!(e.control.get("app-past").await.is_err());
    let names: Vec<String> = e.roll_json(&["search", "clusters", "list"]).await.as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names.len(), 3, "app, app-dev and the reset's undo copy: {names:?}");
    // Kept for restoring: listed with --deleted, and back with restore.
    let gone = e.roll_json(&["search", "clusters", "list", "--deleted"]).await;
    assert_eq!(gone[0]["name"], "app-past", "{gone}");
    let id = gone[0]["id"].as_str().unwrap().to_string();
    let out = e.roll(&["search", "clusters", "restore", &id]).await;
    assert!(out.starts_with("restored app-past"), "{out}");
    assert!(e.control.get("app-past").await.is_ok());
    e.control.shutdown().await.unwrap();
}

/// `roll search keys`: a data key, printed once, works against the cluster, is listed, and
/// stops working once revoked.
#[tokio::test]
async fn api_keys() {
    let e = env().await;
    e.roll(&["search", "clusters", "create", "keyed"]).await;
    let out = e.roll(&["search", "keys", "create", "keyed", "ingest worker", "--expires-in", "1d"]).await;
    assert!(out.contains("data access") && out.contains("(shown once)") && out.contains("expires"), "{out}");
    let key = field(&out, "api_key");
    let url = out.lines().find_map(|l| l.strip_prefix("ELASTICSEARCH_URL=")).and_then(|r| r.split_whitespace().next()).unwrap().to_string();
    let http = reqwest::Client::new();
    let put = |id: &str| http.put(format!("{url}/notes/_doc/{id}")).header("Authorization", format!("ApiKey {key}")).json(&serde_json::json!({"t": id})).send();
    assert_eq!(put("1").await.unwrap().status().as_u16(), 201);
    let out = e.roll(&["search", "keys", "list", "keyed"]).await;
    assert!(out.contains("ingest worker") && out.contains("data") && !out.contains(&key), "{out}");
    let listed = e.roll_json(&["search", "keys", "list", "keyed"]).await;
    let id = listed[0]["id"].as_str().unwrap().to_string();
    assert_eq!(e.roll(&["search", "keys", "revoke", "keyed", &id]).await.trim(), format!("revoked {id}"));
    assert_eq!(put("2").await.unwrap().status().as_u16(), 401);
    assert_eq!(e.roll(&["search", "keys", "list", "keyed"]).await.trim(), "no keys");

    // An OpenSearch-flavor cluster's key is an internal user: a username and password, shown once.
    e.roll(&["search", "clusters", "create", "oskeyed", "--flavor", "opensearch"]).await;
    let out = e.roll(&["search", "keys", "create", "oskeyed", "os worker"]).await;
    let (user, pw) = (field(&out, "username"), field(&out, "password"));
    assert!(user.ends_with("@oskeyed") && out.contains("OPENSEARCH_USERNAME="), "{out}");
    let put = http.put(format!("{url}/notes/_doc/1")).basic_auth(&user, Some(&pw)).json(&serde_json::json!({"t": 1})).send().await.unwrap();
    assert_eq!(put.status().as_u16(), 201);
    let listed = e.roll_json(&["search", "keys", "list", "oskeyed"]).await;
    let id = listed[0]["id"].as_str().unwrap().to_string();
    assert_eq!((listed[0]["name"].as_str(), listed[0]["access"].as_str()), (Some("os worker"), Some("data")), "{listed}");
    e.roll(&["search", "keys", "revoke", "oskeyed", &id]).await;
    assert_eq!(e.roll(&["search", "keys", "list", "oskeyed"]).await.trim(), "no keys");
}

/// Relevance tuning from the CLI: synonyms from a Solr-format file, a ruleset and its test, a
/// document added and deleted, an index setting, an explanation, a read-only key narrowed to one
/// index, then the ruleset and synonyms set listed and deleted.
#[tokio::test]
async fn relevance_tuning() {
    let e = env().await;
    e.roll(&["search", "clusters", "create", "shop"]).await;
    let file = e.home.join("synonyms.txt");
    std::fs::write(&file, "# furniture\ncouch, sofa\n").unwrap();
    e.roll(&["search", "synonyms", "put", "shop", "furniture", file.to_str().unwrap()]).await;
    let set = e.roll_json(&["search", "synonyms", "get", "shop", "furniture"]).await;
    assert_eq!(set["synonyms_set"][0]["synonyms"], "couch, sofa", "{set}");
    let index = r#"{"settings":{"analysis":{"filter":{"syn":{"type":"synonym_graph","synonyms_set":"furniture","updateable":true}},"analyzer":{"syn":{"tokenizer":"standard","filter":["lowercase","syn"]}}}},"mappings":{"properties":{"title":{"type":"text","search_analyzer":"syn"}}}}"#;
    e.roll(&["search", "index", "create", "shop", "items", index]).await;
    e.roll(&["search", "docs", "put", "shop", "items", "1", r#"{"title":"red sofa"}"#, "--refresh"]).await;
    let hits = e.roll_json(&["search", "index", "search", "shop", "items", "--q", "title:couch"]).await;
    assert_eq!(hits["hits"]["total"]["value"], 1, "{hits}");
    // A document under a new id, then deleted.
    let added = e.roll_json(&["search", "docs", "add", "shop", "items", r#"{"title":"blue couch"}"#, "--refresh"]).await;
    assert_eq!(added["result"], "created", "{added}");
    let blue = || e.roll_json(&["search", "index", "search", "shop", "items", "--q", "title:blue"]);
    assert_eq!(blue().await["hits"]["total"]["value"], 1);
    let out = e.roll(&["search", "docs", "delete", "shop", "items", added["_id"].as_str().unwrap(), "--refresh"]).await;
    assert!(out.contains("\"result\" : \"deleted\""), "{out}");
    assert_eq!(blue().await["hits"]["total"]["value"], 0);
    let out = e.roll(&["search", "explain", "shop", "items", "1", "--q", "title:couch"]).await;
    assert!(out.contains("\"matched\" : true"), "{out}");
    e.roll(&["search", "rules", "put", "shop", "promos", r#"[{"rule_id":"r","type":"pinned","criteria":[{"type":"exact","metadata":"q","values":["sofa"]}],"actions":{"ids":["1"]}}]"#]).await;
    let t = e.roll_json(&["search", "rules", "test", "shop", "promos", "q=sofa"]).await;
    assert_eq!(t["total_matched_rules"], 1, "{t}");
    e.roll(&["search", "indices", "settings", "set", "shop", "items", "index.roll.suggestions.enabled=true"]).await;
    let s = e.roll_json(&["search", "indices", "settings", "get", "shop", "items"]).await;
    assert_eq!(s["items"]["settings"]["index"]["roll"]["suggestions"]["enabled"], "true", "{s}");
    let out = e.roll_with(&["search", "indices", "settings", "set", "shop", "items", "index.roll.suggestions.source=items"], None).await;
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stdout).contains("private setting"), "{out:?}");
    let out = e.roll(&["search", "keys", "create", "shop", "web", "--read-only", "--indices", "items"]).await;
    assert!(out.contains("read access to items"), "{out}");
    let key = field(&out, "api_key");
    let url = out.lines().find_map(|l| l.strip_prefix("ELASTICSEARCH_URL=")).and_then(|r| r.split_whitespace().next()).unwrap().to_string();
    let http = reqwest::Client::new();
    let auth = format!("ApiKey {key}");
    assert_eq!(http.post(format!("{url}/items/_search")).header("Authorization", &auth).json(&serde_json::json!({})).send().await.unwrap().status().as_u16(), 200);
    assert_eq!(http.put(format!("{url}/items/_doc/2")).header("Authorization", &auth).json(&serde_json::json!({"t": 1})).send().await.unwrap().status().as_u16(), 403);
    // Listed, and deleted: a ruleset at once, a synonyms set once no analyzer uses it.
    let rules = e.roll_json(&["search", "rules", "list", "shop"]).await;
    assert_eq!(rules["results"][0]["ruleset_id"], "promos", "{rules}");
    e.roll(&["search", "rules", "delete", "shop", "promos"]).await;
    assert_eq!(e.roll_json(&["search", "rules", "list", "shop"]).await["count"], 0);
    let sets = e.roll_json(&["search", "synonyms", "list", "shop"]).await;
    assert_eq!((&sets["results"][0]["synonyms_set"], &sets["results"][0]["count"]), (&serde_json::json!("furniture"), &serde_json::json!(1)), "{sets}");
    let out = e.roll_with(&["search", "synonyms", "delete", "shop", "furniture"], None).await;
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stdout).contains("items"), "a set the items analyzer uses: {out:?}");
    e.roll(&["search", "index", "delete", "shop", "items"]).await;
    e.roll(&["search", "synonyms", "delete", "shop", "furniture"]).await;
    assert_eq!(e.roll_json(&["search", "synonyms", "list", "shop"]).await["count"], 0);
}

/// `roll search inference`: the built-in endpoints are listed, a create without a key in the
/// environment stops before anything is sent (the key never goes on the command line), an
/// endpoint is tested on some text, and an unknown endpoint is named.
#[tokio::test]
async fn inference_endpoints() {
    let e = env().await;
    e.roll(&["search", "clusters", "create", "sem"]).await;
    let out = e.roll(&["search", "inference", "list", "sem"]).await;
    assert!(out.contains(".elser-2-elasticsearch") && out.contains("built in"), "{out}");
    let out = e.roll_with(&["search", "inference", "create", "sem", "emb", "--model", "m", "--api-key-env", "ROLL_TEST_NO_SUCH_KEY"], None).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("set ROLL_TEST_NO_SUCH_KEY"), "{out:?}");
    // `test` runs an endpoint on some text: an embedding's size.
    let endpoint = r#"{"service":"text_embedding_test_service","service_settings":{"model":"m","dimensions":4,"similarity":"cosine","api_key":"fake-key"}}"#;
    e.roll(&["search", "request", "sem", "PUT", "/_inference/text_embedding/emb", endpoint]).await;
    let out = e.roll(&["search", "inference", "test", "sem", "emb", "rolling hills"]).await;
    assert_eq!(out.trim(), "4 dimensions");
    let out = e.roll_with(&["search", "inference", "delete", "sem", "nope"], None).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("nope"), "{out:?}");
}

/// `roll search chat`: a profile made over an index, then a question streamed through the
/// control route with its sources listed (the cited one marked), and the answer object with
/// `--json`. The test plugin's streaming service answers with its messages in capitals, roll's
/// rules included, so `[1]` is cited, and the question's URL split by tabs prints split.
#[tokio::test]
async fn chat_answers_with_sources() {
    let e = env().await;
    e.roll(&["search", "clusters", "create", "kb"]).await;
    let endpoint = r#"{"service":"streaming_completion_test_service","service_settings":{"model":"m","api_key":"fake-key"}}"#;
    e.roll(&["search", "request", "kb", "PUT", "/_inference/chat_completion/cc", endpoint]).await;
    e.roll(&["search", "request", "kb", "PUT", "/articles", r#"{"mappings":{"properties":{"title":{"type":"text"},"body":{"type":"text"}}}}"#]).await;
    e.roll(&["search", "request", "kb", "PUT", "/articles/_doc/pw?refresh=true", r#"{"title":"Resetting a password","body":"Open Settings and choose Reset password."}"#]).await;
    let out = e.roll(&["search", "chat", "profiles", "create", "kb", "help", "--index", "articles", "--inference-id", "cc", "--field", "title"]).await;
    assert!(out.contains("chat profile help on kb"), "{out}");
    assert!(e.roll(&["search", "chat", "profiles", "list", "kb"]).await.contains("index articles"));
    let out = e.roll(&["search", "chat", "kb", "help", "how do I reset my password? see http\t:/\t/16843009/x"]).await;
    // Markdown's characters arrive as entities and print as themselves, and what the sanitizer
    // kept apart stays apart in the terminal (a tab isn't dropped between `http` and `:`).
    assert!(out.contains("YOU ANSWER THE USER'S QUESTION") && out.contains("LIKE [1] OR [2][3]") && !out.contains("&#91;") && out.contains("*[1] articles/pw  Resetting a password"), "{out}");
    assert!(out.contains("16843009/X") && !out.to_lowercase().contains("http://"), "{out}");
    let v = e.roll_json(&["search", "chat", "kb", "help", "how do I reset my password?"]).await;
    assert_eq!((v["cited"].clone(), v["sources"][0]["_id"].clone(), v["finish_reason"].clone()), (serde_json::json!([1]), serde_json::json!("pw"), serde_json::json!("stop")), "{v}");
    e.roll(&["search", "chat", "profiles", "delete", "kb", "help"]).await;
}

/// `roll search crawler import`: an Open Crawler YAML file becomes a `roll_web_crawler` connector
/// (the domain's `auth` in the sealed fields, the rest in the active snippet), and every key it
/// drops is named, never its value; two credentialed domains are refused.
#[tokio::test]
async fn crawler_import_reads_an_open_crawler_config() {
    let e = env_with(|c| c.sealer = search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef-cli-crawler")).await;
    e.roll(&["search", "clusters", "create", "site"]).await;
    let yml = e.home.join("crawler.yml");
    std::fs::write(
        &yml,
        "output_sink: elasticsearch\noutput_index: docs\nmax_crawl_depth: 3\nsitemap_discovery_disabled: yes\nmax_title_size: 500\nlog_level: debug\n\
         elasticsearch:\n  host: https://es.example\n  api_key: es-key-5521\n\
         domains:\n  - url: https://docs.example.com\n    seed_urls: [https://docs.example.com/start]\n    crawl_rules:\n      - {policy: deny, type: begins, pattern: /private}\n\
         \x20   auth: {type: raw, header: 'Bearer crawl-token-8812'}\n    extraction_rulesets: [{url_filters: [{type: begins, pattern: /guide}], rules: [{action: extract, field_name: author, selector: '.author', join_as: string, source: html}]}]\n  - url: https://blog.example.com\n",
    )
    .unwrap();
    let out = e.roll(&["search", "crawler", "import", "site", yml.to_str().unwrap()]).await;
    assert!(out.contains("connector  docs") && out.contains("index      content-docs"), "{out}");
    let dropped = out.lines().find(|l| l.starts_with("dropped")).unwrap_or_default();
    for k in ["output_sink", "log_level", "elasticsearch.host", "elasticsearch.api_key"] {
        assert!(dropped.contains(k), "{k}: {out}");
    }
    assert!(!out.contains("es-key-5521") && !out.contains("crawl-token-8812"), "{out}");
    let c = e.roll_json(&["search", "request", "site", "GET", "/_connector/docs"]).await;
    let c: Value = serde_json::from_str(c["body"].as_str().unwrap()).unwrap();
    assert_eq!((c["service_type"].as_str(), c["is_native"].as_bool()), (Some("roll_web_crawler"), Some(true)));
    let cfg = &c["configuration"];
    assert_eq!((cfg["auth_header"]["value"].as_str(), cfg["auth_origin"]["value"].as_str()), (Some("********"), Some("https://docs.example.com")));
    assert_eq!(cfg["urls"]["value"].as_str(), Some("https://docs.example.com/start,https://blog.example.com/"));
    assert_eq!(cfg["sitemap_discovery"]["value"].as_bool(), Some(false));
    let active = &c["filtering"][0]["active"]["advanced_snippet"]["value"];
    assert_eq!((active["domains"][0]["crawl_rules"][0]["pattern"].as_str(), active["max_title_size"].as_i64()), (Some("/private"), Some(500)), "{c}");
    assert!(active["domains"][0].get("auth").is_none());
    assert_eq!(active["domains"][0]["extraction_rulesets"][0]["rules"][0]["selector"].as_str(), Some(".author"), "extraction rules carried over: {c}");

    std::fs::write(&yml, "domains:\n  - url: https://a.example\n    auth: {type: basic, username: u, password: p}\n  - url: https://b.example\n    auth: {type: basic, username: u, password: p}\n").unwrap();
    let out = e.roll_with(&["search", "crawler", "import", "site", yml.to_str().unwrap()], None).await;
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("both have credentials"), "{out:?}");
}

/// `roll search index create --preset app` (docs/search/guides/app-search.md): JSON pushed with no
/// mapping is found with a typo and with facets through the search application, by a browser key
/// `roll search browser-keys create` made for it and printed once.
#[tokio::test]
async fn an_app_preset_index_is_searchable_from_a_browser_key() {
    let e = env().await;
    e.roll(&["search", "clusters", "create", "store"]).await;
    let out = e.roll(&["search", "index", "create", "store", "products", "--preset", "app"]).await;
    assert!(out.contains("application  products-search"), "{out}");
    let docs = e.home.join("products.ndjson");
    std::fs::write(&docs, "{\"index\":{\"_id\":\"1\"}}\n{\"name\":\"Laptop Pro 14\",\"brand\":\"Acme\"}\n{\"index\":{\"_id\":\"2\"}}\n{\"name\":\"Desk lamp\",\"brand\":\"Kite\"}\n").unwrap();
    e.roll(&["search", "index", "bulk", "store", "products", &format!("@{}", docs.display()), "--refresh"]).await;
    let out = e.roll(&["search", "browser-keys", "create", "store", "storefront", "--application", "products-search"]).await;
    assert!(out.contains("(shown once"), "{out}");
    let key = field(&out, "api_key");
    let url = out.lines().find_map(|l| l.split_whitespace().find(|w| w.starts_with("http"))).unwrap().to_string();
    let v: Value = reqwest::Client::new().post(&url).header("Authorization", format!("ApiKey {key}")).json(&serde_json::json!({"params": {"q": "laptp", "facets": ["brand"]}})).send().await.unwrap().json().await.unwrap();
    assert_eq!(v["hits"]["hits"][0]["_id"], "1", "{v}");
    assert_eq!(v["aggregations"]["brand"]["buckets"][0]["key"], "Acme", "{v}");
}

/// `roll search migrate --from meilisearch`: the source listed, a dry run naming what didn't
/// map, then the copy followed to its end with `--wait`. The key comes from the environment and
/// is printed nowhere.
#[tokio::test]
async fn migrate_from_meilisearch() {
    const KEY: &str = "meili-cli-KEY-5550123";
    async fn fake(uri: axum::http::Uri, headers: axum::http::HeaderMap) -> axum::response::Response {
        use axum::response::IntoResponse;
        if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(&format!("Bearer {KEY}")) {
            return (axum::http::StatusCode::FORBIDDEN, axum::Json(serde_json::json!({ "message": "invalid key" }))).into_response();
        }
        let docs = [serde_json::json!({ "sku": "a1", "title": "Kettle" }), serde_json::json!({ "sku": "a2", "title": "Teapot" })];
        let v = match uri.path() {
            "/indexes" => serde_json::json!({ "results": [{ "uid": "items", "primaryKey": "sku" }], "total": 1 }),
            "/stats" => serde_json::json!({ "indexes": { "items": { "numberOfDocuments": 2 } } }),
            "/version" => serde_json::json!({ "pkgVersion": "1.12.0" }),
            "/indexes/items" => serde_json::json!({ "uid": "items", "primaryKey": "sku" }),
            "/indexes/items/settings" => serde_json::json!({ "searchableAttributes": ["title"], "rankingRules": ["words", "typo", "proximity", "attribute", "sort", "exactness"], "dictionary": ["e.g."] }),
            "/indexes/items/documents" => {
                let offset: usize = uri.query().and_then(|q| q.split('&').find_map(|p| p.strip_prefix("offset="))).and_then(|n| n.parse().ok()).unwrap_or(0);
                serde_json::json!({ "results": docs.iter().skip(offset).collect::<Vec<_>>(), "total": 2 })
            }
            _ => return axum::http::StatusCode::NOT_FOUND.into_response(),
        };
        axum::Json(v).into_response()
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, axum::Router::new().fallback(fake)).await });
    let e = env_with(|c| c.node_settings.push((search_control::REINDEX_ALLOW_PRIVATE.into(), "true".into()))).await;
    e.roll(&["search", "clusters", "create", "shop"]).await;
    let roll = async |args: &[&str]| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        cmd.arg("--api").arg(&e.api).args(args).env_remove("ROLL_API_URL").env("MEILISEARCH_API_KEY", KEY);
        let out = tokio::task::spawn_blocking(move || cmd.output().unwrap()).await.unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && !text.contains(KEY), "{args:?}: {text}");
        text
    };
    let base = ["search", "migrate", "shop", "--from", "meilisearch", "--host", host.as_str()];
    let listed = roll(&base).await;
    assert!(listed.starts_with("items ") && listed.contains("2 docs"), "{listed}");
    let planned = roll(&[&base[..], &["--index", "items=products", "--dry-run"][..]].concat()).await;
    assert!(planned.contains("sku as _id") && planned.contains("not mapped: setting dictionary"), "{planned}");
    let copied = roll(&[&base[..], &["--index", "items=products", "--size", "1", "--wait"][..]].concat()).await;
    assert!(copied.contains("items -> products: done, 2 documents"), "{copied}");
    let out = e.roll(&["search", "request", "shop", "GET", "/products/_doc/a2"]).await;
    assert!(out.contains("\"title\" : \"Teapot\""), "{out}");
}

/// Relevance in CI: judged queries from a CSV, two configurations compared, and
/// `--fail-on-worse` failing the run when the candidate scores below the baseline.
#[tokio::test]
async fn evaluate_gates_a_relevance_change() {
    let e = env().await;
    e.roll(&["search", "clusters", "create", "judged"]).await;
    e.roll(&["search", "docs", "put", "judged", "goods", "0", r#"{"title":"sofa","desc":"a red couch"}"#, "--refresh"]).await;
    e.roll(&["search", "docs", "put", "judged", "goods", "1", r#"{"title":"couch","desc":"a blue chair"}"#, "--refresh"]).await;
    let judgments = e.home.join("judgments.csv");
    std::fs::write(&judgments, "query,doc_id,rating\ncouch,0,3\ncouch,1,0\n").unwrap();
    let (title, desc) = (e.home.join("title.json"), e.home.join("desc.json"));
    std::fs::write(&title, r#"{"request":{"query":{"match":{"title":"{{query}}"}}}}"#).unwrap();
    std::fs::write(&desc, r#"{"request":{"query":{"match":{"desc":"{{query}}"}}}}"#).unwrap();
    let at = |p: &std::path::Path| format!("@{}", p.display());
    let (j, t, d) = (at(&judgments), at(&title), at(&desc));
    let out = e.roll(&["search", "index", "evaluate", "judged", "goods", "--judgments", &j, "--config", &t, "--config", &d, "--fail-on-worse"]).await;
    assert!(out.contains("desc against title: +") && out.contains("1 better"), "{out}");
    // The same judgments kept in the cluster as a list, evaluated by name.
    e.roll(&["search", "judgments", "put", "judged", "couch", &j]).await;
    let lists = e.roll(&["search", "judgments", "list", "judged"]).await;
    assert!(lists.contains("\"roll-judgments-couch\"") && lists.contains("\"ratings\": 2"), "{lists}");
    let out = e.roll_with(&["search", "index", "evaluate", "judged", "goods", "--judgments-list", "couch", "--config", &d, "--config", &t, "--fail-on-worse"], None).await;
    assert!(!out.status.success(), "a worse candidate fails the run: {out:?}");
}

/// `roll search export`: the collector's key read from stdin (never an argument) and never
/// printed back, a test the collector refuses fails with its words, a batch it refuses held until
/// skipped, a second target whose URL is used as is and takes OTLP's protobuf listed beside the
/// first (which keeps JSON), and each removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn export_pushes_to_a_collector_and_skips_a_refused_batch() {
    const KEY: &str = "Bearer collector-key-0123456789";
    // A collector that answers with `status` and keeps the headers it was sent.
    let status = Arc::new(std::sync::Mutex::new(400u16));
    let seen: Arc<std::sync::Mutex<Vec<Option<String>>>> = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/otlp", listener.local_addr().unwrap());
    let (says, keep) = (status.clone(), seen.clone());
    let router = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
        keep.lock().unwrap().push(headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_string));
        let code = axum::http::StatusCode::from_u16(*says.lock().unwrap()).unwrap();
        async move { (code, r#"{"message":"bad attribute"}"#) }
    });
    tokio::spawn(async move { axum::serve(listener, router).await });
    let e = env_with(|c| c.exports_allow_private = true).await;
    e.roll(&["search", "clusters", "create", "app"]).await;
    let id = e.control.get("app").await.unwrap().id;
    assert!(e.roll(&["search", "export", "get", "app"]).await.starts_with("no export"));

    let out = e.roll_with(&["search", "export", "set", "app", "--url", &base, "--streams", "slowlog", "--header-file", "-"], Some(&format!("# the collector's key\nAuthorization: {KEY}\n"))).await;
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout.contains("headers  authorization (values never shown)") && !stdout.contains("collector-key"), "{stdout}");

    // The test goes with the key; the collector's refusal fails the command, in its words.
    let out = e.roll_with(&["search", "export", "test", "app"], None).await;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && stderr.contains("the test failed") && stderr.contains("400"), "{stderr}");
    assert_eq!(seen.lock().unwrap().last().cloned().flatten().as_deref(), Some(KEY));

    // A slow log entry the collector refuses holds the stream until it's skipped.
    let later = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 600_000;
    let entry = serde_json::json!({ "log.level": "WARN", "log.logger": "index.search.slowlog.query", "elasticsearch.slowlog.took": "1ms" }).to_string();
    e.control.store.record_slowlog(&id, &[(later - 300_000, entry)]).await.unwrap();
    e.control.deliver_exports_at(later).await;
    let out = e.roll(&["search", "export", "get", "app"]).await;
    assert!(out.contains("status   failing") && out.contains("slowlog  held") && out.contains("last error:"), "{out}");
    let out = e.roll(&["search", "export", "skip", "app", "slowlog"]).await;
    assert!(out.starts_with("skipped 1 record of slowlog"), "{out}");
    let v = e.roll_json(&["search", "export", "get", "app"]).await;
    assert_eq!((&v["export"]["status"], &v["export"]["streams"]["slowlog"]["state"]), (&serde_json::json!("ok"), &serde_json::json!("ok")), "{v}");

    // A second target, its URL used as is (one signal's intake), read and removed by name.
    let out = e.roll_with(&["search", "export", "set", "app", "--target", "dd-metrics", "--exact", "--url", &format!("{base}/api/v2/otlp"), "--streams", "metrics", "--encoding", "protobuf", "--no-headers"], None).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = e.roll(&["search", "export", "get", "app"]).await;
    assert!(out.contains("target   default") && out.contains("target   dd-metrics") && out.contains("/otlp/api/v2/otlp (as is)"), "{out}");
    // Each target's own encoding: the first was set without one, so it sends JSON.
    let v = e.roll_json(&["search", "export", "get", "app"]).await;
    assert_eq!(v["targets"].as_array().unwrap().iter().map(|t| (t["name"].as_str().unwrap(), t["encoding"].as_str().unwrap())).collect::<Vec<_>>(), [("default", "json"), ("dd-metrics", "protobuf")], "{v}");
    assert!(out.contains("encoding json") && out.contains("encoding protobuf"), "{out}");
    assert!(e.roll(&["search", "export", "delete", "app", "--target", "dd-metrics"]).await.starts_with("export target dd-metrics of app removed"));
    assert!(e.roll(&["search", "export", "delete", "app"]).await.starts_with("export target default of app removed"));
    assert!(e.roll(&["search", "export", "get", "app"]).await.starts_with("no export"));
    e.control.shutdown().await.unwrap();
}
