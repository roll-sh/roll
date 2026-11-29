-- Bitmap heap scans over a btree or hash index of a small table: the bitmap index scan reads
-- each entry's row to check its conditions and the heap scan takes those rows as read. Rows
-- and their order, a filter past the index's conditions, an AND / OR of two indexes, rescans
-- in a nested loop, the transaction's own writes, row locks, and the statistics.
CREATE TABLE a354_t (id int PRIMARY KEY, k int, d date, v numeric(10,2), s text);
INSERT INTO a354_t SELECT g, g % 23, date '2024-01-01' + (g % 400), (g % 97) / 4.0, CASE WHEN g % 9 = 0 THEN NULL ELSE repeat(chr(97 + g % 26), 1 + g % 40) END FROM generate_series(1, 3000) g;
CREATE INDEX a354_t_k ON a354_t (k);
CREATE INDEX a354_t_d ON a354_t (d);
CREATE INDEX a354_t_h ON a354_t USING hash (v);
CREATE TABLE a354_n (k int, name text);
INSERT INTO a354_n VALUES (3, 'three'), (7, 'seven'), (11, 'eleven'), (40, 'none'), (NULL, 'null');
ANALYZE a354_t;
ANALYZE a354_n;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
EXPLAIN (COSTS OFF) SELECT count(*), sum(v), min(s), max(id) FROM a354_t WHERE k = 7;
SELECT count(*), sum(v), min(s), max(id) FROM a354_t WHERE k = 7;
-- a filter past the index's conditions; a LIMIT
SELECT id, k, d, v, left(s, 5) FROM a354_t WHERE k = 11 AND v > 20 AND s LIKE 'c%' ORDER BY id;
SELECT id, s FROM a354_t WHERE k IN (3, 5) AND id % 50 = 0 ORDER BY id LIMIT 7;
-- a date index bounded by timestamps (the range read is wider than the condition)
SELECT count(*), min(d), max(d) FROM a354_t WHERE d >= timestamp '2024-03-01 00:00:01' AND d < timestamp '2024-03-10 12:00';
-- a hash index
SELECT count(*), sum(id) FROM a354_t WHERE v = 12.25;
-- two indexes: BitmapAnd, BitmapOr
SELECT count(*), sum(id) FROM a354_t WHERE k = 7 AND d BETWEEN '2024-02-01' AND '2024-06-30';
SELECT count(*), sum(id) FROM a354_t WHERE k = 7 OR d = '2024-05-05' OR v = 12.25;
-- rescanned in a nested loop: the inner side a bitmap heap scan an outer row
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT n.name, count(t.id), sum(t.v) FROM a354_n n LEFT JOIN a354_t t ON t.k = n.k GROUP BY n.name ORDER BY n.name;
RESET enable_hashjoin;
RESET enable_mergejoin;
-- the transaction's own writes; row locks
BEGIN;
UPDATE a354_t SET k = 7, v = v + 1000 WHERE id IN (1, 2, 3);
DELETE FROM a354_t WHERE k = 7 AND id % 230 = 7;
INSERT INTO a354_t VALUES (3001, 7, '2024-07-07', 0.5, 'new');
SELECT count(*), sum(v), max(id) FROM a354_t WHERE k = 7;
SELECT id, v FROM a354_t WHERE k = 7 AND id < 60 ORDER BY id FOR UPDATE;
ROLLBACK;
SELECT count(*), sum(v), max(id) FROM a354_t WHERE k = 7;
-- statistics: the index's scans and entries, the heap's rows fetched
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a354_before AS SELECT i.idx_scan AS scans, i.idx_tup_read AS reads, t.idx_tup_fetch AS fetched, t.seq_scan AS seqs FROM pg_stat_user_indexes i, pg_stat_user_tables t WHERE i.indexrelname = 'a354_t_k' AND t.relname = 'a354_t';
SELECT count(*) FROM a354_t WHERE k = 3 AND v > 10;
SELECT pg_stat_force_next_flush();
SELECT i.idx_scan - b.scans AS scans, i.idx_tup_read - b.reads AS reads, t.idx_tup_fetch - b.fetched AS fetched, t.seq_scan - b.seqs AS seqs FROM pg_stat_user_indexes i, pg_stat_user_tables t, a354_before b WHERE i.indexrelname = 'a354_t_k' AND t.relname = 'a354_t';
DROP TABLE a354_t, a354_n;
