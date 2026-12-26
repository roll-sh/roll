-- A partial index's implied quals (agent 352): PostgreSQL 18.6 leaves the quals its predicate implies
-- out of an index scan's plan (create_indexscan_plan); roll keeps them in the scan's filter and leaves
-- them out at execution (exec::scan::pred_reduced). The plans and results here are 18.6's: a fully
-- implied qual, one only partly implied, a qual implying an OR predicate, a constant a later pass
-- folds (evaluated, as it matches no implied conjunct), an index-only scan whose implied qual reads a
-- column the index doesn't hold, a partial hash index's, which keeps its implied qual as a Filter (no
-- amoptionalkey: check_index_predicates leaves it in indrestrictinfo), and its bitmap scan's, and an
-- UPDATE's, a DELETE's and a FOR UPDATE's scan, which keep theirs.
CREATE TABLE a352p_t (id int, a int, b int, c text);
INSERT INTO a352p_t SELECT g, g % 100, g % 300, 'c' || (g % 1000) FROM generate_series(1, 20000) g;
CREATE INDEX a352p_a ON a352p_t (a) WHERE b < 10;
CREATE INDEX a352p_or ON a352p_t (a) WHERE b < 0 OR b > 280;
CREATE INDEX a352p_c ON a352p_t (c) WHERE a < 50;
CREATE INDEX a352p_h ON a352p_t USING hash (id) WHERE b < 10;
VACUUM (ANALYZE) a352p_t;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT a FROM a352p_t WHERE a = 5 AND b < 10;
SELECT count(*), sum(a) FROM a352p_t WHERE a = 5 AND b < 10;
EXPLAIN (COSTS OFF) SELECT a, b FROM a352p_t WHERE a = 5 AND b < 10 AND b > 3;
SELECT count(*), sum(b) FROM a352p_t WHERE a = 5 AND b < 10 AND b > 3;
SELECT count(*), sum(b) FROM a352p_t WHERE a = 5 AND b < 5;
EXPLAIN (COSTS OFF) SELECT a FROM a352p_t WHERE a = 7 AND b > 290;
SELECT count(*), sum(a) FROM a352p_t WHERE a = 7 AND b > 290;
SELECT count(*), sum(a) FROM a352p_t WHERE a = 5 AND b < 5 + 5;
EXPLAIN (COSTS OFF) SELECT c FROM a352p_t WHERE c = 'c7' AND a < 50;
SELECT count(*), min(c), max(c) FROM a352p_t WHERE c = 'c7' AND a < 50;
SELECT count(*) FROM a352p_t WHERE c >= 'c1' AND c < 'c2' AND a < 50;
EXPLAIN (COSTS OFF) SELECT id, b FROM a352p_t WHERE id = 3 AND b < 10;
SELECT id, b FROM a352p_t WHERE id = 3 AND b < 10;
EXPLAIN SELECT id, b FROM a352p_t WHERE id = 3 AND b < 10;
EXPLAIN (COSTS OFF) SELECT id, b FROM a352p_t WHERE id = 3 AND b < 5;
SET enable_indexscan = off;
SET enable_bitmapscan = on;
EXPLAIN (COSTS OFF) SELECT id, b FROM a352p_t WHERE id = 3 AND b < 10;
SELECT id, b FROM a352p_t WHERE id = 3 AND b < 10;
RESET enable_indexscan;
SET enable_bitmapscan = off;
BEGIN;
UPDATE a352p_t SET id = -id WHERE a = 5 AND b < 10;
SELECT count(*) FROM a352p_t WHERE a = 5 AND b < 10 AND id < 0;
DELETE FROM a352p_t WHERE a = 5 AND b < 10 AND id < -10000;
SELECT count(*), sum(a) FROM a352p_t WHERE a = 5 AND b < 10;
SELECT count(*) FROM (SELECT id FROM a352p_t WHERE a = 5 AND b < 10 FOR UPDATE) s;
ROLLBACK;
SELECT count(*), sum(a) FROM a352p_t WHERE a = 5 AND b < 10;
DROP TABLE a352p_t;
