-- A hash join's outer keys that run something (a correlated sub-select calling a function that
-- raises a NOTICE) are evaluated once for each outer row (ExecHashGetHashValue: its hash, its
-- batch; a row of a later batch is saved with its hash value, not evaluated again), and the
-- hash clauses again for each inner row of the bucket (ExecScanHashBucket's ExecQual): the
-- NOTICEs count both, in one batch and in two (work_mem 64kB), plain and under EXPLAIN ANALYZE;
-- and a left join's outer row without a match.
CREATE TABLE a360_ha (k int, x int) WITH (autovacuum_enabled = off);
CREATE TABLE a360_hb (k int, v int) WITH (autovacuum_enabled = off);
CREATE TABLE a360_hc (k int, v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_ha SELECT g, g FROM generate_series(1, 8) g;
INSERT INTO a360_ha VALUES (99, 99);
INSERT INTO a360_hb SELECT g % 8 + 1, g FROM generate_series(1, 4000) g;
INSERT INTO a360_hc SELECT g % 8 + 1, g FROM generate_series(1, 40) g;
ANALYZE a360_ha, a360_hb, a360_hc;
CREATE FUNCTION a360_hn(int) RETURNS int STABLE LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'hn(%)', $1; RETURN $1; END $$;
SET enable_nestloop = off;
SET enable_mergejoin = off;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_ha a JOIN a360_hb b ON b.k = a.k AND b.v = (SELECT min(a360_hn(c.v)) FROM a360_hc c WHERE c.k = a.k);
SELECT count(*) FROM a360_ha a JOIN a360_hb b ON b.k = a.k AND b.v = (SELECT min(a360_hn(c.v)) FROM a360_hc c WHERE c.k = a.k);
SELECT a.k, b.v FROM a360_ha a LEFT JOIN a360_hb b ON b.k = a.k AND b.v = (SELECT min(a360_hn(c.v)) FROM a360_hc c WHERE c.k = a.k) ORDER BY a.k;
SET work_mem = '64kB';
EXPLAIN (ANALYZE, BUFFERS OFF, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT count(*) FROM a360_ha a JOIN a360_hb b ON b.k = a.k AND b.v = (SELECT min(a360_hn(c.v)) FROM a360_hc c WHERE c.k = a.k);
SELECT count(*) FROM a360_ha a JOIN a360_hb b ON b.k = a.k AND b.v = (SELECT min(a360_hn(c.v)) FROM a360_hc c WHERE c.k = a.k);
SELECT a.k, b.v FROM a360_ha a LEFT JOIN a360_hb b ON b.k = a.k AND b.v = (SELECT min(a360_hn(c.v)) FROM a360_hc c WHERE c.k = a.k) ORDER BY a.k;
RESET work_mem;
RESET max_parallel_workers_per_gather;
RESET enable_mergejoin;
RESET enable_nestloop;
DROP TABLE a360_ha, a360_hb, a360_hc;
DROP FUNCTION a360_hn(int);
