-- A set-returning SQL function in a select list runs its last statement as far as its rows are asked for, whatever comes before it, with a SET clause and calling itself too; one that gives no set, to its first row.
CREATE SCHEMA a365_sl; CREATE SCHEMA a365_s2; SET search_path = a365_sl;
CREATE TABLE t(a int); INSERT INTO t SELECT generate_series(1, 5); CREATE TABLE log(id int, f text);
CREATE FUNCTION w(i int, n text) RETURNS int LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (i, n); RETURN i; END $$;
CREATE FUNCTION one() RETURNS SETOF int LANGUAGE sql AS $$ SELECT w(a, 'one') FROM t ORDER BY a $$;
CREATE FUNCTION two() RETURNS SETOF int LANGUAGE sql AS $$ INSERT INTO log VALUES (0, 'first'); SELECT w(a, 'two') FROM t ORDER BY a $$;
CREATE FUNCTION three() RETURNS SETOF int LANGUAGE sql AS $$ SELECT w(90, 'x'); SELECT w(91, 'y') FROM t; SELECT w(a, 'three') FROM t ORDER BY a $$;
CREATE FUNCTION setc() RETURNS SETOF int LANGUAGE sql SET work_mem = '1MB' AS $$ SELECT w(a, current_setting('work_mem')) FROM t ORDER BY a $$;
CREATE FUNCTION rec(n int) RETURNS SETOF int LANGUAGE sql AS $$ SELECT w(n, 'rec') UNION ALL SELECT * FROM (SELECT rec(n - 1)) x WHERE n > 1 $$;
CREATE FUNCTION rec2(n int) RETURNS SETOF int LANGUAGE sql AS $$ SELECT w(n, 'rec2') UNION ALL SELECT rec2(n - 1) WHERE n > 1 $$;
CREATE FUNCTION wr() RETURNS SETOF int LANGUAGE sql AS $$ SELECT 1; INSERT INTO log SELECT a, 'wr' FROM t RETURNING id $$;
CREATE FUNCTION sec() RETURNS SETOF int LANGUAGE sql SECURITY DEFINER AS $$ SELECT w(a, 'sec') FROM t ORDER BY a $$;
CREATE FUNCTION tup() RETURNS SETOF t LANGUAGE sql AS $$ SELECT 1; SELECT w(a, 'tup') FROM t ORDER BY a $$;
CREATE FUNCTION tab() RETURNS TABLE(x int, y int) LANGUAGE sql AS $$ SELECT 1; SELECT w(a, 'tab'), a FROM t ORDER BY a $$;
CREATE FUNCTION scal() RETURNS int LANGUAGE sql AS $$ SELECT w(a, 'scal') FROM t ORDER BY a $$;
CREATE FUNCTION scal2() RETURNS int LANGUAGE sql AS $$ SELECT 1; SELECT w(a, 'scal2') FROM t ORDER BY a $$;
CREATE FUNCTION atom() RETURNS SETOF int LANGUAGE sql BEGIN ATOMIC SELECT w(80, 'at'); SELECT w(a, 'atom') FROM t ORDER BY a; END;
-- one()
SELECT one() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT one() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM one() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- two()
SELECT two() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT two() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM two() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- three()
SELECT three() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT three() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM three() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- setc()
SELECT setc() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT setc() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM setc() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- rec(4)
SELECT rec(4) LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT rec(4) LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM rec(4) LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- rec2(4)
SELECT rec2(4) LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT rec2(4) LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM rec2(4) LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- wr()
SELECT wr() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT wr() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM wr() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- sec()
SELECT sec() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT sec() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM sec() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- tup()
SELECT tup() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT tup() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM tup() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- tab()
SELECT tab() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT tab() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM tab() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- scal()
SELECT scal() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT scal() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM scal() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- scal2()
SELECT scal2() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT scal2() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM scal2() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
-- atom()
SELECT atom() LIMIT 2; SELECT f, count(*), min(id), max(id) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT atom() LIMIT 1 OFFSET 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
SELECT * FROM atom() LIMIT 1; SELECT f, count(*) FROM log GROUP BY f ORDER BY f; TRUNCATE log;
DROP TABLE t, log CASCADE;
CREATE ROLE a365_slr; CREATE TABLE t(a int); INSERT INTO t SELECT generate_series(1, 5); CREATE TABLE a365_s2.t(a int); INSERT INTO a365_s2.t SELECT generate_series(11, 13); CREATE TABLE log(id int, f text); GRANT ALL ON SCHEMA a365_s2, a365_sl TO a365_slr; GRANT ALL ON ALL TABLES IN SCHEMA a365_sl, a365_s2 TO a365_slr;
CREATE FUNCTION who(i int) RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN i || ' ' || current_user || ' ' || current_setting('search_path') || ' ' || current_setting('work_mem') || ' ' || (SELECT count(*) FROM t); END $$;
-- Its owner, its settings, each row; the caller's between them.
CREATE FUNCTION d() RETURNS SETOF text LANGUAGE sql SECURITY DEFINER SET search_path = a365_s2, a365_sl SET work_mem = '1MB' AS $$ SELECT 'x'; SELECT who(a) FROM t ORDER BY a $$; ALTER FUNCTION d() OWNER TO a365_slr;
SELECT d(), who(0); SELECT d(), current_user, current_setting('work_mem') LIMIT 2; SELECT current_user, current_setting('search_path');
-- SET in the body stays, or not.
CREATE FUNCTION st() RETURNS SETOF text LANGUAGE sql AS $$ SET search_path = a365_s2; SELECT set_config('work_mem', (a + 100) || 'kB', false) || current_setting('search_path') FROM t ORDER BY a $$;
BEGIN; SELECT st(), current_setting('work_mem'); SHOW work_mem; ROLLBACK; BEGIN; SELECT st() LIMIT 1; SHOW work_mem; SHOW search_path; ROLLBACK;
CREATE FUNCTION st2() RETURNS SETOF text LANGUAGE sql SET work_mem = '2MB' AS $$ SELECT 1; SELECT set_config('work_mem', (a + 100) || 'kB', false) FROM t ORDER BY a $$;
BEGIN; SELECT st2(), current_setting('work_mem'); SHOW work_mem; ROLLBACK;
-- What it sees: the statements before, not what is written while it runs.
CREATE FUNCTION sees() RETURNS SETOF int LANGUAGE sql AS $$ INSERT INTO log VALUES (1, 'a'), (2, 'b'); SELECT id FROM log ORDER BY id $$;
CREATE FUNCTION wr(i int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (i, 'w'); RETURN (SELECT count(*) FROM log); END $$;
SELECT sees(), wr(7); TRUNCATE log; SELECT count(*), max(sees) FROM (SELECT sees()) x; TRUNCATE log;
CREATE FUNCTION stab() RETURNS SETOF bigint LANGUAGE sql STABLE AS $$ SELECT 1; SELECT count(*) FROM log UNION ALL SELECT a FROM t $$;
SELECT stab(), wr(2) LIMIT 3; TRUNCATE log;
-- Errors in a later row: where, and what is kept.
CREATE FUNCTION er() RETURNS SETOF int LANGUAGE sql AS $$ INSERT INTO log VALUES (9, 'before'); SELECT 6 / (3 - a) FROM t ORDER BY a $$;
SELECT er() LIMIT 2; SELECT er(); SELECT * FROM log; TRUNCATE log;
CREATE FUNCTION wr2(i int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN IF i = 3 THEN RAISE EXCEPTION 'three'; END IF; RETURN i; END $$;
CREATE FUNCTION er2() RETURNS SETOF int LANGUAGE sql AS $$ SELECT 1; SELECT wr2(a) FROM t ORDER BY a $$; SELECT er2() LIMIT 2; SELECT er2();
CREATE FUNCTION er3() RETURNS SETOF smallint LANGUAGE sql AS $$ SELECT 1; SELECT (a * 20000)::int::smallint FROM t ORDER BY a $$; SELECT er3() LIMIT 1; SELECT er3();
-- A cursor, a later command's changes.
DROP FUNCTION two(); CREATE FUNCTION two() RETURNS SETOF int LANGUAGE sql AS $$ SELECT 1; SELECT wr(a) FROM t ORDER BY a $$;
BEGIN; DECLARE c CURSOR FOR SELECT two(), a FROM t; FETCH 1 FROM c; SELECT count(*) FROM log; SET LOCAL search_path = a365_s2; FETCH 1 FROM c; SET search_path = a365_sl; SELECT count(*) FROM log; INSERT INTO t VALUES (6); FETCH 4 FROM c; CLOSE c; SELECT count(*) FROM log; ROLLBACK;
BEGIN; DECLARE c CURSOR WITH HOLD FOR SELECT two() LIMIT 2; COMMIT; SELECT count(*) FROM log; FETCH ALL FROM c; CLOSE c; TRUNCATE log;
BEGIN; DECLARE c CURSOR FOR SELECT two(); SAVEPOINT s; FETCH 1 FROM c; ROLLBACK TO s; FETCH 1 FROM c; ROLLBACK;
-- Rows, records, domains, no rows, NULL.
CREATE DOMAIN pos AS int CHECK (VALUE < 4); CREATE TYPE ty AS (x int, y text);
CREATE FUNCTION dm() RETURNS SETOF pos LANGUAGE sql AS $$ SELECT 1; SELECT a FROM t ORDER BY a $$; SELECT dm() LIMIT 2; SELECT dm();
CREATE FUNCTION co() RETURNS SETOF ty LANGUAGE sql AS $$ SELECT 1; SELECT CASE WHEN a <> 2 THEN ROW(a, 'r')::ty END FROM t ORDER BY a $$; SELECT co(); SELECT (co()).*; SELECT (co()).y LIMIT 1;
CREATE FUNCTION re() RETURNS SETOF record LANGUAGE sql AS $$ SELECT 1; SELECT a, 'q'::text FROM t ORDER BY a $$; SELECT re();
CREATE FUNCTION ou(OUT p int, OUT q text) RETURNS SETOF record LANGUAGE sql AS $$ SELECT 1; SELECT a, 'q'::text FROM t ORDER BY a $$; SELECT ou(); SELECT (ou()).q;
CREATE FUNCTION no() RETURNS SETOF int LANGUAGE sql AS $$ SELECT 1; SELECT a FROM t WHERE a > 90 $$; SELECT no(); SELECT no(), generate_series(1, 2);
CREATE FUNCTION vo() RETURNS SETOF void LANGUAGE sql AS $$ SELECT 1; SELECT wr(a) FROM t $$; SELECT vo() LIMIT 1; SELECT count(*) FROM log; TRUNCATE log;
CREATE FUNCTION vv() RETURNS void LANGUAGE sql AS $$ SELECT 1; SELECT wr(a) FROM t $$; SELECT vv(); SELECT count(*) FROM log; TRUNCATE log;
CREATE FUNCTION sr(i int) RETURNS SETOF int LANGUAGE sql STRICT AS $$ SELECT 1; SELECT a + i FROM t ORDER BY a $$; SELECT sr(NULL); SELECT sr(a) FROM t WHERE a < 3; SELECT sr(sr(a)) FROM t WHERE a = 5;
-- Rescanned, in sub-selects.
SELECT a, ARRAY(SELECT sr(t.a) LIMIT 2) FROM t ORDER BY 1; SELECT a, (SELECT two() LIMIT 1) FROM t ORDER BY 1; SELECT count(*) FROM log; TRUNCATE log; SELECT a FROM t WHERE a IN (SELECT two()) ORDER BY 1; TRUNCATE log; SELECT x.* FROM t, LATERAL (SELECT sr(t.a) LIMIT 1) x;
-- Row locks, a WITH, a set operation, a cursor's body.
CREATE FUNCTION fu() RETURNS SETOF int LANGUAGE sql AS $$ SELECT 1; SELECT a FROM t ORDER BY a FOR UPDATE $$; SELECT fu() LIMIT 2;
CREATE FUNCTION wi() RETURNS SETOF int LANGUAGE sql AS $$ SELECT 1; WITH q AS (SELECT wr(a) AS b FROM t) SELECT b FROM q $$; SELECT wi() LIMIT 1; SELECT count(*) FROM log; TRUNCATE log;
CREATE FUNCTION wm() RETURNS SETOF int LANGUAGE sql AS $$ SELECT 1; WITH q AS (INSERT INTO log SELECT a FROM t RETURNING id) SELECT id FROM q $$; SELECT wm() LIMIT 1; SELECT count(*) FROM log; TRUNCATE log;
-- One that gives a set of void: to its end, and no rows.
CREATE FUNCTION v0() RETURNS SETOF void LANGUAGE sql AS $$ SELECT wr(a) FROM t $$; SELECT v0(); SELECT count(*) FROM log; TRUNCATE log; SELECT v0() LIMIT 1; SELECT count(*) FROM log; TRUNCATE log; SELECT count(*) FROM log; TRUNCATE log;
CREATE FUNCTION v1() RETURNS SETOF void LANGUAGE sql AS $$ SELECT 1; SELECT wr(a) FROM t $$; SELECT v1(); SELECT count(*) FROM log; TRUNCATE log; SELECT v1() LIMIT 1; SELECT count(*) FROM log; TRUNCATE log; SELECT count(*) FROM log; TRUNCATE log;
CREATE FUNCTION v2() RETURNS SETOF void LANGUAGE sql AS $$ SELECT 1; INSERT INTO log VALUES (1, 'x') $$; SELECT v2(); SELECT count(*) FROM log; TRUNCATE log;
-- One that gives no set.
CREATE FUNCTION s1() RETURNS int LANGUAGE sql AS $$ SELECT 1; SELECT 6 / (3 - a) FROM t ORDER BY a $$; SELECT s1(); TRUNCATE log; CREATE FUNCTION s3() RETURNS ty LANGUAGE sql AS $$ SELECT 1; SELECT wr(a), 'x' FROM t ORDER BY a $$; SELECT s3(); SELECT * FROM s3(); SELECT count(*) FROM log; CREATE PROCEDURE pr(INOUT z int) LANGUAGE sql AS $$ SELECT 1; SELECT wr(a) FROM t $$; TRUNCATE log; CALL pr(1); SELECT count(*) FROM log;
CREATE FUNCTION s4() RETURNS int LANGUAGE sql AS $$ SELECT 1; INSERT INTO log SELECT a FROM t RETURNING id $$; TRUNCATE log; SELECT s4(); SELECT count(*) FROM log;
DROP TABLE t, log;
-- A function in FROM runs when its first row is asked for: not under a LIMIT 0, not by DECLARE.
CREATE TABLE t(a int); INSERT INTO t SELECT generate_series(1, 5); CREATE TABLE log(id int); ANALYZE t;
CREATE FUNCTION p1() RETURNS SETOF int LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (1); RETURN QUERY SELECT a FROM t; END $$;
CREATE FUNCTION p2() RETURNS int LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (2); RETURN 7; END $$;
CREATE FUNCTION q1() RETURNS SETOF int LANGUAGE sql AS $$ INSERT INTO log VALUES (3) RETURNING id $$;
CREATE FUNCTION q2() RETURNS SETOF int LANGUAGE sql AS $$ INSERT INTO log VALUES (4); SELECT a FROM t $$;
CREATE FUNCTION q3() RETURNS TABLE(x int, y int) LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (5); x := 1; y := 2; RETURN NEXT; END $$;
CREATE FUNCTION q4(i int) RETURNS SETOF int LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (6); RETURN NEXT i; END $$;
SELECT * FROM p1() LIMIT 0; SELECT * FROM p1() WITH ORDINALITY LIMIT 0; SELECT count(*) FROM log; BEGIN; DECLARE c CURSOR FOR SELECT * FROM p1(); SELECT count(*) FROM log; FETCH 1 FROM c; SELECT count(*) FROM log; ROLLBACK; TRUNCATE log;
SELECT * FROM p2() LIMIT 0; SELECT * FROM p2() WITH ORDINALITY LIMIT 0; SELECT count(*) FROM log; BEGIN; DECLARE c CURSOR FOR SELECT * FROM p2(); SELECT count(*) FROM log; FETCH 1 FROM c; SELECT count(*) FROM log; ROLLBACK; TRUNCATE log;
SELECT * FROM q1() LIMIT 0; SELECT * FROM q1() WITH ORDINALITY LIMIT 0; SELECT count(*) FROM log; BEGIN; DECLARE c CURSOR FOR SELECT * FROM q1(); SELECT count(*) FROM log; FETCH 1 FROM c; SELECT count(*) FROM log; ROLLBACK; TRUNCATE log;
SELECT * FROM q2() LIMIT 0; SELECT * FROM q2() WITH ORDINALITY LIMIT 0; SELECT count(*) FROM log; BEGIN; DECLARE c CURSOR FOR SELECT * FROM q2(); SELECT count(*) FROM log; FETCH 1 FROM c; SELECT count(*) FROM log; ROLLBACK; TRUNCATE log;
SELECT * FROM q3() LIMIT 0; SELECT * FROM q3() WITH ORDINALITY LIMIT 0; SELECT count(*) FROM log; BEGIN; DECLARE c CURSOR FOR SELECT * FROM q3(); SELECT count(*) FROM log; FETCH 1 FROM c; SELECT count(*) FROM log; ROLLBACK; TRUNCATE log;
SELECT * FROM q4(1) LIMIT 0; SELECT * FROM q4(1) WITH ORDINALITY LIMIT 0; SELECT count(*) FROM log; BEGIN; DECLARE c CURSOR FOR SELECT * FROM q4(1); SELECT count(*) FROM log; FETCH 1 FROM c; SELECT count(*) FROM log; ROLLBACK; TRUNCATE log;
SELECT * FROM ROWS FROM (p1(), generate_series(1, 2)) LIMIT 0; SELECT count(*) FROM log; SELECT * FROM t, q4(t.a) LIMIT 1; SELECT count(*) FROM log; TRUNCATE log; DROP TABLE t, log;
SET client_min_messages = error; DROP SCHEMA a365_sl, a365_s2 CASCADE; DROP OWNED BY a365_slr CASCADE; DROP ROLE a365_slr;
