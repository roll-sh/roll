-- A self-join's clause over a value the kept table's sub-select computes: once the two tables are one it is that scan's own condition.
CREATE TABLE sg (id int PRIMARY KEY, x int, y int);
INSERT INTO sg SELECT i, i % 4, i % 3 FROM generate_series(1, 6) i;
CREATE TABLE sa (id int, x int);
INSERT INTO sa SELECT i, i % 5 FROM generate_series(1, 300) i;
CREATE TABLE sb (id int PRIMARY KEY, x int, y int, pad text);
INSERT INTO sb SELECT i, i % 4, i % 7, repeat('p', 900) FROM generate_series(1, 5000) i;
CREATE TABLE sc (id int PRIMARY KEY, x int, y int);
INSERT INTO sc SELECT i, i % 4, i % 7 FROM generate_series(1, 9) i;
VACUUM ANALYZE sg;
VACUUM ANALYZE sa;
VACUUM ANALYZE sb;
VACUUM ANALYZE sc;
-- (An index-only scan on the key is the cheaper one: the column of the clause was NULL in it.)
SELECT g.id, (SELECT count(*) FROM (SELECT id, g.x x, y, pad FROM sb) q0 JOIN sa q1 ON q1.id = q0.id WHERE q0.id IN (SELECT e.id FROM sb e WHERE e.x = q0.x)) FROM sg g ORDER BY 1;
SELECT g.id, (SELECT count(*) FROM (SELECT id, g.x x, y, pad FROM sb) q0 JOIN sa q1 ON q1.id = q0.id WHERE EXISTS (SELECT FROM sb e WHERE e.id = q0.id AND e.x = q0.x) AND EXISTS (SELECT FROM sb f WHERE f.id = q0.id AND f.y > q0.x)) FROM sg g ORDER BY 1;
-- (Or an error: a clause's value named by a column no one returns.)
SELECT g.id, (SELECT sum(q0.x) FROM (SELECT id, g.x x, y FROM sc) q0 JOIN sa q1 ON q1.id = q0.id WHERE EXISTS (SELECT FROM sc e WHERE e.id = q1.id AND e.x <> q0.x)) FROM sg g ORDER BY 1;
SELECT g.id, (SELECT count(*) || '/' || sum(q0.y) FROM (SELECT g.y y, x, id FROM sc) q0 JOIN sa q1 ON q1.id = q0.id WHERE EXISTS (SELECT FROM sc e WHERE e.id = q1.id AND e.y = q0.y)) FROM sg g ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT g.id, (SELECT count(*) FROM (SELECT id, g.x x, y FROM sc) q0 JOIN sa q1 ON q1.id = q0.id WHERE EXISTS (SELECT FROM sc WHERE id = q1.id AND x <> q0.x)) FROM sg g;
