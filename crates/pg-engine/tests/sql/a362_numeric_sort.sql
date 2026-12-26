-- golden: raw-order
-- Sorts of numerics (agent 362: held as their encoded bytes, a numeric key packed): the
-- order of equal values written at different scales, in memory and through runs, NULLs, NaN
-- and the infinities, descending, a second key, a numeric of many digits among them; and
-- what EXPLAIN ANALYZE says of the Sort.
CREATE TABLE a362_ns (id int, n numeric, m numeric, sm int2) WITH (autovacuum_enabled = off);
INSERT INTO a362_ns SELECT i, CASE WHEN i % 97 = 0 THEN NULL ELSE (i - 3000) / 8.0 END,
  CASE WHEN i % 89 = 0 THEN NULL WHEN i % 1013 = 0 THEN 'NaN' WHEN i % 2003 = 0 THEN '-Infinity' WHEN i % 3001 = 0 THEN 'Infinity'
  ELSE (i % 40) + CASE i % 3 WHEN 0 THEN 0.0 WHEN 1 THEN 0.00 ELSE 0.000 END END, (i % 5)::int2 FROM generate_series(1, 6000) i;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '64kB';
SELECT m FROM a362_ns ORDER BY 1 OFFSET 5960;
SELECT m FROM a362_ns ORDER BY m DESC NULLS LAST LIMIT 30 OFFSET 140;
SELECT md5(string_agg(m::text, ',')) FROM (SELECT m FROM a362_ns ORDER BY 1 OFFSET 0) x;
SELECT md5(string_agg(n::text, ',')) FROM (SELECT n FROM a362_ns ORDER BY 1 DESC OFFSET 0) x;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT m, sm FROM a362_ns ORDER BY m, sm DESC OFFSET 0) x;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT * FROM a362_ns ORDER BY m OFFSET 0) x;
SELECT md5(string_agg(m::text, ',')) FROM (SELECT m FROM a362_ns UNION SELECT m + 20 FROM a362_ns ORDER BY 1 OFFSET 0) x;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT m FROM a362_ns ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT n FROM a362_ns ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT m, sm FROM a362_ns ORDER BY m, sm;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT * FROM a362_ns ORDER BY n;
SET work_mem = '1GB';
SELECT m FROM a362_ns ORDER BY 1 OFFSET 5960;
SELECT md5(string_agg(m::text, ',')) FROM (SELECT m FROM a362_ns ORDER BY 1 OFFSET 0) x;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT m, sm FROM a362_ns ORDER BY m DESC, sm OFFSET 0) x;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT * FROM a362_ns ORDER BY m OFFSET 0) x;
SELECT md5(string_agg(m::text, ',')) FROM (SELECT m FROM a362_ns UNION SELECT m + 20 FROM a362_ns ORDER BY 1 OFFSET 0) x;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT m FROM a362_ns ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT * FROM a362_ns ORDER BY n;
INSERT INTO a362_ns SELECT 7000 + i, 12345678901234567890123 + i * 0.5, 9999999999999999999 + i, 1 FROM generate_series(1, 40) i;
SET work_mem = '64kB';
SELECT md5(string_agg(n::text, ',')) FROM (SELECT n FROM a362_ns ORDER BY 1 OFFSET 0) x;
SELECT n FROM a362_ns ORDER BY 1 DESC NULLS LAST LIMIT 4;
SELECT m FROM a362_ns ORDER BY 1 DESC NULLS LAST LIMIT 3 OFFSET 2;
