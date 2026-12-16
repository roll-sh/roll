-- An index scan's run-time keys are evaluated at its first fetch (ExecIndexScan's ExecReScan,
-- MultiExecBitmapIndexScan): a key that runs something (an InitPlan, which scans a table and may
-- call nextval()) runs nothing for a scan never fetched (the outer side of a hash join over an
-- empty inner side), and once for a scan fetched. (A user's stable function in a key isn't here:
-- 18.6's planner runs it as it estimates the condition, estimate_expression_value, and roll's
-- doesn't.)
-- A parameterized inner index scan under a nested loop is bound again at each rescan, as before.
CREATE TABLE a360_rk_a (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_rk_a SELECT i, i % 500, i % 97 FROM generate_series(1, 20000) i;
CREATE INDEX a360_rk_a_v ON a360_rk_a (v);
CREATE TABLE a360_rk_b (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
INSERT INTO a360_rk_b SELECT i, i FROM generate_series(1, 40) i;
CREATE TABLE a360_rk_e (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
CREATE TABLE a360_rk_z (x int) WITH (autovacuum_enabled = off);
INSERT INTO a360_rk_z VALUES (3);
CREATE SEQUENCE a360_rk_seq;
VACUUM ANALYZE a360_rk_a;
VACUUM ANALYZE a360_rk_b;
VACUUM ANALYZE a360_rk_e;
VACUUM ANALYZE a360_rk_z;
SET max_parallel_workers_per_gather = 0;
SET enable_nestloop = off;
SET enable_mergejoin = off;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE a360_rk_s (name text, n bigint);

-- an index scan: an InitPlan's key (a360_rk_z scanned), never fetched, then fetched
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_rk_a a JOIN a360_rk_e e ON e.k = a.k WHERE a.v = (SELECT min(x) FROM a360_rk_z);
SELECT pg_stat_force_next_flush();
INSERT INTO a360_rk_s SELECT relname, seq_scan FROM pg_stat_user_tables WHERE relname = 'a360_rk_z';
SELECT count(*) FROM a360_rk_a a JOIN a360_rk_e e ON e.k = a.k WHERE a.v = (SELECT min(x) FROM a360_rk_z);
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.n AS scans FROM pg_stat_user_tables t JOIN a360_rk_s s ON s.name = t.relname;
DELETE FROM a360_rk_s;
INSERT INTO a360_rk_s SELECT relname, seq_scan FROM pg_stat_user_tables WHERE relname = 'a360_rk_z';
SELECT count(*), sum(id) FROM a360_rk_a a WHERE a.v = (SELECT min(x) FROM a360_rk_z);
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.n AS scans FROM pg_stat_user_tables t JOIN a360_rk_s s ON s.name = t.relname;

-- an InitPlan calling nextval(): never fetched, the sequence untouched; fetched, advanced once
SELECT count(*) FROM a360_rk_a a JOIN a360_rk_e e ON e.k = a.k WHERE a.v = (SELECT nextval('a360_rk_seq')::int);
SELECT last_value, is_called FROM a360_rk_seq;
SELECT count(*) FROM a360_rk_a a WHERE a.v = (SELECT nextval('a360_rk_seq')::int);
SELECT last_value, is_called FROM a360_rk_seq;

-- a key cast to a domain whose CHECK calls a user's function (user code with no call node in the
-- key; agent 356's review): never fetched, no notice; fetched, one
CREATE FUNCTION a360_rk_ok(int) RETURNS bool LANGUAGE plpgsql AS $$
BEGIN
  RAISE NOTICE 'a360_rk_ok(%)', $1;
  RETURN true;
END $$;
CREATE DOMAIN a360_rk_d AS int CHECK (a360_rk_ok(VALUE));
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_rk_a a JOIN a360_rk_e e ON e.k = a.k WHERE a.v = 3::a360_rk_d;
SELECT count(*) FROM a360_rk_a a JOIN a360_rk_e e ON e.k = a.k WHERE a.v = 3::a360_rk_d;
SELECT count(*), sum(id) FROM a360_rk_a a WHERE a.v = 3::a360_rk_d;

-- a bitmap heap scan's index scan with an InitPlan's key: never fetched, then fetched
SET enable_indexscan = off;
SET enable_bitmapscan = on;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_rk_a a JOIN a360_rk_e e ON e.k = a.k WHERE a.v = (SELECT nextval('a360_rk_seq')::int);
SELECT count(*) FROM a360_rk_a a JOIN a360_rk_e e ON e.k = a.k WHERE a.v = (SELECT nextval('a360_rk_seq')::int);
SELECT last_value, is_called FROM a360_rk_seq;
SELECT count(*) FROM a360_rk_a a WHERE a.v = (SELECT nextval('a360_rk_seq')::int);
SELECT last_value, is_called FROM a360_rk_seq;
RESET enable_indexscan;
SET enable_bitmapscan = off;

-- EXPLAIN ANALYZE of the never fetched scan (its lines without the run's figures: roll shows a
-- node opened and never read as "actual rows=0.00 loops=1", where 18.6 shows "never executed"),
-- then of the same scan fetched
CREATE FUNCTION a360_rk_lines(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE ln text;
BEGIN
  FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
    CONTINUE WHEN ln !~ 'Index Scan|Index Cond|Index Searches|InitPlan|Seq Scan on a360_rk_z';
    RETURN NEXT regexp_replace(btrim(ln), ' \((actual [^)]*|never executed)\)$', '');
  END LOOP;
END $$;
SELECT a360_rk_lines('SELECT count(*) FROM a360_rk_a a JOIN a360_rk_e e ON e.k = a.k WHERE a.v = (SELECT min(x) FROM a360_rk_z)');
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_rk_a a WHERE a.v = (SELECT min(x) FROM a360_rk_z);

-- a parameterized inner index scan under a nested loop of 40 outer rows: bound again at each
-- rescan, counted at each
SET enable_nestloop = on;
SET enable_hashjoin = off;
SET enable_material = off;
DELETE FROM a360_rk_s;
SELECT pg_stat_force_next_flush();
INSERT INTO a360_rk_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE indexrelname = 'a360_rk_a_v';
EXPLAIN (COSTS OFF) SELECT count(*), sum(a.id) FROM a360_rk_b b JOIN a360_rk_a a ON a.v = b.k;
SELECT count(*), sum(a.id) FROM a360_rk_b b JOIN a360_rk_a a ON a.v = b.k;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_rk_s s ON s.name = i.indexrelname;
RESET enable_material;
RESET enable_hashjoin;

DROP FUNCTION a360_rk_lines(text);
RESET enable_bitmapscan;
RESET enable_seqscan;
RESET enable_mergejoin;
RESET enable_nestloop;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_rk_a, a360_rk_b, a360_rk_e, a360_rk_z;
DROP SEQUENCE a360_rk_seq;
DROP DOMAIN a360_rk_d;
DROP FUNCTION a360_rk_ok(int);
