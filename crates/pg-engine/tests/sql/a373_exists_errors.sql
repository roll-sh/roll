-- A correlated EXISTS or scalar sub-select as a hash table asks its conditions of rows no outer row reads: only where the plan is a hashed SubPlan
SET max_parallel_workers_per_gather = 0;
CREATE TABLE b (id int, x int);
INSERT INTO b SELECT i, i % 5 FROM generate_series(1, 40) i;
CREATE TABLE c (k int, o int);
INSERT INTO c SELECT i % 9, i FROM generate_series(1, 200) i;
CREATE TABLE big (id int, x int);
INSERT INTO big SELECT i, i % 5 FROM generate_series(1, 4000) i;
ANALYZE b, c, big;
SELECT id, EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND 10 / (c.o - 7) > 9) FROM b z WHERE x = 2 AND id < 9 ORDER BY 1;
SELECT id FROM b z WHERE x = 2 AND (EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND 10 / (c.o - 7) > 9) OR id = 3) ORDER BY 1;
SELECT id FROM b z WHERE x = 2 AND id < 9 AND (NOT EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND 10 / (c.o - 7) > 9)) IS TRUE ORDER BY 1;
SELECT id, (SELECT c.o FROM c WHERE c.k = z.x AND c.o < 9 AND 10 / (c.o - 7) > 9) FROM b z WHERE x = 2 AND id < 9 ORDER BY 1;
SELECT id, EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND ('1' || c.o)::int > 9) FROM b z WHERE x = 2 AND id < 9 ORDER BY 1;
-- The plans say which
EXPLAIN (COSTS OFF) SELECT id, EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND 10 / (c.o - 7) > 9) FROM b z WHERE x = 2 AND id < 9;
EXPLAIN (COSTS OFF) SELECT count(*) FROM big z WHERE EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND 10 / (c.o - 7) > 9) OR id < 0;
-- A hashed one in 18.6 as well: it raises, though no row of big has the k of the row that does
SELECT count(*) FROM big z WHERE x < 5 AND (EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND 10 / (c.o - 7) > 9) OR id < 0);
-- Nothing that can raise
SELECT count(*) FROM big z WHERE EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND c.o > 195) OR id < 0;
-- A user function in it is no sub-select: hashed all the same
CREATE FUNCTION bad(int) RETURNS bool LANGUAGE plpgsql STABLE AS 'BEGIN IF $1 = 7 THEN RAISE EXCEPTION ''seven''; END IF; RETURN $1 > 3; END';
EXPLAIN (COSTS OFF) SELECT id FROM b z WHERE x = 0 AND (EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND bad(c.o))) IS TRUE;
SELECT id FROM b z WHERE x = 0 AND (EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND bad(c.o))) IS TRUE;
SELECT id, EXISTS (SELECT 1 FROM c WHERE c.k = z.x AND bad(c.o)) FROM b z WHERE id = 5;
-- Hashed over an inheritance tree, and where a run for each row would read an index
CREATE TABLE h (k int, o int);
CREATE TABLE h1 () INHERITS (h);
INSERT INTO h SELECT k, o FROM c WHERE o < 90;
INSERT INTO h1 SELECT k, o FROM c WHERE o >= 90;
CREATE TABLE ix AS SELECT * FROM c;
CREATE INDEX ON ix (k);
ANALYZE h, h1, ix;
SELECT count(*) FROM big z WHERE x < 5 AND (EXISTS (SELECT 1 FROM h WHERE h.k = z.x AND 10 / (h.o - 7) > 9) OR id < 0);
SELECT count(*) FROM big z WHERE x < 5 AND (EXISTS (SELECT 1 FROM ix WHERE ix.k = z.x AND bad(ix.o)) OR id < 0);
SELECT id FROM b z WHERE id = 5 AND (EXISTS (SELECT 1 FROM ix WHERE ix.k = z.x AND 10 / (ix.o - 7) >= 0) OR id = 3);
SELECT count(*) FROM big z WHERE EXISTS (SELECT 1 FROM h WHERE h.k = z.x AND h.o > 195) OR id < 0;
SELECT count(*) FROM big z WHERE EXISTS (SELECT 1 FROM ix WHERE ix.k = z.x AND ix.o > 195) OR id < 0;
-- By an expression over the outer row
SELECT id FROM b z WHERE x = 4 AND (EXISTS (SELECT 1 FROM c WHERE c.k = z.x + 1 AND bad(c.o)) OR id = 3);
SELECT count(*) FROM big z WHERE EXISTS (SELECT 1 FROM c WHERE c.k = z.x + 1 AND c.o > 195) OR id < 0;
SELECT count(*) FROM big z WHERE EXISTS (SELECT 1 FROM c WHERE c.k = nullif(z.x, 2) + 1 AND c.o % 5 = z.id % 5 AND c.o > 150) OR id < 0;
-- (rv-a368-4's) A key's own side over the outer row can raise: not over an empty table, past a NULL key, and where the rows are run for each row only if one is reached.
CREATE TABLE ke (id int, v int, t text);
CREATE TABLE ku (id int, v int, w int, t text);
INSERT INTO ku SELECT g, g % 3, nullif(g % 4, 0), CASE WHEN g = 7 THEN 'x' ELSE g::text END FROM generate_series(1, 40) g;
CREATE TABLE kf (id int, v int, t text);
INSERT INTO kf SELECT g, g % 5, g::text FROM generate_series(1, 3000) g;
CREATE TABLE kz (id int, v int);
INSERT INTO kz SELECT g, 1 FROM generate_series(1, 20000) g;
ANALYZE ke, ku, kf, kz;
SELECT count(*) FROM ku WHERE EXISTS (SELECT 1 FROM ke WHERE ke.id = 1 / ku.v) OR ku.id = 3;
SELECT count(*) FROM ku WHERE ku.id < 0 OR NOT EXISTS (SELECT 1 FROM ke WHERE ke.id = ku.t::int);
SELECT count(*) FROM ku WHERE ku.id < 0 OR EXISTS (SELECT 1 FROM kf WHERE kf.v > 90 AND kf.id = ku.t::int);
SELECT count(*) FROM ku WHERE ku.id < 0 OR EXISTS (SELECT 1 FROM kf WHERE kf.id = ku.id AND kf.v = ku.t::int);
SELECT count(*) FROM ku WHERE ku.id < 0 OR EXISTS (SELECT 1 FROM kf WHERE kf.id = ku.w AND kf.v = 1 / (ku.id % 4));
SELECT count(*) FROM kz WHERE kz.id < 0 OR EXISTS (SELECT 1 FROM kf WHERE kf.v = nullif(kz.id % 4, 0) AND kf.id = 1 / (kz.id % 4));
SELECT count(*) FROM kz WHERE kz.id < 0 OR EXISTS (SELECT 1 FROM ke WHERE ke.v = kz.id AND ke.id = 1 / (kz.id % 4));
SELECT count(*) FROM kz WHERE kz.id < 0 OR EXISTS (SELECT 1 FROM kf WHERE kf.id = kz.id + 1 AND kf.v = 2);
SELECT count(*) FROM ku WHERE ku.id < 0 OR EXISTS (SELECT 1 FROM kf WHERE kf.v = mod(ku.id, ku.v) AND kf.id = ku.t::int);
-- Which of the two forms runs is decided with the cost of the key's own side.
CREATE TABLE k1 AS SELECT i id, i % 5 x, nullif(i % 4, 0) y, i::text t FROM generate_series(5, 5) i;
CREATE TABLE ki AS SELECT i % 9 k, i o, i::text s FROM generate_series(1, 400) i;
CREATE INDEX ON ki (k);
CREATE INDEX ON ki (o);
ANALYZE k1, ki;
EXPLAIN (COSTS OFF) SELECT u.id, EXISTS (SELECT 1 FROM ki c WHERE c.k > 20 AND 10 / (u.id - 5) = c.k) FROM k1 u ORDER BY u.id LIMIT 3;
SELECT u.id, EXISTS (SELECT 1 FROM ki c WHERE c.k > 20 AND 10 / (u.id - 5) = c.k) FROM k1 u ORDER BY u.id LIMIT 3;
EXPLAIN (COSTS OFF) SELECT u.id, EXISTS (SELECT 1 FROM ki c WHERE c.k > 20 AND c.k = 10 / (u.id - 5) AND c.o = 10 / u.x) FROM k1 u;
EXPLAIN (COSTS OFF) SELECT count(*) FROM kz u WHERE u.id < 0 OR EXISTS (SELECT 1 FROM ki c WHERE c.k = u.id + 1);
-- What an aggregate reads is worked out for each group the node gives.
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT u.id, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM kf c WHERE c.id = u.id + 1)) FROM kz u GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT u.v, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM kf c WHERE c.id = u.id + 1)) FROM kz u GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT count(*) FILTER (WHERE EXISTS (SELECT 1 FROM kf c WHERE c.id = u.id + 1)) FROM kz u;
EXPLAIN (COSTS OFF) SELECT u.id, sum(CASE WHEN EXISTS (SELECT 1 FROM kf c WHERE c.id = u.id + 1) THEN 1 END) FROM kz u GROUP BY 1 HAVING count(*) = 2;
EXPLAIN (COSTS OFF) SELECT u.id, u.v, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM kf c WHERE c.id = u.id + 1)) FROM kz u GROUP BY GROUPING SETS ((u.id), (u.v));
RESET enable_hashagg;
SELECT u.id, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM ki c WHERE c.k = u.t::int AND c.o % 7 = 1 AND u.id / u.w = c.o)) FROM ku u GROUP BY 1 ORDER BY 1;
SELECT u.v, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM ki c WHERE c.k = u.t::int AND c.o % 7 = 1 AND u.id / u.w = c.o)) FROM ku u GROUP BY 1 ORDER BY 1;
-- And their cost counts in the grouping's: it sorts, so that another row raises first.
EXPLAIN (COSTS OFF) SELECT u.v, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM ki c WHERE c.o = 10 / u.v AND c.k = u.t::int AND c.s <> 'a')) FROM ku u GROUP BY 1;
SELECT u.v, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM ki c WHERE c.o = 10 / u.v AND c.k = u.t::int AND c.s <> 'a')) FROM (SELECT * FROM ku ORDER BY id DESC OFFSET 0) u GROUP BY 1 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT u.v, sum((SELECT count(*) FROM kf c WHERE c.id < u.id)) FROM ku u GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT u.v, count(*) FROM ku u GROUP BY 1;
CREATE FUNCTION kb(int) RETURNS int LANGUAGE plpgsql STABLE AS 'BEGIN IF $1 = 1 THEN RAISE EXCEPTION ''one''; END IF; RETURN $1; END';
SELECT u.v, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM ki c WHERE c.o = mod(u.id, u.v) AND c.k = kb(u.v) AND c.s <> 'a')) FROM ku u GROUP BY 1 ORDER BY 1;
-- A sub-select 18.6 joins runs its FROM once, here too where it stays one: a volatile function in it sees nothing of what the statement has changed.
CREATE TABLE kw (id int, x int);
INSERT INTO kw SELECT i, i FROM generate_series(1, 12) i;
CREATE FUNCTION kwt() RETURNS TABLE (v int, w int) LANGUAGE sql VOLATILE AS 'SELECT 13 - x, id FROM kw';
CREATE FUNCTION kwa(n int) RETURNS SETOF int LANGUAGE sql VOLATILE SECURITY DEFINER AS 'SELECT n - x FROM kw WHERE x < n';
UPDATE kw b SET x = x + 100 WHERE NOT EXISTS (SELECT 1 FROM kwt() z WHERE z.v = b.x AND b.id > 2) AND EXISTS (SELECT 1 FROM (SELECT q FROM kwa(13) q) z LEFT JOIN ku y ON y.id = z.q WHERE z.q = b.x) RETURNING id;
TRUNCATE kw;
INSERT INTO kw SELECT i, i FROM generate_series(1, 12) i;
-- Behind a condition of the outer row alone, too: it is read before that lets the first row pass.
UPDATE kw b SET x = x + 100 WHERE NOT EXISTS (SELECT 1 FROM kwt() z WHERE z.v = b.x AND b.id > 2) RETURNING id;
TRUNCATE kw;
INSERT INTO kw SELECT i, i FROM generate_series(1, 12) i;
DELETE FROM kw b WHERE EXISTS (SELECT 1 FROM kwa(13) z WHERE z = b.x AND b.id > 2 AND b.x < 12) RETURNING id;
-- Not where a sub-select in its WHERE sees the changes as well: 18.6's join asks both before any change.
TRUNCATE kw;
INSERT INTO kw SELECT i, i FROM generate_series(1, 12) i;
DELETE FROM kw b WHERE NOT EXISTS (SELECT 1 FROM kwt() z, ku y WHERE z.v = b.x AND y.id = z.v AND b.x NOT IN (SELECT q FROM kwa(b.id + 1) q WHERE q IS NOT NULL)) RETURNING id;
-- Nor where that sub-select calls a volatile function whose call is folded: 18.6 makes no join of it.
CREATE SEQUENCE ks;
CREATE FUNCTION kwn(int) RETURNS SETOF int LANGUAGE sql VOLATILE AS 'SELECT $1';
SELECT count(*) FROM kw b WHERE NOT EXISTS (SELECT 1 FROM kwn(nextval('ks')::int) z WHERE z = b.x AND b.x NOT IN (SELECT q FROM kwn(NULL) q));
SELECT count(*) FROM kw b WHERE NOT EXISTS (SELECT 1 FROM kwn(nextval('ks')::int) z WHERE z = b.x AND EXISTS (SELECT 1 FROM kwn(NULL) q WHERE q = b.x));
SELECT is_called FROM ks;
-- A key that is an expression over an inheritance tree is computed above its Append, which costs: here the sub-select runs for each row.
CREATE TABLE kh AS SELECT i % 9 k, i o, i::text s FROM generate_series(1, 89) i;
CREATE TABLE kh1 () INHERITS (kh);
INSERT INTO kh1 SELECT i % 9, i, i::text FROM generate_series(90, 200) i;
CREATE TABLE kg AS SELECT i id, i % 11 x, nullif(i % 7, 3) y FROM generate_series(1, 3000) i;
ANALYZE kh, kh1, kg;
EXPLAIN SELECT z.id FROM kg z WHERE z.x = 0 AND z.id < 20 AND (EXISTS (SELECT 1 FROM kh c WHERE c.k = z.x AND c.o % 7 = z.y AND substr(c.s, 1, c.o - 7) <> 'q' AND c.o < 100) OR z.id = 3);
SELECT z.id FROM kg z WHERE z.x = 0 AND z.id < 20 AND (EXISTS (SELECT 1 FROM kh c WHERE c.k = z.x AND c.o % 7 = z.y AND substr(c.s, 1, c.o - 7) <> 'q' AND c.o < 100) OR z.id = 3);
EXPLAIN SELECT z.id FROM kg z WHERE z.x = 0 AND z.id < 60 AND (EXISTS (SELECT 1 FROM kh c WHERE c.k = z.x AND c.o % 7 = z.y AND c.o < 100) OR z.id = 3);
