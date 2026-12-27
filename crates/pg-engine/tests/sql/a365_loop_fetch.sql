-- A FOR loop over a query: how many rows it fetches at a time, what the query sees of the body's writes, errors, subtransactions and commits in the body.
SET client_min_messages = notice;
CREATE SCHEMA a365_fl; SET search_path = a365_fl;
CREATE TABLE t(i int); CREATE SEQUENCE sq; CREATE TABLE src AS SELECT g AS k FROM generate_series(1,120) g; CREATE TABLE lg(x text);
CREATE FUNCTION cnt() RETURNS int LANGUAGE plpgsql VOLATILE AS $$BEGIN RETURN (SELECT count(*) FROM t); END$$;
CREATE FUNCTION cnts() RETURNS int LANGUAGE plpgsql STABLE AS $$BEGIN RETURN (SELECT count(*) FROM t); END$$;
CREATE FUNCTION w(k int) RETURNS int LANGUAGE plpgsql AS $$BEGIN INSERT INTO t VALUES (k); RETURN k; END$$;
CREATE FUNCTION pulled(n int, stop int) RETURNS text LANGUAGE plpgsql AS $$DECLARE r record; c int := 0; b bigint;
BEGIN SELECT last_value - (NOT is_called)::int INTO b FROM sq; FOR r IN SELECT nextval('sq') x FROM src WHERE k <= n LOOP c := c + 1; EXIT WHEN c = stop; END LOOP; RETURN concat(c, ' rounds, ', (SELECT last_value - (NOT is_called)::int FROM sq) - b, ' rows, ', FOUND); END$$;
SELECT n, s, pulled(n, s) FROM (VALUES (0,1),(1,1),(9,1),(10,1),(11,1),(10,10),(11,11),(12,11),(60,11),(61,11),(61,60),(61,61),(120,61),(120,111),(120,500)) v(n,s) ORDER BY n, s;
-- the same in a DO block and a procedure, alone and in a transaction block
DO $$DECLARE r record; c int := 0; b bigint; BEGIN b := nextval('sq'); FOR r IN SELECT nextval('sq') x FROM src LOOP c := c + 1; EXIT WHEN c = 3; END LOOP; RAISE NOTICE 'rows %', currval('sq') - b; END$$;
CREATE PROCEDURE pp(stop int) LANGUAGE plpgsql AS $$DECLARE r record; c int := 0; b bigint; BEGIN b := nextval('sq'); FOR r IN SELECT nextval('sq') x FROM src LOOP c := c + 1; EXIT WHEN c = stop; END LOOP; RAISE NOTICE 'rows %', currval('sq') - b; END$$;
CALL pp(3); BEGIN; CALL pp(3); CALL pp(11);
DO $$DECLARE r record; c int := 0; b bigint; BEGIN b := nextval('sq'); FOR r IN SELECT nextval('sq') x FROM src LOOP c := c + 1; EXIT WHEN c = 3; END LOOP; RAISE NOTICE 'rows %', currval('sq') - b; END$$;
ROLLBACK;
-- what a volatile and a STABLE function in the query see of the body's writes
CREATE FUNCTION sees(n int) RETURNS text LANGUAGE plpgsql AS $$DECLARE r record; o text; BEGIN DELETE FROM t; FOR r IN SELECT cnt() a, cnts() b, (SELECT count(*) FROM t) c FROM src WHERE k <= n LOOP INSERT INTO t VALUES (1); o := concat_ws(' ', o, r.a || '/' || r.b || '/' || r.c); END LOOP; RETURN o; END$$;
SELECT sees(1), sees(13); SELECT sees(75);
DO $$DECLARE r record; o text; BEGIN DELETE FROM t; FOR r IN SELECT cnt() a, cnts() b FROM src WHERE k < 9 LOOP INSERT INTO t VALUES (1); o := concat_ws(' ', o, r.a || '/' || r.b); END LOOP; RAISE NOTICE '%', o; END$$;
-- FROM-less, EXECUTE, EXECUTE USING, WITH, VALUES, set-returning, a set-returning function that writes
CREATE FUNCTION wset(n int) RETURNS SETOF int LANGUAGE plpgsql AS $$BEGIN FOR i IN 1..n LOOP INSERT INTO lg VALUES ('p' || i); RETURN NEXT i; END LOOP; END$$;
CREATE FUNCTION forms() RETURNS SETOF text LANGUAGE plpgsql AS $$DECLARE r record; a int; b int; o text; n int;
BEGIN
 DELETE FROM t; FOR r IN SELECT w(1) x, cnt() y, cnts() z LOOP o := concat(o, r, cnt()); END LOOP; RETURN NEXT 'fromless ' || o; o := '';
 DELETE FROM t; FOR r IN EXECUTE 'SELECT w(1) x, cnt() y, cnts() z' LOOP o := concat(o, r, cnt()); END LOOP; RETURN NEXT 'fromless exec ' || o; o := '';
 DELETE FROM t; FOR a, b IN EXECUTE 'SELECT cnt(), $1 FROM src WHERE k < $2' USING w(5), 14 LOOP PERFORM w(1); o := concat_ws(' ', o, a, b); END LOOP; RETURN NEXT 'exec using ' || o; o := '';
 DELETE FROM t; FOR a IN VALUES (cnt()), (cnt()), (cnt()) LOOP PERFORM w(1); o := concat_ws(' ', o, a); END LOOP; RETURN NEXT 'values ' || o; o := '';
 DELETE FROM t; FOR a IN WITH q AS MATERIALIZED (SELECT w(k) FROM src WHERE k < 5) SELECT count(*) FROM q UNION ALL SELECT cnt() LOOP PERFORM w(1); o := concat_ws(' ', o, a); END LOOP; RETURN NEXT 'with ' || o; o := '';
 DELETE FROM t; FOR a IN SELECT generate_series(1, 14) + 100 * cnt() LOOP PERFORM w(1); o := concat_ws(' ', o, a); END LOOP; RETURN NEXT 'srf ' || o; o := '';
 DELETE FROM lg; FOR a IN SELECT * FROM wset(4) LOOP INSERT INTO lg VALUES ('b' || a); END LOOP; SELECT string_agg(x, ' ') INTO o FROM lg; RETURN NEXT 'pl set ' || o; o := '';
 DELETE FROM lg; FOR a IN SELECT wset(4) LOOP INSERT INTO lg VALUES ('b' || a); END LOOP; SELECT string_agg(x, ' ') INTO o FROM lg; RETURN NEXT 'pl set in list ' || o; o := '';
 DELETE FROM t; FOR a IN INSERT INTO t SELECT k FROM src WHERE k < 13 RETURNING i LOOP o := concat_ws(' ', o, a || '/' || cnt()); EXIT WHEN a = 2; END LOOP; RETURN NEXT 'insert ' || concat(o, ' then ', cnt()); o := '';
 DELETE FROM t; FOR a IN WITH q AS (INSERT INTO t SELECT k FROM src WHERE k < 13 RETURNING i) SELECT i FROM q LOOP o := concat_ws(' ', o, a || '/' || cnt()); EXIT WHEN a = 2; END LOOP; RETURN NEXT 'with insert ' || concat(o, ' then ', cnt()); o := '';
 DELETE FROM t; FOR a IN SELECT k FROM src WHERE w(k) > 0 ORDER BY k LIMIT 12 LOOP o := concat_ws(' ', o, a || '/' || cnt()); EXIT WHEN a = 11; END LOOP; RETURN NEXT 'order limit ' || concat(o, ' then ', cnt()); o := '';
 DELETE FROM t; FOR r IN EXECUTE 'EXPLAIN (COSTS OFF) SELECT w(1)' LOOP o := concat(o, r); END LOOP; RETURN NEXT 'explain ' || concat(o, cnt()); o := '';
 FOR r IN EXPLAIN (COSTS OFF) SELECT 1 LOOP o := concat(o, r); END LOOP; RETURN NEXT 'explain static ' || o; o := '';
 FOR r IN EXECUTE 'SHOW work_mem' LOOP o := concat(o, r); END LOOP; RETURN NEXT 'show ' || o; o := '';
 PERFORM 1 FROM src WHERE k < 8; FOR r IN EXECUTE 'SELECT 1 FROM src WHERE k < 3' LOOP NULL; END LOOP; GET DIAGNOSTICS n = ROW_COUNT; RETURN NEXT 'row_count exec ' || n;
 PERFORM 1 FROM src WHERE k < 8; FOR r IN SELECT 1 FROM src WHERE k < 3 LOOP NULL; END LOOP; GET DIAGNOSTICS n = ROW_COUNT; RETURN NEXT 'row_count ' || n;
