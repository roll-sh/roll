-- A FROM subquery with window functions is a query level of its own (is_simple_subquery never pulls it up):
-- its ORDER BY, LIMIT and DISTINCT are inside its Subquery Scan; a clause goes into it only on columns every
-- window partitions by (check_output_expressions), below the windows; a clause on a window function's value
-- stays on its scan or becomes the WindowAgg's run condition; the scan shows where its target list isn't the
-- subquery's (a resjunk window key, a column left unread, a computed group key above it). A subquery planned
-- apart whose scan is dropped is still charged for it when it carries a resjunk column (agent 361).
CREATE TABLE a361v (id int PRIMARY KEY, e int NOT NULL, c float8, t text) WITH (autovacuum_enabled = off);
INSERT INTO a361v SELECT g, (g * 37) % 11, g / 7.0, 'row ' || g FROM generate_series(1, 300) g;
ANALYZE a361v;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT id FROM (SELECT id, count(*) OVER (PARTITION BY e) c FROM a361v ORDER BY e) s;
EXPLAIN (COSTS OFF) SELECT id FROM (SELECT id, count(*) OVER (PARTITION BY e) c FROM a361v LIMIT 10) s;
EXPLAIN (COSTS OFF) SELECT id FROM (SELECT DISTINCT id, count(*) OVER (PARTITION BY e) c FROM a361v) s;
EXPLAIN (COSTS OFF) SELECT id, c FROM (SELECT id, count(*) OVER (PARTITION BY e) c FROM a361v ORDER BY e LIMIT 5) s;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT id, row_number() OVER (ORDER BY id) r FROM a361v) s WHERE r < 3;
EXPLAIN (COSTS OFF) SELECT id FROM (SELECT id, row_number() OVER (ORDER BY c) r FROM a361v) s WHERE r < 3;
EXPLAIN (COSTS OFF) SELECT id FROM (SELECT id, row_number() OVER (ORDER BY c) r FROM a361v) s WHERE r = 3;
EXPLAIN (COSTS OFF) SELECT id, e FROM (SELECT id, e, row_number() OVER (PARTITION BY e ORDER BY id) r FROM a361v) s WHERE r < 3;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT id, e, count(*) OVER (PARTITION BY e) n FROM a361v) s WHERE e = 3;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT id, e, count(*) OVER (PARTITION BY e) n FROM a361v) s WHERE id = 3;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT id, e, count(*) OVER (PARTITION BY e) n, rank() OVER (PARTITION BY e, id ORDER BY c) k FROM a361v) s WHERE e = 3 AND id < 50;
EXPLAIN (COSTS OFF) SELECT r % 3, count(*) FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361v) s GROUP BY r % 3;
EXPLAIN (COSTS OFF) SELECT sum(r), count(DISTINCT id) FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361v) s;
EXPLAIN (COSTS OFF) SELECT x.id, s.n FROM a361v x JOIN (SELECT id, count(*) OVER (PARTITION BY e) n FROM a361v) s ON s.id = x.id WHERE x.id < 20;
SELECT id FROM (SELECT id, count(*) OVER (PARTITION BY e) c FROM a361v ORDER BY e, id) s LIMIT 4;
SELECT id, c FROM (SELECT id, count(*) OVER (PARTITION BY e) c FROM a361v ORDER BY e, id LIMIT 5) s;
SELECT * FROM (SELECT id, row_number() OVER (ORDER BY id) r FROM a361v) s WHERE r < 3;
SELECT * FROM (SELECT id, e, count(*) OVER (PARTITION BY e) n FROM a361v) s WHERE e = 3 ORDER BY id LIMIT 3;
SELECT * FROM (SELECT id, e, count(*) OVER (PARTITION BY e) n FROM a361v) s WHERE id = 3;
SELECT r % 3, count(*) FROM (SELECT id, row_number() OVER (ORDER BY c) AS r FROM a361v) s GROUP BY r % 3 ORDER BY 1;
-- A clause on a column every window partitions by still stays above the windows when it compares by another
-- operator family than the partition's equality (record_image_ops' *= tells 1.0 from 1.00, which one
-- partition holds): qual_is_pushdown_safe. Pushed below, the count would be 1.
CREATE TYPE a361v_rec AS (x numeric);
CREATE TABLE a361v_p (id int, a a361v_rec);
INSERT INTO a361v_p VALUES (1, ROW(1.00)), (2, ROW(1.0)), (3, ROW(2.0));
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT id, a, count(*) OVER (PARTITION BY a) AS cnt FROM a361v_p) s WHERE a *= ROW(1.0)::a361v_rec;
SELECT * FROM (SELECT id, a, count(*) OVER (PARTITION BY a) AS cnt FROM a361v_p) s WHERE a *= ROW(1.0)::a361v_rec;
SELECT * FROM (SELECT id, a, count(*) OVER (PARTITION BY a) AS cnt FROM a361v_p) s WHERE a = ROW(1.0)::a361v_rec ORDER BY id;
DROP TABLE a361v_p;
DROP TYPE a361v_rec;
-- A subquery kept apart for its ORDER BY, read through its physical target list: its dropped scan's charge.
EXPLAIN SELECT sum(id) FROM (SELECT id FROM a361v ORDER BY e) s;
EXPLAIN SELECT sum(id) FROM (SELECT id FROM a361v ORDER BY e LIMIT 100) s;
EXPLAIN SELECT sum(id), sum(e) FROM (SELECT id, e FROM a361v ORDER BY c) s;
EXPLAIN SELECT x.id FROM a361v x JOIN (SELECT id FROM a361v ORDER BY e) s ON s.id = x.id;
DROP TABLE a361v;
