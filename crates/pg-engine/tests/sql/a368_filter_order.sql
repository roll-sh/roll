-- A filter over a set operation, a VALUES list, a function, a CTE or a sub-select checks its cheap conditions before one with a
-- sub-select (order_qual_clauses), as over a table: what the sub-select's condition would raise isn't, for a row they leave out.
CREATE TABLE fa (id int PRIMARY KEY, u int, v text);
INSERT INTO fa SELECT i, i, 'v' || i FROM generate_series(1, 20) i;
CREATE TABLE fb (id int PRIMARY KEY, u int, v text COLLATE "C");
INSERT INTO fb SELECT i, i, 'v' || i FROM generate_series(1, 20) i;
ANALYZE fa;
ANALYZE fb;
-- (1 / (id - 1) is raised for the row with id 1 only.)
SELECT count(*) FROM (SELECT id, u FROM fa UNION ALL SELECT id, u FROM fb) q WHERE q.u = (SELECT 1 / (z.id - 1) + z.id FROM fb z WHERE z.id = q.id) AND q.id > 1;
SELECT count(*) FROM (SELECT id, u FROM fa UNION SELECT id, u FROM fb) q WHERE q.u = (SELECT 1 / (z.id - 1) + z.id FROM fb z WHERE z.id = q.id) AND q.id > 1;
SELECT count(*) FROM (VALUES (1, 1), (2, 3), (3, 3)) q(id, u) WHERE q.u = (SELECT 1 / (z.id - 1) + z.id FROM fb z WHERE z.id = q.id) AND q.id > 1;
SELECT count(*) FROM generate_series(1, 5) q(id) WHERE q.id = (SELECT 1 / (z.id - 1) + z.id FROM fb z WHERE z.id = q.id) AND q.id > 1;
WITH q AS MATERIALIZED (SELECT id, u FROM fa) SELECT count(*) FROM q WHERE q.u = (SELECT 1 / (z.id - 1) + z.id FROM fb z WHERE z.id = q.id) AND q.id > 1;
SELECT count(*) FROM (SELECT id, u FROM fa ORDER BY id LIMIT 9) q WHERE q.u = (SELECT 1 / (z.id - 1) + z.id FROM fb z WHERE z.id = q.id) AND q.id > 1;
EXPLAIN (COSTS OFF) SELECT * FROM (VALUES (1, 1), (2, 3), (3, 3)) q(id, u) WHERE q.u = (SELECT z.u FROM fb z WHERE z.id = q.id) AND q.id > 1;
