//! Random joins give the same rows whatever plan runs them.
//!
//! Each query joins two to five small tables (inner, outer, LATERAL, semi and anti joins,
//! constants on keys, two integer types) and mostly selects none of the columns it joins on: a
//! select list that has them hides a column read from the wrong place. It runs as the planner
//! likes, with one join method at a time, and against a twin that is evaluated plainly: each
//! equality written `x + 0 = y`, which no index, equivalence class or key order serves, by
//! nested loops over sequential scans. (The methods alone agree on a clause the planner lost.)
//!
//! `tools/random-joins.py` runs the same kind of queries, more of them, against PostgreSQL.

mod common;

use common::{engine_session, open_store};
use pg_engine::session::Session;
use pg_engine::types::Value;

/// A small generator (splitmix64): a seed's queries are the same everywhere.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn pick<'a, T: ?Sized>(&mut self, of: &[&'a T]) -> &'a T {
        of[self.below(of.len())]
    }
}

/// Name, rows and the types of `k` and `u`. Every table has `id` (a key but in `n0`), `k`
/// (repeated, with NULLs), `u` (each value of the ids once), `v` and `w`.
const TABLES: [(&str, usize, &str, &str); 7] = [
    ("t0", 40, "int", "int"),
    ("t1", 40, "int", "bigint"),
    ("t2", 90, "smallint", "int"),
    ("t3", 12, "int", "int"),
    ("t4", 400, "bigint", "int"),
    ("t5", 0, "int", "int"),
    ("n0", 30, "int", "int"),
];

fn load(s: &mut Session) {
    let mut q = |sql: &str| {
        s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    };
    for (i, (t, n, k, u)) in TABLES.into_iter().enumerate() {
        let pk = if t == "n0" { "" } else { " PRIMARY KEY" };
        q(&format!("CREATE TABLE {t} (id int{pk}, k {k}, u {u}, v text, w int)"));
        q(&format!(
            "INSERT INTO {t} SELECT g, CASE WHEN g % 7 <> 0 THEN (g * {}) % {} END, (g * 37) % {} + 1, \
             'v' || g % 9 || '_{t}', g * 10 + {i} FROM generate_series(1, {n}) g",
            3 + i,
            (n / 5).max(4),
            n.max(1),
        ));
    }
    q("CREATE INDEX t1_k ON t1 (k)");
    q("CREATE INDEX t2_k ON t2 (k)");
    q("CREATE INDEX t4_k ON t4 (k)");
    q("CREATE INDEX t0_u ON t0 (u, k)");
    q("CREATE INDEX t4_u ON t4 (u, k)");
    q("DELETE FROM t4 WHERE id % 50 = 0");
    q("CREATE VIEW vw AS SELECT a.id, a.k, a.u, b.v, a.w FROM t0 a LEFT JOIN t1 b ON a.u = b.id");
    for t in ["t0", "t1", "t2", "t3", "t4", "t5"] {
        q(&format!("VACUUM ANALYZE {t}"));
    }
}

/// A query being written; `~=` stands for each equality its plain twin writes `+ 0 =`.
struct Gen<'a> {
    r: &'a mut Rng,
    n: usize,
    /// Its items that are a table with a key, by alias.
    keyed: Vec<(String, &'static str)>,
}

