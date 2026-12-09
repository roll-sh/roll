-- The Sort below a GroupAggregate sorts the grouping's input target list (agent 361): make_group_input_target
-- lists the grouping keys as computed, then the columns the aggregates read; a column only a computed key
-- reads is no column of it, and a list of one column is sorted as a datum (no tuple kept). roll counted the
-- held input columns and then the computed keys (`k % 7` with sum(f): k, f and the key, 40 bytes a tuple for
-- PostgreSQL's 32), so `Memory:` and `Disk:` read higher, and a sort left work_mem earlier.
CREATE TABLE a361g_t (id int, k int, t text, f float8) WITH (autovacuum_enabled = off);
INSERT INTO a361g_t SELECT i, i % 40, 'v' || i, i / 3.0 FROM generate_series(1, 30000) i;
ANALYZE a361g_t;
SET max_parallel_workers_per_gather = 0;
SET enable_hashagg = off;
-- One column: a datum sort (a computed key, a computed text key, a plain column).
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, count(*) FROM a361g_t GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT lower(t), count(*) FROM a361g_t GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k, count(*) FROM a361g_t GROUP BY 1;
-- A computed key beside columns only the aggregates read.
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, sum(f) FROM a361g_t GROUP BY 1;
SELECT k % 7, sum(f), count(*) FROM a361g_t GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, sum(f), max(t) FROM a361g_t GROUP BY 1;
SELECT k % 7, sum(f), max(t) FROM a361g_t GROUP BY 1;
-- The key's own column read by an aggregate too; two computed keys; a column and a computed key.
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, sum(k) FROM a361g_t GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, k + 1, sum(f) FROM a361g_t GROUP BY 1, 2;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k, k % 7, sum(f) FROM a361g_t GROUP BY 1, 2;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k, sum(f) FROM a361g_t GROUP BY 1;
-- An aggregate with a FILTER and one with an ORDER BY read their columns too.
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, count(*) FILTER (WHERE id > 5), sum(f) FROM a361g_t GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, md5(string_agg(t, ',' ORDER BY id)) FROM a361g_t GROUP BY 1;
SELECT k % 7, md5(string_agg(t, ',' ORDER BY id)) FROM a361g_t GROUP BY 1;
-- Under an ORDER BY of the key (the grouping's sorted form chosen for it).
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361g_t GROUP BY 1 ORDER BY 1;
-- Past work_mem: the runs on tape, and the groups' rows in the order the merge leaves them.
SET work_mem = '64kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, count(*) FROM a361g_t GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, sum(f) FROM a361g_t GROUP BY 1;
SELECT k % 7, sum(f), md5(string_agg(id::text, ',')) FROM a361g_t GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, sum(f), max(t) FROM a361g_t GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k, sum(f) FROM a361g_t GROUP BY 1;
-- Where the sort leaves work_mem: 3,000 rows of (k % 7, f) fit 220kB as tuples of two columns.
SET work_mem = '220kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, sum(f) FROM a361g_t WHERE id <= 3000 GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, sum(f) FROM a361g_t WHERE id <= 3800 GROUP BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT k % 7, sum(f) FROM a361g_t WHERE id <= 4400 GROUP BY 1;
-- The same without EXPLAIN (the grouping's other pre-sort): each group's rows in the order the sort leaves
-- them, a quicksort's at 3,800 rows and a merge's at 4,400.
SELECT k % 7, sum(f) FROM a361g_t WHERE id <= 3800 GROUP BY 1;
SELECT k % 7, sum(f) FROM a361g_t WHERE id <= 4400 GROUP BY 1;
SELECT k % 7, md5(string_agg(f::text, ',')) FROM a361g_t WHERE id <= 3800 GROUP BY 1;
SELECT k % 7, md5(string_agg(f::text, ',')) FROM a361g_t WHERE id <= 4400 GROUP BY 1;
SELECT k % 7, sum(f), md5(string_agg(id::text, ',')) FROM a361g_t WHERE id <= 3800 GROUP BY 1;
DROP TABLE a361g_t;
