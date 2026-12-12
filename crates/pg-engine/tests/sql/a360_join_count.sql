-- count(*) over joins (roll's count then counts the join's rows as the join makes them, none of
-- them handed up): inner, left, semi, anti, right and full joins, keys with NULLs and duplicates
-- on both sides, join quals beyond the keys that reject some hash matches, a join of several
-- batches, chains of joins, a projection of a non-column expression above (counted row by row),
-- under a Gather, with their EXPLAIN, and the scans' counters around them.
CREATE TABLE a360_jc_a (id int PRIMARY KEY, k int, v int, t text) WITH (autovacuum_enabled = off);
INSERT INTO a360_jc_a SELECT i, CASE WHEN i % 17 = 0 THEN NULL ELSE i % 300 END, i % 23, 'a' || (i % 41) FROM generate_series(1, 30000) i;
CREATE TABLE a360_jc_b (id int PRIMARY KEY, k int, w int) WITH (autovacuum_enabled = off);
INSERT INTO a360_jc_b SELECT i, CASE WHEN i % 11 = 0 THEN NULL ELSE i % 400 END, i % 19 FROM generate_series(1, 2400) i;
CREATE TABLE a360_jc_c (id int PRIMARY KEY, w int) WITH (autovacuum_enabled = off);
INSERT INTO a360_jc_c SELECT i, i % 7 FROM generate_series(0, 18) i;
VACUUM ANALYZE a360_jc_a;
VACUUM ANALYZE a360_jc_b;
VACUUM ANALYZE a360_jc_c;
SET max_parallel_workers_per_gather = 0;
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a360_jc_before AS
  SELECT relname, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch FROM pg_stat_user_tables WHERE relname LIKE 'a360_jc_%';

-- inner: duplicates on both sides (k repeats in each), NULL keys never match
SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k;
-- a join qual beyond the keys, rejecting some hash matches
SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k AND a.v < b.w;
SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k AND (a.v + b.w) % 5 <> 0;
-- left: unmatched outer rows (and NULL keys) counted once each, a qual rejecting matches
SELECT count(*) FROM a360_jc_a a LEFT JOIN a360_jc_b b ON b.k = a.k;
SELECT count(*) FROM a360_jc_a a LEFT JOIN a360_jc_b b ON b.k = a.k AND a.v < b.w;
-- semi and anti
SELECT count(*) FROM a360_jc_a a WHERE EXISTS (SELECT 1 FROM a360_jc_b b WHERE b.k = a.k AND b.w > 9);
SELECT count(*) FROM a360_jc_a a WHERE NOT EXISTS (SELECT 1 FROM a360_jc_b b WHERE b.k = a.k AND b.w > 9);
-- right and full: the unmatched inner rows counted too
SELECT count(*) FROM a360_jc_c c RIGHT JOIN a360_jc_b b ON b.w = c.w;
SELECT count(*) FROM a360_jc_b b FULL JOIN a360_jc_c c ON c.w = b.w - 12;
-- a chain of joins, a qual on the top one
SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k JOIN a360_jc_c c ON c.w = b.w % 7 AND c.id > a.v;
-- a filter above the join (the count then reads the filter's rows)
SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k WHERE a.v + b.w > 20;
-- an output that isn't a column, unread: counted row by row (its effects for each row)
CREATE SEQUENCE a360_jc_s;
SELECT count(*) FROM (SELECT nextval('a360_jc_s') AS n, b.w FROM a360_jc_b b JOIN a360_jc_c c ON c.w = b.w) x;
SELECT currval('a360_jc_s');
DROP SEQUENCE a360_jc_s;
-- an index scan below the join (its counters too)
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k AND a.v < b.w WHERE a.id BETWEEN 5000 AND 5300;
SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k AND a.v < b.w WHERE a.id BETWEEN 5000 AND 5300;

-- the scans' counters: as for the rows
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS seq_scans, s.seq_tup_read - b.seq_tup_read AS seq_read,
  s.idx_scan - b.idx_scan AS idx_scans, s.idx_tup_fetch - b.idx_tup_fetch AS idx_fetched
FROM pg_stat_user_tables s JOIN a360_jc_before b USING (relname) ORDER BY s.relname;

-- a join of several batches
SET work_mem = '64kB';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k AND a.v < b.w;
SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k AND a.v < b.w;
SELECT count(*) FROM a360_jc_a a LEFT JOIN a360_jc_b b ON b.k = a.k;
SELECT count(*) FROM a360_jc_b b FULL JOIN a360_jc_a a ON a.k = b.k AND a.v < b.w;
RESET work_mem;

-- EXPLAIN with costs: the plan as for any count
EXPLAIN SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k AND a.v < b.w;
EXPLAIN SELECT count(*) FROM a360_jc_a a WHERE NOT EXISTS (SELECT 1 FROM a360_jc_b b WHERE b.k = a.k AND b.w > 9);

-- under a Gather
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT count(*) FROM a360_jc_a a JOIN a360_jc_b b ON b.k = a.k AND a.v < b.w;
SELECT count(*) FROM a360_jc_a a LEFT JOIN a360_jc_b b ON b.k = a.k;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_jc_a, a360_jc_b, a360_jc_c;
