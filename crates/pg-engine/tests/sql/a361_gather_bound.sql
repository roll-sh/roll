-- The Gathers a statement starts are found without its EXPLAIN tree where its shape says there are none
-- (agent 361): a statement that writes, and one row read through a unique index, over a table big enough
-- for workers. A plan that has a Gather keeps it and its workers: each process running a Parallel Seq Scan
-- counts as a scan of the table (pg_stat_user_tables).
CREATE TABLE a361h_t (id int PRIMARY KEY, v int, filler char(84)) WITH (autovacuum_enabled = off);
INSERT INTO a361h_t SELECT i, i, '' FROM generate_series(1, 100000) i;
ANALYZE a361h_t;
SELECT pg_relation_size('a361h_t') >= 8 * 1024 * 1024 AS past_min_parallel_table_scan_size;
-- One row through the primary key: no Gather.
EXPLAIN (COSTS OFF) SELECT v FROM a361h_t WHERE id = 77;
SELECT v FROM a361h_t WHERE id = 77;
SELECT v + 1, filler = '' FROM a361h_t WHERE id = 78 AND v > 0;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT seq_scan, idx_scan FROM pg_stat_user_tables WHERE relname = 'a361h_t';
-- A statement that writes has none: its scan of the table is one.
UPDATE a361h_t SET v = v + 1 WHERE id = 5;
INSERT INTO a361h_t VALUES (100001, 1, '');
DELETE FROM a361h_t WHERE id = 100001;
UPDATE a361h_t SET v = v + 1 WHERE v % 50000 = 0;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT seq_scan, idx_scan FROM pg_stat_user_tables WHERE relname = 'a361h_t';
-- Costs that make workers free don't put one over the one row either.
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
EXPLAIN (COSTS OFF) SELECT v FROM a361h_t WHERE id = 77;
SELECT v FROM a361h_t WHERE id = 77;
RESET min_parallel_table_scan_size;
RESET min_parallel_index_scan_size;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT seq_scan, idx_scan FROM pg_stat_user_tables WHERE relname = 'a361h_t';
-- A scan of the whole table keeps its Gather: the leader's scan and the worker's, a statement.
EXPLAIN (COSTS OFF) SELECT count(*) FROM a361h_t WHERE v % 7 = 1;
SELECT count(*) FROM a361h_t WHERE v % 7 = 1;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT seq_scan, idx_scan FROM pg_stat_user_tables WHERE relname = 'a361h_t';
EXPLAIN (COSTS OFF) SELECT v FROM a361h_t WHERE v % 9973 = 1;
SELECT v FROM a361h_t WHERE v % 9973 = 1 ORDER BY v;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT seq_scan, idx_scan FROM pg_stat_user_tables WHERE relname = 'a361h_t';
-- Cheap pages and a small parallel_setup_cost: the one row is still under it.
SET random_page_cost = 0.5;
SET seq_page_cost = 0.5;
SET parallel_setup_cost = 5;
EXPLAIN (COSTS OFF) SELECT v FROM a361h_t WHERE id = 77;
SELECT v FROM a361h_t WHERE id = 77;
SET parallel_setup_cost = 20;
SELECT v FROM a361h_t WHERE id = 80;
RESET random_page_cost;
RESET seq_page_cost;
RESET parallel_setup_cost;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT seq_scan, idx_scan FROM pg_stat_user_tables WHERE relname = 'a361h_t';
DROP TABLE a361h_t;
