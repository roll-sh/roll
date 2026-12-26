-- bpchar index keys compare as bpcharcmp does, trailing spaces not counted (agent 352, index key format 4):
-- a unique index on an unbounded bpchar refuses 'ab  ' beside 'ab', ON CONFLICT sees them as one key, an
-- equality lookup through the index finds every spelling, a multi-column unique index with bpchar second,
-- char(n), bpchar_pattern_ops, and an index-only scan's values (char(n) padded, an unbounded bpchar with its
-- own spaces). Rows, errors and plans are PostgreSQL 18.6's; the order of rows equal under bpcharcmp is
-- left to an ORDER BY of another column.
CREATE TABLE a352k_u (id int, b bpchar);
CREATE UNIQUE INDEX a352k_u_b ON a352k_u (b);
INSERT INTO a352k_u VALUES (1, 'ab');
INSERT INTO a352k_u VALUES (2, 'ab  ');
INSERT INTO a352k_u VALUES (3, 'ab') ON CONFLICT DO NOTHING;
INSERT INTO a352k_u VALUES (4, 'ab   ') ON CONFLICT (b) DO UPDATE SET id = a352k_u.id + 10;
SELECT id, b, octet_length(b) FROM a352k_u ORDER BY id;
INSERT INTO a352k_u VALUES (5, 'cd '), (6, 'c'), (7, 'cd!');
CREATE TABLE a352k_m (a int, b bpchar, c int);
CREATE UNIQUE INDEX a352k_m_ab ON a352k_m (a, b);
INSERT INTO a352k_m VALUES (1, 'x', 1), (1, 'y', 2), (2, 'x', 3);
INSERT INTO a352k_m VALUES (1, 'x  ', 4);
INSERT INTO a352k_m VALUES (2, 'y ', 5);
CREATE TABLE a352k_c (id int, c char(4));
CREATE UNIQUE INDEX a352k_c_c ON a352k_c (c);
INSERT INTO a352k_c VALUES (1, 'ab'), (2, 'abc'), (3, 'b');
INSERT INTO a352k_c VALUES (4, 'ab  ');
CREATE TABLE a352k_p (id int, b bpchar);
CREATE UNIQUE INDEX a352k_p_b ON a352k_p (b bpchar_pattern_ops);
INSERT INTO a352k_p VALUES (1, 'ab');
INSERT INTO a352k_p VALUES (2, 'ab ');
CREATE TABLE a352k_t (id int, b bpchar, c char(5));
INSERT INTO a352k_t SELECT g, CASE g % 3 WHEN 0 THEN 'ab' WHEN 1 THEN 'ab  ' ELSE 'b ' END, CASE g % 2 WHEN 0 THEN 'x' ELSE 'yz' END FROM generate_series(1, 3000) g;
CREATE INDEX a352k_t_b ON a352k_t (b);
CREATE INDEX a352k_t_c ON a352k_t (c);
VACUUM (ANALYZE) a352k_t;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT id FROM a352k_t WHERE b = 'ab';
SELECT count(*), min(id), max(id) FROM a352k_t WHERE b = 'ab';
SELECT count(*) FROM a352k_t WHERE b = 'ab ';
SELECT b, count(*) FROM a352k_t GROUP BY b ORDER BY b;
SELECT count(*) FROM (SELECT DISTINCT b FROM a352k_t) s;
EXPLAIN (COSTS OFF) SELECT c FROM a352k_t WHERE c = 'yz' LIMIT 1;
SELECT c, octet_length(c) FROM a352k_t WHERE c = 'yz' LIMIT 1;
SELECT count(*) FROM a352k_t WHERE c = 'yz   ';
SELECT id FROM a352k_u WHERE b = 'cd' ORDER BY id;
SELECT c FROM a352k_m WHERE a = 1 AND b = 'x ' ORDER BY c;
SELECT id FROM a352k_c WHERE c = 'ab' ORDER BY id;
-- A char(n)[] key: its elements keyed without trailing spaces, its index-only scan's value as stored.
CREATE TABLE a352k_a (id int, a char(4)[]);
INSERT INTO a352k_a VALUES (1, ARRAY['ab', 'cd']), (2, ARRAY['ab']), (3, ARRAY['ab  ']);
CREATE INDEX a352k_a_a ON a352k_a (a);
VACUUM (ANALYZE) a352k_a;
SELECT a FROM a352k_a WHERE a = ARRAY['ab']::char(4)[] ORDER BY id;
SELECT id FROM a352k_a WHERE a = ARRAY['ab ', 'cd']::char(4)[];
-- Over an index on a row-id table (agent 351's a351_bpchar_ties block): the row each group keeps and
-- the order of equal keys are the heap's.
CREATE TABLE a352k_r (id int, b bpchar, c char(4));
INSERT INTO a352k_r VALUES (1, 'ab  ', 'ab'), (2, 'ab', E'ab\x01'), (3, 'ab ', 'ab'), (4, 'cd', 'a'), (5, 'cd  ', NULL),
  (6, 'aa', 'ab '), (7, 'ab', 'a  ');
INSERT INTO a352k_r SELECT 7 + g, CASE g % 3 WHEN 0 THEN 'x' WHEN 1 THEN 'x ' ELSE 'x   ' END, 'x' FROM generate_series(1, 40) g;
ANALYZE a352k_r;
CREATE INDEX a352k_r_b ON a352k_r (b);
EXPLAIN (COSTS OFF) SELECT DISTINCT b FROM a352k_r;
SELECT b, octet_length(b) FROM (SELECT DISTINCT b FROM a352k_r) s ORDER BY 1;
SELECT id, octet_length(b) FROM a352k_r WHERE b = 'ab' ORDER BY b, id;
SELECT b, octet_length(b), count(*) FROM a352k_r GROUP BY b ORDER BY 1;
-- A bpchar_pattern_ops index on a column under a collation that isn't C: = and LIKE are served by it.
CREATE TABLE a352k_q (id int, b bpchar COLLATE "en-x-icu");
INSERT INTO a352k_q SELECT g, 'k' || (g % 50) FROM generate_series(1, 2000) g;
CREATE INDEX a352k_q_b ON a352k_q (b bpchar_pattern_ops);
VACUUM (ANALYZE) a352k_q;
EXPLAIN (COSTS OFF) SELECT id FROM a352k_q WHERE b = 'k7';
SELECT count(*) FROM a352k_q WHERE b = 'k7 ';
EXPLAIN (COSTS OFF) SELECT id FROM a352k_q WHERE b LIKE 'k7%';
SELECT count(*) FROM a352k_q WHERE b LIKE 'k7%';
-- A merge join of two char(n) columns in their indexes' order.
CREATE TABLE a352k_j1 (c char(6));
CREATE TABLE a352k_j2 (c char(6));
INSERT INTO a352k_j1 SELECT 'v' || g FROM generate_series(1, 3000) g;
INSERT INTO a352k_j2 SELECT 'v' || (g * 2) FROM generate_series(1, 3000) g;
CREATE INDEX a352k_j1_c ON a352k_j1 (c);
CREATE INDEX a352k_j2_c ON a352k_j2 (c);
VACUUM (ANALYZE) a352k_j1;
VACUUM (ANALYZE) a352k_j2;
SET enable_hashjoin = off;
SET enable_nestloop = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a352k_j1 JOIN a352k_j2 USING (c);
SELECT count(*) FROM a352k_j1 JOIN a352k_j2 USING (c);
RESET enable_hashjoin;
RESET enable_nestloop;
-- A unique bpchar[] key: its elements equal without their trailing spaces.
CREATE TABLE a352k_ua (a bpchar[]);
CREATE UNIQUE INDEX a352k_ua_a ON a352k_ua (a);
INSERT INTO a352k_ua VALUES ('{a}');
INSERT INTO a352k_ua VALUES ('{"a "}');
RESET enable_seqscan;
RESET enable_bitmapscan;
RESET max_parallel_workers_per_gather;
DROP TABLE a352k_u, a352k_m, a352k_c, a352k_p, a352k_t, a352k_a, a352k_r, a352k_q, a352k_j1, a352k_j2, a352k_ua;
