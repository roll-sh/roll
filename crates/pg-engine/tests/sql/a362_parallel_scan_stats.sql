-- Agent 362: pg_stat_*_tables for sequential scans run in parallel, as PostgreSQL 18.6 counts
-- them. A Parallel Seq Scan is counted once by the leader (which starts its scan whether or not
-- it takes part) and once by each worker launched; a plain Seq Scan under a Gather (a Hash's
-- input) is run whole by every participant: its scans and its rows read are theirs summed.
-- The workers' counts reach the shared statistics when they exit; the leader's are its own
-- (pg_stat_xact_user_tables) until it reports. Recorded with forced parallel plans.
CREATE TABLE a362s_t (id int, g int, pad text);
INSERT INTO a362s_t SELECT i, i % 100, repeat('x', 40) FROM generate_series(1, 60000) i;
CREATE TABLE a362s_u (id int, w int);
INSERT INTO a362s_u SELECT i, i % 7 FROM generate_series(1, 20000) i;
CREATE TABLE a362s_p (id int, v int) PARTITION BY RANGE (id);
CREATE TABLE a362s_p1 PARTITION OF a362s_p FOR VALUES FROM (0) TO (5000);
CREATE TABLE a362s_p2 PARTITION OF a362s_p FOR VALUES FROM (5000) TO (12001);
INSERT INTO a362s_p SELECT i, i FROM generate_series(1, 12000) i;
ANALYZE a362s_t;
ANALYZE a362s_u;
ANALYZE a362s_p;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SET enable_mergejoin = off;
SET enable_nestloop = off;
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a362x_b AS SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
CREATE TEMP TABLE a362x_at AS SELECT clock_timestamp() AS t0;
-- two workers and the leader
EXPLAIN (COSTS OFF) SELECT count(*) FROM a362s_t;
SELECT count(*) FROM a362s_t;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- its last scan is stamped
SELECT s.last_seq_scan >= a.t0 AS stamped FROM pg_stat_user_tables s, a362x_at a WHERE s.relname = 'a362s_t';
-- one worker planned
SET max_parallel_workers_per_gather = 1;
SELECT count(*) FROM a362s_t;
SET max_parallel_workers_per_gather = 2;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- four workers planned and launched
SET max_parallel_workers_per_gather = 4;
ALTER TABLE a362s_t SET (parallel_workers = 4);
EXPLAIN (COSTS OFF) SELECT count(*) FROM a362s_t;
SELECT count(*) FROM a362s_t;
ALTER TABLE a362s_t RESET (parallel_workers);
SET max_parallel_workers_per_gather = 2;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- the leader not taking part: it still starts its scan
SET parallel_leader_participation = off;
SELECT count(*) FROM a362s_t;
RESET parallel_leader_participation;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- no worker launched
SET max_parallel_workers = 0;
SELECT count(*) FROM a362s_t;
RESET max_parallel_workers;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- one of two launched
SET max_parallel_workers = 1;
SELECT count(*) FROM a362s_t;
RESET max_parallel_workers;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- rows through the Gather
SELECT count(*), sum(id) FROM (SELECT id FROM a362s_t WHERE g = 3 OFFSET 0) s;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- a Gather Merge
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT id FROM a362s_t WHERE g < 3 ORDER BY pad, id OFFSET 0) s;
SELECT count(*) FROM (SELECT id FROM a362s_t WHERE g < 3 ORDER BY pad, id OFFSET 0) s;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- a Parallel Hash Join: both sides
EXPLAIN (COSTS OFF) SELECT count(*) FROM a362s_t t JOIN a362s_u u ON t.id = u.id;
SELECT count(*) FROM a362s_t t JOIN a362s_u u ON t.id = u.id;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- a plain Hash under the Gather: every participant reads its input whole
SET enable_parallel_hash = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a362s_t t JOIN a362s_u u ON t.id = u.id;
SELECT count(*) FROM a362s_t t JOIN a362s_u u ON t.id = u.id;
RESET enable_parallel_hash;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- the same with the leader not taking part
SET enable_parallel_hash = off;
SET parallel_leader_participation = off;
SELECT count(*) FROM a362s_t t JOIN a362s_u u ON t.id = u.id;
RESET parallel_leader_participation;
RESET enable_parallel_hash;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- a Parallel Append: each member
EXPLAIN (COSTS OFF) SELECT count(*) FROM a362s_p;
SELECT count(*) FROM a362s_p;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- inside a transaction: the leader's own count, the workers' already shared
BEGIN;
SELECT count(*) FROM a362s_t;
SELECT seq_scan FROM pg_stat_xact_user_tables WHERE relname = 'a362s_t';
SELECT s.seq_scan - b.seq_scan AS shared FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.relname = 'a362s_t';
COMMIT;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- EXPLAIN ANALYZE runs the workers too
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a362s_t;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
-- a serial scan
SET max_parallel_workers_per_gather = 0;
SELECT count(*) FROM a362s_t;
SET max_parallel_workers_per_gather = 2;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS scans, s.seq_tup_read - b.seq_tup_read AS read FROM pg_stat_user_tables s JOIN a362x_b b USING (relname) WHERE s.seq_scan <> b.seq_scan OR s.seq_tup_read <> b.seq_tup_read ORDER BY 1;
DELETE FROM a362x_b;
INSERT INTO a362x_b SELECT relname, seq_scan, seq_tup_read FROM pg_stat_user_tables WHERE relname LIKE 'a362s%';
RESET max_parallel_workers_per_gather;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET enable_mergejoin;
RESET enable_nestloop;
DROP TABLE a362x_b;
DROP TABLE a362x_at;
DROP TABLE a362s_p;
DROP TABLE a362s_u;
DROP TABLE a362s_t;
