-- EXISTS over a sub-select in FROM that groups, or is a set operation (agent 368): 18.6 joins it, its rows made once. The outer
-- row's condition goes into such a sub-select as it is bound; it comes out again for the join.
CREATE TABLE a368g_t (id int PRIMARY KEY, w text, n int);
CREATE TABLE a368g_u (w text, n int, k int);
CREATE TABLE a368g_v (w text, n int);
INSERT INTO a368g_t SELECT g, CASE WHEN g % 7 > 0 THEN 'w' || g % 40 END, nullif(g % 11, 5) FROM generate_series(1, 200) g;
INSERT INTO a368g_u SELECT CASE WHEN g % 9 > 0 THEN 'w' || g % 25 END, nullif(g % 6, 2), g % 4 FROM generate_series(1, 300) g;
INSERT INTO a368g_v SELECT 'w' || g, g FROM generate_series(10, 60) g;
ANALYZE a368g_t, a368g_u, a368g_v;
SET max_parallel_workers_per_gather = 0;
-- One key.
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q WHERE q.w = t.w);
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q WHERE q.w = t.w);
-- Its aggregates asked too, of the whole group; HAVING, the grouped rows' own condition; two keys, one of them in another order.
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w, count(*) AS c FROM a368g_u GROUP BY w) q WHERE q.w = t.w AND q.c > 11);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT w, count(*) AS c FROM a368g_u GROUP BY w) q WHERE q.w = t.w AND q.c > 11);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT count(*) AS c, w FROM a368g_u GROUP BY w) q WHERE q.w = t.w AND q.c > t.n);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w, max(n) AS m FROM a368g_u WHERE k < 3 GROUP BY w HAVING min(n) = 0) q WHERE q.w = t.w AND q.m >= t.n);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT n, w FROM a368g_u GROUP BY w, n) q WHERE q.w = t.w AND q.n = t.n);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT n, w FROM a368g_u GROUP BY w, n) q WHERE q.w = t.w AND q.n = t.n);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w, sum(n) AS s FROM a368g_u GROUP BY w) q WHERE q.w = t.w AND q.w > 'w1' AND q.s <> t.n);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q WHERE q.w > t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q WHERE q.w IS NOT DISTINCT FROM t.w);
-- Grouped over a join, joined itself, a key that is an expression, grouping sets.
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT u.w, count(*) AS c FROM a368g_u u JOIN a368g_v v ON v.w = u.w GROUP BY u.w) q WHERE q.w = t.w AND q.c > 1);
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q JOIN a368g_v v ON v.w = q.w WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q JOIN a368g_v v ON v.w = q.w WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q LEFT JOIN a368g_v v ON v.w = q.w WHERE q.w = t.w AND v.w IS NULL);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT upper(w) AS b FROM a368g_u GROUP BY upper(w)) q WHERE q.b = upper(t.w));
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w, n FROM a368g_u GROUP BY ROLLUP (w, n)) q WHERE q.w = t.w AND q.n IS NULL);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT count(*) AS c FROM a368g_u) q WHERE q.c > t.id);
-- HAVING; a condition on an aggregate alone, on one of two of a type, on a column of the outer row alone.
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w HAVING min(k) = 0) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w HAVING min(k) = 0) q WHERE q.w = t.w);
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT max(n) AS m, w FROM a368g_u GROUP BY w) q WHERE q.m = t.n);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT max(n) AS m, w FROM a368g_u GROUP BY w) q WHERE q.m = t.n);
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT count(*) AS c, w, count(n) AS d FROM a368g_u GROUP BY w) q WHERE q.d = t.id);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT count(*) AS c, w, count(n) AS d FROM a368g_u GROUP BY w) q WHERE q.d = t.id);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT min(k) AS a, max(k) AS b, w FROM a368g_u GROUP BY w HAVING sum(k) > 3) q WHERE q.b > t.n AND q.a < t.n);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT DISTINCT w FROM a368g_u) q WHERE q.w = t.w AND t.n > 2);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q WHERE q.w = t.w AND t.n > 2);
-- Grouped by the column its tables are joined on.
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u u JOIN a368g_v v USING (w) GROUP BY w) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u u JOIN a368g_v v USING (w) GROUP BY w) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT v.w, count(*) AS c FROM a368g_u u, a368g_v v, a368g_u x WHERE u.w = v.w AND x.w = u.w AND x.k = 1 GROUP BY v.w) q WHERE q.w = t.w AND q.c > 20);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT u.w FROM a368g_u u LEFT JOIN a368g_v v USING (w) WHERE v.n IS NULL GROUP BY u.w) q WHERE q.w = t.w);
-- A function's call, and a policy with a sub-select of its own, stay with the sub-select's table.
CREATE FUNCTION a368g_f(int) RETURNS bool LANGUAGE plpgsql AS 'BEGIN RETURN $1 > 1; END';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u WHERE a368g_f(k) GROUP BY w) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u WHERE a368g_f(k) GROUP BY w) q WHERE q.w = t.w);
CREATE ROLE a368g_r;
GRANT ALL ON a368g_t, a368g_u, a368g_v TO a368g_r;
ALTER TABLE a368g_u ENABLE ROW LEVEL SECURITY;
CREATE POLICY p ON a368g_u USING (n IN (SELECT v.n % 3 FROM a368g_v v WHERE v.n < 40));
CREATE FUNCTION a368g_see(int, int) RETURNS bool LANGUAGE plpgsql COST 0.0001 AS 'BEGIN IF $1 > 2 THEN RAISE EXCEPTION ''saw a hidden row''; END IF; RETURN $2 < 3; END';
SET ROLE a368g_r;
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT w, max(n) AS m FROM a368g_u WHERE a368g_see(n, k) GROUP BY w) q WHERE q.w = t.w AND q.m = t.n);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT n FROM a368g_u WHERE a368g_see(n, k) GROUP BY n) q WHERE q.n = t.n);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u WHERE a368g_see(n, k) UNION SELECT w FROM a368g_v WHERE n > 50) q WHERE q.w = t.w);
RESET ROLE;
DROP POLICY p ON a368g_u;
ALTER TABLE a368g_u DISABLE ROW LEVEL SECURITY;
-- Set operations.
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u UNION SELECT w FROM a368g_v) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u UNION SELECT w FROM a368g_v) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u UNION SELECT w FROM a368g_v) q WHERE q.w = t.w);
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_v EXCEPT SELECT w FROM a368g_u) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_v EXCEPT SELECT w FROM a368g_u) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT w FROM a368g_v EXCEPT ALL SELECT w FROM a368g_u) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w, n FROM a368g_u INTERSECT SELECT w, n % 6 FROM a368g_v) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u UNION SELECT 'w33') q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM ((SELECT w FROM a368g_u EXCEPT SELECT w FROM a368g_v) UNION ALL SELECT w FROM a368g_v WHERE n > 30) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u UNION SELECT w::varchar FROM a368g_v) q WHERE q.w = t.w AND q.w <> 'w' || t.n);
-- What reads the outer row inside the sub-select itself is no join: the group is of the rows left.
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w, count(*) AS c FROM a368g_u u WHERE u.n = t.n GROUP BY w) q WHERE q.w = t.w AND q.c > 1);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w, count(*) AS c FROM a368g_u u WHERE u.n = t.n GROUP BY w) q WHERE q.w = t.w AND q.c > 1);
SELECT count(*), sum(id) FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT w, count(*) AS c FROM a368g_u u WHERE u.w = t.w GROUP BY w) q WHERE q.c > 11);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u u WHERE u.n = t.n EXCEPT SELECT w FROM a368g_v v WHERE v.n = t.n) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w, count(*) AS c FROM a368g_u GROUP BY w HAVING count(*) > t.id) q WHERE q.w = t.w);
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w, count(*) FILTER (WHERE n < t.n) AS c FROM a368g_u GROUP BY w) q WHERE q.w = t.w AND q.c > 1);
-- A condition that can tell equal keys apart stays above the grouping.
CREATE COLLATION a368g_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE a368g_c (w text COLLATE a368g_ci, n int);
INSERT INTO a368g_c VALUES ('a', 1), ('A', 2), ('b', 3), ('B', 3), ('c', 4);
CREATE TABLE a368g_d (id int, w text COLLATE a368g_ci, x text);
INSERT INTO a368g_d VALUES (1, 'A', 'A'), (2, 'B', 'b'), (3, 'C', 'C'), (4, 'd', 'd');
SELECT id FROM a368g_d d WHERE EXISTS (SELECT 1 FROM (SELECT w, sum(n) AS s FROM a368g_c GROUP BY w) q WHERE q.w = d.w AND q.s = 3) ORDER BY id;
SELECT id FROM a368g_d d WHERE NOT EXISTS (SELECT 1 FROM (SELECT w, sum(n) AS s FROM a368g_c GROUP BY w) q WHERE q.w = d.w AND q.s = 3) ORDER BY id;
SELECT id FROM a368g_d d WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_c UNION SELECT 'D') q WHERE q.w = d.w) ORDER BY id;
-- In a DELETE, an UPDATE, and twice in one statement.
BEGIN;
DELETE FROM a368g_t t WHERE NOT EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q WHERE q.w = t.w) AND id < 40;
UPDATE a368g_t t SET n = -1 WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_v EXCEPT SELECT w FROM a368g_u) q WHERE q.w = t.w);
SELECT count(*), sum(n) FROM a368g_t;
ROLLBACK;
SELECT count(*), sum(id) FROM a368g_t t WHERE EXISTS (SELECT 1 FROM (SELECT w FROM a368g_u GROUP BY w) q WHERE q.w = t.w) AND NOT EXISTS (SELECT 1 FROM (SELECT n FROM a368g_v GROUP BY n) q WHERE q.n = t.id);
DROP TABLE a368g_t, a368g_u, a368g_v, a368g_c, a368g_d;
DROP COLLATION a368g_ci;
DROP FUNCTION a368g_f, a368g_see;
DROP ROLE a368g_r;
RESET max_parallel_workers_per_gather;
