-- What a set operation's arm and a subquery's column that are expressions cost and count (agent 361).
-- ROW(...)::composite runs no cast of the row: the constructor takes the type and each field is converted to
-- its column's (coerce_record_to_complex), so it costs its fields' conversions. A set operation's groups are
-- estimated in each arm's own query, where an expression counts by the columns it reads; from the query above,
-- a subquery's column that is an expression is a Var without statistics (200). A hashed grouping over a
-- subquery whose scan isn't shown names the key as the scan computes it. And a domain's column, which sorts by
-- its base type's operator class, keeps a set operation's arms from being merged, as varchar does.
CREATE TABLE a361e_a (id int, n numeric, t text, e int2) WITH (autovacuum_enabled = off);
CREATE TABLE a361e_b (id int, n numeric, t text, e int2) WITH (autovacuum_enabled = off);
INSERT INTO a361e_a SELECT g, (g % 7) + CASE g % 3 WHEN 0 THEN 0.0 WHEN 1 THEN 0.00 ELSE 0.000 END, 't' || g % 11, g % 7 FROM generate_series(1, 2000) g;
INSERT INTO a361e_b SELECT g, (g % 9) + CASE g % 3 WHEN 0 THEN 0.000 WHEN 1 THEN 0.0 ELSE 0.00 END, 't' || g % 13, g % 9 FROM generate_series(1, 3000) g;
ANALYZE a361e_a; ANALYZE a361e_b;
CREATE TYPE a361e_pair AS (a int, b numeric);
CREATE DOMAIN a361e_dom AS int;
CREATE TABLE a361e_d1 (d a361e_dom, i int) WITH (autovacuum_enabled = off);
CREATE TABLE a361e_d2 (d a361e_dom, i int) WITH (autovacuum_enabled = off);
INSERT INTO a361e_d1 SELECT g % 9, g FROM generate_series(1, 2000) g;
INSERT INTO a361e_d2 SELECT g % 8, g FROM generate_series(1, 3000) g;
ANALYZE a361e_d1; ANALYZE a361e_d2;
SET max_parallel_workers_per_gather = 0;
-- The row constructor's cost: no conversion, an I/O conversion of a field, a cast function and a folded constant.
EXPLAIN SELECT ROW(id % 50, n)::a361e_pair FROM a361e_a;
EXPLAIN SELECT ROW(id, t)::a361e_pair FROM a361e_a;
EXPLAIN SELECT ROW(e, 1)::a361e_pair FROM a361e_a;
-- A set operation's groups: its arms' expressions by their columns.
EXPLAIN SELECT ROW(id % 50, n)::a361e_pair AS p FROM a361e_a INTERSECT SELECT ROW(id % 50, n)::a361e_pair FROM a361e_b ORDER BY 1;
EXPLAIN SELECT ROW(id % 50, n)::a361e_pair AS p FROM a361e_a UNION SELECT ROW(id % 50, n)::a361e_pair FROM a361e_b ORDER BY 1;
EXPLAIN SELECT e + 1 FROM a361e_a INTERSECT SELECT id FROM a361e_b;
EXPLAIN SELECT e::int4 FROM a361e_a EXCEPT SELECT id % 7 FROM a361e_b;
EXPLAIN SELECT id % 10, e + 1 FROM a361e_a INTERSECT SELECT id % 10, e + 1 FROM a361e_b;
-- From above a subquery that isn't pulled up: 200 groups.
EXPLAIN SELECT x, count(*) FROM (SELECT e + 1 AS x FROM a361e_a OFFSET 0) s GROUP BY x;
EXPLAIN SELECT DISTINCT x FROM (SELECT e + 1 AS x FROM a361e_a OFFSET 0) s;
EXPLAIN (COSTS OFF) SELECT x, y FROM (SELECT e + 1 AS x, id AS y FROM a361e_a OFFSET 0) s GROUP BY x, y;
EXPLAIN (COSTS OFF) SELECT x FROM (SELECT e + 1 AS x FROM a361e_a OFFSET 0) s ORDER BY x;
EXPLAIN (COSTS OFF) SELECT x FROM (SELECT e + 1 AS x FROM a361e_a LIMIT 5) s GROUP BY x;
-- A domain's column: no Merge Append, a sorted INTERSECT sorted again; its base type's column is merged.
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT d FROM a361e_d1 UNION SELECT d FROM a361e_d2 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT d FROM a361e_d1 INTERSECT SELECT d FROM a361e_d2 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT i FROM a361e_d1 UNION SELECT i FROM a361e_d2 ORDER BY 1;
SELECT count(*), sum(d) FROM (SELECT d FROM a361e_d1 UNION SELECT d FROM a361e_d2 ORDER BY 1) s;
RESET enable_hashagg;
