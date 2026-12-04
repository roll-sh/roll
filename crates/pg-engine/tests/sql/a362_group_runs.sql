-- Hashed and sorted aggregation over rows that come a group at a time (a sorted or clustered
-- input, a join's rows of one outer row) and over rows that don't: the groups, each one's
-- DISTINCT and ordered aggregates, and the order the groups come out in (by their keys under a
-- DISTINCT aggregate, as the Sort below PostgreSQL's GroupAggregate leaves them; the hash table's
-- otherwise). Keys of every kind the groups are ordered by: integers, text, bpchar with padding,
-- numerics of several scales, floats with NaN and both zeros, dates, NULLs.
-- golden: raw-order
CREATE TABLE a362_g (id int, k1 int, k2 text, c char(3), n numeric, f float8, d date, v int);
INSERT INTO a362_g
SELECT i, i / 7, 'k' || (i / 50),
       CASE (i / 3) % 3 WHEN 0 THEN 'ab' WHEN 1 THEN 'ab ' ELSE 'c' END,
       CASE WHEN i % 2 = 0 THEN (i / 11)::numeric ELSE (i / 11)::numeric(12, 2) END,
       CASE (i / 4) % 5 WHEN 0 THEN 'NaN'::float8 WHEN 1 THEN -0.0 WHEN 2 THEN 0.0 WHEN 3 THEN -1.5 ELSE NULL END,
       date '2024-01-01' + i / 100, i % 13
FROM generate_series(1, 3000) i;
INSERT INTO a362_g SELECT 3000 + i, NULL, NULL, NULL, NULL, NULL, NULL, i FROM generate_series(1, 5) i;
CREATE TABLE a362_o (k int, g text);
INSERT INTO a362_o SELECT i, 'g' || (i % 4) FROM generate_series(0, 60) i;
ANALYZE a362_g;
ANALYZE a362_o;
SET max_parallel_workers_per_gather = 0;

-- runs of seven rows a group, DISTINCT aggregates: the groups in key order
SELECT k1, count(DISTINCT v), sum(DISTINCT v), count(*) FROM a362_g WHERE k1 < 30 OR k1 IS NULL GROUP BY k1;
-- two keys, a bpchar among them (padded and unpadded values one group)
SELECT k2, c, count(DISTINCT v), min(id), max(id) FROM a362_g WHERE id <= 400 GROUP BY k2, c;
-- numerics of two scales, alternating: one group a value, shown as its first row in the Sort's
-- order has it (the keys, then the first DISTINCT aggregate's argument)
SELECT n, count(DISTINCT v), count(DISTINCT k1) FROM a362_g WHERE id <= 150 GROUP BY n;
SELECT n, sum(DISTINCT v), count(DISTINCT id) FROM a362_g WHERE id BETWEEN 60 AND 130 GROUP BY n;
SELECT f, n, count(DISTINCT v) FROM a362_g WHERE id <= 60 GROUP BY f, n;
-- floats: NaN, the two zeros, NULL
SELECT f, count(DISTINCT v), count(*) FROM a362_g GROUP BY f;
-- dates, an ordered aggregate
SELECT d, count(DISTINCT k1), string_agg(v::text, ',' ORDER BY id DESC) FROM a362_g WHERE id % 40 = 0 GROUP BY d;
-- a computed key with NULLs
SELECT nullif(k1 % 5, 0) AS k, count(DISTINCT v), sum(DISTINCT id % 3) FROM a362_g GROUP BY 1;
-- a join's rows of one outer row, the key the outer row's
SELECT o.g, o.k, count(DISTINCT f.v), sum(f.id) FROM a362_o o JOIN a362_g f ON f.k1 = o.k WHERE o.k % 3 = 0 GROUP BY o.g, o.k;
SELECT o.g, count(DISTINCT f.v), count(DISTINCT f.k2) FROM a362_o o JOIN a362_g f ON f.k1 = o.k GROUP BY o.g;

-- without a DISTINCT aggregate: the hash table's order, rows in runs and not
SELECT string_agg(k1::text, ',') FROM (SELECT k1, count(*) FROM a362_g GROUP BY k1) t;
SELECT string_agg(k::text || ':' || n::text, ',') FROM (SELECT v AS k, count(*) AS n FROM a362_g GROUP BY v) t;
SELECT k2, c, count(*), sum(v) FROM a362_g WHERE id <= 300 GROUP BY k2, c;
-- past work_mem: every group once, rows in runs of two; a few groups in the table's order
SET work_mem = '64kB';
SELECT count(*), sum(n), md5(string_agg(k::text, ',' ORDER BY k)) FROM (SELECT id / 2 AS k, count(*) AS n FROM a362_g GROUP BY 1) t;
SELECT string_agg(k1::text, ',') FROM (SELECT k1, count(*) FROM a362_g WHERE k1 < 60 GROUP BY k1) t;
RESET work_mem;

-- a GroupAggregate over a Sort (no hashing): the groups in the Sort's order, by several keys,
-- text and dates, NULLs last and first, descending, and with the input sorted for an ORDER BY
SET enable_hashagg = off;
SELECT k1, k2, count(*), sum(v) FROM a362_g WHERE id % 9 = 0 GROUP BY k1, k2;
SELECT c, d, count(*), min(id) FROM a362_g WHERE id <= 500 GROUP BY c, d;
SELECT d, count(*), sum(v) FROM a362_g WHERE id % 7 = 0 GROUP BY d ORDER BY d DESC;
SELECT k1 % 11 AS k, k2, count(*) FROM a362_g WHERE id % 5 = 0 GROUP BY 1, 2 ORDER BY 1 NULLS FIRST, 2 DESC;
SELECT k2, v, count(*) FROM a362_g WHERE id <= 260 GROUP BY k2, v ORDER BY k2;
SELECT f, k1 % 3 AS m, count(*) FROM a362_g GROUP BY f, 2;
RESET enable_hashagg;
