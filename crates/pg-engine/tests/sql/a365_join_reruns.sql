-- A hash join run again for each row of the query around it: how much of its outer side it reads where the inner one has no rows, told by a function that writes.
CREATE TABLE a365jr_a (k int); INSERT INTO a365jr_a SELECT g FROM generate_series(1,2000) g;
CREATE TABLE a365jr_b (k int, v int); INSERT INTO a365jr_b SELECT g, g % 7 FROM generate_series(1,40000) g;
CREATE TABLE a365jr_o (k int, n int); INSERT INTO a365jr_o VALUES (1,-5), (2,3), (3,-5), (4,6), (5,-5);
ANALYZE a365jr_a, a365jr_b, a365jr_o;
CREATE TABLE a365jr_log (n serial, x int);
CREATE FUNCTION a365jr_w(i int) RETURNS int LANGUAGE plpgsql VOLATILE AS $$ BEGIN INSERT INTO a365jr_log (x) VALUES (i); RETURN i; END $$;
CREATE VIEW a365jr_wrote AS SELECT count(*), (array_agg(x ORDER BY n))[1:6] AS first FROM a365jr_log;
SET enable_memoize = off;
-- Both sides read the row around, the inner one is always empty: one row of the outer side in all.
EXPLAIN (COSTS OFF) SELECT k, (SELECT count(*) FROM (SELECT a365jr_w(a.k + 0 * o.k) k FROM a365jr_a a) q JOIN (SELECT k FROM a365jr_b WHERE v < 0 AND k < o.n) z USING (k)) FROM a365jr_o o ORDER BY k;
SELECT k, (SELECT count(*) FROM (SELECT a365jr_w(a.k + 0 * o.k) k FROM a365jr_a a) q JOIN (SELECT k FROM a365jr_b WHERE v < 0 AND k < o.n) z USING (k)) FROM a365jr_o o ORDER BY k;
SELECT * FROM a365jr_wrote; TRUNCATE a365jr_log;
-- The inner side doesn't read it: its empty hash table stays, and every later run reads the outer side to its end.
SELECT k, (SELECT count(*) FROM (SELECT a365jr_w(a.k + 0 * o.k) k FROM a365jr_a a) q JOIN (SELECT k FROM a365jr_b WHERE v < 0) z USING (k)) FROM a365jr_o o ORDER BY k;
SELECT * FROM a365jr_wrote; TRUNCATE a365jr_log;
-- Empty in some runs only; and LATERAL; and a statement run twice.
SELECT k, (SELECT count(*) FROM (SELECT a365jr_w(a.k + 0 * o.k) k FROM a365jr_a a) q JOIN (SELECT k FROM a365jr_b WHERE k < o.n) z USING (k)) FROM a365jr_o o ORDER BY k;
SELECT * FROM a365jr_wrote; TRUNCATE a365jr_log;
SELECT o.k, s.c FROM a365jr_o o, LATERAL (SELECT count(*) c FROM (SELECT a365jr_w(a.k + 0 * o.k) k FROM a365jr_a a) q JOIN (SELECT k FROM a365jr_b WHERE v < 0 AND k < o.n) z USING (k)) s ORDER BY 1;
SELECT * FROM a365jr_wrote; TRUNCATE a365jr_log;
PREPARE a365jr_p AS SELECT sum((SELECT count(*) FROM (SELECT a365jr_w(a.k + 0 * o.k) k FROM a365jr_a a) q JOIN (SELECT k FROM a365jr_b WHERE v < 0 AND k < o.n) z USING (k))) FROM a365jr_o o;
EXECUTE a365jr_p; EXECUTE a365jr_p; DEALLOCATE a365jr_p;
SELECT * FROM a365jr_wrote; TRUNCATE a365jr_log;
UPDATE a365jr_o SET n = -5 - k WHERE n < 0;
-- Once a run has seen a row of the outer side the inner one is hashed first: its error comes in the third run, though the outer side is empty there. Not where no run before saw one.
SELECT k, (SELECT count(*) FROM (SELECT a.k FROM a365jr_a a WHERE 1 / (a.k + o.n + 4) >= 0) q JOIN (SELECT k FROM a365jr_b WHERE k <= o.n) z USING (k)) FROM a365jr_o o ORDER BY k;
SELECT k, (SELECT count(*) FROM (SELECT a.k FROM a365jr_a a WHERE 1 / (a.k + o.n + 4) >= 0) q JOIN (SELECT k FROM a365jr_b WHERE k <= o.n) z USING (k)) FROM a365jr_o o WHERE n < 0 ORDER BY k;
SELECT o.k, s.* FROM a365jr_o o, LATERAL (SELECT z.k, z.v FROM (SELECT a.k FROM a365jr_a a WHERE 1 / (a.k + o.n + 4) >= 0) q JOIN (SELECT k, v FROM a365jr_b WHERE k <= o.n) z USING (k)) s ORDER BY 1, 2;
RESET enable_memoize;
DROP VIEW a365jr_wrote; DROP FUNCTION a365jr_w; DROP TABLE a365jr_log, a365jr_o, a365jr_b, a365jr_a;
