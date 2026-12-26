-- Groupings PostgreSQL 18.6 reads in order without a Sort (agent 361; found by agent 360).
-- (1) Over a join: a nested loop whose inner index scan is parameterized by `n.g = m.g` returns its rows in the
-- outer side's order on m.g, which is an order on n.g too (one equivalence class): GROUP BY n.g is a
-- GroupAggregate over it, against a Sort over the hash join. A float sum's last digits follow the rows' order.
-- (2) In parallel workers: the grouping's form in order (Finalize GroupAggregate over a Gather Merge of the
-- workers' sorted partial groups) stays beside the cheaper unordered one, and the ORDER BY takes it when the
-- Sort over the other is within 1% in total and starts more than 1% later (add_path); under a LIMIT the
-- Sort is costed for the rows read and dominates it. A Partial Aggregate's row is as wide as its states.
CREATE TABLE a361j_n (id int PRIMARY KEY, g int NOT NULL, v numeric(12,2), f float8, t text, d date) WITH (autovacuum_enabled = off);
INSERT INTO a361j_n SELECT i, i % 97, (i * 7 % 1000) / 4.0, ((i * 13) % 1000) / 1000.0, 'r' || (i % 31), date '2020-01-01' + (i % 400) FROM generate_series(1, 20000) i;
CREATE INDEX a361j_n_g ON a361j_n (g);
CREATE TABLE a361j_m (g int PRIMARY KEY, name text, region int) WITH (autovacuum_enabled = off);
INSERT INTO a361j_m SELECT i, 'name' || i, i % 5 FROM generate_series(0, 96) i;
VACUUM ANALYZE a361j_n;
VACUUM ANALYZE a361j_m;
SET max_parallel_workers_per_gather = 0;
EXPLAIN SELECT n.g, sum(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
SET enable_hashagg = off;
EXPLAIN SELECT x.g, sum(x.f) FROM (SELECT n.d, n.t, n.f, m.region, n.v, n.g FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3) x GROUP BY x.g ORDER BY x.g;
EXPLAIN SELECT n.g, sum(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
EXPLAIN SELECT m.g, sum(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 GROUP BY m.g;
EXPLAIN SELECT n.g, sum(n.f) FROM a361j_m m JOIN a361j_n n ON m.g = n.g WHERE m.region < 3 GROUP BY n.g ORDER BY n.g;
EXPLAIN SELECT m.g, m.name, sum(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 GROUP BY m.g, m.name;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT n.g, sum(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
SELECT x.g, sum(x.f), avg(x.f), stddev(x.f) FROM (SELECT n.d, n.t, n.f, m.region, n.v, n.g FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3) x GROUP BY x.g;
SELECT n.g, sum(n.f), md5(string_agg(n.id::text, ',')) FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g LIMIT 5;
-- a plain run executes the tree shown (the sorted one, not the join group's cheapest): the float sums are those of
-- the nested loop's row order, and a LIMIT stops the grouping and the scans below it (a merge join's too)
SELECT m.g, sum(n.f), avg(n.f), stddev(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 GROUP BY m.g LIMIT 3;
SELECT n.g, sum(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g LIMIT 3;
SELECT count(*), sum(s) FROM (SELECT n.g, sum(n.f) s FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g) q;
EXPLAIN SELECT m.g, sum(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g GROUP BY m.g LIMIT 3;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT m.g, sum(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g GROUP BY m.g LIMIT 3;
SELECT m.g, sum(n.f), stddev(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g GROUP BY m.g LIMIT 3;
-- DISTINCT over the join: a Unique over the nested loop in the key's order, against the hash join sorted
EXPLAIN SELECT DISTINCT n.g FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3;
EXPLAIN SELECT DISTINCT m.g FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3;
EXPLAIN SELECT DISTINCT n.g FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 LIMIT 3;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT DISTINCT n.g FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3;
SELECT DISTINCT n.g FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 LIMIT 5;
SELECT count(*), sum(g) FROM (SELECT DISTINCT n.g FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3) s;
SET enable_nestloop = off;
SET enable_mergejoin = off;
EXPLAIN SELECT n.g, sum(n.f) FROM a361j_n n JOIN a361j_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
RESET enable_nestloop;
RESET enable_mergejoin;
RESET enable_hashagg;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
EXPLAIN SELECT n.g % 7, sum(n.f), avg(n.f), stddev(n.f) FROM a361j_n n GROUP BY n.g % 7 ORDER BY 1;
EXPLAIN SELECT n.g % 7, sum(n.f), avg(n.f), stddev(n.f) FROM a361j_n n GROUP BY n.g % 7;
EXPLAIN SELECT n.g, sum(n.f) FROM a361j_n n GROUP BY n.g ORDER BY 1;
EXPLAIN SELECT n.g, avg(n.v), sum(n.id::bigint), bool_and(n.id > 0), regr_slope(n.f, n.id) FROM a361j_n n GROUP BY n.g ORDER BY n.g;
EXPLAIN SELECT n.g % 7, string_agg(n.t, ','), array_agg(n.id) FROM a361j_n n GROUP BY 1 ORDER BY 1;
EXPLAIN SELECT n.g % 11, n.g % 5, avg(n.f) FROM a361j_n n GROUP BY 1, 2 ORDER BY 1, 2;
EXPLAIN SELECT n.g % 11, avg(n.f) FROM a361j_n n GROUP BY 1 ORDER BY 2;
EXPLAIN SELECT n.g % 7, avg(n.f) FROM a361j_n n GROUP BY 1 ORDER BY 1 LIMIT 3;
EXPLAIN SELECT n.d, sum(n.f) FROM a361j_n n GROUP BY n.d ORDER BY n.d;
SELECT n.g % 7, count(*), sum(n.id) FROM a361j_n n GROUP BY n.g % 7 ORDER BY 1;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
RESET max_parallel_workers_per_gather;
DROP TABLE a361j_n, a361j_m;
