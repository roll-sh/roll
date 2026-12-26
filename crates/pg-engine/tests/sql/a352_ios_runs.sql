-- golden: raw-order
-- Groups and counts over an index read index-only: a run of one key's entries after its first is taken again
-- undecoded (exec::partial::Partials::repeat_last), as it groups: NULL keys, count of the key, numeric 1.0 / 1.00,
-- strings equal under a deterministic ICU collation's sort keys but not byte for byte, a nondeterministic
-- collation's index and a GROUP BY under another collation, a sum (not taken again), a filter, a second column,
-- and a run of one key longer than a part.
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
-- (Scans of these small indexes read through the aggregating scan, as a big one's are: not "too little" to.)
SET min_parallel_index_scan_size = 0;
CREATE COLLATION a352i_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE a352i_t (id int, m int, n numeric, d text COLLATE "en-x-icu", e text COLLATE a352i_ci, c text COLLATE "C");
INSERT INTO a352i_t SELECT g, CASE WHEN g % 50 = 0 THEN NULL ELSE g % 7 END,
  CASE g % 3 WHEN 0 THEN 1.0 WHEN 1 THEN 1.00 ELSE 2.5 END,
  CASE g % 4 WHEN 0 THEN U&'\00E9' WHEN 1 THEN U&'e\0301' WHEN 2 THEN 'b' ELSE NULL END,
  CASE g % 3 WHEN 0 THEN 'a' WHEN 1 THEN 'A' ELSE 'b' END,
  CASE g % 3 WHEN 0 THEN 'a' WHEN 1 THEN 'A' ELSE 'b' END
  FROM generate_series(1, 3000) g;
CREATE INDEX a352i_m ON a352i_t (m);
CREATE INDEX a352i_n ON a352i_t (n);
CREATE INDEX a352i_d ON a352i_t (d);
CREATE INDEX a352i_e ON a352i_t (e);
CREATE INDEX a352i_c ON a352i_t (c);
CREATE INDEX a352i_mc ON a352i_t (m, c);
VACUUM (ANALYZE) a352i_t;
EXPLAIN (COSTS OFF) SELECT m, count(*) FROM a352i_t GROUP BY m;
SELECT m, count(*), count(m) FROM a352i_t GROUP BY m ORDER BY m;
SELECT n, count(*) FROM a352i_t GROUP BY n ORDER BY n;
EXPLAIN (COSTS OFF) SELECT d, count(*) FROM a352i_t GROUP BY d;
SELECT d, octet_length(d), count(*) FROM a352i_t GROUP BY d ORDER BY d, octet_length(d);
EXPLAIN (COSTS OFF) SELECT e, count(*) FROM a352i_t GROUP BY e;
SELECT lower(e), count(*) FROM a352i_t GROUP BY e ORDER BY 1;
SELECT e COLLATE "C" AS e, count(*) FROM a352i_t GROUP BY e COLLATE "C" ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT c COLLATE "en-x-icu" AS c, count(*) FROM a352i_t GROUP BY c COLLATE "en-x-icu";
SELECT c COLLATE "en-x-icu" AS c, count(*) FROM a352i_t GROUP BY c COLLATE "en-x-icu" ORDER BY 1;
SELECT m, sum(m), count(*) FROM a352i_t GROUP BY m ORDER BY m;
SELECT m, count(*) FROM a352i_t WHERE m > 2 GROUP BY m ORDER BY m;
EXPLAIN (COSTS OFF) SELECT c, count(*) FROM a352i_t GROUP BY m, c;
SELECT c, m, count(*) FROM a352i_t GROUP BY m, c ORDER BY m, c;
SELECT m, count(*) FROM a352i_t GROUP BY c, m ORDER BY m, count(*);
-- A HashAggregate over the index: its groups in the hash table's order (the parts' order model, `Part::seq`).
SET enable_sort = off;
EXPLAIN (COSTS OFF) SELECT m, count(*) FROM a352i_t GROUP BY m;
SELECT m, count(*) FROM a352i_t GROUP BY m;
SELECT c, m, count(*) FROM a352i_t GROUP BY c, m;
-- 57 groups, estimated 57: the modelled table of 64 slots reaches its grow threshold (57) at the last group's
-- first row, and grows at its second, a row of an existing group (simplehash's insert): the order of the groups out
-- shows the table that grew.
CREATE TABLE a352i_g (id int, m int);
INSERT INTO a352i_g SELECT g, g % 57 FROM generate_series(1, 5700) g;
CREATE INDEX a352i_gm ON a352i_g (m);
VACUUM (ANALYZE) a352i_g;
EXPLAIN (COSTS OFF) SELECT m, count(*) FROM a352i_g GROUP BY m;
SELECT m, count(*) FROM a352i_g GROUP BY m;
RESET enable_sort;
-- One key's run longer than a part (65,536 rows), in parallel too.
CREATE TABLE a352i_l (id int, k int);
INSERT INTO a352i_l SELECT g, CASE WHEN g <= 70000 THEN 1 ELSE 2 + g % 3 END FROM generate_series(1, 80000) g;
CREATE INDEX a352i_lk ON a352i_l (k);
VACUUM (ANALYZE) a352i_l;
SELECT k, count(*) FROM a352i_l GROUP BY k ORDER BY k;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
EXPLAIN (COSTS OFF) SELECT k, count(*) FROM a352i_l GROUP BY k ORDER BY k;
SELECT k, count(*) FROM a352i_l GROUP BY k ORDER BY k;
EXPLAIN (COSTS OFF) SELECT m, count(*), count(m) FROM a352i_t GROUP BY m ORDER BY m;
SELECT m, count(*), count(m) FROM a352i_t GROUP BY m ORDER BY m;
RESET ALL;
DROP TABLE a352i_t, a352i_l, a352i_g;
DROP COLLATION a352i_ci;
