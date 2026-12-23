-- INTERSECT emits the first input's copy of equal values. Both arms have
-- 400 estimated groups before ANALYZE, even with a cast on the left input.
CREATE TABLE left_arm(i int, n numeric, flag bool) WITH (autovacuum_enabled=off);
CREATE TABLE right_arm(i bigint, n numeric, flag bool, pad text) WITH (autovacuum_enabled=off);
INSERT INTO left_arm VALUES (1, 1.50, true), (2, 1.50, false), (1, 1.50, true);
INSERT INTO right_arm VALUES (1, 1.500, true), (2, 1.500, false), (1, 1.500, true), (3, 3.750, true);
EXPLAIN SELECT i, n, flag FROM left_arm INTERSECT SELECT i, n, flag FROM right_arm;
SELECT i, n, flag FROM left_arm INTERSECT SELECT i, n, flag FROM right_arm ORDER BY i;
SELECT i, n, flag FROM right_arm INTERSECT SELECT i, n, flag FROM left_arm ORDER BY i;
SELECT i, n, flag FROM left_arm INTERSECT ALL SELECT i, n, flag FROM right_arm ORDER BY i;
SELECT i, n FROM left_arm INTERSECT SELECT i, n FROM right_arm ORDER BY i;
SELECT i, n FROM right_arm INTERSECT SELECT i, n FROM left_arm ORDER BY i;
-- The filter makes the right input smaller. EXCEPT always keeps the left.
EXPLAIN SELECT n, flag FROM left_arm INTERSECT SELECT n, flag FROM right_arm WHERE n > 1;
SELECT n, flag FROM left_arm INTERSECT SELECT n, flag FROM right_arm WHERE n > 1 ORDER BY flag;
EXPLAIN SELECT n, flag FROM left_arm EXCEPT SELECT n, flag FROM right_arm;
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT i, n FROM left_arm INTERSECT SELECT i, n FROM right_arm;
SELECT i, n, flag FROM left_arm INTERSECT SELECT i, n, flag FROM right_arm ORDER BY i;
SELECT i, n, flag FROM right_arm INTERSECT SELECT i, n, flag FROM left_arm ORDER BY i;
SELECT i, n, flag FROM left_arm INTERSECT ALL SELECT i, n, flag FROM right_arm ORDER BY i;
RESET enable_hashagg;

-- More rows on the left, but fewer distinct values. Two expressions on n
-- still read one variable. A grouped arm or nested UNION has its own estimate.
INSERT INTO left_arm SELECT 1, 1.50, true FROM generate_series(1, 12);
ANALYZE left_arm;
ANALYZE right_arm;
EXPLAIN SELECT abs(n) FROM right_arm INTERSECT SELECT abs(n) FROM left_arm;
SELECT abs(n) FROM left_arm INTERSECT SELECT abs(n) FROM right_arm;
SELECT abs(n) FROM right_arm INTERSECT SELECT abs(n) FROM left_arm;
SELECT n, n+1 FROM right_arm INTERSECT SELECT n, n+1 FROM left_arm;
SELECT n+0, n+1 FROM left_arm INTERSECT SELECT n+0, n+1 FROM right_arm;
SELECT i, n FROM right_arm INTERSECT SELECT i, n FROM left_arm ORDER BY i;
SELECT DISTINCT n FROM left_arm INTERSECT SELECT n FROM right_arm;
(SELECT n FROM left_arm UNION ALL SELECT n FROM left_arm) INTERSECT SELECT n FROM right_arm;
SET enable_hashagg = off;
SELECT i, n FROM right_arm INTERSECT SELECT i, n FROM left_arm ORDER BY i;
SELECT abs(n) FROM right_arm INTERSECT ALL SELECT abs(n) FROM left_arm;
RESET enable_hashagg;
