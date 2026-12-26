-- A domain-typed column used as its base type: 18.6's parser relabels it (an operator's or a
-- built-in function's argument, an aggregate's, = ANY / IN, IS DISTINCT FROM, a COALESCE / CASE
-- whose inputs aren't all of it, a hash or merge clause, a nested loop's parameter), and EXPLAIN
-- shows that, through subquery and CTE scans too; not as a polymorphic or "any" argument, a sort
-- or group key, an output column or IS NULL.
CREATE DOMAIN a352dr_d AS int CHECK (VALUE > 0);
CREATE DOMAIN a352dr_d0 AS int;
CREATE DOMAIN a352dr_t AS text;
CREATE DOMAIN a352dr_dd AS a352dr_d;
CREATE TABLE a352dr (x int, dd a352dr_d, d0 a352dr_d0, tt a352dr_t, d2 a352dr_dd, da a352dr_d[]);
INSERT INTO a352dr SELECT g, g, g, g::text, g, ARRAY[g] FROM generate_series(1, 3000) g;
CREATE INDEX a352dr_dd_i ON a352dr (dd);
CREATE INDEX a352dr_tt_i ON a352dr (tt);
ANALYZE a352dr;
CREATE VIEW a352dr_v AS SELECT dd + 1 AS a, abs(dd) AS b, dd::text AS c, tt || 'x' AS e, length(tt) AS f FROM a352dr WHERE dd = 1 AND d0 < 2 AND tt = 'a' AND dd IN (1, 2) AND d0 IS NULL AND d2 > 3 AND x = dd ORDER BY dd;
SELECT pg_get_viewdef('a352dr_v'::regclass);
EXPLAIN (VERBOSE, COSTS OFF) SELECT dd + 1, abs(dd), tt || 'x', length(tt), dd::text FROM a352dr WHERE d0 < 2 AND dd IN (1, 2) AND d0 IS NULL AND d2 > 3 AND x = dd ORDER BY dd;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x FROM a352dr WHERE tt = 'a';
EXPLAIN (VERBOSE, COSTS OFF) SELECT dd, count(*) FROM a352dr GROUP BY dd HAVING max(dd) > 2990;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x FROM a352dr WHERE dd = 7;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x FROM a352dr WHERE dd BETWEEN 7 AND 9;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x FROM a352dr WHERE dd = ANY ('{7,8}');
EXPLAIN (VERBOSE, COSTS OFF) SELECT a.x FROM a352dr a JOIN a352dr b ON a.dd = b.dd WHERE b.x = 3;
EXPLAIN (VERBOSE, COSTS OFF) SELECT a.x FROM a352dr a JOIN a352dr b ON a.dd = b.dd AND a.tt = b.tt;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x FROM a352dr ORDER BY dd LIMIT 2;
EXPLAIN (VERBOSE, COSTS OFF) SELECT coalesce(dd, 1), coalesce(dd, dd), pg_typeof(dd), array_append(da, dd), tt LIKE 'a%', CASE WHEN dd > 2 THEN tt END, dd IS DISTINCT FROM 3 FROM a352dr WHERE x = 5;
EXPLAIN (VERBOSE, COSTS OFF) SELECT s.dd FROM (SELECT dd FROM a352dr OFFSET 0) s WHERE s.dd = 1;
EXPLAIN (VERBOSE, COSTS OFF) WITH c AS MATERIALIZED (SELECT dd, tt FROM a352dr) SELECT * FROM c WHERE dd < 3 AND tt = 'x';
EXPLAIN (VERBOSE, COSTS OFF) SELECT sum(dd) OVER (ORDER BY x), rank() OVER (PARTITION BY dd ORDER BY tt) FROM a352dr WHERE x < 3;
SELECT x, dd + 1, coalesce(dd, 1) FROM a352dr WHERE dd = 7;
EXPLAIN (VERBOSE, COSTS OFF) SELECT dd FROM a352dr WHERE dd IN (SELECT x FROM a352dr WHERE x < 3);
EXPLAIN (VERBOSE, COSTS OFF) SELECT dd FROM a352dr WHERE dd IN (SELECT x FROM a352dr WHERE x < 2000);
EXPLAIN (VERBOSE, COSTS OFF) SELECT dd FROM a352dr WHERE dd = ANY (ARRAY(SELECT x FROM a352dr WHERE x < 3));
EXPLAIN (VERBOSE, COSTS OFF) SELECT a.dd FROM a352dr a WHERE EXISTS (SELECT 1 FROM a352dr b WHERE b.x = a.dd AND b.x < 3);
EXPLAIN (VERBOSE, COSTS OFF) SELECT dd FROM a352dr WHERE dd = 7;
EXPLAIN (VERBOSE, COSTS OFF) SELECT coalesce(dd, d2), coalesce(d0, d0), CASE WHEN x > 1 THEN dd ELSE d0 END, greatest(dd, d2) FROM a352dr WHERE x = 5;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x FROM a352dr a WHERE x < 3 AND EXISTS (SELECT 1 FROM a352dr b WHERE b.d0 = a.dd + b.x);
EXPLAIN (VERBOSE, COSTS OFF) SELECT x, (SELECT max(b.x) FROM a352dr b WHERE b.dd > a.d0) FROM a352dr a WHERE x < 3;
SET enable_hashjoin = off;
SET enable_hashagg = off;
EXPLAIN (VERBOSE, COSTS OFF) SELECT a.x FROM a352dr a JOIN a352dr b ON a.dd + 0 = b.x WHERE a.x < 50 AND b.x < 50;
EXPLAIN (VERBOSE, COSTS OFF) SELECT a.x FROM a352dr a JOIN a352dr b ON a.dd = b.x WHERE a.x < 50 AND b.x < 50;
EXPLAIN (VERBOSE, COSTS OFF) SELECT dd + 1, count(*) FROM a352dr GROUP BY dd + 1 ORDER BY dd + 1;
EXPLAIN (VERBOSE, COSTS OFF) SELECT DISTINCT d0 * 2 FROM a352dr;
EXPLAIN (VERBOSE, COSTS OFF) SELECT dd, x FROM a352dr ORDER BY dd + 1, x;
RESET enable_hashjoin;
RESET enable_hashagg;
DROP VIEW a352dr_v; DROP TABLE a352dr; DROP DOMAIN a352dr_dd; DROP DOMAIN a352dr_d; DROP DOMAIN a352dr_d0; DROP DOMAIN a352dr_t;
