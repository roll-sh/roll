-- What a comparison with an expression leaves of a small table, and how many groups a set-returning select list makes: the planner's estimates
CREATE TABLE t2 (k int, g int, n numeric, t text, z int, b bool);
INSERT INTO t2 SELECT i, i % 5, i % 7, 'v' || i % 9, nullif(i % 3, 0), i % 2 = 0 FROM generate_series(1, 2) i;
CREATE TABLE t100 AS SELECT i k, i % 5 g, (i % 7)::numeric n, 'v' || i % 9 t, nullif(i % 3, 0) z, i % 2 = 0 b FROM generate_series(1, 100) i;
CREATE TABLE t199 AS SELECT i k, i % 5 g FROM generate_series(1, 199) i;
CREATE TABLE t200 AS SELECT i k, i % 5 g FROM generate_series(1, 200) i;
CREATE FUNCTION seven(int) RETURNS SETOF int LANGUAGE sql ROWS 7 AS 'SELECT 1';
ANALYZE t2, t100, t199, t200;
CREATE FUNCTION rows_of(q text) RETURNS TABLE (query text, first numeric, below numeric) LANGUAGE plpgsql AS $$DECLARE j json; BEGIN
  EXECUTE 'EXPLAIN (FORMAT json) ' || q INTO j;
  query := q; first := (j->0->'Plan'->>'Plan Rows')::numeric; below := (j->0->'Plan'->'Plans'->0->>'Plan Rows')::numeric;
  RETURN NEXT; END$$;
SELECT r.* FROM (VALUES
  ('SELECT * FROM t2 WHERE k::numeric IN (1, 2)'), ('SELECT * FROM t2 WHERE k + 0 <> 1'), ('SELECT * FROM t2 WHERE k + 0 = 1 OR k <> 2'),
  ('SELECT * FROM t100 WHERE k::numeric IN (1, 2, 3, 4)'), ('SELECT * FROM t100 WHERE n::text <> ''1.0'''), ('SELECT * FROM t100 WHERE abs(k) NOT IN (1, 2, 3)'),
  ('SELECT * FROM t100 WHERE k + 0 IS DISTINCT FROM 1'), ('SELECT * FROM t100 WHERE coalesce(z, 1) = 1 OR k < 11'), ('SELECT * FROM t100 WHERE k + g IN (3, 4, 5)'),
  ('SELECT * FROM t100 WHERE (k = 1) = true'), ('SELECT * FROM t100 WHERE k + 0 = NULL'), ('SELECT * FROM t100 WHERE k + 0 = g'), ('SELECT * FROM t100 WHERE k + 0 > 3'),
  ('SELECT * FROM t100 WHERE k + 0 = ANY ((SELECT ARRAY[1, 2])::int[])'), ('SELECT * FROM t199 WHERE k + 0 IN (1, 2, 3)'), ('SELECT * FROM t200 WHERE k + 0 IN (1, 2, 3)'),
  ('SELECT * FROM (VALUES (1), (2), (3), (4)) v(a) WHERE a + 1 IN (2, 3)'), ('SELECT * FROM (SELECT k v FROM t199 LIMIT 20) s WHERE v + 1 IN (1, 2)'),
  ('SELECT * FROM t2 a, t2 b WHERE a.k + b.k IN (3, 4)'), ('UPDATE t100 SET g = 1 WHERE k + 0 IN (1, 2, 3)'),
  ('SELECT DISTINCT generate_series(1, 5) x, g FROM t100'), ('SELECT DISTINCT generate_series(1, 3) + g x FROM t100'), ('SELECT DISTINCT seven(1) x, b FROM t100'),
  ('SELECT DISTINCT ON (g) generate_series(1, 3), g FROM t100'), ('SELECT DISTINCT generate_series(1, k) x, k FROM t100'),
  ('SELECT generate_series(1, 3) x, g, count(*) FROM t100 GROUP BY 1, 2'), ('SELECT generate_series(1, g) x FROM t100 GROUP BY 1'),
  ('SELECT x, count(*) FROM (SELECT generate_series(1, 5) x FROM t100) s GROUP BY x'),
  ('SELECT generate_series(1, k) x, k FROM t100 INTERSECT SELECT k, k FROM t2'), ('SELECT generate_series(1, 5) x FROM t100 INTERSECT SELECT k FROM t199')
) v(q), LATERAL rows_of(q) r;
-- Of two spellings of a value an INTERSECT gives its smaller arm's
CREATE TABLE a1 (n numeric);
INSERT INTO a1 SELECT n FROM (VALUES (1.0), (2.0), (3.0)) v(n);
CREATE TABLE a2 (n numeric);
INSERT INTO a2 SELECT n FROM (VALUES (1.00), (2.00)) v(n);
ANALYZE a1, a2;
SELECT * FROM (SELECT n FROM a2 INTERSECT SELECT n FROM a1) s WHERE n::text <> '9' ORDER BY 1;
SELECT n FROM a2 WHERE n + 0 IN (1, 2) INTERSECT SELECT n FROM a1 WHERE n + 0 IN (1, 3) AND n < 3 ORDER BY 1;
-- A UNION sorted costs a hair more than hashed: add_path keeps the one in order
CREATE TABLE u1 AS SELECT i id, i k FROM generate_series(1, 5000) i;
CREATE TABLE u2 AS SELECT * FROM u1;
CREATE TABLE u3 AS SELECT * FROM u1;
CREATE INDEX ON u1 (k);
CREATE INDEX ON u2 (k);
CREATE INDEX ON u3 (k);
ANALYZE u1, u2, u3;
EXPLAIN (COSTS OFF) SELECT k FROM u1 WHERE k = 77 UNION SELECT k FROM u2 WHERE k = 77 UNION SELECT k FROM u3 WHERE k = 77;
EXPLAIN (COSTS OFF) SELECT k, id FROM u1 WHERE k = 77 UNION SELECT k, id FROM u2 WHERE k = 77 UNION SELECT k, id FROM u3 WHERE k = 77 ORDER BY 2;
EXPLAIN (COSTS OFF) SELECT id FROM u1 UNION SELECT id FROM u2;
-- A hashed DISTINCT computes a set-returning key once more a group
EXPLAIN (COSTS OFF) SELECT DISTINCT seven(k) x FROM t100;
EXPLAIN (COSTS OFF) SELECT DISTINCT generate_series(1, 5) x, g FROM t100;
