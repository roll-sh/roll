-- An index-only scan's counters as PostgreSQL 18.6 counts them (agent 352): idx_tup_fetch only
-- for the entries on pages the visibility map doesn't mark all-visible (pgstat_count_heap_fetch
-- in index_fetch_heap), idx_tup_read for every index tuple the scan returns, the entries of dead
-- versions too until kill_prior_tuple marks them, and EXPLAIN ANALYZE's Heap Fetches the scan's
-- total over its loops and workers. Serial with every page all-visible, after an UPDATE of 200
-- rows, and in parallel after VACUUM; in parallel again after a DELETE without VACUUM (pages not
-- all-visible), and with a transaction's own DELETE not committed. A count(*) through the scan
-- reads none of its columns: its runs are counted, not made rows, with the same counters.
CREATE TABLE a352i_t (id int PRIMARY KEY, v int NOT NULL, pad text);
INSERT INTO a352i_t SELECT g, g % 97, repeat('x', 100) FROM generate_series(1, 200000) g;
VACUUM (ANALYZE) a352i_t;
SELECT relpages, reltuples, relallvisible FROM pg_class WHERE relname = 'a352i_t';
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a352i_t;
SELECT count(*) FROM a352i_t;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352i_t_pkey';
SELECT idx_scan, idx_tup_fetch FROM pg_stat_user_tables WHERE relname = 'a352i_t';
UPDATE a352i_t SET v = v + 1 WHERE id % 1000 = 7;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a352i_t;
SELECT count(*) FROM a352i_t;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352i_t_pkey';
SELECT idx_scan, idx_tup_fetch FROM pg_stat_user_tables WHERE relname = 'a352i_t';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(t.id) FROM generate_series(1, 5) s JOIN a352i_t t ON t.id BETWEEN s * 1000 AND s * 1000 + 999;
VACUUM a352i_t;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a352i_t;
SELECT count(*) FROM a352i_t;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352i_t_pkey';
SELECT idx_scan, idx_tup_fetch FROM pg_stat_user_tables WHERE relname = 'a352i_t';
DELETE FROM a352i_t WHERE id % 500 = 3;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a352i_t;
SELECT count(*) FROM a352i_t;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352i_t_pkey';
SELECT idx_scan, idx_tup_fetch FROM pg_stat_user_tables WHERE relname = 'a352i_t';
BEGIN;
DELETE FROM a352i_t WHERE id % 250 = 11;
SELECT count(*) FROM a352i_t;
ROLLBACK;
SELECT count(*) FROM a352i_t;
