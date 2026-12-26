-- An expression index's scan is costed with the index's own correlation (agent 361): btcostestimate reads
-- the statistics ANALYZE keeps for the index itself when its first column is an expression. roll took 0
-- there: a few hundredths of a cost unit off (862.29 for 862.27 over 20,000 rows).
CREATE TABLE a361y_t (id int, k int, s int) WITH (autovacuum_enabled = off);
INSERT INTO a361y_t SELECT g, g % 300, g / 40 FROM generate_series(1, 20000) g;
CREATE INDEX a361y_k1 ON a361y_t ((k + 1));
CREATE INDEX a361y_s1 ON a361y_t ((s + 1));
CREATE INDEX a361y_s2 ON a361y_t ((s * 2), id);
CREATE INDEX a361y_sd ON a361y_t ((s + 3) DESC);
VACUUM (ANALYZE) a361y_t;
SELECT tablename, correlation FROM pg_stats WHERE tablename LIKE 'a361y\_%' AND attname = 'expr' ORDER BY 1;
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_sort = off;
-- Hardly correlated, and wholly: the heap's pages read at random, or in order.
EXPLAIN SELECT k + 1 FROM a361y_t ORDER BY k + 1;
EXPLAIN SELECT id FROM a361y_t WHERE k + 1 = 5;
EXPLAIN SELECT id FROM a361y_t WHERE k + 1 < 50;
EXPLAIN SELECT s + 1 FROM a361y_t ORDER BY s + 1;
EXPLAIN SELECT id FROM a361y_t WHERE s + 1 < 50;
-- A second column (the correlation taken at three quarters), a descending one (its sign turned).
EXPLAIN SELECT id FROM a361y_t WHERE s * 2 < 100;
EXPLAIN SELECT id FROM a361y_t WHERE s + 3 < 50;
