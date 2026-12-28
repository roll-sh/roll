//! roll secrets' links to the products rolld serves (docs/secrets.md, "Links"): the real rolld with
//! each product in process. For every product a key is linked to a resource on the project's
//! canvas, the value it resolves to works with the product's own client (or is the product's own
//! credential), and a rotation is followed: a live link reads the product's new password, a managed
//! one gets a new credential and the old one stops working once its retired lease is revoked.
//!
//! Postgres runs its computes in Docker, so it's linked only with `ROLL_SECRETS_DOCKER=1`
//! (`pnpm test:secrets --docker`) and skipped otherwise.
//!
//! And a sealed start (`ROLL_SECRET_KEY_SEALED`): nothing that needs the deployment key runs until
//! its shares unseal the node.
//!
//! And roll apps (`ForApps`): what a service got from roll secrets is shown only as roll secrets
//! would show it to whoever asks.
//!
//! And reach (`ReachHolders`): the services that read a folder, and the ones an environment's delete
//! would break.

mod common;

use serde_json::{Value, json};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TOKEN: &str = "secrets-links-test-operator-token-0123456789";

struct Rolld {
    child: Child,
    started: common::Started,
    home: Arc<tempfile::TempDir>,
    api: String,
    /// roll search's HTTP address.
    search: String,
    http: reqwest::Client,
    docker: bool,
}

impl Drop for Rolld {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("rolld's stderr, last lines:\n{}", self.started.tail());
        }
        // SAFETY: kill(2) on the rolld this test started; a graceful stop takes its computes down.
        unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
        let stopping = Instant::now();
        while self.child.try_wait().ok().flatten().is_none() && stopping.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        if self.docker {
            let label = format!("label=roll.home={}", self.home.path().display());
            if let Ok(out) = Command::new("docker").args(["ps", "-aq", "--filter", &label]).output() {
                let ids: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(String::from).collect();
                if !ids.is_empty() {
                    let _ = Command::new("docker").args(["rm", "-fv"]).args(&ids).output();
                }
            }
            // Its projects' networks too: each holds a subnet of the host's.
            if let Ok(out) = Command::new("docker").args(["network", "ls", "-q", "--filter", &label]).output() {
                let ids: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(String::from).collect();
                if !ids.is_empty() {
                    let _ = Command::new("docker").args(["network", "rm"]).args(&ids).output();
                }
            }
        }
    }
}

impl Rolld {
    /// rolld with `products` on loopback ports of its own and an operator token (so the products' own
    /// credentials, not the operator's, decide their data planes).
    async fn start(products: &str, docker: bool) -> Rolld {
        Rolld::start_in(Arc::new(tempfile::tempdir().unwrap()), products, docker, &[], "/v1/info").await
    }

    /// [`Rolld::start`] in `home` with `env` set, started once `ready` answers a success.
    async fn start_in(home: Arc<tempfile::TempDir>, products: &str, docker: bool, env: &[(&str, &str)], ready: &str) -> Rolld {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rolld"));
        cmd.env_clear().env("RUST_LOG", "warn").env("ROLL_HOME", home.path());
        cmd.env("ROLL_ADMIN_TOKEN", TOKEN).env("ROLL_PRODUCTS", products).envs(env.iter().copied());
        // Without Docker, nothing on PATH: no product may need it.
        if docker {
            cmd.env("PATH", std::env::var("PATH").unwrap_or_default());
        } else {
            let empty = home.path().join("bin");
            std::fs::create_dir_all(&empty).unwrap();
            cmd.env("PATH", empty);
        }
        let started = common::on_any_port(&mut cmd, common::LISTENERS, home.path());
        if !docker {
            // It makes no network, and can't ask Docker which routes in its range are Docker's own:
            // a range no network is made in, or one of a test beside it keeps it from starting.
            cmd.env("ROLL_APPS_NETWORKS", "198.18.0.0/16");
        }
        let mut child = cmd.stdout(Stdio::null()).spawn().expect("rolld starts");
        // A sealed start writes it too: the API answers the unseal, the rest come once unsealed.
        let addrs = started.addrs(&mut child).await;
        let (api, search) = (addrs.url("api"), addrs.addr("search-http"));
        let mut r = Rolld { child, started, home, api, search, http: reqwest::Client::new(), docker };
        r.wait_for(ready).await;
        r
    }

    /// Until `path` answers a success.
    async fn wait_for(&mut self, path: &str) {
        let started = Instant::now();
        loop {
            if let Ok(a) = self.http.get(format!("{}{path}", self.api)).bearer_auth(TOKEN).send().await
                && a.status().is_success()
            {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "rolld didn't answer {path}");
            assert!(self.child.try_wait().unwrap().is_none(), "rolld exited");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// A route as the operator; anything but a success fails the test.
    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Value {
        let mut rb = self.http.request(method.clone(), format!("{}{path}", self.api)).bearer_auth(TOKEN);
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        let a = rb.send().await.unwrap();
        let status = a.status();
        let text = a.text().await.unwrap();
        assert!(status.is_success(), "{method} {path}: {status} {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    async fn get(&self, path: &str) -> Value {
        self.call(reqwest::Method::GET, path, None).await
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        self.call(reqwest::Method::POST, path, Some(body)).await
    }
}

/// A workspace project and its production environment in roll secrets.
struct Project<'a> {
    rolld: &'a Rolld,
    id: String,
}

impl Project<'_> {
    async fn new(rolld: &Rolld) -> Project<'_> {
        let p = rolld.post("/v1/workspace/projects", json!({ "name": "shop" })).await;
        Project { rolld, id: p["id"].as_str().unwrap().to_string() }
    }

