-- The portals of loops and cursors: listed, pinned, their tables in use; cursors run at the first FETCH; what can be one; argument lists read by one snapshot.
SET client_min_messages = notice;
CREATE SCHEMA a365_fk; SET search_path = a365_fk;
CREATE TABLE t(i int); CREATE TABLE src AS SELECT g AS k FROM generate_series(1,120) g; CREATE SEQUENCE sq;
CREATE FUNCTION cnt() RETURNS int LANGUAGE plpgsql VOLATILE AS $$BEGIN RETURN (SELECT count(*) FROM t); END$$;
CREATE FUNCTION cnts() RETURNS int LANGUAGE plpgsql STABLE AS $$BEGIN RETURN (SELECT count(*) FROM t); END$$;
CREATE FUNCTION w(k int) RETURNS int LANGUAGE plpgsql AS $$BEGIN INSERT INTO t VALUES (k); RETURN k; END$$;
-- the loop's portal
CREATE FUNCTION tryin(cmd text, n int) RETURNS text LANGUAGE plpgsql AS $$DECLARE r record; c int := 0; m text; BEGIN FOR r IN SELECT k FROM src LOOP c := c + 1; IF c = n THEN BEGIN EXECUTE replace(cmd, '@', (SELECT quote_ident(name) FROM pg_cursors WHERE statement LIKE '%src%' LIMIT 1)); EXCEPTION WHEN OTHERS THEN m := SQLSTATE || ' ' || SQLERRM; END; END IF; EXIT WHEN c = 70; END LOOP; RETURN concat(c, ' ', r, ' ', m); END$$;
DO $$DECLARE r record; p record; BEGIN FOR r IN SELECT k FROM src LIMIT 2 LOOP FOR p IN SELECT statement, is_holdable, is_binary, is_scrollable FROM pg_cursors ORDER BY 1 LOOP RAISE NOTICE '%', p; END LOOP; END LOOP; END$$;
SELECT tryin('FETCH @', 1), tryin('FETCH 3 FROM @', 1), tryin('MOVE 5 IN @', 2), tryin('MOVE BACKWARD 1 IN @', 2);
SELECT tryin('CLOSE @', 1); SELECT tryin('CLOSE ALL', 1);
SELECT tryin('DROP TABLE src', 1); SELECT tryin('TRUNCATE src', 1); SELECT tryin('ALTER TABLE src ADD COLUMN z int', 1); SELECT tryin('DROP TABLE src', 70); SELECT tryin('CREATE INDEX ON src (k)', 1); SELECT tryin('DELETE FROM src WHERE k > 100', 1); INSERT INTO src SELECT generate_series(101,120);
DO $$DECLARE c refcursor; r record; BEGIN OPEN c FOR SELECT k FROM src; FETCH c INTO r; DROP TABLE src; END$$;
DO $$DECLARE c CURSOR FOR SELECT k FROM src; BEGIN FOR r IN c LOOP CLOSE c; END LOOP; END$$;
DO $$DECLARE c CURSOR FOR SELECT k FROM src; BEGIN FOR r IN c LOOP EXECUTE 'CLOSE ALL'; END LOOP; END$$;
-- a cursor over a query without FROM runs at its first FETCH
DO $$DECLARE c refcursor; a int; b int; d int; BEGIN OPEN c FOR SELECT w(1), cnts(), cnt(); RAISE NOTICE 'open %', cnt(); PERFORM w(2); FETCH c INTO a, b, d; RAISE NOTICE '% % % | %', a, b, d, cnt(); FETCH c INTO a; RAISE NOTICE '% %', a, FOUND; CLOSE c; END$$; TRUNCATE t;
DO $$DECLARE c refcursor; a int; b int; d int; BEGIN OPEN c FOR EXECUTE 'SELECT w($1), cnts(), cnt()' USING 7; RAISE NOTICE 'open %', cnt(); PERFORM w(2); FETCH c INTO a, b, d; RAISE NOTICE '% % % | %', a, b, d, cnt(); CLOSE c; END$$; TRUNCATE t;
DO $$DECLARE c refcursor; a int; BEGIN OPEN c FOR SELECT 1/0; RAISE NOTICE 'opened'; FETCH c INTO a; END$$;
DO $$DECLARE c refcursor; a int := 0; BEGIN OPEN c FOR SELECT 1/a; RAISE NOTICE 'opened'; a := 1; FETCH c INTO a; RAISE NOTICE '%', a; END$$;
DO $$DECLARE c refcursor; a int := 3; b int; BEGIN OPEN c FOR SELECT a + cnts(); a := 100; FETCH c INTO b; RAISE NOTICE '%', b; MOVE c; RAISE NOTICE '%', FOUND; END$$;
DO $$DECLARE c refcursor; a int; o text; BEGIN OPEN c SCROLL FOR SELECT nextval('sq'); FETCH c INTO a; o := a; FETCH PRIOR FROM c INTO a; o := concat_ws(' ', o, a); FETCH FIRST FROM c INTO a; o := concat_ws(' ', o, a); FETCH LAST FROM c INTO a; RAISE NOTICE '% %', o, a; END$$;
DO $$DECLARE c refcursor; a int; o text; BEGIN OPEN c FOR SELECT nextval('sq'); FETCH c INTO a; o := a; FETCH PRIOR FROM c INTO a; o := concat_ws(' ', o, a); FETCH FIRST FROM c INTO a; RAISE NOTICE '% %', o, a; END$$;
DO $$DECLARE c refcursor; a int; BEGIN OPEN c FOR SELECT w(1); CLOSE c; RAISE NOTICE 'never %', cnt(); END$$;
DO $$DECLARE c refcursor; a int; BEGIN OPEN c FOR INSERT INTO t VALUES (5), (6) RETURNING i; RAISE NOTICE 'open %', cnt(); FETCH c INTO a; RAISE NOTICE '% %', a, cnt(); FETCH c INTO a; RAISE NOTICE '%', a; END$$;
DO $$DECLARE c refcursor; a int; BEGIN OPEN c FOR EXECUTE 'INSERT INTO t VALUES (5), (6) RETURNING i'; RAISE NOTICE 'open %', cnt(); FETCH c INTO a; RAISE NOTICE '% %', a, cnt(); END$$;
DO $$DECLARE c refcursor; a text; BEGIN OPEN c FOR EXPLAIN (COSTS OFF) SELECT 1; FETCH c INTO a; RAISE NOTICE '%', a; END$$;
DO $$DECLARE c refcursor; a text; BEGIN OPEN c FOR EXECUTE 'EXPLAIN (COSTS OFF) SELECT 1'; FETCH c INTO a; RAISE NOTICE '%', a; END$$;
DO $$DECLARE c refcursor; a text; BEGIN OPEN c FOR EXECUTE 'SHOW work_mem'; FETCH c INTO a; RAISE NOTICE '%', a; END$$;
DO $$DECLARE c refcursor; a text; BEGIN OPEN c FOR SHOW work_mem; FETCH c INTO a; RAISE NOTICE '%', a; END$$;
BEGIN; DECLARE d SCROLL CURSOR FOR SELECT w(5), cnt(); FETCH d; FETCH PRIOR FROM d; FETCH FIRST FROM d; CLOSE d; SELECT cnt(); ROLLBACK;
-- a query that uses its own cursor
CREATE FUNCTION own(cmd text) RETURNS text LANGUAGE plpgsql AS $$BEGIN EXECUTE cmd; RETURN 'ran'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE || ' ' || SQLERRM; END$$;
BEGIN; DECLARE d CURSOR FOR SELECT own('FETCH d'), own('CLOSE d'), own('DROP TABLE src'), own('DECLARE d CURSOR FOR SELECT 1'), (SELECT string_agg(name, ',') FROM pg_cursors) FROM src; FETCH d; ROLLBACK;
BEGIN; DECLARE d CURSOR FOR SELECT own('CLOSE ALL') FROM src; DECLARE e CURSOR FOR SELECT 1; FETCH d; FETCH d; SELECT name FROM pg_cursors; ROLLBACK;
-- what can't be a loop's query
DO $$DECLARE r record; BEGIN FOR r IN EXECUTE 'SELECT 1; SELECT 2' LOOP RAISE NOTICE '%', r; END LOOP; END$$;
DO $$DECLARE r record; BEGIN FOR r IN EXECUTE 'SELECT 1; SELECT 2' USING 1 LOOP RAISE NOTICE '%', r; END LOOP; END$$;
DO $$DECLARE r record; BEGIN FOR r IN EXECUTE '' LOOP RAISE NOTICE '%', r; END LOOP; END$$;
DO $$DECLARE r record; BEGIN FOR r IN EXECUTE NULL LOOP RAISE NOTICE '%', r; END LOOP; END$$;
DO $$DECLARE r record; BEGIN FOR r IN EXECUTE 'INSERT INTO t VALUES (1)' LOOP RAISE NOTICE '%', r; END LOOP; END$$;
DO $$DECLARE r record; BEGIN FOR r IN EXECUTE 'CREATE TABLE zz(i int)' LOOP RAISE NOTICE '%', r; END LOOP; END$$;
DO $$DECLARE r record; BEGIN FOR r IN EXECUTE 'SELECT 1 INTO zz' LOOP RAISE NOTICE '%', r; END LOOP; END$$;
DO $$DECLARE r record; BEGIN FOR r IN INSERT INTO t VALUES (1) LOOP RAISE NOTICE '%', r; END LOOP; END$$;
DO $$DECLARE r record; BEGIN FOR r IN EXECUTE 'SELECT nosuch' LOOP RAISE NOTICE '%', r; END LOOP; END$$;
DO $$DECLARE r record; BEGIN FOR r IN SELECT k, FROM src LOOP RAISE NOTICE '%', r; END LOOP; END$$;
DO $$DECLARE c refcursor; BEGIN OPEN c FOR EXECUTE 'SELECT 1; SELECT 2'; END$$; DO $$DECLARE c refcursor; BEGIN OPEN c FOR EXECUTE ''; END$$; DO $$DECLARE c refcursor; BEGIN OPEN c FOR EXECUTE 'INSERT INTO t VALUES (1)'; END$$; DO $$DECLARE c refcursor; BEGIN OPEN c FOR INSERT INTO t VALUES (1); END$$; DO $$DECLARE c refcursor; BEGIN OPEN c FOR EXECUTE 'SELECT 1 INTO zz'; END$$;
CREATE FUNCTION ro() RETURNS int LANGUAGE plpgsql STABLE AS $$DECLARE r record; BEGIN FOR r IN INSERT INTO t VALUES (1) RETURNING i LOOP NULL; END LOOP; RETURN 1; END$$; SELECT ro();
CREATE FUNCTION ro2() RETURNS int LANGUAGE plpgsql STABLE AS $$DECLARE r record; BEGIN FOR r IN EXECUTE 'INSERT INTO t VALUES (1) RETURNING i' LOOP NULL; END LOOP; RETURN 1; END$$; SELECT ro2();
-- argument lists read by one snapshot
TRUNCATE t; CREATE PROCEDURE prc(a int, b int, INOUT o text) LANGUAGE plpgsql AS $$BEGIN o := concat(a, ',', b, ',', cnts()); END$$;
CALL prc(w(1), cnts(), NULL); CALL prc(cnts(), w(1) + cnts(), 'x'); SELECT count(*) FROM t; TRUNCATE t;
DO $$DECLARE o text; r record; cb CURSOR (x int, y int) FOR SELECT x, y, cnts(); BEGIN CALL prc(w(1), cnts(), o); RAISE NOTICE '%', o; OPEN cb(w(1), cnts()); FETCH cb INTO r; RAISE NOTICE '%', r; CLOSE cb; OPEN cb(y := cnts(), x := w(1)); FETCH cb INTO r; RAISE NOTICE '%', r; CLOSE cb; FOR q IN cb(w(1), cnts()) LOOP RAISE NOTICE '%', q; END LOOP; EXECUTE 'CALL prc(w(1), cnts(), $1)' USING 'z'; END$$; TRUNCATE t;
PREPARE e(int, int, bigint) AS SELECT $1, $2, $3; EXECUTE e(w(1), cnts(), cnt()); EXPLAIN (COSTS OFF, VERBOSE) EXECUTE e(w(1), cnts(), cnt()); CREATE TABLE ea AS EXECUTE e(w(1), cnts(), cnt()); SELECT * FROM ea;
CALL prc((SELECT 1), 2, NULL); CALL prc(sum(1), 2, NULL); CALL prc(generate_series(1,2), 2, NULL); CALL prc(rank() OVER (), 2, NULL); EXECUTE e((SELECT 1), 2, 3); EXECUTE e(sum(1), 2, 3); EXECUTE e(generate_series(1,2), 2, 3);
DO $$DECLARE o text; BEGIN CALL prc((SELECT 1), 2, o); END$$; DO $$DECLARE o text; BEGIN CALL prc(EXISTS(SELECT 1)::int, 2, o); END$$;
SET client_min_messages = error; DROP SCHEMA a365_fk CASCADE;
