//! roll-access on a fleet: two nodes (`Access`) on one database, as rolld runs them (SQLite here,
//! Postgres with `ROLL_CODE_TEST_DATABASE`). One test per flow that crosses nodes: an approval
//! decided on another node, the MCP Events signing key, an audit sink's batches, the audit log's
//! chain.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::routing::delete;
use http_body_util::BodyExt;
use roll_access::{Access, Config, Resolvers};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use tower::ServiceExt;

const OPERATOR: &str = "operator-token-0123456789abcdef-0123";
const SECRET: &str = "deployment-key-0123456789abcdef-0123";

/// One node: its `Access` on the shared database, rolld's gate in front of `/v1/access` and a
/// stand-in for Postgres's `DELETE /v1/projects/{id}`, and how many times that ran here.
struct Node {
    access: Arc<Access>,
    router: Router,
    ran: Arc<AtomicUsize>,
}

/// The shared database, at `dir` (the same data on every open).
fn db(dir: &std::path::Path) -> code_sql::Db {
    code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("access.db")), "access").unwrap()
}

fn node(dir: &std::path::Path) -> Node {
    let config = Config {
        locked: true,
        approval_wait: std::time::Duration::from_secs(30),
        audit_key: roll_access::audit_chain::AuditKey::new(SECRET),
        events_key: roll_access::events_key::EventsKey::new(SECRET),
        ..Config::default()
    };
    let access = Access::with_db(db(dir), config, Resolvers::default()).unwrap();
    let ran = Arc::new(AtomicUsize::new(0));
    let rules = vec![roll_auth::Rule { route: "/v1/access", access: roll_auth::Access::User("a user's own tokens") }];
    let gate = roll_auth::Gate::new(Some(roll_auth::AdminToken::new(OPERATOR).unwrap()), rules);
    gate.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(access.clone())));
    let here = ran.clone();
    let router = Router::new()
        .route(
            "/v1/projects/{id}",
            delete(move || {
                here.fetch_add(1, SeqCst);
                async { axum::Json(json!({})) }
            }),
        )
        .merge(roll_access::api::router(access.clone()))
        .layer(axum::middleware::from_fn_with_state(gate, roll_auth::check));
    Node { access, router, ran }
}

impl Node {
    async fn call(&self, token: &str, method: Method, path: &str, body: Option<Value>, approval: Option<&str>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path).header("authorization", format!("Bearer {token}")).header("content-type", "application/json");
        if let Some(id) = approval {
            req = req.header("x-roll-approval", id);
        }
        let resp = self.router.clone().oneshot(req.body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
}

/// A request held on node A waits there; a person approving it on node B lets it through on A,
/// once: it ran on A only, and the same approval sent to B is spent.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_held_on_one_node_and_approved_on_another_runs_once() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (Arc::new(node(dir.path())), node(dir.path()));
    let made = json!({ "name": "agent", "rules": [{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }] });
    let (s, out) = a.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(made), None).await;
    assert_eq!(s, StatusCode::CREATED, "{out}");
    let token = out["token"].as_str().unwrap().to_string();

    let held = {
        let (a, token) = (a.clone(), token.clone());
        tokio::spawn(async move { a.call(&token, Method::DELETE, "/v1/projects/pa", None, None).await })
    };
    // B sees it waiting (one database), and a person approves it there.
    let mut id = None;
    for _ in 0..500 {
        id = b.access.store.approvals(Some("pending"), None, 10).unwrap().pop().map(|p| p.id);
        if id.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let id = id.expect("the held request's approval");
    assert_eq!(b.access.decide(&id, true, "operator", None, None).unwrap().state, "approved");
    let (s, out) = held.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!((a.ran.load(SeqCst), b.ran.load(SeqCst)), (1, 0), "ran once, on the node that held it");
    let (s, out) = b.call(&token, Method::DELETE, "/v1/projects/pa", None, Some(&id)).await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_used")), "{out}");
    assert_eq!((a.ran.load(SeqCst), b.ran.load(SeqCst)), (1, 0));
}

