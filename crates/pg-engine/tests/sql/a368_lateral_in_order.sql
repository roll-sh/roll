-- IN and = ANY of a sub-select that is a query level of its own (DISTINCT, GROUP BY, LIMIT, UNION) and reads this level's rows:
-- its join comes before a join of tables it reads nothing of.
CREATE TABLE lio_o (id int PRIMARY KEY, s int);
INSERT INTO lio_o SELECT g, g % 5 FROM generate_series(1, 6) g;
CREATE TABLE lio_a (id int, x int, s int);
INSERT INTO lio_a SELECT g, nullif(g % 7, 3), g % 5 FROM generate_series(1, 40) g;
CREATE TABLE lio_b AS SELECT * FROM lio_a;
CREATE TABLE lio_c (id int, x int, s int);
INSERT INTO lio_c SELECT g, g % 45, nullif(g % 5, 4) FROM generate_series(1, 200) g;
ANALYZE lio_o, lio_a, lio_b, lio_c;
SET max_parallel_workers_per_gather = 0;
-- Distinct on what is compared: an inner join.
EXPLAIN (COSTS OFF) SELECT a.id, b.id FROM lio_a a JOIN lio_b b ON a.x <> b.x WHERE b.x IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = b.id);
SELECT count(*), sum(a.id), sum(b.id) FROM lio_a a JOIN lio_b b ON a.x <> b.x WHERE b.x IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = b.id);
EXPLAIN (COSTS OFF) SELECT a.id, b.id FROM lio_a a, lio_b b WHERE b.x IN (SELECT c.s FROM lio_c c WHERE c.x = b.id GROUP BY c.s);
SELECT count(*), sum(a.id), sum(b.id) FROM lio_a a, lio_b b WHERE b.x IN (SELECT c.s FROM lio_c c WHERE c.x = b.id GROUP BY c.s);
-- Not distinct on it: a semi join, without a Memoize.
SELECT count(*), sum(a.id), sum(b.id) FROM lio_a a JOIN lio_b b ON a.x <> b.x WHERE b.x = ANY (SELECT count(*) FROM lio_c c WHERE c.x = b.id GROUP BY c.s);
EXPLAIN (COSTS OFF) SELECT a.id, b.id FROM lio_a a JOIN lio_b b ON a.x <> b.x WHERE b.x > ANY (SELECT c.s FROM lio_c c WHERE c.x = b.id ORDER BY c.id LIMIT 3);
SELECT count(*), sum(a.id), sum(b.id) FROM lio_a a JOIN lio_b b ON a.x <> b.x WHERE b.x > ANY (SELECT c.s FROM lio_c c WHERE c.x = b.id ORDER BY c.id LIMIT 3);
SELECT count(*), sum(a.id), sum(b.id) FROM lio_a a JOIN lio_b b ON a.x <> b.x WHERE b.x <> ANY (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = b.id);
-- Inside a sub-select, with a value of the query around it.
EXPLAIN (COSTS OFF) SELECT o.id, (SELECT count(*) FROM lio_a a JOIN lio_b b ON a.x <> b.x WHERE b.x IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = b.id AND c.s >= o.s)) FROM lio_o o;
SELECT o.id, (SELECT count(*) FROM lio_a a JOIN lio_b b ON a.x <> b.x WHERE b.x IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = b.id AND c.s >= o.s)) FROM lio_o o ORDER BY 1;
-- Reading both tables it comes after their join.
SELECT count(*), sum(a.id), sum(b.id) FROM lio_a a JOIN lio_b b ON a.x <> b.x WHERE b.x IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = b.id AND c.s <> a.s);
-- Below a NOT EXISTS or EXISTS of a sub-select in FROM: the LATERAL's condition is a clause of the join, not a filter for each row.
EXPLAIN (COSTS OFF) SELECT q.id, o.s FROM (SELECT a.id, l.id AS i FROM lio_a a JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON true WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id) AND NOT EXISTS (SELECT 1 FROM lio_o z WHERE z.id = a.id AND z.s > l.s)) q JOIN lio_o o ON o.id = q.id;
SELECT count(*), sum(q.id), sum(q.i), sum(o.s) FROM (SELECT a.id, l.id AS i FROM lio_a a JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON true WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id) AND NOT EXISTS (SELECT 1 FROM lio_o z WHERE z.id = a.id AND z.s > l.s)) q JOIN lio_o o ON o.id = q.id;
SELECT count(*), sum(q.id), sum(q.i), sum(o.s) FROM (SELECT a.id, l.id AS i FROM lio_a a JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON true WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id) AND EXISTS (SELECT 1 FROM lio_c z WHERE z.x = a.id AND z.s = l.s)) q JOIN lio_o o ON o.id = q.id;
SELECT o.id, q.i, q.v FROM lio_o o LEFT JOIN (SELECT a.id, l.id AS i, coalesce(l.s, 7) + 1 AS v FROM lio_a a JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON true WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id) AND NOT EXISTS (SELECT 1 FROM lio_o z WHERE z.id = a.id AND z.s > l.s)) q ON o.id = q.id ORDER BY o.id;
SELECT o.id, q.i FROM lio_o o LEFT JOIN (SELECT a.id, l.id AS i FROM lio_a a LEFT JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON true WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id) AND NOT EXISTS (SELECT 1 FROM lio_o z WHERE z.id = a.id AND z.s > l.s) AND l.s IS NOT NULL) q ON o.id = q.id ORDER BY o.id;
SELECT count(*) FROM (SELECT a.id FROM lio_a a JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON true WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id) AND NOT EXISTS (SELECT 1 FROM lio_o z WHERE z.id = a.id AND z.s > l.s) AND l.id IS NULL) q JOIN lio_o o ON o.id = q.id;
-- The IN being the only one there.
EXPLAIN (COSTS OFF) SELECT q.id, o.s FROM (SELECT a.id, l.id AS i FROM lio_a a JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON true WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id)) q JOIN lio_o o ON o.id = q.id;
SELECT count(*), sum(q.id), sum(q.i), sum(o.s) FROM (SELECT a.id, l.id AS i FROM lio_a a JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON true WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id)) q JOIN lio_o o ON o.id = q.id;
SELECT o.id, q.i, q.v FROM lio_o o LEFT JOIN (SELECT a.id, l.id AS i, coalesce(l.s, 7) + 1 AS v FROM lio_a a JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON true WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id)) q ON o.id = q.id ORDER BY o.id;
-- Beside an IN of one row, an aggregate's, which is an inner join.
EXPLAIN (COSTS OFF) SELECT max(a.s), count(*) FROM lio_a a JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON l.s = a.s WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id) AND l.s IN (SELECT max(c.s) FROM lio_c c WHERE c.x = l.id AND c.id > a.s);
SELECT max(a.s), count(*), sum(l.id) FROM lio_a a JOIN LATERAL (SELECT b.id, b.s FROM lio_b b WHERE b.id = a.id) l ON l.s = a.s WHERE a.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = l.id) AND l.s IN (SELECT max(c.s) FROM lio_c c WHERE c.x = l.id AND c.id > a.s);
-- What is compared equals a column of the table the sub-select reads: joined with that one, the comparison over the sub-select.
EXPLAIN (COSTS OFF) SELECT count(*) FROM lio_o o JOIN lio_c b ON b.s = o.id WHERE o.id IN (SELECT DISTINCT z.id FROM lio_o z WHERE z.s = b.x);
SELECT count(*), sum(o.id), sum(b.id) FROM lio_o o JOIN lio_c b ON b.s = o.id WHERE o.id IN (SELECT DISTINCT z.id FROM lio_o z WHERE z.s = b.x);
SELECT count(*), sum(o.id), sum(b.id) FROM lio_o o JOIN lio_c b ON b.s = o.id WHERE o.id IN (SELECT z.id FROM lio_o z WHERE z.s >= b.x GROUP BY z.id);
-- One row of an aggregate, or distinct on what is compared: unique. Under a Memoize its keys have what is compared.
EXPLAIN (VERBOSE, COSTS OFF) SELECT b.id FROM lio_b b WHERE b.x IN (SELECT max(c.id) FROM lio_c c WHERE c.x = b.s) AND b.s IN (SELECT max(c.s) FROM lio_c c WHERE c.x = b.id);
EXPLAIN (VERBOSE, COSTS OFF) SELECT b.id FROM lio_b b WHERE b.s IN (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = b.id);
EXPLAIN (COSTS OFF) SELECT count(*) FROM lio_o o JOIN lio_c b ON b.s = o.id JOIN LATERAL (SELECT DISTINCT z.id FROM lio_o z WHERE z.s = b.x) l ON l.id = o.id;
SELECT count(*), sum(b.id), sum(l.id) FROM lio_o o JOIN lio_c b ON b.s = o.id JOIN LATERAL (SELECT DISTINCT z.id FROM lio_o z WHERE z.s = b.x) l ON l.id = o.id;
SELECT count(*), sum(b.id), sum(l.n) FROM lio_o o JOIN lio_c b ON b.s >= o.id JOIN LATERAL (SELECT z.id, count(*) AS n FROM lio_o z WHERE z.s <= b.x GROUP BY z.id) l ON l.id = o.id AND l.n < b.s;
-- The same value read by the sub-select comes with others that are compared: what the Memoize has of it isn't theirs.
CREATE TABLE lio_m AS SELECT g AS id, g % 3 AS x, 1 + g % 5 AS s FROM generate_series(1, 600) g;
ANALYZE lio_m;
EXPLAIN (COSTS OFF) SELECT count(*) FROM lio_o o JOIN lio_m b ON b.s = o.id WHERE o.id IN (SELECT DISTINCT z.id FROM lio_o z WHERE z.s <= b.x);
SELECT b.x, b.s, count(*) FROM lio_o o JOIN lio_m b ON b.s = o.id WHERE o.id IN (SELECT DISTINCT z.id FROM lio_o z WHERE z.s <= b.x) GROUP BY b.x, b.s ORDER BY 1, 2;
SELECT b.x, b.s, count(*), sum(l.n) FROM lio_o o JOIN lio_m b ON b.s = o.id JOIN LATERAL (SELECT z.id, count(*) AS n FROM lio_o z WHERE z.s <= b.x GROUP BY z.id) l ON l.id = o.id GROUP BY b.x, b.s ORDER BY 1, 2;
SELECT b.x, b.s, count(*) FROM lio_m b WHERE b.s IN (SELECT max(z.id) FROM lio_o z WHERE z.s <= b.x) GROUP BY b.x, b.s ORDER BY 1, 2;
DROP TABLE lio_m;
-- Distinct by one equality, compared by another: rows that are equal then come once all the same.
CREATE COLLATION lio_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE lio_t (id int, t text, c char(3), u text COLLATE lio_ci);
INSERT INTO lio_t VALUES (1, 'a', 'a', 'a'), (1, 'A', 'a ', 'A'), (1, 'a ', 'A', 'a '), (2, 'b', 'b', 'B');
SELECT x.id, count(*) FROM lio_t x JOIN lio_a a ON a.id <= 2 WHERE x.u = ANY (SELECT DISTINCT y.t FROM lio_t y WHERE y.id = x.id) GROUP BY 1 ORDER BY 1;
SELECT x.id, count(*) FROM lio_t x JOIN lio_a a ON a.id <= 2 WHERE x.c = ANY (SELECT DISTINCT y.t::bpchar FROM lio_t y WHERE y.id = x.id) GROUP BY 1 ORDER BY 1;
SELECT x.id, count(*) FROM lio_t x JOIN lio_a a ON a.id <= 2 WHERE x.t = ANY (SELECT DISTINCT y.c FROM lio_t y WHERE y.id = x.id) GROUP BY 1 ORDER BY 1;
CREATE FUNCTION lio_parity(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT $1 % 2 OPERATOR(pg_catalog.=) $2 % 2';
CREATE SCHEMA lio_ops;
CREATE OPERATOR lio_ops.= (LEFTARG = int, RIGHTARG = int, FUNCTION = lio_parity);
SELECT count(*) FROM lio_a a JOIN lio_b b ON a.x <> b.x WHERE b.x OPERATOR(lio_ops.=) ANY (SELECT DISTINCT c.s FROM lio_c c WHERE c.x = b.id);
DROP OPERATOR lio_ops.= (int, int);
DROP SCHEMA lio_ops;
DROP FUNCTION lio_parity(int, int);
DROP TABLE lio_t, lio_o, lio_a, lio_b, lio_c;
DROP COLLATION lio_ci;
