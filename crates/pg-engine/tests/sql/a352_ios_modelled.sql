-- A modelled table's serial index-only scans read their rows from the index entries (agent 352),
-- with PostgreSQL 18.6's results and counters: Heap Fetches and idx_tup_fetch only for the entries
-- on pages the visibility map doesn't mark all-visible, every page all-visible after VACUUM, some
-- not after an UPDATE and a DELETE, and a transaction's own uncommitted DELETE. A forward and a
-- backward scan, a GROUP BY and a DISTINCT, an unbounded bpchar whose values differ only by
-- trailing spaces, and (agent 362's case) a numeric index holding 1.0, 1.00 and 1.000, whose
-- equal keys aren't equal values: its scan keeps heap order. idx_tup_read after the UPDATE too: a
-- run of equal keys counts each of its rows against the entries walked (Kills::rows_read). (Not
-- compared: the numeric rows' order after an UPDATE that only changes a value's scale.)
CREATE TABLE a352m_t (id int, y text, k text, m int, b bpchar);
INSERT INTO a352m_t SELECT g, md5(g::text), 'k' || (g % 100), g % 100, CASE g % 3 WHEN 0 THEN 'a' WHEN 1 THEN 'a ' ELSE 'a  ' END FROM generate_series(1, 20000) g;
CREATE INDEX a352m_m ON a352m_t (m);
CREATE INDEX a352m_k ON a352m_t (k);
CREATE INDEX a352m_b ON a352m_t (b);
VACUUM (ANALYZE) a352m_t;
SELECT relpages, reltuples, relallvisible FROM pg_class WHERE relname = 'a352m_t';
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT m, count(*) FROM a352m_t GROUP BY m;
SELECT m, count(*) FROM a352m_t WHERE m BETWEEN 10 AND 13 GROUP BY m ORDER BY m;
SELECT count(*), sum(c), min(m), max(m) FROM (SELECT m, count(*) AS c FROM a352m_t GROUP BY m) s;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT DISTINCT k FROM a352m_t;
SELECT count(*), min(k), max(k) FROM (SELECT DISTINCT k FROM a352m_t) s;
EXPLAIN (COSTS OFF) SELECT m FROM a352m_t ORDER BY m DESC LIMIT 3;
SELECT m FROM a352m_t ORDER BY m DESC LIMIT 3;
SELECT count(*) FROM a352m_t WHERE m = 5;
SELECT count(*), count(DISTINCT octet_length(b)), min(octet_length(b)), max(octet_length(b)) FROM (SELECT b FROM a352m_t ORDER BY b) s;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a352m_t' ORDER BY 1;
UPDATE a352m_t SET y = y || 'x' WHERE id % 1000 = 7;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT m, count(*) FROM a352m_t GROUP BY m;
SELECT count(*), sum(c) FROM (SELECT m, count(*) AS c FROM a352m_t GROUP BY m) s;
SELECT m FROM a352m_t ORDER BY m DESC LIMIT 3;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a352m_t' ORDER BY 1;
DELETE FROM a352m_t WHERE id % 1000 = 9;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT DISTINCT m FROM a352m_t;
SELECT count(*), sum(c) FROM (SELECT m, count(*) AS c FROM a352m_t GROUP BY m) s;
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE relname = 'a352m_t' ORDER BY 1;
BEGIN;
DELETE FROM a352m_t WHERE m = 42;
SELECT count(*), sum(c) FROM (SELECT m, count(*) AS c FROM a352m_t GROUP BY m) s;
SELECT m, count(*) FROM a352m_t WHERE m BETWEEN 41 AND 43 GROUP BY m ORDER BY m;
ROLLBACK;
SELECT m, count(*) FROM a352m_t WHERE m BETWEEN 41 AND 43 GROUP BY m ORDER BY m;
CREATE TABLE a352m_n (n numeric);
INSERT INTO a352m_n VALUES (1.0), (1.00), (1.000), (2);
CREATE INDEX a352m_n_n ON a352m_n (n);
VACUUM (ANALYZE) a352m_n;
EXPLAIN (COSTS OFF) SELECT n FROM a352m_n WHERE n = 1;
SELECT n FROM a352m_n WHERE n = 1;
SELECT n, count(*), string_agg(n::text, ',') FROM a352m_n GROUP BY n ORDER BY n;
DROP TABLE a352m_t;
DROP TABLE a352m_n;
