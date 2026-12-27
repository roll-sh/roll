-- A SubPlan that reads no value of the row it is tested for keeps its hash table, or its Materialize, until a value from further out changes
CREATE TABLE t (id int PRIMARY KEY, a int, b int, c int);
INSERT INTO t SELECT i, i % 3, nullif(i % 5, 4), i % 7 FROM generate_series(1, 40) i;
CREATE TABLE u (id int, a int, b int, c int);
INSERT INTO u SELECT i, i % 4, nullif(i % 6, 5), i % 5 FROM generate_series(1, 30) i;
CREATE TABLE w (id int, a int, b int, c int);
INSERT INTO w SELECT i, i % 2, i % 5, i % 3 FROM generate_series(1, 6) i;
ANALYZE t, u, w;
SET max_parallel_workers_per_gather = 0;
CREATE SEQUENCE sq;
CREATE FUNCTION tell(int) RETURNS int LANGUAGE plpgsql STABLE AS $$BEGIN RAISE NOTICE 'told %', $1; RETURN $1; END$$;
CREATE FUNCTION loops(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$DECLARE l text; BEGIN
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
    IF l !~ 'Memory|Rows Removed|Materialize' THEN RETURN NEXT regexp_replace(l, 'actual rows=[0-9.]+ ', ''); END IF;
  END LOOP; END$$;
-- Hashed: NOT IN, IN under OR, in a select list, over a LATERAL join
SELECT loops($$SELECT id, (SELECT count(*) FROM t WHERE t.id NOT IN (SELECT u.id FROM u WHERE u.a <= q.a)) FROM w q$$);
SELECT loops($$SELECT id, (SELECT count(*) FROM t WHERE t.id < 3 OR t.id IN (SELECT u.id FROM u WHERE u.a <= q.a)) FROM w q$$);
SELECT loops($$SELECT id, (SELECT count(CASE WHEN t.id IN (SELECT u.id FROM u WHERE u.a <= q.a) THEN 1 END) FROM t) FROM w q$$);
SET enable_memoize = off;
SELECT loops($$SELECT q.id, x.n FROM w q, LATERAL (SELECT count(*) n FROM t WHERE t.id NOT IN (SELECT u.id FROM u WHERE u.a <= q.a)) x$$);
RESET enable_memoize;
-- Not hashed: another operator, a row comparison
SELECT loops($$SELECT id, (SELECT count(*) FROM t WHERE t.id > ALL (SELECT u.id FROM u WHERE u.a <= q.a AND u.id < 9)) FROM w q$$);
-- One that reads the row it is tested for: run for each
SELECT loops($$SELECT id, (SELECT count(*) FROM t WHERE t.id NOT IN (SELECT u.id FROM u WHERE u.a <= q.a AND u.c > t.a)) FROM w q$$);
-- One that reads a CTE, of its own query or from further out
SELECT loops($$SELECT id, (WITH k AS MATERIALIZED (SELECT u.id FROM u WHERE u.a <= q.a) SELECT count(*) FROM t WHERE t.id NOT IN (SELECT k.id FROM k)) FROM w q$$);
SELECT loops($$WITH k AS MATERIALIZED (SELECT u.id, u.a FROM u) SELECT id, (SELECT count(*) FROM t WHERE t.id NOT IN (SELECT k.id FROM k WHERE k.a <= q.a)) FROM w q$$);
-- The value it reads changes less often than the row between: once for each of q
SELECT loops($$SELECT id, (SELECT sum((SELECT count(*) FROM t WHERE t.a = x.a AND t.id NOT IN (SELECT u.id FROM u WHERE u.a <= q.a))) FROM w x) FROM w q$$);
-- The rows, with NULLs in the list and on the left
SELECT id, (SELECT count(*) FROM t WHERE t.id NOT IN (SELECT u.id FROM u WHERE u.a <= q.a)) FROM w q ORDER BY 1;
SELECT id, (SELECT count(*) FROM t WHERE t.b NOT IN (SELECT u.b FROM u WHERE u.a <= q.a)) FROM w q ORDER BY 1;
SELECT id, (SELECT count(*) FROM t WHERE t.b NOT IN (SELECT u.b FROM u WHERE u.a > q.b)) FROM w q ORDER BY 1;
SELECT id, (SELECT count(*) FROM t WHERE (t.b IN (SELECT u.b FROM u WHERE u.a > q.b)) IS NULL) FROM w q ORDER BY 1;
SELECT id, (SELECT count(*) FROM t WHERE (t.b, t.c) NOT IN (SELECT u.b, u.c FROM u WHERE u.a > q.b)) FROM w q ORDER BY 1;
SELECT id, (SELECT count(*) FROM t WHERE t.c > ALL (SELECT u.b FROM u WHERE u.a > q.b AND u.b IS NOT NULL)) FROM w q ORDER BY 1;
SELECT id, (SELECT count(*) FROM t WHERE t.c NOT IN (SELECT u.b FROM u WHERE u.a NOT IN (SELECT x.b FROM w x WHERE x.b > q.b) AND u.b IS NOT NULL)) FROM w q ORDER BY 1;
SELECT id, (SELECT count(*) FROM t WHERE t.c NOT IN (SELECT u.b FROM u WHERE u.a NOT IN (SELECT x.b FROM w x WHERE x.b > q.b) AND u.c > t.a AND u.b IS NOT NULL)) FROM w q ORDER BY 1;
-- Calls: once for each value from further out, a volatile one too
SELECT id, (SELECT count(*) FROM t WHERE t.id NOT IN (SELECT u.id + 0 * nextval('sq')::int FROM u WHERE u.a <= q.a)) FROM w q ORDER BY 1;
SELECT last_value FROM sq;
SELECT id, (SELECT count(*) FROM t WHERE t.id < 4 AND t.id NOT IN (SELECT tell(x.id) FROM w x WHERE x.id <= q.id)) FROM w q WHERE id < 3 ORDER BY 1;
-- In a function, whose variables are the values from further out
CREATE FUNCTION f(n int) RETURNS SETOF bigint LANGUAGE plpgsql AS $$BEGIN
  FOR i IN 1..n LOOP
    RETURN NEXT (SELECT count(*) FROM t WHERE t.id NOT IN (SELECT u.id FROM u WHERE u.a <= i));
    UPDATE u SET a = a + 1;
    RETURN QUERY SELECT count(*) FROM t WHERE t.id NOT IN (SELECT u.id FROM u WHERE u.a <= i);
  END LOOP; END$$;
SELECT * FROM f(3);
-- A cursor read in parts, with a change between them
BEGIN;
DECLARE k CURSOR FOR SELECT id, (SELECT count(*) FROM t WHERE t.id NOT IN (SELECT u.id FROM u WHERE u.a <= q.a + 3)) FROM w q ORDER BY 1;
FETCH 2 FROM k;
DELETE FROM u;
FETCH ALL FROM k;
ROLLBACK;
