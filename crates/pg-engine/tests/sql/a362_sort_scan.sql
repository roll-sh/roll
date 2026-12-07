-- Agent 362: a sort over a sequential scan, and an aggregation reading its rows one by one.
-- The scan's chunks are read on the executor's thread, each row made of the columns the
-- sort's input reads, and fixed-width keys are sorted and merged as numbers. Recorded from PostgreSQL 18.6: the rows of equal keys come
-- out in the order PostgreSQL's sort leaves them (in memory, top-N and merged from runs),
-- read from a table in heap order, an updated one, one with rows put in freed space, one
-- past the heap model, and that one updated; with LIMIT / OFFSET; the scan's statistics.
CREATE TABLE a362_ss (id int, k int, f float8, d date, b bool, t text, pad text);
INSERT INTO a362_ss
  SELECT i, CASE WHEN i % 53 = 0 THEN NULL ELSE (i * 7919) % 40 END,
         CASE WHEN i % 61 = 0 THEN 'NaN'::float8 WHEN i % 67 = 0 THEN '-0'::float8 ELSE ((i % 9) / 4.0)::float8 END,
         DATE '2020-01-01' + (i % 5), CASE WHEN i % 31 = 0 THEN NULL ELSE i % 3 = 0 END, 't' || (i % 7), repeat('p', 40)
  FROM generate_series(1, 30000) i;
