-- Values read of the wrong row, column or level: a value of the queries around that a planner
-- step moved, dropped or numbered otherwise, and orders and clauses taken for given. Found by
-- tools/random-queries.py's areas `passed` and `nested`.
CREATE SCHEMA a365p;
SET search_path = a365p;
-- A LATERAL item's value in the clause of the join it is under: by its number among the item's parameters.
CREATE TABLE o (id int, c int, z int); INSERT INTO o VALUES (101, 1, 7), (102, 2, 8), (103, 50, 9);
CREATE TABLE t (id int, a int, b int); INSERT INTO t SELECT i, i % 4, i % 3 FROM generate_series(1, 12) i; CREATE TABLE u (id int, a int); INSERT INTO u SELECT i, i % 4 FROM generate_series(1, 5) i; CREATE TABLE w (n int); INSERT INTO w VALUES (1), (2);
SELECT 'g1 two values', o.c, (SELECT count(*) FROM (SELECT t.id x, o.id oid FROM w RIGHT JOIN t ON t.b = w.n) r2 LEFT JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y) FROM o ORDER BY 2;
SELECT 'g2 no outer join below', o.c, (SELECT count(*) FROM (SELECT t.id x, o.id oid FROM t) r2 LEFT JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y) FROM o ORDER BY 2;
SELECT 'g3 left below', o.c, (SELECT count(*) FROM (SELECT t.id x, o.id oid FROM t LEFT JOIN w ON t.b = w.n) r2 LEFT JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y) FROM o ORDER BY 2;
SELECT 'g4 inner', o.c, (SELECT count(*) FROM (SELECT t.id x, o.id oid FROM t LEFT JOIN w ON t.b = w.n) r2 JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y) FROM o ORDER BY 2;
SELECT 'g5 read above', o.c, (SELECT count(r5.y) || ',' || sum(r5.y) || ',' || sum(r2.oid) FROM (SELECT t.id x, o.id oid FROM t LEFT JOIN w ON t.b = w.n) r2 LEFT JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y) FROM o ORDER BY 2;
SELECT 'g6 values item', o.c, (SELECT count(*) FROM (SELECT t.id x, o.id oid FROM (VALUES (4)) v RIGHT JOIN t ON t.b = t.id) r2 LEFT JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y) FROM o ORDER BY 2;
SELECT 'g7 values item, one value', o.c, (SELECT count(*) FROM (SELECT t.id x FROM (VALUES (4)) v RIGHT JOIN t ON t.b = t.id) r2 LEFT JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y) FROM o ORDER BY 2;
SELECT 'g8 value on the left', o.c, (SELECT count(*) FROM (SELECT t.id x, o.id oid FROM (VALUES (4)) v RIGHT JOIN t ON t.b = t.id) r2 LEFT JOIN u r5 ON r2.x = o.c) FROM o ORDER BY 2;
SELECT 'g9 where', o.c, (SELECT count(*) FROM (SELECT t.id x, o.id oid FROM (VALUES (4)) v RIGHT JOIN t ON t.b = t.id) r2 JOIN u r5 ON r2.x = r5.id WHERE r5.a <> o.c) FROM o ORDER BY 2;
SELECT 'g10 select 4', o.c, (SELECT count(*) FROM (SELECT t.id x, o.id oid FROM (SELECT 4) v RIGHT JOIN t ON t.b = t.id) r2 LEFT JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y) FROM o ORDER BY 2;
SELECT 'g11 left join values', o.c, (SELECT count(*) FROM (SELECT t.id x, o.id oid FROM t LEFT JOIN (VALUES (4)) v ON t.b = t.id) r2 LEFT JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y) FROM o ORDER BY 2;
SELECT 'g12 three', o.c, (SELECT sum(r7.id) FROM (SELECT t.id x, o.id oid FROM (VALUES (4)) v RIGHT JOIN t ON t.b = t.id) r2 LEFT JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y CROSS JOIN u r7) FROM o ORDER BY 2;
SELECT 'g13 cross in it', o.c, (SELECT count(*) FROM (SELECT t.id x, o.id oid FROM (VALUES (4)) v JOIN t ON t.b = v.column1 - 3) r2 LEFT JOIN (SELECT o.c y FROM u) r5 ON r2.x = r5.y) FROM o ORDER BY 2;
DROP TABLE o, t, u, w;
-- A CTE of a LATERAL item reads the items beside it.
CREATE TABLE o (x int, y int); INSERT INTO o VALUES (1, 10), (2, 20), (3, 30);
CREATE TABLE t (id int, a int, b int); INSERT INTO t SELECT i, i % 4, i % 3 FROM generate_series(1, 12) i; CREATE TABLE u (id int, a int); INSERT INTO u SELECT i, i % 4 FROM generate_series(1, 5) i;
SELECT 'x1', count(*) FROM t LEFT JOIN LATERAL (WITH w AS MATERIALIZED (SELECT u.a FROM u WHERE u.id = t.a) SELECT p.a x, q.a y FROM w p JOIN w q ON true) l ON t.id = l.y;
SELECT 'x2 full above', count(*) FROM (SELECT t.a x, l.y FROM t LEFT JOIN LATERAL (WITH w AS MATERIALIZED (SELECT u.a FROM u WHERE u.id = t.a) SELECT p.a x, q.a y FROM w p JOIN w q ON true) l ON t.b = l.y) r FULL JOIN o ON r.y = o.x;
SELECT 'x3 one cte scan', count(*) FROM (SELECT t.a x, l.y FROM t LEFT JOIN LATERAL (WITH w AS MATERIALIZED (SELECT u.a y FROM u WHERE u.id = t.a) SELECT y FROM w) l ON t.b = l.y) r FULL JOIN o ON r.y = o.x;
SELECT 'x4 left above', count(*) FROM (SELECT t.a x, l.y FROM t LEFT JOIN LATERAL (WITH w AS MATERIALIZED (SELECT u.a y FROM u WHERE u.id = t.a) SELECT y FROM w) l ON t.b = l.y) r LEFT JOIN o ON r.y = o.x;
SELECT 'x5 inner', count(*) FROM t JOIN LATERAL (WITH w AS MATERIALIZED (SELECT u.a y FROM u WHERE u.id = t.a) SELECT y FROM w) l ON t.b = l.y JOIN o ON o.x = l.y;
SELECT 'x6 left, limit', count(*) FROM t LEFT JOIN LATERAL (WITH w AS MATERIALIZED (SELECT u.a y FROM u WHERE u.id = t.a) SELECT y FROM w) l ON true;
SELECT 'x7 redundant or', id FROM t WHERE (a + 5 = 7 OR a + 5 = 7) ORDER BY 1 LIMIT 5;
DROP TABLE o, t, u;
-- GROUP BY 1 over an expression with sub-selects in it: the same query, bound twice.
CREATE TABLE o (x int); INSERT INTO o VALUES (1), (2); CREATE TABLE t (a int, b int); INSERT INTO t VALUES (1, 1), (3, 1), (9, 2);
SELECT 'k1', x, (SELECT CASE WHEN t.a < (SELECT 5) THEN o.x END FROM t GROUP BY 1 ORDER BY 1 LIMIT 1) FROM o ORDER BY 2;
SELECT 'k2', CASE WHEN t.a < (SELECT max(x) FROM o) THEN 1 END, count(*) FROM t GROUP BY 2 ORDER BY 2;
SELECT 'k3', x, (SELECT count(*) FROM (SELECT t.a < (SELECT max(b) FROM t t2) FROM t WHERE t.b = o.x GROUP BY 1) z) FROM o ORDER BY 2;
SELECT 'k4', x, (SELECT t.a + (SELECT max(b) FROM t) + o.x FROM t GROUP BY 1 ORDER BY 1 LIMIT 1) FROM o ORDER BY 2;
SELECT 'k5', x, (SELECT t.a + (SELECT max(b) FROM t) FROM t GROUP BY 1 ORDER BY 1 LIMIT 1) FROM o ORDER BY 2;
SELECT 'k6', x, (SELECT t.a + (SELECT 5) FROM t WHERE t.b = o.x GROUP BY 1 ORDER BY 1 LIMIT 1) FROM o ORDER BY 2;
DROP TABLE o, t;
-- Its sub-selects deeper down.
CREATE TABLE t (a int, b int); INSERT INTO t VALUES (1, 1), (3, 1), (9, 2); CREATE TABLE u (id int, c int); INSERT INTO u VALUES (1,1),(2,3);
SELECT (SELECT (SELECT t.a)) FROM t GROUP BY 1 ORDER BY 1;
SELECT (SELECT t.a) FROM t GROUP BY 1 ORDER BY 1;
SELECT (WITH w AS (SELECT u.id x, t.a y FROM u) SELECT count(*) FROM w p JOIN w q ON q.y > p.x) FROM t GROUP BY 1 ORDER BY 1;
SELECT (SELECT count(*) FROM u WHERE EXISTS (SELECT 1 FROM u u2 WHERE u2.c = t.b)) FROM t GROUP BY 1 ORDER BY 1;
SELECT t.b, (SELECT (SELECT t.b)) FROM t GROUP BY t.b, (SELECT (SELECT t.b)) ORDER BY 1;
SELECT (SELECT (SELECT t.a) + sum(u.id) FROM u) FROM t GROUP BY 1 ORDER BY 1;
SELECT (SELECT (SELECT t.a)) FROM t GROUP BY b ORDER BY 1;
DROP TABLE t, u;
-- A sub-select inside one that has a value of the query around, or a GROUP BY of it.
CREATE TABLE o (id int, c int, z int); INSERT INTO o VALUES (101, 1, 7), (102, 2, 8), (103, 50, 9);
CREATE TABLE t (id int, a int, b int); INSERT INTO t SELECT i, i % 4, i % 3 FROM generate_series(1, 12) i; CREATE TABLE u (id int, a int); INSERT INTO u SELECT i, i % 4 FROM generate_series(1, 5) i; CREATE TABLE w (n int); INSERT INTO w VALUES (1), (2);
SELECT 's1', o.id, (SELECT count(*) FROM (SELECT (SELECT o.c) y GROUP BY 1) q JOIN t ON q.y = t.id JOIN u ON t.a < o.z) FROM o ORDER BY 2;
SELECT 's2', o.id, l.n FROM o CROSS JOIN LATERAL (SELECT count(*) n FROM (SELECT (SELECT o.c) y GROUP BY 1) q JOIN t ON q.y = t.id JOIN u ON t.a < o.z) l ORDER BY 2;
SELECT 's3', o.id, l.* FROM o CROSS JOIN LATERAL (SELECT u.id, t.a FROM (SELECT max(o.c) OVER () y) q JOIN t ON q.y = t.id JOIN u ON t.a < o.z - 6) l ORDER BY 2, 3, 4;
SELECT 's4', o.id, l.* FROM o CROSS JOIN LATERAL (SELECT u.id, t.a FROM (SELECT o.c y FROM w GROUP BY 1) q JOIN t ON q.y = t.id JOIN u ON u.a < o.z - 6) l ORDER BY 2, 3, 4;
SELECT 's5', o.id, (SELECT count(*) FROM (SELECT o.c y FROM w OFFSET 0) q JOIN t ON q.y = t.id JOIN u ON u.a < o.z - 6) FROM o ORDER BY 2;
SELECT 's6', o.id, (SELECT count(*) FROM (SELECT o.c + 0 y, count(*) FROM w GROUP BY 1) q JOIN t ON q.y >= t.id JOIN u ON u.a < o.z - 6 AND t.b <> o.c) FROM o ORDER BY 2;
SELECT 's7', o.id, (SELECT count(*) FROM (SELECT DISTINCT o.c y FROM w) q CROSS JOIN t WHERE t.a < o.z - 6 AND t.id >= q.y) FROM o ORDER BY 2;
SELECT 's8 as found', o.id, l.* FROM o CROSS JOIN LATERAL (SELECT 0 a, 0 b FROM w WHERE w.n = o.id UNION SELECT u.id, t.a FROM (SELECT (WITH c AS (SELECT o.c y) SELECT q.y FROM c JOIN c q ON q.y = o.c) y GROUP BY 1) q JOIN t ON q.y = t.id JOIN u ON t.a < o.z - 6) l ORDER BY 2, 3, 4;
DROP TABLE o, t, u, w;
-- An index-only scan has the columns of what is computed at it.
CREATE TABLE l (id int, b int); INSERT INTO l SELECT i, i % 5 FROM generate_series(1, 20) i; CREATE INDEX ON l (b); CREATE TABLE r (id int, a int, b int); INSERT INTO r SELECT i, i + 100, i % 5 FROM generate_series(1, 400) i; CREATE INDEX ON r (b); VACUUM ANALYZE l; VACUUM ANALYZE r;
SET max_parallel_workers_per_gather=0;
SET random_page_cost = 0.01; SET cpu_index_tuple_cost = 0.0001;
SELECT 'n1', count(x.y), sum(x.y) FROM l LEFT JOIN (SELECT b, coalesce(a, 7) y FROM r) x ON l.b = x.b;
SELECT 'n2', count(x.y), sum(x.y) FROM l LEFT JOIN (SELECT b, coalesce(a, 7) y FROM r) x ON l.b = x.b AND l.id < 5;
SELECT 'n3', count(x.y), sum(x.y) FROM l JOIN l l2 ON l.id = l2.id LEFT JOIN (SELECT b, coalesce(a, 7) y FROM r) x ON l.b = x.b;
SELECT 'n4', count(x.y), sum(x.y) FROM l LEFT JOIN (SELECT r.b, coalesce(r.a, 7) y FROM r LEFT JOIN l l2 ON r.id = l2.id) x ON l.b = x.b;
SELECT 'n5', count(x.y), sum(x.y) FROM l LEFT JOIN (SELECT r.b, coalesce(r.a, 7) y FROM l l2 LEFT JOIN r ON r.b = l2.id) x ON l.b = x.b;
SELECT 'n6', count(x.y), sum(x.y) FROM (SELECT r.b, coalesce(r.a, 7) y FROM l l2 LEFT JOIN r ON r.b = l2.id) x FULL JOIN l ON l.b = x.b;
SET enable_hashjoin=off;
SELECT 'n1', count(x.y), sum(x.y) FROM l LEFT JOIN (SELECT b, coalesce(a, 7) y FROM r) x ON l.b = x.b;
SELECT 'n4', count(x.y), sum(x.y) FROM l LEFT JOIN (SELECT r.b, coalesce(r.a, 7) y FROM r LEFT JOIN l l2 ON r.id = l2.id) x ON l.b = x.b;
SELECT 'n5', count(x.y), sum(x.y) FROM l LEFT JOIN (SELECT r.b, coalesce(r.a, 7) y FROM l l2 LEFT JOIN r ON r.b = l2.id) x ON l.b = x.b;
SET enable_nestloop=off;
SELECT 'n1', count(x.y), sum(x.y) FROM l LEFT JOIN (SELECT b, coalesce(a, 7) y FROM r) x ON l.b = x.b;
SELECT 'n5', count(x.y), sum(x.y) FROM l LEFT JOIN (SELECT r.b, coalesce(r.a, 7) y FROM l l2 LEFT JOIN r ON r.b = l2.id) x ON l.b = x.b;
SELECT 'n6', count(x.y), sum(x.y) FROM (SELECT r.b, coalesce(r.a, 7) y FROM l l2 LEFT JOIN r ON r.b = l2.id) x FULL JOIN l ON l.b = x.b;
RESET ALL;
SET search_path = a365p;
DROP TABLE l, r;
-- Values alike in a kept analysis: a clause every arm of an OR has.
CREATE TABLE lp (id int PRIMARY KEY, a int, b int); INSERT INTO lp SELECT i, i % 10, i % 7 FROM generate_series(1, 100) i; CREATE INDEX ON lp (a); CREATE INDEX ON lp ((a + 1)); ANALYZE lp;
SELECT count(*) FROM lp WHERE a + 1 = 5 OR a + 1 = 5;
SELECT count(*) FROM lp WHERE a + 1 = 6 OR a + 1 = 6;
SELECT count(*) FROM lp WHERE a + 1 = 7 OR a + 1 = 7;
SELECT count(*) FROM lp WHERE a + 1 = 7 OR a + 1 = 8;
SELECT count(*) FROM lp WHERE a + 1 = 8 OR a + 1 = 8;
SELECT count(*) FROM lp WHERE a = 5 OR a = 5;
SELECT count(*) FROM lp WHERE a = 5 OR a = 6;
SELECT count(*) FROM lp WHERE a = 5 OR a = 6 OR a = 5;
SELECT count(*) FROM lp WHERE a = 6 OR a = 6 OR a = 6;
SELECT count(*) FROM lp WHERE a IN (3, 3) OR a IN (3, 3);
SELECT count(*) FROM lp WHERE a IN (4, 5) OR a IN (4, 5);
SELECT count(*) FROM lp WHERE a IN (4, 5) OR a IN (4, 6);
SELECT count(*) FROM lp WHERE (a = 4 AND b = 1) OR (a = 4 AND b = 2);
SELECT count(*) FROM lp WHERE (a = 4 AND b = 1) OR (a = 5 AND b = 2);
SELECT count(*) FROM lp WHERE (a = 4 AND b = 1) OR (a = 4 AND b = 1);
SELECT count(*) FROM lp WHERE CASE WHEN a = 4 THEN b = 1 OR b = 1 END;
SELECT count(*) FROM lp WHERE CASE WHEN a = 4 THEN b = 1 OR b = 2 END;
SELECT count(*) FROM lp WHERE CASE WHEN a = 4 THEN b = 2 OR b = 2 END;
PREPARE p1(int,int) AS SELECT count(*) FROM lp WHERE a + 1 = $1 OR a + 1 = $2;
EXECUTE p1(5,6); EXECUTE p1(5,7); EXECUTE p1(5,8); EXECUTE p1(5,9); EXECUTE p1(5,5); EXECUTE p1(6,6); EXECUTE p1(6,7);
PREPARE p2(int,int,int,int) AS SELECT count(*) FROM lp WHERE (a = $1 AND b = $2) OR (a = $3 AND b = $4);
EXECUTE p2(4,1,5,2); EXECUTE p2(4,1,5,3); EXECUTE p2(4,1,4,2); EXECUTE p2(4,1,4,1); EXECUTE p2(4,1,5,1); EXECUTE p2(4,1,5,6); EXECUTE p2(4,1,4,2);
DROP TABLE lp;
-- A partitionwise join below an outer join: the clause its class implies, the class's other member outside.
SET enable_partitionwise_join=on;
CREATE TABLE pw_a (n1 int, n2 int) PARTITION BY LIST (n1);
CREATE TABLE pw_a1 PARTITION OF pw_a FOR VALUES IN (0,1,2,3);
CREATE TABLE pw_a2 PARTITION OF pw_a DEFAULT;
CREATE TABLE pw_b (n1 int, n3 int, a int) PARTITION BY LIST (n1);
CREATE TABLE pw_b1 PARTITION OF pw_b FOR VALUES IN (0,1,2,3);
CREATE TABLE pw_b2 PARTITION OF pw_b DEFAULT;
CREATE TABLE pw_t (x int);
INSERT INTO pw_b VALUES (7,2,1),(62,0,2);
INSERT INTO pw_a VALUES (62,7);
ANALYZE pw_a; ANALYZE pw_b; ANALYZE pw_t;
SELECT count(*) FROM pw_a r1 JOIN pw_b r2 ON r2.n1 = r1.n2 JOIN pw_b r3 ON r2.n1 = r3.n3 AND r1.n1 = r3.n1 LEFT JOIN pw_t ON r3.a = 1;
EXPLAIN (COSTS OFF) SELECT count(*) FROM pw_a r1 JOIN pw_b r2 ON r2.n1 = r1.n2 JOIN pw_b r3 ON r2.n1 = r3.n3 AND r1.n1 = r3.n1 LEFT JOIN pw_t ON r3.a = 1;
RESET ALL;
SET search_path = a365p;
DROP TABLE pw_a, pw_b, pw_t;
-- A value computed at the inner side of a loop, in a clause that goes into it.
CREATE TABLE r1 (id int, b int, c int); INSERT INTO r1 SELECT i, i * 7 % 9, i * 7 % 4 FROM generate_series(1, 40) i; CREATE UNIQUE INDEX ON r1 (id);
CREATE TABLE r2 (a int, c int); INSERT INTO r2 SELECT i * 5 % 9, i * 7 % 40 FROM generate_series(1, 40) i;
CREATE TABLE r3 (b int); INSERT INTO r3 SELECT i * 5 % 9 FROM generate_series(1, 40) i;
CREATE TABLE r4 (a int, b int, c int) PARTITION BY LIST (a); CREATE TABLE r4_1 PARTITION OF r4 FOR VALUES IN (0, 1); CREATE TABLE r4_2 PARTITION OF r4 DEFAULT; INSERT INTO r4 SELECT i % 4, i * 11 % 9, i % 3 FROM generate_series(1, 80) i; CREATE INDEX ON r4 (b, c); CREATE INDEX ON r4 (a, b);
CREATE TABLE r5 (a int, c int); INSERT INTO r5 SELECT i * 3 % 9, i * 11 % 4 FROM generate_series(1, 40) i;
VACUUM ANALYZE r1; VACUUM ANALYZE r2; VACUUM ANALYZE r3; VACUUM ANALYZE r4; VACUUM ANALYZE r5;
SET enable_seqscan = off;
SELECT count(*), sum(s.b) FROM (SELECT 1 b FROM r3 JOIN r5 ON r3.b = r5.a) q LEFT JOIN (SELECT r4.a id, r2.a a, coalesce(r4.a) b FROM r2 JOIN r1 ON r2.a = r1.b AND r2.a = r1.c JOIN r4 ON r2.c = r4.b) s ON q.b = s.id WHERE s.b = s.a;
RESET ALL;
SET search_path = a365p;
DROP TABLE r1, r2, r3, r4, r5;
-- A Memoize looks up by the outer row's column as it is once a sub-select around is pulled up.
CREATE TABLE m1 (a int, c int); INSERT INTO m1 SELECT i * 3 % 12, CASE WHEN i % 5 > 0 THEN i * 7 % 5 END FROM generate_series(1, 50) i;
CREATE TABLE m2 (a int, b int); INSERT INTO m2 SELECT CASE WHEN i % 6 > 0 THEN i * 5 % 5 END, i % 9 FROM generate_series(1, 50) i; CREATE INDEX ON m2 (a, b);
CREATE TABLE m3 (id int, a int, b int, c int) PARTITION BY LIST (a); CREATE TABLE m3a PARTITION OF m3 FOR VALUES IN (0, 1, 2); CREATE TABLE m3b PARTITION OF m3 DEFAULT; INSERT INTO m3 SELECT i, i % 5, i % 4, i % 5 FROM generate_series(1, 300) i; CREATE INDEX ON m3 (a, b);
ANALYZE m1; ANALYZE m2;
SET random_page_cost = 0.1;
SELECT count(*), count(s.b), sum(s.c) FROM (SELECT m3.b AS id, m3.c AS a, m2.b AS b, m1.a AS c, 0 AS v FROM (m1 FULL JOIN m2 ON m1.c = m2.a) LEFT JOIN m3 ON m2.a = m3.a) s;
RESET random_page_cost;
DROP TABLE m1, m2, m3;
-- A DISTINCT over the ORDER BY's Sort keeps its order: a cursor's plan, whose parallel form would sort again.
CREATE TABLE a AS SELECT 'a' || i AS p, i % 7 AS n, 's' || i % 20 AS s FROM generate_series(1, 3) i;
CREATE TABLE b AS SELECT 'b' || i AS p, 's' || i % 40 AS s, 't' || i % 20 AS t FROM generate_series(1, 60) i;
CREATE TABLE c AS SELECT 't' || i % 20 AS s FROM generate_series(1, 3) i;
ANALYZE a; ANALYZE b; ANALYZE c;
SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0;
BEGIN;
DECLARE cu CURSOR FOR SELECT DISTINCT a.n, b.p FROM c JOIN b ON c.s = b.t JOIN a ON a.s = b.s ORDER BY 1 DESC, 2;
FETCH 2 FROM cu;
FETCH ALL FROM cu;
COMMIT;
RESET parallel_setup_cost; RESET parallel_tuple_cost; RESET min_parallel_table_scan_size;
DROP TABLE a, b, c;
-- A CTE is read through a sub-select of a sub-select, or runs below a join of the LATERAL item that reads it: the rows
-- around it are the ones where it is written.
CREATE TABLE t (id int, b int); INSERT INTO t VALUES (1, 1);
SELECT o.x, (WITH c AS MATERIALIZED (SELECT o.x y) SELECT (SELECT sum(t.b + (SELECT y FROM c)) FROM t WHERE t.ctid = '(0,1)')) FROM (VALUES (1), (2), (3)) o(x) ORDER BY 1;
SELECT o.x, (WITH c AS MATERIALIZED (SELECT o.x y) SELECT sum(l.k) FROM t, LATERAL (WITH d AS MATERIALIZED (SELECT c.y + t.b k FROM c) SELECT k FROM d) l) FROM (VALUES (1), (2), (3)) o(x) ORDER BY 1;
SELECT o.x, (WITH c AS MATERIALIZED (SELECT o.x y) SELECT sum(l.k) FROM t, LATERAL (SELECT sum(c.y + t.b) k FROM c) l) FROM (VALUES (1), (2), (3)) o(x) ORDER BY 1;
DROP TABLE t;
-- A LATERAL join in a LATERAL item is pulled up: what a join keeps of its clauses for EXPLAIN reads nothing.
CREATE TABLE o (id int PRIMARY KEY, x int, z int); INSERT INTO o SELECT i, i % 50, i * 3 % 700 FROM generate_series(1, 2000) i;
CREATE TABLE t (id int PRIMARY KEY, a int, b int); INSERT INTO t SELECT i, i % 300, i % 30 FROM generate_series(1, 6000) i; CREATE INDEX ON t (a);
CREATE TABLE u (id int PRIMARY KEY, a int, b int); INSERT INTO u SELECT i, i % 40, i % 9 FROM generate_series(1, 900) i;
VACUUM ANALYZE o; VACUUM ANALYZE t; VACUUM ANALYZE u;
EXPLAIN (COSTS OFF) SELECT count(*), sum(l.k) FROM o o0 JOIN LATERAL (SELECT r.k FROM u r4 JOIN LATERAL (SELECT r7.a k, r8.b v FROM u r7 JOIN t r8 ON r8.a = r7.a WHERE r8.b = r4.id) r ON r.k < o0.z WHERE r4.a = o0.x) l ON true;
DROP TABLE o, t, u;
-- A sub-select in a pulled-up one is planned twice: its join comes in the ORDER BY's order the second time too.
CREATE TABLE t (id int PRIMARY KEY, a int); INSERT INTO t SELECT i, i % 4 FROM generate_series(1, 24) i; CREATE INDEX ON t (a);
CREATE TABLE u (id int PRIMARY KEY, a int); INSERT INTO u SELECT i, i % 4 FROM generate_series(1, 7) i;
ANALYZE t; ANALYZE u;
SELECT y FROM (SELECT y FROM (SELECT u.a y FROM u JOIN t b ON b.a = u.a ORDER BY 1 LIMIT 2) x) l;
SELECT y FROM (SELECT y FROM (SELECT u.a y FROM u JOIN t b ON b.a = u.a ORDER BY 1) x) l LIMIT 2;
SELECT y FROM (SELECT y FROM (SELECT u.a + 1 y FROM u JOIN t b ON b.a = u.a ORDER BY u.a DESC OFFSET 1 LIMIT 2) x WHERE y > 0) l;
CREATE TABLE o (id int PRIMARY KEY, x int); INSERT INTO o SELECT i, i % 50 FROM generate_series(1, 300) i;
CREATE TABLE v (id int PRIMARY KEY, a int, b int); INSERT INTO v SELECT i, i % 40, i % 9 FROM generate_series(1, 900) i; CREATE INDEX ON v (b, a);
CREATE TABLE w (id int PRIMARY KEY, a int); INSERT INTO w SELECT i, i % 300 FROM generate_series(1, 6000) i;
VACUUM ANALYZE o; VACUUM ANALYZE v; VACUUM ANALYZE w;
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT k, v FROM (SELECT v.a k, v.id v FROM o o2 JOIN v v2 ON v2.b = o2.id JOIN w ON w.id = o2.id JOIN v ON v.a = w.a WHERE v.a = o.x AND w.a < v.id ORDER BY 1, 2 LIMIT 3) y) l ON true WHERE o.id < 4;
DROP TABLE t, u, o, v, w;
-- An Incremental Sort counts on the order of the merge join below it, which the parallel plan's hash join doesn't have.
CREATE TABLE a (id int, a int, b int, c int, v int); INSERT INTO a SELECT i, i % 6, i % 4 + 2, i * 5 % 6, i FROM generate_series(1, 18) i;
CREATE TABLE d (id int, a int, b int, c int, v int); INSERT INTO d VALUES (39, 5, 0, 3, 1), (40, 3, 0, 1, 2), (41, 4, 0, 1, 2);
CREATE TABLE p (id int, a int, b int, c int, v int) PARTITION BY LIST (a); CREATE TABLE p1 PARTITION OF p FOR VALUES IN (0, 1); CREATE TABLE p2 PARTITION OF p FOR VALUES IN (2, NULL);
CREATE TABLE p3 PARTITION OF p FOR VALUES IN (3, 4, 5); CREATE TABLE p4 PARTITION OF p DEFAULT; INSERT INTO p SELECT i, i % 8, i * 5 % 8, i * 3 % 8, i FROM generate_series(1, 71) i; CREATE INDEX ON p (b, c);
ANALYZE a; ANALYZE d; ANALYZE p;
SET enable_nestloop = off; SET enable_seqscan = off; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; SET join_collapse_limit = 2;
SELECT count(*), sum(d.a) FROM a LEFT JOIN (p JOIN d ON p.b = d.a) ON a.c = d.c AND a.b = p.b;
RESET ALL;
SET search_path = a365p;
DROP TABLE a, d, p;
-- A join that passes a value in checks no clause on the columns a semi join below it has dropped.
CREATE TABLE t2 (n1 numeric UNIQUE DEFERRABLE, s1 text); INSERT INTO t2 VALUES (4, 'k6'); VACUUM ANALYZE t2;
CREATE TABLE t6 (n1 numeric PRIMARY KEY DEFERRABLE); INSERT INTO t6 SELECT * FROM generate_series(1, 7); ANALYZE t6;
CREATE TABLE h (n1 int2, s1 text, n3 int8); CREATE TABLE h1 () INHERITS (h); INSERT INTO h1 VALUES (4, 'k6', 4); ANALYZE h;
BEGIN;
DECLARE cu CURSOR FOR SELECT 1 FROM h r1 JOIN t2 r4 ON r1.s1 <= r4.s1 JOIN h r5 ON r5.n1 = r4.n1 WHERE (r5.n1, r1.s1) IN (SELECT r7.n1, r7.s1 FROM t2 r6 JOIN t2 r7 ON r5.n3 = r6.n1 AND r6.n1 IN (SELECT n1 FROM t6));
FETCH ALL FROM cu;
COMMIT;
DROP TABLE t2, t6, h, h1;
DROP SCHEMA a365p CASCADE;
