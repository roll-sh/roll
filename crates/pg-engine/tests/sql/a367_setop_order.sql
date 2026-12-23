-- golden: raw-order
-- Each scan reads 10,000 rows, but the operation only sorts a few groups.
-- When costs tie within 1%, PostgreSQL keeps the path with ordering keys.
CREATE TABLE arms(k int, lo int, hi int, x bool) WITH (autovacuum_enabled=off);
INSERT INTO arms SELECT i%8, i%57, i%58, true FROM generate_series(1,10000) i;
ANALYZE arms;
EXPLAIN SELECT x, count(*) FROM arms GROUP BY x INTERSECT SELECT x, count(*) FROM arms GROUP BY x;
EXPLAIN SELECT k FROM arms GROUP BY k INTERSECT SELECT k FROM arms GROUP BY k LIMIT 3;
SELECT k FROM arms GROUP BY k INTERSECT SELECT k FROM arms GROUP BY k LIMIT 3;
SELECT k, count(*) FROM arms GROUP BY k INTERSECT ALL SELECT k, count(*) FROM arms GROUP BY k;
SELECT k FROM arms GROUP BY k EXCEPT SELECT k+4 FROM arms GROUP BY k;
SELECT k FROM arms GROUP BY k EXCEPT ALL SELECT k+4 FROM arms GROUP BY k LIMIT 2;
-- The cost of sorting the groups crosses the threshold between lo and hi.
EXPLAIN SELECT lo FROM arms GROUP BY lo INTERSECT SELECT lo FROM arms GROUP BY lo;
EXPLAIN SELECT hi FROM arms GROUP BY hi INTERSECT SELECT hi FROM arms GROUP BY hi;
SELECT lo FROM arms GROUP BY lo INTERSECT SELECT lo FROM arms GROUP BY lo LIMIT 2;
-- A LIMIT changes both costs. The two paths are compared again.
EXPLAIN SELECT hi FROM arms GROUP BY hi INTERSECT SELECT hi FROM arms GROUP BY hi LIMIT 2;
EXPLAIN (COSTS OFF) SELECT hi FROM arms GROUP BY hi INTERSECT SELECT hi FROM arms GROUP BY hi LIMIT 58;
SELECT hi FROM arms GROUP BY hi INTERSECT SELECT hi FROM arms GROUP BY hi LIMIT 2;
SET enable_sort = off;
EXPLAIN SELECT k FROM arms GROUP BY k INTERSECT SELECT k FROM arms GROUP BY k;
SELECT k FROM arms GROUP BY k INTERSECT SELECT k FROM arms GROUP BY k LIMIT 3;
RESET enable_sort;
