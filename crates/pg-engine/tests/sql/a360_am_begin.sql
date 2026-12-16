-- An index scan of an extension's access method (pgvector's HNSW and IVFFlat) begins at its first
-- fetch: ExecIndexScan's ExecReScan evaluates its ORDER BY argument, IndexNext's index_beginscan
-- SIRead-locks the index (an access method without predicate locks of its own), and amgettuple's
-- first call counts the scan and its search (hnswgettuple, ivfflatgettuple) before it checks the
-- query. One never fetched (the outer side of a hash join over an empty inner side) counts nothing
-- in pg_stat_user_indexes, shows no index searches and raises no error from its ORDER BY argument;
-- fetched, it does.
CREATE EXTENSION IF NOT EXISTS vector;
CREATE TABLE a360_ab_a (id int PRIMARY KEY, k int, v vector(2), w vector(2)) WITH (autovacuum_enabled = off);
INSERT INTO a360_ab_a SELECT i, i % 500, format('[%s,%s]', i % 50, i / 50)::vector, format('[%s,%s]', i / 50, i % 50)::vector
  FROM generate_series(1, 2000) i;
CREATE INDEX a360_ab_a_v ON a360_ab_a USING hnsw (v vector_l2_ops);
CREATE INDEX a360_ab_a_w ON a360_ab_a USING ivfflat (w vector_l2_ops) WITH (lists = 4);
CREATE TABLE a360_ab_e (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
CREATE TABLE a360_ab_z (x int) WITH (autovacuum_enabled = off);
INSERT INTO a360_ab_z VALUES (0);
VACUUM ANALYZE a360_ab_a;
VACUUM ANALYZE a360_ab_e;
VACUUM ANALYZE a360_ab_z;
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_nestloop = off;
SET enable_mergejoin = off;
CREATE TEMP TABLE a360_ab_s (name text, n bigint);

-- never fetched, then fetched: the scans counted
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT id, k FROM a360_ab_a ORDER BY v <-> '[3,3]' LIMIT 5) x JOIN a360_ab_e e ON e.k = x.k;
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT id, k FROM a360_ab_a ORDER BY w <-> '[3,3]' LIMIT 5) x JOIN a360_ab_e e ON e.k = x.k;
SELECT pg_stat_force_next_flush();
INSERT INTO a360_ab_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname = 'a360_ab_a';
SELECT count(*) FROM (SELECT id, k FROM a360_ab_a ORDER BY v <-> '[3,3]' LIMIT 5) x JOIN a360_ab_e e ON e.k = x.k;
SELECT count(*) FROM (SELECT id, k FROM a360_ab_a ORDER BY w <-> '[3,3]' LIMIT 5) x JOIN a360_ab_e e ON e.k = x.k;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_ab_s s ON s.name = i.indexrelname ORDER BY 1;
DELETE FROM a360_ab_s;
INSERT INTO a360_ab_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname = 'a360_ab_a';
-- (LIMIT 1: the nearest row is the only one at distance 0; the next four tie, in the search's order)
SELECT id FROM a360_ab_a ORDER BY v <-> '[3,3]' LIMIT 1;
SELECT id FROM a360_ab_a ORDER BY w <-> '[3,3]' LIMIT 1;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_ab_s s ON s.name = i.indexrelname ORDER BY 1;

-- EXPLAIN ANALYZE: a never executed scan's index searches (its lines without the run's figures:
-- roll shows a node opened and never read as "actual rows=0.00 loops=1", where 18.6 shows "never
-- executed"), then the same scan executed
CREATE FUNCTION a360_ab_searches(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE ln text;
BEGIN
  FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
    CONTINUE WHEN ln !~ 'Index Scan|Index Searches';
    RETURN NEXT regexp_replace(btrim(ln), ' \((actual [^)]*|never executed)\)$', '');
  END LOOP;
END $$;
SELECT a360_ab_searches('SELECT count(*) FROM (SELECT id, k FROM a360_ab_a ORDER BY v <-> ''[3,3]'' LIMIT 5) x JOIN a360_ab_e e ON e.k = x.k');
SELECT a360_ab_searches('SELECT id FROM a360_ab_a ORDER BY v <-> ''[3,3]'' LIMIT 3');

-- an ORDER BY argument that fails (an InitPlan dividing by zero): never fetched, no error; fetched,
-- the error
SELECT count(*) FROM (SELECT id, k FROM a360_ab_a ORDER BY v <-> (SELECT format('[%s,1]', 1 / min(x))::vector FROM a360_ab_z) LIMIT 5) x JOIN a360_ab_e e ON e.k = x.k;
SELECT id FROM a360_ab_a ORDER BY v <-> (SELECT format('[%s,1]', 1 / min(x))::vector FROM a360_ab_z) LIMIT 3;

-- under SERIALIZABLE, the argument is evaluated before the index is locked: the failed statement
-- (rolled back to its savepoint) leaves its InitPlan's table locked, not the index
BEGIN ISOLATION LEVEL SERIALIZABLE;
SAVEPOINT a360_ab;
SELECT id FROM a360_ab_a ORDER BY v <-> (SELECT format('[%s,1]', 1 / min(x))::vector FROM a360_ab_z) LIMIT 3;
ROLLBACK TO SAVEPOINT a360_ab;
SELECT locktype, relation::regclass, mode FROM pg_locks WHERE pid = pg_backend_pid() AND mode = 'SIReadLock' ORDER BY 2;
COMMIT;

-- a query of other dimensions: counted, then its error (the check after the count)
SELECT pg_stat_force_next_flush();
DELETE FROM a360_ab_s;
INSERT INTO a360_ab_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname = 'a360_ab_a';
SELECT id FROM a360_ab_a ORDER BY v <-> '[1,2,3]' LIMIT 3;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_ab_s s ON s.name = i.indexrelname ORDER BY 1;

DROP FUNCTION a360_ab_searches(text);
RESET enable_mergejoin;
RESET enable_nestloop;
RESET enable_bitmapscan;
RESET enable_seqscan;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_ab_a, a360_ab_e, a360_ab_z;
