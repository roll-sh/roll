-- A condition over a FROM sub-select whose own WHERE has an IN or EXISTS, the only item of FROM: checked where its table is read, as when
-- the query is written flat, and not at the join above.
CREATE TABLE o (id int PRIMARY KEY, cust int, st int);
CREATE TABLE l (oid int, n int);
INSERT INTO o SELECT x, x % 500, x % 7 FROM generate_series(1, 10000) x;
INSERT INTO l SELECT x % 10000, x % 11 FROM generate_series(1, 20000) x;
CREATE INDEX o_cust ON o (cust);
ANALYZE o, l;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT q.id FROM (SELECT o.id, o.cust FROM o WHERE o.id IN (SELECT l.oid FROM l WHERE l.n = 3)) q WHERE q.cust = 77;
SELECT q.id FROM (SELECT o.id, o.cust FROM o WHERE o.id IN (SELECT l.oid FROM l WHERE l.n = 3)) q WHERE q.cust = 77 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT o.id, o.cust FROM o WHERE EXISTS (SELECT 1 FROM l WHERE l.oid = o.id AND l.n = 3)) q WHERE q.cust = 77;
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT o.id, o.cust FROM o WHERE NOT EXISTS (SELECT 1 FROM l WHERE l.oid = o.id AND l.n = 3)) q WHERE q.cust = 77;
SELECT count(*), sum(q.id) FROM (SELECT o.id, o.cust FROM o WHERE NOT EXISTS (SELECT 1 FROM l WHERE l.oid = o.id AND l.n = 3)) q WHERE q.cust = 77;
-- Over an expression of its columns, a sub-select, one that reads nothing of it, and a volatile one.
SELECT count(*), sum(q.id) FROM (SELECT o.id, coalesce(o.st, 0) + 1 v FROM o WHERE o.id IN (SELECT l.oid FROM l WHERE l.n = 3)) q WHERE q.v = 4 AND q.id < 100;
SELECT count(*), sum(q.id) FROM (SELECT o.id, (SELECT max(l.n) FROM l WHERE l.oid = o.id) v FROM o WHERE o.id IN (SELECT l.oid FROM l WHERE l.n = 3)) q WHERE q.v = 10 AND q.id < 100;
SELECT count(*) FROM (SELECT o.id FROM o WHERE o.id IN (SELECT l.oid FROM l WHERE l.n = 3)) q WHERE (SELECT false);
CREATE SEQUENCE s;
SELECT count(*) FROM (SELECT o.id, o.cust FROM o WHERE o.id IN (SELECT l.oid FROM l WHERE l.n = 3)) q WHERE q.cust = 77 AND nextval('s') > 0;
SELECT last_value FROM s;
-- Under an outer join inside, whose nullable side it must not go into.
SELECT count(*), count(q.n) FROM (SELECT o.id, l.n FROM o LEFT JOIN l ON l.oid = o.id AND l.n = 3 WHERE o.id IN (SELECT oid FROM l WHERE n = 5)) q WHERE q.n IS NULL AND q.id < 500;
SELECT count(*) FROM (SELECT o.id, l.n FROM o LEFT JOIN l ON l.oid = o.id AND l.n = 3 WHERE o.id IN (SELECT oid FROM l WHERE n = 5)) q WHERE coalesce(q.n, -1) = -1 AND q.id < 500;
DROP TABLE o, l;
DROP SEQUENCE s;
