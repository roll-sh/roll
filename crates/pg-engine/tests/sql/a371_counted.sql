-- How often a volatile call runs: in LIMIT once a scan, in an EXISTS's select list never, beside a
-- set-returning function once more as the set ends.
CREATE TABLE a371_h (tag text, v int);
CREATE FUNCTION a371_hit(t text, i int) RETURNS int LANGUAGE plpgsql VOLATILE AS $$ BEGIN INSERT INTO a371_h VALUES (t, i); RETURN i; END $$;
CREATE FUNCTION a371_calls(OUT tag text, OUT n bigint) RETURNS SETOF record LANGUAGE plpgsql AS $$
BEGIN RETURN QUERY SELECT h.tag, count(*) FROM a371_h h GROUP BY 1 ORDER BY 1; DELETE FROM a371_h; END $$;
CREATE TABLE a371_t (id int PRIMARY KEY, a int, b int);
INSERT INTO a371_t SELECT g, g % 5, g % 3 FROM generate_series(1, 40) g;
CREATE TABLE a371_u (id int, c int);
INSERT INTO a371_u VALUES (1, 2), (2, 3), (3, 9);
CREATE SEQUENCE a371_s;
ANALYZE a371_t;
ANALYZE a371_u;
-- LIMIT
SELECT id FROM a371_t ORDER BY id LIMIT nextval('a371_s');
SELECT last_value FROM a371_s;
SELECT id FROM a371_t ORDER BY b, id LIMIT a371_hit('l', 2) OFFSET a371_hit('o', 1);
SELECT id FROM a371_t ORDER BY b FETCH FIRST (a371_hit('t', 1)) ROWS WITH TIES;
SELECT count(*) FROM (SELECT id FROM a371_t LIMIT a371_hit('s', 3)) s;
SELECT u.id, (SELECT max(id) FROM (SELECT id FROM a371_t WHERE a < u.c ORDER BY b, id LIMIT a371_hit('r', u.id)) s) FROM a371_u u ORDER BY 1;
SELECT u.id, l.id FROM a371_u u, LATERAL (SELECT id FROM a371_t WHERE a < u.c ORDER BY b, id LIMIT a371_hit('x', u.id)) l ORDER BY 1, 2;
SELECT 1 WHERE false AND EXISTS (SELECT FROM a371_t LIMIT a371_hit('n', 1));
SELECT * FROM a371_calls();
PREPARE a371_p(int) AS SELECT id FROM a371_t ORDER BY b, id LIMIT a371_hit('p', $1);
EXECUTE a371_p(1);
EXECUTE a371_p(2);
BEGIN;
DECLARE c SCROLL CURSOR FOR SELECT id FROM a371_t ORDER BY b, id LIMIT a371_hit('c', 3);
FETCH 2 FROM c;
FETCH ALL FROM c;
FETCH BACKWARD 1 FROM c;
COMMIT;
SELECT * FROM a371_calls();
-- EXISTS
SELECT EXISTS (SELECT 1 / (a - a) FROM a371_t), EXISTS (SELECT a371_hit('e', a) FROM a371_t), NOT EXISTS (SELECT DISTINCT a371_hit('e', a) FROM a371_t ORDER BY 1);
SELECT EXISTS (SELECT 1 / (b - b) FROM a371_t GROUP BY a, b), EXISTS (SELECT a371_hit('e', a) FROM a371_t ORDER BY a371_hit('e', b) LIMIT 2), EXISTS (SELECT a FROM a371_t LIMIT 0), EXISTS (SELECT a FROM a371_t LIMIT NULL);
SELECT id FROM a371_u u WHERE EXISTS (SELECT 1 / (a - a) FROM a371_t WHERE a = u.c) ORDER BY 1;
SELECT id FROM a371_u u WHERE NOT EXISTS (SELECT a371_hit('e', a) FROM a371_t WHERE a = u.c) ORDER BY 1;
SELECT id, CASE WHEN EXISTS (SELECT a371_hit('e', u.id) FROM a371_t WHERE a > u.c) THEN 'y' ELSE 'n' END FROM a371_u u ORDER BY 1;
SELECT u.id, t.id FROM a371_u u LEFT JOIN a371_t t ON t.id = u.id AND EXISTS (SELECT a371_hit('e', x.a) FROM a371_t x WHERE x.a = t.a) ORDER BY 1;
SELECT EXISTS (SELECT (SELECT a371_hit('e', a)) FROM a371_t), EXISTS (SELECT u.id FROM a371_t) FROM a371_u u;
SELECT * FROM a371_calls();
-- (Not simplified: these run.)
SELECT EXISTS (SELECT max(a371_hit('m', b)) FROM a371_t), EXISTS (SELECT generate_series(1, a371_hit('g', 2))), EXISTS (SELECT a371_hit('f', a) FROM a371_t WHERE id = 1 OFFSET 0), EXISTS (SELECT a371_hit('w', 1) UNION ALL SELECT 2),
  EXISTS (SELECT a FROM a371_t LIMIT a371_hit('v', 1)), EXISTS (SELECT a FROM a371_t GROUP BY a HAVING count(*) > a371_hit('i', 7));
