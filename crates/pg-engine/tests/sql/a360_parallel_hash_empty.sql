-- An empty Parallel Hash under EXPLAIN ANALYZE: a Parallel Hash Join reads no outer row before
-- its participants build the shared table (ExecHashJoin's parallel branch), so with no inner
-- row an inner or semi join leaves its outer side "never executed"; a left join reads it all.
-- A serial Hash Join, for comparison, reads the outer side's first row before building.
CREATE TABLE a360_ph_x (id int, c float8) WITH (autovacuum_enabled = off);
INSERT INTO a360_ph_x SELECT i, i FROM generate_series(1, 30000) i;
CREATE TABLE a360_ph_y (id int, v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_ph_y SELECT i, i % 7 FROM generate_series(1, 60000) i;
VACUUM ANALYZE a360_ph_x;
VACUUM ANALYZE a360_ph_y;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_ph_y y JOIN a360_ph_x x ON x.id = y.id WHERE x.c > 100000;
SELECT count(*) FROM a360_ph_y y JOIN a360_ph_x x ON x.id = y.id WHERE x.c > 100000;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_ph_y y WHERE EXISTS (SELECT 1 FROM a360_ph_x x WHERE x.id = y.id AND x.c > 100000);
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_ph_y y LEFT JOIN a360_ph_x x ON x.id = y.id AND x.c > 100000;
SELECT count(*), count(x.id) FROM a360_ph_y y LEFT JOIN a360_ph_x x ON x.id = y.id AND x.c > 100000;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_ph_y y WHERE NOT EXISTS (SELECT 1 FROM a360_ph_x x WHERE x.id = y.id AND x.c > 100000);
SET max_parallel_workers_per_gather = 0;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_ph_y y JOIN a360_ph_x x ON x.id = y.id WHERE x.c > 100000;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_ph_x, a360_ph_y;
