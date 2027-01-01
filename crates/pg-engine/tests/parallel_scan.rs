//! Parallel sequential scans (`exec::parscan`): a big table (past the heap model's limit, so
//! read in storage order) is read by worker threads, which decode only the columns needed
//! and filter by kernels (`exec::kernel`). Whatever they do, a query gives what the serial
//! scan gives: the same rows in the same order, the same errors, the same statistics.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::time::Duration;
use pg_engine::exec::scan::ROWS_FROM_INDEX_ENTRIES;

fn open(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    open_sized(dir, 64 << 20, 8 << 20)
}

/// `open` for a fixture a tenth the size (`TENTH`): the store's sizes a tenth too. A commit
/// goes in as a file of its own from a quarter of a memtable on, and a scan reads a range in
/// bulk from a quarter of the block cache on: the 42,000 rows meet both as the 420,000 did.
fn open_tenth(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    open_sized(dir, (64 << 20) / 10, (8 << 20) / 10)
}

/// What a fixture of 42,000 rows sets where the same one had 420,000 (a tenth of the time
/// to load and to read, agent 363), so that its plans and its scans weigh it as they weighed
/// the big one: the size a table gets workers from (8 MB: two workers from 24 MB on, as the
/// big table had and this one has from 2.4 MB on; an index 512 kB), a Gather's setup cost (its rows' cost is
/// per row and scales by itself) and the memory a sort or a hash table may take. With them:
/// the heap model's limit and the scans' chunks (`tenth`), the store's sizes (`open_tenth`),
/// and in the queries the row numbers and the moduli that count rows (an error's row, a
/// range's bound, a key's groups).
const TENTH: &str =
    "SET min_parallel_table_scan_size = '816kB'; SET min_parallel_index_scan_size = '48kB'; SET parallel_setup_cost = 100; SET work_mem = '409kB'";

/// Run a `TENTH` fixture's test: the heap model's limit a tenth of `on_session_thread`'s
/// (40,000: the 42,000 rows past it by as much, read in storage order), and its scans cut
/// into a tenth as many chunks (6 a worker for 64: about 2,300 rows a chunk under two
/// workers and the thread in the leader's place, as the 420,000 rows' 192 chunks had, so a
/// chunk fills several of a worker's batches of 512 rows and of its fills of 256; agent
/// 362's review), and a reordered table's keys counted in a window every 6,000 rows for
/// every 65,536 (`scan::with_est_probe_every`: seven windows, each one closed before the
/// table's end, as the 420,000 rows had; the later ones are read by no other test; agents
/// 352's and 362's reviews).
/// `tenth`, with bitmap heap scans' rows fetched in workers from 410 rows on for 4,096
/// (`scan::with_min_parallel_keys`): a bitmap of a tenth the rows keeps or loses its workers
/// as the big table's did.
fn tenth_keys(f: fn()) {
    pg_engine::exec::scan::with_min_parallel_keys(410, || tenth(f))
}

fn tenth(f: fn()) {
    use pg_engine::exec::{parscan::with_chunks_per_worker, scan::with_est_probe_every, sizing::with_max_versions};
    // (And a transaction's writes spilled from 6.4 MB on for 64: a load that spilled at
    // 420,000 rows, a table with its primary key's entries, spills here, `spilled`.)
    pg_engine::storage::with_txn_spill_bytes((64 << 20) / 10, || {
        with_max_versions(40_000, || with_chunks_per_worker(6, || with_est_probe_every(6_000, f)))
    })
}

/// Check the load's write-buffer spills. Spills and sink runs both reach the last level
/// in row blocks, but only spills count here. At both 42,000 and 420,000 rows the scan
/// and join fixtures' chr() projections keep them on the buffered path, with one spill.
/// The bitmap fixture lowers the limit further to exercise multiple sink runs as well.
fn spilled(before: usize, n: usize) {
    assert_eq!(pg_engine::txn::TXN_SPILLS.load(std::sync::atomic::Ordering::Relaxed) - before, n, "the load's spills");
}

/// The queries (their places in `queries`) whose plan shows `node` (`shown`), or doesn't.
fn plans_where(s: &mut Session, queries: &[&str], node: &str, shown: bool) -> Vec<usize> {
    let mut found = Vec::new();
    for (i, q) in queries.iter().enumerate() {
        if out(s, &format!("EXPLAIN (COSTS OFF) {q}")).iter().any(|l| l.contains(node)) == shown {
            found.push(i);
        }
    }
    found
}

fn open_sized(dir: &std::path::Path, cache_bytes: usize, memtable_bytes: usize) -> std::sync::Arc<Engine> {
    // (What the threads give is compared here, not which statements have them: tests/helpers.rs.)
    pg_engine::exec::parallel_part::always_help(true);
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes,
        memtable_bytes,
        sync: false,
        idle_close: Duration::from_secs(600),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        // (The plans compared follow the statistics the test's ANALYZEs set: autovacuum
        // re-analyzing mid-test would change them, and float sums with them. A naptime past
        // the test, not autovacuum off: CREATE INDEX's statistics follow AutoVacuumingActive.)
        settings: vec![("autovacuum_naptime".into(), "2147483".into())],
    })
    .unwrap()
}

/// The last result's rows, or the error.
fn out(s: &mut Session, sql: &str) -> Vec<String> {
    match s.query(sql) {
        Ok(r) => r
            .last()
            .map(|q| q.rows.iter().map(|row| format!("{row:?}")).collect())
            .unwrap_or_default(),
        Err(e) => vec![format!("ERROR: {} {:?} {:?}", e.message, e.detail, e.code)],
    }
}

const QUERIES: &[&str] = &[
    // Kernel filters (comparisons, LIKE, IN, NULL tests, CASE, arithmetic).
    "SELECT id, s FROM big WHERE s LIKE '%ab%' AND g IN (1, 5, 7)",
    "SELECT count(*), sum(x), avg(x), min(s), max(f) FROM big WHERE g < 10 AND x > 50",
    "SELECT id, x FROM big WHERE x IS NULL OR (x * 2 > 190 AND s NOT LIKE 'a%')",
    "SELECT id FROM big WHERE CASE WHEN g = 3 THEN f > 1000 ELSE id < 50 END",
    "SELECT id, g FROM big WHERE c = 'b' AND id + 5 > 41990",
    // Filters left to the executor's thread (id % 3: no kernel).
    "SELECT g, count(*), sum(f) FROM big WHERE id % 3 = 0 GROUP BY g ORDER BY g",
    "SELECT id FROM big WHERE x * 2 > 150 LIMIT 7",
    // No filter; all columns; a projection over few.
    "SELECT * FROM big WHERE id > 41995",
    "SELECT count(*) FROM big",
    "SELECT sum(id::bigint), count(s) FROM big",
    // Errors: a kernel's overflow, a bad LIKE pattern, a division by zero, at a late row.
    "SELECT count(*) FROM big WHERE id * 1000000 > 0",
    "SELECT count(*) FROM big WHERE s LIKE 'ab\\'",
    "SELECT count(*) FROM big WHERE id = 40000 AND 1 / (id - 40000) > 0",
    "SELECT count(*) FROM big WHERE g > 200 OR (id > 41900 AND id * 100000 > 0)",
    // Aggregates over the scan, aggregated in parts by the workers (`exec::partial`): the
    // hash table's group order, exact sums, the first min / max, NULLs, a row a kernel
    // can't do (x / 0 below an OR, left to the serial path) and errors.
    // (Ordered where the parallel plan groups sorted and the serial one hashed: their groups
    // come out in different orders, as Postgres's do; the values are the serial plan's.)
    "SELECT g, count(*), sum(x), avg(x), min(s), max(s), count(x), sum(id), avg(id), max(f) FROM big WHERE id > 100 GROUP BY g ORDER BY g",
    "SELECT c, g % 2 = 0, sum(x * 2), min(x), max(c) FROM big GROUP BY c, g % 2 = 0",
    "SELECT count(*), sum(x), min(id) FROM big WHERE s LIKE '%a%'",
    "SELECT g, sum(id * 1000000) FROM big GROUP BY g",
    "SELECT s, count(*) FROM big WHERE id < 100 OR id > 41900 GROUP BY s",
    "SELECT sum(f), count(*) FROM big WHERE g = 1",
    // min / max over values that compare equal but differ (3 and 3.00): which one a tie
    // keeps shows.
    "SELECT g, max(n), min(n), count(n) FROM big GROUP BY g",
    // bpchar filters and keys (casts kernels do: a length coercion, text to bpchar), keys
    // equal but for trailing spaces grouped together under the first row's value.
    "SELECT c, count(*), sum(x) FROM big WHERE c IN ('a', 'c') AND c <> 'b' GROUP BY c",
    "SELECT k, count(*) FROM (SELECT (CASE WHEN g < 50 THEN 'x ' ELSE 'x' END)::bpchar k FROM big WHERE id > 1) t GROUP BY k",
    "SELECT count(*), sum(x::int) FROM big WHERE x::int8 > 50 AND id::numeric < 40000.5",
    // Bytewise string comparisons compiled to kernels, and ICU comparisons that must
    // retain their collation, including deterministic equality and bpchar padding.
    "SELECT count(*), sum(id) FROM big WHERE s >= 'a' AND s < 'c'",
    "SELECT id, c, s FROM big WHERE 'abc' = s ORDER BY id",
    "SELECT count(*) FROM big WHERE s COLLATE und_d = 'abc'",
    "SELECT count(*) FROM big WHERE s COLLATE und_d < 'abc'",
    "SELECT count(*) FROM big WHERE s COLLATE und_ci = 'ABC'",
    "SELECT count(*), sum(id) FROM big WHERE c = 'b ' AND s > 'a'",
];

/// `QUERIES` planned without a Parallel Seq Scan when workers are on, and those whose groups
/// or rows come sorted through a Gather Merge (the workers' parts in any order below it): as
/// with 420,000 rows, every one.
const SCANS_SERIAL: &[usize] = &[2, 3, 6, 7];
const SCANS_MERGED: &[usize] = &[5, 14, 15, 17, 18, 20, 21, 22, 25];

fn run_all(s: &mut Session) -> Vec<Vec<String>> {
    QUERIES.iter().map(|q| out(s, q)).collect()
}

/// How the plan's top grouping groups (EXPLAIN's): "hashed", "sorted" or "".
fn grouping(s: &mut Session, q: &str) -> &'static str {
    let plan = out(s, &format!("EXPLAIN (COSTS OFF) {q}"));
    match plan.iter().find(|l| l.contains("Aggregate")) {
        Some(l) if l.contains("HashAggregate") => "hashed",
        Some(l) if l.contains("GroupAggregate") => "sorted",
        _ => "",
    }
}

/// The serial and parallel runs' rows agree: in the same order, or (when the parallel plan
/// groups otherwise than the serial one, as Postgres's plans for the two settings do) as
/// sets, the groups coming out in each plan's order. A query without ORDER BY may give them
/// in another order too: past the model the serial scan reads an updated table in its heap
/// order, the workers in storage order (as PostgreSQL's parallel scans give theirs in no
/// fixed one).
fn assert_same(q: &str, a: &[String], b: &[String], plans: (&str, &str)) {
    if a == b || floats_rounded(a) == floats_rounded(b) {
        return;
    }
    assert!(
        plans.0 != plans.1 || !q.contains("ORDER BY"),
        "{q}: the rows differ under the same grouping\n{a:?}\n{b:?}"
    );
    let (mut x, mut y) = (a.to_vec(), b.to_vec());
    x.sort();
    y.sort();
    assert_eq!(x, y, "{q}");
}

/// Rows with their float8 values to 12 significant digits: a float sum's last digits depend
/// on its rows' order, which past the model is the heap's for the serial scan of an updated
/// table and storage order for the workers (PostgreSQL's parallel sums vary from run to run).
fn floats_rounded(rows: &[String]) -> Vec<String> {
    rows.iter()
        .map(|r| {
            let mut out = String::new();
            let mut rest = r.as_str();
            while let Some(i) = rest.find("Float8(") {
                out.push_str(&rest[..i + 7]);
                rest = &rest[i + 7..];
                let end = rest.find(')').unwrap_or(rest.len());
                match rest[..end].parse::<f64>() {
                    Ok(v) => out.push_str(&format!("{v:.11e}")),
                    Err(_) => out.push_str(&rest[..end]),
                }
                rest = &rest[end..];
            }
            out.push_str(rest);
            out
        })
        .collect()
}

fn seq_read(s: &mut Session) -> String {
    // (The counts reach the shared statistics when flushed: forced, as within a second of
    // the last flush they wait.)
    out(s, "SELECT pg_stat_force_next_flush()");
    out(s, "SELECT seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname = 'big'").join(",")
}

/// The sequential scans of `table` that the workers of `queries`' plans start beside the
/// leader's, as pg_stat_user_tables counts them (PostgreSQL's too): the workers planned, for
/// each Parallel Seq Scan of the table EXPLAIN shows under a Gather. (The sessions here have
/// no backend of their own: their Gathers count the workers planned.)
fn worker_scans(s: &mut Session, queries: &[&str], table: &str) -> i64 {
    let scan = format!("Parallel Seq Scan on {table}");
    let mut n = 0;
    for q in queries {
        let mut workers = 0;
        for line in out(s, &format!("EXPLAIN (COSTS OFF) {q}")) {
            if let Some(w) = line.split("Workers Planned: ").nth(1) {
                workers = w.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0);
            }
            if line.contains(&scan) {
                n += workers;
            }
        }
    }
    n
}

/// One test at a time: they check process-wide counters of parallel scans.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Run a test's sessions on a big stack, as the server gives its session threads (an
/// unoptimized build's frames don't fit the 2 MB of a test thread).
fn on_session_thread(f: fn()) {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            pg_engine::stack::set_limit(60 << 20);
            // These 420,000-row fixtures exercise storage-order scans above the limit.
            pg_engine::exec::sizing::with_max_versions(400_000, f)
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn parallel_scans_match_serial() {
    on_session_thread(|| tenth(parallel_scans_match_serial_inner));
}

fn parallel_scans_match_serial_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_tenth(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(TENTH).unwrap();
    // (A page's cost ten times too: the scan then costs about what the 420,000 rows' did, and
    // what doesn't shrink with the table, a sort of the workers' groups and their merge, stays
    // under a hundredth of it. A path costing no more than a hundredth over another and
    // sorted replaces it: so the groupings come sorted through a Gather Merge, `SCANS_MERGED`,
    // as with the big table, where without this they are hashed above a Gather.)
    s.query("SET seq_page_cost = 10; SET random_page_cost = 40").unwrap();
    let spills = pg_engine::txn::TXN_SPILLS.load(std::sync::atomic::Ordering::Relaxed);
    s.query(
        "CREATE TABLE big (id int NOT NULL, g int, x numeric(12,2), s text, f float8, c char(1), n numeric)",
    )
    .unwrap();
    s.query(
        "INSERT INTO big SELECT i, i % 97, CASE WHEN i % 11 = 0 THEN NULL ELSE (i % 1000) / 10.0 END, \
         md5(i::text), i / 7.0, chr(97 + i % 3), \
         CASE WHEN i % 2 = 0 THEN (i % 50)::numeric ELSE (i % 50)::numeric(10, 2) END \
         FROM generate_series(1, 42000) i",
    )
    .unwrap();
    s.query("CREATE COLLATION und_d (provider = icu, locale = 'und')").unwrap();
    s.query("CREATE COLLATION und_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)").unwrap();
    s.query("UPDATE big SET s = 'abc' WHERE id % 101 = 0").unwrap();
    s.query("DELETE FROM big WHERE id % 103 = 0").unwrap();
    spilled(spills, 1);
    let stat_before = seq_read(&mut s);
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial_plans: Vec<&str> = QUERIES.iter().map(|q| grouping(&mut s, q)).collect();
    let before = pg_engine::exec::parscan::started();
    let serial = pg_engine::exec::parscan::without_serial_inline(|| run_all(&mut s));
    assert_eq!(pg_engine::exec::parscan::started(), before, "no parallel scan with 0 workers");
    let stat_serial = seq_read(&mut s);
    // With workers off, aggregations over the scan run the workers' code inline: the serial
    // plan's rows, in its order, its errors and its statistics.
    let inlined = pg_engine::exec::parscan::inline_started();
    let serial_inline = run_all(&mut s);
    assert!(pg_engine::exec::parscan::inline_started() > inlined, "aggregations ran inline");
    assert_eq!(pg_engine::exec::parscan::started(), before, "no parallel scan with 0 workers");
    for ((q, a), b) in QUERIES.iter().zip(&serial).zip(&serial_inline) {
        assert_eq!(a, b, "{q}: inline with workers off");
    }
    let stat_inline = seq_read(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let parallel = run_all(&mut s);
    assert!(pg_engine::exec::parscan::started() > before, "the scans ran in parallel");
    let stat_parallel = seq_read(&mut s);
    let parallel_plans: Vec<&str> = QUERIES.iter().map(|q| grouping(&mut s, q)).collect();
    for (i, ((q, a), b)) in QUERIES.iter().zip(&serial).zip(&parallel).enumerate() {
        assert_same(q, a, b, (serial_plans[i], parallel_plans[i]));
    }
    // Each run read the table as often and as far: the counts doubled.
    let n = |st: &str| -> Vec<i64> {
        st.split('(')
            .skip(1)
            .map(|x| x.split(')').next().unwrap().parse().unwrap())
            .collect()
    };
    let baseline = n(&stat_before);
    let since_setup = |st: &str| n(st).into_iter().zip(&baseline).map(|(n, before)| n - before).collect::<Vec<_>>();
    let (a, i, b) = (since_setup(&stat_serial), since_setup(&stat_inline), since_setup(&stat_parallel));
    assert_eq!(a.len(), 2, "{stat_serial}");
    // (seq_scan and seq_tup_read: twice and three times the serial run's, less the stats
    // query itself; and in the parallel run a scan for each worker of each parallel scan.)
    assert_eq!(i, [2 * a[0], 2 * a[1]], "{stat_serial} {stat_inline}");
    let workers = worker_scans(&mut s, QUERIES, "big");
    assert!(workers > 0, "parallel plans");
    // (The plans the 420,000 rows had.)
    assert_eq!(plans_where(&mut s, QUERIES, "Parallel Seq Scan on big", false), SCANS_SERIAL, "the queries planned without workers");
    assert_eq!(plans_where(&mut s, QUERIES, "Gather Merge", true), SCANS_MERGED, "the queries merged sorted from the workers");
    assert_eq!(b[0], 3 * a[0] + workers, "{stat_serial} {stat_parallel}");
    // (An error stops a scan at the first row it meets that fails: the serial scan meets it in
    // the updated table's heap order, the workers in storage order, a few hundred rows apart.)
    assert!((b[1] - 3 * a[1]).abs() <= 1000, "{stat_serial} {stat_parallel}");
    // Errors came out as errors.
    assert!(serial[10][0].starts_with("ERROR: integer out of range"), "{:?}", serial[10]);
    assert!(serial[11][0].starts_with("ERROR: LIKE pattern must not end"), "{:?}", serial[11]);
    assert!(serial[12][0].starts_with("ERROR: division by zero"), "{:?}", serial[12]);
    assert!(serial[17][0].starts_with("ERROR: integer out of range"), "{:?}", serial[17]);
    assert_eq!(serial[14].len(), 97, "{:?}", serial[14]);
    assert_eq!(serial[15].len(), 6, "{:?}", serial[15]);
}

/// Joins over the big table, whose hash join probes (and aggregates above them) run in the
/// parallel scan's workers (`exec::pipe`): rows in the serial order, errors at the same row.
const JOIN_QUERIES: &[&str] = &[
    // Inner joins: rows (their order shows), and aggregated in parts.
    "SELECT b.id, d.name, b.x FROM big b JOIN dim d ON b.g = d.k WHERE b.id > 41900",
    // (Ordered: the serial plan hashes, the parallel one sorts, so their groups come out
    // in different orders, as Postgres's do.)
    "SELECT d.name, count(*), sum(b.x), avg(b.id), min(b.s), max(d.w) FROM big b JOIN dim d ON b.g = d.k GROUP BY d.name ORDER BY 1",
    "SELECT d.w, count(*), sum(b.f) FROM big b JOIN dim d ON b.g = d.k WHERE b.s LIKE '%a%' GROUP BY d.w ORDER BY 1",
    // Several inner rows per key; a join condition beyond the keys.
    "SELECT b.id, m.k, m.t FROM big b JOIN multi m ON b.g = m.k AND m.t <> b.c WHERE b.id < 200",
    "SELECT m.t, count(*), sum(b.id) FROM big b JOIN multi m ON b.g = m.k AND b.x > m.k GROUP BY m.t",
    // Outer, semi and anti joins (keys that match nothing: dim has 60 of g's 97 values).
    "SELECT b.id, d.name FROM big b LEFT JOIN dim d ON b.g = d.k WHERE b.id % 500 = 1",
    "SELECT d.name IS NULL, count(*), sum(b.x) FROM big b LEFT JOIN dim d ON b.g = d.k GROUP BY 1",
    "SELECT count(*), sum(b.x) FROM big b WHERE EXISTS (SELECT 1 FROM dim d WHERE d.k = b.g AND d.w < 3)",
    "SELECT b.g, count(*) FROM big b WHERE NOT EXISTS (SELECT 1 FROM dim d WHERE d.k = b.g) GROUP BY b.g",
    // Two joins stacked over the scan.
    "SELECT d2.t, count(*), sum(b.x) FROM big b JOIN dim d ON b.g = d.k JOIN multi d2 ON d.w = d2.k GROUP BY d2.t",
    "SELECT b.id, d.name, d2.t FROM big b JOIN dim d ON b.g = d.k JOIN multi d2 ON d.w = d2.k WHERE b.id > 41900",
    // Keys of other types: a numeric meeting an integer, text.
    "SELECT d.name, count(*) FROM big b JOIN dim d ON b.n = d.k GROUP BY d.name",
    "SELECT count(*), min(b.id) FROM big b JOIN dim d ON b.c = d.c1",
    // Errors at a late row: in a key, in the join condition; a filter left to the
    // executor's thread (id % 3).
    "SELECT count(*) FROM big b JOIN dim d ON b.id * 100000 = d.k",
    "SELECT count(*) FROM big b JOIN dim d ON b.g = d.k AND 1 / (b.id - 41990) > -5",
    "SELECT d.name, count(*) FROM big b JOIN dim d ON b.g = d.k WHERE b.id % 3 = 0 GROUP BY d.name",
    // A LIMIT stopping early.
    "SELECT b.id, d.name FROM big b JOIN dim d ON b.g = d.k LIMIT 5",
    // Right and full joins probed in the workers: the inner rows nothing matched last.
    "SELECT d.k, b.id FROM big b RIGHT JOIN dim d ON b.g = d.k + 40 AND b.id < 200",
    "SELECT d.name, count(b.id), sum(b.x) FROM big b RIGHT JOIN dim d ON b.g = d.k + 30 GROUP BY d.name",
    "SELECT b.id, d.k FROM big b FULL JOIN dim d ON b.g = d.k + 50 AND b.id > 41900 WHERE b.id IS NULL OR b.id > 41990",
    // Aggregations over a projection of the join (a FROM subquery's computed outputs): its
    // keys and arguments through the projection, aggregated in the workers; one read only
    // in a CASE keeps the serial path unless another aggregate reads it whatever the row.
    "SELECT g2, w, sum(v), count(*) FROM (SELECT b.g % 5 AS g2, d.w, b.x * 2 AS v FROM big b JOIN dim d ON b.g = d.k) t GROUP BY g2, w",
    "SELECT g2, sum(CASE WHEN g2 = 1 THEN v ELSE 0 END), sum(v) FROM (SELECT b.g % 5 AS g2, b.x * 2 AS v FROM big b JOIN dim d ON b.g = d.k) t GROUP BY g2",
    "SELECT n, sum(CASE WHEN n = 'name 1' THEN v END) FROM (SELECT d.name AS n, b.x + 1 AS v FROM big b JOIN dim d ON b.g = d.k) t GROUP BY n",
    "SELECT count(*), sum(e) FROM (SELECT 100000 / (b.id - 41950) AS e FROM big b JOIN dim d ON b.g = d.k) t",
    // Groupings sorted on their keys (as TPC-H q13's): an outer join's unmatched rows; NULL
    // keys.
    "SELECT c, count(*) FROM (SELECT b.id % 15000 AS k, count(d.k) AS c FROM big b LEFT JOIN dim d ON b.g = d.k GROUP BY 1) t GROUP BY c ORDER BY 2 DESC, 1",
    "SELECT k, n, s FROM (SELECT d.k, count(b.id) AS n, sum(b.g) AS s FROM big b RIGHT JOIN dim d ON b.g = d.k + 30 AND b.id % 7 = 0 GROUP BY d.k) t ORDER BY n DESC, k LIMIT 15",
    "SELECT n, count(*) FROM (SELECT CASE WHEN b.id % 9 = 0 THEN NULL ELSE b.id % 12000 END AS k, count(*) AS n FROM big b JOIN dim d ON b.g = d.k GROUP BY 1) t GROUP BY n ORDER BY n",
    // A char(n) key (padded alike: no presort) among many groups.
    "SELECT c, count(*), sum(n), sum(s) FROM (SELECT b.c, b.id % 6000 AS k, count(*) AS n, sum(b.x) AS s FROM big b JOIN dim d ON b.g = d.k GROUP BY 1, 2) t GROUP BY c ORDER BY c",
    // Computed keys and arguments over two joins (TPC-H q07 / q09's shape: the joins'
    // column reorderings, projections over projections, read through by the grouping).
    "SELECT d.name, extract(year FROM date '2000-01-01' + b.g * 40) AS y, count(*), sum(b.x * (1 - d.w)) FROM big b JOIN dim d ON b.g = d.k JOIN multi m ON m.k = d.w GROUP BY 1, 2 ORDER BY 1, 2",
    // A probe few rows pass (7 of g's 97 values) under a filter of columns after its key's:
    // only those rows read past the key (`Pre::decode_split`, TPC-H q10's and q21's shape);
    // a filter that can raise an error is checked on every row as before.
    "SELECT d.name, count(*), sum(b.x), max(b.s) FROM big b JOIN dim d ON b.g = d.k + 90 WHERE b.c = 'b' AND b.s > '4' GROUP BY d.name ORDER BY 1",
    "SELECT b.id, d.k, b.f FROM big b JOIN dim d ON b.g = d.k + 90 WHERE b.id > 40000 AND (b.s LIKE 'a%' OR b.x IS NULL) AND b.n < 30",
    "SELECT count(*) FROM big b JOIN dim d ON b.g = d.k + 90 WHERE b.x / (b.id - 41990) > -1",
];

/// `JOIN_QUERIES` planned without a Parallel Seq Scan of big when workers are on (as with
/// 420,000 rows), and those grouped sorted above a Gather Merge (with 420,000 rows 20 and 28
/// too: their groups' sort cost under a hundredth of the scan there, and a path that costs
/// no more than a hundredth over another and comes sorted replaces it; here they are hashed
/// above a Gather, as `QUERIES`' would be but for the page cost its test sets).
const JOINS_SERIAL: &[usize] = &[16, 18, 19, 24, 26, 27];
const JOINS_MERGED: &[usize] = &[1, 2, 4, 6, 8, 9, 11, 15, 21, 22, 29];

#[test]
fn parallel_joins_match_serial() {
    on_session_thread(|| tenth(parallel_joins_match_serial_inner));
}

fn parallel_joins_match_serial_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_tenth(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(TENTH).unwrap();
    let spills = pg_engine::txn::TXN_SPILLS.load(std::sync::atomic::Ordering::Relaxed);
    s.query(
        "CREATE TABLE big (id int NOT NULL, g int, x numeric(12,2), s text, f float8, c char(1), n numeric)",
    )
    .unwrap();
    s.query(
        "INSERT INTO big SELECT i, i % 97, CASE WHEN i % 11 = 0 THEN NULL ELSE (i % 1000) / 10.0 END, \
         md5(i::text), i / 7.0, chr(97 + i % 3), (i % 50)::numeric(10, 2) \
         FROM generate_series(1, 42000) i",
    )
    .unwrap();
    s.query(
        "CREATE TABLE dim (k int PRIMARY KEY, name text, w int, c1 char(1)); \
         INSERT INTO dim SELECT k, 'name ' || (k % 13), k % 7, chr(97 + k % 2) FROM generate_series(0, 59) k; \
         CREATE TABLE multi (k int, t text); \
         INSERT INTO multi SELECT k % 40, 't' || k FROM generate_series(1, 120) k; \
         ANALYZE big; ANALYZE dim; ANALYZE multi",
    )
    .unwrap();
    spilled(spills, 1);
    let run = |s: &mut Session| -> Vec<Vec<String>> { JOIN_QUERIES.iter().map(|q| out(s, q)).collect() };
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial_plans: Vec<&str> = JOIN_QUERIES.iter().map(|q| grouping(&mut s, q)).collect();
    let before = pg_engine::exec::parscan::pipelined();
    let serial = run(&mut s);
    assert_eq!(pg_engine::exec::parscan::pipelined(), before, "no parallel scan with 0 workers");
    let stat_serial = seq_read(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let vrows = pg_engine::exec::parscan::VECTOR_ROWS.load(std::sync::atomic::Ordering::Relaxed);
    let split = pg_engine::exec::parscan::SPLIT_PASSED.load(std::sync::atomic::Ordering::Relaxed);
    let parallel = run(&mut s);
    assert!(
        pg_engine::exec::parscan::SPLIT_PASSED.load(std::sync::atomic::Ordering::Relaxed) > split + 30_000,
        "rows a probe dropped by their key alone"
    );
    assert!(pg_engine::exec::parscan::pipelined() > before, "join probes ran in the workers");
    assert!(
        pg_engine::exec::parscan::VECTOR_ROWS.load(std::sync::atomic::Ordering::Relaxed) > vrows,
        "probes looked up from column batches"
    );
    let stat_parallel = seq_read(&mut s);
    let parallel_plans: Vec<&str> = JOIN_QUERIES.iter().map(|q| grouping(&mut s, q)).collect();
    for (i, ((q, a), b)) in JOIN_QUERIES.iter().zip(&serial).zip(&parallel).enumerate() {
        assert_same(q, a, b, (serial_plans[i], parallel_plans[i]));
    }
    // The big table was read as often and as far (rows the joins dropped too).
    let n = |st: &str| -> Vec<i64> {
        st.split('(')
            .skip(1)
            .map(|x| x.split(')').next().unwrap().parse().unwrap())
            .collect()
    };
    let (a, b) = (n(&stat_serial), n(&stat_parallel));
    assert_eq!(a.len(), 2, "{stat_serial}");
    // (And in the parallel run a scan for each worker of each parallel scan of it.)
    let workers = worker_scans(&mut s, JOIN_QUERIES, "big");
    assert!(workers > 0, "parallel plans");
    assert_eq!(plans_where(&mut s, JOIN_QUERIES, "Parallel Seq Scan on big", false), JOINS_SERIAL, "the queries planned without workers");
    assert_eq!(plans_where(&mut s, JOIN_QUERIES, "Gather Merge", true), JOINS_MERGED, "the queries merged sorted from the workers");
    assert_eq!(b[0], 2 * a[0] + workers, "{stat_serial} {stat_parallel}");
    assert_eq!(b[1], 2 * a[1], "{stat_serial} {stat_parallel}");
    assert!(serial[13][0].starts_with("ERROR: integer out of range"), "{:?}", serial[13]);
    assert!(serial[14][0].starts_with("ERROR: division by zero"), "{:?}", serial[14]);
    assert!(serial[0].len() > 30, "{:?}", serial[0].len());
    let last = JOIN_QUERIES.len() - 1;
    assert!(serial[last][0].starts_with("ERROR: division by zero"), "{:?}", serial[last]);
    assert!(serial[last - 1].len() > 5 && serial[last - 2].len() > 5, "{:?}", &serial[last - 2..]);
    // Probes looked up from column batches (`exec::vector`) give what the row path gives.
    let rows = pg_engine::exec::parscan::without_vectors(|| run(&mut s));
    for ((q, a), b) in JOIN_QUERIES.iter().zip(&rows).zip(&parallel) {
        assert_eq!(a, b, "{q}: column batches");
    }
    // Repeated inner keys, including NULL and the empty string. Some
    // probes miss, others join twice. Group order and float input order
    // must survive the change from row probes to batches in a chunk.
    s.query(
        "CREATE TABLE labels (k int, label text); \
         INSERT INTO labels SELECT i % 60, CASE i % 13 WHEN 0 THEN NULL WHEN 1 THEN '' ELSE 'group ' || (i % 13) END \
           FROM generate_series(0,119) i; ANALYZE labels",
    ).unwrap();
    let q = "SELECT d.label, count(*), count(b.x), sum(b.f), avg(b.f) \
             FROM big b JOIN labels d ON b.g=d.k GROUP BY d.label ORDER BY 1";
    let got = out(&mut s, q);
    assert_eq!(got.len(), 13, "repeated inner keys");
    assert_eq!(got, pg_engine::exec::parscan::without_vectors(|| out(&mut s, q)), "repeated inner keys");
}

/// A hash join probing an indexed integer column of a big table with few keys: the scan
/// reads the keys' index entries first (`scan::probe_keys`) and its workers drop the rows of
/// other keys before reading a column of them. The rows, their order, the errors and the
/// table's statistics (a sequential scan of every row; no index scan) are the serial plan's.
const KEYED_QUERIES: &[&str] = &[
    // Aggregated above the join; rows sent; a filter that raises no error; a semi join.
    "SELECT count(*), sum(b.v), min(b.id), max(d.name) FROM bigk b JOIN dk d ON b.k = d.k",
    "SELECT b.id, b.k, d.name FROM bigk b JOIN dk d ON b.k = d.k WHERE b.s LIKE 'a%' OR b.v IS NULL ORDER BY b.id",
    "SELECT count(*), sum(b.id::bigint) FROM bigk b WHERE b.k IN (SELECT k FROM dk WHERE w < 3)",
    "SELECT b.id FROM bigk b JOIN dk d ON b.k = d.k LIMIT 5",
    // Not read by key: a filter that can raise an error (row 77's would be passed over), a
    // left join (a row without a match is returned), a key column without an index.
    "SELECT count(*) FROM bigk b JOIN dk d ON b.k = d.k WHERE 100 / (b.id - 77) > -200",
    "SELECT count(*), count(d.k) FROM bigk b LEFT JOIN dk d ON b.k = d.k",
    "SELECT count(*), sum(b.v) FROM bigk b JOIN dk d ON b.j = d.k",
    // Read by key from the primary key's index (added after the rows, as a bulk load's).
    "SELECT count(*), sum(b.v), min(b.s) FROM bigk b JOIN dk d ON b.u = d.k WHERE b.v > 10",
];

/// The transactions of `probe_keys_read_from_an_index`'s load that spilled, as with 420,000
/// rows (`spilled`).
const PROBE_SPILLS: usize = 0;

fn keyed_stats(s: &mut Session) -> String {
    out(s, "SELECT pg_stat_force_next_flush()");
    out(
        s,
        "SELECT seq_scan, seq_tup_read, coalesce(idx_scan, 0), coalesce(idx_tup_fetch, 0) FROM pg_stat_user_tables WHERE relname = 'bigk'",
    )
    .join(",")
}

#[test]
fn probe_keys_read_from_an_index() {
    on_session_thread(|| tenth(probe_keys_read_from_an_index_inner));
}

fn probe_keys_read_from_an_index_inner() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open_tenth(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(TENTH).unwrap();
    let spills = pg_engine::txn::TXN_SPILLS.load(Relaxed);
    // (About 21 rows a key of `k`; `j` has the same values and no index; `u` leads the
    // primary key. `dk`: 40 keys of
    // the table's, one past int4, one no row has. `dmany`: keys of 15% of the rows.)
    s.query(
        "CREATE TABLE bigk (id int NOT NULL, k int, j int, v numeric(12,2), s text, u int NOT NULL); \
         INSERT INTO bigk SELECT i, CASE WHEN i % 503 = 0 THEN NULL ELSE i % 2000 END, i % 2000, \
           CASE WHEN i % 13 = 0 THEN NULL ELSE (i % 1000) / 10.0 END, md5(i::text), (i + 7) % 2000 FROM generate_series(1, 42000) i; \
         CREATE INDEX bigk_k ON bigk (k, id); \
         ALTER TABLE bigk ADD PRIMARY KEY (u, id); \
         CREATE TABLE dk (k bigint PRIMARY KEY, name text, w int); \
         INSERT INTO dk SELECT k * 49 + 3, 'name ' || k, k % 7 FROM generate_series(0, 39) k; \
         INSERT INTO dk VALUES (9000000000, 'past int4', 0), (-5, 'no row', 1); \
         CREATE TABLE dmany AS SELECT g AS k FROM generate_series(0, 299) g; \
         ANALYZE bigk; ANALYZE dk; ANALYZE dmany",
    )
    .unwrap();
    spilled(spills, PROBE_SPILLS);
    // (The plans under test are hash joins over the big table's sequential scan, as
    // PostgreSQL costs q17's: the index stays, for the executor to read the keys from.)
    s.query("SET enable_nestloop = off; SET enable_mergejoin = off; SET enable_indexscan = off; SET enable_bitmapscan = off; SET enable_indexonlyscan = off")
        .unwrap();
    let keyed = || pg_engine::exec::scan::PROBE_KEYED.load(Relaxed);
    let passed = || pg_engine::exec::parscan::KEYED_PASSED.load(Relaxed);
    // Each query's rows, and whether its scan read its probe's keys.
    let run = |s: &mut Session| -> Vec<(Vec<String>, bool)> {
        KEYED_QUERIES
            .iter()
            .map(|q| {
                let k = keyed();
                (out(s, q), keyed() > k)
            })
            .collect()
    };
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {}", KEYED_QUERIES[0])).join(" ");
    assert!(plan.contains("Hash Join") && plan.contains("Seq Scan on bigk"), "{plan}");
    let p0 = passed();
    let stat_before = keyed_stats(&mut s);
    let serial = run(&mut s);
    assert!(serial.iter().all(|(_, k)| !k), "no keys read with 0 workers");
    let stat_serial = keyed_stats(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let parallel = run(&mut s);
    // (The LIMIT's scan reads by key when it runs in workers at all: a few rows' scan may not.)
    let flags: Vec<bool> = parallel.iter().enumerate().filter(|(i, _)| *i != 3).map(|(_, (_, k))| *k).collect();
    assert_eq!(flags, [true, true, true, false, false, false, true], "the scans that read their probes' keys");
    assert!(passed() > p0 + 3 * 41_000, "rows dropped by their keys: {}", passed() - p0);
    let stat_parallel = keyed_stats(&mut s);
    for ((q, a), b) in KEYED_QUERIES.iter().zip(&serial).zip(&parallel) {
        assert_eq!(a.0, b.0, "{q}");
    }
    assert!(serial[0].0[0].starts_with("[Int8(8"), "{:?}", serial[0]);
    assert!(serial[4].0[0].starts_with("ERROR: division by zero"), "{:?}", serial[4]);
    // Every row counted as read by a sequential scan, both ways; no index scan either way.
    let n = |st: &str| -> Vec<i64> { st.split('(').skip(1).map(|x| x.split(')').next().unwrap().parse().unwrap()).collect() };
    let (z, a, b) = (n(&stat_before), n(&stat_serial), n(&stat_parallel));
    assert_eq!(a.len(), 4, "{stat_serial}");
    // (And in the parallel run a scan for each worker of each parallel scan of it.)
    let workers = worker_scans(&mut s, KEYED_QUERIES, "bigk");
    assert!(workers > 0, "parallel plans");
    assert_eq!((b[0] - a[0], b[1] - a[1]), (a[0] - z[0] + workers, a[1] - z[1]), "{stat_before} {stat_serial} {stat_parallel}");
    assert!(a[1] - z[1] > 6 * 42_000, "{stat_before} {stat_serial}");
    assert_eq!((a[2], a[3], b[2], b[3]), (0, 0, 0, 0), "{stat_serial} {stat_parallel}");
    // The table's files written again (VACUUM: in a store writing column blocks, storage
    // format 5, as column blocks, whose rows of other keys a scan passes over by their key
    // columns, `Scan::pass_keys`): the same rows, and every row counted as read still.
    let need0 = pg_engine::exec::scan::NEED_BLOCK_ROWS.load(Relaxed);
    s.query("VACUUM bigk").unwrap();
    if std::env::var("ROLL_COLBLOCKS").is_ok_and(|v| v == "1") {
        // (VACUUM's measure of a table in column blocks: the rows' indexed columns decoded from
        // the blocks, `decode_table_row_need_block`, no row made; debug builds make them all.)
        let decoded = pg_engine::exec::scan::NEED_BLOCK_ROWS.load(Relaxed) - need0;
        assert!(cfg!(debug_assertions) || decoded > 0, "VACUUM's rows decoded from the columns: {decoded}");
    }
    let blocks = || pg_engine::exec::parscan::KEYED_BLOCK_PASSED.load(Relaxed);
    let passed_cols = || pg_engine::exec::parscan::PASSED_COL_ROWS.load(Relaxed);
    let (b0, pc0, st0) = (blocks(), passed_cols(), keyed_stats(&mut s));
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial2 = run(&mut s);
    let st1 = keyed_stats(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let parallel2 = run(&mut s);
    let st2 = keyed_stats(&mut s);
    for ((q, a), b) in KEYED_QUERIES.iter().zip(&serial2).zip(&parallel2) {
        assert_eq!(a.0, b.0, "{q}: after VACUUM");
    }
    let (z, a, b) = (n(&st0), n(&st1), n(&st2));
    let workers = worker_scans(&mut s, KEYED_QUERIES, "bigk");
    assert_eq!((b[0] - a[0], b[1] - a[1]), (a[0] - z[0] + workers, a[1] - z[1]), "after VACUUM: {st0} {st1} {st2}");
    // A scan no batch kernel reads, its rows of some columns sent on in flat batches (a hash
    // join's build side, as TPC-H q14's part): in a store writing column blocks, those columns
    // taken from the blocks' columns (`run_rows_proj_cols`), no row made.
    const BUILT: &str = "SELECT count(*), sum(a.id::bigint), sum(b.u::bigint), max(b.s) FROM bigk a JOIN bigk b ON a.id = b.id";
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial_built = out(&mut s, BUILT);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let proj_cols = || pg_engine::exec::parscan::PROJ_COL_ROWS.load(Relaxed);
    let c1 = proj_cols();
    assert_eq!(out(&mut s, BUILT), serial_built, "{BUILT}");
    if std::env::var("ROLL_COLBLOCKS").is_ok_and(|v| v == "1") {
        assert!(proj_cols() > c1 + 40_000, "rows taken from the blocks' columns: {}", proj_cols() - c1);
    }
    if std::env::var("ROLL_COLBLOCKS").is_ok_and(|v| v == "1") {
        assert!(blocks() > b0 + 3 * 30_000, "rows passed over by key columns: {}", blocks() - b0);
        // (The rows the batch filter passed, sent on as rows: decoded from the blocks' columns,
        // `run_rows_passed`, the same rows serial and parallel.)
        assert!(passed_cols() > pc0, "rows the filter passed decoded from the columns");
    }
    // Rows changed since: moved to a key of the table's and away from one, deleted, added.
    s.query(
        "UPDATE bigk SET k = 3 WHERE id IN (17, 25017); UPDATE bigk SET k = 7 WHERE k = 52 AND id < 10000; \
         DELETE FROM bigk WHERE k = 101 AND id > 30000; INSERT INTO bigk VALUES (500001, 150, 150, 1.5, 'added', 150)",
    )
    .unwrap();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial = run(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let parallel = run(&mut s);
    assert!(parallel[0].1 && parallel[1].1 && parallel[2].1 && parallel[7].1, "read by key after the changes");
    // (Not the LIMIT without an ORDER BY: an updated table's serial scan reads in heap order.)
    for (i, ((q, a), b)) in KEYED_QUERIES.iter().zip(&serial).zip(&parallel).enumerate() {
        if i != 3 {
            assert_eq!(a.0, b.0, "{q}: after changes");
        }
    }
    // A transaction that has written reads its own rows: not by key (its entries aren't the
    // store's), the same rows.
    s.query("BEGIN; INSERT INTO bigk VALUES (500002, 3, 3, 2.5, 'own', 3)").unwrap();
    let k2 = keyed();
    let own = out(&mut s, KEYED_QUERIES[0]);
    assert_eq!(keyed(), k2, "not by key in a transaction that wrote");
    s.query("SET LOCAL max_parallel_workers_per_gather = 0").unwrap();
    assert_eq!(own, out(&mut s, KEYED_QUERIES[0]));
    s.query("ROLLBACK").unwrap();
    // Keys that 15% of the rows have: given up after the first of them, the same rows.
    let q = "SELECT count(*), sum(b.id::bigint) FROM bigk b JOIN dmany d ON b.k = d.k";
    let k3 = keyed();
    let dense = out(&mut s, q);
    assert_eq!(keyed(), k3, "a probe too many rows pass isn't read by key");
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    assert_eq!(dense, out(&mut s, q));
    // With everything in the last level the keys' entries are read there (`storage::walk`),
    // the changed rows' versions among them: the same rows.
    last_level_only(&s);
    let serial = run(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let walked = walked_ranges();
    let parallel = run(&mut s);
    assert!(walked_ranges() >= walked + 3 * 40, "ranges walked: {}", walked_ranges() - walked);
    assert!(parallel[0].1 && parallel[1].1 && parallel[2].1 && parallel[7].1, "read by key in the last level");
    for (i, ((q, a), b)) in KEYED_QUERIES.iter().zip(&serial).zip(&parallel).enumerate() {
        if i != 3 {
            assert_eq!(a.0, b.0, "{q}: in the last level");
        }
    }
}

/// The session's database with every row in its store's last level (flushed, compacted).
fn last_level_only(s: &Session) {
    let store = s.state.db.store.clone();
    store.flush_memtables().unwrap();
    store.compact().unwrap();
}

/// Key ranges read from the last level alone (`storage::walk`).
fn walked_ranges() -> u64 {
    pg_engine::storage::walk::RANGES.load(std::sync::atomic::Ordering::Relaxed)
}

#[test]
fn dense_fetches_match_a_scan() {
    on_session_thread(dense_fetches_match_a_scan_inner);
}

/// pgbench's range read (`SELECT abalance FROM pgbench_accounts WHERE aid BETWEEN ...`): a
/// primary key added after the rows, read by an index scan that fetches its entries' rows a
/// dense run at a time (`ScanNode::fetch_dense_ref`; in a store writing column blocks
/// `fetch_dense_cols`, the rows matched to the entries by their keys' values and left unmade).
/// Its rows are a sequential scan's, in ranges across blocks, with in one range: a gap of rows
/// deleted and compacted away, rows updated since (their new versions in the memtable, over the
/// block's), a row deleted since (its deletion in the memtable). The same through other
/// indexes of the table: a unique one whose entries a run of one key isn't looked for in
/// (`distinct_entries`), with rows updated not in place (an indexed column changed: its entries
/// of one key at two versions); a deferrable unique constraint's and a nullable unique index's,
/// which are looked through for runs of one key; and one of many rows a key.
fn dense_fetches_match_a_scan_inner() {
    use pg_engine::exec::scan::DENSE_COL_ROWS;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE acc (aid int NOT NULL, bid int, abalance int, filler char(84), u int NOT NULL, dd int NOT NULL, nn int, note text); \
         INSERT INTO acc SELECT i, (i - 1) / 1000 + 1, i % 977, '', i + 100000, i + 200000, CASE WHEN i % 50 = 0 THEN NULL ELSE i + 300000 END \
           FROM generate_series(1, 20000) i; \
         ALTER TABLE acc ADD PRIMARY KEY (aid); \
         CREATE UNIQUE INDEX acc_u ON acc (u); \
         ALTER TABLE acc ADD CONSTRAINT acc_dd UNIQUE (dd) DEFERRABLE; \
         CREATE UNIQUE INDEX acc_nn ON acc (nn); \
         CREATE INDEX acc_bid ON acc (bid); \
         DELETE FROM acc WHERE aid BETWEEN 5040 AND 5047 OR aid = 5100",
    )
    .unwrap();
    s.query("VACUUM ANALYZE acc").unwrap();
    last_level_only(&s);
    // (bid changed: not in place, every index given a new entry of the row's key.)
    s.query("UPDATE acc SET abalance = -aid, bid = bid + 30 WHERE aid IN (5060, 5061, 12345); DELETE FROM acc WHERE aid = 5070").unwrap();
    // A dense range of row IDs, but the index omits some live rows.
    // The value fetched after each gap must still belong to that entry.
    s.query("SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
    let sparse = "SELECT aid FROM acc WHERE nn BETWEEN 300040 AND 300080 ORDER BY nn";
    assert!(out(&mut s, &format!("EXPLAIN (COSTS OFF) {sparse}")).join(" ").contains("Index Scan using acc_nn "));
    let wanted: Vec<_> = (40..=80).filter(|&i| i != 50).map(|i| format!("[Int4({i})]")).collect();
    assert_eq!(out(&mut s, sparse), wanted);
    let ranges = [(5001, 5100), (5001, 6000), (4990, 5200), (5065, 5075), (12000, 12999), (1, 1000), (19500, 20100)];
    // (Each index, the offset of its column's values from aid's.)
    let ixs = [("aid", 0, "acc_pkey"), ("u", 100000, "acc_u"), ("dd", 200000, "acc_dd"), ("nn", 300000, "acc_nn")];
    let read = |s: &mut Session, index: bool| -> Vec<(String, Vec<String>)> {
        let set = match index {
            true => "SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_indexscan = on",
            false => "SET enable_seqscan = on; SET enable_bitmapscan = off; SET enable_indexscan = off",
        };
        s.query(set).unwrap();
        let mut qs = Vec::new();
        for (c, off, ix) in ixs {
            for (a, b) in ranges {
                let (a, b) = (a + off, b + off);
                qs.push((format!("SELECT abalance FROM acc WHERE {c} BETWEEN {a} AND {b}"), ix));
                qs.push((format!("SELECT aid, abalance FROM acc WHERE {c} BETWEEN {a} AND {b} ORDER BY {c}"), ix));
                qs.push((format!("SELECT sum(abalance) FROM acc WHERE {c} BETWEEN {a} AND {b}"), ix));
            }
        }
        for (a, b) in [(5, 6), (13, 13), (36, 36)] {
            qs.push((format!("SELECT aid, abalance FROM acc WHERE bid BETWEEN {a} AND {b}"), "acc_bid"));
        }
        let mut got = Vec::new();
        for (q, ix) in qs {
            if index {
                let plan = out(s, &format!("EXPLAIN (COSTS OFF) {q}")).join(" ");
                assert!(plan.contains(&format!("Index Scan using {ix} ")), "{q}: {plan}");
            }
            let mut rows = out(s, &q);
            // (A form without ORDER BY has no order: a sequential scan's need not be the key's.)
            if !q.contains("ORDER BY") {
                rows.sort();
            }
            got.push((q, rows));
        }
        got
    };
    let scanned = read(&mut s, false);
    let d0 = DENSE_COL_ROWS.load(std::sync::atomic::Ordering::Relaxed);
    let fetched = read(&mut s, true);
    for ((q, a), (_, b)) in scanned.iter().zip(&fetched) {
        assert_eq!(a, b, "{q}");
    }
    assert_eq!(scanned[1].1.len(), 100 - 9 - 1, "the range with the gap and the deletion");
    assert_eq!(scanned[scanned.len() - 1].1.len(), 2, "the rows updated into bid 36");
    if std::env::var("ROLL_COLBLOCKS").is_ok_and(|v| v == "1") {
        let d = DENSE_COL_ROWS.load(std::sync::atomic::Ordering::Relaxed) - d0;
        assert!(d > 12_000, "entries matched to rows of column blocks: {d}");
    }
    // Values absent from the stored row use the added column default.
    // The replacement version has an explicit NULL.
    s.query("ALTER TABLE acc ADD COLUMN f float8 DEFAULT 1.5; UPDATE acc SET f = NULL WHERE aid = 5001").unwrap();
    let sum = "SELECT sum(f) FROM acc WHERE aid BETWEEN 5001 AND 5100";
    assert!(out(&mut s, &format!("EXPLAIN (COSTS OFF) {sum}")).join(" ").contains("Index Scan using acc_pkey "));
    let fetches = |s: &mut Session| {
        out(s, "SELECT pg_stat_force_next_flush()");
        let r = s.query("SELECT idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'acc_pkey'").unwrap();
        r[0].rows[0][0].as_i64().unwrap()
    };
    let before = fetches(&mut s);
    assert_eq!(out(&mut s, sum), ["[Float8(133.5)]"]);
    assert_eq!(fetches(&mut s) - before, 90, "one heap fetch per row, including the NULL");
    // Install these out of order. The sum must follow the index order.
    s.query("UPDATE acc SET f = 1 WHERE aid = 5004; UPDATE acc SET f = 1e30 WHERE aid = 5002; UPDATE acc SET f = -1e30 WHERE aid = 5003").unwrap();
    assert_eq!(out(&mut s, "SELECT sum(f) FROM acc WHERE aid BETWEEN 5001 AND 5004"), ["[Float8(1.0)]"]);
    // A run of equal keys crosses a batch boundary. Its TIDs run
    // in a different order after the indexed update. The sum sees it.
    s.query(
        "CREATE TABLE ties(id int PRIMARY KEY, k int, x float8); \
         INSERT INTO ties SELECT i, CASE WHEN i = 127 THEN -1 WHEN i BETWEEN 128 AND 129 THEN 127 ELSE i END, \
             CASE i WHEN 127 THEN 1 WHEN 128 THEN 1e30 WHEN 129 THEN -1e30 ELSE 0 END \
             FROM generate_series(1,300) i; \
         CREATE INDEX ties_k ON ties(k); UPDATE ties SET k=127 WHERE id=127; ANALYZE ties",
    ).unwrap();
    let tied = "SELECT sum(x) FROM ties WHERE k BETWEEN 1 AND 300";
    assert!(out(&mut s, &format!("EXPLAIN (COSTS OFF) {tied}")).join(" ").contains("Index Scan using ties_k "));
    assert_eq!(out(&mut s, tied), ["[Float8(1.0)]"], "ties across batches");
    // A prepared statement executed again after the table's values may be compressed
    // (`sizing::tracked`, asked once an execution): its rows with such a value, in a column
    // block, are put back, not sent as stored.
    s.query("PREPARE notes(int) AS SELECT aid, note FROM acc WHERE aid BETWEEN $1 AND $1 + 99").unwrap();
    let before = out(&mut s, "EXECUTE notes(9001)");
    assert_eq!(before.len(), 100);
    s.query("UPDATE acc SET note = repeat('abcdef', 20000) WHERE aid = 9050").unwrap();
    last_level_only(&s);
    let after = out(&mut s, "EXECUTE notes(9001)");
    assert_eq!(after.len(), 100);
    let long = "abcdef".repeat(20000);
    assert_eq!(after.iter().filter(|r| r.contains(&long)).count(), 1, "the compressed value put back");
}

#[test]
fn wide_rows_read_in_place_match_serial() {
    on_session_thread(wide_rows_read_in_place_match_serial_inner);
}

/// A wide table's rows read in place by the workers (`parscan::LazyBuf::read`) where a scan
/// reads few of its columns: only those are found in the row, the ones between stepped over
/// a run at a time. The rows and values are the serial scan's: through a partial aggregate
/// (`partial_row`), a grouped one and a filter (`run_rows_in`), with a column added after
/// rows were stored (rows of two stored widths, the older ones' value the column's default)
/// and long strings in a column the scans read. (Values stored out of line never reach the
/// workers: a table that may hold them is read serially, `sizing::reads_tracked`.)
fn wide_rows_read_in_place_match_serial_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    // (c1 the row's number; then integers and strings alternately, as 362's wide_scan.)
    let cols: Vec<String> = (2..=30)
        .map(|i| if i % 2 == 1 { format!("g % {} AS c{i}", i * 7 + 3) } else { format!("'v' || (g % {}) AS c{i}", i * 13 + 5) })
        .collect();
    s.query(&format!("CREATE TABLE w AS SELECT g AS c1, {} FROM generate_series(1, 70000) g", cols.join(", "))).unwrap();
    s.query("ALTER TABLE w ADD COLUMN extra int DEFAULT 7").unwrap();
    s.query(&format!("INSERT INTO w SELECT g AS c1, {}, g % 11 FROM generate_series(70001, 80000) g", cols.join(", "))).unwrap();
    s.query("UPDATE w SET c10 = repeat(md5(c1::text), 20) WHERE c1 % 9973 = 0").unwrap();
    s.query("VACUUM ANALYZE w").unwrap();
    const WIDE_QUERIES: &[&str] = &[
        "SELECT sum(c17), count(c28), max(c2), sum(extra), count(*) FROM w",
        "SELECT max(length(c10)), sum(c27), min(c30) FROM w",
        "SELECT c4, count(*), max(c29), sum(extra) FROM w GROUP BY c4 ORDER BY c4",
        "SELECT c1, c3, c26, extra FROM w WHERE c5 % 7 = 1 AND c28 LIKE 'v1%' ORDER BY c1",
        "SELECT c1, length(c10), extra FROM w WHERE c25 = 3 OR c1 % 9973 = 0 ORDER BY c1",
    ];
    let run = |s: &mut Session| -> Vec<Vec<String>> { WIDE_QUERIES.iter().map(|q| out(s, q)).collect() };
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial = run(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let before = pg_engine::exec::parscan::started();
    let parallel = run(&mut s);
    assert!(pg_engine::exec::parscan::started() > before, "the scans ran in parallel");
    for ((q, a), b) in WIDE_QUERIES.iter().zip(&serial).zip(&parallel) {
        assert_eq!(a, b, "{q}");
    }
    assert!(serial[1][0].contains("640"), "the long strings read: {:?}", serial[1]);
    assert!(serial[3].len() > 100 && serial[4].iter().any(|r| r.contains("640")), "{} {:?}", serial[3].len(), serial[4].len());
}

#[test]
fn flat_batches_of_column_blocks_match_serial() {
    on_session_thread(flat_batches_of_column_blocks_match_serial_inner);
}

/// A parallel scan that sends some columns of its rows in flat batches (`Msg::Flat`: a hash
/// join's build side, a sort's rows, an aggregation reading them whole through
/// `ParScan::next_flat`), over a table whose rows a compaction put in column blocks in a store
/// writing them (`run_rows_proj_cols`), with a column added after rows were stored (its value
/// the default where a block's rows lack it): the serial scan's rows and values, in memory and
/// with the aggregation spilling (agent 362's `a362_agg_batches`' statements). (The floats are
/// whole numbers and eighths, so a sum doesn't depend on the order of its terms where the
/// parallel plan adds in parts; `string_agg` shows the rows' order.)
fn flat_batches_of_column_blocks_match_serial_inner() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE fb (id int, k int, f float8, d date, t text, pad text); \
         INSERT INTO fb SELECT i, CASE WHEN i % 41 = 0 THEN NULL ELSE ((i::bigint * 7919) % 5000)::int END, \
           CASE WHEN i % 61 = 0 THEN 1e9::float8 * (i % 7) ELSE (i % 13) / 8.0 END, \
           DATE '2021-03-01' + (i % 9), 't' || (i % 11), repeat('p', 30) FROM generate_series(1, 300000) i",
    )
    .unwrap();
    last_level_only(&s);
    s.query("ALTER TABLE fb ADD COLUMN e int DEFAULT 5").unwrap();
    s.query("INSERT INTO fb SELECT i, i % 5000, (i % 9) / 4.0, DATE '2021-04-01', 'n' || (i % 7), 'q', i % 17 FROM generate_series(300001, 315000) i").unwrap();
    s.query("ANALYZE fb").unwrap();
    s.query("SET enable_sort = off").unwrap();
    const FLAT_QUERIES: &[&str] = &[
        "SELECT count(*), sum(a.f), sum(b.e), max(b.t) FROM fb a JOIN fb b ON a.id = b.id",
        "SELECT k % 7 AS m, count(*), sum(f), sum(id / 7.0::float8), sum(e), md5(string_agg(id::text, ',')) FROM fb GROUP BY 1",
        "SELECT k % 5 AS m, d, count(*), md5(string_agg(t || id || e, ',')) FROM fb GROUP BY 1, 2",
        "SELECT sum(f), md5(string_agg(t, '')), max(d), count(k), sum(e) FROM fb",
        "SELECT k, count(*), md5(string_agg(id::text, ',')) FROM fb GROUP BY k",
        "SET work_mem = '64kB'",
        "SELECT k, count(*), sum(f), sum(e) FROM fb GROUP BY k",
        "SELECT count(*), sum(c), sum(s) FROM (SELECT k, count(*) AS c, sum(id) AS s FROM fb GROUP BY k) g",
        "SELECT k % 1000 AS m, id % 3 AS l, count(*), md5(string_agg(id::text, ',')) FROM fb GROUP BY 1, 2",
        "RESET work_mem",
        "RESET enable_sort",
        "SELECT id, t, e FROM fb ORDER BY f DESC, id LIMIT 30",
    ];
    // (Groups come in a hash table's order, which isn't the serial plan's where the parallel one
    // aggregates in parts: compared as sets. A group's string_agg shows its rows' order.)
    let run = |s: &mut Session| -> Vec<Vec<String>> {
        FLAT_QUERIES
            .iter()
            .map(|q| {
                let mut rows = out(s, q);
                if !q.contains("ORDER BY") {
                    rows.sort();
                }
                rows
            })
            .collect()
    };
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial = run(&mut s);
    s.query("SET enable_sort = off; SET max_parallel_workers_per_gather = 2").unwrap();
    let (before, p0) = (pg_engine::exec::parscan::started(), pg_engine::exec::parscan::PROJ_COL_ROWS.load(Relaxed));
    let parallel = run(&mut s);
    assert!(pg_engine::exec::parscan::started() > before, "the scans ran in parallel");
    for ((q, a), b) in FLAT_QUERIES.iter().zip(&serial).zip(&parallel) {
        assert_eq!(a, b, "{q}");
    }
    assert!(serial[0][0].starts_with("[Int8(315000)"), "every row joined: {:?}", serial[0]);
    if std::env::var("ROLL_COLBLOCKS").is_ok_and(|v| v == "1") {
        let p = pg_engine::exec::parscan::PROJ_COL_ROWS.load(Relaxed) - p0;
        // (Rows of the blocks the compaction wrote as column blocks: not every block is one.)
        assert!(p > 50_000, "rows taken from the blocks' columns into flat batches: {p}");
    }
}

#[test]
fn col_rows_aggregate_as_made_rows() {
    on_session_thread(col_rows_aggregate_as_made_rows_inner);
}

/// A parallel aggregation's row path (filters and aggregates the column batches don't take:
/// LIKE, min / max over text) over a table whose rows a compaction put in column blocks: a
/// column block's row read from the block's columns (`partial_col_row`, storage format 5) gives
/// what the row made whole gives (`partial_row`) and the serial scan's. The shapes of agent 362's
/// `a362_minmax_text`: NULLs, NULL-only filters, char(n) ties, a column dropped between two read
/// ones, columns added after the blocks' rows with a default and without; grouped, and below a
/// join.
fn col_rows_aggregate_as_made_rows_inner() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE cr (id int, k int, t text, x text, c char(4), n int); \
         INSERT INTO cr SELECT i, i % 5000, CASE WHEN i % 37 = 0 THEN NULL ELSE 't' || (i % 1013) END, 'x' || i, \
           CASE WHEN i % 29 = 0 THEN NULL ELSE substr('ab  cd', 1 + i % 5, 2) END, i % 11 FROM generate_series(1, 300000) i; \
         CREATE TABLE sm (k int, w text); INSERT INTO sm SELECT i * 25, 'w' || (i % 3) FROM generate_series(0, 199) i",
    )
    .unwrap();
    last_level_only(&s);
    s.query("ALTER TABLE cr DROP COLUMN x; ALTER TABLE cr ADD COLUMN e int DEFAULT 5; ALTER TABLE cr ADD COLUMN g text; ALTER TABLE cr ADD COLUMN h text DEFAULT 'zz'").unwrap();
    s.query("INSERT INTO cr SELECT i, i % 5000, 'u' || (i % 7), 'cd', i % 11, i % 3, 'g' || (i % 5), 'a' || (i % 4) FROM generate_series(300001, 315000) i").unwrap();
    s.query("ANALYZE cr; ANALYZE sm").unwrap();
    const COL_QUERIES: &[&str] = &[
        "SELECT max(t), min(t), count(t), count(*), sum(k) FROM cr WHERE t LIKE 't1%'",
        "SELECT max(c), min(c), count(c), max(t), sum(e), count(g), max(g), min(h), max(h) FROM cr",
        "SELECT n, max(t), min(t), count(c), sum(e), max(h) FROM cr WHERE t IS NULL OR t LIKE '%3' GROUP BY n",
        "SELECT max(t), min(c), count(*), sum(n) FROM cr WHERE t IS NULL",
        "SELECT max(g), min(g), count(g) FROM cr WHERE g IS NOT NULL OR c = 'cd'",
        "SELECT sm.w, count(*), max(cr.t), min(cr.h), sum(cr.e) FROM cr JOIN sm ON cr.k = sm.k WHERE cr.t LIKE 't%' GROUP BY sm.w",
    ];
    // (Groups come in a hash table's order: compared as sets.)
    let run = |s: &mut Session| -> Vec<Vec<String>> {
        COL_QUERIES
            .iter()
            .map(|q| {
                let mut rows = out(s, q);
                rows.sort();
                rows
            })
            .collect()
    };
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial = run(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let (before, c0) = (pg_engine::exec::parscan::started(), pg_engine::exec::parscan::COL_PART_ROWS.load(Relaxed));
    let parallel = run(&mut s);
    let rows = pg_engine::exec::parscan::without_vectors(|| run(&mut s));
    assert!(pg_engine::exec::parscan::started() > before, "the scans ran in parallel");
    for (((q, a), b), c) in COL_QUERIES.iter().zip(&serial).zip(&parallel).zip(&rows) {
        assert_eq!(a, b, "{q}");
        assert_eq!(a, c, "{q}: row by row");
    }
    assert!(serial[1][0].contains("Int8(15000)"), "the rows stored after the column was added: {:?}", serial[1]);
    if std::env::var("ROLL_COLBLOCKS").is_ok_and(|v| v == "1") {
        let p = pg_engine::exec::parscan::COL_PART_ROWS.load(Relaxed) - c0;
        // (Rows of the blocks the compaction wrote as column blocks: not every block is one.)
        assert!(p > 100_000, "rows read from the blocks' columns: {p}");
    }
}

#[test]
fn counts_over_column_blocks_match_serial() {
    on_session_thread(counts_over_column_blocks_match_serial_inner);
}

/// A parallel bare `count(*)` over a table a compaction put in column blocks counts its rows
/// from the blocks' entries (`Scan::fill_count_cols`, storage format 5): the serial scan's
/// counts, after deletions and updates (older versions beside the newer ones), and in a snapshot
/// taken before them, with and without the column batches. (A chunk over files of row blocks
/// alone counts as format 4 does; the rows counted over column blocks are asserted.)
fn counts_over_column_blocks_match_serial_inner() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let mut w = engine.connect(2, "postgres", "postgres", "t").unwrap();
    // (Loaded by inserts of 25,000 rows, not one: one commit's run goes to the last level as it
    // was written, in row blocks; these go through the memtable and its flushes, and the
    // compaction writes the table as column blocks in a store writing them.)
    s.query("CREATE TABLE cnt (id int, k int, t text)").unwrap();
    for c in 0..12 {
        s.query(&format!("INSERT INTO cnt SELECT i, i % 977, 't' || (i % 31) FROM generate_series({}, {}) i", c * 25_000 + 1, (c + 1) * 25_000)).unwrap();
    }
    last_level_only(&s);
    s.query("ANALYZE cnt").unwrap();
    const COUNTS: &[&str] = &["SELECT count(*) FROM cnt", "SELECT count(*), count(*) + 1 FROM cnt"];
    let run = |s: &mut Session| -> Vec<Vec<String>> { COUNTS.iter().map(|q| out(s, q)).collect() };
    let both = |s: &mut Session, what: &str| {
        s.query("SET max_parallel_workers_per_gather = 0").unwrap();
        let serial = run(s);
        s.query("SET max_parallel_workers_per_gather = 2").unwrap();
        let parallel = run(s);
        let rows = pg_engine::exec::parscan::without_vectors(|| run(s));
        for (((q, a), b), c) in COUNTS.iter().zip(&serial).zip(&parallel).zip(&rows) {
            assert_eq!(a, b, "{what}: {q}");
            assert_eq!(a, c, "{what}: {q}, row by row");
        }
        serial[0][0].clone()
    };
    let (before, c0) = (pg_engine::exec::parscan::started(), pg_engine::storage::COUNT_COLS.load(Relaxed));
    assert!(both(&mut s, "column blocks alone").contains("Int8(300000)"));
    // (A snapshot from before the deletions and updates, held while another session writes.)
    s.query("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
    assert!(out(&mut s, COUNTS[0])[0].contains("Int8(300000)"));
    w.query("DELETE FROM cnt WHERE id % 13 = 0; UPDATE cnt SET k = k + 1 WHERE id % 7 = 1").unwrap();
    assert!(both(&mut s, "a snapshot before the writes").contains("Int8(300000)"));
    s.query("COMMIT").unwrap();
    let after = both(&mut s, "after the writes");
    assert!(after.contains(&format!("Int8({})", 300000 - 300000 / 13)), "{after}");
    last_level_only(&s);
    assert_eq!(both(&mut s, "compacted again"), after);
    assert!(pg_engine::exec::parscan::started() > before, "the scans ran in parallel");
    if std::env::var("ROLL_COLBLOCKS").is_ok_and(|v| v == "1") {
        let c = pg_engine::storage::COUNT_COLS.load(Relaxed) - c0;
        assert!(c > 300_000, "rows counted over column blocks: {c}");
    }
    // (A wide table loaded by inserts, as agent 362's scout's: its chunks read through the
    // modelled heap's displaced rows (`DisplacedFill`), which counts as it fills, not after
    // the lazy fills a count starts from; a worker panicked there, `FillRows::counts_after_lazy`.)
    let cols: Vec<String> = (1..=24).map(|i| if i % 2 == 1 { format!("g % {} AS c{i}", i * 7 + 3) } else { format!("'v' || (g % {}) AS c{i}", i * 13 + 5) }).collect();
    s.query(&format!("CREATE TABLE cw AS SELECT {} FROM generate_series(1, 0) g", cols.join(", "))).unwrap();
    for c in 0..8 {
        s.query(&format!("INSERT INTO cw SELECT {} FROM generate_series({}, {}) g", cols.join(", "), c * 25_000 + 1, (c + 1) * 25_000)).unwrap();
    }
    last_level_only(&s);
    s.query("ANALYZE cw").unwrap();
    for q in ["SELECT count(*) FROM cw", "SELECT count(*), count(*) + 1 FROM cw"] {
        s.query("SET max_parallel_workers_per_gather = 0").unwrap();
        let serial = out(&mut s, q);
        s.query("SET max_parallel_workers_per_gather = 2").unwrap();
        assert_eq!(out(&mut s, q), serial, "{q}");
        assert_eq!(pg_engine::exec::parscan::without_vectors(|| out(&mut s, q)), serial, "{q}, row by row");
        assert!(serial[0].contains("Int8(200000)"), "{serial:?}");
    }
}

#[test]
fn split_keys_cover_in_order() {
    use pg_engine::exec::parscan::split_keys;
    let lo = vec![0, 0, 0, 7, 1, 2, 3];
    let hi = vec![0, 0, 0, 7, 9, 0, 0, 0, 0, 0, 1];
    let cuts = split_keys(&lo, &hi, 16);
    assert!(!cuts.is_empty());
    let mut prev = lo.clone();
    for c in &cuts {
        assert!(*c > prev && *c <= hi, "{c:?}");
        prev = c.clone();
    }
    assert!(split_keys(&lo, &lo, 4).is_empty());
}

/// Nested loops over inner index scans whose scans run in the outer parallel scan's
/// workers (`exec::lookup`), and full index scans read by the workers for an aggregation
/// above: rows in the serial order, errors at the same row, the same statistics.
const LOOKUP_QUERIES: &[&str] = &[
    // Several inner rows per key, in index order; an inner filter; a join condition.
    "SELECT b.id, c.id, c.v FROM big b JOIN big2 c ON c.k = b.g WHERE b.id > 419500",
    "SELECT b.id, c.id FROM big b JOIN big2 c ON c.k = b.id AND c.v LIKE 'a%' WHERE b.id < 3000",
    // An inner filter of comparisons with constants (over the stored values: `StoredCmps`).
    "SELECT b.id, c.id, c.v FROM big b JOIN big2 c ON c.k = b.g WHERE b.id > 419000 AND c.id >= 100 AND c.id < 300000 AND c.v > '8'",
    "SELECT b.id, c.id FROM big b JOIN big2 c ON c.k = b.id AND c.id > b.g * 1000 WHERE b.id < 3000",
    // Outer, semi and anti joins (keys that find nothing: big2's k stops at 149999).
    "SELECT b.id, c.id, c.v FROM big b LEFT JOIN big2 c ON c.k = b.id WHERE b.id < 300 OR b.id > 419800",
    "SELECT count(*), sum(b.id) FROM big b WHERE b.id > 410000 AND EXISTS (SELECT 1 FROM big2 c WHERE c.k = b.id - 300000 AND c.v LIKE '%a%')",
    "SELECT count(*), sum(b.id) FROM big b WHERE (b.id < 2000 OR b.id > 418000) AND NOT EXISTS (SELECT 1 FROM big2 c WHERE c.k = b.id)",
    // (A semi and an anti join's inner filter comparing with the outer row's columns and with
    // the inner row's own, over the stored values: TPC-H q21's.)
    "SELECT count(*), sum(b.id) FROM big b WHERE b.id > 405000 AND EXISTS (SELECT 1 FROM big2 c WHERE c.k = b.id - 300000 AND c.id <> b.id)",
    "SELECT count(*), sum(b.id) FROM big b WHERE b.id > 405000 AND NOT EXISTS (SELECT 1 FROM big2 c WHERE c.k = b.id - 300000 AND c.id % 3 = 1 AND c.id <> b.id AND c.v <> b.s AND c.id > c.k)",
    // Aggregated above, in parts; a unique index of a modelled table; two loops stacked.
    "SELECT b.g, count(*), sum(c.id) FROM big b JOIN big2 c ON c.k = b.id WHERE b.id < 8000 GROUP BY b.g ORDER BY 1",
    "SELECT d.name, count(*) FROM big b JOIN dim d ON d.k = b.g WHERE b.x > 50 AND b.id > 400000 GROUP BY d.name ORDER BY 1",
    "SELECT b.id, c.id, d.name FROM big b JOIN big2 c ON c.k = b.id JOIN dim d ON d.k = c.id % 60 WHERE b.id > 419000",
    // An error in a key at a late row; a key of another type (int4 meeting an int8).
    "SELECT count(*) FROM big b JOIN big2 c ON c.k = b.id * 10000 WHERE b.id > 214000",
    "SELECT count(*), sum(c.id) FROM big b JOIN big2 c ON c.k = b.id::int8 + 7 WHERE b.id < 5000",
    // The last lookup in a chain returns three matches for the first c.id
    // and a NULL-extended row for each of the other two. Keep both sides'
    // text and the outer numeric intact across the last match and batch tails.
    "SELECT b.id, b.x, c.id, c.v, d.id, d.v FROM big b LEFT JOIN big2 c ON c.k = b.id LEFT JOIN big2 d ON d.k = c.id WHERE b.id < 100",
    // Full index scans read by the workers (an index-only count, a grouping along an index).
    "SELECT count(*) FROM big2",
    "SELECT k, count(*), sum(id) FROM big2 WHERE id > 10 GROUP BY k HAVING sum(id) > 1000000",
    // Bounded index ranges read by the workers: index-only counts and sums of the key.
    "SELECT count(*) FROM big2 WHERE k < 70000",
    "SELECT count(*), sum(k), min(k), max(k) FROM big2 WHERE k >= 1000 AND k < 90000",
    "SELECT k, count(*) FROM big2 WHERE k BETWEEN 5 AND 140000 GROUP BY k HAVING count(*) > 2 ORDER BY k LIMIT 50",
];

/// The last of `LOOKUP_QUERIES` that run as index scans (sequential and bitmap scans off).
const LOOKUP_INDEXED: usize = 5;

#[test]
fn parallel_lookups_match_serial() {
    on_session_thread(parallel_lookups_match_serial_inner);
}

fn index_stats(s: &mut Session) -> String {
    out(s, "SELECT pg_stat_force_next_flush()");
    out(
        s,
        "SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes \
         WHERE relname IN ('big2', 'dim') ORDER BY 1",
    )
    .join(",")
}

fn parallel_lookups_match_serial_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE big (id int NOT NULL, g int, x numeric(12,2), s text); \
         INSERT INTO big SELECT i, i % 97, CASE WHEN i % 11 = 0 THEN NULL ELSE (i % 1000) / 10.0 END, md5(i::text) \
         FROM generate_series(1, 420000) i; \
         CREATE TABLE big2 (id int NOT NULL, k int, v text); \
         INSERT INTO big2 SELECT i, i % 150000, md5((i * 3)::text) FROM generate_series(1, 420000) i; \
         CREATE INDEX big2_k ON big2 (k); \
         CREATE TABLE dim (k int PRIMARY KEY, name text); \
         INSERT INTO dim SELECT k, 'name ' || (k % 13) FROM generate_series(0, 59) k",
    )
    .unwrap();
    for t in ["big", "big2", "dim"] {
        s.query(&format!("VACUUM ANALYZE {t}")).unwrap();
    }
    // (Nested loops over index scans; plain index scans for the last two.)
    s.query("SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_material = off").unwrap();
    let run = |s: &mut Session, which: std::ops::Range<usize>| -> Vec<Vec<String>> {
        LOOKUP_QUERIES
            .iter()
            .enumerate()
            .filter(|(i, _)| which.contains(i))
            .map(|(i, q)| {
                let off = i + LOOKUP_INDEXED >= LOOKUP_QUERIES.len();
                if off {
                    s.query("SET enable_seqscan = off; SET enable_hashagg = off; SET enable_bitmapscan = off").unwrap();
                }
                let r = out(s, q);
                if off {
                    s.query("RESET enable_seqscan; RESET enable_hashagg; RESET enable_bitmapscan").unwrap();
                }
                r
            })
            .collect()
    };
    // (The statistics compared are the queries' before the one failing: what a parallel
    // scan's workers read past the failing row is counted as Postgres's workers count it.)
    let (before, after) = (0..10, 10..LOOKUP_QUERIES.len());
    let workers = |s: &mut Session, n: u32| s.query(&format!("SET max_parallel_workers_per_gather = {n}")).unwrap();
    workers(&mut s, 0);
    let rescans = pg_engine::exec::scan::INDEX_RESCANS.load(std::sync::atomic::Ordering::Relaxed);
    let mut serial = run(&mut s, before.clone());
    let stat_serial = index_stats(&mut s);
    // (The serial nested loops rescan their inner index scans per outer row.)
    assert!(pg_engine::exec::scan::INDEX_RESCANS.load(std::sync::atomic::Ordering::Relaxed) > rescans + 1000);
    workers(&mut s, 2);
    let (looked, scans) = (pg_engine::exec::lookup::started(), pg_engine::exec::parscan::started());
    let mut parallel = run(&mut s, before);
    let stat_parallel = index_stats(&mut s);
    workers(&mut s, 0);
    serial.extend(run(&mut s, after.clone()));
    workers(&mut s, 2);
    parallel.extend(run(&mut s, after));
    assert!(pg_engine::exec::lookup::started() > looked, "index lookups ran in the workers");
    assert!(pg_engine::exec::parscan::started() > scans);
    for ((q, a), b) in LOOKUP_QUERIES.iter().zip(&serial).zip(&parallel) {
        assert_eq!(a, b, "{q}");
    }
    // Each run scanned the indexes as often and fetched as many rows: the counts doubled.
    let n = |st: &str| -> Vec<i64> {
        st.split("Int8(")
            .skip(1)
            .map(|x| x.split(')').next().unwrap().parse().unwrap())
            .collect()
    };
    let (a, b) = (n(&stat_serial), n(&stat_parallel));
    assert!(!a.is_empty(), "{stat_serial}");
    assert_eq!(b, a.iter().map(|x| 2 * x).collect::<Vec<_>>(), "{stat_serial} {stat_parallel}");
    assert!(serial[12][0].starts_with("ERROR: integer out of range"), "{:?}", serial[12]);
    assert_eq!(serial[14].len(), 99 * 5);
    assert!(serial[0].len() > 1000, "{}", serial[0].len());
    assert!(serial[2].len() > 100, "{}", serial[2].len());
    assert!(serial[4].iter().any(|r| r.contains("Null")), "{:?}", &serial[4][..3]);
    // With everything in the last level the lookups' entries are read there
    // (`storage::walk`): an inner join's a batch at a time, a semi and an anti join's up to
    // the first row that passes.
    last_level_only(&s);
    let walked = walked_ranges();
    let again = run(&mut s, 0..10);
    assert!(walked_ranges() > walked + 20_000, "ranges walked: {}", walked_ranges() - walked);
    assert_eq!(again, parallel[..10], "in the last level");
    lookups_below_a_hash_join(&mut s);
    serial_batches_match_rescans(&mut s);
}

/// Serial nested loops read to their end, over big2's index by its key (the outer side a
/// function scan: no parallel scan to run the lookups): under an aggregate; a left join with
/// keys that find nothing and an inner filter, grouped; a join condition reading the outer
/// row; NULL keys; a hash join's build side, aggregated and with its rows in the join's
/// order; a key that overflows at a late outer row (the batch goes to the serial join, which
/// raises the error); a key with more rows than a batch holds (the serial join for its batch).
const WHOLE_QUERIES: &[(bool, &str)] = &[
    (false, "SELECT count(*), sum(c.id), min(c.v), max(c.v) FROM generate_series(100, 3000) g JOIN big2 c ON c.k = g"),
    (false, "SELECT g % 7, count(c.id), sum(c.id) FROM generate_series(149000, 151000) g LEFT JOIN big2 c ON c.k = g AND c.v LIKE 'a%' GROUP BY 1 ORDER BY 1"),
    (false, "SELECT count(*), sum(c.id) FROM generate_series(100, 3000) g JOIN big2 c ON c.k = g AND c.id > g * 100"),
    (false, "SELECT count(*), sum(c.id) FROM (SELECT CASE WHEN g % 3 = 0 THEN NULL ELSE g END AS k FROM generate_series(100, 900) g) o JOIN big2 c ON c.k = o.k"),
    (true, "SELECT count(*), sum(x.g), sum(j.cid) FROM big x JOIN (SELECT c.id AS cid FROM generate_series(100, 600) g JOIN big2 c ON c.k = g) j ON j.cid = x.id"),
    (true, "SELECT x.id, j.cid, j.v FROM big x JOIN (SELECT c.id AS cid, c.v FROM generate_series(100, 600) g JOIN big2 c ON c.k = g) j ON j.cid = x.id"),
    (false, "SELECT count(c.v) FROM generate_series(214000, 215000) g JOIN big2 c ON c.k = g * 10000"),
    // (Key 77 has 6,000 rows more: its batch's outer rows go to the serial join, the batches go on.)
    (false, "SELECT count(*), sum(c.id) FROM generate_series(70, 200) g JOIN big2 c ON c.k = g"),
];

/// `WHOLE_QUERIES` as a serial nested loop read to its end runs them, its inner index scans a
/// batch of outer rows at a time (`NestLoopNode::ahead`), and as the join rescanning its inner
/// side per outer row does, which a transaction that has written runs (its reads go through
/// its own writes: no `Txn::store_reader`): the same rows in the same order, big2's index
/// scanned as often and as many rows fetched.
fn serial_batches_match_rescans(s: &mut Session) {
    use std::sync::atomic::Ordering::Relaxed;
    s.query(
        "RESET ALL; SET max_parallel_workers_per_gather = 0; SET enable_mergejoin = off; SET enable_material = off; \
         SET enable_memoize = off; SET enable_bitmapscan = off; \
         INSERT INTO big2 SELECT 500000 + i, 77, 'hot ' || i FROM generate_series(1, 6000) i; \
         CREATE TABLE wrote (i int)",
    )
    .unwrap();
    s.query("VACUUM ANALYZE big2").unwrap();
    let n = |st: &str| -> Vec<i64> { st.split("Int8(").skip(1).map(|x| x.split(')').next().unwrap().parse().unwrap()).collect() };
    let rescans = || pg_engine::exec::scan::INDEX_RESCANS.load(Relaxed);
    for (i, (hash, q)) in WHOLE_QUERIES.iter().enumerate() {
        s.query(&format!("SET enable_hashjoin = {}", if *hash { "on" } else { "off" })).unwrap();
        let plan = out(s, &format!("EXPLAIN (COSTS OFF) {q}"));
        let at = plan.iter().position(|l| l.contains("Nested Loop")).unwrap_or_else(|| panic!("{q}: {plan:?}"));
        assert!(plan.iter().any(|l| l.contains("Index Scan using big2_k")), "{q}: {plan:?}");
        // (The hash join's build side is the nested loop: the line before it is the Hash.)
        assert!(!*hash || plan[at - 1].contains("->  Hash") && !plan[at - 1].contains("Join"), "{q}: {plan:?}");
        let st0 = n(&index_stats(s));
        let (started, r0) = (pg_engine::exec::lookup::serial_started(), rescans());
        let batched = out(s, q);
        let r1 = rescans();
        assert!(pg_engine::exec::lookup::serial_started() > started, "{q}: inner scans in batches");
        let st1 = n(&index_stats(s));
        s.query("BEGIN; INSERT INTO wrote VALUES (1)").unwrap();
        let rescanned = out(s, q);
        s.query("ROLLBACK").unwrap();
        let st2 = n(&index_stats(s));
        assert!(rescans() > r1 + 10, "{q}: the reference rescans its inner side");
        assert_eq!(batched, rescanned, "{q}");
        let d = |a: &[i64], b: &[i64]| a.iter().zip(b).map(|(a, b)| a - b).collect::<Vec<_>>();
        assert!(d(&st1, &st0).iter().any(|&x| x > 10), "{q}: {st0:?} {st1:?}");
        assert_eq!(d(&st1, &st0), d(&st2, &st1), "{q}");
        match i {
            // (Left to the serial join from the batch with the failing key, and from the hot
            // key's: it rescanned from there.)
            6 => assert!(batched[0].starts_with("ERROR: integer out of range") && r1 > r0, "{batched:?}"),
            7 => assert!(r1 > r0 + 5 && r1 < r0 + 64, "rescans: {}", r1 - r0),
            _ => assert!(r1 == r0 && !batched[0].starts_with("ERROR"), "{q}: {batched:?}, rescans {}", r1 - r0),
        }
    }
}

/// Nested loops whose joined rows a hash join probes next (`Lookup::take_ahead`: a fetched row
/// the hash table has no candidate for is not made): one integer key of the fetched row, a
/// key of the outer row beside it (NULL in some), a text key, under the inner scan's stored
/// comparisons (the key looked up before them), a semi join's probe, a key every row has
/// (given up), a key column added after the rows were stored (its value isn't in them), and
/// stored comparisons that can raise an error (run before the key is looked up: the error
/// of a row the probe would turn away stays).
const AHEAD_QUERIES: &[&str] = &[
    "SELECT b.id, c.id, d.name FROM big b JOIN big2 c ON c.k = b.id JOIN dsel d ON d.k = c.id WHERE b.id < 6000",
    "SELECT b.id, c.id, d.name FROM big b JOIN big2 c ON c.k = b.id JOIN dsel d ON d.k = c.id AND d.x = b.x WHERE b.id < 6000",
    "SELECT b.id, c.id, d.k FROM big b JOIN big2 c ON c.k = b.id JOIN dsel d ON d.name = c.v WHERE b.id < 6000",
    "SELECT b.id, c.id, d.name FROM big b JOIN big2 c ON c.k = b.id AND c.id >= 100 AND c.id < 300000 JOIN dsel d ON d.k = c.id WHERE b.id < 6000",
    "SELECT count(*), sum(c.id) FROM big b JOIN big2 c ON c.k = b.id WHERE b.id < 6000 AND c.id IN (SELECT k FROM dsel)",
    "SELECT count(*), sum(c.id), sum(d.k) FROM big b JOIN big2 c ON c.k = b.id JOIN dall d ON d.k = c.k WHERE b.id < 6000",
    "SELECT count(*), sum(c.id), min(d.name) FROM big b JOIN big2 c ON c.k = b.id JOIN dsel d ON d.k = c.z WHERE b.id < 6000",
    "SELECT b.id, c.id, d.name FROM big b JOIN big2 c ON c.k = b.id AND c.id % 3 = 1 JOIN dsel d ON d.k = c.id WHERE b.id < 6000",
];

fn lookups_below_a_hash_join(s: &mut Session) {
    // (`dsel`: 3,000 of big2's 420,000 ids, each with `big`'s x of that id and big2's text of
    // it, and a NULL key; `dall`: every key of big2's `k` the outer rows look up.)
    s.query(
        "CREATE TABLE dsel (k int, x numeric(12,2), name text); \
         INSERT INTO dsel SELECT i * 37, CASE WHEN (i * 37) % 11 = 0 THEN NULL ELSE ((i * 37) % 1000) / 10.0 END, md5((i * 111)::text) \
         FROM generate_series(1, 3000) i; \
         INSERT INTO dsel VALUES (NULL, 1, 'no key'); \
         CREATE TABLE dall AS SELECT g AS k FROM generate_series(0, 7000) g; \
         ALTER TABLE big2 ADD COLUMN z int DEFAULT 74; \
         ANALYZE dsel; ANALYZE dall; RESET enable_hashjoin",
    )
    .unwrap();
    // (The joins in the order written, big2 by its index: TPC-H q05's and q07's shape, where
    // the hash join's other side is the bigger table's.)
    s.query("SET join_collapse_limit = 1; SET random_page_cost = 0; SET cpu_index_tuple_cost = 0").unwrap();
    let each = turned_away_as_serial(s, AHEAD_QUERIES, "Index Scan using big2_k", pg_engine::exec::lookup::turned_away);
    // (The first five turn most fetched rows away; the key every row has and the added
    // column's turn none away.)
    assert!(each[..5].iter().all(|&n| n > 5000) && each[5] < 2048 && each[6] == 0 && each[7] > 1000, "{each:?}");
    // (Stored comparisons that fail at rows the probe has no candidate for, ids past 153,647:
    // they run first, the error stays.)
    let failing = "SELECT count(*) FROM big b JOIN big2 c ON c.k = b.id AND c.id + 2147330000 > 0 JOIN dsel d ON d.k = c.id WHERE b.id < 6000";
    let parallel = out(s, failing);
    assert!(parallel[0].starts_with("ERROR: integer out of range"), "{parallel:?}");
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    assert_eq!(out(s, failing), parallel);
    // Index-only scans below a hash join's probe (`parscan::run_ios_ahead`).
    s.query("SET enable_nestloop = off; SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
    let ios = || pg_engine::exec::parscan::IOS_TURNED_AWAY.load(std::sync::atomic::Ordering::Relaxed);
    let each = turned_away_as_serial(s, IOS_AHEAD_QUERIES, "Index Only Scan using big2_k", ios);
    assert!(each[0] > 300_000 && each[1] > 300_000 && each[2] > 200_000 && each[3] < 100_000, "{each:?}");
    // (A filter failing at an entry the probe has no candidate for: the error stays. Apart:
    // what the workers read past a failing row isn't what the serial scan counts.)
    let failing = "SELECT c.k, d.name FROM big2 c JOIN dsel d ON d.k = c.k WHERE c.k * 14400 < 2147400000";
    let was = ios();
    let parallel = out(s, failing);
    assert!(ios() > was + 1000 && parallel[0].starts_with("ERROR: integer out of range"), "{} {parallel:?}", ios() - was);
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    assert_eq!(out(s, failing), parallel);
}

/// Index-only scans of big2's keys below a hash join (TPC-H q16's shape): few keys with a
/// candidate; under a filter (a kernel's, and a hashed NOT IN); a key most entries have
/// (given up a chunk); a filter that can't fail (the key looked up before it runs).
const IOS_AHEAD_QUERIES: &[&str] = &[
    "SELECT c.k, d.name FROM big2 c JOIN dsel d ON d.k = c.k",
    "SELECT c.k, d.name FROM big2 c JOIN dsel d ON d.k = c.k WHERE c.k NOT IN (SELECT k FROM dall WHERE k % 5 = 0)",
    "SELECT c.k, d.name FROM big2 c JOIN dsel d ON d.k = c.k WHERE c.k % 7 <> 3 AND c.k NOT IN (SELECT k FROM dall WHERE k % 5 = 0)",
    "SELECT c.k, d.k FROM big2 c JOIN dall d ON d.k = c.k WHERE c.k < 9000",
];

/// `queries` (each one's serial plan has a hash join and `scan`) with no worker and with two:
/// the same rows, big2's and dim's index scans counted alike; how many rows each one's
/// workers turned away before making them (`turned`).
fn turned_away_as_serial(s: &mut Session, queries: &[&str], scan: &str, turned: fn() -> u64) -> Vec<u64> {
    let workers = |s: &mut Session, n: u32| s.query(&format!("SET max_parallel_workers_per_gather = {n}")).unwrap();
    workers(s, 0);
    for q in queries {
        let plan = out(s, &format!("EXPLAIN (COSTS OFF) {q}")).join(" ");
        assert!(plan.contains("Hash") && plan.contains(scan), "{q}: {plan}");
    }
    let stat0 = index_stats(s);
    let serial: Vec<Vec<String>> = queries.iter().map(|q| out(s, q)).collect();
    let stat_serial = index_stats(s);
    workers(s, 2);
    let mut each = Vec::new();
    let parallel: Vec<Vec<String>> = queries
        .iter()
        .map(|q| {
            let t = turned();
            let r = out(s, q);
            each.push(turned() - t);
            r
        })
        .collect();
    let stat_parallel = index_stats(s);
    for ((q, a), b) in queries.iter().zip(&serial).zip(&parallel) {
        assert_eq!(a, b, "{q}");
        assert!(a.len() > 20 || a[0].starts_with("[Int8("), "{q}: {} rows, {:?}", a.len(), a.first());
    }
    // The index scans and the rows they fetched counted as the serial plan counts them.
    let n = |st: &str| -> Vec<i64> { st.split("Int8(").skip(1).map(|x| x.split(')').next().unwrap().parse().unwrap()).collect() };
    let (z, a, b) = (n(&stat0), n(&stat_serial), n(&stat_parallel));
    assert!(a.iter().zip(&z).any(|(a, z)| a - z > 10_000), "{stat0} {stat_serial}");
    assert_eq!(b.iter().zip(&a).map(|(b, a)| b - a).collect::<Vec<_>>(), a.iter().zip(&z).map(|(a, z)| a - z).collect::<Vec<_>>(), "{stat0} {stat_serial} {stat_parallel}");
    each
}

/// A semi or anti probe reads a unique prefix in index order, not
/// insertion order, and stops at its first qualifying row.
#[test]
fn modelled_prefix_first_match() {
    on_session_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE t(k int,b int,v int,PRIMARY KEY(k,b)); \
             INSERT INTO t SELECT (i+3)/4,i,CASE WHEN i<6 THEN 0 ELSE 1 END FROM generate_series(12000,1,-1) i; \
             CREATE TABLE probe(i int,k int,v int,pad text); \
             INSERT INTO probe SELECT i, CASE WHEN i=5 THEN NULL WHEN i=4 THEN 5000 ELSE i END, 0, repeat('x',100) \
             FROM generate_series(1,12000) i",
        ).unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query("VACUUM (ANALYZE) probe").unwrap();
        s.query(
            "SET enable_indexonlyscan=off; SET enable_hashjoin=off; SET enable_mergejoin=off; \
             SET enable_material=off; SET enable_memoize=off; SET enable_bitmapscan=off; \
             SET max_parallel_workers_per_gather=2",
        ).unwrap();
        for (neg, count) in [("", 2), ("NOT", 3)] {
            let q = format!("SELECT count(*) FROM probe p WHERE p.i<=5 AND {neg} EXISTS \
                             (SELECT 1 FROM t WHERE t.k=p.k AND t.v<>p.v)");
            let before = ios_stats(&mut s);
            let started = pg_engine::exec::lookup::started();
            assert_eq!(out(&mut s, &q), [format!("[Int8({count})]")]);
            // PostgreSQL 18.6 reads 4, 2, 1 and 0 entries. NULL starts no scan.
            assert_eq!(delta(before, ios_stats(&mut s)), [4, 7, 7, 7]);
            assert!(pg_engine::exec::lookup::started() > started, "{:?}", out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")));
        }
    });
}

/// Updating the first tuple of each four-way tie moves it to the last
/// heap TID. A semi or anti probe must stop in TID order even if the
/// entry that qualifies comes first in storage order.
#[test]
fn modelled_first_match_in_heap_order() {
    on_session_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(TENTH).unwrap();
        s.query(
            "CREATE TABLE n3(k int, v int, pad text) WITH (fillfactor=100); \
             INSERT INTO n3 SELECT (i+3)/4, CASE WHEN i%4=1 THEN 1 ELSE 0 END, repeat('y',60) FROM generate_series(1,12000) i; \
             CREATE INDEX n3_k ON n3(k); UPDATE n3 SET pad=repeat('z',80) WHERE v=1; \
             UPDATE n3 SET v=0 WHERE k%2=0 AND v=1; \
             CREATE TABLE probe(i int,k int,v int,g int,pad text); \
             INSERT INTO probe SELECT i,i%3001,i%2,i%7,repeat('x',100) FROM generate_series(1,12000) i",
        ).unwrap();
        s.query("VACUUM (ANALYZE) n3").unwrap();
        s.query("VACUUM (ANALYZE) probe").unwrap();
        s.query(
            "SET enable_indexonlyscan=off; SET enable_hashjoin=off; SET enable_mergejoin=off; \
             SET enable_material=off; SET enable_memoize=off; SET enable_bitmapscan=off; \
             SET max_parallel_workers_per_gather=2",
        ).unwrap();
        // PostgreSQL 18.6 reaches all four entries for v=1 and just the first for v=0.
        for (n, neg, v, count, read) in [(40, "", 1, 20, 160), (3000, "", 1, 1500, 12000), (3000, "NOT", 0, 0, 3000)] {
            let q = format!("SELECT count(*) FROM probe p WHERE p.i<={n} AND {neg} EXISTS \
                             (SELECT 1 FROM n3 WHERE n3.k=p.k AND n3.v={v})");
            let before = probe_stats(&mut s, "n3_k");
            assert_eq!(out(&mut s, &q), [format!("[Int8({count})]")]);
            assert_eq!(delta(before, probe_stats(&mut s, "n3_k")), [n, read, read, read], "{q}");
        }
    });
}

/// A bitmap probe with displaced inserts, joined on the first column
/// of a composite primary key. The outer rows keep heap order and each
/// probe returns its matches in the second column's order.
#[test]
fn modelled_bitmap_prefix_lookup() {
    on_session_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE marker (i int); CREATE TABLE t(k int,b int,v int,PRIMARY KEY(k,b)); \
             INSERT INTO t SELECT i % 2000, i / 2000, i FROM generate_series(5999,0,-1) i; \
             CREATE TABLE probe (i int,k int,d int,pad text) WITH (fillfactor=70); \
             INSERT INTO probe SELECT i, i%2000, i%100, CASE WHEN i%460<400 THEN repeat('p',300) ELSE '' END \
             FROM generate_series(1,12000) i; CREATE INDEX probe_d ON probe(d)",
        ).unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query("VACUUM (ANALYZE) probe").unwrap();
        s.query(
            "SET enable_indexonlyscan=off; SET enable_hashjoin=off; SET enable_mergejoin=off; \
             SET enable_material=off; SET enable_memoize=off; SET enable_seqscan=off; SET max_parallel_workers_per_gather=0",
        ).unwrap();
        let join = "FROM probe LEFT JOIN t ON t.k=probe.k WHERE d>=10 AND d<25";
        let q = format!("SELECT array_agg(v) {join}");
        let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
        assert!(plan.contains("Bitmap Heap Scan on probe") && plan.contains("Index Scan using t_pkey"), "{plan}");
        s.query("BEGIN; INSERT INTO marker VALUES (1)").unwrap();
        let serial = out(&mut s, &q);
        s.query("ROLLBACK; SET max_parallel_workers_per_gather=2").unwrap();
        let before = ios_stats(&mut s);
        let started = pg_engine::exec::lookup::started();
        let bitmap = pg_engine::exec::scan::DENSE_BITMAPS.load(std::sync::atomic::Ordering::Relaxed);
        assert!(out(&mut s, &q) == serial, "prefix join order changed");
        assert!(pg_engine::exec::lookup::started() > started, "no lookup");
        assert!(pg_engine::exec::scan::DENSE_BITMAPS.load(std::sync::atomic::Ordering::Relaxed) > bitmap, "no bitmap");
        let after = ios_stats(&mut s);
        assert_eq!(delta(before, after), [1800, 5400, 5400, 5400]);
        assert_eq!(out(&mut s, &format!("SELECT v {join} LIMIT 1")), ["[Int4(10)]"]);
        assert_eq!(delta(after, ios_stats(&mut s)), [1, 1, 1, 1]);

        // A failing aggregate stops inside the bitmap. PostgreSQL 18.6
        // fetched 212 outer rows, stopping at the last tie of probe 212.
        let fetched = |s: &mut Session| {
            let r = out(s, "SELECT idx_tup_fetch FROM pg_stat_user_tables WHERE relname='probe'");
            r[0].trim_start_matches("[Int8(").trim_end_matches(")]").parse::<i64>().unwrap()
        };
        let join = "FROM probe JOIN t ON t.k=probe.k WHERE d>=10 AND d<25";
        let err = format!("SELECT sum((CASE WHEN v=5824 THEN 'bad' ELSE '1' END)::int) {join}");
        let mut counts = Vec::new();
        for workers in [2, 0] {
            s.query(&format!("SET max_parallel_workers_per_gather={workers}")).unwrap();
            let before = ios_stats(&mut s);
            let outer = fetched(&mut s);
            assert_eq!(s.query(&err).unwrap_err().code, "22P02");
            counts.push((delta(before, ios_stats(&mut s)), fetched(&mut s) - outer));
        }

        // VACUUM leaves a redirect. The bitmap visits the HOT chain at
        // its original line pointer, before the next physical tuple.
        s.query("SET max_parallel_workers_per_gather=2; UPDATE probe SET pad=pad||'' WHERE i=10").unwrap();
        s.query("VACUUM probe").unwrap();
        let hot = out(&mut s, &format!("SELECT array_position(array_agg(probe.i),10),count(*) {join}"));
        assert_eq!(hot, ["[Int4(1), Int8(5400)]"], "counts {counts:?}");
        assert_eq!(counts, [([212, 636, 636, 636], 212); 2]);

        // A prefix can produce multiple rows even on a unique index.
        s.query("SET enable_bitmapscan=off; SET max_parallel_workers_per_gather=0").unwrap();
        let q = "SELECT sum((CASE WHEN v = 2010 THEN 'bad' ELSE '1' END)::int) \
                 FROM (VALUES (10),(11)) q(i) JOIN t ON t.k=q.i";
        let before = ios_stats(&mut s);
        let started = pg_engine::exec::lookup::serial_started();
        assert_eq!(s.query(q).unwrap_err().code, "22P02");
        assert!(pg_engine::exec::lookup::serial_started() > started);
        assert_eq!(delta(before, ios_stats(&mut s)), [1, 2, 2, 2]);
    });
}

fn prefix_error_setup(s: &mut Session) {
    s.query(
        "CREATE TABLE t (k int,b int,v int,PRIMARY KEY(k,b)); \
         INSERT INTO t SELECT i%2000,i/2000,i FROM generate_series(5999,0,-1) i; \
         CREATE TABLE probe (i int,k int,d int,pad text); \
         INSERT INTO probe SELECT i,i%2000,i%100,CASE WHEN i%460<400 THEN repeat('p',300) ELSE '' END \
         FROM generate_series(1,12000) i; CREATE INDEX probe_d ON probe(d)",
    ).unwrap();
    s.query("VACUUM (ANALYZE) t, probe").unwrap();
    s.query(
        "SET enable_indexonlyscan=off; SET enable_hashjoin=off; SET enable_mergejoin=off; \
         SET enable_material=off; SET enable_memoize=off; SET enable_seqscan=off",
    ).unwrap();
}

/// PostgreSQL 18.6 stops the outer scan on the row whose third inner
/// match raises the error, including through a subquery boundary.
#[test]
fn prefix_error_outer_fetches() {
    on_session_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        prefix_error_setup(&mut s);
        let fetched = |s: &mut Session| {
            let r = out(s, "SELECT idx_tup_fetch FROM pg_stat_user_tables WHERE relname='probe'");
            r[0].trim_start_matches("[Int8(").trim_end_matches(")]").parse::<i64>().unwrap()
        };
        let mut got = Vec::new();
        for workers in [0, 2] {
            s.query(&format!("SET max_parallel_workers_per_gather={workers}")).unwrap();
            for clause in ["", "OFFSET 0", "LIMIT 1000"] {
                let join = if clause.is_empty() {
                    s.query("SET enable_bitmapscan=off").unwrap();
                    "probe JOIN t ON t.k=probe.k WHERE d>=10 AND d<25".to_string()
                } else {
                    s.query("SET enable_bitmapscan=on").unwrap();
                    format!("(SELECT * FROM probe WHERE d>=10 AND d<25 {clause}) p JOIN t ON t.k=p.k")
                };
                let q = format!("SELECT sum((CASE WHEN v=5824 THEN 'bad' ELSE '1' END)::int) FROM {join}");
                let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
                let scan = if clause.is_empty() { "Index Scan using probe_d" } else { "Bitmap Heap Scan on probe" };
                assert!(plan.contains(scan) && plan.contains("Index Scan using t_pkey"), "{plan}");
                let before = ios_stats(&mut s);
                let outer = fetched(&mut s);
                assert_eq!(s.query(&q).unwrap_err().code, "22P02");
                let inner = delta(before, ios_stats(&mut s));
                let n = if clause.is_empty() { 1700 } else { 310 };
                assert_eq!(inner, [n, 3 * n, 3 * n, 3 * n], "{plan}");
                got.push(fetched(&mut s) - outer);
            }
        }
        assert_eq!(got, [1700, 310, 310, 1700, 310, 310]);
    });
}

/// A failing outer row leaves the preceding probes complete. PostgreSQL
/// 18.6 reaches i=3010 after 33 index rows or 490 bitmap rows.
#[test]
fn prefix_error_inner_probes() {
    on_session_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        prefix_error_setup(&mut s);
        s.query(
            "CREATE TABLE u (i int PRIMARY KEY, w int); INSERT INTO u SELECT i,i FROM generate_series(1,12000) i; \
             CREATE TABLE tn (k int,b int,v int); INSERT INTO tn SELECT * FROM t; CREATE INDEX tn_k ON tn(k)",
        ).unwrap();
        s.query("VACUUM (ANALYZE) u, tn").unwrap();
        let filter = "FROM probe JOIN t ON t.k=probe.k WHERE d>=10 AND d<25 AND \
                      (CASE WHEN probe.i=3010 THEN 'bad' ELSE '1' END)::int=1";
        let projected = "SELECT count(*), count(x) FROM (SELECT k, 1/(i-3010) x FROM probe \
                         WHERE d>=10 AND d<25 OFFSET 0) p JOIN t ON t.k=p.k";
        let joined = "SELECT count(*) FROM probe JOIN u ON u.i=probe.i AND \
                      (CASE WHEN u.w=3010 THEN 'bad' ELSE '1' END)::int=1 JOIN t ON t.k=probe.k WHERE d>=10 AND d<25";
        let count = format!("SELECT count(*) {filter}");
        let array = format!("SELECT array_length(array_agg(v),1) {filter}");
        let ties = count.replace("JOIN t ON t.k", "JOIN tn ON tn.k");
        for workers in [0, 2] {
            s.query(&format!("SET max_parallel_workers_per_gather={workers}")).unwrap();
            for (bitmap, probes) in [("off", 33), ("on", 490)] {
                s.query(&format!("SET enable_bitmapscan={bitmap}")).unwrap();
                for (q, code, index) in [
                    (count.as_str(), "22P02", "t_pkey"),
                    (&array, "22P02", "t_pkey"),
                    (projected, "22012", "t_pkey"),
                    (joined, "22P02", "t_pkey"),
                    (&ties, "22P02", "tn_k"),
                ] {
                    let before = probe_stats(&mut s, index);
                    assert_eq!(s.query(q).unwrap_err().code, code);
                    let rows = probes * 3;
                    assert_eq!(delta(before, probe_stats(&mut s, index)), [probes, rows, rows, rows],
                        "{q}, bitmap={bitmap}, workers={workers}");
                }
            }
        }
    });
}

/// A failed hash build in the outer plan must first count the probe
/// that PostgreSQL's ExecHashJoin reads before starting its Hash.
#[test]
fn lookup_hash_build_error() {
    on_session_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        prefix_error_setup(&mut s);
        s.query("CREATE TABLE u (i int PRIMARY KEY, w int); INSERT INTO u SELECT i,i FROM generate_series(1,12000) i").unwrap();
        s.query("VACUUM (ANALYZE) u").unwrap();
        s.query("SET enable_hashjoin=on").unwrap();
        let scans = |s: &mut Session| {
            let r = out(s, "SELECT seq_scan FROM pg_stat_user_tables WHERE relname='probe'");
            r[0].trim_start_matches("[Int8(").trim_end_matches(")]").parse::<i64>().unwrap()
        };
        let query = |full| {
            let key = if full { "AND t.b=1" } else { "" };
            format!("SELECT count(*) FROM probe JOIN u ON u.w=probe.i JOIN t ON t.k=probe.k {key} \
                     WHERE probe.d>=10 AND probe.d<25 AND u.i<3000 AND \
                     (CASE WHEN u.i=2990 THEN 'bad' ELSE '1' END)::int=1")
        };
        for workers in [0, 2] {
            s.query(&format!("SET max_parallel_workers_per_gather={workers}")).unwrap();
            for (bitmap, seq, full, expected) in [
                ("on", "off", true, [1, 1800, 0, 1]),
                ("on", "off", false, [1, 1800, 0, 1]),
                ("off", "off", false, [1, 1, 1, 1]),
                ("off", "on", false, [0, 0, 0, 0]),
            ] {
                s.query(&format!("SET enable_bitmapscan={bitmap}; SET enable_seqscan={seq}")).unwrap();
                let q = query(full);
                let before = probe_stats(&mut s, "probe_d");
                let n = scans(&mut s);
                assert_eq!(s.query(&q).unwrap_err().code, "22P02");
                assert_eq!(delta(before, probe_stats(&mut s, "probe_d")), expected, "{workers} {bitmap} {seq} {full}");
                assert_eq!(scans(&mut s) - n, i64::from(seq == "on"));
            }
        }

        // Without any outer row the failing build must stay unobserved,
        // even when a declined pipeline falls back to the serial join.
        s.query("SET enable_seqscan=off; DELETE FROM probe WHERE d>=10 AND d<25").unwrap();
        assert_eq!(out(&mut s, &query(true)), ["[Int8(0)]"]);
    });
}

/// Above the heap model's size limit, an outer failure can still
/// interrupt a batch of unique probes. Count every preceding lookup.
#[test]
fn lookup_error_past_heap_model() {
    on_session_thread(|| {
        pg_engine::exec::sizing::with_max_versions(1000, || {
            let dir = tempfile::tempdir().unwrap();
            let engine = open_tenth(dir.path());
            let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
            prefix_error_setup(&mut s);
            s.query("CREATE TABLE u (i int PRIMARY KEY, w int); INSERT INTO u SELECT i,i FROM generate_series(1,12000) i").unwrap();
            s.query("VACUUM (ANALYZE) u").unwrap();
            s.query("SET enable_bitmapscan=off; SET max_parallel_workers_per_gather=0").unwrap();
            let q = "SELECT count(*) FROM probe JOIN u ON u.i=probe.i WHERE d>=10 AND d<25 AND \
                     (CASE WHEN probe.i=3010 THEN 'bad' ELSE '1' END)::int=1";
            let outer = probe_stats(&mut s, "probe_d");
            let inner = probe_stats(&mut s, "u_pkey");
            assert_eq!(s.query(q).unwrap_err().code, "22P02");
            let done = delta(outer, probe_stats(&mut s, "probe_d"))[3] - 1;
            assert!(done > 1);
            assert_eq!(delta(inner, probe_stats(&mut s, "u_pkey")), [done; 4]);
        });
    });
}

/// Equal keys in a nonunique index are in heap order, even after inserts
/// reuse space near the start of the heap. Compare the full join with the
/// same snapshot through the serial path and check PostgreSQL's scan counts.
#[test]
fn modelled_lookup_ties() {
    on_session_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE marker (i int); CREATE TABLE t (k int, b int, v int, pad text); \
             INSERT INTO t SELECT i % 307, i % 3, i, repeat('a',100) FROM generate_series(1,12000) i; \
             CREATE INDEX t_pkey ON t(k,b); DELETE FROM t WHERE v <= 5000",
        ).unwrap();
        s.query("VACUUM t").unwrap();
        s.query("INSERT INTO t SELECT i % 307, i % 3, i, repeat('a',100) FROM generate_series(12001,14000) i").unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query(
            "SET enable_indexonlyscan=off; SET enable_hashjoin=off; SET enable_mergejoin=off; \
             SET enable_material=off; SET enable_memoize=off; SET enable_bitmapscan=off; SET max_parallel_workers_per_gather=0",
        ).unwrap();
        let join = "FROM (VALUES (7,1),(6,2),(7,1),(500,1)) q(a,c) LEFT JOIN t ON t.k=q.a AND t.b=q.c";
        let q = format!("SELECT array_agg(v) {join}");
        let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
        assert!(plan.contains("Index Scan using t_pkey"), "{plan}");
        s.query("BEGIN; INSERT INTO marker VALUES (1)").unwrap();
        let serial = out(&mut s, &q);
        s.query("ROLLBACK").unwrap();
        let before = ios_stats(&mut s);
        let started = pg_engine::exec::lookup::serial_started();
        assert_eq!(out(&mut s, &q), serial);
        assert!(pg_engine::exec::lookup::serial_started() > started);
        let now = ios_stats(&mut s);
        assert_eq!([now[0] - before[0], now[1] - before[1], now[2] - before[2]], [4, 30, 30]);
        assert_eq!(out(&mut s, &format!("SELECT v {join} LIMIT 1")), ["[Int4(12901)]"]);
        let end = ios_stats(&mut s);
        assert_eq!([end[0] - now[0], end[1] - now[1], end[2] - now[2]], [1, 1, 1]);

        // The same lookup in a scan pipeline. The leading scan's heap has
        // enough pages for chunks, with only three probe rows surviving.
        s.query(
            "CREATE TABLE probe AS SELECT i, CASE WHEN i = 2 THEN 6 ELSE 7 END a, \
             CASE WHEN i = 2 THEN 2 ELSE 1 END c FROM generate_series(1,12000) i; \
             ANALYZE probe; SET max_parallel_workers_per_gather = 2",
        ).unwrap();
        let q = "SELECT array_agg(v) FROM probe LEFT JOIN t ON t.k = probe.a AND t.b = probe.c WHERE i <= 3";
        s.query("BEGIN; INSERT INTO marker VALUES (1)").unwrap();
        let serial = out(&mut s, q);
        s.query("ROLLBACK").unwrap();
        let started = pg_engine::exec::lookup::started();
        assert_eq!(out(&mut s, q), serial);
        assert!(pg_engine::exec::lookup::started() > started, "{:?}", out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")));
    });
}

/// A whole join can still stop on an error. PostgreSQL 18.6 counts through
/// the failing row, including a row discarded by the index scan's filter.
#[test]
fn modelled_lookup_error_counts() {
    on_session_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE t (k int, b int, v int, pad text); \
             INSERT INTO t SELECT i % 307, i % 3, i, repeat('a',100) FROM generate_series(1,14000) i; \
             CREATE INDEX t_pkey ON t(k,b); CREATE TABLE o4 AS SELECT i FROM generate_series(1,12) i; \
             CREATE TABLE h5 AS SELECT x FROM (VALUES (1843),(5529),(8296),(11984)) v(x) \
             UNION ALL SELECT 100000 + i FROM generate_series(1,36) i",
        ).unwrap();
        s.query("VACUUM (ANALYZE) t, o4, h5").unwrap();
        s.query(
            "SET enable_mergejoin=off; SET enable_material=off; SET enable_memoize=off; \
             SET enable_bitmapscan=off; SET enable_indexonlyscan=off; SET max_parallel_workers_per_gather=0; \
             SET join_collapse_limit=1; SET random_page_cost=1.1",
        ).unwrap();
        for (bad, filter, counts) in [(1843, "", [1, 3, 3, 3]), (5529, "", [3, 39, 39, 39]), (1843, "WHERE t.v > 1", [1, 3, 3, 3])] {
            let q = format!(
                "SELECT sum((CASE WHEN t.v = {bad} THEN 'bad' ELSE '1' END)::int) \
                 FROM (o4 o JOIN t ON t.k = o.i % 307 AND t.b = o.i % 3) JOIN h5 h ON h.x = t.v {filter}"
            );
            let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
            assert!(plan.contains("Hash Join") && plan.contains("Index Scan using t_pkey"), "{plan}");
            let before = ios_stats(&mut s);
            let started = pg_engine::exec::lookup::serial_started();
            let err = s.query(&q).unwrap_err();
            assert_eq!(err.message, "invalid input syntax for type integer: \"bad\"");
            assert!(pg_engine::exec::lookup::serial_started() > started, "{plan}");
            assert_eq!(delta(before, ios_stats(&mut s)), counts, "{q}");
        }
    });
}

/// A unique index's lookups in the workers (`Lookup::unique`: its one visible entry probed)
/// after updates that moved rows to other keys and back: the entries of the old versions
/// are still there, the rows are those the serial scans find.
#[test]
fn parallel_unique_lookups_match_serial() {
    on_session_thread(parallel_unique_lookups_match_serial_inner);
}

fn parallel_unique_lookups_match_serial_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE big (id int NOT NULL, g int); \
         INSERT INTO big SELECT i, i % 97 FROM generate_series(1, 420000) i; \
         CREATE TABLE u (k int, v text); \
         INSERT INTO u SELECT i, md5(i::text) FROM generate_series(1, 150000) i; \
         CREATE UNIQUE INDEX u_k ON u (k); \
         UPDATE u SET k = k + 1000000 WHERE k % 5 = 0; \
         UPDATE u SET k = k - 1000000, v = 'moved' WHERE k > 1000000 AND k % 10 = 0; \
         UPDATE u SET v = 'again' WHERE k % 7 = 0",
    )
    .unwrap();
    for t in ["big", "u"] {
        s.query(&format!("VACUUM ANALYZE {t}")).unwrap();
    }
    s.query("SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_material = off").unwrap();
    let queries = [
        "SELECT count(*), sum(b.id), count(u.v), sum(length(u.v)) FROM big b JOIN u ON u.k = b.id WHERE b.id < 160000",
        "SELECT b.g, count(u.k), min(u.v), max(u.v) FROM big b LEFT JOIN u ON u.k = b.id WHERE b.id % 3 = 0 GROUP BY b.g ORDER BY 1",
        "SELECT count(*) FROM big b WHERE b.id < 200000 AND NOT EXISTS (SELECT 1 FROM u WHERE u.k = b.id)",
    ];
    let run = |s: &mut Session| queries.iter().map(|q| out(s, q)).collect::<Vec<_>>();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial = run(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let looked = pg_engine::exec::lookup::started();
    let parallel = run(&mut s);
    assert!(pg_engine::exec::lookup::started() > looked, "index lookups ran in the workers");
    for ((q, a), b) in queries.iter().zip(&serial).zip(&parallel) {
        assert_eq!(a, b, "{q}");
    }
}

/// Queries over a table small enough for its heap to be modelled (rows in heap order, as
/// Postgres reads its pages) and big enough for a parallel scan (8 MB): pgvector distances
/// computed by the workers' kernels, a float sum in the serial order, a filter, a top-k.
const MODELLED_QUERIES: &[&str] = &[
    "SELECT id FROM vt WHERE v <-> '[1,2,3,4]' < 3.5",
    "SELECT sum(v <-> '[1,2,3,4]'), sum(v <#> '[1,0,1,0]'), avg(v <=> '[0.5,1,2,1]') FROM vt",
    "SELECT g, sum(v <+> '[1,1,1,1]'), count(*) FROM vt WHERE id % 2 = 0 GROUP BY g ORDER BY g",
    "SELECT id, v <-> '[3,1,4,1]' FROM vt ORDER BY v <-> '[3,1,4,1]' LIMIT 12",
    "SELECT id, s FROM vt WHERE g = 3 AND id > 60000",
    // Bounded sorts whose rows the workers drop where their heaps would (ties everywhere:
    // the small vectors repeat), descending, NULLs first, past an offset, over a filter.
    "SELECT id FROM vt ORDER BY v <=> '[1,1,0,2]' DESC LIMIT 7 OFFSET 3",
    "SELECT id, v FROM vt ORDER BY v <+> '[2,2,2,2]' NULLS FIRST LIMIT 30",
    "SELECT id, g FROM vt WHERE g = 2 ORDER BY v <-> '[0,0,0,0]' LIMIT 40",
    "SELECT id FROM vt ORDER BY v <#> '[1,2,1,2]' LIMIT 5000",
    // Dimensions that differ: the function's error, at the first row.
    "SELECT count(*) FROM vt WHERE v <-> '[1,2,3]' > 0",
    "SELECT id, v FROM vt WHERE s > 'f' AND g = 2 ORDER BY id",
    "SELECT count(*) FROM vt WHERE s >= 'a' AND s < 'c' AND v <-> '[1,2,3,4]' > 1",
];

#[test]
fn parallel_scans_of_modelled_heaps() {
    on_session_thread(parallel_scans_of_modelled_heaps_inner);
}

fn parallel_scans_of_modelled_heaps_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE EXTENSION vector; CREATE TABLE vt (id int, g int, s text, v vector(4)); \
         INSERT INTO vt SELECT i, i % 7, repeat(md5(i::text), 3), \
         CASE WHEN i % 997 = 0 THEN NULL ELSE ARRAY[i % 5, (i * 7) % 11, (i * 3) % 13 / 2.0, i % 3]::real[]::vector END \
         FROM generate_series(1, 70000) i",
    )
    .unwrap();
    s.query("DELETE FROM vt WHERE id % 1001 = 0").unwrap();
    let run = |s: &mut Session| -> Vec<Vec<String>> { MODELLED_QUERIES.iter().map(|q| out(s, q)).collect() };
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let before = pg_engine::exec::parscan::started();
    let serial = run(&mut s);
    assert_eq!(pg_engine::exec::parscan::started(), before, "no parallel scan with 0 workers");
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let skipped = pg_engine::exec::parscan::topk_skipped();
    let parallel = run(&mut s);
    assert!(pg_engine::exec::parscan::started() > before, "the scans ran in parallel");
    assert!(pg_engine::exec::parscan::topk_skipped() > skipped, "the workers dropped rows for the bounded sorts");
    for ((q, a), b) in MODELLED_QUERIES.iter().zip(&serial).zip(&parallel) {
        assert_eq!(a, b, "{q}");
    }
    assert!(serial[0].len() > 100 && serial[3].len() == 12, "{:?} {:?}", serial[0].len(), serial[3]);
    assert!(serial[9][0].starts_with("ERROR: different vector dimensions 4 and 3"), "{:?}", serial[9]);
    // A bound that doesn't fit work_mem: the sort goes to tape, as PostgreSQL's, which takes
    // every row, so the workers drop none for it (its rows of equal keys come in the
    // merge's order, the serial run's). The first: twenty tuples of 4 kB, ten of which fill
    // 64 kB, so the sort is on tape before its heap could be made, and a bound small enough
    // for a worker's chunk to have dropped rows had the sort's heap been in use (the same
    // statement with a short string drops them: the heap is made at the 41st row).
    s.query("SET work_mem = '64kB'").unwrap();
    let skipped = pg_engine::exec::parscan::topk_skipped();
    assert_eq!(out(&mut s, "SELECT id, left(s, 8) FROM vt ORDER BY v <-> '[3,1,4,1]' LIMIT 20").len(), 20);
    assert!(pg_engine::exec::parscan::topk_skipped() > skipped, "the heap in use: workers drop rows");
    for q in [
        "SELECT id, repeat(s, 40) FROM vt ORDER BY v <-> '[3,1,4,1]' LIMIT 20",
        "SELECT id, s FROM vt ORDER BY v <-> '[3,1,4,1]' LIMIT 600",
        "SELECT id, g FROM vt ORDER BY v <=> '[1,1,0,2]' DESC LIMIT 300 OFFSET 2000",
    ] {
        s.query("SET max_parallel_workers_per_gather = 0").unwrap();
        let want = out(&mut s, q);
        assert!(want.len() >= 20 && !want[0].starts_with("ERROR"), "{q}: {:?}", want.first().map(|r| &r[..r.len().min(80)]));
        s.query("SET max_parallel_workers_per_gather = 2").unwrap();
        let (started, skipped) = (pg_engine::exec::parscan::started(), pg_engine::exec::parscan::topk_skipped());
        assert_eq!(out(&mut s, q), want, "{q}");
        assert!(pg_engine::exec::parscan::started() > started, "workers ran: {q}");
        assert_eq!(pg_engine::exec::parscan::topk_skipped(), skipped, "a sort on tape takes every row: {q}");
    }
    s.query("RESET work_mem").unwrap();
    // After an update the heap isn't in key order: serial scans, in the model's order.
    s.query("UPDATE vt SET g = g + 1 WHERE id % 1000 = 0").unwrap();
    let started = pg_engine::exec::parscan::started();
    let after = out(&mut s, "SELECT id FROM vt WHERE g = 1 AND id % 1000 = 0 LIMIT 3");
    assert_eq!(pg_engine::exec::parscan::started(), started, "{after:?}");
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    assert_eq!(after, out(&mut s, "SELECT id FROM vt WHERE g = 1 AND id % 1000 = 0 LIMIT 3"));
}

#[test]
fn numeric_topk_matches_serial() {
    on_session_thread(numeric_topk_matches_serial_inner);
}

fn numeric_topk_matches_serial_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    // Padding puts this small, modelled fixture above the 8 MB worker threshold.
    s.query(
        "CREATE TABLE nt (id int, x int, tied int, h smallint, b bigint, f real, d double precision, n numeric, pad text); \
         INSERT INTO nt SELECT i, 12001 - i, 1, (i % 3)::smallint, i::bigint, \
         (CASE i % 6 WHEN 0 THEN NULL WHEN 1 THEN 'NaN' WHEN 2 THEN '-0' WHEN 3 THEN '0' WHEN 4 THEN '-1' ELSE '1' END)::real, \
         (CASE i % 6 WHEN 0 THEN NULL WHEN 1 THEN 'NaN' WHEN 2 THEN '-0' WHEN 3 THEN '0' WHEN 4 THEN '-1' ELSE '1' END)::double precision, \
         (CASE WHEN i % 2 = 0 THEN '3.00' ELSE '3' END)::numeric, repeat(md5(i::text), 32) \
         FROM generate_series(1, 12000) i; CREATE SEQUENCE nt_seq",
    )
    .unwrap();
    s.query("VACUUM ANALYZE nt").unwrap();
    let queries = [
        ("SELECT id, x FROM nt ORDER BY x DESC, id LIMIT 7 OFFSET 3", true),
        ("SELECT x, id, x FROM nt ORDER BY x DESC, id LIMIT 7", true),
        ("SELECT id, h FROM nt ORDER BY h DESC, id DESC LIMIT 7", true),
        ("SELECT id, b FROM nt ORDER BY b, id LIMIT 7", true),
        ("SELECT id, f FROM nt ORDER BY f DESC NULLS LAST, id DESC LIMIT 7", true),
        ("SELECT id, d FROM nt ORDER BY d NULLS FIRST, id DESC LIMIT 7", true),
        // All first keys tie: the last rows must still win the second comparison.
        ("SELECT id, tied FROM nt ORDER BY tied, id DESC LIMIT 7", false),
        ("SELECT id, n FROM nt ORDER BY n DESC, id DESC LIMIT 7", false),
        ("SELECT id, f FROM nt WHERE f = 'NaN'::real ORDER BY f, id DESC LIMIT 3", false),
        ("SELECT id, d FROM nt WHERE d = 0 ORDER BY d, id DESC LIMIT 3", false),
        ("SELECT id, d FROM nt WHERE d IS NULL ORDER BY d, id DESC LIMIT 3", false),
        // The existing single-key request also uses numeric column kernels.
        ("SELECT id, x FROM nt ORDER BY x DESC LIMIT 7", true),
    ];
    let mut serial = Vec::new();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let started = pg_engine::exec::parscan::started();
    for (q, _) in &queries {
        let rows = out(&mut s, q);
        assert!(!rows.is_empty() && !rows[0].starts_with("ERROR:"), "{q}: {rows:?}");
        serial.push(rows);
    }
    assert_eq!(pg_engine::exec::parscan::started(), started);
    assert_eq!(serial[0], out(&mut s, "SELECT i, 12001 - i FROM generate_series(4, 10) i"));
    assert_eq!(serial[6], out(&mut s, "SELECT i, 1 FROM generate_series(12000, 11994, -1) i"));
    for (rows, ids) in [
        (&serial[7], vec![12000, 11999, 11998, 11997, 11996, 11995, 11994]),
        (&serial[8], vec![11995, 11989, 11983]),
        (&serial[9], vec![11997, 11996, 11991]),
        (&serial[10], vec![12000, 11994, 11988]),
    ] {
        assert_eq!(rows.len(), ids.len());
        for (row, id) in rows.iter().zip(ids) {
            assert!(row.starts_with(&format!("[Int4({id}),")), "late secondary winner: {row}");
        }
    }
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    for ((q, prunes), want) in queries.iter().zip(&serial) {
        let started = pg_engine::exec::parscan::started();
        let skipped = pg_engine::exec::parscan::topk_skipped();
        assert_eq!(&out(&mut s, q), want, "{q}");
        assert!(pg_engine::exec::parscan::started() > started, "workers ran: {q}");
        if *prunes {
            assert!(pg_engine::exec::parscan::topk_skipped() > skipped, "workers pruned: {q}");
        } else {
            assert_eq!(pg_engine::exec::parscan::topk_skipped(), skipped, "first-key ties survived: {q}");
        }
    }

    // Each chunk has at most 10 rows. With a bound of 10 the
    // worker must see earlier chunks to prune any of these rows.
    let skipped = pg_engine::exec::parscan::topk_skipped();
    let got = pg_engine::exec::parscan::with_chunks_per_worker(1200, || out(&mut s, queries[0].0));
    assert_eq!(got, serial[0]);
    assert!(pg_engine::exec::parscan::topk_skipped() > skipped);

    // A filter kernel leaves an error to the executor even after enough early rows
    // have filled the heap. The first key cannot hide the late failing row.
    let q = "SELECT id, x FROM nt WHERE id < 50 OR 1 / (id - 12000) > 0 ORDER BY x DESC, id LIMIT 7";
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let want = out(&mut s, q);
    assert!(want[0].starts_with("ERROR: division by zero"), "{want:?}");
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let started = pg_engine::exec::parscan::started();
    assert_eq!(out(&mut s, q), want);
    assert!(pg_engine::exec::parscan::started() > started, "late filter error used workers");

    // A large LIMIT + OFFSET cannot prune within a worker chunk. Its shallow heap
    // slots exceed this budget, so numeric projections keep the serial scan path.
    s.query("SET work_mem = '64kB'").unwrap();
    for q in [
        "SELECT id, x FROM nt ORDER BY x DESC LIMIT 1 OFFSET 11999",
        "SELECT id, x FROM nt ORDER BY x DESC, id LIMIT 1 OFFSET 11999",
    ] {
        s.query("SET max_parallel_workers_per_gather = 0").unwrap();
        let want = out(&mut s, q);
        assert_eq!(want, ["[Int4(12000), Int4(1)]"], "{q}");
        s.query("SET max_parallel_workers_per_gather = 2").unwrap();
        let started = pg_engine::exec::parscan::started();
        let skipped = pg_engine::exec::parscan::topk_skipped();
        assert_eq!(out(&mut s, q), want, "{q}");
        assert_eq!(pg_engine::exec::parscan::started(), started, "large-bound fallback: {q}");
        assert_eq!(pg_engine::exec::parscan::topk_skipped(), skipped, "large-bound fallback: {q}");
    }
    s.query("RESET work_mem").unwrap();

    // A non-column projection, secondary expression, or nonnumeric column disqualifies
    // the request. Errors on late, otherwise discardable rows must still be evaluated.
    for q in [
        "SELECT id, x, 1 / (id - 12000) FROM nt ORDER BY x DESC, id LIMIT 7",
        "SELECT id, x FROM nt ORDER BY x DESC, 1 / (id - 12000) LIMIT 7",
        "SELECT id, x, pad FROM nt ORDER BY x DESC, id LIMIT 7",
        "SELECT id, x FROM nt ORDER BY x + 0 DESC, id LIMIT 7",
        "SELECT id, x FROM nt ORDER BY x DESC, pad COLLATE \"C\" LIMIT 7",
    ] {
        s.query("SET max_parallel_workers_per_gather = 0").unwrap();
        let want = out(&mut s, q);
        if q.contains("1 / (id - 12000)") {
            assert!(want[0].starts_with("ERROR: division by zero"), "{q}: {want:?}");
        } else {
            assert_eq!(want.len(), 7, "{q}: {want:?}");
        }
        s.query("SET max_parallel_workers_per_gather = 2").unwrap();
        let skipped = pg_engine::exec::parscan::topk_skipped();
        assert_eq!(out(&mut s, q), want, "{q}");
        assert_eq!(pg_engine::exec::parscan::topk_skipped(), skipped, "ineligible: {q}");
    }

    // Sorting by the volatile output keeps it below the sort. Count every evaluation,
    // including rows the first key alone could otherwise have discarded.
    for q in [
        "SELECT id, x, nextval('nt_seq') AS v FROM nt ORDER BY x DESC, id, v LIMIT 7",
        "SELECT id, x FROM nt ORDER BY x DESC, nextval('nt_seq') LIMIT 7",
    ] {
        let mut serial = None;
        for workers in [0, 2] {
            s.query(&format!("SET max_parallel_workers_per_gather = {workers}; SELECT setval('nt_seq', 1, false)")).unwrap();
            let skipped = pg_engine::exec::parscan::topk_skipped();
            let rows = out(&mut s, q);
            assert_eq!(rows.len(), 7, "{q}: {rows:?}");
            if let Some(want) = &serial {
                assert_eq!(&rows, want, "{q}");
            } else {
                serial = Some(rows);
            }
            assert_eq!(out(&mut s, "SELECT currval('nt_seq')"), ["[Int8(12000)]"], "{q}");
            assert_eq!(pg_engine::exec::parscan::topk_skipped(), skipped, "volatile: {q}");
        }
    }
    // Enough rows per chunk to exercise the decoder fallback on a long run of ties.
    s.query("CREATE TABLE nt_ties AS SELECT i AS id, 1 AS x, repeat(md5(i::text), 2) AS pad FROM generate_series(1, 120000) i").unwrap();
    s.query("VACUUM ANALYZE nt_ties").unwrap();
    let q = "SELECT id, x FROM nt_ties ORDER BY x, id DESC LIMIT 7";
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let want = out(&mut s, q);
    assert_eq!(want, (119994..=120000).rev().map(|i| format!("[Int4({i}), Int4(1)]")).collect::<Vec<_>>());
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let started = pg_engine::exec::parscan::started();
    let skipped = pg_engine::exec::parscan::topk_skipped();
    assert_eq!(out(&mut s, q), want);
    assert!(pg_engine::exec::parscan::started() > started, "tied scan used workers");
    assert_eq!(pg_engine::exec::parscan::topk_skipped(), skipped, "all first-key ties survived");

    // Older stored rows get their newly added numeric column from the missing value.
    s.query("ALTER TABLE nt ADD COLUMN added int DEFAULT 42").unwrap();
    let q = "SELECT id, x, added FROM nt ORDER BY x DESC, added, id LIMIT 7 OFFSET 3";
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let want = out(&mut s, q);
    assert_eq!(want.len(), 7);
    assert!(want.iter().all(|r| r.ends_with("Int4(42)]")), "{want:?}");
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let skipped = pg_engine::exec::parscan::topk_skipped();
    assert_eq!(out(&mut s, q), want);
    assert!(pg_engine::exec::parscan::topk_skipped() > skipped, "added defaults still prune");

    s.query("INSERT INTO nt VALUES (12001, 0, 1, 1, 12001, 0, 0, 3, repeat(md5('new'), 32), 100)").unwrap();
    s.query("VACUUM ANALYZE nt").unwrap();
    let defaults = "SELECT id, added FROM nt ORDER BY added DESC, id DESC LIMIT 7";
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let rows = out(&mut s, defaults);
    assert_eq!(rows[0], "[Int4(12001), Int4(100)]");
    assert!(rows[1..].iter().all(|r| r.ends_with("Int4(42)]")), "{rows:?}");
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let started = pg_engine::exec::parscan::started();
    assert_eq!(out(&mut s, defaults), rows);
    assert!(pg_engine::exec::parscan::started() > started, "missing first-key values used workers");

    s.query("UPDATE nt SET pad = repeat(pad, 2) WHERE id % 1000 = 0").unwrap();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let want = out(&mut s, q);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let started = pg_engine::exec::parscan::started();
    assert_eq!(out(&mut s, q), want);
    assert_eq!(pg_engine::exec::parscan::started(), started, "displaced heap stays serial");
}

/// Scans whose rows the workers fetch by key: a bitmap heap scan of a few percent of a big
/// table (plain, filtered, aggregated, under a hash join, failing at a late row), and full
/// primary-key index scans read in index order by the executor's thread (a merge join's
/// input).
const FETCHED_QUERIES: &[&str] = &[
    "SELECT id, v, x FROM big3 WHERE v BETWEEN 10 AND 20",
    "SELECT id FROM big3 WHERE v BETWEEN 10 AND 20 AND s LIKE '%a%'",
    "SELECT count(*), sum(x), min(s) FROM big3 WHERE v BETWEEN 10 AND 20",
    "SELECT b.id, d.name FROM big3 b JOIN dim3 d ON d.k = b.v WHERE b.v BETWEEN 10 AND 20",
    "SELECT count(*) FROM big3 WHERE v BETWEEN 10 AND 20 AND 1 / (id - 41010) > 0",
];

/// Run with sequential and bitmap scans off.
const ORDERED_QUERIES: &[&str] = &[
    "SELECT id, v FROM big3 ORDER BY id",
    "SELECT b.id, c.x FROM big3 b JOIN big3 c ON c.id = b.id WHERE b.v = 3",
];

fn fetch_stats(s: &mut Session) -> String {
    out(s, "SELECT pg_stat_force_next_flush()");
    let t = out(s, "SELECT seq_scan, idx_scan, idx_tup_fetch FROM pg_stat_user_tables WHERE relname = 'big3'");
    let i = out(
        s,
        "SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'big3' ORDER BY indexrelname",
    );
    format!("{t:?} {i:?}")
}

#[test]
fn parallel_fetches_match_serial() {
    on_session_thread(|| tenth_keys(parallel_fetches_match_serial_inner));
}

fn parallel_fetches_match_serial_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_tenth(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(TENTH).unwrap();
    let spills = pg_engine::txn::TXN_SPILLS.load(std::sync::atomic::Ordering::Relaxed);
    s.query(
        "CREATE TABLE big3 (id int PRIMARY KEY, v int, x numeric(12,2), s text); \
         INSERT INTO big3 SELECT i, i % 1000, (i % 777) / 10.0, md5(i::text) FROM generate_series(1, 42000) i; \
         CREATE INDEX big3_v ON big3 (v); \
         CREATE TABLE dim3 (k int PRIMARY KEY, name text); \
         INSERT INTO dim3 SELECT k, 'name ' || k FROM generate_series(0, 30) k",
    )
    .unwrap();
    // (big3's INSERT … SELECT writes through the sink: `spilled`.)
    spilled(spills, 0);
    for t in ["big3", "dim3"] {
        s.query(&format!("VACUUM ANALYZE {t}")).unwrap();
    }
    let run = |s: &mut Session| -> (Vec<Vec<String>>, Vec<String>) {
        let mut rows = Vec::new();
        let mut plans = Vec::new();
        s.query("SET enable_indexscan = off; SET enable_seqscan = off").unwrap();
        for q in FETCHED_QUERIES {
            plans.extend(out(s, &format!("EXPLAIN (COSTS OFF) {q}")));
            rows.push(out(s, q));
        }
        s.query("RESET enable_indexscan; SET enable_bitmapscan = off; SET enable_hashjoin = off").unwrap();
        for q in ORDERED_QUERIES {
            plans.extend(out(s, &format!("EXPLAIN (COSTS OFF) {q}")));
            rows.push(out(s, q));
        }
        s.query("RESET enable_seqscan; RESET enable_bitmapscan; RESET enable_hashjoin").unwrap();
        (rows, plans)
    };
    let workers = |s: &mut Session, n: u32| s.query(&format!("SET max_parallel_workers_per_gather = {n}")).unwrap();
    workers(&mut s, 0);
    // (The setup's counts: the primary key's build scanned the table once.)
    let stat_setup = fetch_stats(&mut s);
    let (serial, _) = run(&mut s);
    let stat_serial = fetch_stats(&mut s);
    workers(&mut s, 2);
    let scans = pg_engine::exec::parscan::started();
    let (parallel, plans) = run(&mut s);
    let stat_parallel = fetch_stats(&mut s);
    assert!(pg_engine::exec::parscan::started() >= scans + 6, "the scans ran in the workers");
    assert!(plans.iter().any(|l| l.contains("Bitmap Heap Scan on big3")), "{plans:?}");
    assert!(plans.iter().any(|l| l.contains("Index Scan using big3_pkey")), "{plans:?}");
    let all = FETCHED_QUERIES.iter().chain(ORDERED_QUERIES);
    for ((q, a), b) in all.zip(&serial).zip(&parallel) {
        assert_eq!(a, b, "{q}");
    }
    assert!(serial[0].len() > 400, "{}", serial[0].len());
    assert!(serial[4][0].starts_with("ERROR: division by zero"), "{:?}", serial[4]);
    assert_eq!(serial[5].len(), 42000);
    // Each run fetched as many rows and scanned the indexes as often: the counts doubled.
    let n = |st: &str| -> Vec<i64> {
        st.split("Int8(").skip(1).map(|x| x.split(')').next().unwrap().parse().unwrap()).collect()
    };
    let (z, a, b) = (n(&stat_setup), n(&stat_serial), n(&stat_parallel));
    assert!(!a.is_empty(), "{stat_serial}");
    let runs = |v: &[i64]| v.iter().zip(&z).map(|(x, z)| x - z).collect::<Vec<_>>();
    assert_eq!(runs(&b), runs(&a).iter().map(|x| 2 * x).collect::<Vec<_>>(), "{stat_setup} {stat_serial} {stat_parallel}");
    // A read of fewer index pages than min_parallel_index_scan_size starts no workers, as
    // PostgreSQL plans none: a short range, and an open-ended one read for a LIMIT's or an
    // EXISTS's rows (that fraction of its rows); the open-ended range alone does.
    s.query("SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
    for (q, workers) in [
        ("SELECT count(*), sum(x) FROM big3 WHERE v BETWEEN 10 AND 11", false),
        ("SELECT sum(x) FROM (SELECT x FROM big3 WHERE v >= 10 ORDER BY v LIMIT 100) s", false),
        ("SELECT EXISTS (SELECT 1 FROM big3 WHERE v >= 10 AND x > 1)", false),
        ("SELECT sum(x) FROM big3 WHERE v >= 10", true),
    ] {
        assert!(out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).iter().any(|l| l.contains("Index Scan using big3_v")), "{q}");
        // (This thread's scans, `started_here`: the process's count moves with the tests
        // running beside this one, which failed it once in three runs of the binary.)
        let started = pg_engine::exec::parscan::started_here();
        out(&mut s, q);
        assert_eq!(pg_engine::exec::parscan::started_here() > started, workers, "{q}");
    }
}

/// PostgreSQL 18.6 counts every matching index entry as a heap fetch before
/// the filter, but only the first fetch under LIMIT. Exercise duplicate and
/// NULL keys, a timestamp bound on dates, and the fallback after an update.
#[test]
fn modelled_bitmap_aggregate() {
    on_session_thread(|| {
        use pg_engine::exec::parscan::inline_started;
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE t (id int, v numeric(15,2), d date); \
             INSERT INTO t SELECT i, CASE WHEN i % 11 <> 0 THEN (i % 7) * 0.25 END, \
             CASE WHEN i % 19 <> 0 THEN date '2024-01-01' + i % 100 END FROM generate_series(1,12000) i; \
             CREATE INDEX t_pkey ON t (d)",
        ).unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query("SET enable_indexscan = off; SET enable_seqscan = off; SET max_parallel_workers_per_gather = 0").unwrap();
        let range = "FROM t WHERE d >= date '2024-01-10' AND d < timestamp '2024-02-01 01:00'";
        let q = format!("SELECT count(*),sum(v) {range} AND v > 0.50");
        let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
        assert!(plan.contains("Bitmap Heap Scan"), "{plan}");
        let before = ios_stats(&mut s);
        let started = inline_started();
        assert_eq!(out(&mut s, &q), out(&mut s, "SELECT 1358::bigint, 1528.75"));
        assert!(inline_started() > started);
        let delta = |s: &mut Session| -> [i64; 4] {
            let after = ios_stats(s);
            std::array::from_fn(|i| after[i] - before[i])
        };
        assert_eq!(delta(&mut s), [1, 2615, 0, 2615]);
        assert_eq!(out(&mut s, &format!("SELECT id {range} LIMIT 1")), ["[Int4(9)]"]);
        assert_eq!(delta(&mut s), [2, 5230, 0, 2616]);
        let product = "SELECT sum(v * v) FROM t WHERE d >= date '2024-01-10' AND d < date '2024-01-01' + interval '1 month' AND v > 0.60 - 0.10";
        let started = inline_started();
        let bitmap = out(&mut s, product);
        assert!(inline_started() > started);
        s.query("RESET enable_seqscan; SET enable_bitmapscan = off").unwrap();
        assert_eq!(bitmap, out(&mut s, product));
        s.query("SET enable_seqscan = off; RESET enable_bitmapscan").unwrap();
        s.query("UPDATE t SET v=1.5 WHERE id=9").unwrap();
        let started = inline_started();
        assert_eq!(out(&mut s, &q), out(&mut s, "SELECT 1359::bigint, 1530.25"));
        assert_eq!(inline_started(), started);
    });
}

/// A serial Hash reads its table in chunks on the statement's thread: the rows, their order
/// among equal keys (rows an INSERT put in earlier pages included) and the scan's counts are
/// the row path's, and a table's whose displaced rows the heap model can't name (rows deleted).
/// A key that can fail on a row keeps that path and its count.
#[test]
fn serial_hash_build_in_chunks() {
    on_session_thread(|| {
        use pg_engine::exec::parscan::{inline_started, without_serial_inline};
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE o (k int, n int, pad text); INSERT INTO o SELECT CASE WHEN i <= 200 THEN i % 40 ELSE -1 - i % 1500 END, i, repeat('y', 200) FROM generate_series(1, 20000) i; \
             CREATE TABLE d (id int, k int, a text, b int, c int, e int, v numeric(15,2)); \
             INSERT INTO d SELECT i, CASE WHEN i % 13 <> 0 THEN i % 1500 END, repeat('x', 700 + i % 90), i, i, i, i * 0.01 FROM generate_series(1, 3000) i",
        ).unwrap();
        s.query("VACUUM (ANALYZE) d").unwrap();
        s.query("ANALYZE o").unwrap();
        s.query("SET max_parallel_workers_per_gather = 0; SET enable_mergejoin = off; SET enable_nestloop = off").unwrap();
        let run = |s: &mut Session, q: &str| {
            out(s, "SELECT pg_stat_force_next_flush()");
            s.query("SELECT pg_stat_reset()").unwrap();
            let rows = out(s, q);
            out(s, "SELECT pg_stat_force_next_flush()");
            (rows, out(s, "SELECT seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname = 'd'").remove(0))
        };
        // (The Hash's input is the line after it.)
        let hashes_d = |s: &mut Session, q: &str| {
            let plan = out(s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
            assert!(plan.split("->  Hash\")").nth(1).and_then(|p| p.lines().nth(1)).is_some_and(|l| l.contains("Seq Scan on d")), "{plan}");
        };
        // A key that fails on one row: the build stops there, that many rows counted.
        let q = "SELECT max(o.pad) FROM o JOIN d ON 10 / (d.id - 50) = o.k + 0";
        hashes_d(&mut s, q);
        let started = inline_started();
        let (got, reads) = run(&mut s, q);
        assert!(got[0].starts_with("ERROR: division by zero"), "{got:?}");
        assert!(reads.contains("Int8(50)"), "{reads}");
        assert_eq!(inline_started(), started);

        s.query("INSERT INTO d SELECT i, i % 1500, '', i, i, i, i * 0.01 FROM generate_series(3001, 3300) i").unwrap();
        s.query("VACUUM (ANALYZE) d").unwrap();
        assert_eq!(out(&mut s, "SELECT count(*) > 100 FROM d WHERE id > 3000 AND ctid < (SELECT max(ctid) FROM d WHERE id <= 3000)"), ["[Bool(true)]"]);
        for rows in [3300, 3000] {
            for q in [
                // Two of seven columns kept, all of them, the unmatched and NULL keys of the inner side.
                "SELECT o.n, d.v FROM o JOIN d ON d.k = o.k",
                "SELECT * FROM o JOIN d ON d.k = o.k",
                "SELECT o.n, d.id FROM (SELECT * FROM o WHERE n % 90 = 9) o RIGHT JOIN d ON d.k = o.k",
            ] {
                hashes_d(&mut s, q);
                let serial = without_serial_inline(|| run(&mut s, q));
                assert!(serial.0.len() > 300, "{q}: {}", serial.0.len());
                assert!(serial.1.contains(&format!("Int8({rows})")), "{}", serial.1);
                let started = inline_started();
                assert_eq!(run(&mut s, q), serial, "{q}");
                assert!(inline_started() > started, "{q}");
            }
            if rows == 3300 {
                s.query("DELETE FROM d WHERE id BETWEEN 1001 AND 1300").unwrap();
                s.query("VACUUM (ANALYZE) d").unwrap();
            }
        }
    });
}

/// A sparse exact bitmap under inner hash joins and exact numeric sums (TPC-H q14): its rows'
/// keys come from the index entries, unchecked on the rows, which are read by key in batches.
/// An entry and its row are versions of one snapshot, so the sums and the scans' counts are
/// the row path's whatever happened to the entries' column. What could fail on a row, reads
/// the rows' order, or runs in a transaction that wrote stays on the row path.
#[test]
fn sparse_bitmap_sums_over_hash_join() {
    on_session_thread(|| {
        use pg_engine::exec::scan::SPARSE_BITMAPS;
        use std::sync::atomic::Ordering::Relaxed;
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE marker (i int); CREATE TABLE t (id int, pk int, d int, v numeric(15,2), x numeric(15,2), f float8, q int, pad text); \
             INSERT INTO t SELECT i, i * 7919 % 2003, i * 7919 % 1000, i % 997 * 1.37, i % 11 * 0.01, i * 0.1, i % 50, repeat('x', i % 60) FROM generate_series(1, 40000) i; \
             CREATE INDEX t_pkey ON t (d); CREATE TABLE p (pk int, ty text, sz int); \
             INSERT INTO p SELECT i, CASE i % 5 WHEN 0 THEN 'PROMO ' || i WHEN 1 THEN NULL ELSE 'STD ' || i END, i % 7 FROM generate_series(0, 2002) i",
        ).unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query("VACUUM (ANALYZE) p").unwrap();
        // (A serial plan, the table being small; with no workers allowed joins aren't batched.)
        let sets = "SET enable_indexscan = off; SET enable_nestloop = off; SET enable_mergejoin = off";
        s.query(sets).unwrap();
        let q = |e: &str| format!("SELECT {e} FROM t JOIN p ON t.pk = p.pk WHERE d >= 100 AND d < 112");
        let sums = q("sum(CASE WHEN ty LIKE 'PROMO%' THEN v * (1 - x) ELSE 0 END), sum(v * (1 - x))");
        let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {sums}")).join("\n");
        assert!(plan.contains("->  Bitmap Heap Scan on t") && plan.contains("Hash Join") && !plan.contains("Gather"), "{plan}");
        // The rows, the scans' counts, and whether they were read by key in batches.
        let run = |s: &mut Session, q: &str| {
            out(s, "SELECT pg_stat_force_next_flush()");
            let (a, n) = (ios_stats(s), SPARSE_BITMAPS.load(Relaxed));
            let rows = out(s, q);
            (rows, delta(a, ios_stats(s)), SPARSE_BITMAPS.load(Relaxed) > n)
        };
        // The row path: a transaction that has written.
        let row_path = |s: &mut Session, q: &str| {
            s.query("BEGIN; INSERT INTO marker VALUES (1)").unwrap();
            let r = out(s, q);
            s.query("ROLLBACK").unwrap();
            r
        };
        let check = |s: &mut Session, q: &str, batched: Option<bool>, n: i64| {
            let want = row_path(s, q);
            let (got, counts, by_key) = run(s, q);
            assert_eq!(got, want, "{q}");
            assert_eq!(counts, [1, n, 0, n], "{q}");
            if let Some(b) = batched {
                assert_eq!(by_key, b, "{q}");
            }
        };
        check(&mut s, &sums, Some(true), 480);
        s.query("SET work_mem = '64kB'").unwrap();
        check(&mut s, &sums, None, 480);
        s.query("RESET work_mem").unwrap();
        // The order of the rows seen, or an argument that could fail on one of them.
        for e in ["sum(f)", "sum(v), sum(f)", "string_agg(t.id::text, ',')", "sum(v / (sz + 1))", "sum(v::numeric(9,1))"] {
            check(&mut s, &q(e), Some(false), 480);
        }
        // A condition the index doesn't check is checked on the rows; a join condition beyond the
        // keys stays on the row path.
        check(&mut s, &format!("{} AND q < 25", q("sum(v)")), Some(true), 480);
        assert_ne!(out(&mut s, &format!("{} AND q < 25", q("sum(v)"))), out(&mut s, &q("sum(v)")));
        check(&mut s, "SELECT sum(v) FROM t JOIN p ON t.pk = p.pk AND t.q > p.sz WHERE d >= 100 AND d < 112", Some(false), 480);
        // Rows of the transaction's own aren't in the store yet: read by it, not by the batches.
        let before = out(&mut s, &q("sum(v)"));
        s.query("BEGIN; INSERT INTO t VALUES (0, 5, 105, 10, 0, 0, 0, '')").unwrap();
        let n = SPARSE_BITMAPS.load(Relaxed);
        let own = out(&mut s, &q("sum(v)"));
        s.query("ROLLBACK").unwrap();
        assert_ne!(own, before);
        assert_eq!(SPARSE_BITMAPS.load(Relaxed), n);
        s.query("VACUUM t").unwrap();
        // An error on a row: only the rows up to it fetched, as PostgreSQL counts them. (A
        // batch's kernel computes the integer product: the sum itself has to be refused.)
        for (e, error) in [("sum(v / (sz - 3))", "ERROR: division by zero"), ("sum((t.id * 60000)::numeric)", "ERROR: integer out of range")] {
            let (got, counts, by_key) = run(&mut s, &q(e));
            assert!(got[0].starts_with(error) && !by_key, "{got:?}");
            assert!(counts[3] < 480, "{counts:?}");
        }

        // The indexed column updated: before a snapshot, after one, by the reader, by an
        // aborted transaction, with the old entries still there and gone.
        let base = out(&mut s, &sums);
        let mut r = engine.connect(2, "postgres", "postgres", "t").unwrap();
        r.query(sets).unwrap();
        r.query("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
        assert_eq!(out(&mut r, &sums), base);
        s.query("BEGIN; UPDATE t SET d = 500 WHERE d = 105").unwrap();
        let own = out(&mut s, &sums);
        assert_ne!(own, base);
        s.query("ROLLBACK").unwrap();
        check(&mut s, &sums, None, 480);
        s.query("UPDATE t SET d = 500 WHERE d = 105").unwrap();
        s.query("UPDATE t SET d = 106 WHERE d = 700 AND id % 3 = 0").unwrap();
        let after = row_path(&mut s, &sums);
        assert_ne!(after, own);
        assert_eq!(out(&mut s, &sums), after);
        assert_eq!(out(&mut r, &sums), base);
        s.query("VACUUM t").unwrap();
        assert_eq!(out(&mut s, &sums), after);
        assert_eq!(out(&mut r, &sums), base);
        r.query("COMMIT").unwrap();
        assert_eq!(out(&mut r, &sums), after);
        s.query("VACUUM (ANALYZE) t").unwrap();
        let (got, _, by_key) = run(&mut s, &sums);
        assert_eq!((got, by_key), (after, true));
    });
}

/// The batches of a sparse bitmap's rows look at the deadline (and a cancel) after each part: a
/// few rows with many matches each would otherwise run to their end. (Rows far apart: those side
/// by side are read from the first to the last, not each by its key.)
#[test]
fn sparse_bitmap_join_times_out() {
    on_session_thread(|| {
        use pg_engine::exec::scan::SPARSE_BITMAPS;
        use std::sync::atomic::Ordering::Relaxed;
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE t (id int, d int, k int, v numeric(15,2)); INSERT INTO t SELECT i, i::int8 * 7919 % 100000, i % 5, 1.25 FROM generate_series(1, 100000) i; \
             CREATE INDEX t_d ON t (d); CREATE TABLE f (k int, n numeric(8,2)); INSERT INTO f SELECT i % 5, i FROM generate_series(1, 20) i",
        ).unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query("VACUUM (ANALYZE) f").unwrap();
        s.query("INSERT INTO f SELECT i % 5, i FROM generate_series(1, 50000) i").unwrap();
        s.query("SET enable_indexscan = off; SET enable_nestloop = off; SET enable_mergejoin = off; SET work_mem = '256MB'").unwrap();
        let q = "SELECT sum(v * n) FROM t JOIN f USING (k) WHERE d BETWEEN 1 AND 1500";
        let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
        assert!(plan.contains("Bitmap Heap Scan on t") && plan.contains("->  Seq Scan on f"), "{plan}");
        let start = std::time::Instant::now();
        out(&mut s, q);
        let whole = start.elapsed();
        s.query("SET statement_timeout = '100ms'").unwrap();
        let n = SPARSE_BITMAPS.load(Relaxed);
        let start = std::time::Instant::now();
        let got = out(&mut s, q);
        // (The error alone would also come from the check at the end of the whole run.)
        assert!(start.elapsed() < whole / 2, "{:?} of {whole:?}", start.elapsed());
        assert!(got[0].contains("canceling statement due to statement timeout"), "{got:?}");
        assert!(SPARSE_BITMAPS.load(Relaxed) > n);
    });
}

/// A correlated sub-select's aggregate over an index scan of a modelled table whose keys have
/// several rows (TPC-H q20): from its second run on the rows are read by a lookup, their
/// order, the scans' counts and the rows of an updated table the scan's own. An aggregate a
/// row can stop keeps the scan, and its count at the error.
#[test]
fn modelled_correlated_aggregate_looked_up() {
    on_session_thread(|| {
        use pg_engine::exec::lookup::serial_started;
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE marker (i int); CREATE TABLE t (id int, pk int, sk int, q numeric(15,2), big int8, f float8, pad text); \
             INSERT INTO t SELECT i, CASE WHEN i % 97 <> 0 THEN i * 7919 % 1500 END, i * 31 % 4, i % 50 * 1.25, i, i * 0.1, repeat('x', i % 40) FROM generate_series(1, 30000) i; \
             CREATE INDEX t_pkey ON t (pk, sk); CREATE TABLE o (pk int, sk int, qty int); \
             INSERT INTO o SELECT i / 4, i % 4, i * 17 % 200 FROM generate_series(0, 239) i",
        ).unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query("ANALYZE o").unwrap();
        s.query("SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
        let q = |a: &str, f: &str| format!("SELECT pk, sk, (SELECT {a} FROM t WHERE t.pk = o.pk AND t.sk = o.sk{f}) FROM o");
        let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {}", q("sum(q)", ""))).join("\n");
        assert!(plan.contains("SubPlan 1") && plan.contains("Index Scan using t_pkey on t"), "{plan}");
        let run = |s: &mut Session, q: &str| {
            out(s, "SELECT pg_stat_force_next_flush()");
            let (a, n) = (ios_stats(s), serial_started());
            let rows = out(s, q);
            (rows, delta(a, ios_stats(s)), serial_started() > n)
        };
        // The scan's own runs: a transaction that has written.
        let scanned = |s: &mut Session, q: &str| {
            s.query("BEGIN; INSERT INTO marker VALUES (1)").unwrap();
            let r = out(s, q);
            s.query("ROLLBACK").unwrap();
            r
        };
        let matches = |s: &mut Session| -> i64 {
            let r = out(s, "SELECT count(*) FROM o JOIN t USING (pk, sk)");
            r[0].trim_start_matches("[Int8(").trim_end_matches(")]").parse().unwrap()
        };
        let n = matches(&mut s);
        assert!(n > 1000, "{n}");
        for (a, f, looked) in [
            ("0.5 * sum(q)", " AND big > 9000", true),
            ("avg(q)", "", true),
            ("count(q)", "", true),
            ("max(big) - min(big)", "", true),
            ("sum(q * (1 - q))", "", true),
            // The rows' order seen, or a value that could stop it.
            ("sum(f)", "", false),
            ("string_agg(pad, ',')", "", false),
            ("sum((id * 7)::numeric)", "", false),
            ("sum(q) FILTER (WHERE id > 9)", "", false),
        ] {
            let q = q(a, f);
            let want = scanned(&mut s, &q);
            assert_eq!(run(&mut s, &q), (want, [240, n, n, n], looked), "{q}");
        }
        let (got, counts, looked) = run(&mut s, &q("sum((id * 100000)::numeric)", ""));
        assert!(got[0].starts_with("ERROR: integer out of range") && !looked, "{got:?}");
        assert!(counts[3] < n, "{counts:?}");
        // A filter that fails on a row: that run is the scan's again, counted to the row.
        let bad = q("sum(q)", " AND 10 / (id - 12870) < 5");
        let (got, counts, _) = run(&mut s, &bad);
        assert!(got[0].starts_with("ERROR: division by zero"), "{got:?}");
        s.query("SET enable_indexscan = off").unwrap();
        assert!(out(&mut s, &bad)[0].starts_with("ERROR: division by zero"));
        s.query("SET enable_indexscan = on").unwrap();
        assert!(counts[3] < n, "{counts:?}");
        // Fewer runs asked for above, and an outer row whose key is NULL (no index scan).
        s.query("INSERT INTO o VALUES (NULL, 1, 5)").unwrap();
        for (q, by_lookup) in [
            (format!("{} LIMIT 9", q("sum(q)", "")), true),
            // (An EXISTS made a hash of the groups: one scan.)
            ("SELECT count(*) FROM o WHERE EXISTS (SELECT sum(q) FROM t WHERE t.pk = o.pk AND t.sk = o.sk HAVING sum(q) > 100)".into(), false),
            (q("sum(q)", ""), true),
        ] {
            let want = scanned(&mut s, &q);
            let (got, counts, looked) = run(&mut s, &q);
            assert_eq!((got, looked), (want, by_lookup), "{q}");
            assert_eq!(counts[1], counts[2], "{q}: {counts:?}");
        }
        s.query("DELETE FROM o WHERE pk IS NULL").unwrap();

        // Rows moved to other keys and updated in place, before a snapshot and after one, the
        // reader's own, dead entries there and gone.
        let sum = q("sum(q)", "");
        let base = out(&mut s, &sum);
        let mut r = engine.connect(2, "postgres", "postgres", "t").unwrap();
        r.query("SET enable_seqscan = off; SET enable_bitmapscan = off; BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
        assert_eq!(out(&mut r, &sum), base);
        s.query("UPDATE t SET pk = 7 WHERE pk = 11; UPDATE t SET q = q + 3 WHERE pk = 9").unwrap();
        let after = scanned(&mut s, &sum);
        assert_ne!(after, base);
        assert_eq!(out(&mut s, &sum), after);
        assert_eq!(out(&mut r, &sum), base);
        s.query("VACUUM t").unwrap();
        assert_eq!(out(&mut s, &sum), after);
        assert_eq!(out(&mut r, &sum), base);
        r.query("COMMIT").unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        let n = matches(&mut s);
        assert_eq!(run(&mut s, &sum), (after, [240, n, n, n], true));
    });
}

/// A nested loop's inner bitmap scan of a modelled table by equality (TPC-H q19) is read by a
/// lookup under an aggregate nothing it computes can stop: the joined rows and the counts the
/// scan's own, an outer row of a NULL key and one of no match among them, whatever became of the
/// rows since a snapshot. Any other reader, and a filter that fails on a row, keep the scan.
#[test]
fn modelled_inner_bitmap_looked_up() {
    on_session_thread(|| {
        use pg_engine::exec::lookup::serial_started;
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE marker (i int); CREATE TABLE t (id int, pk int, sk int, q numeric(15,2), f float8, m char(10)); \
             INSERT INTO t SELECT i, CASE WHEN i % 97 <> 0 THEN i * 7919 % 1500 END, i * 31 % 40, i % 50, i * 0.1, (ARRAY['AIR','SHIP'])[i % 2 + 1] FROM generate_series(1, 30000) i; \
             CREATE INDEX t_pkey ON t (pk, sk); CREATE TABLE o (pk int, br int); \
             INSERT INTO o SELECT i * 11, i % 3 FROM generate_series(0, 99) i; INSERT INTO o VALUES (NULL, 1), (99999, 2)",
        ).unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query("ANALYZE o").unwrap();
        let sets = "SET enable_indexscan = off; SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_memoize = off; SET enable_material = off; SET enable_seqscan = off";
        s.query(sets).unwrap();
        let q = |a: &str, f: &str| format!("SELECT {a} FROM o JOIN t ON t.pk = o.pk{f}");
        let sum = q("sum(q)", "");
        let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {sum}")).join("\n");
        assert!(plan.contains("Nested Loop") && plan.contains("Bitmap Index Scan on t_pkey"), "{plan}");
        let run = |s: &mut Session, q: &str| {
            out(s, "SELECT pg_stat_force_next_flush()");
            let (a, n) = (ios_stats(s), serial_started());
            let rows = out(s, q);
            (rows, delta(a, ios_stats(s)), serial_started() > n)
        };
        let scanned = |s: &mut Session, q: &str| {
            s.query("BEGIN; INSERT INTO marker VALUES (1)").unwrap();
            let r = out(s, q);
            s.query("ROLLBACK").unwrap();
            r
        };
        let matches = |s: &mut Session| -> i64 {
            let r = out(s, "SELECT count(*) FROM o, t WHERE t.pk + 0 = o.pk + 0");
            r[0].trim_start_matches("[Int8(").trim_end_matches(")]").parse().unwrap()
        };
        let n = matches(&mut s);
        assert!(n > 1500, "{n}");
        for (a, f, looked) in [
            ("sum(q)", "", true),
            ("sum(q * (1 - q))", " AND m IN ('AIR', 'RAIL') AND ((br = 1 AND q > 10) OR (br = 2 AND q < 30) OR (br = 0 AND q > 20))", true),
            ("sum(q), count(id)", " AND q > 1000", true),
            ("sum(f)", "", false),
            ("array_agg(t.id)", "", true),
            ("string_agg(m, ',')", "", false),
            ("sum(q / (sk + 1))", "", false),
        ] {
            let q = q(a, f);
            let want = scanned(&mut s, &q);
            assert_eq!(run(&mut s, &q), (want, [101, n, 0, n], looked), "{q}");
        }
        let left = "SELECT count(*), sum(q) FROM o LEFT JOIN t ON t.pk = o.pk AND q > 48";
        let want = scanned(&mut s, left);
        assert_eq!(run(&mut s, left), (want, [101, n, 0, n], true));
        for bad in [q("sum(q)", " AND 10 / (t.id - 15950) < 5"), q("sum(q / (t.id - 15950))", "")] {
            let (got, counts, _) = run(&mut s, &bad);
            if out(&mut s, "SELECT count(*) FROM o JOIN t ON t.pk = o.pk WHERE t.id = 15950") == ["[Int8(1)]"] {
                assert!(got[0].starts_with("ERROR: division by zero"), "{got:?}");
                assert!(counts[0] < 101 && counts[3] < counts[1], "{counts:?}");
            } else {
                panic!("no failing row: {counts:?}");
            }
        }

        let base = out(&mut s, &sum);
        let mut r = engine.connect(2, "postgres", "postgres", "t").unwrap();
        r.query(sets).unwrap();
        r.query("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
        assert_eq!(out(&mut r, &sum), base);
        s.query("UPDATE t SET pk = 7 WHERE pk = 11; UPDATE t SET q = q + 3 WHERE pk = 22").unwrap();
        let after = scanned(&mut s, &sum);
        assert_ne!(after, base);
        assert_eq!(out(&mut s, &sum), after);
        assert_eq!(out(&mut r, &sum), base);
        s.query("VACUUM t").unwrap();
        assert_eq!(out(&mut s, &sum), after);
        assert_eq!(out(&mut r, &sum), base);
        r.query("COMMIT").unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        let n = matches(&mut s);
        assert_eq!(run(&mut s, &sum), (after, [101, n, 0, n], true));
    });
}

/// The tree a plan's Gathers are read off as it is planned answers what its nodes ask as they
/// open (`explain::KeptLevel`): for the run it was made for, not a prepared plan's later runs,
/// nor under other settings. The rows are the same either way.
#[test]
fn planned_tree_answers_its_run() {
    on_session_thread(|| {
        use std::sync::atomic::Ordering::Relaxed;
        let kept = || pg_engine::sql::explain::LEVELS_KEPT.load(Relaxed);
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE a (k int PRIMARY KEY, g int); INSERT INTO a SELECT i, i % 50 FROM generate_series(1, 5000) i; \
             CREATE TABLE b (k int, v numeric(10,2)); INSERT INTO b SELECT i % 5000 + 1, i FROM generate_series(1, 20000) i; ANALYZE; SET min_parallel_table_scan_size = 0",
        ).unwrap();
        // (The second's join is kept with its sorted tree beside it: its tree is made as it is
        // bound, and its answers go to the run with the plan.)
        for (q, groups) in [("SELECT g, sum(v) FROM a JOIN b USING (k) GROUP BY g ORDER BY g", 50), ("SELECT k, sum(v) FROM a JOIN b USING (k) GROUP BY k ORDER BY k", 5000)] {
            let n = kept();
            let rows = out(&mut s, q);
            assert_eq!(rows.len(), groups);
            assert!(kept() > n, "{q}: the run asked for no estimate of the planned tree");
            s.query(&format!("SET plan_cache_mode = force_generic_plan; PREPARE p AS {q}")).unwrap();
            assert_eq!(out(&mut s, "EXECUTE p"), rows);
            let n = kept();
            assert_eq!(out(&mut s, "EXECUTE p"), rows);
            assert_eq!(kept(), n, "{q}: a later run took the first one's estimates");
            s.query(&format!("DEALLOCATE p; PREPARE p AS {q}; SET enable_hashagg = off")).unwrap();
            assert_eq!(out(&mut s, "EXECUTE p"), rows);
            assert_eq!(out(&mut s, q), rows);
            s.query("DEALLOCATE p; RESET enable_hashagg; RESET plan_cache_mode").unwrap();
        }
        // Another node's question isn't the plan's: the Sort in the sub-select is one of its own.
        let top = "SELECT g, sum(v) s FROM a JOIN b USING (k) GROUP BY g ORDER BY s DESC LIMIT 3";
        let three = out(&mut s, &format!("SELECT s FROM ({top}) x"));
        let n = kept();
        let sum = out(&mut s, &format!("SELECT sum(s), count(*), min(s) FROM ({top}) x"));
        assert_eq!(kept(), n, "a node of the sub-select took the whole plan's estimate");
        assert_eq!(three.len(), 3);
        assert_eq!(sum, out(&mut s, &format!("WITH y AS MATERIALIZED (SELECT g, sum(v) s FROM a JOIN b USING (k) GROUP BY g), z AS MATERIALIZED (SELECT s, rank() OVER (ORDER BY s DESC) r FROM y) SELECT sum(s), count(*), min(s) FROM z WHERE r <= 3")));
    });
}

/// The planner estimates a sub-select's plan once a statement (`explain::estimate_subquery`):
/// each of a statement's sub-selects its own, whichever is met first.
#[test]
fn sub_selects_keep_their_own_estimates() {
    on_session_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE o (k int, v int); INSERT INTO o SELECT i, i FROM generate_series(1, 100) i; \
             CREATE TABLE few (k int, v int); INSERT INTO few SELECT i, i FROM generate_series(1, 200) i; \
             CREATE TABLE many (k int, v int); INSERT INTO many SELECT i, i FROM generate_series(1, 9000) i; ANALYZE",
        ).unwrap();
        let mut cost = |filter: &str| -> f64 {
            let top = out(&mut s, &format!("EXPLAIN SELECT * FROM o WHERE {filter}")).remove(0);
            top.split("..").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap()
        };
        let (few, many) = ("v > (SELECT sum(v) FROM few WHERE few.k = o.k)", "v < (SELECT sum(v) FROM many WHERE many.k = o.k)");
        let (a, b) = (cost(few), cost(many));
        assert!(b > 10.0 * a, "{a} {b}");
        let (ab, ba) = (cost(&format!("{few} AND {many}")), cost(&format!("{many} AND {few}")));
        assert!((ab - ba).abs() < 0.1 && ab > b + 0.9 * (a - 3.0), "{a} {b} {ab} {ba}");
    });
}

/// The bitmap visits rows in heap order even when inserts fill earlier
/// pages. Compare the hash groups in output order with a serial run.
#[test]
fn modelled_bitmap_groups() {
    on_session_thread(|| {
        use pg_engine::exec::parscan::{inline_started, started_here};
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE marker (i int); CREATE TABLE t(k int, d int, v numeric(15,2), pad text) WITH (fillfactor=70); \
             INSERT INTO t SELECT CASE WHEN i%11<>0 THEN i%67 END, i%100, \
             CASE WHEN i%19<>0 THEN (i%37)*0.01 END, CASE WHEN i%460<400 THEN repeat('x',760) ELSE '' END \
             FROM generate_series(1,12000) i; CREATE INDEX t_pkey ON t(d)",
        ).unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query("SET enable_seqscan=off; SET enable_indexscan=off; SET max_parallel_workers_per_gather=0").unwrap();
        let q = "SELECT k, count(*), sum(v*(1-v)) FROM t WHERE d>=10 AND d<25 GROUP BY k";
        let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
        assert!(plan.contains("Bitmap Heap Scan") && plan.contains("HashAggregate"), "{plan}");
        s.query("BEGIN; INSERT INTO marker VALUES (1)").unwrap();
        let serial = out(&mut s, q);
        s.query("ROLLBACK").unwrap();
        assert_eq!(serial.len(), 68);
        let before = ios_stats(&mut s);
        let started = inline_started();
        assert_eq!(out(&mut s, q), serial);
        assert!(inline_started() > started);
        assert_eq!(delta(before, ios_stats(&mut s)), [1, 1800, 0, 1800]);

        s.query("SET max_parallel_workers_per_gather=2").unwrap();
        let started = started_here();
        assert_eq!(out(&mut s, q), serial);
        assert!(started_here() > started);

        // A failing argument cannot precharge every selected row.
        let started = started_here();
        for (expr, code) in [("1/(d-10)", "22012"), ("d::numeric(1,0)", "22003")] {
            let bad = format!("SELECT k, sum({expr}) FROM t WHERE d>=10 AND d<25 GROUP BY k");
            let before = ios_stats(&mut s);
            assert_eq!(s.query(&bad).unwrap_err().code, code);
            assert_eq!(started_here(), started);
            assert_eq!(delta(before, ios_stats(&mut s)), [1, 1800, 0, 1]);
        }

        // The groups fit even when a group per selected row would not.
        s.query("SET work_mem='64kB'").unwrap();
        let started = started_here();
        assert_eq!(out(&mut s, q), serial);
        assert!(started_here() > started);

        // Leave the distinct count stale. The hash table spills after
        // parts have started. Keep serial spill order and charge one scan.
        s.query("INSERT INTO t SELECT i, i%100, i*0.01, '' FROM generate_series(12001,24000) i").unwrap();
        s.query("VACUUM t").unwrap();
        s.query("BEGIN; INSERT INTO marker VALUES (1)").unwrap();
        let serial = out(&mut s, q);
        s.query("ROLLBACK").unwrap();
        assert_eq!(serial.len(), 1868);
        let before = ios_stats(&mut s);
        let started = started_here();
        assert_eq!(out(&mut s, q), serial);
        assert!(started_here() > started);
        assert_eq!(delta(before, ios_stats(&mut s)), [1, 3600, 0, 3600]);

        // A HOT successor is visited at its chain root. Compare at the
        // new work_mem and in the new heap order after the update.
        s.query("RESET work_mem; UPDATE t SET pad=pad||'' WHERE d=10").unwrap();
        s.query("VACUUM t").unwrap();
        s.query("BEGIN; INSERT INTO marker VALUES (1)").unwrap();
        let serial = out(&mut s, q);
        s.query("ROLLBACK").unwrap();
        let started = started_here();
        assert_eq!(out(&mut s, q), serial);
        assert_eq!(started_here(), started);
    });
}

/// A bitmap whose quals read only index columns of fixed-width types checks them on the
/// index entries instead of reading each row (`scan::entry_columns`): the same rows as a
/// sequential scan, deleted rows (committed, and the transaction's own) left out, a
/// cross-type bound and an OR of two indexes included. A bitmap selecting 1/32 of the rows
/// or more is read as a scan of the table whose chunks pass over the rows of other keys
/// (`parscan::KeyedFill`): rows the transaction's own UPDATE moved into its range included.
#[test]
fn bitmap_quals_on_entries() {
    on_session_thread(|| tenth_keys(bitmap_quals_on_entries_inner));
}

fn bitmap_quals_on_entries_inner() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    // At the usual scaled limit the sink takes the whole INSERT from row one,
    // writing just one run each for the heap and primary key. Force two flushes
    // and a spill of the remaining writes in this transaction.
    let engine = pg_engine::storage::with_txn_spill_bytes(3 << 20, || open_tenth(dir.path()));
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(TENTH).unwrap();
    let spills = pg_engine::txn::TXN_SPILLS.load(Relaxed);
    let runs = pg_engine::txn::SINK_RUNS.load(Relaxed);
    s.query(
        "CREATE TABLE big4 (id int PRIMARY KEY, v int, d date, s text); \
         INSERT INTO big4 SELECT i, i % 1000, date '2020-01-01' + i % 3000, md5(i::text) FROM generate_series(1, 42000) i; \
         CREATE INDEX big4_v ON big4 (v); CREATE INDEX big4_d ON big4 (d); \
         DELETE FROM big4 WHERE id % 7 = 0",
    )
    .unwrap();
    let written = pg_engine::txn::SINK_RUNS.load(Relaxed) - runs;
    assert!(written >= 4, "expected multiple heap and primary-key runs, got {written} runs");
    spilled(spills, 1);
    s.query("VACUUM ANALYZE big4").unwrap();
    let queries = [
        "SELECT count(*), sum(id) FROM big4 WHERE v BETWEEN 10 AND 30",
        "SELECT count(*), sum(id) FROM big4 WHERE d >= date '2021-01-01' AND d < timestamp '2021-02-01 00:00'",
        "SELECT count(*) FROM big4 WHERE v < 10::bigint AND s LIKE 'a%'",
        "SELECT id FROM big4 WHERE (v = 3 OR d = date '2020-01-05') AND id < 500 ORDER BY id",
        "SELECT count(*), sum(id), max(s) FROM big4 WHERE v BETWEEN 100 AND 199",
        "SELECT count(*), sum(id) FROM big4 WHERE d >= date '2021-01-01' AND d < timestamp '2021-07-01 00:00' AND s > 'c'",
    ];
    let run = |s: &mut Session, bitmap: bool| -> Vec<Vec<String>> {
        let set = if bitmap {
            "SET enable_indexscan = off; SET enable_seqscan = off; RESET enable_bitmapscan"
        } else {
            "SET enable_indexscan = off; RESET enable_seqscan; SET enable_bitmapscan = off"
        };
        s.query(set).unwrap();
        queries
            .iter()
            .map(|q| {
                let plan = out(s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
                assert_eq!(plan.contains("Bitmap Heap Scan"), bitmap, "{q}\n{plan}");
                out(s, q)
            })
            .collect()
    };
    let scans = pg_engine::exec::parscan::started();
    for own_deletes in [false, true] {
        if own_deletes {
            s.query("BEGIN; DELETE FROM big4 WHERE v = 20 OR d = date '2021-01-10'; UPDATE big4 SET v = 150 WHERE id % 13 = 0 AND v > 900").unwrap();
        }
        // (Rows passed over by key: read and dropped, or not read at all, the source gone on to
        // the next wanted key: `KEYED_SKIPS` counts those goes, each a row or more.)
        let passes = || {
            use pg_engine::exec::parscan::{KEYED_PASSED, KEYED_SKIPS};
            (KEYED_PASSED.load(std::sync::atomic::Ordering::Relaxed), KEYED_SKIPS.load(std::sync::atomic::Ordering::Relaxed))
        };
        let passed = passes();
        let (a, b) = (run(&mut s, true), run(&mut s, false));
        for ((q, a), b) in queries.iter().zip(&a).zip(&b) {
            assert_eq!(a, b, "{q}");
        }
        assert!(a[0][0].contains("Int8("), "{:?}", a[0]);
        let now = passes();
        assert!(now.0 > passed.0 + 10_000 || now.1 > passed.1 + 10, "the dense bitmaps passed rows over by key: {passed:?} -> {now:?}");
    }
    s.query("ROLLBACK").unwrap();
    // (As many as the 420,000 rows': the sparse bitmaps' rows fetched by the workers, the
    // dense ones' and the sequential scans' read by them.)
    assert!(pg_engine::exec::parscan::started() >= scans + 17, "scans in the workers: {}", pg_engine::exec::parscan::started() - scans);
}

/// Aggregations over column batches (`exec::vector`, `storage::cols`): rows decoded a batch
/// at a time as columns, filtered and aggregated by batch kernels, and the rows they can't
/// do (numerics past an i128 or NaN, columns added since a row
/// was stored, sums past an i128, filters left to `eval`) through the row path in their
/// place. Every query gives what the row path gives: the groups in the same order.
const VECTOR_QUERIES: &[&str] = &[
    "SELECT count(*), sum(a), sum(b), sum(x), avg(a), count(t), sum(big), count(ok) FROM v",
    "SELECT a, count(*), sum(x), sum(z), count(z) FROM v GROUP BY a",
    "SELECT t, count(*), sum(b) FROM v WHERE d >= '2024-03-01' AND ok GROUP BY t",
    "SELECT c, count(*), sum(id) FROM v WHERE c <> 'cd' GROUP BY c",
    "SELECT d, ok, count(*), sum(a) FROM v WHERE t IN ('k1', 'k2', NULL) OR a IS NULL GROUP BY d, ok",
    "SELECT count(*), sum(x * 2.5 - x), sum(x * x) FROM v WHERE NOT ok OR x > 100",
    "SELECT count(*), sum(x * x * x * x * x * x * x * x * x * x * x) FROM v WHERE x > 160",
    "SELECT a, sum(b) FROM v WHERE z = 5 GROUP BY a",
    "SELECT count(*), sum(a) FROM v WHERE t > 'k3' AND length(t) > 0",
    "SELECT count(*), sum(id) FROM v WHERE c = 'ab  ' AND f < 300.5",
    "SELECT ok, count(*) FROM v WHERE ok IS NOT NULL AND (c = 'cd' OR t IS NULL) GROUP BY ok",
    "SELECT count(*), sum(big), sum(x) FROM v WHERE big > 500",
    "SELECT t, count(*) FROM v WHERE t NOT IN ('k1', 'k5') GROUP BY t",
    // = ANY / <> ALL of arrays: strings, bpchar, NULL items, integers and numerics.
    "SELECT c, count(*), sum(b) FROM v WHERE c = ANY ('{ab,cd}'::bpchar[]) GROUP BY c",
    "SELECT t, count(*) FROM v WHERE t = ANY (ARRAY['k3', NULL, 'k7']) GROUP BY t",
    "SELECT count(*), sum(id) FROM v WHERE t <> ALL ('{k1,k2}') AND a = ANY ('{1,3,NULL}'::int[])",
    "SELECT a, count(*) FROM v WHERE x = ANY ('{1.0000,2.5,33.3333}'::numeric[]) OR b <> ALL ('{1000003,2000006}'::int8[]) GROUP BY a",
    "SELECT a, count(*), sum(x) FROM v WHERE a IN (1, 3, 5) AND id <> ALL (ARRAY[7, NULL]) GROUP BY a",
    // (Items of 8 bytes or fewer compared as words; a longer one in the list: as bytes.)
    "SELECT count(*), sum(id) FROM v WHERE substring(t from 2 for 3) IN ('1', '39', '2110', '') OR t = ANY ('{k39,u21100,abcdefgh}')",
    "SELECT t, count(*) FROM v WHERE t NOT IN ('k1', 'k12345678', 'u422') GROUP BY t",
    // LIKE over a text column (NULLs, NOT, _ and %), an escape ending the pattern (an error
    // at the first row with text left), a char(n) column cast to unbounded bpchar.
    "SELECT t, count(*) FROM v WHERE t LIKE 'k1%' GROUP BY t",
    "SELECT count(*), sum(id) FROM v WHERE t NOT LIKE '%3' AND t LIKE 'k_'",
    "SELECT count(*) FROM v WHERE t LIKE 'k1\\'",
    "SELECT c, count(*) FROM v WHERE c::bpchar IN ('ab', 'zz') GROUP BY c",
    // Dates against timestamps and dates (NULL and infinite dates among them).
    "SELECT ok, count(*), sum(a) FROM v WHERE d >= date '2024-02-01' AND d < date '2024-02-01' + interval '1' month GROUP BY ok",
    "SELECT count(*), sum(id) FROM v WHERE d < timestamp '2024-01-15 12:00' OR d > timestamp 'infinity' OR d >= 'infinity'::date",
    "SELECT a, count(*) FROM v WHERE d <> date '2024-01-05' AND d <= date '2024-12-31' GROUP BY a",
    "SELECT count(*) FROM v WHERE d > timestamp '-infinity' AND d IS NOT NULL",
];

#[test]
fn vector_batches_match_rows() {
    // (Past the heap model's limit: read in storage order, a fill at a time.)
    on_session_thread(vector_batches_match_rows_inner);
}

/// A key that repeats across batches. Compare a worker scan with short chunks and
/// a row-at-a-time scan. The float sum sees the addition order, and a group's extrema
/// can change even after many batches with losing strings, ties or NULLs.
#[test]
fn repeated_groups_keep_float_order_and_text_extrema() {
    on_session_thread(|| {
        use pg_engine::exec::parscan::{RUN_ROWS, started_here, with_chunks_per_worker, without_serial_inline};
        use std::sync::atomic::Ordering::Relaxed;
        pg_engine::exec::sizing::with_max_versions(100, || {
            let dir = tempfile::tempdir().unwrap();
            let engine = open(dir.path());
            let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
            s.query("CREATE TABLE a (g int, x float8, n numeric(9,2), t text)").unwrap();
            s.query(
                "INSERT INTO a SELECT i % 313, CASE (i / 313) % 4 WHEN 0 THEN 1e17 WHEN 2 THEN -1e17 ELSE 1 END, i / 13.0, \
                 CASE WHEN i % 313 = 0 OR i % 13 = 0 THEN NULL WHEN i % 3 = 0 THEN '' ELSE 'é' || (i * 197 % 101) END \
                 FROM generate_series(1, 32000) i",
            )
            .unwrap();
            s.query("ANALYZE a").unwrap();
            last_level_only(&s);
            let q = "SELECT g, count(*), sum(x), avg(n), min(t), max(t) FROM a GROUP BY g ORDER BY g";
            s.query("SET min_parallel_table_scan_size = 0; SET max_parallel_workers_per_gather = 2").unwrap();
            let (started, before) = (started_here(), RUN_ROWS.load(Relaxed));
            let got = out(&mut s, q);
            assert_eq!(got.len(), 313);
            assert!(started_here() > started && RUN_ROWS.load(Relaxed) > before);
            assert_eq!(got, with_chunks_per_worker(64, || out(&mut s, q)));
            s.query("SET max_parallel_workers_per_gather = 0").unwrap();
            assert_eq!(got, without_serial_inline(|| out(&mut s, q)));

            // Alternate two sets of keys sharing the same low bits.
            // Repeated and NULL keys send some batches through the
            // general path. Numeric lanes use selection positions while
            // floats, strings and counts use the original row numbers.
            s.query(
                "CREATE TABLE shifted AS SELECT CASE WHEN i BETWEEN 6000 AND 6500 THEN NULL \
                 WHEN i BETWEEN 7000 AND 7600 THEN i % 3 ELSE i % 521 - 260 + (i / 521 % 2) * 2048 END AS g, \
                 CASE WHEN i % 11 <> 0 THEN (i / 17.0)::numeric(12,3) END AS n, \
                 CASE WHEN i % 13 <> 0 THEN (i / 7.0)::float8 END AS x, i % 7 AS bucket, md5(i::text) AS t \
                 FROM generate_series(1,32000) i; ANALYZE shifted",
            ).unwrap();
            last_level_only(&s);
            let q = "SELECT g, count(*), count(n), avg(n), sum(x), min(t), max(t) FROM shifted \
                     WHERE bucket <> 0 GROUP BY g ORDER BY g";
            let expected = without_serial_inline(|| out(&mut s, q));
            assert_eq!(expected.len(), 1043);
            s.query("SET max_parallel_workers_per_gather = 2").unwrap();
            assert_eq!(with_chunks_per_worker(2, || out(&mut s, q)), expected, "shifted integer groups");
        });
    });
}

/// min / max over a text or varchar column goes through column batches (`partial::best_rows`
/// over the strings' bytes where they lie), and gives what the row path gives: columns of few
/// values and of many (a column block's two string layouts), NULLs, a column added with a
/// default after the rows were stored, beside sums and counts, grouped by a column, filtered.
/// A bpchar column's stays on the row path (its ties keep the first value) and agrees too.
/// The batches are asserted while every row lies in the last level: once a row of the table
/// was updated or deleted a min / max scan (an integer's as well) took no batch at all in
/// this setup, before this change as after (`count` and `sum` still did); the statements
/// after the UPDATE and DELETE below are compared for their results alone.
#[test]
fn text_min_max_in_batches() {
    on_session_thread(|| pg_engine::exec::sizing::with_max_versions(10_000, text_min_max_in_batches_body));
}

fn text_min_max_in_batches_body() {
    use pg_engine::exec::parscan::{RUN_ROWS, without_vectors};
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE m (id int, g int, few text, many varchar(20), nul text, c char(4), n int)").unwrap();
    for part in 0..4 {
        s.query(&format!(
            "INSERT INTO m SELECT i, i % 5, (ARRAY['apple', 'Banana', 'cherry', 'Zed', 'a', ''])[1 + i % 6], 'v' || (i * 7919 % 9973), \
             CASE WHEN i % 3 = 0 THEN NULL ELSE 'n' || (i % 50) END, CASE i % 3 WHEN 0 THEN 'ab' WHEN 1 THEN 'ab  ' ELSE 'zz' END, i % 1000 \
             FROM generate_series({}, {}) i",
            part * 10_000 + 1,
            (part + 1) * 10_000
        ))
        .unwrap();
    }
    last_level_only(&s);
    s.query("ALTER TABLE m ADD COLUMN late text DEFAULT 'ldef'").unwrap();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    // (Every row in the last level: whole batches. Not over `late`, added since: a batch has
    // no column of it, and its rows go one by one.)
    for q in ["SELECT max(few), min(few) FROM m", "SELECT max(many), min(many), max(nul), min(nul) FROM m", "SELECT sum(n), count(nul), max(few) FROM m"] {
        let before = RUN_ROWS.load(std::sync::atomic::Ordering::Relaxed);
        let batched = out(&mut s, q);
        assert!(RUN_ROWS.load(std::sync::atomic::Ordering::Relaxed) > before, "{q}: aggregated a batch at a time");
        assert_eq!(batched, without_vectors(|| out(&mut s, q)), "{q}");
    }
    let q = "SELECT max(late), min(late), max(few) FROM m";
    assert_eq!(out(&mut s, q), without_vectors(|| out(&mut s, q)), "{q}");
    s.query("INSERT INTO m SELECT i, i % 5, 'new', 'w' || i, NULL, 'q', i % 1000, 'l' || (i % 7) FROM generate_series(40001, 45000) i").unwrap();
    s.query("UPDATE m SET few = 'zzz' || id, late = NULL WHERE id % 4001 = 0").unwrap();
    s.query("DELETE FROM m WHERE id % 997 = 0").unwrap();
    const QUERIES: &[&str] = &[
        "SELECT max(few), min(few) FROM m",
        "SELECT max(many), min(many), max(nul), min(nul), max(late), min(late) FROM m",
        "SELECT sum(n), count(nul), max(few), count(*) FROM m",
        "SELECT g, max(few), min(many), max(nul), min(late), count(*) FROM m GROUP BY g ORDER BY g",
        "SELECT max(few), min(many), count(*) FROM m WHERE n < 100",
        "SELECT max(nul), min(nul), count(*) FROM m WHERE id % 3 = 0",
        "SELECT max(few), min(late) FROM m WHERE id < 0",
        "SELECT g, n % 2, max(many), min(few) FROM m WHERE n > 500 GROUP BY g, n % 2 ORDER BY 1, 2",
        "SELECT max(c), min(c), octet_length(max(c)) FROM m",
        "SELECT g, max(c), min(c), max(few) FROM m GROUP BY g ORDER BY g",
    ];
    let run = |s: &mut Session| QUERIES.iter().map(|q| out(s, q)).collect::<Vec<_>>();
    let rows = without_vectors(|| run(&mut s));
    let batched = run(&mut s);
    for ((q, a), b) in QUERIES.iter().zip(&rows).zip(&batched) {
        assert_eq!(a, b, "{q}");
    }
    let serial = pg_engine::exec::parscan::without_serial_inline(|| run(&mut s));
    for ((q, a), b) in QUERIES.iter().zip(&serial).zip(&batched) {
        assert_eq!(a, b, "{q}: serial");
    }
    // (And what they are: the strings' bytes' order.)
    assert_eq!(batched[0], out(&mut s, "SELECT (SELECT few FROM m ORDER BY few COLLATE \"C\" DESC LIMIT 1), (SELECT few FROM m ORDER BY few COLLATE \"C\" LIMIT 1)"));
}

/// A serial scan of a table past the model's size, rows of it updated and deleted since (its
/// rows no longer in key order: `sizing::EstOrder::Placed`), keeps its parts for a min / max
/// with no groups over a type whose equal values are identical (`AggNode::parts_unordered`),
/// as for a count: whole batches. A float's or a numeric's min / max, which shows which of two equal values
/// came later, is still read in the heap's order (a row at a time, or in batches with the
/// rows out of place put in their places, `ScanNode::est_displaced`). Each gives what the
/// serial path gives.
#[test]
fn min_max_keeps_its_parts_after_updates() {
    on_session_thread(|| pg_engine::exec::sizing::with_max_versions(10_000, min_max_after_updates_body));
}

fn min_max_after_updates_body() {
    use pg_engine::exec::parscan::{RUN_ROWS, without_vectors};
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE u (id int, n int, big int8, d date, ts timestamp, ok bool, t text, v varchar(12), f float8, x numeric, c bpchar)").unwrap();
    s.query(
        "INSERT INTO u SELECT i, i % 1000, i::int8 * 1000003, date '2024-01-01' + i % 400, timestamp '2024-01-01' + (i % 5000) * interval '1 minute', \
         i % 3 = 0, 'k' || (i * 7919 % 9973), 'v' || (i % 50), CASE WHEN i % 500 = 0 THEN float8 '-0' WHEN i % 499 = 0 THEN float8 '0' ELSE i / 7.0 END, \
         CASE i % 4 WHEN 0 THEN 1.0 WHEN 1 THEN 1.00 ELSE (i % 90)::numeric END, CASE i % 3 WHEN 0 THEN 'ab' WHEN 1 THEN 'ab  ' ELSE 'zz' END \
         FROM generate_series(1, 30000) i",
    )
    .unwrap();
    last_level_only(&s);
    s.query("UPDATE u SET n = n + 5000, t = 'zzz' || id WHERE id % 3001 = 0").unwrap();
    // (The last of the equal floats and numerics by the heap's order is an updated row's, an
    // odd one's 0 and 1.000; by the keys' it is row 30,000's -0 and 1.0. And the first of the
    // bpchars equal to 'ab' is row 3's once row 1 has moved.)
    s.query("UPDATE u SET f = CASE WHEN id % 2 = 0 THEN float8 '-0' ELSE float8 '0' END, x = 1.000 WHERE id % 2003 = 0 AND id < 28000").unwrap();
    s.query("UPDATE u SET n = n WHERE id = 1").unwrap();
    s.query("DELETE FROM u WHERE id % 997 = 0").unwrap();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    // (Identical-equal types: whole batches still.)
    for q in [
        "SELECT max(n), min(n) FROM u",
        "SELECT max(t), min(t), max(v), min(v) FROM u",
        "SELECT max(d), min(d), max(big), min(big) FROM u",
        "SELECT sum(n), count(t), max(t), min(n) FROM u",
        "SELECT max(n), min(t), count(*) FROM u WHERE n < 100",
    ] {
        let before = RUN_ROWS.load(std::sync::atomic::Ordering::Relaxed);
        let batched = out(&mut s, q);
        assert!(RUN_ROWS.load(std::sync::atomic::Ordering::Relaxed) > before, "{q}: aggregated a batch at a time");
        assert_eq!(batched, without_vectors(|| out(&mut s, q)), "{q}");
        assert_eq!(batched, pg_engine::exec::parscan::without_serial_inline(|| out(&mut s, q)), "{q}: serial");
    }
    // (A timestamp's and a boolean's too, though no batch kernel takes them: in parts by the
    // row path. And equal values that differ: in the heap's order, as before; with an
    // identical-equal one beside it too, one such aggregate keeps the whole scan ordered.)
    for q in [
        "SELECT max(ts), min(ts), max(d), bool_and(ok), min(ok::int) FROM u",
        "SELECT max(f), min(f) FROM u WHERE f BETWEEN -1 AND 1",
        "SELECT min(x), max(x) FROM u WHERE x <= 1",
        "SELECT max(c), min(c), octet_length(max(c)), octet_length(min(c)) FROM u",
        "SELECT max(n), min(f) FROM u WHERE f BETWEEN -1 AND 1",
        "SELECT ok, max(n), min(t), max(d) FROM u GROUP BY ok ORDER BY ok",
        "SELECT v, max(n), min(t) FROM u GROUP BY v ORDER BY v",
    ] {
        let a = out(&mut s, q);
        assert_eq!(a, without_vectors(|| out(&mut s, q)), "{q}");
        assert_eq!(a, pg_engine::exec::parscan::without_serial_inline(|| out(&mut s, q)), "{q}: serial");
    }
    // (With groups a min / max is not exact whatever the rows' order, even under a plan that
    // groups sorted in memory, where a count's parts may come in any order: such a plan is
    // one of many groups, where unordered parts cost more than the rows and a worker held
    // `HELD_GROUPS` groups. Its rows are read in the heap's order: in batches all the same
    // where the groups are few beside the rows, the rows out of place listed and put in
    // their places (`ScanNode::est_displaced`), which a count's scan has no need of.)
    use pg_engine::exec::scan::EST_DISPLACED_SCANS;
    s.query("SET enable_hashagg = off").unwrap();
    s.query("SET work_mem = '64MB'").unwrap();
    let q = "SELECT n, count(*), sum(id) FROM u GROUP BY n ORDER BY n";
    let (before, listed) = (RUN_ROWS.load(std::sync::atomic::Ordering::Relaxed), EST_DISPLACED_SCANS.load(std::sync::atomic::Ordering::Relaxed));
    let counted = out(&mut s, q);
    assert!(RUN_ROWS.load(std::sync::atomic::Ordering::Relaxed) > before, "{q}: aggregated a batch at a time");
    assert_eq!(EST_DISPLACED_SCANS.load(std::sync::atomic::Ordering::Relaxed), listed, "{q}: in any order, nothing listed");
    assert_eq!(counted, without_vectors(|| out(&mut s, q)), "{q}");
    let q = "SELECT n, max(id), min(d) FROM u GROUP BY n ORDER BY n";
    let listed = EST_DISPLACED_SCANS.load(std::sync::atomic::Ordering::Relaxed);
    let rows = out(&mut s, q);
    assert!(EST_DISPLACED_SCANS.load(std::sync::atomic::Ordering::Relaxed) > listed, "{q}: in the heap's order, its rows out of place listed");
    assert_eq!(rows, without_vectors(|| out(&mut s, q)), "{q}");
    assert_eq!(rows, pg_engine::exec::parscan::without_serial_inline(|| out(&mut s, q)), "{q}: serial");
    s.query("RESET enable_hashagg").unwrap();
    s.query("RESET work_mem").unwrap();
    // (No UPDATE at all: rows of two widths loaded by four INSERTs, later ones put in earlier
    // pages' free space, are out of key order too.)
    s.query("CREATE TABLE w (id int, n int, t text, pad text)").unwrap();
    for part in 0..4 {
        s.query(&format!(
            "INSERT INTO w SELECT i, i % 1000, 'k' || (i * 7919 % 9973), (ARRAY['zz', 'zz ', 'ab', 'ab  '])[1 + (i - 1) % 4] FROM generate_series({}, {}) i",
            part * 10_000 + 1,
            (part + 1) * 10_000
        ))
        .unwrap();
    }
    last_level_only(&s);
    for q in ["SELECT max(n), min(n) FROM w", "SELECT max(t), min(t), count(*) FROM w", "SELECT max(pad), min(pad), sum(n) FROM w"] {
        let before = RUN_ROWS.load(std::sync::atomic::Ordering::Relaxed);
        let batched = out(&mut s, q);
        assert!(RUN_ROWS.load(std::sync::atomic::Ordering::Relaxed) > before, "{q}: aggregated a batch at a time");
        assert_eq!(batched, without_vectors(|| out(&mut s, q)), "{q}");
    }
}

/// A grouping PostgreSQL runs sorted (a GroupAggregate over a Sort) with a min / max over a
/// string in its bytes' order isn't pre-sorted whole: equal strings are the same bytes, so
/// the rows' order can't be seen (`agg::order_insensitive`), and the scan below aggregates
/// in parts as it does for a count. A bpchar's, whose equal values differ, and a string's
/// under a collation that doesn't sort by bytes keep the sort.
#[test]
fn a_sorted_grouping_takes_a_string_min_max_in_parts() {
    on_session_thread(|| pg_engine::exec::sizing::with_max_versions(10_000, sorted_string_min_max_body));
}

fn sorted_string_min_max_body() {
    use pg_engine::exec::parscan::{RUN_ROWS, without_serial_inline, without_vectors};
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE g (id int, k int, t text, v varchar(12), b bytea, c bpchar, u text COLLATE \"en-x-icu\")").unwrap();
    s.query(
        "INSERT INTO g SELECT i, i % 3000, 'k' || (i * 7919 % 9973), 'v' || (i % 50), convert_to('b' || (i % 97), 'UTF8'), \
         CASE (i / 3000) % 3 WHEN 0 THEN 'ab  ' WHEN 1 THEN 'ab' ELSE 'zz' END, (ARRAY['apple', 'Banana', 'cherry', 'Zed'])[1 + (i / 3000) % 4] \
         FROM generate_series(1, 30000) i",
    )
    .unwrap();
    last_level_only(&s);
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    s.query("SET enable_hashagg = off").unwrap();
    s.query("SET work_mem = '64MB'").unwrap();
    // (Byte-ordered strings: in parts, the groups in the keys' order.)
    for q in [
        "SELECT k, min(t), max(t) FROM g GROUP BY k",
        "SELECT k, max(v), min(v), count(*) FROM g GROUP BY k",
        "SELECT k, min(t), sum(id) FROM g WHERE id <= 27000 GROUP BY k",
        // (An ICU column compared by its bytes, said so: COLLATE "C".)
        "SELECT k, min(u COLLATE \"C\"), max(u COLLATE \"C\") FROM g GROUP BY k",
    ] {
        let before = RUN_ROWS.load(Relaxed);
        let rows = out(&mut s, q);
        assert!(RUN_ROWS.load(Relaxed) > before, "{q}: aggregated a batch at a time");
        assert_eq!(rows.len(), 3000, "{q}");
        if q.contains("COLLATE") {
            assert_eq!(rows[0], "[Int4(0), Text(\"Banana\"), Text(\"cherry\")]", "{q}: by bytes");
        }
        assert_eq!(rows, without_vectors(|| out(&mut s, q)), "{q}");
        assert_eq!(rows, without_serial_inline(|| out(&mut s, q)), "{q}: serial");
    }
    // (A bytea's too is not sorted first; no batch kernel takes its min / max, so its parts
    // are the row path's and the counter doesn't show them: by its results.)
    // (And a filter no kernel takes: its rows go one by one.)
    for q in [
        "SELECT k, min(b), max(b) FROM g GROUP BY k",
        "SELECT k, max(b), min(t), count(*) FROM g GROUP BY k",
        "SELECT k, min(t), sum(id) FROM g WHERE id % 7 <> 0 GROUP BY k",
    ] {
        let rows = out(&mut s, q);
        assert_eq!(rows.len(), 3000, "{q}");
        assert_eq!(rows, without_vectors(|| out(&mut s, q)), "{q}");
        assert_eq!(rows, without_serial_inline(|| out(&mut s, q)), "{q}: serial");
    }
    // (Equal values that differ, and an order that isn't the bytes': sorted first, no batch.
    // The counter is every test's and others can only add to it: one quiet run in fifty.)
    for q in [
        "SELECT k, min(c), octet_length(min(c)), max(c) FROM g GROUP BY k",
        "SELECT k, min(u), max(u) FROM g GROUP BY k",
        "SELECT k, min(t), min(c) FROM g GROUP BY k",
        // (Each min / max by its own call's order: one of them the column's ICU order.)
        "SELECT k, min(u), max(u COLLATE \"C\") FROM g GROUP BY k",
    ] {
        let rows = out(&mut s, q);
        if q.contains("COLLATE") {
            assert_eq!(rows[0], "[Int4(0), Text(\"apple\"), Text(\"cherry\")]", "{q}: ICU's min, the bytes' max");
        }
        let quiet = (0..50).any(|_| {
            let before = RUN_ROWS.load(Relaxed);
            assert_eq!(out(&mut s, q), rows, "{q}");
            RUN_ROWS.load(Relaxed) == before
        });
        assert!(quiet, "{q}: sorted first, a row at a time");
        assert_eq!(rows, without_serial_inline(|| out(&mut s, q)), "{q}: serial");
    }
}

/// A serial aggregation that sees its rows' order (a HashAggregate's groups come out as they
/// were met, a float sum adds as they come) over a table past the model's size whose rows
/// UPDATEs put out of key order (`sizing::EstOrder::Placed`): the scan keeps its parts, the
/// chunks read as stored with the rows out of place moved to their places
/// (`ScanNode::est_displaced`), and gives what the serial path gives, row for row. With one
/// row in ten out of place the serial path keeps them.
#[test]
fn an_ordered_aggregation_keeps_its_parts_after_updates() {
    on_session_thread(|| pg_engine::exec::sizing::with_max_versions(10_000, ordered_after_updates_body));
}

fn ordered_after_updates_body() {
    use pg_engine::exec::parscan::{DISPLACED_ROWS, RUN_ROWS, without_serial_inline};
    use pg_engine::exec::scan::{EST_DISPLACED_SCANS, EST_RANKS_HANDED, HEAP_ORDER_HELD, HEAP_ORDER_STREAMED};
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    // (Groups met early and again late, the hash table's order of two that collide depending
    // on which came first: 1,000 by `n`, and 9,000 by `k`, too many beside the rows for the
    // parts. Floats whose sum depends on their order.)
    s.query("CREATE TABLE u (id int, k int, n int, f float8, t text)").unwrap();
    s.query(
        "INSERT INTO u SELECT i, CASE WHEN i <= 9000 THEN i * 7 % 9000 ELSE i % 9000 END, i % 1000, \
         CASE WHEN i % 3 = 0 THEN 0.1 * i ELSE 1e-3 / i END, 'k' || (i * 7919 % 9973) FROM generate_series(1, 36000) i",
    )
    .unwrap();
    last_level_only(&s);
    // (New versions at the heap's end: early rows of their groups come last now, and a
    // float of another magnitude is added after the rest.)
    s.query("UPDATE u SET n = n + 5000, f = 1e17 WHERE id % 1201 = 5").unwrap();
    s.query("UPDATE u SET n = n + 1 WHERE id BETWEEN 2 AND 40").unwrap();
    s.query("DELETE FROM u WHERE id % 997 = 0").unwrap();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let ordered = [
        "SELECT n, count(*), sum(id) FROM u GROUP BY n",
        "SELECT n, max(id), min(t) FROM u GROUP BY n",
        "SELECT n, count(*), sum(f) FROM u GROUP BY n",
        "SELECT sum(f), avg(f), count(*) FROM u",
        "SELECT sum(f) FROM u WHERE n < 500",
        "SELECT max(f), min(f), sum(n) FROM u",
    ];
    let (listed, put) = (EST_DISPLACED_SCANS.load(Relaxed), DISPLACED_ROWS.load(Relaxed));
    for q in ordered {
        let before = RUN_ROWS.load(Relaxed);
        let parts = out(&mut s, q);
        assert!(RUN_ROWS.load(Relaxed) > before, "{q}: aggregated a batch at a time");
        assert_eq!(parts, without_serial_inline(|| out(&mut s, q)), "{q}: the serial path's rows, in its order");
    }
    assert!(EST_DISPLACED_SCANS.load(Relaxed) >= listed + ordered.len() as u64, "each scan listed its displaced rows");
    assert!(DISPLACED_ROWS.load(Relaxed) > put, "and put them in their places");
    // (A grouping the batches don't take, by a computed key: the serial path's rows, as
    // before; nothing listed.)
    let listed = EST_DISPLACED_SCANS.load(Relaxed);
    let q = "SELECT n % 7, max(f), count(*), sum(f) FROM u GROUP BY 1";
    assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}");
    assert_eq!(EST_DISPLACED_SCANS.load(Relaxed), listed, "{q}: not in batches, not listed");
    // (Nor a grouping of many groups beside its rows, 9,000 here: a part would hold about a
    // group a row. Seen in the rows read, the table never analyzed (200 groups by the
    // planner's default) and once it is; the ranks made are handed over.)
    let handed = EST_RANKS_HANDED.load(Relaxed);
    for q in ["SELECT k, sum(f) FROM u GROUP BY k", "SELECT k, count(*), max(n) FROM u GROUP BY k"] {
        assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}");
        assert_eq!(EST_DISPLACED_SCANS.load(Relaxed), listed, "{q}: many groups, not listed");
    }
    assert!(EST_RANKS_HANDED.load(Relaxed) >= handed + 2, "their ranks handed over");
    s.query("ANALYZE u").unwrap();
    let q = "SELECT k, sum(f) FROM u GROUP BY k";
    assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}");
    assert_eq!(EST_DISPLACED_SCANS.load(Relaxed), listed, "{q}: analyzed, not listed");
    // (With workers on nothing is listed: the workers read chunks as stored, as before, a
    // table under min_parallel_table_scan_size too. What doesn't depend on the rows' order
    // is the serial path's.)
    s.query("RESET max_parallel_workers_per_gather").unwrap();
    let listed = EST_DISPLACED_SCANS.load(Relaxed);
    for q in ordered {
        out(&mut s, q);
    }
    assert_eq!(EST_DISPLACED_SCANS.load(Relaxed), listed, "workers on: chunks as stored");
    let q = "SELECT count(*), sum(n), max(n), min(t) FROM u";
    assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}: workers on");
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    // (More rows in, more out of place, and the transaction's own.)
    s.query("INSERT INTO u SELECT i, i % 9000, i % 1000, 0.5, 'new' FROM generate_series(36001, 37000) i").unwrap();
    s.query("BEGIN").unwrap();
    s.query("UPDATE u SET f = -1e17, n = 7 WHERE id % 2003 = 11").unwrap();
    for q in ordered {
        assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}: with its own updates");
    }
    s.query("COMMIT").unwrap();
    // (Run again for each row of an outer query, the scan started anew each time.)
    let q = "SELECT x, (SELECT sum(f) FROM u WHERE n < x), (SELECT count(*) FROM (SELECT k FROM u WHERE n < x GROUP BY k) g) FROM (VALUES (300), (700), (5200)) o(x)";
    assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}: rescanned");
    // (One row in ten out of place: read by the serial path as before, the same rows; its
    // heap-order stream takes the ranks the listing pass made, and makes none again.)
    s.query("UPDATE u SET n = n + 1 WHERE id % 10 = 3").unwrap();
    let (listed, handed) = (EST_DISPLACED_SCANS.load(Relaxed), EST_RANKS_HANDED.load(Relaxed));
    let (streamed, held) = (HEAP_ORDER_STREAMED.load(Relaxed), HEAP_ORDER_HELD.load(Relaxed));
    for q in ordered {
        assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}: many rows out of place");
    }
    assert_eq!(EST_DISPLACED_SCANS.load(Relaxed), listed, "too many to list: the serial path");
    assert!(EST_RANKS_HANDED.load(Relaxed) >= handed + ordered.len() as u64, "each scan handed its ranks over");
    // (The stream holds the rows out of place by those ranks, about one in ten of 37,000:
    // ranks made again after the ones handed over would have it hold every row and more.)
    let per_scan = (HEAP_ORDER_HELD.load(Relaxed) - held) / (HEAP_ORDER_STREAMED.load(Relaxed) - streamed).max(1);
    assert!(per_scan < 12_000, "the stream held {per_scan} rows a scan");
    assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}: rescanned, many rows out of place");
    // The new rows take known slots freed by VACUUM. PostgreSQL 18.6
    // reads them before the surviving rows, starting on page zero.
    s.query("DELETE FROM u WHERE id % 5 = 1").unwrap();
    s.query("VACUUM u").unwrap();
    s.query("INSERT INTO u SELECT i, i % 9000, i % 1000, 0.25, 'late' FROM generate_series(40001, 42000) i").unwrap();
    assert_eq!(out(&mut s, "SELECT id, ctid FROM u LIMIT 3"), [
        "[Int4(40001), Tid(0, 1)]", "[Int4(40002), Tid(0, 3)]", "[Int4(40003), Tid(0, 4)]",
    ]);
    assert_eq!(out(&mut s, "SELECT count(*), count(DISTINCT ctid) FROM u"), ["[Int8(31571), Int8(31571)]"]);
    assert_eq!(out(&mut s, "SELECT id FROM u"), out(&mut s, "SELECT id FROM u ORDER BY ctid"), "scan in slot order");
    let (listed, handed) = (EST_DISPLACED_SCANS.load(Relaxed), EST_RANKS_HANDED.load(Relaxed));
    for q in ordered {
        assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}: after a VACUUM");
    }
    assert_eq!(EST_DISPLACED_SCANS.load(Relaxed), listed, "too many reused slots to list");
    assert!(EST_RANKS_HANDED.load(Relaxed) >= handed + ordered.len() as u64, "each scan handed its ranks over after VACUUM");
    // (Few keys among a table's first rows and many after: the keys are counted again
    // further on, and the float sum left to the serial path with the ranks made.)
    s.query("CREATE TABLE adv (id int, k int, f float8, g int)").unwrap();
    s.query("INSERT INTO adv SELECT i, CASE WHEN i <= 60000 THEN i % 10 ELSE i END, CASE WHEN i % 3 = 0 THEN 0.1 * i ELSE 1e-3 / i END, i % 10 FROM generate_series(1, 80000) i").unwrap();
    last_level_only(&s);
    s.query("UPDATE adv SET f = 1e17 WHERE id % 9001 = 5").unwrap();
    let (listed, handed) = (EST_DISPLACED_SCANS.load(Relaxed), EST_RANKS_HANDED.load(Relaxed));
    let q = "SELECT k, sum(f) FROM adv GROUP BY k";
    assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}");
    assert_eq!(EST_DISPLACED_SCANS.load(Relaxed), listed, "{q}: many keys further on, not listed");
    assert!(EST_RANKS_HANDED.load(Relaxed) > handed, "{q}: its ranks handed over");
    let q = "SELECT g, count(*), sum(f) FROM adv GROUP BY g";
    assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}");
    assert!(EST_DISPLACED_SCANS.load(Relaxed) > listed, "{q}: few keys throughout, listed");
    // (One row in 80 out of place, just under the one in 64 the pass lists at most, over
    // ten of its batches: each is one descent in the ranks, counted once however many
    // batches the ranks come in.)
    s.query("CREATE TABLE den (id int, g int, f float8)").unwrap();
    s.query("INSERT INTO den SELECT i, i % 10, CASE WHEN i % 3 = 0 THEN 0.1 * i ELSE 1e-3 / i END FROM generate_series(1, 40000) i").unwrap();
    last_level_only(&s);
    s.query("UPDATE den SET f = 1e17 WHERE id % 80 = 7").unwrap();
    let listed = EST_DISPLACED_SCANS.load(Relaxed);
    let q = "SELECT g, count(*), sum(f) FROM den GROUP BY g";
    assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}");
    assert!(EST_DISPLACED_SCANS.load(Relaxed) > listed, "{q}: one row in 80 out of place, listed");

    // Reopen above the saved estimate's limit but below u's live row
    // count. Only the page count is known, so scans use storage order.
    drop(s);
    engine.shutdown();
    pg_engine::exec::sizing::with_max_versions(20_000, || {
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("SET max_parallel_workers_per_gather = 0").unwrap();
        assert_eq!(out(&mut s, "SELECT id FROM u LIMIT 3"), ["[Int4(2)]", "[Int4(3)]", "[Int4(4)]"]);
        let (listed, handed) = (EST_DISPLACED_SCANS.load(Relaxed), EST_RANKS_HANDED.load(Relaxed));
        for q in ordered {
            assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}: unplaced rows");
        }
        assert_eq!((EST_DISPLACED_SCANS.load(Relaxed), EST_RANKS_HANDED.load(Relaxed)), (listed, handed), "unplaced rows: as stored");
    });
}

/// A sequential scan with no filter makes the rows the projection above it reads
/// (`ScanNode::project_columns`, counted by `SEQ_PROJECTED`) where they are read a row at a
/// time: to the client, under a LIMIT or an OFFSET, by a cursor. They are the rows the same
/// statement gives when the scan makes its whole rows (a filter every row passes keeps it to
/// those), in the same order: with columns added and dropped since a row was written, values
/// out of line, a heap whose rows aren't all where their keys are. A reader of every row (a
/// Sort) still has the scan's chunks give it the columns; a scan with a filter, a lock, a
/// system column or under EXPLAIN ANALYZE makes whole rows as before.
#[test]
fn a_sequential_scan_makes_its_projections_rows() {
    on_session_thread(seq_projected_body);
}

fn seq_projected_body() {
    use pg_engine::exec::scan::SEQ_PROJECTED;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    s.query("CREATE TABLE sp (id int, k int, t text, f float8, n numeric)").unwrap();
    // (Loaded by several statements, flushed between two: with storage format 5,
    // ROLL_COLBLOCKS, rows of column blocks and of row blocks both.)
    for part in 0..4 {
        s.query(&format!(
            "INSERT INTO sp SELECT i, CASE WHEN i % 11 = 0 THEN NULL ELSE i % 40 END, 'v' || i, i / 4.0, (i % 7) + 0.25 FROM generate_series({}, {}) i",
            1 + part * 5000,
            (part + 1) * 5000
        ))
        .unwrap();
        if part == 1 {
            last_level_only(&s);
        }
    }
    s.state.db.store.flush_memtables().unwrap();
    // `q` run, the scans that made their projection's rows for it counted; and the same
    // statement over whole rows: `whole` is `q` with a filter every row passes on its scan.
    fn check(s: &mut Session, q: &str, whole: &str, taken: u64) {
        let before = SEQ_PROJECTED.load(Relaxed);
        let got = out(s, q);
        assert_eq!(SEQ_PROJECTED.load(Relaxed) - before, taken, "{q}: scans that made the projection's rows");
        let before = SEQ_PROJECTED.load(Relaxed);
        assert_eq!(got, out(s, whole), "{q}");
        assert_eq!(SEQ_PROJECTED.load(Relaxed), before, "{whole}: a filtered scan makes whole rows");
        assert!(!got.is_empty() && !got[0].starts_with("ERROR"), "{q}: {:?}", got.first());
    }
    for (cols, rest) in [
        ("k", ""),
        ("id, k", ""),
        ("t", ""),
        ("f, n", ""),
        ("id, t, n", ""),
        // (Expressions over the columns read: the scan's rows are of those columns.)
        ("k + 1", ""),
        ("n * 2, id", ""),
        ("k", " OFFSET 19990"),
        ("id, k", " LIMIT 7 OFFSET 12000"),
        ("t, n", " LIMIT 3"),
        // (In another order than the table's, of fewer columns than its rows: the scan's rows
        // of those two, the projection ordering them.)
        ("k, id", " OFFSET 19995"),
    ] {
        check(&mut s, &format!("SELECT {cols} FROM sp{rest}"), &format!("SELECT {cols} FROM sp WHERE id > 0{rest}"), 1);
    }
    // (Whole rows: not this path.)
    check(&mut s, "SELECT * FROM sp OFFSET 19995", "SELECT * FROM sp WHERE id > 0 OFFSET 19995", 0);
    // (A reader of every row: the Sort's projection asks the scan's chunks, not rows one
    // at a time. And scans that check or lock their rows, or give more than their columns.)
    let before = SEQ_PROJECTED.load(Relaxed);
    for q in [
        "SELECT k FROM sp ORDER BY k OFFSET 19990",
        "SELECT id, k FROM sp ORDER BY k, id OFFSET 19990",
        // (An expression over one column, sorted by it: the projection's other way to ask.)
        "SELECT k + 1 FROM sp ORDER BY 1 OFFSET 19990",
        "SELECT k FROM sp WHERE k >= 0 OFFSET 18000",
        "SELECT ctid, k FROM sp OFFSET 19995",
        "SELECT k FROM sp OFFSET 19995 FOR UPDATE",
    ] {
        let got = out(&mut s, q);
        assert!(!got.is_empty() && !got[0].starts_with("ERROR"), "{q}: {:?}", got.first());
    }
    assert!(!out(&mut s, "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT k FROM sp")[0].starts_with("ERROR"));
    assert_eq!(SEQ_PROJECTED.load(Relaxed), before, "scans that make whole rows");
    // (`next` makes such a scan's rows itself, `ScanNode::plain_rows`: whole rows and system
    // columns too, the same as `emit` makes them for the scan a filter keeps to it. A filter
    // that turns rows away is still applied, and a locking scan still locks: another
    // session's NOWAIT finds the row taken.)
    for (cols, rest) in [("*", " OFFSET 19990"), ("ctid, k", " OFFSET 19990"), ("xmin = xmin, tableoid::regclass, t", " LIMIT 5 OFFSET 7000")] {
        check(&mut s, &format!("SELECT {cols} FROM sp{rest}"), &format!("SELECT {cols} FROM sp WHERE id > 0{rest}"), 0);
    }
    assert_eq!(out(&mut s, "SELECT id FROM sp WHERE id % 4000 = 7"), ["[Int4(7)]", "[Int4(4007)]", "[Int4(8007)]", "[Int4(12007)]", "[Int4(16007)]"]);
    let mut other = engine.connect(2, "postgres", "postgres", "t").unwrap();
    s.query("BEGIN").unwrap();
    assert_eq!(out(&mut s, "SELECT id FROM sp LIMIT 3 FOR UPDATE").len(), 3);
    let taken = out(&mut other, "SELECT id FROM sp WHERE id = 2 FOR UPDATE NOWAIT");
    assert!(taken[0].starts_with("ERROR: could not obtain lock on row"), "a locking scan's rows are locked: {taken:?}");
    s.query("COMMIT").unwrap();
    assert_eq!(out(&mut other, "SELECT id FROM sp WHERE id = 2 FOR UPDATE NOWAIT"), ["[Int4(2)]"]);
    // (An OFFSET's skipped rows are passed over unmade by such a scan, `ScanNode::skip_rows`,
    // counted by `SEQ_SKIPPED`: the rows after them are the ones the scan that makes every
    // row gives. Not a filtered scan's, nor rows an expression is evaluated over: those are
    // made, as PostgreSQL makes them (a division by zero in a skipped row is raised).)
    use pg_engine::exec::scan::SEQ_SKIPPED;
    for (q, unmade) in [
        ("SELECT * FROM sp OFFSET 19990", 19989),
        // (A LIMIT with the OFFSET is the scan's own bound too, `ScanPlan::limit`.)
        ("SELECT id, k FROM sp LIMIT 4 OFFSET 12345", 12344),
        // (A system column is a value the projection makes: its rows are made.)
        ("SELECT ctid, t FROM sp OFFSET 19996", 0),
        ("SELECT k FROM sp OFFSET 30000", 19999),
        ("SELECT k + 1 FROM sp OFFSET 19990", 0),
        ("SELECT * FROM sp WHERE id > 0 OFFSET 19990", 0),
    ] {
        let before = SEQ_SKIPPED.load(Relaxed);
        let got = out(&mut s, q);
        assert_eq!(SEQ_SKIPPED.load(Relaxed) - before, unmade, "{q}: rows passed over unmade");
        let made = match q.contains("WHERE") {
            true => q.replace("WHERE id > 0", "WHERE id > -1"),
            false => q.replace(" FROM sp", " FROM sp WHERE id > 0"),
        };
        assert_eq!(got, out(&mut s, &made), "{q}");
    }
    assert!(out(&mut s, "SELECT 1 / (id - 5) FROM sp OFFSET 100")[0].starts_with("ERROR: division by zero"));
    // (An OFFSET over a Sort: the sort's rows passed over in what it holds, `SortNode::skip_rows`,
    // counted by `SORT_SKIPPED`; the rows after them are the sorted rows' tail, in memory and
    // through runs.)
    use pg_engine::exec::nodes::SORT_SKIPPED;
    for mem in ["64kB", "1GB"] {
        s.query(&format!("SET work_mem = '{mem}'")).unwrap();
        for (q, off, counted) in [
            ("SELECT * FROM sp ORDER BY id DESC", 19990, true),
            ("SELECT k, id FROM sp ORDER BY k, id", 15000, true),
            ("SELECT id, t FROM sp ORDER BY k NULLS FIRST, id", 19000, true),
            ("SELECT t FROM sp ORDER BY id", 19995, false),
            ("SELECT id FROM sp ORDER BY id", 25000, false),
        ] {
            let all = out(&mut s, q);
            let before = SORT_SKIPPED.load(Relaxed);
            let got = out(&mut s, &format!("{q} OFFSET {off}"));
            if counted {
                assert_eq!(SORT_SKIPPED.load(Relaxed) - before, off - 1, "{q} OFFSET {off} at {mem}: rows passed over in the sort");
            }
            assert_eq!(got, all[(off as usize).min(all.len())..], "{q} OFFSET {off} at {mem}");
        }
    }
    s.query("RESET work_mem").unwrap();
    // (Under EXPLAIN ANALYZE the scan returns the skipped rows, each counted: none passed
    // over unmade. And a locking statement's OFFSET: the rows it skips are locked with the
    // ones it gives, as PostgreSQL's LockRows under its Limit locks them; the rows it never
    // reached are not.)
    let before = SEQ_SKIPPED.load(Relaxed);
    let plan = out(&mut s, "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT * FROM sp LIMIT 5 OFFSET 100");
    assert!(plan.iter().any(|l| l.contains("Seq Scan on sp (actual rows=105.00 loops=1)")), "{plan:?}");
    assert_eq!(SEQ_SKIPPED.load(Relaxed), before, "EXPLAIN ANALYZE counts the skipped rows one at a time");
    let mut locker = engine.connect(3, "postgres", "postgres", "t").unwrap();
    s.query("BEGIN").unwrap();
    assert_eq!(out(&mut s, "SELECT id FROM sp LIMIT 2 OFFSET 3 FOR UPDATE"), ["[Int4(4)]", "[Int4(5)]"]);
    for (id, locked) in [(1, true), (3, true), (4, true), (5, true), (7, false)] {
        let got = out(&mut locker, &format!("SELECT id FROM sp WHERE id = {id} FOR UPDATE NOWAIT"));
        assert_eq!(got[0].starts_with("ERROR: could not obtain lock on row"), locked, "row {id} under a locking OFFSET: {got:?}");
    }
    s.query("COMMIT").unwrap();
    // (A cursor read in parts; one a row is updated through, which reads its rows' keys.)
    let fetches = |s: &mut Session, q: &str| {
        s.query("BEGIN").unwrap();
        s.query(&format!("DECLARE c NO SCROLL CURSOR FOR {q}")).unwrap();
        let parts = [out(s, "FETCH 3 FROM c"), out(s, "FETCH 5000 FROM c"), out(s, "FETCH 2 FROM c")];
        s.query("COMMIT").unwrap();
        parts
    };
    let got = fetches(&mut s, "SELECT id, k FROM sp");
    assert_eq!(got, fetches(&mut s, "SELECT id, k FROM sp WHERE id > 0"), "through a cursor");
    assert_eq!((got[0].len(), got[1].len(), got[2].len()), (3, 5000, 2), "through a cursor");
    s.query("BEGIN").unwrap();
    s.query("DECLARE u CURSOR FOR SELECT id, k FROM sp").unwrap();
    assert_eq!(out(&mut s, "FETCH 4 FROM u").len(), 4);
    s.query("UPDATE sp SET k = -5 WHERE CURRENT OF u").unwrap();
    s.query("COMMIT").unwrap();
    assert_eq!(out(&mut s, "SELECT id, k FROM sp WHERE k = -5"), ["[Int4(4), Int4(-5)]"]);
    // (A nested loop's inner side, read again for each outer row.)
    s.query("CREATE TABLE sq (x int, y text)").unwrap();
    s.query("INSERT INTO sq SELECT i, 'y' || i FROM generate_series(1, 30) i").unwrap();
    s.query("SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_material = off").unwrap();
    let q = "SELECT o.x, i.y FROM (VALUES (1), (2), (3)) o(x), LATERAL (SELECT y FROM sq OFFSET o.x * 9) i";
    let before = SEQ_PROJECTED.load(Relaxed);
    let rescanned = out(&mut s, q);
    assert!(SEQ_PROJECTED.load(Relaxed) > before, "{q}: the inner scan makes its projection's rows");
    assert_eq!(rescanned.len(), 21 + 12 + 3, "{q}");
    assert_eq!(rescanned, out(&mut s, &q.replace("FROM sq", "FROM sq WHERE x > 0")), "{q}");
    s.query("RESET enable_hashjoin; RESET enable_mergejoin; RESET enable_material").unwrap();
    // (Rows written before a column was added: its default; and after one was dropped.)
    s.query("ALTER TABLE sp ADD COLUMN z int DEFAULT 7").unwrap();
    s.query("INSERT INTO sp SELECT i, i % 40, 'w' || i, i / 4.0, 1.5, i FROM generate_series(20001, 20500) i").unwrap();
    for (cols, rest) in [("k, z", " OFFSET 19990"), ("z", " LIMIT 3"), ("id, n, z", " OFFSET 20490")] {
        check(&mut s, &format!("SELECT {cols} FROM sp{rest}"), &format!("SELECT {cols} FROM sp WHERE id > 0{rest}"), 1);
    }
    s.query("ALTER TABLE sp DROP COLUMN f").unwrap();
    for (cols, rest) in [("k, n", " OFFSET 20490"), ("id, z", " OFFSET 20490"), ("t", " LIMIT 4 OFFSET 19998")] {
        check(&mut s, &format!("SELECT {cols} FROM sp{rest}"), &format!("SELECT {cols} FROM sp WHERE id > 0{rest}"), 1);
    }
    // (A table with values out of line, its reads noted, `sizing::tracked`: each row made
    // whole and the columns taken out of it, the big value read only where it is asked for.)
    s.query("CREATE TABLE spx (id int, big text, k int)").unwrap();
    s.query("ALTER TABLE spx ALTER COLUMN big SET STORAGE EXTERNAL").unwrap();
    s.query("INSERT INTO spx SELECT i, CASE WHEN i % 5 = 0 THEN repeat(md5(i::text), 200) ELSE 'small' END, i % 9 FROM generate_series(1, 3000) i").unwrap();
    last_level_only(&s);
    for (cols, rest, taken) in [
        ("k", " OFFSET 2990", 1),
        ("id, k", " LIMIT 6 OFFSET 1000", 1),
        ("length(big), k", " OFFSET 2990", 1),
        // (Whole rows of the tracked table, `next`'s own way against `emit`'s.)
        ("*", " OFFSET 2994", 0),
        ("id, length(big)", " OFFSET 2990", 1),
        ("big", " LIMIT 1 OFFSET 4", 1),
    ] {
        check(&mut s, &format!("SELECT {cols} FROM spx{rest}"), &format!("SELECT {cols} FROM spx WHERE id > 0{rest}"), taken);
    }
    // (A distance the workers of a parallel scan would compute: the scan that makes its
    // projection's rows computes nothing below, the projection the distance from the two
    // columns it is given. The same rows as the workers' of a scan that a filter keeps to
    // whole rows, theirs in any order.)
    s.query(
        "CREATE EXTENSION vector; CREATE TABLE spv (id int, g int, s text, v vector(4)); \
         INSERT INTO spv SELECT i, i % 7, repeat(md5(i::text), 3), \
         CASE WHEN i % 997 = 0 THEN NULL ELSE ARRAY[i % 5, (i * 7) % 11, (i * 3) % 13 / 2.0, i % 3]::real[]::vector END \
         FROM generate_series(1, 70000) i",
    )
    .unwrap();
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let (before, started) = (SEQ_PROJECTED.load(Relaxed), pg_engine::exec::parscan::started());
    let mut near = out(&mut s, "SELECT g, v <-> '[3,1,4,1]' FROM spv");
    assert_eq!(SEQ_PROJECTED.load(Relaxed), before + 1, "a distance over a scan's projected rows");
    assert_eq!(pg_engine::exec::parscan::started(), started, "nothing computed below it");
    let mut whole = out(&mut s, "SELECT g, v <-> '[3,1,4,1]' FROM spv WHERE id > 0");
    assert!(pg_engine::exec::parscan::started() > started, "the filtered scan's workers compute it");
    near.sort();
    whole.sort();
    assert_eq!(near.len(), 70000);
    assert_eq!(near, whole, "a distance over a scan's projected rows");
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    // (A heap whose small rows went into earlier pages' room, the table of
    // `counts_over_displaced_rows_match_serial`: the rows come in the heap's order, not
    // their keys', as the scan of whole rows gives them.)
    s.query("CREATE TABLE spd (id int, g int, x numeric(10, 2), t text, pad text)").unwrap();
    for k in 0..6 {
        s.query(&format!(
            "INSERT INTO spd SELECT i, i % 23, (i % 4000) / 40.0, 'f' || (i % 300), CASE WHEN i % 460 < 400 THEN repeat('p', 300) ELSE '' END \
             FROM generate_series({}, {}) i",
            1 + k * 10000,
            (k + 1) * 10000
        ))
        .unwrap();
    }
    s.query("ANALYZE spd").unwrap();
    assert_eq!(
        out(&mut s, "SELECT count(*) > 0 FROM (SELECT id, ctid, lag(ctid) OVER (ORDER BY id) p FROM spd) z WHERE ctid < p"),
        ["[Bool(true)]"]
    );
    check(&mut s, "SELECT id, g FROM spd", "SELECT id, g FROM spd WHERE id > 0", 1);
    // ("[Int4(<id>)]" a row.)
    let ids: Vec<i64> = out(&mut s, "SELECT id FROM spd").iter().map(|r| r[6..r.len() - 2].parse().unwrap()).collect();
    assert_eq!(ids.len(), 60000);
    assert!(ids.windows(2).any(|w| w[0] > w[1]), "rows out of their keys' order");
}

/// `a IS [NOT] DISTINCT FROM b` is a term of a scan's filter kernel (`kernel::is_distinct`): a
/// filter with one runs in the scan's workers (it ran on the statement's thread a row at a
/// time, no kernel at all), and keeps the rows the same test spelled with `=`, `<>` and IS
/// NULL keeps: a column against a constant, a NULL constant and another column, integers,
/// numerics and strings, NULLs on either side. Where the operands aren't a column or a
/// constant, or the `=` is a user's, the filter is left to the row path as before.
#[test]
fn is_distinct_from_is_a_kernel_term() {
    on_session_thread(is_distinct_body);
}

fn is_distinct_body() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE dt (id int, a int, b int, n numeric, t text, big int8)").unwrap();
    for part in 0..4 {
        s.query(&format!(
            "INSERT INTO dt SELECT i, CASE WHEN i % 7 = 0 THEN NULL ELSE i % 5 END, CASE WHEN i % 11 = 0 THEN NULL ELSE i % 3 END, \
             CASE WHEN i % 13 = 0 THEN NULL ELSE (i % 4) + 0.50 END, CASE WHEN i % 17 = 0 THEN NULL ELSE 'B' || (i % 6) END, i % 5 \
             FROM generate_series({}, {}) i",
            1 + part * 20000,
            (part + 1) * 20000
        ))
        .unwrap();
        if part == 1 {
            last_level_only(&s);
        }
    }
    s.state.db.store.flush_memtables().unwrap();
    // (A parallel plan whatever the table's size: the probe is whether the filter is a kernel
    // the workers can run.)
    s.query("ANALYZE dt; SET max_parallel_workers_per_gather = 2; SET min_parallel_table_scan_size = 0; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0").unwrap();
    // (Chunks read with the filter's kernel, in workers or, a heap under 8 MB, on this
    // thread: either says the filter is one.)
    let started = || pg_engine::exec::parscan::started() + pg_engine::exec::parscan::inline_started();
    // (The probe itself: the same aggregate under a filter that is a kernel today reads the
    // scan's chunks here.)
    let before = started();
    let plan = out(&mut s, "EXPLAIN (COSTS OFF) SELECT count(*) FROM dt WHERE a = 3");
    out(&mut s, "SELECT count(*) FROM dt WHERE a = 3");
    assert!(started() > before, "a = 3 reads the scan's chunks: {plan:?}");
    for (test, same) in [
        ("a IS DISTINCT FROM 3", "(a <> 3 OR a IS NULL)"),
        ("a IS NOT DISTINCT FROM 3", "a = 3"),
        ("a IS DISTINCT FROM NULL", "a IS NOT NULL"),
        ("a IS NOT DISTINCT FROM NULL", "a IS NULL"),
        ("a IS DISTINCT FROM b", "(a <> b OR (a IS NULL) <> (b IS NULL))"),
        ("a IS NOT DISTINCT FROM b", "(a = b OR (a IS NULL AND b IS NULL))"),
        ("a IS DISTINCT FROM big", "(a <> big OR a IS NULL)"),
        ("n IS DISTINCT FROM 2.5", "(n <> 2.5 OR n IS NULL)"),
        ("n IS NOT DISTINCT FROM 2.50", "n = 2.5"),
        ("t IS DISTINCT FROM 'B5'", "(t <> 'B5' OR t IS NULL)"),
        ("t IS NOT DISTINCT FROM 'B5'", "t = 'B5'"),
        ("3 IS DISTINCT FROM b", "(b <> 3 OR b IS NULL)"),
        ("a IS DISTINCT FROM 3 AND b IS NOT DISTINCT FROM 1", "(a <> 3 OR a IS NULL) AND b = 1"),
    ] {
        // (An aggregate straight over the scan: its workers take it only when the filter is
        // a kernel, `start_parallel`.)
        let q = |w: &str| format!("SELECT count(*), sum(id::int8), min(id), max(id) FROM dt WHERE {w}");
        let before = started();
        let got = out(&mut s, &q(test));
        assert!(
            started() > before,
            "{test}: its filter is a kernel, the scan's chunks read with it: {:?}",
            out(&mut s, &format!("EXPLAIN (COSTS OFF) {}", q(test)))
        );
        assert_eq!(got, out(&mut s, &q(same)), "{test}");
        assert!(!got[0].starts_with("ERROR") && !got[0].contains("Int8(0)"), "{test}: {got:?}");
    }
    // (An operand that is neither a column nor a constant: the row path, as before.)
    let q = "SELECT count(*), sum(id::int8) FROM dt WHERE a + 1 IS DISTINCT FROM 4";
    let before = started();
    let got = out(&mut s, q);
    assert_eq!(started(), before, "{q}: no kernel");
    assert_eq!(got, out(&mut s, "SELECT count(*), sum(id::int8) FROM dt WHERE (a + 1 <> 4 OR a IS NULL)"), "{q}");
    // (A user's `=`, which IS DISTINCT FROM takes by its name: the row path, and its answer.)
    s.query(
        "CREATE TYPE dpt AS (x int, y int); \
         CREATE FUNCTION dpt_same_x(dpt, dpt) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT ($1).x = ($2).x'; \
         CREATE OPERATOR = (LEFTARG = dpt, RIGHTARG = dpt, FUNCTION = dpt_same_x); \
         CREATE TABLE du (id int, p dpt); INSERT INTO du SELECT i, ROW(i % 4, i)::dpt FROM generate_series(1, 20000) i",
    )
    .unwrap();
    // (A composite column under the built-in record `=`: the row path too, agent 351's ask.)
    s.query("CREATE TYPE dq AS (x int, y int); CREATE TABLE dv (id int, p dq)").unwrap();
    s.query("INSERT INTO dv SELECT i, CASE WHEN i % 5 = 0 THEN NULL ELSE ROW(i % 4, 1)::dq END FROM generate_series(1, 20000) i").unwrap();
    let q = "SELECT count(*) FROM dv WHERE p IS DISTINCT FROM ROW(2, 1)::dq";
    let before = started();
    assert_eq!(out(&mut s, q), ["[Int8(16000)]"], "{q}");
    assert_eq!(started(), before, "{q}: a record's `=` is no kernel");
    let q = "SELECT count(*) FROM du WHERE p IS DISTINCT FROM ROW(2, 0)::dpt";
    // (PostgreSQL 18.6 compares by the user's `=`, x alone: the 15,000 rows whose x isn't 2.
    // The binder writes it out as the operator's call, agent 361's `routine_eq`.)
    let before = started();
    assert_eq!(out(&mut s, q), ["[Int8(15000)]"], "{q}");
    assert_eq!(started(), before, "{q}: a user's `=` is no kernel");
}

/// A full sort over a list of a sequential scan's columns holds those columns as they are
/// stored, picked out of the scan's rows (`ProjectNode::stored_rows`), and a sort of one
/// column holds its datums so (`ExtSort::put_stored_datum`): the same rows in the same order
/// as the sort of rows made one at a time, in memory and through runs; numerics of several
/// scales that compare equal, NULLs, a column twice, columns in another order, a key the
/// list leaves out, a numeric whose key doesn't pack. A filter, a computed column, a small bound
/// and keys that don't pack keep the sort of values.
#[test]
fn a_sort_holds_a_projections_columns_as_stored() {
    on_session_thread(stored_pick_body);
}

fn stored_pick_body() {
    use pg_engine::exec::nodes::{STORED_PICKED, STORED_SORTS};
    use pg_engine::exec::parscan::without_serial_inline;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE sp (id int, n numeric, m numeric, t text, k int8, b numeric)").unwrap();
    for from in [1, 15001] {
        s.query(&format!(
            "INSERT INTO sp SELECT i, CASE WHEN i % 13 = 0 THEN NULL ELSE i * 7919 % 4000 - 2000 + CASE i % 3 WHEN 0 THEN 0.0 WHEN 1 THEN 0.50 ELSE 0.500 END END,              (i % 40) + CASE i % 3 WHEN 0 THEN 0.0 WHEN 1 THEN 0.00 ELSE 0.000 END, CASE WHEN i % 23 = 0 THEN NULL ELSE 'v' || i % 977 END,              (i::int8 * 1000003) % 99991 - 50000, CASE WHEN i % 5000 = 7 THEN 12345678901234567890.123456789 ELSE i % 50 END              FROM generate_series({from}, {}) i",
            from + 14999
        ))
        .unwrap();
        // (With storage format 5, ROLL_COLBLOCKS: rows of column blocks and of row blocks both.)
        if from == 1 {
            last_level_only(&s);
        }
    }
    s.state.db.store.flush_memtables().unwrap();
    let sorts = [
        "SELECT m FROM sp ORDER BY 1",
        "SELECT n FROM sp ORDER BY 1 DESC NULLS LAST",
        "SELECT id FROM sp ORDER BY 1 DESC",
        "SELECT k FROM sp ORDER BY 1",
        "SELECT b FROM sp ORDER BY 1",
        "SELECT t FROM sp ORDER BY 1",
        "SELECT id, m FROM sp ORDER BY id",
        "SELECT m, id FROM sp ORDER BY 2 DESC",
        "SELECT k, t, id FROM sp ORDER BY 1, 3",
        "SELECT m, m, id FROM sp ORDER BY 3",
        "SELECT t, id FROM sp ORDER BY k, id",
        "SELECT id, n FROM sp ORDER BY id OFFSET 29000",
        "SELECT x, y FROM (SELECT m AS y, k AS x, id FROM sp) z ORDER BY x",
    ];
    for mem in ["64kB", "1GB"] {
        s.query(&format!("SET work_mem = '{mem}'")).unwrap();
        for q in sorts {
            let (before, picked) = (STORED_SORTS.load(Relaxed), STORED_PICKED.load(Relaxed));
            let stored = out(&mut s, q);
            assert_eq!(STORED_SORTS.load(Relaxed), before + 1, "{q} at {mem}: its columns held as stored");
            assert!(STORED_PICKED.load(Relaxed) >= picked + 30_000, "{q} at {mem}: every row's columns picked");
            let made = without_serial_inline(|| out(&mut s, q));
            assert_eq!(STORED_SORTS.load(Relaxed), before + 1, "{q}: the serial scan's rows are made");
            assert_eq!(stored.len(), if q.contains("OFFSET 29000") { 1000 } else { 30_000 }, "{q}");
            assert_eq!(stored, made, "{q} at {mem}");
        }
    }
    // A LIMIT too large for the tuple array still uses a full sort.
    s.query("SET work_mem = '64kB'").unwrap();
    for q in [
        "SELECT t FROM sp ORDER BY t DESC NULLS LAST OFFSET 29000 LIMIT 10",
        "SELECT k, id FROM sp ORDER BY k, id OFFSET 29000 LIMIT 10",
    ] {
        let before = STORED_SORTS.load(Relaxed);
        let stored = out(&mut s, q);
        assert_eq!(STORED_SORTS.load(Relaxed), before + 1, "{q}");
        assert_eq!(stored, without_serial_inline(|| out(&mut s, q)), "{q}");
    }
    // A filter, a computed column, text with a payload, a numeric and
    // int4 together (17 key bytes), or a small LIMIT still uses values.
    let before = STORED_SORTS.load(Relaxed);
    for q in [
        "SELECT id, m FROM sp WHERE id % 7 <> 0 ORDER BY id",
        "SELECT id, m + 1 FROM sp ORDER BY id",
        "SELECT m + 1 FROM sp ORDER BY 1",
        "SELECT t, id FROM sp ORDER BY 1",
        "SELECT id, m FROM sp ORDER BY m, id",
        "SELECT id, m FROM sp ORDER BY id LIMIT 10",
    ] {
        assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}");
    }
    assert_eq!(STORED_SORTS.load(Relaxed), before, "sorts that hold rows as values");

    // A placed UPDATE moves the first tuple away from its key position.
    // Even above the parallel threshold, ties must see serial heap order.
    pg_engine::exec::sizing::with_max_versions(10, || {
        s.query("CREATE TABLE moved(id int, k int) WITH (autovacuum_enabled=off)").unwrap();
        s.query("INSERT INTO moved SELECT i, 1 FROM generate_series(1,8192) i").unwrap();
        s.query("UPDATE moved SET k = 1 WHERE id = 1").unwrap();
        s.query("SET min_parallel_table_scan_size = 0").unwrap();
        let q = "SELECT id, k FROM moved ORDER BY k OFFSET 3000 LIMIT 4000";
        let serial = without_serial_inline(|| out(&mut s, q));
        assert_eq!(serial.len(), 4000);
        assert_eq!(out(&mut s, q), serial);
    });
}

/// A full sort over a sequential scan holds the scan's rows as they are stored
/// (`SortNode::sort_stored`): the same rows in the same order as the sort of rows made one
/// at a time, in memory and through runs, by one key and two, with NULLs, descending, with
/// ties between rows that differ; and for the rows that aren't read in place (written before
/// a column was added, a value out of line, a numeric), which are made and held with the
/// others.
#[test]
fn a_sort_holds_its_scans_rows_as_stored() {
    on_session_thread(stored_sort_body);
}

fn stored_sort_body() {
    use pg_engine::exec::nodes::STORED_SORTS;
    use pg_engine::exec::parscan::{STORED_MADE, STORED_ROWS, without_serial_inline};
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE st (id int, k int, r int8, f float8, d date, ts timestamp, ok bool, t text, sm int2)").unwrap();
    s.query(
        "INSERT INTO st SELECT i, CASE WHEN i % 11 = 0 THEN NULL ELSE i * 7919 % 500 END, (i::int8 * 1000003) % 99991 - 50000, \
         CASE WHEN i % 13 = 0 THEN NULL WHEN i % 17 = 0 THEN 'NaN' ELSE (i % 1000) / 7.0 - 60 END, date '2020-01-01' + i % 3000, \
         timestamp '2021-03-04 05:06:07' + (i % 5000) * interval '37 minutes', CASE WHEN i % 19 = 0 THEN NULL ELSE i % 3 = 0 END, \
         CASE WHEN i % 23 = 0 THEN NULL ELSE repeat('x', i % 300) || i END, (i % 7 - 3)::int2 FROM generate_series(1, 25000) i",
    )
    .unwrap();
    // (Loaded by several statements, flushed between two: with storage format 5,
    // ROLL_COLBLOCKS, rows of column blocks and of row blocks both.)
    last_level_only(&s);
    for from in [25001, 30001, 35001] {
        s.query(&format!(
            "INSERT INTO st SELECT i, i * 7919 % 500, (i::int8 * 1000003) % 99991 - 50000, (i % 1000) / 7.0 - 60, date '2020-01-01' + i % 3000, \
             timestamp '2021-03-04 05:06:07' + (i % 5000) * interval '37 minutes', i % 3 = 0, repeat('x', i % 300) || i, (i % 7 - 3)::int2 \
             FROM generate_series({from}, {}) i",
            from + 4999
        ))
        .unwrap();
    }
    s.state.db.store.flush_memtables().unwrap();
    let sorts = [
        "SELECT * FROM st ORDER BY r, id",
        "SELECT * FROM st ORDER BY k, id",
        "SELECT * FROM st ORDER BY k DESC NULLS LAST, r DESC",
        "SELECT * FROM st ORDER BY k NULLS FIRST",
        "SELECT * FROM st ORDER BY f, id",
        "SELECT * FROM st ORDER BY f DESC, d",
        "SELECT * FROM st ORDER BY d DESC, ts",
        "SELECT * FROM st ORDER BY ok, sm DESC, id",
        "SELECT * FROM st ORDER BY sm, k",
        "SELECT id, k, r, f, d, ts, ok, t, sm FROM st ORDER BY ts DESC NULLS FIRST, id OFFSET 39990",
    ];
    for mem in ["64kB", "1MB", "1GB"] {
        s.query(&format!("SET work_mem = '{mem}'")).unwrap();
        for q in sorts {
            let (before, rows) = (STORED_SORTS.load(Relaxed), STORED_ROWS.load(Relaxed));
            let stored = out(&mut s, q);
            assert_eq!(STORED_SORTS.load(Relaxed), before + 1, "{q} at {mem}: its rows held as stored");
            assert!(STORED_ROWS.load(Relaxed) >= rows + 40_000, "{q} at {mem}: every row handed on as stored");
            let made = without_serial_inline(|| out(&mut s, q));
            assert_eq!(STORED_SORTS.load(Relaxed), before + 1, "{q}: the serial scan's rows are made");
            assert_eq!(stored, made, "{q} at {mem}");
        }
    }
    // (Not held so: a key that doesn't pack, keys of over sixteen bytes with their markers,
    // a computed key, a filter, a bound. A list of some of the columns is held so, picked
    // out of the stored rows: `a_sort_holds_a_projections_columns_as_stored`.)
    let before = STORED_SORTS.load(Relaxed);
    for q in [
        "SELECT * FROM st ORDER BY t, id",
        "SELECT * FROM st ORDER BY f DESC, d, sm",
        "SELECT * FROM st ORDER BY k + 1, id",
        "SELECT * FROM st WHERE id > 5 ORDER BY r, id",
        "SELECT * FROM st ORDER BY r, id LIMIT 10",
    ] {
        assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}");
    }
    assert_eq!(STORED_SORTS.load(Relaxed), before, "sorts that hold rows as values");
    // (Rows written before a column was added: made with its value and held with the rest.
    // Rows after it are of the table's columns again.)
    s.query("ALTER TABLE st ADD COLUMN z int DEFAULT 5").unwrap();
    s.query("INSERT INTO st SELECT i, i % 500, i, 0.5, date '2024-01-01', NULL, true, 'late', 1, i % 9 FROM generate_series(40001, 41000) i").unwrap();
    for mem in ["64kB", "1GB"] {
        s.query(&format!("SET work_mem = '{mem}'")).unwrap();
        for q in ["SELECT * FROM st ORDER BY z, r", "SELECT * FROM st ORDER BY r, id"] {
            let (before, made) = (STORED_SORTS.load(Relaxed), STORED_MADE.load(Relaxed));
            let stored = out(&mut s, q);
            assert_eq!(STORED_SORTS.load(Relaxed), before + 1, "{q}: after a column was added");
            assert!(STORED_MADE.load(Relaxed) >= made + 40_000, "{q}: the shorter rows made");
            assert_eq!(stored, without_serial_inline(|| out(&mut s, q)), "{q} at {mem}: after a column was added");
        }
    }
    // (A column dropped: its place stays in the stored rows and in the table's columns.)
    s.query("ALTER TABLE st DROP COLUMN f").unwrap();
    for q in ["SELECT * FROM st ORDER BY r, id", "SELECT * FROM st ORDER BY d DESC, z, id"] {
        assert_eq!(out(&mut s, q), without_serial_inline(|| out(&mut s, q)), "{q}: after a column was dropped");
    }
    // (A numeric is not read in place: its row is made by the sort and held, encoded, with
    // the others.)
    s.query("CREATE TABLE sn (id int, k int, n numeric)").unwrap();
    s.query("INSERT INTO sn SELECT i, i * 31 % 977, CASE WHEN i % 3 = 0 THEN NULL ELSE i / 7.0 END FROM generate_series(1, 20000) i").unwrap();
    // (A table that may hold values out of line, with a column of strings, is read on the
    // statement's own thread a row at a time (`sizing::reads_tracked`): its scan hands
    // nothing on as stored, and its sort holds values as ever.)
    s.query("CREATE TABLE so (id int, k int, big text, n numeric)").unwrap();
    s.query("ALTER TABLE so ALTER COLUMN big SET STORAGE EXTERNAL").unwrap();
    s.query(
        "INSERT INTO so SELECT i, i * 31 % 977, CASE WHEN i % 50 = 0 THEN repeat(md5(i::text), 200) ELSE 'small' END, \
         CASE WHEN i % 3 = 0 THEN NULL ELSE i / 7.0 END FROM generate_series(1, 20000) i",
    )
    .unwrap();
    last_level_only(&s);
    for mem in ["64kB", "1GB"] {
        s.query(&format!("SET work_mem = '{mem}'")).unwrap();
        for (q, held) in [
            ("SELECT * FROM sn ORDER BY k, id", 1),
            ("SELECT * FROM sn ORDER BY k DESC, id DESC OFFSET 19900", 1),
            ("SELECT * FROM so ORDER BY k, id", 0),
            ("SELECT id, k, length(big), md5(big), n FROM (SELECT * FROM so ORDER BY k, id) x", 0),
        ] {
            let before = STORED_SORTS.load(Relaxed);
            let stored = out(&mut s, q);
            assert_eq!(STORED_SORTS.load(Relaxed) - before, held, "{q} at {mem}: numerics held as stored, a table with values out of line not");
            assert_eq!(stored, without_serial_inline(|| out(&mut s, q)), "{q} at {mem}");
        }
    }
    // (A heap whose rows aren't all where their keys are: small rows that went into earlier
    // pages' room, as `counts_over_displaced_rows_match_serial` makes them. The chunks put
    // them in their places (`DisplacedFill`) and hand every row on in heap order, the order
    // the serial scan reads them in: rows of one key, 2,600 a key here, come out as its sort
    // has them.)
    use pg_engine::exec::parscan::DISPLACED_ROWS;
    // (That test's table, column for column: which rows find room in an earlier page follows
    // from the rows' widths.)
    s.query("CREATE TABLE sd (id int, g int, x numeric(10, 2), t text, pad text)").unwrap();
    for k in 0..6 {
        s.query(&format!(
            "INSERT INTO sd SELECT i, i % 23, (i % 4000) / 40.0, 'f' || (i % 300), CASE WHEN i % 460 < 400 THEN repeat('p', 300) ELSE '' END \
             FROM generate_series({}, {}) i",
            1 + k * 10000,
            (k + 1) * 10000
        ))
        .unwrap();
    }
    s.query("ANALYZE sd").unwrap();
    assert_eq!(
        out(&mut s, "SELECT count(*) > 0 FROM (SELECT id, ctid, lag(ctid) OVER (ORDER BY id) p FROM sd) z WHERE ctid < p"),
        ["[Bool(true)]"]
    );
    for mem in ["64kB", "1GB"] {
        s.query(&format!("SET work_mem = '{mem}'")).unwrap();
        let q = "SELECT * FROM sd ORDER BY g";
        let (before, put) = (STORED_SORTS.load(Relaxed), DISPLACED_ROWS.load(Relaxed));
        let stored = out(&mut s, q);
        assert_eq!(STORED_SORTS.load(Relaxed), before + 1, "{q} at {mem}: held as stored");
        assert!(DISPLACED_ROWS.load(Relaxed) > put, "{q} at {mem}: displaced rows put in their places for it");
        assert_eq!(stored, without_serial_inline(|| out(&mut s, q)), "{q} at {mem}");
    }
}

fn vector_batches_match_rows_inner() {
    pg_engine::exec::sizing::with_max_versions(10_000, vector_batches_body)
}

fn vector_batches_body() {
    use pg_engine::exec::parscan::{VECTOR_ROWS, without_vectors};
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE v (id int, a int2, b int8, x numeric(20, 4), t text, c char(4), d date, ok bool, big numeric, f float8, r char(1), u text)",
    )
    .unwrap();
    s.query(
        "INSERT INTO v SELECT i, CASE WHEN i % 13 = 0 THEN NULL ELSE i % 7 END, i::bigint * 1000003, (i % 500) / 3.0, \
         CASE WHEN i % 17 = 0 THEN NULL ELSE 'k' || (i % 40) END, \
         CASE i % 3 WHEN 0 THEN 'ab' WHEN 1 THEN 'ab  ' ELSE 'cd' END, date '2024-01-01' + i % 400, \
         CASE WHEN i % 19 = 0 THEN NULL ELSE i % 5 = 0 END, \
         CASE WHEN i % 1000 = 0 THEN 1e40 WHEN i % 997 = 0 THEN 'NaN' ELSE i END, i / 7.0, \
         CASE i % 6 WHEN 0 THEN NULL WHEN 1 THEN ' ' WHEN 2 THEN 'A' WHEN 3 THEN 'N' ELSE 'R' END, \
         CASE WHEN i % 23 = 0 THEN '' WHEN i % 5 = 0 THEN 'x' WHEN i % 29 = 0 THEN ' ' ELSE chr(65 + i % 3) END \
         FROM generate_series(1, 30000) i",
    )
    .unwrap();
    s.query("ALTER TABLE v ADD COLUMN z int DEFAULT 5").unwrap();
    s.query(
        "INSERT INTO v SELECT i, i % 7, i, i / 4.0, 'k' || (i % 40), 'ab', date '2024-02-01', true, i, i, 'F', 'y', i % 9 \
         FROM generate_series(30001, 40000) i",
    )
    .unwrap();
    s.query("UPDATE v SET t = 'u' || id, x = x + 1 WHERE id % 211 = 0").unwrap();
    s.query("DELETE FROM v WHERE id % 307 = 0").unwrap();
    s.query("UPDATE v SET d = NULL WHERE id % 401 = 0").unwrap();
    s.query("UPDATE v SET d = 'infinity' WHERE id % 503 = 0").unwrap();
    s.query("UPDATE v SET d = '-infinity' WHERE id % 509 = 0").unwrap();
    s.query("UPDATE v SET f = NULL WHERE id % 601 = 0").unwrap();
    s.query("UPDATE v SET f = CASE WHEN id % 2 = 0 THEN float8 '-0' ELSE float8 '0' END WHERE id % 1009 = 0").unwrap();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let run = |s: &mut Session| VECTOR_QUERIES.iter().map(|q| out(s, q)).collect::<Vec<_>>();
    let rows = without_vectors(|| run(&mut s));
    let before = VECTOR_ROWS.load(std::sync::atomic::Ordering::Relaxed);
    let batched = run(&mut s);
    assert!(VECTOR_ROWS.load(std::sync::atomic::Ordering::Relaxed) > before, "rows went through column batches");
    for ((q, a), b) in VECTOR_QUERIES.iter().zip(&rows).zip(&batched) {
        assert_eq!(a, b, "{q}");
    }
    // The serial plan's rows (no inline scan) agree too.
    let serial = pg_engine::exec::parscan::without_serial_inline(|| run(&mut s));
    for ((q, a), b) in VECTOR_QUERIES.iter().zip(&serial).zip(&batched) {
        assert_eq!(a, b, "{q}: serial");
    }
    // Random aggregations, a whole batch at a time where they can (`batch_run`), give what
    // the row path gives.
    let queries = random_aggregates(0x5eed_a220, 120);
    let rows: Vec<_> = without_vectors(|| queries.iter().map(|q| out(&mut s, q)).collect());
    let before = pg_engine::exec::parscan::RUN_ROWS.load(std::sync::atomic::Ordering::Relaxed);
    let batched: Vec<_> = queries.iter().map(|q| out(&mut s, q)).collect();
    assert!(pg_engine::exec::parscan::RUN_ROWS.load(std::sync::atomic::Ordering::Relaxed) > before, "whole batches aggregated");
    for ((q, a), b) in queries.iter().zip(&rows).zip(&batched) {
        assert_eq!(a, b, "{q}");
    }
}

/// `n` aggregations of table `v` drawn from `seed`: up to two group keys (three in every
/// fourth: keys past a packed word among them), up to four
/// counts, sums and averages of numeric expressions (columns of one scale, of mixed scales,
/// past an i128, NaN; integers; constants; NULLs), of float8 and integer columns, min / max
/// of columns, a filter or none.
fn random_aggregates(seed: u64, n: usize) -> Vec<String> {
    let mut st = seed;
    let mut next = move |m: usize| {
        st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((st >> 33) % m as u64) as usize
    };
    // (`r` and `u`: one-byte strings, a flag column's, bpchar's blank among them.)
    const KEYS: &[&str] = &["a", "c", "d", "ok", "t", "z", "r", "u"];
    const LEAVES: &[&str] = &[
        "x", "x", "a", "b", "id", "big", "z", "2.5", "1", "0.01", "-3", "NULL::numeric", "99999999999999999999.9999",
        "4611686018427387903", "-4611686018427387904", "(b * 1000)",
    ];
    const FILTERS: &[&str] = &[
        "", "WHERE x > 50", "WHERE ok", "WHERE a IS NULL", "WHERE d < date '2024-06-01'", "WHERE c = 'ab'",
        "WHERE t LIKE 'k1%'", "WHERE x * 3 > 200", "WHERE id > 39990", "WHERE id < 0", "WHERE 1 / (a - 3) > 0",
        "WHERE t LIKE '%1%3'", "WHERE t NOT LIKE 'k%2%'", "WHERE t LIKE '%u%1%'",
    ];
    let expr = |next: &mut dyn FnMut(usize) -> usize, depth: usize| -> String {
        fn go(next: &mut dyn FnMut(usize) -> usize, depth: usize) -> String {
            if depth == 0 || next(3) == 0 {
                return LEAVES[next(LEAVES.len())].to_string();
            }
            let op = ["+", "-", "*"][next(3)];
            format!("({} {op} {})", go(next, depth - 1), go(next, depth - 1))
        }
        go(next, depth)
    };
    (0..n)
        .map(|_| {
            let nkeys = if next(4) == 0 { 3 } else { next(3) };
            let keys: Vec<&str> = (0..nkeys).map(|_| KEYS[next(KEYS.len())]).collect();
            let mut cols: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
            for _ in 0..1 + next(4) {
                cols.push(match next(8) {
                    0 => "count(*)".into(),
                    1 => format!("count({})", LEAVES[next(7)]),
                    2 => format!("avg({})", expr(&mut next, 2)),
                    // (Float aggregates sum in row order; integer sums raise past an int8.)
                    3 => format!("{}(f)", ["sum", "avg", "stddev", "var_pop"][next(4)]),
                    4 => format!("sum({})", ["id", "a", "z"][next(3)]),
                    // (A later value equal to the best replaces it: 0 and -0 tell.)
                    5 => format!("{}({})", ["min", "max"][next(2)], ["a", "b", "id", "d", "f", "z"][next(6)]),
                    _ => format!("sum({})", expr(&mut next, 3)),
                });
            }
            let group = if keys.is_empty() { String::new() } else { format!(" GROUP BY {}", keys.join(", ")) };
            format!("SELECT {} FROM v {}{group}", cols.join(", "), FILTERS[next(FILTERS.len())])
        })
        .collect()
}


#[test]
fn parallel_workers_use_execution_context_after_parse() {
    on_session_thread(parallel_workers_use_execution_context_after_parse_inner);
}

fn parallel_workers_use_execution_context_after_parse_inner() {
    use pg_engine::{session::Outcome, types::Value};
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let (pid, _, _) = engine.register_backend(None, None, 0);
    let mut s = engine.connect(pid, "postgres", "postgres", "parse_context").unwrap();
    s.query("CREATE TABLE p171_parallel AS SELECT g AS a FROM generate_series(1,3000000) g; ANALYZE p171_parallel").unwrap();
    let sql = "SELECT a FROM p171_parallel WHERE a % 3000000 = 0";
    // (The workers planned and launched, and the table's sequential scans: the leader's and
    // one for each worker launched, as pg_stat_user_tables counts a Parallel Seq Scan.)
    fn counts(s: &mut Session) -> (i64, i64, i64) {
        s.query("SELECT pg_stat_force_next_flush(); SELECT pg_stat_clear_snapshot()").unwrap();
        let r = s
            .query(
                "SELECT d.parallel_workers_to_launch, d.parallel_workers_launched, t.seq_scan \
                 FROM pg_stat_database d, pg_stat_user_tables t WHERE d.datname = 'postgres' AND t.relname = 'p171_parallel'",
            )
            .unwrap();
        match r.last().unwrap().rows[0].as_slice() {
            [Value::Int8(a), Value::Int8(b), Value::Int8(c)] => (*a, *b, *c),
            row => panic!("worker counts: {row:?}"),
        }
    }
    let mut deltas = Vec::new();
    for (name, before_parse, after_parse) in [
        ("workers", "SET max_parallel_workers_per_gather=0", "SET max_parallel_workers_per_gather=2"),
        ("setup", "SET parallel_setup_cost=1000000000", "RESET parallel_setup_cost"),
    ] {
        s.query(before_parse).unwrap();
        s.parse_message(name, sql, &[]).unwrap();
        s.sync().unwrap();
        s.query(after_parse).unwrap();
        let plan = s.query(&format!("EXPLAIN {sql}")).unwrap();
        println!("{name} current EXPLAIN: {:?}", plan.last().unwrap().rows);
        assert!(plan.last().unwrap().rows.iter().any(|r| format!("{:?}", r[0]).contains("Gather")), "{plan:?}");
        let before = counts(&mut s);
        s.bind_message("", name, Vec::new(), &[], Vec::new(), false).unwrap();
        match s.execute_portal("", 0).unwrap().0 {
            Outcome::Done(q) => assert_eq!(q.rows, vec![vec![Value::Int4(3000000)]]),
            _ => panic!("one-row statement not completed"),
        }
        s.sync().unwrap();
        let after = counts(&mut s);
        let delta = (after.0 - before.0, after.1 - before.1, after.2 - before.2);
        println!("{name}: worker to_launch/launched and seq_scan delta={delta:?}");
        deltas.push(delta);
    }
    drop(s);
    engine.unregister_backend(pid);
    engine.shutdown();
    assert_eq!(deltas, [(2, 2, 3), (2, 2, 3)], "actual worker launches follow settings at first execution, and each launched worker counts its scan");
}

const REORDERED_QUERIES: &[&str] = &[
    "SELECT count(*), sum(x), sum(id) FROM r WHERE d >= date '2024-03-01' AND d < date '2024-03-01' + interval '2' month",
    "SELECT g, count(*), sum(x) FROM r WHERE x < 40.5 AND t LIKE 'r1%' GROUP BY g ORDER BY g",
    "SELECT id, g, x FROM r WHERE x > 99.5 AND d <> date '2024-01-09'",
    "SELECT q.w, count(*), sum(r.x) FROM r JOIN q ON r.g = q.k WHERE r.d < timestamp '2024-04-01 06:00' GROUP BY q.w ORDER BY 1",
    "SELECT r.id, q.w FROM r JOIN q ON r.g = q.k WHERE r.x = 12.25",
    // A key of EXTRACT over a date through a projection (whole numbers: no presort).
    "SELECT m, w, count(*), sum(x) FROM (SELECT extract(month FROM r.d) AS m, q.w, r.x FROM r JOIN q ON r.g = q.k) t GROUP BY m, w ORDER BY m, w",
    "SELECT extract(day FROM d), count(*), sum(id) FROM r WHERE x > 50 GROUP BY 1 ORDER BY 1",
];

#[test]
fn inserts_into_free_space_through_chunks() {
    on_session_thread(inserts_into_free_space_through_chunks_inner);
}

/// A heap only inserted into whose later rows went into earlier pages' free space (the
/// free space map's, after a VACUUM): the workers read chunks of keys with those rows put in
/// their places (`DisplacedFill`), and every query gives the serial scan's rows in its order.
fn inserts_into_free_space_through_chunks_inner() {
    use pg_engine::exec::parscan::DISPLACED_ROWS;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE f (id int, g int, x numeric(10, 2), t text, pad text); \
         INSERT INTO f SELECT i, i % 23, (i % 4000) / 40.0, 'f' || (i % 300), repeat('p', 1500) FROM generate_series(1, 6000) i",
    )
    .unwrap();
    s.query("VACUUM f").unwrap();
    s.query(
        "INSERT INTO f SELECT i, i % 23, (i % 4000) / 40.0, 'f' || (i % 300), '' FROM generate_series(6001, 8000) i; \
         CREATE TABLE q (k int PRIMARY KEY, w int); INSERT INTO q SELECT k, k % 4 FROM generate_series(0, 22) k; \
         ANALYZE f; ANALYZE q",
    )
    .unwrap();
    assert_eq!(out(&mut s, "SELECT pg_relation_size('f') >= 8 * 1024 * 1024"), ["[Bool(true)]"]);
    // (Rows of later keys on earlier pages: the heap isn't in key order.)
    assert_eq!(
        out(&mut s, "SELECT count(*) > 0 FROM (SELECT id, ctid, lag(ctid) OVER (ORDER BY id) p FROM f) z WHERE ctid < p"),
        ["[Bool(true)]"]
    );
    let queries = [
        "SELECT id, g, x FROM f WHERE x > 99.5",
        "SELECT g, count(*), sum(x) FROM f WHERE t LIKE 'f1%' GROUP BY g ORDER BY g",
        "SELECT f.id, q.w FROM f JOIN q ON f.g = q.k WHERE f.x = 12.25",
        "SELECT q.w, count(*), sum(f.x) FROM f JOIN q ON f.g = q.k WHERE f.id % 7 <> 0 GROUP BY q.w ORDER BY 1",
        "SELECT id, t FROM f WHERE t LIKE '%17' AND id % 3 = 1",
    ];
    let run = |s: &mut Session| -> Vec<Vec<String>> { queries.iter().map(|q| out(s, q)).collect() };
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial = run(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let (started, displaced) = (pg_engine::exec::parscan::started(), DISPLACED_ROWS.load(Relaxed));
    let parallel = run(&mut s);
    assert!(pg_engine::exec::parscan::started() > started, "the heap ran in workers");
    assert!(DISPLACED_ROWS.load(Relaxed) > displaced, "displaced rows were put in their places");
    for ((q, a), b) in queries.iter().zip(&serial).zip(&parallel) {
        assert_eq!(a, b, "{q}");
    }
    assert!(serial[0].len() > 10, "{:?}", serial[0]);
    // (A filter alone above the scan, one stored-value comparisons don't decide: the chunks
    // too, not the serial path's two reads of every row.)
    let displaced = DISPLACED_ROWS.load(Relaxed);
    assert_eq!(out(&mut s, queries[4]), serial[4]);
    assert!(DISPLACED_ROWS.load(Relaxed) > displaced, "a filter-only scan read through the chunks");
    assert!(serial[4].len() > 10, "{:?}", serial[4]);
}

#[test]
fn counts_over_displaced_rows_match_serial() {
    on_session_thread(counts_over_displaced_rows_inner);
}

/// A bare count of a modelled heap whose rows went into earlier pages' free space, through the
/// workers' chunks: no order of its rows shows, so none is put in its place, and it is the
/// serial path's count; so where the model lists rows the snapshot doesn't see (another
/// session's, inserted after a REPEATABLE READ snapshot). A full read through the chunks puts
/// them in their places and gives the serial path's rows in both.
fn counts_over_displaced_rows_inner() {
    use pg_engine::exec::parscan::DISPLACED_ROWS;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    // (Runs of 400 padded rows, each page they fill left with room for a few small ones, and of
    // 60 small rows, most going into that room in earlier pages: the keys passed over lie
    // all through the key range, some in each chunk past the rows a worker's first fill hands
    // up before its count begins.)
    let rows = |a: u32, b: u32| {
        format!(
            "INSERT INTO f SELECT i, i % 23, (i % 4000) / 40.0, 'f' || (i % 300), CASE WHEN i % 460 < 400 THEN repeat('p', 300) ELSE '' END \
             FROM generate_series({a}, {b}) i"
        )
    };
    s.query("CREATE TABLE f (id int, g int, x numeric(10, 2), t text, pad text)").unwrap();
    // (In several statements, so a store writing column blocks compacts them into some.)
    for k in 0..6 {
        s.query(&rows(1 + k * 10000, (k + 1) * 10000)).unwrap();
    }
    s.query("ANALYZE f").unwrap();
    assert_eq!(
        out(&mut s, "SELECT count(*) > 0 FROM (SELECT id, ctid, lag(ctid) OVER (ORDER BY id) p FROM f) z WHERE ctid < p"),
        ["[Bool(true)]"]
    );
    let count = "SELECT count(*) FROM f";
    // (Every row, through a filter stored-value comparisons don't decide: a scan with no filter
    // hands its rows to the client serially, not through the chunks.)
    let full = "SELECT id, g, x, t FROM f WHERE t LIKE 'f%'";
    let serial = |s: &mut Session| {
        s.query("SET max_parallel_workers_per_gather = 0").unwrap();
        (out(s, count), out(s, full))
    };
    let check = |s: &mut Session, what: &str, (serial_count, serial_full): &(Vec<String>, Vec<String>)| {
        s.query("SET max_parallel_workers_per_gather = 2").unwrap();
        // (The full read first: what the lists change for every read is seen before the count.)
        let put = DISPLACED_ROWS.load(Relaxed);
        assert_eq!(&out(s, full), serial_full, "{what}: {full}");
        assert!(DISPLACED_ROWS.load(Relaxed) > put, "{what}: the full read put displaced rows in their places");
        let put = DISPLACED_ROWS.load(Relaxed);
        assert_eq!(&out(s, count), serial_count, "{what}: {count}");
        assert_eq!(DISPLACED_ROWS.load(Relaxed), put, "{what}: counted as stored");
    };
    let as_inserted = serial(&mut s);
    check(&mut s, "as inserted", &as_inserted);
    // (Rows the model lists that the snapshot doesn't see: a REPEATABLE READ snapshot taken, then
    // another session's rows inserted, the small ones into earlier pages' room. The model lists
    // them as displaced, in the last chunk with the rows it reads; the scan doesn't read them:
    // not passed over, not put, not counted.)
    let mut other = engine.connect(2, "postgres", "postgres", "t").unwrap();
    s.query("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
    let before = serial(&mut s);
    other.query(&rows(60001, 62300)).unwrap();
    check(&mut s, "rows listed, not seen", &before);
    s.query("COMMIT").unwrap();
    assert_ne!(out(&mut s, count), before.0, "the other session's rows seen after");
}

#[test]
fn bitmap_rechecks_over_column_blocks_match() {
    on_session_thread(bitmap_rechecks_over_column_blocks_inner);
}

/// A bitmap heap scan's rows fetched to check its index's quals and kept for the scan, over a
/// table in its store's last level: with the switch on, column blocks' rows made of the columns
/// the scan and the quals read alone (`scan::recheck_cols`), alone and as a nested loop's inner
/// side (TPC-H q05's customers of a nation): the rows and values a sequential scan gives. An
/// UPDATE whose targets a bitmap finds writes whole rows (a scan returning its rows' keys is
/// never masked): the table after it is the one a sequential read expects.
fn bitmap_rechecks_over_column_blocks_inner() {
    use pg_engine::exec::scan::RECHECK_COLS;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE br (id int PRIMARY KEY, k int, a int, b text, c numeric(10, 2), d date, pad text); \
         INSERT INTO br SELECT i, i % 7, i * 3, 'b' || i, i / 4.0, date '2024-01-01' + i % 50, repeat('x', 40) FROM generate_series(1, 20000) i; \
         CREATE INDEX br_k ON br (k); \
         CREATE TABLE bn (x int, label text); INSERT INTO bn VALUES (2, 'two'), (5, 'five'); \
         ANALYZE br; ANALYZE bn",
    )
    .unwrap();
    last_level_only(&s);
    // (The qual's column (k) read by no output; the output's columns read by no qual.)
    let queries = [
        "SELECT count(*), sum(a), md5(string_agg(b || '/' || c || '/' || d, ',' ORDER BY id)) FROM br WHERE k = 3",
        "SELECT n.label, count(*), sum(r.a), md5(string_agg(r.b || r.c, ',' ORDER BY r.id)) FROM bn n JOIN br r ON r.k = n.x GROUP BY n.label ORDER BY 1",
    ];
    let run = |s: &mut Session| -> Vec<Vec<String>> { queries.iter().map(|q| out(s, q)).collect() };
    s.query("SET enable_bitmapscan = off").unwrap();
    let by_seq = run(&mut s);
    s.query("SET enable_bitmapscan = on; SET enable_seqscan = off; SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_hashjoin = off; SET enable_mergejoin = off").unwrap();
    assert!(out(&mut s, &format!("EXPLAIN (COSTS OFF) {}", queries[1])).iter().any(|l| l.contains("Bitmap Heap Scan")), "a bitmap scan inside the nested loop");
    let fetched = RECHECK_COLS.load(Relaxed);
    let by_bitmap = run(&mut s);
    for ((q, a), b) in queries.iter().zip(&by_seq).zip(&by_bitmap) {
        assert_eq!(a, b, "{q}");
    }
    assert!(by_seq[0][0].contains("2857"), "{:?}", by_seq[0]);
    let whole = "SELECT count(*), md5(string_agg(t::text, ',' ORDER BY id)) FROM br t";
    s.query("SET enable_seqscan = on; SET enable_bitmapscan = off").unwrap();
    let expected = out(&mut s, "SELECT count(*), md5(string_agg((id, k, CASE WHEN k = 1 THEN a + 1 ELSE a END, b, c, d, pad)::text, ',' ORDER BY id)) FROM br");
    s.query("SET enable_seqscan = off; SET enable_bitmapscan = on").unwrap();
    assert!(out(&mut s, "EXPLAIN (COSTS OFF) UPDATE br SET a = a + 1 WHERE k = 1").iter().any(|l| l.contains("Bitmap Heap Scan")), "the UPDATE's targets by a bitmap");
    s.query("UPDATE br SET a = a + 1 WHERE k = 1").unwrap();
    s.query("SET enable_seqscan = on; SET enable_bitmapscan = off").unwrap();
    assert_eq!(out(&mut s, whole), expected, "the table after an UPDATE whose targets a bitmap found");
    if std::env::var("ROLL_COLBLOCKS").is_ok_and(|v| v == "1") {
        assert!(RECHECK_COLS.load(Relaxed) > fetched, "the rechecks' rows made of some columns");
    }
}

#[test]
fn bitmap_over_more_entries_than_read_at_once() {
    on_session_thread(bitmap_over_more_entries_inner);
}

/// A bitmap index scan over more entries than it reads at once (`scan::ENTRIES_AT_ONCE`): the rows a sequential scan gives, in its
/// order; over random keys, few keys, NULLs, several ranges some of which are longer, a key read from out of line, a prefix's
/// range, and with rows this transaction wrote, moved and deleted.
fn bitmap_over_more_entries_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE bm (id int PRIMARY KEY, r text, few int, big text); ALTER TABLE bm ALTER big SET STORAGE EXTERNAL; \
         INSERT INTO bm SELECT i, md5(i::text), CASE WHEN i % 11 > 0 THEN i % 5 END, CASE WHEN i % 200 = 0 THEN repeat(md5(i::text), 70) ELSE 's' || i END FROM generate_series(1, 30000) i; \
         CREATE INDEX bm_r ON bm (r); CREATE INDEX bm_few ON bm (few); CREATE INDEX bm_big ON bm (left(big, 9)); CREATE INDEX bm_two ON bm (few, r DESC)",
    )
    .unwrap();
    s.query("VACUUM ANALYZE bm").unwrap();
    let queries = [
        "SELECT id, few FROM bm WHERE r > '7'",
        "SELECT count(*), sum(id), md5(string_agg(big, '')) FROM bm WHERE r > '1'",
        "SELECT id FROM bm WHERE few >= 0",
        "SELECT count(*), sum(id) FROM bm WHERE few IS NULL OR r < '5'",
        "SELECT id FROM bm WHERE few IN (1, 3, 4, 99) AND r > '05'",
        "SELECT count(*), sum(length(big)) FROM bm WHERE left(big, 9) >= '0' AND few < 3",
        "SELECT count(*), sum(id) FROM bm WHERE few = 2 AND r < 'e'",
    ];
    let run = |s: &mut Session, bitmap: bool| -> Vec<Vec<String>> {
        s.query(&format!("SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_seqscan = {}; SET enable_bitmapscan = {bitmap}", !bitmap)).unwrap();
        let mut all = Vec::new();
        for q in queries {
            let plan = out(s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
            assert_eq!(plan.contains("Bitmap Heap Scan"), bitmap, "{q}\n{plan}");
            all.push(out(s, q));
        }
        all
    };
    for change in [
        "BEGIN",
        "INSERT INTO bm SELECT i, md5(i::text), i % 5, 'n' || i FROM generate_series(30001, 31000) i; \
         UPDATE bm SET r = 'f' || r, few = 1 WHERE id % 17 = 0; UPDATE bm SET big = repeat('0', 5000) WHERE id % 333 = 0; DELETE FROM bm WHERE id % 23 = 0",
        "COMMIT",
    ] {
        s.query(change).unwrap();
        let (want, got) = (run(&mut s, false), run(&mut s, true));
        for ((q, want), got) in queries.iter().zip(&want).zip(&got) {
            assert!(want == got, "after {change}: {q}: {} rows, {} by the bitmap", want.len(), got.len());
        }
        assert!(want[0].len() > 9000, "{}", want[0].len());
    }
}

#[test]
fn passed_rows_with_computed_values_match_serial() {
    on_session_thread(passed_rows_with_computed_values_inner);
}

/// TPC-H q16's shape: a filtered scan of a table in its store's last level under a hash build, its
/// rows carrying a value computed after their columns from the second run on. With the switch on,
/// the rows the batch filter passed are decoded from their column blocks (`parscan::
/// cols_passed_fit`, `PASSED_COL_ROWS`), not made whole first: every run the serial path's rows.
fn passed_rows_with_computed_values_inner() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE pa (id int PRIMARY KEY, brand text, typ text, size int, pad text); \
         INSERT INTO pa SELECT i, CASE WHEN i % 97 = 0 THEN NULL ELSE 'B' || (i % 25) END, 'T' || (i % 150) || ' X', i % 50, repeat('p', 200) FROM generate_series(1, 60000) i; \
         CREATE TABLE ps (pk int, sk int, pad text); \
         INSERT INTO ps SELECT (i % 60000) + 1, i % 1000, repeat('q', 30) FROM generate_series(1, 240000) i; \
         ANALYZE pa; ANALYZE ps",
    )
    .unwrap();
    last_level_only(&s);
    // (pa over min_parallel_table_scan_size, about 14 MB, and parallel plans free: the join a
    // Parallel Hash whose inner side is pa's parallel scan, the keys computed in its workers
    // after each row's columns, as TPC-H q16's part under its hash build.)
    s.query("SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0").unwrap();
    // (The value computed over pa's rows in the workers is the hash key, p.id; the filter is
    // q16's on part, every term a batch kernel (`<>`, NOT LIKE, IN; a NULL brand dropped). The
    // output's expressions, over a column only the filter reads besides (size) and a
    // concatenation, are the executor's over the rows the hash join gives.)
    let q = "SELECT p.brand, p.typ, p.size * 7 + 1 AS s7, p.brand || '/' || p.typ AS bt, count(DISTINCT ps.sk) \
             FROM ps JOIN pa p ON p.id = ps.pk \
             WHERE p.brand <> 'B5' AND p.typ NOT LIKE 'T1%' AND p.size IN (1, 3, 5, 7, 9) \
             GROUP BY 1, 2, 3, 4 ORDER BY 5 DESC, 1, 2, 3, 4";
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial = out(&mut s, q);
    // (A row's type fixes its brand and size: of the 15 types of sizes 1, 3, 5, 7 and 9, T1 and
    // T101 to T109 are LIKE 'T1%' and T5 and T55 of brand B5.)
    assert_eq!(serial.len(), 7);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let mut passed = Vec::new();
    for run in 0..3 {
        let p0 = pg_engine::exec::parscan::PASSED_COL_ROWS.load(Relaxed);
        assert_eq!(out(&mut s, q), serial, "run {run}");
        passed.push(pg_engine::exec::parscan::PASSED_COL_ROWS.load(Relaxed) - p0);
    }
    if std::env::var("ROLL_COLBLOCKS").is_ok_and(|v| v == "1") {
        assert!(passed[1] > 0 && passed[2] > 0, "rows the filter passed decoded from the columns on the later runs: {passed:?}");
    }
}

#[test]
fn reordered_heaps_through_batches() {
    on_session_thread(reordered_heaps_through_batches_inner);
}

/// A modelled heap whose later rows went into earlier pages' free space: read in heap order
/// by the statement's thread, its rows go to the workers a fill at a time and through the
/// batch kernels, as a table's stored in order do.
fn reordered_heaps_through_batches_inner() {
    use pg_engine::exec::parscan::{LIST_FILL_ROWS, VECTOR_ROWS, without_vectors};
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE r (id int, g int, x numeric(10, 2), d date, t text, pad text); \
         INSERT INTO r SELECT i, i % 23, (i % 4000) / 40.0, date '2024-01-01' + i % 150, 'r' || (i % 300), repeat('x', 96) \
         FROM generate_series(1, 90000) i; \
         DELETE FROM r WHERE id % 3 = 0",
    )
    .unwrap();
    s.query("VACUUM r").unwrap();
    s.query(
        "INSERT INTO r SELECT i, i % 23, CASE WHEN i % 17 = 0 THEN NULL ELSE (i % 4000) / 40.0 END, \
         CASE WHEN i % 19 = 0 THEN NULL ELSE date '2024-01-01' + i % 150 END, 'r' || (i % 300), repeat('x', 96) \
         FROM generate_series(90001, 120000) i; \
         CREATE TABLE q (k int PRIMARY KEY, w int); INSERT INTO q SELECT k, k % 4 FROM generate_series(0, 15) k; \
         ANALYZE r; ANALYZE q",
    )
    .unwrap();
    // Reordered heaps below 8 MB stay serial; padding makes these workers exercise
    // PlacedFill and the column batches while the row count stays within the model cap.
    assert_eq!(out(&mut s, "SELECT pg_relation_size('r') >= 8 * 1024 * 1024"), ["[Bool(true)]"]);
    let run = |s: &mut Session| -> Vec<Vec<String>> { REORDERED_QUERIES.iter().map(|q| out(s, q)).collect() };
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    let serial = run(&mut s);
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let started = pg_engine::exec::parscan::started();
    let before = VECTOR_ROWS.load(std::sync::atomic::Ordering::Relaxed);
    let list_before = LIST_FILL_ROWS.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(out(&mut s, REORDERED_QUERIES[1]), serial[1]);
    assert!(pg_engine::exec::parscan::started() > started, "reordered heap ran in workers");
    assert!(LIST_FILL_ROWS.load(std::sync::atomic::Ordering::Relaxed) > list_before, "reordered source supplied rows");
    assert!(VECTOR_ROWS.load(std::sync::atomic::Ordering::Relaxed) > before, "rows went through column batches");
    let parallel = run(&mut s);
    let rows = without_vectors(|| run(&mut s));
    for (((q, a), b), c) in REORDERED_QUERIES.iter().zip(&serial).zip(&parallel).zip(&rows) {
        assert_eq!(a, b, "{q}");
        assert_eq!(c, b, "{q}: column batches");
    }
    assert!(serial[2].len() > 10, "{:?}", serial[2]);
    // An aggregation that shows no order of its rows has them as stored, none put in heap
    // order first; one that does (a float's sum, an error raised by a row) still has.
    for (q, listed) in [
        ("SELECT count(*) FROM r", false),
        ("SELECT count(x), sum(g), avg(id), sum(x), min(d), max(id) FROM r WHERE g < 20 AND d > date '2024-02-01'", false),
        ("SELECT sum(x::float8) FROM r", true),
        ("SELECT sum(id / (g + 1)) FROM r", true),
        ("SELECT count(*) FROM r WHERE id % 7 = 3", true),
    ] {
        s.query("SET max_parallel_workers_per_gather = 0").unwrap();
        let want = out(&mut s, q);
        s.query("SET max_parallel_workers_per_gather = 2").unwrap();
        let before = LIST_FILL_ROWS.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(out(&mut s, q), want, "{q}");
        assert_eq!(LIST_FILL_ROWS.load(std::sync::atomic::Ordering::Relaxed) > before, listed, "{q}");
    }
}

/// `t_pkey`'s idx_scan, idx_tup_read, idx_tup_fetch, and the table's idx_tup_fetch.
fn ios_stats(s: &mut Session) -> [i64; 4] {
    probe_stats(s, "t_pkey")
}

fn probe_stats(s: &mut Session, index: &str) -> [i64; 4] {
    out(s, "SELECT pg_stat_force_next_flush()");
    let r = out(
        s,
        &format!("SELECT i.idx_scan, i.idx_tup_read, i.idx_tup_fetch, t.idx_tup_fetch FROM pg_stat_user_indexes i \
         JOIN pg_stat_user_tables t USING (relid) WHERE i.indexrelname = '{index}'"),
    );
    let n: Vec<i64> = r[0].split("Int8(").skip(1).map(|x| x[..x.find(')').unwrap()].parse().unwrap()).collect();
    [n[0], n[1], n[2], n[3]]
}

fn delta(a: [i64; 4], b: [i64; 4]) -> [i64; 4] {
    [b[0] - a[0], b[1] - a[1], b[2] - a[2], b[3] - a[3]]
}

#[test]
fn modelled_index_group_stream() {
    on_session_thread(|| {
        use pg_engine::exec::scan::PAR_INDEX_WORKERS;
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        // Keys interleaved in the heap. Groups span multiple batches.
        s.query(
            "CREATE TABLE t (k int, id int, v numeric, PRIMARY KEY(k, id)); \
             INSERT INTO t SELECT i % 23, i, CASE WHEN i % 11 <> 0 THEN (i % 7) * 0.25 END FROM generate_series(1, 12000) i; \
             CREATE TABLE u (i int); INSERT INTO u SELECT i FROM generate_series(0, 999) i",
        )
        .unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query(
            "ANALYZE u; SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_hashagg = off; \
             SET enable_mergejoin = off; SET enable_nestloop = off; SET min_parallel_index_scan_size = 0; \
             SET max_parallel_workers_per_gather = 0",
        )
        .unwrap();
        let q = "SELECT i FROM u WHERE i IN (SELECT k FROM t GROUP BY k HAVING sum(v) > 356) ORDER BY i";
        let limited = "SELECT k, sum(v) FROM t GROUP BY k ORDER BY k LIMIT 1";
        let read = |s: &mut Session, sql: &str| {
            let a = ios_stats(s);
            (out(s, sql), delta(a, ios_stats(s)))
        };
        let serial = read(&mut s, q);
        let first = read(&mut s, limited);
        // PostgreSQL 18.6 reads the first entry of the second group before LIMIT stops it.
        assert_eq!(serial.0, [0, 1, 2, 4, 9, 13, 16, 17, 18].map(|i| format!("[Int4({i})]")));
        assert_eq!(serial.1, [1, 12000, 12000, 12000]);
        assert_eq!(first.1, [1, 522, 522, 522]);
        s.query("SET max_parallel_workers_per_gather = 2").unwrap();
        let workers = || PAR_INDEX_WORKERS.with(|v| v.get());
        let before = workers();
        assert_eq!(read(&mut s, q), serial);
        assert_eq!(workers(), before + 1, "{:?}", out(&mut s, &format!("EXPLAIN {q}")));
        // Fewer cuts put several groups in each chunk, with runs crossing batches.
        pg_engine::exec::parscan::with_chunks_per_worker(2, || assert_eq!(read(&mut s, q), serial));
        assert_eq!(workers(), before + 2);
        assert_eq!(read(&mut s, limited), first);
        assert_eq!(workers(), before + 2, "stopped early");
        s.query("UPDATE t SET v = v + 1 WHERE k = 0 AND id = 23").unwrap();
        assert_eq!(out(&mut s, q), serial.0);
        assert_eq!(workers(), before + 2, "prunable page");
    });
}

#[test]
fn modelled_index_only_hash_probe() {
    on_session_thread(|| {
        use pg_engine::exec::scan::PAR_INDEX_WORKERS;
        let dir = tempfile::tempdir().unwrap();
        let engine = open_tenth(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE t(k int, id int, v int, pad text, PRIMARY KEY(k,id)) WITH (fillfactor=75); \
             INSERT INTO t SELECT i%503, i, i%7, repeat('x',100) FROM generate_series(1,12000) i; \
             CREATE TABLE u(k int,z int); INSERT INTO u SELECT i, i%5 FROM generate_series(1,47) i; \
             CREATE TABLE x(id int, label varchar(100)); INSERT INTO x VALUES(7,'bad'),(17,'bad'),(23,'skip')",
        ).unwrap();
        s.query("VACUUM (ANALYZE) t").unwrap();
        s.query(
            "ANALYZE u; SET enable_seqscan=off; SET enable_bitmapscan=off; \
             SET enable_mergejoin=off; SET enable_nestloop=off; SET min_parallel_index_scan_size=0; \
             SET max_parallel_workers_per_gather=2",
        ).unwrap();
        let q = "SELECT u.z, count(DISTINCT t.id) FROM t JOIN u ON t.k=u.k \
                 WHERE t.id NOT IN (SELECT id FROM x WHERE label LIKE '%bad%') GROUP BY u.z ORDER BY 1";
        let workers = || PAR_INDEX_WORKERS.with(|v| v.get());
        let before = workers();
        // Without stats on x, PostgreSQL sees the bad escape only
        // while checking the first index entry.
        let a = ios_stats(&mut s);
        assert_eq!(s.query(&q.replace("%bad%", r"%b\")).unwrap_err().code, "22025");
        assert_eq!(delta(a, ios_stats(&mut s)), [1, 1, 0, 0]);
        s.query("ANALYZE x").unwrap();
        let a = ios_stats(&mut s);
        // PostgreSQL 18.6 counts even entries whose probe has no match.
        let expected = [216, 240, 238, 216, 216].into_iter().enumerate()
            .map(|(i, n)| format!("[Int4({i}), Int8({n})]")).collect::<Vec<_>>();
        assert_eq!(out(&mut s, q), expected);
        assert_eq!(delta(a, ios_stats(&mut s)), [1, 12000, 0, 0]);
        assert_eq!(workers(), before + 1, "{:?}", out(&mut s, &format!("EXPLAIN {q}")));
        s.query("INSERT INTO x VALUES(NULL,'bad')").unwrap();
        assert!(out(&mut s, q).is_empty());
        assert_eq!(workers(), before + 2);
        s.query("DELETE FROM x WHERE id IS NULL; UPDATE t SET v=42 WHERE id=1").unwrap();
        assert_eq!(out(&mut s, q), expected);
        assert_eq!(workers(), before + 2, "page no longer all-visible");
    });
}

#[test]
fn modelled_index_only_counts() {
    on_session_thread(modelled_index_only_counts_inner);
}

/// An aggregation's index-only scan of a modelled heap read in parallel (`sizing::IosVis`):
/// each entry on a page the visibility map marks all-visible read from the index alone,
/// one on a page that isn't a heap fetch, as PostgreSQL 18.6 takes them. The counts and
/// statistics are 18.6's on the same table (recorded there: `SELECT count(*)` after VACUUM,
/// after an UPDATE of 200 rows, and with 100 rows updated by another session after the
/// scan's snapshot and before it read an entry, a cursor's scan in 18.6). idx_tup_read counts
/// the entries of versions the scan doesn't see too, as 18.6's index scan returns them: the
/// new entries of those updates that weren't HOT (+84), from the btree model (`Kills`).
fn modelled_index_only_counts_inner() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL, pad text); \
         INSERT INTO t SELECT g, g % 97, repeat('x', 100) FROM generate_series(1, 200000) g",
    )
    .unwrap();
    s.query("VACUUM (ANALYZE) t").unwrap();
    s.query(
        "SET enable_seqscan = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 2; \
         SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_index_scan_size = 0",
    )
    .unwrap();
    let count = "SELECT count(*) FROM t";
    assert!(out(&mut s, &format!("EXPLAIN {count}")).iter().any(|l| l.contains("Parallel Index Only Scan using t_pkey")));
    // Every page all-visible: from the index alone, in the workers.
    let (a, made, started) = (ios_stats(&mut s), ROWS_FROM_INDEX_ENTRIES.load(Relaxed), pg_engine::exec::parscan::started());
    assert_eq!(out(&mut s, count), ["[Int8(200000)]"]);
    assert_eq!(delta(a, ios_stats(&mut s)), [1, 200000, 0, 0]);
    assert!(pg_engine::exec::parscan::started() > started && ROWS_FROM_INDEX_ENTRIES.load(Relaxed) >= made + 200000);
    // 200 rows updated, their pages and their new versions' not all-visible: the entries
    // there fetched (EXPLAIN ANALYZE's scan first, a row at a time, as in 18.6's run).
    s.query("UPDATE t SET v = v + 1 WHERE id % 1000 = 7").unwrap();
    out(&mut s, &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {count}"));
    let a = ios_stats(&mut s);
    assert_eq!(out(&mut s, count), ["[Int8(200000)]"]);
    assert_eq!(delta(a, ios_stats(&mut s)), [1, 200000, 11616, 11616]);
    // The scan begun (its snapshot taken, its chunks started), another session updates 100
    // rows before it reads an entry: the pages those rows were on and the pages their new
    // versions went to are fetched as the scan reaches them; it returns its snapshot's rows.
    s.query("VACUUM t").unwrap();
    s.query("SET max_parallel_workers_per_gather = 1").unwrap();
    let a = ios_stats(&mut s);
    let reached = pg_engine::exec::parscan::pause_index_only();
    let e = engine.clone();
    let scan = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            pg_engine::stack::set_limit(60 << 20);
            pg_engine::exec::sizing::with_max_versions(400_000, || {
                let mut s = e.connect(2, "postgres", "postgres", "t").unwrap();
                s.query(
                    "SET enable_seqscan = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 1; \
                     SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_index_scan_size = 0",
                )
                .unwrap();
                out(&mut s, "SELECT count(*) FROM t")
            })
        })
        .unwrap();
    let paused = reached.recv_timeout(Duration::from_secs(120));
    // (By a sequential scan, as in 18.6's run: no index statistics of its own.)
    s.query("SET enable_seqscan = on").unwrap();
    s.query("SET enable_indexscan = off").unwrap();
    s.query("UPDATE t SET v = v + 1 WHERE id % 1000 = 7 AND id > 100000").unwrap();
    pg_engine::exec::parscan::resume_index_only();
    paused.expect("the scan stopped before its entries");
    assert_eq!(scan.join().unwrap(), ["[Int8(200000)]"]);
    assert_eq!(delta(a, ios_stats(&mut s)), [1, 200084, 4888, 4888]);
}

#[test]
fn serial_index_only_aggregation_reads_inline() {
    on_session_thread(serial_index_only_inline_inner);
}

/// With workers off, an aggregation's index-only scan of a modelled heap reads its entries on
/// the executor's thread by the workers' code (`ParScan::start_inline`, one chunk in index
/// order): the counts and statistics are the row-at-a-time path's (EXPLAIN ANALYZE's run),
/// 18.6's after an UPDATE (`modelled_index_only_counts`' table), and the same under the transaction's own
/// DELETE; a streamed grouping, whose output shows the rows' order, is the one over the same scan read a row
/// at a time.
fn serial_index_only_inline_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL, pad text); \
         INSERT INTO t SELECT g, g % 97, repeat('x', 100) FROM generate_series(1, 200000) g; \
         CREATE TABLE u (id int, k int); \
         INSERT INTO u SELECT g, (g * 7919) % 5000 FROM generate_series(1, 100000) g; CREATE INDEX u_k ON u (k)",
    )
    .unwrap();
    s.query("VACUUM (ANALYZE) t").unwrap();
    s.query("VACUUM (ANALYZE) u").unwrap();
    s.query("SET enable_seqscan = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 0").unwrap();
    let count = "SELECT count(*) FROM t";
    let plan = out(&mut s, &format!("EXPLAIN {count}"));
    assert!(plan.iter().any(|l| l.contains("Index Only Scan using t_pkey") && !l.contains("Parallel")), "{plan:?}");
    let inline = || pg_engine::exec::parscan::inline_started();
    let analyzed = format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {count}");
    // Every page all-visible.
    let (a, i) = (ios_stats(&mut s), inline());
    assert_eq!(out(&mut s, count), ["[Int8(200000)]"]);
    assert_eq!(delta(a, ios_stats(&mut s)), [1, 200000, 0, 0]);
    assert!(inline() > i, "read inline");
    // 200 rows updated: EXPLAIN ANALYZE's scan first, a row at a time, as in 18.6's run; then
    // this one fetches the entries on pages still not all-visible, as 18.6's does.
    s.query("UPDATE t SET v = v + 1 WHERE id % 1000 = 7").unwrap();
    out(&mut s, &analyzed);
    let a = ios_stats(&mut s);
    assert_eq!(out(&mut s, count), ["[Int8(200000)]"]);
    assert_eq!(delta(a, ios_stats(&mut s)), [1, 200000, 11616, 11616]);
    // The transaction's own DELETE: the same counts as the row-at-a-time scan's.
    s.query("BEGIN; DELETE FROM t WHERE id % 1000 = 9").unwrap();
    let a = ios_stats(&mut s);
    out(&mut s, &analyzed);
    let b = ios_stats(&mut s);
    let i = inline();
    assert_eq!(out(&mut s, count), ["[Int8(199800)]"]);
    assert!(inline() > i, "read inline");
    assert_eq!(delta(b, ios_stats(&mut s)), delta(a, b), "as the row-at-a-time scan counts");
    s.query("ROLLBACK").unwrap();
    // A grouping streamed over u_k: its groups come in the scan's order (5,000 of them, the rows
    // inserted out of key order), read inline and a row at a time (below an OFFSET). (u_k's range
    // is under 512 kB stored.)
    s.query("SET min_parallel_index_scan_size = 0; SET enable_hashagg = off").unwrap();
    let groups = "SELECT k, count(*) FROM u GROUP BY k";
    let plan = out(&mut s, &format!("EXPLAIN {groups}"));
    assert!(plan.iter().any(|l| l.contains("GroupAggregate")) && plan.iter().any(|l| l.contains("Index Only Scan using u_k")), "{plan:?}");
    let i = inline();
    let fast = out(&mut s, groups);
    assert!(inline() > i, "read inline");
    assert_eq!(fast.len(), 5000);
    assert_eq!(fast, out(&mut s, "SELECT k, count(*) FROM (SELECT k FROM u ORDER BY k OFFSET 0) s GROUP BY k"));
}

#[test]
fn serial_distinct_over_index_only_reads_inline() {
    on_session_thread(serial_distinct_inline_inner);
}

/// A plain DISTINCT over a modelled heap's index-only scan in its keys' order (a Unique, no Sort)
/// reads through the parts path as a grouping (`AggNode::parts_for_distinct`), inline with workers
/// off: its rows, NULL's group among them, are the Unique's read a row at a time (below an OFFSET),
/// in the same order. Refused, as before: over a join, on a table past the model, and on a key
/// under a nondeterministic collation (the parts would group its bytes).
fn serial_distinct_inline_inner() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)").unwrap();
    s.query(
        "CREATE TABLE d (id int, n int, c text COLLATE ci, t text); \
         INSERT INTO d SELECT g, CASE WHEN g % 997 = 0 THEN NULL ELSE (g * 7919) % 5000 END, \
           CASE g % 2 WHEN 0 THEN 'abc' ELSE 'ABC' END, 'v' || ((g * 7919) % 5001) FROM generate_series(1, 100000) g; \
         CREATE INDEX d_n ON d (n); CREATE INDEX d_c ON d (c); CREATE INDEX d_t ON d (t); CREATE TABLE j (n int PRIMARY KEY); \
         INSERT INTO j SELECT g FROM generate_series(0, 4999) g",
    )
    .unwrap();
    s.query("VACUUM (ANALYZE) d").unwrap();
    s.query("VACUUM (ANALYZE) j").unwrap();
    s.query(
        "SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_hashagg = off; \
         SET max_parallel_workers_per_gather = 0; SET min_parallel_index_scan_size = 0",
    )
    .unwrap();
    let inline = || pg_engine::exec::parscan::inline_started();
    let distinct = "SELECT DISTINCT n FROM d";
    let plan = out(&mut s, &format!("EXPLAIN {distinct}"));
    assert!(plan.iter().any(|l| l.contains("Unique")) && plan.iter().any(|l| l.contains("Index Only Scan using d_n")), "{plan:?}");
    let i = inline();
    let fast = out(&mut s, distinct);
    assert!(inline() > i, "read inline");
    assert_eq!(fast.len(), 5001, "5,000 values and NULL's group");
    assert_eq!(fast, out(&mut s, "SELECT DISTINCT n FROM (SELECT n FROM d ORDER BY n OFFSET 0) s"));
    // A text key (its groups' order the index's, not the hash table's), inline too.
    let i = inline();
    let t = out(&mut s, "SELECT DISTINCT t FROM d");
    assert!(inline() > i, "read inline");
    assert_eq!(t.len(), 5001);
    assert_eq!(t, out(&mut s, "SELECT DISTINCT t FROM (SELECT t FROM d ORDER BY t OFFSET 0) s"));
    // A DISTINCT whose input isn't in its keys' order (a Sort below the Unique) keeps the Unique's
    // own path: its rows as the sorted rows give them.
    let i = inline();
    let sorted = out(&mut s, "SELECT DISTINCT n % 7 FROM d");
    let after = inline();
    assert_eq!(sorted, out(&mut s, "SELECT DISTINCT x FROM (SELECT n % 7 AS x FROM d ORDER BY 1 OFFSET 0) s"));
    assert_eq!(after, i, "refused");
    // Refused: over a join, and on a key under a nondeterministic collation.
    let i = inline();
    let joined = out(&mut s, "SELECT DISTINCT d.n FROM d JOIN j ON j.n = d.n");
    assert_eq!(joined.len(), 5000);
    let ci = out(&mut s, "SELECT DISTINCT c FROM d");
    assert_eq!(ci.len(), 1, "{ci:?}");
    assert_eq!(inline(), i, "refused");
    // Refused: a table past the model.
    pg_engine::exec::sizing::with_max_versions(5000, || {
        s.query("CREATE TABLE e (n int); INSERT INTO e SELECT g % 3000 FROM generate_series(1, 20000) g; CREATE INDEX e_n ON e (n)").unwrap();
        s.query("VACUUM (ANALYZE) e").unwrap();
        let i = inline();
        let rows = out(&mut s, "SELECT DISTINCT n FROM e");
        assert_eq!(inline(), i, "refused");
        assert_eq!(rows.len(), 3000);
        assert_eq!(rows, out(&mut s, "SELECT DISTINCT n FROM (SELECT n FROM e ORDER BY n OFFSET 0) s"));
    });
}

#[test]
fn an_index_only_count_tests_the_pages_at_each_fill() {
    on_session_thread(index_only_count_per_fill_inner);
}

/// A count(*) through a modelled heap's index-only scan read in parallel counts its entries
/// without making them while every page is all-visible (`IndexChunk::fill_count`), and asks at
/// each fill: another session's update between two fills of the scan makes pages not
/// all-visible, and the fills after it count the fetches of their entries on those pages by
/// key (`sizing::IosVis`), never more than a scan from the start would. The count is the
/// scan's snapshot's.
fn index_only_count_per_fill_inner() {
    use pg_engine::exec::parscan::ROWS_COUNTED_FROM_INDEX;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL, pad text); \
         INSERT INTO t SELECT g, g % 97, repeat('x', 100) FROM generate_series(1, 200000) g",
    )
    .unwrap();
    s.query("VACUUM (ANALYZE) t").unwrap();
    let sets = "SET enable_seqscan = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 1; \
                SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_index_scan_size = 0";
    s.query(sets).unwrap();
    let count = "SELECT count(*) FROM t";
    assert!(out(&mut s, &format!("EXPLAIN {count}")).iter().any(|l| l.contains("Parallel Index Only Scan using t_pkey")));
    // Every page all-visible: the entries counted, not made, no fetch.
    let (a, c0) = (ios_stats(&mut s), ROWS_COUNTED_FROM_INDEX.load(Relaxed));
    assert_eq!(out(&mut s, count), ["[Int8(200000)]"]);
    assert_eq!(delta(a, ios_stats(&mut s)), [1, 200000, 0, 0]);
    assert!(ROWS_COUNTED_FROM_INDEX.load(Relaxed) > c0, "no entry counted without being made");
    // The scan stopped after 8 fills; another session updates rows all over the table; the
    // fills after it fetch the entries on the pages that are no longer all-visible.
    let (a, c0) = (ios_stats(&mut s), ROWS_COUNTED_FROM_INDEX.load(Relaxed));
    let reached = pg_engine::exec::parscan::pause_index_only_after(8);
    let e = engine.clone();
    let scan = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            pg_engine::stack::set_limit(60 << 20);
            pg_engine::exec::sizing::with_max_versions(400_000, || {
                let mut s = e.connect(2, "postgres", "postgres", "t").unwrap();
                s.query(sets).unwrap();
                out(&mut s, count)
            })
        })
        .unwrap();
    let paused = reached.recv_timeout(Duration::from_secs(120));
    let counted = ROWS_COUNTED_FROM_INDEX.load(Relaxed) - c0;
    s.query("SET enable_seqscan = on; SET enable_indexscan = off").unwrap();
    s.query("UPDATE t SET v = v + 1 WHERE id % 1000 = 7").unwrap();
    pg_engine::exec::parscan::resume_index_only();
    paused.expect("the scan stopped between two fills");
    assert_eq!(scan.join().unwrap(), ["[Int8(200000)]"]);
    let d = delta(a, ios_stats(&mut s));
    assert!(counted > 0, "no fill before the pause counted its entries");
    assert!(d[2] > 0 && d[2] == d[3], "no fetch after the pages changed: {d:?}");
    // (A scan from the start now: every entry on those pages fetched.)
    s.query("SET enable_seqscan = off; SET enable_indexscan = on").unwrap();
    let a = ios_stats(&mut s);
    assert_eq!(out(&mut s, count), ["[Int8(200000)]"]);
    let whole = delta(a, ios_stats(&mut s));
    assert!(d[2] <= whole[2], "{d:?} fetched mid-scan, {whole:?} from the start");
}

/// A sort reads its scan's chunks on the session's thread, each row made of the columns the
/// projection below the sort reads (`nodes::read_in_chunks`), and so does an aggregation that
/// reads its rows one by one: the rows the serial scan gives, in its order, so rows of equal
/// keys leave the sort as they did (sorted in memory and merged from runs), a float sum adds
/// in the same order, and the scan is counted as the serial one's. Tables stored in heap order
/// and not (updated; rows put in freed space), modelled and past the model, with workers on
/// and off.
#[test]
fn a_sort_reads_its_scans_chunks_in_the_serial_scans_order() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            pg_engine::stack::set_limit(60 << 20);
            pg_engine::exec::sizing::with_max_versions(30_000, sorts_over_chunks)
        })
        .unwrap()
        .join()
        .unwrap();
}

fn sorts_over_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let make = |s: &mut Session, name: &str, rows: usize| {
        s.query(&format!("CREATE TABLE {name} (id int, k int, f float8, d date, b bool, t text, pad text)")).unwrap();
        s.query(&format!(
            "INSERT INTO {name} SELECT i, CASE WHEN i % 53 = 0 THEN NULL ELSE (i * 7919) % 40 END, \
             CASE WHEN i % 61 = 0 THEN 'NaN'::float8 WHEN i % 67 = 0 THEN '-0'::float8 ELSE ((i % 9) / 4.0)::float8 END, \
             DATE '2020-01-01' + (i % 5), i % 3 = 0, 't' || (i % 7), repeat('p', 40) FROM generate_series(1, {rows}) i"
        ))
        .unwrap();
    };
    // In heap order; updated (new versions at the end and in other pages); rows deleted,
    // the space vacuumed and filled again; past the model; past the model and updated.
    make(&mut s, "st_plain", 20000);
    make(&mut s, "st_updated", 20000);
    s.query("UPDATE st_updated SET k = k + 1 WHERE id % 10 = 3").unwrap();
    make(&mut s, "st_filled", 20000);
    s.query("DELETE FROM st_filled WHERE id % 7 = 2 AND id < 9000").unwrap();
    s.query("VACUUM st_filled").unwrap();
    s.query("INSERT INTO st_filled SELECT i, i % 40, i % 5, DATE '2021-01-01', true, 'new', 'p' FROM generate_series(20001, 21500) i").unwrap();
    make(&mut s, "st_big", 45000);
    make(&mut s, "st_big_updated", 45000);
    s.query("UPDATE st_big_updated SET k = k + 1 WHERE id % 10 = 3").unwrap();
    for t in ["st_plain", "st_updated", "st_filled", "st_big", "st_big_updated"] {
        s.query(&format!("ANALYZE {t}")).unwrap();
    }
    let sorts = [
        "SELECT k FROM {t} ORDER BY k",
        "SELECT k, id FROM {t} ORDER BY k",
        "SELECT id FROM {t} ORDER BY k % 10, f DESC",
        "SELECT id, t FROM {t} ORDER BY f, k DESC NULLS LAST",
        "SELECT id FROM {t} ORDER BY d DESC, b",
        "SELECT id, k FROM {t} ORDER BY b DESC, k NULLS FIRST",
        "SELECT id FROM {t} ORDER BY t",
        "SELECT id, k FROM {t} ORDER BY k LIMIT 30 OFFSET 700",
        "SELECT id FROM {t} ORDER BY k % 4 OFFSET 19990",
        "SELECT count(*), sum(r * (id % 11)) FROM (SELECT id, row_number() OVER (PARTITION BY k % 5 ORDER BY f) AS r FROM {t}) w",
        // (Aggregations that read their rows one by one, in the scan's order.)
        "SELECT k % 7, count(*), sum(id / 7.0::float8), md5(string_agg(id::text, ',')) FROM {t} GROUP BY 1",
        "SELECT sum(id / 7.0::float8), md5(string_agg(t || id, ',')), max(d) FROM {t}",
    ];
    let stat = |s: &mut Session, t: &str| {
        out(s, "SELECT pg_stat_force_next_flush()");
        out(s, &format!("SELECT seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname = '{t}'")).join(",")
    };
    let mut inline = Vec::new();
    for workers in [0, 2] {
        for mem in ["4MB", "64kB"] {
            s.query(&format!("SET max_parallel_workers_per_gather = {workers}; SET work_mem = '{mem}'")).unwrap();
            for t in ["st_plain", "st_updated", "st_filled", "st_big", "st_big_updated"] {
                for q in sorts {
                    let q = q.replace("{t}", t);
                    let before = stat(&mut s, t);
                    let serial = pg_engine::exec::parscan::without_serial_inline(|| out(&mut s, &q));
                    let between = stat(&mut s, t);
                    let started = pg_engine::exec::parscan::inline_started();
                    let chunks = out(&mut s, &q);
                    if pg_engine::exec::parscan::inline_started() > started {
                        inline.push(format!("{workers} {mem} {q}"));
                    }
                    assert_eq!(serial, chunks, "{q} (workers {workers}, work_mem {mem})");
                    let n = |st: &str| -> Vec<i64> { st.split(['(', ')']).filter_map(|x| x.parse().ok()).collect() };
                    let (a, b, c) = (n(&before), n(&between), n(&stat(&mut s, t)));
                    let delta = |x: &[i64], y: &[i64]| x.iter().zip(y).map(|(x, y)| y - x).collect::<Vec<_>>();
                    assert_eq!(delta(&a, &b), delta(&b, &c), "{q}: the scan's statistics (workers {workers}, work_mem {mem})");
                }
            }
        }
    }
    // The sorts of the tables whose stored order is the serial scan's took the chunks, with
    // workers on and off.
    eprintln!("read in chunks: {inline:#?}");
    for must in [
        "0 4MB SELECT k FROM st_plain ORDER BY k",
        "2 64kB SELECT k FROM st_plain ORDER BY k",
        "0 64kB SELECT id FROM st_big ORDER BY k % 10, f DESC",
        "2 4MB SELECT id FROM st_big ORDER BY k % 10, f DESC",
        "0 4MB SELECT k % 7, count(*), sum(id / 7.0::float8), md5(string_agg(id::text, ',')) FROM st_big GROUP BY 1",
        "2 4MB SELECT sum(id / 7.0::float8), md5(string_agg(t || id, ',')), max(d) FROM st_plain",
    ] {
        assert!(inline.iter().any(|q| q == must), "{must}: not read in chunks; those were {inline:#?}");
    }
}

#[test]
fn an_index_runs_rows_are_taken_again() {
    on_session_thread(an_index_runs_rows_are_taken_again_inner);
}

/// Counts by an index's key read index-only take each run of one key's entries after its
/// first again, undecoded (`Partials::repeat_last`), and group as the sequential scan does
/// (NULL keys, count of the key), serially and in parallel. (Only the serial scan is asked
/// whether the path ran: with workers, the full suite under load has seen a run of it take
/// none, unmutated, so that count isn't fixed.)
fn an_index_runs_rows_are_taken_again_inner() {
    use pg_engine::exec::partial::ROWS_REPEATED;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE r (id int, m int); \
         INSERT INTO r SELECT g, CASE WHEN g % 50 = 0 THEN NULL ELSE g % 997 END FROM generate_series(1, 100000) g; \
         CREATE INDEX r_m ON r (m)",
    )
    .unwrap();
    s.query("VACUUM (ANALYZE) r").unwrap();
    let q = "SELECT m, count(*), count(m) FROM r GROUP BY m ORDER BY m";
    s.query("SET enable_indexonlyscan = off; SET enable_indexscan = off; SET enable_bitmapscan = off").unwrap();
    let want = out(&mut s, q);
    s.query("RESET enable_indexonlyscan; RESET enable_indexscan; SET enable_seqscan = off").unwrap();
    let pars = [
        "SET max_parallel_workers_per_gather = 0",
        "SET max_parallel_workers_per_gather = 2; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; \
         SET min_parallel_index_scan_size = 0",
    ];
    for par in pars {
        s.query(par).unwrap();
        let plan = out(&mut s, &format!("EXPLAIN {q}"));
        assert!(plan.iter().any(|l| l.contains("Index Only Scan using r_m")), "{par}: {plan:?}");
        let r0 = ROWS_REPEATED.load(Relaxed);
        assert_eq!(out(&mut s, q), want, "{par}");
        if !par.contains("= 2") {
            assert!(ROWS_REPEATED.load(Relaxed) > r0, "{par}: no row taken again");
        }
    }
    // (The golden a352_ios_runs's small tables: under min_parallel_index_scan_size = 0 their
    // scans aggregate in parts too, so its rows reach the shortcut; else its rows test nothing.)
    s.query(
        "CREATE TABLE r2 (id int, m int); INSERT INTO r2 SELECT g, g % 7 FROM generate_series(1, 3000) g; \
         CREATE INDEX r2_m ON r2 (m)",
    )
    .unwrap();
    s.query("VACUUM (ANALYZE) r2").unwrap();
    s.query("SET max_parallel_workers_per_gather = 0; SET min_parallel_index_scan_size = 0").unwrap();
    let q = "SELECT m, count(*) FROM r2 GROUP BY m ORDER BY m";
    assert!(out(&mut s, &format!("EXPLAIN {q}")).iter().any(|l| l.contains("Index Only Scan using r2_m")));
    let r0 = ROWS_REPEATED.load(Relaxed);
    assert_eq!(out(&mut s, q).len(), 7);
    assert!(ROWS_REPEATED.load(Relaxed) > r0, "the golden's small scans don't reach the shortcut");
    // (Every row a group of its own: after 64 spans not repeated in a row the shortcut rests
    // for 4,096 rows, so 100,000 rows note about 1,500, not one each. Read serially: the count
    // is of the parts dropped on this thread, a worker's are dropped on the worker.)
    s.query("CREATE INDEX r_id ON r (id)").unwrap();
    s.query("VACUUM (ANALYZE) r").unwrap();
    let q = "SELECT id, count(*) FROM r GROUP BY id ORDER BY id";
    s.query("SET enable_indexonlyscan = off; SET enable_indexscan = off; SET enable_bitmapscan = off; SET enable_seqscan = on").unwrap();
    let want = out(&mut s, q);
    s.query("RESET enable_indexonlyscan; RESET enable_indexscan; SET enable_seqscan = off; SET max_parallel_workers_per_gather = 0").unwrap();
    let plan = out(&mut s, &format!("EXPLAIN {q}"));
    assert!(plan.iter().any(|l| l.contains("Index Only Scan using r_id")) && !plan.iter().any(|l| l.contains("Gather")), "{plan:?}");
    let n0 = pg_engine::exec::partial::spans_noted();
    assert_eq!(out(&mut s, q), want);
    let noted = pg_engine::exec::partial::spans_noted() - n0;
    assert!(noted > 0 && noted < 5_000, "{noted} spans noted for 100,000 groups");
}

/// An index-only scan of a table past the heap model (`with_max_versions`, a scan with no
/// LP_DEAD marks to keep) makes its rows from its entries where they lie
/// (`ScanNode::next_plain_ios`) and its projection's columns itself (`ios_row`): the rows are
/// those of the same statements read by index scans, an inner side rescanned before its end (a
/// LATERAL's LIMIT) included; and the index's counters are `emit`'s: idx_tup_read a row, and
/// idx_tup_fetch a row once the heap isn't all-visible, as many as EXPLAIN ANALYZE's Heap
/// Fetches.
#[test]
fn a_plain_index_only_scan_makes_rows_from_its_entries() {
    use pg_engine::exec::scan::{IOS_PLAIN_BATCHES, IOS_PROJECTED};
    use std::sync::atomic::Ordering::Relaxed;
    pg_engine::exec::sizing::with_max_versions(500, || {
        let dir = tempfile::tempdir().unwrap();
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        for q in [
            "CREATE TABLE iop (id int, k int, t text) WITH (autovacuum_enabled = off)",
            "INSERT INTO iop SELECT g, g % 7, 'v' || g FROM generate_series(1, 3000) g",
            "CREATE INDEX iop_id ON iop (id)",
            "CREATE INDEX iop_k ON iop (k)",
            "CREATE TABLE ioo (v int)",
            "INSERT INTO ioo VALUES (3), (5), (5), (99)",
            "VACUUM ANALYZE iop",
            "ANALYZE ioo",
            "SET enable_seqscan = off",
            "SET enable_bitmapscan = off",
            "SET max_parallel_workers_per_gather = 0",
            "SET enable_hashjoin = off",
            "SET enable_mergejoin = off",
            "SET enable_material = off",
            "SET enable_memoize = off",
        ] {
            let r = out(&mut s, q);
            assert!(!r.iter().any(|l| l.starts_with("ERROR")), "{q}: {r:?}");
        }
        let queries = [
            "SELECT count(*) FROM (SELECT id FROM iop ORDER BY id OFFSET 0) s",
            "SELECT sum(id), min(id), max(id) FROM (SELECT id FROM iop ORDER BY id OFFSET 0) s",
            "SELECT id FROM iop ORDER BY id LIMIT 4 OFFSET 1500",
            "SELECT id FROM iop ORDER BY id DESC LIMIT 3",
            "SELECT id FROM iop WHERE id BETWEEN 100 AND 110 ORDER BY id",
            "SELECT o.v, x.k FROM ioo o, LATERAL (SELECT k FROM iop i WHERE i.k >= o.v ORDER BY k LIMIT 2) x ORDER BY 1, 2",
            "SELECT o.v, count(*) FROM ioo o JOIN iop i ON i.k = o.v GROUP BY o.v ORDER BY o.v",
            "SELECT o.v, (SELECT k FROM iop i WHERE i.k >= o.v ORDER BY k LIMIT 1) FROM ioo o ORDER BY 1",
            "SELECT o.v FROM ioo o WHERE NOT EXISTS (SELECT 1 FROM iop i WHERE i.k = o.v) ORDER BY 1",
        ];
        for q in queries {
            let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
            assert!(plan.contains("Index Only Scan"), "{q}: {plan}");
        }
        // (The anti join's inner side: rescanned in place, stopped at its first row for 3 and 5,
        // from its entries where they lie; none for 99.)
        let (b0, r0) = (IOS_PLAIN_BATCHES.load(Relaxed), pg_engine::exec::scan::INDEX_RESCANS.load(Relaxed));
        assert_eq!(out(&mut s, queries[8]), vec!["[Int4(99)]".to_string()]);
        let (b1, r1) = (IOS_PLAIN_BATCHES.load(Relaxed), pg_engine::exec::scan::INDEX_RESCANS.load(Relaxed));
        assert!(b1 > b0 && r1 > r0, "the inner side's batches {} and rescans {}", b1 - b0, r1 - r0);
        let (batches, projected) = (IOS_PLAIN_BATCHES.load(Relaxed), IOS_PROJECTED.load(Relaxed));
        let plain: Vec<Vec<String>> = queries.iter().map(|q| out(&mut s, q)).collect();
        assert!(IOS_PLAIN_BATCHES.load(Relaxed) > batches, "rows made from the entries where they lie");
        assert!(IOS_PROJECTED.load(Relaxed) > projected, "a projection's columns made by the scan");
        out(&mut s, "SET enable_indexonlyscan = off");
        let by_index: Vec<Vec<String>> = queries.iter().map(|q| out(&mut s, q)).collect();
        out(&mut s, "RESET enable_indexonlyscan");
        for ((q, a), b) in queries.iter().zip(&plain).zip(&by_index) {
            assert_eq!(a, b, "{q}");
            assert!(!a.is_empty() && !a.iter().any(|l| l.starts_with("ERROR")), "{q}: {a:?}");
        }
        // The counters, as "read fetch".
        let counts = |s: &mut Session| -> (i64, i64) {
            out(s, "SELECT pg_stat_force_next_flush()");
            let r = out(s, "SELECT format('%s %s', idx_tup_read, idx_tup_fetch) FROM pg_stat_user_indexes WHERE indexrelname = 'iop_id'");
            let text = r[0].split('"').nth(1).unwrap_or_else(|| panic!("{r:?}")).to_string();
            let mut n = text.split(' ').map(|x| x.parse::<i64>().unwrap());
            (n.next().unwrap(), n.next().unwrap())
        };
        let count = "SELECT count(*) FROM (SELECT id FROM iop ORDER BY id OFFSET 0) s";
        let before = counts(&mut s);
        assert_eq!(out(&mut s, count), vec!["[Int8(3000)]".to_string()]);
        let after = counts(&mut s);
        assert_eq!((after.0 - before.0, after.1 - before.1), (3000, 0), "all-visible: a tuple read a row, no fetch");
        out(&mut s, "UPDATE iop SET t = t || 'x' WHERE id % 500 = 0");
        let explained = out(&mut s, &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {count}")).join("\n");
        let fetches: i64 = explained
            .split("Heap Fetches: ")
            .nth(1)
            .and_then(|x| x.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|x| x.parse().ok())
            .unwrap_or_else(|| panic!("{explained}"));
        assert!(fetches > 0, "{explained}");
        let before = counts(&mut s);
        assert_eq!(out(&mut s, count), vec!["[Int8(3000)]".to_string()]);
        let after = counts(&mut s);
        assert_eq!((after.0 - before.0, after.1 - before.1), (3000, fetches), "not all-visible: EXPLAIN ANALYZE's fetches");
    });
}
