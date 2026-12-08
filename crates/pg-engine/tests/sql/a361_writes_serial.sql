-- No parallel plan is made for a statement that writes, locks rows or calls a parallel unsafe function
-- (standard_planner), and the scans its run starts are the serial plan's (agent 361): the tree a run reads its
-- Gathers off is the one EXPLAIN shows. An INSERT's SELECT counted a Gather's three scans of the table it read.
CREATE TABLE a361s_x (id int, a int, c float8) WITH (autovacuum_enabled = off);
INSERT INTO a361s_x SELECT i, i % 1000, (i * 13) % 1000 FROM generate_series(1, 20000) i;
CREATE TABLE a361s_i (n bigint);
CREATE FUNCTION a361s_f(x int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN x; END $$;
VACUUM ANALYZE a361s_x;
SET parallel_setup_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a361s_b AS SELECT seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname = 'a361s_x';
-- A plain SELECT: the leader's scan and two workers'.
EXPLAIN (COSTS OFF) SELECT count(*) FROM a361s_x WHERE c < 8;
SELECT count(*) FROM a361s_x WHERE c < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361s_b b WHERE s.relname = 'a361s_x';
-- An INSERT's SELECT.
EXPLAIN (COSTS OFF) INSERT INTO a361s_i SELECT count(*) FROM a361s_x WHERE c < 8;
INSERT INTO a361s_i SELECT count(*) FROM a361s_x WHERE c < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361s_b b WHERE s.relname = 'a361s_x';
-- A DELETE reading it in a sub-select.
EXPLAIN (COSTS OFF) DELETE FROM a361s_i WHERE n > (SELECT count(*) FROM a361s_x WHERE c < 8);
DELETE FROM a361s_i WHERE n > (SELECT count(*) FROM a361s_x WHERE c < 8);
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361s_b b WHERE s.relname = 'a361s_x';
-- Rows locked.
EXPLAIN (COSTS OFF) SELECT id FROM a361s_x WHERE c < 1 AND id < 3500 FOR UPDATE;
SELECT id FROM a361s_x WHERE c < 1 AND id < 3500 FOR UPDATE;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361s_b b WHERE s.relname = 'a361s_x';
-- A parallel unsafe function (a function's default).
EXPLAIN (COSTS OFF) SELECT count(*) FROM a361s_x WHERE a361s_f(a) < 8;
SELECT count(*) FROM a361s_x WHERE a361s_f(a) < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361s_b b WHERE s.relname = 'a361s_x';
-- The same function declared safe: workers again.
ALTER FUNCTION a361s_f(int) PARALLEL SAFE;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a361s_x WHERE a361s_f(a) < 8;
SELECT count(*) FROM a361s_x WHERE a361s_f(a) < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361s_b b WHERE s.relname = 'a361s_x';
SELECT * FROM a361s_i;
RESET parallel_setup_cost;
RESET min_parallel_table_scan_size;
RESET max_parallel_workers_per_gather;
DROP TABLE a361s_b;
DROP TABLE a361s_x, a361s_i;
DROP FUNCTION a361s_f(int);
