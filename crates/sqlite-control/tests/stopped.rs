//! Review rv-log (8e809a7106): an account at twice its bound writes nothing. It may write again as soon as what it is to keep
//! is less than that, whether its databases are open, sleep, or are only read.

mod common;

sqlite_worker::test_worker!();

use axum::http::StatusCode;
use common::{Node, Shared};
use serde_json::{Value, json};
use std::time::Duration;
use tenant_control::{Allowance, Engine as _, Held, Limits, Payer};

const ALL: &str = "/v1/sqlite/databases";
const REWRITE: &str = "UPDATE t SET a = randomblob(200000)";

struct World {
    n: Node,
    id: String,
    _shared: Shared,
}

impl World {
    /// Written over and over, and closed after each, until that is refused.
    async fn stopped(name: &str) -> World {
        let shared = Shared::new(name);
        let n = shared.node_with("test", Duration::from_secs(600)).await;
        let c = &n.sqlite.control;
        // (800 kB with its history until nothing new is made, and 1.6 MB until nothing is written.)
        let limits = Some(Limits::new(10, 400_000, 2));
        c.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))));
        c.paid_by(Box::new(|_| Ok(Some(Payer { account: "usr_a".into(), percent: 100 }))));
        let id = n.ok("POST", ALL, json!({ "name": "a" })).await["id"].as_str().unwrap().to_string();
        let w = World { n, id, _shared: shared };
        for sql in ["CREATE TABLE t (a)", "INSERT INTO t VALUES (randomblob(200000))"] {
            assert_eq!(w.sql(sql).await, StatusCode::OK);
        }
        for _ in 0..30 {
            let status = w.sql(REWRITE).await;
            w.close().await;
            if status != StatusCode::OK {
                assert!(w.held().all_bytes >= 1_600_000, "{:?}", w.held());
                return w;
            }
        }
        panic!("nothing stops it: {:?}", w.held());
    }

    async fn sql(&self, sql: &str) -> StatusCode {
        self.n.call("POST", &format!("{ALL}/{}/query", self.id), json!({ "sql": sql })).await.0
    }

    /// As after a while without use.
    async fn close(&self) {
        self.n.sqlite.engine.close(&self.id).await.unwrap();
        self.minute().await;
    }

    async fn minute(&self) {
        self.n.sqlite.control.usage.flush().await;
    }

    fn held(&self) -> Held {
        self.n.sqlite.control.catalog.held("usr_a").unwrap()
    }
}

/// (That the others fail for what they say.)
#[tokio::test(flavor = "multi_thread")]
async fn a_shorter_history_lets_it_write() {
    let w = World::stopped("stopped_write").await;
    w.n.ok("PATCH", &format!("{ALL}/{}", w.id), json!({ "history_days": 0 })).await;
    assert_eq!(w.sql(REWRITE).await, StatusCode::OK, "{:?}", w.held());
}

/// Its page is looked at, or a client reads something, before anybody writes; and it goes to sleep again.
#[tokio::test(flavor = "multi_thread")]
async fn a_shorter_history_lets_it_write_also_after_it_was_read() {
    let w = World::stopped("stopped_read").await;
    w.n.ok("PATCH", &format!("{ALL}/{}", w.id), json!({ "history_days": 0 })).await;
    let then = w.held();
    assert_eq!(w.sql("SELECT length(a) FROM t").await, StatusCode::OK);
    w.close().await;
    assert_eq!(w.sql(REWRITE).await, StatusCode::OK, "right after the change {then:?}, after a read {:?}", w.held());
}

/// A client keeps it open and only reads, while its history grows old.
#[tokio::test(flavor = "multi_thread")]
async fn it_may_write_once_its_history_is_over_though_it_is_open() {
    let w = World::stopped("stopped_open").await;
    assert_eq!(w.sql("SELECT length(a) FROM t").await, StatusCode::OK);
    // (As if its days were over.)
    let c = &w.n.sqlite.control;
    c.catalog.sql().execute("UPDATE databases SET history_days = 0", ()).unwrap();
    c.log.set_retention(&format!("sqlite/{}", w.id), Duration::ZERO).await.unwrap();
    assert_eq!(w.sql("SELECT length(a) FROM t").await, StatusCode::OK);
    let now = c.engine().size_now(&w.id, Duration::ZERO);
    w.minute().await;
    assert_eq!(w.sql(REWRITE).await, StatusCode::OK, "it needs {now:?}, and counts as {:?}", w.held());
}
