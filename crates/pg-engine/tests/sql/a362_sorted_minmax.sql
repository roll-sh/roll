-- Groupings PostgreSQL runs sorted (enable_hashagg off) with a min / max over strings: in
-- their bytes' order (text, varchar, bytea, name), a bpchar's (equal values that differ: which
-- one a group keeps), under ICU collations, beside other aggregates, with a HAVING, an
-- ORDER BY and a LIMIT above, and within a small work_mem.
CREATE TABLE a362_sm (id int, k int, t text, v varchar(12), b bytea, c bpchar, u text COLLATE "en-x-icu", nd text, f float8);
INSERT INTO a362_sm SELECT i, i % 40, 'k' || (i * 7919 % 9973), 'v' || (i % 50), convert_to('b' || (i % 97), 'UTF8'),
  CASE (i / 40) % 3 WHEN 0 THEN 'ab  ' WHEN 1 THEN 'ab' ELSE 'zz' END,
  (ARRAY['apple', 'Banana', 'cherry', 'Zed', 'a', 'B'])[1 + (i / 40) % 6],
  (ARRAY['abc', 'ABC', 'Abc', 'abd'])[1 + (i / 40) % 4], CASE WHEN i % 500 = 0 THEN float8 '-0' WHEN i % 499 = 0 THEN 0 ELSE i END
  FROM generate_series(1, 4000) i;
ANALYZE a362_sm;
SET enable_hashagg = off;
SELECT k, min(t), max(t) FROM a362_sm GROUP BY k;
SELECT k, max(v), min(v), min(b), max(b), count(*) FROM a362_sm GROUP BY k;
SELECT k, min(t), sum(id), avg(id), count(t) FROM a362_sm WHERE id % 7 <> 0 GROUP BY k;
SELECT k % 5, k, min(t), max(v) FROM a362_sm GROUP BY 1, 2 ORDER BY 2 DESC, 1 LIMIT 9;
SELECT k, min(t) FROM a362_sm GROUP BY k HAVING max(t) > 'k998' ORDER BY k;
SELECT v, min(t), max(t), count(*) FROM a362_sm GROUP BY v ORDER BY v LIMIT 12;
SELECT k, min(t::name), max(t::name) FROM a362_sm WHERE k < 6 GROUP BY k;
-- (a bpchar: which of 'ab' and 'ab  ' the group keeps)
SELECT k, min(c), octet_length(min(c)), max(c), octet_length(max(c)) FROM a362_sm GROUP BY k;
SELECT k, min(t), min(c), octet_length(min(c)) FROM a362_sm WHERE k < 12 GROUP BY k;
-- (collations that don't sort by bytes)
SELECT k, min(u), max(u) FROM a362_sm WHERE k < 12 GROUP BY k;
SELECT k, min(t COLLATE "en-x-icu"), max(t COLLATE "C") FROM a362_sm WHERE k < 12 GROUP BY k;
SELECT k, min(u COLLATE "C"), max(u COLLATE "C") FROM a362_sm WHERE k < 12 GROUP BY k;
SELECT k, min(u), max(u COLLATE "C"), min(t COLLATE "C") FROM a362_sm WHERE k < 12 GROUP BY k;
SELECT k, min(u COLLATE "C"), max(u COLLATE "C"), count(*) FROM a362_sm GROUP BY k;
CREATE COLLATION a362_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
SELECT k, min(nd COLLATE a362_ci), max(nd COLLATE a362_ci) FROM a362_sm WHERE k < 12 GROUP BY k;
-- (an aggregate that sees the rows' order beside it)
SELECT k, min(t), sum(f), max(f) FROM a362_sm WHERE k < 12 GROUP BY k;
SELECT k, min(t), array_agg(id) FROM a362_sm WHERE id <= 200 AND k < 4 GROUP BY k;
SELECT k, min(t), string_agg(v, ',' ORDER BY id DESC) FROM a362_sm WHERE id <= 200 AND k < 4 GROUP BY k;
SELECT k, count(DISTINCT v), min(t) FROM a362_sm WHERE k < 12 GROUP BY k;
-- (a small work_mem: the Sort goes to disk in PostgreSQL)
SET work_mem = '64kB';
SELECT k, min(t), max(t), min(v) FROM a362_sm GROUP BY k;
RESET work_mem;
SET max_parallel_workers_per_gather = 0;
SELECT k, min(t), max(v), min(b) FROM a362_sm GROUP BY k;
RESET max_parallel_workers_per_gather;
EXPLAIN (COSTS OFF) SELECT k, min(t), max(t) FROM a362_sm GROUP BY k;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, min(t), max(t) FROM a362_sm GROUP BY k;
RESET enable_hashagg;
SELECT k, min(t), max(t) FROM a362_sm GROUP BY k ORDER BY k LIMIT 5;
DROP TABLE a362_sm;
DROP COLLATION a362_ci;
