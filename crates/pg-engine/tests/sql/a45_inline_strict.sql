-- Found by the differential tester (tests/difftest.rs). A strict SQL function whose body has
-- non-strict constructs (CASE, COALESCE, IS NULL, ...) isn't inlined (inline_function), so an
-- error its body would fold to doesn't happen; and planning a level inside a lifted join
-- group no longer panics (RefCell already borrowed).
CREATE TABLE ti (a int);
INSERT INTO ti VALUES (1), (NULL);
CREATE FUNCTION fs1(p int) RETURNS int LANGUAGE sql STABLE STRICT AS 'SELECT CASE WHEN p > 0 THEN 1 ELSE 0 END';
CREATE FUNCTION fs2(p int) RETURNS int LANGUAGE sql IMMUTABLE STRICT AS 'SELECT COALESCE(p, 5)';
CREATE FUNCTION fs3(p int) RETURNS int LANGUAGE sql IMMUTABLE STRICT AS 'SELECT p + 1';
CREATE FUNCTION fs4(p int) RETURNS bool LANGUAGE sql IMMUTABLE STRICT AS 'SELECT p IS NULL';
CREATE FUNCTION fs5(p int) RETURNS int LANGUAGE sql STABLE STRICT AS $$ SELECT CASE WHEN p > 100 THEN ('2.50')::int ELSE 1 END $$;
EXPLAIN (VERBOSE, COSTS OFF) SELECT fs1(a), fs2(a), fs3(a), fs4(a) FROM ti;
SELECT fs1(a), fs2(a), fs3(a), fs4(a) FROM ti;
SELECT fs5(a) FROM ti;
SELECT 1 FROM ti WHERE a > 5 AND fs5(1) = 1;
CREATE TABLE t0 (a int2, b text[], c timestamp, d text COLLATE "und-x-icu", e float8);
CREATE TABLE t1 (a text, e timestamptz);
CREATE VIEW v0 AS (SELECT t1.b = '{A,a}' AS c0 FROM t0 t1 ORDER BY 1 NULLS LAST) EXCEPT (SELECT true AS c0 FROM t1 t2 ORDER BY 1 NULLS LAST);
SELECT 1 AS c0 FROM (SELECT 1 AS c0 FROM (t1 t2 FULL JOIN t0 t3 ON t2.a = t3.d) WHERE isfinite(t3.c) ORDER BY 1) s1 CROSS JOIN (SELECT 1 AS c0 FROM (v0 t5 LEFT JOIN t1 t6 ON NULL)) s4;
DROP VIEW v0;
DROP FUNCTION fs1(int), fs2(int), fs3(int), fs4(int), fs5(int);
-- Nor is one whose body calls a function declared more volatile than itself, whatever that one's own body does.
CREATE FUNCTION fv1() RETURNS text LANGUAGE sql STABLE AS 'SELECT 1::text';
CREATE FUNCTION fv2() RETURNS text LANGUAGE sql VOLATILE AS 'SELECT 2::text';
CREATE FUNCTION fv3(p int) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT p::text || fv1()';
CREATE FUNCTION fv4(p int) RETURNS text LANGUAGE sql STABLE AS 'SELECT p::text || fv2()';
CREATE FUNCTION fv5(p int) RETURNS text LANGUAGE sql STABLE AS 'SELECT p::text || fv1()';
CREATE FUNCTION fv6(p int) RETURNS text LANGUAGE sql VOLATILE AS 'SELECT p::text || fv2()';
EXPLAIN (VERBOSE, COSTS OFF) SELECT fv3(a), fv4(a), fv5(a), fv6(a) FROM ti;
EXPLAIN (VERBOSE, COSTS OFF) UPDATE ti SET a = 2 RETURNING fv3(a), fv4(a), fv5(a), fv6(a);
EXPLAIN (VERBOSE, COSTS OFF) SELECT 1 FROM ti WHERE fv3(a) = '11' AND fv4(a) = '12' AND fv5(a) = '11';
SELECT fv3(a), fv4(a), fv5(a), fv6(a) FROM ti;
DROP FUNCTION fv1(), fv2(), fv3(int), fv4(int), fv5(int), fv6(int);
