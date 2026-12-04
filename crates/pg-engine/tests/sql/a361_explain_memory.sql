-- EXPLAIN ANALYZE's memory and storage lines as PostgreSQL 18.6 counts them (agent 361): a Hash's tuples
-- have its target list's columns (an equivalence class's member carried up to the join of all the
-- class's relations, though no clause there reads it), a Memoize's cached tuples its inner plan's
-- target list, an Incremental Sort's sorts what tuplesort_get_stats reports after each (the most any
-- sort of that tuplesort took so far), a tuplestore's file as it is on disk (its last block still in
-- the buffer when nothing read it back), and a removed-rows line that rounds to 0 a loop.
CREATE TABLE a361m_f (id int NOT NULL, k int, v text) WITH (autovacuum_enabled = off);
INSERT INTO a361m_f SELECT i, i % 7000, md5((i * 3)::text) FROM generate_series(1, 21000) i;
INSERT INTO a361m_f SELECT 500000 + i, 77, 'hot ' || i FROM generate_series(1, 250) i;
CREATE INDEX a361m_f_k ON a361m_f (k);
CREATE TABLE a361m_o (k int, g int);
INSERT INTO a361m_o SELECT i, i % 7 FROM generate_series(1, 400) i;
INSERT INTO a361m_o VALUES (NULL, 1), (6999, 2), (7000, 3), (900000, 4);
CREATE TABLE a361m_x (id int, w int);
INSERT INTO a361m_x SELECT i * 3, i FROM generate_series(1, 3000) i;
CREATE TABLE a361m_a (id int PRIMARY KEY, b int, c int);
INSERT INTO a361m_a SELECT i, i % 300, i % 40 FROM generate_series(1, 2000) i;
CREATE TABLE a361m_b (id int PRIMARY KEY, a int, d int);
INSERT INTO a361m_b SELECT i, i % 2000 + 1, i % 5000 FROM generate_series(1, 20000) i;
CREATE INDEX a361m_b_a ON a361m_b (a);
CREATE TABLE a361m_d (id int, f int);
INSERT INTO a361m_d SELECT i, i % 7 FROM generate_series(1, 5000) i;
VACUUM ANALYZE a361m_f;
VACUUM ANALYZE a361m_a;
VACUUM ANALYZE a361m_b;
ANALYZE a361m_o;
ANALYZE a361m_x;
ANALYZE a361m_d;
SET max_parallel_workers_per_gather = 0;

-- the Hash over a nested loop: o.k is in its tuples (Output), 44 bytes a tuple
SET enable_mergejoin = off;
SET enable_material = off;
SET enable_memoize = off;
SET enable_bitmapscan = off;
SET enable_seqscan = off;
EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*), sum(x.w), sum(f.id) FROM a361m_x x JOIN (a361m_o o JOIN a361m_f f ON f.k = o.k) ON f.k = x.id % 400;
RESET enable_mergejoin;
RESET enable_material;
RESET enable_memoize;
RESET enable_bitmapscan;
RESET enable_seqscan;

-- Memoize: the cached tuples have the inner scan's target list (the join column; the column read above)
SET enable_hashjoin = off;
SET enable_mergejoin = off;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361m_d d JOIN a361m_b b ON b.a = d.f;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361m_f f JOIN a361m_b b ON b.a = f.k % 50;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*), sum(a.c) FROM a361m_b b JOIN a361m_a a ON a.id = b.a WHERE b.id < 3000;
RESET enable_hashjoin;
RESET enable_mergejoin;

-- Incremental Sort: full sorts of 32 rows, one prefix group's sort; under a bound
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT k, id FROM a361m_f ORDER BY k, id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT a, id FROM a361m_b ORDER BY a, id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT * FROM a361m_b ORDER BY id, d LIMIT 50;

-- a CTE's tuplestore past work_mem, read as it is written: the file's whole blocks
SET work_mem = '64kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
WITH w AS MATERIALIZED (SELECT * FROM a361m_f) SELECT count(*) FROM w;
-- and read back (a nested loop's Materialize): every byte
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_memoize = off;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM generate_series(1, 3) g, a361m_d d WHERE d.f < g;
RESET enable_hashjoin;
RESET enable_mergejoin;
RESET enable_memoize;
RESET work_mem;

-- one row removed in 2,000 loops: the line, 0
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 2000) SELECT count(*) FROM r;
