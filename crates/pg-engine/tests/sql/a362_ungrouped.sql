-- Aggregates without GROUP BY: one group, whatever feeds it (a scan's batches, a scan's
-- rows, a join, a subquery, a function), with no row, with FILTER, DISTINCT, ORDER BY,
-- ordered sets, HAVING, shared states, as a subquery run once a row, and their errors.
CREATE TABLE a362_ug (id int PRIMARY KEY, n int, x numeric(12, 2), f float8, t text, d date, ok bool);
INSERT INTO a362_ug SELECT i, CASE WHEN i % 11 = 0 THEN NULL ELSE i % 97 END, (i % 1000) / 7.0, i / 3.0,
  CASE WHEN i % 13 = 0 THEN NULL ELSE 'k' || (i * 7919 % 211) END, date '2024-01-01' + i % 500, i % 3 = 0
  FROM generate_series(1, 6000) i;
CREATE TABLE a362_ug2 (id int, w int);
INSERT INTO a362_ug2 SELECT i * 3, i % 5 FROM generate_series(1, 700) i;
ANALYZE a362_ug;
ANALYZE a362_ug2;
-- (a scan)
SELECT count(*), count(n), sum(n), avg(n), min(n), max(n) FROM a362_ug;
SELECT sum(x), avg(x), min(x), max(x), sum(f), min(t), max(t), min(d), max(d), bool_and(ok), bool_or(ok) FROM a362_ug;
SELECT sum(n) FROM a362_ug WHERE id > 5990;
SELECT sum(n), count(*) FROM a362_ug WHERE n = 5 AND t LIKE 'k1%';
SELECT sum(n * 2 + 1), sum(x * n), count(n + id) FROM a362_ug;
SELECT sum(1), count(1), max(2), min('a') FROM a362_ug;
-- (no row: one row out)
SELECT count(*), count(n), sum(n), avg(n), min(t), max(d), bool_and(ok), array_agg(n), string_agg(t, ',') FROM a362_ug WHERE id < 0;
SELECT sum(n), count(*) FROM a362_ug WHERE false;
SELECT count(*), sum(w) FROM a362_ug2 WHERE id > 100000;
-- (FILTER, DISTINCT, ORDER BY, ordered sets, shared states)
SELECT count(*) FILTER (WHERE ok), sum(n) FILTER (WHERE n > 50), count(*) FILTER (WHERE t IS NULL), max(t) FILTER (WHERE id < 100) FROM a362_ug;
SELECT count(DISTINCT n), sum(DISTINCT n), count(DISTINCT t), count(DISTINCT ok) FROM a362_ug;
SELECT string_agg(t, ',' ORDER BY id) FROM a362_ug WHERE id <= 12;
SELECT array_agg(n ORDER BY n DESC NULLS LAST, id) FROM a362_ug WHERE id <= 15;
SELECT array_agg(DISTINCT n ORDER BY n) FROM a362_ug WHERE id <= 40 AND n < 20;
SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY n), percentile_disc(0.9) WITHIN GROUP (ORDER BY x), mode() WITHIN GROUP (ORDER BY n) FROM a362_ug;
SELECT rank(50) WITHIN GROUP (ORDER BY n), dense_rank(50) WITHIN GROUP (ORDER BY n) FROM a362_ug;
SELECT sum(n), avg(n), sum(n), count(n), avg(n) FROM a362_ug;
SELECT stddev_samp(n)::numeric(20, 6), variance(x)::numeric(20, 6), corr(n, f)::numeric(20, 12), regr_slope(f, n)::numeric(20, 6) FROM a362_ug;
SELECT bit_and(n), bit_or(n), bit_xor(n), every(n IS DISTINCT FROM 1000) FROM a362_ug;
SELECT jsonb_agg(n ORDER BY id), json_object_agg(id, t ORDER BY id) FROM a362_ug WHERE id <= 5;
-- (HAVING and no aggregate at all)
SELECT sum(n) FROM a362_ug HAVING count(*) > 10;
SELECT sum(n) FROM a362_ug HAVING count(*) > 100000;
SELECT 1 FROM a362_ug HAVING true;
SELECT 1 FROM a362_ug WHERE false HAVING true;
SELECT 'x' FROM a362_ug HAVING max(n) < 0;
-- (other inputs: a join, a subquery, a function, a VALUES list, a grouping, a sort, a limit)
SELECT count(*), sum(a.n), sum(b.w), max(a.t) FROM a362_ug a JOIN a362_ug2 b ON a.id = b.id;
SELECT count(*), sum(a.n), count(b.w) FROM a362_ug a LEFT JOIN a362_ug2 b ON a.id = b.id AND b.w > 2;
SELECT count(*), sum(s), max(c) FROM (SELECT n, sum(id) AS s, count(*) AS c FROM a362_ug GROUP BY n) g;
SELECT count(*), sum(n) FROM (SELECT n FROM a362_ug ORDER BY id DESC LIMIT 37) l;
SELECT count(*), sum(n) FROM (SELECT DISTINCT n FROM a362_ug) dd;
SELECT sum(i), count(*), avg(i) FROM generate_series(1, 1000) i;
SELECT sum(v), count(*), max(s) FROM (VALUES (1, 'a'), (2, 'b'), (NULL, 'c')) v(v, s);
SELECT count(*), sum(n) FROM (SELECT n FROM a362_ug WHERE id < 50 UNION ALL SELECT w FROM a362_ug2) u;
SELECT sum(n), count(*) FROM a362_ug WHERE id IN (SELECT id FROM a362_ug2 WHERE w = 1);
SELECT sum(n) OVER (), count(*) FROM a362_ug GROUP BY n ORDER BY 1, 2 LIMIT 3;
-- (run once for each outer row, and with an outer value)
SELECT b.id, (SELECT sum(a.n) FROM a362_ug a WHERE a.id < b.id), (SELECT count(*) FROM a362_ug a WHERE a.n = b.w) FROM a362_ug2 b WHERE b.id <= 30 ORDER BY b.id;
SELECT b.id, (SELECT max(a.t) FROM a362_ug a WHERE a.id = b.id + 100000) FROM a362_ug2 b WHERE b.id <= 9 ORDER BY b.id;
SELECT b.w, (SELECT sum(a.n + b.w) FROM a362_ug a WHERE a.id <= 20) FROM a362_ug2 b WHERE b.id <= 15 ORDER BY b.id;
SELECT count(*) FROM a362_ug2 b WHERE (SELECT count(*) FROM a362_ug a WHERE a.id = b.id) = 1;
-- (the planner's index for a min / max, and an aggregate over nothing but a constant)
SELECT min(id), max(id) FROM a362_ug;
SELECT max(id) FROM a362_ug WHERE id < 100;
SELECT count(*) FROM a362_ug;
-- (errors: the first one met)
SELECT sum(1 / (n - 5)) FROM a362_ug;
SELECT sum(n), percentile_cont(2) WITHIN GROUP (ORDER BY n) FROM a362_ug;
SELECT sum(n), percentile_cont(2) WITHIN GROUP (ORDER BY n) FROM a362_ug WHERE false;
SELECT sum(1 / (n - 5)), percentile_cont(2) WITHIN GROUP (ORDER BY n) FROM a362_ug;
SELECT sum(id::int2 * 1000::int2) FROM a362_ug;
SELECT sum(9223372036854775807::int8) FROM a362_ug WHERE id <= 2;
SELECT sum(t::int) FROM a362_ug WHERE id <= 3;
-- (workers off: the serial scan's rows and batches)
SET max_parallel_workers_per_gather = 0;
SELECT count(*), count(n), sum(n), avg(n), min(n), max(n), sum(x), min(t), max(d) FROM a362_ug;
SELECT sum(f), avg(f), min(f), max(f) FROM a362_ug;
SELECT sum(n), count(*) FROM a362_ug WHERE n = 5 AND t LIKE 'k1%';
SELECT count(*), sum(n) FROM a362_ug WHERE id < 0;
SELECT sum(n) FILTER (WHERE ok), string_agg(t, '' ORDER BY id) FILTER (WHERE id < 9) FROM a362_ug;
UPDATE a362_ug SET n = n + 1000 WHERE id % 1500 = 0;
DELETE FROM a362_ug WHERE id % 1999 = 0;
SELECT count(*), count(n), sum(n), avg(n), min(n), max(n), sum(f) FROM a362_ug;
RESET max_parallel_workers_per_gather;
EXPLAIN (COSTS OFF) SELECT sum(n), count(*) FROM a362_ug;
EXPLAIN (COSTS OFF) SELECT sum(n) FROM a362_ug HAVING count(*) > 10;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT sum(n), count(*) FROM a362_ug WHERE id < 2000;
DROP TABLE a362_ug;
DROP TABLE a362_ug2;
