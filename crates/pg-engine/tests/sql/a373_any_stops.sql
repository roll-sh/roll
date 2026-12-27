-- ANY and ALL over a sub-select that isn't hashed read its rows up to the first that decides (ExecScanSubPlan); a hashed one reads them all first
CREATE TABLE t (id int, a int);
INSERT INTO t VALUES (1, 1), (2, 2), (3, NULL);
CREATE TABLE u (id int, b int);
INSERT INTO u VALUES (1, 1), (2, 2), (3, 0), (4, 4);
ANALYZE t, u;
SET max_parallel_workers_per_gather = 0;
CREATE SEQUENCE sq;
CREATE SEQUENCE sl;
CREATE FUNCTION calls(q text) RETURNS text LANGUAGE plpgsql AS $$DECLARE r record; o text := ''; BEGIN
  PERFORM setval('sq', 1, false), setval('sl', 1, false);
  FOR r IN EXECUTE q LOOP o := o || r::text; END LOOP;
  RETURN o || ' list ' || coalesce(pg_sequence_last_value('sq'), 0) || ' left ' || coalesce(pg_sequence_last_value('sl'), 0);
END$$;
-- An error in a row past the one that decides
SELECT id FROM t WHERE a IN (SELECT u.id * t.id / t.id * (4 / u.b) * u.b / 4 FROM u) OR id < 0;
SELECT id, a = ANY (SELECT u.id FROM u WHERE t.id > 0 AND 4 / u.b > 0) FROM t WHERE id < 3;
SELECT id, a <> ALL (SELECT u.id FROM u WHERE t.id > 0 AND 4 / u.b > 0) FROM t WHERE id < 3;
SELECT id, a < ANY (SELECT u.id FROM u WHERE 4 / u.b > 0) FROM t WHERE id = 1;
SELECT id, (a, a) = ANY (SELECT u.id, u.id FROM u WHERE t.id > 0 AND 4 / u.b > 0) FROM t WHERE id < 3;
SELECT id, a = ANY (SELECT u.id FROM u WHERE 4 / u.b > 0) FROM t WHERE id = 1;
SELECT id, a = ANY (SELECT u.id FROM u WHERE t.id > 0 AND 4 / u.b > 0) FROM t WHERE id = 3;
-- The rows read, of a list that reads the row
SELECT calls($$SELECT id, a = ANY (SELECT u.id + 0 * nextval('sq') FROM u WHERE t.id > 0) FROM t$$);
SELECT calls($$SELECT id, a = ANY (SELECT u.id + 0 * nextval('sq') FROM u WHERE t.id > 0) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a <> ALL (SELECT u.id + 0 * nextval('sq') FROM u WHERE t.id > 0) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a >= ALL (SELECT u.id + 0 * nextval('sq') FROM u WHERE t.id > 0) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, (a, id) <= ANY (SELECT u.id, u.b + 0 * nextval('sq') FROM u WHERE t.id > 0) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, (a, id) <> ANY (SELECT u.id, u.b + 0 * nextval('sq') FROM u WHERE t.id > 0) FROM t WHERE id < 3$$);
-- Of one that doesn't: kept, and read on from where it stopped
SELECT calls($$SELECT id, a > ANY (SELECT u.id - 5 + 0 * nextval('sq') FROM u) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a < ANY (SELECT u.id + 0 * nextval('sq') FROM u) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a <> ALL (SELECT u.id + 0 * nextval('sq') FROM u) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a = ANY (SELECT u.id + 0 * nextval('sq') FROM u) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, (a, id) = ANY (SELECT u.id, u.b + 0 * nextval('sq') FROM u) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, (a, id) < ANY (SELECT u.id, u.b + 0 * nextval('sq') FROM u) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a > ANY (SELECT u.id - 5 + 0 * nextval('sq') FROM u ORDER BY 1) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a > ANY (SELECT g + 0 * nextval('sq') FROM generate_series(-3, 3) g) FROM t WHERE id < 3$$);
SELECT calls($$WITH k AS MATERIALIZED (SELECT u.id + 0 * nextval('sq') i FROM u) SELECT id, a < ANY (SELECT i FROM k) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, (SELECT count(*) FROM t WHERE a < ANY (SELECT u.id + 0 * nextval('sq') FROM u WHERE u.id > v.id)) FROM u v$$);
SET enable_material = off;
SELECT calls($$SELECT id, a < ANY (SELECT u.id + 0 * nextval('sq') FROM u) FROM t WHERE id < 3$$);
RESET enable_material;
-- The left side: for each row compared, once for a hashed one
SELECT calls($$SELECT id, a + 0 * nextval('sl') = ANY (SELECT u.id FROM u WHERE t.id > 0) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a + 0 * nextval('sl') < ANY (SELECT u.id FROM u) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a + 0 * nextval('sl') = ANY (SELECT u.id FROM u) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a + 0 * nextval('sl') = ANY (SELECT u.id FROM u WHERE u.id > 9) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a + 0 * nextval('sl') < ALL (SELECT u.id FROM u WHERE u.id > 9) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, (a + 0 * nextval('sl'), id) = ANY (SELECT u.id, u.b FROM u WHERE t.id > 0) FROM t WHERE id < 3$$);
-- A type that doesn't hash; a list too large for hash_mem
SELECT calls($$SELECT id, ('(' || a || ',0)')::point ~= ANY (SELECT point(u.id + 0 * nextval('sq'), 0) FROM u) FROM t WHERE id < 3$$);
SELECT calls($$SELECT id, a::text::money = ANY (SELECT (u.id + 0 * nextval('sq'))::text::money FROM u) FROM t WHERE id < 3$$);
CREATE TABLE b AS SELECT i, repeat('x', 40) || i AS s FROM generate_series(1, 4000) i;
ANALYZE b;
SET work_mem = '64kB';
SET hash_mem_multiplier = 1;
EXPLAIN (COSTS OFF) SELECT id FROM t WHERE a::text IN (SELECT s FROM b) OR id = 1;
SELECT calls($$SELECT id, repeat('x', 40) || id = ANY (SELECT b.s || left(nextval('sq')::text, 0) FROM b) FROM t WHERE id < 3$$);
RESET work_mem;
RESET hash_mem_multiplier;
EXPLAIN (COSTS OFF) SELECT id FROM t WHERE a::text IN (SELECT s FROM b) OR id = 1;
SELECT calls($$SELECT id, repeat('x', 40) || id = ANY (SELECT b.s || left(nextval('sq')::text, 0) FROM b) FROM t WHERE id < 3$$);
-- A left side from further out, beside a list that reads the row
SELECT q.id, (SELECT count(*) FROM u WHERE q.id IN (SELECT x.id FROM u x WHERE x.b >= u.b)) FROM t q ORDER BY 1;
SELECT q.id, (SELECT count(*) FROM u WHERE (q.id, u.id) IN (SELECT x.id, u.b FROM u x WHERE x.b <= q.id)) FROM t q ORDER BY 1;
SELECT q.id, (SELECT count(*) FROM u WHERE q.a <> ALL (SELECT x.b FROM u x WHERE u.b NOT IN (SELECT x.id FROM t WHERE t.id <> q.id))) FROM t q ORDER BY 1;
SELECT q.id, l.* FROM t q, LATERAL (SELECT u.id FROM u WHERE q.a + (SELECT count(*) FROM t WHERE t.id < q.id) > ANY (SELECT u.b FROM t WHERE t.a <= u.id)) l ORDER BY 1, 2;
-- In a STABLE function's expressions: what the calling statement saw as it began, not what it wrote since
CREATE TABLE w (x int);
INSERT INTO w VALUES (10), (10);
CREATE FUNCTION chg() RETURNS int LANGUAGE plpgsql AS $$BEGIN UPDATE w SET x = 0; RETURN 1; END$$;
CREATE FUNCTION f1(i int) RETURNS bool LANGUAGE plpgsql STABLE AS $$BEGIN RETURN i < ALL (SELECT x FROM w); END$$;
CREATE FUNCTION f2(i int) RETURNS text LANGUAGE plpgsql STABLE AS $$BEGIN IF i < ALL (SELECT x FROM w) THEN RETURN 'yes'; END IF; RETURN 'no'; END$$;
CREATE FUNCTION f3(i int) RETURNS bool LANGUAGE plpgsql STABLE AS $$DECLARE r bool; BEGIN r := (i, i) < ANY (SELECT x, x FROM w); RETURN r; END$$;
CREATE FUNCTION f4(i int) RETURNS bool LANGUAGE plpgsql STABLE AS $$DECLARE r bool; BEGIN SELECT i < ALL (SELECT x FROM w) INTO r; RETURN r; END$$;
CREATE FUNCTION f5(i int) RETURNS bool LANGUAGE plpgsql STABLE AS $$DECLARE r bool; BEGIN EXECUTE 'SELECT $1 < ALL (SELECT x FROM w)' INTO r USING i; RETURN r; END$$;
SELECT chg(), f1(1), f2(1), f3(1), f4(1), f5(1);
SELECT f1(1), f2(1), f3(1), f4(1), f5(1);
-- In a VOLATILE one: what it wrote itself, each time it is asked
CREATE FUNCTION v(OUT o text) LANGUAGE plpgsql AS $$DECLARE n int := 0; BEGIN
  UPDATE w SET x = 3; o := '';
  WHILE n < ALL (SELECT x FROM w) LOOP n := n + 1; o := o || n; IF n = 2 THEN UPDATE w SET x = 5; END IF; END LOOP;
END$$;
SELECT v();
BEGIN;
UPDATE w SET x = 10;
DECLARE c CURSOR FOR SELECT id, f1(1), id < ALL (SELECT x FROM w) FROM t ORDER BY id;
FETCH 1 FROM c;
UPDATE w SET x = 0;
FETCH 1 FROM c;
COMMIT;
-- As EXPLAIN ANALYZE counts them
CREATE FUNCTION loops(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$DECLARE l text; BEGIN
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
    IF l !~ 'Memory|Storage' THEN RETURN NEXT l; END IF;
  END LOOP; END$$;
SELECT loops($$SELECT id FROM t WHERE a >= ALL (SELECT u.id FROM u WHERE u.b > 0)$$);
SELECT loops($$SELECT id FROM t WHERE a = ANY (SELECT u.id FROM u WHERE t.id > 0) OR id < 0$$);
