-- A bitmap heap scan begins at its first fetch (BitmapHeapNext): its bitmap index scans run,
-- and are counted in pg_stat_user_indexes, only then. One never fetched (a hash join's outer
-- side over an empty inner side, a nested loop's inner side under an empty outer side) counts
-- nothing, btree, GIN and BRIN alike; a rescan counts at each fetch; but an SP-GiST bitmap
-- index scan with constant keys is counted as the plan starts (spgrescan, from
-- ExecInitBitmapIndexScan), fetched or not.
CREATE TABLE a360_bb_a (id int PRIMARY KEY, k int, v int, g int[], t text, c int) WITH (autovacuum_enabled = off);
INSERT INTO a360_bb_a SELECT i, i % 500, i % 97, ARRAY[i % 13, i % 17], 'w' || (i % 300), i FROM generate_series(1, 20000) i;
CREATE INDEX a360_bb_a_v ON a360_bb_a (v);
CREATE INDEX a360_bb_a_g ON a360_bb_a USING gin (g);
CREATE INDEX a360_bb_a_c ON a360_bb_a USING brin (c) WITH (pages_per_range = 4);
CREATE INDEX a360_bb_a_t ON a360_bb_a USING spgist (t);
CREATE TABLE a360_bb_b (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
INSERT INTO a360_bb_b SELECT i, i FROM generate_series(1, 40) i;
CREATE TABLE a360_bb_e (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
VACUUM ANALYZE a360_bb_a;
VACUUM ANALYZE a360_bb_b;
VACUUM ANALYZE a360_bb_e;
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
CREATE TEMP TABLE a360_bb_s (name text, n bigint);

-- a hash join over an empty inner side never fetches its bitmap outer side (btree, GIN, BRIN). (BRIN
-- over a column with no btree, its bounds mid-range: a bound in a histogram's end bin has the
-- planner probe a btree for the column's end, get_actual_variable_range, an index scan counted.)
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_bb_a a JOIN a360_bb_e e ON e.k = a.k WHERE a.v < 5;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_bb_a a JOIN a360_bb_e e ON e.k = a.k WHERE a.c BETWEEN 5000 AND 5300;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_bb_s;
INSERT INTO a360_bb_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname LIKE 'a360_bb_%';
SELECT count(*) FROM a360_bb_a a JOIN a360_bb_e e ON e.k = a.k WHERE a.v < 5;
SELECT count(*) FROM a360_bb_a a JOIN a360_bb_e e ON e.k = a.k WHERE a.g @> ARRAY[3];
SELECT count(*) FROM a360_bb_a a JOIN a360_bb_e e ON e.k = a.k WHERE a.c BETWEEN 5000 AND 5300;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_bb_s s ON s.name = i.indexrelname ORDER BY 1;

-- SP-GiST's bitmap index scan, constant keys: counted as the plan starts, though never fetched
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_bb_a a JOIN a360_bb_e e ON e.k = a.k WHERE a.t = 'w7';
SELECT pg_stat_force_next_flush();
DELETE FROM a360_bb_s;
INSERT INTO a360_bb_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname LIKE 'a360_bb_%';
SELECT count(*) FROM a360_bb_a a JOIN a360_bb_e e ON e.k = a.k WHERE a.t = 'w7';
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_bb_s s ON s.name = i.indexrelname ORDER BY 1;

-- a nested loop under an empty outer side never fetches its parameterized bitmap inner side
SET enable_hashjoin = off;
SET enable_mergejoin = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_bb_e e JOIN a360_bb_a a ON a.v = e.k;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_bb_s;
INSERT INTO a360_bb_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname LIKE 'a360_bb_%';
SELECT count(*) FROM a360_bb_e e JOIN a360_bb_a a ON a.v = e.k;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_bb_s s ON s.name = i.indexrelname ORDER BY 1;

-- rescanned under a nested loop of 40 outer rows: counted at each fetch
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_bb_b b JOIN a360_bb_a a ON a.v = b.k;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_bb_s;
INSERT INTO a360_bb_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname LIKE 'a360_bb_%';
SELECT count(*) FROM a360_bb_b b JOIN a360_bb_a a ON a.v = b.k;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_bb_s s ON s.name = i.indexrelname ORDER BY 1;
RESET enable_hashjoin;
RESET enable_mergejoin;

-- fetched: counted once, rows and count(*) as before
SELECT pg_stat_force_next_flush();
DELETE FROM a360_bb_s;
INSERT INTO a360_bb_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname LIKE 'a360_bb_%';
SELECT count(*) FROM a360_bb_a WHERE v = 3;
SELECT id, k, v FROM a360_bb_a WHERE v = 3 AND k < 20 ORDER BY id;
SELECT count(*) FROM a360_bb_a WHERE g @> ARRAY[5] AND v < 40;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_bb_s s ON s.name = i.indexrelname ORDER BY 1;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_bb_a, a360_bb_b, a360_bb_e;
