//! A process that starts waits longer for a connection than one that serves (`code_sql::starting`). Its own binary: that and the cap are
//! per process. Postgres only (`ROLL_CODE_TEST_DATABASE`).

use code_sql::{Db, Error, PgOptions};
use std::time::Duration;

#[test]
fn a_start_waits_for_a_connection() {
    let Some(url) = std::env::var(code_sql::TEST_DATABASE_ENV).ok().filter(|u| !u.is_empty()) else { return };
    code_sql::limit_connections(&url, 1).unwrap();
    let prefix = format!("t_start_{}", std::process::id());
    let ms = Duration::from_millis;
    let [a, b] = std::array::from_fn(|i| Db::connect(&url, &format!("{prefix}_{i}"), PgOptions { acquire_timeout: ms(300), ..Default::default() }).unwrap());
    // Another product has the only one for longer than a caller waits.
    let asks_beside = || {
        std::thread::scope(|s| {
            let (has, had) = std::sync::mpsc::channel();
            let a = &a;
            s.spawn(move || a.read::<_, Error>(|_| { has.send(()).unwrap(); std::thread::sleep(ms(1500)); Ok(()) }).unwrap());
            had.recv().unwrap();
            b.query_row("SELECT 1", (), |r| r.get::<_, i64>(0))
        })
    };
    code_sql::starting(true);
    assert_eq!(asks_beside().unwrap(), 1);
    // What is done now and then begins once it's over.
    let rounds = tokio::runtime::Runtime::new().unwrap();
    let begun = rounds.spawn(code_sql::started());
    std::thread::sleep(ms(200));
    assert!(!begun.is_finished());
    code_sql::starting(false);
    rounds.block_on(async { tokio::time::timeout(ms(5000), begun).await }).unwrap().unwrap();
    rounds.block_on(async { tokio::time::timeout(ms(5000), code_sql::started()).await }).unwrap();
    assert!(matches!(asks_beside(), Err(Error::PoolTimeout(t)) if t == ms(300)));
    for (i, db) in [&a, &b].into_iter().enumerate() {
        db.write(|c| c.execute_batch(&format!("DROP SCHEMA {prefix}_{i} CASCADE"))).unwrap();
    }
}
