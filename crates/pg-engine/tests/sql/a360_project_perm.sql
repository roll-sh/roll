-- A projection's columns taken out of its input's rows in place, in any order: a window
-- function's result between two columns (`id, r, k` over a WindowAgg's `id, k, ..., r`), the
-- columns reversed, a cycle of three; and its fallbacks: a column read twice, a computed
-- output, a row much wider than the output. Each as a few ordered rows and a hash of all.
CREATE TABLE a360_pp (id int PRIMARY KEY, k int, v text, w int, x1 int, x2 int, x3 int, x4 int, x5 int, x6 int, x7 int, x8 int)
  WITH (autovacuum_enabled = off);
INSERT INTO a360_pp SELECT i, i % 7, 'v' || (i % 13), i % 5, i, i, i, i, i, i, i, i FROM generate_series(1, 3000) i;
VACUUM ANALYZE a360_pp;
SET max_parallel_workers_per_gather = 0;

-- a window function's result between two columns
EXPLAIN (COSTS OFF) SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) r, k FROM a360_pp ORDER BY r, id;
SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) r, k FROM a360_pp ORDER BY r, id LIMIT 10;
SELECT count(*), md5(string_agg(id || ':' || r || ':' || k, ',' ORDER BY r, id))
FROM (SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) r, k FROM a360_pp) s;
-- the window's result first, then the columns reversed
SELECT row_number() OVER (PARTITION BY k ORDER BY id) r, k, id FROM a360_pp ORDER BY r, id LIMIT 10;
SELECT count(*), md5(string_agg(r || ':' || k || ':' || id, ',' ORDER BY r, id))
FROM (SELECT row_number() OVER (PARTITION BY k ORDER BY id) r, k, id FROM a360_pp) s;
-- a cycle of three with text: v, id, k over id, k, v and the window's two results
SELECT v, rank() OVER (PARTITION BY w ORDER BY k, id) rk, id, sum(id) OVER (PARTITION BY w ORDER BY k, id) s, k
FROM a360_pp ORDER BY id LIMIT 10;
SELECT count(*), md5(string_agg(v || ':' || rk || ':' || id || ':' || s || ':' || k, ',' ORDER BY id))
FROM (SELECT v, rank() OVER (PARTITION BY w ORDER BY k, id) rk, id, sum(id) OVER (PARTITION BY w ORDER BY k, id) s, k FROM a360_pp) t;

-- a narrow table (a window's row of 5 values: under three times a 2- or 3-column output, so these move in place;
-- a360_pp's rows of 13 are too wide for its 3-column outputs): every order of id, r, k, and in memory and on tape
CREATE TABLE a360_pq (id int, k int, t text, f float8) WITH (autovacuum_enabled = off);
INSERT INTO a360_pq SELECT i, i % 40, 'v' || i, i / 3.0 FROM generate_series(1, 4000) i;
ANALYZE a360_pq;
SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) r, k FROM a360_pq ORDER BY r, id LIMIT 6;
SELECT count(*), md5(string_agg(id || ':' || r || ':' || k, ',' ORDER BY r, id))
FROM (SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) r, k FROM a360_pq ORDER BY r, id OFFSET 0) s;
SELECT k, id, row_number() OVER (PARTITION BY k ORDER BY id) r FROM a360_pq ORDER BY r, id LIMIT 6;
SELECT r, k, id FROM (SELECT id, k, row_number() OVER (PARTITION BY k ORDER BY id) r FROM a360_pq) s ORDER BY r, id LIMIT 6;
SELECT row_number() OVER (PARTITION BY k ORDER BY id) r, id FROM a360_pq ORDER BY r, id LIMIT 6;
SELECT t, id, row_number() OVER (PARTITION BY k ORDER BY f DESC) r FROM a360_pq ORDER BY r, id LIMIT 6;
SET work_mem = '64kB';
SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) r, k FROM a360_pq ORDER BY r, id OFFSET 3990;
SELECT count(*), md5(string_agg(r || ':' || k || ':' || id, ',' ORDER BY r, id))
FROM (SELECT row_number() OVER (PARTITION BY k ORDER BY id) r, k, id FROM a360_pq ORDER BY r, id OFFSET 0) s;
RESET work_mem;
DROP TABLE a360_pq;

-- fallbacks: a column read twice, a computed output, a row much wider than the output
SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) r, id AS id2, k FROM a360_pp ORDER BY r, id LIMIT 5;
SELECT id, row_number() OVER (PARTITION BY k ORDER BY id) + 1 r1, k FROM a360_pp ORDER BY r1, id LIMIT 5;
SELECT x8, row_number() OVER (ORDER BY id DESC) r FROM a360_pp ORDER BY id LIMIT 5;
SELECT count(*), md5(string_agg(x8 || ':' || r, ',' ORDER BY r)) FROM (SELECT x8, row_number() OVER (ORDER BY id DESC) r FROM a360_pp) s;

-- a sort's rows reordered above it
SELECT k, v, id FROM (SELECT id, k, v FROM a360_pp ORDER BY w, id DESC LIMIT 2000) s ORDER BY id LIMIT 8;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_pp;
