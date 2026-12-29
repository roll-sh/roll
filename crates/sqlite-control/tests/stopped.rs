//! An account at twice its bound writes nothing. It may write again as soon as what it is to keep
//! is less than that, whether its databases are open, sleep, or are only read.

mod common;

sqlite_worker::test_worker!();

use axum::http::StatusCode;
use common::{Node, Shared};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::time::Duration;
use tenant_control::{Allowance, Engine as _, Held, Limits, Payer};

const ALL: &str = "/v1/sqlite/databases";
const REWRITE: &str = "UPDATE t SET a = randomblob(200000)";

struct World {
    n: Node,
    id: String,
    /// What its plan stores. At four times as much with the history nothing is written.
    plan: Arc<AtomicI64>,
    _shared: Shared,
}

impl World {
    async fn new(name: &str, stored_bytes: i64) -> World {
        let shared = Shared::new(name);
        let n = shared.node_with("test", Duration::from_secs(600)).await;
        let c = &n.sqlite.control;
        let plan = Arc::new(AtomicI64::new(stored_bytes));
        let of = plan.clone();
        c.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits: Some(Limits::new(10, of.load(Relaxed), 2)), capped: false }))));
        c.paid_by(Box::new(|_| Ok(Some(Payer { account: "usr_a".into(), percent: 100 }))));
        let id = n.ok("POST", ALL, json!({ "name": "a" })).await["id"].as_str().unwrap().to_string();
        let w = World { n, id, plan, _shared: shared };
        for sql in ["CREATE TABLE t (a)", "INSERT INTO t VALUES (randomblob(200000))"] {
            assert_eq!(w.sql(sql).await, StatusCode::OK);
        }
        w
    }

    /// Written over and over, and closed after each, until that is refused.
    async fn stopped(name: &str) -> World {
        // (800 kB with its history until nothing new is made, and 1.6 MB until nothing is written.)
        let w = World::new(name, 400_000).await;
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
    let now = c.engine().size_now(&w.id, &format!("sqlite/{}", w.id), Duration::ZERO);
    w.minute().await;
    assert_eq!(w.sql(REWRITE).await, StatusCode::OK, "it needs {now:?}, and counts as {:?}", w.held());
}

/// An account that goes to a smaller plan has seven days to make room, and hears of it at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_smaller_plan_stops_it_seven_days_later() {
    let w = World::new("stopped_plan", 4_000_000).await;
    while w.held().all_bytes < 2_000_000 {
        assert_eq!(w.sql(REWRITE).await, StatusCode::OK);
        w.minute().await;
    }
    let standing = async || w.n.ok("GET", &format!("{ALL}/{}/usage", w.id), Value::Null).await["account"].clone();
    let had = standing().await;
    assert_eq!((&had["stops_at_bytes"], &had["stops_from_ms"]), (&json!(16_000_000), &Value::Null), "{had}");
    let days = |d: i64| code_sql::now_ms() + d * 86_400_000;
    // (Twice: that it was asked before doesn't begin the days again.)
    w.plan.store(400_000, Relaxed);
    let mut from = None;
    for _ in 0..2 {
        assert_eq!(w.sql(REWRITE).await, StatusCode::OK);
        w.minute().await;
        let has = standing().await;
        let ms = has["stops_from_ms"].as_i64().unwrap_or_else(|| panic!("{has}"));
        assert!(has["stops_at_bytes"] == 1_600_000 && (days(7) - 60_000..=days(7)).contains(&ms) && *from.get_or_insert(ms) == ms, "{has}");
    }
    // The larger plan again, and then the smaller one: the days are new ones.
    let sql = w.n.sqlite.control.catalog.sql();
    let over = |ms: i64| sql.execute("UPDATE stops SET until_ms = ?1 WHERE until_ms IS NOT NULL", [ms]).unwrap();
    assert_eq!(over(days(1)), 1);
    w.plan.store(4_000_000, Relaxed);
    assert_eq!(standing().await["stops_from_ms"], Value::Null);
    w.plan.store(400_000, Relaxed);
    assert!(standing().await["stops_from_ms"].as_i64().unwrap() > days(6));
    // Seven days later.
    assert_eq!(over(1), 1);
    w.sql("SELECT 1").await;
    w.minute().await;
    assert_eq!(w.sql(REWRITE).await, StatusCode::BAD_REQUEST);
    assert_eq!(standing().await["stops_from_ms"], Value::Null);
}

/// Who pays is mailed when nothing new is made any more, long before nothing can be written: once in seven days, and only if it's so
/// still. What couldn't be sent is sent an hour later.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_past_its_bound_is_mailed_once_in_seven_days() {
    let w = World::new("stopped_mail", 400_000).await;
    let c = &w.n.sqlite.control;
    let (sent, down) = (Arc::new(parking_lot::Mutex::new(Vec::new())), Arc::new(AtomicI64::new(1)));
    let (s, d) = (sent.clone(), down.clone());
    c.notifies("https://roll.example/dashboard/sqlite".into(), Box::new(move |account, mail| {
        let r = if d.load(Relaxed) > 0 { Err("no mail goes out".to_string()) } else { s.lock().push((account.to_string(), mail.clone())); Ok(()) };
        Box::pin(async move { r })
    }));
    let hour = async || {
        c.housekeeping().await.unwrap();
        sent.lock().len()
    };
    let use_it = async |sql: &str| {
        assert_eq!(w.sql(sql).await, StatusCode::OK);
        w.minute().await;
    };
    use_it("SELECT 1").await;
    assert_eq!(hour().await, 0, "it has room");
    // (Closed after each: what is only in the log yet counts from its next state on.)
    while w.held().all_bytes < 800_000 {
        use_it(REWRITE).await;
        w.close().await;
    }
    use_it("SELECT 1").await;
    assert_eq!(hour().await, 0, "it couldn't be sent");
    // (Nobody uses it in that hour.)
    down.store(0, Relaxed);
    c.catalog.sql().execute("UPDATE notices SET sent_ms = sent_ms - 3600000", ()).unwrap();
    assert_eq!(hour().await, 1);
    let (to, mail) = sent.lock()[0].clone();
    assert!(to == "usr_a" && mail.subject.contains("close to their limit") && mail.text.contains("https://roll.example/dashboard/sqlite"), "{mail:?}");
    use_it("SELECT 1").await;
    assert_eq!(hour().await, 1, "it was told");
    c.catalog.sql().execute("UPDATE notices SET sent_ms = sent_ms - 7 * 86400000", ()).unwrap();
    use_it("SELECT 1").await;
    assert_eq!(hour().await, 2);
    // Room again, a week later.
    c.catalog.sql().execute("UPDATE notices SET sent_ms = 0", ()).unwrap();
    use_it("SELECT 1").await;
    w.n.ok("PATCH", &format!("{ALL}/{}", w.id), json!({ "history_days": 0 })).await;
    assert_eq!(hour().await, 2);
}
