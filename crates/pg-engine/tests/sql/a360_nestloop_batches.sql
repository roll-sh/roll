-- A serial nested loop over a parameterized index scan that is read to its end (an aggregate's
-- input, a hash join's build side): the joined rows, their order, and one index scan counted per
-- outer row with a key. (roll reads the inner scans of a batch of outer rows together there, for
-- a table past its heap model's size: the rows and the counts are the join's all the same.)
-- golden: raw-order
CREATE TABLE a360_f (id int NOT NULL, k int, v text) WITH (autovacuum_enabled = off);
INSERT INTO a360_f SELECT i, i % 140000, md5((i * 3)::text) FROM generate_series(1, 420000) i;
INSERT INTO a360_f SELECT 500000 + i, 77, 'hot ' || i FROM generate_series(1, 5000) i;
CREATE INDEX a360_f_k ON a360_f (k);
CREATE TABLE a360_o (k int, g int);
INSERT INTO a360_o SELECT i, i % 7 FROM generate_series(1, 400) i;
INSERT INTO a360_o VALUES (NULL, 1), (139999, 2), (140000, 3), (900000, 4);
CREATE TABLE a360_x (id int, w int);
INSERT INTO a360_x SELECT i * 3, i FROM generate_series(1, 30000) i;
VACUUM ANALYZE a360_f;
ANALYZE a360_o;
ANALYZE a360_x;
SET max_parallel_workers_per_gather = 0;
SET enable_mergejoin = off;
SET enable_material = off;
SET enable_memoize = off;
SET enable_bitmapscan = off;
SET enable_seqscan = off;
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a360_s AS SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a360_f_k';

-- under an aggregate: an inner join, a key with 5,003 rows among the outer rows'
SET enable_hashjoin = off;
EXPLAIN (COSTS OFF)
SELECT count(*), sum(f.id), min(f.v), max(f.v) FROM a360_o o JOIN a360_f f ON f.k = o.k;
SELECT count(*), sum(f.id), min(f.v), max(f.v) FROM a360_o o JOIN a360_f f ON f.k = o.k;
-- grouped, a left join with an inner filter: outer rows without a match, a NULL key
SELECT o.g, count(*), count(f.id), sum(f.id) FROM a360_o o LEFT JOIN a360_f f ON f.k = o.k AND f.v LIKE 'a%' GROUP BY o.g ORDER BY o.g;
-- a join condition reading the outer row
SELECT count(*), sum(f.id) FROM a360_o o JOIN a360_f f ON f.k = o.k AND f.id > o.g * 60000;
SELECT pg_stat_force_next_flush();
SELECT i.idx_scan - s.idx_scan AS scans, i.idx_tup_read - s.idx_tup_read AS read, i.idx_tup_fetch - s.idx_tup_fetch AS fetched
FROM pg_stat_user_indexes i, a360_s s WHERE i.indexrelname = 'a360_f_k';

-- a hash join's build side: the join's rows in its order, several build rows a probe row
SET enable_hashjoin = on;
EXPLAIN (COSTS OFF)
SELECT x.w, f.id, o.g FROM a360_x x JOIN (a360_o o JOIN a360_f f ON f.k = o.k) ON f.id % 20000 = x.w WHERE o.k < 60 OR o.k > 300;
SELECT x.w, f.id, o.g FROM a360_x x JOIN (a360_o o JOIN a360_f f ON f.k = o.k) ON f.id % 20000 = x.w WHERE o.k < 60 OR o.k > 300;
SELECT count(*), sum(x.w), sum(f.id) FROM a360_x x JOIN (a360_o o JOIN a360_f f ON f.k = o.k) ON f.id % 20000 = x.w;
SELECT pg_stat_force_next_flush();
SELECT i.idx_scan - s.idx_scan AS scans, i.idx_tup_read - s.idx_tup_read AS read, i.idx_tup_fetch - s.idx_tup_fetch AS fetched
FROM pg_stat_user_indexes i, a360_s s WHERE i.indexrelname = 'a360_f_k';

-- an error in a key at a late outer row
SET enable_hashjoin = off;
SELECT count(*) FROM a360_o o JOIN a360_f f ON f.k = o.k * 6000000 WHERE o.k < 800;
SELECT pg_stat_force_next_flush();
SELECT i.idx_scan - s.idx_scan AS scans, i.idx_tup_read - s.idx_tup_read AS read, i.idx_tup_fetch - s.idx_tup_fetch AS fetched
FROM pg_stat_user_indexes i, a360_s s WHERE i.indexrelname = 'a360_f_k';
DROP TABLE a360_o, a360_f, a360_x;
