-- The Gathers a statement starts are found without its EXPLAIN tree where its shape says there are none
-- (agent 361): a statement that writes, and one row read through a unique index, over a table big enough
-- for workers. Where a setting can still put a Gather there (debug_parallel_query), its workers are
-- planned and counted as before (pg_stat_database's parallel_workers_to_launch).
CREATE TABLE a361h_t (id int PRIMARY KEY, v int, filler char(84)) WITH (autovacuum_enabled = off);
INSERT INTO a361h_t SELECT i, i, '' FROM generate_series(1, 100000) i;
ANALYZE a361h_t;
SELECT pg_relation_size('a361h_t') >= 8 * 1024 * 1024 AS past_min_parallel_table_scan_size;
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a361h_w AS SELECT parallel_workers_to_launch AS n FROM pg_stat_database WHERE datname = current_database();
CREATE VIEW a361h_planned AS SELECT parallel_workers_to_launch - (SELECT n FROM a361h_w) AS workers FROM pg_stat_database WHERE datname = current_database();
-- One row through the primary key: no Gather, no worker.
EXPLAIN (COSTS OFF) SELECT v FROM a361h_t WHERE id = 77;
SELECT v FROM a361h_t WHERE id = 77;
SELECT v + 1, filler = '' FROM a361h_t WHERE id = 78 AND v > 0;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT workers FROM a361h_planned;
-- Under debug_parallel_query a Gather runs it in a worker: one a statement.
SET debug_parallel_query = on;
EXPLAIN (COSTS OFF) SELECT v FROM a361h_t WHERE id = 77;
SELECT v FROM a361h_t WHERE id = 77;
SELECT v FROM a361h_t WHERE id = 79;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT workers FROM a361h_planned;
-- A statement that writes has none, whatever the setting.
UPDATE a361h_t SET v = v + 1 WHERE id = 5;
INSERT INTO a361h_t VALUES (100001, 1, '');
DELETE FROM a361h_t WHERE id = 100001;
UPDATE a361h_t SET v = v + 1 WHERE v % 50000 = 0;
RESET debug_parallel_query;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT workers FROM a361h_planned;
-- Costs that make workers free don't put one over the one row either; a scan of the whole table keeps its
-- Gather and its workers. (The settings are put back before the count is read: PostgreSQL reads the
-- statistics view itself with a worker under them.)
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
EXPLAIN (COSTS OFF) SELECT v FROM a361h_t WHERE id = 77;
SELECT v FROM a361h_t WHERE id = 77;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
RESET min_parallel_index_scan_size;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT workers FROM a361h_planned;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a361h_t WHERE v % 7 = 1;
SELECT count(*) FROM a361h_t WHERE v % 7 = 1;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT workers FROM a361h_planned;
-- Cheap pages and a small parallel_setup_cost: still under it.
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
SELECT workers FROM a361h_planned;
DROP VIEW a361h_planned;
DROP TABLE a361h_t;
