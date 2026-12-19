-- An index's counts after HOT updates: the index scans read each chain's root entry once (18.6), and a range whose bound
-- lies past the histogram has the planner read the column's actual end from the index (get_actual_variable_range),
-- which pg_stat counts: a scan, its entry, and a heap fetch where the row's page isn't all-visible.
-- An end probe that finds no entry counts the scan alone. A range with both bounds past the histogram probes both ends.
-- Dead entries at an end: the probe reads each (not the heap fetches of their dead tuples) up to the first live one, and
-- marks them LP_DEAD as any index scan (the next probe reads one); past 100 heap pages of dead tuples it gives up (the
-- estimate keeps the histogram's end), marking all it read but the last.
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
CREATE TABLE a352h_e (id int PRIMARY KEY, v int) WITH (fillfactor = 50, autovacuum_enabled = off);
INSERT INTO a352h_e SELECT g, 0 FROM generate_series(1, 200) g;
VACUUM (ANALYZE) a352h_e;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_e_pkey';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a352h_e WHERE id BETWEEN -5 AND 500;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_e_pkey';
DELETE FROM a352h_e WHERE id <= 5;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_e_pkey';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a352h_e WHERE id < -1;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_e_pkey';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a352h_e WHERE id < -1;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_e_pkey';
DELETE FROM a352h_e WHERE id >= 150;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_e_pkey';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a352h_e WHERE id > 500;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_e_pkey';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a352h_e WHERE id > 500;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_e_pkey';
DROP TABLE a352h_e;
-- (The estimate's rows: Plan Rows of EXPLAIN (FORMAT JSON).)
CREATE FUNCTION a352h_rows(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j json;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
  RETURN j->0->'Plan'->>'Plan Rows';
END $$;
-- (Rows of 1 kB, 7 a page: 1,500 dead at the low end are 215 heap pages, past 100 twice.)
CREATE TABLE a352h_g (id int PRIMARY KEY, v text) WITH (autovacuum_enabled = off);
INSERT INTO a352h_g SELECT g, repeat('x', 1000) FROM generate_series(1, 2000) g;
VACUUM (ANALYZE) a352h_g;
DELETE FROM a352h_g WHERE id <= 1500;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_g_pkey';
SELECT a352h_rows('SELECT * FROM a352h_g WHERE id < 10');
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_g_pkey';
SELECT a352h_rows('SELECT * FROM a352h_g WHERE id < 10');
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_g_pkey';
SELECT a352h_rows('SELECT * FROM a352h_g WHERE id < 10');
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_g_pkey';
DROP TABLE a352h_g;
DROP FUNCTION a352h_rows(text);
-- Other ways in (each planned once, as 18.6): an UPDATE's target scan (HOT updates: fillfactor 50); a prepared
-- statement's five custom plans and its generic one, whose bound is a parameter (the PREPARE plans nothing in 18.6),
-- and one without parameters, planned at its first EXECUTE;
-- a partitioned table's partitions, each with its own probes.
CREATE TABLE a352h_u (id int PRIMARY KEY, v int) WITH (fillfactor = 50, autovacuum_enabled = off);
INSERT INTO a352h_u SELECT g, 0 FROM generate_series(1, 200) g;
VACUUM (ANALYZE) a352h_u;
CREATE TABLE a352h_p (id int, v int) PARTITION BY RANGE (id);
CREATE TABLE a352h_p1 PARTITION OF a352h_p FOR VALUES FROM (1) TO (101) WITH (autovacuum_enabled = off);
CREATE TABLE a352h_p2 PARTITION OF a352h_p FOR VALUES FROM (101) TO (201) WITH (autovacuum_enabled = off);
CREATE INDEX ON a352h_p (id);
INSERT INTO a352h_p SELECT g, 0 FROM generate_series(1, 200) g;
VACUUM (ANALYZE) a352h_p1;
VACUUM (ANALYZE) a352h_p2;
ANALYZE a352h_p;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname IN ('a352h_u', 'a352h_p1', 'a352h_p2') ORDER BY 1;
UPDATE a352h_u SET v = v + 1 WHERE id BETWEEN -5 AND 500;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname IN ('a352h_u', 'a352h_p1', 'a352h_p2') ORDER BY 1;
PREPARE a352h_q(int) AS SELECT count(*) FROM a352h_u WHERE id BETWEEN $1 AND 500;
EXECUTE a352h_q(-1);
EXECUTE a352h_q(-2);
EXECUTE a352h_q(-3);
EXECUTE a352h_q(-4);
EXECUTE a352h_q(-5);
EXECUTE a352h_q(-6);
EXECUTE a352h_q(-7);
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname IN ('a352h_u', 'a352h_p1', 'a352h_p2') ORDER BY 1;
DEALLOCATE a352h_q;
PREPARE a352h_r AS SELECT count(*) FROM a352h_u WHERE id BETWEEN -5 AND 500;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname IN ('a352h_u', 'a352h_p1', 'a352h_p2') ORDER BY 1;
EXECUTE a352h_r;
EXECUTE a352h_r;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname IN ('a352h_u', 'a352h_p1', 'a352h_p2') ORDER BY 1;
DEALLOCATE a352h_r;
SELECT count(*) FROM a352h_p WHERE id BETWEEN -5 AND 500;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname IN ('a352h_u', 'a352h_p1', 'a352h_p2') ORDER BY 1;
DROP TABLE a352h_u, a352h_p;
-- An UPDATE through the primary key whose new versions don't fit their pages (fillfactor 100: not HOT): its scan
-- doesn't meet their entries, added to the leaf page after it read it (18.6 reads the 200 and the 2 ends).
CREATE TABLE a352h_n (id int PRIMARY KEY, v int) WITH (autovacuum_enabled = off);
INSERT INTO a352h_n SELECT g, 0 FROM generate_series(1, 200) g;
VACUUM (ANALYZE) a352h_n;
UPDATE a352h_n SET v = v + 1 WHERE id BETWEEN -5 AND 500;
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a352h_n_pkey';
SELECT n_tup_upd, n_tup_hot_upd FROM pg_stat_user_tables WHERE relname = 'a352h_n';
DROP TABLE a352h_n;
