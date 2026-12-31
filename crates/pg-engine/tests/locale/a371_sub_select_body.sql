-- A COALESCE whose NULLs go stays of its type, and a sort by a sub-select over a merged body goes by the body's collation.
CREATE DATABASE locale_ssb TEMPLATE template0 LOCALE 'C';
\c locale_ssb
CREATE DOMAIN dc AS text COLLATE "C" CHECK (value <> 'no');
CREATE DOMAIN di AS int CHECK (value > 0);
CREATE TABLE t(k int, c text COLLATE "C", u text COLLATE "en-US-x-icu", n text, d di, v dc);
INSERT INTO t SELECT g, x, x, x, g, x FROM unnest(ARRAY['b', 'A', 'a', 'B', '_']) WITH ORDINALITY z(x, g);
CREATE FUNCTION s2(a text, b text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT $2';
SELECT pg_typeof(coalesce(NULL, d)), pg_typeof(coalesce(d, NULL)), pg_typeof(coalesce(d)), pg_typeof(coalesce(NULL, v)), pg_typeof(coalesce(NULL, v COLLATE "C")), pg_typeof(coalesce(v COLLATE "C")), pg_typeof(coalesce(NULL::di, d)), pg_typeof(coalesce(d, 1)), pg_typeof(coalesce(NULL, ARRAY[d])), pg_typeof(coalesce(NULL, 1::di)), pg_typeof(coalesce('a', v)) FROM t LIMIT 1;
CREATE TABLE z2 AS SELECT coalesce(NULL, v COLLATE "C") a, coalesce(NULL, d) b, coalesce(d) c FROM t;
INSERT INTO z2 VALUES ('no', -1, 1);
INSERT INTO z2 VALUES ('no', -1, -1);
SELECT k FROM t ORDER BY (SELECT s2(c, u));
SELECT k FROM t ORDER BY (SELECT s2(u, c));
SELECT k FROM t ORDER BY (SELECT x FROM (SELECT s2(c, u) x) s);
SELECT k, rank() OVER (ORDER BY (SELECT s2(c, u))) FROM t ORDER BY k;
SELECT DISTINCT (SELECT s2(c, u)) z FROM t ORDER BY 1;
SELECT k FROM t ORDER BY s2(n, (SELECT s2(c, u)));
SELECT k FROM t ORDER BY (SELECT c || u);
CREATE FUNCTION d2(text, text DEFAULT ('b' COLLATE "C")) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT $2::text';
CREATE FUNCTION d3(text, text DEFAULT ('b' COLLATE "C")) RETURNS text LANGUAGE sql STABLE BEGIN ATOMIC SELECT $2; END;
SELECT count(*) FILTER (WHERE d2(n) = d2('B')) a, count(*) FILTER (WHERE d3(n) = d3('B')) b, count(*) FILTER (WHERE d2(u) < d2(u, 'c')) c, count(*) FILTER (WHERE d2(n)::dc = d2(n)) d FROM t;
SELECT pg_collation_for(d2(n)), pg_collation_for(d2(u)), pg_collation_for(d3(c)), pg_collation_for(d2(u)::dc) FROM t LIMIT 1;
SELECT k FROM t ORDER BY d2(u), k;
