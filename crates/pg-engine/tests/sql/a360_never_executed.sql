-- EXPLAIN ANALYZE counts a node's loop when a loop first calls it (InstrStartNode /
-- InstrEndLoop): a node opened and never read shows "never executed". Four shapes, the whole
-- output compared: a hash join's outer side over an empty inner side, a Limit that stops
-- before reading its input, an InitPlan never needed, and a nested loop's inner side (each
-- outer row a loop; an empty outer side, none).
CREATE TABLE a360_ne_a (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_ne_a SELECT i, i % 500, i % 97 FROM generate_series(1, 20000) i;
CREATE INDEX a360_ne_a_v ON a360_ne_a (v);
CREATE TABLE a360_ne_b (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
INSERT INTO a360_ne_b SELECT i, i FROM generate_series(1, 3) i;
CREATE TABLE a360_ne_e (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
CREATE TABLE a360_ne_z (x int) WITH (autovacuum_enabled = off);
INSERT INTO a360_ne_z VALUES (3);
VACUUM ANALYZE a360_ne_a;
VACUUM ANALYZE a360_ne_b;
VACUUM ANALYZE a360_ne_e;
VACUUM ANALYZE a360_ne_z;
SET max_parallel_workers_per_gather = 0;

-- a hash join over an empty inner side: its outer side never executed
SET enable_nestloop = off;
SET enable_mergejoin = off;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_ne_a a JOIN a360_ne_e e ON e.k = a.k WHERE a.v = 3;
RESET enable_mergejoin;
RESET enable_nestloop;

-- a Limit 0: its input never executed
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT * FROM a360_ne_a LIMIT 0;

-- an InitPlan the scan never needs (no row to compare): never executed
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT * FROM a360_ne_e e WHERE e.k = (SELECT min(x) FROM a360_ne_z);

-- a nested loop's inner index scan: a loop each outer row; under an empty outer side, never executed
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_ne_b b JOIN a360_ne_a a ON a.v = b.k;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM a360_ne_e e JOIN a360_ne_a a ON a.v = e.k;
RESET enable_material;
RESET enable_mergejoin;
RESET enable_hashjoin;

RESET max_parallel_workers_per_gather;
DROP TABLE a360_ne_a, a360_ne_b, a360_ne_e, a360_ne_z;
