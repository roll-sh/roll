-- A window's ORDER BY and PARTITION BY keys the select list lacks are resjunk entries of the level's target
-- list (agent 361): the parser adds each window's, its ORDER BY keys before its PARTITION BY ones, and every
-- node from the WindowAgg up returns them. A Sort above the windows sorts tuples with them (its Memory and
-- Disk, and where it leaves work_mem), and its and a Limit's Output list them. roll shows them and counts
-- them in that Sort's tuple (keys of fixed-width types), without carrying them in its rows.
CREATE TABLE a361w_t (id int, k int, t text, f float8) WITH (autovacuum_enabled = off);
INSERT INTO a361w_t SELECT i, i % 40, 'v' || i, i / 3.0 FROM generate_series(1, 30000) i;
ANALYZE a361w_t;
SET max_parallel_workers_per_gather = 0;
-- The partition key hidden: on the WindowAgg, the Sort above it and a Limit.
EXPLAIN (VERBOSE) SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id;
EXPLAIN (VERBOSE) SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id LIMIT 5;
SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id LIMIT 5;
EXPLAIN (VERBOSE) SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t LIMIT 5;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id;
-- In the select list: no hidden entry.
EXPLAIN (VERBOSE) SELECT id, k, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT id, k, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id;
-- A text key, and an ORDER BY key with the partition key: the window's ORDER BY key first.
EXPLAIN (VERBOSE, COSTS OFF) SELECT id, row_number() OVER (PARTITION BY t ORDER BY id) AS r FROM a361w_t ORDER BY r, id;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id, row_number() OVER (PARTITION BY k ORDER BY f) AS r FROM a361w_t ORDER BY r, id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT id, row_number() OVER (PARTITION BY k ORDER BY f) AS r FROM a361w_t ORDER BY r, id;
-- Three hidden keys: the window's ORDER BY key, then its PARTITION BY keys in their order, which the Sort's
-- tuple shows in its padding (an int8-aligned key between two int4 ones, and after them).
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT id, row_number() OVER (PARTITION BY f, k + 1 ORDER BY k) AS r FROM a361w_t ORDER BY r, id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT id, row_number() OVER (PARTITION BY k + 1, f ORDER BY k) AS r FROM a361w_t ORDER BY r, id;
-- An expression over the window's value sorted on: the windows' input in its target list's order.
EXPLAIN (VERBOSE, COSTS OFF) SELECT id, row_number() OVER (PARTITION BY k ORDER BY f) + 1 AS r FROM a361w_t ORDER BY 2, id;
SELECT id, row_number() OVER (PARTITION BY k ORDER BY f) + 1 AS r FROM a361w_t ORDER BY 2, id LIMIT 4;
-- The columns the other entries read follow the keys in the select list's order, not the table's; with every
-- column of the table read too.
EXPLAIN (VERBOSE, COSTS OFF) SELECT t, id, count(*) OVER (PARTITION BY k) AS r FROM a361w_t ORDER BY r, id;
EXPLAIN (VERBOSE, COSTS OFF) SELECT f, id, count(*) OVER (PARTITION BY k) AS r FROM a361w_t ORDER BY r, id;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t, id, row_number() OVER (PARTITION BY k ORDER BY f) AS r FROM a361w_t ORDER BY r, id;
EXPLAIN (VERBOSE, COSTS OFF) SELECT f, t, k, id, count(*) OVER (PARTITION BY k) AS r FROM a361w_t ORDER BY r, id;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id, k, t, f, count(*) OVER (PARTITION BY k) AS r FROM a361w_t ORDER BY r, id;
-- Under a WHERE, descending, and the rows.
EXPLAIN (VERBOSE, COSTS OFF) SELECT id, rank() OVER (PARTITION BY k ORDER BY f DESC) AS r FROM a361w_t WHERE id % 3 = 0 ORDER BY r DESC, id LIMIT 6;
SELECT id, rank() OVER (PARTITION BY k ORDER BY f DESC) AS r FROM a361w_t WHERE id % 3 = 0 ORDER BY r DESC, id LIMIT 6;
SELECT md5(string_agg(id::text || ':' || r::text, ',')) FROM (SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id) s;
-- Past work_mem.
SET work_mem = '64kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id;
SELECT md5(string_agg(id::text || ':' || r::text, ',')) FROM (SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id) s;
RESET work_mem;
-- A subquery's level with its own ORDER BY and LIMIT.
EXPLAIN (VERBOSE, COSTS OFF) SELECT id FROM (SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id LIMIT 9) s WHERE id > 3;
SELECT id FROM (SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) AS r FROM a361w_t ORDER BY r, id LIMIT 9) s WHERE id > 3;
-- A computed key's value is carried, not a NULL in its place.
SELECT id, r FROM (SELECT id, row_number() OVER (PARTITION BY k % 3 ORDER BY id) AS r FROM a361w_t ORDER BY r, id LIMIT 4) s;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT id, row_number() OVER (PARTITION BY k % 3 ORDER BY id) AS r FROM a361w_t ORDER BY r, id;
DROP TABLE a361w_t;
