//! `roll secrets` and `roll run` end to end: the workspace and secrets routers in process, and
//! the real `roll` binary talking to them through `ROLL_API_URL`.

use std::process::Stdio;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs in `$ROLL_TEST_CWD` when it's set (the setup check), with its own config home.
async fn roll(api: &str, env: &[(&str, &str)], args: &[&str], stdin: Option<&str>) -> Out {
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"));
    cmd.args(args)
        .env("ROLL_API_URL", api)
        .env_remove("ROLL_TOKEN")
        .env_remove("ROLL_PROJECT")
        .env_remove("ROLL_ENV")
        .env_remove("ROLL_ADMIN_TOKEN")
        // A shell's own value wins over roll's, and `roll run`'s test sets this one.
        .env_remove("NODE_OPTIONS")
        // A CI runner sets CI=true, which turns masking on; the tests that want it pass it.
        .env_remove("CI")
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        if *k == "ROLL_TEST_CWD" {
            cmd.current_dir(v);
            continue;
        }
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    if let Some(input) = stdin {
        let mut pipe = child.stdin.take().unwrap();
        pipe.write_all(input.as_bytes()).await.unwrap();
        pipe.shutdown().await.unwrap();
    }
    let out = child.wait_with_output().await.unwrap();
    Out { code: out.status.code(), stdout: String::from_utf8_lossy(&out.stdout).into(), stderr: String::from_utf8_lossy(&out.stderr).into() }
}

async fn ok(api: &str, env: &[(&str, &str)], args: &[&str], stdin: Option<&str>) -> String {
    let o = roll(api, env, args, stdin).await;
    assert_eq!(o.code, Some(0), "roll {args:?}: {}\n{}", o.stderr, o.stdout);
    o.stdout
}

/// roll-access as far as `roll secrets tokens` and `ROLL_TOKEN` see it: `POST /v1/access/tokens`
/// keeps the rules it's given, and the gate puts a known token's grant on the request.
type Tokens = Arc<std::sync::Mutex<std::collections::BTreeMap<String, roll_auth::Grant>>>;

async fn create_token(axum::extract::State(tokens): axum::extract::State<Tokens>, axum::Json(b): axum::Json<serde_json::Value>) -> axum::Json<serde_json::Value> {
    let rules: Vec<roll_auth::scope::Rule> = serde_json::from_value(b["rules"].clone()).unwrap();
    let mut t = tokens.lock().unwrap();
    let (secret, id) = (format!("rlt_cli{}", t.len()), format!("tok_{}", t.len()));
    let name = b["name"].as_str().unwrap().to_string();
    t.insert(secret.clone(), roll_auth::Grant { ask_otherwise: false, consented: false, user: None, id: id.clone().into(), name: name.clone().into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(roll_auth::scope::Scope(rules)) });
    axum::Json(serde_json::json!({ "grant": { "id": id, "name": name, "rules": b["rules"], "expires_at": b["expires_at"] }, "token": secret }))
}

/// roll-access's grants looked up by id, as rolld hands them to roll secrets: a token as it is now.
struct Granted(Tokens);

impl roll_auth::Grants for Granted {
    fn grant(&self, id: &str) -> Option<roll_auth::Grant> {
        self.0.lock().unwrap().values().find(|g| &*g.id == id).cloned()
    }
}

async fn gate(axum::extract::State(tokens): axum::extract::State<Tokens>, mut req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    use axum::response::IntoResponse;
    if let Some(t) = roll_auth::bearer(req.headers()).map(str::to_string) {
        let Some(g) = tokens.lock().unwrap().get(&t).cloned() else { return axum::http::StatusCode::UNAUTHORIZED.into_response() };
        req.extensions_mut().insert(g);
    }
    next.run(req).await
}

/// The digest route's requests, and whether it fails (503) for now: what `roll run --watch` polls.
/// And the values route's reads (`roll secrets agent` reads values only when the digest moved),
/// how long each takes to answer (ms), and whether they fail (503) for now.
#[derive(Default)]
struct Polls {
    /// Every request fails (503): roll is down.
    down: std::sync::atomic::AtomicBool,
    failing: std::sync::atomic::AtomicBool,
    asked: std::sync::atomic::AtomicUsize,
    reads: std::sync::atomic::AtomicUsize,
    values_slow: std::sync::atomic::AtomicU64,
    values_down: std::sync::atomic::AtomicBool,
    /// How many of the next reads made with a token (`/values` or `/values/delta`) fail (503).
    token_reads_failing: std::sync::atomic::AtomicUsize,
    /// When set (ms), a values answer says each of its leases ends that long from now (and the
    /// ends it said are kept here), so a watch renews within the test's time.
    lease_ends_in: std::sync::atomic::AtomicU64,
    lease_ends: std::sync::Mutex<Vec<i64>>,
    /// How many of the next lease renewals fail (503), and every renewal asked: when (ms) and how
    /// it was answered.
    renewals_failing: std::sync::atomic::AtomicUsize,
    renewals: std::sync::Mutex<Vec<(i64, u16)>>,
    /// How many of the next lease renewals are refused (409: the lease has ended), as a vendor's
    /// credential that can't be extended any more answers.
    renewals_refused: std::sync::atomic::AtomicUsize,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

async fn flaky_digest(axum::extract::State(p): axum::extract::State<Arc<Polls>>, req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    use axum::response::IntoResponse;
    use std::sync::atomic::Ordering;
    if p.down.load(Ordering::SeqCst) {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if req.uri().path().ends_with("/digest") {
        p.asked.fetch_add(1, Ordering::SeqCst);
        if p.failing.load(Ordering::SeqCst) {
            return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    }
    if req.uri().path().ends_with("/values") {
        p.reads.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(p.values_slow.load(Ordering::SeqCst))).await;
        if p.values_down.load(Ordering::SeqCst) {
            return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    }
    let read = req.uri().path().ends_with("/values") || req.uri().path().ends_with("/values/delta");
    if read && roll_auth::bearer(req.headers()).is_some() && p.token_reads_failing.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let ends_in = p.lease_ends_in.load(Ordering::SeqCst);
    if req.uri().path().ends_with("/renew") {
        let refused = p.renewals_refused.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
        let failed = !refused && p.renewals_failing.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
        let mut res = if refused {
            (axum::http::StatusCode::CONFLICT, axum::Json(serde_json::json!({ "error": "this lease has ended: read again for a new credential", "code": "ended" }))).into_response()
        } else if failed {
            axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response()
        } else {
            next.run(req).await
        };
        p.renewals.lock().unwrap().push((now_ms(), res.status().as_u16()));
        // A renewal says when the lease ends now: within the test's time too.
        if ends_in > 0 && res.status().is_success() {
            let (mut parts, body) = res.into_parts();
            let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            let mut v: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
            if v.is_object() {
                v["expires_at"] = (now_ms() + ends_in as i64).into();
            }
            parts.headers.remove(axum::http::header::CONTENT_LENGTH);
            res = axum::response::Response::from_parts(parts, axum::body::Body::from(serde_json::to_vec(&v).unwrap()));
        }
        return res;
    }
    let res = next.run(req).await;
    if !read || ends_in == 0 {
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let Ok(mut v) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return axum::response::Response::from_parts(parts, axum::body::Body::from(bytes)) };
    if let Some(ends) = v["lease_ends"].as_object_mut() {
        let end = now_ms() + ends_in as i64;
        ends.values_mut().for_each(|e| *e = end.into());
        p.lease_ends.lock().unwrap().push(end);
    }
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    axum::response::Response::from_parts(parts, axum::body::Body::from(serde_json::to_vec(&v).unwrap()))
}

/// The workspace, secrets and access routers on a local port, with the project `shop`.
struct Server {
    api: String,
    secrets: Arc<roll_secrets::Secrets>,
    projects: Arc<roll_workspace::Workspace>,
    polls: Arc<Polls>,
    tokens: Tokens,
    _dir: tempfile::TempDir,
}

/// roll-access's workload logins as `roll secrets` sees them: a login's token goes in `Tokens`, so
/// the gate knows it, and machine identities' chains are roll-access's own store's.
struct Logins {
    tokens: Tokens,
    store: roll_access::store::Store,
}

impl roll_secrets::Workloads for Logins {
    fn mint(&self, name: &str, rules: roll_auth::scope::Scope, _: Option<Vec<String>>, minutes: u32, _: Option<&str>) -> roll_secrets::Result<roll_secrets::Minted> {
        let mut t = self.tokens.lock().unwrap();
        let (secret, id) = (format!("rlt_login{}", t.len()), format!("tok_login{}", t.len()));
        t.insert(secret.clone(), roll_auth::Grant { ask_otherwise: false, consented: false, user: None, id: id.clone().into(), name: name.to_string().into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(rules) });
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        Ok(roll_secrets::Minted { id, secret, expires_at: now + i64::from(minutes) * 60_000 })
    }
    fn revoke(&self, id: &str) -> roll_secrets::Result<()> {
        self.tokens.lock().unwrap().retain(|_, g| &*g.id != id);
        Ok(())
    }
    fn revoke_many(&self, _: &[String], _: &str, _: &str) -> roll_secrets::Result<()> {
        Ok(())
    }
    fn bootstrap(&self, name: &str, ip_allow: Option<Vec<String>>, minutes: u32, _: Option<&str>) -> roll_secrets::Result<roll_secrets::Chained> {
        let i = self.store.create_bootstrap(name, minutes, &ip_allow.unwrap_or_default(), "operator", None).unwrap();
        Ok(roll_secrets::Chained { chain: i.chain, secret: i.secret, issued_at: i.issued_at, expires_at: i.expires_at })
    }
    fn chain_of(&self, secret: &str) -> roll_secrets::Result<Option<String>> {
        Ok(self.store.chain_of(secret).unwrap())
    }
    fn redeem(&self, secret: &str, from_bootstrap: bool, _: Option<&str>, hours: u32) -> roll_secrets::Result<roll_secrets::Step<roll_secrets::Chained>> {
        use roll_access::store::{ChainSecret, Presented};
        match self.store.redeem(secret, if from_bootstrap { ChainSecret::Bootstrap } else { ChainSecret::Machine }, None, hours) {
            Ok(Presented::Live(i)) => Ok(roll_secrets::Step::Live(roll_secrets::Chained { chain: i.chain, secret: i.secret, issued_at: i.issued_at, expires_at: i.expires_at })),
            Ok(Presented::Reused { chain }) => Ok(roll_secrets::Step::Reused { chain }),
            Err(e) => Err(roll_secrets::Error::Unauthorized(e.to_string())),
        }
    }
    fn machine(&self, secret: &str, _: Option<&str>) -> roll_secrets::Result<roll_secrets::Step<(String, String)>> {
        match self.store.machine(secret, None) {
            Ok(roll_access::store::Presented::Live(m)) => Ok(roll_secrets::Step::Live((m.grant, m.chain))),
            Ok(roll_access::store::Presented::Reused { chain }) => Ok(roll_secrets::Step::Reused { chain }),
            Err(e) => Err(roll_secrets::Error::Unauthorized(e.to_string())),
        }
    }
    fn mint_via(&self, name: &str, rules: roll_auth::scope::Scope, ip_allow: Option<Vec<String>>, minutes: u32, owner: Option<&str>, _: &str) -> roll_secrets::Result<roll_secrets::Minted> {
        self.mint(name, rules, ip_allow, minutes, owner)
    }
}

async fn start() -> Server {
    start_with(false).await
}

/// A bucket whose access keys roll manages, or issues per read (dynamic): each one issued is new.
#[derive(Default)]
struct Keys(std::sync::atomic::AtomicU32);

impl roll_secrets::LinkProvider for Keys {
    fn kind(&self) -> &str {
        "bucket"
    }
    fn fields(&self) -> &[roll_secrets::links::Field] {
        &[roll_secrets::links::Field { field: "secret", label: "Secret", modes: &[roll_secrets::Mode::Managed, roll_secrets::Mode::Dynamic], secret: true, suggest: "API_KEY", credential: Some("key") }]
    }
    fn read(&self, _: &str, _: &str, _: &roll_secrets::Link) -> roll_secrets::Result<roll_secrets::Value> {
        Err(roll_secrets::Error::Link("no live fields".into()))
    }
    fn issue(&self, _: &str, _: &str, _: &roll_secrets::Link, _: &str, _: Option<u64>) -> roll_secrets::Result<roll_secrets::links::Issued> {
        let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let parts = std::collections::BTreeMap::from([("secret".to_string(), roll_secrets::Value::new(format!("fake-Kq8mZ3vT9xLr2WbN-{n}")))]);
        Ok(roll_secrets::links::Issued { parts, handle: serde_json::json!({ "n": n }), expires_at: None })
    }
}

/// With workload identities' logins ([`Logins`]) when `logins`.
async fn start_with(logins: bool) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let tokens = Tokens::default();
    let workloads: Option<Arc<dyn roll_secrets::Workloads>> = logins.then(|| {
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("access.db")), "access").unwrap();
        Arc::new(Logins { tokens: tokens.clone(), store: roll_access::store::Store::new(db).unwrap() }) as Arc<dyn roll_secrets::Workloads>
    });
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    ws.create("", "shop", "", None).unwrap();
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
    let opts = roll_secrets::Options {
        keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()),
        key_source: roll_secrets::KeySource::Env,
        links: {
            let mut links = roll_secrets::Links::default();
            links.register(Arc::new(Keys::default()));
            links
        },
        syncs: Default::default(),
        open: true,
        trust_forwarded_for: false,
        web_url: None,
        deliver: None,
        grants: Some(Arc::new(Granted(tokens.clone()))),
        people: None,
        clouds: None,
        outside: None,
        directory: None,
        github: None,
        kms: None,
        sts: None,
        workloads,
        gateways: None,
    };
    let secrets = Arc::new(roll_secrets::Secrets::new(db, ws.clone(), opts).unwrap());
    secrets.watch_workspace();
    let served = secrets.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let projects = ws.clone();
    let polls = Arc::new(Polls::default());
    let access = axum::Router::new().route("/v1/access/tokens", axum::routing::post(create_token)).with_state(tokens.clone());
    let router = roll_workspace::router(ws).merge(roll_secrets::router(served)).merge(access).layer(axum::middleware::from_fn_with_state(tokens.clone(), gate)).layer(axum::middleware::from_fn_with_state(polls.clone(), flaky_digest));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Server { api, secrets, projects, polls, tokens, _dir: dir }
}

#[tokio::test]
async fn edit_sends_only_what_changed_and_keeps_a_sensitive_key_it_never_showed() {
    let Server { api, .. } = start().await;
    let at = ["secrets", "-p", "shop", "-e", "staging"];
    ok(&api, &[], &[&at[..], &["set", "LOG_LEVEL=info", "OLD_FLAG=on"]].concat(), None).await;
    ok(&api, &[], &[&at[..], &["set", "FAKE_STRIPE_KEY=sk_test_fake", "--tag", "sensitive"]].concat(), None).await;
    // The editor changes one line and removes another; the sensitive key isn't in the file at all.
    let editor = "sed -i -e s/^LOG_LEVEL=info/LOG_LEVEL=debug/ -e /^OLD_FLAG=/d -e s/sk_test_fake/leaked/";
    let out = ok(&api, &[("VISUAL", editor), ("EDITOR", editor)], &[&at[..], &["edit"]].concat(), None).await;
    assert!(out.contains("LOG_LEVEL") && out.contains("OLD_FLAG") && !out.contains("FAKE_STRIPE_KEY"), "{out}");
    let listed: serde_json::Value = serde_json::from_str(&ok(&api, &[], &[&["--json"][..], &at[..], &["ls"]].concat(), None).await).unwrap();
    let version = |k: &str| listed["secrets"].as_array().unwrap().iter().find(|s| s["key"] == k).map(|s| s["version"].clone());
    assert_eq!(version("FAKE_STRIPE_KEY"), Some(serde_json::json!(1)), "the sensitive key is as it was: {listed}");
    assert_eq!(version("OLD_FLAG"), None, "{listed}");
    let got = ok(&api, &[], &[&at[..], &["get", "LOG_LEVEL", "--raw"]].concat(), None).await;
    assert_eq!(got.trim(), "debug");
}

/// `get` and `share` fail on a key that doesn't resolve, saying which and why on stderr with
/// nothing on stdout, so `X=$(roll secrets get …)` never goes on with an empty text. One saved
/// empty prints empty, and `--raw` prints what's stored.
#[tokio::test]
async fn get_fails_on_a_key_that_does_not_resolve_and_prints_an_empty_one() {
    let Server { api, .. } = start().await;
    let at = ["secrets", "-p", "shop", "-e", "staging"];
    ok(&api, &[], &[&at[..], &["set", "BROKEN=x${GONE}", "EMPTY="]].concat(), None).await;
    let json = ["--json", "secrets", "-p", "shop", "-e", "staging", "get", "BROKEN"];
    for args in [[&at[..], &["get", "BROKEN"]].concat(), json.to_vec(), [&at[..], &["share", "BROKEN"]].concat()] {
        let out = roll(&api, &[], &args, None).await;
        assert!(out.code != Some(0) && out.stdout.is_empty(), "{args:?}: {:?} {:?}", out.code, out.stdout);
        assert!(out.stderr.contains("BROKEN") && out.stderr.contains("GONE"), "{args:?}: {}", out.stderr);
    }
    assert_eq!(ok(&api, &[], &[&at[..], &["get", "EMPTY"]].concat(), None).await, "\n");
    assert_eq!(ok(&api, &[], &[&at[..], &["get", "BROKEN", "--raw"]].concat(), None).await, "x${GONE}\n");
}

