-- A grouping over a scan in the order of some of its keys (agent 361): an index path on a key that isn't
-- the first, the rest sorted within its runs by an Incremental Sort, the keys led by the path's
-- (get_useful_group_keys_orderings; make_ordered_path), against hashing or sorting the cheapest path; as
-- DISTINCT, under a LIMIT, under an ORDER BY of the keys; with enable_group_by_reordering or
-- enable_incremental_sort off; keys a unique key among them determines dropped
-- (remove_useless_groupby_columns) before the paths are compared.
CREATE TABLE a361o_b (id int PRIMARY KEY, a int, d int);
INSERT INTO a361o_b SELECT i, i % 2000 + 1, i % 5000 FROM generate_series(1, 20000) i;
CREATE INDEX a361o_b_a ON a361o_b (a);
VACUUM ANALYZE a361o_b;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '64kB';
EXPLAIN SELECT d, a, count(*) FROM a361o_b GROUP BY d, a;
EXPLAIN SELECT a, d, count(*) FROM a361o_b GROUP BY a, d;
EXPLAIN SELECT DISTINCT d, a FROM a361o_b;
EXPLAIN SELECT d, a, count(*) FROM a361o_b GROUP BY d, a LIMIT 5;
EXPLAIN SELECT d, a, count(*) FROM a361o_b GROUP BY d, a ORDER BY d, a;
EXPLAIN SELECT d, a, count(*) FROM a361o_b GROUP BY d, a ORDER BY a, d;
EXPLAIN SELECT d, a, count(*) FROM a361o_b GROUP BY d, a ORDER BY a;
EXPLAIN SELECT d, a, count(*) FROM a361o_b GROUP BY d, a HAVING count(*) > 1;
EXPLAIN SELECT a, d, sum(id) FROM a361o_b GROUP BY a, d;
EXPLAIN SELECT d, a, count(*) FROM a361o_b WHERE a < 100 GROUP BY d, a;
EXPLAIN SELECT a % 10, d, count(*) FROM a361o_b GROUP BY a % 10, d;
EXPLAIN SELECT d, a, id, count(*) FROM a361o_b GROUP BY d, a, id;
EXPLAIN SELECT a, id, count(*) FROM a361o_b GROUP BY a, id;
SET enable_group_by_reordering = off;
EXPLAIN SELECT d, a, count(*) FROM a361o_b GROUP BY d, a;
EXPLAIN SELECT a, d, count(*) FROM a361o_b GROUP BY a, d;
RESET enable_group_by_reordering;
SET enable_incremental_sort = off;
EXPLAIN SELECT a, d, count(*) FROM a361o_b GROUP BY a, d;
RESET enable_incremental_sort;
SELECT count(*), sum(c), sum(d::bigint * 31 + a) FROM (SELECT d, a, count(*) c FROM a361o_b GROUP BY d, a) s;
SELECT count(*), sum(d::bigint * 31 + a) FROM (SELECT DISTINCT d, a FROM a361o_b) s;
SELECT d, a, count(*), sum(id) FROM a361o_b GROUP BY d, a ORDER BY a, d LIMIT 5;
SELECT d, a, count(*) FROM a361o_b GROUP BY d, a ORDER BY d, a LIMIT 5;
SELECT d, a, count(*) FROM a361o_b GROUP BY d, a HAVING count(*) > 4 ORDER BY a, d LIMIT 5;
RESET work_mem;
EXPLAIN SELECT d, a, count(*) FROM a361o_b GROUP BY d, a;
EXPLAIN SELECT d, a, id, count(*) FROM a361o_b GROUP BY d, a, id;
SET enable_hashagg = off;
EXPLAIN SELECT d, a, count(*) FROM a361o_b GROUP BY d, a;
EXPLAIN SELECT a, d, count(*) FROM a361o_b GROUP BY a, d;
RESET enable_hashagg;
-- a grouping whose aggregate sorts its input further (make_pathkeys_for_groupagg): a path in the group keys' order
-- is sorted within them, against the cheapest path sorted; a key the primary key determines that is the aggregate's
-- order stays a sort key
CREATE TABLE a361o_s (c1 int PRIMARY KEY, c2 int);
CREATE UNIQUE INDEX a361o_s_c2 ON a361o_s (c2);
INSERT INTO a361o_s SELECT i, i FROM generate_series(1, 100) i;
ANALYZE a361o_s;
SET enable_hashagg = off;
SET enable_seqscan = off;
EXPLAIN SELECT array_agg(c1 ORDER BY c2), c2 FROM a361o_s WHERE c2 < 100 GROUP BY c1 ORDER BY 2;
EXPLAIN SELECT count(*), c2 FROM a361o_s WHERE c2 < 100 GROUP BY c1, c2;
EXPLAIN SELECT count(*), c2 FROM a361o_s WHERE c2 < 100 GROUP BY c2, c1;
RESET enable_hashagg;
RESET enable_seqscan;
SET work_mem = '64kB';
EXPLAIN SELECT a, array_agg(id ORDER BY d) FROM a361o_b GROUP BY a;
EXPLAIN SELECT a, array_agg(id ORDER BY a) FROM a361o_b GROUP BY a;
EXPLAIN SELECT d, a, array_agg(id ORDER BY id) FROM a361o_b GROUP BY d, a;
EXPLAIN SELECT a, array_agg(id ORDER BY d) FROM a361o_b GROUP BY a LIMIT 3;
RESET work_mem;
-- the plans above as they run (EXPLAIN ANALYZE): the grouping and the Unique read the Incremental Sort a run at a
-- time, so a LIMIT stops the index scan early; the sort's "Full-sort Groups" line; a Group returns a group at its
-- first row; a Unique over an index in its keys' order reads it as it comes
SET work_mem = '64kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT d, a, count(*) FROM a361o_b GROUP BY d, a;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT d, a, count(*) FROM a361o_b GROUP BY d, a LIMIT 5;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT d, a, count(*) FROM a361o_b GROUP BY d, a HAVING count(*) > 1 LIMIT 3;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT d, a, count(*) FROM a361o_b GROUP BY d, a ORDER BY a LIMIT 100;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT d, a FROM a361o_b GROUP BY d, a LIMIT 7;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT DISTINCT d, a FROM a361o_b;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT DISTINCT d, a FROM a361o_b LIMIT 5;
RESET work_mem;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT a FROM a361o_b GROUP BY a LIMIT 4;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT DISTINCT a FROM a361o_b LIMIT 5;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT DISTINCT id FROM a361o_b LIMIT 3;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT d, a, count(*) FROM a361o_b GROUP BY d, a LIMIT 7;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT d, a FROM a361o_b GROUP BY d, a LIMIT 7;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT DISTINCT d, a FROM a361o_b LIMIT 7;
EXPLAIN SELECT d, a, count(*) FROM a361o_b GROUP BY d, a HAVING count(*) > 1 LIMIT 5;
EXPLAIN SELECT d + 1, a, count(*) FROM a361o_b GROUP BY d, a LIMIT 7 OFFSET 3;
SELECT d, a, count(*) FROM a361o_b GROUP BY d, a HAVING count(*) > 1 LIMIT 5;
SELECT d, a FROM a361o_b GROUP BY d, a LIMIT 7;
SELECT DISTINCT d, a FROM a361o_b LIMIT 6;
SELECT count(*), sum(a), sum(d) FROM (SELECT DISTINCT d, a FROM a361o_b) s;
SELECT count(*), sum(a) FROM (SELECT a FROM a361o_b GROUP BY a) s;
-- an aggregate with DISTINCT or ORDER BY is never hashed: the index in the group key's order, sorted within its runs
-- for the aggregate, against the cheapest path sorted (a path in the aggregate's own order kept beside it); a key
-- the primary key determines dropped with such an aggregate too
EXPLAIN SELECT a, count(DISTINCT d) FROM a361o_b GROUP BY a;
EXPLAIN SELECT d, count(DISTINCT a) FROM a361o_b GROUP BY d;
EXPLAIN SELECT a, count(DISTINCT d) FROM a361o_b WHERE d < 50 GROUP BY a;
EXPLAIN SELECT a, count(DISTINCT d) FROM a361o_b GROUP BY a LIMIT 10;
EXPLAIN SELECT id, a, array_agg(d ORDER BY d) FROM a361o_b GROUP BY id, a;
SET enable_incremental_sort = off;
EXPLAIN SELECT a, count(DISTINCT d) FROM a361o_b GROUP BY a;
RESET enable_incremental_sort;
SET enable_hashagg = off;
SET enable_seqscan = off;
EXPLAIN SELECT array_agg(c2 ORDER BY c1), c2 FROM a361o_s WHERE c1 < 100 GROUP BY c2 ORDER BY 2;
EXPLAIN SELECT count(DISTINCT c1), c2 FROM a361o_s WHERE c1 < 100 GROUP BY c2;
RESET enable_hashagg;
RESET enable_seqscan;
SELECT sum(c), count(*) FROM (SELECT a, count(DISTINCT d) c FROM a361o_b GROUP BY a) s;
DROP TABLE a361o_b, a361o_s;
