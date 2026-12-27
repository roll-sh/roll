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
-- A cast through text costs two calls: asked after an equality with one addition
CREATE TABLE s (k int, t text);
INSERT INTO s SELECT i % 9, CASE WHEN i % 50 = 7 THEN 'x' ELSE i::text END FROM generate_series(1, 200) i;
ANALYZE s;
EXPLAIN (COSTS OFF) SELECT id, (SELECT 1 FROM s WHERE s.t::int > 195 AND s.k = z.x + 1) FROM b z WHERE x = 4 AND id < 5;
SELECT id, (SELECT 1 FROM s WHERE s.t::int > 195 AND s.k = z.x + 1) FROM b z WHERE x = 4 AND id < 5;
SELECT count(*) FROM s WHERE t::int > 0 AND k = 1 + 0;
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
