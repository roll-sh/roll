//! Whoever fills all that a database may hold can still be thrown out by its owner.

mod common;

use budget::Who;
use common::Shared;
use mysql_async::prelude::Queryable;
use serde_json::Value;
use std::time::Duration;
use tokio::time::timeout;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

const ONE: &str = "Tr1cky-enough-words";

/// Clients hold all of a database's memory. (Eight hundred statements at work do, of a user who sends more; here it's taken for
/// them.) A user made in SQL gets a new password over the API and is deleted there all the same, which ends their connections.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_of_a_full_database_is_thrown_out_by_the_api() {
    let shared = Shared::new("mysql_thrown_out");
    let n = shared.node("test", None).await;
    let memory = &n.engine.node.cfg.memory;
    for (method, path) in [("POST", "/password"), ("DELETE", "")] {
        let (id, url) = n.create("shop").await;
        let mut owner = n.connect(&url).await.unwrap();
        owner.query_drop(format!("CREATE USER ann IDENTIFIED BY '{ONE}'")).await.unwrap();
        owner.query_drop("GRANT ALL ON app.* TO ann").await.unwrap();
        let hers = format!("mysql://ann.{id}:{ONE}@127.0.0.1:{}/app", n.port);
        let mut ann = n.connect(&hers).await.unwrap();
        ann.query_drop("BEGIN").await.unwrap();
        let who = Who::new(&id, &id);
        let mut all = Vec::new();
        let mut fill = || {
            while let left @ 1.. = memory.left(&who) {
                all.push(memory.take(&who, left).unwrap());
            }
        };
        fill();
        let second = Duration::from_secs(1);
        assert!(!matches!(timeout(second, owner.query_drop("SELECT REPEAT('x', 100000)")).await, Ok(Ok(()))), "it isn't full");
        // (Whatever that gave back.)
        fill();
        let said = timeout(10 * second, n.ok(method, &format!("/v1/mysql/databases/{id}/users/ann@%25{path}"), Value::Null)).await;
        said.unwrap_or_else(|_| panic!("{method}{path}: no answer"));
        assert!(timeout(10 * second, ann.query_drop("DO 1")).await.expect("an answer").is_err(), "{method}{path}: her connection goes on");
        drop(all);
        assert!(n.connect(&hers).await.is_err(), "{method}{path}: she comes back");
    }
}
