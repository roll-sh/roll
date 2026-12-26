-- EXPLAIN VERBOSE of a relation proven empty under an outer join (agent 363; 361's probe): its Result returns the
-- relation's columns the query reads, in the order it reads them (no physical target list: the reltarget), and a
-- pulled-up subquery's or view's expressions over them are computed by the join above, as over a table that is
-- scanned; only what needs a PlaceHolderVar (not strict, or reading no column) stays in the Result, after its
-- columns. roll's Result returned the columns in the table's order, and computed a view's expressions itself.
CREATE TABLE a363e_t (x int, n name, z int);
CREATE VIEW a363e_v AS SELECT (n)::text AS c, x + 1 AS y, x FROM a363e_t;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, (u.n)::text, u.x + 1 FROM a363e_t t LEFT JOIN a363e_t u ON false;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, u.z, u.n, u.x FROM a363e_t t LEFT JOIN a363e_t u ON false;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, u.c, u.y FROM a363e_t t LEFT JOIN a363e_v u ON false;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, u.c, u.y FROM a363e_t t LEFT JOIN (SELECT (n)::text AS c, x + 1 AS y FROM a363e_t) u ON false;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, u.c, u.y FROM a363e_t t LEFT JOIN a363e_v u ON t.x = u.x;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, u.c, u.y FROM a363e_t t LEFT JOIN a363e_v u ON t.x = u.x AND false;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, u.c, u.y FROM a363e_t t LEFT JOIN a363e_v u ON t.x = u.x WHERE false;
-- What needs a PlaceHolderVar stays in the Result: a constant, a COALESCE.
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, u.c, u.k FROM a363e_t t LEFT JOIN (SELECT (n)::text AS c, 7 AS k FROM a363e_t) u ON false;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, u.y, u.c FROM a363e_t t LEFT JOIN (SELECT coalesce(x, 0) AS y, (n)::text AS c FROM a363e_t) u ON false;
-- A constant that reads as a bare word stays after the columns too (agent 361's review).
EXPLAIN (VERBOSE, COSTS OFF) SELECT u.f, u.z, u.x FROM a363e_t t LEFT JOIN (SELECT false AS f, x, z FROM a363e_t) u ON false;
EXPLAIN (VERBOSE, COSTS OFF) SELECT u.f, u.z, u.x FROM a363e_t t LEFT JOIN (SELECT NULL AS f, x, z FROM a363e_t) u ON false;
EXPLAIN (VERBOSE, COSTS OFF) SELECT u.f, u.z, u.x FROM a363e_t t LEFT JOIN (SELECT 12 AS f, x, z FROM a363e_t) u ON false;
-- The other side, an inner join, and the rows.
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, u.c, u.y FROM a363e_v u RIGHT JOIN a363e_t t ON false;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t.x, u.c, u.y FROM a363e_t t JOIN a363e_v u ON false;
INSERT INTO a363e_t VALUES (1, 'a', 10), (2, 'b', 20);
SELECT t.x, u.c, u.y FROM a363e_t t LEFT JOIN a363e_v u ON false ORDER BY 1;
SELECT t.x, u.y, u.c FROM a363e_t t LEFT JOIN (SELECT coalesce(x, 0) AS y, (n)::text AS c FROM a363e_t) u ON false ORDER BY 1;
SELECT t.x, u.c, u.y FROM a363e_t t FULL JOIN a363e_v u ON false ORDER BY 1, 2;
SELECT t.x, u.c, u.k FROM a363e_t t LEFT JOIN (SELECT (n)::text AS c, 7 AS k FROM a363e_t) u ON t.x = 1 AND false ORDER BY 1;
DROP VIEW a363e_v;
DROP TABLE a363e_t;
