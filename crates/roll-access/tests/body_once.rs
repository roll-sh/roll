//! While a route works, the request's body is the route's alone: the gate keeps nothing of what it decided by.
//! (A program of its own: what is allocated is counted for all of it.)

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use roll_access::{Access, Config, Resolvers};
use serde_json::{Value, json};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use tower::ServiceExt;

static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counted;

// SAFETY: all of it is the system's; only sizes are added up.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, SeqCst);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, SeqCst);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Counted = Counted;

const OPERATOR: &str = "operator-token-0123456789abcdef-0123";

/// One admin, whose cookie is `rls_root`.
struct Root;

impl roll_auth::Sessions for Root {
    fn cookie(&self) -> &str {
        "roll_session"
    }
    fn resolve<'a>(&'a self, token: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Session>, String>> {
        let root = roll_auth::SignedIn { user: "usr_root".into(), handle: "root".into(), admin: true, code_owner: None, fresh_until: i64::MAX, session: "ses_1".into() };
        Box::pin(async move { Ok((token == "rls_root").then_some(roll_auth::Session::Full(root))) })
    }
}

async fn send(r: &Router, who: (&str, &str), method: Method, path: &str, body: Vec<u8>) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(path).header(who.0, who.1).header("x-roll-csrf", roll_auth::csrf_token("rls_root")).header("content-type", "application/json").body(Body::from(body)).unwrap();
    let res = r.clone().oneshot(req).await.unwrap();
    let status = res.status();
    (status, serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_route_has_the_body_to_itself() {
    let dir = tempfile::tempdir().unwrap();
    let access = Access::open(&code_sql::Target::Sqlite(dir.path().join("access.db")), Default::default(), Config { locked: true, ..Config::default() }, Resolvers::default()).unwrap();
    let gate = roll_auth::Gate::with_sessions(Some(roll_auth::AdminToken::new(OPERATOR).unwrap()), vec![], Arc::new(Root), roll_auth::Origins::Local, "http://localhost:3000");
    gate.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(access.clone())));
    // What is there while it works, once it's done with its own body.
    let query = async |body: axum::body::Bytes| {
        let sent = body.len();
        drop(body);
        axum::Json(json!({ "sent": sent, "there": LIVE.load(SeqCst) }))
    };
    let router = Router::new().route("/v1/endpoints/{id}/query", axum::routing::post(query)).merge(roll_access::api::router(access.clone())).layer(axum::extract::DefaultBodyLimit::disable()).layer(axum::middleware::from_fn_with_state(gate, roll_auth::check));
    let operator = format!("Bearer {OPERATOR}");
    let operator = ("authorization", operator.as_str());
    let rules = json!({ "name": "agent", "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }] });
    let (s, made) = send(&router, operator, Method::POST, "/v1/access/tokens", rules.to_string().into()).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let token = format!("Bearer {}", made["token"].as_str().unwrap());
    // Something of the product is kept from everyone, so an admin's request is decided by its body too.
    let never = json!({ "never": [{ "product": "postgres", "resources": [{ "id": "other" }], "actions": ["delete"] }] });
    let (s, e) = send(&router, operator, Method::PUT, "/v1/access/policy", never.to_string().into()).await;
    assert_eq!(s, StatusCode::OK, "{e}");

    for who in [("authorization", token.as_str()), ("cookie", "roll_session=rls_root")] {
        let small = json!({ "sql": "select 1", "read_only": true }).to_string();
        let (s, out) = send(&router, who, Method::POST, "/v1/endpoints/ep_a/query", small.into()).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let large = format!(r#"{{"sql":"select 1","read_only":true,"params":[{}]}}"#, vec!["1"; 2_000_000].join(","));
        let (before, length) = (LIVE.load(SeqCst) - large.capacity() as isize, large.len());
        let (s, out) = send(&router, who, Method::POST, "/v1/endpoints/ep_a/query", large.into()).await;
        assert_eq!((s, out["sent"].as_u64()), (StatusCode::OK, Some(length as u64)), "{out}");
        let more = out["there"].as_i64().unwrap() - before as i64;
        println!("{}: {} KiB more while the route works", who.0, more >> 10);
        assert!(more < 1 << 20, "{}: {more} bytes of it are still there while the route works", who.0);
    }
}
