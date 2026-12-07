-- Agent 362: arithmetic evaluated a row at a time by kernels (integer + - * % and numeric
-- + - *) where a projection's outputs, a grouping's keys and a sort's keys are such
-- expressions. Recorded from PostgreSQL 18.6: the values and their types (int2, int4, int8
-- and mixes; numeric scales), NULLs, and the errors a row raises (a zero divisor, an
-- overflow), which the kernels leave to the expression's own evaluation.
CREATE TABLE a362_rk (id int, s smallint, b bigint, n numeric(12,2), m numeric, f float8);
INSERT INTO a362_rk
  SELECT i, (i % 300)::smallint, i::bigint * 1000003, (i % 1000) / 4.0, CASE WHEN i % 7 = 0 THEN NULL ELSE i / 3.0 END, i / 8.0
  FROM generate_series(1, 5000) i;
INSERT INTO a362_rk VALUES (NULL, NULL, NULL, NULL, NULL, NULL), (0, 0, 0, 0, 0, 0), (-7, -7, -7, -7.50, -7.5, -7.5);
ANALYZE a362_rk;
-- a projection's outputs
SELECT id, id + 1 AS a, id - 10 AS b, id * 3 AS c, id % 7 AS d, s + s AS e, s * id AS f, b % 97 AS g, b + id AS h, id - b AS i
FROM a362_rk WHERE id IN (1, 2, 299, 4999, 5000, 0, -7) OR id IS NULL ORDER BY id;
-- (a column passed through as it is beside the arithmetic)
SELECT f, id % 10 AS a, id % 7 AS b, id * 2 AS c, n * 2 AS d FROM a362_rk WHERE id IN (1, 2, 299, 4999, 5000, 0, -7) ORDER BY 2, 3, 1;
SELECT count(*), sum(a), sum(b), sum(c), sum(d) FROM (SELECT f, id % 10 AS a, id % 7 AS b, id * 2 AS c, n * 2 AS d FROM a362_rk OFFSET 0) p;
SELECT pg_typeof(id + 1), pg_typeof(s + s), pg_typeof(s * id), pg_typeof(b % 97), pg_typeof(b + id), pg_typeof(n * 2), pg_typeof(n + m) FROM a362_rk LIMIT 1;
SELECT id, n * 2 AS a, n + 1 AS b, n - 0.005 AS c, n * n AS d, m + n AS e, m * 3 AS f, n * id AS g
FROM a362_rk WHERE id IN (1, 2, 7, 333, 4999, 0, -7) OR id IS NULL ORDER BY id;
SELECT count(*), sum(id % 7), sum(id * 3 - s), sum(b % 97), sum(n * 2), sum(m + n), md5(string_agg((id % 11)::text || '/' || (n * 3)::text, ',' ORDER BY id)) FROM a362_rk;
-- a grouping's keys
SELECT id % 7 AS k, count(*), sum(id), min(n), max(b) FROM a362_rk GROUP BY 1 ORDER BY 1;
SELECT s % 4 AS k, id % 3 AS l, count(*), sum(f) FROM a362_rk GROUP BY 1, 2 ORDER BY 1, 2;
SELECT n * 2 AS k, count(*) FROM a362_rk WHERE id % 250 < 3 GROUP BY 1 ORDER BY 1 LIMIT 12;
SELECT count(*), sum(c) FROM (SELECT b % 1000 AS k, count(*) AS c FROM a362_rk GROUP BY 1) g;
-- (groupings whose rows are aggregated one by one: an aggregate that isn't made in parts,
-- two keys; a hash table that spills)
SELECT s % 4 AS k, id % 3 AS l, count(*), md5(string_agg(id::text, ',')) FROM a362_rk GROUP BY 1, 2 ORDER BY 1, 2;
SELECT n * 2 AS k, id % 2 AS l, count(*), md5(string_agg(id::text, ',')) FROM a362_rk WHERE id % 250 < 3 GROUP BY 1, 2 ORDER BY 1, 2 LIMIT 12;
-- a sort's keys
SELECT id FROM a362_rk ORDER BY id % 10, f DESC LIMIT 12;
SELECT id, s FROM a362_rk ORDER BY s * 2 DESC NULLS LAST, id % 5, id LIMIT 12;
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_rk ORDER BY id % 13, n * 2 DESC, id) o;
SET work_mem = '64kB';
SELECT count(*), md5(string_agg(id::text, ',')) FROM (SELECT id FROM a362_rk ORDER BY id % 13, n * 2 DESC, id) o;
SELECT id % 7 AS k, count(*), sum(id) FROM a362_rk GROUP BY 1 ORDER BY 1;
SELECT count(*), sum(c), sum(k), sum(l) FROM (SELECT b % 1000 AS k, id % 2 AS l, count(*) AS c FROM a362_rk GROUP BY 1, 2) g;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT b % 1000 AS k, id % 2 AS l, count(*) AS c FROM a362_rk GROUP BY 1, 2;
RESET work_mem;
-- the errors of a row
SELECT id % (id - 3) FROM a362_rk WHERE id BETWEEN 1 AND 5 ORDER BY id;
SELECT id, 10 % s FROM a362_rk WHERE id BETWEEN 298 AND 301 ORDER BY id;
SELECT id * 1000000 FROM a362_rk WHERE id > 4990 ORDER BY id;
SELECT s * s FROM a362_rk WHERE id BETWEEN 180 AND 185 ORDER BY id;
SELECT b * b FROM a362_rk WHERE id > 4000 ORDER BY id LIMIT 3;
SELECT id % (id - 3) AS k, count(*) FROM a362_rk WHERE id BETWEEN 1 AND 5 GROUP BY 1;
SELECT id FROM a362_rk WHERE id BETWEEN 1 AND 5 ORDER BY 7 % (id - 3), id;
SELECT (-2147483647 - id) % -1, -2147483648 % (id - 2) FROM a362_rk WHERE id = 1;
DROP TABLE a362_rk;