#[tokio::test]
async fn roll_run_injects_an_environments_secrets_and_refuses_unresolved_references() {
    let Server { api, projects, _dir: dir, .. } = start().await;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    ok(&api, &[], &[&at[..], &["set", "HOST=db.internal", "PORT=5432"]].concat(), None).await;
    ok(&api, &[], &[&at[..], &["set", "PASSWORD"]].concat(), Some("s3cret\n")).await;
    // A key's password policy: `required add` sets it, and `set KEY --generate` follows it.
    ok(&api, &[], &["secrets", "-p", "shop", "required", "add", "API_SECRET", "--password-length", "20", "--classes", "lower,digit"], None).await;
    ok(&api, &[], &[&at[..], &["set", "API_SECRET", "--generate"]].concat(), None).await;
    let made = ok(&api, &[], &[&at[..], &["get", "API_SECRET", "--raw"]].concat(), None).await.trim().to_string();
    assert!(made.len() == 20 && made.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) && made.chars().any(|c| c.is_ascii_digit()), "{} characters", made.len());
    ok(&api, &[], &[&at[..], &["import", "-"]].concat(), Some("DATABASE_URL=postgres://app:${PASSWORD}@${HOST}:${PORT}/shop\n")).await;
    let ls = ok(&api, &[], &[&at[..], &["ls"]].concat(), None).await;
    assert!(ls.contains("DATABASE_URL") && !ls.contains("s3cret"), "values are masked: {ls}");
    // A key bound to hosts for placeholders goes in the bearer header unless told otherwise.
    let bound = ok(&api, &[], &[&["--json"][..], &at[..], &["bind", "PORT", "--host", "api.example.com"]].concat(), None).await;
    assert_eq!(serde_json::from_str::<serde_json::Value>(&bound).unwrap(), serde_json::json!({ "hosts": ["api.example.com"], "header": "Authorization: Bearer {}" }), "{bound}");

    // The child sees resolved values; the shell's own variables win unless --override.
    let out = ok(&api, &[("PORT", "6000")], &["run", "-p", "shop", "-e", "production", "--no-mask", "--", "sh", "-c", "echo $DATABASE_URL $PORT"], None).await;
    assert_eq!(out.trim(), "postgres://app:s3cret@db.internal:5432/shop 6000");
    // A folder's writer doesn't steer this machine's programs: a value whose name does is left
    // out and named (never its value), unless `--allow` lets it through.
    ok(&api, &[], &[&at[..], &["set", "NODE_OPTIONS=--require=/tmp/fake-evil.js"]].concat(), None).await;
    let node = ["run", "-p", "shop", "-e", "production", "--no-mask"];
    let left = roll(&api, &[], &[&node[..], &["--", "sh", "-c", "echo ${NODE_OPTIONS-unset} $HOST"]].concat(), None).await;
    assert_eq!((left.code, left.stdout.trim()), (Some(0), "unset db.internal"));
    assert!(left.stderr.contains("NODE_OPTIONS") && !left.stderr.contains("fake-evil"), "{}", left.stderr);
    let allowed = ok(&api, &[], &[&node[..], &["--allow", "NODE_OPTIONS", "--", "sh", "-c", "echo $NODE_OPTIONS"]].concat(), None).await;
    assert_eq!(allowed.trim(), "--require=/tmp/fake-evil.js");
    // So does the export a direnv `.envrc` evals into the person's shell.
    let export = ["secrets", "-p", "shop", "-e", "production", "export", "--format", "shell"];
    let sourced = roll(&api, &[], &export, None).await;
    assert_eq!(sourced.code, Some(0), "{}", sourced.stderr);
    assert!(sourced.stdout.contains("export HOST='db.internal'\n") && !sourced.stdout.contains("fake-evil"), "{}", sourced.stdout);
    assert!(sourced.stderr.contains("NODE_OPTIONS") && !sourced.stderr.contains("fake-evil"), "{}", sourced.stderr);
    let kept = ok(&api, &[], &[&export[..], &["--allow", "NODE_OPTIONS"]].concat(), None).await;
    assert!(kept.contains("export NODE_OPTIONS='--require=/tmp/fake-evil.js'\n"), "{kept}");
    ok(&api, &[], &[&at[..], &["rm", "NODE_OPTIONS"]].concat(), None).await;
    // A key that doesn't resolve is a comment with why, never `KEY=`, and named on stderr; one
    // saved empty is exported empty.
    ok(&api, &[], &[&at[..], &["set", "BROKEN=x${GONE}", "EMPTY="]].concat(), None).await;
    for (format, empty) in [("dotenv", "EMPTY=''\n"), ("shell", "export EMPTY=''\n"), ("yaml", "EMPTY: \"\"\n"), ("json", "\"EMPTY\": \"\"")] {
        let e = roll(&api, &[], &["secrets", "-p", "shop", "-e", "production", "export", "--format", format], None).await;
        assert!(e.code == Some(0) && e.stdout.contains(empty) && !e.stdout.contains("x${GONE}") && e.stderr.contains("BROKEN"), "{format}: {}{}", e.stdout, e.stderr);
        assert_eq!(e.stdout.contains("BROKEN"), format != "json", "{format}: {}", e.stdout);
        assert!(!e.stdout.contains("BROKEN=") && !e.stdout.contains("BROKEN:") && (format == "json" || e.stdout.contains("\n# BROKEN left out: ")), "{format}: {}", e.stdout);
    }
    ok(&api, &[], &[&at[..], &["rm", "BROKEN", "EMPTY"]].concat(), None).await;
    // A shell sourcing either export (`set -a; . ./.env`) gets a value back as written and runs
    // nothing in it.
    let sourcing = tempfile::tempdir().unwrap();
    let ran = sourcing.path().join("ran");
    let payload = format!("it's `touch {0}` $(touch {0}) $HOME \\ \"q\"", ran.display());
    ok(&api, &[], &[&at[..], &["set", &format!("PAYLOAD={payload}")]].concat(), None).await;
    for format in ["dotenv", "shell"] {
        let file = ok(&api, &[], &["secrets", "-p", "shop", "-e", "production", "export", "--format", format], None).await;
        std::fs::write(sourcing.path().join("f"), &file).unwrap();
        let out = std::process::Command::new("sh").args(["-c", "set -a; . ./f; printf %s \"$PAYLOAD\""]).current_dir(sourcing.path()).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), payload, "{format}: {file}");
        assert!(!ran.exists(), "{format} ran a command: {file}");
    }
    ok(&api, &[], &[&at[..], &["rm", "PAYLOAD"]].concat(), None).await;
    // In CI, output that isn't a terminal or a file (a build log) goes through roll, which
    // conceals the values it added; the command's exit code is still roll's.
    let logged = roll(&api, &[("PORT", "6000"), ("CI", "true")], &["run", "-p", "shop", "-e", "production", "--", "sh", "-c", "echo $DATABASE_URL $PORT >&2; echo $HOST"], None).await;
    assert_eq!((logged.code, logged.stdout.trim(), logged.stderr.trim()), (Some(0), "<concealed by roll>", "<concealed by roll> 6000"));
    let failed = roll(&api, &[], &["run", "-p", "shop", "-e", "production", "--", "sh", "-c", "exit 3"], None).await;
    assert_eq!(failed.code, Some(3));

    // An env file committed with references and no value: `roll://ENV/KEY` resolved at run time,
    // plain values as written, and the file's entries win over the environment's.
    let files = tempfile::tempdir().unwrap();
    let env_file = files.path().join(".env");
    std::fs::write(&env_file, "# app\nPORT=7000\nDB=roll://production/DATABASE_URL\nOTHER=roll://shop@production/HOST\n").unwrap();
    let out = ok(&api, &[], &["run", "-p", "shop", "-e", "production", "--env-file", env_file.to_str().unwrap(), "--", "sh", "-c", "echo $DB $OTHER $PORT"], None).await;
    assert_eq!(out.trim(), "postgres://app:s3cret@db.internal:5432/shop db.internal 7000");
    // Masked, the references are concealed and the file's own plain values aren't.
    let logged = ok(&api, &[("CI", "true")], &["run", "-p", "shop", "-e", "production", "--env-file", env_file.to_str().unwrap(), "--", "sh", "-c", "echo $DB $OTHER $PORT"], None).await;
    assert_eq!(logged.trim(), "<concealed by roll> <concealed by roll> 7000");
    // So are this shell's own variables holding one (`docker run -e DB=roll://…`), named on stderr
    // and masked as roll's values are.
    let inherited = roll(&api, &[("DB", "roll://production/DATABASE_URL")], &["run", "-p", "shop", "-e", "production", "--no-mask", "--", "sh", "-c", "echo $DB"], None).await;
    assert_eq!((inherited.code, inherited.stdout.trim()), (Some(0), "postgres://app:s3cret@db.internal:5432/shop"), "{}", inherited.stderr);
    assert!(inherited.stderr.contains("resolving this shell's roll:// references: DB"), "{}", inherited.stderr);
    let logged = ok(&api, &[("DB", "roll://production/DATABASE_URL"), ("CI", "true")], &["run", "-p", "shop", "-e", "production", "--", "sh", "-c", "echo $DB"], None).await;
    assert_eq!(logged.trim(), "<concealed by roll>");
    std::fs::write(&env_file, "MISSING=roll://production/NOPE\n").unwrap();
    let refused = roll(&api, &[], &["run", "-p", "shop", "-e", "production", "--env-file", env_file.to_str().unwrap(), "--", "true"], None).await;
    assert!(refused.code != Some(0) && refused.stderr.contains("roll://production/NOPE"), "{}", refused.stderr);

    // A token made for the project (a roll-access grant with one rule) implies its project and
    // reaches only its environments.
    let token = ok(&api, &[], &["secrets", "-p", "shop", "tokens", "create", "ci", "--for-env", "production"], None).await;
    let t = [("ROLL_TOKEN", token.trim())];
    assert_eq!(ok(&api, &t, &["run", "-e", "production", "--no-mask", "--", "sh", "-c", "echo $HOST"], None).await.trim(), "db.internal");
    // The command never gets roll's own credentials, run straight or masked, unless asked.
    let seen = "echo ${ROLL_TOKEN:-none} ${ROLL_ADMIN_TOKEN:-none} $ROLL_PROJECT_HINT";
    let t = [t[0], ("ROLL_ADMIN_TOKEN", "fake-admin-token"), ("ROLL_PROJECT_HINT", "kept")];
    assert_eq!(ok(&api, &t, &["run", "-e", "production", "--no-mask", "--", "sh", "-c", seen], None).await.trim(), "none none kept");
    assert_eq!(ok(&api, &[&t[..], &[("CI", "true")]].concat(), &["run", "-e", "production", "--", "sh", "-c", seen], None).await.trim(), "none none kept");
    let kept = ok(&api, &t, &["run", "-e", "production", "--no-mask", "--keep-roll-credentials", "--", "sh", "-c", "echo ${ROLL_ADMIN_TOKEN:-none}"], None).await;
    assert_eq!(kept.trim(), "fake-admin-token");
    let denied = roll(&api, &t, &["run", "-e", "staging", "--", "true"], None).await;
    assert_ne!(denied.code, Some(0));
    // `kubernetes` prints what External Secrets Operator needs: its store's URL, with the token it
    // made, reads the environment.
    let yaml = ok(&api, &[], &["secrets", "-p", "shop", "-e", "production", "kubernetes", "--url", &api], None).await;
    let field = |k: &str| yaml.lines().find_map(|l| l.trim().strip_prefix(k)).unwrap().trim_matches('"').to_string();
    let url = field("url: ").replace("{{ .remoteRef.key | urlquery }}", "production");
    let pulled: serde_json::Value = reqwest::Client::new().get(url).bearer_auth(field("token: ")).send().await.unwrap().json().await.unwrap();
    assert_eq!(pulled["values"]["HOST"], "db.internal");

    // Through an outage: the last values fetched (kept encrypted with --fallback) start the
    // command, and only with the key they were kept with.
    let fallback = dir.path().join("production.fallback");
    let fb = fallback.to_str().unwrap();
    let key = [("ROLL_FALLBACK_KEY", "fallback-key-of-at-least-32-chars")];
    // An env file's references are kept too.
    std::fs::write(&env_file, "PORT=7000\nDB=roll://production/DATABASE_URL\n").unwrap();
    let ef = env_file.to_str().unwrap();
    let echo = ["run", "-p", "shop", "-e", "production", "--fallback", fb, "--env-file", ef, "--", "sh", "-c", "echo $HOST $DB $PORT"];
    let all = "db.internal postgres://app:s3cret@db.internal:5432/shop 7000";
    assert_eq!(ok(&api, &key, &echo, None).await.trim(), all);
    assert!(!std::fs::read_to_string(&fallback).unwrap().contains("s3cret"), "kept encrypted");
    let down = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://127.0.0.1:{}", l.local_addr().unwrap().port())
    };
    assert_eq!(ok(&down, &key, &echo, None).await.trim(), all);
    // A reference added since the last fetch can't start from it.
    std::fs::write(&env_file, "NEW=roll://production/PORT\n").unwrap();
    let added = roll(&down, &key, &echo, None).await;
    assert!(added.code != Some(0) && added.stderr.contains("roll://production/PORT isn't in the fallback"), "{}", added.stderr);
    assert_ne!(roll(&down, &[("ROLL_FALLBACK_KEY", "another-key-of-at-least-32-chars!")], &echo, None).await.code, Some(0));

    // `roll secrets setup` remembers the project and environment for a directory and the ones
    // under it, in the user's config: then `roll run` needs no flags there.
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("app/web")).unwrap();
    let (app, web) = (home.path().join("app"), home.path().join("app/web"));
    let cfg = home.path().join("config");
    let (app, web, cfg) = (app.to_str().unwrap(), web.to_str().unwrap(), cfg.to_str().unwrap());
    ok(&api, &[("XDG_CONFIG_HOME", cfg), ("ROLL_TEST_CWD", app)], &["secrets", "setup", "-p", "shop", "-e", "production"], None).await;
    let here = ok(&api, &[("XDG_CONFIG_HOME", cfg), ("ROLL_TEST_CWD", web)], &["run", "--no-mask", "--", "sh", "-c", "echo $HOST"], None).await;
    assert_eq!(here.trim(), "db.internal");
    let doctor = ok(&api, &[("XDG_CONFIG_HOME", cfg), ("ROLL_TEST_CWD", web)], &["secrets", "doctor"], None).await;
    assert!(doctor.contains("ok   using shop production:/ (all from your setup)") && !doctor.contains("FAIL"), "{doctor}");

    // A template's keys checked against the environment, by name only.
    let tpl = dir.path().join(".env.example");
    std::fs::write(&tpl, "# what the app reads\nHOST='an example\nINNER=of two lines'\nexport PORT=5432\nNEW_FLAG\n").unwrap();
    let checked = roll(&api, &[], &[&at[..], &["check", tpl.to_str().unwrap()]].concat(), None).await;
    assert!(checked.code != Some(0) && checked.stdout.contains("missing  NEW_FLAG") && !checked.stdout.contains("missing  HOST") && !checked.stdout.contains("INNER"), "{}{}", checked.stdout, checked.stderr);

    // A pre-commit scan finds a stored value in a file, and says where (never the value).
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("config.yml"), "name: shop\ndb:\n  host: db.internal\n").unwrap();
    let scanned = roll(&api, &[], &["secrets", "-p", "shop", "scan", repo.path().to_str().unwrap()], None).await;
    assert!(scanned.code != Some(0) && scanned.stdout.contains("config.yml:3  HOST (production)"), "{}{}", scanned.stdout, scanned.stderr);

    // A credential roll secrets doesn't hold: a pre-commit scan refuses it, `--store` moves it in
    // from the file and says what to write instead. (Built from pieces: push protection scans
    // this repo.)
    let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(repo.path()).status().unwrap().success());
    git(&["init", "-q"]);
    let aws = ["AKIA", "ROLLFIXTURE", "23456"].concat();
    std::fs::write(repo.path().join("deploy.ts"), format!("// deploys\nexport const awsKey = \"{aws}\";\n")).unwrap();
    git(&["add", "deploy.ts"]);
    let cwd = [("ROLL_TEST_CWD", repo.path().to_str().unwrap())];
    let refused = roll(&api, &cwd, &["secrets", "-p", "shop", "scan", "--staged"], None).await;
    assert!(refused.code != Some(0) && refused.stdout.contains("deploy.ts:2  an AWS access key, not in roll secrets: roll secrets scan --store AWS_KEY=deploy.ts:2") && !refused.stdout.contains(&aws), "{}{}", refused.stdout, refused.stderr);
    ok(&api, &cwd, &["secrets", "-p", "shop", "scan", "--staged", "--allow-unstored"], None).await;
    let stored = ok(&api, &cwd, &[&at[..], &["scan", "--store", "deploy.ts:2"]].concat(), None).await;
    assert!(stored.contains("as AWS_KEY in production:/") && stored.contains("Replace it with process.env.AWS_KEY") && !stored.contains(&aws), "{stored}");
    let again = roll(&api, &cwd, &["secrets", "-p", "shop", "scan", "--staged"], None).await;
    assert!(again.code != Some(0) && again.stdout.contains("deploy.ts:2  AWS_KEY (production)") && !again.stdout.contains("not in roll secrets"), "now it's the project's value: {}", again.stdout);

    // A config file filled from the environment: `\${…}` and shell syntax stay as written.
    let tpl = "url: http://${HOST}:${PORT}\nliteral: \\${HOST} ${HOME:-x} $PORT\n";
    let filled = ok(&api, &[], &[&at[..], &["render", "-"]].concat(), Some(tpl)).await;
    assert_eq!(filled, "url: http://db.internal:5432\nliteral: ${HOST} ${HOME:-x} $PORT\n");
    // References stand where they are; neither kind of value is read again as a template.
    let mixed = ok(&api, &[], &[&at[..], &["render", "-"]].concat(), Some("host: ${HOST}\nurl: \"roll://production/DATABASE_URL\"\n")).await;
    assert_eq!(mixed, "host: db.internal\nurl: \"postgres://app:s3cret@db.internal:5432/shop\"\n");
    let unset = roll(&api, &[], &[&at[..], &["render", "-"]].concat(), Some("${HOST} ${MISSING}")).await;
    assert!(unset.code != Some(0) && unset.stderr.contains("MISSING isn't set") && !unset.stdout.contains("db.internal"), "{}", unset.stderr);

    ok(&api, &[], &[&at[..], &["set", "BROKEN=${NOPE}"]].concat(), None).await;
    let refused = roll(&api, &[], &["run", "-p", "shop", "-e", "production", "--", "true"], None).await;
    assert_ne!(refused.code, Some(0));
    assert!(refused.stderr.contains("BROKEN: NOPE doesn't exist"), "{}", refused.stderr);

    // Straight from another manager: a Vault KV v2 secret, read with the user's own token.
    let vault = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let vault_addr = format!("http://{}", vault.local_addr().unwrap());
    let kv = axum::Router::new().route(
        "/v1/secret/data/shop",
        axum::routing::get(|h: axum::http::HeaderMap| async move {
            if h.get("x-vault-token").and_then(|t| t.to_str().ok()) != Some("hvs.test") {
                return (axum::http::StatusCode::FORBIDDEN, axum::Json(serde_json::json!({ "errors": ["permission denied"] })));
            }
            (axum::http::StatusCode::OK, axum::Json(serde_json::json!({ "data": { "data": { "FROM_VAULT": "v-1", "RETRIES": 3 } } })))
        }),
    ).route("/v1/secret/data/shop/stg", axum::routing::get(|| async { axum::Json(serde_json::json!({ "data": { "data": { "STAGED": "s-1" } } })) }));
    tokio::spawn(async move { axum::serve(vault, kv).await.unwrap() });
    let env = [("VAULT_ADDR", vault_addr.as_str()), ("VAULT_TOKEN", "hvs.test")];
    ok(&api, &env, &[&at[..], &["import", "--from", "vault", "--source", "secret/shop"]].concat(), None).await;
    let got = ok(&api, &[], &["run", "-p", "shop", "-e", "production", "--allow-unresolved", "--", "sh", "-c", "echo $FROM_VAULT $RETRIES"], None).await;
    assert_eq!(got.trim(), "v-1 3");
    // Checking the copy reads the source again and compares by fingerprint: names only, nothing
    // written, a failure while a key is missing or differs.
    let check = [&at[..], &["import", "--from", "vault", "--source", "secret/shop", "--check"]].concat();
    let matching = roll(&api, &env, &check, None).await;
    assert!(matching.code == Some(0) && matching.stdout.contains("+ HOST") && matching.stdout.contains("2 the same") && matching.stderr.contains("The copy is complete"), "{}{}", matching.stdout, matching.stderr);
    // A key roll can't compare (a reference here) isn't counted as the same: exit 2, named.
    ok(&api, &[], &[&at[..], &["set", "RETRIES=${HOST}"]].concat(), None).await;
    let unchecked = roll(&api, &env, &check, None).await;
    assert!(unchecked.code == Some(2) && unchecked.stdout.contains("? RETRIES") && unchecked.stderr.contains("1 key wasn't compared"), "{}{}", unchecked.stdout, unchecked.stderr);
    ok(&api, &[], &[&at[..], &["set", "FROM_VAULT=fake-changed"]].concat(), None).await;
    ok(&api, &[], &[&at[..], &["rm", "RETRIES"]].concat(), None).await;
    let drifted = roll(&api, &env, &check, None).await;
    let shown = format!("{}{}", drifted.stdout, drifted.stderr);
    assert!(drifted.code != Some(0) && drifted.stdout.contains("- RETRIES") && drifted.stdout.contains("~ FROM_VAULT") && !shown.contains("v-1") && !shown.contains("fake-changed"), "{shown}");
    let still = ok(&api, &[], &["run", "-p", "shop", "-e", "production", "--allow-unresolved", "--", "sh", "-c", "echo $FROM_VAULT ${RETRIES:-unset}"], None).await;
    assert_eq!(still.trim(), "fake-changed unset", "a check writes nothing");
    // Several environments at once: each source path into its environment.
    let mapped = ok(&api, &env, &["secrets", "-p", "shop", "import", "--from", "vault", "--source", "secret/shop", "--map", "stg=staging"], None).await;
    assert!(mapped.contains("stg → staging: 1 value"), "{mapped}");

    // A backup sealed to a key only this machine holds restores into another project.
    let keys = tempfile::tempdir().unwrap();
    let (key, file) = (keys.path().join("backup.key"), keys.path().join("shop.backup"));
    let (key, file) = (key.to_str().unwrap(), file.to_str().unwrap());
    let public = ok(&api, &[], &["secrets", "keygen", "--out", key], None).await;
    ok(&api, &[], &["secrets", "-p", "shop", "backup", "--to", public.trim(), "--out", file], None).await;
    let sealed = std::fs::read_to_string(file).unwrap();
    assert!(!sealed.contains("s3cret"), "sealed at rest");
    // Run again over it: the last good backup isn't replaced unless --force says so.
    let again = roll(&api, &[], &["secrets", "-p", "shop", "backup", "--to", public.trim(), "--out", file], None).await;
    assert!(again.code != Some(0) && again.stderr.contains("exists: pass --force") && std::fs::read_to_string(file).unwrap() == sealed, "{}", again.stderr);
    ok(&api, &[], &["secrets", "-p", "shop", "backup", "--to", public.trim(), "--out", file, "--force"], None).await;
    // Its key split 2 of 3 and the key file gone: two holders' shares recover it.
    let shares = ok(&api, &[], &["secrets", "key", "split", "--shares", "3", "--threshold", "2", "--file", key], None).await;
    let shares: Vec<&str> = shares.lines().collect();
    assert!(shares.len() == 3 && shares.iter().all(|s| s.starts_with("rlks_")), "{shares:?}");
    std::fs::remove_file(key).unwrap();
    let mixed = roll(&api, &[], &["secrets", "key", "combine"], Some(&format!("{}\n{}\n", shares[0], shares[0]))).await;
    assert!(mixed.code != Some(0) && mixed.stdout.is_empty() && mixed.stderr.contains("given twice"), "{}", mixed.stderr);
    ok(&api, &[], &["secrets", "key", "combine", "--out", key], Some(&format!("{}\n{}\n", shares[2], shares[0]))).await;
    // The drill, where the key is: nothing changed since, nothing written.
    let drill = ok(&api, &[], &["secrets", "-p", "shop", "backup", "verify", file, "--key", key], None).await;
    assert!(drill.contains("in the backup") && !drill.contains("missing here") && !drill.contains("changed since") && !drill.contains("s3cret"), "{drill}");
    projects.create("", "copy", "", None).unwrap();
    let dry = ok(&api, &[], &["secrets", "-p", "copy", "restore", file, "--key", key, "--dry-run"], None).await;
    assert!(dry.contains("Nothing was written"), "{dry}");
    ok(&api, &[], &["secrets", "-p", "copy", "restore", file, "--key", key], None).await;
    let restored = ok(&api, &[], &["run", "-p", "copy", "-e", "production", "--allow-unresolved", "--no-mask", "--", "sh", "-c", "echo $HOST $PASSWORD"], None).await;
    assert_eq!(restored.trim(), "db.internal s3cret");

    // Asking someone outside roll for a value: the page seals it to the request's own key, it
    // lands in the folder, and `roll secrets request` lists the request as answered.
    // With no dashboard address known, it prints the path on the dashboard.
    let path = ok(&api, &[("ROLL_WEB_URL", "")], &[&at[..], &["request", "VENDOR_TOKEN", "--note", "the example vendor's token"]].concat(), None).await.trim().to_string();
    let token = path.strip_prefix("/request/rlq_").map(|t| format!("rlq_{t}")).unwrap_or_else(|| panic!("{path}"));
    let http = reqwest::Client::new();
    let peek: serde_json::Value = serde_json::from_str(&http.get(format!("{api}/v1/secrets/value-requests/{token}")).send().await.unwrap().text().await.unwrap()).unwrap();
    let id = peek["id"].as_str().unwrap().to_string();
    let sealed = roll_secrets::crypto::seal_to(peek["public_key"].as_str().unwrap(), &roll_secrets::value_requests::answer_context(&id, "VENDOR_TOKEN"), b"fake-vendor-token").unwrap();
    let body = serde_json::json!({ "values": { "VENDOR_TOKEN": sealed } }).to_string();
    let answered = http.post(format!("{api}/v1/secrets/value-requests/{token}/answer")).header("content-type", "application/json").body(body).send().await.unwrap();
    assert_eq!(answered.status().as_u16(), 204);
    let got = ok(&api, &[], &["run", "-p", "shop", "-e", "production", "--allow-unresolved", "--no-mask", "--", "sh", "-c", "echo $VENDOR_TOKEN"], None).await;
    assert_eq!(got.trim(), "fake-vendor-token");
    let list = ok(&api, &[], &[&at[..], &["request"]].concat(), None).await;
    assert!(list.contains(&id) && list.contains("answered (change #") && !list.contains(&token), "{list}");
}

