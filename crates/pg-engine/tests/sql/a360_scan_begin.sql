-- A scan begins at its first fetch, not when its node is made (heap_beginscan / _bt_first):
-- one never fetched is neither counted in pg_stat_user_tables nor locked. A hash join's outer
-- side over an empty inner side (inner, semi, right), a nested loop's inner side under an empty
-- outer side, the side a merge join leaves unread; a rescan counted at each of its fetches; an
-- EXPLAIN without ANALYZE counting nothing; and a count(*) and a point read counting as before.
CREATE TABLE a360_sb_a (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_sb_a SELECT i, i % 500, i % 23 FROM generate_series(1, 20000) i;
CREATE TABLE a360_sb_b (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
INSERT INTO a360_sb_b SELECT i * 37, i FROM generate_series(1, 40) i;
CREATE TABLE a360_sb_e (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
VACUUM ANALYZE a360_sb_a;
VACUUM ANALYZE a360_sb_b;
VACUUM ANALYZE a360_sb_e;
SET max_parallel_workers_per_gather = 0;
CREATE TEMP TABLE a360_sb_s (relname name, seq bigint, idx bigint);
-- a hash join over an empty inner side: an inner, a semi and a right join never read their outer side
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_sb_a a JOIN a360_sb_e e ON e.k = a.k;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_sb_s;
INSERT INTO a360_sb_s SELECT relname, seq_scan, coalesce(idx_scan, 0) FROM pg_stat_user_tables WHERE relname LIKE 'a360_sb_%';
SELECT count(*) FROM a360_sb_a a JOIN a360_sb_e e ON e.k = a.k;
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.seq AS seq_scans, coalesce(t.idx_scan, 0) - s.idx AS idx_scans
FROM pg_stat_user_tables t JOIN a360_sb_s s USING (relname) ORDER BY t.relname;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_sb_s;
INSERT INTO a360_sb_s SELECT relname, seq_scan, coalesce(idx_scan, 0) FROM pg_stat_user_tables WHERE relname LIKE 'a360_sb_%';
SELECT count(*) FROM a360_sb_a a WHERE EXISTS (SELECT 1 FROM a360_sb_e e WHERE e.k = a.k);
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.seq AS seq_scans, coalesce(t.idx_scan, 0) - s.idx AS idx_scans
FROM pg_stat_user_tables t JOIN a360_sb_s s USING (relname) ORDER BY t.relname;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_sb_s;
INSERT INTO a360_sb_s SELECT relname, seq_scan, coalesce(idx_scan, 0) FROM pg_stat_user_tables WHERE relname LIKE 'a360_sb_%';
SELECT count(*) FROM a360_sb_e e LEFT JOIN a360_sb_a a ON a.k = e.k;
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.seq AS seq_scans, coalesce(t.idx_scan, 0) - s.idx AS idx_scans
FROM pg_stat_user_tables t JOIN a360_sb_s s USING (relname) ORDER BY t.relname;
-- a left join reads it all
SELECT pg_stat_force_next_flush();
DELETE FROM a360_sb_s;
INSERT INTO a360_sb_s SELECT relname, seq_scan, coalesce(idx_scan, 0) FROM pg_stat_user_tables WHERE relname LIKE 'a360_sb_%';
SELECT count(*) FROM a360_sb_a a LEFT JOIN a360_sb_e e ON e.k = a.k;
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.seq AS seq_scans, coalesce(t.idx_scan, 0) - s.idx AS idx_scans
FROM pg_stat_user_tables t JOIN a360_sb_s s USING (relname) ORDER BY t.relname;

-- a nested loop under an empty outer side never scans its inner side
SET enable_hashjoin = off;
SET enable_mergejoin = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_sb_e e JOIN a360_sb_a a ON a.id = e.k;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_sb_s;
INSERT INTO a360_sb_s SELECT relname, seq_scan, coalesce(idx_scan, 0) FROM pg_stat_user_tables WHERE relname LIKE 'a360_sb_%';
SELECT count(*) FROM a360_sb_e e JOIN a360_sb_a a ON a.id = e.k;
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.seq AS seq_scans, coalesce(t.idx_scan, 0) - s.idx AS idx_scans
FROM pg_stat_user_tables t JOIN a360_sb_s s USING (relname) ORDER BY t.relname;
RESET enable_mergejoin;
RESET enable_hashjoin;

-- a merge join with an empty side
SET enable_hashjoin = off;
SET enable_nestloop = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_sb_e e JOIN a360_sb_a a ON a.id = e.id;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_sb_s;
INSERT INTO a360_sb_s SELECT relname, seq_scan, coalesce(idx_scan, 0) FROM pg_stat_user_tables WHERE relname LIKE 'a360_sb_%';
SELECT count(*) FROM a360_sb_e e JOIN a360_sb_a a ON a.id = e.id;
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.seq AS seq_scans, coalesce(t.idx_scan, 0) - s.idx AS idx_scans
FROM pg_stat_user_tables t JOIN a360_sb_s s USING (relname) ORDER BY t.relname;
RESET enable_nestloop;
RESET enable_hashjoin;

-- a correlated sub-select's index scan, rescanned for each outer row: counted at each fetch
EXPLAIN (COSTS OFF) SELECT b.id, (SELECT a.v FROM a360_sb_a a WHERE a.id = b.id) FROM a360_sb_b b;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_sb_s;
INSERT INTO a360_sb_s SELECT relname, seq_scan, coalesce(idx_scan, 0) FROM pg_stat_user_tables WHERE relname LIKE 'a360_sb_%';
SELECT sum((SELECT a.v FROM a360_sb_a a WHERE a.id = b.id)) FROM a360_sb_b b;
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.seq AS seq_scans, coalesce(t.idx_scan, 0) - s.idx AS idx_scans
FROM pg_stat_user_tables t JOIN a360_sb_s s USING (relname) ORDER BY t.relname;

-- an EXPLAIN without ANALYZE counts nothing; a point read and a count(*) count as ever
SELECT pg_stat_force_next_flush();
DELETE FROM a360_sb_s;
INSERT INTO a360_sb_s SELECT relname, seq_scan, coalesce(idx_scan, 0) FROM pg_stat_user_tables WHERE relname LIKE 'a360_sb_%';
EXPLAIN (COSTS OFF) SELECT v FROM a360_sb_a WHERE id = 10000;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_sb_a;
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.seq AS seq_scans, coalesce(t.idx_scan, 0) - s.idx AS idx_scans
FROM pg_stat_user_tables t JOIN a360_sb_s s USING (relname) ORDER BY t.relname;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_sb_s;
INSERT INTO a360_sb_s SELECT relname, seq_scan, coalesce(idx_scan, 0) FROM pg_stat_user_tables WHERE relname LIKE 'a360_sb_%';
SELECT v FROM a360_sb_a WHERE id = 10000;
SELECT count(*) FROM a360_sb_a;
SELECT pg_stat_force_next_flush();
SELECT t.relname, t.seq_scan - s.seq AS seq_scans, coalesce(t.idx_scan, 0) - s.idx AS idx_scans
FROM pg_stat_user_tables t JOIN a360_sb_s s USING (relname) ORDER BY t.relname;

RESET max_parallel_workers_per_gather;
DROP TABLE a360_sb_a, a360_sb_b, a360_sb_e;
