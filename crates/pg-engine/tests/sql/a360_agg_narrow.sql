-- An Aggregate over a projection of which it reads some outputs (roll's aggregate then reads a
-- projection of those alone, its expressions renumbered): grouped sums over a join (TPC-H q11's
-- shape, with its HAVING over a sub-select), FILTER, an ORDER BY inside an aggregate,
-- DISTINCT, a GroupAggregate whose input is sorted for it, a correlated sub-select whose
-- aggregate's input is a bitmap heap scan (opened again for every outer row), a hashed
-- aggregation past work_mem, and count(*), which reads no column.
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

-- a GroupAggregate: min / max of text, sums (exact: a float's sum in roll can differ from
-- PostgreSQL's in its last digits, by the rows' order, with this change or without it)
SET enable_hashagg = off;
SELECT x.g, sum(x.f::numeric), min(x.t), max(x.t), avg(x.v)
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
DROP TABLE a360_n, a360_m;
