-- A condition over an EXCEPT is checked above it: equal rows can differ in what it reads, and one arm may fail on it.
CREATE TABLE l (n numeric, k int, t text);
INSERT INTO l VALUES (1.0, 1, 'a'), (2.0, 2, 'b'), (3, 3, 'c'), (3, 3, 'c');
CREATE TABLE r (n numeric, k int, t text);
INSERT INTO r VALUES (1.00, 1, 'a'), (2.0, 2, 'b');
ANALYZE l, r;
SELECT * FROM (SELECT n FROM l EXCEPT SELECT n FROM r) s WHERE n::text = '1.0';
SELECT * FROM (SELECT n FROM l EXCEPT ALL SELECT n FROM r) s WHERE scale(n) = 1;
SELECT * FROM (SELECT n FROM l EXCEPT ALL SELECT n FROM r) s WHERE n > 1;
SELECT * FROM (SELECT n FROM l INTERSECT SELECT n FROM r) s WHERE n::text = '1.0';
SELECT * FROM (SELECT n FROM r UNION ALL (SELECT n FROM l EXCEPT SELECT n FROM r)) s WHERE n::text = '1.0';
SELECT * FROM (SELECT n FROM r UNION ALL SELECT n FROM (SELECT n FROM l EXCEPT SELECT n FROM r) x) s WHERE n::text = '1.0';
SELECT * FROM (SELECT k FROM l EXCEPT SELECT k FROM r) s WHERE 1 / (k - 1) >= 0;
CREATE VIEW v AS SELECT n, k FROM l EXCEPT SELECT n, k FROM r;
SELECT * FROM v WHERE n::text = '1.0';
PREPARE p(text) AS SELECT * FROM v WHERE n::text = $1;
EXECUTE p('1.0');
EXPLAIN (COSTS OFF) SELECT * FROM v WHERE k = 1;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT k FROM l INTERSECT SELECT k FROM r) s WHERE k = 1;
-- An INTERSECT's second arm isn't read when the first has no row: its two collations meet in no comparison
CREATE TABLE tc (id int, v text COLLATE "C");
INSERT INTO tc VALUES (1, 'x');
CREATE TABLE tp (id int, v text COLLATE "POSIX");
INSERT INTO tp VALUES (1, 'x'), (2, 'y');
ANALYZE tc, tp;
SELECT id FROM tp WHERE v = (SELECT min(v) FROM tc WHERE tc.id = tp.id);
SELECT k FROM (SELECT k, t FROM l EXCEPT SELECT k, t FROM r) s WHERE t = 'a' INTERSECT ALL SELECT id FROM tp WHERE v = (SELECT min(v) FROM tc WHERE tc.id = tp.id);
-- The other rules of subquery_is_pushdown_safe, over values that are equal and not the same (1.0 and 1.00, 'a ' and 'a', -0 and 0, 24 hours): what comes out, and where the condition is checked
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE x (id int, n numeric, k int, c char(4), t text COLLATE ci, f float8, i interval);
INSERT INTO x VALUES (1, 1.0, 1, 'a', 'Aa', 0, '1 day'), (2, 1.00, 1, 'a', 'aA', '-0', '24 hours'), (3, 2, 2, 'b', 'b', 2, '2 days'), (4, 2.0, 2, 'b', 'B', 2, '48 hours'), (5, 3, 3, 'c', 'c', 3, '3 days');
CREATE TABLE y (id int, n numeric, k int, c char(4), t text COLLATE ci, f float8, i interval);
INSERT INTO y VALUES (1, 1.00, 1, 'a', 'AA', '-0', '24 hours'), (2, 2.00, 2, 'b', 'b', 2, '2 days');
CREATE SEQUENCE sq;
ANALYZE x, y;
CREATE FUNCTION pushed(what text, sub text, cond text) RETURNS TABLE (of text, plan text, result text) LANGUAGE plpgsql AS $$DECLARE l text; BEGIN
  of := what; plan := 'in the arms or the level';
  FOR l IN EXECUTE format('EXPLAIN (COSTS OFF) SELECT * FROM (%s) s WHERE %s', sub, cond) LOOP
    IF l ~ '^Subquery Scan on ' THEN plan := 'above'; END IF;
  END LOOP;
  EXECUTE format('SELECT string_agg(s::text, '' '' ORDER BY s::text) FROM (%s) s WHERE %s', sub, cond) INTO result;
  RETURN NEXT; END$$;
