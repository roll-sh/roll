-- A merge join reads its inner side as far as the outer side goes (agent 368), as 18.6's: a function in it is called for no row
-- past that, and an error there isn't raised.
CREATE TABLE a368m_o (k int, v int);
CREATE TABLE a368m_i (k int, v int, w int);
INSERT INTO a368m_o SELECT i / 2, i FROM generate_series(1, 9) i UNION ALL SELECT NULL, 100;
INSERT INTO a368m_i SELECT i / 3, i, i % 4 FROM generate_series(0, 299) i UNION ALL SELECT NULL, 1000 + i, 0 FROM generate_series(1, 2) i;
CREATE INDEX a368m_ok ON a368m_o (k);
CREATE INDEX a368m_ik ON a368m_i (k);
CREATE INDEX a368m_id ON a368m_i (k DESC, v);
CREATE INDEX a368m_iv ON a368m_i (v);
VACUUM ANALYZE a368m_o, a368m_i;
CREATE FUNCTION a368m_told(int) RETURNS bool LANGUAGE plpgsql STABLE COST 1 AS 'BEGIN RAISE NOTICE ''asked %'', $1; RETURN true; END';
CREATE FUNCTION a368m_fails(int) RETURNS bool LANGUAGE plpgsql STABLE COST 1 AS 'BEGIN IF $1 > 5 THEN RAISE EXCEPTION ''key %'', $1; END IF; RETURN true; END';
SET enable_hashjoin = off; SET enable_nestloop = off; SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_sort = off; SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT o.k, o.v, i.v FROM a368m_o o JOIN a368m_i i ON i.k = o.k WHERE a368m_fails(i.k) ORDER BY o.k;
SELECT o.k, o.v, i.v FROM a368m_o o JOIN a368m_i i ON i.k = o.k WHERE a368m_fails(i.k) ORDER BY o.k, o.v, i.v;
SELECT o.k, o.v, i.v FROM a368m_o o JOIN a368m_i i ON i.k = o.k WHERE i.v % 3 = 0 AND a368m_told(i.k) ORDER BY o.k LIMIT 3;
SELECT o.k, o.v, i.v FROM a368m_o o JOIN a368m_i i ON i.k = o.k AND i.v % 7 = o.v % 7 WHERE a368m_fails(i.k) ORDER BY o.k, o.v, i.v;
EXPLAIN (COSTS OFF) SELECT o.k, o.v, i.v FROM a368m_o o LEFT JOIN a368m_i i ON i.k = o.k AND i.w = 1 AND a368m_fails(i.k) ORDER BY o.k;
SELECT o.k, o.v, i.v FROM a368m_o o LEFT JOIN a368m_i i ON i.k = o.k AND i.w = 1 AND a368m_fails(i.k) WHERE o.k IS NOT NULL ORDER BY o.k, o.v, i.v;
SELECT o.k, o.v, i.v FROM a368m_o o LEFT JOIN a368m_i i ON i.k = o.k AND i.w = 1 AND i.k < 3 ORDER BY o.k, o.v, i.v;
EXPLAIN (COSTS OFF) SELECT o.k, o.v FROM a368m_o o WHERE EXISTS (SELECT 1 FROM a368m_i i WHERE i.k = o.k AND i.w = 1 AND a368m_told(i.k)) ORDER BY o.k;
SELECT o.k, o.v FROM a368m_o o WHERE EXISTS (SELECT 1 FROM a368m_i i WHERE i.k = o.k AND i.w = 1 AND a368m_told(i.k)) ORDER BY o.k, o.v;
SELECT o.k, o.v FROM a368m_o o WHERE EXISTS (SELECT 1 FROM a368m_i i WHERE i.k = o.k AND i.w < o.v AND a368m_fails(i.k)) ORDER BY o.k, o.v;
SELECT o.k, o.v FROM a368m_o o WHERE NOT EXISTS (SELECT 1 FROM a368m_i i WHERE i.k = o.k AND i.w = 1 AND a368m_told(i.k)) AND o.k IS NOT NULL ORDER BY o.k, o.v;
SELECT o.k, o.v FROM a368m_o o WHERE NOT EXISTS (SELECT 1 FROM a368m_i i WHERE i.k = o.k AND i.w = 1) ORDER BY o.k, o.v;
-- From the other end, whose first keys are NULL; the row that fails is come to.
SELECT o.k, o.v, i.v FROM a368m_i o JOIN a368m_i i ON i.k = o.k WHERE o.w = 1 AND i.w = 2 ORDER BY o.k DESC LIMIT 3;
SELECT o.k, o.v, i.v FROM a368m_o o JOIN a368m_i i ON i.k = o.v WHERE a368m_fails(i.k) ORDER BY o.k, o.v, i.v;
EXPLAIN (COSTS OFF) SELECT o.k, i.v FROM a368m_i o JOIN a368m_i i ON i.k = o.k WHERE i.w = 0 ORDER BY o.k DESC;
SELECT o.k, count(*), sum(i.v) FROM (SELECT o.k, i.v FROM a368m_i o JOIN a368m_i i ON i.k = o.k WHERE i.w = 0 ORDER BY o.k DESC LIMIT 7) i RIGHT JOIN (VALUES (99), (98), (97), (96)) o (k) ON o.k = i.k GROUP BY o.k ORDER BY o.k;
SELECT o.k, i.v FROM a368m_i o JOIN a368m_i i ON i.k = o.k WHERE i.w = 0 AND (o.w = 0 OR o.k IS NULL) ORDER BY o.k DESC LIMIT 3;
-- Two keys: a NULL in the second ends the rows of the key before it, and the next one isn't come to.
CREATE TABLE a368m_p AS SELECT i AS k, 1 AS j FROM generate_series(1, 3) i;
CREATE TABLE a368m_q AS SELECT i AS k, j, i * 10 + coalesce(j, 5) AS v FROM generate_series(1, 5) i, (VALUES (1), (NULL)) x (j);
CREATE INDEX a368m_pk ON a368m_p (k, j);
CREATE INDEX a368m_qk ON a368m_q (k, j);
VACUUM ANALYZE a368m_p, a368m_q;
EXPLAIN (COSTS OFF) SELECT p.k, q.v FROM a368m_p p JOIN a368m_q q ON q.k = p.k AND q.j = p.j AND a368m_told(q.v) ORDER BY p.k;
SELECT p.k, q.v FROM a368m_p p JOIN a368m_q q ON q.k = p.k AND q.j = p.j AND a368m_told(q.v) ORDER BY p.k;
SELECT p.k, q.v FROM a368m_p p LEFT JOIN a368m_q q ON q.k = p.k AND q.j = p.j AND a368m_told(q.v) WHERE p.k < 3 ORDER BY p.k;
-- An inner side that is a join.
SELECT o.k, o.v, i.v, j.v FROM a368m_o o JOIN (a368m_i i JOIN a368m_i j ON j.k = i.k AND j.w = i.w AND a368m_fails(j.k)) ON i.k = o.k WHERE i.w = 0 ORDER BY o.k, o.v, i.v, j.v;
-- A cursor stops and goes on, over rows changed since.
BEGIN;
DECLARE a368m_cur CURSOR FOR SELECT o.k, o.v, i.v FROM a368m_o o JOIN a368m_i i ON i.k = o.k WHERE i.v % 3 = 0 AND o.v % 2 = 1 AND a368m_told(i.k) ORDER BY o.k;
FETCH 2 FROM a368m_cur;
UPDATE a368m_i SET v = v + 1000 WHERE k = 3;
DELETE FROM a368m_i WHERE k = 2;
FETCH ALL FROM a368m_cur;
ROLLBACK;
BEGIN;
UPDATE a368m_o o SET v = i.v FROM a368m_i i WHERE i.k = o.k AND i.w = 2 AND a368m_fails(i.k) RETURNING o.k, o.v;
ROLLBACK;
DROP TABLE a368m_o, a368m_i, a368m_p, a368m_q;
DROP FUNCTION a368m_told, a368m_fails;
RESET enable_hashjoin; RESET enable_nestloop; RESET enable_seqscan; RESET enable_bitmapscan; RESET enable_sort; RESET max_parallel_workers_per_gather;