impl Gen<'_> {
    fn key(&mut self) -> &'static str {
        self.r.pick(&["id", "id", "id", "id", "u", "u", "k"])
    }

    fn of(&mut self, a: &[String]) -> String {
        a[self.r.below(a.len())].clone()
    }

    fn col(&mut self, a: &[String]) -> String {
        let c = self.r.pick(&["w", "w", "w", "w", "v", "v", "v", "id", "k", "u"]);
        format!("{}.{c}", self.of(a))
    }

    fn constant(&mut self) -> usize {
        let most = [6, 11, 11, 40][self.r.below(4)];
        1 + self.r.below(most)
    }

    fn rel(&mut self) -> (String, String) {
        let a = format!("r{}", self.n);
        self.n += 1;
        let t = self.r.pick(&["t0", "t0", "t1", "t1", "t2", "t2", "t3", "t3", "t4", "n0", "vw", "t5"]);
        let item = match self.r.below(20) {
            0 => format!("(SELECT * FROM {t} WHERE id < {}) {a}", 5 + self.r.below(60)),
            1 => format!("(SELECT id, k, max(u) u, min(v) v, sum(w)::int w FROM {t} GROUP BY id, k) {a}"),
            2 => format!("(SELECT id, k, u, v, w FROM {t} UNION ALL SELECT id, k, u, v, w FROM t3) {a}"),
            3 => format!("(VALUES (1, 2, 3, 'x', 4), (11, 1, 11, 'y', 110), (NULL, NULL, 5, 'z', 6)) {a} (id, k, u, v, w)"),
            _ => {
                if t != "n0" && t != "vw" {
                    self.keyed.push((a.clone(), t));
                }
                format!("{t} {a}")
            }
        };
        (item, a)
    }

    fn on(&mut self, l: &[String], r: &[String], full: bool) -> String {
        let mut c = Vec::new();
        for first in [true, false] {
            if first && (full || self.r.chance(95)) || !first && self.r.chance(if full { 40 } else { 9 }) {
                c.push(format!("{}.{} ~= {}.{}", self.of(r), self.key(), self.of(l), self.key()));
            }
        }
        if !full && self.r.chance(10) {
            c.push(format!("{}.{} = {}", self.of(if self.r.0 & 1 == 0 { l } else { r }), self.key(), self.constant()));
        }
        if !full && self.r.chance(8) {
            c.push(format!("{}.w > {}.w", self.of(r), self.of(l)));
        }
        if !full && self.r.chance(6) {
            c.push(format!("({}.k IS NULL OR {}.u > {})", self.of(r), self.of(l), self.constant()));
        }
        if c.is_empty() { "true".into() } else { c.join(" AND ") }
    }

    fn tree(&mut self, m: usize) -> (String, Vec<String>) {
        if m == 1 {
            let (item, a) = self.rel();
            return (item, vec![a]);
        }
        let i = if self.r.chance(75) { m - 1 } else { 1 + self.r.below(m - 1) };
        let (l, mut la) = self.tree(i);
        let kind = self.r.pick(&["JOIN", "JOIN", "JOIN", "JOIN", "LEFT JOIN", "LEFT JOIN", "LEFT JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN"]);
        if m - i == 1 && matches!(kind, "JOIN" | "LEFT JOIN") && self.r.chance(8) {
            let a = format!("r{}", self.n);
            self.n += 1;
            let (o, k, t) = (self.of(&la), self.key(), self.r.pick(&["t0", "t1", "t2", "t4"]));
            let q = match self.r.below(2) {
                0 => format!("SELECT * FROM {t} x WHERE x.id ~= {o}.{k}"),
                _ => format!("SELECT count(*)::int id, min(k) k, max(u) u, min(v) v, sum(w)::int w FROM {t} x WHERE x.k ~= {o}.{k}"),
            };
            la.push(a.clone());
            return (format!("{l} {kind} LATERAL ({q}) {a} ON true"), la);
        }
        // (A table joined to itself on its key: elimination leaves one of the two.)
        if m - i == 1 && self.r.chance(14) {
            let of: Vec<_> = self.keyed.iter().filter(|(a, _)| la.contains(a)).cloned().collect();
            if !of.is_empty() {
                let (o, t) = of[self.r.below(of.len())].clone();
                let a = format!("r{}", self.n);
                self.n += 1;
                self.keyed.push((a.clone(), t));
                la.push(a.clone());
                return (format!("{l} JOIN {t} {a} ON {a}.id ~= {o}.id"), la);
            }
        }
        // (The same as a side of its own, below whatever outer join takes it.)
        let (r, ra) = if m - i == 2 && self.r.chance(40) {
            let (t, a, b) = (self.r.pick(&["t0", "t1", "t2", "t4"]), format!("r{}", self.n), format!("r{}", self.n + 1));
            self.n += 2;
            self.keyed.extend([(a.clone(), t), (b.clone(), t)]);
            (format!("{t} {a} JOIN {t} {b} ON {b}.id ~= {a}.id"), vec![a, b])
        } else {
            self.tree(m - i)
        };
        let r = if m - i > 1 { format!("({r})") } else { r };
        let on = self.on(&la, &ra, kind == "FULL JOIN");
        la.extend(ra);
        (format!("{l} {kind} {r} ON {on}"), la)
    }

    fn query(&mut self) -> String {
        let m = [2, 3, 3, 3, 4, 4, 5][self.r.below(7)];
        let (from, a) = self.tree(m);
        let mut w = Vec::new();
        if self.r.chance(75) {
            w.push(format!("{}.{} = {}", self.of(&a), self.key(), self.constant()));
        }
        if self.r.chance(12) {
            let not = self.r.pick(&["", "NOT "]);
            w.push(format!("{}.{} IS {not}NULL", self.of(&a), self.r.pick(&["id", "v", "w"])));
        }
        if self.r.chance(25) {
            let (o, k, k2, t) = (self.of(&a), self.key(), self.key(), self.r.pick(&["t0", "t1", "t2", "t3", "t4"]));
            w.push(match self.r.below(4) {
                0 => format!("EXISTS (SELECT 1 FROM {t} x WHERE x.{k2} ~= {o}.{k})"),
                1 => format!("NOT EXISTS (SELECT 1 FROM {t} x WHERE x.{k2} ~= {o}.{k})"),
                2 => format!("{o}.{k} IN (SELECT x.{k2} FROM {t} x)"),
                _ => format!("EXISTS (SELECT 1 FROM {t} x JOIN t1 y ON x.u ~= y.id WHERE x.{k2} ~= {o}.{k})"),
            });
        }
        // (Of a table and its self-join both: what elimination makes a clause of one relation.)
        let pair = self.keyed.iter().rev().find_map(|(x, t)| {
            let o = self.keyed.iter().find(|(y, u)| y != x && u == t)?;
            Some((x.clone(), o.0.clone()))
        });
        if let Some((x, y)) = pair
            && self.r.chance(35)
        {
            w.push(format!("({x}.k IS NULL OR {y}.w > {})", 10 * self.constant()));
        }
        let rest = if w.is_empty() { from } else { format!("{from} WHERE {}", w.join(" AND ")) };
        let (c, d) = (self.col(&a), self.col(&a));
        match self.r.below(12) {
            0..=5 => format!("SELECT {c}, {d} FROM {rest}"),
            6 => format!("SELECT count({c}), max({d}) FROM {rest}"),
            7 => format!("SELECT count(*) FROM {rest}"),
            8 => format!("SELECT count(*), max({c}) FROM {rest} GROUP BY {}.{}", self.of(&a), self.key()),
            9 => format!("SELECT {c} FROM {rest} ORDER BY {}.{}", self.of(&a), self.key()),
            10 => format!("SELECT DISTINCT {c} FROM {rest}"),
            _ => format!("SELECT s.a FROM (SELECT {c} AS a, {}.id AS b FROM {rest}) s LEFT JOIN t1 z ON z.id = s.b", self.of(&a)),
        }
    }
}

