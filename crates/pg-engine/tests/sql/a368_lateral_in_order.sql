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
