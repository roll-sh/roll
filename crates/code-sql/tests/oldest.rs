//! Which connection a full process closes for another pool (`code_sql::limit_connections`). Its own binary: the cap is per process.
//! Postgres only (`ROLL_CODE_TEST_DATABASE`).

use code_sql::{Db, PgOptions};

/// The one that has been idle for longest goes, and only one: a pool that's asked all the time keeps its connection.
#[test]
fn a_full_process_closes_the_connection_idle_for_longest() {
    let Some(url) = std::env::var(code_sql::TEST_DATABASE_ENV).ok().filter(|u| !u.is_empty()) else { return };
    code_sql::limit_connections(&url, 3).unwrap();
    let prefix = format!("t_oldest_{}", std::process::id());
    let pools: Vec<Db> = (0..5).map(|i| Db::connect(&url, &format!("{prefix}_{i}"), PgOptions::default()).unwrap()).collect();
    let session = |i: usize| pools[i].query_row("SELECT pg_backend_pid()", (), |r| r.get::<_, i64>(0)).unwrap();
    // Three are there, and the first pool's was asked last.
    let mut had: Vec<i64> = (0..3).map(session).collect();
    assert_eq!(session(0), had[0]);
    let before = code_sql::opened_so_far();
    for new in [3, 4, 1, 2] {
        // Each new one takes the place of the oldest, and the first pool is asked all the time.
        had.push(session(new));
        assert_eq!(session(0), had[0], "beside pool {new}");
    }
    assert_eq!(had.iter().collect::<std::collections::HashSet<_>>().len(), had.len());
    // It's counted, by pool.
    for (name, now) in code_sql::opened_so_far() {
        let was = before[&name];
        let new = u64::from(!name.ends_with("_0"));
        assert_eq!((now.connections - was.connections, now.in_place - was.in_place), (new, new), "{name}");
        assert_eq!(now.took > was.took, new == 1, "{name}");
    }
    assert_eq!(before.len(), 5);
    // One was closed for each: the last two that were opened are still there.
    assert_eq!((session(1), session(2)), (had[5], had[6]));
    for (i, db) in pools.iter().enumerate() {
        db.write(|c| c.execute_batch(&format!("DROP SCHEMA {prefix}_{i} CASCADE"))).unwrap();
    }
}