/// The settings that leave one way of joining (and of reading a table).
const PLANS: [(&str, &[&str]); 4] = [
    ("the planner's choice", &[]),
    ("hash joins", &["enable_mergejoin", "enable_nestloop"]),
    ("merge joins", &["enable_hashjoin", "enable_nestloop"]),
    ("nested loops over indexes", &["enable_hashjoin", "enable_mergejoin", "enable_seqscan"]),
];
const PLAIN: &[&str] = &["enable_hashjoin", "enable_mergejoin", "enable_indexscan", "enable_indexonlyscan", "enable_bitmapscan"];

/// Names the query an engine assertion fails in.
struct Running<'a>(&'a [&'a str], &'a str);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("while running, {:?} off:\n{}", self.0, self.1);
        }
    }
}

fn rows(s: &mut Session, off: &[&str], sql: &str) -> Vec<String> {
    let _running = Running(off, sql);
    s.query("RESET ALL").unwrap();
    for o in off {
        s.query(&format!("SET {o} = off")).unwrap();
    }
    let r = s.query(sql).unwrap_or_else(|e| panic!("{off:?} off, {sql}: {e:?}"));
    let mut rows: Vec<String> = r.last().unwrap().rows.iter().map(|r| format!("{r:?}")).collect();
    rows.sort_unstable();
    rows
}

#[test]
fn random_joins_agree_whatever_plan_runs_them() {
    const QUERIES: usize = 500;
    let found: usize = std::thread::scope(|threads| {
        let runs: Vec<_> = (0..8u64)
            .map(|seed| {
                let run = move || {
                    let dir = tempfile::tempdir().unwrap();
                    let mut s = engine_session(open_store(dir.path()), "joins");
                    load(&mut s);
                    let mut rng = Rng(seed);
                    let mut found = 0;
                    for i in 0..QUERIES {
                        let q = Gen { r: &mut rng, n: 0, keyed: Vec::new() }.query();
                        let (sql, plain) = (q.replace("~=", "="), q.replace("~=", "+ 0 ="));
                        let want = rows(&mut s, PLAIN, &plain);
                        found += usize::from(!want.is_empty());
                        for (name, off) in PLANS {
                            let got = rows(&mut s, off, &sql);
                            assert_eq!(got, want, "seed {seed}, query {i}, {name}, {off:?} off:\n{sql}\nplainly:\n{plain}");
                        }
                    }
                    found
                };
                std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(threads, run).unwrap()
            })
            .collect();
        runs.into_iter().map(|r| r.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).sum()
    });
    // (Queries that find nothing compare nothing.)
    assert!(found > 8 * QUERIES / 3, "only {found} queries had rows");
}

