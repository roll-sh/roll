-- golden: raw-order
-- An OFFSET's skipped rows (agent 362: a plain sequential scan passes them over unmade,
-- `Node::skip_rows`): the rows after them, EXPLAIN ANALYZE's counts (the scan returns the
-- skipped rows too), an expression over a skipped row evaluated (its error raised), an
-- OFFSET past the end, a locking statement's OFFSET.
CREATE TABLE a362_os (id int, k int, t text) WITH (autovacuum_enabled = off);
INSERT INTO a362_os SELECT i, i % 40, 'v' || i FROM generate_series(1, 3000) i;
SET max_parallel_workers_per_gather = 0;
SELECT * FROM a362_os OFFSET 2995;
SELECT id, k FROM a362_os LIMIT 3 OFFSET 2000;
SELECT t FROM a362_os LIMIT 2 OFFSET 1;
SELECT id FROM a362_os OFFSET 3000;
SELECT id FROM a362_os OFFSET 5000;
SELECT k + 1, id FROM a362_os OFFSET 2997;
SELECT id FROM a362_os WHERE k = 7 OFFSET 70;
-- (A set-returning function in the list: its rows are the ones counted.)
SELECT generate_series(1, 2), id FROM a362_os OFFSET 5997;
SELECT id, generate_series(1, id % 3) FROM a362_os LIMIT 4 OFFSET 2990;
SELECT 1 / (id - 5) FROM a362_os OFFSET 100;
SELECT 1 / (id - 500) FROM a362_os LIMIT 2 OFFSET 100;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT * FROM a362_os OFFSET 2990;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id, k FROM a362_os LIMIT 5 OFFSET 100;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k + 1 FROM a362_os OFFSET 2995;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id FROM a362_os OFFSET 5000;
BEGIN;
SELECT id FROM a362_os LIMIT 2 OFFSET 3 FOR UPDATE;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id FROM a362_os LIMIT 2 OFFSET 3 FOR UPDATE;
COMMIT;
BEGIN;
DECLARE a362_oc NO SCROLL CURSOR FOR SELECT id FROM a362_os OFFSET 2996;
FETCH 2 FROM a362_oc;
FETCH 5 FROM a362_oc;
COMMIT;
