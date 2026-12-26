-- Each rebuilt index scans the heap. Copying existing versions is not an INSERT.
CREATE TABLE cl_copy (id int NOT NULL, k int);
INSERT INTO cl_copy SELECT i, i FROM generate_series(1, 3000) i;
CREATE UNIQUE INDEX cl_copy_id ON cl_copy (id);
CREATE INDEX cl_copy_k ON cl_copy (k);
BEGIN;
SET LOCAL max_parallel_maintenance_workers = 0;
INSERT INTO cl_copy VALUES (3001, 0);
CREATE TEMP TABLE saved_versions AS SELECT id, xmin AS old_xmin FROM cl_copy;
CREATE TEMP TABLE saved_counts AS SELECT seq_scan, seq_tup_read, n_tup_ins FROM pg_stat_xact_user_tables WHERE relname = 'cl_copy';
CLUSTER cl_copy USING cl_copy_k;
SELECT t.seq_scan - s.seq_scan AS scans, t.seq_tup_read - s.seq_tup_read AS tuples,
       t.n_tup_ins - s.n_tup_ins AS inserts
FROM pg_stat_xact_user_tables t, saved_counts s WHERE relname = 'cl_copy';
SELECT c.id, c.xmin = s.old_xmin AS kept FROM cl_copy c JOIN saved_versions s USING (id) WHERE c.id IN (1, 2, 3000, 3001) ORDER BY c.ctid;
ROLLBACK;
