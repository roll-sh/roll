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
DROP TABLE a361o_b, a361o_s;