/// PostgreSQL 18.6 answers these wrong, and the engine must not follow it: `t.id` is a key, so the LEFT JOIN to `t` adds
/// nothing and is removed, and with it 18.6 loses the clause `s.x = p.x` (every row of `p` comes out). So these rows are
/// written here, not recorded from 18.6. They are its own once the key is dropped, and 18.7's with it.
#[test]
fn a_removed_left_join_leaves_the_clauses_above_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "removed");
    for q in [
        "CREATE TABLE p (id int, x int)",
        "INSERT INTO p VALUES (1, 1), (2, 2), (3, 3), (4, NULL), (5, 0), (6, 1), (7, 2)",
        "CREATE TABLE t (id int PRIMARY KEY)",
        "INSERT INTO t SELECT generate_series(1, 8)",
    ] {
        s.query(q).unwrap();
    }
    let cases: [(&str, &[i32]); 4] = [
        ("SELECT p.id FROM (p LEFT JOIN t ON t.id = p.id) LEFT JOIN (SELECT 2 x) s ON true WHERE s.x = p.x ORDER BY 1", &[2, 7]),
        ("SELECT p.id FROM (p LEFT JOIN t ON t.id = p.id) LEFT JOIN (SELECT 2 x) s ON p.id < 7 WHERE s.x = p.x ORDER BY 1", &[2]),
        (
            "SELECT (SELECT count(*)::int FROM (p FULL JOIN t ON t.id = p.id) LEFT JOIN LATERAL (SELECT v + 1 x) s ON p.id <> 6 \
             WHERE s.x = p.x) FROM generate_series(0, 1) v ORDER BY v",
            &[1, 2],
        ),
        (
            "DELETE FROM p USING (p o LEFT JOIN t ON t.id = o.id) LEFT JOIN (SELECT 2 x) s ON true \
             WHERE s.x = o.x AND p.id = o.id RETURNING p.id",
            &[2, 7],
        ),
    ];
    for (sql, want) in cases {
        let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        let mut got: Vec<Value> = r.last().unwrap().rows.iter().map(|r| r[0].clone()).collect();
        got.sort_by_key(|v| format!("{v:?}"));
        assert_eq!(got, want.iter().map(|v| Value::Int4(*v)).collect::<Vec<_>>(), "{sql}");
    }
}

/// PostgreSQL 18.6 answers this wrong, and the engine must not follow it: its Memoize over the scan of `t` is keyed by
/// `COALESCE(g.y, o.v)` alone, though the scan's filter reads `o.v` too, so one `v` gets another's rows. Written here, not
/// recorded: they are 18.7's (its key has both), and 18.6's own with `enable_memoize` off.
#[test]
fn a_memoize_answers_only_for_all_the_values_its_scan_reads() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "memoize");
    for q in [
        "CREATE TABLE t (id int PRIMARY KEY, e int, f int)",
        "INSERT INTO t SELECT i, i % 50, i % 5 FROM generate_series(1, 2000) i",
        "CREATE INDEX t_e ON t (e)",
        "CREATE TABLE g (id int, y int)",
        "INSERT INTO g SELECT i, CASE WHEN i % 3 > 0 THEN i % 6 END FROM generate_series(1, 60) i",
        "CREATE TABLE o (v int)",
        "INSERT INTO o SELECT i % 5 FROM generate_series(1, 15) i",
        "ANALYZE t, g, o",
    ] {
        s.query(q).unwrap();
    }
    let sql = "SELECT o.v, count(*)::int FROM o JOIN LATERAL (SELECT i.id FROM g LEFT JOIN LATERAL \
               (SELECT i.id FROM t i WHERE i.e = coalesce(g.y, o.v) AND i.f <= o.v) i ON true) q ON true GROUP BY o.v ORDER BY o.v";
    let want: Vec<Vec<Value>> = [3690, 4860, 6030, 6030, 7200].iter().zip(0..).map(|(n, v)| vec![Value::Int4(v), Value::Int4(*n)]).collect();
    for setting in ["RESET enable_memoize", "SET enable_memoize = off"] {
        s.query(setting).unwrap();
        let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        assert_eq!(r.last().unwrap().rows.iter().map(|r| r.to_vec()).collect::<Vec<_>>(), want, "{setting}: {sql}");
    }
}
