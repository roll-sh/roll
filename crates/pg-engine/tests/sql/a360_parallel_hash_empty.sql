-- An empty Parallel Hash under EXPLAIN ANALYZE: a Parallel Hash Join reads no outer row before
-- its participants build the shared table (ExecHashJoin's parallel branch), so with no inner
-- row an inner or semi join leaves its outer side "never executed", and no participant probes
-- a batch of the table, whose memory shows 0kB (ExecHashTableDetachBatch measures it); a left
-- join reads its outer side all and shows the table's bucket array. A serial Hash Join, for
-- comparison, reads the outer side's first row before building. (a360_ph_plan: the parallel
-- plans whole but for their Parallel Seq Scans' rows and loops and rows removed, which in 18.6
-- are the participants' timing, a late worker scanning none; an anti join, hashed the other
-- way round, isn't here: 18.6's Parallel Hash memory varies with that timing too.)
CREATE FUNCTION a360_ph_plan(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
    IF l ~ 'Parallel Seq Scan' THEN
      l := regexp_replace(l, 'rows=[0-9.]+ loops=[0-9]+', 'rows=R loops=L');
    ELSIF l ~ 'Rows Removed by Filter' THEN
      l := regexp_replace(l, '[0-9]+$', 'N');
    END IF;
    RETURN NEXT l;
  END LOOP;
END $$;
CREATE TABLE a360_ph_x (id int, c float8) WITH (autovacuum_enabled = off);
INSERT INTO a360_ph_x SELECT i, i FROM generate_series(1, 200000) i;
CREATE TABLE a360_ph_y (id int, v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_ph_y SELECT i, i % 7 FROM generate_series(1, 300000) i;
VACUUM ANALYZE a360_ph_x;
VACUUM ANALYZE a360_ph_y;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT l AS plan FROM a360_ph_plan('SELECT count(*) FROM a360_ph_y y JOIN a360_ph_x x ON x.id = y.id WHERE x.c > 1000000') WITH ORDINALITY AS p(l, n) ORDER BY n;
SELECT count(*) FROM a360_ph_y y JOIN a360_ph_x x ON x.id = y.id WHERE x.c > 1000000;
SELECT l AS plan FROM a360_ph_plan('SELECT count(*) FROM a360_ph_y y WHERE EXISTS (SELECT 1 FROM a360_ph_x x WHERE x.id = y.id AND x.c > 1000000)') WITH ORDINALITY AS p(l, n) ORDER BY n;
SELECT l AS plan FROM a360_ph_plan('SELECT count(*) FROM a360_ph_y y LEFT JOIN a360_ph_x x ON x.id = y.id AND x.c > 1000000') WITH ORDINALITY AS p(l, n) ORDER BY n;
SELECT count(*), count(x.id) FROM a360_ph_y y LEFT JOIN a360_ph_x x ON x.id = y.id AND x.c > 1000000;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_ph_y y JOIN a360_ph_x x ON x.id = y.id WHERE x.c > 1000000;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_ph_x, a360_ph_y;
DROP FUNCTION a360_ph_plan(text);
