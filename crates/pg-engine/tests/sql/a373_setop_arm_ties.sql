-- A set operation's arms read an index in its order where that costs within 1% of the cheapest scans and starts sooner (add_path)
CREATE FUNCTION slow(int) RETURNS boolean LANGUAGE plpgsql IMMUTABLE COST 1000 AS $$BEGIN RETURN $1 % 100 = 0; END$$;
CREATE TABLE p (k int, v int, f text);
INSERT INTO p SELECT i, i % 100, repeat('x', 100) FROM generate_series(1, 3000) i;
CREATE TABLE q (k int, v int, f text);
INSERT INTO q SELECT i, i % 100, repeat('x', 100) FROM generate_series(2000, 5000) i;
CREATE INDEX ON p (k);
CREATE INDEX ON q (k);
VACUUM ANALYZE p;
VACUUM ANALYZE q;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE slow(v) AND v = 0 UNION SELECT k FROM q WHERE slow(v) AND v = 0;
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE slow(v) AND v = 0 UNION SELECT k FROM q WHERE slow(v) AND v = 0 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE slow(v) AND v = 0 UNION SELECT k FROM q WHERE slow(v) AND v = 0 ORDER BY 1 DESC;
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE slow(v) AND v = 0 INTERSECT SELECT k FROM q WHERE slow(v) AND v = 0;
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE slow(v) AND v = 0 EXCEPT SELECT k FROM q WHERE slow(v) AND v = 0 ORDER BY 1;
SELECT k FROM p WHERE slow(v) AND v = 0 UNION SELECT k FROM q WHERE slow(v) AND v = 0 ORDER BY 1 LIMIT 3;
SELECT k FROM p WHERE slow(v) AND v = 0 INTERSECT SELECT k FROM q WHERE slow(v) AND v = 0 ORDER BY 1;
-- Clearly cheaper hashed: it stays, over the cheapest scans
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE v < 90 UNION SELECT k FROM q WHERE v < 90;
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE v < 90 INTERSECT SELECT k FROM q WHERE v < 90;
-- Sequential scans or sorts disabled
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE v < 90 UNION SELECT k FROM q WHERE v < 90;
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE v < 90 INTERSECT SELECT k FROM q WHERE v < 90;
SELECT count(*), sum(k) FROM (SELECT k FROM p WHERE v < 90 UNION SELECT k FROM q WHERE v < 90) s;
SELECT count(*), sum(k) FROM (SELECT k FROM p WHERE v < 90 EXCEPT SELECT k FROM q WHERE v < 90) s;
RESET enable_seqscan;
SET enable_sort = off;
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE slow(v) AND v = 0 UNION SELECT k FROM q WHERE slow(v) AND v = 0 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE slow(v) AND v = 0 UNION SELECT k FROM q WHERE slow(v) AND v = 0 ORDER BY 1 LIMIT 90;
RESET enable_sort;
-- An arm without such an index
EXPLAIN (COSTS OFF) SELECT k FROM p WHERE slow(v) AND v = 0 INTERSECT SELECT k + 0 FROM q WHERE slow(v) AND v = 0;
