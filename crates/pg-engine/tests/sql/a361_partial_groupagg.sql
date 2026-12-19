-- A parallel GROUP BY over a partial plan already in the keys' order (agent 361): PostgreSQL 18.6 groups the
-- parallel index-only scan's rows as they come in each worker (Partial GroupAggregate, no Sort:
-- create_partial_grouping_paths' make_ordered_path), under a Gather finalized by hashing or a Gather Merge
-- finalized in order. roll sorted that scan again, which made the hashed partial form the cheaper one, and
-- with hashing off no partial aggregation at all.
CREATE TABLE a361gp_t (k int NOT NULL, v int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a361gp_t SELECT g % 300, g, repeat('x', 60) FROM generate_series(1, 30000) g;
CREATE INDEX a361gp_k ON a361gp_t (k);
VACUUM (ANALYZE) a361gp_t;
SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; SET min_parallel_index_scan_size = 0;
SET enable_seqscan = off; SET enable_bitmapscan = off;
EXPLAIN SELECT k, count(*) FROM a361gp_t GROUP BY k;
EXPLAIN SELECT k, count(*) FROM a361gp_t GROUP BY k ORDER BY k;
SET enable_hashagg = off;
EXPLAIN SELECT k, count(*) FROM a361gp_t GROUP BY k;
RESET enable_hashagg;
SELECT count(*), sum(c), min(k), max(k) FROM (SELECT k, count(*) AS c FROM a361gp_t GROUP BY k ORDER BY k) s;
RESET enable_seqscan; RESET enable_bitmapscan;
EXPLAIN (COSTS OFF) SELECT k, count(*) FROM a361gp_t GROUP BY k ORDER BY k;
