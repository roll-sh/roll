-- A nested loop reads its inner side as far as it needs it and keeps what it read (agent 368), as 18.6's Materialize: a function is
-- called for no row the join doesn't come to, and an error there isn't raised.
CREATE TABLE a368j_u AS SELECT i AS id, 1 + i % 2 AS k FROM generate_series(1, 6) i;
CREATE TABLE a368j_c AS SELECT i AS id, 1 + i % 2 AS k, 'row ' || i AS s FROM generate_series(1, 2000) i;
ANALYZE a368j_u, a368j_c;
CREATE FUNCTION a368j_told(int) RETURNS bool LANGUAGE plpgsql STABLE AS 'BEGIN RAISE NOTICE ''asked %'', $1; RETURN true; END';
CREATE FUNCTION a368j_fails(int) RETURNS bool LANGUAGE plpgsql STABLE AS 'BEGIN IF $1 > 20 THEN RAISE EXCEPTION ''row %'', $1; END IF; RETURN true; END';
SET enable_hashjoin = off; SET enable_mergejoin = off; SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT id FROM a368j_u u WHERE EXISTS (SELECT 1 FROM a368j_c c WHERE c.id < 9 AND a368j_told(c.id) AND c.k >= u.k);
SELECT id FROM a368j_u u WHERE EXISTS (SELECT 1 FROM a368j_c c WHERE c.id < 9 AND a368j_told(c.id) AND c.k >= u.k);
SELECT id FROM a368j_u u WHERE NOT EXISTS (SELECT 1 FROM a368j_c c WHERE c.id < 9 AND a368j_told(c.id) AND c.k + 1 = u.id);
SELECT id FROM a368j_u u WHERE EXISTS (SELECT 1 FROM a368j_c c WHERE a368j_fails(c.id) AND c.id >= u.id * 3);
SELECT id FROM a368j_u u WHERE EXISTS (SELECT 1 FROM a368j_c c WHERE a368j_fails(c.id) AND c.id = u.id * 5);
-- Further than the rows so far, then again from the first.
SELECT u.id, c.id FROM a368j_u u JOIN a368j_c c ON c.id < 5 AND a368j_told(c.id) AND c.id <> u.id LIMIT 2;
SELECT u.id, c.id FROM a368j_u u JOIN a368j_c c ON c.id < 5 AND a368j_told(c.id) AND c.id <> u.id LIMIT 5;
SELECT u.id, c.id FROM a368j_u u LEFT JOIN a368j_c c ON c.id < 4 AND a368j_told(c.id) AND c.id = u.id + 2 LIMIT 3;
SELECT u.id, c.id FROM a368j_u u JOIN a368j_c c ON a368j_fails(c.id) AND c.id >= u.id LIMIT 7;
SELECT u.id, c.id FROM a368j_u u JOIN a368j_c c ON a368j_fails(c.id) AND c.id >= u.id LIMIT 30;
SELECT u.id, c.id FROM a368j_u u LEFT JOIN a368j_c c ON c.id < 9 AND a368j_told(c.id) AND c.id <> u.id LIMIT 2;
SELECT u.id, c.id FROM a368j_u u LEFT JOIN a368j_c c ON c.id < 9 AND a368j_told(c.id) AND c.id <> u.id LIMIT 10;
SELECT u.id, c.id FROM a368j_u u LEFT JOIN a368j_c c ON a368j_fails(c.id) AND c.id > u.id * 3 LIMIT 5;
-- Past work_mem.
SET work_mem = '64kB';
SELECT count(*) FROM a368j_u u WHERE EXISTS (SELECT 1 FROM a368j_c c WHERE c.id = u.id * 300 AND c.s <> '');
SELECT count(*) FROM a368j_u u WHERE NOT EXISTS (SELECT 1 FROM a368j_c c WHERE c.id = u.id * 500 AND c.s <> '');
SELECT count(*), sum(c), min(s), max(s) FROM (SELECT c.id AS c, c.s FROM a368j_u u JOIN a368j_c c ON c.id % 7 = u.id AND c.s <> '' LIMIT 1500) q;
-- (The table outside, from its last row: each goes back to the first row inside.)
CREATE TABLE a368j_d AS SELECT id FROM a368j_u ORDER BY id DESC;
ANALYZE a368j_d;
EXPLAIN (COSTS OFF) SELECT d.id, c.id AS c, c.s FROM a368j_d d LEFT JOIN a368j_c c ON c.id % 7 = d.id AND c.s <> '' LIMIT 1500;
SELECT count(*), sum(id), sum(c), min(s), max(s) FROM (SELECT d.id, c.id AS c, c.s FROM a368j_d d LEFT JOIN a368j_c c ON c.id % 7 = d.id AND c.s <> '' LIMIT 1500) q;
SELECT id FROM a368j_d d WHERE EXISTS (SELECT 1 FROM a368j_c c WHERE c.id = d.id * 300 AND c.s <> '');
RESET work_mem;
-- In a sub-select, run again for each row around, its inner side reading that row.
SELECT o.id, (SELECT count(*) FROM a368j_u u WHERE u.id < 4 AND EXISTS (SELECT 1 FROM a368j_c c WHERE c.id > o.id AND c.id < o.id + 4 AND a368j_told(c.id) AND c.k >= u.k)) FROM a368j_u o WHERE o.id < 4;
SELECT o.id, ARRAY(SELECT c.id FROM a368j_u u JOIN a368j_c c ON c.id > o.id AND c.id < 9 AND c.id <> u.id LIMIT 3) FROM a368j_u o WHERE o.id < 4;
SELECT o.id, l.* FROM a368j_u o, LATERAL (SELECT u.id AS u, c.id AS c FROM a368j_u u JOIN a368j_c c ON c.id = o.id * u.id LIMIT 2) l WHERE o.id < 4;
-- A cursor stops and goes on; a statement that changes what it reads reads it as it was.
BEGIN;
DECLARE a368j_cur CURSOR FOR SELECT u.id, c.id FROM a368j_u u JOIN a368j_c c ON c.id < 4 AND a368j_told(c.id) AND c.id <> u.id;
FETCH 2 FROM a368j_cur;
UPDATE a368j_c SET k = 9 WHERE id = 3;
DELETE FROM a368j_c WHERE id = 2;
FETCH ALL FROM a368j_cur;
ROLLBACK;
BEGIN;
DELETE FROM a368j_c d WHERE d.id < 6 AND EXISTS (SELECT 1 FROM a368j_c c WHERE c.id < 9 AND a368j_told(c.id) AND c.id > d.id) RETURNING d.id;
INSERT INTO a368j_c SELECT u.id, 7, 'new' FROM a368j_u u WHERE EXISTS (SELECT 1 FROM a368j_c c WHERE c.id >= 6 AND c.id < 9 AND a368j_told(c.id) AND c.id >= u.id) RETURNING id;
ROLLBACK;
CREATE FUNCTION a368j_adds(int) RETURNS bool LANGUAGE plpgsql VOLATILE AS 'BEGIN INSERT INTO a368j_c VALUES ($1 + 3000, 1, ''added''); RETURN true; END';
BEGIN;
SELECT u.id, c.id FROM a368j_u u JOIN a368j_c c ON c.id > 1998 AND c.id <> u.id WHERE a368j_adds(u.id) AND u.id < 4 LIMIT 5;
SELECT count(*) FROM a368j_c;
ROLLBACK;
-- An outer side without rows; an inner side without any.
SELECT count(*) FROM a368j_u u JOIN a368j_c c ON a368j_told(c.id) AND c.id > u.id WHERE u.id > 99;
SELECT id FROM a368j_u u WHERE NOT EXISTS (SELECT 1 FROM a368j_c c WHERE c.id < 0 AND c.k >= u.k) ORDER BY id;
DROP TABLE a368j_u, a368j_c, a368j_d;
DROP FUNCTION a368j_told, a368j_fails, a368j_adds;
RESET enable_hashjoin; RESET enable_mergejoin; RESET max_parallel_workers_per_gather;