END$$;
SELECT * FROM forms();
-- no rows: the target is set to NULL
DO $$DECLARE r record; a int := 5; b text := 'b'; s src; BEGIN s.k := 3; r := ROW(1,2);
 FOR a, b IN SELECT k, 'x' FROM src WHERE false LOOP NULL; END LOOP; RAISE NOTICE '% % %', a, b, FOUND;
 FOR s IN SELECT * FROM src WHERE false LOOP NULL; END LOOP; RAISE NOTICE '%', s;
 FOR r IN SELECT k, 1 z FROM src WHERE false LOOP NULL; END LOOP; RAISE NOTICE '% % %', r, r.k, r.z;
 a := 5; FOR a IN EXECUTE 'SELECT 1 WHERE false' LOOP NULL; END LOOP; RAISE NOTICE '%', a;
 FOR a IN SELECT k FROM src WHERE k < 4 LOOP NULL; END LOOP; RAISE NOTICE 'after %', a; END$$;
DO $$DECLARE a int NOT NULL := 5; BEGIN FOR a IN SELECT k FROM src WHERE false LOOP NULL; END LOOP; RAISE NOTICE '%', a; END$$;
-- an error in a later row, caught: what the body did before it
CREATE FUNCTION err(n int, dyn bool) RETURNS text LANGUAGE plpgsql AS $$DECLARE r record; c int := 0; m text; x text;
BEGIN BEGIN IF dyn THEN FOR r IN EXECUTE 'SELECT 1 / (k - $1) FROM src' USING n LOOP c := c + 1; END LOOP; ELSE FOR r IN SELECT 1 / (k - n) FROM src LOOP c := c + 1; END LOOP; END IF; EXCEPTION WHEN division_by_zero THEN GET STACKED DIAGNOSTICS m = MESSAGE_TEXT, x = PG_EXCEPTION_CONTEXT; RETURN concat_ws(E'\n', c, m, x); END; RETURN 'none'; END$$;
SELECT err(1, false), err(10, false), err(11, false), err(60, true), err(61, true);
DO $$DECLARE r record; c int := 0; BEGIN FOR r IN SELECT 1 / (k - 4) FROM src LOOP c := c + 1; END LOOP; EXCEPTION WHEN division_by_zero THEN RAISE NOTICE 'after %', c; END$$;
DO $$DECLARE r record; BEGIN FOR r IN SELECT 1 / (k - 4) FROM src LOOP NULL; END LOOP; END$$;
-- subtransactions in the body
CREATE FUNCTION subx() RETURNS text LANGUAGE plpgsql AS $$DECLARE r record; o text; BEGIN DELETE FROM t; FOR r IN SELECT k, w(k) FROM src WHERE k < 25 LOOP BEGIN PERFORM w(100); IF r.k % 3 = 0 THEN RAISE EXCEPTION 'x'; END IF; EXCEPTION WHEN raise_exception THEN o := concat_ws(' ', o, r.k || '/' || cnt()); END; END LOOP; RETURN o; END$$;
SELECT subx(); SELECT count(*), sum(i) FROM t;
-- transactions in the body
CREATE PROCEDURE tx(q text, commits bool) LANGUAGE plpgsql AS $$DECLARE r record; o text; c int := 0; BEGIN DELETE FROM t; COMMIT; FOR r IN EXECUTE q LOOP c := c + 1; INSERT INTO t VALUES (c); IF commits THEN COMMIT; ELSE ROLLBACK; END IF; o := concat_ws(' ', o, r); EXIT WHEN c = 5; END LOOP; RAISE NOTICE '% | %', o, cnt(); END$$;
CALL tx('SELECT k, cnt() FROM src WHERE k < 20', true); CALL tx('SELECT k, cnt() FROM src WHERE k < 20', false); CALL tx('SELECT w(7), cnt()', true); CALL tx('SELECT k FROM src WHERE k < 20', true); CALL tx('SELECT k FROM src WHERE k < 20', false);
CALL tx('INSERT INTO lg VALUES (1),(2) RETURNING x', true); CALL tx('WITH q AS (INSERT INTO lg VALUES (1),(2) RETURNING x) SELECT * FROM q', true); CALL tx('EXPLAIN SELECT 1', true); CALL tx('SELECT k FROM src ORDER BY k FOR UPDATE', true); CALL tx('SELECT k, 1 / (k - 4) FROM src', true);
CREATE PROCEDURE txs() LANGUAGE plpgsql AS $$DECLARE r record; o text; BEGIN DELETE FROM t; FOR r IN SELECT k, cnt() c FROM src WHERE k < 6 LOOP INSERT INTO t VALUES (1); COMMIT; o := concat_ws(' ', o, r); END LOOP; RAISE NOTICE '%', o; FOR r IN UPDATE t SET i = i + 1 RETURNING i LOOP COMMIT; END LOOP; END$$; CALL txs();
-- What a query's WITH calls sees the rounds before it too, one round at a time in a DO block; and an expression's WITH writes for the whole of it.
TRUNCATE t; ALTER SEQUENCE sq RESTART;
DO $$DECLARE r record; o text; BEGIN FOR r IN WITH z AS MATERIALIZED (SELECT cnt() a, k FROM src) SELECT a FROM z WHERE k < 9 LOOP PERFORM w(1); o := concat_ws(' ', o, r.a); END LOOP; RAISE NOTICE '%', o; END$$; TRUNCATE t;
DO $$DECLARE r record; c int := 0; BEGIN FOR r IN WITH z AS MATERIALIZED (SELECT nextval('sq') a FROM src) SELECT a FROM z LOOP c := c + 1; EXIT WHEN c = 3; END LOOP; RAISE NOTICE '%', currval('sq'); END$$;
DO $$DECLARE r record; o text; BEGIN FOR r IN WITH RECURSIVE z AS (SELECT 1 k, cnt() a UNION ALL SELECT k + 1, cnt() FROM z WHERE k < 8) SELECT a FROM z LOOP PERFORM w(1); o := concat_ws(' ', o, r.a); END LOOP; RAISE NOTICE '%', o; END$$; TRUNCATE t;
DO $$DECLARE r record; o text; BEGIN PERFORM set_config('x.y', '0', false); FOR r IN WITH z AS MATERIALIZED (SELECT current_setting('x.y') a FROM src) SELECT a FROM z LIMIT 6 LOOP PERFORM set_config('x.y', length(coalesce(o, ''))::text, false); o := concat_ws(' ', o, r.a); END LOOP; RAISE NOTICE '%', o; END$$;
DO $$DECLARE o text; BEGIN o := (WITH z AS (SELECT w(1) a) SELECT a FROM z) || ',' || (SELECT count(*) FROM t); RAISE NOTICE '%', o; o := (WITH z AS MATERIALIZED (SELECT w(1) a) SELECT a FROM z) || ',' || (SELECT count(*) FROM t); RAISE NOTICE '%', o; END$$; TRUNCATE t;
DO $$DECLARE o text; BEGIN o := (WITH RECURSIVE z AS (SELECT w(1) a UNION ALL SELECT a + 1 FROM z WHERE a < 2) SELECT max(a) FROM z) || ',' || (SELECT count(*) FROM t); RAISE NOTICE '%', o; END$$;
SET client_min_messages = error; DROP SCHEMA a365_fl CASCADE;
