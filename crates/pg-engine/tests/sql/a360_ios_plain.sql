-- An index-only scan's rows made from its entries where they lie (ScanNode::next_plain_ios) and its projection's
-- columns made by the scan (ios_row): the rows, a rescanned inner side (read whole, and stopped early under a
-- LIMIT), equal keys, a LIMIT and OFFSET, and the
-- index's counters as an index-only scan counts them (idx_scan, idx_tup_read, idx_tup_fetch), on an all-visible
-- heap and on one an UPDATE made not all-visible (its pages' rows fetched).
CREATE TABLE a360_iop (id int, k int, t text) WITH (autovacuum_enabled = off);
INSERT INTO a360_iop SELECT g, g % 7, 'v' || g FROM generate_series(1, 3000) g;
CREATE INDEX a360_iop_id ON a360_iop (id);
CREATE INDEX a360_iop_k ON a360_iop (k);
VACUUM ANALYZE a360_iop;
CREATE TABLE a360_ioo (v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_ioo VALUES (3), (5), (5);
ANALYZE a360_ioo;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT id FROM a360_iop ORDER BY id OFFSET 0) s;
SELECT count(*) FROM (SELECT id FROM a360_iop ORDER BY id OFFSET 0) s;
SELECT sum(id), min(id), max(id) FROM (SELECT id FROM a360_iop ORDER BY id OFFSET 0) s;
SELECT id FROM a360_iop ORDER BY id LIMIT 4 OFFSET 1500;
SELECT id FROM a360_iop ORDER BY id DESC LIMIT 3;
SELECT k, count(*) FROM (SELECT k FROM a360_iop ORDER BY k OFFSET 0) s GROUP BY k ORDER BY k;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;
SET enable_memoize = off;
EXPLAIN (COSTS OFF) SELECT o.v, count(*) FROM a360_ioo o JOIN a360_iop i ON i.k = o.v GROUP BY o.v ORDER BY o.v;
SELECT o.v, count(*) FROM a360_ioo o JOIN a360_iop i ON i.k = o.v GROUP BY o.v ORDER BY o.v;
EXPLAIN (COSTS OFF) SELECT o.v, x.k FROM a360_ioo o, LATERAL (SELECT k FROM a360_iop i WHERE i.k >= o.v ORDER BY k LIMIT 2) x ORDER BY 1, 2;
SELECT o.v, x.k FROM a360_ioo o, LATERAL (SELECT k FROM a360_iop i WHERE i.k >= o.v ORDER BY k LIMIT 2) x ORDER BY 1, 2;
RESET enable_memoize;
RESET enable_material;
RESET enable_mergejoin;
RESET enable_hashjoin;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a360_iop' ORDER BY 1;
UPDATE a360_iop SET t = t || 'x' WHERE id % 500 = 0;
SELECT count(*) FROM (SELECT id FROM a360_iop ORDER BY id OFFSET 0) s;
SELECT sum(id) FROM (SELECT id FROM a360_iop ORDER BY id OFFSET 0) s;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a360_iop' ORDER BY 1;
RESET max_parallel_workers_per_gather;
RESET enable_bitmapscan;
RESET enable_seqscan;
DROP TABLE a360_iop, a360_ioo;
