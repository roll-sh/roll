-- The second sub-select of an IN that is a query level of its own is "ANY_subquery_1", in what reads its columns too.
CREATE TABLE a368s_b (id int, x int, s int);
INSERT INTO a368s_b SELECT g, nullif(g % 7, 3), g % 5 FROM generate_series(1, 40) g;
CREATE TABLE a368s_c (id int, x int, s int);
INSERT INTO a368s_c SELECT g, g % 45, nullif(g % 5, 4) FROM generate_series(1, 200) g;
ANALYZE a368s_b, a368s_c;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT b.id FROM a368s_b b WHERE b.s IN (SELECT max(c.s) FROM a368s_c c WHERE c.x = b.id) AND b.x IN (SELECT max(c.s) + 0 FROM a368s_c c WHERE c.x = b.id AND c.id > 20);
EXPLAIN (COSTS OFF) SELECT b.id FROM a368s_b b WHERE b.x IN (SELECT max(c.id) FROM a368s_c c WHERE c.x = b.s) AND b.s IN (SELECT max(c.s) FROM a368s_c c WHERE c.x = b.id);
EXPLAIN (VERBOSE, COSTS OFF) SELECT l.y + 1 FROM (SELECT l.x + 1 AS y FROM (SELECT s, max(x) AS x FROM a368s_c GROUP BY s OFFSET 0) l WHERE l.x > 3 OFFSET 0) l WHERE l.y > 4;
SELECT b.id FROM a368s_b b WHERE b.s IN (SELECT max(c.s) FROM a368s_c c WHERE c.x = b.id) AND b.x IN (SELECT DISTINCT c.s FROM a368s_c c WHERE c.x = b.id) ORDER BY 1;
DROP TABLE a368s_b, a368s_c;
RESET max_parallel_workers_per_gather;