CREATE TABLE a362_su (LIKE a362_ss);
INSERT INTO a362_su SELECT * FROM a362_ss;
UPDATE a362_su SET k = k + 1 WHERE id % 10 = 3;
CREATE TABLE a362_sf (LIKE a362_ss);
INSERT INTO a362_sf SELECT * FROM a362_ss;
DELETE FROM a362_sf WHERE id % 7 = 2 AND id < 12000;
VACUUM a362_sf;
INSERT INTO a362_sf SELECT i, i % 40, i % 5, DATE '2021-01-01', true, 'new', 'p' FROM generate_series(30001, 31500) i;
CREATE TABLE a362_sb (id int, k int, c float8);
INSERT INTO a362_sb SELECT i, (i::bigint * 7919) % 1000, i / 7.0 FROM generate_series(1, 420000) i;
ANALYZE a362_ss;
ANALYZE a362_su;
ANALYZE a362_sf;
ANALYZE a362_sb;
-- the small tables' sorts are serial plans with workers on
EXPLAIN (COSTS OFF) SELECT k FROM a362_ss ORDER BY k;
EXPLAIN (COSTS OFF) SELECT id FROM a362_su ORDER BY k % 10, f DESC;
EXPLAIN (COSTS OFF) SELECT id, k FROM a362_sf ORDER BY k LIMIT 30 OFFSET 700;
-- one integer key, many rows a value: the ties in the scan's order
SELECT count(*), md5(string_agg(k::text, ',')) FROM (SELECT k FROM a362_ss ORDER BY k) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT k, id FROM a362_ss ORDER BY k) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT k, id FROM a362_su ORDER BY k) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT k, id FROM a362_sf ORDER BY k) s;
SELECT k, id FROM a362_ss ORDER BY k LIMIT 12 OFFSET 2000;
SELECT k, id FROM a362_su ORDER BY k LIMIT 12 OFFSET 2000;
SELECT k, id FROM a362_sf ORDER BY k LIMIT 12 OFFSET 2000;
SELECT id, k FROM a362_sf ORDER BY k LIMIT 30 OFFSET 700;
SELECT k, id FROM a362_su ORDER BY k DESC OFFSET 29990;
SELECT k, id FROM a362_sf ORDER BY k NULLS FIRST OFFSET 30270;
-- two keys, of an expression and a float (NaN, -0), descending and NULLs placed
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_ss ORDER BY k % 10, f DESC) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_su ORDER BY k % 10, f DESC) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id, t FROM a362_sf ORDER BY f, k DESC NULLS LAST) s;
SELECT id, k % 10 AS m, f FROM a362_su ORDER BY k % 10, f DESC LIMIT 10 OFFSET 8990;
SELECT id, f, k FROM a362_ss ORDER BY f DESC, k NULLS FIRST LIMIT 12 OFFSET 480;
-- a date and a boolean (with NULLs); a boolean first; text (not packed)
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_ss ORDER BY d DESC, b) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id, k FROM a362_su ORDER BY b DESC, k NULLS FIRST) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_sf ORDER BY t) s;
SELECT id, d, b FROM a362_ss ORDER BY d DESC, b LIMIT 8 OFFSET 5996;
SELECT id, b, k FROM a362_ss ORDER BY b NULLS FIRST, k DESC LIMIT 8 OFFSET 964;
-- a window's sort
SELECT count(*), sum(r * (id % 11)) FROM (SELECT id, row_number() OVER (PARTITION BY k % 5 ORDER BY f) AS r FROM a362_su) w;
-- aggregations that read their rows one by one: a float sum's and string_agg's order
SELECT k % 7 AS m, count(*), sum(id / 7.0::float8), md5(string_agg(id::text, ',')) FROM a362_ss GROUP BY 1 ORDER BY 1;
SELECT k % 7 AS m, count(*), sum(id / 7.0::float8), md5(string_agg(id::text, ',')) FROM a362_su GROUP BY 1 ORDER BY 1;
SELECT sum(id / 7.0::float8), md5(string_agg(t || id, ',')), max(d) FROM a362_sf;
-- the scan in the statistics: one scan, every row read
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a362_before AS SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname IN ('a362_ss', 'a362_sf');
SELECT count(*) FROM (SELECT k FROM a362_ss ORDER BY k) s;
SELECT count(*) FROM (SELECT id FROM a362_sf ORDER BY k % 10, f DESC) s;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read
FROM pg_stat_user_tables s JOIN a362_before b USING (relname) ORDER BY 1;
DROP TABLE a362_before;
-- merged from runs
SET work_mem = '64kB';
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT k, id FROM a362_ss ORDER BY k) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT k, id FROM a362_su ORDER BY k) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT k, id FROM a362_sf ORDER BY k) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_su ORDER BY k % 10, f DESC) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id, t FROM a362_sf ORDER BY f, k DESC NULLS LAST) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_ss ORDER BY d DESC, b) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id, k FROM a362_su ORDER BY b DESC, k NULLS FIRST) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_sf ORDER BY t) s;
-- (LIMIT / OFFSET: a bound work_mem holds, under the heap; and bounds it doesn't, which
-- PostgreSQL sorts on tape, the rows of equal keys in its merge's order.)
SELECT k, id FROM a362_sf ORDER BY k LIMIT 12 OFFSET 100;
SELECT k, id FROM a362_sf ORDER BY k LIMIT 12 OFFSET 2000;
SELECT id, k FROM a362_sf ORDER BY k LIMIT 30 OFFSET 700;
SELECT k, id FROM a362_su ORDER BY k DESC OFFSET 29990;
SELECT id, d, b FROM a362_ss ORDER BY d DESC, b LIMIT 8 OFFSET 5996;
RESET work_mem;
-- past the heap model, workers off (PostgreSQL's serial plan): merged from runs at the
-- default work_mem, sorted in memory with more
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT id FROM a362_sb ORDER BY k;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_sb ORDER BY k) s;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_sb ORDER BY k % 7, c DESC) s;
SELECT k, id FROM a362_sb ORDER BY k LIMIT 10 OFFSET 2000;
SELECT k, id FROM a362_sb ORDER BY k LIMIT 10 OFFSET 210000;
SELECT k, id FROM a362_sb ORDER BY k DESC OFFSET 419992;
SELECT k % 7 AS m, count(*), sum(c), md5(string_agg(id::text, ',')) FROM a362_sb GROUP BY 1 ORDER BY 1;
SET work_mem = '64MB';
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_sb ORDER BY k) s;
SELECT k, id FROM a362_sb ORDER BY k LIMIT 10 OFFSET 210000;
RESET work_mem;
-- and updated, its new versions not yet checkpointed
UPDATE a362_sb SET k = k + 1 WHERE id % 10 = 3;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_sb ORDER BY k) s;
SELECT k, id FROM a362_sb ORDER BY k LIMIT 10 OFFSET 2000;
SELECT k, id FROM a362_sb ORDER BY k LIMIT 10 OFFSET 210000;
SELECT k, id FROM a362_sb ORDER BY k DESC OFFSET 419992;
SELECT k % 7 AS m, count(*), sum(c), md5(string_agg(id::text, ',')) FROM a362_sb GROUP BY 1 ORDER BY 1;
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a362_before AS SELECT seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname = 'a362_sb';
SELECT count(*) FROM (SELECT id FROM a362_sb ORDER BY k) s;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s, a362_before b WHERE s.relname = 'a362_sb';
DROP TABLE a362_before;
RESET max_parallel_workers_per_gather;
DROP TABLE a362_ss;
DROP TABLE a362_su;
DROP TABLE a362_sf;
DROP TABLE a362_sb;
