-- A merged function that ignores the column it is given, one with a collation of its own, and gives a constant: that folds on, and
-- compares under the call's collation.
CREATE DATABASE locale_igc TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C';
\c locale_igc
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE t (k int, n text, c text COLLATE "C", i text COLLATE ci);
INSERT INTO t VALUES (1, 'a', 'a', 'a'), (2, 'B', 'B', 'B'), (3, NULL, NULL, NULL);
CREATE FUNCTION nu(text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT NULL::text';
CREATE FUNCTION one(text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT ''a''';
CREATE FUNCTION fs(text) RETURNS text LANGUAGE sql IMMUTABLE STRICT AS 'SELECT $1 || ''x''';
CREATE FUNCTION fp(text) RETURNS text LANGUAGE plpgsql IMMUTABLE STRICT AS 'BEGIN RETURN $1; END';
-- (A FULL JOIN takes any condition that is a constant.)
SELECT count(*), count(s.k) FROM t FULL JOIN t s ON fs(nu(t.c)) < s.n;
SELECT count(*), count(s.k) FROM t FULL JOIN t s ON fp(nu(t.i)) = 'a';
SELECT count(*), count(s.k) FROM t FULL JOIN t s ON coalesce(nu(t.i), 'a') = 'A';
SELECT count(*), count(s.k) FROM t FULL JOIN t s ON upper(one(t.i)) = 'a';
SELECT count(*), count(s.k) FROM t FULL JOIN t s ON one(t.c) IS NULL;
SELECT count(*), count(s.k) FROM t FULL JOIN t s ON nullif(nu(t.c), 'b')::varchar(3) IN ('a', 'b');
SELECT count(*), count(s.k) FROM t FULL JOIN t s ON one(t.c) COLLATE ci = 'A';
SELECT upper(one(i)) = 'a', one(i) || 'b' = 'AB', one(c) || 'b' < 'B', one(n) || 'b' < 'B', coalesce(nu(c), 'a') < 'B', fs(one(i)) IN ('b', 'AX') FROM t WHERE k = 1;
EXPLAIN (COSTS OFF) SELECT k FROM t WHERE fs(nu(c)) < n;
