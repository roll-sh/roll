-- A merged SQL function that gives back one of its arguments, a column or a NULL: nothing is compared, so no collation is missing.
CREATE DATABASE locale_mgb TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C';
\c locale_mgb
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE t(k int, n text, c text COLLATE "C", u text COLLATE "en-US-x-icu", i text COLLATE ci, m name);
INSERT INTO t SELECT g, x, x, x, x, x FROM unnest(ARRAY['b', 'A', 'a', 'B', '_', NULL, 'e']) WITH ORDINALITY z(x, g);
CREATE FUNCTION one(a text, b text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT $1';
CREATE FUNCTION sec(a text, b text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT $2';
CREATE FUNCTION two(a text, b text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT coalesce($1, $2)';
CREATE FUNCTION low(a text, b text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT lower($1)';
SELECT count(*), sum(k) FROM t WHERE c = one(c, u);
SELECT count(*), sum(k) FROM t WHERE sec(i, u) = u;
SELECT count(*), sum(k) FROM t WHERE u = sec(m, u);
SELECT count(*), sum(k) FROM t WHERE c = one(c, u) AND k > 2;
SELECT count(*), sum(k) FROM t WHERE c IN (one(NULL, u), 'a', 'q');
SELECT count(*), sum(k) FROM t WHERE u IN (sec(c, NULL), 'a', 'q');
SELECT count(*), sum(k) FROM t WHERE c IN (low(NULL, u), 'a');
SELECT count(*), sum(k) FROM t WHERE i IN (low(NULL, u), 'a', 'q');
SELECT count(*), sum(k) FROM t WHERE c NOT IN (low(NULL, u), 'a', 'q') OR k = 2;
SELECT count(*), sum(k) FROM t WHERE c NOT IN (one(NULL, u), 'a', 'q');
SELECT count(*), sum(k) FROM t WHERE c < one(NULL, u) OR k = 1;
SELECT count(*) FROM t FULL JOIN t z ON sec(t.c, NULL) = z.n;
SELECT count(*), sum(k) FROM t WHERE c = one(NULL COLLATE "C", u COLLATE "en-US-x-icu");
SELECT count(*), sum(k) FROM t WHERE c = one(u, c);
SELECT count(*), sum(k) FROM t WHERE c = two(c, u);
SELECT count(*), sum(k) FROM t WHERE c < one(c, u);
SELECT count(*), sum(k) FROM t WHERE c IN (one('a', u), 'q');
SELECT k, c = one(c, u) FROM t ORDER BY k;
-- a NULL written with a collation keeps it: what is made of it derives that
SELECT count(*), min(z), max(z) FROM (SELECT upper(NULL COLLATE ci) z UNION ALL SELECT n FROM t) s;
SELECT array_agg(z) FROM (SELECT coalesce(u, upper(NULL COLLATE "en-US-x-icu"), m::text) z FROM t UNION SELECT c FROM t ORDER BY 1) s;
SELECT count(*), sum(k) FROM t WHERE i = ANY (ARRAY['B' || (NULL COLLATE "C"), coalesce(sec(NULL, u), u)]);
-- a value of an IN list that reads a column as it is written is compared by itself: its call's collation isn't the other values'
CREATE FUNCTION pl(a text, b text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN coalesce($1, $2); END';
SELECT count(*), sum(k) FROM t WHERE n IN (one(NULL, i), 'zz', 'E');
SELECT count(*), sum(k) FROM t WHERE n IN (sec(i, NULL), 'E', 'q');
SELECT count(*), sum(k) FROM t WHERE n NOT IN (one(NULL, i), 'E', 'q') OR k = 6;
SELECT count(*), sum(k) FROM t WHERE n IN (one('E', i), 'E', 'q');
SELECT count(*), sum(k) FROM t WHERE n IN ('E', one('zz', i), 'q');
SELECT count(*), sum(k) FROM t WHERE n IN (pl(one(NULL, i), NULL), 'E', 'q');
SELECT count(*), sum(k) FROM t WHERE n IN (lower(one(NULL, i)), 'E', 'q');
SELECT count(*), sum(k) FROM t WHERE n IN ('E', 'q', NULL::text COLLATE ci);
SELECT count(*), sum(k) FROM t WHERE n IN (pl(NULL COLLATE ci, NULL), 'E');
SELECT count(*), sum(k) FROM t WHERE n = ANY (ARRAY[one(NULL, i), 'E']);
SELECT count(*), sum(k) FROM t WHERE EXISTS (SELECT 1 FROM t z WHERE z.n IN (one(NULL, t.i), 'E', 'q'));
SELECT count(*), sum(k) FROM t WHERE n IN (coalesce(NULL, CASE WHEN n IN (i, 'x', 'y') THEN 'E' END), 'E', 'q');
-- a merged call in a sub-select's list: the left operand's collation decides, where 18.6 has something to go by
SELECT count(*), sum(k) FROM t WHERE n IN (SELECT two(s.u, s.c) FROM t s);
SELECT count(*), sum(k) FROM t WHERE c IN (SELECT two(s.u, s.c) FROM t s);
SELECT count(*), sum(k) FROM t WHERE i IN (SELECT two(s.u, s.c) FROM t s);
SELECT count(*), sum(k) FROM t WHERE 'a' IN (SELECT two(s.u, s.i) FROM t s);
SELECT count(*), sum(k) FROM t WHERE n NOT IN (SELECT two(s.u, s.c) FROM t s WHERE k < 3);
SELECT count(*), sum(k) FROM t WHERE n IN (SELECT one(s.u, s.c) FROM t s);
SELECT count(*), sum(k) FROM t WHERE (k, n) IN (SELECT s.k, two(s.u, s.c) FROM t s);
SELECT count(*), sum(k) FROM t WHERE n IN (SELECT two(s.u, s.c) FROM t s WHERE s.k = t.k);
SELECT count(*), sum(k) FROM t WHERE n >= ALL (SELECT two(s.u, s.c) FROM t s WHERE s.k < 4);
SELECT count(*), sum(k) FROM t WHERE n IN (SELECT z FROM (SELECT two(s.u, s.c) z FROM t s) q);
SELECT count(*), sum(k) FROM t WHERE n NOT IN (SELECT pl(s.u, s.c) FROM t s WHERE k < 3);
SELECT count(*), sum(k) FROM t WHERE n NOT IN (SELECT coalesce(s.u, s.c) FROM t s WHERE k < 3);
SELECT count(*), sum(k) FROM t WHERE n >= ALL (SELECT pl(s.u, s.c) FROM t s WHERE s.k < 4);
-- a column that a sub-select in the value reads is this query's as well: that value is compared by itself
SELECT count(*), sum(k) FROM t WHERE i NOT IN ((SELECT t.c), NULL, 'B');
SELECT count(*), sum(k) FROM t WHERE i NOT IN (NULL, 'B', (SELECT s.c FROM t s WHERE s.k = t.k));
SELECT k FROM t WHERE i IN ((SELECT t.c), 'E') ORDER BY k;
SELECT k FROM t WHERE n IN ((SELECT s.i FROM t s WHERE s.k = t.k), 'E', c) ORDER BY k;
EXPLAIN (COSTS OFF) SELECT k FROM t WHERE n NOT IN ((SELECT t.c), 'b');