/// Answers each CLI's arguments with the file named after them (other characters `_`), from the
/// mode's folder or `all`, and logs its arguments: a value must never be among them.
const FAKE_CLI: &str = r#"#!/bin/sh
bin=$(basename "$0")
echo "$bin $*" >> "$FAKE_DIR/argv.log"
k=${bin}_$(printf '%s' "$*" | tr -c 'A-Za-z0-9' '_')
for d in "$FAKE_DIR/$FAKE_MODE" "$FAKE_DIR/all"; do
  if [ -f "$d/$k.err" ]; then cat "$d/$k.err" >&2; exit 1; fi
  if [ -f "$d/$k" ]; then cat "$d/$k"; exit 0; fi
done
echo "fake $bin: nothing recorded for: $*" >&2
exit 2
"#;

/// Records `bin args`' answer in `mode` (`all`, `fail`, `collide`); `Err` text is its stderr.
fn answer(dir: &std::path::Path, mode: &str, bin: &str, args: &str, out: Result<serde_json::Value, &str>) {
    let key: String = format!("{bin}_{args}").chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    std::fs::create_dir_all(dir.join(mode)).unwrap();
    match out {
        Ok(v) => std::fs::write(dir.join(mode).join(key), v.to_string()).unwrap(),
        Err(e) => std::fs::write(dir.join(mode).join(format!("{key}.err")), format!("{e}\n")).unwrap(),
    }
}

/// Moving in through other managers' own CLIs (fakes printing what their docs show): each
/// imports, stops on a secret it can't read, and stops on two secrets giving one key, and no
/// value is ever on a command line or in an error.
#[tokio::test]
async fn import_from_other_managers_through_their_clis() {
    use serde_json::json;
    let Server { api, .. } = start().await;
    let fake = tempfile::tempdir().unwrap();
    let (dir, bin) = (fake.path().join("answers"), fake.path().join("bin"));
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["op", "bws", "aws", "gcloud", "az", "akeyless"] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(bin.join(name), FAKE_CLI).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let a = |mode: &str, bin: &str, args: &str, out: Result<serde_json::Value, &str>| answer(&dir, mode, bin, args, out);

    // 1Password: `op item list`, then `op item get` per item.
    let item = |id: &str, title: &str, fields: serde_json::Value| json!({ "id": id, "title": title, "version": 1, "vault": { "id": "vlt0fake", "name": "Fake" }, "category": "LOGIN", "fields": fields });
    let listed = |id: &str, title: &str| json!({ "id": id, "title": title, "version": 1, "vault": { "id": "vlt0fake", "name": "Fake" }, "category": "LOGIN" });
    a("all", "op", "item list --vault Fake --format json", Ok(json!([listed("itm1", "Stripe"), listed("itm2", "Main DB")])));
    a("all", "op", "item get itm1 --vault Fake --format json --reveal", Ok(item("itm1", "Stripe", json!([
        { "id": "credential", "type": "CONCEALED", "label": "credential", "value": "fakevalue-op-1", "reference": "op://Fake/Stripe/credential" },
        { "id": "notesPlain", "type": "STRING", "purpose": "NOTES", "label": "notesPlain", "value": "fakevalue-note" }
    ]))));
    let db = item("itm2", "Main DB", json!([
        { "id": "username", "type": "STRING", "purpose": "USERNAME", "label": "username", "value": "fakevalue-op-2" },
        { "id": "password", "type": "CONCEALED", "purpose": "PASSWORD", "label": "password", "value": "fakevalue-op-3" },
        { "id": "abc", "section": { "id": "s1", "label": "Replica" }, "type": "STRING", "label": "port", "value": "6543" },
        { "id": "otp", "type": "OTP", "label": "one-time password", "value": "otpauth://totp/fakevalue-otp" }
    ]));
    a("all", "op", "item get itm2 --vault Fake --format json --reveal", Ok(db.clone()));
    a("all", "op", "item get Main DB --vault Fake --format json --reveal", Ok(db));
    a("fail", "op", "item get itm2 --vault Fake --format json --reveal", Err("[ERROR] 2026/11/18 12:00:00 You don't have permission to view this item"));
    a("collide", "op", "item list --vault Fake --format json", Ok(json!([listed("itm1", "Stripe"), listed("itm3", "stripe")])));
    a("collide", "op", "item get itm3 --vault Fake --format json --reveal", Ok(item("itm3", "stripe", json!([{ "id": "credential", "type": "CONCEALED", "label": "credential", "value": "fakevalue-op-4" }]))));

    // Bitwarden Secrets Manager: `bws secret list PROJECT_ID`.
    let bws = |id: &str, key: &str, value: &str| json!({ "object": "secret", "id": id, "organizationId": "00000000-0000-0000-0000-00000000f00d", "projectId": "00000000-0000-0000-0000-0000000000aa", "key": key, "value": value, "note": "", "creationDate": "2026-01-01T00:00:00Z", "revisionDate": "2026-01-01T00:00:00Z" });
    let project = "00000000-0000-0000-0000-0000000000aa";
    let b1 = bws("00000000-0000-0000-0000-000000000001", "FAKE_API_KEY", "fakevalue-bws-1");
    let b2 = bws("00000000-0000-0000-0000-000000000002", "FAKE_TOKEN", "fakevalue-bws-2");
    a("all", "bws", &format!("secret list {project} --output json"), Ok(json!([b1, b2])));
    a("fail", "bws", &format!("secret list {project} --output json"), Err("Error: \n   0: Received error message from server: [401 Unauthorized]"));
    a("collide", "bws", &format!("secret list {project} --output json"), Ok(json!([b1, b2, bws("00000000-0000-0000-0000-000000000003", "FAKE_TOKEN", "fakevalue-bws-3")])));

    // Parameter Store: one `aws ssm get-parameters-by-path` (the CLI pages itself).
    let ssm_args = "ssm get-parameters-by-path --path /fake/shop --recursive --with-decryption --max-items 501 --output json";
    let p = |name: &str, kind: &str, value: &str| json!({ "Name": name, "Type": kind, "Value": value, "Version": 1, "LastModifiedDate": "2026-01-01T00:00:00Z", "ARN": format!("arn:aws:ssm:us-east-1:000000000000:parameter{name}"), "DataType": "text" });
    let params = vec![p("/fake/shop/API_URL", "String", "https://fakevalue.example"), p("/fake/shop/db/password", "SecureString", "fakevalue-ssm-1"), p("/fake/shop/db/db-user", "String", "fakevalue-ssm-2")];
    a("all", "aws", ssm_args, Ok(json!({ "Parameters": params })));
    a("fail", "aws", ssm_args, Err("An error occurred (AccessDeniedException) when calling the GetParametersByPath operation: The ciphertext refers to a customer master key that does not exist"));
    let mut more = params.clone();
    more.push(p("/fake/shop/api-url", "String", "fakevalue-ssm-3"));
    a("collide", "aws", ssm_args, Ok(json!({ "Parameters": more })));

    // Google Secret Manager: `gcloud secrets list`, then the latest version of each.
    use base64::Engine;
    let gsm = |id: &str| json!({ "name": format!("projects/123456789/secrets/{id}"), "createTime": "2026-01-01T00:00:00Z", "replication": { "automatic": {} }, "etag": "\"fake\"" });
    let version = |id: &str, value: &str| json!({ "name": format!("projects/123456789/secrets/{id}/versions/1"), "payload": { "data": base64::engine::general_purpose::STANDARD.encode(value), "dataCrc32c": "1" } });
    let access = |id: &str| format!("secrets versions access latest --secret {id} --project fake-project --format json");
    a("all", "gcloud", "secrets list --project fake-project --format json", Ok(json!([gsm("fake-db-url"), gsm("fake-api-key"), gsm("fake-empty"), gsm("other-thing")])));
    a("all", "gcloud", &access("fake-db-url"), Ok(version("fake-db-url", "fakevalue-gcp-1")));
    a("all", "gcloud", &access("fake-api-key"), Ok(version("fake-api-key", "fakevalue-gcp-2")));
    a("all", "gcloud", &access("fake-empty"), Err("ERROR: (gcloud.secrets.versions.access) NOT_FOUND: Secret Version [projects/123456789/secrets/fake-empty/versions/latest] not found or has no versions."));
    a("fail", "gcloud", &access("fake-api-key"), Err("ERROR: (gcloud.secrets.versions.access) PERMISSION_DENIED: Permission 'secretmanager.versions.access' denied for resource 'projects/fake-project/secrets/fake-api-key/versions/latest'"));
    a("collide", "gcloud", "secrets list --project fake-project --format json", Ok(json!([gsm("fake-db-url"), gsm("fake-DB_URL")])));
    a("collide", "gcloud", &access("fake-DB_URL"), Ok(version("fake-DB_URL", "fakevalue-gcp-3")));

    // Azure Key Vault: `az keyvault secret list`, then `show` per enabled secret. Its names are
    // letters, digits and `-`, case-insensitive: two can't give one key.
    let akv = |name: &str, enabled: bool| json!({ "attributes": { "enabled": enabled, "recoveryLevel": "Recoverable+Purgeable" }, "contentType": null, "id": format!("https://fake-vault.vault.azure.net/secrets/{name}"), "managed": null, "name": name, "tags": {} });
    let shown = |name: &str, value: &str| json!({ "attributes": { "enabled": true }, "contentType": null, "id": format!("https://fake-vault.vault.azure.net/secrets/{name}/0123456789abcdef"), "kid": null, "managed": null, "name": name, "tags": {}, "value": value });
    let show = |name: &str| format!("keyvault secret show --vault-name fake-vault --name {name} --output json");
    a("all", "az", "keyvault secret list --vault-name fake-vault --output json", Ok(json!([akv("db-url", true), akv("api-key", true), akv("old-key", false)])));
    a("all", "az", &show("db-url"), Ok(shown("db-url", "fakevalue-az-1")));
    a("all", "az", &show("api-key"), Ok(shown("api-key", "fakevalue-az-2")));
    a("fail", "az", &show("api-key"), Err("ERROR: (Forbidden) The user, group or application 'appid=00000000-0000-0000-0000-000000000000' does not have secrets get permission on key vault 'fake-vault'."));

    // Akeyless: `akeyless list-items`, then `get-secret-value` per static secret.
    let ak = |name: &str| json!({ "item_name": name, "item_id": 1, "item_type": "STATIC_SECRET", "item_sub_type": "generic", "item_tags": [] });
    let list_args = "list-items --path /fake/shop --type static-secret --json";
    let get = |name: &str| format!("get-secret-value --name {name} --json");
    a("all", "akeyless", list_args, Ok(json!({ "items": [ak("/fake/shop/api-key"), ak("/fake/shop/db/url")], "folders": ["/fake/shop/db"], "next_page": "" })));
    a("all", "akeyless", &get("/fake/shop/api-key"), Ok(json!({ "/fake/shop/api-key": "fakevalue-akl-1" })));
    a("all", "akeyless", &get("/fake/shop/db/url"), Ok(json!({ "/fake/shop/db/url": "fakevalue-akl-2" })));
    a("fail", "akeyless", &get("/fake/shop/db/url"), Err("Error: failed to get secret value: 403 Forbidden: access denied"));
    a("collide", "akeyless", list_args, Ok(json!({ "items": [ak("/fake/shop/api-key"), ak("/fake/shop/API_KEY")], "folders": [], "next_page": "" })));
    a("collide", "akeyless", &get("/fake/shop/API_KEY"), Ok(json!({ "/fake/shop/API_KEY": "fakevalue-akl-3" })));

    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let fake_dir = dir.to_str().unwrap().to_string();
    let import = |env_name: &'static str, at: &'static str, from: &'static str, source: &'static str, extra: &'static [&'static str]| {
        [&["secrets", "-p", "shop", "-e", env_name, "--path", at, "import", "--from", from, "--source", source][..], extra].concat()
    };
    let run = |at: &'static str, echo: &'static str| ["run", "-p", "shop", "-e", "production", "--path", at, "--no-mask", "--", "sh", "-c", echo];
    let call = async |mode: &str, args: &[&str]| roll(&api, &[("PATH", path.as_str()), ("FAKE_DIR", fake_dir.as_str()), ("FAKE_MODE", mode)], args, None).await;
    let done = async |mode: &str, args: &[&str]| {
        let o = call(mode, args).await;
        assert_eq!(o.code, Some(0), "roll {args:?}: {}\n{}", o.stderr, o.stdout);
        assert!(!o.stdout.contains("fakevalue") && !o.stderr.contains("fakevalue"), "a value printed: {}{}", o.stdout, o.stderr);
        o
    };
    // A failure or a collision stops it before anything is written (into staging, which stays
    // empty), naming what stopped it and never a value.
    let stops = async |mode: &str, args: &[&str], why: &str| {
        let o = call(mode, args).await;
        assert!(o.code != Some(0) && o.stderr.contains(why), "roll {args:?} should stop with {why:?}: {}\n{}", o.stderr, o.stdout);
        assert!(!o.stdout.contains("fakevalue") && !o.stderr.contains("fakevalue"), "a value printed: {}{}", o.stdout, o.stderr);
    };

    // 1Password: a dry run first (names only), then the vault; one item's fields by its name.
    let dry = done("all", &import("production", "/op", "1password", "Fake", &["--dry-run"])).await.stdout;
    assert!(dry.contains("STRIPE_CREDENTIAL") && dry.contains("MAIN_DB_REPLICA_PORT") && !dry.contains("NOTES") && !dry.contains("ONE_TIME") && dry.contains("Dry run: nothing imported (4 keys in 1 change)."), "{dry}");
    let one = done("all", &import("production", "/op", "1password", "Fake/Main DB", &["--dry-run"])).await.stdout;
    assert!(one.contains("  PASSWORD\n") && one.contains("  REPLICA_PORT\n") && one.contains("  USERNAME\n"), "{one}");
    done("all", &import("production", "/op", "1password", "Fake", &[])).await;
    assert_eq!(ok(&api, &[], &run("/op", "echo $STRIPE_CREDENTIAL $MAIN_DB_USERNAME $MAIN_DB_PASSWORD $MAIN_DB_REPLICA_PORT"), None).await.trim(), "fakevalue-op-1 fakevalue-op-2 fakevalue-op-3 6543");
    stops("fail", &import("staging", "/op", "1password", "Fake", &[]), "1password Fake/Main DB").await;
    stops("collide", &import("staging", "/op", "1password", "Fake", &[]), "op://Fake/Stripe/credential and op://Fake/stripe/credential both give STRIPE_CREDENTIAL").await;

    done("all", &import("production", "/bws", "bitwarden", project, &[])).await;
    assert_eq!(ok(&api, &[], &run("/bws", "echo $FAKE_API_KEY $FAKE_TOKEN"), None).await.trim(), "fakevalue-bws-1 fakevalue-bws-2");
    stops("fail", &import("staging", "/bws", "bitwarden", project, &[]), "401 Unauthorized").await;
    stops("collide", &import("staging", "/bws", "bitwarden", project, &[]), "bitwarden secret 00000000-0000-0000-0000-000000000002 and bitwarden secret 00000000-0000-0000-0000-000000000003 both give FAKE_TOKEN").await;

    // Parameter Store: the path's tree into folders, one change each; SecureStrings sensitive.
    let dry = done("all", &import("production", "/ssm", "aws-parameter-store", "/fake/shop", &["--sensitive", "--dry-run"])).await.stdout;
    assert!(dry.contains("/ssm/db: 2 keys\n  DB_USER\n  PASSWORD  (sensitive)\n"), "{dry}");
    let out = done("all", &import("production", "/ssm", "aws-parameter-store", "/fake/shop", &["--sensitive"])).await.stdout;
    assert!(out.contains("/ssm: 1 value") && out.contains("/ssm/db: 2 values"), "{out}");
    assert_eq!(ok(&api, &[], &run("/ssm", "echo $API_URL"), None).await.trim(), "https://fakevalue.example");
    assert_eq!(ok(&api, &[], &run("/ssm/db", "echo $DB_USER"), None).await.trim(), "fakevalue-ssm-2");
    let sensitive = done("all", &run("/ssm/db", "echo ${PASSWORD:-withheld}")).await;
    assert!(sensitive.stdout.trim() == "withheld" && sensitive.stderr.contains("left out PASSWORD (sensitive"), "{}{}", sensitive.stdout, sensitive.stderr);
    stops("fail", &import("staging", "/ssm", "aws-parameter-store", "/fake/shop", &[]), "AccessDeniedException").await;
    stops("collide", &import("staging", "/ssm", "aws-parameter-store", "/fake/shop", &[]), "/fake/shop/API_URL and /fake/shop/api-url both give API_URL").await;

    // Google: the prefix's secrets, a secret with no version left out (named), others alone.
    let o = done("all", &import("production", "/gcp", "gcp", "fake-project/fake-", &[])).await;
    assert!(o.stderr.contains("gcp fake-project/fake-empty: no version, left out"), "{}", o.stderr);
    assert_eq!(ok(&api, &[], &run("/gcp", "echo $DB_URL $API_KEY ${EMPTY:-none} ${OTHER_THING:-none}"), None).await.trim(), "fakevalue-gcp-1 fakevalue-gcp-2 none none");
    stops("fail", &import("staging", "/gcp", "gcp", "fake-project/fake-", &[]), "PERMISSION_DENIED").await;
    stops("collide", &import("staging", "/gcp", "gcp", "fake-project/fake-", &[]), "gcp fake-project/fake-db-url and gcp fake-project/fake-DB_URL both give DB_URL").await;

    let o = done("all", &import("production", "/az", "azure", "fake-vault", &[])).await;
    assert!(o.stderr.contains("azure fake-vault/old-key: disabled, left out"), "{}", o.stderr);
    assert_eq!(ok(&api, &[], &run("/az", "echo $DB_URL $API_KEY ${OLD_KEY:-none}"), None).await.trim(), "fakevalue-az-1 fakevalue-az-2 none");
    stops("fail", &import("staging", "/az", "azure", "fake-vault", &[]), "does not have secrets get permission").await;

    done("all", &import("production", "/akl", "akeyless", "/fake/shop", &[])).await;
    assert_eq!(ok(&api, &[], &run("/akl", "echo $API_KEY"), None).await.trim(), "fakevalue-akl-1");
    assert_eq!(ok(&api, &[], &run("/akl/db", "echo $URL"), None).await.trim(), "fakevalue-akl-2");
    stops("fail", &import("staging", "/akl", "akeyless", "/fake/shop", &[]), "akeyless /fake/shop/db/url").await;
    stops("collide", &import("staging", "/akl", "akeyless", "/fake/shop", &[]), "akeyless /fake/shop/api-key and akeyless /fake/shop/API_KEY both give API_KEY").await;

    for at in ["/op", "/bws", "/ssm", "/gcp", "/az", "/akl"] {
        let staged = call("all", &["secrets", "-p", "shop", "-e", "staging", "--path", at, "ls"]).await;
        assert!(!["STRIPE_CREDENTIAL", "MAIN_DB", "FAKE_", "API_URL", "DB_URL", "API_KEY"].iter().any(|k| staged.stdout.contains(k)), "a stopped import wrote into {at}: {}", staged.stdout);
    }
    let argv = std::fs::read_to_string(dir.join("argv.log")).unwrap();
    assert!(argv.contains("gcloud secrets versions access latest --secret fake-db-url") && !argv.contains("fakevalue"), "{argv}");
}

/// A sealed start's ceremony: `key split` names the split rolld starts sealed with, and `unseal`
/// gives a sealed node one share at a time (read from stdin, printed nowhere) until it unseals.
#[tokio::test(flavor = "multi_thread")]
async fn roll_secrets_unseal_gives_a_sealed_node_its_shares() {
    const KEY: &str = "fake-deployment-key-for-the-cli-test-000";
    let split = roll("http://127.0.0.1:9", &[], &["secrets", "key", "split", "--shares", "3", "--threshold", "2"], Some(KEY)).await;
    assert_eq!(split.code, Some(0), "{}", split.stderr);
    let shares: Vec<&str> = split.stdout.lines().collect();
    let named = split.stderr.split("ROLL_SECRET_KEY_SEALED=").nth(1).and_then(|s| s.split_whitespace().next()).unwrap_or_else(|| panic!("{}", split.stderr));
    let sealed = roll_secrets::unseal::Sealed::parse(named).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
    let (unsealer, unsealed) = roll_secrets::unseal::Unsealer::new(sealed, db).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let node = roll_secrets::unseal::sealed_router(unsealer).into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, node).await.unwrap() });

    assert!(ok(&api, &[], &["secrets", "unseal", "--status"], None).await.contains("sealed, 0 of 2 shares"));
    let one = roll(&api, &[], &["secrets", "unseal"], Some(&format!("{}\n", shares[2]))).await;
    assert!(one.code == Some(0) && one.stdout.contains("sealed, 1 of 2 shares"), "{}{}", one.stdout, one.stderr);
    assert!(!format!("{}{}", one.stdout, one.stderr).contains("rlks_"), "a share was printed");
    let done = ok(&api, &[], &["secrets", "unseal", "--node", &api], Some(&format!("{}\n", shares[0]))).await;
    assert_eq!(done.trim(), format!("{api}: unsealed"));
    assert_eq!(unsealed.await.unwrap().as_str(), KEY);
}