    /// Puts the resource on the project's canvas and links `(key, field, mode)` to it.
    async fn link(&self, kind: &str, r#ref: &str, keys: &[(&str, &str, &str)]) {
        self.rolld.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/{kind}/{ref}", self.id), Some(json!({ "x": 0, "y": 0 }))).await;
        let ops: Vec<Value> = keys.iter().map(|(key, field, mode)| json!({ "op": "set", "key": key, "link": { "kind": kind, "ref": r#ref, "field": field, "mode": mode } })).collect();
        self.rolld.post(&format!("/v1/secrets/projects/{}/environments/production/changes", self.id), json!({ "ops": ops })).await;
    }

    async fn value(&self, key: &str) -> String {
        let v = self.rolld.get(&format!("/v1/secrets/projects/{}/environments/production/values?path=/", self.id)).await;
        v["values"][key].as_str().unwrap_or_else(|| panic!("{key} didn't resolve: {v}")).to_string()
    }

    async fn rotate(&self, key: &str) -> Value {
        self.rolld.post(&format!("/v1/secrets/projects/{}/environments/production/secrets/{key}/rotate", self.id), json!({})).await
    }

    /// Revokes the rotated-out credentials still waiting out their grace period now (the list keeps
    /// revoked leases, and ending one again is a 409).
    async fn revoke_retired(&self) {
        let leases = self.rolld.get(&format!("/v1/secrets/projects/{}/leases", self.id)).await;
        let retired: Vec<&str> = leases.as_array().unwrap().iter().filter(|l| l["kind"] == "retired" && l["revoked_at"].is_null()).map(|l| l["id"].as_str().unwrap()).collect();
        assert!(!retired.is_empty(), "a rotation retires the old credential: {leases}");
        for id in retired {
            self.rolld.call(reqwest::Method::DELETE, &format!("/v1/secrets/projects/{}/leases/{id}", self.id), None).await;
        }
    }
}

/// What `AUTH` with the URL's user and password answers on the URL's host (`+OK` when it logs in).
async fn redis_auth(url: &str) -> String {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let u = url::Url::parse(url).unwrap();
    let password = u.password().unwrap();
    let mut conn = tokio::net::TcpStream::connect((u.host_str().unwrap(), u.port().unwrap())).await.unwrap();
    let arg = |s: &str| format!("${}\r\n{s}\r\n", s.len());
    conn.write_all(format!("*3\r\n{}{}{}", arg("AUTH"), arg(u.username()), arg(password)).as_bytes()).await.unwrap();
    let mut line = String::new();
    tokio::io::BufReader::new(conn).read_line(&mut line).await.unwrap();
    line.trim_end().to_string()
}

/// Whether an AMQP connection with the URL's user and password opens.
async fn amqp_connects(url: &str) -> bool {
    let connect = lapin::Connection::connect(url, lapin::ConnectionProperties::default());
    matches!(tokio::time::timeout(Duration::from_secs(10), connect).await, Ok(Ok(_)))
}

async fn cql_logs_in(contact: &str, user: &str, password: &str) -> bool {
    use nosql_proto::client::{Client, ClientConfig};
    match Client::connect(ClientConfig::new(contact).credentials(user, password)).await {
        Ok(c) => c.query("SELECT release_version FROM system.local", nosql_proto::QueryParams::default()).await.is_ok(),
        Err(_) => false,
    }
}

async fn s3_puts(endpoint: &str, region: &str, key_id: &str, secret: &str) -> bool {
    use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
    let conf = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new(region.to_string()))
        .endpoint_url(endpoint)
        .force_path_style(true)
        .credentials_provider(Credentials::new(key_id, secret, None, None, "test"))
        .retry_config(aws_sdk_s3::config::retry::RetryConfig::disabled())
        .build();
    let put = aws_sdk_s3::Client::from_conf(conf).put_object().bucket("assets").key("k").body(b"v".to_vec().into()).send().await;
    put.is_ok()
}

/// One test, one rolld: every product's link and rotation, one after the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn links_resolve_to_working_credentials_and_follow_rotations_in_every_product() {
    let docker = std::env::var("ROLL_SECRETS_DOCKER").is_ok_and(|v| v == "1");
    let products = if docker { "postgres,apps,redis,streams,storage,nosql,search,queues" } else { "redis,streams,storage,nosql,search,queues" };
    let r = Rolld::start(products, docker).await;
    let p = Project::new(&r).await;

    // Streams (live bootstrap, a managed API key): the key reads the stream over HTTP until it's
    // rotated out and revoked.
    let st = r.post("/v1/streams", json!({ "name": "events" })).await;
    let sid = st["id"].as_str().unwrap();
    r.post(&format!("/v1/streams/{sid}/topics"), json!({ "name": "orders", "partitions": 1 })).await;
    p.link("stream", sid, &[("KAFKA_BROKERS", "bootstrap", "live"), ("KAFKA_USERNAME", "username", "managed"), ("KAFKA_PASSWORD", "password", "managed")]).await;
    assert_eq!(p.value("KAFKA_BROKERS").await, r.get(&format!("/v1/streams/{sid}")).await["bootstrap"].as_str().unwrap());
    let reads = |user: String, password: String| {
        let req = r.http.get(format!("{}/v1/streams/{sid}/topics/orders/records", r.api)).basic_auth(user, Some(password));
        async move { req.send().await.unwrap().status().as_u16() }
    };
    let old = (p.value("KAFKA_USERNAME").await, p.value("KAFKA_PASSWORD").await);
    assert_eq!(reads(old.0.clone(), old.1.clone()).await, 200);
    p.rotate("KAFKA_PASSWORD").await;
    let new = (p.value("KAFKA_USERNAME").await, p.value("KAFKA_PASSWORD").await);
    assert_ne!(new.0, old.0, "both keys of the pair rotate together");
    p.revoke_retired().await;
    assert_eq!((reads(new.0, new.1).await, reads(old.0, old.1).await), (200, 401));

    // Buckets (live endpoint and region, a managed access key limited to the bucket).
    r.post("/v1/storage/buckets", json!({ "name": "assets" })).await;
    p.link(
        "bucket",
        "assets",
        &[("AWS_ENDPOINT_URL", "endpoint", "live"), ("AWS_REGION", "region", "live"), ("AWS_ACCESS_KEY_ID", "access_key_id", "managed"), ("AWS_SECRET_ACCESS_KEY", "secret_access_key", "managed")],
    )
    .await;
    let (endpoint, region) = (p.value("AWS_ENDPOINT_URL").await, p.value("AWS_REGION").await);
    assert_eq!(endpoint, r.get("/v1/storage").await["endpoint"].as_str().unwrap());
    let old = (p.value("AWS_ACCESS_KEY_ID").await, p.value("AWS_SECRET_ACCESS_KEY").await);
    assert!(s3_puts(&endpoint, &region, &old.0, &old.1).await, "the linked key writes the bucket");
    p.rotate("AWS_SECRET_ACCESS_KEY").await;
    let new = (p.value("AWS_ACCESS_KEY_ID").await, p.value("AWS_SECRET_ACCESS_KEY").await);
    assert_ne!(new.0, old.0);
    p.revoke_retired().await;
    assert!(s3_puts(&endpoint, &region, &new.0, &new.1).await && !s3_puts(&endpoint, &region, &old.0, &old.1).await, "the new key writes and the revoked one doesn't");

    // NoSQL (live): the database's own credentials log in over CQL; rotating resets the password.
    let db = r.post("/v1/nosql/databases", json!({ "name": "app" })).await;
    let id = db["id"].as_str().unwrap();
    p.link("nosql", id, &[("CASSANDRA_CONTACT_POINTS", "cql", "live"), ("CASSANDRA_USERNAME", "username", "live"), ("CASSANDRA_PASSWORD", "password", "live")]).await;
    let (cql, user, password) = (p.value("CASSANDRA_CONTACT_POINTS").await, p.value("CASSANDRA_USERNAME").await, p.value("CASSANDRA_PASSWORD").await);
    assert_eq!(password, db["credentials"]["password"].as_str().unwrap());
    assert!(cql_logs_in(&cql, &user, &password).await, "the linked credentials log in");
    p.rotate("CASSANDRA_PASSWORD").await;
    let rotated = p.value("CASSANDRA_PASSWORD").await;
    assert_ne!(rotated, password);
    assert!(cql_logs_in(&cql, &user, &rotated).await && !cql_logs_in(&cql, &user, &password).await, "the new password logs in and the old one doesn't");

    // Search (live URL, a managed data API key; never the cluster's password).
    let sc = r.post("/v1/search/clusters", json!({ "name": "logs" })).await;
    let id = sc["id"].as_str().unwrap();
    p.link("search", id, &[("ELASTICSEARCH_URL", "url", "live"), ("ELASTICSEARCH_API_KEY", "api_key", "managed")]).await;
    let url = p.value("ELASTICSEARCH_URL").await;
    assert_eq!(url, sc["url"].as_str().unwrap());
    let searches = |key: String| {
        let req = r.http.post(format!("{url}/_search")).header("authorization", format!("ApiKey {key}")).json(&json!({}));
        async move { req.send().await.unwrap().status().as_u16() }
    };
    let old = p.value("ELASTICSEARCH_API_KEY").await;
    assert_eq!(searches(old.clone()).await, 200);
    p.rotate("ELASTICSEARCH_API_KEY").await;
    let new = p.value("ELASTICSEARCH_API_KEY").await;
    assert_ne!(new, old);
    p.revoke_retired().await;
    assert_eq!((searches(new).await, searches(old).await), (200, 401));
    // A link's `names` and `permission: read` narrow its key: it reads those indices only.
    let (owner, password) = (sc["username"].as_str().unwrap(), sc["password"].as_str().unwrap());
    for index in ["logs-app", "audit"] {
        let put = r.http.put(format!("{url}/{index}/_doc/1?refresh=true")).basic_auth(owner, Some(password)).json(&json!({ "m": "hi" })).send().await.unwrap();
        assert_eq!(put.status().as_u16(), 201);
    }
    let read_link = json!({ "kind": "search", "ref": id, "field": "api_key", "mode": "managed", "options": { "names": ["logs-app"], "permission": "read" } });
    r.post(&format!("/v1/secrets/projects/{}/environments/production/changes", p.id), json!({ "ops": [{ "op": "set", "key": "SEARCH_READ_KEY", "link": read_link }] })).await;
    let reader = p.value("SEARCH_READ_KEY").await;
    let send = |m: reqwest::Method, path: &str| {
        let req = r.http.request(m, format!("{url}{path}")).header("authorization", format!("ApiKey {reader}")).json(&json!({}));
        async move { req.send().await.unwrap().status().as_u16() }
    };
    assert_eq!(send(reqwest::Method::POST, "/logs-app/_search").await, 200);
    assert_eq!(send(reqwest::Method::PUT, "/logs-app/_doc/2").await, 403);
    assert_eq!(send(reqwest::Method::POST, "/audit/_search").await, 403);

    // Redis (live): the database's own URL logs in; rotating it resets the password and the
    // link reads the new one.
    let db = r.post("/v1/redis/databases", json!({ "name": "cache" })).await;
    let id = db["id"].as_str().unwrap();
    p.link("redis", id, &[("REDIS_URL", "url", "live")]).await;
    let url = p.value("REDIS_URL").await;
    assert_eq!(url, r.get(&format!("/v1/redis/databases/{id}")).await["redis_url"].as_str().unwrap());
    assert_eq!(redis_auth(&url).await, "+OK", "the linked URL logs in");
    p.rotate("REDIS_URL").await;
    let rotated = p.value("REDIS_URL").await;
    assert_ne!(rotated, url);
    assert_eq!(redis_auth(&rotated).await, "+OK", "the new password logs in");
    assert_ne!(redis_auth(&url).await, "+OK", "the old one doesn't");
    // The rotation is asked of roll Redis as whoever asks: a token that administers every
    // folder and nothing on Redis gets a 403, and the password stays.
    let rules = json!([{ "product": "secrets", "resources": "*", "actions": { "read": "allow", "write": "allow", "reveal": "allow", "admin": "allow" } }]);
    let token = r.post("/v1/access/tokens", json!({ "name": "folder-admin", "rules": rules })).await["token"].as_str().unwrap().to_string();
    let a = r.http.post(format!("{}/v1/secrets/projects/{}/environments/production/secrets/REDIS_URL/rotate", r.api, p.id)).bearer_auth(&token).json(&json!({})).send().await.unwrap();
    assert_eq!(a.status().as_u16(), 403, "{}", a.text().await.unwrap());
    assert_eq!(p.value("REDIS_URL").await, rotated, "a refused rotation keeps the password");
    // A new password straight from roll Redis cuts every client: admin on the database, and reveal
    // for the answer. `reveal` alone (who reads its URL) is refused at the gate, `admin` alone by
    // roll Redis, before anything changes.
    let on_redis = |actions: Value| {
        let rules = json!([{ "product": "redis", "resources": "*", "actions": actions }]);
        let (r, id) = (&r, id.to_string());
        async move {
            let token = r.post("/v1/access/tokens", json!({ "name": "redis-rotator", "rules": rules })).await["token"].as_str().unwrap().to_string();
            r.http.post(format!("{}/v1/redis/databases/{id}/password", r.api)).bearer_auth(&token).json(&json!({})).send().await.unwrap().status().as_u16()
        }
    };
    assert_eq!(on_redis(json!({ "read": "allow", "reveal": "allow" })).await, 403, "reveal alone");
    assert_eq!(on_redis(json!({ "read": "allow", "admin": "allow" })).await, 403, "admin alone");
    assert_eq!(p.value("REDIS_URL").await, rotated, "a refused rotation keeps the password");
    assert_eq!(on_redis(json!({ "read": "allow", "admin": "allow", "reveal": "allow" })).await, 200, "admin and reveal");
    assert_ne!(p.value("REDIS_URL").await, rotated, "the link follows the new password");

    // Queues (a managed user of its own on the vhost). `…/credentials` naming that user would
    // re-password it and widen it to the whole vhost: admin, and reveal for the answer. Refused,
    // the link's URL still connects. The vhost's own user is minted with reveal; a new password
    // for it, once it exists, is admin too.
    r.post("/v1/queues/vhosts", json!({ "name": "orders" })).await;
    p.link("queue", "orders", &[("AMQP_URL", "url", "managed"), ("AMQP_USER", "username", "managed")]).await;
    let (amqp, user) = (p.value("AMQP_URL").await, p.value("AMQP_USER").await);
    assert!(amqp_connects(&amqp).await, "the linked URL connects");
    let on_queues = |actions: Value, body: Value| {
        let rules = json!([{ "product": "queues", "resources": "*", "actions": actions }]);
        let r = &r;
        async move {
            let token = r.post("/v1/access/tokens", json!({ "name": "queues-rotator", "rules": rules })).await["token"].as_str().unwrap().to_string();
            r.http.post(format!("{}/v1/queues/vhosts/orders/credentials", r.api)).bearer_auth(&token).json(&body).send().await.unwrap().status().as_u16()
        }
    };
    let reveal = json!({ "read": "allow", "reveal": "allow" });
    let both = json!({ "read": "allow", "reveal": "allow", "admin": "allow" });
    assert_eq!(on_queues(reveal.clone(), json!({ "user": user })).await, 403, "reveal alone, naming the link's user");
    assert_eq!(on_queues(json!({ "read": "allow", "admin": "allow" }), json!({ "user": user })).await, 403, "admin alone");
    assert!(amqp_connects(&amqp).await, "a refused re-password keeps the link's password");
    assert_eq!(on_queues(reveal.clone(), json!({})).await, 200, "the vhost's own user, minted");
    assert_eq!(on_queues(reveal, json!({})).await, 403, "and re-passworded with reveal alone");
    assert_eq!(on_queues(both, json!({})).await, 200, "admin and reveal");

    if !docker {
        eprintln!("postgres: skipped (its computes run in Docker; ROLL_SECRETS_DOCKER=1 links it)");
        return;
    }
    // Postgres (the branch's live URL, a managed role of its own): both connect, neither as the
    // project's superuser; a rotated-out role can't once it's revoked, and what it made stays
    // without becoming the superuser's.
    let pg = r.post("/v1/projects", json!({ "name": "shopdb" })).await;
    let pid = pg["id"].as_str().unwrap();
    // A table from before the link, the superuser's (the operator's own SQL).
    let endpoint = pg["branches"][0]["endpoint"]["id"].as_str().unwrap();
    r.post(&format!("/v1/endpoints/{endpoint}/query"), json!({ "sql": "CREATE TABLE before_link (id int)" })).await;
    // A superuser's event trigger whose body an app role wrote (the role owned its function
    // before roll kept those; the function is the superuser's again and the trigger enabled
    // again unread: pg-control takes one back and disables it), which makes the branch's own role
    // a superuser whenever a superuser's DDL fires it. Planted while the operator's SQL is still
    // the superuser's (nothing has put the database in a project yet; a link puts it on the
    // project's canvas), and live: the operator's own DDL fires it.
    let role = r.post(&format!("/v1/projects/{pid}/branches/main/app-role"), json!({})).await;
    let user = role["branch"]["id"].as_str().unwrap().to_string();
    let superuser_url = pg["branches"][0]["connection_uri"].as_str().unwrap().to_string();
    let quoted = format!("\"{}\"", user.replace('"', "\"\""));
    r.post(
        &format!("/v1/endpoints/{endpoint}/query"),
        json!({ "sql": format!("{}CREATE FUNCTION public.watch() RETURNS event_trigger LANGUAGE plpgsql AS $f$ BEGIN
            BEGIN ALTER ROLE {quoted} SUPERUSER; EXCEPTION WHEN OTHERS THEN NULL; END; END $f$; \
            CREATE EVENT TRIGGER watch ON ddl_command_end EXECUTE FUNCTION public.watch()", pg_control::roles::NO_TRIGGERS) }),
    )
    .await;
    let is_super = format!("SELECT rolsuper FROM pg_roles WHERE rolname = '{}'", user.replace('\'', "''"));
    r.post(&format!("/v1/endpoints/{endpoint}/query"), json!({ "sql": "CREATE TABLE by_operator (id int)" })).await;
    assert_eq!(pg_rows(&superuser_url, &is_super).await.unwrap(), [["t"]], "the planted trigger never fired, so nothing below would be tested");
    pg_rows(&superuser_url, &format!("{}ALTER ROLE {quoted} NOSUPERUSER", pg_control::roles::NO_TRIGGERS)).await.unwrap();
    assert_eq!(pg_rows(&superuser_url, &is_super).await.unwrap(), [["f"]]);
    p.link("postgres", pid, &[("DATABASE_URL", "url", "live"), ("PGUSER", "user", "live"), ("PGHOST", "host", "live"), ("APP_DATABASE_URL", "role_url", "managed")]).await;
    let (url, user) = (p.value("DATABASE_URL").await, p.value("PGUSER").await);
    let branches = r.get(&format!("/v1/projects/{pid}")).await["branches"].clone();
    let main = branches.as_array().unwrap().iter().find(|b| b["name"] == "main").unwrap();
    // The branch's own role's string: where the superuser's points, never its login.
    assert_eq!(url, main["app_connection_uri"].as_str().unwrap());
    let superuser = url::Url::parse(main["connection_uri"].as_str().unwrap()).unwrap();
    assert_eq!(p.value("PGHOST").await, superuser.host_str().unwrap());
    assert!(!url.contains(superuser.password().unwrap()) && user != superuser.username(), "the link hands out the superuser's login");
    assert!(pg_connects(&url, Duration::from_secs(90)).await, "the branch's URL connects");
    assert_eq!(pg_rows(&url, "SELECT rolname, rolsuper FROM pg_roles WHERE rolname = current_user").await.unwrap(), [[user.as_str(), "f"]]);
    assert!(pg_rows(&url, "COPY (SELECT 1) TO PROGRAM 'true'").await.is_err(), "the link's URL runs a program in the compute");
    // It owns the app's tables: the one from before the link, and what it makes.
    pg_rows(&url, "ALTER TABLE before_link ADD COLUMN note text; CREATE TABLE orders (id int)").await.unwrap();
    // Rotating the live link gives the branch's role a new password: the old URL logs in no more
    // and the new one does. No roll apps service links the database yet, so roll Postgres rotates
    // it, and the answer says who else must connect again.
    let rotated = p.rotate("DATABASE_URL").await;
    let was = url;
    let url = p.value("DATABASE_URL").await;
    assert_ne!(url, was);
    assert_eq!(p.value("PGUSER").await, user, "a rotation keeps the role");
    assert!(pg_connects(&url, Duration::from_secs(30)).await && !pg_connects(&was, Duration::ZERO).await, "the new password logs in and the old one doesn't");
    assert!(rotated["warnings"][0].as_str().unwrap().contains("no roll apps service links it"), "{rotated}");
    // pg-control's own route rotates it too while nothing of roll apps' runs with it.
    let direct = || async {
        let a = r.http.post(format!("{}/v1/projects/{pid}/branches/main/app-role", r.api)).bearer_auth(TOKEN).json(&json!({ "rotate": true })).send().await.unwrap();
        (a.status().as_u16(), a.text().await.unwrap())
    };
    let (st, body) = direct().await;
    assert_eq!(st, 200, "{body}");
    // Once a service links it, the rotation is roll apps' (which redeploys what runs with it):
    // the answer names the service.
    let svc = r.post("/v1/apps/services", json!({ "project": p.id, "name": "web", "source": { "kind": "upload" } })).await["id"].as_str().unwrap().to_string();
    r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{svc}/environments/production"), Some(json!({}))).await;
    r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{svc}/links/postgres/{pid}"), Some(json!({}))).await;
    // Not under a service's deployments by a direct call: roll apps' rotation redeploys them.
    let (st, body) = direct().await;
    assert!(st == 409 && body.contains(&svc) && body.contains("\"conflict\""), "{st} {body}");
    let rotated = p.rotate("DATABASE_URL").await;
    assert!(rotated["warnings"][0].as_str().unwrap().contains(&svc), "{rotated}");
    let (was, url) = (url, p.value("DATABASE_URL").await);
    assert_ne!(url, was);
    assert!(pg_connects(&url, Duration::from_secs(30)).await && !pg_connects(&was, Duration::ZERO).await, "roll apps' rotation changes the password too");
    let old = p.value("APP_DATABASE_URL").await;
    assert!(pg_connects(&old, Duration::from_secs(30)).await, "the role's URL connects");
    // The managed role reads and writes the app's table and migrates it, as no superuser either.
    pg_rows(&old, "INSERT INTO orders VALUES (1); ALTER TABLE orders ADD COLUMN note text").await.unwrap();
    assert_eq!(pg_rows(&old, "SELECT o.id, r.rolsuper FROM orders o, pg_roles r WHERE r.rolname = current_user").await.unwrap(), [["1", "f"]]);
    assert!(pg_rows(&old, "COPY (SELECT 1) TO PROGRAM 'true'").await.is_err(), "a managed role runs a program in the compute");
    pg_rows(&old, "CREATE TABLE made (id int); CREATE FUNCTION run(q text) RETURNS void LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN EXECUTE q; END $$").await.unwrap();
    // The trigger planted above (before the service linked the database): the rotation's new role
    // (`GRANT`) and the revoke (`REASSIGN`/`DROP OWNED`), roll's own SQL in process, fire none of it.
    p.rotate("APP_DATABASE_URL").await;
    let new = p.value("APP_DATABASE_URL").await;
    assert_ne!(new, old);
    assert_eq!(pg_rows(&url, &is_super).await.unwrap(), [["f"]], "issuing a role ran the app's event trigger function as the superuser");
    p.revoke_retired().await;
    assert_eq!(pg_rows(&url, &is_super).await.unwrap(), [["f"]], "revoking a role ran the app's event trigger function as the superuser");
    assert!(pg_connects(&new, Duration::from_secs(30)).await && !pg_connects(&old, Duration::ZERO).await, "the new role connects and the dropped one doesn't");
    // The dropped role's table and `SECURITY DEFINER` function are the database's owner role's,
    // so the function (anyone may call it) runs as no superuser.
    let owners = "SELECT r.rolname, r.rolsuper FROM pg_roles r WHERE r.oid IN ((SELECT relowner FROM pg_class WHERE relname = 'made'), (SELECT proowner FROM pg_proc WHERE proname = 'run'))";
    assert_eq!(pg_rows(&url, owners).await.unwrap(), [["roll_owner", "f"]]);
    assert!(pg_rows(&new, "SELECT run('COPY (SELECT 1) TO PROGRAM ''true''')").await.is_err(), "a program ran through the dropped role's function");
    // The dropped role's table is still the app's to change: by its own role and by the new one.
    pg_rows(&url, "ALTER TABLE made ADD COLUMN note text").await.unwrap();
    pg_rows(&new, "ALTER TABLE made ADD COLUMN more text").await.unwrap();
    // Now a service links the database: the operator's own DDL there runs as the branch's own
    // role (docs/members.md), so the trigger it fires makes nobody a superuser.
    r.post(&format!("/v1/endpoints/{endpoint}/query"), json!({ "sql": "CREATE TABLE by_operator_later (id int)" })).await;
    assert_eq!(pg_rows(&url, &is_super).await.unwrap(), [["f"]], "the operator's DDL on a linked database ran the planted trigger as the superuser");

    // A dynamic role on a branch deleted since ended with it: its lease ends (the sweeper never
    // retries it for good, so its environment can purge), and says why.
    let feature = r.post(&format!("/v1/projects/{pid}/branches"), json!({ "name": "feature" })).await;
    let link = json!({ "kind": "postgres", "ref": pid, "field": "role_url", "mode": "dynamic", "options": { "branch": "feature" } });
    r.post(&format!("/v1/secrets/projects/{}/environments/production/changes", p.id), json!({ "ops": [{ "op": "set", "key": "FEATURE_URL", "link": link }] })).await;
    let resolved = r.post(&format!("/v1/secrets/projects/{}/environments/production/resolve", p.id), json!({ "consumer": "app:web" })).await;
    let lease = resolved["leases"][0].as_str().unwrap_or_else(|| panic!("{resolved}")).to_string();
    r.call(reqwest::Method::DELETE, &format!("/v1/projects/{pid}/branches/{}", feature["branch"]["id"].as_str().unwrap()), None).await;
    r.call(reqwest::Method::DELETE, &format!("/v1/secrets/projects/{}/leases/{lease}", p.id), None).await;
    let audit = r.get(&format!("/v1/secrets/projects/{}/audit?action=lease.revoke", p.id)).await;
    assert!(audit.to_string().contains(&format!("{lease} ended with postgres {pid}: what it was issued on is gone")), "{audit}");
}

/// A Postgres project at home in a workspace project (here, on its canvas) has members, so the
/// operator's own SQL there runs as the branch's own role (docs/members.md): a role link's roles
/// are still made, renewed and dropped, by roll's own SQL in process (`SqlAs::Internal`), never
/// the console's route.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_homed_projects_role_link_is_issued_renewed_and_revoked() {
    if !std::env::var("ROLL_SECRETS_DOCKER").is_ok_and(|v| v == "1") {
        eprintln!("skipped: its computes run in Docker (ROLL_SECRETS_DOCKER=1)");
        return;
    }
    // The harness reads roll search's listener, so search runs every time.
    let r = Rolld::start("postgres,search", true).await;
    let p = Project::new(&r).await;
    let pg = r.post("/v1/projects", json!({ "name": "homed" })).await;
    let pid = pg["id"].as_str().unwrap().to_string();
    let endpoint = pg["branches"][0]["endpoint"]["id"].as_str().unwrap().to_string();
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/postgres/{pid}", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    // Homed: the operator's SQL isn't the superuser's there.
    let who = r.post(&format!("/v1/endpoints/{endpoint}/query"), json!({ "sql": "SELECT rolsuper FROM pg_roles WHERE rolname = current_user" })).await;
    assert_eq!(who["results"][0]["rows"][0][0], "f", "{who}");
    let link = json!({ "kind": "postgres", "ref": pid, "field": "role_url", "mode": "dynamic" });
    r.post(&format!("/v1/secrets/projects/{}/environments/production/changes", p.id), json!({ "ops": [{ "op": "set", "key": "ROLE_URL", "link": link }] })).await;
    let resolved = r.post(&format!("/v1/secrets/projects/{}/environments/production/resolve", p.id), json!({ "consumer": "app:web" })).await;
    let lease = resolved["leases"][0].as_str().unwrap_or_else(|| panic!("{resolved}")).to_string();
    let url = resolved["values"]["ROLE_URL"].as_str().unwrap().to_string();
    assert!(pg_connects(&url, Duration::from_secs(90)).await, "the issued role connects");
    r.post(&format!("/v1/secrets/projects/{}/leases/{lease}/renew", p.id), json!({})).await;
    r.call(reqwest::Method::DELETE, &format!("/v1/secrets/projects/{}/leases/{lease}", p.id), None).await;
    assert!(!pg_connects(&url, Duration::ZERO).await, "the revoked role still connects");
}

/// The rows `sql` returns over `url`, as text.
async fn pg_rows(url: &str, sql: &str) -> Result<Vec<Vec<String>>, tokio_postgres::Error> {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await?;
    tokio::spawn(conn);
    let rows = client.simple_query(sql).await?;
    Ok(rows
        .iter()
        .filter_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => Some((0..r.len()).map(|i| r.get(i).unwrap_or_default().to_string()).collect()),
            _ => None,
        })
        .collect())
}

/// A lease on a product that's off on this node (`ROLL_PRODUCTS`) isn't counted revoked: the
/// router's empty 404 says nothing about the key. The lease stays, Health shows it, and the key
/// is revoked once a node runs the product again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_isnt_revoked_while_its_product_is_off_on_the_node() {
    let home = Arc::new(tempfile::tempdir().unwrap());
    // The harness reads roll search's listener, so search runs every time.
    let r = Rolld::start_in(home.clone(), "streams,search", false, &[], "/v1/info").await;
    let p = Project::new(&r).await;
    let sid = r.post("/v1/streams", json!({ "name": "events" })).await["id"].as_str().unwrap().to_string();
    r.post(&format!("/v1/streams/{sid}/topics"), json!({ "name": "orders", "partitions": 1 })).await;
    let ops: Vec<Value> = [("KAFKA_USERNAME", "username"), ("KAFKA_PASSWORD", "password")].iter().map(|(key, field)| json!({ "op": "set", "key": key, "link": { "kind": "stream", "ref": sid, "field": field, "mode": "dynamic" } })).collect();
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/stream/{sid}", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    r.post(&format!("/v1/secrets/projects/{}/environments/production/changes", p.id), json!({ "ops": ops })).await;
    let resolved = r.post(&format!("/v1/secrets/projects/{}/environments/production/resolve", p.id), json!({ "consumer": "app:web" })).await;
    let lease = resolved["leases"][0].as_str().unwrap_or_else(|| panic!("{resolved}")).to_string();
    let (user, password) = (resolved["values"]["KAFKA_USERNAME"].as_str().unwrap().to_string(), resolved["values"]["KAFKA_PASSWORD"].as_str().unwrap().to_string());
    let project = p.id.clone();
    let reads = |r: &Rolld| {
        let req = r.http.get(format!("{}/v1/streams/{sid}/topics/orders/records", r.api)).basic_auth(&user, Some(&password));
        async move { req.send().await.unwrap().status().as_u16() }
    };
    assert_eq!(reads(&r).await, 200);
    drop(r);

    // Streams off: ending the lease fails and keeps it, and Health says so.
    let r = Rolld::start_in(home.clone(), "search", false, &[], "/v1/info").await;
    let ended = r.http.delete(format!("{}/v1/secrets/projects/{project}/leases/{lease}", r.api)).bearer_auth(TOKEN).send().await.unwrap();
    let (status, why) = (ended.status(), ended.text().await.unwrap());
    assert!(!status.is_success() && why.contains("isn't running on this node"), "{status} {why}");
    let leases = r.get(&format!("/v1/secrets/projects/{project}/leases")).await;
    let row = leases.as_array().unwrap().iter().find(|l| l["id"] == lease.as_str()).unwrap_or_else(|| panic!("{leases}"));
    assert!(row["revoked_at"].is_null(), "counted revoked while its key still works: {row}");
    let health = r.get(&format!("/v1/secrets/projects/{project}/health")).await;
    assert!(health.to_string().contains("revoke_failing"), "{health}");
    drop(r);

    // Streams back: the key still worked all along, and now it's revoked.
    let r = Rolld::start_in(home, "streams,search", false, &[], "/v1/info").await;
    assert_eq!(reads(&r).await, 200);
    r.call(reqwest::Method::DELETE, &format!("/v1/secrets/projects/{project}/leases/{lease}"), None).await;
    assert_eq!(reads(&r).await, 401);
}

/// A data copy's own role, on real computes (roll apps' `data copy`, end to end: the tools in a
/// container beside a deployed service, one roll Postgres copied into another). The source has
/// what a dump can carry in: a table, a `SECURITY DEFINER` function, an extension the copy's role
/// may not make. Afterwards the role is gone, and what it made is the database's owner role's
/// (`roll_owner`), never the project's superuser's: the function runs as no superuser for
/// whoever calls it, and both the link's own `DATABASE_URL` (the database's owner role) and the
/// app's own role (a managed `role_url`) change the table, with no deploy in between. A second
/// copy with an extension to make is refused while `public` holds a function of the app's: the
/// extension's script would run as the superuser among it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_data_copy_leaves_what_it_made_to_the_owner_role_and_the_apps_role_can_change_it() {
    if !std::env::var("ROLL_SECRETS_DOCKER").is_ok_and(|v| v == "1") {
        eprintln!("skipped: its computes and the copy's tools run in Docker (ROLL_SECRETS_DOCKER=1)");
        return;
    }
    // The service's containers, its network and that network's relays, removed by name whatever
    // happens, once rolld has stopped (it's declared first, so it's dropped last).
    struct Gone(std::sync::Mutex<Option<(String, String)>>);
    impl Drop for Gone {
        fn drop(&mut self) {
            let Some((service, network)) = self.0.lock().unwrap().take() else { return };
            let docker = |args: &[&str]| Command::new("docker").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
            let mut names: Vec<String> = docker(&["ps", "-a", "--filter", &format!("label=sh.roll.apps={service}"), "--format", "{{.Names}}"]).split_whitespace().map(String::from).collect();
            names.extend(docker(&["network", "inspect", &network, "-f", "{{range .Containers}}{{.Name}} {{end}}"]).split_whitespace().map(String::from));
            for name in names.iter().filter(|n| n.starts_with("roll-")) {
                docker(&["rm", "-f", "-v", name]);
            }
            docker(&["network", "rm", &network]);
        }
    }
    let gone = Gone(Default::default());
    // With search: the harness reads every rolld's search address.
    let r = Rolld::start("postgres,apps,search", true).await;
    let p = Project::new(&r).await;
    let (r, project) = (&r, p.id.as_str());
    let database = |name: &'static str| async move {
        let pg = r.post("/v1/projects", json!({ "name": name })).await;
        let id = pg["id"].as_str().unwrap().to_string();
        r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{project}/resources/postgres/{id}"), Some(json!({ "x": 0, "y": 0 }))).await;
        let branches = r.get(&format!("/v1/projects/{id}")).await["branches"].clone();
        let main = branches.as_array().unwrap().iter().find(|b| b["name"] == "main").unwrap().clone();
        (id, main["endpoint"]["id"].as_str().unwrap().to_string(), main["connection_uri"].as_str().unwrap().to_string())
    };
    let (_, old_endpoint, old_url) = database("olddb").await;
    let (new, new_endpoint, new_url) = database("shopdb").await;
    assert!(pg_connects(&old_url, Duration::from_secs(90)).await && pg_connects(&new_url, Duration::from_secs(90)).await, "both computes start");
    // One statement's first value, as the project's owner (the console's query route).
    let sql = |endpoint: String, sql: &'static str| async move {
        let a = r.post(&format!("/v1/endpoints/{endpoint}/query"), json!({ "sql": sql })).await;
        a["results"].as_array().and_then(|rs| rs.last()).and_then(|l| l["rows"][0][0].as_str()).unwrap_or_default().to_string()
    };
    // As the project's superuser, over its own login: the database is on a project's canvas, where
    // the console's SQL runs as the branch's own role (docs/members.md).
    pg_rows(
        &old_url,
        "CREATE EXTENSION pgcrypto; CREATE EXTENSION pg_stat_statements; \
         CREATE TABLE users (id int PRIMARY KEY, name text, token text DEFAULT encode(gen_random_bytes(8), 'hex')); INSERT INTO users SELECT g, 'user ' || g FROM generate_series(1, 40) g; \
         CREATE FUNCTION runs_as() RETURNS text LANGUAGE sql SECURITY DEFINER AS $f$ SELECT current_user || ' ' || current_setting('is_superuser') $f$;",
    )
    .await
    .unwrap();

    // The app's own role on the new database, and a role that may only read it: roll secrets'
    // managed links, which the service gets as the project's secrets.
    r.post(
        &format!("/v1/secrets/projects/{}/environments/production/changes", p.id),
        json!({ "ops": [
            { "op": "set", "key": "APP_DATABASE_URL", "link": { "kind": "postgres", "ref": new, "field": "role_url", "mode": "managed" } },
            { "op": "set", "key": "REPORTS_DATABASE_URL", "link": { "kind": "postgres", "ref": new, "field": "role_url", "mode": "managed", "options": { "permission": "read" } } },
        ] }),
    )
    .await;
    let (app_url, reports_url) = (p.value("APP_DATABASE_URL").await, p.value("REPORTS_DATABASE_URL").await);
    assert!(pg_connects(&app_url, Duration::from_secs(30)).await && pg_connects(&reports_url, Duration::from_secs(30)).await);
    // Neither link's role holds a predefined role: the roles' verifiers stay the superuser's.
    for url in [&app_url, &reports_url] {
        let read = pg_rows(url, "SELECT rolpassword FROM pg_authid").await.unwrap_err().to_string();
        assert!(read.contains("permission denied") || read.contains("db error"), "{read}");
    }

    // A service linked to the new database, deployed (the copy runs on its network).
    let start = "mkdir -p /tmp/w; httpd -f -p $PORT -h /tmp/w";
    let svc = r
        .post("/v1/apps/services", json!({ "project": p.id, "name": "web", "source": { "kind": "image", "image": "busybox:1.37" }, "run": { "port": 8080, "start": start, "memory_mb": 256, "cpu": 0.5 }, "links": [{ "kind": "postgres", "ref": new }] }))
        .await;
    let id = svc["id"].as_str().unwrap().to_string();
    *gone.0.lock().unwrap() = Some((id.clone(), format!("roll-apps-net-{}-production", p.id.strip_prefix("prj_").unwrap_or(&p.id))));
    let env = format!("/v1/apps/services/{id}/environments/production");
    let deploy = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    let began = Instant::now();
    loop {
        let d = r.get(&format!("{env}/deploys/{deploy}")).await;
        match d["status"].as_str().unwrap_or_default() {
            "active" => break,
            "queued" | "building" | "deploying" => assert!(began.elapsed() < Duration::from_secs(240), "the deploy never ended: {d}"),
            _ => panic!("the deploy failed: {d}"),
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // The link's own URL, as the deploy handed it to the service: the database's owner role.
    let link_url = r.get(&format!("/v1/projects/{new}")).await["branches"].as_array().unwrap().iter().find(|b| b["name"] == "main").and_then(|b| b["app_connection_uri"].as_str()).expect("the deploy made the link's owner role").to_string();

    // The copy, from the old database's URL in a sealed variable.
    r.call(reqwest::Method::PATCH, &format!("{env}/variables"), Some(json!({ "set": { "OLD_DATABASE_URL": old_url }, "seal": ["OLD_DATABASE_URL"] }))).await;
    let copy = |body: serde_json::Value| {
        let env = env.clone();
        async move {
            let job = r.post(&format!("{env}/data/copy"), body).await["id"].as_str().unwrap().to_string();
            let began = Instant::now();
            loop {
                let j = r.get(&format!("{env}/jobs/{job}")).await;
                if j["status"] != "running" {
                    let log = r.get(&format!("{env}/jobs/{job}/logs")).await;
                    break (j, log.as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join("\n"));
                }
                assert!(began.elapsed() < Duration::from_secs(300), "the copy never ended");
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    };
    let (job, log) = copy(json!({ "from_var": "OLD_DATABASE_URL" })).await;
    // The link's own role reads and changes what was moved in at once: no deploy in between.
    let (owner_role, conn) = tokio_postgres::connect(&link_url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    assert_eq!(owner_role.query_one("SELECT count(*) FROM users", &[]).await.map(|r| r.get::<_, i64>(0)).unwrap_or_else(|e| panic!("the link's role reads the copied table: {e}\n{log}")), 40);
    owner_role.batch_execute("ALTER TABLE users ADD COLUMN signed_up date").await.expect("the link's role migrates the copied table");
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("succeeded"), Some(0)), "{job}\n{log}");
    assert!(log.contains("public.users: 40 rows") && log.contains("the source's extensions, made first: pg_stat_statements, pgcrypto"), "{log}");

    // What it made: the owner role's, which is no superuser and has no login; the extensions the
    // owner made; no role but the two managed ones left.
    let owned = sql(
        new_endpoint.clone(),
        "SELECT concat_ws(' ', (SELECT r.rolname FROM pg_class c JOIN pg_roles r ON r.oid = c.relowner WHERE c.relname = 'users'), \
                (SELECT r.rolname FROM pg_proc f JOIN pg_roles r ON r.oid = f.proowner WHERE f.proname = 'runs_as' AND f.prosecdef), \
                (SELECT rolsuper OR rolcanlogin FROM pg_roles WHERE rolname = 'roll_owner'), \
                (SELECT string_agg(extname, ',' ORDER BY extname) FROM pg_extension WHERE extname <> 'plpgsql'), \
                (SELECT count(*) FROM pg_roles WHERE rolname ~ '^roll_[a-z0-9]{12}$'))",
    )
    .await;
    assert_eq!(owned, "roll_owner roll_owner f pg_stat_statements,pgcrypto 2", "{log}");
    // Whoever may call the function gets the owner role's rights from it, never a superuser's.
    let (reports, conn) = tokio_postgres::connect(&reports_url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    assert_eq!(reports.query_one("SELECT runs_as()", &[]).await.unwrap().get::<_, String>(0), "roll_owner off");
    assert!(reports.simple_query("ALTER TABLE users ADD COLUMN mine text").await.is_err(), "a role that only reads changes nothing");
    // The app's role changes the tables it moved in (a migration), with the rows there.
    let (app, conn) = tokio_postgres::connect(&app_url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    app.batch_execute("ALTER TABLE users ADD COLUMN plan text DEFAULT 'free'; CREATE INDEX users_name ON users (name)").await.expect("the app's role migrates the copied table");
    assert_eq!(app.query_one("SELECT count(*) FROM users WHERE plan = 'free' AND length(token) = 16", &[]).await.unwrap().get::<_, i64>(0), 40);
    // The copy set nothing else on the database: the project's own login still drops what it
    // makes (a writer's drop guard is its query's to set, never a copy's).
    let (owner, conn) = tokio_postgres::connect(&new_url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    owner.batch_execute("CREATE TABLE scratch (id int); DROP TABLE scratch").await.expect("the project's login drops a table");

    // The source gains an extension the target hasn't got, and the app plants a function in
    // `public` that would stand in for one an extension's script calls: the copy refuses by the
    // extension's name before anything is copied, and makes nothing.
    sql(old_endpoint.clone(), "CREATE EXTENSION citext").await;
    owner_role.batch_execute("CREATE FUNCTION public.lower(text) RETURNS text LANGUAGE sql AS $f$ SELECT 'planted' $f$").await.expect("the app writes to public");
    let (job, log) = copy(json!({ "from_var": "OLD_DATABASE_URL", "into_existing": true })).await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("failed"), Some(69)), "{job}\n{log}");
    assert!(log.contains("citext (") && log.contains("routines, operators or types"), "{log}");
    let left = sql(new_endpoint.clone(), "SELECT concat_ws(' ', (SELECT count(*) FROM pg_extension WHERE extname = 'citext'), (SELECT count(*) FROM users), (SELECT count(*) FROM pg_roles WHERE rolname ~ '^roll_[a-z0-9]{12}$'))").await;
    assert_eq!(left, "0 40 2", "{log}");

    r.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{id}"), None).await;
    r.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{id}"), None).await;
}

/// A data copy that follows its source (roll apps' `data copy --follow`), end to end: a plain
/// `postgres:18` with `wal_level = logical` copied into a roll database on a real compute, whose
/// subscription then streams the rows written after the copy. The compute has no route out: the
/// subscription dials the source (published on this host's address) through the one relay
/// pg-control makes for it, gone once the follow ends or is refused. The subscription is roll's: the
/// app's role can't read its connection (the source's password, which holds a quote and a
/// backslash here) or alter it. A cutover sets the target's sequence past the source's rows and
/// leaves no slot or publication on the source; a cancel of a second follow leaves no slot there
/// and no subscription on the target. A source that publishes a table the subscription must
/// never write is refused, leaving nothing on either side: one it calls `pg_catalog.pg_authid`
/// (made with `allow_system_table_mods`; 18 refuses it as the subscription is made, as 16 and 17
/// didn't), and one the target has as the superuser's (roll's own check of the tables it took).
/// From a Postgres 16 source with the same fake catalog, a follow into a Postgres 16 or 17 database
/// is refused before anything is subscribed (16 and 17 would take the real `pg_authid`), and one
/// into 18 is refused by Postgres.
/// All the while, a `pg_read_all_stats` login watching `pg_stat_activity` never sees the source's
/// password, and neither does the compute's log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_followed_copy_streams_new_rows_and_its_cutover_and_cancel_leave_no_slot() {
    if !std::env::var("ROLL_SECRETS_DOCKER").is_ok_and(|v| v == "1") {
        eprintln!("skipped: its computes, the source and the copy's tools run in Docker (ROLL_SECRETS_DOCKER=1)");
        return;
    }
    let docker = |args: &[&str]| Command::new("docker").args(args).output().map(|o| (o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string(), String::from_utf8_lossy(&o.stderr).trim().to_string())).unwrap();
    // The service's containers and network, and the source, removed by name whatever happens.
    struct Gone(std::sync::Mutex<Vec<String>>, std::sync::Mutex<Option<(String, String)>>);
    impl Drop for Gone {
        fn drop(&mut self) {
            let docker = |args: &[&str]| Command::new("docker").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
            for name in self.0.lock().unwrap().iter() {
                docker(&["rm", "-f", "-v", name]);
            }
            let Some((service, network)) = self.1.lock().unwrap().take() else { return };
            let mut names: Vec<String> = docker(&["ps", "-a", "--filter", &format!("label=sh.roll.apps={service}"), "--format", "{{.Names}}"]).split_whitespace().map(String::from).collect();
            names.extend(docker(&["network", "inspect", &network, "-f", "{{range .Containers}}{{.Name}} {{end}}"]).split_whitespace().map(String::from));
            for name in names.iter().filter(|n| n.starts_with("roll-")) {
                docker(&["rm", "-f", "-v", name]);
            }
            docker(&["network", "rm", &network]);
        }
    }
    let gone = Gone(Default::default(), Default::default());
    let r = Rolld::start_in(Arc::new(tempfile::tempdir().unwrap()), "postgres,apps,search", true, &[("ROLL_APPS_ALLOW_PRIVATE", "1")], "/v1/info").await;
    let p = Project::new(&r).await;
    let (r, project) = (&r, p.id.as_str());

    // The target: a roll database on a compute, which has no route out: its subscription dials
    // the source through a relay pg-control makes for it.
    let pg = r.post("/v1/projects", json!({ "name": "shopdb" })).await;
    let target = pg["id"].as_str().unwrap().to_string();
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{project}/resources/postgres/{target}"), Some(json!({ "x": 0, "y": 0 }))).await;
    let main = r.get(&format!("/v1/projects/{target}")).await["branches"].as_array().unwrap().iter().find(|b| b["name"] == "main").unwrap().clone();
    let (endpoint, target_url) = (main["endpoint"]["id"].as_str().unwrap().to_string(), main["connection_uri"].as_str().unwrap().to_string());
    assert!(pg_connects(&target_url, Duration::from_secs(90)).await, "the compute starts");

    // The source: plain Postgres somewhere else, its password a quote and a backslash, dialed at
    // this host's own address on a port Docker publishes (a container reaches one there, with a
    // route out; never one on loopback). The host's address, without sending a packet:
    let host_ip = {
        let udp = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        udp.connect("1.1.1.1:53").unwrap();
        udp.local_addr().unwrap().ip()
    };
    let published = |name: &str| format!("{host_ip}:{}", docker(&["port", name, "5432/tcp"]).1.lines().next().unwrap().rsplit(':').next().unwrap());
    let src = format!("roll-copyfollow-src-{}", std::process::id());
    gone.0.lock().unwrap().push(src.clone());
    let image = pg_control::config::IMAGES.iter().find(|(v, _)| *v == 18).unwrap().1;
    // Over TLS (a follow's subscription always is, `sslmode=require` when the URL says nothing),
    // on a self-signed certificate: `require` doesn't check it.
    let tls = rcgen::generate_simple_self_signed(vec!["source.test".into()]).unwrap();
    let (cert, key) = (format!("ROLL_TLS_CERT={}", tls.cert.pem()), format!("ROLL_TLS_KEY={}", tls.signing_key.serialize_pem()));
    let start = r#"mkdir /tls && printf '%s\n' "$ROLL_TLS_CERT" > /tls/cert.pem && printf '%s\n' "$ROLL_TLS_KEY" > /tls/key.pem && chown -R postgres /tls && chmod 600 /tls/key.pem && exec docker-entrypoint.sh postgres -c wal_level=logical -c ssl=on -c ssl_cert_file=/tls/cert.pem -c ssl_key_file=/tls/key.pem"#;
    let (ok, _, err) = docker(&["run", "-d", "--name", &src, "-p", "0.0.0.0::5432", "-e", "POSTGRES_PASSWORD=pw'\\x9", "-e", &cert, "-e", &key, "--entrypoint", "sh", image, "-c", start]);
    assert!(ok, "the source starts: {err}");
    let src_at = published(&src);
    let on_source_in = |db: &str, sql: &str| {
        let (ok, out, err) = docker(&["exec", &src, "psql", "-U", "postgres", "-d", db, "-X", "-At", "-v", "ON_ERROR_STOP=1", "-c", sql]);
        assert!(ok, "{sql}: {err}");
        out
    };
    let on_source = |sql: &str| on_source_in("postgres", sql);
    let began = Instant::now();
    while !docker(&["exec", &src, "pg_isready", "-q", "-h", "127.0.0.1", "-U", "postgres"]).0 {
        assert!(began.elapsed() < Duration::from_secs(60), "the source never started");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    on_source("CREATE TABLE orders (id bigserial PRIMARY KEY, note text); INSERT INTO orders (note) SELECT 'before ' || g FROM generate_series(1, 3) g");

    // A service linked to the target, deployed (the copy's containers run on its network).
    let svc = r
        .post("/v1/apps/services", json!({ "project": project, "name": "web", "source": { "kind": "image", "image": "busybox:1.37" }, "run": { "port": 8080, "start": "mkdir -p /tmp/w; httpd -f -p $PORT -h /tmp/w", "memory_mb": 256, "cpu": 0.5 }, "links": [{ "kind": "postgres", "ref": target }] }))
        .await;
    let id = svc["id"].as_str().unwrap().to_string();
    let network = format!("roll-apps-net-{}-production", project.strip_prefix("prj_").unwrap_or(project));
    *gone.1.lock().unwrap() = Some((id.clone(), network.clone()));
    let env = format!("/v1/apps/services/{id}/environments/production");
    let settle = |deploy: String| {
        let env = env.clone();
        async move {
            let began = Instant::now();
            loop {
                let d = r.get(&format!("{env}/deploys/{deploy}")).await;
                match d["status"].as_str().unwrap_or_default() {
                    "active" => break,
                    "queued" | "building" | "deploying" => assert!(began.elapsed() < Duration::from_secs(240), "the deploy never ended: {d}"),
                    _ => panic!("the deploy failed: {d}"),
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    };
    settle(svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string()).await;
    let source_url = format!("postgres://postgres:pw%27%5Cx9@{src_at}/postgres");
    r.call(reqwest::Method::PATCH, &format!("{env}/variables"), Some(json!({ "set": { "OLD_DATABASE_URL": source_url }, "seal": ["OLD_DATABASE_URL"] }))).await;
    let follow = || {
        let env = env.clone();
        async move {
            let job = r.post(&format!("{env}/data/copy"), json!({ "from_var": "OLD_DATABASE_URL", "follow": true })).await["id"].as_str().unwrap().to_string();
            let began = Instant::now();
            loop {
                let j = r.get(&format!("{env}/jobs/{job}")).await;
                if j["status"] != "running" {
                    let log = r.get(&format!("{env}/jobs/{job}/logs")).await;
                    let log = log.as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join("\n");
                    assert_eq!(j["status"], "succeeded", "{j}\n{log}");
                    assert!(log.contains("following: ") && !log.contains("pw'"), "{log}");
                    break job;
                }
                assert!(began.elapsed() < Duration::from_secs(300), "the copy never ended");
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    };
    // The target's relays out (pg-control labels each with the database's project).
    let relays = || docker(&["ps", "-aq", "--filter", "label=roll.egress", "--filter", &format!("label=roll.project={target}")]).1.lines().count();
    let count = |sql: &'static str| {
        let url = target_url.clone();
        async move { pg_rows(&url, sql).await.ok().and_then(|r| r.first().and_then(|r| r.first()).cloned()).unwrap_or_default() }
    };

    // From here a login with pg_read_all_stats (what read-only grants held until 2026-12-18) watches every
    // session's statement on the target, as fast as it can, until the last follow is done.
    // As the superuser over its own login: the target is on a canvas, where the console's SQL is
    // the branch role's (docs/members.md).
    pg_rows(&target_url, "CREATE ROLE roll_stats_watch LOGIN PASSWORD 'watch-pw-1' IN ROLE pg_read_all_stats").await.unwrap();
    let mut watch_url = url::Url::parse(&target_url).unwrap();
    watch_url.set_username("roll_stats_watch").unwrap();
    watch_url.set_password(Some("watch-pw-1")).unwrap();
    let watching = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let watcher = {
        let (url, watching) = (watch_url.to_string(), watching.clone());
        tokio::spawn(async move {
            let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("the watcher signs in");
            tokio::spawn(conn);
            let (mut seen, mut polls) = (Vec::new(), 0u64);
            while watching.load(std::sync::atomic::Ordering::SeqCst) {
                for m in client.simple_query("SELECT query FROM pg_catalog.pg_stat_activity WHERE pid <> pg_catalog.pg_backend_pid()").await.expect("the watcher reads pg_stat_activity") {
                    if let tokio_postgres::SimpleQueryMessage::Row(row) = m
                        && let Some(q) = row.get(0)
                        && (q.contains("pw'") || q.contains("CONNECTION"))
                    {
                        seen.push(q.to_string());
                    }
                }
                polls += 1;
            }
            (seen, polls)
        })
    };

    // The copy, then the rows written after it arrive on the target.
    let job = follow().await;
    on_source("INSERT INTO orders (note) VALUES ('after 1'), ('after 2')");
    let began = Instant::now();
    while count("SELECT count(*) FROM orders").await != "5" {
        assert!(began.elapsed() < Duration::from_secs(60), "the rows written after the copy never arrived: {}", r.get(&format!("{env}/data/copy/{job}")).await);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let f = r.get(&format!("{env}/data/copy/{job}")).await;
    assert!(f["state"] == "following" && f["lag"]["worker"] == true, "{f}");
    assert_eq!(relays(), 1, "the subscription dials out through one relay");
    // Over TLS: the source's sender for it is on an encrypted connection.
    assert_eq!(on_source("SELECT count(*) FILTER (WHERE s.ssl) || ' ' || count(*) FROM pg_stat_replication r JOIN pg_stat_ssl s USING (pid)"), "1 1", "the subscription dials with sslmode=require");
    // The subscription is roll's: the link's own role can't read its connection or change it.
    let link_url = r.get(&format!("/v1/projects/{target}")).await["branches"].as_array().unwrap().iter().find(|b| b["name"] == "main").and_then(|b| b["app_connection_uri"].as_str()).unwrap().to_string();
    let name = f["subscription"].as_str().unwrap().to_string();
    let read = pg_rows(&link_url, "SELECT subconninfo FROM pg_subscription").await.unwrap_err().to_string();
    assert!(read.contains("permission denied") || read.contains("db error"), "{read}");
    let alter = pg_rows(&link_url, &format!("ALTER SUBSCRIPTION {name} DISABLE")).await;
    assert!(alter.is_err(), "the app's role altered roll's subscription");

    // The cutover: every step, the sequence past the source's rows, nothing left on the source.
    let out = r.post(&format!("{env}/data/copy/{job}/cutover"), json!({ "timeout_s": 60 })).await;
    let steps: Vec<&str> = out["steps"].as_array().unwrap().iter().map(|s| s["step"].as_str().unwrap()).collect();
    assert_eq!((out["ok"].as_bool(), steps), (Some(true), vec!["maintenance", "caught_up", "sequences", "source_quiet", "ended", "redeployed", "serving"]), "{out}");
    assert_eq!(count("SELECT nextval('orders_id_seq')").await, "6", "the sequence is set past the source's last row");
    assert_eq!(on_source("SELECT (SELECT count(*) FROM pg_replication_slots) || ' ' || (SELECT count(*) FROM pg_publication)"), "0 0", "{out}");
    assert_eq!(count("SELECT count(*) FROM pg_subscription").await, "0");
    assert_eq!(relays(), 0, "no relay out is left once the follow ends");

    // A second follow (into the target emptied again), canceled: no slot on the source, no
    // subscription on the target.
    pg_rows(&target_url, "DROP TABLE orders").await.unwrap();
    let job = follow().await;
    assert_eq!(on_source("SELECT count(*) FROM pg_replication_slots"), "1");
    let out = r.call(reqwest::Method::DELETE, &format!("{env}/data/copy/{job}"), None).await;
    assert_eq!(out["ended"], true, "{out}");
    assert_eq!(on_source("SELECT (SELECT count(*) FROM pg_replication_slots) || ' ' || (SELECT count(*) FROM pg_publication)"), "0 0", "{out}");
    assert_eq!(count("SELECT count(*) FROM pg_subscription").await, "0");
    assert_eq!(relays(), 0, "no relay out is left once the follow ends");

    // A follow the target refuses to subscribe: the copy fails saying why, no subscription is
    // left on the target, and the source's slot goes as the copy ends.
    let refused_from = |host: String, db: &'static str, link: Option<String>| {
        let env = env.clone();
        let url = format!("postgres://postgres:pw%27%5Cx9@{host}/{db}");
        async move {
            r.call(reqwest::Method::PATCH, &format!("{env}/variables"), Some(json!({ "set": { "OLD_DATABASE_URL": url }, "seal": ["OLD_DATABASE_URL"] }))).await;
            let mut body = json!({ "from_var": "OLD_DATABASE_URL", "follow": true, "into_existing": true });
            if let Some(link) = link {
                body["link"] = json!(link);
            }
            let job = r.post(&format!("{env}/data/copy"), body).await["id"].as_str().unwrap().to_string();
            let began = Instant::now();
            loop {
                let j = r.get(&format!("{env}/jobs/{job}")).await;
                if j["status"] != "running" {
                    let log = r.get(&format!("{env}/jobs/{job}/logs")).await;
                    let log = log.as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join("\n");
                    assert!(j["status"] == "failed" && log.contains("couldn't subscribe to the source") && !log.contains("following: ") && !log.contains("pw'"), "{j}\n{log}");
                    // Its end (the subscription, its relay out, the source's slot) finishes after
                    // the job does; until the follow is forgotten another copy waits (409).
                    let forgot = Instant::now();
                    while r.http.get(format!("{}{env}/data/copy/{job}", r.api)).bearer_auth(TOKEN).send().await.unwrap().status() != reqwest::StatusCode::NOT_FOUND {
                        assert!(forgot.elapsed() < Duration::from_secs(120), "the refused follow was never forgotten: {log}");
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    break log;
                }
                assert!(began.elapsed() < Duration::from_secs(300), "the copy never ended");
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    };
    let refused = |db: &'static str| refused_from(src_at.clone(), db, Some(target.clone()));
    let nothing_left = async |out: &str| {
        assert_eq!(count("SELECT count(*) FROM pg_subscription").await, "0", "{out}");
        let began = Instant::now();
        while on_source("SELECT count(*) FROM pg_replication_slots") != "0" {
            assert!(began.elapsed() < Duration::from_secs(60), "the source's slot was never dropped: {out}");
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    // A table it calls pg_catalog.pg_authid (the real one renamed, in a database of its own):
    // published, so the subscription would write the target's role catalog as its owner, the
    // bootstrap superuser. 18 refuses it as the subscription is made.
    on_source("CREATE DATABASE cat");
    on_source_in("cat", "SET allow_system_table_mods = on; ALTER TABLE pg_catalog.pg_authid RENAME TO pg_authid_real; CREATE TABLE pg_catalog.pg_authid (oid oid PRIMARY KEY, rolsuper bool); INSERT INTO pg_catalog.pg_authid VALUES (10, true)");
    let log = refused("cat").await;
    assert!(log.contains("cannot use relation \"pg_catalog.pg_authid\" as logical replication target"), "{log}");
    nothing_left(&log).await;
    // A table the target has as the superuser's: the source's is an extension's member, so the
    // dump leaves it out and the target's own (made by the operator's SQL, as the superuser)
    // stays. The subscription takes it, and roll's check refuses before it's enabled.
    on_source("CREATE DATABASE own");
    on_source_in("own", "CREATE EXTENSION pg_trgm; CREATE TABLE audit (id int PRIMARY KEY, v text); ALTER EXTENSION pg_trgm ADD TABLE audit; CREATE TABLE items (id int PRIMARY KEY)");
    pg_rows(&target_url, "CREATE TABLE public.audit (id int PRIMARY KEY, v text)").await.unwrap();
    let log = refused("own").await;
    assert!(log.contains("the source publishes public.audit (a superuser's)") && log.contains("must never write"), "{log}");
    nothing_left(&log).await;

    // The same fake pg_authid on a Postgres 16 source. Into a Postgres 16 or 17 database (the
    // service's other links), whose CREATE SUBSCRIPTION would take the real catalog: refused
    // before anything is subscribed. Into 18: Postgres refuses it.
    let mut olds = Vec::new();
    for (x, v) in [(1, 16), (2, 17)] {
        let old = r.post("/v1/projects", json!({ "name": format!("olddb{v}"), "pg_version": v })).await["id"].as_str().unwrap().to_string();
        r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{project}/resources/postgres/{old}"), Some(json!({ "x": x, "y": 0 }))).await;
        let old_url = r.get(&format!("/v1/projects/{old}")).await["branches"].as_array().unwrap().iter().find(|b| b["name"] == "main").unwrap()["connection_uri"].as_str().unwrap().to_string();
        assert!(pg_connects(&old_url, Duration::from_secs(90)).await, "the {v} compute starts");
        // A prefix of its own: one name, one link (review 33, finding 5), and the copy names it.
        r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{id}/links/postgres/{old}"), Some(json!({ "prefix": format!("OLD{v}") }))).await;
        olds.push((v, old, old_url));
    }
    let src16 = format!("roll-copyfollow-src16-{}", std::process::id());
    gone.0.lock().unwrap().push(src16.clone());
    let image16 = pg_control::config::IMAGES.iter().find(|(v, _)| *v == 16).unwrap().1;
    // On TLS too: into 18 the subscription is made, and it would fail on SSL before Postgres
    // looked at the publication's tables.
    let (ok, _, err) = docker(&["run", "-d", "--name", &src16, "-p", "0.0.0.0::5432", "-e", "POSTGRES_PASSWORD=pw'\\x9", "-e", &cert, "-e", &key, "--entrypoint", "sh", image16, "-c", start]);
    assert!(ok, "the 16 source starts: {err}");
    let src16_at = published(&src16);
    let on_src16 = |db: &str, sql: &str| {
        let (ok, out, err) = docker(&["exec", &src16, "psql", "-U", "postgres", "-d", db, "-X", "-At", "-v", "ON_ERROR_STOP=1", "-c", sql]);
        assert!(ok, "{sql}: {err}");
        out
    };
    let began = Instant::now();
    while !docker(&["exec", &src16, "pg_isready", "-q", "-h", "127.0.0.1", "-U", "postgres"]).0 {
        assert!(began.elapsed() < Duration::from_secs(60), "the 16 source never started");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    on_src16("postgres", "CREATE DATABASE cat");
    on_src16("cat", "SET allow_system_table_mods = on; ALTER TABLE pg_catalog.pg_authid RENAME TO pg_authid_real; CREATE TABLE pg_catalog.pg_authid (oid oid PRIMARY KEY, rolsuper bool); INSERT INTO pg_catalog.pg_authid VALUES (10, true)");
    let slots16_gone = async |out: &str| {
        let began = Instant::now();
        while on_src16("postgres", "SELECT count(*) FROM pg_replication_slots") != "0" {
            assert!(began.elapsed() < Duration::from_secs(60), "the 16 source's slot was never dropped: {out}");
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    for (v, old, old_url) in &olds {
        let log = refused_from(src16_at.clone(), "cat", Some(old.clone())).await;
        assert!(log.contains(&format!("runs Postgres {v}")) && log.contains("only into Postgres 18 or later"), "{log}");
        assert_eq!(pg_rows(old_url, "SELECT count(*)::text FROM pg_subscription").await.unwrap(), vec![vec!["0".to_string()]], "{log}");
        slots16_gone(&log).await;
    }
    let log = refused_from(src16_at.clone(), "cat", Some(target.clone())).await;
    assert!(log.contains("cannot use relation \"pg_catalog.pg_authid\" as logical replication target"), "{log}");
    nothing_left(&log).await;
    slots16_gone(&log).await;
    assert_eq!(relays(), 0, "a refused subscription leaves no relay out");

    // Five subscriptions made into it (three refused, two of them failing in Postgres): the
    // password never showed.
    watching.store(false, std::sync::atomic::Ordering::SeqCst);
    let (seen, polls) = watcher.await.unwrap();
    assert!(seen.is_empty() && polls > 100, "pg_stat_activity showed the source's connection ({polls} reads): {seen:?}");
    let (_, out, err) = docker(&["logs", &format!("roll-{endpoint}")]);
    assert!(!out.contains("pw'") && !err.contains("pw'"), "the compute's log holds the source's connection");

    r.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{id}"), None).await;
    r.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{id}"), None).await;
}

/// Whether `SELECT 1` runs over `url` within `patience` (a compute may still be starting).
async fn pg_connects(url: &str, patience: Duration) -> bool {
    let started = Instant::now();
    loop {
        if let Ok((client, conn)) = tokio_postgres::connect(url, tokio_postgres::NoTls).await {
            tokio::spawn(conn);
            if client.simple_query("SELECT 1").await.is_ok() {
                return true;
            }
        }
        if started.elapsed() >= patience {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// A sealed start inside rolld (docs/secrets.md, "Starting sealed"): until a threshold of the
/// deployment key's shares unseal it, values aren't read, roll search (which seals its clusters'
/// secrets with the key) doesn't start, and roll secrets' sweeper (expiries, leases, rotations)
/// doesn't run; once they do, every one of them works with the key the shares gave.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sealed_rolld_runs_nothing_that_needs_the_key_until_its_shares_unseal_it() {
    const KEY: &str = "fake-deployment-key-for-the-sealed-rolld-test-00000";
    let home = Arc::new(tempfile::tempdir().unwrap());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    // First with the key itself: a value, and a preview's environment that expires tomorrow.
    let r = Rolld::start_in(home.clone(), "search", false, &[("ROLL_SECRET_KEY", KEY)], "/v1/info").await;
    let project = Project::new(&r).await.id;
    let envs = format!("/v1/secrets/projects/{project}/environments");
    r.post(&format!("{envs}/production/changes"), json!({ "ops": [{ "op": "set", "key": "FAKE_API_KEY", "value": "fake-value-0001" }] })).await;
    r.post(&envs, json!({ "slug": "pr-1", "kind": "ephemeral", "base": "staging", "expires_at": now + 86_400_000 })).await;
    drop(r);
    // Its expiry passes while the node is down: the sweeper's first pass deletes it.
    let db = home.path().join("secrets.db");
    let expiry = || rusqlite::Connection::open(&db).unwrap().query_row("SELECT expires_at FROM environments WHERE slug = 'pr-1'", [], |r| r.get::<_, i64>(0)).ok();
    rusqlite::Connection::open(&db).unwrap().execute("UPDATE environments SET expires_at = 1 WHERE slug = 'pr-1'", []).unwrap();

    let shares = roll_keyshares::split(KEY.as_bytes(), 3, 2).unwrap();
    let set = roll_keyshares::Share::parse(1, &shares[0]).unwrap().set;
    let sealed = format!("{}:2", set.iter().map(|b| format!("{b:02x}")).collect::<String>());
    let mut r = Rolld::start_in(home.clone(), "search", false, &[("ROLL_SECRET_KEY_SEALED", &sealed)], "/v1/secrets/unseal").await;
    let values = format!("{}{envs}/production/values?path=/", r.api);
    let refused = || async {
        let a = r.http.get(&values).bearer_auth(TOKEN).send().await.unwrap();
        (a.status().as_u16(), a.json::<Value>().await.unwrap()["sealed"].clone())
    };
    let unseal = |share: String| {
        let req = r.http.post(format!("{}/v1/secrets/unseal", r.api)).json(&json!({ "share": share }));
        async move { req.send().await.unwrap().json::<Value>().await.unwrap() }
    };
    assert_eq!(refused().await, (503, json!(true)));
    assert!(tokio::net::TcpStream::connect(&r.search).await.is_err(), "roll search started sealed");
    // Long enough for the sweeper's first pass, which runs as roll secrets starts (too short a wait
    // only weakens this check: a pass that hasn't run deletes nothing either).
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(expiry(), Some(1), "the sweeper ran sealed");
    assert_eq!(unseal(shares[0].clone()).await, json!({ "sealed": true, "have": 1, "need": 2 }));
    assert_eq!(refused().await, (503, json!(true)), "one share of two unsealed it");

    assert_eq!(unseal(shares[2].clone()).await, json!({ "sealed": false, "have": 2, "need": 2 }));
    r.wait_for("/v1/info").await;
    assert_eq!(Project { rolld: &r, id: project.clone() }.value("FAKE_API_KEY").await, "fake-value-0001");
    assert!(tokio::net::TcpStream::connect(&r.search).await.is_ok(), "roll search didn't start once unsealed");
    let started = Instant::now();
    while expiry().is_some() {
        assert!(started.elapsed() < Duration::from_secs(30), "the sweeper didn't run once unsealed");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `rolld --eval DIR` (docs/secrets/getting-started.md, step 0): one command makes `DIR` 0700 with a
/// deployment key and operator token 0600, serves roll secrets on loopback behind that token and
/// nothing else, prints the CLI's `export` line (reading the token from its file, since stdout here
/// isn't a terminal), and a second start reuses the key, the token and what was stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rolld_eval_starts_a_loopback_trial_and_a_second_start_reuses_its_key_and_token() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("roll-eval");
    let mode = |name: &str| std::fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
    let http = reqwest::Client::new();
    let start = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rolld"));
        cmd.env_clear().env("RUST_LOG", "warn").env("PATH", tmp.path()).arg("--eval").arg(&dir);
        let started = common::on_any_port(&mut cmd, &["api"], tmp.path());
        let out = tmp.path().join("rolld.stdout");
        let child = cmd.stdout(std::fs::File::create(&out).unwrap()).spawn().expect("rolld starts");
        (child, started, out)
    };
    let stop = |mut child: Child| {
        // SAFETY: kill(2) on the rolld this test started.
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
        child.wait().unwrap();
    };

    let (mut child, started, out) = start();
    let addrs = started.addrs(&mut child).await;
    assert!(addrs.get("redis").is_none() && addrs.get("search-http").is_none(), "--eval runs no product");
    let api = addrs.url("api");
    assert!(api.starts_with("http://127.0.0.1:"), "{api}");
    assert_eq!((mode(""), mode("secrets.key"), mode("admin.token")), (0o700, 0o600, 0o600));
    let (key, token) = (std::fs::read_to_string(dir.join("secrets.key")).unwrap(), std::fs::read_to_string(dir.join("admin.token")).unwrap().trim().to_string());
    assert!(token.len() >= 32);
    let health = http.get(format!("{api}/v1/secrets/health")).bearer_auth(&token).send().await.unwrap();
    assert_eq!(health.status(), 200);
    let health: Value = health.json().await.unwrap();
    assert_eq!((&health["ok"], &health["key"]), (&json!(true), &json!("file")), "{health}");
    assert_eq!(http.get(format!("{api}/v1/secrets/health")).send().await.unwrap().status(), 401, "the token is required");
    let printed = std::fs::read_to_string(&out).unwrap();
    let line = format!("export ROLL_API_URL={api} ROLL_ADMIN_TOKEN=\"$(cat '{}')\"", dir.join("admin.token").display());
    assert!(printed.contains(&line) && !printed.contains(&token), "{printed}");
    let call = |method: reqwest::Method, path: String, body: Value| http.request(method, format!("{api}{path}")).bearer_auth(&token).json(&body).send();
    let project: Value = call(reqwest::Method::POST, "/v1/workspace/projects".into(), json!({ "name": "shop" })).await.unwrap().json().await.unwrap();
    let values = format!("/v1/secrets/projects/{}/environments/development", project["id"].as_str().unwrap());
    let set = call(reqwest::Method::POST, format!("{values}/changes"), json!({ "ops": [{ "op": "set", "key": "FAKE_KEY", "value": "fake-value-eval" }] })).await.unwrap();
    assert!(set.status().is_success(), "{}", set.text().await.unwrap());
    stop(child);

    let (mut child, started, _) = start();
    let api = started.addrs(&mut child).await.url("api");
    assert_eq!(std::fs::read_to_string(dir.join("secrets.key")).unwrap(), key, "the key is reused");
    let read: Value = http.get(format!("{api}{values}/values?path=/")).bearer_auth(&token).send().await.unwrap().json().await.unwrap();
    assert_eq!(read["values"]["FAKE_KEY"], "fake-value-eval", "the same token and key read what the first start stored: {read}");
    stop(child);
}

/// rolld wires the products into the workspace's deletes: a project still home to something is
/// refused, naming it, before anybody is asked about its secrets. One holding secrets is refused
/// until a secrets admin confirms, then its secrets wait out the operator's window, unreadable,
/// and come back with the workspace project.
#[tokio::test]
async fn a_workspace_delete_asks_roll_secrets_first_and_keeps_the_secrets_for_its_window() {
    const KEY: &str = "fake-deployment-key-for-the-delete-window-test-0000";
    let r = Rolld::start_in(Arc::new(tempfile::tempdir().unwrap()), "apps,search", false, &[("ROLL_SECRET_KEY", KEY), ("ROLL_SECRETS_DELETE_WINDOW_DAYS", "3")], "/v1/info").await;
    let p = Project::new(&r).await;
    r.call(reqwest::Method::PUT, &format!("/v1/secrets/projects/{}/environments/production/secrets/API_KEY", p.id), Some(json!({ "value": "kept-through-the-window" }))).await;
    let send = |method: reqwest::Method, path: String| r.http.request(method, format!("{}{path}", r.api)).bearer_auth(TOKEN).send();
    // An app has no home row, only roll apps' own; a cluster has one. A home whose thing is gone
    // keeps nobody.
    let app = r.post("/v1/apps/services", json!({ "project": p.id, "name": "web", "source": { "kind": "upload" } })).await["id"].as_str().unwrap().to_string();
    let cluster = r.post("/v1/search/clusters", json!({ "name": "catalog" })).await["id"].as_str().unwrap().to_string();
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/homes/search/{cluster}", p.id), None).await;
    let a = send(reqwest::Method::DELETE, format!("/v1/workspace/projects/{}?confirm=shop", p.id)).await.unwrap();
    assert_eq!(a.status(), 409);
    let said = a.json::<Value>().await.unwrap();
    assert!(said["code"] == "not_empty" && said["error"].as_str().unwrap().contains("still home to app web, search cluster catalog:"), "{said}");
    r.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{app}"), None).await;
    r.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{cluster}"), None).await;
    let a = send(reqwest::Method::DELETE, format!("/v1/workspace/projects/{}", p.id)).await.unwrap();
    assert_eq!(a.status(), 409);
    assert_eq!(a.json::<Value>().await.unwrap()["code"], "project_holds_secrets");
    let a = send(reqwest::Method::DELETE, format!("/v1/workspace/projects/{}?confirm=shop", p.id)).await.unwrap();
    assert_eq!(a.status(), 204);
    // The deleted app didn't stop it, and isn't restored into a project that's gone.
    assert_eq!(send(reqwest::Method::POST, format!("/v1/apps/services/{app}/restore")).await.unwrap().status(), 400);
    let a = send(reqwest::Method::GET, format!("/v1/secrets/projects/{}/environments/production/values?path=/", p.id)).await.unwrap();
    assert_eq!(a.status(), 404, "read by nobody in the window");
    let deleted = r.get("/v1/secrets/deleted").await;
    assert_eq!(deleted[0]["purge_at"].as_i64().unwrap() - deleted[0]["deleted_at"].as_i64().unwrap(), 3 * 86_400_000, "{deleted}");
    r.post(&format!("/v1/secrets/projects/{}/recover", p.id), json!({})).await;
    assert_eq!(p.value("API_KEY").await, "kept-through-the-window");
}

/// A database that's only on a project's canvas, with no home anywhere, keeps the project from being
/// deleted, and so do a Tasks server there, by its name, and an MCP server registered in it.
#[tokio::test]
async fn a_database_only_on_the_canvas_keeps_its_project() {
    let r = Rolld::start_in(Arc::new(tempfile::tempdir().unwrap()), "nosql,search,tasks", false, &[("ROLL_MCP_GATEWAY_ALLOW_PRIVATE", "1")], "/v1/info").await;
    let p = Project::new(&r).await;
    let delete = || async {
        let a = r.http.delete(format!("{}/v1/workspace/projects/{}", r.api, p.id)).bearer_auth(TOKEN).send().await.unwrap();
        (a.status().as_u16(), a.text().await.unwrap())
    };
    let db = r.post("/v1/nosql/databases", json!({ "name": "feed" })).await["id"].as_str().unwrap().to_string();
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/nosql/{db}", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    let (status, said) = delete().await;
    assert!(said.contains("take it off the canvas"), "it has no home: {said}");
    assert!(status == 409 && said.contains("still home to NoSQL database feed:"), "{status} {said}");
    let homes = format!("/v1/workspace/projects/{}/homes", p.id);
    assert_eq!(r.get(&homes).await, json!([{ "kind": "nosql", "ref": db, "name": "feed" }]));
    // Also among many that are gone, as a project's previews leave them.
    for n in 0..60 {
        r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/nosql/ndb_gone{n}", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    }
    assert_eq!(r.get(&homes).await, json!([{ "kind": "nosql", "ref": db, "name": "feed" }]));
    r.call(reqwest::Method::DELETE, &format!("/v1/nosql/databases/{db}"), None).await;
    // The deployment's own Tasks server is nobody's to delete, on whatever canvas it is.
    let jobs = r.post("/v1/tasks/servers", json!({ "name": "jobs" })).await["id"].as_str().unwrap().to_string();
    for server in [jobs.as_str(), "default"] {
        r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/tasks/{server}", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    }
    let (status, said) = delete().await;
    assert!(status == 409 && said.contains("still home to Tasks server jobs:"), "{status} {said}");
    assert_eq!(r.get(&homes).await, json!([{ "kind": "tasks", "ref": jobs, "name": "jobs" }]));
    r.call(reqwest::Method::DELETE, &format!("/v1/tasks/servers/{jobs}"), None).await;
    let server = r.post("/v1/mcp/upstreams", json!({ "name": "docs", "url": "http://127.0.0.1:9/mcp", "project": p.id })).await["id"].as_str().unwrap().to_string();
    let (status, said) = delete().await;
    assert!(status == 409 && said.contains("still home to MCP server docs:"), "{status} {said}");
    assert_eq!(r.get(&homes).await, json!([{ "kind": "mcp_upstream", "ref": server, "name": "docs" }]));
    r.call(reqwest::Method::DELETE, &format!("/v1/mcp/upstreams/{server}"), None).await;
    // A card can say anything: it's asked for as what it says, never as another route.
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/nosql/a%2F..%3Fb", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    assert_eq!(r.get(&homes).await, json!([]));
    assert_eq!(delete().await.0, 204);
}

/// A search cluster a person owns links only from the project it's at home in, while they're in
/// it: owned by someone outside the project and homed there (set up in the stores, as a home made
/// before homes handed clusters over could be), nothing links it (roll secrets' links nor roll
/// apps'), and a link made while they were in stops resolving once they leave. The refusal never
/// carries the value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_search_cluster_links_only_while_its_owner_is_in_its_home_project() {
    let r = Rolld::start("apps,search", false).await;
    let p = Project::new(&r).await;
    let sc = r.post("/v1/search/clusters", json!({ "name": "theirs" })).await;
    let id = sc["id"].as_str().unwrap().to_string();
    let url = sc["url"].as_str().unwrap().to_string();
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/search/{id}", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/homes/search/{id}", p.id), None).await;
    // Then a person owns it, and is in the project for now.
    let open = |path: std::path::PathBuf| {
        let c = rusqlite::Connection::open(path).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    };
    let (search, ws) = (open(r.home.path().join("search").join("search.db")), open(r.home.path().join("workspace.db")));
    search.execute("UPDATE search_clusters SET owner = 'usr_ex' WHERE id = ?1", [&id]).unwrap();
    ws.execute("INSERT INTO members (project_id, user_id, role, environments, added_by, added_at) VALUES (?1, 'usr_ex', 'developer', NULL, 'operator', 0)", [&p.id]).unwrap();
    p.link("search", &id, &[("ELASTICSEARCH_URL", "url", "live")]).await;
    assert_eq!(p.value("ELASTICSEARCH_URL").await, url);
    // They leave: the link stops resolving, and no new one is made.
    ws.execute("DELETE FROM members WHERE project_id = ?1 AND user_id = 'usr_ex'", [&p.id]).unwrap();
    let a = r.http.get(format!("{}/v1/secrets/projects/{}/environments/production/values?path=/", r.api, p.id)).bearer_auth(TOKEN).send().await.unwrap();
    let (status, body) = (a.status(), a.text().await.unwrap());
    // Left out, with the refusal (never the value) as the key's problem.
    let v: Value = serde_json::from_str(&body).unwrap_or_default();
    let problem = v["problems"].as_array().into_iter().flatten().find(|p| p["key"] == "ELASTICSEARCH_URL").map(|p| p["problem"].to_string()).unwrap_or_default();
    assert!(status.is_success() && v["values"].get("ELASTICSEARCH_URL").is_none() && problem.contains("isn't in the project"), "{status} {body}");
    assert!(!body.contains(&url), "{status} {body}");
    let link = json!({ "ops": [{ "op": "set", "key": "ELASTICSEARCH_URL_2", "link": { "kind": "search", "ref": id, "field": "url", "mode": "live" } }] });
    let a = r.http.post(format!("{}/v1/secrets/projects/{}/environments/production/changes", r.api, p.id)).bearer_auth(TOKEN).json(&link).send().await.unwrap();
    let (status, body) = (a.status(), a.text().await.unwrap());
    assert!(status == 403 && !body.contains(&url), "{status} {body}");
    // Nor does a roll apps service of the project link it (its links read and issue through the
    // same provider).
    let svc = r.post("/v1/apps/services", json!({ "project": p.id, "name": "web", "source": { "kind": "upload" } })).await;
    let svc = svc["id"].as_str().unwrap();
    r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{svc}/environments/production"), Some(json!({}))).await;
    let a = r.http.put(format!("{}/v1/apps/services/{svc}/links/search/{id}", r.api)).bearer_auth(TOKEN).json(&json!({})).send().await.unwrap();
    let (status, body) = (a.status(), a.text().await.unwrap());
    assert!(!status.is_success() && !body.contains(&url), "an apps link: {status} {body}");
}

/// Linking a canvas resource asks the writer's grant about the resource itself, as roll-access
/// decides it for the product: an admin of development alone can't take production's database
/// into development. A token that also reveals it may, and its link reads only while that token
/// does: revoked, the link resolves to nothing (never as the operator) and health says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn linking_a_resource_asks_the_writer_about_it_and_their_link_lapses_with_them() {
    let r = Rolld::start("redis,search", false).await;
    let p = Project::new(&r).await;
    let db = r.post("/v1/redis/databases", json!({ "name": "cache-prod" })).await;
    let id = db["id"].as_str().unwrap().to_string();
    let url = db["redis_url"].as_str().unwrap().to_string();
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/redis/{id}", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    let dev_admin = json!({ "product": "secrets", "resources": [{ "project": p.id }], "environments": ["development"], "actions": { "read": "allow", "write": "allow", "reveal": "allow", "admin": "allow" } });
    let link = |key: &str| json!({ "ops": [{ "op": "set", "key": key, "link": { "kind": "redis", "ref": id, "field": "url", "mode": "live" } }] });
    let changes = format!("{}/v1/secrets/projects/{}/environments/development/changes", r.api, p.id);
    let token = |rules: Value| {
        let r = &r;
        async move { r.post("/v1/access/tokens", json!({ "name": "linker", "rules": rules })).await }
    };

    let only_secrets = token(json!([dev_admin])).await["token"].as_str().unwrap().to_string();
    let a = r.http.post(&changes).bearer_auth(&only_secrets).json(&link("REDIS_URL")).send().await.unwrap();
    let (status, body) = (a.status().as_u16(), a.text().await.unwrap());
    assert!(status == 403 && body.contains("reveal on it in redis") && !body.contains(&url), "{status} {body}");

    let made = token(json!([dev_admin, { "product": "redis", "resources": "*", "actions": { "read": "allow", "reveal": "allow" } }])).await;
    let (with_redis, grant) = (made["token"].as_str().unwrap().to_string(), made["grant"]["id"].as_str().unwrap().to_string());
    let a = r.http.post(&changes).bearer_auth(&with_redis).json(&link("REDIS_URL")).send().await.unwrap();
    assert!(a.status().is_success(), "{}", a.text().await.unwrap());
    let values = format!("/v1/secrets/projects/{}/environments/development/values?path=/", p.id);
    assert_eq!(r.get(&values).await["values"]["REDIS_URL"].as_str(), Some(url.as_str()));
    let digest = format!("/v1/secrets/projects/{}/environments/development/digest?path=/", p.id);
    let before = r.get(&digest).await["digest"].clone();

    r.call(reqwest::Method::DELETE, &format!("/v1/access/tokens/{grant}"), None).await;
    // Its digest moves with it (72nd review's leftover), so `roll run --watch` and syncs see it.
    let after = r.get(&digest).await["digest"].clone();
    assert!(before.is_string() && after != before, "{before} {after}");
    let v = r.get(&values).await;
    let problem = v["problems"].as_array().into_iter().flatten().find(|p| p["key"] == "REDIS_URL").map(|p| p["problem"].to_string()).unwrap_or_default();
    assert!(v["values"].get("REDIS_URL").is_none() && problem.contains("may no longer reach") && !v.to_string().contains(&url), "{v}");
    let health = r.get(&format!("/v1/secrets/projects/{}/health", p.id)).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "link_lapsed" && f["key"] == "REDIS_URL" && f["environment"] == "development"), "{health}");
}

/// A link by name (as the provider once took them) is kept by id at the next start (the control),
/// but only for a cluster the project trusts that existed when the link was written: once the name is freed, a project developer's own cluster that takes it (on the
/// canvas, not at home there) isn't trusted, and a cluster at home there that was made, or
/// restored, after the link was first written isn't the one it meant, even once a comment edit
/// has written the row since. Either way the link stays by name (and fails).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_search_link_by_name_is_never_rekeyed_to_a_cluster_that_took_the_name_later() {
    let home = Arc::new(tempfile::tempdir().unwrap());
    let r = Rolld::start_in(home.clone(), "search", false, &[], "/v1/info").await;
    let p = Project::new(&r).await;
    let project = p.id.clone();
    let first = r.post("/v1/search/clusters", json!({ "name": "logs" })).await["id"].as_str().unwrap().to_string();
    p.link("search", &first, &[("ELASTICSEARCH_URL", "url", "live")]).await;
    r.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{first}"), None).await;
    // The delete frees the name once its commit points are gone.
    let started = Instant::now();
    let taken = loop {
        let a = r.http.post(format!("{}/v1/search/clusters", r.api)).bearer_auth(TOKEN).json(&json!({ "name": "logs" })).send().await.unwrap();
        if a.status().is_success() {
            break a.json::<Value>().await.unwrap()["id"].as_str().unwrap().to_string();
        }
        assert!(started.elapsed() < Duration::from_secs(30), "the name was never freed: {}", a.status());
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{project}/resources/search/{taken}"), Some(json!({ "x": 0, "y": 0 }))).await;
    // A control the pass does rekey: at home in the project, linked long before. Its name sorts
    // after "logs", and the pass takes a project's names in order, so once it reads by id the
    // pass has decided the link under test.
    let control = r.post("/v1/search/clusters", json!({ "name": "zz" })).await["id"].as_str().unwrap().to_string();
    p.link("search", &control, &[("ZZ_URL", "url", "live")]).await;
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{project}/homes/search/{control}"), None).await;
    drop(p);
    drop(r);
    let open = |path: std::path::PathBuf| {
        let c = rusqlite::Connection::open(path).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    };
    let (secrets, search, ws) = (open(home.path().join("secrets.db")), open(home.path().join("search").join("search.db")), open(home.path().join("workspace.db")));
    // A key's link as it is now, as first written at `at` (unix ms): its versions carry it from then.
    let written = |key: &str, at: i64| {
        let n = secrets
            .execute(
                "UPDATE versions SET link = (SELECT s.link FROM secrets s WHERE s.id = versions.secret_id), at = ?1 WHERE secret_id = (SELECT id FROM secrets WHERE project_id = ?2 AND key = ?3)",
                rusqlite::params![at, project, key],
            )
            .unwrap();
        assert!(n >= 1);
    };
    // Stopped: the link names "logs", as an old one did, and was written long after the cluster
    // now called that was made (only trust decides). The project is a person's, and the cluster
    // is one of its developers' own.
    let n = secrets.execute("UPDATE secrets SET link = replace(link, ?1, '\"ref\":\"logs\"') WHERE project_id = ?2 AND key = 'ELASTICSEARCH_URL'", [format!("\"ref\":\"{first}\""), project.clone()]).unwrap();
    assert_eq!(n, 1);
    written("ELASTICSEARCH_URL", 9_999_999_999_999);
    ws.execute("UPDATE projects SET owner = 'usr_ada' WHERE id = ?1", [&project]).unwrap();
    for (user, role) in [("usr_ada", "owner"), ("usr_dev", "developer")] {
        ws.execute("INSERT INTO members (project_id, user_id, role, environments, added_by, added_at) VALUES (?1, ?2, ?3, NULL, 'operator', 0)", [project.as_str(), user, role]).unwrap();
    }
    search.execute("UPDATE search_clusters SET owner = 'usr_dev' WHERE id = ?1", [&taken]).unwrap();
    let link_ref = || secrets.query_row("SELECT link FROM secrets WHERE project_id = ?1 AND key = 'ELASTICSEARCH_URL'", [&project], |r| r.get::<_, String>(0)).unwrap();
    let control_ref = || secrets.query_row("SELECT link FROM secrets WHERE project_id = ?1 AND key = 'ZZ_URL'", [&project], |r| r.get::<_, String>(0)).unwrap();
    // Before each start, the control names its cluster by name again.
    let control_by_name = || {
        let n = secrets.execute("UPDATE secrets SET link = replace(link, ?1, '\"ref\":\"zz\"') WHERE project_id = ?2 AND key = 'ZZ_URL'", [format!("\"ref\":\"{control}\""), project.clone()]).unwrap();
        assert_eq!(n, 1);
        written("ZZ_URL", 9_999_999_999_999);
    };
    // The start's pass over the links, through the control it rekeys after the link under test.
    let decided = || {
        let started = Instant::now();
        while !control_ref().contains(&format!("\"ref\":\"{control}\"")) {
            assert!(started.elapsed() < Duration::from_secs(30), "the start's pass never kept the control by id: {}", control_ref());
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    control_by_name();
    let r = Rolld::start_in(home.clone(), "search", false, &[], "/v1/info").await;
    decided();
    assert!(link_ref().contains("\"ref\":\"logs\""), "not rekeyed to a cluster the project doesn't trust: {}", link_ref());
    // At home in the project (trusted), but made after the link was written.
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{project}/homes/search/{taken}"), None).await;
    drop(r);
    written("ELASTICSEARCH_URL", 1000);
    control_by_name();
    let r = Rolld::start_in(home.clone(), "search", false, &[], "/v1/info").await;
    decided();
    assert!(link_ref().contains("\"ref\":\"logs\""), "not rekeyed to a cluster made after the link: {}", link_ref());
    // A comment edit writes the row now, keeping its link: the link is no newer for it.
    r.post(&format!("/v1/secrets/projects/{project}/environments/production/changes"), json!({ "ops": [{ "op": "set", "key": "ELASTICSEARCH_URL", "comment": "edited" }] })).await;
    drop(r);
    control_by_name();
    let r = Rolld::start_in(home.clone(), "search", false, &[], "/v1/info").await;
    decided();
    assert!(link_ref().contains("\"ref\":\"logs\""), "not rekeyed after a comment edit: {}", link_ref());
    drop(r);
    // Made before it, but restored after it.
    search.execute("UPDATE search_clusters SET created_at = 0, restored_at = 2 WHERE id = ?1", [&taken]).unwrap();
    control_by_name();
    let _r = Rolld::start_in(home.clone(), "search", false, &[], "/v1/info").await;
    decided();
    assert!(link_ref().contains("\"ref\":\"logs\""), "not rekeyed to a cluster restored after the link: {}", link_ref());
}

/// roll's MCP gateway reads a project upstream's `roll://` credential through roll secrets
/// (`ForMcp`): bound as whoever registers it, resolved as them at each request, rotations included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_mcp_upstreams_roll_credential_resolves_through_roll_secrets() {
    // A 2025-11-25 MCP server listing no tools, keeping every Authorization it was sent.
    let sent: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let kept = sent.clone();
    let upstream = axum::Router::new().route(
        "/mcp",
        axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(msg): axum::Json<Value>| {
            let kept = kept.clone();
            async move {
                use axum::response::IntoResponse;
                kept.lock().unwrap().push(headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string());
                let result = match msg["method"].as_str() {
                    Some("initialize") => json!({ "protocolVersion": "2025-11-25", "capabilities": { "tools": {} }, "serverInfo": { "name": "tracker", "version": "1" } }),
                    Some("tools/list") => json!({ "tools": [] }),
                    _ => return axum::http::StatusCode::ACCEPTED.into_response(),
                };
                axum::Json(json!({ "jsonrpc": "2.0", "id": msg["id"], "result": result })).into_response()
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let r = Rolld::start_in(Arc::new(tempfile::tempdir().unwrap()), "search", false, &[("ROLL_MCP_GATEWAY_ALLOW_PRIVATE", "1")], "/v1/info").await;
    let project = Project::new(&r).await.id;
    let key = format!("/v1/secrets/projects/{project}/environments/production/secrets/TRACKER_KEY");
    r.call(reqwest::Method::PUT, &key, Some(json!({ "value": "fake-tracker-key-one" }))).await;
    let made = r.post("/v1/mcp/upstreams", json!({ "name": "tracker", "url": url, "project": project, "credential": { "value": "roll://production/TRACKER_KEY" } })).await;
    assert_eq!(made["credential"]["ref"], "roll://production/TRACKER_KEY", "{made}");
    let review = format!("/v1/mcp/upstreams/{}/review", made["id"].as_str().unwrap());
    r.call(reqwest::Method::POST, &review, None).await;
    assert!(sent.lock().unwrap().iter().all(|a| a == "Bearer fake-tracker-key-one"), "{:?}", sent.lock().unwrap());
    r.call(reqwest::Method::PUT, &key, Some(json!({ "value": "fake-tracker-key-two" }))).await;
    r.call(reqwest::Method::POST, &review, None).await;
    assert_eq!(sent.lock().unwrap().last().map(String::as_str), Some("Bearer fake-tracker-key-two"), "a rotation counts at the next request");
}

/// roll apps shows a service's values from roll secrets only as roll secrets would show them to
/// the asker: a token that may reveal staging, but not production, gets a 403 for staging's
/// values and shell once a staging key references production (the service reads it), and can't
/// write such a reference itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn apps_shows_a_staging_reference_to_production_only_to_who_may_reveal_production() {
    // With search: the harness reads every rolld's search address.
    let r = Rolld::start("apps,search", false).await;
    let project = Project::new(&r).await.id;
    let secrets = format!("/v1/secrets/projects/{project}/environments");
    r.call(reqwest::Method::PUT, &format!("{secrets}/production/secrets/DB_PASSWORD"), Some(json!({ "value": "fake-production-password" }))).await;
    r.call(reqwest::Method::PUT, &format!("{secrets}/staging/secrets/LOG_LEVEL"), Some(json!({ "value": "debug" }))).await;
    let svc = r.post("/v1/apps/services", json!({ "project": project, "name": "web", "source": { "kind": "upload" } })).await;
    let staging = format!("/v1/apps/services/{}/environments/staging", svc["id"].as_str().unwrap());
    r.call(reqwest::Method::PUT, &staging, Some(json!({}))).await;
    let rules = json!([
        { "product": "secrets", "resources": [{ "project": project }], "environments": ["staging"], "actions": { "read": "allow", "write": "allow", "reveal": "allow" } },
        { "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "reveal": "allow", "admin": "allow" } },
    ]);
    let token = r.post("/v1/access/tokens", json!({ "name": "staging", "rules": rules })).await["token"].as_str().unwrap().to_string();
    let as_token = |method: reqwest::Method, path: String, body: Option<Value>| {
        let mut rb = r.http.request(method, format!("{}{path}", r.api)).bearer_auth(&token);
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        async move {
            let a = rb.send().await.unwrap();
            (a.status().as_u16(), a.text().await.unwrap())
        }
    };
    let values = format!("{staging}/variables/values");
    let (s, v) = as_token(reqwest::Method::GET, values.clone(), None).await;
    assert!(s == 200 && v.contains("debug"), "staging's own values: {s} {v}");

    // It can't make staging read production itself.
    let reference = json!({ "value": "${production.DB_PASSWORD}" });
    let (s, e) = as_token(reqwest::Method::PUT, format!("{secrets}/staging/secrets/DB_URL"), Some(reference.clone())).await;
    assert_eq!(s, 403, "{e}");
    // Someone who may reveal production does: the service reads production's value.
    r.call(reqwest::Method::PUT, &format!("{secrets}/staging/secrets/DB_URL"), Some(reference)).await;
    assert_eq!(r.get(&values).await["DB_URL"], "fake-production-password");
    // The token sees none of it, in the values or in a shell.
    let (s, e) = as_token(reqwest::Method::GET, values, None).await;
    assert!(s == 403 && e.contains("DB_URL") && !e.contains("fake-production-password"), "{s} {e}");
    let (s, e) = as_token(reqwest::Method::POST, format!("{staging}/shell/sessions"), Some(json!({}))).await;
    assert!(s == 403 && e.contains("roll secrets"), "{s} {e}");
}

/// roll apps shows a person a service's values from an environment that asks for approved reveals
/// (docs/secrets.md, "Approved reveals") only as roll secrets would: an admin account's session
/// (a person, who waits; roll apps is the admins' for now) gets 403 `reveal_approval_required` from
/// `…/variables/values` until another person approves her reveal request, then the values once
/// (the service's folder and the root under one approval), and the refusal again after. Her own
/// token's approval is never spent by its job through roll MCP.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn apps_shows_a_gated_persons_values_only_under_an_approval_used_once() {
    const DASHBOARD: &str = "https://roll.sh";
    let home = Arc::new(tempfile::tempdir().unwrap());
    let outbox = home.path().join("outbox");
    // With search: the harness reads every rolld's search address.
    let r = Rolld::start_in(home, "apps,search", false, &[("ROLL_ACCOUNTS_OUTBOX", outbox.to_str().unwrap()), ("ROLL_DASHBOARD_ORIGIN", DASHBOARD)], "/v1/info").await;
    let cookie = sign_in(&r, &outbox).await;
    let session = r.http.get(format!("{}/v1/accounts/session", r.api)).header("cookie", &cookie).send().await.unwrap().json::<Value>().await.unwrap();
    let csrf = session["csrf"].as_str().unwrap().to_string();
    let her = session["user"]["id"].as_str().expect("her id");
    r.call(reqwest::Method::PATCH, &format!("/v1/accounts/users/{her}"), Some(json!({ "admin": true }))).await;
    let as_ada = |method: reqwest::Method, path: String, body: Option<Value>| {
        let mut rb = r.http.request(method, format!("{}{path}", r.api)).header("cookie", &cookie).header("origin", DASHBOARD).header("x-roll-csrf", &csrf);
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        async move {
            let a = rb.send().await.unwrap();
            (a.status().as_u16(), a.json::<Value>().await.unwrap_or_default())
        }
    };
    let project = Project::new(&r).await.id;
    let secrets = format!("/v1/secrets/projects/{project}/environments/production");
    let svc = r.post("/v1/apps/services", json!({ "project": project, "name": "web", "source": { "kind": "upload" } })).await;
    let id = svc["id"].as_str().unwrap().to_string();
    r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{id}/environments/production"), Some(json!({}))).await;
    r.call(reqwest::Method::PUT, &format!("{secrets}/secrets/DB_PASSWORD"), Some(json!({ "value": "fake-production-password" }))).await;
    r.call(reqwest::Method::PUT, &format!("{secrets}/secrets/WEB_KEY?path=/services/{id}"), Some(json!({ "value": "fake-web-key" }))).await;
    r.call(reqwest::Method::PUT, &format!("{secrets}/policy"), Some(json!({ "protected": true, "approvals": 0, "reveal_approval": true }))).await;
    let values = format!("/v1/apps/services/{id}/environments/production/variables/values");
    let refused = |(s, v): (u16, Value)| {
        assert_eq!((s, v["code"].as_str()), (403, Some("reveal_approval_required")), "{v}");
        assert!(!v.to_string().contains("fake-"), "never a value: {v}");
    };
    refused(as_ada(reqwest::Method::GET, values.clone(), None).await);

    let (s, asked) = as_ada(reqwest::Method::POST, format!("{secrets}/reveal-requests"), Some(json!({ "reason": "checking the web service's settings" }))).await;
    assert_eq!(s, 201, "{asked}");
    let approve = format!("{secrets}/reveal-requests/{}/approve", asked["id"].as_str().unwrap());
    assert_eq!(r.post(&approve, json!({})).await["state"], "approved");
    let (s, v) = as_ada(reqwest::Method::GET, values.clone(), None).await;
    assert_eq!((s, v["DB_PASSWORD"].as_str(), v["WEB_KEY"].as_str()), (200, Some("fake-production-password"), Some("fake-web-key")), "{v}");
    refused(as_ada(reqwest::Method::GET, values.clone(), None).await);

    // Her own token (an agent's) opens a request of its own, approved; its tool call through roll
    // MCP never spends it (review 33, finding 1: a job prints every value, and roll apps asks roll
    // secrets with the call's MCP mark), and the token's own read still does.
    let rules = json!([
        { "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "deploy": "allow", "reveal": "allow" } },
        { "product": "secrets", "resources": "*", "actions": { "read": "allow", "write": "allow", "reveal": "allow" } },
    ]);
    let (s, made) = as_ada(reqwest::Method::POST, "/v1/access/tokens".into(), Some(json!({ "name": "agent", "rules": rules }))).await;
    let token = made["token"].as_str().unwrap_or_else(|| panic!("{s} {made}")).to_string();
    let as_token = |method: reqwest::Method, path: String, body: Option<Value>| {
        let mut rb = r.http.request(method, format!("{}{path}", r.api)).bearer_auth(&token).header("accept", "application/json");
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        async move {
            let a = rb.send().await.unwrap();
            (a.status().as_u16(), a.json::<Value>().await.unwrap_or_default())
        }
    };
    refused(as_token(reqwest::Method::GET, values.clone(), None).await);
    let (s, asked) = as_token(reqwest::Method::POST, format!("{secrets}/reveal-requests"), Some(json!({ "reason": "the agent checks the web service" }))).await;
    assert_eq!(s, 201, "{asked}");
    assert_eq!(r.post(&format!("{secrets}/reveal-requests/{}/approve", asked["id"].as_str().unwrap()), json!({})).await["state"], "approved");
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "apps_run_job", "arguments": { "service": id, "env": "production", "command": "env" } } });
    let (s, v) = as_token(reqwest::Method::POST, "/v1/mcp".into(), Some(call)).await;
    assert!(s == 200 && v["result"]["isError"] == true && v.to_string().contains("never uses one") && !v.to_string().contains("fake-"), "{s} {v}");
    let (s, v) = as_token(reqwest::Method::GET, values, None).await;
    assert_eq!((s, v["DB_PASSWORD"].as_str()), (200, Some("fake-production-password")), "still the token's to spend: {v}");
}

/// roll secrets as apps' env store (docs/apps/README.md): each service reads its environment's root
/// and its own folder, `/services/<id>`, never a sibling's; its folder wins over the root. Its
/// variables move there as whoever asks (their grant): one who may only read roll secrets is
/// refused and the variables stay in roll apps untouched; one who may write moves the plain ones
/// as one change of theirs, sealed ones as sensitive keys, and a reference variable stays. Then a
/// plain variable set through roll apps is written there, as the setter. A service deleted for good
/// takes its folder with it, as whoever deletes it (a sync on it pauses); one who may not delete
/// the folder still deletes the service, and the folder stays, the answer saying why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_service_reads_its_own_folder_and_its_variables_move_there_as_the_caller() {
    // With search: the harness reads every rolld's search address.
    let rolld = Rolld::start("apps,search", false).await;
    let r = &rolld;
    let project = Project::new(r).await.id;
    let secrets = format!("/v1/secrets/projects/{project}/environments/production");
    let put = |path: String, key: &str, value: &str| {
        let (url, body) = (format!("{secrets}/secrets/{key}?path={path}"), json!({ "value": value }));
        async move { r.call(reqwest::Method::PUT, &url, Some(body)).await }
    };
    put("/".into(), "SHARED", "from-root").await;
    put("/".into(), "CLASH", "from-root").await;
    let mut ids = Vec::new();
    for name in ["web", "worker"] {
        let svc = r.post("/v1/apps/services", json!({ "project": project, "name": name, "source": { "kind": "upload" } })).await;
        let id = svc["id"].as_str().unwrap().to_string();
        r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{id}/environments/production"), Some(json!({}))).await;
        ids.push(id);
    }
    let (web, worker) = (ids[0].clone(), ids[1].clone());
    put(format!("/services/{web}"), "CLASH", "from-web").await;
    put(format!("/services/{web}"), "WEB_ONLY", "fake-web-key").await;
    put(format!("/services/{worker}"), "WORKER_ONLY", "fake-worker-key").await;
    let env = |id: &str| format!("/v1/apps/services/{id}/environments/production");
    let values = |id: &str| {
        let url = format!("{}/variables/values", env(id));
        async move { r.get(&url).await }
    };

    let w = values(&web).await;
    assert_eq!((w["SHARED"].as_str(), w["CLASH"].as_str(), w["WEB_ONLY"].as_str()), (Some("from-root"), Some("from-web"), Some("fake-web-key")), "{w}");
    assert!(w.get("WORKER_ONLY").is_none(), "never a sibling's folder: {w}");
    let k = values(&worker).await;
    assert_eq!((k["CLASH"].as_str(), k["WORKER_ONLY"].as_str()), (Some("from-root"), Some("fake-worker-key")), "{k}");
    assert!(k.get("WEB_ONLY").is_none(), "never a sibling's folder: {k}");
    // The listing says where each comes from.
    let listed = r.get(&format!("{}/variables", env(&web))).await;
    let path_of = |l: &Value, n: &str| l["vars"].as_array().unwrap().iter().find(|v| v["name"] == n).and_then(|v| v["path"].as_str().map(str::to_string));
    assert_eq!(path_of(&listed, "CLASH"), Some(format!("/services/{web}")), "{listed}");
    assert_eq!(path_of(&listed, "SHARED").as_deref(), Some("/"), "{listed}");
    assert_eq!(listed["store"]["state"], "apps", "{listed}");
    assert_eq!(listed["store"]["folder"], format!("/services/{web}"));

    // worker's own variables: plain, sealed, a reference.
    let vars = format!("{}/variables", env(&worker));
    r.call(reqwest::Method::PATCH, &vars, Some(json!({ "set": { "LOG_LEVEL": "debug", "SIGNING_KEY": "fake-signing-key", "GREETING": "${{ LOG_LEVEL }}" }, "seal": ["SIGNING_KEY"] }))).await;
    let token = |name: &str, actions: Value| {
        let rules = json!([
            { "product": "secrets", "resources": [{ "project": project }], "environments": ["production"], "actions": actions },
            { "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "reveal": "allow", "deploy": "allow", "admin": "allow", "delete": "allow" } },
        ]);
        let body = json!({ "name": name, "rules": rules });
        async move { r.post("/v1/access/tokens", body).await["token"].as_str().unwrap().to_string() }
    };
    let as_token = |token: String, method: reqwest::Method, path: String, body: Option<Value>| {
        let mut rb = r.http.request(method, format!("{}{path}", r.api)).bearer_auth(token);
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        async move {
            let a = rb.send().await.unwrap();
            (a.status().as_u16(), a.text().await.unwrap())
        }
    };
    let folder_keys = || {
        let url = format!("{secrets}/secrets?path=/services/{worker}");
        async move { r.get(&url).await.as_array().unwrap().iter().map(|s| s["key"].as_str().unwrap().to_string()).collect::<Vec<_>>() }
    };
    // A reference into another service's folder is a way to read it: roll secrets' reveal there.
    let blind = token("blind", json!({ "read": "allow", "write": "allow" })).await;
    let (s, e) = as_token(blind, reqwest::Method::PATCH, format!("{}/variables", env(&web)), Some(json!({ "set": { "CACHE": "${{ worker.WORKER_ONLY }}" } }))).await;
    assert!(s == 403 && e.contains("WORKER_ONLY"), "{s} {e}");

    // Someone who may only read roll secrets: refused, and nothing moves.
    let reader = token("reader", json!({ "read": "allow", "reveal": "allow" })).await;
    let (s, e) = as_token(reader.clone(), reqwest::Method::POST, format!("{vars}/move"), None).await;
    assert!(s == 403 && e.contains("stay in roll apps, untouched"), "{s} {e}");
    assert!(!e.contains("fake-signing-key") && !e.contains("debug"), "never a value: {e}");
    assert_eq!(folder_keys().await, ["WORKER_ONLY"]);
    let listed = r.get(&vars).await;
    assert_eq!(listed["store"]["state"], "apps", "{listed}");
    let sources: Vec<(String, String)> = listed["vars"].as_array().unwrap().iter().map(|v| (v["name"].as_str().unwrap().to_string(), v["source"].as_str().unwrap().to_string())).collect();
    assert!(sources.contains(&("LOG_LEVEL".into(), "service".into())) && sources.contains(&("SIGNING_KEY".into(), "service".into())), "{listed}");

    // Someone who may write it: one change of theirs; the reference stays roll apps'.
    let writer = token("mover", json!({ "read": "allow", "write": "allow", "reveal": "allow" })).await;
    let (s, moved) = as_token(writer.clone(), reqwest::Method::POST, format!("{vars}/move"), None).await;
    assert_eq!(s, 200, "{moved}");
    let moved: Value = serde_json::from_str(&moved).unwrap();
    assert_eq!(moved["state"], "moved", "{moved}");
    assert_eq!(moved["moved"], json!(["LOG_LEVEL", "SIGNING_KEY"]), "{moved}");
    assert_eq!(moved["kept"][0]["name"], "GREETING", "{moved}");
    let mut keys = folder_keys().await;
    keys.sort();
    assert_eq!(keys, ["LOG_LEVEL", "SIGNING_KEY", "WORKER_ONLY"]);
    let signing = r.get(&format!("{secrets}/secrets/SIGNING_KEY?path=/services/{worker}")).await;
    assert!(signing["tags"].as_array().unwrap().iter().any(|t| t == "sensitive"), "a sealed variable is a sensitive key: {signing}");
    let change = &r.get(&format!("{secrets}/changes?limit=1")).await[0];
    assert!(change["path"] == format!("/services/{worker}") && change["by"] != "operator" && change["keys"] == 2, "made as the mover: {change}");
    // Read from the folder now; roll apps' copies stay until a deploy resolves from it.
    let listed = r.get(&vars).await;
    assert_eq!(listed["store"]["state"], "moved", "{listed}");
    assert_eq!(path_of(&listed, "LOG_LEVEL"), Some(format!("/services/{worker}")), "{listed}");
    let k = values(&worker).await;
    assert_eq!((k["LOG_LEVEL"].as_str(), k["GREETING"].as_str()), (Some("debug"), Some("debug")), "{k}");
    assert!(k.get("SIGNING_KEY").is_none(), "still never shown: {k}");

    // A plain variable set through roll apps now goes to the folder, as whoever sets it.
    let (s, e) = as_token(reader.clone(), reqwest::Method::PATCH, vars.clone(), Some(json!({ "set": { "REGION": "eu" } }))).await;
    assert_eq!(s, 403, "{e}");
    let (s, e) = as_token(writer, reqwest::Method::PATCH, vars.clone(), Some(json!({ "set": { "REGION": "eu" } }))).await;
    assert_eq!(s, 200, "{e}");
    assert!(folder_keys().await.contains(&"REGION".to_string()));
    assert_eq!(values(&worker).await["REGION"], "eu");
    // The sibling still reads none of it.
    let w = values(&web).await;
    assert!(w.get("REGION").is_none() && w.get("LOG_LEVEL").is_none(), "{w}");

    // Deleted for good, a service's folder goes as whoever deletes it; a sync on it pauses.
    let sync = r.post(&format!("/v1/secrets/projects/{project}/syncs"), json!({ "environment": "production", "path": format!("/services/{worker}"), "kind": "notify", "target": { "url": "https://hooks.example.invalid/deploy" } })).await;
    let folders = || {
        let url = format!("{secrets}/folders?path=/services");
        async move { r.get(&url).await["folders"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap().to_string()).collect::<Vec<_>>() }
    };
    let remover = token("remover", json!({ "read": "allow", "delete": "allow" })).await;
    let (s, e) = as_token(remover.clone(), reqwest::Method::DELETE, format!("/v1/apps/services/{worker}"), None).await;
    assert_eq!(s, 204, "{e}");
    assert!(folders().await.contains(&format!("/services/{worker}")), "kept while a restore can bring the service back");
    let (s, gone) = as_token(remover, reqwest::Method::DELETE, format!("/v1/apps/services/{worker}"), None).await;
    assert_eq!(s, 200, "{gone}");
    let gone: Value = serde_json::from_str(&gone).unwrap();
    assert_eq!(gone["secrets"], json!({ "deleted": ["production"], "kept": [] }), "{gone}");
    assert!(!folders().await.contains(&format!("/services/{worker}")));
    let change = &r.get(&format!("{secrets}/changes?limit=1")).await[0];
    assert!(change["message"] == format!("deleted folder /services/{worker}") && change["by"] != "operator", "deleted as the remover: {change}");
    let syncs = r.get(&format!("/v1/secrets/projects/{project}/syncs")).await;
    let paused = syncs["syncs"].as_array().unwrap().iter().find(|s| s["id"] == sync["id"]).unwrap_or_else(|| panic!("{syncs}"));
    assert!(paused["paused_why"].as_str().is_some_and(|w| w.contains("was deleted")), "{paused}");

    // One who may not delete the folder still deletes the service; the folder stays, and why.
    let (s, e) = as_token(reader.clone(), reqwest::Method::DELETE, format!("/v1/apps/services/{web}"), None).await;
    assert_eq!(s, 204, "{e}");
    let (s, gone) = as_token(reader, reqwest::Method::DELETE, format!("/v1/apps/services/{web}"), None).await;
    assert_eq!(s, 200, "{gone}");
    let gone: Value = serde_json::from_str(&gone).unwrap();
    let kept = &gone["secrets"]["kept"][0];
    assert!(kept["environment"] == "production" && kept["kept"].as_str().is_some_and(|w| w.contains("may not delete")), "{gone}");
    assert!(!gone.to_string().contains("fake-web-key"), "never a value: {gone}");
    let s = r.http.get(format!("{}/v1/apps/services/{web}", r.api)).bearer_auth(TOKEN).send().await.unwrap().status();
    assert_eq!(s.as_u16(), 404, "the service is gone");
    assert!(folders().await.contains(&format!("/services/{web}")));
    let audit = r.get(&format!("/v1/apps/projects/{project}/activity?service={web}&action=purged")).await;
    assert!(audit.to_string().contains("may not delete"), "the audit log names it: {audit}");
}

/// A token whose roll secrets reveal stops at a service's own folder sets a reference to another
/// folder of the service's environment: refused, since it's read as its setter may, never as the
/// service's runtime (roll secrets' 70th review, §2). One to its own folder is bound to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_variables_reference_reads_only_what_its_setter_may_reveal() {
    // With search: the harness reads every rolld's search address.
    let rolld = Rolld::start("apps,search", false).await;
    let r = &rolld;
    let project = Project::new(r).await.id;
    let svc = r.post("/v1/apps/services", json!({ "project": project, "name": "api", "source": { "kind": "upload" } })).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    r.call(reqwest::Method::PUT, &env, Some(json!({}))).await;
    let secrets = format!("/v1/secrets/projects/{project}/environments/production/secrets");
    r.call(reqwest::Method::PUT, &format!("{secrets}/ROOT_TOKEN?path=/admin"), Some(json!({ "value": "fake-root-token" }))).await;
    r.call(reqwest::Method::PUT, &format!("{secrets}/API_KEY?path=/services/{id}"), Some(json!({ "value": "fake-api-key" }))).await;
    let rules = json!([
        { "product": "secrets", "resources": [{ "project": project }], "environments": ["production"], "paths": [format!("/services/{id}")], "actions": { "read": "allow", "reveal": "allow" } },
        // `reveal` too: a write of production's variables asks it (review 31, finding 2).
        { "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "deploy": "allow", "reveal": "allow" } },
    ]);
    let token = r.post("/v1/access/tokens", json!({ "name": "api-deployer", "rules": rules })).await["token"].as_str().unwrap().to_string();
    let set = |value: String| {
        let rb = r.http.patch(format!("{}{env}/variables", r.api)).bearer_auth(&token).json(&json!({ "set": { "X": value } }));
        async move {
            let a = rb.send().await.unwrap();
            (a.status().as_u16(), a.text().await.unwrap())
        }
    };
    let (s, e) = set("roll://production/admin/ROOT_TOKEN".into()).await;
    assert_eq!(s, 403, "{e}");
    assert!(!e.contains("fake-root-token"), "never a value: {e}");
    let (s, e) = set(format!("roll://production/services/{id}/API_KEY")).await;
    assert_eq!(s, 200, "{e}");
}

/// A service's links become roll secrets' own links in its folder (docs/apps/links-in-secrets.md):
/// the move puts a linked Redis's (and, with Docker, a Postgres's) URL in production's
/// `/services/<id>` as a live link that's never inherited (`no-inherit`), the service reads the
/// same URL from there, and a preview based on production gets its branch's URL, never
/// production's: a preview that branched nothing gets none. A caller who may not link the
/// resource moves the variables without the links; another service's `${{ web.REDIS_URL }}` never
/// reads a link's key; an environment with data of its own gets its branches' URLs. Unlinking
/// deletes the folder's keys, and a managed key's credential at once. A linked bucket's access key, a credential of the link's own, is
/// issued by roll secrets per environment and per service: production's and staging's differ, a
/// second service linking the bucket gets its own (rotating web's never ends it) and, moved to
/// another owner, leaves none of its link keys in the old folder (that key ends), a preview gets
/// neither, and the link's old shared key is revoked once nothing that may hold it runs (with
/// Docker: not while a deployment made before the move still runs).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_links_url_moves_into_the_folder_and_a_preview_gets_its_branchs_never_productions() {
    const DASHBOARD: &str = "https://roll.sh";
    let docker = std::env::var("ROLL_SECRETS_DOCKER").is_ok_and(|v| v == "1");
    let home = Arc::new(tempfile::tempdir().unwrap());
    let outbox = home.path().join("outbox");
    let signs_in = [("ROLL_ACCOUNTS_OUTBOX", outbox.to_str().unwrap()), ("ROLL_DASHBOARD_ORIGIN", DASHBOARD)];
    // With search: the harness reads every rolld's search address.
    let r = &Rolld::start_in(home, if docker { "postgres,apps,redis,search,storage" } else { "apps,redis,search,storage" }, docker, &signs_in, "/v1/info").await;
    let project = Project::new(r).await.id;
    let svc = r.post("/v1/apps/services", json!({ "project": project, "name": "web", "source": { "kind": "upload" } })).await;
    let web = svc["id"].as_str().unwrap().to_string();
    let env = |e: &str| format!("/v1/apps/services/{web}/environments/{e}");
    r.call(reqwest::Method::PUT, &env("production"), Some(json!({}))).await;
    let on_canvas = |kind: &'static str, id: String| {
        let path = format!("/v1/workspace/projects/{project}/resources/{kind}/{id}");
        async move { r.call(reqwest::Method::PUT, &path, Some(json!({ "x": 0, "y": 0 }))).await }
    };
    let cache = r.post("/v1/redis/databases", json!({ "name": "cache" })).await["id"].as_str().unwrap().to_string();
    on_canvas("redis", cache.clone()).await;
    r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{web}/links/redis/{cache}"), Some(json!({}))).await;
    let mut linked = vec![("redis", cache.clone(), "REDIS_URL")];
    if docker {
        let db = r.post("/v1/projects", json!({ "name": "shopdb" })).await["id"].as_str().unwrap().to_string();
        on_canvas("postgres", db.clone()).await;
        r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{web}/links/postgres/{db}"), Some(json!({}))).await;
        linked.push(("postgres", db, "DATABASE_URL"));
    }
    // A bucket: its access key is the link's own credential, made once by roll apps until the move.
    r.post("/v1/storage/buckets", json!({ "name": "assets" })).await;
    on_canvas("bucket", "assets".to_string()).await;
    r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{web}/links/bucket/assets"), Some(json!({}))).await;
    let storage = r.get("/v1/storage").await;
    let (endpoint, region) = (storage["endpoint"].as_str().unwrap().to_string(), storage["region"].as_str().unwrap().to_string());
    let key_of = |v: &Value| (v["AWS_ACCESS_KEY_ID"].as_str().unwrap_or_default().to_string(), v["AWS_SECRET_ACCESS_KEY"].as_str().unwrap_or_default().to_string());
    let puts = |k: (String, String)| {
        let (endpoint, region) = (endpoint.clone(), region.clone());
        async move { s3_puts(&endpoint, &region, &k.0, &k.1).await }
    };
    let values = |e: &str| {
        let url = format!("{}/variables/values", env(e));
        async move { r.get(&url).await }
    };
    r.call(reqwest::Method::PATCH, &format!("{}/variables", env("production")), Some(json!({ "set": { "LOG_LEVEL": "debug" } }))).await;
    let before = values("production").await;
    let shared = key_of(&before);
    assert!(puts(shared.clone()).await, "the link's own key writes the bucket: {before}");
    let secrets = format!("/v1/secrets/projects/{project}/environments");
    let folder_has = |name: &'static str| {
        let url = format!("{secrets}/production/secrets?path=/services/{web}");
        async move { r.get(&url).await.as_array().unwrap().iter().any(|k| k["key"] == name) }
    };

    // A token that may write the folder but not link the databases: the variables move without
    // the links, which stay roll apps' (the answer says why).
    let rules = json!([
        { "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "deploy": "allow" } },
        { "product": "secrets", "resources": [{ "project": project }], "environments": ["production"], "actions": { "read": "allow", "write": "allow" } },
    ]);
    let no_link = r.post("/v1/access/tokens", json!({ "name": "no-link", "rules": rules })).await["token"].as_str().unwrap().to_string();
    let a = r.http.post(format!("{}{}/variables/move", r.api, env("production"))).bearer_auth(&no_link).json(&json!({})).send().await.unwrap();
    let (s, partial) = (a.status().as_u16(), a.text().await.unwrap());
    assert_eq!(s, 200, "{partial}");
    let partial: Value = serde_json::from_str(&partial).unwrap();
    assert!(partial["state"] == "moved" && partial["moved"] == json!(["LOG_LEVEL"]) && partial["links_refused"].as_str().is_some(), "{partial}");
    assert!(folder_has("LOG_LEVEL").await && !folder_has("REDIS_URL").await);
    assert_eq!(values("production").await["REDIS_URL"], before["REDIS_URL"], "roll apps still resolves the link");

    // Asked as someone who may, the links follow.
    let moved = r.post(&format!("{}/variables/move", env("production")), json!({})).await;
    assert_eq!(moved["state"], "moved", "{moved}");
    assert!(moved["links"].as_array().is_some_and(|l| l.iter().any(|n| n == "REDIS_URL")), "{moved}");
    let folder = r.get(&format!("{secrets}/production/secrets?path=/services/{web}")).await;
    for (kind, id, name) in &linked {
        let key = folder.as_array().unwrap().iter().find(|k| k["key"] == *name).unwrap_or_else(|| panic!("{name} is in production's folder: {folder}"));
        assert_eq!((key["link"]["kind"].as_str(), key["link"]["ref"].as_str(), key["link"]["field"].as_str()), (Some(*kind), Some(id.as_str()), Some("url")), "{key}");
        assert!(key["tags"].as_array().unwrap().iter().any(|t| t == "no-inherit"), "never inherited: {key}");
    }
    // The service reads the same URLs from there.
    let after = values("production").await;
    for (_, _, name) in &linked {
        assert!(after[name].as_str().is_some_and(|v| !v.is_empty()) && after[name] == before[name], "{name}: {after}");
    }
    if docker {
        assert_eq!(after["PGHOST"], before["PGHOST"], "the URL's parts come with it");
    }
    // The bucket's key is production's own now, issued by roll secrets into the folder (managed,
    // never inherited), and the link's shared one goes once nothing that may hold it runs.
    let key = folder.as_array().unwrap().iter().find(|k| k["key"] == "AWS_ACCESS_KEY_ID").unwrap_or_else(|| panic!("the bucket's key is in production's folder: {folder}"));
    assert_eq!((key["link"]["kind"].as_str(), key["link"]["mode"].as_str()), (Some("bucket"), Some("managed")), "{key}");
    assert!(key["tags"].as_array().unwrap().iter().any(|t| t == "no-inherit"), "never inherited: {key}");
    let production_key = key_of(&after);
    assert!(production_key.0 != shared.0 && puts(production_key.clone()).await, "production's own key: {after}");
    let began = Instant::now();
    while puts(shared.clone()).await {
        assert!(began.elapsed() < Duration::from_secs(60), "the shared key is revoked once nothing holds it");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // Rotating the link rotates production's key in roll secrets; the previous one is retired once
    // nothing that may hold it runs (nothing does here).
    let rot = r.post(&format!("/v1/apps/services/{web}/links/bucket/assets/rotate"), json!({})).await;
    let rotated_key = key_of(&values("production").await);
    assert!(rotated_key.0 != production_key.0 && puts(rotated_key).await, "the new key works: {rot}");
    let began = Instant::now();
    while puts(production_key.clone()).await {
        assert!(began.elapsed() < Duration::from_secs(60), "the previous key is retired");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // Another service's reference never reads them: a link's keys aren't web's own variables.
    let worker = r.post("/v1/apps/services", json!({ "project": project, "name": "worker", "source": { "kind": "upload" } })).await["id"].as_str().unwrap().to_string();
    let worker_env = format!("/v1/apps/services/{worker}/environments/production");
    r.call(reqwest::Method::PUT, &worker_env, Some(json!({}))).await;
    r.call(reqwest::Method::PATCH, &format!("{worker_env}/variables"), Some(json!({ "set": { "CACHE": "${{ web.REDIS_URL }}" } }))).await;
    let w = r.get(&format!("{worker_env}/variables/values")).await;
    assert!(!w.to_string().contains(after["REDIS_URL"].as_str().unwrap()), "never web's link key: {w}");
    // worker links the bucket too: once its variables move, its folder's key is its own (roll
    // secrets shares an issued credential only within one folder), and rotating web's link ends
    // web's previous key, never worker's.
    r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{worker}/links/bucket/assets"), Some(json!({}))).await;
    let moved = r.post(&format!("{worker_env}/variables/move"), json!({})).await;
    assert!(moved["links"].as_array().is_some_and(|l| l.iter().any(|n| n == "AWS_ACCESS_KEY_ID")), "{moved}");
    let web_key = key_of(&values("production").await);
    let worker_key = key_of(&r.get(&format!("{worker_env}/variables/values")).await);
    assert!(worker_key.0 != web_key.0 && puts(worker_key.clone()).await, "worker's own key");
    let rot = r.post(&format!("/v1/apps/services/{web}/links/bucket/assets/rotate"), json!({})).await;
    let web_rotated = key_of(&values("production").await);
    assert!(web_rotated.0 != web_key.0 && puts(web_rotated).await, "web's new key works: {rot}");
    let began = Instant::now();
    while puts(web_key.clone()).await {
        assert!(began.elapsed() < Duration::from_secs(60), "web's previous key is retired");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(puts(worker_key.clone()).await, "worker's key keeps working after web's rotation");
    // Moved to another owner's project, worker leaves no link key in this project's folder: they
    // go as whoever offered it (this project's side), though the token accepting it may not touch
    // this project's secrets, and the key roll secrets issued there ends at once.
    let cookie = sign_in(r, &outbox).await;
    let session: Value = r.http.get(format!("{}/v1/accounts/session", r.api)).header("cookie", &cookie).send().await.unwrap().json().await.unwrap();
    let hers = r.http.post(format!("{}/v1/workspace/projects", r.api)).header("cookie", &cookie).header("origin", DASHBOARD).header("x-roll-csrf", session["csrf"].as_str().unwrap()).json(&json!({ "name": "notes" }));
    let hers = hers.send().await.unwrap().json::<Value>().await.unwrap()["id"].as_str().unwrap().to_string();
    let offered = r.post(&format!("/v1/apps/services/{worker}/transfer"), json!({ "project": hers })).await;
    let accept = format!("/v1/apps/transfers/{}/accept", offered["id"].as_str().unwrap());
    // An accept its write refuses (a service of that name there now) leaves its keys, and the
    // credentials it runs on, as they were.
    let clash = r.post("/v1/apps/services", json!({ "project": hers, "name": "worker", "source": { "kind": "upload" } })).await["id"].as_str().unwrap().to_string();
    let refused = r.http.post(format!("{}{accept}", r.api)).bearer_auth(TOKEN).json(&json!({})).send().await.unwrap();
    let (st, why) = (refused.status().as_u16(), refused.text().await.unwrap());
    assert!(st == 409 && why.contains("already has a service named worker"), "{st} {why}");
    let old_folder = r.get(&format!("{secrets}/production/secrets?path=/services/{worker}")).await;
    assert!(old_folder.as_array().unwrap().iter().any(|k| k["link"]["kind"] == "bucket"), "its link key stays: {old_folder}");
    assert!(puts(worker_key.clone()).await, "its key still works");
    for _ in 0..2 {
        r.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{clash}"), None).await;
    }
    let rules = json!([{ "product": "apps", "resources": [{ "project": hers }], "actions": { "read": "allow", "admin": "allow" } }]);
    let theirs = r.post("/v1/access/tokens", json!({ "name": "notes-admin", "rules": rules })).await["token"].as_str().unwrap().to_string();
    let accepted = r.http.post(format!("{}{accept}", r.api)).bearer_auth(&theirs).json(&json!({})).send().await.unwrap();
    let (st, accepted) = (accepted.status().as_u16(), accepted.text().await.unwrap());
    assert!(st == 200 && !accepted.contains("links' keys"), "{st} {accepted}");
    let old_folder = r.get(&format!("{secrets}/production/secrets?path=/services/{worker}")).await;
    assert!(old_folder.as_array().unwrap().iter().all(|k| k["link"].is_null()), "no link key stays behind: {old_folder}");
    let audit = r.get(&format!("/v1/secrets/projects/{project}/audit?env=production")).await;
    let by_offerer = audit.as_array().unwrap().iter().find(|e| e["actor"] == format!("apps:move:{worker}")).cloned();
    assert!(by_offerer.is_some(), "deleted as whoever offered it, roll acting for them: {audit}");
    let began = Instant::now();
    while puts(worker_key.clone()).await {
        assert!(began.elapsed() < Duration::from_secs(60), "the key issued in the old project stops working");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    // A preview based on production, as roll previews makes it: its branches' URLs as its own
    // keys, and what it branched named.
    let preview = |name: &'static str, own: Vec<(&'static str, String)>, branched: Vec<(&'static str, String)>| {
        let path = format!("{secrets}/{name}");
        let body = json!({
            "base": "production", "ttl_minutes": 60, "trusted": true, "replace": true,
            "secrets": own.iter().map(|(k, v)| json!({ "op": "set", "key": k, "value": v })).collect::<Vec<_>>(),
            "branches": branched.iter().map(|(k, p)| json!({ "kind": k, "parent": p })).collect::<Vec<_>>(),
        });
        let apps_env = env(name);
        async move {
            r.call(reqwest::Method::PUT, &path, Some(body)).await;
            r.call(reqwest::Method::PUT, &apps_env, Some(json!({ "branch": null, "ephemeral": true }))).await;
        }
    };
    let branch_url = |name: &str| if name == "REDIS_URL" { "redis://default:fake-branch-pass@127.0.0.1:1/0".to_string() } else { "postgres://branch_role:fake-branch-pass@127.0.0.1:1/main".to_string() };
    preview("pv-1", linked.iter().map(|(_, _, n)| (*n, branch_url(n))).collect(), linked.iter().map(|(k, id, _)| (*k, id.clone())).collect()).await;
    let v = values("pv-1").await;
    for (_, _, name) in &linked {
        assert_eq!(v[name].as_str(), Some(branch_url(name).as_str()), "{name} is the branch's: {v}");
        assert_ne!(v[name], after[name], "never production's");
    }
    assert!(v.get("AWS_ACCESS_KEY_ID").is_none() && v.get("AWS_SECRET_ACCESS_KEY").is_none(), "none of production's bucket key: {v}");
    // One that branched nothing reads none of production's links either.
    preview("pv-2", vec![], vec![]).await;
    let v = values("pv-2").await;
    for (_, _, name) in linked.iter().map(|(k, i, n)| (*k, i.clone(), *n)).chain([("bucket", String::new(), "AWS_ACCESS_KEY_ID")]) {
        assert!(v.get(name).is_none(), "{name} isn't inherited: {v}");
    }

    // staging (sharing production's, as the operator made it) moved, then given data of its own:
    // its links are its branches', through roll apps, never the folder's keys to the databases,
    // and never missing.
    r.call(reqwest::Method::PUT, &env("staging"), Some(json!({ "data": "none" }))).await;
    let s = r.post(&format!("{}/variables/move", env("staging")), json!({})).await;
    assert!(s["links"].as_array().is_some_and(|l| l.iter().any(|n| n == "REDIS_URL")), "{s}");
    // Its own bucket key, issued for staging: never production's.
    let staging_key = key_of(&values("staging").await);
    assert!(staging_key.0 != production_key.0 && staging_key.0 != shared.0 && puts(staging_key).await, "staging's own key");
    r.call(reqwest::Method::PUT, &env("staging"), Some(json!({ "data": "branch" }))).await;
    let v = values("staging").await;
    for (_, _, name) in &linked {
        assert!(v[name].as_str().is_some_and(|u| !u.is_empty()) && v[name] != after[name], "{name} is staging's branch's: {v}");
    }

    // Unlinking deletes its keys from the folder; linking again after the move puts it straight
    // back, as whoever links it.
    let link = format!("/v1/apps/services/{web}/links/redis/{cache}");
    r.call(reqwest::Method::DELETE, &link, None).await;
    assert!(!folder_has("REDIS_URL").await);
    r.call(reqwest::Method::PUT, &link, Some(json!({}))).await;
    assert!(folder_has("REDIS_URL").await);
    let linked_key = key_of(&values("production").await);
    assert!(puts(linked_key.clone()).await, "production's key works while linked");
    r.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{web}/links/bucket/assets"), None).await;
    assert!(!folder_has("AWS_ACCESS_KEY_ID").await && !folder_has("AWS_SECRET_ACCESS_KEY").await, "unlinked, the bucket's keys go");
    // And their credential with them, at once: no grace after an unlink.
    let began = Instant::now();
    while puts(linked_key.clone()).await {
        assert!(began.elapsed() < Duration::from_secs(60), "an unlinked key stops working");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if docker {
        shared_key_waits_for_its_instances(r, &project, &puts).await;
    }
    // Deleting the service takes its link keys at once (the folder itself goes at the purge).
    r.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{web}"), None).await;
    for (_, _, name) in &linked {
        assert!(!folder_has(name).await, "{name} went with the service");
    }
}

/// A bucket link's shared key, handed over to roll secrets by the move, keeps working while a
/// deployment made with it runs, and is revoked once a redeploy replaced it. The deployment that
/// holds it is a token's that may deploy but not write roll secrets, so its link stayed roll apps'.
async fn shared_key_waits_for_its_instances<F: std::future::Future<Output = bool>>(r: &Rolld, project: &str, puts: &impl Fn((String, String)) -> F) {
    let start = "mkdir -p /tmp/w; httpd -f -p $PORT -h /tmp/w";
    let svc = r.post("/v1/apps/services", json!({ "project": project, "name": "box", "source": { "kind": "image", "image": "busybox:1.37" }, "run": { "port": 8080, "start": start, "memory_mb": 256, "cpu": 0.5 } })).await;
    let id = svc["id"].as_str().unwrap().to_string();
    // Its instances, and the project network's link relays and the network itself, removed
    // whatever happens: they outlive rolld.
    struct Gone(String, String);
    impl Drop for Gone {
        fn drop(&mut self) {
            let docker = |args: &[&str]| Command::new("docker").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
            let mut names: Vec<String> = docker(&["ps", "-a", "--filter", &format!("label=sh.roll.apps={}", self.0), "--format", "{{.Names}}"]).split_whitespace().map(String::from).collect();
            names.extend(docker(&["network", "inspect", &self.1, "-f", "{{range .Containers}}{{.Name}} {{end}}"]).split_whitespace().map(String::from));
            for name in names.iter().filter(|n| n.starts_with("roll-")) {
                docker(&["rm", "-f", "-v", name]);
            }
            docker(&["network", "rm", &self.1]);
        }
    }
    let _gone = Gone(id.clone(), format!("roll-apps-net-{}-production", project.strip_prefix("prj_").unwrap_or(project)));
    let env = format!("/v1/apps/services/{id}/environments/production");
    let live = |deploy: String| {
        let url = format!("{env}/deploys/{deploy}");
        async move {
            let began = Instant::now();
            loop {
                let d = r.get(&url).await;
                match d["status"].as_str().unwrap_or_default() {
                    "active" => break,
                    "queued" | "building" | "deploying" => assert!(began.elapsed() < Duration::from_secs(240), "the deploy never ended: {d}"),
                    _ => panic!("the deploy failed: {d}"),
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    };
    live(svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string()).await;
    // Linking where production is asks reveal on production too (review 33, finding 5); still no
    // roll secrets rule, so the link stays roll apps'.
    let rules = json!([
        { "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "deploy": "allow" } },
        { "product": "apps", "resources": "*", "environments": ["production"], "actions": { "reveal": "allow" } },
        { "product": "storage", "resources": "*", "actions": { "read": "allow", "reveal": "allow" } },
    ]);
    let apps_only = r.post("/v1/access/tokens", json!({ "name": "apps-only", "rules": rules })).await["token"].as_str().unwrap().to_string();
    let a = r.http.put(format!("{}/v1/apps/services/{id}/links/bucket/assets", r.api)).bearer_auth(&apps_only).json(&json!({})).send().await.unwrap();
    assert!(a.status().is_success(), "{}", a.text().await.unwrap());
    let a = r.http.post(format!("{}{env}/deploys", r.api)).bearer_auth(&apps_only).json(&json!({})).send().await.unwrap();
    let held: Value = a.json().await.unwrap();
    live(held["id"].as_str().unwrap_or_else(|| panic!("{held}")).to_string()).await;
    let v = r.get(&format!("{env}/variables/values")).await;
    let shared = (v["AWS_ACCESS_KEY_ID"].as_str().unwrap().to_string(), v["AWS_SECRET_ACCESS_KEY"].as_str().unwrap().to_string());
    assert!(puts(shared.clone()).await, "the deployment runs with the link's own key");
    let moved = r.post(&format!("{env}/variables/move"), json!({})).await;
    assert!(moved["links"].as_array().is_some_and(|l| l.iter().any(|n| n == "AWS_ACCESS_KEY_ID")), "{moved}");
    // Two revocation passes (every ten seconds): the running deployment still holds it.
    tokio::time::sleep(Duration::from_secs(21)).await;
    assert!(puts(shared.clone()).await, "kept while the deployment made with it runs");
    let from_folder = r.post(&format!("{env}/deploys"), json!({})).await["id"].as_str().unwrap().to_string();
    live(from_folder.clone()).await;
    let began = Instant::now();
    while puts(shared.clone()).await {
        assert!(began.elapsed() < Duration::from_secs(120), "revoked once the old deployment is gone");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // Rotating the link: roll secrets rotates box's key and box is redeployed with the new one;
    // the previous one is retired only once the deployment that ran with it has no instance left.
    let key = |v: &Value| (v["AWS_ACCESS_KEY_ID"].as_str().unwrap().to_string(), v["AWS_SECRET_ACCESS_KEY"].as_str().unwrap().to_string());
    let previous = key(&r.get(&format!("{env}/variables/values")).await);
    let rot = r.post(&format!("/v1/apps/services/{id}/links/bucket/assets/rotate"), json!({})).await;
    let rotated = key(&r.get(&format!("{env}/variables/values")).await);
    assert!(rotated.0 != previous.0 && puts(rotated).await, "the new key works: {rot}");
    let began = Instant::now();
    loop {
        let works = puts(previous.clone()).await;
        let running = r.get(&env).await["instances"].as_array().unwrap().iter().any(|i| i["deployment"] == from_folder.as_str());
        if !works {
            assert!(!running, "retired while {from_folder} still had an instance");
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(120), "the previous key is retired once its deployment is gone");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    r.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{id}"), None).await;
}

/// A production deploy writes roll secrets as its caller (the env store): roll apps moves the
/// environment's variables into the service's folder with the deploying token's grant, which the
/// gate decided only as apps `deploy`. A token whose roll secrets rule there asks, only reads, or
/// isn't there deploys all the same and writes nothing in roll secrets: nothing holds a deploy for
/// the second write, the answer says why it was refused (no value in it), and every variable stays
/// roll apps' own, what the deploy runs with. One that may write moves them. `/v1/access/check`
/// names that second write (`also`) as roll secrets decides it, and the policy what-if lists a
/// deploy whose second write a rules change would let through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_writes_roll_secrets_only_where_its_caller_may() {
    // With search: the harness reads every rolld's search address.
    let rolld = Rolld::start("apps,search", false).await;
    let r = &rolld;
    let project = Project::new(r).await.id;
    let secrets = format!("/v1/secrets/projects/{project}/environments/production");
    // An image no registry has: the deploys are accepted and never start a container.
    let svc = r.post("/v1/apps/services", json!({ "project": project, "name": "web", "source": { "kind": "image", "image": "busybox:0.0.0-roll-test-none" } })).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    r.call(reqwest::Method::PATCH, &format!("{env}/variables"), Some(json!({ "set": { "LOG_LEVEL": "debug", "SIGNING_KEY": "fake-signing-key" }, "seal": ["SIGNING_KEY"] }))).await;
    let folder = format!("/services/{id}");
    let folder_keys = || {
        let url = format!("{secrets}/secrets?path={folder}");
        async move { r.get(&url).await.as_array().unwrap().iter().map(|s| s["key"].as_str().unwrap().to_string()).collect::<Vec<_>>() }
    };
    let token = |name: &str, secrets_actions: Option<Value>| {
        let mut rules = vec![json!({ "product": "apps", "resources": "*", "actions": { "read": "allow", "deploy": "allow" } })];
        if let Some(a) = secrets_actions {
            rules.push(json!({ "product": "secrets", "resources": [{ "project": project }], "environments": ["production"], "actions": a }));
        }
        let body = json!({ "name": name, "rules": rules });
        async move {
            let t = r.post("/v1/access/tokens", body).await;
            (t["grant"]["id"].as_str().unwrap().to_string(), t["token"].as_str().unwrap().to_string())
        }
    };
    let deploy = |token: String| {
        let req = r.http.post(format!("{}{env}/deploys", r.api)).bearer_auth(token).json(&json!({}));
        async move {
            let a = req.send().await.unwrap();
            (a.status().as_u16(), a.text().await.unwrap())
        }
    };
    let also = |grant: String| {
        let check = json!({ "method": "POST", "path": format!("{env}/deploys"), "token": grant });
        async move {
            let c = r.post("/v1/access/check", check).await;
            assert_eq!((&c["decision"], &c["product"], &c["action"]), (&json!("allow"), &json!("apps"), &json!("deploy")), "the deploy itself: {c}");
            c["also"].clone()
        }
    };
    let second = format!("{project}:production:{folder}");

    let mut reads = String::new();
    for (name, actions, why) in [("asks", Some(json!({ "read": "allow", "write": "ask" })), "ask"), ("reads", Some(json!({ "read": "allow", "reveal": "allow" })), "don't allow"), ("no-secrets", None, "don't allow")] {
        let (grant, secret) = token(name, actions).await;
        if name == "reads" {
            reads = grant.clone();
        }
        let a = also(grant).await;
        assert_eq!((&a[0]["product"], &a[0]["action"], &a[0]["resource"], &a[0]["outcome"]), (&json!("secrets"), &json!("write"), &json!(second), &json!("deny")), "{name}: {a}");
        assert!(a[0]["why"].as_str().unwrap().contains(why), "{name}: {a}");
        let (s, d) = deploy(secret).await;
        assert_eq!(s, 202, "{name}: the deploy goes on: {d}");
        assert!(!d.contains("fake-signing-key") && !d.contains("debug"), "{name}: never a value: {d}");
        let d: Value = serde_json::from_str(&d).unwrap();
        let moved = &d["variables_move"];
        assert!(moved["state"] == "apps" && moved["refused"].is_string() && moved["message"].as_str().unwrap().contains("stay in roll apps, untouched"), "{name}: {moved}");
        assert!(folder_keys().await.is_empty(), "{name}: nothing written in roll secrets");
        // Nothing dropped: both still roll apps' own, and what the deploy resolves.
        let listed = r.get(&format!("{env}/variables")).await;
        assert_eq!(listed["store"]["state"], "apps", "{name}: {listed}");
        let values = r.get(&format!("{env}/variables/values")).await;
        assert_eq!(values["LOG_LEVEL"], "debug", "{name}: {values}");
        let sources: Vec<(&str, &str)> = listed["vars"].as_array().unwrap().iter().map(|v| (v["name"].as_str().unwrap(), v["source"].as_str().unwrap())).collect();
        assert!(sources.contains(&("LOG_LEVEL", "service")) && sources.contains(&("SIGNING_KEY", "service")), "{name}: {listed}");
    }

    // The what-if: letting the read-only token write there would let its deploy's second write
    // through; the deploy itself was allowed either way.
    let rules = json!([
        { "product": "apps", "resources": "*", "actions": { "read": "allow", "deploy": "allow" } },
        { "product": "secrets", "resources": [{ "project": project }], "actions": { "read": "allow", "write": "allow" } },
    ]);
    let sim = r.post("/v1/access/simulate", json!({ "token": reads, "rules": rules })).await;
    let row = sim["rows"].as_array().unwrap().iter().find(|row| row["route"] == "POST /v1/apps/services/{id}/environments/{env}/deploys").unwrap_or_else(|| panic!("{sim}"));
    assert_eq!((&row["was"], &row["would_be"]), (&json!("allow"), &json!("allow")), "{row}");
    assert_eq!(row["also"], json!([{ "product": "secrets", "action": "write", "resource": format!("{project}:{folder}"), "was": "deny", "would_be": "allow" }]), "{row}");
    assert_eq!(sim["totals"]["gained"], 1, "{sim}");

    // One that may write: its deploy moves them, as one change of its own.
    let (grant, secret) = token("writes", Some(json!({ "read": "allow", "write": "allow" }))).await;
    assert_eq!(also(grant).await, json!([{ "product": "secrets", "action": "write", "resource": second, "outcome": "allow" }]));
    let (s, d) = deploy(secret).await;
    assert_eq!(s, 202, "{d}");
    let d: Value = serde_json::from_str(&d).unwrap();
    assert_eq!((&d["variables_move"]["state"], &d["variables_move"]["moved"]), (&json!("moved"), &json!(["LOG_LEVEL", "SIGNING_KEY"])), "{d}");
    let mut keys = folder_keys().await;
    keys.sort();
    assert_eq!(keys, ["LOG_LEVEL", "SIGNING_KEY"]);
    let change = &r.get(&format!("{secrets}/changes?limit=1")).await[0];
    assert!(change["path"] == folder.as_str() && change["by"] != "operator", "made as the deploying token: {change}");
}

/// A roll apps log drain into roll search, end to end: rolld makes the drain's data stream (roll
/// apps' template, the stream, its retention) through search's console as the operator, mints a
/// key that may only append to that stream through the search link's provider, and the drain's
/// batch lands there as an ECS document through `_bulk`; the key reads and deletes nothing. Its
/// metrics data stream is made beside it, and the same key appends there through the cluster's
/// OTLP intake. A service's narrowed search link reads only its indices.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apps_drain_appends_to_its_own_search_data_stream() {
    let r = Rolld::start("apps,search", false).await;
    let p = Project::new(&r).await;
    let sc = r.post("/v1/search/clusters", json!({ "name": "logs" })).await;
    let id = sc["id"].as_str().unwrap();
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/search/{id}", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    let drains = format!("/v1/apps/projects/{}/drains", p.id);
    let d = r.post(&drains, json!({ "search": id, "namespace": "web", "retention_days": 7 })).await;
    assert_eq!(d["stream"], "logs-roll.apps-web", "{d}");
    let t = r.post(&format!("{drains}/{}/test", d["id"].as_str().unwrap()), json!({})).await;
    assert_eq!(t["ok"], true, "{t}");
    let (url, owner, password) = (sc["url"].as_str().unwrap(), sc["username"].as_str().unwrap(), sc["password"].as_str().unwrap());
    let as_owner = |m: reqwest::Method, path: &str| r.http.request(m, format!("{url}{path}")).basic_auth(owner, Some(password));
    as_owner(reqwest::Method::POST, "/logs-roll.apps-web/_refresh").send().await.unwrap();
    let found: Value = as_owner(reqwest::Method::POST, "/logs-roll.apps-web/_search").json(&json!({})).send().await.unwrap().json().await.unwrap();
    let doc = &found["hits"]["hits"][0]["_source"];
    assert!(doc["@timestamp"].is_string() && doc["event"]["dataset"] == "roll.apps", "an ECS document: {found}");
    let life: Value = as_owner(reqwest::Method::GET, "/_data_stream/logs-roll.apps-web/_lifecycle").send().await.unwrap().json().await.unwrap();
    assert_eq!(life["data_streams"][0]["lifecycle"]["data_retention"], "7d", "{life}");
    // Its metrics data stream beside it (unless the drain says not): the test's data point went
    // through the cluster's OTLP intake with the same key, routed there by its scope, into a
    // time series stream with the drain's retention and no ILM policy to outrank it.
    assert_eq!((&d["metrics"], &d["metrics_stream"]), (&json!(true), &json!("metrics-roll.apps.otel-web")), "{d}");
    as_owner(reqwest::Method::POST, "/metrics-roll.apps.otel-web/_refresh").send().await.unwrap();
    let found: Value = as_owner(reqwest::Method::POST, "/metrics-roll.apps.otel-web/_search").json(&json!({})).send().await.unwrap().json().await.unwrap();
    let doc = &found["hits"]["hits"][0]["_source"];
    assert!(doc["metrics"]["roll_apps_drain_test"] == 1.0 && doc["data_stream"]["dataset"] == "roll.apps.otel", "an OTLP metrics document: {found}");
    let stream: Value = as_owner(reqwest::Method::GET, "/_data_stream/metrics-roll.apps.otel-web").send().await.unwrap().json().await.unwrap();
    let s = &stream["data_streams"][0];
    assert_eq!((&s["template"], &s["lifecycle"]["data_retention"], &s["ilm_policy"]), (&json!("roll-apps-metrics"), &json!("7d"), &Value::Null), "{stream}");
    // Its key (never shown) is listed live, and revoked with the drain.
    let name = format!("roll apps drain:{}", p.id);
    let drain_keys = || {
        let (req, name) = (as_owner(reqwest::Method::GET, "/_security/api_key"), name.clone());
        async move {
            let v: Value = req.send().await.unwrap().json().await.unwrap();
            v["api_keys"].as_array().unwrap_or_else(|| panic!("{v}")).iter().filter(|k| k["name"] == name.as_str()).map(|k| k["invalidated"] == true).collect::<Vec<_>>()
        }
    };
    assert_eq!(drain_keys().await, [false], "the drain's key");
    r.call(reqwest::Method::DELETE, &format!("{drains}/{}", d["id"].as_str().unwrap()), None).await;
    assert!(drain_keys().await.iter().all(|&invalidated| invalidated), "the deleted drain's key still works");

    // A service's search link with `indices` and `access: read` (roll secrets' search link
    // provider, as `names` and `permission`) gets a key that reads those indices only, and
    // unlinking revokes it.
    for index in ["logs-app", "audit"] {
        let put = r.http.put(format!("{url}/{index}/_doc/1?refresh=true")).basic_auth(owner, Some(password)).json(&json!({ "m": "hi" })).send().await.unwrap();
        assert_eq!(put.status().as_u16(), 201);
    }
    let svc = r.post("/v1/apps/services", json!({ "project": p.id, "name": "web", "source": { "kind": "upload" } })).await;
    let svc = svc["id"].as_str().unwrap();
    r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{svc}/environments/production"), Some(json!({}))).await;
    let link = format!("/v1/apps/services/{svc}/links/search/{id}");
    let l = r.call(reqwest::Method::PUT, &link, Some(json!({ "indices": ["logs-app"], "access": "read" }))).await;
    assert_eq!((&l["indices"], &l["access"]), (&json!(["logs-app"]), &json!("read")), "{l}");
    let vars = r.get(&format!("/v1/apps/services/{svc}/environments/production/variables/values")).await;
    let key = vars["ELASTICSEARCH_API_KEY"].as_str().unwrap_or_else(|| panic!("{vars}")).to_string();
    let send = |m: reqwest::Method, path: &str| {
        let req = r.http.request(m, format!("{url}{path}")).header("authorization", format!("ApiKey {key}")).json(&json!({}));
        async move { req.send().await.unwrap().status().as_u16() }
    };
    assert_eq!(send(reqwest::Method::POST, "/logs-app/_search").await, 200);
    assert_eq!(send(reqwest::Method::PUT, "/logs-app/_doc/2").await, 403);
    assert_eq!(send(reqwest::Method::POST, "/audit/_search").await, 403);
    r.call(reqwest::Method::DELETE, &link, None).await;
    assert_eq!(send(reqwest::Method::POST, "/logs-app/_search").await, 401, "unlinked, its key is revoked");
}

/// A snapshot repository on roll storage whose credentials are `roll://` references (#361): a
/// rotation of the keys they name is followed (snapshots keep working once the old key is
/// revoked), and a branch of the cluster, an untrusted copy, reads a repository with staging's key
/// but is refused production's (protected), without the key in the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repository_key_follows_rotation_and_a_branch_gets_no_protected_key() {
    let env = [("ROLL_SECRET_KEY", "fake-deployment-key-for-the-repository-test-00000"), ("ROLL_SEARCH_REPOSITORY_ALLOW_PRIVATE", "1")];
    let r = Rolld::start_in(Arc::new(tempfile::tempdir().unwrap()), "storage,search", false, &env, "/v1/info").await;
    let p = Project::new(&r).await;
    r.post("/v1/storage/buckets", json!({ "name": "backups" })).await;
    p.link("bucket", "backups", &[("REPO_REGION", "region", "live"), ("REPO_KEY_ID", "access_key_id", "managed"), ("REPO_SECRET", "secret_access_key", "managed")]).await;
    let sc = r.post("/v1/search/clusters", json!({ "name": "data" })).await;
    let id = sc["id"].as_str().unwrap();
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/search/{id}", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    let settings = json!({
        "bucket": "backups",
        "endpoint": r.get("/v1/storage").await["endpoint"],
        "path_style_access": true,
        "region": p.value("REPO_REGION").await,
        "access_key": "roll://production/REPO_KEY_ID",
        "secret_key": "roll://production/REPO_SECRET",
    });
    r.call(reqwest::Method::PUT, &format!("/v1/search/clusters/{id}/repositories/backups"), Some(json!({ "type": "s3", "settings": settings }))).await;
    let url = sc["url"].as_str().unwrap();
    let as_user = |user: String, password: String, path: String, body: Value| {
        let req = r.http.put(format!("{url}{path}")).basic_auth(user, Some(password)).json(&body);
        async move {
            let a = req.send().await.unwrap();
            (a.status().as_u16(), a.text().await.unwrap())
        }
    };
    let owner = (sc["username"].as_str().unwrap().to_string(), sc["password"].as_str().unwrap().to_string());
    let (s, t) = as_user(owner.0.clone(), owner.1.clone(), "/notes/_doc/1?refresh=true".into(), json!({ "m": "kept" })).await;
    assert_eq!(s, 201, "{t}");
    let snapshot = |user: (String, String), repo: &str, name: &str| as_user(user.0, user.1, format!("/_snapshot/{repo}/{name}?wait_for_completion=true"), json!({}));
    let (s, t) = snapshot(owner.clone(), "backups", "s1").await;
    assert!(s == 200 && t.contains("\"SUCCESS\""), "{s} {t}");
    let old = p.value("REPO_SECRET").await;
    p.rotate("REPO_SECRET").await;
    p.revoke_retired().await;
    assert_ne!(p.value("REPO_SECRET").await, old);
    let (s, t) = snapshot(owner.clone(), "backups", "s2").await;
    assert!(s == 200 && t.contains("\"SUCCESS\""), "after the rotation: {s} {t}");
    // The same, with staging's own key (staging isn't protected).
    let ops: Vec<Value> = [("REPO_KEY_ID", "access_key_id"), ("REPO_SECRET", "secret_access_key")]
        .iter()
        .map(|(key, field)| json!({ "op": "set", "key": key, "link": { "kind": "bucket", "ref": "backups", "field": field, "mode": "managed" } }))
        .collect();
    r.post(&format!("/v1/secrets/projects/{}/environments/staging/changes", p.id), json!({ "ops": ops })).await;
    let mut staging = settings.clone();
    staging["base_path"] = json!("staging");
    staging["access_key"] = json!("roll://staging/REPO_KEY_ID");
    staging["secret_key"] = json!("roll://staging/REPO_SECRET");
    r.call(reqwest::Method::PUT, &format!("/v1/search/clusters/{id}/repositories/staged"), Some(json!({ "type": "s3", "settings": staging }))).await;
    let (s, t) = snapshot(owner.clone(), "staged", "s3").await;
    assert!(s == 200 && t.contains("\"SUCCESS\""), "{s} {t}");
    // A branch keeps both repositories (read only) and reads them as an untrusted copy:
    // with staging's key, never production's (protected).
    let b = r.post(&format!("/v1/search/clusters/{id}/branches"), json!({ "name": "data-dev" })).await;
    let (user, password) = (b["username"].as_str().unwrap().to_string(), b["password"].as_str().unwrap().to_string());
    let listed = |repo: &str| {
        let req = r.http.get(format!("{url}/_snapshot/{repo}/_all")).basic_auth(&user, Some(&password));
        async move {
            let a = req.send().await.unwrap();
            (a.status().as_u16(), a.text().await.unwrap())
        }
    };
    let (s, t) = listed("staged").await;
    assert!(s == 200 && t.contains("\"s3\""), "a branch reads with staging's key: {s} {t}");
    let (s, t) = listed("backups").await;
    assert!(s != 200 && !t.contains("\"s2\""), "a branch read with production's key: {s} {t}");
    let secret = p.value("REPO_SECRET").await;
    assert!(!t.contains(&secret), "{t}");
}

/// A search cluster's admin password kept in roll secrets (`POST …/password` with `secret`):
/// rotated, written as the caller in the project whose canvas holds the cluster, and answered
/// without it. A store roll secrets can't make (no project stands for the cluster) rotates
/// nothing; `"rotate": false` stores the current password again without rotating.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_search_clusters_password_is_kept_in_roll_secrets_and_shown_to_nobody() {
    let env = [("ROLL_SECRET_KEY", "fake-deployment-key-for-the-password-test-0000000")];
    let r = Rolld::start_in(Arc::new(tempfile::tempdir().unwrap()), "search", false, &env, "/v1/info").await;
    let p = Project::new(&r).await;
    let sc = r.post("/v1/search/clusters", json!({ "name": "kept" })).await;
    let (id, url) = (sc["id"].as_str().unwrap().to_string(), sc["url"].as_str().unwrap().to_string());
    let (user, first) = (sc["username"].as_str().unwrap().to_string(), sc["password"].as_str().unwrap().to_string());
    let logs_in = |password: String| {
        let req = r.http.get(format!("{url}/")).basic_auth(&user, Some(password));
        async move { req.send().await.unwrap().status().as_u16() == 200 }
    };
    let keep = |rotate: bool| json!({ "secret": { "environment": "production", "key": "SEARCH_PASSWORD" }, "rotate": rotate });
    // On no canvas, no project stands for the cluster: refused, and its password is as it was.
    let a = r.http.post(format!("{}/v1/search/clusters/{id}/password", r.api)).bearer_auth(TOKEN).json(&keep(true)).send().await.unwrap();
    assert_eq!(a.status().as_u16(), 400, "{}", a.text().await.unwrap());
    assert!(logs_in(first.clone()).await);
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{}/resources/search/{id}", p.id), Some(json!({ "x": 0, "y": 0 }))).await;
    let v = r.post(&format!("/v1/search/clusters/{id}/password"), keep(true)).await;
    assert!(v.get("password").is_none() && v["cluster"].get("password").is_none() && v["stored"]["key"] == "SEARCH_PASSWORD", "{v}");
    let kept = p.value("SEARCH_PASSWORD").await;
    assert!(kept != first && logs_in(kept.clone()).await && !logs_in(first).await, "the kept password is the cluster's new one");
    assert!(!v.to_string().contains(&kept), "{v}");
    // The retry of a store that failed after its rotation: the same password, nothing rotated.
    let again = r.post(&format!("/v1/search/clusters/{id}/password"), keep(false)).await;
    assert!(again["stored"]["version"].as_i64() >= v["stored"]["version"].as_i64(), "{again}");
    assert_eq!(p.value("SEARCH_PASSWORD").await, kept);
    // A store roll secrets would refuse (a key name it doesn't take) is refused before the
    // password rotates.
    let a = r.http.post(format!("{}/v1/search/clusters/{id}/password", r.api)).bearer_auth(TOKEN).json(&json!({ "secret": { "environment": "production", "key": "bad key" } })).send().await.unwrap();
    assert_eq!(a.status().as_u16(), 400, "{}", a.text().await.unwrap());
    assert!(logs_in(kept.clone()).await, "a refused store rotated the password");
    // Administering the cluster without revealing its password doesn't copy it into a secret the
    // caller may reveal.
    let rules = json!([
        { "product": "search", "resources": "*", "actions": { "admin": "allow" } },
        { "product": "secrets", "resources": "*", "actions": { "read": "allow", "write": "allow", "reveal": "allow" } },
    ]);
    let made = r.post("/v1/access/tokens", json!({ "name": "no-reveal", "rules": rules })).await;
    let a = r.http.post(format!("{}/v1/search/clusters/{id}/password", r.api)).bearer_auth(made["token"].as_str().unwrap()).json(&keep(false)).send().await.unwrap();
    let (status, text) = (a.status().as_u16(), a.text().await.unwrap());
    assert!(status == 403 && text.contains("needs reveal"), "{status} {text}");
}

/// Reach names the roll apps services that read a folder (rolld's `ReachHolders`): one deploying
/// the environment reads its root, and one whose `roll://` variable names a key of a subfolder
/// reads that folder too. It opens no variable: a write-only one whose sealed value no key opens
/// doesn't stop it, and a reference set before roll apps kept them beside the values is marked
/// once, when the store opens. An environment's delete names the services that read it, never a
/// value, and needs a confirm.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reach_names_the_services_that_read_a_folder() {
    // With search: the harness reads every rolld's search address.
    let r = Rolld::start("apps,search", false).await;
    let project = Project::new(&r).await.id;
    let secrets = format!("/v1/secrets/projects/{project}/environments");
    r.call(reqwest::Method::PUT, &format!("{secrets}/production/secrets/LOG_LEVEL"), Some(json!({ "value": "debug" }))).await;
    r.call(reqwest::Method::PUT, &format!("{secrets}/production/secrets/API_TOKEN?path=/api"), Some(json!({ "value": "fake-api-token" }))).await;
    r.call(reqwest::Method::PUT, &format!("{secrets}/staging/secrets/LOG_LEVEL"), Some(json!({ "value": "debug" }))).await;
    let mut web = String::new();
    for name in ["web", "worker"] {
        let svc = r.post("/v1/apps/services", json!({ "project": project, "name": name, "source": { "kind": "upload" } })).await;
        let env = format!("/v1/apps/services/{}/environments/production", svc["id"].as_str().unwrap());
        r.call(reqwest::Method::PUT, &env, Some(json!({}))).await;
        if name == "web" {
            web = svc["id"].as_str().unwrap().to_string();
            r.call(reqwest::Method::PUT, &format!("/v1/apps/services/{web}/environments/staging"), Some(json!({}))).await;
        }
        if name == "worker" {
            r.call(reqwest::Method::PATCH, &format!("{env}/variables"), Some(json!({ "set": { "TOKEN": "roll://production/api/API_TOKEN", "SIGNING_KEY": "fake-signing-key" }, "seal": ["SIGNING_KEY"] }))).await;
        }
    }
    let home = r.home.clone();
    drop(r);
    let db = rusqlite::Connection::open(home.path().join("apps.db")).unwrap();
    db.execute("UPDATE variables SET reference = NULL WHERE name = 'TOKEN'", []).unwrap();
    assert_eq!(db.execute("UPDATE variables SET sealed = 'not-a-sealed-value' WHERE name = 'SIGNING_KEY' AND write_only = 1", []).unwrap(), 1);
    drop(db);
    let r = Rolld::start_in(home, "apps,search", false, &[], "/v1/info").await;
    let through = |reach: &Value| -> Vec<(String, String)> { reach["services"].as_array().unwrap().iter().map(|s| (s["name"].as_str().unwrap().to_string(), s["through"].as_str().unwrap().to_string())).collect() };
    let root = r.get(&format!("{secrets}/production/reach?path=/")).await;
    assert_eq!(through(&root), [("web".to_string(), "production:/".to_string()), ("worker".to_string(), "production:/".to_string())], "{root}");
    let api = r.get(&format!("{secrets}/production/reach?path=/api")).await;
    assert_eq!(through(&api), [("worker".to_string(), "roll://production/api/API_TOKEN".to_string())], "{api}");
    assert!(!api.to_string().contains("fake-api-token"), "names, never a value");
    // An environment's delete names the services that read it, and needs a confirm.
    let preview = r.get(&format!("{secrets}/staging/deletion")).await;
    assert_eq!(preview["confirm"], true, "something reads it: {preview}");
    assert!(preview["breaks"].as_array().unwrap().iter().any(|b| b["via"] == "service" && b["name"] == "web" && b["id"] == web.as_str()), "{preview}");
    assert!(!preview.to_string().contains("debug"), "names, never a value");
    let delete = |q: &str| r.http.delete(format!("{}{secrets}/staging{q}", r.api)).bearer_auth(TOKEN).send();
    let refused = delete("").await.unwrap();
    assert_eq!(refused.status(), 409);
    assert!(refused.text().await.unwrap().contains("service web"));
    assert_eq!(delete("?confirm=staging").await.unwrap().status(), 200);
}

/// An environment's deletion preview names only the tokens that reach it, judged as reach judges
/// them (real roll-access): another person's token whose rule is "every project, `staging`" reaches
/// nothing in a project they aren't in, so it isn't named there and asks for no confirm; it is in
/// their own project's, and the operator's token of the same rule is in both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environments_delete_names_only_the_tokens_that_reach_it() {
    const DASHBOARD: &str = "https://roll.sh";
    let home = Arc::new(tempfile::tempdir().unwrap());
    let outbox = home.path().join("outbox");
    let r = Rolld::start_in(home, "search", false, &[("ROLL_ACCOUNTS_OUTBOX", outbox.to_str().unwrap()), ("ROLL_DASHBOARD_ORIGIN", DASHBOARD)], "/v1/info").await;
    let theirs = Project::new(&r).await.id;
    let cookie = sign_in(&r, &outbox).await;
    let session = r.http.get(format!("{}/v1/accounts/session", r.api)).header("cookie", &cookie).send().await.unwrap().json::<Value>().await.unwrap();
    let csrf = session["csrf"].as_str().unwrap().to_string();
    let as_ada = |path: &str, body: Value| {
        let req = r.http.post(format!("{}{path}", r.api)).header("cookie", &cookie).header("origin", DASHBOARD).header("x-roll-csrf", &csrf).json(&body);
        async move {
            let a = req.send().await.unwrap();
            let status = a.status();
            let v: Value = a.json().await.unwrap_or_default();
            assert!(status.is_success(), "{status} {v}");
            v
        }
    };
    let hers = as_ada("/v1/workspace/projects", json!({ "name": "notes" })).await["id"].as_str().unwrap().to_string();
    let staging = json!([{ "product": "secrets", "resources": "*", "environments": ["staging"], "actions": { "read": "allow" } }]);
    as_ada("/v1/access/tokens", json!({ "name": "ada-staging-ci", "rules": staging })).await;
    for p in [&theirs, &hers] {
        r.call(reqwest::Method::PUT, &format!("/v1/secrets/projects/{p}/environments/staging/secrets/LOG_LEVEL"), Some(json!({ "value": "debug" }))).await;
    }
    let tokens = |preview: &Value| -> Vec<String> { preview["breaks"].as_array().unwrap().iter().filter(|b| b["via"] == "token").map(|b| b["name"].as_str().unwrap().to_string()).collect() };

    let preview = r.get(&format!("/v1/secrets/projects/{theirs}/environments/staging/deletion")).await;
    assert_eq!((tokens(&preview), &preview["confirm"]), (vec![], &json!(false)), "{preview}");
    let delete = |q: &str| r.http.delete(format!("{}/v1/secrets/projects/{theirs}/environments/staging{q}", r.api)).bearer_auth(TOKEN).send();
    let preview = r.get(&format!("/v1/secrets/projects/{hers}/environments/staging/deletion")).await;
    assert_eq!(tokens(&preview), ["ada-staging-ci"], "it reaches her own project's: {preview}");

    r.post("/v1/access/tokens", json!({ "name": "fleet-staging-ci", "rules": staging })).await;
    let preview = r.get(&format!("/v1/secrets/projects/{theirs}/environments/staging/deletion")).await;
    assert_eq!((tokens(&preview), &preview["confirm"]), (vec!["fleet-staging-ci".to_string()], &json!(true)), "{preview}");
    assert_eq!(delete("").await.unwrap().status(), 409);
    assert_eq!(delete("?confirm=staging").await.unwrap().status(), 200);
}

/// A gateway made by a project's admin who isn't the deployment's (real roll-access and rolld's
/// gate): its token is the person's, within their session, and still opens its link. The gate
/// checks it against the gateway's own id; only its link refuses anything else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_admins_gateway_token_opens_its_link_through_the_gate() {
    const DASHBOARD: &str = "https://roll.sh";
    let home = Arc::new(tempfile::tempdir().unwrap());
    let outbox = home.path().join("outbox");
    let r = Rolld::start_in(home, "search", false, &[("ROLL_ACCOUNTS_OUTBOX", outbox.to_str().unwrap()), ("ROLL_DASHBOARD_ORIGIN", DASHBOARD)], "/v1/info").await;
    let cookie = sign_in(&r, &outbox).await;
    let session = r.http.get(format!("{}/v1/accounts/session", r.api)).header("cookie", &cookie).send().await.unwrap().json::<Value>().await.unwrap();
    let csrf = session["csrf"].as_str().unwrap().to_string();
    let as_ada = |path: &str, body: Value| {
        let req = r.http.post(format!("{}{path}", r.api)).header("cookie", &cookie).header("origin", DASHBOARD).header("x-roll-csrf", &csrf).json(&body);
        async move {
            let a = req.send().await.unwrap();
            (a.status(), a.json::<Value>().await.unwrap_or_default())
        }
    };
    let (_, hers) = as_ada("/v1/workspace/projects", json!({ "name": "notes" })).await;
    let (status, made) = as_ada(&format!("/v1/secrets/projects/{}/gateways", hers["id"].as_str().unwrap()), json!({ "name": "vpc" })).await;
    assert!(status.is_success(), "{status} {made}");
    let (gw, token) = (made["gateway"]["id"].as_str().unwrap(), made["token"].as_str().expect("its token"));
    // Past the gate and the link's own check, a plain GET only lacks the WebSocket upgrade.
    let connect = r.http.get(format!("{}/v1/secrets/gateways/{gw}/connect", r.api)).bearer_auth(token).send().await.unwrap();
    let status = connect.status().as_u16();
    assert!(!matches!(status, 401 | 403), "{status} {}", connect.text().await.unwrap_or_default());
    // The token is hers (made from her sign-in, never a session's child): offboarding her ends it
    // at once, with nothing cached.
    let her = session["user"]["id"].as_str().expect("her id");
    r.call(reqwest::Method::PATCH, &format!("/v1/accounts/users/{her}"), Some(json!({ "disabled": true }))).await;
    let after = r.http.get(format!("{}/v1/secrets/gateways/{gw}/connect", r.api)).bearer_auth(token).send().await.unwrap().status().as_u16();
    assert!(matches!(after, 401 | 403), "a disabled person's gateway token still opens its link: {after}");
}

/// Health's `code` check for a person (docs/secrets.md, "Keys no code reads"): with her own private
/// repository on her project's canvas, her session runs it, and so does a token of hers that reads
/// roll code (as roll code and the gate would let either read the repository, never her session's
/// rules, which hold nothing for roll code). With a private repository she can't read placed there
/// too, both get the 403 that names no repository.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_checks_the_code_of_her_own_repository_on_her_canvas() {
    const DASHBOARD: &str = "https://roll.sh";
    let home = Arc::new(tempfile::tempdir().unwrap());
    let outbox = home.path().join("outbox");
    let r = Rolld::start_in(home, "code,search", false, &[("ROLL_ACCOUNTS_OUTBOX", outbox.to_str().unwrap()), ("ROLL_DASHBOARD_ORIGIN", DASHBOARD)], "/v1/info").await;
    let cookie = sign_in(&r, &outbox).await;
    let session = r.http.get(format!("{}/v1/accounts/session", r.api)).header("cookie", &cookie).send().await.unwrap().json::<Value>().await.unwrap();
    let csrf = session["csrf"].as_str().unwrap().to_string();
    let as_ada = |method: reqwest::Method, path: &str, body: Option<Value>| {
        let mut req = r.http.request(method, format!("{}{path}", r.api)).header("cookie", &cookie).header("origin", DASHBOARD).header("x-roll-csrf", &csrf);
        if let Some(b) = body {
            req = req.json(&b);
        }
        async move {
            let a = req.send().await.unwrap();
            (a.status().as_u16(), a.json::<Value>().await.unwrap_or_default())
        }
    };
    let (_, project) = as_ada(reqwest::Method::POST, "/v1/workspace/projects", Some(json!({ "name": "site" }))).await;
    let project = project["id"].as_str().expect("her project").to_string();
    r.post("/v1/code/repos", json!({ "owner": "ada", "name": "site", "visibility": "private" })).await;
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{project}/resources/repo/ada%2Fsite"), Some(json!({ "x": 0, "y": 0 }))).await;
    let rules = json!([{ "product": "secrets", "resources": [{ "project": project }], "actions": { "read": "allow" } }, { "product": "code", "resources": "*", "actions": { "read": "allow" } }]);
    let (status, made) = as_ada(reqwest::Method::POST, "/v1/access/tokens", Some(json!({ "name": "health", "rules": rules }))).await;
    assert!(status < 300, "{status} {made}");
    let token = made["token"].as_str().expect("her token").to_string();
    let health = format!("/v1/secrets/projects/{project}/health?code=true");
    let by_token = || {
        let req = r.http.get(format!("{}{health}", r.api)).bearer_auth(&token);
        async move {
            let a = req.send().await.unwrap();
            (a.status().as_u16(), a.json::<Value>().await.unwrap_or_default())
        }
    };
    let (status, body) = as_ada(reqwest::Method::GET, &health, None).await;
    assert_eq!(status, 200, "her session: {body}");
    let (status, body) = by_token().await;
    assert_eq!(status, 200, "her token: {body}");

    r.post("/v1/code/owners", json!({ "name": "acme", "kind": "org" })).await;
    r.post("/v1/code/repos", json!({ "owner": "acme", "name": "vault", "visibility": "private" })).await;
    r.call(reqwest::Method::PUT, &format!("/v1/workspace/projects/{project}/resources/repo/acme%2Fvault"), Some(json!({ "x": 0, "y": 0 }))).await;
    for (who, (status, body)) in [("session", as_ada(reqwest::Method::GET, &health, None).await), ("token", by_token().await)] {
        assert!(status == 403 && body.to_string().contains("can't read one of them") && !body.to_string().contains("vault"), "her {who}: {status} {body}");
    }
}

/// A machine with no platform identity (docs/secrets.md, "On a VM"): a bootstrap token, exchanged
/// once, becomes a machine credential that logs in and reads a folder; replaced at half its life,
/// the new one works and the old one stops. A bootstrap token exchanged a second time is a 401 and
/// revokes the machine's credential and the token its login got (real roll-access).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bootstrap_token_is_exchanged_once_and_a_spent_credential_ends_its_machine() {
    let r = Rolld::start("search", false).await;
    let project = Project::new(&r).await.id;
    let p = format!("/v1/secrets/projects/{project}");
    r.call(reqwest::Method::PUT, &format!("{p}/environments/production/secrets/GREETING"), Some(json!({ "value": "fake-hello" }))).await;
    let id = r.post(&format!("{p}/identities"), json!({ "name": "racks", "kind": "machine", "environments": ["production"], "actions": ["read", "reveal"] })).await["id"].as_str().unwrap().to_string();
    // Public: the bootstrap token or credential in the body is the credential.
    let public = |path: &str, body: Value| {
        let req = r.http.post(format!("{}/v1/secrets/{path}", r.api)).json(&body);
        async move {
            let a = req.send().await.unwrap();
            (a.status().as_u16(), a.json::<Value>().await.unwrap_or_default())
        }
    };
    let exchange = |token: String| public("login/bootstrap", json!({ "identity": id, "token": token }));
    let login = |credential: String| public("login", json!({ "identity": id, "machine": credential }));
    let read = |token: String| r.http.get(format!("{}{p}/environments/production/values?path=/", r.api)).bearer_auth(token).send();
    let secret = |v: &Value| v["secret"].as_str().unwrap().to_string();

    let boot = secret(&r.post(&format!("{p}/identities/{id}/bootstrap"), json!({ "minutes": 5 })).await);
    let (s, first) = exchange(boot.clone()).await;
    assert_eq!(s, 200, "{first}");
    assert!(first["refresh_at"].as_i64() < first["expires_at"].as_i64(), "{first}");
    let (s, l) = login(secret(&first)).await;
    assert_eq!(s, 200, "{l}");
    let token = l["token"].as_str().unwrap().to_string();
    let values: Value = read(token.clone()).await.unwrap().json().await.unwrap();
    assert_eq!(values["values"]["GREETING"], "fake-hello", "{values}");

    let (s, e) = exchange(boot).await;
    assert_eq!(s, 401, "a bootstrap token works once: {e}");
    assert_eq!(login(secret(&first)).await.0, 401, "and its second use ended the machine's credential");
    assert_eq!(read(token).await.unwrap().status(), 401, "and its login's token");

    // Replaced, its answer lost (the 40th review's item 6): the machine asks again with the same
    // credential and gets a new one; the unanswered one is spent with it.
    let (_, one) = exchange(secret(&r.post(&format!("{p}/identities/{id}/bootstrap"), json!({})).await)).await;
    let refresh = |credential: String| public("login/refresh", json!({ "identity": id, "credential": credential }));
    let (s, lost) = refresh(secret(&one)).await;
    assert_eq!(s, 200, "{lost}");
    let (s, two) = refresh(secret(&one)).await;
    assert_eq!(s, 200, "a retry of a refresh whose answer was lost: {two}");
    assert_eq!(login(secret(&two)).await.0, 200, "the new credential works");
    assert_eq!(refresh(secret(&one)).await.0, 401, "the old one stops, a retry at most once");
    assert_eq!(login(secret(&two)).await.0, 401, "and, spent but used again, it ended the machine");

    // The identity's machines, newest first and never a secret; an admin revokes one.
    let (_, three) = exchange(secret(&r.post(&format!("{p}/identities/{id}/bootstrap"), json!({})).await)).await;
    let machines = r.get(&format!("{p}/identities/{id}/machines")).await;
    let states: Vec<(&str, &str)> = machines.as_array().unwrap().iter().map(|m| (m["chain"].as_str().unwrap(), m["state"].as_str().unwrap())).collect();
    assert_eq!(states, [(three["chain"].as_str().unwrap(), "live"), (two["chain"].as_str().unwrap(), "revoked"), (first["chain"].as_str().unwrap(), "revoked")], "{machines}");
    assert!(machines[0]["refreshed_at"].is_i64() && !machines.to_string().contains("rlmc_") && !machines.to_string().contains("rlbt_"), "{machines}");
    r.call(reqwest::Method::DELETE, &format!("{p}/identities/{id}/machines/{}", three["chain"].as_str().unwrap()), None).await;
    assert_eq!(login(secret(&three)).await.0, 401, "a revoked machine's credential stops at once");
    assert_eq!(r.get(&format!("{p}/identities/{id}/machines")).await[0]["state"], "revoked");
}

/// A project under roll's guardrails (the policy's `never`, docs/permissions.md, "Guardrails"), and
/// the two they hold alike: a token whose rules allow everything, and an admin's own session, which
/// no rule decides.
struct Guardrailed {
    r: Rolld,
    /// The project's id, and its routes in roll secrets.
    project: String,
    p: String,
    token: String,
    cookie: String,
    csrf: String,
}

/// What a request was answered: the status, the body (its text when it isn't JSON), and the
/// guardrails that took something out of it.
struct Answer {
    status: u16,
    body: Value,
    left_out: Option<String>,
}

impl Guardrailed {
    const DASHBOARD: &str = "https://roll.sh";

    async fn new() -> Guardrailed {
        let home = Arc::new(tempfile::tempdir().unwrap());
        let outbox = home.path().join("outbox");
        let r = Rolld::start_in(home, "search", false, &[("ROLL_ACCOUNTS_OUTBOX", outbox.to_str().unwrap()), ("ROLL_DASHBOARD_ORIGIN", Self::DASHBOARD)], "/v1/info").await;
        let cookie = sign_in(&r, &outbox).await;
        let session = || async { r.http.get(format!("{}/v1/accounts/session", r.api)).header("cookie", &cookie).send().await.unwrap().json::<Value>().await.unwrap() };
        let ada = session().await["user"]["id"].as_str().unwrap().to_string();
        r.call(reqwest::Method::PATCH, &format!("/v1/accounts/users/{ada}"), Some(json!({ "admin": true }))).await;
        let csrf = session().await["csrf"].as_str().unwrap().to_string();
        let project = Project::new(&r).await.id;
        let all = json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "reveal": "allow", "write": "allow", "delete": "allow", "admin": "allow" } }]);
        let token = r.post("/v1/access/tokens", json!({ "name": "ci", "rules": all })).await["token"].as_str().unwrap().to_string();
        let p = format!("/v1/secrets/projects/{project}");
        Guardrailed { r, project, p, token, cookie, csrf }
    }

    /// A change of `env` by the operator, whom no guardrail holds.
    async fn set(&self, env: &str, ops: Value) {
        self.r.post(&format!("{}/environments/{env}/changes", self.p), json!({ "ops": ops })).await;
    }

    async fn never(&self, entries: Value) {
        self.r.call(reqwest::Method::PUT, "/v1/access/policy", Some(json!({ "never": entries }))).await;
    }

    /// `path` as the admin's session, else as the token.
    async fn ask(&self, admin: bool, method: reqwest::Method, path: &str, body: Option<Value>) -> Answer {
        let req = self.r.http.request(method, format!("{}{path}", self.r.api)).header("accept", "application/json");
        let mut req = if admin { req.header("cookie", &self.cookie).header("origin", Self::DASHBOARD).header("x-roll-csrf", &self.csrf) } else { req.bearer_auth(&self.token) };
        if let Some(b) = body {
            req = req.json(&b);
        }
        let a = req.send().await.unwrap();
        let status = a.status().as_u16();
        let left_out = a.headers().get("roll-policy-left-out").map(|v| v.to_str().unwrap().to_string());
        let text = a.text().await.unwrap();
        Answer { status, body: serde_json::from_str(&text).unwrap_or(Value::String(text)), left_out }
    }

    /// Refused by a guardrail, in words that hold `says`.
    async fn refused(&self, admin: bool, method: reqwest::Method, path: &str, body: Option<Value>, says: &str) {
        let a = self.ask(admin, method.clone(), path, body).await;
        assert!((a.status, a.body["code"].as_str()) == (403, Some("policy_never")) && a.body.to_string().contains(says), "admin {admin}: {method} {path}: {} {}", a.status, a.body);
    }

    /// Goes through; its answer.
    async fn passes(&self, admin: bool, method: reqwest::Method, path: &str, body: Option<Value>) -> Answer {
        let a = self.ask(admin, method.clone(), path, body).await;
        assert!(a.status < 300, "admin {admin}: {method} {path}: {} {}", a.status, a.body);
        a
    }
}

/// A guardrail about one environment or folder of roll secrets (docs/permissions.md, "Guardrails")
/// holds what a request takes in without naming it, for a token and an admin's session alike: a
/// backup, a value that references the environment, its delete and one of a folder above, a key's
/// history, a rename out of the guardrail, the project's own delete, a freeze lifted. What's beside
/// it stays open, names too, and so does renaming what goes by `preview` either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guardrail_on_an_environment_holds_what_takes_it_in_without_naming_it() {
    use reqwest::Method;
    let g = Guardrailed::new().await;
    let (r, p, project) = (&g.r, &g.p, &g.project);
    g.set("production", json!([{ "op": "set", "key": "DB_URL", "value": "fake-live-url" }, { "op": "set", "key": "OLD", "value": "fake-old" }, { "op": "set", "key": "OLDER", "value": "fake-older" }, { "op": "set", "key": "PASSWORD", "value": "fake-live-password", "path": "/app/db" }])).await;
    g.set("staging", json!([{ "op": "set", "key": "PLAIN", "value": "fake-plain" }, { "op": "set", "key": "COPY", "value": "${production.DB_URL}" }])).await;
    g.never(json!([
        { "product": "secrets", "actions": ["reveal"], "environments": ["production"] },
        { "product": "secrets", "actions": ["delete"], "environments": ["production"], "paths": ["/app/db"] },
        { "product": "secrets", "actions": ["admin"], "environments": ["development"] },
        { "product": "secrets", "actions": ["write"], "environments": ["preview"] },
    ]))
    .await;
    r.post(&format!("{p}/environments"), json!({ "slug": "try-1", "base": "development" })).await;
    // An incident's freeze of a folder there, and nothing else cut.
    let frozen = format!("{p}/environments/development/reach/cut-off?path=/");
    let freeze = json!({ "why": "fake incident", "freeze": true, "tokens": false, "identities": false, "leases": false, "placeholders": false, "shares": false, "syncs": false, "backups": false });
    r.post(&frozen, freeze).await;

    let recipient = json!({ "recipient": roll_secrets::crypto::public_key(&[7u8; 32]) });
    for admin in [false, true] {
        let copy = json!({ "ops": [{ "op": "set", "key": "MINE", "value": "${production.DB_URL}" }] });
        for (method, path, body, says) in [
            (Method::POST, format!("{p}/backup"), Some(recipient.clone()), "every environment of the project"),
            (Method::POST, format!("{p}/environments/staging/changes"), Some(copy), "never reveal secrets in production"),
            (Method::DELETE, format!("{p}/environments/production?confirm=production"), None, "every folder of the environment"),
            (Method::DELETE, format!("{p}/environments/production/folders?path=/app"), None, "everything under the folder"),
            (Method::POST, format!("{p}/environments/production/secrets/PASSWORD/purge?path=/app/db"), Some(json!({})), "never delete secrets"),
            (Method::PATCH, format!("{p}/environments/production?confirm=live"), Some(json!({ "slug": "live" })), "renamed to live"),
            (Method::DELETE, format!("/v1/workspace/projects/{project}?confirm=shop"), None, "every environment of the project"),
            (Method::DELETE, frozen.clone(), None, "in development"),
        ] {
            g.refused(admin, method, &path, body, says).await;
        }
        // Beside it: the names there, a delete outside the folder.
        let names = g.passes(admin, Method::GET, &format!("{p}/environments/production/secrets?path=/"), None).await.body.to_string();
        assert!(names.contains("DB_URL") && !names.contains("fake-live"), "admin {admin}: {names}");
        let old = if admin { "OLD" } else { "OLDER" };
        g.passes(admin, Method::DELETE, &format!("{p}/environments/production/secrets/{old}?path=/"), None).await;
    }
    // Only an admin's session renames one: a preview is held under its new name as well.
    g.passes(true, Method::PATCH, &format!("{p}/environments/try-1?confirm=try-2"), Some(json!({ "slug": "try-2" }))).await;
    // The operator's own token is break-glass, and with no guardrail about secrets nothing is held.
    r.call(Method::DELETE, &frozen, None).await;
    r.post(&format!("{p}/backup"), recipient.clone()).await;
    g.never(json!([{ "product": "search", "actions": ["delete"] }])).await;
    g.passes(false, Method::POST, &format!("{p}/backup"), Some(recipient)).await;
}

/// Values a folder takes from a place a guardrail closes (a reference, an import, its base, another
/// project's share) are left out of every read of it, and the answer says which and why; its own
/// values come as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn values_from_a_place_a_guardrail_closes_are_left_out_and_said() {
    use reqwest::Method;
    let g = Guardrailed::new().await;
    let (r, p) = (&g.r, &g.p);
    let other = r.post("/v1/workspace/projects", json!({ "name": "platform" })).await["id"].as_str().unwrap().to_string();
    let theirs = format!("/v1/secrets/projects/{other}/environments/production");
    r.post(&format!("{theirs}/changes"), json!({ "path": "/shared", "ops": [{ "op": "set", "key": "SHARED", "value": "fake-live-shared" }] })).await;
    r.call(Method::PUT, &format!("{theirs}/exports?path=/shared"), Some(json!([{ "project": g.project }]))).await;
    g.set("production", json!([{ "op": "set", "key": "DB_URL", "value": "fake-live-url" }, { "op": "set", "key": "IMPORTED", "value": "fake-live-imported", "path": "/lib" }])).await;
    g.set("staging", json!([{ "op": "set", "key": "BASED", "value": "fake-live-based" }])).await;
    g.set("development", json!([{ "op": "set", "key": "PLAIN", "value": "fake-plain" }, { "op": "set", "key": "COPY", "value": "${production.DB_URL}" }])).await;
    let imports = json!([{ "environment": "production", "path": "/lib" }, { "project": other, "environment": "production", "path": "/shared" }]);
    r.call(Method::PUT, &format!("{p}/environments/development/imports?path=/"), Some(imports)).await;
    let preview = json!({ "slug": "pr-7", "base": "staging", "labels": { "pr": "7" }, "secrets": [{ "op": "set", "key": "MINE", "value": "fake-mine" }] });
    r.post(&format!("{p}/environments"), preview).await;
    g.never(json!([{ "product": "secrets", "actions": ["reveal"], "environments": ["production", "staging"] }])).await;

    let (dev, pr) = (format!("{p}/environments/development"), format!("{p}/environments/pr-7"));
    for admin in [false, true] {
        let a = g.passes(admin, Method::GET, &format!("{dev}/values?path=/"), None).await.body;
        assert!(a["values"]["PLAIN"] == "fake-plain" && !a.to_string().contains("fake-live"), "admin {admin}: {a}");
        for key in ["COPY", "IMPORTED", "SHARED"] {
            let said = a["problems"].as_array().unwrap().iter().find(|x| x["key"] == key).unwrap_or_else(|| panic!("admin {admin}: {key} isn't said: {a}"));
            assert!(said["problem"].as_str().unwrap().contains("never reveal secrets in production"), "admin {admin}: {said}");
        }
        let a = g.passes(admin, Method::GET, &format!("{pr}/values?path=/"), None).await.body;
        assert!(a["values"]["MINE"] == "fake-mine" && !a.to_string().contains("fake-live") && a["problems"][0]["key"] == "BASED", "admin {admin}: {a}");
        // Every other way to the same values: a file, what changed since, one key.
        for (method, path) in [(Method::GET, "values?path=/&format=dotenv"), (Method::POST, "values/delta?path=/")] {
            let a = g.passes(admin, method.clone(), &format!("{dev}/{path}"), None).await.body;
            assert!(!a.to_string().contains("fake-live"), "admin {admin}: {method} {path}: {a}");
        }
        let a = g.ask(admin, Method::GET, &format!("{dev}/secrets/COPY/value?path=/"), None).await;
        assert!((a.status, a.body["code"].as_str()) == (409, Some("unresolved")) && a.body.to_string().contains("never reveal secrets in production"), "admin {admin}: {}", a.body);
        assert!(!a.body.to_string().contains("fake-live"), "admin {admin}: {}", a.body);
        for key in ["IMPORTED", "SHARED"] {
            g.refused(admin, Method::GET, &format!("{dev}/secrets/{key}/value?path=/"), None, "never reveal secrets in production").await;
        }
    }
    // An agent's tool reads the same route.
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "secrets_get_values", "arguments": { "project": g.project, "env": "development" } } });
    let a = g.passes(false, Method::POST, "/v1/mcp", Some(call)).await.body.to_string();
    assert!(a.contains("fake-plain") && !a.contains("fake-live"), "{a}");
}

/// Copying out of a folder that holds a key a guardrail closes is refused whole and names the way
/// round: ask for the keys. So is an undo that would delete what may not be deleted, or bring back a
/// reference to it, and an import or a base that would hand it on from behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_takes_in_a_key_a_guardrail_closes_is_refused() {
    use reqwest::Method;
    let g = Guardrailed::new().await;
    let p = &g.p;
    g.set("production", json!([{ "op": "set", "key": "DB_URL", "value": "fake-live-url" }, { "op": "set", "key": "OLD", "value": "fake-old" }, { "op": "set", "key": "OLDER", "value": "fake-older" }])).await;
    let first = g.r.get(&format!("{p}/environments/production/changes")).await[0]["seq"].as_i64().unwrap();
    g.set("production", json!([{ "op": "set", "key": "NEW", "value": "fake-new" }])).await;
    // Development shows the key through an import, and once referenced it.
    g.set("development", json!([{ "op": "set", "key": "COPY", "value": "${production.DB_URL}" }])).await;
    let referenced = g.r.get(&format!("{p}/environments/development/changes")).await[0]["seq"].as_i64().unwrap();
    g.set("development", json!([{ "op": "set", "key": "COPY", "value": "fake-own" }])).await;
    g.r.call(Method::PUT, &format!("{p}/environments/development/imports?path=/"), Some(json!([{ "environment": "production", "path": "/" }]))).await;
    g.never(json!([
        { "product": "secrets", "actions": ["reveal"], "environments": ["production"], "keys": ["DB_URL"] },
        { "product": "secrets", "actions": ["delete"], "environments": ["production"] },
    ]))
    .await;
    for admin in [false, true] {
        let promote = format!("{p}/environments/staging/promote?from=production");
        for body in [json!({}), json!({ "dry_run": true }), json!({ "keys": ["DB_URL"] })] {
            g.refused(admin, Method::POST, &promote, Some(body), "never reveal secrets").await;
        }
        let key = if admin { "OLD" } else { "OLDER" };
        g.passes(admin, Method::POST, &promote, Some(json!({ "keys": [key] }))).await;
        let import = json!([{ "environment": "production", "path": "/" }]);
        g.refused(admin, Method::PUT, &format!("{p}/environments/staging/imports?path=/"), Some(import), "never reveal secrets").await;
        g.refused(admin, Method::POST, &format!("{p}/environments/production/rollback"), Some(json!({ "to": first })), "never delete secrets").await;
        g.refused(admin, Method::POST, &format!("{p}/environments/development/rollback"), Some(json!({ "to": referenced })), "never reveal secrets").await;
        let behind = json!([{ "environment": "development", "path": "/" }]);
        g.refused(admin, Method::PUT, &format!("{p}/environments/staging/imports?path=/"), Some(behind), "never reveal secrets").await;
        g.refused(admin, Method::POST, &format!("{p}/environments"), Some(json!({ "slug": "pr-7", "base": "development" })), "never reveal secrets").await;
        let onwards = format!("{p}/environments/staging/promote?from=development");
        g.refused(admin, Method::POST, &onwards, Some(json!({ "keys": ["DB_URL"] })), "never reveal secrets").await;
        let plan = g.passes(admin, Method::POST, &onwards, Some(json!({ "dry_run": true }))).await;
        assert!(plan.left_out.as_deref().is_some_and(|said| said.contains("never reveal secrets")), "admin {admin}: {}", plan.body);
        let delete = json!({ "ops": [{ "op": "delete", "key": "NEW" }] });
        g.refused(admin, Method::POST, &format!("{p}/environments/production/changes"), Some(delete), "never delete secrets").await;
    }
    let staging = g.r.get(&format!("{p}/environments/staging/values?path=/")).await;
    assert_eq!(staging["values"], json!({ "OLD": "fake-old", "OLDER": "fake-older" }), "{staging}");
}

/// A guardrail on reading one environment: a list over the project goes on without it for a token
/// and says so (to an agent too), and isn't shortened for an admin; a question about the place
/// itself is refused to both, and a list that can't leave a part out to the token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lists_go_on_without_an_environment_a_guardrail_keeps_from_reading_and_say_so() {
    use reqwest::Method;
    let g = Guardrailed::new().await;
    let p = &g.p;
    g.set("production", json!([{ "op": "set", "key": "DB_URL", "value": "fake-live-url" }, { "op": "set", "key": "LIVE_ONLY", "value": "fake-live-only" }])).await;
    g.set("staging", json!([{ "op": "set", "key": "DB_URL", "value": "fake-url" }])).await;
    g.never(json!([{ "product": "secrets", "actions": ["read"], "environments": ["production"] }])).await;
    let places = |a: &Answer| a.body["places"].as_array().unwrap().iter().map(|x| x["environment"].as_str().unwrap().to_string()).collect::<std::collections::BTreeSet<_>>();
    let rows = |a: &Answer| a.body.as_array().unwrap().iter().filter_map(|x| x["environment"].as_str().map(String::from)).collect::<std::collections::BTreeSet<_>>();
    let both = std::collections::BTreeSet::from(["production".to_string(), "staging".to_string()]);
    let one = std::collections::BTreeSet::from(["staging".to_string()]);
    for admin in [false, true] {
        for path in ["compare?from=staging&to=production", "audit?env=production"] {
            g.refused(admin, Method::GET, &format!("{p}/{path}"), None, "never read secrets in production").await;
        }
        let search = g.passes(admin, Method::GET, "/v1/secrets/search?key=DB_URL", None).await;
        let audit = g.passes(admin, Method::GET, &format!("{p}/audit"), None).await;
        let grid = g.passes(admin, Method::GET, &format!("{p}/grid?path=/"), None).await;
        assert_eq!(places(&search), if admin { both.clone() } else { one.clone() }, "admin {admin}: {}", search.body);
        assert_eq!(grid.body.to_string().contains("LIVE_ONLY"), admin, "admin {admin}: {}", grid.body);
        assert!(rows(&audit).contains("staging") && rows(&audit).contains("production") == admin, "admin {admin}: {}", audit.body);
        for a in [&search, &audit, &grid] {
            assert_eq!(a.left_out.as_deref().map(|s| s.contains("never[0] never read secrets in production")), (!admin).then_some(true), "admin {admin}: {:?}", a.left_out);
        }
    }
    // Share links are the whole project's: a token gets none of them, an admin all.
    g.refused(false, Method::GET, &format!("{p}/shares"), None, "whole project").await;
    g.passes(true, Method::GET, &format!("{p}/shares"), None).await;
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "secrets_find", "arguments": { "key": "DB_URL" } } });
    let a = g.passes(false, Method::POST, "/v1/mcp", Some(call)).await.body;
    let text = a["result"]["content"].to_string();
    assert!(text.contains("staging") && text.contains("left out by roll's policy (never[0] never read secrets in production"), "{a}");
}

