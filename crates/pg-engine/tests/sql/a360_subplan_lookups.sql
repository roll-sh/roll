-- A correlated SubPlan run once an outer row: an aggregate over an index scan by the outer
-- row's values (TPC-H q20's sum over lineitem), and an aggregate over a nested loop whose inner
-- side looks up a small table's primary key (q02's min over partsupp, supplier and nation). The
-- rows, the errors, and one index scan counted a run (none for a NULL key). (roll reads the later
-- runs through a lookup there: the rows and the counts are the scans' all the same.)
-- golden: raw-order
CREATE TABLE a360_l (id int NOT NULL, k int, d date, q numeric(8,2), v text) WITH (autovacuum_enabled = off);
INSERT INTO a360_l SELECT i, i % 140000, date '1994-01-01' + (i % 900), (i % 50) + 0.25, md5(i::text) FROM generate_series(1, 420000) i;
INSERT INTO a360_l SELECT 500000 + i, 77, date '1995-01-01', 1, 'hot ' || i FROM generate_series(1, 5000) i;
CREATE INDEX a360_l_k ON a360_l (k);
CREATE TABLE a360_s (id int PRIMARY KEY, n int, name text);
INSERT INTO a360_s SELECT i, i % 25, 'supplier ' || i FROM generate_series(0, 999) i;
CREATE TABLE a360_n (id int PRIMARY KEY, r int);
INSERT INTO a360_n SELECT i, i % 5 FROM generate_series(0, 24) i;
CREATE TABLE a360_p (k int, w int);
INSERT INTO a360_p SELECT i * 3, i FROM generate_series(1, 300) i;
INSERT INTO a360_p VALUES (NULL, 1), (77, 2), (139999, 3), (900000, 4);
VACUUM ANALYZE a360_l;
ANALYZE a360_s;
ANALYZE a360_n;
ANALYZE a360_p;
SET max_parallel_workers_per_gather = 0;
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a360_b AS SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname IN ('a360_l', 'a360_s', 'a360_n');

-- q20's shape: a sum over the outer row's key, the filter over a date column against a timestamp
EXPLAIN (COSTS OFF)
SELECT p.k, (SELECT sum(l.q) FROM a360_l l WHERE l.k = p.k AND l.d >= date '1994-06-01' AND l.d < timestamp '1995-01-01') FROM a360_p p;
SELECT p.k, (SELECT sum(l.q) FROM a360_l l WHERE l.k = p.k AND l.d >= date '1994-06-01' AND l.d < timestamp '1995-01-01') FROM a360_p p;
-- in a filter, with count(*) and a second key column
SELECT count(*), sum(p.w) FROM a360_p p WHERE p.w > (SELECT count(*) * 100 FROM a360_l l WHERE l.k = p.k AND l.id > p.w);
-- every column of the row read, min and max over text
SELECT p.w, (SELECT min(l.v) || '/' || max(l.v) FROM a360_l l WHERE l.k = p.k) FROM a360_p p WHERE p.w % 37 = 1 OR p.k IS NULL OR p.w > 300;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - b.idx_scan AS scans, i.idx_tup_read - b.idx_tup_read AS read, i.idx_tup_fetch - b.idx_tup_fetch AS fetched
FROM pg_stat_user_indexes i JOIN a360_b b USING (indexrelname) ORDER BY 1;
-- an error at a late run
SELECT p.k, (SELECT sum((l.id + p.w * 1000) * 7000) FROM a360_l l WHERE l.k = p.k) FROM a360_p p WHERE p.w < 200;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - b.idx_scan AS scans, i.idx_tup_read - b.idx_tup_read AS read, i.idx_tup_fetch - b.idx_tup_fetch AS fetched
FROM pg_stat_user_indexes i JOIN a360_b b USING (indexrelname) ORDER BY 1;

-- q02's shape: a min over a nested loop whose inner sides look up small tables by their keys
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;
SET enable_memoize = off;
EXPLAIN (COSTS OFF)
SELECT p.k, (SELECT min(l.q) FROM a360_l l, a360_s s, a360_n n WHERE l.k = p.k AND s.id = l.id % 1000 AND n.id = s.n AND n.r = 2) FROM a360_p p;
SELECT p.k, (SELECT min(l.q) FROM a360_l l, a360_s s, a360_n n WHERE l.k = p.k AND s.id = l.id % 1000 AND n.id = s.n AND n.r = 2) FROM a360_p p;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - b.idx_scan AS scans, i.idx_tup_read - b.idx_tup_read AS read, i.idx_tup_fetch - b.idx_tup_fetch AS fetched
FROM pg_stat_user_indexes i JOIN a360_b b USING (indexrelname) ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT p.k, (SELECT sum(l.q) FROM a360_l l WHERE l.k = p.k AND l.d >= date '1994-06-01' AND l.d < timestamp '1995-01-01') FROM a360_p p WHERE p.w < 50;
DROP TABLE a360_l, a360_s, a360_n, a360_p;
