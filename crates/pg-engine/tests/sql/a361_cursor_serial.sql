-- A cursor's query is planned without workers (standard_planner without CURSOR_OPT_PARALLEL_OK), whatever was
-- planned before it under the same settings, and the statements after it keep theirs (agent 361). The planner's
-- settings are read once for all the statements run under them; whether the query is a cursor's was read with
-- them, so the first statement after a SET decided for every one after it.
CREATE TABLE a361c_x (id int, a int, c float8) WITH (autovacuum_enabled = off);
INSERT INTO a361c_x SELECT i, i % 1000, (i * 13) % 1000 FROM generate_series(1, 20000) i;
VACUUM ANALYZE a361c_x;
SET parallel_setup_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
-- The cursor first under these settings: the statement after it has its workers.
BEGIN;
DECLARE a361c_cur CURSOR FOR SELECT count(*) FROM a361c_x WHERE c < 8;
FETCH ALL a361c_cur;
COMMIT;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a361c_x WHERE c < 8;
SELECT count(*) FROM a361c_x WHERE c < 8;
-- A statement first under new settings: the cursor has none.
SET max_parallel_workers = 7;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a361c_x WHERE c < 8;
BEGIN;
EXPLAIN (COSTS OFF) DECLARE a361c_cur CURSOR FOR SELECT count(*) FROM a361c_x WHERE c < 8;
DECLARE a361c_cur CURSOR FOR SELECT count(*) FROM a361c_x WHERE c < 8;
FETCH ALL a361c_cur;
COMMIT;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a361c_x WHERE c < 8;
-- The scans each run starts: the leader's and two workers' of the statement, one of the cursor.
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a361c_b AS SELECT seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname = 'a361c_x';
SELECT count(*) FROM a361c_x WHERE c < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
BEGIN;
DECLARE a361c_cur CURSOR FOR SELECT count(*) FROM a361c_x WHERE c < 8;
FETCH ALL a361c_cur;
COMMIT;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
RESET max_parallel_workers;
RESET parallel_setup_cost;
RESET min_parallel_table_scan_size;
RESET max_parallel_workers_per_gather;
DROP TABLE a361c_b;
DROP TABLE a361c_x;