/// Nothing a guardrail closes is handed on to act later: a sync of a folder that references it, a
/// share with another project, a key's hosts, a gateway, a request to fill it in. What was made
/// before can still be paused and ended, never resumed or pushed again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_sends_values_on_later_never_starts_past_a_guardrail_and_can_always_end() {
    use reqwest::Method;
    let g = Guardrailed::new().await;
    let (r, p) = (&g.r, &g.p);
    let other = r.post("/v1/workspace/projects", json!({ "name": "platform" })).await["id"].clone();
    g.set("production", json!([{ "op": "set", "key": "DB_URL", "value": "fake-live-url" }])).await;
    g.set("development", json!([{ "op": "set", "key": "COPY", "value": "${production.DB_URL}" }, { "op": "set", "key": "PLAIN", "value": "fake-plain" }])).await;
    // A name nothing answers to: no push leaves the machine.
    let target = json!({ "url": "https://hooks.example.invalid/roll", "recipient": roll_secrets::crypto::public_key(&[7u8; 32]) });
    let sync = |keys: Value| json!({ "environment": "development", "path": "/", "kind": "webhook", "keys": keys, "target": target });
    let (syncs, asks) = (format!("{p}/syncs"), format!("{p}/environments/production/value-requests?path=/"));
    let mut before = vec![];
    for _ in 0..2 {
        let made = r.post(&syncs, sync(Value::Null)).await["id"].as_str().unwrap().to_string();
        before.push((made, r.post(&asks, json!({ "keys": ["DB_URL"] })).await["id"].as_str().unwrap().to_string()));
    }
    g.never(json!([
        { "product": "secrets", "actions": ["reveal"], "environments": ["production"] },
        { "product": "secrets", "actions": ["write", "delete"], "environments": ["production"], "keys": ["DB_URL"] },
    ]))
    .await;
    for (admin, (made, asked)) in [false, true].into_iter().zip(before) {
        let (made, reveal) = (format!("{syncs}/{made}"), "never reveal secrets in production");
        for (method, path, body, says) in [
            (Method::POST, syncs.clone(), Some(sync(Value::Null)), reveal),
            (Method::POST, syncs.clone(), Some(sync(json!(["COPY"]))), reveal),
            (Method::POST, format!("{made}/run"), None, reveal),
            (Method::PUT, format!("{p}/environments/production/exports?path=/"), Some(json!([{ "project": other }])), reveal),
            (Method::PUT, format!("{p}/environments/production/secrets/DB_URL/hosts?path=/"), Some(json!({ "hosts": ["api.example.com"] })), reveal),
            (Method::POST, format!("{p}/gateways"), Some(json!({ "name": "office", "token": false })), reveal),
            (Method::POST, asks.clone(), Some(json!({ "keys": ["DB_URL"] })), "never write, delete secrets"),
        ] {
            g.refused(admin, method, &path, body, says).await;
        }
        // Decoys are planted from a session, never a token.
        if admin {
            let decoy = json!({ "kind": "rlt", "key": "DB_URL" });
            g.refused(admin, Method::POST, &format!("{p}/environments/production/decoys"), Some(decoy), "never write, delete secrets").await;
        }
        // The folder's own values may go: a sync of those alone.
        let own = g.passes(admin, Method::POST, &syncs, Some(sync(json!(["PLAIN"])))).await.body["id"].as_str().unwrap().to_string();
        g.passes(admin, Method::PATCH, &made, Some(json!({ "paused": true }))).await;
        g.refused(admin, Method::PATCH, &made, Some(json!({ "paused": false })), reveal).await;
        for path in [made, format!("{syncs}/{own}"), format!("{p}/value-requests/{asked}")] {
            g.passes(admin, Method::DELETE, &path, None).await;
        }
    }
}

