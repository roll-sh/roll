-- CREATE TABLE AS, SELECT INTO and a materialized view's query run through the executor as any query does
-- (agent 361): under a Gather of two workers a Parallel Seq Scan is three scans of its table in
-- pg_stat_user_tables, the leader's and each worker's. roll ran these statements' queries without starting
-- their Gathers and counted one.
CREATE TABLE a361c_x (id int, a int, c float8) WITH (autovacuum_enabled = off);
INSERT INTO a361c_x SELECT i, i % 1000, (i * 13) % 1000 FROM generate_series(1, 20000) i;
VACUUM ANALYZE a361c_x;
SET parallel_setup_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a361c_b AS SELECT seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname = 'a361c_x';
EXPLAIN (COSTS OFF) CREATE TABLE a361c_t1 AS SELECT count(*) AS n FROM a361c_x WHERE c < 8;
CREATE TABLE a361c_t1 AS SELECT count(*) AS n FROM a361c_x WHERE c < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
SELECT count(*) AS n INTO a361c_t2 FROM a361c_x WHERE c < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
CREATE MATERIALIZED VIEW a361c_m AS SELECT count(*) AS n FROM a361c_x WHERE c < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
REFRESH MATERIALIZED VIEW a361c_m;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
-- Its rows, not an aggregate over them.
CREATE TABLE a361c_t3 AS SELECT id, a FROM a361c_x WHERE c < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
SELECT count(*), sum(id) FROM a361c_t3;
-- Under EXPLAIN ANALYZE, and of a prepared statement.
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) CREATE TABLE a361c_t4 AS SELECT count(*) AS n FROM a361c_x WHERE c < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
PREPARE a361c_p AS SELECT count(*) AS n FROM a361c_x WHERE c < 8;
CREATE TABLE a361c_t5 AS EXECUTE a361c_p;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
-- WITH NO DATA runs nothing; no workers: one scan.
CREATE TABLE a361c_t6 AS SELECT count(*) AS n FROM a361c_x WHERE c < 8 WITH NO DATA;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
SET max_parallel_workers_per_gather = 0;
CREATE TABLE a361c_t7 AS SELECT count(*) AS n FROM a361c_x WHERE c < 8;
SELECT pg_stat_force_next_flush();
SELECT s.seq_scan - b.seq_scan AS seq, s.seq_tup_read - b.seq_tup_read AS seq_rows FROM pg_stat_user_tables s, a361c_b b WHERE s.relname = 'a361c_x';
SELECT n FROM a361c_t1 UNION ALL SELECT n FROM a361c_t2 UNION ALL SELECT n FROM a361c_m UNION ALL SELECT n FROM a361c_t4 UNION ALL SELECT n FROM a361c_t5 UNION ALL SELECT n FROM a361c_t7;
DEALLOCATE a361c_p;
DROP MATERIALIZED VIEW a361c_m;
DROP TABLE a361c_x, a361c_t1, a361c_t2, a361c_t3, a361c_t4, a361c_t5, a361c_t6, a361c_t7;
