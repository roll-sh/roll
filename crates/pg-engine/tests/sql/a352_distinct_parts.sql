-- A plain DISTINCT over an index-only scan in its keys' order (agent 352): an int column with NULLs,
-- read through the parts path as a grouping; and keys compared under a normalisation, which keep the
-- Unique's own path: an unbounded bpchar whose values differ only by trailing spaces, and a column under
-- a nondeterministic ICU collation. The rows shown, which spelling of a group and in which order, and
-- the plans are PostgreSQL 18.6's. (Not compared, roll's on origin before this change too: the bpchar
-- group's value, 'ab' where 18.6 shows the first row's 'ab  '; the ICU DISTINCT's EXPLAIN, a Group where
-- 18.6 shows a Unique. HANDOFF Left.)
CREATE COLLATION a352d_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE a352d_t (id int, b bpchar, c text COLLATE a352d_ci, n int);
INSERT INTO a352d_t SELECT g, CASE g % 2 WHEN 0 THEN 'ab' ELSE 'ab  ' END, CASE g % 3 WHEN 0 THEN 'abc' WHEN 1 THEN 'ABC' ELSE 'abd' END, CASE WHEN g % 50 = 0 THEN NULL ELSE g % 40 END FROM generate_series(1, 20000) g;
CREATE INDEX a352d_b ON a352d_t (b);
CREATE INDEX a352d_c ON a352d_t (c);
CREATE INDEX a352d_n ON a352d_t (n);
VACUUM (ANALYZE) a352d_t;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_hashagg = off;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT DISTINCT n FROM a352d_t;
SELECT DISTINCT n FROM a352d_t;
EXPLAIN (COSTS OFF) SELECT DISTINCT b FROM a352d_t;
SELECT count(*) FROM (SELECT DISTINCT b FROM a352d_t) s;
SELECT c FROM (SELECT DISTINCT c FROM a352d_t) s;
DROP TABLE a352d_t;
DROP COLLATION a352d_ci;