#[tokio::test]
async fn an_exported_audit_log_verifies_offline_with_saved_keys_for_its_own_project_and_an_edit_fails_it() {
    let Server { api, secrets, projects, _dir, .. } = start().await;
    let shop = projects.list(roll_workspace::Scope::All).unwrap().into_iter().find(|p| p.name == "shop").unwrap().id;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    ok(&api, &[], &[&at[..], &["set", "HOST=db.internal", "PORT=5432"]].concat(), None).await;
    let s = secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep_audit_chain(i64::MAX / 2).unwrap()).await.unwrap();
    ok(&api, &[], &[&at[..], &["set", "PORT=6543"]].concat(), None).await;
    let export = ok(&api, &[], &["secrets", "-p", "shop", "audit", "--format", "jsonl", "--limit", "10000"], None).await;
    let files = tempfile::tempdir().unwrap();
    let (log, keys) = (files.path().join("audit.jsonl"), files.path().join("jwks.json"));
    std::fs::write(&keys, secrets.audit_jwks().unwrap().to_string()).unwrap();
    std::fs::write(&log, &export).unwrap();
    // Nothing but the file, the keys and the project's id: the API isn't there.
    let offline = "http://127.0.0.1:9";
    let verify = ["secrets", "-p", shop.as_str(), "audit", "verify", "--file", log.to_str().unwrap(), "--jwks", keys.to_str().unwrap(), "--allow-unsigned-tail"];
    // The row after the last digest is chained but unsigned: named, and a failure unless allowed.
    let o = roll(offline, &[], &verify[..9], None).await;
    assert!(o.code != Some(0) && o.stdout.contains("signed through #") && o.stderr.contains("aren't signed by a digest yet"), "{}{}", o.stdout, o.stderr);
    let out = ok(offline, &[], &verify, None).await;
    assert!(out.contains("signed through #") && out.contains("aren't signed by a digest yet"), "{out}");
    // Keys fetched from the server being checked would vouch for themselves: saved ones only.
    let o = roll(offline, &[], &verify[..7], None).await;
    assert!(o.code != Some(0) && o.stderr.contains("--jwks"), "{}", o.stderr);
    // Another project's log isn't this one's, however well it verifies.
    let mut other = verify;
    other[2] = "prj_someoneelse";
    let o = roll(offline, &[], &other, None).await;
    assert!(o.code != Some(0) && o.stderr.contains("not prj_someoneelse's"), "{}", o.stderr);
    std::fs::write(&log, export.replacen("\"summary\":\"", "\"summary\":\"not ", 1)).unwrap();
    let o = roll(offline, &[], &verify, None).await;
    assert!(o.code != Some(0) && o.stderr.contains("edited"), "{}{}", o.stdout, o.stderr);
}

/// A read region's reveals merged at the home (docs/secrets/multi-region.md, 4.5): v3 rows naming
/// the region, numbered among the home's own v1 rows on the project's one chain. Its export verifies
/// offline with saved keys, and a row moved to another region fails it.
#[tokio::test]
async fn an_export_with_a_read_regions_rows_verifies_offline_and_a_moved_row_fails_it() {
    let Server { api, secrets, projects, _dir, .. } = start().await;
    let shop = projects.list(roll_workspace::Scope::All).unwrap().into_iter().find(|p| p.name == "shop").unwrap().id;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    ok(&api, &[], &[&at[..], &["set", "HOST=db.internal"]].concat(), None).await;
    // A node in us-west-2 spools a reveal's row as roll secrets does there (its replica takes no
    // row), sealed with the deployment key's spool key; the home merges it.
    let store: Arc<dyn roll_region::spool::Store> = Arc::new(roll_region::spool::Dir::new(_dir.path().join("spool")).unwrap());
    let keys = roll_region::spool::SpoolKeys::derive(&roll_keyring::DeploymentKeys::new("k".repeat(32).into(), None, None).unwrap());
    let node = roll_region::spool::Writer::start(store.clone(), keys.clone(), roll_secrets::region::SPOOL_PRODUCT, "us-west-2", "node-1").unwrap();
    let read_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 - 1_000;
    let row = serde_json::json!({ "kind": "audit", "project": shop, "entry": { "id": 0, "at": read_at, "actor": "operator", "action": "secrets.reveal", "environment": "production", "path": "/", "keys": ["HOST"], "summary": "revealed HOST", "ip": "198.51.100.7" } });
    node.submit_wait(row, std::time::Duration::from_secs(10)).unwrap();
    let reader = roll_region::spool::Reader { store, keys, product: roll_secrets::region::SPOOL_PRODUCT.into(), region: "us-west-2".into() };
    let s = secrets.clone();
    assert_eq!(tokio::task::spawn_blocking(move || s.merge_spool(&reader).unwrap()).await.unwrap().rows, 1);
    ok(&api, &[], &[&at[..], &["set", "PORT=5432"]].concat(), None).await;
    let s = secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep_audit_chain(i64::MAX / 2).unwrap()).await.unwrap();
    let export = ok(&api, &[], &["secrets", "-p", "shop", "audit", "--format", "jsonl", "--limit", "10000"], None).await;
    assert!(export.contains(r#""region":"us-west-2""#), "{export}");
    let files = tempfile::tempdir().unwrap();
    let (log, jwks) = (files.path().join("audit.jsonl"), files.path().join("jwks.json"));
    std::fs::write(&jwks, secrets.audit_jwks().unwrap().to_string()).unwrap();
    std::fs::write(&log, &export).unwrap();
    let offline = "http://127.0.0.1:9";
    let verify = ["secrets", "-p", shop.as_str(), "audit", "verify", "--file", log.to_str().unwrap(), "--jwks", jwks.to_str().unwrap(), "--allow-unsigned-tail"];
    let out = ok(offline, &[], &verify, None).await;
    assert!(out.contains("signed through #"), "{out}");
    std::fs::write(&log, export.replacen(r#""region":"us-west-2""#, r#""region":"eu-west-1""#, 1)).unwrap();
    let o = roll(offline, &[], &verify, None).await;
    assert!(o.code != Some(0) && o.stderr.contains("edited"), "{}{}", o.stdout, o.stderr);
}

/// `roll run --watch`: a write restarts the command with the new value, read through a delta
/// (docs/secrets.md, "Delta reads": audited as returning only the key that changed), a poll that
/// fails waits its interval and keeps the command running (never spins), and SIGTERM to roll
/// reaches the command, roll exiting as it did.
#[cfg(unix)]
#[tokio::test]
async fn roll_run_watch_restarts_on_a_write_waits_out_failures_and_passes_sigterm_on() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    let s = start().await;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=one", "KEPT=same"]].concat(), None).await;
    let seen_at = s._dir.path().join("seen");
    let seen = || std::fs::read_to_string(&seen_at).unwrap_or_default();
    let wait_for = |want: &'static str| {
        let seen = &seen;
        async move {
            let started = std::time::Instant::now();
            while seen() != want {
                assert!(started.elapsed() < Duration::from_secs(20), "waited for {want:?}, the command wrote {:?}", seen());
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    // Each start writes its value; SIGTERM writes `term` and exits 7.
    let script = r#"trap 'echo term >> "$SEEN"; exit 7' TERM; echo "$GREETING $KEPT" >> "$SEEN"; while :; do sleep 0.05; done"#;
    // Every poll fails from the start: the first read (values, not the digest) still starts it.
    s.polls.failing.store(true, Ordering::SeqCst);
    let mut roll = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
        .args(["run", "-p", "shop", "-e", "production", "--watch", "--interval", "1", "--no-mask", "--", "sh", "-c", script])
        .env("ROLL_API_URL", &s.api)
        .env("SEEN", &seen_at)
        .env_remove("ROLL_TOKEN")
        .env_remove("ROLL_PROJECT")
        .env_remove("ROLL_ENV")
        .env_remove("ROLL_ADMIN_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    wait_for("one same\n").await;
    let before = s.polls.asked.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let polls = s.polls.asked.load(Ordering::SeqCst) - before;
    assert!((1..=4).contains(&polls), "{polls} failing polls in 1.5 s at a 1 s interval");
    assert_eq!(seen(), "one same\n", "a failing poll keeps the running command");

    s.polls.failing.store(false, Ordering::SeqCst);
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=two"]].concat(), None).await;
    wait_for("one same\nterm\ntwo same\n").await;
    let project = s.projects.list(roll_workspace::Scope::All).unwrap().into_iter().find(|p| p.name == "shop").unwrap().id;
    let filter = roll_secrets::AuditFilter { action: Some("secrets.export".into()), ..Default::default() };
    let reads = s.secrets.audit(&project, filter, &roll_secrets::Caller::operator()).unwrap();
    assert_eq!(reads[0].keys, ["GREETING"], "{}", reads[0].summary);

    // SAFETY: kill(2) on the roll process this test started.
    unsafe { libc::kill(roll.id().unwrap() as libc::pid_t, libc::SIGTERM) };
    let status = tokio::time::timeout(Duration::from_secs(10), roll.wait()).await.expect("roll exits with its command").unwrap();
    assert_eq!(status.code(), Some(7));
    assert_eq!(seen(), "one same\nterm\ntwo same\nterm\n");
}

/// `roll run --watch` (the 63rd review): a change whose read fails is read again, backing off, until
/// it arrives; a restart stops the command's whole process group (a server behind `sh -c` too);
/// and once roll's token is refused (revoked), the command is stopped and roll exits non-zero.
#[cfg(unix)]
#[tokio::test]
async fn roll_run_watch_retries_a_failed_read_stops_the_whole_group_and_ends_on_a_revoked_token() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    let s = start().await;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=one"]].concat(), None).await;
    let token = ok(&s.api, &[], &["secrets", "-p", "shop", "tokens", "create", "watch", "--for-env", "production"], None).await.trim().to_string();
    let (seen_at, pids_at) = (s._dir.path().join("seen"), s._dir.path().join("pids"));
    let seen = || std::fs::read_to_string(&seen_at).unwrap_or_default();
    let pids = || std::fs::read_to_string(&pids_at).unwrap_or_default().lines().filter_map(|l| l.trim().parse::<libc::pid_t>().ok()).collect::<Vec<_>>();
    // SAFETY: signal 0 only asks whether the process is there.
    let alive = |pid: libc::pid_t| unsafe { libc::kill(pid, 0) } == 0;
    async fn until(what: &str, done: impl Fn() -> bool) {
        let started = std::time::Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(20), "waited for {what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    // The server is a grandchild: `sh` waits on it, as `npm` or a Procfile runner would.
    let script = r#"echo "$GREETING" >> "$SEEN"; sleep 600 & echo $! >> "$PIDS"; wait"#;
    let roll = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
        .args(["run", "-e", "production", "--watch", "--interval", "1", "--no-mask", "--", "sh", "-c", script])
        .env("ROLL_API_URL", &s.api)
        .env("ROLL_TOKEN", &token)
        .env("SEEN", &seen_at)
        .env("PIDS", &pids_at)
        .env_remove("ROLL_PROJECT")
        .env_remove("ROLL_ENV")
        .env_remove("ROLL_ADMIN_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    until("the first start", || seen() == "one\n" && pids().len() == 1).await;

    // The change's first two reads fail: it's read again until it arrives.
    s.polls.token_reads_failing.store(2, Ordering::SeqCst);
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=two"]].concat(), None).await;
    until("the change after two failed reads", || seen() == "one\ntwo\n" && pids().len() == 2).await;
    assert_eq!(s.polls.token_reads_failing.load(Ordering::SeqCst), 0);
    let first = pids()[0];
    until("the first server gone with its shell", || !alive(first)).await;

    // Revoked: the next read is refused, the command's group is stopped, and roll exits non-zero.
    assert!(s.tokens.lock().unwrap().remove(&token).is_some());
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=three"]].concat(), None).await;
    let out = tokio::time::timeout(Duration::from_secs(40), roll.wait_with_output()).await.expect("roll exits once its token is refused").unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code().is_some_and(|c| c != 0) && stderr.contains("roll's token was refused (401"), "{:?} {stderr}", out.status);
    let second = pids()[1];
    until("the second server stopped", || !alive(second)).await;
    assert_eq!(seen(), "one\ntwo\n");
}

/// A token reaches what it's told to, for 90 days: no environment named is refused (or the
/// directory's own, never a protected one), and forever or everywhere are asked for. `setup` makes
/// a project that isn't there yet when asked to.
#[tokio::test]
async fn tokens_default_to_one_environment_and_90_days_and_setup_creates_its_project() {
    let Server { api, projects, .. } = start().await;
    ok(&api, &[], &["secrets", "-p", "shop", "-e", "production", "set", "HOST=db.internal"], None).await;
    ok(&api, &[], &["secrets", "-p", "shop", "envs", "protect", "production", "--approvals", "1"], None).await;
    let home = tempfile::tempdir().unwrap();
    let cfg = home.path().join("config");
    let cfg = cfg.to_str().unwrap();
    let here = [("XDG_CONFIG_HOME", cfg), ("ROLL_TEST_CWD", home.path().to_str().unwrap())];
    let create = |extra: &'static [&'static str]| [&["--json", "secrets", "tokens", "create", "ci"][..], extra].concat();

    let unnamed = roll(&api, &here, &["secrets", "-p", "shop", "tokens", "create", "ci"], None).await;
    assert!(unnamed.code != Some(0) && unnamed.stderr.contains("--for-env ENV"), "{}", unnamed.stderr);

    // The directory's environment, for 90 days.
    ok(&api, &here, &["secrets", "setup", "-p", "shop", "-e", "staging"], None).await;
    let made: serde_json::Value = serde_json::from_str(&ok(&api, &here, &create(&[]), None).await).unwrap();
    assert_eq!(made["grant"]["rules"][0]["environments"], serde_json::json!(["staging"]));
    let days = (made["grant"]["expires_at"].as_i64().unwrap() - chrono::Utc::now().timestamp_millis()) as f64 / 86_400_000.0;
    assert!((89.9..=90.0).contains(&days), "{days} days");
    let forever = roll(&api, &here, &create(&["--for-env", "staging", "--no-expiry"]), None).await;
    let forever_grant: serde_json::Value = serde_json::from_str(&forever.stdout).unwrap();
    assert!(forever_grant["grant"]["expires_at"].is_null() && forever.stderr.contains("warning: it never expires"), "{}", forever.stderr);
    let everywhere: serde_json::Value = serde_json::from_str(&ok(&api, &here, &create(&["--all-environments"]), None).await).unwrap();
    assert!(everywhere["grant"]["rules"][0].get("environments").is_none());

    // A protected environment only by name.
    ok(&api, &here, &["secrets", "setup", "-p", "shop", "-e", "production"], None).await;
    let guessed = roll(&api, &here, &create(&[]), None).await;
    assert!(guessed.code != Some(0) && guessed.stderr.contains("--for-env production"), "{}", guessed.stderr);
    let named: serde_json::Value = serde_json::from_str(&ok(&api, &here, &create(&["--for-env", "production"]), None).await).unwrap();
    assert_eq!(named["grant"]["rules"][0]["environments"], serde_json::json!(["production"]));

    // A project that isn't there: refused in a script unless --create, which makes it.
    let missing = roll(&api, &here, &["secrets", "setup", "-p", "web", "-e", "development"], None).await;
    assert!(missing.code != Some(0) && missing.stderr.contains("--create"), "{}", missing.stderr);
    ok(&api, &here, &["secrets", "setup", "-p", "web", "-e", "development", "--create"], None).await;
    assert!(projects.list(roll_workspace::Scope::All).unwrap().iter().any(|p| p.name == "web"));
    ok(&api, &here, &["secrets", "set", "PORT=3000"], None).await;
}

/// A repo's roll.toml suggests where its secrets are, and the person approves it (direnv's
/// `allow`): unapproved or changed it's ignored with a hint, flags beat it, and it never chooses a
/// protected environment.
#[tokio::test]
async fn a_repos_roll_toml_suggests_where_its_secrets_are_and_the_person_approves_it() {
    let Server { api, .. } = start().await;
    for (env, value) in [("development", "dev"), ("staging", "stg"), ("production", "prod")] {
        ok(&api, &[], &["secrets", "-p", "shop", "-e", env, "set", &format!("WHERE={value}")], None).await;
    }
    ok(&api, &[], &["secrets", "-p", "shop", "envs", "protect", "production", "--approvals", "1"], None).await;

    let home = tempfile::tempdir().unwrap();
    let (repo, web, cfg) = (home.path().join("repo"), home.path().join("repo/web"), home.path().join("config"));
    std::fs::create_dir_all(&web).unwrap();
    let toml = |secrets: &str| std::fs::write(repo.join("roll.toml"), format!("[queue]\nbatch_size = 2\n\n[secrets]\nunstored_credentials = \"warn\"\n{secrets}")).unwrap();
    let e = [("XDG_CONFIG_HOME", cfg.to_str().unwrap()), ("ROLL_TEST_CWD", web.to_str().unwrap())];
    let echo = ["run", "--no-mask", "--", "sh", "-c", "echo $WHERE"];

    // Unapproved: nothing from it is used (so no project here), and roll says how to approve it.
    // A key a repo never holds is named and left out.
    toml("project = \"shop\"\nenvironment = \"staging\"\napi_url = \"https://elsewhere.example\"\n");
    let o = roll(&api, &e, &echo, None).await;
    assert!(o.code != Some(0) && o.stderr.contains("suggests project shop, environment staging, but it isn't used until you approve it: roll secrets setup"), "{}", o.stderr);
    assert!(o.stderr.contains("api_url: a repo never holds an API URL, a token or a value; ignored"), "{}", o.stderr);
    // Outside a terminal, setup asks for --approve rather than prompting.
    let o = roll(&api, &e, &["secrets", "setup"], None).await;
    assert!(o.code != Some(0) && o.stderr.contains("roll secrets setup --approve"), "{}", o.stderr);

    // Approved, it's used; flags beat it.
    assert!(ok(&api, &e, &["secrets", "setup", "--approve"], None).await.contains("Approved"));
    assert_eq!(ok(&api, &e, &echo, None).await.trim(), "stg");
    assert_eq!(ok(&api, &e, &["run", "-e", "development", "--no-mask", "--", "sh", "-c", "echo $WHERE"], None).await.trim(), "dev");

    // A changed table asks again.
    toml("project = \"shop\"\nenvironment = \"development\"\n");
    let o = roll(&api, &e, &echo, None).await;
    assert!(o.code != Some(0) && o.stderr.contains("changed since you approved it (it was: project shop, environment staging"), "{}", o.stderr);
    ok(&api, &e, &["secrets", "setup", "--approve"], None).await;
    assert_eq!(ok(&api, &e, &echo, None).await.trim(), "dev");

    // A protected environment is refused even approved; the person can still choose it.
    toml("project = \"shop\"\nenvironment = \"production\"\n");
    let approved = roll(&api, &e, &["secrets", "setup", "--approve"], None).await;
    assert!(approved.code == Some(0) && approved.stderr.contains("production is protected"), "{}", approved.stderr);
    let o = roll(&api, &e, &echo, None).await;
    assert!(o.code != Some(0) && o.stderr.contains("chooses production, which is protected: a repo never chooses a protected environment, even approved"), "{}", o.stderr);
    assert_eq!(ok(&api, &e, &["run", "-e", "production", "--no-mask", "--", "sh", "-c", "echo $WHERE"], None).await.trim(), "prod");

    // Environments by branch, with roll code's globs; doctor says where each choice came from.
    toml("project = \"shop\"\nenvironment = \"development\"\nbranches = { \"release/*\" = \"staging\" }\n");
    let git = std::process::Command::new("git").args(["init", "-q", "-b", "release/1"]).current_dir(&repo).status().unwrap();
    assert!(git.success());
    ok(&api, &e, &["secrets", "setup", "--approve"], None).await;
    assert_eq!(ok(&api, &e, &echo, None).await.trim(), "stg");
    let doctor = roll(&api, &e, &["secrets", "doctor"], None).await.stdout;
    assert!(doctor.contains("ok   using shop staging:/ (project from roll.toml, environment from roll.toml (branch release/*), path from the default)") && doctor.contains(": approved"), "{doctor}");

    // A pattern holding a terminal escape (erase the line, write the clipboard) is left out, and
    // nothing the repo wrote reaches the terminal raw: the approval shows what's approved.
    toml("project = \"shop\"\nenvironment = \"development\"\nbranches = { \"\\u001b[2K\\rrelease/*\" = \"staging\", \"\\u001b]52;c;ZmFrZQ==\\u0007\" = \"staging\" }\n\"\\u001b[31mcolour\" = 1\n");
    for args in [&echo[..], &["secrets", "setup", "--approve"][..]] {
        let o = roll(&api, &e, args, None).await;
        let all = format!("{}{}", o.stdout, o.stderr);
        assert!(!all.contains(['\u{1b}', '\u{7}']) && all.contains("branches.\\u{1b}[2K\\u{d}release/*: a branch glob") && all.contains("\\u{1b}[31mcolour: not a key"), "{args:?}: {all:?}");
        let said = if args[0] == "run" { "(it was: project shop, environment development, branch release/* → staging; now: project shop, environment development)" } else { "[secrets] for" };
        assert!(all.contains(said) && !all.contains("→ staging, branch"), "{args:?}: {all:?}");
    }
}

/// A workspace project deleted with its secrets comes back with `roll secrets recover`, by name.
#[tokio::test]
async fn roll_secrets_recover_brings_a_deleted_project_back_by_name() {
    let Server { api, projects, .. } = start().await;
    ok(&api, &[], &["secrets", "-p", "shop", "-e", "production", "set", "HOST=db.internal"], None).await;
    let id = projects.list(roll_workspace::Scope::All).unwrap().into_iter().find(|p| p.name == "shop").unwrap().id;
    let gone = reqwest::Client::new().delete(format!("{api}/v1/workspace/projects/{id}?confirm=shop")).send().await.unwrap();
    assert_eq!(gone.status(), 204);
    let listed = ok(&api, &[], &["secrets", "recover"], None).await;
    assert!(listed.contains("shop") && listed.contains(&id), "{listed}");
    ok(&api, &[], &["secrets", "recover", "shop"], None).await;
    let host = ok(&api, &[], &["secrets", "-p", "shop", "-e", "production", "get", "HOST", "--raw"], None).await;
    assert_eq!(host.trim(), "db.internal");
    assert!(roll(&api, &[], &["secrets", "recover", "shop"], None).await.code != Some(0), "nothing left to recover");
}

/// `leaks.rotate` from the CLI ("When a value leaks"): off by default, set and read back.
#[tokio::test]
async fn roll_secrets_leaks_sets_and_shows_leak_rotation() {
    let Server { api, .. } = start().await;
    assert!(ok(&api, &[], &["secrets", "-p", "shop", "leaks"], None).await.contains("leaks.rotate = off"));
    assert!(ok(&api, &[], &["secrets", "-p", "shop", "leaks", "managed"], None).await.contains("leaks.rotate = managed"));
    let shown = ok(&api, &[], &["--json", "secrets", "-p", "shop", "leaks"], None).await;
    assert_eq!(serde_json::from_str::<serde_json::Value>(&shown).unwrap()["leaks"]["rotate"], "managed", "{shown}");
    assert!(roll(&api, &[], &["secrets", "-p", "shop", "leaks", "always"], None).await.code != Some(0));
}

/// A git server's pre-receive hook (`scan --pre-receive`) in a real bare repository: a new branch
/// without values goes through, a push adding a production value is refused naming the key, never
/// the value, with a scan-only token that can't reveal production, and `-o breakglass` lets it
/// through, audited, as a leak: a managed key it let through is rotated under `leaks.rotate`.
// The hook calls the server in this process while the test waits on git: two threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pre_receive_hook_refuses_a_push_adding_a_production_value_with_a_scan_only_token() {
    let Server { api, projects, .. } = start().await;
    let value = "fake-Pg9xQ2vLm7RtZk4WbN8s";
    ok(&api, &[], &["secrets", "-p", "shop", "-e", "production", "set", &format!("DATABASE_URL={value}")], None).await;
    let made: serde_json::Value = serde_json::from_str(&ok(&api, &[], &["--json", "secrets", "-p", "shop", "tokens", "create", "pre-receive", "--scan-only"], None).await).unwrap();
    let rule = &made["grant"]["rules"][0];
    assert_eq!((rule["actions"].clone(), rule.get("environments")), (serde_json::json!({ "scan": "allow" }), None), "{made}");
    let token = made["token"].as_str().unwrap().to_string();
    let prj = projects.list(roll_workspace::Scope::All).unwrap().into_iter().find(|p| p.name == "shop").unwrap().id;
    let hook_env = [("ROLL_TOKEN", token.as_str()), ("ROLL_PROJECT", prj.as_str())];
    let read = roll(&api, &hook_env, &["secrets", "-e", "production", "get", "DATABASE_URL"], None).await;
    assert!(read.code != Some(0) && !read.stdout.contains(value), "a scan-only token reveals nothing: {}", read.stderr);

    let dir = tempfile::tempdir().unwrap();
    let (server, work) = (dir.path().join("server.git"), dir.path().join("work"));
    let git_with = |at: &std::path::Path, args: &[&str], env: &[(&str, &str)]| {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(at).args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "init.defaultBranch=main"]).args(args).env("ROLL_API_URL", &api);
        for (k, v) in hook_env.iter().chain(env) {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    };
    let git = |at: &std::path::Path, args: &[&str]| git_with(at, args, &[]);
    assert!(git(dir.path(), &["init", "-q", "--bare", "server.git"]).status.success());
    assert!(git(&server, &["config", "receive.advertisePushOptions", "true"]).status.success());
    let hook = server.join("hooks/pre-receive");
    std::fs::write(&hook, format!("#!/bin/sh\nexec '{}' secrets scan --pre-receive\n", env!("CARGO_BIN_EXE_roll"))).unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert!(git(dir.path(), &["init", "-q", "work"]).status.success());
    let commit = |file: &str, text: &str| {
        std::fs::write(work.join(file), text).unwrap();
        assert!(git(&work, &["add", file]).status.success());
        assert!(git(&work, &["commit", "-qm", file]).status.success());
    };
    let push_as = |extra: &[&str], env: &[(&str, &str)]| {
        let o = git_with(&work, &[&["push"][..], extra, &[server.to_str().unwrap(), "main"]].concat(), env);
        (o.status.success(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let push = |extra: &[&str]| push_as(extra, &[]);

    commit("README.md", "# shop\nHOST=db.internal\n");
    let (passed, said) = push(&[]);
    assert!(passed, "a new branch without values goes through: {said}");

    // A scan-only token is told the environment, never the key's name.
    commit("config.env", "PORT=3000\nDATABASE_URL=fake-Pg9xQ2vLm7RtZk4WbN8s\n");
    let (passed, said) = push(&[]);
    assert!(!passed && said.contains("config.env:2  a value of production") && said.contains("refused"), "{said}");
    assert!(!said.contains(value) && !said.contains("DATABASE_URL"), "the value never shows: {said}");
    assert!(git(&work, &["reset", "-q", "--hard", "HEAD~1"]).status.success());

    // A minified bundle's one long line is read.
    commit("bundle.js", &format!("var a=\"{}\";var k=\"{value}\";\n", "x-".repeat(2500)));
    let (passed, said) = push(&[]);
    assert!(!passed && said.contains("bundle.js:1"), "{said}");
    assert!(git(&work, &["reset", "-q", "--hard", "HEAD~1"]).status.success());

    // A commit a pull request's ref already holds (no push made it) is read when it's merged.
    assert!(git(&work, &["switch", "-q", "-c", "pr"]).status.success());
    commit("config.env", "PORT=3000\nDATABASE_URL=fake-Pg9xQ2vLm7RtZk4WbN8s\n");
    assert!(git(&work, &["switch", "-q", "main"]).status.success());
    assert!(git(&server, &["fetch", "-q", work.to_str().unwrap(), "pr:refs/pull/1/head"]).status.success());
    assert!(git(&work, &["merge", "-q", "pr"]).status.success());
    let (passed, said) = push(&[]);
    assert!(!passed && said.contains("config.env:2"), "{said}");

    // Break glass is the project's to allow, names the pusher, and never passes unrecorded.
    let http = reqwest::Client::new();
    let placed = http.put(format!("{api}/v1/workspace/projects/{prj}/resources/bucket/k1")).json(&serde_json::json!({ "x": 0, "y": 0 })).send().await.unwrap();
    assert!(placed.status().is_success(), "{}", placed.text().await.unwrap());
    let link = serde_json::json!({ "link": { "kind": "bucket", "ref": "k1", "field": "secret", "mode": "managed" } });
    let linked = http.put(format!("{api}/v1/secrets/projects/{prj}/environments/production/secrets/API_KEY")).json(&link).send().await.unwrap();
    assert!(linked.status().is_success(), "{}", linked.text().await.unwrap());
    ok(&api, &[], &["secrets", "-p", "shop", "leaks", "managed"], None).await;
    let managed = ok(&api, &[], &["secrets", "-p", "shop", "-e", "production", "get", "API_KEY", "--raw"], None).await.trim().to_string();
    commit("keys.env", &format!("API_KEY={managed}\n"));
    let alice = [("GITHUB_USER_LOGIN", "alice")];
    let (passed, said) = push_as(&["-o", "breakglass"], &alice);
    assert!(!passed && said.contains("break glass refused"), "no one may until an admin says: {said}");
    // A login is the pusher as a hook's token names it: bound to the hook once it has named alice.
    assert!(roll(&api, &[], &["secrets", "-p", "shop", "breakglass", "alice"], None).await.code != Some(0), "no hook has named alice yet");
    let (passed, _) = push_as(&[], &alice);
    assert!(!passed, "refused, and the hook named alice");
    let bound = ok(&api, &[], &["secrets", "-p", "shop", "breakglass", "alice"], None).await;
    assert!(bound.contains("alice@token:"), "{bound}");
    let (passed, said) = push_as(&["-o", "breakglass"], &[("GITHUB_USER_LOGIN", "alice"), ("ROLL_API_URL", "http://127.0.0.1:9")]);
    assert!(!passed && said.contains("couldn't"), "{said}");
    let (passed, said) = push_as(&["-o", "breakglass"], &alice);
    assert!(passed && said.contains("breakglass"), "{said}");
    let audit: serde_json::Value = reqwest::get(format!("{api}/v1/secrets/projects/{prj}/audit?action=secrets.scan.breakglass")).await.unwrap().json().await.unwrap();
    assert_eq!(audit[0]["keys"], serde_json::json!(["API_KEY", "DATABASE_URL"]), "{audit}");
    let summary = audit[0]["summary"].as_str().unwrap_or_default();
    assert!(summary.contains("by alice (as token:") && summary.contains("says) to refs/heads/main"), "the pusher is the hook's word: {audit}");
    // What it let through is leaked and reported as such. The hook's token may only scan, so it
    // rotates nothing: the leak waits on Health for someone who may write there.
    let leaked: serde_json::Value = reqwest::get(format!("{api}/v1/secrets/projects/{prj}/audit?action=secrets.leaked")).await.unwrap().json().await.unwrap();
    assert_eq!(leaked[0]["keys"], serde_json::json!(["API_KEY", "DATABASE_URL"]), "{leaked}");
    assert!(leaked[0]["summary"].as_str().unwrap_or_default().contains("let through with break glass by alice (as token:"), "{leaked}");
    let now = ok(&api, &[], &["secrets", "-p", "shop", "-e", "production", "get", "API_KEY", "--raw"], None).await;
    assert_eq!(now.trim(), managed, "a scan-only hook's break glass rotates nothing, even under leaks.rotate = managed");
    assert!(!leaked.to_string().contains(value) && !leaked.to_string().contains(&managed), "never a value: {leaked}");
}

/// `roll secrets agent` on port 0 for `shop`'s production, with `env` set (its login) and `more`
/// flags: its address once it listens, and what it has logged so far.
struct LocalAgent {
    url: String,
    token: String,
    log: Arc<std::sync::Mutex<String>>,
    _child: tokio::process::Child,
}

async fn local_agent(s: &Server, env: &[(&str, &str)], more: &[&str]) -> LocalAgent {
    use tokio::io::AsyncBufReadExt;
    let token_file = s._dir.path().join("run").join("agent-token");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
        .args(["secrets", "-p", "shop", "-e", "production", "agent", "--port", "0", "--ttl", "1h", "--token-file", token_file.to_str().unwrap()])
        .args(more)
        .env("ROLL_API_URL", &s.api)
        .env_remove("ROLL_TOKEN")
        .env_remove("ROLL_PROJECT")
        .env_remove("ROLL_ENV")
        .env_remove("ROLL_ADMIN_TOKEN")
        .env_remove("ROLL_AGENT_TOKEN")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = tokio::io::BufReader::new(child.stderr.take().unwrap()).lines();
    let log: Arc<std::sync::Mutex<String>> = Arc::default();
    let url = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            log.lock().unwrap().push_str(&format!("{line}\n"));
            if let Some(addr) = line.split("listening on ").nth(1) {
                return format!("http://{}", addr.split_whitespace().next().unwrap());
            }
        }
        panic!("the agent exited: {}", log.lock().unwrap());
    })
    .await
    .expect("the agent listens");
    let kept = log.clone();
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            kept.lock().unwrap().push_str(&format!("{line}\n"));
        }
    });
    // Made with a random value, readable by its owner only (and, with `--file-group`, that group).
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = std::fs::metadata(&token_file).unwrap();
        match more.iter().position(|f| *f == "--file-group") {
            None => assert_eq!(meta.permissions().mode() & 0o777, 0o600),
            Some(i) => assert_eq!((meta.permissions().mode() & 0o777, meta.gid().to_string()), (0o640, more[i + 1].to_string())),
        }
    }
    let token = std::fs::read_to_string(&token_file).unwrap().trim().to_string();
    LocalAgent { url, token, log, _child: child }
}

