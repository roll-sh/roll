-- An Aggregate over a projection of which it reads some outputs (roll's aggregate then reads a
-- projection of those alone, its expressions renumbered): grouped sums over a join (TPC-H q11's
-- shape, with its HAVING over a sub-select), FILTER, an ORDER BY inside an aggregate,
-- DISTINCT, a GroupAggregate whose input is sorted for it, a correlated sub-select whose
-- aggregate's input is a bitmap heap scan (opened again for every outer row), a hashed
-- aggregation past work_mem, and count(*), which reads no column (alone, over chains of joins, and
-- over outputs that aren't columns).
CREATE TABLE a360_n (id int PRIMARY KEY, g int NOT NULL, v numeric(12,2), f float8, t text, d date) WITH (autovacuum_enabled = off);
INSERT INTO a360_n SELECT i, i % 97, (i * 7 % 1000) / 4.0, ((i * 13) % 1000) / 1000.0, 'r' || (i % 31), date '2020-01-01' + (i % 400)
FROM generate_series(1, 20000) i;
UPDATE a360_n SET v = NULL WHERE id % 53 = 0;
UPDATE a360_n SET t = NULL WHERE id % 61 = 0;
CREATE INDEX a360_n_g ON a360_n (g);
CREATE TABLE a360_m (g int PRIMARY KEY, name text, region int) WITH (autovacuum_enabled = off);
INSERT INTO a360_m SELECT i, 'name' || i, i % 5 FROM generate_series(0, 96) i;
VACUUM ANALYZE a360_n;
VACUUM ANALYZE a360_m;
SET max_parallel_workers_per_gather = 0;

-- q11's shape
SELECT n.g, sum(n.v * n.id) AS value
FROM a360_n n JOIN a360_m m ON m.g = n.g
WHERE m.region = 2
GROUP BY n.g
HAVING sum(n.v * n.id) > (SELECT sum(n2.v * n2.id) * 0.01 FROM a360_n n2 JOIN a360_m m2 ON m2.g = n2.g WHERE m2.region = 2)
ORDER BY value DESC;

-- FILTER, an ORDER BY inside an aggregate, DISTINCT, through a sub-select's reordered columns
SELECT x.k, count(*) FILTER (WHERE x.f > 0.5), string_agg(x.t, ',' ORDER BY x.id DESC) FILTER (WHERE x.id % 7 = 0), count(DISTINCT x.t)
FROM (SELECT n.t, n.f, m.name, n.d, n.id, n.g % 5 AS k, n.v FROM a360_n n JOIN a360_m m ON m.g = n.g) x
GROUP BY x.k ORDER BY x.k;

-- a GroupAggregate: min / max of text, sums (a float's sum: its last digits follow the rows'
-- order, PostgreSQL's plan's since cand/a361-12 and a352-16)
SET enable_hashagg = off;
SELECT x.g, sum(x.f), min(x.t), max(x.t), avg(x.v)
FROM (SELECT n.d, n.t, n.f, m.region, n.v, n.g FROM a360_n n JOIN a360_m m ON m.g = n.g WHERE m.region < 3) x
GROUP BY x.g ORDER BY x.g;
RESET enable_hashagg;

-- a correlated sub-select whose aggregate's input is a bitmap heap scan
SET enable_indexscan = off;
SET enable_seqscan = off;
EXPLAIN (COSTS OFF)
SELECT m.g, (SELECT sum(x.v) + count(x.t) FROM (SELECT n.t, n.d, n.v, n.id FROM a360_n n WHERE n.g = m.g AND n.d > date '2020-06-01') x)
FROM a360_m m WHERE m.g < 10 ORDER BY m.g;
SELECT m.g, (SELECT sum(x.v) + count(x.t) FROM (SELECT n.t, n.d, n.v, n.id FROM a360_n n WHERE n.g = m.g AND n.d > date '2020-06-01') x)
FROM a360_m m ORDER BY m.g;
RESET enable_indexscan;
RESET enable_seqscan;

-- a hashed aggregation past work_mem
SET work_mem = '64kB';
SELECT x.k, sum(x.v), count(x.t)
FROM (SELECT n.f, n.t, n.v, n.id % 3000 AS k FROM a360_n n JOIN a360_m m ON m.g = n.g) x
GROUP BY x.k ORDER BY sum(x.v) DESC NULLS LAST, x.k LIMIT 20;
RESET work_mem;

-- count(*): no column read
SELECT count(*) FROM (SELECT n.t, n.v FROM a360_n n JOIN a360_m m ON m.g = n.g) x;

-- No column read over a chain of joins (roll's aggregate reads rows of none): count(*), a
-- count with a FILTER and a group of a constant, through hash joins and nested loops
SELECT count(*) FROM a360_n n1, a360_m m1, a360_n n2, a360_m m2
WHERE m1.g = n1.g AND n2.id = n1.id + 1 AND m2.g = n2.g AND m2.region = 1;
SELECT count(*) FILTER (WHERE true), 7 AS k FROM a360_n n1 JOIN a360_m m1 ON m1.g = n1.g JOIN a360_m m2 ON m2.g = m1.region GROUP BY 2;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT count(*) FROM a360_n n1, a360_m m1, a360_n n2 WHERE m1.g = n1.g AND n2.id = n1.id * 2 AND m1.region = 3;
RESET enable_hashjoin;
RESET enable_mergejoin;
EXPLAIN (VERBOSE, COSTS OFF) SELECT count(*) FROM a360_n n1, a360_m m1, a360_n n2, a360_m m2
WHERE m1.g = n1.g AND n2.id = n1.id + 1 AND m2.g = n2.g AND m2.region = 1;

-- An unread output that isn't a column: one that would fail is not evaluated, a volatile one
-- is, for every row
CREATE SEQUENCE a360_n_s;
SELECT count(*) FROM (SELECT n.v / (n.id - n.id) AS z, m.region FROM a360_n n JOIN a360_m m ON m.g = n.g) x;
SELECT count(*) FROM (SELECT nextval('a360_n_s') AS s, m.region FROM a360_n n JOIN a360_m m ON m.g = n.g WHERE n.id <= 500) x;
SELECT currval('a360_n_s');
DROP SEQUENCE a360_n_s;
DROP TABLE a360_n, a360_m;
