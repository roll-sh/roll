-- A function's SET clauses, call after call and row after row: checked with the rights there are, as the function's owner or its caller, over the settings there are, and gone after it.
CREATE SCHEMA a365_sc; CREATE SCHEMA a365_sa; SET search_path = a365_sc;
CREATE ROLE a365_c1; CREATE ROLE a365_c2; GRANT ALL ON SCHEMA a365_sc TO a365_c1, a365_c2; CREATE TABLE a365_sa.o(x int); INSERT INTO a365_sa.o VALUES (1); GRANT USAGE ON SCHEMA a365_sa TO a365_c1; GRANT SELECT ON a365_sa.o TO a365_c1, a365_c2; CREATE TABLE t(a int); INSERT INTO t VALUES (1),(2),(3); GRANT SELECT ON t TO a365_c1, a365_c2;
GRANT SET ON PARAMETER log_min_messages TO a365_c1; GRANT SET ON PARAMETER log_min_messages TO a365_c2;
CREATE FUNCTION f(i int) RETURNS text LANGUAGE sql SET log_min_messages = 'error' SET search_path = a365_sa, a365_sc AS $$ SELECT current_setting('log_min_messages') || current_setting('search_path') || (SELECT x FROM o) || current_user $$; CREATE FUNCTION fs(k int) RETURNS SETOF text LANGUAGE sql SET log_min_messages = 'error' SET search_path = a365_sa, a365_sc AS $$ SELECT 1; SELECT current_setting('log_min_messages') || g || (SELECT x FROM o) FROM generate_series(1, k) g $$;
CREATE FUNCTION d(i int) RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET search_path = a365_sa AS $$ BEGIN RETURN current_user || x || current_setting('search_path') FROM o; END $$;
SET ROLE a365_c1; SELECT f(a) FROM t; SELECT fs(2); SELECT d(a) FROM t; RESET ROLE; REVOKE SET ON PARAMETER log_min_messages FROM a365_c1; SET ROLE a365_c1; SELECT f(1); SELECT fs(2); SELECT d(1); RESET ROLE;
SET ROLE a365_c2; SELECT f(1); SELECT fs(1); SELECT d(1); RESET ROLE; GRANT USAGE ON SCHEMA a365_sa TO a365_c2; SET ROLE a365_c2; SELECT f(1); SELECT fs(1); RESET ROLE; SELECT f(a), f(a + 1) FROM t;
\echo settings changed between, inside, and by the function
SET work_mem = '1MB'; SELECT f(1); CREATE FUNCTION w() RETURNS text LANGUAGE sql SET search_path = a365_sa AS $$ SELECT current_setting('work_mem') || current_setting('DateStyle') || '2020-02-01'::date $$; SELECT w(); SET work_mem = '2MB'; SELECT w(); SET DateStyle = 'German'; SELECT w(), w(); RESET DateStyle; SELECT w();
CREATE FUNCTION c(i int) RETURNS text LANGUAGE plpgsql SET work_mem = '3MB' AS $$ DECLARE was text := current_setting('work_mem'); BEGIN PERFORM set_config('work_mem', (i * 100) || 'kB', false); PERFORM set_config('statement_timeout', (i * 1000) || '', i < 3); RETURN was || ' ' || current_setting('work_mem') || ' ' || w(); END $$;
SELECT c(a), current_setting('work_mem'), current_setting('statement_timeout') FROM t; SHOW work_mem; SHOW statement_timeout; RESET statement_timeout; BEGIN; SELECT c(1); SAVEPOINT s; SELECT c(2); ROLLBACK TO s; SHOW work_mem; SELECT c(3); ROLLBACK; SHOW work_mem;
CREATE FUNCTION rec(i int) RETURNS text LANGUAGE plpgsql SET work_mem = '5MB' AS $$ BEGIN PERFORM set_config('work_mem', (i * 100) || 'kB', true); RETURN CASE WHEN i > 1 THEN rec(i - 1) END || ' ' || current_setting('work_mem'); END $$; SELECT rec(3), rec(2); SHOW work_mem;
CREATE FUNCTION bad(i int) RETURNS int LANGUAGE plpgsql SET work_mem = '6MB' AS $$ BEGIN RETURN 1 / (i - 2); END $$; SELECT bad(1); SELECT bad(2); SHOW work_mem; DO $$ BEGIN PERFORM bad(1); BEGIN PERFORM bad(2); EXCEPTION WHEN OTHERS THEN RAISE NOTICE '%', current_setting('work_mem'); END; PERFORM bad(1); RAISE NOTICE '%', current_setting('work_mem'); END $$;
\echo changed, dropped, made again
ALTER FUNCTION w() SET search_path = a365_sc; ALTER FUNCTION w() SET work_mem = '9MB'; SELECT w(); ALTER FUNCTION w() RESET ALL; SELECT w(); CREATE OR REPLACE FUNCTION w() RETURNS text LANGUAGE sql SET work_mem = '10MB' AS $$ SELECT 'new' || current_setting('work_mem') $$; SELECT w(); BEGIN; ALTER FUNCTION w() SET work_mem = '11MB'; SELECT w(); ROLLBACK; SELECT w(); DROP FUNCTION w(); CREATE FUNCTION w() RETURNS text LANGUAGE sql SET work_mem = '12MB' AS $$ SELECT 'again' || current_setting('work_mem') $$; SELECT w();
\echo SET ROLE, session_authorization in the clauses; a cursor over two users
CREATE FUNCTION ro() RETURNS SETOF text LANGUAGE sql SET role = a365_c2 AS $$ SELECT 1; SELECT current_user || g FROM generate_series(1, 2) g $$; SELECT ro(), current_user; CREATE FUNCTION ro1() RETURNS text LANGUAGE sql SET role = a365_c2 AS $$ SELECT current_user::text $$; SELECT ro1(), current_user, ro1();
BEGIN; DECLARE k CURSOR FOR SELECT fs(4); FETCH 1 FROM k; SET LOCAL ROLE a365_c1; FETCH 1 FROM k; RESET ROLE; SET LOCAL search_path = a365_sc; SET LOCAL DateStyle = 'German'; FETCH 1 FROM k; SHOW search_path; SHOW log_min_messages; COMMIT; SHOW DateStyle;
SET default_text_search_config = 'simple'; CREATE FUNCTION ts(x text) RETURNS text LANGUAGE sql SET default_text_search_config = 'english' AS $$ SELECT to_tsvector(x)::text $$; SELECT ts('running'), to_tsvector('running'), ts('dogs'); SET TimeZone = 'UTC'; CREATE FUNCTION tz() RETURNS text LANGUAGE sql SET TimeZone = 'Asia/Tokyo' AS $$ SELECT to_timestamp(0)::text $$; SELECT tz(), to_timestamp(0), tz();
SET search_path = a365_sc; RESET default_text_search_config; RESET TimeZone; RESET work_mem; RESET statement_timeout; DROP TABLE t; DROP TABLE a365_sa.o;
-- Who it runs as: the owner of a SECURITY DEFINER one, whatever ran before it in the session that made it, and the caller of another.
CREATE TABLE t(a int); INSERT INTO t VALUES (1),(2),(3); CREATE TABLE o(x int); INSERT INTO o VALUES (1); GRANT SELECT ON t, o TO a365_c1;
CREATE OR REPLACE FUNCTION d(i int) RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET search_path = a365_sc AS $$ BEGIN RETURN current_user || x FROM o; END $$; CREATE FUNCTION d0(i int) RETURNS text LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN RETURN current_user || x FROM o; END $$; CREATE FUNCTION d1(i int) RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET search_path = a365_sc AS $$ BEGIN RETURN current_user; END $$; CREATE FUNCTION d2(i int) RETURNS text LANGUAGE sql SECURITY DEFINER SET search_path = a365_sc AS $$ SELECT current_user || x FROM o $$; CREATE FUNCTION d3(i int) RETURNS text LANGUAGE sql SET search_path = a365_sc AS $$ SELECT current_user || x FROM o $$; CREATE FUNCTION d4(i int) RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET search_path = a365_sc AS $$ DECLARE r text; BEGIN SELECT current_user || x INTO r FROM o; RETURN r || session_user; END $$;
SET ROLE a365_c1;
-- 1 first.
SELECT d(1); SELECT d0(1); SELECT d1(1); SELECT d2(1); SELECT d3(1); SELECT d4(1);
-- 2 again.
SELECT d(1); SELECT d0(1); SELECT d1(1); SELECT d2(1); SELECT d3(1); SELECT d4(1);
-- 3 per row.
SELECT d(a), d0(a), d1(a), d2(a), d3(a), d4(a) FROM t;
-- 4 after an invoker function.
SELECT d3(a), d(a), d2(a), d1(a), d4(a) FROM t; SELECT d(a) FROM t; SELECT d2(a) FROM t;
RESET ROLE; SELECT d(1), d3(1);
DROP FUNCTION d3(int), d4(int);
CREATE FUNCTION d3() RETURNS text LANGUAGE sql SET search_path = a365_sc AS $$ SELECT current_user || x FROM o $$; CREATE FUNCTION d4() RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET search_path = a365_sc AS $$ DECLARE r text; BEGIN SELECT current_user || x INTO r FROM o; RETURN r; END $$; CREATE FUNCTION d5() RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET search_path = a365_sc AS $$ DECLARE r text; BEGIN SELECT current_user INTO r FROM o; RETURN r; END $$; CREATE FUNCTION d6() RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET search_path = a365_sc AS $$ DECLARE r text; BEGIN r := current_user || 'c'; RETURN r; END $$; CREATE FUNCTION d7() RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET work_mem = '1MB' AS $$ DECLARE r text; BEGIN SELECT current_user || x INTO r FROM o; RETURN r; END $$;
SET ROLE a365_c1;
-- D4 alone.
SELECT d4();
-- D5, d6, d7 alone.
SELECT d7(); SELECT d7(); SELECT d6(); SELECT d7(); SELECT d5(); SELECT d7();
-- D3 then d4, d7.
SELECT d3(); SELECT d4(); SELECT d7();
RESET ROLE;
DROP TABLE t, o CASCADE;
-- Rows made ahead where nothing tells: an error waits for its row; what a setting changes is made row by row.
CREATE TABLE t(a int); INSERT INTO t SELECT generate_series(1, 200); CREATE FUNCTION f1(k int) RETURNS SETOF int LANGUAGE sql AS $$ SELECT 1; SELECT 1000 / (k - a) FROM t ORDER BY a $$; CREATE FUNCTION f2(k int) RETURNS SETOF int LANGUAGE sql SET work_mem = '1MB' AS $$ SELECT 1000 / (k - a) FROM t ORDER BY a $$; CREATE FUNCTION f3() RETURNS SETOF text LANGUAGE sql AS $$ SELECT 1; SELECT a || current_setting('work_mem') FROM t ORDER BY a $$; CREATE FUNCTION f4() RETURNS SETOF text LANGUAGE sql AS $$ SELECT 1; SELECT to_char('2020-01-02'::date + a, 'TMMonth') || ('2020-01-02'::date + a)::text FROM t ORDER BY a $$;
SELECT f1(3) LIMIT 2; SELECT f1(3) LIMIT 3; SELECT f1(100) LIMIT 99; SELECT count(*) FROM (SELECT f1(100) LIMIT 99) x; SELECT count(*) FROM (SELECT f1(100) LIMIT 100) x; SELECT count(*) FROM (SELECT f2(100) LIMIT 99) x; SELECT count(*) FROM (SELECT f2(100) LIMIT 100) x; SELECT f1(1); SELECT count(*), sum(x) FROM (SELECT f1(500) x) y; SELECT count(*) FROM (SELECT f1(500), generate_series(1, 300)) y;
BEGIN; DECLARE c CURSOR FOR SELECT f1(20); FETCH 18 FROM c; FETCH 1 FROM c; FETCH 1 FROM c; FETCH 1 FROM c; ROLLBACK; BEGIN; DECLARE c CURSOR FOR SELECT f2(20); FETCH 19 FROM c; SAVEPOINT s; FETCH 1 FROM c; ROLLBACK TO s; FETCH 1 FROM c; ROLLBACK;
BEGIN; DECLARE c CURSOR FOR SELECT f3(); FETCH 3 FROM c; SET LOCAL work_mem = '7MB'; FETCH 3 FROM c; ROLLBACK; BEGIN; DECLARE c CURSOR FOR SELECT f4(); FETCH 3 FROM c; SET LOCAL DateStyle = 'German'; FETCH 5 FROM c; ROLLBACK;
BEGIN; DECLARE c CURSOR FOR SELECT f1(500); FETCH 5 FROM c; DELETE FROM t; FETCH 3 FROM c; INSERT INTO t VALUES (900); FETCH 2 FROM c; ROLLBACK; BEGIN; DECLARE c CURSOR FOR SELECT f1(500); FETCH 5 FROM c; DROP FUNCTION f1(int); FETCH 3 FROM c; ROLLBACK;
SELECT EXISTS (SELECT f1(2)), EXISTS (SELECT f1(1)); SELECT a, ARRAY(SELECT f1(300 + a) LIMIT 3) FROM t WHERE a < 4 ORDER BY a; SELECT f1(300) > 5 LIMIT 3; SELECT f1(300), f2(301) LIMIT 5;
DO $$ DECLARE r record; n int := 0; BEGIN FOR r IN SELECT f1(50) x LOOP n := n + 1; EXIT WHEN n = 49; END LOOP; RAISE NOTICE '%', n; BEGIN FOR r IN SELECT f1(50) x LOOP n := n + 1; END LOOP; EXCEPTION WHEN division_by_zero THEN RAISE NOTICE 'caught %', n; END; END $$;
SET client_min_messages = error; DROP SCHEMA a365_sc, a365_sa CASCADE; REVOKE SET ON PARAMETER log_min_messages FROM a365_c2; DROP OWNED BY a365_c1, a365_c2; DROP ROLE a365_c1, a365_c2;
