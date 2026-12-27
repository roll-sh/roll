-- An EXISTS that reads values from further out alone, none of the query it stands in, is an InitPlan there, not a join
CREATE TABLE b (id int, x int);
INSERT INTO b SELECT i, nullif(i % 7, 6) FROM generate_series(1, 20) i;
CREATE TABLE c (id int, k int);
INSERT INTO c SELECT i, i % 5 FROM generate_series(1, 15) i;
ANALYZE b, c;
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION shown(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$DECLARE l text; BEGIN
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP RETURN NEXT l; END LOOP;
  FOR l IN EXECUTE 'SELECT string_agg(z::text, '' '' ORDER BY z::text) FROM (' || q || ') z' LOOP RETURN NEXT l; END LOOP; END$$;
SELECT shown('SELECT id FROM b WHERE b.x NOT IN (SELECT q1.id FROM c q1 WHERE NOT EXISTS (SELECT 1 FROM c q2 WHERE q2.k = b.id))');
SELECT shown('SELECT id FROM b WHERE b.x NOT IN (SELECT q1.id FROM c q1 WHERE NOT EXISTS (SELECT 1 FROM generate_series(1, 3) q2 WHERE q2 = b.id))');
SELECT shown('SELECT id FROM b WHERE b.x NOT IN (SELECT q1.id FROM c q1 WHERE EXISTS (SELECT 1 FROM c q2 JOIN c q3 ON q2.k = q3.k WHERE q2.id < b.id))');
SELECT shown('SELECT id, (SELECT count(*) FROM c v WHERE EXISTS (SELECT 1 FROM c q2 WHERE q2.k = b.id)) FROM b');
SELECT shown('SELECT id, (SELECT count(*) FROM (VALUES (1), (2)) v(x) WHERE EXISTS (SELECT 1 FROM c q2 WHERE q2.k = b.id)) FROM b');
SELECT shown('SELECT id, (SELECT count(*) FROM c v WHERE v.k < 3 AND NOT EXISTS (SELECT 1 FROM c q2 WHERE q2.k = b.id) AND v.id > 2) FROM b');
SELECT shown('SELECT b.id, l.n FROM b, LATERAL (SELECT v.id n FROM c v WHERE EXISTS (SELECT 1 FROM c q2 WHERE q2.k = b.id) AND v.k = 1 OFFSET 0) l');
-- In an EXISTS that is merged into the query itself: a join there
SELECT shown('SELECT id FROM b WHERE EXISTS (SELECT 1 FROM c v WHERE v.k < b.x AND EXISTS (SELECT 1 FROM c q2 WHERE q2.id = b.id))');
SELECT count(*), sum(id) FROM b WHERE b.x IN (SELECT v.k FROM c v WHERE v.id > 3 AND EXISTS (SELECT 1 FROM c q2 WHERE q2.id = b.id));
-- One that reads both is a join
SELECT shown('SELECT id, (SELECT count(*) FROM c v WHERE EXISTS (SELECT 1 FROM c q2 WHERE q2.k = b.id AND q2.id < v.id)) FROM b');
-- In a function, whose variables are values from further out
CREATE FUNCTION f(n int) RETURNS SETOF bigint LANGUAGE plpgsql AS $$BEGIN
  RETURN NEXT (SELECT count(*) FROM b WHERE EXISTS (SELECT 1 FROM c WHERE c.k = n));
  RETURN NEXT (SELECT count(*) FROM b WHERE NOT EXISTS (SELECT 1 FROM c WHERE c.k = n)); END$$;
SELECT f(3);
SELECT f(9);
UPDATE b SET x = 100 WHERE id < 5 AND x IN (SELECT k FROM c WHERE EXISTS (SELECT 1 FROM c q2 WHERE q2.id = b.id)) RETURNING *;
