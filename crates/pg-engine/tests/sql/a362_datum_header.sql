-- golden: raw-order
-- A one-column Sort's Disk (agent 362, with agent 361's probes of PostgreSQL 18.6): a
-- varlena an expression made since a tuple was last formed keeps its four-byte header in
-- the sort of datums; one read from a formed tuple has the short one; a Sort of two columns
-- or more forms tuples, short either way.
CREATE TABLE a362_dh (id int, u numeric, t text) WITH (autovacuum_enabled = off);
INSERT INTO a362_dh SELECT i, i, 'v' || i FROM generate_series(1, 20000) i;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '64kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT u FROM a362_dh ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT u + 0 FROM a362_dh ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id::numeric FROM a362_dh ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT t FROM a362_dh ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT 'v' || id FROM a362_dh ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT u FROM (SELECT u FROM a362_dh OFFSET 0) x ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT x FROM (SELECT u + 0 AS x FROM a362_dh OFFSET 0) y ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT u, id FROM a362_dh ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT u + 0, id FROM a362_dh ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT u + 0 FROM a362_dh ORDER BY id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT u FROM a362_dh ORDER BY id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) WITH c AS MATERIALIZED (SELECT u + 0 AS x FROM a362_dh) SELECT x FROM c ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT 1.5 + 0 FROM a362_dh ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT repeat('x', 200) || id FROM a362_dh ORDER BY 1;
-- (Agent 360's shapes: an Append of two made columns; an aggregate's group key; a window
-- function's column; a VALUES list; a set-returning function's rows. Not here, each a
-- difference left: an Append of a made and a stored column, whose rows PostgreSQL counts
-- each by its own header (480kB where the engine says 416); an aggregate's result sorted,
-- where PostgreSQL's Sort carries the group key too (456kB against 280).)
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT u + 0 FROM a362_dh UNION ALL SELECT u + 1 FROM a362_dh ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT u FROM a362_dh GROUP BY u ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT x FROM (SELECT sum(u) OVER (ORDER BY id) AS x FROM a362_dh) w ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT x FROM (VALUES ('a'), ('b'), ('c')) v(x), generate_series(1, 5000) ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT * FROM (VALUES (1.5), (2.5), (0.5)) v(x) ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT generate_series(1, 20000)::numeric ORDER BY 1;
-- (A computed value of a fixed-length type passed by reference has no header to differ: an
-- interval, a uuid.)
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id * interval '1 second' FROM a362_dh ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT md5(id::text)::uuid FROM a362_dh ORDER BY 1;
SELECT u + 0 FROM a362_dh ORDER BY 1 OFFSET 19997;