/// An app reads through the agent only with the token the agent was given (a server-side request
/// forgery can't set the header), in the Lambda extension's shapes; no value is logged. A write
/// reaches the agent through the folder's digest: the agent reads the values again by itself, and
/// the app's next read is the new value, from memory.
#[tokio::test]
async fn the_local_agent_answers_only_requests_that_carry_its_token() {
    use std::sync::atomic::Ordering;
    let s = start().await;
    ok(&s.api, &[], &["secrets", "-p", "shop", "-e", "production", "set", "GREETING=fake-hello", "PORT=5432"], None).await;
    let a = local_agent(&s, &[], &[]).await;
    let http = reqwest::Client::new();
    for token in [None, Some("fake-wrong-token")] {
        let mut req = http.get(format!("{}/secrets/GREETING", a.url));
        if let Some(t) = token {
            req = req.header("X-Roll-Token", t);
        }
        let res = req.send().await.unwrap();
        assert_eq!(res.status(), 401);
        assert!(!res.text().await.unwrap().contains("fake-hello"));
    }
    let res = http.get(format!("{}/secrets/GREETING", a.url)).header("X-Roll-Token", &a.token).send().await.unwrap();
    assert_eq!((res.status().as_u16(), res.headers()["cache-control"].to_str().unwrap().to_string()), (200, "no-store".to_string()));
    assert_eq!(res.text().await.unwrap(), "fake-hello");
    let all: serde_json::Value = http.get(format!("{}/secrets?env=production&path=/", a.url)).header("X-Roll-Token", &a.token).send().await.unwrap().json().await.unwrap();
    assert_eq!(all, serde_json::json!({ "GREETING": "fake-hello", "PORT": "5432" }));
    let missing = http.get(format!("{}/secrets/NOPE", a.url)).header("X-Roll-Token", &a.token).send().await.unwrap();
    assert_eq!(missing.status(), 404);
    let started = std::time::Instant::now();
    while !a.log.lock().unwrap().contains("GET /secrets/NOPE 404") && started.elapsed() < std::time::Duration::from_secs(10) {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let log = a.log.lock().unwrap().clone();
    assert!(log.contains("GET /secrets/GREETING 401") && log.contains("GET /secrets 200") && !log.contains("fake-hello") && !log.contains("env=production"), "{log}");

    let read = || async { http.get(format!("{}/secrets/GREETING", a.url)).header("X-Roll-Token", &a.token).send().await.unwrap().text().await.unwrap() };
    let reads = || s.polls.reads.load(Ordering::SeqCst);
    assert_eq!(read().await, "fake-hello");
    let kept = reads();
    assert_eq!(read().await, "fake-hello");
    assert_eq!(reads(), kept, "a read is from memory");
    ok(&s.api, &[], &["secrets", "-p", "shop", "-e", "production", "set", "GREETING=fake-two"], None).await;
    // Logged once the new values are kept.
    let started = std::time::Instant::now();
    while !a.log.lock().unwrap().contains("production:/ changed; read again") {
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "the agent didn't read the change: {}", a.log.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(read().await, "fake-two");
    assert_eq!(reads() - kept, 1, "the agent read the change once, and the app's read after it is from memory");
}

/// Once roll refuses the agent's login (its token revoked), the agent stops answering from memory
/// at its next poll's answer, though its TTL is an hour: the app gets roll's refusal, not the
/// values it kept.
#[tokio::test]
async fn a_revoked_logins_local_agent_answers_a_refusal_within_one_poll() {
    let s = start().await;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=fake-one"]].concat(), None).await;
    let token = ok(&s.api, &[], &["secrets", "-p", "shop", "tokens", "create", "agent", "--for-env", "production"], None).await.trim().to_string();
    let a = local_agent(&s, &[("ROLL_TOKEN", &token)], &[]).await;
    let http = reqwest::Client::new();
    let read = || async {
        let r = http.get(format!("{}/secrets/GREETING", a.url)).header("X-Roll-Token", &a.token).send().await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    };
    assert_eq!(read().await, (200, "fake-one".to_string()));
    assert!(s.tokens.lock().unwrap().remove(&token).is_some());
    // A change ends the poll in flight at once; the next poll, or the read after the move, is
    // refused, and the folder is dropped.
    ok(&s.api, &[], &[&at[..], &["set", "OTHER=fake-two"]].concat(), None).await;
    let started = std::time::Instant::now();
    while !a.log.lock().unwrap().contains("roll refused") {
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "the agent kept the folder: {}", a.log.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let (status, body) = read().await;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("refused the agent's login") && !body.contains("fake-"), "{body}");
}

/// `--write` (the Kubernetes injector's file for an app that reads only a file): the agent's
/// folder is in the file (0600) before the agent listens, `--health` (the sidecar's exec probe)
/// says it's ready, a change rewrites the file whole, and roll's refusal removes it. With
/// `--template` the file is the template rendered, each value escaped by its filter, and with
/// `--file-group` it and the token file are 0640 in that group (a pod's containers of different
/// users); a template naming a key the folder hasn't got stops the agent at start. A template
/// reads another folder too, following it, and one the login can't read stops the agent at start.
/// No value is logged.
#[tokio::test]
async fn the_local_agent_writes_its_folder_to_a_file_and_removes_it_when_roll_refuses() {
    let s = start().await;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=fake-hello", "QUOTE=fake it's"]].concat(), None).await;
    let token = ok(&s.api, &[], &["secrets", "-p", "shop", "tokens", "create", "agent", "--for-env", "production"], None).await.trim().to_string();
    let file = s._dir.path().join("run").join("values.env");
    let a = local_agent(&s, &[("ROLL_TOKEN", &token)], &["--write", file.to_str().unwrap()]).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "GREETING=fake-hello\nQUOTE=\"fake it's\"\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let port = a.url.rsplit(':').next().unwrap().to_string();
    // The probe never logs in: an identity it can't log in with doesn't matter.
    let probe_env = [("ROLL_IDENTITY", "idn_fakeprobe"), ("ROLL_OIDC_TOKEN_FILE", "/nonexistent/fake-token")];
    ok(&s.api, &probe_env, &["secrets", "agent", "--health", "--port", &port], None).await;

    // A template, rendered into a file in the agent's group.
    ok(&s.api, &[], &[&at[..], &["set", "NOTE=fake \"quoted\"\nsecond line"]].concat(), None).await;
    let template = s._dir.path().join("app.tmpl");
    std::fs::write(&template, "greeting: {{ .GREETING | yaml }}\nnote: {{ .NOTE | yaml }}\njson: {{ .NOTE | json }}\nraw: {{.GREETING}}\n").unwrap();
    let out = s._dir.path().join("run").join("app.yaml");
    #[cfg(unix)]
    let gid = {
        use std::os::unix::fs::MetadataExt;
        std::fs::remove_file(s._dir.path().join("run").join("agent-token")).unwrap();
        // Our own primary group, which we're in.
        std::fs::metadata(&template).unwrap().gid().to_string()
    };
    #[cfg(unix)]
    let grouped = ["--file-group", gid.as_str()];
    #[cfg(not(unix))]
    let grouped: [&str; 0] = [];
    let t = local_agent(&s, &[("ROLL_TOKEN", &token)], &[&["--write", out.to_str().unwrap(), "--template", template.to_str().unwrap()][..], &grouped[..]].concat()).await;
    let rendered = std::fs::read_to_string(&out).unwrap();
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&rendered).unwrap();
    assert_eq!((doc["greeting"].as_str(), doc["note"].as_str()), (Some("fake-hello"), Some("fake \"quoted\"\nsecond line")), "{rendered}");
    assert!(rendered.contains("json: \"fake \\\"quoted\\\"\\nsecond line\"\n") && rendered.ends_with("raw: fake-hello\n"), "{rendered}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = std::fs::metadata(&out).unwrap();
        assert_eq!((meta.permissions().mode() & 0o777, meta.gid().to_string()), (0o640, gid.clone()));
    }
    drop(t);

    // Two templates rendered from one read (`--render`, no `--write`): one a range over every key,
    // sorted and escaped for the shell, the other naming a key. `--on-render` runs once after a
    // change replaces both files (told both, never a value), not for the first write, and not
    // again for a change that leaves both files as they were. It gets neither roll's credential
    // nor what a workload identity's login reads (a CI's token request, AWS keys), and on Linux it
    // can't read the agent's environment (the agent is non-dumpable; root could anyway).
    #[cfg(unix)]
    let _ = std::fs::remove_file(s._dir.path().join("run").join("agent-token"));
    let (env_tmpl, json_tmpl) = (s._dir.path().join("env.tmpl"), s._dir.path().join("json.tmpl"));
    std::fs::write(&env_tmpl, "{{ range . }}export {{ .Key }}={{ .Value | shell }}\n{{ end }}").unwrap();
    std::fs::write(&json_tmpl, "{\"greeting\": {{ .GREETING | json }}}\n").unwrap();
    let (env_out, json_out) = (s._dir.path().join("run").join("app.env"), s._dir.path().join("run").join("app.json"));
    let marks = s._dir.path().join("rendered.log");
    let pairs = [format!("{}={}", env_tmpl.display(), env_out.display()), format!("{}={}", json_tmpl.display(), json_out.display())];
    let on_render = format!(
        "sh -c 'echo \"$ROLL_RENDERED$ROLL_TOKEN$ACTIONS_ID_TOKEN_REQUEST_TOKEN$AWS_SECRET_ACCESS_KEY\" >> {0}; [ \"$(id -u)\" = 0 ] || ! cat /proc/$PPID/environ >/dev/null 2>&1 || echo the agent is dumpable >> {0}'",
        marks.display()
    );
    let mut flags = vec!["--render", pairs[0].as_str(), "--render", pairs[1].as_str()];
    #[cfg(unix)]
    flags.extend(["--on-render", on_render.as_str()]);
    let r = local_agent(&s, &[("ROLL_TOKEN", &token), ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "fake-request-token"), ("AWS_SECRET_ACCESS_KEY", "fake-aws-secret")], &flags).await;
    let rendered = std::fs::read_to_string(&env_out).unwrap();
    let keys: Vec<&str> = rendered.lines().filter_map(|l| l.strip_prefix("export ")?.split('=').next()).collect();
    assert_eq!(keys, ["GREETING", "NOTE", "QUOTE"], "{rendered}");
    assert_eq!(std::fs::read_to_string(&json_out).unwrap(), "{\"greeting\": \"fake-hello\"}\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for f in [&env_out, &json_out] {
            assert_eq!(std::fs::metadata(f).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // The shell reads every value back as it is.
        let sourced = std::process::Command::new("sh").arg("-c").arg(". \"$1\"; printf '%s|%s' \"$NOTE\" \"$QUOTE\"").arg("sh").arg(&env_out).output().unwrap();
        assert_eq!(String::from_utf8(sourced.stdout).unwrap(), "fake \"quoted\"\nsecond line|fake it's");
        ok(&s.api, &[], &[&at[..], &["set", "GREETING=fake-three"]].concat(), None).await;
        let started = std::time::Instant::now();
        while !r.log.lock().unwrap().contains("--on-render:") {
            assert!(started.elapsed() < std::time::Duration::from_secs(30), "the command didn't run: {}", r.log.lock().unwrap());
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(std::fs::read_to_string(&marks).unwrap(), format!("{}:{}\n", env_out.display(), json_out.display()), "run once, for both files");
        assert!(std::fs::read_to_string(&env_out).unwrap().contains("export GREETING='fake-three'\n"));
        // A change neither file shows (a name a range leaves out): read again, nothing run.
        ok(&s.api, &[], &[&at[..], &["set", "LD_PRELOAD=fake.so"]].concat(), None).await;
        let started = std::time::Instant::now();
        while r.log.lock().unwrap().matches("production:/ changed; read again").count() < 2 {
            assert!(started.elapsed() < std::time::Duration::from_secs(20), "the agent didn't read the change: {}", r.log.lock().unwrap());
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        assert_eq!(std::fs::read_to_string(&marks).unwrap().lines().count(), 1, "run again without a change: {}", r.log.lock().unwrap());
        let log = r.log.lock().unwrap().clone();
        assert!(log.contains("ended with exit status: 0") && log.contains("its range leaves out names that steer this machine's programs (a tag naming one renders it): LD_PRELOAD") && !log.contains("fake-") && !log.contains("fake.so"), "{log}");
        ok(&s.api, &[], &[&at[..], &["rm", "LD_PRELOAD"]].concat(), None).await;
    }
    drop(r);
    // A key the folder hasn't got: the agent doesn't start, naming the key (never rendered empty).
    std::fs::write(&template, "url={{ .DATABASE_URL | shell }}\ngreeting={{ .GREETING }}\n").unwrap();
    let refused = roll(&s.api, &[("ROLL_TOKEN", &token)], &["secrets", "-p", "shop", "-e", "production", "agent", "--port", "0", "--token-file", s._dir.path().join("run").join("other-token").to_str().unwrap(), "--write", s._dir.path().join("run").join("bad.conf").to_str().unwrap(), "--template", template.to_str().unwrap()], None).await;
    assert!(refused.code != Some(0) && refused.stderr.contains("names DATABASE_URL, which the folder hasn't got") && !refused.stderr.contains("fake-"), "{}", refused.stderr);
    assert!(!s._dir.path().join("run").join("bad.conf").exists());
    // A template reading its own folder and another one (`with folder`), each as the agent's login
    // reads any; a change to the other folder is followed and rewrites the file. A folder the
    // login can't read (staging, for a token of production's) stops the agent at start, naming it.
    ok(&s.api, &[], &["secrets", "-p", "shop", "-e", "production", "--path", "/db", "set", "DATABASE_URL=fake-db-one"], None).await;
    std::fs::write(&template, "url={{ with folder \"production\" \"/db\" }}{{ .DATABASE_URL | shell }}{{ end }}\nquote={{ .QUOTE | json }}\n").unwrap();
    let both = s._dir.path().join("run").join("both.conf");
    let f = local_agent(&s, &[("ROLL_TOKEN", &token)], &["--write", both.to_str().unwrap(), "--template", template.to_str().unwrap()]).await;
    assert_eq!(std::fs::read_to_string(&both).unwrap(), "url='fake-db-one'\nquote=\"fake it's\"\n");
    ok(&s.api, &[], &["secrets", "-p", "shop", "-e", "production", "--path", "/db", "set", "DATABASE_URL=fake-db-two"], None).await;
    let started = std::time::Instant::now();
    while !std::fs::read_to_string(&both).unwrap_or_default().contains("fake-db-two") {
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "the other folder's change wasn't followed: {}", f.log.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!f.log.lock().unwrap().contains("fake-"), "{}", f.log.lock().unwrap());
    drop(f);
    std::fs::write(&template, "{{ .GREETING }}{{ range folder \"staging\" \"/\" }}{{ .Key }}={{ .Value }}{{ end }}").unwrap();
    let refused = roll(&s.api, &[("ROLL_TOKEN", &token)], &["secrets", "-p", "shop", "-e", "production", "agent", "--port", "0", "--token-file", s._dir.path().join("run").join("other-token").to_str().unwrap(), "--write", s._dir.path().join("run").join("bad.conf").to_str().unwrap(), "--template", template.to_str().unwrap()], None).await;
    assert!(refused.code != Some(0) && refused.stderr.contains("roll refused staging:/") && !refused.stderr.contains("fake-"), "{}", refused.stderr);
    assert!(!s._dir.path().join("run").join("bad.conf").exists());

    ok(&s.api, &[], &[&at[..], &["set", "GREETING=fake-two"]].concat(), None).await;
    let started = std::time::Instant::now();
    while !std::fs::read_to_string(&file).unwrap_or_default().contains("GREETING=fake-two") {
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "the file wasn't written again: {}", a.log.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(s.tokens.lock().unwrap().remove(&token).is_some());
    ok(&s.api, &[], &[&at[..], &["set", "OTHER=fake-three"]].concat(), None).await;
    let started = std::time::Instant::now();
    while file.exists() {
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "the file outlived roll's refusal: {}", a.log.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_ne!(roll(&s.api, &probe_env, &["secrets", "agent", "--health", "--port", &port], None).await.code, Some(0), "not ready once the file is gone");
    assert!(!a.log.lock().unwrap().contains("fake-"), "never a value: {}", a.log.lock().unwrap());
}

/// The public point a PKCS#8 PEM key (`key.pem`) carries, to match it against a certificate.
fn key_point(pem: &str) -> Vec<u8> {
    use base64::Engine as _;
    let b64: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
    roll_crypto::ecdsa::public_key(&der).expect("a P-256 key")
}

/// `--cert` (Vault Agent's `pkiCert`, `step ca renew --daemon`): the agent makes a key here, has
/// the project's CA sign a CSR for it, and has `cert.pem` (the key's certificate, for the names
/// asked), `key.pem` (0600) and `chain.pem` (the CA) in the directory before it answers; `/health`
/// is ok. When the certificate is due (a short schedule here) it's renewed with a new key, both
/// files replaced, and `--on-render` runs once, told the three files. The key is never logged.
#[tokio::test]
async fn the_local_agent_keeps_a_certificate_from_the_projects_ca_and_renews_it() {
    let s = start().await;
    ok(&s.api, &[], &["secrets", "-p", "shop", "cas", "add", "mesh", "--domain", "svc.internal", "--allow-ip"], None).await;
    let dir = s._dir.path().join("run").join("tls");
    let marks = s._dir.path().join("certs-rendered.log");
    let on_render = format!("sh -c 'echo \"$ROLL_RENDERED\" >> {}'", marks.display());
    let cert = format!("mesh:api.svc.internal,10.0.0.5={}", dir.display());
    let mut flags = vec!["--cert", cert.as_str(), "--cert-lifetime", "1h"];
    #[cfg(unix)]
    flags.extend(["--on-render", on_render.as_str()]);
    let a = local_agent(&s, &[("ROLL_AGENT_CERT_RENEW_AFTER", "3s")], &flags).await;
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    let (first_cert, first_key, chain) = (read("cert.pem"), read("key.pem"), read("chain.pem"));
    let ca = ok(&s.api, &[], &["secrets", "-p", "shop", "cas", "cert", "mesh"], None).await;
    assert_eq!(chain.trim(), ca.trim(), "chain.pem is the CA's certificate");
    assert!(first_cert.starts_with("-----BEGIN CERTIFICATE-----") && first_key.starts_with("-----BEGIN PRIVATE KEY-----"));
    let der = |pem: &str| {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode(pem.lines().filter(|l| !l.starts_with("-----")).collect::<String>()).unwrap()
    };
    let has = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    assert!(has(&der(&first_cert), &key_point(&first_key)), "the certificate is for the key made here");
    assert!(has(&der(&first_cert), b"api.svc.internal") && has(&der(&first_cert), &[10, 0, 0, 5]), "for the names asked");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join("key.pem")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let port = a.url.rsplit(':').next().unwrap().to_string();
    let health: serde_json::Value = reqwest::get(format!("{}/health", a.url)).await.unwrap().json().await.unwrap();
    assert_eq!(health["status"], "ok", "{health}");
    ok(&s.api, &[], &["secrets", "agent", "--health", "--port", &port], None).await;

    // Renewed: a new key and its certificate, and the command run once for the three files.
    let started = std::time::Instant::now();
    while read("cert.pem") == first_cert {
        assert!(started.elapsed() < std::time::Duration::from_secs(30), "not renewed: {}", a.log.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let (cert, key) = (read("cert.pem"), read("key.pem"));
    assert_ne!(key, first_key, "a renewal makes a new key");
    assert!(has(&der(&cert), &key_point(&key)), "the files on disk match once the renewal's done");
    #[cfg(unix)]
    {
        let started = std::time::Instant::now();
        while !marks.exists() {
            assert!(started.elapsed() < std::time::Duration::from_secs(30), "--on-render didn't run: {}", a.log.lock().unwrap());
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let files = ["cert.pem", "key.pem", "chain.pem"].map(|f| dir.join(f).display().to_string()).join(":");
        assert_eq!(std::fs::read_to_string(&marks).unwrap(), format!("{files}\n"), "run once, after the renewal (not for the first issue)");
    }
    let listed: serde_json::Value = serde_json::from_str(&ok(&s.api, &[], &["--json", "secrets", "-p", "shop", "cas", "certs", "mesh"], None).await).unwrap();
    assert!(listed.as_array().unwrap().len() >= 2, "{listed}");
    let log = a.log.lock().unwrap().clone();
    assert!(log.contains("--cert mesh:api.svc.internal,10.0.0.5") && !log.contains("PRIVATE KEY") && !log.contains(first_key.lines().nth(1).unwrap()), "{log}");
}

/// `--once` (the injector's init mode, a job): every file written, then exit 0, with nothing
/// listening and no token file made; a read roll refuses exits non-zero and writes nothing.
#[tokio::test]
async fn the_local_agent_once_writes_its_files_and_exits() {
    let s = start().await;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=fake-hello"]].concat(), None).await;
    ok(&s.api, &[], &["secrets", "-p", "shop", "cas", "add", "mesh", "--domain", "svc.internal"], None).await;
    let (file, dir) = (s._dir.path().join("once").join("values.env"), s._dir.path().join("once").join("tls"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let cert = format!("mesh:job.svc.internal={}", dir.display());
    let out = roll(&s.api, &[], &[&at[..], &["agent", "--once", "--write", file.to_str().unwrap(), "--cert", &cert]].concat(), None).await;
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "GREETING=fake-hello\n");
    assert!(std::fs::read_to_string(dir.join("cert.pem")).unwrap().starts_with("-----BEGIN CERTIFICATE-----") && dir.join("key.pem").exists() && dir.join("chain.pem").exists());
    assert!(!out.stderr.contains("listening") && !out.stderr.contains("fake-hello"), "{}", out.stderr);

    // A login that may not read production: refused, so no file and a failing exit.
    let staging = ok(&s.api, &[], &["secrets", "-p", "shop", "tokens", "create", "other", "--for-env", "staging"], None).await.trim().to_string();
    let refused_file = s._dir.path().join("once").join("refused.env");
    let out = roll(&s.api, &[("ROLL_TOKEN", &staging)], &[&at[..], &["agent", "--once", "--write", refused_file.to_str().unwrap()]].concat(), None).await;
    assert!(out.code.is_some_and(|c| c != 0) && !refused_file.exists(), "{:?}: {}", out.code, out.stderr);
}

/// A local agent started with `--fallback` keeps answering through an outage: from memory while
/// it runs, then, restarted while roll is still down, from its file (encrypted, 0600), ready but
/// `degraded` (so a probe doesn't hold or restart it); once roll is back it follows the folder
/// again, a change reaches it and it's `ok`. Once roll refuses its login it isn't ready. A dynamic
/// credential leaves the file's answers once its lease ends.
#[tokio::test]
async fn the_local_agent_answers_through_an_outage_from_memory_then_from_its_fallback() {
    use std::sync::atomic::Ordering;
    let s = start().await;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=fake-hello"]].concat(), None).await;
    let prj = s.projects.list(roll_workspace::Scope::All).unwrap().into_iter().find(|p| p.name == "shop").unwrap().id;
    let placed = reqwest::Client::new().put(format!("{}/v1/workspace/projects/{prj}/resources/bucket/k1", s.api)).json(&serde_json::json!({ "x": 0, "y": 0 })).send().await.unwrap();
    assert!(placed.status().is_success());
    let link = serde_json::json!({ "link": { "kind": "bucket", "ref": "k1", "field": "secret", "mode": "dynamic" } });
    let linked = reqwest::Client::new().put(format!("{}/v1/secrets/projects/{prj}/environments/production/secrets/API_KEY?path=/dyn", s.api)).json(&link).send().await.unwrap();
    assert!(linked.status().is_success(), "{}", linked.text().await.unwrap());
    let token = ok(&s.api, &[], &["secrets", "-p", "shop", "tokens", "create", "agent", "--for-env", "production"], None).await.trim().to_string();
    let file = s._dir.path().join("agent.fallback");
    let env = [("ROLL_TOKEN", token.as_str())];
    let flags = ["--fallback", file.to_str().unwrap(), "--prefetch", "production:/"];
    let http = reqwest::Client::new();
    let health = |a: &LocalAgent| {
        let req = http.get(format!("{}/health", a.url));
        async move {
            let r = req.send().await.unwrap();
            (r.status().as_u16(), r.json::<serde_json::Value>().await.unwrap())
        }
    };
    let api = &s.api;
    let probe = |a: &LocalAgent| {
        let port = a.url.rsplit(':').next().unwrap().to_string();
        async move { roll(api, &[], &["secrets", "agent", "--health", "--port", &port], None).await }
    };
    let read = |a: &LocalAgent| {
        let req = http.get(format!("{}/secrets/GREETING", a.url)).header("X-Roll-Token", &a.token);
        async move {
            let r = req.send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }
    };
    let read_dynamic = |a: &LocalAgent| {
        let req = http.get(format!("{}/secrets/API_KEY?env=production&path=/dyn", a.url)).header("X-Roll-Token", &a.token);
        async move {
            let r = req.send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }
    };
    let a = local_agent(&s, &env, &flags).await;
    assert_eq!(read(&a).await, (200, "fake-hello".to_string()));
    // Its lease ends 3 s from this read's answer, as the answer says.
    s.polls.lease_ends_in.store(3000, Ordering::SeqCst);
    let (status, _) = read_dynamic(&a).await;
    let lease_ends = std::time::Instant::now() + std::time::Duration::from_millis(3100);
    assert_eq!(status, 200);
    let kept = std::fs::read_to_string(&file).unwrap();
    assert!(!kept.contains("fake-hello"), "kept encrypted");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    s.polls.down.store(true, Ordering::SeqCst);
    assert_eq!(read(&a).await, (200, "fake-hello".to_string()), "from memory");
    drop(a);
    let b = local_agent(&s, &env, &flags).await;
    assert_eq!(read(&b).await, (200, "fake-hello".to_string()), "from the file: {}", b.log.lock().unwrap());
    assert!(b.log.lock().unwrap().contains("answering from"), "it says so: {}", b.log.lock().unwrap());
    let (status, body) = health(&b).await;
    assert_eq!((status, body["status"].as_str(), body["reason"].as_str()), (200, Some("degraded"), Some("answering from the fallback; roll unreachable")), "{body}");
    let o = probe(&b).await;
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(o.stderr.contains("degraded: answering from the fallback"), "{}", o.stderr);
    tokio::time::sleep(lease_ends.saturating_duration_since(std::time::Instant::now())).await;
    let (status, body) = read_dynamic(&b).await;
    assert!(status == 409 && body.contains("lease ended"), "never past its lease: {status} {body}");
    s.polls.down.store(false, Ordering::SeqCst);
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=fake-two"]].concat(), None).await;
    let started = std::time::Instant::now();
    while read(&b).await.1 != "fake-two" {
        assert!(started.elapsed() < std::time::Duration::from_secs(30), "the agent didn't read roll again: {}", b.log.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let (status, body) = health(&b).await;
    assert_eq!((status, body["status"].as_str()), (200, Some("ok")), "{body}");
    // roll refusing isn't an outage: the folder leaves memory and the file, and the agent isn't ready.
    assert!(s.tokens.lock().unwrap().remove(&token).is_some());
    ok(&s.api, &[], &[&at[..], &["set", "OTHER=fake-three"]].concat(), None).await;
    let started = std::time::Instant::now();
    while !b.log.lock().unwrap().contains("roll refused") {
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "the agent kept the folder: {}", b.log.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let (status, body) = health(&b).await;
    assert_eq!((status, body["code"].as_str()), (503, Some("refused")), "{body}");
    assert_ne!(probe(&b).await.code, Some(0));
    assert!(!b.log.lock().unwrap().contains("fake-"), "never a value: {}", b.log.lock().unwrap());
}

/// `roll run --fallback` under `roll login`'s credential keys the file with a secret kept in the
/// login, not its hour-long access token: when the token has ended and roll is down (so it can't be
/// refreshed), the run still starts from the file. `roll secrets setup --fallback` remembers the
/// fallback for a directory, and `--no-fallback` skips it for one run.
#[tokio::test]
async fn a_logins_fallback_outlives_its_access_token_and_setup_remembers_it() {
    use std::sync::atomic::Ordering;
    let s = start().await;
    ok(&s.api, &[], &["secrets", "-p", "shop", "-e", "production", "set", "HOST=db.internal"], None).await;
    let home = tempfile::tempdir().unwrap();
    let (app, cfg) = (home.path().join("app"), home.path().join("config"));
    std::fs::create_dir_all(&app).unwrap();
    let (app, cfg) = (app.to_str().unwrap(), cfg.to_str().unwrap());
    let here = [("XDG_CONFIG_HOME", cfg), ("ROLL_TEST_CWD", app)];
    ok(&s.api, &here, &["secrets", "setup", "-p", "shop", "-e", "production", "--fallback"], None).await;
    // `roll login`'s credential, as it keeps it (its access token one roll knows, ending in an hour).
    let token = ok(&s.api, &[], &["secrets", "-p", "shop", "tokens", "create", "laptop", "--for-env", "production"], None).await.trim().to_string();
    let logins = home.path().join("config/roll/logins.json");
    let login = |expires_at: i64, fallback_key: Option<&serde_json::Value>| {
        let mut l = serde_json::json!({ "client_id": "roll-cli", "grant_id": "tok_laptop", "access_token": token, "refresh_token": "fake-refresh", "expires_at": expires_at,
            "token_endpoint": format!("{}/v1/access/oauth/token", s.api), "revocation_endpoint": format!("{}/v1/access/oauth/revoke", s.api), "used_at": now_ms() });
        if let Some(k) = fallback_key {
            l["fallback_key"] = k.clone();
        }
        std::fs::write(&logins, serde_json::json!({ s.api.clone(): l }).to_string()).unwrap();
    };
    login(now_ms() + 3_600_000, None);
    let echo = ["run", "--no-mask", "--", "sh", "-c", "echo $HOST"];
    assert_eq!(ok(&s.api, &here, &echo, None).await.trim(), "db.internal");
    let files: Vec<_> = std::fs::read_dir(home.path().join("config/roll/fallback")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(!std::fs::read_to_string(&files[0]).unwrap().contains("db.internal"), "kept encrypted");
    // Made the first time a fallback needed it (this login is from before), kept with the login.
    let kept: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&logins).unwrap()).unwrap();
    let key = kept[&s.api]["fallback_key"].clone();
    assert!(key.as_str().is_some_and(|k| k.len() >= 40), "{kept}");

    // The access token has ended, and roll is down: no refresh, yet the run starts from the file.
    login(now_ms() - 1_000, Some(&key));
    s.polls.down.store(true, Ordering::SeqCst);
    let o = roll(&s.api, &here, &echo, None).await;
    assert_eq!((o.code, o.stdout.trim()), (Some(0), "db.internal"), "{}", o.stderr);
    assert!(o.stderr.contains("starting from") && !o.stderr.contains(key.as_str().unwrap()), "{}", o.stderr);
    let skipped = roll(&s.api, &here, &["run", "--no-fallback", "--", "true"], None).await;
    assert_ne!(skipped.code, Some(0), "--no-fallback: {}", skipped.stderr);
}

/// A token whose rule reaches only some keys watches those alone: `roll run --watch` restarts
/// when its key changes, and another key's write doesn't move the token's digest, so nothing
/// restarts for it.
#[cfg(unix)]
#[tokio::test]
async fn a_key_scoped_tokens_watch_follows_only_its_keys() {
    use std::time::Duration;
    let s = start().await;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    ok(&s.api, &[], &[&at[..], &["set", "STRIPE_KEY=fake-one", "DB_PASSWORD=fake-pw"]].concat(), None).await;
    let token = ok(&s.api, &[], &["secrets", "-p", "shop", "tokens", "create", "stripe", "--for-env", "production", "--key", "STRIPE_KEY"], None).await.trim().to_string();
    let project = s.projects.list(roll_workspace::Scope::All).unwrap().into_iter().find(|p| p.name == "shop").unwrap().id;
    let url = format!("{}/v1/secrets/projects/{project}/environments/production/digest", s.api);
    let digest = || async {
        let r = reqwest::Client::new().get(&url).bearer_auth(&token).send().await.unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK);
        r.json::<serde_json::Value>().await.unwrap()["digest"].as_str().unwrap().to_string()
    };
    let seen_at = s._dir.path().join("seen");
    let seen = || std::fs::read_to_string(&seen_at).unwrap_or_default();
    let wait_for = |want: &'static str| {
        let seen = &seen;
        async move {
            let started = std::time::Instant::now();
            while seen() != want {
                assert!(started.elapsed() < Duration::from_secs(20), "waited for {want:?}, the command wrote {:?}", seen());
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    let _roll = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
        .args(["run", "-e", "production", "--watch", "--interval", "1", "--no-mask", "--", "sh", "-c", r#"echo "$STRIPE_KEY ${DB_PASSWORD:-none}" >> "$SEEN"; exec sleep 600"#])
        .env("ROLL_API_URL", &s.api)
        .env("ROLL_TOKEN", &token)
        .env("SEEN", &seen_at)
        .env_remove("ROLL_PROJECT")
        .env_remove("ROLL_ENV")
        .env_remove("ROLL_ADMIN_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    wait_for("fake-one none\n").await;
    let before = digest().await;
    ok(&s.api, &[], &[&at[..], &["set", "DB_PASSWORD=fake-pw-2"]].concat(), None).await;
    assert_eq!(digest().await, before, "another key's write moved a key-scoped token's digest");
    ok(&s.api, &[], &[&at[..], &["set", "STRIPE_KEY=fake-two"]].concat(), None).await;
    wait_for("fake-one none\nfake-two none\n").await;
}

/// A Compute Engine metadata server: the instance's identity token for the audience asked, signed
/// by `key` as Google's (a service account's numeric id as the subject), only with
/// `Metadata-Flavor: Google`; and the audiences it was asked for.
async fn fake_gce(key: Arc<Signer>) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    use axum::extract::{Query, State};
    use axum::http::{HeaderMap, StatusCode};
    type Asked = Arc<std::sync::Mutex<Vec<String>>>;
    async fn identity(State((key, asked)): State<(Arc<Signer>, Asked)>, h: HeaderMap, Query(q): Query<std::collections::HashMap<String, String>>) -> (StatusCode, [(&'static str, &'static str); 1], String) {
        if h.get("metadata-flavor").is_none_or(|v| v != "Google") || q.get("format").map(String::as_str) != Some("full") {
            return (StatusCode::FORBIDDEN, [("metadata-flavor", "Google")], String::new());
        }
        let audience = q["audience"].clone();
        asked.lock().unwrap().push(audience.clone());
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let claims = serde_json::json!({ "iss": "https://accounts.google.com", "aud": audience, "sub": "104000000000000000001", "email": "web@fake-project.iam.gserviceaccount.com", "iat": now, "exp": now + 3600 });
        (StatusCode::OK, [("metadata-flavor", "Google")], key.sign(claims))
    }
    let asked = Asked::default();
    let app = axum::Router::new().route("/computeMetadata/v1/instance/service-accounts/default/identity", axum::routing::get(identity)).with_state((key, asked.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (host, asked)
}

/// An ES256 key, as an issuer's.
struct Signer(roll_crypto::ring::signature::EcdsaKeyPair);

impl Signer {
    fn new() -> Signer {
        use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
        let rng = roll_crypto::ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        Signer(EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap())
    }
    fn jwks(&self) -> String {
        use roll_crypto::ring::signature::KeyPair;
        let p = self.0.public_key().as_ref();
        serde_json::json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "x": b64(&p[1..33]), "y": b64(&p[33..65]) }] }).to_string()
    }
    fn sign(&self, claims: serde_json::Value) -> String {
        let signed = format!("{}.{}", b64(serde_json::json!({ "alg": "ES256", "kid": "k1", "typ": "JWT" }).to_string().as_bytes()), b64(claims.to_string().as_bytes()));
        let sig = self.0.sign(&roll_crypto::ring::rand::SystemRandom::new(), signed.as_bytes()).unwrap();
        format!("{signed}.{}", b64(sig.as_ref()))
    }
}

fn b64(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// On a GCE VM, the agent logs in with `ROLL_IDENTITY_KIND=gcp`: the instance's identity token from
/// the metadata server (a fake one at `GCE_METADATA_HOST`), asked for the server's URL as the
/// audience, then serves a folder. Google signs for everyone, so the identity names one service
/// account exactly.
#[tokio::test]
async fn the_local_agent_on_a_gce_vm_logs_in_with_the_metadata_servers_identity_token() {
    let s = start_with(true).await;
    ok(&s.api, &[], &["secrets", "-p", "shop", "-e", "production", "set", "GREETING=fake-hello"], None).await;
    let key = Arc::new(Signer::new());
    let jwks = s._dir.path().join("google-jwks.json");
    std::fs::write(&jwks, key.jwks()).unwrap();
    let add = |subject: &'static str| ["secrets", "-p", "shop", "identities", "add", "gce", "--issuer", "https://accounts.google.com", "--subject", subject, "--jwks", jwks.to_str().unwrap(), "--for-env", "production"];
    assert_ne!(roll(&s.api, &[], &add("1040*"), None).await.code, Some(0), "a shared issuer's subject names one account");
    let made = roll(&s.api, &[], &add("104000000000000000001"), None).await;
    assert_eq!(made.code, Some(0), "{}", made.stderr);
    let id = made.stdout.trim().to_string();
    let (host, asked) = fake_gce(key).await;
    let a = local_agent(&s, &[("ROLL_IDENTITY", &id), ("ROLL_IDENTITY_KIND", "gcp"), ("GCE_METADATA_HOST", &host)], &[]).await;
    let res = reqwest::Client::new().get(format!("{}/secrets/GREETING", a.url)).header("X-Roll-Token", &a.token).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.text().await.unwrap(), "fake-hello");
    assert_eq!(asked.lock().unwrap().first(), Some(&s.api), "the server's URL is the audience");
    assert!(!a.log.lock().unwrap().contains("eyJ"), "no token in the log");
}

/// On bare metal, `roll` exchanges the bootstrap token once for a machine credential kept 0600 in
/// the state directory and logs in with it; the token still set doesn't exchange again, and the
/// machine's later runs (more than its 5 live logins' worth) share the one login kept beside it.
/// Past half its life, the next run replaces it, and the old one stops working.
#[cfg(unix)]
#[tokio::test]
async fn a_bootstrap_token_becomes_a_machine_credential_kept_on_disk_and_replaced_at_half_life() {
    use std::os::unix::fs::PermissionsExt;
    let s = start_with(true).await;
    ok(&s.api, &[], &["secrets", "-p", "shop", "-e", "production", "set", "GREETING=fake-hello"], None).await;
    let id = ok(&s.api, &[], &["secrets", "-p", "shop", "identities", "add", "racks", "--machine", "--for-env", "production"], None).await.trim().to_string();
    let token = ok(&s.api, &[], &["secrets", "-p", "shop", "identities", "bootstrap", &id], None).await.trim().to_string();
    assert!(token.starts_with("rlbt_"));
    let state = s._dir.path().join("state");
    let state_dir = state.to_str().unwrap().to_string();
    let env = [("ROLL_IDENTITY", id.as_str()), ("ROLL_BOOTSTRAP_TOKEN", token.as_str()), ("STATE_DIRECTORY", state_dir.as_str())];
    let get = || ok(&s.api, &env, &["secrets", "-p", "shop", "-e", "production", "get", "GREETING"], None);
    assert_eq!(get().await.trim(), "fake-hello");
    let file = state.join(format!("machine-{id}.json"));
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let kept: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let first = kept["credential"].as_str().unwrap().to_string();
    assert!(first.starts_with("rlmc_") && !kept.to_string().contains(&token), "{kept}");
    assert_eq!(get().await.trim(), "fake-hello", "the same bootstrap token isn't exchanged again");
    let login = kept["login"]["token"].as_str().unwrap_or_else(|| panic!("{kept}")).to_string();
    for _ in 0..7 {
        assert_eq!(get().await.trim(), "fake-hello", "a restart storm shares the machine's login");
    }
    let kept: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(kept["login"]["token"].as_str(), Some(login.as_str()), "one login for every run");

    // Past half its life: the next run replaces it.
    let mut aged = kept.clone();
    aged["refresh_at"] = serde_json::json!(0);
    std::fs::write(&file, aged.to_string()).unwrap();
    assert_eq!(get().await.trim(), "fake-hello");
    let next: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert!(next["credential"].as_str().unwrap() != first && next["refresh_at"].as_i64().unwrap() > 0, "{next}");
    let old = reqwest::Client::new().post(format!("{}/v1/secrets/login", s.api)).json(&serde_json::json!({ "identity": id, "machine": first })).send().await.unwrap();
    assert_eq!(old.status(), 401, "the old one stops");
}

/// The machine credential file is trusted only as this user's own, and only by the server that made
/// it: its directory is made 0700, a file others can write (0666: another local user may have put
/// it there) is refused naming the fix and no value, and with `ROLL_API_URL` moved to another
/// server, neither the credential nor the kept login is sent there.
#[cfg(unix)]
#[tokio::test]
async fn a_machine_credential_file_is_used_only_as_this_users_and_only_with_its_server() {
    use std::os::unix::fs::PermissionsExt;
    let s = start_with(true).await;
    ok(&s.api, &[], &["secrets", "-p", "shop", "-e", "production", "set", "GREETING=fake-hello"], None).await;
    let id = ok(&s.api, &[], &["secrets", "-p", "shop", "identities", "add", "racks", "--machine", "--for-env", "production"], None).await.trim().to_string();
    let token = ok(&s.api, &[], &["secrets", "-p", "shop", "identities", "bootstrap", &id], None).await.trim().to_string();
    let state = s._dir.path().join("state").join("roll");
    let file = state.join("machine.json");
    let file_env = file.to_str().unwrap().to_string();
    let env = [("ROLL_IDENTITY", id.as_str()), ("ROLL_BOOTSTRAP_TOKEN", token.as_str()), ("ROLL_MACHINE_CREDENTIAL_FILE", file_env.as_str())];
    let args = ["secrets", "-p", "shop", "-e", "production", "get", "GREETING"];
    assert_eq!(ok(&s.api, &env, &args, None).await.trim(), "fake-hello");
    assert_eq!(std::fs::metadata(&state).unwrap().permissions().mode() & 0o777, 0o700, "the directory roll made");
    let kept: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let (credential, login) = (kept["credential"].as_str().unwrap().to_string(), kept["login"]["token"].as_str().unwrap_or_else(|| panic!("{kept}")).to_string());

    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
    let o = roll(&s.api, &env, &args, None).await;
    assert!(o.code != Some(0) && o.stderr.contains(&file_env) && o.stderr.contains("chmod 600"), "{}", o.stderr);
    assert!(!o.stderr.contains(&credential) && !o.stderr.contains(&login), "never a value: {}", o.stderr);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();

    // Another server, recording what it's sent.
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other_url = format!("http://{}", other.local_addr().unwrap());
    let heard: Arc<std::sync::Mutex<String>> = Arc::default();
    let h = heard.clone();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut c, _)) = other.accept().await {
            let mut buf = vec![0u8; 64 * 1024];
            let n = c.read(&mut buf).await.unwrap_or(0);
            h.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
            let _ = c.write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
        }
    });
    let o = roll(&other_url, &env, &args, None).await;
    assert!(o.code != Some(0) && o.stderr.contains(&s.api), "refused, naming the server that made it: {}", o.stderr);
    let heard = heard.lock().unwrap().clone();
    assert!(!heard.contains(&credential) && !heard.contains(&login), "nothing of the machine's goes to another server: {heard}");
    assert_eq!(ok(&s.api, &env, &args, None).await.trim(), "fake-hello", "its own server still takes it");
}

/// `roll secrets mount` of shop's production at `env_file` with `token`, once it serves, and its
/// stderr so far (still collected, by the task returned).
#[cfg(unix)]
async fn mount(s: &Server, token: &str, env_file: &std::path::Path, more: &[&str]) -> (tokio::process::Child, Arc<std::sync::Mutex<String>>, tokio::task::JoinHandle<()>) {
    use tokio::io::AsyncBufReadExt;
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
        .args(["secrets", "-p", "shop", "-e", "production", "mount", env_file.to_str().unwrap()])
        .args(more)
        .env("ROLL_API_URL", &s.api)
        .env("ROLL_TOKEN", token)
        .env("XDG_STATE_HOME", s._dir.path().join("state"))
        .env_remove("ROLL_PROJECT")
        .env_remove("ROLL_ENV")
        .env_remove("ROLL_ADMIN_TOKEN")
        .env_remove("ROLL_CACHE_TTL")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = tokio::io::BufReader::new(child.stderr.take().unwrap()).lines();
    let log: Arc<std::sync::Mutex<String>> = Arc::default();
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            log.lock().unwrap().push_str(&format!("{line}\n"));
            if line.contains(" serves production:/") {
                return;
            }
        }
        panic!("the mount exited: {}", log.lock().unwrap());
    })
    .await
    .expect("the mount serves");
    let kept = log.clone();
    let logging = tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            kept.lock().unwrap().push_str(&format!("{line}\n"));
        }
    });
    (child, log, logging)
}

/// A read of a mounted pipe in a thread of its own, with a deadline: an open of a pipe nobody serves
/// blocks.
#[cfg(unix)]
fn read_pipe(path: &std::path::Path) -> impl std::future::Future<Output = String> + use<> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let path = path.to_path_buf();
    std::thread::spawn(move || tx.send(std::fs::read_to_string(path).unwrap()));
    async move { tokio::time::timeout(std::time::Duration::from_secs(10), rx).await.expect("the pipe answers").unwrap() }
}

/// `roll secrets mount .env`: a named pipe (0600), never a file, that each read gets the current
/// values from, a change included, and that's gone once roll refuses the login. The repo's
/// `.gitignore` gains it. No value is logged.
#[cfg(unix)]
#[tokio::test]
async fn a_mounted_env_is_a_pipe_that_follows_changes_and_goes_with_the_login() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let s = start().await;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    // A name that would steer this machine's programs is never served (direnv's `dotenv` and Node's
    // `--env-file` load this file too): left out, and named once on stderr.
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=fake one", "NODE_OPTIONS=--require=/tmp/fake-evil.js"]].concat(), None).await;
    let token = ok(&s.api, &[], &["secrets", "-p", "shop", "tokens", "create", "mount", "--for-env", "production"], None).await.trim().to_string();
    let work = s._dir.path().join("app");
    std::fs::create_dir_all(&work).unwrap();
    assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&work).status().unwrap().success());
    let env_file = work.join(".env");
    let (mut child, log, logging) = mount(&s, &token, &env_file, &[]).await;
    let meta = std::fs::symlink_metadata(&env_file).unwrap();
    assert!(meta.file_type().is_fifo() && meta.permissions().mode() & 0o777 == 0o600);
    assert!(std::fs::read_to_string(work.join(".gitignore")).unwrap().lines().any(|l| l == "/.env"));
    let read = || read_pipe(&env_file);
    assert_eq!(read().await, "GREETING='fake one'\n");
    // stderr comes on a pipe of its own: under load its line can land just after the read.
    let started = std::time::Instant::now();
    while !log.lock().unwrap().contains("NODE_OPTIONS") && started.elapsed() < std::time::Duration::from_secs(10) {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let said = log.lock().unwrap().clone();
    assert!(said.contains("NODE_OPTIONS") && !said.contains("fake-evil"), "{said}");
    ok(&s.api, &[], &[&at[..], &["set", "GREETING=fake-two"]].concat(), None).await;
    let started = std::time::Instant::now();
    loop {
        let text = read().await;
        if text == "GREETING=fake-two\n" {
            break;
        }
        assert_eq!(text, "GREETING='fake one'\n");
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "the change didn't reach the mount: {}", log.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    // A change ends the digest's poll in flight; reading the folder again is refused.
    assert!(s.tokens.lock().unwrap().remove(&token).is_some());
    ok(&s.api, &[], &[&at[..], &["set", "OTHER=fake-three"]].concat(), None).await;
    let status = tokio::time::timeout(std::time::Duration::from_secs(20), child.wait()).await.expect("the mount stops").unwrap();
    // Everything it printed before it exited, to the end of its stderr.
    tokio::time::timeout(std::time::Duration::from_secs(10), logging).await.expect("its stderr ends").unwrap();
    let log = log.lock().unwrap().clone();
    assert!(!status.success() && log.contains("refused") && !log.contains("fake"), "{log}");
    assert!(std::fs::symlink_metadata(&env_file).is_err(), "the pipe is removed");
}

/// Readers that open a mounted `.env` together, while roll is slow to answer (two apps `turbo dev`
/// starts in one directory), each get a whole copy, not part of one shared copy. A read roll doesn't
/// answer (`--ttl 0`: no copy kept) gets a line that says why, never values.
#[cfg(unix)]
#[tokio::test]
async fn a_mounts_readers_each_get_a_whole_copy_and_a_read_roll_doesnt_answer_says_so() {
    use std::sync::atomic::Ordering;
    let s = start().await;
    let at = ["secrets", "-p", "shop", "-e", "production"];
    let keys: Vec<String> = (0..40).map(|i| format!("KEY_{i:02}=fake-value-{i:02}")).collect();
    ok(&s.api, &[], &[&at[..], &["set"], &keys.iter().map(String::as_str).collect::<Vec<_>>()[..]].concat(), None).await;
    let whole: String = keys.iter().map(|k| format!("{k}\n")).collect();
    let token = ok(&s.api, &[], &["secrets", "-p", "shop", "tokens", "create", "mount", "--for-env", "production"], None).await.trim().to_string();
    let env_file = s._dir.path().join(".env");
    let (_child, log, _logging) = mount(&s, &token, &env_file, &["--ttl", "0"]).await;
    // Each read takes 300 ms at roll; the others open while the first is being served. Each opens
    // once the mount has put a new pipe at the path for the one before (two opens before that share
    // a pipe, as docs/secrets.md says; a busy machine can take longer than any fixed pause).
    s.polls.values_slow.store(300, Ordering::SeqCst);
    let pipe_id = || std::fs::symlink_metadata(&env_file).map(|m| std::os::unix::fs::MetadataExt::ino(&m)).ok();
    let mut reads = Vec::new();
    for _ in 0..4 {
        let before = pipe_id();
        reads.push(read_pipe(&env_file));
        let started = std::time::Instant::now();
        while pipe_id() == before {
            assert!(started.elapsed() < std::time::Duration::from_secs(10), "the mount puts a new pipe at the path: {}", log.lock().unwrap());
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
    for text in futures::future::join_all(reads).await {
        assert_eq!(text, whole, "{}", log.lock().unwrap());
    }
    s.polls.values_slow.store(0, Ordering::SeqCst);
    s.polls.values_down.store(true, Ordering::SeqCst);
    let text = read_pipe(&env_file).await;
    assert!(text.starts_with("# roll secrets mount: reading production:/") && text.ends_with("; no values this read\n") && text.lines().count() == 1 && !text.contains("fake"), "{text}");
    // The mount says so on stderr too.
    let started = std::time::Instant::now();
    while !log.lock().unwrap().contains("; no values this read") {
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{}", log.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!log.lock().unwrap().contains("fake"), "{}", log.lock().unwrap());
}

/// `envs rm` says what a delete would do before it's confirmed, and what the server did: a
/// protected environment with approvals opens a change request; another is kept for the window
/// and `envs recover` brings it back (`recover` lists it apart from projects).
#[tokio::test]
async fn envs_rm_previews_and_says_what_happened_and_envs_recover_brings_one_back() {
    let Server { api, .. } = start().await;
    ok(&api, &[], &["secrets", "-p", "shop", "-e", "staging", "set", "HOST=db.internal"], None).await;
    ok(&api, &[], &["secrets", "-p", "shop", "envs", "protect", "production", "--approvals", "1"], None).await;
    let unconfirmed = roll(&api, &[], &["secrets", "-p", "shop", "envs", "rm", "production"], None).await;
    assert!(unconfirmed.code != Some(0) && unconfirmed.stderr.contains("Deleting production") && unconfirmed.stderr.contains("--yes"), "{}", unconfirmed.stderr);
    let requested = ok(&api, &[], &["secrets", "-p", "shop", "envs", "rm", "production", "--yes"], None).await;
    assert!(requested.contains("Opened change request") && requested.contains("1 approval"), "{requested}");
    let kept = ok(&api, &[], &["secrets", "-p", "shop", "envs", "rm", "staging"], None).await;
    assert!(kept.contains("kept until") && kept.contains("roll secrets envs recover staging"), "{kept}");
    let listed = ok(&api, &[], &["secrets", "recover"], None).await;
    assert!(listed.contains("Deleted environments") && listed.contains("shop/staging"), "{listed}");
    ok(&api, &[], &["secrets", "-p", "shop", "envs", "recover", "staging"], None).await;
    assert!(ok(&api, &[], &["secrets", "-p", "shop", "-e", "staging", "get", "HOST"], None).await.contains("db.internal"));
}

/// `purge` and a shorter `retention` destroy history: off a terminal (a script, CI) they refuse
/// without `--yes`, saying what they'd destroy, and go ahead with it; a longer retention just goes.
#[tokio::test]
async fn purge_and_a_shorter_retention_refuse_off_a_terminal_without_yes() {
    let Server { api, .. } = start().await;
    let at = ["secrets", "-p", "shop", "-e", "staging"];
    let run = |rest: &'static [&'static str]| [&at[..], rest].concat();
    ok(&api, &[], &run(&["set", "FAKE_KEY=fake-one"]), None).await;
    ok(&api, &[], &run(&["set", "FAKE_KEY=fake-two"]), None).await;
    let refused = roll(&api, &[], &run(&["purge", "FAKE_KEY"]), None).await;
    assert!(refused.code != Some(0) && refused.stderr.contains("destroys 1 older value of FAKE_KEY") && refused.stderr.contains("--yes"), "{}", refused.stderr);
    assert!(!refused.stderr.contains("fake-one"), "{}", refused.stderr);
    assert!(ok(&api, &[], &run(&["purge", "FAKE_KEY", "--yes"]), None).await.contains("Destroyed 1 older value of FAKE_KEY"));
    let refused = roll(&api, &[], &run(&["retention", "30"]), None).await;
    assert!(refused.code != Some(0) && refused.stderr.contains("past 30 days") && refused.stderr.contains("--yes"), "{}", refused.stderr);
    assert!(ok(&api, &[], &run(&["retention", "30", "--yes"]), None).await.contains("after 30 days"));
    assert!(ok(&api, &[], &run(&["retention", "60"]), None).await.contains("after 60 days"));
}

/// A fake vendor API on a local port, answering only `Bearer <token>`.
async fn fake_api(token: &'static str, routes: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let auth = move |req: axum::extract::Request, next: axum::middleware::Next| async move {
        use axum::response::IntoResponse;
        if req.headers().get("authorization").and_then(|v| v.to_str().ok()) != Some(format!("Bearer {token}").as_str()) {
            return axum::http::StatusCode::UNAUTHORIZED.into_response();
        }
        next.run(req).await
    };
    let app = routes.layer(axum::middleware::from_fn(auth));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    host
}

type Q = axum::extract::Query<std::collections::HashMap<String, String>>;

/// Doppler's raw values (fake answering its documented shape): a reference to another config
/// arrives as roll's reference to the environment that config is mapped to, so it follows it; one
/// to a config that isn't imported comes in as its computed value, said by name, never by value.
#[tokio::test]
async fn doppler_references_arrive_as_references_to_the_mapped_environment() {
    use serde_json::json;
    let Server { api, _dir: _d, .. } = start().await;
    let doppler = fake_api(
        "dp.st.fake",
        axum::Router::new().route(
            "/v3/configs/config/secrets",
            axum::routing::get(|axum::extract::Query(q): Q| async move {
                let s = |raw: &str, computed: &str, note: &str| json!({ "raw": raw, "computed": computed, "note": note, "rawVisibility": { "type": "masked" } });
                axum::Json(match q["config"].as_str() {
                    "dev" => json!({ "secrets": { "HOST": s("fake-dev-host", "fake-dev-host", "the dev database"), "DOPPLER_CONFIG": s("dev", "dev", "") } }),
                    _ => json!({ "secrets": { "DB_HOST": s("${dev.HOST}", "fake-dev-host", ""), "MIXED": s("x-${stg.TOKEN}", "x-fake-staged-token", "") } }),
                })
            }),
        ),
    )
    .await;
    let env = [("DOPPLER_API_HOST", doppler.as_str()), ("DOPPLER_TOKEN", "dp.st.fake")];
    let o = roll(&api, &env, &["secrets", "-p", "shop", "import", "--from", "doppler", "--source", "shop", "--map", "dev=development,prd=production"], None).await;
    assert_eq!(o.code, Some(0), "{}{}", o.stdout, o.stderr);
    assert!(o.stdout.contains("dev → development: 1 value") && o.stdout.contains("prd → production: 2 values"), "{}", o.stdout);
    assert!(o.stderr.contains("MIXED") && o.stderr.contains("stg isn't imported"), "{}", o.stderr);
    assert!(!format!("{}{}", o.stdout, o.stderr).contains("fake-"), "no value printed: {}{}", o.stdout, o.stderr);

    let at = |e: &'static str| ["secrets", "-p", "shop", "-e", e];
    let raw = ok(&api, &[], &[&at("production")[..], &["get", "DB_HOST", "--raw"]].concat(), None).await;
    assert_eq!(raw.trim(), "${development.HOST}");
    ok(&api, &[], &[&at("development")[..], &["set", "HOST=fake-moved-host"]].concat(), None).await;
    let follows = ok(&api, &[], &[&at("production")[..], &["get", "DB_HOST"]].concat(), None).await;
    assert_eq!(follows.trim(), "fake-moved-host", "it follows development");
    let flat = ok(&api, &[], &[&at("production")[..], &["get", "MIXED", "--raw"]].concat(), None).await;
    assert_eq!(flat.trim(), "x-fake-staged-token");
    let listed = ok(&api, &[], &[&["--json"][..], &at("development")[..], &["ls"]].concat(), None).await;
    assert!(listed.contains("the dev database") && !listed.contains("DOPPLER_CONFIG"), "Doppler's note is the key's comment: {listed}");
}

/// A whole Infisical project (fake answering its documented shapes): `--dry-run` prints the tree
/// and writes nothing, never a value; then `--all-environments --recursive` brings both
/// environments with their nested folders, references, comments and secret imports.
#[tokio::test]
async fn infisical_brings_a_whole_project_with_its_folders_and_a_dry_run_writes_nothing() {
    use serde_json::json;
    let Server { api, _dir: _d, .. } = start().await;
    let infisical = fake_api(
        "st.fake-infisical",
        axum::Router::new()
            .route("/api/v1/projects/ws-fake", axum::routing::get(|| async { axum::Json(json!({ "project": { "environments": [{ "slug": "dev", "name": "Development" }, { "slug": "qa", "name": "QA" }] } })) }))
            .route(
                "/api/v2/folders",
                axum::routing::get(|axum::extract::Query(q): Q| async move {
                    let names: &[&str] = match q["path"].as_str() {
                        "/" => &["api"],
                        "/api" => &["db"],
                        _ => &[],
                    };
                    axum::Json(json!({ "folders": names.iter().map(|n| json!({ "id": n, "name": n })).collect::<Vec<_>>() }))
                }),
            )
            .route(
                "/api/v3/secrets/raw",
                axum::routing::get(|axum::extract::Query(q): Q| async move {
                    assert_eq!(q["expandSecretReferences"], "false", "raw values");
                    let s = |k: &str, v: &str, comment: &str| json!({ "secretKey": k, "secretValue": v, "secretComment": comment, "type": "shared" });
                    let list = match (q["environment"].as_str(), q["secretPath"].as_str()) {
                        ("dev", "/") => vec![s("REGION", "fake-region-1", "where it runs")],
                        ("dev", "/api") => vec![s("API_URL", "https://fake-api.example", "")],
                        ("dev", "/api/db") => vec![s("PASS", "fake-dev-pass", ""), json!({ "secretKey": "PASS", "secretValue": "fake-personal", "type": "personal" })],
                        ("qa", "/api") => vec![s("QA_URL", "https://fake-qa.example", "")],
                        ("qa", "/api/db") => vec![s("DB_PASS", "${dev.api.db.PASS}", "")],
                        _ => vec![],
                    };
                    axum::Json(json!({ "secrets": list }))
                }),
            )
            .route(
                "/api/v2/secret-imports",
                axum::routing::get(|axum::extract::Query(q): Q| async move {
                    let list = match (q["environment"].as_str(), q["path"].as_str()) {
                        ("qa", "/") => json!([
                            { "id": "i1", "position": 1, "importPath": "/", "importEnv": { "slug": "dev", "name": "Development", "id": "e1" }, "isReplication": false },
                            { "id": "i2", "position": 2, "importPath": "/api", "importEnv": { "slug": "dev", "name": "Development", "id": "e1" }, "isReplication": true }
                        ]),
                        _ => json!([]),
                    };
                    axum::Json(json!({ "message": "ok", "secretImports": list }))
                }),
            ),
    )
    .await;
    let env = [("INFISICAL_API_URL", infisical.as_str()), ("INFISICAL_TOKEN", "st.fake-infisical")];
    let import = |extra: &'static [&'static str]| [&["secrets", "-p", "shop", "import", "--from", "infisical", "--source", "ws-fake", "--all-environments", "--recursive", "--map", "dev=development", "--create-environments"][..], extra].concat();

    let dry = roll(&api, &env, &import(&["--dry-run"]), None).await;
    assert_eq!(dry.code, Some(0), "{}{}", dry.stdout, dry.stderr);
    for want in ["dev → development", "qa → qa (new)", "/api/db: 1 key", "DB_PASS  (references development.api.db.PASS)", "REGION  (with its comment)", "imports development:/", "left out: the import of dev:/api: a replication", "Dry run: nothing imported (5 keys in 6 folders of 2 environments)"] {
        assert!(dry.stdout.contains(want), "{want}: {}", dry.stdout);
    }
    assert!(!format!("{}{}", dry.stdout, dry.stderr).contains("fake-"), "no value printed: {}{}", dry.stdout, dry.stderr);
    let envs = ok(&api, &[], &["secrets", "-p", "shop", "envs", "ls"], None).await;
    assert!(!envs.contains("qa"), "no environment made: {envs}");
    let nothing = roll(&api, &[], &["secrets", "-p", "shop", "-e", "development", "get", "REGION"], None).await;
    assert_ne!(nothing.code, Some(0), "nothing written: {}", nothing.stdout);

    let o = roll(&api, &env, &import(&[]), None).await;
    assert_eq!(o.code, Some(0), "{}{}", o.stdout, o.stderr);
    assert!(o.stdout.contains("Created qa") && !format!("{}{}", o.stdout, o.stderr).contains("fake-"), "{}{}", o.stdout, o.stderr);
    let get = |e: &'static str, path: &'static str, key: &'static str, raw: bool| {
        let args = [&["secrets", "-p", "shop", "-e", e, "--path", path, "get", key][..], if raw { &["--raw"][..] } else { &[][..] }].concat();
        let api = api.clone();
        async move { ok(&api, &[], &args, None).await.trim().to_string() }
    };
    assert_eq!(get("development", "/api", "API_URL", false).await, "https://fake-api.example");
    assert_eq!(get("development", "/api/db", "PASS", false).await, "fake-dev-pass", "the shared value, not a personal override");
    assert_eq!(get("qa", "/api", "QA_URL", false).await, "https://fake-qa.example");
    assert_eq!(get("qa", "/api/db", "DB_PASS", true).await, "${development.api.db.PASS}");
    assert_eq!(get("qa", "/api/db", "DB_PASS", false).await, "fake-dev-pass");
    // qa's root imports development's, as Infisical's did.
    let region = ok(&api, &[], &["run", "-p", "shop", "-e", "qa", "--allow-unresolved", "--no-mask", "--", "sh", "-c", "echo $REGION"], None).await;
    assert_eq!(region.trim(), "fake-region-1");
    let listed = ok(&api, &[], &["--json", "secrets", "-p", "shop", "-e", "development", "ls"], None).await;
    assert!(listed.contains("where it runs"), "Infisical's comment is the key's comment: {listed}");
}

