-- A grouping under an ORDER BY runs in the form the plan has of it (agent 361; found by agent 362). Where the
-- ORDER BY reads the order a sorted grouping makes its groups in, PostgreSQL's plan is a GroupAggregate over a
-- Sort and no Sort above; each group's rows then reach its aggregates in the sort's order. An aggregate that
-- depends on that order (a float sum, string_agg, array_agg) gives another value when the grouping hashes
-- its input in the table's order, which the grouping's node estimated alone (its cheapest form) did.
CREATE TABLE a361o_ab (id int, k int, f float8, d date, t text, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a361o_ab SELECT i, CASE WHEN i % 41 = 0 THEN NULL ELSE (i * 7919) % 5000 END, CASE WHEN i % 61 = 0 THEN 1e15::float8 / i ELSE (i % 13) / 8.0 END, DATE '2021-03-01' + (i % 9), 't' || (i % 11), repeat('p', 30) FROM generate_series(1, 30000) i;
ANALYZE a361o_ab;
SET max_parallel_workers_per_gather = 0;
-- Agent 362's statement: a projection between the ORDER BY and the grouping.
EXPLAIN (COSTS OFF) SELECT k % 7 AS m, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 ORDER BY 1;
SELECT k % 7 AS m, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 ORDER BY 1;
-- The ORDER BY right over the grouping.
EXPLAIN (COSTS OFF) SELECT k % 7 AS m, count(*), sum(f) FROM a361o_ab GROUP BY 1 ORDER BY 1;
SELECT k % 7 AS m, count(*), sum(f) FROM a361o_ab GROUP BY 1 ORDER BY 1;
-- Several aggregates, a HAVING, a descending order.
EXPLAIN (COSTS OFF) SELECT k % 7 AS m, count(*), avg(f), sum(f), md5(array_agg(id)::text), max(t), md5(string_agg(t, '')) FROM a361o_ab GROUP BY 1 HAVING count(*) > 1000 ORDER BY 1 DESC;
SELECT k % 7 AS m, count(*), avg(f), sum(f), md5(array_agg(id)::text), max(t), md5(string_agg(t, '')) FROM a361o_ab GROUP BY 1 HAVING count(*) > 1000 ORDER BY 1 DESC;
-- Through a subquery planned apart.
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT k % 7 AS m, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 OFFSET 0) s ORDER BY 1;
SELECT * FROM (SELECT k % 7 AS m, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 OFFSET 0) s ORDER BY 1;
-- Under a LIMIT.
EXPLAIN (COSTS OFF) SELECT k % 7 AS m, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 ORDER BY 1 LIMIT 3;
SELECT k % 7 AS m, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 ORDER BY 1 LIMIT 3;
-- A column as the key, and two keys.
EXPLAIN (COSTS OFF) SELECT t, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY t ORDER BY t;
SELECT t, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY t ORDER BY t;
EXPLAIN (COSTS OFF) SELECT d, k % 3 AS m, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1, 2 ORDER BY 1, 2;
SELECT d, k % 3 AS m, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1, 2 ORDER BY 1, 2;
-- An aggregate with DISTINCT beside them.
EXPLAIN (COSTS OFF) SELECT k % 7 AS m, count(DISTINCT d), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 ORDER BY 1;
SELECT k % 7 AS m, count(DISTINCT d), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 ORDER BY 1;
-- Ordered by something else: the grouping hashes, its rows in the table's order.
EXPLAIN (COSTS OFF) SELECT k % 7 AS m, count(*) AS n, sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 ORDER BY 2, 1;
SELECT k % 7 AS m, count(*) AS n, sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 ORDER BY 2, 1;
-- No ORDER BY: hashed.
EXPLAIN (COSTS OFF) SELECT k % 7 AS m, count(*), sum(f) FROM a361o_ab GROUP BY 1;
SELECT m, n, s FROM (SELECT k % 7 AS m, count(*) AS n, sum(f) AS s FROM a361o_ab GROUP BY 1) x ORDER BY n, m;
-- A DISTINCT under the ORDER BY.
EXPLAIN (COSTS OFF) SELECT DISTINCT k % 7 AS m, t FROM a361o_ab ORDER BY 1, 2;
SELECT count(*), md5(string_agg(m::text || t, ',')) FROM (SELECT DISTINCT k % 7 AS m, t FROM a361o_ab ORDER BY 1, 2) x;
-- With hashed grouping off the plan is the same.
SET enable_hashagg = off;
SELECT k % 7 AS m, count(*), sum(f), md5(string_agg(id::text, ',')) FROM a361o_ab GROUP BY 1 ORDER BY 1;
RESET enable_hashagg;
RESET max_parallel_workers_per_gather;
DROP TABLE a361o_ab;