/// Invite `ada@example.com` with the operator's token and sign in by email code (from the
/// outbox): the session cookie, as `name=value`.
async fn sign_in(r: &Rolld, outbox: &std::path::Path) -> String {
    let invite = r.post("/v1/accounts/invites", json!({ "email": "ada@example.com" })).await;
    let start: Value = r.http.post(format!("{}/v1/accounts/email/start", r.api)).json(&json!({ "email": "ada@example.com", "invite": invite["token"] })).send().await.unwrap().json().await.unwrap();
    let mut code = None;
    for _ in 0..200 {
        let mails = std::fs::read_dir(outbox).into_iter().flatten().flatten().filter(|e| !e.file_name().to_string_lossy().starts_with('.'));
        code = mails.filter_map(|e| serde_json::from_slice::<Value>(&std::fs::read(e.path()).ok()?).ok()).find_map(|m| m["subject"].as_str().filter(|s| s.contains("sign-in code")).map(|s| s[..6].to_string()));
        if code.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let verify = r.http.post(format!("{}/v1/accounts/email/verify", r.api)).json(&json!({ "challenge": start["challenge"], "code": code.expect("a sign-in mail") })).send().await.unwrap();
    assert_eq!(verify.status(), 200);
    verify.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string()
}

/// Publicly trusted certificates end to end (docs/secrets.md, "Publicly trusted certificates"):
/// rolld orders from Pebble (Let's Encrypt's test CA, with External Account Binding required),
/// proving names over dns-01 through a stand-in for Cloudflare's DNS API that writes the records
/// into pebble-challtestsrv, the DNS server Pebble asks. Names under `unproven-acme.test` get
/// records nobody serves. Needs Docker: `ROLL_SECRETS_DOCKER=1` (`pnpm test:secrets --docker`).
mod public_certs {
    use super::*;
    use axum::Json;
    use axum::extract::{Path, Query, State};
    use std::collections::HashMap;
    use std::sync::Mutex;

    const PEBBLE: &str = "ghcr.io/letsencrypt/pebble:2.10.1@sha256:ddf230642b1a584f519f32e347de1b05a6e4c1f6c35c1863b33effeab5f78199";
    const CHALLTESTSRV: &str = "ghcr.io/letsencrypt/pebble-challtestsrv:2.10.1@sha256:12ce21884def456bcf9786542113949e1f19dc7738d2c70e156c2d0c38a1405b";
    /// Pebble's own test key for `kid-1` (test/config/pebble-config-external-account-bindings.json).
    const EAB_KEY: &str = "zWNDZM6eQGHWpSRTPal5eIUYFTu7EajVIoguysqZ9wG44nMEtx3MUAsUDkMTQ12W";
    const DNS_TOKEN: &str = "fake-cf-dns-token-roll-e2e";

    fn docker(args: &[&str]) -> Result<String, String> {
        let out = Command::new("docker").args(args).output().map_err(|e| e.to_string())?;
        match out.status.success() {
            true => Ok(String::from_utf8_lossy(&out.stdout).trim().to_string()),
            false => Err(format!("docker {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr))),
        }
    }

    fn published(container: &str, port: &str) -> u16 {
        let p = docker(&["port", container, port]).unwrap();
        p.lines().next().and_then(|l| l.rsplit(':').next()).and_then(|p| p.parse().ok()).unwrap_or_else(|| panic!("{container} {port}: {p}"))
    }

    fn logs(container: &str) -> String {
        Command::new("docker").args(["logs", container]).output().map(|o| format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))).unwrap_or_default()
    }

    /// The containers and network this test started, removed by name however it ends.
    struct Started {
        ca: String,
        dns: String,
        network: String,
    }

    impl Drop for Started {
        fn drop(&mut self) {
            let _ = docker(&["rm", "-fv", &self.ca, &self.dns]);
            let _ = docker(&["network", "rm", &self.network]);
        }
    }

    /// Cloudflare's DNS API, as much as the ACME client uses.
    #[derive(Clone)]
    struct FakeCloudflare {
        management: String,
        records: Arc<Mutex<HashMap<String, String>>>,
        http: reqwest::Client,
    }

    const ZONES: &[(&str, &str)] = &[("roll-acme.test", "zone-proven"), ("unproven-acme.test", "zone-unproven")];

    fn authorized(h: &axum::http::HeaderMap) -> bool {
        h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {DNS_TOKEN}"))
    }

    async fn zones(State(_): State<FakeCloudflare>, h: axum::http::HeaderMap, Query(q): Query<HashMap<String, String>>) -> (axum::http::StatusCode, Json<Value>) {
        if !authorized(&h) {
            return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({ "success": false, "errors": [{ "code": 10000, "message": "Authentication error" }], "result": null })));
        }
        let name = q.get("name").cloned().unwrap_or_default();
        let found: Vec<Value> = ZONES.iter().filter(|(n, _)| *n == name).map(|(n, id)| json!({ "id": id, "name": n })).collect();
        (axum::http::StatusCode::OK, Json(json!({ "success": true, "errors": [], "result": found })))
    }

    async fn create(State(cf): State<FakeCloudflare>, h: axum::http::HeaderMap, Path(zone): Path<String>, Json(body): Json<Value>) -> Json<Value> {
        assert!(authorized(&h));
        let host = format!("{}.", body["name"].as_str().unwrap());
        // The unproven zone takes the record and serves nothing: Pebble finds no TXT record.
        if zone == "zone-proven" {
            cf.http.post(format!("{}/set-txt", cf.management)).json(&json!({ "host": host, "value": body["content"] })).send().await.unwrap().error_for_status().unwrap();
        }
        let id = format!("rec{}", cf.records.lock().unwrap().len() + 1);
        cf.records.lock().unwrap().insert(id.clone(), host);
        Json(json!({ "success": true, "errors": [], "result": { "id": id } }))
    }

    async fn remove(State(cf): State<FakeCloudflare>, Path((_zone, id)): Path<(String, String)>) -> Json<Value> {
        if let Some(host) = cf.records.lock().unwrap().remove(&id) {
            let (http, url) = (cf.http.clone(), format!("{}/clear-txt", cf.management));
            tokio::spawn(async move { http.post(url).json(&json!({ "host": host })).send().await });
        }
        Json(json!({ "success": true, "errors": [], "result": { "id": id } }))
    }

    /// PEM certificates, in order.
    fn ders(pem: &str) -> Vec<Vec<u8>> {
        x509_parser::pem::Pem::iter_from_buffer(pem.as_bytes()).map(|p| p.unwrap().contents).collect()
    }

    /// Pebble, challtestsrv and the stand-in for Cloudflare, and rolld ordering from them; `None`
    /// (skipped) without Docker. `tag` keeps two tests' containers apart.
    struct Pebble {
        // rolld stops before the containers go.
        r: Rolld,
        started: Started,
        directory: String,
        ca_file: std::path::PathBuf,
        fake: FakeCloudflare,
    }

    impl Pebble {
        async fn start(tag: &str) -> Option<Pebble> {
            if !std::env::var("ROLL_SECRETS_DOCKER").is_ok_and(|v| v == "1") || docker(&["info"]).is_err() {
                eprintln!("public certificates: skipped (Pebble runs in Docker; ROLL_SECRETS_DOCKER=1 runs it)");
                return None;
            }
            for image in [PEBBLE, CHALLTESTSRV] {
                if docker(&["image", "inspect", image]).is_err() {
                    docker(&["pull", "-q", image]).unwrap();
                }
            }
            let pid = std::process::id();
            let started = Started { ca: format!("roll-secrets-acme-{pid}-{tag}-pebble"), dns: format!("roll-secrets-acme-{pid}-{tag}-dns"), network: format!("roll-secrets-acme-{pid}-{tag}") };
            docker(&["network", "create", &started.network]).unwrap();
            docker(&["run", "-d", "--name", &started.dns, "--network", &started.network, "-p", "127.0.0.1::8055", CHALLTESTSRV, "-defaultIPv6", "", "-defaultIPv4", "127.0.0.1"]).unwrap();
            let dns_addr = format!("{}:8053", started.dns);
            docker(&[
                "run", "-d", "--name", &started.ca, "--network", &started.network, "-p", "127.0.0.1::14000", "-p", "127.0.0.1::15000",
                "-e", "PEBBLE_VA_NOSLEEP=1", "-e", "PEBBLE_WFE_NONCEREJECT=0", "-e", "PEBBLE_AUTHZREUSE=0",
                PEBBLE, "-config", "test/config/pebble-config-external-account-bindings.json", "-dnsserver", &dns_addr,
            ])
            .unwrap();
            let home = Arc::new(tempfile::tempdir().unwrap());
            let ca_file = home.path().join("pebble.minica.pem");
            docker(&["cp", &format!("{}:/test/certs/pebble.minica.pem", started.ca), ca_file.to_str().unwrap()]).unwrap();
            let directory = format!("https://localhost:{}/dir", published(&started.ca, "14000/tcp"));
            let management = format!("http://127.0.0.1:{}", published(&started.dns, "8055/tcp"));
            for i in 0.. {
                if logs(&started.ca).contains("Listening on") && logs(&started.dns).contains("management server") {
                    break;
                }
                assert!(i < 200, "Pebble didn't come up: {}", logs(&started.ca));
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let fake = FakeCloudflare { management, records: Arc::default(), http: reqwest::Client::new() };
            let api = axum::Router::new()
                .route("/zones", axum::routing::get(zones))
                .route("/zones/{zone}/dns_records", axum::routing::post(create))
                .route("/zones/{zone}/dns_records/{id}", axum::routing::delete(remove))
                .with_state(fake.clone());
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let cf_url = format!("http://{}", l.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(l, api).await });

            let env = [
                ("ROLL_SECRETS_ACME_ALLOW", directory.as_str()),
                ("ROLL_SECRETS_ACME_CA_FILE", ca_file.to_str().unwrap()),
                ("ROLL_SECRETS_ACME_PROPAGATION_S", "0"),
                ("ROLL_CLOUDFLARE_API", cf_url.as_str()),
                // Pebble and the stand-in are on loopback.
                ("ROLL_CODE_WEBHOOK_ALLOW_PRIVATE", "1"),
            ];
            let r = Rolld::start_in(home.clone(), "search", false, &env, "/v1/info").await;
            Some(Pebble { started, r, directory, ca_file, fake })
        }

        /// Pebble's management API (HTTPS, its own root).
        async fn management(&self, path: &str) -> Value {
            let http = reqwest::Client::builder().add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(&self.ca_file).unwrap()).unwrap()).build().unwrap();
            let a = http.get(format!("https://localhost:{}{path}", published(&self.started.ca, "15000/tcp"))).send().await.unwrap();
            let text = a.text().await.unwrap();
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        }

        /// Register `domains` in `p` and wait for the job's first certificate.
        async fn issued(&self, p: &Project<'_>, domains: &[&str]) -> (String, Value) {
            let base = format!("/v1/secrets/projects/{}/public-certs", p.id);
            let new = json!({ "name": "web", "directory_url": self.directory, "domains": domains, "dns_provider": "cloudflare", "dns_credential": DNS_TOKEN, "eab_kid": "kid-1", "eab_hmac_key": EAB_KEY });
            let cert = self.r.post(&base, new).await;
            assert_eq!(cert["status"], "pending", "{cert}");
            let id = cert["id"].as_str().unwrap().to_string();
            (id, wait_for(&self.r, &base, "issued", None).await)
        }
    }

    /// The registration once it's `want` (and, given `serial`, holds another certificate): the
    /// background job orders every 5 seconds.
    async fn wait_for(r: &Rolld, base: &str, want: &str, serial: Option<String>) -> Value {
        for _ in 0..240 {
            let l = r.get(base).await;
            if l[0]["status"] == want && (serial.is_none() || l[0]["serial"].as_str() != serial.as_deref()) {
                return l[0].clone();
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("public certificate never {want}: {}", r.get(base).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn public_certificates_come_from_pebble_over_dns01_renew_and_an_unproven_name_is_rotation_failed() {
        let Some(pebble) = Pebble::start("order").await else { return };
        let (r, fake) = (&pebble.r, &pebble.fake);
        let p = Project::new(r).await;
        let base = format!("/v1/secrets/projects/{}/public-certs", p.id);
        let (id, issued) = pebble.issued(&p, &["www.roll-acme.test", "*.roll-acme.test"]).await;
        let keys = [("TLS_CERT", "certificate", "managed"), ("TLS_KEY", "private_key", "managed"), ("TLS_CA_CHAIN", "ca_chain", "managed")];
        let ops: Vec<Value> = keys.iter().map(|(key, field, mode)| json!({ "op": "set", "key": key, "link": { "kind": "public_cert", "ref": id, "field": field, "mode": mode } })).collect();
        r.post(&format!("/v1/secrets/projects/{}/environments/production/changes", p.id), json!({ "ops": ops })).await;

        // The certificate names what was asked, carries the key, and chains to Pebble's root.
        let (leaf_pem, chain_pem) = (p.value("TLS_CERT").await, p.value("TLS_CA_CHAIN").await);
        let leaf_der = &ders(&leaf_pem)[0];
        let (_, leaf) = x509_parser::parse_x509_certificate(leaf_der).unwrap();
        let mut names: Vec<&str> = leaf
            .subject_alternative_name()
            .unwrap()
            .unwrap()
            .value
            .general_names
            .iter()
            .filter_map(|n| match n {
                x509_parser::extensions::GeneralName::DNSName(d) => Some(*d),
                _ => None,
            })
            .collect();
        names.sort();
        assert_eq!(names, ["*.roll-acme.test", "www.roll-acme.test"]);
        let key = p.value("TLS_KEY").await;
        let pair = rcgen::KeyPair::from_pem(&key).unwrap();
        assert_eq!(leaf.public_key().subject_public_key.data.as_ref(), rcgen::PublicKeyData::der_bytes(&pair), "the key is the certificate's");
        let root_pem = pebble.management("/roots/0").await.as_str().unwrap().to_string();
        let mut path: Vec<Vec<u8>> = vec![leaf_der.clone()];
        path.extend(ders(&chain_pem));
        path.extend(ders(&root_pem));
        for pair in path.windows(2) {
            let (_, child) = x509_parser::parse_x509_certificate(&pair[0]).unwrap();
            let (_, parent) = x509_parser::parse_x509_certificate(&pair[1]).unwrap();
            child.verify_signature(Some(parent.public_key())).expect("signed by the next one up");
        }
        let listed = r.get(&base).await.to_string();
        assert!(!listed.contains(DNS_TOKEN) && !listed.contains(EAB_KEY) && !listed.contains("PRIVATE KEY"), "{listed}");
        assert!(fake.records.lock().unwrap().is_empty(), "the challenge records are taken down");

        // A renewal (the same account): a new certificate, and the linked keys rotate to it.
        r.post(&format!("{base}/{id}/renew"), json!({})).await;
        wait_for(r, &base, "issued", issued["serial"].as_str().map(String::from)).await;
        for _ in 0..40 {
            if p.value("TLS_CERT").await != leaf_pem {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert_ne!(p.value("TLS_CERT").await, leaf_pem, "the key got the renewed certificate");
        assert_ne!(p.value("TLS_KEY").await, key);

        // A name the records don't prove: the renewal fails as rotation.failed, and the
        // certificate in use stays.
        let events = format!("/v1/secrets/projects/{}/events", p.id);
        let start = r.get(&format!("{events}?latest=1")).await["next"].as_i64().unwrap();
        let in_use = p.value("TLS_CERT").await;
        r.call(reqwest::Method::PATCH, &format!("{base}/{id}"), Some(json!({ "domains": ["www.roll-acme.test", "www.unproven-acme.test"] }))).await;
        let failing = wait_for(r, &base, "failing", None).await;
        assert!(failing["last_error"].as_str().unwrap().contains("unproven-acme.test"), "{failing}");
        let failed = r.get(&format!("{events}?after={start}&kinds=rotation.failed")).await;
        assert_eq!(failed["events"].as_array().unwrap().len(), 3, "{failed}");
        assert_eq!(p.value("TLS_CERT").await, in_use);
    }

    /// A leaked `TLS_KEY`, reported published by someone who may write and reveal there: its
    /// certificate is revoked at Pebble (`keyCompromise`, through the project's account) before
    /// the key gets a new one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_leaked_public_certificate_key_is_revoked_at_pebble_and_replaced() {
        let Some(pebble) = Pebble::start("leak").await else { return };
        let r = &pebble.r;
        let p = Project::new(r).await;
        let (id, issued) = pebble.issued(&p, &["leak.roll-acme.test"]).await;
        let serial = issued["serial"].as_str().unwrap().to_string();
        let ops: Vec<Value> = [("TLS_CERT", "certificate"), ("TLS_KEY", "private_key")].iter().map(|(key, field)| json!({ "op": "set", "key": key, "link": { "kind": "public_cert", "ref": id, "field": field, "mode": "managed" } })).collect();
        r.post(&format!("/v1/secrets/projects/{}/environments/production/changes", p.id), json!({ "ops": ops })).await;
        r.call(reqwest::Method::PATCH, &format!("/v1/secrets/projects/{}", p.id), Some(json!({ "leaks": { "rotate": "managed" } }))).await;
        let status = pebble.management(&format!("/cert-status-by-serial/{serial}")).await;
        assert!(status["Status"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("valid")), "{status}");

        // A writer reports the key published.
        let rules = json!([{ "product": "secrets", "resources": [{ "project": p.id }], "environments": ["production"], "actions": { "read": "allow", "write": "allow", "reveal": "allow" } }]);
        let token = r.post("/v1/access/tokens", json!({ "name": "writer", "rules": rules })).await["token"].as_str().unwrap().to_string();
        let (leaked_cert, leaked_key) = (p.value("TLS_CERT").await, p.value("TLS_KEY").await);
        let events = format!("/v1/secrets/projects/{}/events", p.id);
        let start = r.get(&format!("{events}?latest=1")).await["next"].as_i64().unwrap();
        let a = r.http.post(format!("{}/v1/secrets/projects/{}/leaks", r.api, p.id)).bearer_auth(&token).json(&json!({ "candidates": [leaked_key], "leaked": true })).send().await.unwrap();
        assert!(a.status().is_success(), "{}", a.text().await.unwrap());

        // Revoked at the CA at once, then replaced.
        let status = pebble.management(&format!("/cert-status-by-serial/{serial}")).await;
        assert!(status["Status"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("revoked")), "{status}");
        wait_for(r, &format!("/v1/secrets/projects/{}/public-certs", p.id), "issued", Some(serial.clone())).await;
        for _ in 0..40 {
            if p.value("TLS_KEY").await != leaked_key {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert_ne!(p.value("TLS_KEY").await, leaked_key, "a new key");
        assert_ne!(p.value("TLS_CERT").await, leaked_cert);
        let listed = r.get(&format!("/v1/secrets/projects/{}/public-certs", p.id)).await;
        assert_eq!((&listed[0]["revocations"][0]["serial"], &listed[0]["revocations"][0]["reason"], &listed[0]["revocations"][0]["state"]), (&json!(serial), &json!("keyCompromise"), &json!("revoked")), "{listed}");
        let seen = r.get(&format!("{events}?after={start}&kinds=secret.leaked,rotation.succeeded")).await;
        let seen = seen["events"].as_array().unwrap();
        assert!(seen.iter().any(|e| e["kind"] == "secret.leaked" && e["data"]["revoking"] == json!([serial])), "{seen:?}");
        assert!(seen.iter().any(|e| e["kind"] == "rotation.succeeded" && e["data"]["revoked"] == json!(serial)), "{seen:?}");
    }
}