SELECT * FROM a371_calls();
EXPLAIN (COSTS OFF) SELECT EXISTS (SELECT a371_hit('e', a) FROM a371_t WHERE b = 1);
EXPLAIN (COSTS OFF) SELECT EXISTS (SELECT DISTINCT a FROM a371_t ORDER BY a DESC);
EXPLAIN (COSTS OFF) SELECT EXISTS (SELECT u.c + a FROM a371_t) FROM a371_u u;
EXPLAIN (COSTS OFF) SELECT EXISTS (SELECT u.c + a FROM a371_t WHERE b = u.c) FROM a371_u u;
EXPLAIN (COSTS OFF) SELECT EXISTS (SELECT (SELECT max(c) FROM a371_u) FROM a371_t GROUP BY b);
EXPLAIN (COSTS OFF) SELECT id FROM a371_u u WHERE EXISTS (SELECT (SELECT max(c) FROM a371_u) FROM a371_t WHERE a = u.c ORDER BY b LIMIT 3);
EXPLAIN (COSTS OFF, ANALYZE, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT EXISTS (SELECT u.c FROM a371_t ORDER BY b) FROM a371_u u;
EXPLAIN (COSTS OFF) SELECT EXISTS (SELECT a371_hit('e', a) FROM a371_t WHERE b = 1 LIMIT 2);
EXPLAIN (COSTS OFF) SELECT u.id, EXISTS (SELECT a371_hit('e', a) FROM a371_t WHERE a = u.c ORDER BY b LIMIT 1) FROM a371_u u;
EXPLAIN (COSTS OFF) SELECT * FROM a371_u u WHERE EXISTS (SELECT a371_hit('e', a) FROM a371_t WHERE a = u.c LIMIT 1);
CREATE VIEW a371_v AS SELECT EXISTS (SELECT DISTINCT a, b FROM a371_t ORDER BY a LIMIT 3) AS e;
SELECT pg_get_viewdef('a371_v');
SELECT * FROM a371_v;
-- Beside a set
SELECT nextval('a371_s') AS n, generate_series(1, 3) AS g;
SELECT nextval('a371_s') AS n, generate_series(1, 0) AS g;
SELECT last_value FROM a371_s;
SELECT a371_hit('q', id), generate_series(1, id), unnest(ARRAY[1, 2]) FROM a371_u ORDER BY 1, 2, 3;
SELECT a371_hit('q', id), generate_series(1, id) FROM a371_u LIMIT 2;
SELECT * FROM a371_calls();
-- A sub-select's column that nobody reads: a volatile one runs, with its arguments (an index-only scan without them gave NULL).
SET enable_seqscan = off;
SET enable_bitmapscan = off;
EXPLAIN (COSTS OFF, VERBOSE) SELECT id FROM (SELECT id, a371_hit('n', a) x FROM a371_t) s WHERE id < 5;
SELECT id FROM (SELECT id, a371_hit('n', a) x FROM a371_t) s WHERE id < 5 ORDER BY id;
SELECT id FROM (SELECT id, coalesce(b, a371_hit('z', 8)) x FROM a371_t) s WHERE id < 5 ORDER BY id;
SELECT max(id) FROM (SELECT id, a371_hit('m', a) x FROM a371_t WHERE id < 4) s;
SELECT tag, v, count(*) FROM a371_h GROUP BY 1, 2 ORDER BY 1, 2;
SELECT * FROM a371_calls();
RESET enable_seqscan;
RESET enable_bitmapscan;
DROP VIEW a371_v;
DROP TABLE a371_h, a371_t, a371_u;
DROP SEQUENCE a371_s;
DROP FUNCTION a371_hit(text, int), a371_calls();
-- An EXISTS among grouping keys is compared as it was written; row locks, HAVING and GROUP BY () keep its list; OFFSET is computed first.
CREATE TABLE a371_e (id int PRIMARY KEY, a int, b int);
INSERT INTO a371_e SELECT g, g % 5, g % 3 FROM generate_series(1, 20) g;
CREATE TABLE a371_f (id int PRIMARY KEY, c int);
INSERT INTO a371_f VALUES (1, 2), (2, 3), (3, 9), (4, NULL);
CREATE SEQUENCE a371_sq;
CREATE FUNCTION a371_say(int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'ran %', $1; RETURN $1; END $$;
-- G1 list reads the outer row only
SELECT EXISTS (SELECT u.c FROM a371_e t), count(*) FROM a371_f u GROUP BY 1;
-- G2 with LIMIT 1
SELECT EXISTS (SELECT u.id FROM a371_e t WHERE a = 2 LIMIT 1), count(*) FROM a371_f u GROUP BY 1;
-- G3 list and condition read it
SELECT EXISTS (SELECT u.c FROM a371_e t WHERE t.a = u.c), count(*) FROM a371_f u GROUP BY 1;
-- G4 a row, whole
SELECT EXISTS (SELECT u.*, t.* FROM a371_e t WHERE t.a = 2), count(*) FROM a371_f u GROUP BY 1;
-- G5 an expression of both
SELECT EXISTS (SELECT t.a + u.c FROM a371_e t ORDER BY t.a LIMIT 1), count(*) FROM a371_f u GROUP BY 1;
-- G6 the EXISTS spelled out in GROUP BY, HAVING, ORDER BY
SELECT count(*) FROM a371_f u GROUP BY EXISTS (SELECT u.c FROM a371_e t WHERE a = 1) HAVING EXISTS (SELECT u.c FROM a371_e t WHERE a = 1) ORDER BY EXISTS (SELECT u.c FROM a371_e t WHERE a = 1);
-- G7 GROUP BY the column itself
SELECT u.c, EXISTS (SELECT u.c FROM a371_e t WHERE a = 1) FROM a371_f u GROUP BY u.c ORDER BY 1;
SELECT DISTINCT EXISTS (SELECT u.c FROM a371_e t WHERE a = 1) FROM a371_f u;
SELECT EXISTS (SELECT u.c FROM a371_e t WHERE a = 1) e, row_number() OVER (ORDER BY u.id) FROM a371_f u ORDER BY 2;
-- G8 in a CASE that is grouped
SELECT CASE WHEN EXISTS (SELECT u.c + 1 FROM a371_e t WHERE a = 1) THEN 'y' ELSE 'n' END s, count(*) FROM a371_f u GROUP BY s;
SELECT CASE WHEN EXISTS (SELECT 1 FROM a371_e t WHERE a = 1) THEN 'y' ELSE 'n' END s, count(*) FROM a371_f u GROUP BY s;
SELECT CASE WHEN EXISTS (SELECT 1 FROM a371_e t WHERE a = u.c) THEN 'y' ELSE 'n' END s, count(*) FROM a371_f u GROUP BY s ORDER BY 1;
-- G9 an aggregate over it
SELECT count(*) FILTER (WHERE EXISTS (SELECT u.c FROM a371_e t WHERE a = 1)), bool_and(EXISTS (SELECT u.c FROM a371_e t)) FROM a371_f u;
SELECT EXISTS (SELECT u.c FROM a371_e t WHERE t.id = 1) FROM a371_f u GROUP BY ROLLUP (u.c) ORDER BY 1;
SELECT EXISTS (SELECT count(u.c) FROM a371_e t) FROM a371_f u;
SELECT EXISTS (SELECT max(u.c) FROM a371_e t) FROM a371_f u;
SELECT u.c, EXISTS (SELECT max(u.id) FROM a371_e t LIMIT 1) FROM a371_f u GROUP BY u.c ORDER BY 1;
-- L1 FOR SHARE LIMIT 1, FOR UPDATE, SKIP LOCKED: the list
SELECT EXISTS (SELECT a371_say(1) FROM a371_e t FOR SHARE LIMIT 1);
SELECT EXISTS (SELECT a371_say(2) FROM a371_e t LIMIT 1 FOR UPDATE);
SELECT EXISTS (SELECT a371_say(3) FROM a371_e t FOR UPDATE);
SELECT EXISTS (SELECT a371_say(4) FROM a371_e t LIMIT 2 FOR NO KEY UPDATE SKIP LOCKED);
EXPLAIN (COSTS OFF) SELECT EXISTS (SELECT a371_say(1) FROM a371_e t FOR SHARE LIMIT 1);
EXPLAIN (COSTS OFF) SELECT EXISTS (SELECT a371_say(1) FROM a371_e t FOR SHARE);
-- H1 one row whatever: GROUP BY (), HAVING without an aggregate
SELECT EXISTS (SELECT a371_say(5) FROM a371_e t GROUP BY ());
SELECT EXISTS (SELECT a371_say(6) FROM a371_e t HAVING true);
SELECT EXISTS (SELECT a371_say(7) FROM a371_e t WHERE false HAVING true);
SELECT EXISTS (SELECT a371_say(8) FROM a371_e t HAVING false);
SELECT id FROM a371_f u WHERE EXISTS (SELECT a371_say(u.id) FROM a371_e t HAVING u.c > 2) ORDER BY id;
SELECT id FROM a371_f u WHERE EXISTS (SELECT 1 FROM a371_e t WHERE false GROUP BY ()) ORDER BY id;
SELECT id FROM a371_f u WHERE EXISTS (SELECT 1 / (u.id - u.id) FROM a371_e t GROUP BY ());
-- O1 LIMIT and OFFSET with one sequence: which is computed first
SELECT id FROM a371_e t ORDER BY id LIMIT nextval('a371_sq') OFFSET nextval('a371_sq');
SELECT id FROM a371_e t ORDER BY id LIMIT a371_say(3) OFFSET a371_say(1);
-- T1 WITH TIES
SELECT EXISTS (SELECT a371_say(9) FROM a371_e t ORDER BY a FETCH FIRST 1 ROW WITH TIES);
SELECT EXISTS (SELECT 1 / (a - a) FROM a371_e t ORDER BY a FETCH FIRST 1 ROW WITH TIES);
-- P1 params emptied: a level further out, a CTE outside, a writing list
SELECT id, (SELECT EXISTS (SELECT u.c, k.id FROM a371_e t WHERE t.a = 2) FROM a371_f k WHERE k.id = u.id) FROM a371_f u ORDER BY 1;
SELECT id, (SELECT EXISTS (SELECT k.id FROM a371_e t WHERE t.a = u.c) FROM a371_f k WHERE k.id = 1) FROM a371_f u ORDER BY 1;
WITH w AS MATERIALIZED (SELECT 3 z) SELECT id, EXISTS (SELECT u.c FROM w WHERE z = 3), EXISTS (SELECT u.c FROM w WHERE z = u.c) FROM a371_f u ORDER BY 1;
SELECT id, EXISTS (SELECT 1 FROM (SELECT u.c z) q WHERE z = 2), EXISTS (SELECT u.c FROM a371_e t WHERE a371_say(a) = 1) FROM a371_f u WHERE id < 3 ORDER BY 1;
DROP TABLE a371_e, a371_f;
DROP SEQUENCE a371_sq;
DROP FUNCTION a371_say(int);
