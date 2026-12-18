-- REINDEX INDEX CONCURRENTLY keeps what index_concurrently_swap carries to the new index: its
-- cumulative scan counts (pgstat_copy_relation_stats) and an expression column's statistics
-- target (the copy's attstattarget).
CREATE TABLE a351rs (id int, v int);
INSERT INTO a351rs SELECT g, g % 50 FROM generate_series(1, 1000) g;
CREATE INDEX a351rs_v ON a351rs (v);
CREATE INDEX a351rs_e ON a351rs ((v + 1));
ALTER INDEX a351rs_e ALTER COLUMN 1 SET STATISTICS 50;
VACUUM ANALYZE a351rs;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM a351rs WHERE v = 5;
SELECT count(*) FROM a351rs WHERE v = 7;
SELECT count(*) FROM a351rs WHERE v + 1 = 8;
RESET enable_seqscan;
RESET enable_bitmapscan;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch, last_idx_scan IS NOT NULL AS scanned FROM pg_stat_user_indexes WHERE relname = 'a351rs' ORDER BY 1;
REINDEX INDEX CONCURRENTLY a351rs_v;
REINDEX TABLE CONCURRENTLY a351rs;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch, last_idx_scan IS NOT NULL AS scanned FROM pg_stat_user_indexes WHERE relname = 'a351rs' ORDER BY 1;
SELECT attnum, attstattarget FROM pg_attribute WHERE attrelid = 'a351rs_e'::regclass ORDER BY 1;
DROP TABLE a351rs;
