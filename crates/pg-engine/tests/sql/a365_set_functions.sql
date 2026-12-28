-- A SQL function's last statement: a set-returning one in FROM runs to its end once its first row is asked for, in a select list row by row, as far as it is read; one that gives no set stops at its first row.
CREATE SCHEMA a365_sf; SET search_path = a365_sf; SET client_min_messages = notice; CREATE TABLE t(i int); CREATE SEQUENCE sq;
CREATE FUNCTION w(k int) RETURNS int LANGUAGE plpgsql AS $$BEGIN INSERT INTO t VALUES (k); RETURN k; END$$;
CREATE FUNCTION n() RETURNS text LANGUAGE sql AS $$WITH d AS (DELETE FROM a365_sf.t RETURNING 1) SELECT count(*) || ' written' FROM d$$;
CREATE FUNCTION vs(n int) RETURNS SETOF int LANGUAGE sql AS $$SELECT w(g) FROM generate_series(1,n) g$$;
CREATE FUNCTION ss(n int) RETURNS SETOF int LANGUAGE sql STABLE AS $$SELECT w(g) FROM generate_series(1,n) g$$;
CREATE FUNCTION vt(n int) RETURNS TABLE(a int, b int) LANGUAGE sql AS $$SELECT w(g), g FROM generate_series(1,n) g$$;
CREATE FUNCTION v1(n int) RETURNS int LANGUAGE sql AS $$SELECT w(g) FROM generate_series(1,n) g$$;
CREATE FUNCTION s1(n int) RETURNS int LANGUAGE sql STABLE AS $$SELECT w(g) FROM generate_series(1,n) g$$;
CREATE FUNCTION v2(n int) RETURNS SETOF int LANGUAGE sql AS $$SELECT w(0); SELECT w(g) FROM generate_series(1,n) g$$;
CREATE FUNCTION v12(n int) RETURNS int LANGUAGE sql AS $$SELECT w(0); SELECT w(g) FROM generate_series(1,n) g$$;
CREATE FUNCTION vi(n int) RETURNS SETOF int LANGUAGE sql AS $$INSERT INTO t SELECT generate_series(1,n) RETURNING i$$;
CREATE FUNCTION vi1(n int) RETURNS int LANGUAGE sql AS $$INSERT INTO t SELECT generate_series(1,n) RETURNING i$$;
CREATE FUNCTION vv(n int) RETURNS void LANGUAGE sql AS $$SELECT w(g) FROM generate_series(1,n) g$$;
CREATE FUNCTION vd(n int) RETURNS SETOF int LANGUAGE sql SECURITY DEFINER AS $$SELECT w(g) FROM generate_series(1,n) g$$;
CREATE FUNCTION vb(n int) RETURNS SETOF int LANGUAGE sql BEGIN ATOMIC SELECT w(g) FROM generate_series(1,n) g; END;
CREATE FUNCTION ve(n int) RETURNS SETOF int LANGUAGE sql AS $$SELECT 10 / (g - 3) FROM generate_series(1,n) g$$;
CREATE FUNCTION e1(n int) RETURNS int LANGUAGE sql AS $$SELECT 10 / (g - 3) FROM generate_series(1,n) g$$;
CREATE FUNCTION ps(n int) RETURNS SETOF int LANGUAGE plpgsql AS $$BEGIN FOR i IN 1..n LOOP RETURN NEXT w(i); END LOOP; END$$;
-- in FROM
SELECT * FROM vs(5) LIMIT 1; SELECT n(); SELECT * FROM ss(5) LIMIT 1; SELECT n(); SELECT * FROM vt(5) LIMIT 1; SELECT n(); SELECT * FROM v2(5) LIMIT 1; SELECT n(); SELECT * FROM vi(5) LIMIT 1; SELECT n(); SELECT * FROM vd(5) LIMIT 1; SELECT n(); SELECT * FROM vb(5) LIMIT 1; SELECT n(); SELECT * FROM ps(5) LIMIT 1; SELECT n(); SELECT * FROM ve(5) LIMIT 1;
SELECT * FROM v1(5); SELECT n(); SELECT * FROM s1(5); SELECT n(); SELECT * FROM vi1(5); SELECT n(); SELECT * FROM vv(5); SELECT n(); SELECT * FROM e1(5);
SELECT * FROM vs(5) WITH ORDINALITY LIMIT 1; SELECT n(); SELECT EXISTS (SELECT * FROM vs(5)); SELECT n(); SELECT 1 IN (SELECT * FROM vs(5)); SELECT n(); SELECT (SELECT * FROM vs(5) LIMIT 1) AS one; SELECT n();
SELECT * FROM generate_series(1,2) g, LATERAL vs(g + 2) LIMIT 1; SELECT n(); SELECT * FROM generate_series(1,2) g, vs(3) LIMIT 1; SELECT n(); SELECT * FROM vs(3) a JOIN vs(4) b ON a = b LIMIT 1; SELECT n(); SELECT * FROM vs(2) UNION ALL SELECT * FROM vs(3) LIMIT 1; SELECT n(); SELECT * FROM vs(0); SELECT * FROM vs(5) LIMIT 0; SELECT n();
SELECT * FROM (SELECT * FROM vs(5) OFFSET 0) x LIMIT 1; SELECT n(); WITH q AS MATERIALIZED (SELECT * FROM vs(5)) SELECT * FROM q LIMIT 1; SELECT n();
BEGIN; DECLARE c CURSOR FOR SELECT * FROM vs(5); FETCH 2 FROM c; SELECT n(); FETCH ALL FROM c; SELECT n(); COMMIT;
-- in a select list
SELECT vs(5) LIMIT 1; SELECT n(); SELECT ss(5) LIMIT 1; SELECT n(); SELECT vt(5) LIMIT 1; SELECT n(); SELECT vi(5) LIMIT 1; SELECT n(); SELECT vd(5) LIMIT 1; SELECT n(); SELECT vb(5) LIMIT 1; SELECT n(); SELECT ps(5) LIMIT 1; SELECT n(); SELECT ve(5) LIMIT 1; SELECT ve(5) LIMIT 2; SELECT ve(5) LIMIT 3;
SELECT vs(5), vs(2) LIMIT 1; SELECT n(); SELECT vs(3), ps(3) LIMIT 2; SELECT n(); SELECT vs(vs(3)) LIMIT 2; SELECT n(); SELECT vs(5) + 1 LIMIT 2; SELECT n(); SELECT vs(3) FROM generate_series(1,2) LIMIT 4; SELECT n(); SELECT EXISTS (SELECT vs(5)); SELECT n(); SELECT (SELECT vs(5) LIMIT 1); SELECT n(); SELECT vs(3), generate_series(1,2); SELECT n(); SELECT vs(2), n(); SELECT n();
BEGIN; DECLARE c CURSOR FOR SELECT vs(5); FETCH 2 FROM c; SELECT n(); FETCH ALL FROM c; SELECT n(); COMMIT; BEGIN; DECLARE c CURSOR FOR SELECT vi(5); FETCH 2 FROM c; SELECT n(); FETCH ALL FROM c; SELECT n(); COMMIT;
-- not SETOF
SELECT v1(5); SELECT n(); SELECT s1(5); SELECT n(); SELECT vi1(5); SELECT n(); SELECT e1(5); SELECT v1(0); SELECT n(); SELECT v1(5) FROM generate_series(1,3); SELECT n(); SELECT 1 WHERE v1(5) = 1; SELECT n(); SELECT coalesce(v1(5), 1); SELECT n();
CREATE FUNCTION inner_l() RETURNS int LANGUAGE sql AS $$SELECT * FROM vs(5) LIMIT 1$$; SELECT inner_l(); SELECT n(); CREATE FUNCTION inner_s() RETURNS int LANGUAGE sql AS $$SELECT vs(5)$$; SELECT inner_s(); SELECT n(); CREATE FUNCTION chain(n int) RETURNS SETOF int LANGUAGE sql AS $$SELECT * FROM vs(n)$$; SELECT * FROM chain(5) LIMIT 1; SELECT n(); SELECT chain(5) LIMIT 1; SELECT n();
-- Calls beside one another begin in their order, each when its first row is needed; NULL to a strict one.
CREATE FUNCTION st(k int) RETURNS SETOF int LANGUAGE sql STRICT AS $$SELECT w(g) FROM generate_series(1,k) g$$; SELECT vs(2), ps(2); SELECT i FROM t; SELECT n(); SELECT ps(2), vs(2); SELECT i FROM t; SELECT n(); SELECT st(NULL), 1; SELECT st(NULL), generate_series(1,2); SELECT * FROM st(NULL); SELECT n();
SELECT vs(g) FROM generate_series(0,3) g; SELECT n(); SELECT g, vs(g) FROM generate_series(1,3) g LIMIT 2; SELECT n(); SELECT count(*) FROM (SELECT vs(3) FROM generate_series(1,2)) x; SELECT n(); SELECT x FROM (SELECT vs(3) x) q WHERE x = 2; SELECT n(); SELECT vs(3) ORDER BY 1 DESC LIMIT 1; SELECT n(); SELECT DISTINCT vs(3) % 2 LIMIT 1; SELECT n();
INSERT INTO t SELECT vs(2); SELECT i FROM t; SELECT n(); CREATE TABLE ct AS SELECT vs(2) x, ps(1) y; SELECT * FROM ct; SELECT n();
-- What stands beside a set is computed once more when the set is found at its end, a function of any volatility.
CREATE FUNCTION told(k int) RETURNS int LANGUAGE plpgsql STABLE AS $$BEGIN RAISE NOTICE 'told %', k; RETURN k; END$$; CREATE FUNCTION plain(k int) RETURNS int LANGUAGE sql STABLE AS $$SELECT $1 + 1$$; SELECT told(g), generate_series(1,2) FROM generate_series(1,2) g; SELECT told(g) + 1, vs(1), plain(g) FROM generate_series(1,2) g; SELECT n(); SELECT told(g), generate_series(1,0) FROM generate_series(1,2) g; SELECT told(7), generate_series(1,2);
-- More rows than work_mem holds.
SET work_mem = '64kB'; CREATE FUNCTION many(n int) RETURNS TABLE(a int, b text) LANGUAGE sql AS $$SELECT g, repeat('x', 100) || g FROM generate_series(1,n) g$$; SELECT count(*), sum(a), max(length(b)) FROM many(5000); SELECT * FROM many(5000) OFFSET 4999; SELECT count(*) FROM many(3000) x JOIN many(3000) y USING (a);
-- One that fails as it runs to its end, read by a WITH that is read twice, or twice itself.
CREATE FUNCTION three(int) RETURNS int LANGUAGE plpgsql AS $$BEGIN IF $1 = 3 THEN RAISE EXCEPTION 'three'; END IF; RETURN $1; END$$; CREATE TABLE five AS SELECT g i FROM generate_series(1,5) g; ANALYZE five; CREATE FUNCTION threes() RETURNS SETOF int LANGUAGE sql AS $$SELECT three(i) FROM five$$; TRUNCATE t;
WITH q AS (SELECT DISTINCT 6 / (i - 3) x FROM five) SELECT count(*) FROM q a JOIN q b USING (x); WITH q AS (SELECT 6 / (i - 3) x, count(*) c FROM five GROUP BY 1) SELECT a.x, b.c FROM q a JOIN q b ON a.x = b.x; WITH q AS MATERIALIZED (SELECT * FROM threes() x) SELECT count(*) FROM q a JOIN q b USING (x);
WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five) INSERT INTO t SELECT a.x FROM q a JOIN q b USING (x); SELECT count(*) FROM t; WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five) SELECT * FROM q a LEFT JOIN q b USING (x); WITH q AS MATERIALIZED (SELECT three(i) x FROM five) SELECT (SELECT count(*) FROM q), (SELECT max(x) FROM q);
WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five) SELECT count(*) FROM (SELECT 1 x WHERE false) a JOIN q b USING (x); WITH q AS (INSERT INTO t SELECT three(i) FROM five RETURNING i) SELECT count(*) FROM q a JOIN q b USING (i); SELECT count(*) FROM t; WITH RECURSIVE q AS (SELECT 1 x UNION ALL SELECT three(x + 1) FROM q WHERE x < 5) SELECT count(*) FROM q a JOIN q b USING (x);
SELECT count(*) FROM threes() a JOIN threes() b ON a = b; SELECT count(*) FROM five a JOIN threes() b ON a.i = b; SELECT count(*) FROM threes() a JOIN five b ON a = b.i;
-- What the body of one that isn't inlined returns is computed, read or not: it can fail, and nothing is written then.
CREATE TABLE four AS SELECT g i FROM generate_series(1,4) g; ANALYZE four; CREATE TABLE o62 (x int);
CREATE FUNCTION sixth(b int) RETURNS SETOF int LANGUAGE sql VOLATILE AS $$SELECT 6 / (g - b) FROM generate_series(1,4) g$$; CREATE FUNCTION sixth_d(b int) RETURNS SETOF int LANGUAGE sql STABLE SECURITY DEFINER AS $$SELECT 6 / (g - b) FROM generate_series(1,4) g$$;
CREATE FUNCTION sixth_s(b int) RETURNS SETOF int LANGUAGE sql STABLE AS $$SELECT 6 / (g - b) FROM generate_series(1,4) g$$; CREATE FUNCTION two(b int, OUT p int, OUT q int) RETURNS SETOF record LANGUAGE sql AS $$SELECT g, 6 / (g - b) FROM generate_series(1,4) g$$;
INSERT INTO o62 SELECT i FROM four, LATERAL sixth(i) WHERE i < 3; CREATE TABLE n62 AS SELECT i FROM four, LATERAL sixth(i) WHERE i < 3; UPDATE four SET i = i FROM sixth(2); DELETE FROM four USING sixth_d(2);
SELECT count(*) FROM sixth(2); SELECT count(*) FROM four, LATERAL sixth(i); SELECT i, (SELECT count(*) FROM sixth(i)) FROM four; SELECT i FROM four WHERE EXISTS (SELECT FROM sixth_d(i)); SELECT count(*) FROM sixth_d(2); SELECT p FROM two(2); SELECT count(*) FROM (SELECT p FROM two(9) LIMIT 1) x;
SELECT count(*) FROM o62; SELECT count(*) FROM four; SELECT to_regclass('n62');
-- It is planned when it is called: a constant in it that fails is no error of a statement that never calls it, and is one, rows or not, where it is called.
CREATE FUNCTION same(l int, k int) RETURNS int LANGUAGE plpgsql AS $$BEGIN RETURN k; END$$; CREATE FUNCTION tens(p int) RETURNS TABLE (a int, b int) LANGUAGE sql VOLATILE AS $$SELECT same(1, i), 1 / (p - 2) FROM four$$; CREATE FUNCTION zero() RETURNS TABLE (a int, b int) LANGUAGE sql VOLATILE AS $$SELECT i, 1 / 0 FROM four WHERE i > 90$$;
EXPLAIN (COSTS OFF) SELECT a FROM tens(2); EXPLAIN (COSTS OFF) SELECT b FROM zero(); SELECT CASE WHEN i > 90 THEN (SELECT max(a) FROM tens(2)) END FROM four; SELECT CASE WHEN i > 90 THEN (SELECT max(b) FROM tens(2)) END FROM four; SELECT CASE WHEN i > 90 THEN (SELECT max(b) FROM zero()) END FROM four;
SELECT a FROM tens(2); SELECT count(*) FROM tens(2); SELECT a FROM zero(); SELECT count(*) FROM zero(); SELECT count(*) FROM tens(3); SELECT count(*) FROM four, zero() WHERE i > 90; SELECT (SELECT count(*) FROM zero()) FROM four WHERE i < 3;
-- So is a call in it that fails over constants: the function fails where it is called, once, before it writes.
CREATE FUNCTION im(k int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$BEGIN RAISE NOTICE 'im %', k; RETURN 6 / (k - 2); END$$; CREATE FUNCTION il(k int) RETURNS int IMMUTABLE LANGUAGE sql AS $$SELECT 6 / (k - 2)$$;
CREATE FUNCTION arm() RETURNS SETOF int LANGUAGE sql VOLATILE AS $$SELECT CASE WHEN i > 90 THEN im(2) ELSE i END FROM four$$; CREATE FUNCTION arm_w() RETURNS SETOF int LANGUAGE sql VOLATILE AS $$INSERT INTO o62 SELECT CASE WHEN i > 90 THEN im(2) ELSE i END FROM four RETURNING x$$; CREATE FUNCTION arm_a(p int) RETURNS SETOF int LANGUAGE sql VOLATILE AS $$SELECT CASE WHEN i > 90 THEN im(p) ELSE i END FROM four$$; CREATE FUNCTION arm_l() RETURNS SETOF int LANGUAGE sql VOLATILE AS $$SELECT i FROM four WHERE i > 90 AND il(2) > 0 LIMIT 0$$; CREATE FUNCTION arm_o() RETURNS SETOF int LANGUAGE sql STABLE SECURITY DEFINER AS $$SELECT i FROM four WHERE i > 0 OR im(2) > 0$$;
TRUNCATE o62; SELECT * FROM arm(); SELECT * FROM arm_w(); SELECT * FROM arm_a(2); SELECT * FROM arm_l(); SELECT count(*) FROM arm_o(); INSERT INTO o62 SELECT * FROM arm(); CREATE TABLE n62 AS SELECT * FROM arm(); SELECT count(*) FROM o62; SELECT count(*) FROM arm_a(3);
-- One a join never reads isn't called; GREATEST and an array of constants decide a COALESCE before what fails after them.
CREATE FUNCTION big() RETURNS SETOF int LANGUAGE sql VOLATILE AS $$SELECT coalesce(greatest(2, 0), 1 / 0) + coalesce((ARRAY[7, 8])[1], 1 / 0) FROM four$$; CREATE FUNCTION zero_a(p int) RETURNS SETOF int LANGUAGE sql VOLATILE AS $$SELECT 1 / (p - 2) FROM four$$; CREATE TABLE no62 (i int); ANALYZE no62; SET enable_mergejoin = off; SET enable_nestloop = off;
SELECT DISTINCT * FROM big(); SELECT count(*) FROM no62 LEFT JOIN zero() z ON z.a = i; SELECT count(*) FROM no62 LEFT JOIN zero_a(2) z ON z = i; SELECT count(*) FROM four LEFT JOIN zero_a(2) z ON z = i; SELECT * FROM zero() LIMIT 0; SELECT * FROM zero_a(2) LIMIT 0; RESET enable_mergejoin; RESET enable_nestloop;
-- An inlined one is part of the statement: a column nothing reads isn't computed.
SELECT count(*) FROM sixth_s(2); INSERT INTO o62 SELECT i FROM four, LATERAL sixth_s(i) WHERE i < 3; SELECT count(*) FROM o62; SELECT i, (SELECT count(*) FROM sixth_s(i)) FROM four; SELECT * FROM sixth_s(2);
SET client_min_messages = error; DROP SCHEMA a365_sf CASCADE;
