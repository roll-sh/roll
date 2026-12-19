-- Ranges of bpchar keys through their indexes (agent 352, after index key format 4): char(n) and an unbounded bpchar,
-- under the default collation and under ICU, values with a byte below the space and spellings that differ only in
-- trailing spaces, a reversed range and an empty one, bounds of another type (text, varchar: the column cast, no
-- range), and the entries a 10-row range reads. Rows and plans are PostgreSQL 18.6's.
CREATE TABLE a352r_t (id int, c char(6), b bpchar, i bpchar COLLATE "en-x-icu");
INSERT INTO a352r_t VALUES (1, 'ab', 'ab', 'ab'), (2, 'ab  ', 'ab  ', 'ab  '), (3, E'ab\x01', E'ab\x01', E'ab\x01'),
  (4, 'ab!', 'ab!', 'ab!'), (5, 'a', 'a', 'a'), (6, 'b', 'b ', 'B'), (7, '', '', ''), (8, 'abc', 'abc   ', 'ABC'),
  (9, 'aa', 'aa', 'Ab');
INSERT INTO a352r_t SELECT 100 + g, 'k' || g, 'k' || g || repeat(' ', g % 3), 'k' || g FROM generate_series(1, 3000) g;
CREATE INDEX a352r_c ON a352r_t (c);
CREATE INDEX a352r_b ON a352r_t (b);
CREATE INDEX a352r_i ON a352r_t (i);
VACUUM (ANALYZE) a352r_t;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT id FROM a352r_t WHERE c BETWEEN 'ab' AND 'ab!';
SELECT id FROM a352r_t WHERE c BETWEEN 'ab' AND 'ab!' ORDER BY id;
EXPLAIN (COSTS OFF) SELECT id FROM a352r_t WHERE b >= 'ab' AND b < 'ab!';
SELECT id FROM a352r_t WHERE b >= 'ab' AND b < 'ab!' ORDER BY id;
SELECT id FROM a352r_t WHERE b > 'ab' AND b <= 'abc' ORDER BY id;
SELECT id FROM a352r_t WHERE b > 'ab  ' AND b < 'b' ORDER BY id;
SELECT id FROM a352r_t WHERE c >= 'a' AND c < 'ab' ORDER BY id;
SELECT id FROM a352r_t WHERE c <= 'aa ' ORDER BY id;
SELECT id FROM a352r_t WHERE b BETWEEN 'k10' AND 'k12' ORDER BY id;
-- (A reversed range, an empty one.)
SELECT id FROM a352r_t WHERE c BETWEEN 'b' AND 'a' ORDER BY id;
SELECT count(*) FROM a352r_t WHERE b > 'zzz';
-- (Under ICU.)
EXPLAIN (COSTS OFF) SELECT id FROM a352r_t WHERE i BETWEEN 'ab' AND 'abd';
SELECT id FROM a352r_t WHERE i BETWEEN 'ab' AND 'abd' ORDER BY id;
SELECT id FROM a352r_t WHERE i > 'A' AND i < 'b' ORDER BY id;
-- (Bounds of another type: the column is cast, the comparison is text's.)
EXPLAIN (COSTS OFF) SELECT id FROM a352r_t WHERE c >= 'ab'::text AND c < 'ab!'::text;
SELECT id FROM a352r_t WHERE c >= 'ab'::text AND c < 'ab!'::text ORDER BY id;
SELECT id FROM a352r_t WHERE c BETWEEN 'ab'::varchar AND 'ab!'::varchar ORDER BY id;
SELECT id FROM a352r_t WHERE b >= 'ab  '::text AND b <= 'ab  '::text ORDER BY id;
-- (A 10-row range of a char(12) primary key reads its 10 entries.)
CREATE TABLE a352r_k (k char(12) PRIMARY KEY, v int);
INSERT INTO a352r_k SELECT 'c' || lpad(g::text, 8, '0'), g FROM generate_series(1, 5000) g;
VACUUM (ANALYZE) a352r_k;
SELECT pg_stat_force_next_flush();
SELECT idx_tup_read AS before FROM pg_stat_user_indexes WHERE indexrelname = 'a352r_k_pkey';
SELECT sum(v) FROM a352r_k WHERE k BETWEEN 'c00002000'::char(12) AND 'c00002009'::char(12);
SELECT pg_stat_force_next_flush();
SELECT idx_tup_read AS after FROM pg_stat_user_indexes WHERE indexrelname = 'a352r_k_pkey';
-- (The entries each range below reads: idx_tup_read of its index after it.)
-- An unbounded bpchar's range read index-only: the stored spellings come from the rows.
EXPLAIN (COSTS OFF) SELECT b, octet_length(b) FROM a352r_t WHERE b BETWEEN 'ab' AND 'ab!';
SELECT b, octet_length(b) FROM a352r_t WHERE b BETWEEN 'ab' AND 'ab!' ORDER BY octet_length(b), b;
-- A bpchar_pattern_ops index: the ordinary operators aren't its family's, so no range of it (a filter).
CREATE TABLE a352r_p (id int, b bpchar);
INSERT INTO a352r_p SELECT g, 'p' || g FROM generate_series(1, 2000) g;
CREATE INDEX a352r_p_b ON a352r_p (b bpchar_pattern_ops);
VACUUM (ANALYZE) a352r_p;
EXPLAIN (COSTS OFF) SELECT id FROM a352r_p WHERE b BETWEEN 'p10' AND 'p11';
SELECT count(*) FROM a352r_p WHERE b BETWEEN 'p10' AND 'p11';
SELECT pg_stat_force_next_flush();
SELECT idx_scan, idx_tup_read FROM pg_stat_user_indexes WHERE indexrelname = 'a352r_p_b';
-- Two columns, = on the first and a range on the bpchar second; a DESC bpchar key with NULLs.
CREATE TABLE a352r_m (a int, b bpchar, d bpchar);
INSERT INTO a352r_m SELECT g % 10, 'm' || (g / 10) || repeat(' ', g % 2), CASE WHEN g % 7 = 0 THEN NULL ELSE 'd' || g END FROM generate_series(1, 3000) g;
CREATE INDEX a352r_m_ab ON a352r_m (a, b);
CREATE INDEX a352r_m_d ON a352r_m (d DESC NULLS LAST);
VACUUM (ANALYZE) a352r_m;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a352r_m WHERE a = 3 AND b BETWEEN 'm10' AND 'm20';
SELECT count(*) FROM a352r_m WHERE a = 3 AND b BETWEEN 'm10' AND 'm20';
EXPLAIN (COSTS OFF) SELECT d FROM a352r_m WHERE d > 'd2990' ORDER BY d DESC;
SELECT d FROM a352r_m WHERE d > 'd2990' ORDER BY d DESC;
SELECT count(*) FROM a352r_m WHERE d < 'd11';
SELECT pg_stat_force_next_flush();
SELECT indexrelname, idx_tup_read FROM pg_stat_user_indexes WHERE relname = 'a352r_m' ORDER BY indexrelname;
-- A range under another collation than its keys': not a range of the index (bytes-keyed under ICU, ICU-keyed under C).
EXPLAIN (COSTS OFF) SELECT count(*) FROM a352r_t WHERE b COLLATE "en-x-icu" BETWEEN 'ab' AND 'ab!';
SELECT count(*) FROM a352r_t WHERE b COLLATE "en-x-icu" BETWEEN 'ab' AND 'ab!';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a352r_t WHERE i COLLATE "C" BETWEEN 'ab' AND 'abd';
SELECT count(*) FROM a352r_t WHERE i COLLATE "C" BETWEEN 'ab' AND 'abd';
SELECT pg_stat_force_next_flush();
-- (Each refusal reads its whole index, as 18.6 does with seqscan off; the ranges above read only theirs. The counts
-- of a range's own reads differ from 18.6's by one or two a scan on these keys: HANDOFF Left.)
SELECT indexrelname, idx_tup_read > 3000 AS read_whole FROM pg_stat_user_indexes WHERE relname = 'a352r_t' ORDER BY indexrelname;
-- An expression key of bpchar type, and a hash index on a bpchar column, under a range.
CREATE TABLE a352r_e (id int, t text);
INSERT INTO a352r_e SELECT g, 'e' || g || repeat(' ', g % 3) FROM generate_series(1, 2000) g;
CREATE INDEX a352r_e_x ON a352r_e ((t::char(8)));
CREATE INDEX a352r_e_h ON a352r_e USING hash ((t::bpchar));
VACUUM (ANALYZE) a352r_e;
EXPLAIN (COSTS OFF) SELECT id FROM a352r_e WHERE t::char(8) BETWEEN 'e10' AND 'e11';
SELECT id FROM a352r_e WHERE t::char(8) BETWEEN 'e10' AND 'e11' ORDER BY id;
EXPLAIN (COSTS OFF) SELECT id FROM a352r_e WHERE t::bpchar BETWEEN 'e10' AND 'e11';
SELECT count(*) FROM a352r_e WHERE t::bpchar BETWEEN 'e10' AND 'e11';
-- A range's counts with the planner's end reads: both bounds below the histogram's second entry, so each clause reads
-- the column's least end (get_actual_variable_range, once a clause), then the scan reads its entries.
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a352r_s AS SELECT indexrelname, idx_scan, idx_tup_read FROM pg_stat_user_indexes WHERE relname = 'a352r_t';
SELECT id FROM a352r_t WHERE c BETWEEN 'ab' AND 'ab!' ORDER BY id;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.idx_scan AS scans, i.idx_tup_read - s.idx_tup_read AS reads FROM pg_stat_user_indexes i JOIN a352r_s s USING (indexrelname) ORDER BY 1;
-- And an expression index's: its end read from the index whose first key is the expression (match_index_to_operand),
-- once, the upper bound inside the histogram.
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a352r_s2 AS SELECT indexrelname, idx_scan, idx_tup_read FROM pg_stat_user_indexes WHERE relname = 'a352r_e';
SELECT id FROM a352r_e WHERE t::char(8) BETWEEN 'e10' AND 'e11' ORDER BY id;
SELECT pg_stat_force_next_flush();
SELECT i.indexrelname, i.idx_scan - s.idx_scan AS scans, i.idx_tup_read - s.idx_tup_read AS reads FROM pg_stat_user_indexes i JOIN a352r_s2 s USING (indexrelname) ORDER BY 1;
RESET enable_seqscan;
RESET enable_bitmapscan;
RESET max_parallel_workers_per_gather;
DROP TABLE a352r_t, a352r_k, a352r_p, a352r_m, a352r_e;
