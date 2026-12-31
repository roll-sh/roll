//! Whoever fills all that a database may hold can still be thrown out by its owner.

mod common;

use budget::Who;
use common::Shared;
use mysql_async::prelude::Queryable;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::Duration;
use tokio::task::JoinSet;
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

/// As many queries over HTTP as a database may have at a time, all at once, small ones and then such that don't fit together: what they
/// hold stays within the database's part of the memory, each is answered or told clearly why not, and nothing is left of them.
///
/// No clock is in it. They wait for a lock that is let go once each of them is at work or over, however long that takes them.
#[tokio::test(flavor = "multi_thread")]
async fn five_hundred_queries_at_once_stay_within_their_databases_memory() {
    const ALL: usize = 500;
    let shared = Shared::new("mysql_at_once");
    let n = Arc::new(shared.node("test", None).await);
    let (id, url) = n.create("shop").await;
    let mut holder = n.connect(&url).await.unwrap();
    let memory = n.engine.node.cfg.memory.nothing(&Who::new(&id, &id));
    for each in [1, 1 << 20] {
        holder.query_drop("DO GET_LOCK('all', 0)").await.unwrap();
        let had = memory.of_database().1;
        let over = Arc::new(AtomicUsize::new(0));
        let mut all = JoinSet::new();
        for _ in 0..ALL {
            let (n, path, over) = (n.clone(), format!("/v1/mysql/databases/{id}/query"), over.clone());
            all.spawn(async move {
                let sql = format!("SELECT LENGTH(CONCAT(s, GET_LOCK('all', 1000), RELEASE_LOCK('all'))) FROM (SELECT REPEAT('x', {each}) AS s LIMIT 1) t");
                let said = n.call("POST", &path, json!({ "sql": sql })).await;
                over.fetch_add(1, SeqCst);
                said
            });
        }
        let (mut most, mut at_once) = (0, 0);
        loop {
            // (Without the one that asks. It may find no room itself.)
            let at_work = match holder.query_first::<usize, _>("SELECT COUNT(*) - 1 FROM performance_schema.processlist").await {
                Ok(n) => n.unwrap(),
                Err(mysql_async::Error::Server(e)) if e.code == 1041 => 0,
                Err(e) => panic!("{e}"),
            };
            let (bound, held) = memory.of_database();
            assert!(held <= bound, "{held} of {bound}");
            (most, at_once) = (most.max(held), at_once.max(at_work));
            if at_work + over.load(SeqCst) >= ALL {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        holder.query_drop("DO RELEASE_LOCK('all')").await.unwrap();
        let said = all.join_all().await;
        let answered = said.iter().filter(|(status, _)| status.is_success()).count();
        // No room (1041), or no more than told so before anything ran; and on a very busy machine too late (3024).
        let clear = |(status, said): &(axum::http::StatusCode, Value)| status.is_success() || said["code"] == "busy" || [1041, 3024].contains(&said["errno"].as_i64().unwrap_or(0));
        assert!(said.iter().all(clear), "{:?}", said.iter().find(|s| !clear(s)));
        println!("AT ONCE {at_once} of {ALL}, {each} bytes and more for each: at most {most} of {} bytes held, {answered} answered", memory.of_database().0);
        assert!(most > had);
        // (A query's session ends just after its answer.)
        let left = async {
            while memory.of_database().1 > had {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        assert!(timeout(Duration::from_secs(60), left).await.is_ok(), "{} bytes are left of them, {had} before", memory.of_database().1);
    }
}
