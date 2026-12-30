-- A join clause of a LATERAL sub-select that is a query level of its own is checked over it, at its Subquery Scan: none goes into it.
CREATE TABLE a368c_a (id int PRIMARY KEY, y int);
INSERT INTO a368c_a SELECT i, i % 7 FROM generate_series(1, 300) i;
CREATE TABLE a368c_b (id int PRIMARY KEY, x int);
INSERT INTO a368c_b SELECT i, nullif(i * 7 % 300, 0) FROM generate_series(1, 2000) i;
CREATE TABLE a368c_e (id int PRIMARY KEY, x int, y int);
INSERT INTO a368c_e SELECT i, i % 3, i * 2 FROM generate_series(1, 5) i;
ANALYZE a368c_a, a368c_b, a368c_e;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368c_a a JOIN a368c_b b ON b.x = a.id JOIN LATERAL (SELECT DISTINCT e.id FROM a368c_e e WHERE e.x = b.id) l ON l.id = a.id;
SELECT a.id, b.id, l.id, l.n FROM a368c_a a JOIN a368c_b b ON b.x = a.id JOIN LATERAL (SELECT e.id + 6 AS id, count(*) AS n FROM a368c_e e WHERE e.x >= b.id - 1 GROUP BY e.id) l ON l.id = a.id ORDER BY 1, 2, 3;
EXPLAIN (COSTS OFF) SELECT sum(l.n) FROM a368c_a a JOIN a368c_b b ON b.x = a.id JOIN LATERAL (SELECT e.id, count(*) AS n FROM a368c_e e WHERE e.x = b.id GROUP BY e.id) l ON l.id = a.id;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a368c_a a JOIN a368c_b b ON b.x = a.id JOIN LATERAL (SELECT DISTINCT e.y FROM a368c_e e WHERE e.id = b.id) l ON l.y = a.id;
SELECT a.id, b.id, l.y FROM a368c_a a JOIN a368c_b b ON b.x = a.id JOIN LATERAL (SELECT DISTINCT e.y + 5 AS y FROM a368c_e e WHERE e.x = b.id) l ON l.y = a.id ORDER BY 1, 2;
DROP TABLE a368c_a, a368c_b, a368c_e;
RESET max_parallel_workers_per_gather;