/// A public CA that takes one Cloudflare token and orders nothing (the API tests order).
struct TokenOnlyCa(std::sync::Mutex<Vec<String>>);

impl roll_secrets::public_certs::PublicCa for TokenOnlyCa {
    fn allows(&self, directory: &str) -> bool {
        roll_secrets::public_certs::PUBLIC_CAS.contains(&directory)
    }
    fn check(&self, dns: &roll_secrets::public_certs::DnsCredential, _: &[String]) -> Result<(), String> {
        let roll_secrets::public_certs::DnsCredential::Cloudflare(token) = dns else { return Err("Route 53: no".into()) };
        self.0.lock().unwrap().push(token.expose().to_string());
        if token.expose() == "cf-token-from-stdin" { Ok(()) } else { Err("Cloudflare: find zone: HTTP 401".into()) }
    }
    fn zones(&self, _: &roll_secrets::public_certs::DnsCredential, _: &[String]) -> Result<Vec<String>, String> {
        Err("not in this test".into())
    }
    fn order(&self, _: roll_secrets::public_certs::Order<'_>) -> Result<roll_secrets::public_certs::Ordered, String> {
        Err("not in this test".into())
    }
    fn revoke(&self, _: roll_secrets::public_certs::Revoke<'_>) -> Result<roll_secrets::public_certs::RevokeReason, String> {
        Err("not in this test".into())
    }
}

