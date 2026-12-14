-- (The indexes are made before the rows, and each scan is run once first: roll's GiST models and
-- search structures are kept by inserts, and one made by a statement is newer than its snapshot.)
-- A GiST or SP-GiST index scan begins at its first fetch (IndexNext's index_beginscan, then
-- gistgettuple's first call or spgrescan count it): one never fetched (a hash join's outer side
-- over an empty inner side) counts nothing in pg_stat_user_indexes, a GiST box scan, a point_ops
-- scan, an SP-GiST scan and a KNN scan alike; a KNN scan rescanned under a nested loop counts at
-- each fetch; fetched, each counts once.
CREATE TABLE a360_gb_a (id int PRIMARY KEY, k int, b box, p point, q point, t text) WITH (autovacuum_enabled = off);
CREATE INDEX a360_gb_a_b ON a360_gb_a USING gist (b);
CREATE INDEX a360_gb_a_p ON a360_gb_a USING gist (p);
CREATE INDEX a360_gb_a_q ON a360_gb_a USING spgist (q);
CREATE INDEX a360_gb_a_t ON a360_gb_a USING spgist (t);
INSERT INTO a360_gb_a SELECT i, i % 500, box(point(i % 100, i / 200), point(i % 100 + 1, i / 200 + 1)),
  point(i % 100, i / 200), point(i / 200, i % 100), 'w' || (i % 300) FROM generate_series(1, 20000) i;
CREATE TABLE a360_gb_b (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
INSERT INTO a360_gb_b SELECT i, i FROM generate_series(1, 40) i;
CREATE TABLE a360_gb_e (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = off);
VACUUM ANALYZE a360_gb_a;
VACUUM ANALYZE a360_gb_b;
VACUUM ANALYZE a360_gb_e;
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;
CREATE TEMP TABLE a360_gb_s (name text, n bigint);

-- fetched first (each scan's structure made and current for the statements after): counted once each
SELECT pg_stat_force_next_flush();
DELETE FROM a360_gb_s;
INSERT INTO a360_gb_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname LIKE 'a360_gb_%';
SELECT count(*), sum(id) FROM a360_gb_a WHERE b && box '((10,10),(20,20))';
SELECT count(*), sum(id) FROM a360_gb_a WHERE p <@ box '((10,10),(20,20))';
SELECT count(*), sum(id) FROM a360_gb_a WHERE q <@ box '((10,10),(20,20))';
SELECT count(*), sum(id) FROM a360_gb_a WHERE t = 'w7';
SELECT id, p FROM a360_gb_a ORDER BY p <-> point '(3,3)', id LIMIT 5;
SELECT id FROM a360_gb_a ORDER BY b <-> point '(3,3)', id LIMIT 5;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_gb_s s ON s.name = i.indexrelname ORDER BY 1;

-- never fetched: the outer side of a hash join over an empty inner side
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_gb_a a JOIN a360_gb_e e ON e.k = a.k WHERE a.b && box '((10,10),(20,20))';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_gb_a a JOIN a360_gb_e e ON e.k = a.k WHERE a.p <@ box '((10,10),(20,20))';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_gb_a a JOIN a360_gb_e e ON e.k = a.k WHERE a.q <@ box '((10,10),(20,20))';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_gb_a a JOIN a360_gb_e e ON e.k = a.k WHERE a.t = 'w7';
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT id, k FROM a360_gb_a ORDER BY p <-> point '(3,3)' LIMIT 10) x JOIN a360_gb_e e ON e.k = x.k;
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT id, k FROM a360_gb_a ORDER BY b <-> point '(3,3)' LIMIT 10) x JOIN a360_gb_e e ON e.k = x.k;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_gb_s;
INSERT INTO a360_gb_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname LIKE 'a360_gb_%';
SELECT count(*) FROM a360_gb_a a JOIN a360_gb_e e ON e.k = a.k WHERE a.b && box '((10,10),(20,20))';
SELECT count(*) FROM a360_gb_a a JOIN a360_gb_e e ON e.k = a.k WHERE a.p <@ box '((10,10),(20,20))';
SELECT count(*) FROM a360_gb_a a JOIN a360_gb_e e ON e.k = a.k WHERE a.q <@ box '((10,10),(20,20))';
SELECT count(*) FROM a360_gb_a a JOIN a360_gb_e e ON e.k = a.k WHERE a.t = 'w7';
SELECT count(*) FROM (SELECT id, k FROM a360_gb_a ORDER BY p <-> point '(3,3)' LIMIT 10) x JOIN a360_gb_e e ON e.k = x.k;
SELECT count(*) FROM (SELECT id, k FROM a360_gb_a ORDER BY b <-> point '(3,3)' LIMIT 10) x JOIN a360_gb_e e ON e.k = x.k;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_gb_s s ON s.name = i.indexrelname ORDER BY 1;

-- a KNN scan rescanned under a nested loop of 40 outer rows: counted at each fetch
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_gb_b b CROSS JOIN LATERAL (SELECT id FROM a360_gb_a a ORDER BY a.p <-> point(b.k, b.k) LIMIT 1) x;
SELECT pg_stat_force_next_flush();
DELETE FROM a360_gb_s;
INSERT INTO a360_gb_s SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname LIKE 'a360_gb_%';
SELECT count(*), sum(x.id) FROM a360_gb_b b CROSS JOIN LATERAL (SELECT id FROM a360_gb_a a ORDER BY a.p <-> point(b.k, b.k) LIMIT 1) x;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.n AS scans FROM pg_stat_user_indexes i JOIN a360_gb_s s ON s.name = i.indexrelname ORDER BY 1;

RESET enable_seqscan;
RESET enable_bitmapscan;
RESET enable_indexonlyscan;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_gb_a, a360_gb_b, a360_gb_e;
