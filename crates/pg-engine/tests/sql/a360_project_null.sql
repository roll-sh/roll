-- A projection of columns and NULLs taken out of its input's rows in place, each NULL given a
-- column no output takes, then set: the query's NULLs (untyped, typed, a NULL cast) beside a
-- window function's result, over a scan, a join, a MATERIALIZED CTE and a sort; and the
-- fallback where the row has no spare column. Each as a few ordered rows and a hash of all.
CREATE TABLE a360_pn (id int PRIMARY KEY, k int, v text, w int) WITH (autovacuum_enabled = off);
INSERT INTO a360_pn SELECT i, i % 7, 'v' || (i % 13), i % 5 FROM generate_series(1, 3000) i;
CREATE TABLE a360_pn1 (id int) WITH (autovacuum_enabled = off);
INSERT INTO a360_pn1 SELECT i FROM generate_series(1, 50) i;
VACUUM ANALYZE a360_pn;
ANALYZE a360_pn1;
SET max_parallel_workers_per_gather = 0;

-- over a scan: NULLs before, between and after the columns
SELECT k, NULL AS n, id FROM a360_pn WHERE id <= 6;
SELECT NULL::int AS n, v, id, NULL::text AS t FROM a360_pn WHERE id <= 6;
SELECT count(*), count(n), count(t), md5(string_agg(v || ':' || id, ',' ORDER BY id))
FROM (SELECT NULL::int AS n, v, id, NULL::text AS t FROM a360_pn) s;

-- beside a window function's result, in memory and on tape
SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) r, NULL::int AS n FROM a360_pn ORDER BY r, id LIMIT 8;
SELECT NULL AS n, row_number() OVER (PARTITION BY k ORDER BY id) r, k, id FROM a360_pn ORDER BY r, id LIMIT 8;
SET work_mem = '64kB';
SELECT id, NULL::bigint AS n, row_number() OVER (PARTITION BY k ORDER BY id) r FROM a360_pn ORDER BY r, id OFFSET 2994;
SELECT count(*), count(n), md5(string_agg(id || ':' || r, ',' ORDER BY r, id))
FROM (SELECT id, NULL::bigint AS n, row_number() OVER (PARTITION BY k ORDER BY id) r FROM a360_pn ORDER BY r, id OFFSET 0) s;
RESET work_mem;

-- over a join, a MATERIALIZED CTE and a sort
SELECT b.id, NULL AS n, a.v FROM a360_pn a JOIN a360_pn1 b ON b.id = a.id ORDER BY b.id LIMIT 6;
WITH c AS MATERIALIZED (SELECT id, k, v, w FROM a360_pn WHERE id <= 40)
SELECT v, NULL::int AS n, id FROM c ORDER BY id LIMIT 6;
SELECT w, NULL::text AS t, id FROM (SELECT id, k, v, w FROM a360_pn ORDER BY k, id DESC LIMIT 100) s ORDER BY id LIMIT 6;

-- no spare column: a one-column row with two NULLs beside it
SELECT id, NULL AS a, NULL::int AS b FROM a360_pn1 WHERE id <= 4;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_pn, a360_pn1;