/// `roll secrets public-certs`: the DNS credential comes on stdin and is never printed, a renewal
/// past the caps says when the next may come, and the registration goes by name.
#[tokio::test]
async fn public_certs_take_the_dns_credential_on_stdin_and_say_the_renewal_caps() {
    let s = start().await;
    let ca = Arc::new(TokenOnlyCa(Default::default()));
    s.secrets.set_public_ca(ca.clone());
    let api = s.api.as_str();
    let at = ["secrets", "-p", "shop", "public-certs"];
    let run = |more: &'static [&'static str]| [&at[..], more].concat();
    let added = ok(api, &[], &run(&["add", "web", "--domain", "www.example.com", "--domain", "*.example.com", "--dns", "cloudflare"]), Some("cf-token-from-stdin\n")).await;
    assert!(added.contains("Registered web") && !added.contains("cf-token"), "{added}");
    assert_eq!(*ca.0.lock().unwrap(), ["cf-token-from-stdin"], "the token from stdin, checked before it's kept");
    let listed = ok(api, &[], &run(&["ls"]), None).await;
    assert!(listed.contains("web") && listed.contains("pending") && listed.contains("www.example.com,*.example.com") && !listed.contains("cf-token"), "{listed}");
    ok(api, &[], &run(&["renew", "web"]), None).await;
    let held = roll(api, &[], &run(&["renew", "web"]), None).await;
    assert!(held.code != Some(0) && held.stderr.contains("ask again after"), "{}", held.stderr);
    let shown = ok(api, &[], &run(&["show", "web"]), None).await;
    assert!(shown.contains("renewals held until") && shown.contains("1 of 3"), "{shown}");
    ok(api, &[], &run(&["rm", "web"]), None).await;
    assert_eq!(ok(api, &[], &run(&["ls"]), None).await.trim(), "");
}

