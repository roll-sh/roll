-- An index's counts after HOT updates: the index scans read each chain's root entry once (18.6), and a range whose bound
-- lies past the histogram has the planner read the column's actual end from the index (get_actual_variable_range),
-- which pg_stat counts: a scan, its entry, and a heap fetch where the row's page isn't all-visible.
-- An end probe that finds no entry counts the scan alone.
SET enable_seqscan = off;
SET enable_bitmapscan = off;
CREATE TABLE a352h_t (id int PRIMARY KEY, k int, v int) WITH (fillfactor = 50, autovacuum_enabled = off);
INSERT INTO a352h_t SELECT g, g % 10, 0 FROM generate_series(1, 200) g;
CREATE INDEX a352h_k ON a352h_t (k);
VACUUM (ANALYZE) a352h_t;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a352h_t' ORDER BY 1;
-- HOT updates (v isn't indexed).
UPDATE a352h_t SET v = v + 1 WHERE id <= 20;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a352h_t' ORDER BY 1;
SELECT n_tup_hot_upd FROM pg_stat_user_tables WHERE relname = 'a352h_t';
SELECT count(*) FROM a352h_t WHERE k = 3;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a352h_t' ORDER BY 1;
SELECT sum(v) FROM a352h_t WHERE id BETWEEN 1 AND 30;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a352h_t' ORDER BY 1;
UPDATE a352h_t SET v = v + 1 WHERE id <= 20;
SELECT id, v FROM a352h_t WHERE id = 5;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a352h_t' ORDER BY 1;
-- Every row deleted and vacuumed away, the statistics kept: the planner's end probe past the histogram finds no entry,
-- a scan of the index that returns none (18.6 counts the scan as it begins).
DELETE FROM a352h_t;
VACUUM a352h_t;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a352h_t' ORDER BY 1;
SELECT count(*) FROM a352h_t WHERE id > 250;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a352h_t' ORDER BY 1;
DROP TABLE a352h_t;
