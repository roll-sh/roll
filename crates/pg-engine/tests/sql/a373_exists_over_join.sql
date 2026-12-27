-- An EXISTS over a join, a function or a VALUES list whose WHERE has a sub-select over the row of the query around: a join all the same
SET max_parallel_workers_per_gather = 0;
CREATE TABLE c AS SELECT i id, i % 2 v FROM generate_series(1, 3) i;
CREATE TABLE d AS SELECT i id, 0 v FROM generate_series(1, 2) i;
CREATE TABLE u AS SELECT i id, i % 3 k, 0 v FROM generate_series(1, 6) i;
EXPLAIN (COSTS OFF) SELECT id FROM u WHERE EXISTS (SELECT 1 FROM generate_series(1, 3) z1 (id) WHERE z1.id = u.k AND (SELECT max(id) FROM c z2 WHERE z2.v = u.v) > 0);
SELECT id FROM u WHERE EXISTS (SELECT 1 FROM generate_series(1, 3) z1 (id) WHERE z1.id = u.k AND (SELECT max(id) FROM c z2 WHERE z2.v = u.v) > 0) ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT id FROM u WHERE EXISTS (SELECT 1 FROM (VALUES (1), (2)) z1 (id) WHERE z1.id = u.k AND EXISTS (SELECT 1 FROM c z2 WHERE z2.v = u.v));
SELECT id FROM u WHERE EXISTS (SELECT 1 FROM (VALUES (1), (2)) z1 (id) WHERE z1.id = u.k AND EXISTS (SELECT 1 FROM c z2 WHERE z2.v = u.v)) ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 LEFT JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND NOT EXISTS (SELECT 1 FROM c z2 WHERE z2.id = u.id));
SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 LEFT JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND NOT EXISTS (SELECT 1 FROM c z2 WHERE z2.id = u.id)) ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT id FROM u WHERE EXISTS (SELECT 1 FROM generate_series(1, 3) z1 (id) WHERE z1.id = u.k AND EXISTS (SELECT 1 FROM c z2 WHERE z2.v = u.v));
SELECT id FROM u WHERE EXISTS (SELECT 1 FROM generate_series(1, 3) z1 (id) WHERE z1.id = u.k AND EXISTS (SELECT 1 FROM c z2 WHERE z2.v = u.v)) ORDER BY 1;
-- The outer join's sides swapped in the sub-select's plan: a projection stands between its WHERE and the join
EXPLAIN (COSTS OFF) SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 LEFT JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND u.v = 0);
SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 LEFT JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND u.v = 0) ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 LEFT JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND EXISTS (SELECT 1 FROM c z2 WHERE z2.id = u.id));
SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 LEFT JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND EXISTS (SELECT 1 FROM c z2 WHERE z2.id = u.id)) ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 LEFT JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND (SELECT max(id) FROM c z2 WHERE z2.v = u.v) > 0);
SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 LEFT JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND (SELECT max(id) FROM c z2 WHERE z2.v = u.v) > 0) ORDER BY 1;
-- A volatile one inside: a sub-select still
SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND EXISTS (SELECT 1 FROM c z2 WHERE z2.v = u.v AND random() < 2)) ORDER BY 1;
-- Over an inner join
ANALYZE c, d, u;
EXPLAIN (COSTS OFF) SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 JOIN d y ON y.id <= z1.id WHERE z1.id = u.k AND (SELECT max(id) FROM c z2 WHERE z2.v = u.v) > 0);
SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND (SELECT max(id) FROM c z2 WHERE z2.v = u.v) > 0) ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 JOIN d y ON y.id <= z1.id WHERE z1.id = u.k AND EXISTS (SELECT 1 FROM c z2 WHERE z2.v = u.v));
SELECT id FROM u WHERE EXISTS (SELECT 1 FROM c z1 JOIN d y ON y.id = z1.id WHERE z1.id = u.k AND EXISTS (SELECT 1 FROM c z2 WHERE z2.v = u.v)) ORDER BY 1;