/// The CLI follows no redirect (the 74th review): a 307 from what answers as rolld (a proxy, an
/// ingress) is an error naming it, and nothing reaches where it points, the value never sent again.
#[tokio::test]
async fn a_redirect_from_rolld_is_refused_and_nothing_reaches_its_target() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let serve = |app: axum::Router| async move {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        url
    };
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    let target = serve(axum::Router::new().fallback(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        async { "[]" }
    }))
    .await;
    let api = serve(axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let to = format!("{target}{uri}");
        async move { (axum::http::StatusCode::TEMPORARY_REDIRECT, [(axum::http::header::LOCATION, to)]) }
    }))
    .await;
    let o = roll(&api, &[("ROLL_ADMIN_TOKEN", "fake-admin-token")], &["secrets", "-p", "shop", "-e", "production", "set", "API_KEY=fake-Zx9qL2vR7mTk4WbN"], None).await;
    assert!(o.code != Some(0) && o.stderr.contains("307 Temporary Redirect") && o.stderr.contains("roll doesn't follow redirects"), "{}", o.stderr);
    assert!(!o.stderr.contains("fake-Zx9q"), "{}", o.stderr);
    assert_eq!(hits.load(Ordering::SeqCst), 0, "a redirect's target got a request");
}

/// `roll ssh` (the 74th review): the session's key goes with roll however it ends; SIGTERM while
/// ssh runs leaves no `roll-ssh-*` directory, and roll ends as ssh did.
#[cfg(unix)]
#[tokio::test]
async fn roll_ssh_ended_by_sigterm_leaves_no_key_behind() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;
    use std::time::Duration;
    let s = start().await;
    ok(&s.api, &[], &["secrets", "-p", "shop", "-e", "production", "set", "SSH_CERT=ssh-ed25519-cert-v01@openssh.com AAAAfake", "SSH_KEY=fake-private-key"], None).await;
    let dir = tempfile::tempdir().unwrap();
    let (bin, tmp, started) = (dir.path().join("bin"), dir.path().join("tmp"), dir.path().join("started"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(bin.join("ssh"), "#!/bin/sh\ntouch \"$STARTED\"\nexec sleep 30\n").unwrap();
    std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut roll = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
        .args(["ssh", "-p", "shop", "-e", "production", "--", "deploy@fake-host"])
        .env("ROLL_API_URL", &s.api)
        .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
        .env("TMPDIR", &tmp)
        .env("STARTED", &started)
        .env_remove("ROLL_TOKEN")
        .env_remove("ROLL_ADMIN_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let begun = std::time::Instant::now();
    while !started.exists() {
        assert!(begun.elapsed() < Duration::from_secs(20), "ssh never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let left = || std::fs::read_dir(&tmp).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("roll-ssh-")).count();
    assert_eq!(left(), 1, "the key is there while ssh runs");
    // SAFETY: kill(2) on the roll process this test started.
    unsafe { libc::kill(roll.id().unwrap() as libc::pid_t, libc::SIGTERM) };
    let status = tokio::time::timeout(Duration::from_secs(10), roll.wait()).await.expect("roll exits with ssh").unwrap();
    assert_eq!(status.signal(), Some(libc::SIGTERM));
    assert_eq!(left(), 0, "the key outlived roll");
}

/// `roll run --watch` (the 74th review): a restart ends the dynamic credential it replaced once the
/// command holding it has stopped, and the command's end ends the last one.
#[cfg(unix)]
#[tokio::test]
async fn roll_run_watch_revokes_the_leases_a_restart_replaced_and_its_last_at_the_end() {
    use std::time::Duration;
    let s = start().await;
    let prj = s.projects.list(roll_workspace::Scope::All).unwrap().into_iter().find(|p| p.name == "shop").unwrap().id;
    let http = reqwest::Client::new();
    let placed = http.put(format!("{}/v1/workspace/projects/{prj}/resources/bucket/k1", s.api)).json(&serde_json::json!({ "x": 0, "y": 0 })).send().await.unwrap();
    assert!(placed.status().is_success(), "{}", placed.text().await.unwrap());
    let link = serde_json::json!({ "link": { "kind": "bucket", "ref": "k1", "field": "secret", "mode": "dynamic" } });
    let linked = http.put(format!("{}/v1/secrets/projects/{prj}/environments/production/secrets/API_KEY", s.api)).json(&link).send().await.unwrap();
    assert!(linked.status().is_success(), "{}", linked.text().await.unwrap());
    let seen_at = s._dir.path().join("seen");
    let lines = || std::fs::read_to_string(&seen_at).unwrap_or_default().lines().count();
    let wait_for = |n: usize| async move {
        let begun = std::time::Instant::now();
        while lines() < n {
            assert!(begun.elapsed() < Duration::from_secs(20), "waited for start {n}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let leases = || s.secrets.leases(&prj, &roll_secrets::Caller::operator()).unwrap();
    let live = || leases().iter().filter(|l| l.revoked_at.is_none()).count();
    let script = r#"trap 'exit 0' TERM; echo "$API_KEY" >> "$SEEN"; while :; do sleep 0.05; done"#;
    let mut roll = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
        .args(["run", "-p", "shop", "-e", "production", "--watch", "--interval", "1", "--no-mask", "--", "sh", "-c", script])
        .env("ROLL_API_URL", &s.api)
        .env("SEEN", &seen_at)
        .env_remove("ROLL_TOKEN")
        .env_remove("ROLL_ADMIN_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    wait_for(1).await;
    assert_eq!((leases().len(), live()), (1, 1));
    ok(&s.api, &[], &["secrets", "-p", "shop", "-e", "production", "set", "OTHER=moved"], None).await;
    wait_for(2).await;
    assert_eq!((leases().len(), live()), (2, 1), "the replaced credential's lease is revoked");
    // SAFETY: kill(2) on the roll process this test started.
    unsafe { libc::kill(roll.id().unwrap() as libc::pid_t, libc::SIGTERM) };
    let status = tokio::time::timeout(Duration::from_secs(10), roll.wait()).await.expect("roll exits with its command").unwrap();
    assert_eq!(status.code(), Some(0));
    assert_eq!(live(), 0, "the last credential's lease ends with the command");
}

/// `roll run --watch` renews a lease at two thirds of the life the answer says it has left, and a
/// renewal that fails is tried again soon, before the lease ends, not at the next 10-minute tick.
/// One that's refused (409: it can't be extended, as a GitHub App's token can't) reads the folder
/// again for a new credential and restarts the command with it, before the old one ends.
#[cfg(unix)]
#[tokio::test]
async fn roll_run_watch_renews_before_the_end_after_a_failed_renewal() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    let s = start().await;
    let prj = s.projects.list(roll_workspace::Scope::All).unwrap().into_iter().find(|p| p.name == "shop").unwrap().id;
    let http = reqwest::Client::new();
    let placed = http.put(format!("{}/v1/workspace/projects/{prj}/resources/bucket/k1", s.api)).json(&serde_json::json!({ "x": 0, "y": 0 })).send().await.unwrap();
    assert!(placed.status().is_success(), "{}", placed.text().await.unwrap());
    let link = serde_json::json!({ "link": { "kind": "bucket", "ref": "k1", "field": "secret", "mode": "dynamic" } });
    let linked = http.put(format!("{}/v1/secrets/projects/{prj}/environments/production/secrets/API_KEY", s.api)).json(&link).send().await.unwrap();
    assert!(linked.status().is_success(), "{}", linked.text().await.unwrap());
    // The lease ends 9 s after the read (as the answer says): renewed at 6 s, which fails once.
    s.polls.lease_ends_in.store(9000, Ordering::SeqCst);
    s.polls.renewals_failing.store(1, Ordering::SeqCst);
    let seen = tempfile::NamedTempFile::new().unwrap();
    let mut roll = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
        .args(["run", "-p", "shop", "-e", "production", "--watch", "--interval", "1", "--no-mask", "--", "sh", "-c", r#"echo "$API_KEY" >> "$SEEN"; trap 'exit 0' TERM; while :; do sleep 0.05; done"#])
        .env("SEEN", seen.path())
        .env("ROLL_API_URL", &s.api)
        .env_remove("ROLL_TOKEN")
        .env_remove("ROLL_ADMIN_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let begun = std::time::Instant::now();
    while s.polls.renewals.lock().unwrap().len() < 2 {
        assert!(begun.elapsed() < Duration::from_secs(30), "renewals: {:?}", s.polls.renewals.lock().unwrap());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let end = s.polls.lease_ends.lock().unwrap()[0];
    let renewals = s.polls.renewals.lock().unwrap().clone();
    assert_eq!(renewals.iter().map(|r| r.1).collect::<Vec<_>>(), [503, 200]);
    assert!(renewals[0].0 >= end - 9000 + 5000, "renewed at two thirds of its life, not at once: {renewals:?}, ending {end}");
    assert!(renewals[1].0 < end, "tried again before the lease ended: {renewals:?}, ending {end}");
    // The next renewal is refused: the watch reads again, gets a new credential, and restarts the
    // command with it.
    s.polls.renewals_refused.store(1, Ordering::SeqCst);
    let keys = || std::fs::read_to_string(seen.path()).unwrap_or_default().lines().map(str::to_string).collect::<Vec<_>>();
    while keys().len() < 2 {
        assert!(begun.elapsed() < Duration::from_secs(45), "renewals: {:?}, keys seen: {}", s.polls.renewals.lock().unwrap(), keys().len());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let renewals = s.polls.renewals.lock().unwrap().clone();
    assert_eq!(renewals.iter().map(|r| r.1).collect::<Vec<_>>(), [503, 200, 409], "{renewals:?}");
    let keys = keys();
    assert!(!keys[0].is_empty() && keys[0] != keys[1], "a new credential, not the refused one");
    assert!(s.polls.lease_ends.lock().unwrap().len() >= 2, "a new lease from the new read");
    // SAFETY: kill(2) on the roll process this test started.
    unsafe { libc::kill(roll.id().unwrap() as libc::pid_t, libc::SIGTERM) };
    let status = tokio::time::timeout(Duration::from_secs(10), roll.wait()).await.expect("roll exits with its command").unwrap();
    assert_eq!(status.code(), Some(0));
}
