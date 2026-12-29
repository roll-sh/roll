-- A LATERAL sub-select's equalities make their class in the order they are written in, before an IN's: the rows of the join are estimated by the first one.
CREATE TABLE lwo_a (id int PRIMARY KEY, y int);
INSERT INTO lwo_a SELECT i, i % 7 FROM generate_series(1, 200) i;
CREATE TABLE lwo_m (id int PRIMARY KEY, x int, y int);
INSERT INTO lwo_m SELECT i, nullif((i * 7919) % 2000, 0), i % 7 FROM generate_series(1, 20000) i;
CREATE INDEX ON lwo_m (x);
ANALYZE lwo_a, lwo_m;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT a.id FROM lwo_a a CROSS JOIN LATERAL (SELECT * FROM lwo_m m WHERE m.x = a.y AND m.y = a.y) m;
EXPLAIN (COSTS OFF) SELECT a.id FROM lwo_a a CROSS JOIN LATERAL (SELECT * FROM lwo_m m WHERE m.x = a.y AND m.y = a.y) m WHERE m.y IN (SELECT i.id FROM lwo_m i WHERE i.x < 9);
EXPLAIN (COSTS OFF) SELECT a.id FROM lwo_a a CROSS JOIN LATERAL (SELECT * FROM lwo_m m WHERE m.x = a.y AND m.y = a.y) m WHERE EXISTS (SELECT 1 FROM lwo_m i WHERE i.id = m.y AND i.x > a.id);
SELECT count(*), sum(m.id) FROM lwo_a a CROSS JOIN LATERAL (SELECT * FROM lwo_m m WHERE m.x = a.y AND m.y = a.y) m WHERE m.y IN (SELECT i.y FROM lwo_m i WHERE i.x = a.id UNION ALL SELECT i.y FROM lwo_a i WHERE i.id = a.y);
SELECT count(*), sum(m.id) FROM lwo_a a CROSS JOIN LATERAL (SELECT * FROM lwo_m m WHERE m.x = a.y AND m.y = a.y) m WHERE m.y IN (SELECT DISTINCT i.y FROM lwo_m i WHERE i.x = a.id);
SELECT count(*), sum(m.id) FROM lwo_a a CROSS JOIN LATERAL (SELECT * FROM lwo_m m WHERE m.y = a.y AND m.x = a.y) m WHERE m.x IN (SELECT i.id FROM lwo_m i WHERE i.x > a.id ORDER BY i.id LIMIT 5);
DROP TABLE lwo_a, lwo_m;
