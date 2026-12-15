-- A scan's run-time keys and TID list are evaluated at its first fetch (ExecIndexScan's ExecReScan,
-- MultiExecBitmapIndexScan, TidNext's TidListEval): one that fails, in a scan never fetched (the
-- probe side of a hash join over an empty inner side), raises no error; fetched, it does. And a
-- never executed index scan's EXPLAIN ANALYZE shows no index searches.
CREATE TABLE a360_se_a (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_se_a SELECT i, i % 500, i % 97 FROM generate_series(1, 20000) i;
CREATE INDEX a360_se_a_v ON a360_se_a (v);
CREATE TABLE a360_se_e (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
CREATE TABLE a360_se_z (x int) WITH (autovacuum_enabled = off);
INSERT INTO a360_se_z VALUES (0);
VACUUM ANALYZE a360_se_a;
VACUUM ANALYZE a360_se_e;
VACUUM ANALYZE a360_se_z;
SET max_parallel_workers_per_gather = 0;
SET enable_nestloop = off;
SET enable_mergejoin = off;

-- an index scan's run-time key (a sub-select dividing by zero)
SET enable_seqscan = off;
SET enable_bitmapscan = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_se_a a JOIN a360_se_e e ON e.k = a.k WHERE a.id = (SELECT 1 / min(x) FROM a360_se_z);
SELECT count(*) FROM a360_se_a a JOIN a360_se_e e ON e.k = a.k WHERE a.id = (SELECT 1 / min(x) FROM a360_se_z);
SELECT count(*) FROM a360_se_a a WHERE a.id = (SELECT 1 / min(x) FROM a360_se_z);

-- a bitmap index scan's
SET enable_indexscan = off;
SET enable_bitmapscan = on;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_se_a a JOIN a360_se_e e ON e.k = a.k WHERE a.v = (SELECT 1 / min(x) FROM a360_se_z);
SELECT count(*) FROM a360_se_a a JOIN a360_se_e e ON e.k = a.k WHERE a.v = (SELECT 1 / min(x) FROM a360_se_z);
SELECT count(*) FROM a360_se_a a WHERE a.v = (SELECT 1 / min(x) FROM a360_se_z);
RESET enable_indexscan;

-- a TID scan's TID list
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_se_a a JOIN a360_se_e e ON e.k = a.k WHERE a.ctid = (SELECT ('(0,' || 1 / min(x) || ')')::tid FROM a360_se_z);
SELECT count(*) FROM a360_se_a a JOIN a360_se_e e ON e.k = a.k WHERE a.ctid = (SELECT ('(0,' || 1 / min(x) || ')')::tid FROM a360_se_z);
SELECT count(*) FROM a360_se_a a WHERE a.ctid = (SELECT ('(0,' || 1 / min(x) || ')')::tid FROM a360_se_z);

-- EXPLAIN ANALYZE: a never executed index scan, then the same scan executed. (The never
-- executed one through a360_se_searches: its scan line without the run's figures, and its
-- Index Searches. roll shows a node opened and never read as "actual rows=0.00 loops=1",
-- where 18.6 shows "never executed": InstrNode counts a loop as it wraps the node.)
SET enable_bitmapscan = off;
CREATE FUNCTION a360_se_searches(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE ln text;
BEGIN
  FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
    CONTINUE WHEN ln !~ 'Index Scan|Index Searches';
    RETURN NEXT regexp_replace(btrim(ln), ' \((actual [^)]*|never executed)\)$', '');
  END LOOP;
END $$;
SELECT a360_se_searches('SELECT count(*) FROM a360_se_a a JOIN a360_se_e e ON e.k = a.k WHERE a.v = 3');
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_se_a a WHERE a.v = 3;

-- an index scan rescanned in place under a nested loop (40 outer rows): its searches counted at
-- each rescan, their total shown
CREATE TABLE a360_se_b (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
INSERT INTO a360_se_b SELECT i, i FROM generate_series(1, 40) i;
VACUUM ANALYZE a360_se_b;
SET enable_nestloop = on;
SET enable_hashjoin = off;
SET enable_material = off;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_se_b b JOIN a360_se_a a ON a.v = b.k;
RESET enable_material;
RESET enable_hashjoin;
DROP TABLE a360_se_b;
RESET enable_seqscan;
RESET enable_bitmapscan;
RESET enable_nestloop;
RESET enable_mergejoin;
RESET max_parallel_workers_per_gather;
DROP FUNCTION a360_se_searches(text);
DROP TABLE a360_se_a, a360_se_e, a360_se_z;
