-- A plain run executes the tree EXPLAIN shows (agent 361): the scans a statement's run starts, by
-- pg_stat_user_tables, are those of PostgreSQL 18.6's plan for it. The join search keeps a join group's
-- cheapest tree as the plan and its sorted tree beside it for the grouping or DISTINCT above to choose; a run
-- takes the one chosen (binder Analyzed::run_plan, explain::run_plan). A hash join of two sequential scans run
-- under a plan shown as a nested loop of index scans shows here as sequential scans counted.
-- (The scans of a361r_n only: PostgreSQL's planner reads a361r_m's primary key for its column's range, which
-- pg_stat counts too.)
CREATE TABLE a361r_n (id int PRIMARY KEY, g int NOT NULL, f float8, t text) WITH (autovacuum_enabled = off);
INSERT INTO a361r_n SELECT i, i % 97, ((i * 13) % 1000) / 1000.0, 'r' || (i % 31) FROM generate_series(1, 20000) i;
CREATE INDEX a361r_n_g ON a361r_n (g);
CREATE TABLE a361r_m (g int PRIMARY KEY, name text, region int) WITH (autovacuum_enabled = off);
INSERT INTO a361r_m SELECT i, 'name' || i, i % 5 FROM generate_series(0, 96) i;
VACUUM ANALYZE a361r_n;
VACUUM ANALYZE a361r_m;
SET max_parallel_workers_per_gather = 0;
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a361r_b AS SELECT relname, seq_scan, idx_scan FROM pg_stat_user_tables WHERE relname LIKE 'a361r%';
-- The cheapest tree, hashed: a sequential scan of each table.
EXPLAIN (COSTS OFF) SELECT n.g, count(*) FROM a361r_n n JOIN a361r_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
SELECT count(*) FROM (SELECT n.g, count(*) FROM a361r_n n JOIN a361r_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g) s;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS seq, s.idx_scan - b.idx_scan AS idx FROM pg_stat_user_tables s JOIN a361r_b b USING (relname) WHERE s.relname = 'a361r_n';
-- The sorted tree under a GroupAggregate: index scans, the inner one once an outer row.
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT n.g, count(*) FROM a361r_n n JOIN a361r_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
SELECT count(*) FROM (SELECT n.g, count(*) FROM a361r_n n JOIN a361r_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g) s;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS seq, s.idx_scan - b.idx_scan AS idx FROM pg_stat_user_tables s JOIN a361r_b b USING (relname) WHERE s.relname = 'a361r_n';
-- Under a LIMIT the run stops in the fourth outer row.
EXPLAIN (COSTS OFF) SELECT n.g, count(*) FROM a361r_n n JOIN a361r_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g LIMIT 3;
SELECT n.g, count(*) FROM a361r_n n JOIN a361r_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g LIMIT 3;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS seq, s.idx_scan - b.idx_scan AS idx FROM pg_stat_user_tables s JOIN a361r_b b USING (relname) WHERE s.relname = 'a361r_n';
-- The other table's key, and no filter.
EXPLAIN (COSTS OFF) SELECT m.g, count(*) FROM a361r_n n JOIN a361r_m m ON m.g = n.g GROUP BY m.g LIMIT 3;
SELECT m.g, count(*) FROM a361r_n n JOIN a361r_m m ON m.g = n.g GROUP BY m.g LIMIT 3;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS seq, s.idx_scan - b.idx_scan AS idx FROM pg_stat_user_tables s JOIN a361r_b b USING (relname) WHERE s.relname = 'a361r_n';
-- A DISTINCT over the join.
EXPLAIN (COSTS OFF) SELECT DISTINCT n.g FROM a361r_n n JOIN a361r_m m ON m.g = n.g WHERE m.region < 3;
SELECT count(*) FROM (SELECT DISTINCT n.g FROM a361r_n n JOIN a361r_m m ON m.g = n.g WHERE m.region < 3) s;
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS seq, s.idx_scan - b.idx_scan AS idx FROM pg_stat_user_tables s JOIN a361r_b b USING (relname) WHERE s.relname = 'a361r_n';
-- A prepared statement's runs take the same tree.
PREPARE a361r_p(int) AS SELECT n.g, count(*) FROM a361r_n n JOIN a361r_m m ON m.g = n.g WHERE m.region < $1 GROUP BY n.g LIMIT 3;
EXECUTE a361r_p(3);
EXECUTE a361r_p(3);
SELECT pg_stat_force_next_flush();
SELECT s.relname, s.seq_scan - b.seq_scan AS seq, s.idx_scan - b.idx_scan AS idx FROM pg_stat_user_tables s JOIN a361r_b b USING (relname) WHERE s.relname = 'a361r_n';
DEALLOCATE a361r_p;
RESET enable_hashagg;
RESET max_parallel_workers_per_gather;
DROP TABLE a361r_b;
DROP TABLE a361r_n, a361r_m;
