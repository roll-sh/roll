-- The Sort below a WindowAgg holds the windows' input target (make_window_input_target): the target entries
-- that are window keys, whole (a window's ORDER BY keys before its PARTITION BY ones), then the columns the
-- rest reads. Its width is what tuplesort counts: the runs of a sort that spills are cut by it, and rows of
-- equal keys come out in the merge's order (agent 361; found by agent 362).
CREATE TABLE a361w (id int NOT NULL, a int NOT NULL, b text, c float8, d int);
INSERT INTO a361w SELECT g, 7919 * g, 'some text value ' || (g % 1000), g / 7.0, g % 13 FROM generate_series(1, 30000) g;
ANALYZE a361w;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '64kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT row_number() OVER (PARTITION BY a % 1000 ORDER BY c) FROM a361w;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id, row_number() OVER (PARTITION BY a % 1000 ORDER BY c) FROM a361w;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id, b, row_number() OVER (PARTITION BY a % 10 ORDER BY c) FROM a361w;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT b, id, row_number() OVER (PARTITION BY d ORDER BY c) FROM a361w;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT d, row_number() OVER (PARTITION BY d ORDER BY c) FROM a361w;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT c, d, id, row_number() OVER (PARTITION BY d ORDER BY c) FROM a361w;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id + d, row_number() OVER (PARTITION BY a % 7 ORDER BY c DESC) FROM a361w;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT sum(id) OVER (PARTITION BY a % 1000 ORDER BY c) FROM a361w;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT rank() OVER (ORDER BY d), id FROM a361w;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT row_number() OVER (ORDER BY d % 5) FROM a361w;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT sum(r) FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361w) t;
-- Rows of equal keys numbered in the merge's order.
SELECT sum(r * (id % 7)) FROM (SELECT id, row_number() OVER (PARTITION BY a % 5 ORDER BY d) AS r FROM a361w) t;
SELECT sum(r * (id % 11)) FROM (SELECT id, b, row_number() OVER (PARTITION BY d ORDER BY a % 3) AS r FROM a361w) t;
SELECT sum(r * (id % 7)), max(b) FROM (SELECT id, b, row_number() OVER (ORDER BY d) AS r FROM a361w) t;
SELECT sum(r * (id % 5)) FROM (SELECT id, rank() OVER (PARTITION BY a % 5 ORDER BY d) + row_number() OVER (PARTITION BY a % 5 ORDER BY d) AS r FROM a361w) t;
SELECT sum(r * (id % 7)) FROM (SELECT id, row_number() OVER (PARTITION BY a % 5 ORDER BY (c::int % 100)) AS r FROM a361w) t;
SELECT sum(r * (id % 7)) FROM (SELECT id, row_number() OVER (PARTITION BY a % 1000 ORDER BY d) AS r FROM a361w) t;
SELECT sum(r * (id % 7)), min(b) FROM (SELECT id, b, row_number() OVER (ORDER BY (c::int % 50)) AS r FROM a361w) t;
-- A window subquery read whole by a plain aggregate has no Subquery Scan (use_physical_tlist under the
-- Aggregate's CP_LABEL_TLIST, then trivial_subqueryscan), its charge kept; read by the query's own target
-- list it stays.
RESET work_mem;
EXPLAIN (COSTS OFF) SELECT sum(r) FROM (SELECT row_number() OVER (ORDER BY c) AS r FROM a361w) t;
EXPLAIN (COSTS OFF) SELECT sum(r), max(id) FROM (SELECT id, b, row_number() OVER (ORDER BY c) AS r FROM a361w) t;
EXPLAIN (COSTS OFF) SELECT r FROM (SELECT row_number() OVER (ORDER BY c) AS r FROM a361w) t;
EXPLAIN (COSTS OFF) SELECT sum(r) FROM (SELECT row_number() OVER (ORDER BY c) AS r FROM a361w) t WHERE r < 10;
EXPLAIN SELECT sum(r), max(id) FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361w) t;
EXPLAIN SELECT sum(r), max(id) FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361w) t WHERE r < 10;
EXPLAIN SELECT r, id FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361w) t;
