-- Agent 362: a HashAggregate's memory follows the transition states that grow with their
-- values, as nodeAgg counts them (hash_agg_update_metrics reads the aggregates' context):
-- string_agg's and json_agg's StringInfo, doubled by enlargeStringInfo from 1024 bytes;
-- array_agg's ArrayBuildState, its Datums and flags doubled from 8 and each by-reference
-- element copied. Memory Usage as PostgreSQL 18.6 prints it, and through it when the
-- aggregation spills (Batches, Disk Usage).
-- (work_mem 4MB and 1MB: aset.c's chunk limit is 8 kB in both, so the figures don't depend
-- on which recycled context a backend's HashAggregate got. At 64kB only states whose chunks
-- stay under 1 kB.)
CREATE TABLE a362_mu (id int, k int, t text, f float8);
INSERT INTO a362_mu SELECT i, i % 1000, 'v' || i, i / 3.0 FROM generate_series(1, 30000) i;
ANALYZE a362_mu;
SET enable_sort = off;
SET max_parallel_workers_per_gather = 0;
-- string_agg: 8 groups of 3,750 values, of 100, of 10; 1,000 groups of 30
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, string_agg(id::text, ',') FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, string_agg(id::text, ',') FROM a362_mu WHERE id <= 800 GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, string_agg(id::text, ',') FROM a362_mu WHERE id <= 80 GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, string_agg(id::text, ',') FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, string_agg('x', '') FROM a362_mu GROUP BY 1;
-- two of them, a bytea one beside by-value states, NULL values (no state before a value)
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, string_agg(t, ','), string_agg(id::text, '') FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, bit_and(id), bool_or(id > 5), string_agg(t::bytea, '\x00') FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, string_agg(CASE WHEN id % 8 = 3 THEN NULL ELSE t END, ',') FROM a362_mu GROUP BY 1;
-- (the first row's delimiter is in the buffer too: 1023 bytes and it need 2048)
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 64, string_agg(repeat('x', 1023), 'y') FROM a362_mu WHERE id <= 64 GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 64, string_agg(repeat('x', 1022), 'y') FROM a362_mu WHERE id <= 64 GROUP BY 1;
-- array_agg: by-value elements, NULLs among them, by-reference ones (text, numeric)
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, array_agg(id) FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, array_agg(id) FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, array_agg(nullif(id % 3, 0)) FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, array_agg(f) FROM a362_mu WHERE id <= 800 GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, array_agg(id) FROM a362_mu WHERE id <= 80 GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, array_agg(t) FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, array_agg(t) FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, array_agg(id::numeric) FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, array_agg(t), string_agg(t, ''), count(*) FROM a362_mu GROUP BY 1;
-- json_agg
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, json_agg(id) FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, json_agg(t) FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, json_agg_strict(nullif(id % 3, 0)) FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, json_agg(id) FROM a362_mu GROUP BY 1;
-- (400 one-digit items a group: with their separators past 1024 bytes, without them not)
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 64, json_agg(id % 10) FROM a362_mu WHERE id <= 25600 GROUP BY 1;
-- (700 groups of one item: json_agg's own struct, 64 bytes a group, takes one block more)
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id % 700, json_agg(1) FROM a362_mu WHERE id <= 700 GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id % 650, json_agg(1) FROM a362_mu WHERE id <= 650 GROUP BY 1;
-- states that stay small, as before
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, avg(id), sum(f), max(t) FROM a362_mu GROUP BY 1;
-- the growth decides when the aggregation spills
SET work_mem = '1MB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, string_agg(t, ',') FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, array_agg(id) FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k % 8, string_agg(t, ',') FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, json_agg(t) FROM a362_mu GROUP BY 1;
SELECT count(*), sum(length(s)), md5(string_agg(k::text || ':' || md5(s), ',' ORDER BY k)) FROM (SELECT k, string_agg(t, ',') AS s FROM a362_mu GROUP BY 1) g;
SELECT count(*), sum(cardinality(a)), sum(a[1]), sum(a[30]) FROM (SELECT k, array_agg(id) AS a FROM a362_mu GROUP BY 1) g;
SET work_mem = '64kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, string_agg(t, ',') FROM a362_mu GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, array_agg(id) FROM a362_mu GROUP BY 1;
-- (and, spilled more than once, the order a group's rows reach its aggregate in: the
-- grouping planned by itself, OFFSET 0, so it is the HashAggregate above)
SELECT k, length(s), md5(s), left(s, 30) FROM (SELECT k, string_agg(t, ',') AS s FROM a362_mu GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0 ORDER BY k;
SELECT k, a[1], a[2], a[30], md5(a::text) FROM (SELECT k, array_agg(id) AS a FROM a362_mu GROUP BY 1 OFFSET 0) g WHERE k % 97 = 5 ORDER BY k;
SELECT count(*) FILTER (WHERE a[1] < a[2] AND a[2] < a[3]) AS first_three_ascending, count(*) FROM (SELECT k, array_agg(id) AS a FROM a362_mu GROUP BY 1 OFFSET 0) g;
RESET work_mem;
RESET enable_sort;
RESET max_parallel_workers_per_gather;
DROP TABLE a362_mu;
