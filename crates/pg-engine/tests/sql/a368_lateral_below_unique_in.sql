-- A LATERAL sub-select below an IN or EXISTS that is an inner join, its sub-select being unique, with another one below it.
CREATE TABLE lbu_a (id int PRIMARY KEY, x int, y int);
INSERT INTO lbu_a SELECT i, nullif((i * 7919) % 5000, 0), i % 7 FROM generate_series(1, 20000) i;
CREATE TABLE lbu_m (id int PRIMARY KEY, x int, y int);
INSERT INTO lbu_m SELECT i, nullif((i * 7919) % 300, 0), i % 7 FROM generate_series(1, 3000) i;
CREATE INDEX ON lbu_m (x);
CREATE TABLE lbu_s (id int PRIMARY KEY, x int, y int);
INSERT INTO lbu_s SELECT i, nullif((i * 7919) % 50, 0), i % 7 FROM generate_series(1, 200) i;
ANALYZE lbu_a, lbu_m, lbu_s;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT a.id FROM lbu_a a JOIN LATERAL (SELECT m.id, m.y FROM lbu_m m WHERE m.id = a.x) l ON l.y = a.y WHERE a.id IN (SELECT DISTINCT i.x FROM lbu_s i WHERE i.y = l.y) AND EXISTS (SELECT 1 FROM lbu_s e WHERE e.id = l.id AND e.y > 2);
EXPLAIN (COSTS OFF) SELECT a.id FROM lbu_a a JOIN LATERAL (SELECT m.id, m.y FROM lbu_m m WHERE m.id = a.x) l ON l.y = a.y WHERE EXISTS (SELECT 1 FROM lbu_s i WHERE i.x = a.y) AND EXISTS (SELECT 1 FROM lbu_s e WHERE e.id = l.id AND e.y > 2);
SELECT count(*), sum(a.id) FROM lbu_a a JOIN LATERAL (SELECT m.id, m.y FROM lbu_m m WHERE m.id = a.x) l ON l.y >= a.y WHERE a.id % 200 IN (SELECT DISTINCT i.x FROM lbu_s i WHERE i.y = l.y) AND EXISTS (SELECT 1 FROM lbu_s e WHERE e.id = l.id AND e.y > 2);
SELECT count(*), sum(a.id), sum(l.x) FROM lbu_a a JOIN LATERAL (SELECT m.id, m.x + 1 AS x, coalesce(m.y, 0) AS y FROM lbu_m m WHERE m.id = a.x) l ON l.y >= a.y WHERE l.x IN (SELECT i.id FROM lbu_s i WHERE i.y < l.y) AND a.y IN (SELECT max(i.y) FROM lbu_s i WHERE i.x = l.y GROUP BY i.x UNION ALL SELECT i.y FROM lbu_s i WHERE i.id = a.y);
SELECT count(*), sum(a.id), sum(l.x) FROM lbu_a a LEFT JOIN LATERAL (SELECT m.id, m.x + 1 AS x, m.y FROM lbu_m m WHERE m.id = a.x AND m.y <> a.y) l ON l.y > a.y LEFT JOIN LATERAL (SELECT s.id, s.y FROM lbu_s s WHERE s.id = l.x) k ON k.y >= a.y WHERE a.y IN (SELECT i.id FROM lbu_s i WHERE i.y < l.y) AND NOT EXISTS (SELECT 1 FROM lbu_s i WHERE i.x = l.x) AND k.y IN (SELECT DISTINCT i.y FROM lbu_s i WHERE i.x = k.id % 50);
SELECT count(*), sum(b.id), sum(l.y) FROM lbu_a a JOIN LATERAL (SELECT m.id, m.y FROM lbu_m m WHERE m.id = a.x) l ON true JOIN lbu_s b ON b.id = l.id WHERE a.y IN (SELECT i.id FROM lbu_s i) AND a.y IN (SELECT DISTINCT i.y FROM lbu_s i WHERE i.x = l.id);
DROP TABLE lbu_a, lbu_m, lbu_s;