SELECT p.* FROM (VALUES
  ('EXCEPT n', 'SELECT n FROM x EXCEPT SELECT n FROM y', 'n::text = ''1.0'''),
  ('EXCEPT f', 'SELECT f FROM x EXCEPT SELECT f FROM y', 'f::text = ''0'''),
  ('EXCEPT t', 'SELECT t FROM x EXCEPT SELECT t FROM y', 't = ''Aa'' COLLATE "C"'),
  ('EXCEPT i', 'SELECT i FROM x EXCEPT SELECT i FROM y', 'i::text = ''1 day'''),
  ('EXCEPT c', 'SELECT c FROM x EXCEPT SELECT c FROM y', 'c = ''a'''),
  ('EXCEPT ALL n', 'SELECT n FROM x EXCEPT ALL SELECT n FROM y', 'n::text = ''1.0'''),
  ('EXCEPT ALL f', 'SELECT f FROM x EXCEPT ALL SELECT f FROM y', 'f::text = ''0'''),
  ('EXCEPT ALL t', 'SELECT t FROM x EXCEPT ALL SELECT t FROM y', 't = ''Aa'' COLLATE "C"'),
  ('EXCEPT ALL i', 'SELECT i FROM x EXCEPT ALL SELECT i FROM y', 'i::text = ''1 day'''),
  ('EXCEPT ALL c', 'SELECT c FROM x EXCEPT ALL SELECT c FROM y', 'c = ''a'''),
  ('INTERSECT, an integer arm', 'SELECT k x FROM x INTERSECT SELECT n FROM y', 'x::text = ''1'''),
  ('INTERSECT, a constant arm of another type', 'SELECT n x FROM x INTERSECT SELECT 1', 'x::text = ''1'''),
  ('EXCEPT, an integer arm', 'SELECT k x FROM x EXCEPT SELECT n FROM y', 'x::text = ''1'''),
  ('EXCEPT, a constant arm of another type', 'SELECT n x FROM x EXCEPT SELECT 1', 'x::text = ''1'''),
  ('UNION, an integer arm', 'SELECT k x FROM x UNION SELECT n FROM y', 'x::text = ''1'''),
  ('UNION, a constant arm of another type', 'SELECT n x FROM x UNION SELECT 1', 'x::text = ''1'''),
  ('UNION, varchar and text', 'SELECT c::varchar x FROM x UNION SELECT t FROM y', 'x LIKE ''b%'''),
  ('LIMIT', 'SELECT n, k FROM x ORDER BY id LIMIT 1', 'k = 1'),
  ('LIMIT, in an INTERSECT', '(SELECT n, k FROM x ORDER BY id LIMIT 1) INTERSECT SELECT n, k FROM y', 'k = 1'),
  ('LIMIT, in a UNION', '(SELECT n, k FROM x ORDER BY id LIMIT 1) UNION SELECT n, k FROM y', 'k = 1'),
  ('DISTINCT ON, another column', 'SELECT DISTINCT ON (k) n, k FROM x ORDER BY k, id', 'scale(n) = 1'),
  ('DISTINCT ON, another column, in an INTERSECT', '(SELECT DISTINCT ON (k) n, k FROM x ORDER BY k, id) INTERSECT SELECT n, k FROM y', 'scale(n) = 1'),
  ('DISTINCT ON, another column, in a UNION', '(SELECT DISTINCT ON (k) n, k FROM x ORDER BY k, id) UNION SELECT n, k FROM y', 'scale(n) = 1'),
  ('DISTINCT ON, its column', 'SELECT DISTINCT ON (k) n, k FROM x ORDER BY k, id', 'k = 1'),
  ('DISTINCT ON, its column, in an INTERSECT', '(SELECT DISTINCT ON (k) n, k FROM x ORDER BY k, id) INTERSECT SELECT n, k FROM y', 'k = 1'),
  ('DISTINCT ON, its column, in a UNION', '(SELECT DISTINCT ON (k) n, k FROM x ORDER BY k, id) UNION SELECT n, k FROM y', 'k = 1'),
  ('a window, another column', 'SELECT (count(*) OVER (PARTITION BY k))::numeric n, k FROM x', 'n = 2'),
  ('a window, another column, in an INTERSECT', '(SELECT (count(*) OVER (PARTITION BY k))::numeric n, k FROM x) INTERSECT SELECT n, k FROM y', 'n = 2'),
  ('a window, another column, in a UNION', '(SELECT (count(*) OVER (PARTITION BY k))::numeric n, k FROM x) UNION SELECT n, k FROM y', 'n = 2'),
  ('a window, its partition', 'SELECT max(n) OVER (PARTITION BY k) n, k FROM x', 'k = 1'),
  ('a set-returning function', 'SELECT generate_series(1.0, k) n, k FROM x', 'n::text = ''1.0'''),
  ('a set-returning function, in a UNION', '(SELECT generate_series(1.0, k) n, k FROM x) UNION SELECT n, k FROM y', 'n::text = ''1.0'''),
  ('a volatile output', 'SELECT nextval(''sq'') * 0 + n n, k FROM x', 'n = 1'),
  ('a volatile output, in an INTERSECT', '(SELECT nextval(''sq'') * 0 + n n, k FROM x) INTERSECT SELECT n, k FROM y', 'n = 1'),
  ('a volatile output, in a UNION', '(SELECT nextval(''sq'') * 0 + n n, k FROM x) UNION SELECT n, k FROM y', 'n = 1'),
  ('grouping sets', 'SELECT max(n) n, k FROM x GROUP BY ROLLUP (k)', 'k IS NULL'),
  ('grouping sets, in an INTERSECT', '(SELECT max(n) n, k FROM x GROUP BY ROLLUP (k)) INTERSECT SELECT n, k FROM y', 'k IS NULL'),
  ('grouping sets, in a UNION', '(SELECT max(n) n, k FROM x GROUP BY ROLLUP (k)) UNION SELECT n, k FROM y', 'k IS NULL'),
  ('a type of another arm, beside an INTERSECT', '(SELECT k::numeric x FROM x INTERSECT SELECT n FROM y) UNION ALL SELECT k FROM y', 'x::text = ''1'''),
  ('two clauses, one that can go', 'SELECT (count(*) OVER (PARTITION BY k))::int m, k FROM x UNION SELECT id, k FROM y', 'm > 1 AND k = 2'),
  ('a UNION ALL, one arm grouped', 'SELECT n, max(k) k FROM x GROUP BY n UNION ALL SELECT n, (count(*) OVER (PARTITION BY k))::int FROM y', 'scale(n) = 1'),
  ('a UNION ALL, one arm with a LIMIT', '(SELECT n, k FROM x ORDER BY id LIMIT 1) UNION ALL SELECT DISTINCT n, k FROM y', 'k = 1 AND n::text LIKE ''1%'''),
  ('a UNION ALL, a window by the column', 'SELECT n, (count(*) OVER (PARTITION BY n))::int k FROM x UNION ALL SELECT n, k FROM y', 'scale(n) = 1'),
  ('an arm over an EXCEPT of its own', 'SELECT n v FROM x INTERSECT SELECT s.v FROM (SELECT n v FROM y EXCEPT SELECT 7.0) s', 'scale(s.v) = 1'),
  ('an arm over a UNION ALL of its own', 'SELECT n v FROM x EXCEPT ALL SELECT 9 UNION SELECT s.v FROM (SELECT n v FROM y UNION ALL SELECT max(n) FROM x) s', 'scale(s.v) = 1'),
  ('an arm over a UNION ALL of its own, in an INTERSECT', 'SELECT n v FROM x INTERSECT SELECT s.v FROM (SELECT n v FROM y UNION ALL SELECT max(n) FROM x) s', 'scale(s.v) = 1'),
  ('two clauses over two types', '(SELECT k::numeric v, k z FROM x) INTERSECT ((SELECT k, k FROM y) INTERSECT ALL (SELECT k, k FROM x))', 'scale(s.v) = 0 AND s.z > 1'),
  ('DISTINCT, a volatile condition', 'SELECT DISTINCT k FROM x', 'random() >= 0 AND k = 1'),
  ('DISTINCT', 'SELECT DISTINCT n FROM x', 'n = 2')
) v(w, s, c), LATERAL pushed(w, s, c) p;
-- What an arm's type is and whose set operation it holds: a length is no other type, a view's or a FROM sub-select's operation is the arm's own; an index gets its key
CREATE TABLE c2 (id int, c char(2), v varchar(2), n numeric(6,1), t timestamp(0));
INSERT INTO c2 VALUES (1, 'a', 'a', 1, '2026-01-01');
CREATE TABLE c3 (id int, c char(3), v varchar(3), n numeric(6,2), t timestamp(3));
INSERT INTO c3 VALUES (1, 'a', 'a', 1, '2026-01-01'), (2, 'c', 'c', 2, '2026-01-02');
CREATE TABLE c3b AS SELECT * FROM c3;
CREATE VIEW vu AS SELECT id, c, v, n::numeric(6,1) n FROM c3 UNION ALL SELECT id, c, v, n::numeric(6,1) FROM c3b;
CREATE VIEW vn AS SELECT id, c, v, n FROM c3 UNION SELECT id, c, v, n FROM c3b;
CREATE INDEX c3_c ON c3 (c);
CREATE INDEX c3b_c ON c3b (c);
ANALYZE c2, c3, c3b;
SELECT p.* FROM (VALUES
  ('char(2) and a nested char(3)', 'SELECT c FROM c2 UNION (SELECT c FROM c3 INTERSECT SELECT c FROM c3b)', 'octet_length(c) > 2'),
  ('the nested one first', '(SELECT c FROM c3 INTERSECT SELECT c FROM c3b) UNION SELECT c FROM c2', 'octet_length(c) > 2'),
  ('varchar', 'SELECT v FROM c2 UNION (SELECT v FROM c3 INTERSECT SELECT v FROM c3b)', 'length(v) = 1'),
  ('numeric', 'SELECT n FROM c2 UNION (SELECT n FROM c3 INTERSECT SELECT n FROM c3b)', 'scale(n) > 1'),
  ('timestamp', 'SELECT t FROM c2 INTERSECT (SELECT t FROM c3 UNION ALL SELECT t FROM c3b)', 'extract(day FROM t) = 1'),
  ('a view of a UNION ALL, by column', 'SELECT n FROM vu UNION SELECT n FROM c2', 'n::text = ''1.00'''),
  ('the same in an INTERSECT', 'SELECT n FROM vu INTERSECT SELECT n FROM c2', 'n::text = ''1.00'''),
  ('its columns the other way round', 'SELECT n, id FROM vu UNION SELECT n, id FROM c2', 'id = 1'),
  ('a view of a UNION', 'SELECT n FROM vn UNION SELECT n FROM c2', 'scale(n) > 1'),
  ('a cast nobody reads in an arm''s own UNION ALL', 'SELECT s.id FROM (SELECT 1::bigint src, id FROM c3 UNION ALL SELECT 2, id FROM c3b) s UNION SELECT id FROM c2', 'id = 1'),
  ('a constant beside a window, in an INTERSECT', 'SELECT i, k FROM x WHERE id = 1 INTERSECT SELECT ''24 hours''::interval, (count(*) OVER (PARTITION BY k))::int - 1 FROM x', 'i::text = ''1 day'''),
  ('a constant beside a window', 'SELECT 1 c, count(*) OVER (PARTITION BY k) m FROM x', 'c = 1'),
  ('a constant beside a DISTINCT ON, in an INTERSECT', 'SELECT i, k FROM x WHERE id = 1 INTERSECT (SELECT DISTINCT ON (k) ''24 hours''::interval, k FROM x)', 'i::text = ''1 day'''),
  ('a UNION ALL of two types', 'SELECT id v FROM c2 UNION ALL SELECT n FROM c3', 'v = 1'),
  ('a UNION ALL of two types, another column', 'SELECT id v, id FROM c2 UNION ALL SELECT n, id FROM c3', 'id = 1'),
  ('a UNION ALL of varchar and text', 'SELECT v FROM c2 UNION ALL (SELECT v::text FROM c3 UNION SELECT v FROM c3b)', 'v = ''a'''),
  ('a LIMIT in the arm''s own FROM', 'SELECT s.id FROM (SELECT id FROM c3 ORDER BY id LIMIT 1) s UNION SELECT id FROM c2', 'id = 1'),
  ('the arm''s own LIMIT', '(SELECT s.id FROM (SELECT id FROM c3) s ORDER BY id LIMIT 1) UNION SELECT id FROM c2', 'id = 1'),
  ('a DISTINCT ON in the arm''s own FROM', 'SELECT n, k FROM x WHERE id < 3 INTERSECT SELECT s.n, s.k FROM (SELECT DISTINCT ON (k) n, k FROM x ORDER BY k, id) s', 'n::text = ''1.0'''),
  ('a window in the arm''s own FROM', 'SELECT id, k FROM x INTERSECT SELECT s.m, s.k FROM (SELECT (row_number() OVER (PARTITION BY k ORDER BY id))::int m, k FROM x) s', 'id = 2'),
  ('grouping sets in the arm''s own FROM', 'SELECT id, k FROM x INTERSECT SELECT s.m, s.k FROM (SELECT count(*)::int m, k FROM x GROUP BY ROLLUP (k)) s', 'k = 1'),
  ('a volatile output in the arm''s own FROM', 'SELECT n, k FROM x WHERE id < 3 UNION SELECT s.n, s.k FROM (SELECT n + 0 * random()::numeric(1,0) n, k FROM y) s', 'k = 2'),
  ('an integer beside a nested numeric', 'SELECT id n FROM c2 UNION (SELECT n FROM c3 INTERSECT SELECT n FROM c3b)', 'scale(n) > 1')
) v(w, s, c), LATERAL pushed(w, s, c) p;
SET enable_seqscan = off;
CREATE FUNCTION index_conditions(q text) RETURNS bigint LANGUAGE plpgsql AS $$DECLARE l text; n bigint := 0; BEGIN
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP n := n + (l LIKE '%Index Cond: (c = %')::int; END LOOP;
  RETURN n; END$$;
SELECT index_conditions('SELECT * FROM (SELECT id, c FROM c2 UNION (SELECT id, c FROM c3 UNION ALL SELECT id, c FROM c3b)) q WHERE c = ''c''');
SELECT index_conditions('SELECT * FROM (SELECT c FROM vu UNION SELECT c FROM c2) q WHERE c = ''c''');
SELECT index_conditions('SELECT * FROM (SELECT c, id FROM vu WHERE id > 0 INTERSECT SELECT c, id FROM c3) q WHERE c = ''c''');
SELECT index_conditions('SELECT * FROM (SELECT s.c FROM (SELECT c FROM c3 ORDER BY id LIMIT 5) s UNION SELECT c FROM c3b) q WHERE c = ''c''');
