//! rv-worker's fifth look: says what should hold, and fails where it doesn't.

mod common;

use sqlite_worker::*;
use std::time::Duration;

test_worker!();

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 20_000, answer_bytes: 32 << 20, truncate: false };

/// E. A connection that was being made when its database was closed (a restore, a move) answers nothing from it afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn a_connection_made_during_a_close_answers_nothing() {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    let pool = Pool::new(cfg);
    let (mut lost, mut refused, mut wrong) = (0, 0, vec![]);
    for ms in 0..40 {
        let store = common::database().await;
        let first = Db::open(&pool, store.clone(), |_| {}).unwrap();
        let mut c = first.connect().await.unwrap();
        c.sequence("CREATE TABLE t(n); INSERT INTO t VALUES (1)".into(), BOUNDS).await.unwrap();
        c.settle().await.unwrap();
        drop(c);
        store.settled().await;
        first.close();
        // (As sqlite-control has it after a pause: open, and without a process.)
        let db = Db::open(&pool, store.clone(), |_| {}).unwrap();
        let connects = tokio::spawn({
            let db = db.clone();
            async move { db.connect().await }
        });
        tokio::time::sleep(Duration::from_millis(ms)).await;
        db.close();
        let closed = store.close_soon().await;
        let Ok(mut c) = connects.await.unwrap() else {
            refused += 1;
            continue;
        };
        match c.execute(Statement::new("SELECT count(*) FROM t", vec![]), BOUNDS).await {
            Ok(a) => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let later = c.execute(Statement::new("SELECT max(n) FROM t", vec![]), BOUNDS).await.map(|a| a.rows);
                wrong.push(format!("closed after {ms} ms ({closed:?}): {:?}, half a second later {later:?}", a.rows));
            }
            Err(Error::Sql(e)) => wrong.push(format!("closed after {ms} ms ({closed:?}): SQLite's {e:?}")),
            Err(e) => {
                println!("close: after {ms} ms: {e}");
                lost += 1;
            }
        }
    }
    println!("close: refused {refused}, lost {lost}, answered {}", wrong.len());
    wrong.iter().for_each(|w| println!("close: {w}"));
    assert!(wrong.is_empty(), "{} answered from a closed database", wrong.len());
}
