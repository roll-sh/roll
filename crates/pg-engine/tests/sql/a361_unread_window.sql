-- A window function of a FROM subquery that the query doesn't read is not computed
-- (remove_unused_subquery_outputs makes its output a NULL; a window left without functions is not active: no
-- WindowAgg and no Sort for it), so the subquery's rows come as its FROM gives them; a volatile argument keeps
-- the function. The subquery's scan stays where the query reads only some of its columns. Above a window
-- subquery's Subquery Scan the columns are the subquery's own (agent 361).
CREATE TABLE a361u (id int PRIMARY KEY, e int NOT NULL, c float8, t text) WITH (autovacuum_enabled = off);
INSERT INTO a361u SELECT g, (g * 37) % 11, g / 7.0, 'row ' || g FROM generate_series(1, 300) g;
ANALYZE a361u;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT 1 FROM (SELECT count(*) OVER () FROM a361u) s;
EXPLAIN (COSTS OFF) SELECT id FROM (SELECT id, count(*) OVER (PARTITION BY e) c FROM a361u) s;
EXPLAIN (COSTS OFF) SELECT id FROM (SELECT id, row_number() OVER (ORDER BY e) rn, count(*) OVER (PARTITION BY e) c FROM a361u) s;
EXPLAIN (COSTS OFF) SELECT id, rn FROM (SELECT id, row_number() OVER (ORDER BY e) rn, count(*) OVER (PARTITION BY id) c FROM a361u) s;
EXPLAIN (COSTS OFF) SELECT id FROM (SELECT id, sum(random()) OVER () c FROM a361u) s;
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT id, lag(id) OVER (ORDER BY e) c FROM a361u) s;
EXPLAIN (COSTS OFF) SELECT x.id FROM a361u x JOIN (SELECT id, count(*) OVER (PARTITION BY e) c FROM a361u) s ON s.id = x.id;
-- The Subquery Scan's columns by the subquery's alias.
EXPLAIN (COSTS OFF) SELECT r % 3, count(*) FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361u) s GROUP BY r % 3;
EXPLAIN (COSTS OFF) SELECT sum(r), count(DISTINCT id) FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361u) s;
EXPLAIN (COSTS OFF) SELECT id, r FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361u) s ORDER BY r;
EXPLAIN (COSTS OFF) SELECT id FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361u) s WHERE r = 5;
EXPLAIN (COSTS OFF) SELECT id, r FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361u) s WHERE id % 2 = 0 ORDER BY r;
-- The rows come as the windows' input gives them once no window is computed.
SELECT id FROM (SELECT id, count(*) OVER (PARTITION BY e) c FROM a361u) s LIMIT 5;
SELECT id, rn FROM (SELECT id, row_number() OVER (ORDER BY e, id) rn, count(*) OVER (PARTITION BY id) c FROM a361u) s LIMIT 5;
SELECT count(*), sum(id) FROM (SELECT id, lag(id) OVER (ORDER BY e) c FROM a361u) s;
SELECT id, c FROM (SELECT id, count(*) OVER (PARTITION BY e) c FROM a361u) s ORDER BY id LIMIT 3;
DROP TABLE a361u;
