-- Agent 362: a hash join's build side. A Parallel Hash over a sequential scan takes its rows
-- from the scan's workers already narrowed to the columns the table keeps, and one integer
-- key is kept as an integer (no key vector a row) by the parallel and the serial build alike.
-- Recorded from PostgreSQL 18.6: keys of int4, int8, int2, text and two columns; NULL keys
-- dropped (inner join) and kept (right and full joins, among integer keys); a column added
-- after rows were stored and read as its default; text that isn't ASCII; several batches.
CREATE TABLE a362_dim (id int, a text, b text, c text, name text, d int, e text, f bigint, g text, s smallint);
INSERT INTO a362_dim
  SELECT i, 'a' || i, repeat('b', 200), 'c', 'name ' || (i % 97), i % 7, 'e', i::bigint * 3, repeat('g', 200), (i % 300)::smallint
  FROM generate_series(1, 24000) i;
ALTER TABLE a362_dim ADD COLUMN extra int DEFAULT 7;
ALTER TABLE a362_dim ADD COLUMN note text DEFAULT 'né';
INSERT INTO a362_dim
  SELECT i, NULL, 'b', 'c', 'naïve ' || (i % 11), i, 'e', i, 'g', 1, i, 'x' || (i % 3)
  FROM generate_series(24001, 24200) i;
INSERT INTO a362_dim VALUES (NULL, 'nokey', 'b', 'c', 'null key', 1, 'e', NULL, 'g', NULL, 1, 'x');
INSERT INTO a362_dim VALUES (NULL, 'nokey2', 'b', 'c', 'null key 2', 2, 'e', NULL, 'g', NULL, 2, 'y');
CREATE TABLE a362_fact (k int, v int, kb bigint, ks smallint, kt text, pad text);
INSERT INTO a362_fact
  SELECT (i * 7) % 24500, i, ((i * 7) % 24500)::bigint * 3, (i % 320)::smallint, 'name ' || (i % 120), repeat('p', 60)
  FROM generate_series(1, 30000) i;
INSERT INTO a362_fact VALUES (NULL, -1, NULL, NULL, NULL, '');
ANALYZE a362_dim;
ANALYZE a362_fact;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SET enable_mergejoin = off;
SET enable_nestloop = off;
EXPLAIN (COSTS OFF)
SELECT count(*), sum(length(d.name)), min(d.name), max(d.name) FROM a362_fact f JOIN a362_dim d ON f.k = d.id;
SELECT count(*), sum(length(d.name)), min(d.name), max(d.name) FROM a362_fact f JOIN a362_dim d ON f.k = d.id;
SELECT count(*), sum(d.extra), min(d.note), max(d.note), count(d.a) FROM a362_fact f JOIN a362_dim d ON f.k = d.id;
SELECT count(*), sum(d.d), min(d.name) FROM a362_fact f JOIN a362_dim d ON f.kb = d.f;
SELECT count(*), sum(d.d), max(d.name) FROM a362_fact f JOIN a362_dim d ON f.ks = d.s WHERE f.v <= 600;
SELECT count(*), sum(d.d) FROM a362_fact f JOIN a362_dim d ON f.k = d.f;
SELECT count(*), sum(d.id) FROM a362_fact f JOIN a362_dim d ON f.kt = d.name WHERE f.v <= 300 AND d.id % 50 = 0;
SELECT count(*), sum(d.d) FROM a362_fact f JOIN a362_dim d ON f.k = d.id AND f.ks = d.s;
SELECT count(*), sum(d.d), min(d.note) FROM a362_fact f JOIN a362_dim d ON f.k + 1 = d.id + 1;
EXPLAIN (COSTS OFF)
SELECT count(*), count(d.id), count(f.k), sum(d.d), min(d.name) FROM a362_fact f FULL JOIN a362_dim d ON f.k = d.id;
SELECT count(*), count(d.id), count(f.k), sum(d.d), min(d.name) FROM a362_fact f FULL JOIN a362_dim d ON f.k = d.id;
SELECT count(*), count(f.k), sum(d.extra), max(d.name) FROM a362_fact f RIGHT JOIN a362_dim d ON f.k = d.id;
SELECT count(*), count(d.id), max(d.note) FROM a362_fact f LEFT JOIN a362_dim d ON f.k = d.id;
SELECT d.id, d.name, d.note, d.extra, f.v FROM a362_fact f JOIN a362_dim d ON f.k = d.id WHERE f.v IN (3, 3457, 20000) ORDER BY f.v;
-- each joined row's strings: a column of few values (name), of many (a), a default (note)
SELECT count(*), md5(string_agg(d.id || '=' || d.name || '/' || coalesce(d.a, '-') || '/' || d.note, ',' ORDER BY f.v)) FROM a362_fact f JOIN a362_dim d ON f.k = d.id;
SELECT d.name, count(*), min(d.id), max(d.id) FROM a362_fact f JOIN a362_dim d ON f.k = d.id WHERE d.name LIKE 'name 9%' OR d.name LIKE 'na_ve%' GROUP BY d.name ORDER BY d.name;
-- the build side's scan in the statistics: every row read once (not seq_scan: PostgreSQL
-- counts a parallel scan once a participant, the engine once; HANDOFF, "pg_stat")
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a362_before AS SELECT seq_tup_read FROM pg_stat_user_tables WHERE relname = 'a362_dim';
SELECT count(*), sum(d.d) FROM a362_fact f JOIN a362_dim d ON f.k = d.id;
SELECT pg_stat_force_next_flush();
SELECT s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s, a362_before b WHERE s.relname = 'a362_dim';
DROP TABLE a362_before;
SET work_mem = '64kB';
SELECT count(*), sum(length(d.name)), sum(d.extra), max(d.note) FROM a362_fact f JOIN a362_dim d ON f.k = d.id;
SELECT count(*), count(d.id), count(f.k), sum(d.d) FROM a362_fact f FULL JOIN a362_dim d ON f.k = d.id;
RESET work_mem;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF)
SELECT count(*), sum(length(d.name)), min(d.name), max(d.name) FROM a362_fact f JOIN a362_dim d ON f.k = d.id;
SELECT count(*), sum(length(d.name)), min(d.name), max(d.name) FROM a362_fact f JOIN a362_dim d ON f.k = d.id;
SELECT count(*), sum(d.d), min(d.name) FROM a362_fact f JOIN a362_dim d ON f.kb = d.f;
SELECT count(*), sum(d.d), max(d.name) FROM a362_fact f JOIN a362_dim d ON f.ks = d.s WHERE f.v <= 600;
SELECT count(*), sum(d.id) FROM a362_fact f JOIN a362_dim d ON f.kt = d.name WHERE f.v <= 300 AND d.id % 50 = 0;
SELECT count(*), count(d.id), count(f.k), sum(d.d), min(d.name) FROM a362_fact f FULL JOIN a362_dim d ON f.k = d.id;
SELECT count(*), count(f.k), sum(d.extra), max(d.name) FROM a362_fact f RIGHT JOIN a362_dim d ON f.k = d.id;
SELECT d.id, d.name, d.note, d.extra, f.v FROM a362_fact f JOIN a362_dim d ON f.k = d.id WHERE f.v IN (3, 3457, 20000) ORDER BY f.v;
SET work_mem = '64kB';
SELECT count(*), sum(length(d.name)), sum(d.extra), max(d.note) FROM a362_fact f JOIN a362_dim d ON f.k = d.id;
RESET work_mem;
RESET max_parallel_workers_per_gather;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET enable_mergejoin;
RESET enable_nestloop;
DROP TABLE a362_fact;
DROP TABLE a362_dim;
