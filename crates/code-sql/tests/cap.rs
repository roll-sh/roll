//! A process's cap on connections to one server (`code_sql::limit_connections`, rolld's
//! `ROLL_SYSTEM_DB_CONNECTIONS`) holds across every pool and LISTEN connection to it. Its own
//! binary: the cap is per process. Postgres only (`ROLL_CODE_TEST_DATABASE`).

use code_sql::Db;
use std::sync::atomic::{AtomicI64, Ordering};

#[test]
fn pools_to_one_server_share_its_connection_cap() {
    let Some(url) = std::env::var(code_sql::TEST_DATABASE_ENV).ok().filter(|u| !u.is_empty()) else { return };
    let cap = code_sql::limit_connections(&url, 3).unwrap();
    let prefix = format!("t_cap_{}", std::process::id());
    // More pools than the cap, each allowed more than the cap on its own.
    let pools: Vec<Db> = (0..5).map(|i| Db::connect(&url, &format!("{prefix}_{i}"), code_sql::PgOptions { max_connections: 4, ..Default::default() }).unwrap()).collect();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    // More channels and schemas than slots. All must listen and leave room for writes.
    let mut listeners: Vec<_> = pools.iter().enumerate().map(|(i, db)| db.listen(&format!("cap_test_{i}")).unwrap()).collect();
    rt.block_on(async {
        for rx in &mut listeners {
            tokio::time::timeout(std::time::Duration::from_secs(5), rx.changed()).await.unwrap().unwrap();
        }
        pools[0].write(|c| c.execute_batch("NOTIFY cap_test_4")).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), listeners[4].changed()).await.unwrap().unwrap();
        assert!(!listeners[0].has_changed().unwrap());
    });
    for db in &pools {
        db.ensure_schema("CREATE TABLE IF NOT EXISTS n (k INTEGER PRIMARY KEY, v INTEGER NOT NULL)").unwrap();
        db.execute("INSERT INTO n (k, v) VALUES (1, 0)", ()).unwrap();
    }
    let most = AtomicI64::new(0);
    let count = format!("SELECT COUNT(*) FROM pg_stat_activity WHERE application_name LIKE 'roll-code {prefix}%'");
    std::thread::scope(|s| {
        for t in 0..10 {
            let (db, most, count) = (&pools[t % pools.len()], &most, &count);
            s.spawn(move || {
                for _ in 0..20 {
                    db.write(|c| c.execute("UPDATE n SET v = v + 1 WHERE k = 1", ())).unwrap();
                    // Counted from inside: this connection is one of them.
                    let open: i64 = db.query_row(count, (), |r| r.get(0)).unwrap();
                    most.fetch_max(open, Ordering::Relaxed);
                }
            });
        }
    });
    let most = most.into_inner();
    assert!((2..=3).contains(&most), "{most} connections open at most (the cap is 3, one of them listening)");
    let total: i64 = pools.iter().map(|db| db.query_row("SELECT v FROM n WHERE k = 1", (), |r| r.get::<_, i64>(0)).unwrap()).sum();
    assert_eq!(total, 200);
    // With LISTEN and a lease using all the ordinary slots, placement
    // must still work. Growing lets another product run beside the lease.
    let placement = Db::connect_membership(&url, &format!("{prefix}_0"), Default::default()).unwrap();
    pools[0].read::<_, code_sql::Error>(|_| {
        assert_eq!(placement.query_row("SELECT 1", (), |r| r.get::<_, i64>(0))?, 1);
        cap.resize(4);
        assert_eq!(pools[1].query_row("SELECT 1", (), |r| r.get::<_, i64>(0))?, 1);
        cap.resize(3);
        Ok(())
    }).unwrap();
    drop(placement);
    // One that hands over has one place left beside placement's, and it isn't LISTEN that has it.
    cap.stop_listening();
    cap.resize(2);
    for db in &pools {
        assert_eq!(db.query_row(&count, (), |r| r.get::<_, i64>(0)).unwrap(), 1);
    }
    for (i, db) in pools.iter().enumerate() {
        db.write(|c| c.execute_batch(&format!("DROP SCHEMA {prefix}_{i} CASCADE"))).unwrap();
    }
}
