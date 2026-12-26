-- Agent 362: an aggregation that reads every row of a sequential scan takes the scan's rows a
-- batch at a time, of the columns it reads alone, and computes its keys and aggregates over
-- them. Recorded from PostgreSQL 18.6: the groups' order and values where the rows' order
-- shows (a float sum, string_agg), a FILTER, NULL keys, a HashAggregate that spills (the
-- groups' order is the spill's), the same after rows are updated and put in freed space, and
-- the scan in the statistics.
CREATE TABLE a362_ab (id int, k int, f float8, d date, t text, pad text);
INSERT INTO a362_ab
  SELECT i, CASE WHEN i % 41 = 0 THEN NULL ELSE (i * 7919) % 5000 END,
         CASE WHEN i % 61 = 0 THEN 1e15::float8 / i ELSE (i % 13) / 8.0 END,
         DATE '2021-03-01' + (i % 9), 't' || (i % 11), repeat('p', 30)
  FROM generate_series(1, 30000) i;
ANALYZE a362_ab;
-- (HashAggregates: a GroupAggregate reads a Sort's rows, not the scan's. No ORDER BY over a
-- grouping: with one, PostgreSQL may sort below the grouping instead. The groups come in the
-- hash table's order.)
SET enable_sort = off;
-- rows aggregated one by one (an aggregate that isn't made in parts): keys of an expression
EXPLAIN (COSTS OFF) SELECT k % 7 AS m, count(*), sum(f), sum(id / 7.0::float8), md5(string_agg(id::text, ',')) FROM a362_ab GROUP BY 1;
SELECT k % 7 AS m, count(*), sum(f), sum(id / 7.0::float8), md5(string_agg(id::text, ',')) FROM a362_ab GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT k % 5 AS m, d, count(*), md5(string_agg(t || id, ',')) FROM a362_ab GROUP BY 1, 2 LIMIT 12;
SELECT k % 5 AS m, d, count(*), md5(string_agg(t || id, ',')) FROM a362_ab GROUP BY 1, 2 LIMIT 12;
SELECT sum(f), sum(id / 7.0::float8), md5(string_agg(t, '')), max(d), count(k) FROM a362_ab;
SELECT k % 3 AS m, count(*) FILTER (WHERE id % 2 = 0), md5(string_agg(id::text, ',') FILTER (WHERE f < 1)), sum(f) FILTER (WHERE t <> 't3') FROM a362_ab GROUP BY 1;
-- the groups in the hash table's order, in memory and spilled
SELECT k, count(*), md5(string_agg(id::text, ',')) FROM a362_ab GROUP BY k LIMIT 8;
SET work_mem = '64kB';
EXPLAIN (COSTS OFF) SELECT k, count(*), sum(f) FROM a362_ab GROUP BY k;
SELECT k, count(*), sum(f) FROM a362_ab GROUP BY k LIMIT 12;
SELECT count(*), sum(c), sum(s) FROM (SELECT k, count(*) AS c, sum(id) AS s FROM a362_ab GROUP BY k) g;
SELECT k % 1000 AS m, id % 3 AS l, count(*), md5(string_agg(id::text, ',')) FROM a362_ab GROUP BY 1, 2 LIMIT 10;
SELECT count(*), md5(string_agg(m::text || ':' || c::text, ',')) FROM (SELECT k % 1000 AS m, id % 3 AS l, count(*) AS c FROM a362_ab GROUP BY 1, 2) g;
RESET work_mem;
RESET enable_sort;
-- the scan in the statistics: one scan, every row read (the aggregate read: one nothing
-- reads, under a count(*) of the groups, is not computed and the rows go another way)
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a362_before AS SELECT seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname = 'a362_ab';
SELECT k % 7 AS m, md5(string_agg(id::text, ',')) FROM a362_ab GROUP BY 1;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s, a362_before b WHERE s.relname = 'a362_ab';
DROP TABLE a362_before;
-- rows updated, and rows put in the space freed
UPDATE a362_ab SET k = k + 1, f = f + 0.5 WHERE id % 10 = 3;
DELETE FROM a362_ab WHERE id % 7 = 2 AND id < 12000;
VACUUM a362_ab;
INSERT INTO a362_ab SELECT i, i % 40, i % 5, DATE '2022-01-01', 'new', 'p' FROM generate_series(30001, 31500) i;
SET enable_sort = off;
SELECT k % 7 AS m, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a362_ab GROUP BY 1;
SELECT sum(f), md5(string_agg(t || id, ',')), count(*) FROM a362_ab;
SET work_mem = '64kB';
SELECT count(*), sum(c), sum(s) FROM (SELECT k, count(*) AS c, sum(id) AS s FROM a362_ab GROUP BY k) g;
SELECT k, count(*), sum(f) FROM a362_ab GROUP BY k LIMIT 12;
RESET work_mem;
RESET enable_sort;
EXPLAIN (COSTS OFF) SELECT k % 7 AS m, count(*), md5(string_agg(id::text, ',')) FROM a362_ab GROUP BY 1;
DROP TABLE a362_ab;