/// Both nodes sweep the MCP Events signing key at once at start: one key is made and published,
/// and both sign with it.
#[test]
fn the_events_key_swept_from_two_nodes_publishes_one_key() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (node(dir.path()).access, node(dir.path()).access);
    let both = Arc::new(std::sync::Barrier::new(2));
    let sweeps: Vec<_> = [a.clone(), b.clone()]
        .into_iter()
        .map(|n| {
            let both = both.clone();
            std::thread::spawn(move || {
                both.wait();
                n.sweep_events_key(roll_access::events_key::ROTATE_DAYS).unwrap();
            })
        })
        .collect();
    for s in sweeps {
        s.join().unwrap();
    }
    let keys = |n: &Access| n.events_signing_keys().unwrap().unwrap()["keys"].as_array().unwrap().iter().map(|k| k["kid"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let published = keys(&a);
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(keys(&b), published);
    assert_eq!((a.events_signer().unwrap().unwrap().kid, b.events_signer().unwrap().unwrap().kid), (published[0].clone(), published[0].clone()));
}

/// A SIEM that records each batch's rows, and takes a moment to answer (so two nodes overlap).
#[derive(Default)]
struct Siem(std::sync::Mutex<Vec<Vec<String>>>);

impl roll_access::sinks::SinkTransport for Siem {
    fn check(&self, _url: &str) -> Result<(), String> {
        Ok(())
    }
    fn seal(&self, id: &str, secret: &str) -> Result<String, String> {
        Ok(format!("{id}|{secret}"))
    }
    fn open(&self, id: &str, sealed: &str) -> Result<String, String> {
        sealed.strip_prefix(&format!("{id}|")).map(str::to_string).ok_or_else(|| "sealed for another sink".into())
    }
    fn post(&self, _url: String, _headers: Vec<(String, String)>, body: Vec<u8>) -> futures::future::BoxFuture<'static, Result<Vec<u8>, String>> {
        let body: Value = serde_json::from_slice(&body).unwrap();
        self.0.lock().unwrap().push(body["events"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_string()).collect());
        Box::pin(async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            Ok(Vec::new())
        })
    }
}

/// Both nodes sweep an audit sink at once: its batch goes once, from one of them, and nothing goes
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn two_nodes_sweeping_a_sink_send_its_batch_once() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (node(dir.path()).access, node(dir.path()).access);
    let siem = Arc::new(Siem::default());
    for n in [&a, &b] {
        let _ = n.sinks.set(siem.clone());
    }
    let new = roll_access::sinks::NewSink { url: "https://siem.example/roll".into(), from_start: true, kind: Default::default(), headers: Default::default() };
    a.create_sink(new, "operator").unwrap();
    let now = code_sql::now_ms();
    for i in 0..5 {
        a.store.audit(&row(i, now - 60_000 + i));
    }
    let (x, y) = tokio::join!(a.sweep_sinks(), b.sweep_sinks());
    let (x, y) = (x.unwrap(), y.unwrap());
    assert_eq!((x.0 + y.0, x.1 + y.1), (1, 0), "{x:?} {y:?}");
    let (x, y) = tokio::join!(a.sweep_sinks(), b.sweep_sinks());
    assert_eq!((x.unwrap(), y.unwrap()), ((0, 0), (0, 0)), "nothing twice");
    let sent = siem.0.lock().unwrap().clone();
    assert_eq!(sent, [(0..5).map(|i| format!("aud_{i:03}")).collect::<Vec<_>>()]);
}

/// Both nodes write audit rows at once (each its own writer), and one signs a digest: the chain
/// holds every row once, in one order, and verifies.
#[test]
fn chain_appends_from_two_writers_verify() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (node(dir.path()).access, node(dir.path()).access);
    let now = code_sql::now_ms();
    let both = Arc::new(std::sync::Barrier::new(2));
    let writers: Vec<_> = [(a.clone(), 0), (b.clone(), 100)]
        .into_iter()
        .map(|(n, from)| {
            let both = both.clone();
            std::thread::spawn(move || {
                both.wait();
                for i in from..from + 20 {
                    n.store.audit(&row(i, now + i));
                }
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    let days90 = 90 * 86_400_000;
    assert!(a.store.sweep_audit_chain_at(now + 1_000, days90, days90).unwrap());
    for n in [&a, &b] {
        let v = n.store.verify_audit_chain().unwrap();
        assert!(v.ok && v.rows == 41 && v.digests == 1 && v.through == Some(40), "{v:?}");
    }
}

/// An MCP call's audit row, `aud_<n>` at `at`.
fn row(n: i64, at: i64) -> roll_access::store::AuditEvent {
    roll_access::store::AuditEvent {
        id: format!("aud_{n:03}"),
        at,
        grant_id: Some("tok_1".into()),
        grant_name: Some("ci".into()),
        source: "mcp".into(),
        tool: Some("postgres_query".into()),
        method: "POST".into(),
        route: "/v1/projects/{id}/query".into(),
        product: Some("postgres".into()),
        action: Some("read".into()),
        resource: Some("prj_a".into()),
        decision: "allow".into(),
        approval: None,
        status: 200,
        args: None,
        ip: None,
        duration_ms: 1,
        client: None,
        user: None,
        connection: None,
        rule: None,
        outcome: None,
    }
}
