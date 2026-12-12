-- A hash join's step: which inner rows matched, kept only where a right or full join reads it for
-- its NULL-extended rows (serial, of several batches, a merge join's, under a Gather: the
-- workers' matches with the leader's), and its start (the outer side's first row, the build, an
-- empty inner side's end) run until it has run through once, then not asked again. Each join's
-- rows are aggregated too, not only counted: no count(*) shortcut stands for them.
CREATE TABLE a360_sc_a (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_sc_a SELECT i, CASE WHEN i % 13 = 0 THEN NULL ELSE i % 500 END, i % 23 FROM generate_series(1, 20000) i;
CREATE TABLE a360_sc_b (id int PRIMARY KEY, k int, w int) WITH (autovacuum_enabled = off);
INSERT INTO a360_sc_b SELECT i, CASE WHEN i % 11 = 0 THEN NULL ELSE i % 700 END, i % 19 FROM generate_series(1, 3000) i;
CREATE TABLE a360_sc_e (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
VACUUM ANALYZE a360_sc_a;
VACUUM ANALYZE a360_sc_b;
VACUUM ANALYZE a360_sc_e;
SET max_parallel_workers_per_gather = 0;

-- right: the hashed side's rows nothing matched (keys 500 to 699, NULL keys) come out NULL-extended
EXPLAIN (COSTS OFF) SELECT count(*), count(a.id), sum(b.id) FILTER (WHERE a.id IS NULL) FROM a360_sc_b b LEFT JOIN a360_sc_a a ON a.k = b.k;
SELECT count(*), count(a.id), sum(b.id) FILTER (WHERE a.id IS NULL) FROM a360_sc_b b LEFT JOIN a360_sc_a a ON a.k = b.k;
-- a join qual rejecting some hash matches: a row whose every match it rejects is unmatched
SELECT count(*), count(a.id), sum(b.id) FILTER (WHERE a.id IS NULL) FROM a360_sc_b b LEFT JOIN a360_sc_a a ON a.k = b.k AND a.v < b.w;
SELECT count(*), count(a.id), sum(b.id) FILTER (WHERE a.id IS NULL) FROM a360_sc_b b LEFT JOIN a360_sc_a a ON a.k = b.k AND a.v + b.w > 38;
-- full: both sides' unmatched rows
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_sc_a a FULL JOIN a360_sc_b b ON a.k = b.k AND (a.v + b.w) % 5 <> 0;
SELECT count(*), count(a.id), count(b.id), sum(b.id) FILTER (WHERE a.id IS NULL), sum(a.id) FILTER (WHERE b.id IS NULL)
FROM a360_sc_a a FULL JOIN a360_sc_b b ON a.k = b.k AND (a.v + b.w) % 5 <> 0;
-- inner, left, semi and anti over the same rows (nothing kept of which inner rows matched)
SELECT count(*), sum(a.v + b.w) FROM a360_sc_a a JOIN a360_sc_b b ON b.k = a.k AND a.v < b.w;
SELECT count(*), count(b.id), sum(b.w) FROM a360_sc_a a LEFT JOIN a360_sc_b b ON b.k = a.k AND a.v < b.w;
SELECT count(*), sum(a.v) FROM a360_sc_a a WHERE EXISTS (SELECT 1 FROM a360_sc_b b WHERE b.k = a.k AND b.w > a.v);
SELECT count(*), sum(a.v) FROM a360_sc_a a WHERE NOT EXISTS (SELECT 1 FROM a360_sc_b b WHERE b.k = a.k AND b.w > a.v);

-- an empty inner side: an inner, semi or right join ends without reading its outer side; a left
-- or anti join reads it (the rows the scans read; not how many scans: PostgreSQL 18.6 begins no
-- scan of the outer side of a hash join whose inner side is empty, roll begins one and reads
-- nothing, and 18.6's anti join here is a nested loop rescanning the empty table for each row)
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a360_sc_before AS
  SELECT relname, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a360_sc_%';
EXPLAIN (COSTS OFF) SELECT count(*), sum(a.v) FROM a360_sc_a a JOIN a360_sc_e e ON e.k = a.k;
SELECT count(*), sum(a.v) FROM a360_sc_a a JOIN a360_sc_e e ON e.k = a.k;
SELECT count(*), sum(a.v) FROM a360_sc_a a WHERE EXISTS (SELECT 1 FROM a360_sc_e e WHERE e.k = a.k);
SELECT count(*), count(e.id) FROM a360_sc_e e LEFT JOIN a360_sc_a a ON a.k = e.k;
SELECT count(*), count(e.id) FROM a360_sc_a a LEFT JOIN a360_sc_e e ON e.k = a.k;
SELECT count(*) FROM a360_sc_a a WHERE NOT EXISTS (SELECT 1 FROM a360_sc_e e WHERE e.k = a.k);
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_tup_read - b.seq_tup_read AS seq_read
FROM pg_stat_user_tables s JOIN a360_sc_before b USING (relname) ORDER BY s.relname;

-- merge joins: a right or full one's rows made at its start, an inner or left one's outer side
-- read first (a merge full join takes merge-joinable conditions only: no qual beyond the keys)
SET enable_hashjoin = off;
SET enable_nestloop = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_sc_a a FULL JOIN a360_sc_b b ON a.k = b.k;
SELECT count(*), count(a.id), count(b.id), sum(b.id) FILTER (WHERE a.id IS NULL), sum(a.id) FILTER (WHERE b.id IS NULL)
FROM a360_sc_a a FULL JOIN a360_sc_b b ON a.k = b.k;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_sc_b b LEFT JOIN a360_sc_a a ON a.k = b.k;
SELECT count(*), count(a.id), sum(b.id) FILTER (WHERE a.id IS NULL) FROM a360_sc_b b LEFT JOIN a360_sc_a a ON a.k = b.k;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_sc_a a RIGHT JOIN a360_sc_b b ON a.k = b.k AND a.v < b.w;
SELECT count(*), count(a.id), sum(b.id) FILTER (WHERE a.id IS NULL) FROM a360_sc_a a RIGHT JOIN a360_sc_b b ON a.k = b.k AND a.v < b.w;
SELECT count(*), sum(a.v + b.w) FROM a360_sc_a a JOIN a360_sc_b b ON b.k = a.k AND a.v < b.w;
SELECT count(*), count(b.id) FROM a360_sc_a a LEFT JOIN a360_sc_b b ON b.k = a.k AND a.v < b.w;
SELECT count(*) FROM a360_sc_a a JOIN a360_sc_e e ON e.k = a.k;
RESET enable_nestloop;
RESET enable_hashjoin;

-- several batches: each batch's matches
SET work_mem = '64kB';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_sc_a a FULL JOIN a360_sc_b b ON a.k = b.k AND (a.v + b.w) % 5 <> 0;
SELECT count(*), count(a.id), count(b.id), sum(b.id) FILTER (WHERE a.id IS NULL), sum(a.id) FILTER (WHERE b.id IS NULL)
FROM a360_sc_a a FULL JOIN a360_sc_b b ON a.k = b.k AND (a.v + b.w) % 5 <> 0;
SELECT count(*), count(a.id), sum(b.id) FILTER (WHERE a.id IS NULL) FROM a360_sc_b b LEFT JOIN a360_sc_a a ON a.k = b.k AND a.v < b.w;
SELECT count(*), sum(a.v + b.w) FROM a360_sc_a a JOIN a360_sc_b b ON b.k = a.k AND a.v < b.w;
RESET work_mem;

-- under a Gather: the rows the workers matched, with the leader's
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_sc_a a FULL JOIN a360_sc_b b ON a.k = b.k AND (a.v + b.w) % 5 <> 0;
SELECT count(*), count(a.id), count(b.id), sum(b.id) FILTER (WHERE a.id IS NULL), sum(a.id) FILTER (WHERE b.id IS NULL)
FROM a360_sc_a a FULL JOIN a360_sc_b b ON a.k = b.k AND (a.v + b.w) % 5 <> 0;
SELECT count(*), count(a.id), sum(b.id) FILTER (WHERE a.id IS NULL) FROM a360_sc_b b LEFT JOIN a360_sc_a a ON a.k = b.k AND a.v < b.w;
SELECT count(*), sum(a.v + b.w) FROM a360_sc_a a JOIN a360_sc_b b ON b.k = a.k AND a.v < b.w;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_sc_a, a360_sc_b, a360_sc_e;
