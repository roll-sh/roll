-- INSERT ... SELECT copying a table's stored rows (no index, constraint or trigger on the
-- target) with numeric columns: the same types go in as stored, a column whose typmod
-- differs is coerced (rounded, narrowed, or refused when it overflows), and NaN, the
-- infinities and values past an i64 come back as they went in.
CREATE TABLE a356_src (n numeric, m numeric(12,4), v varchar(20));
INSERT INTO a356_src SELECT (i * 1.23456)::numeric, (i * 7.654321)::numeric(12,4), 'x' || i FROM generate_series(1, 3000) i;
CREATE TABLE a356_dst (n numeric(8,2), m numeric(12,4), v varchar(20));
INSERT INTO a356_dst SELECT * FROM a356_src;
SELECT count(*), sum(n), max(n), min(n), sum(m) FROM a356_dst;
CREATE TABLE a356_same (n numeric(8,2), m numeric(12,4), v varchar(20));
INSERT INTO a356_same SELECT * FROM a356_dst;
SELECT count(*), sum(n), sum(m), max(v) FROM a356_same;
SELECT count(*) FROM (SELECT * FROM a356_same EXCEPT SELECT * FROM a356_dst) x;
CREATE TABLE a356_small (n numeric(4,1), m numeric(12,4), v varchar(20));
INSERT INTO a356_small SELECT * FROM a356_dst;
SELECT count(*) FROM a356_small;
CREATE TABLE a356_narrow (n numeric(8,2), m numeric(6,1), v varchar(20));
INSERT INTO a356_narrow SELECT * FROM a356_same;
SELECT count(*), sum(m), max(m), min(m) FROM a356_narrow;
CREATE TABLE a356_edges (n numeric);
INSERT INTO a356_edges SELECT (-128 + i)::numeric FROM generate_series(-3, 3) i UNION ALL SELECT 32767 UNION ALL SELECT 32768 UNION ALL SELECT -32768.5 UNION ALL SELECT 'NaN' UNION ALL SELECT 'Infinity' UNION ALL SELECT '-Infinity' UNION ALL SELECT 1e30 UNION ALL SELECT -1e40 UNION ALL SELECT 0.0001 UNION ALL SELECT 9999.9999;
CREATE TABLE a356_edges2 (n numeric);
INSERT INTO a356_edges2 SELECT * FROM a356_edges;
SELECT n FROM a356_edges2 ORDER BY n;
SELECT count(*) FROM (SELECT * FROM a356_edges2 EXCEPT SELECT * FROM a356_edges) x;
-- A widening typmod: numeric(5,2) into numeric(10,4) takes the target's scale (apply_typmod),
-- read back as text; unconstrained numerics with more digits than the target's scale are
-- rounded to it; a multi-row COPY into numeric(10,4) of values of scale 2.
CREATE TABLE a356_w1 (n numeric(5,2), k int);
INSERT INTO a356_w1 SELECT (i % 900) / 7.0, i FROM generate_series(1, 2000) i;
INSERT INTO a356_w1 VALUES (1.23, -1), (-4.5, -2), (0, -3);
CREATE TABLE a356_w2 (n numeric(10,4), k int);
INSERT INTO a356_w2 SELECT * FROM a356_w1;
SELECT n::text, k FROM a356_w2 WHERE k <= 3 ORDER BY k;
SELECT count(*) FILTER (WHERE scale(n) = 4), count(*) FROM a356_w2;
CREATE TABLE a356_u1 (n numeric, k int);
INSERT INTO a356_u1 SELECT i * 1.234567, i FROM generate_series(1, 2000) i;
CREATE TABLE a356_u2 (n numeric(12,3), k int);
INSERT INTO a356_u2 SELECT * FROM a356_u1;
SELECT n::text FROM a356_u2 WHERE k <= 3 ORDER BY k;
SELECT count(*) FILTER (WHERE scale(n) = 3), count(*) FROM a356_u2;
CREATE TABLE a356_c4 (n numeric(10,4), k int);
COPY a356_c4 FROM STDIN;
1.23	1
-4.5	2
0	3
12.5	4
\.
SELECT n::text, k FROM a356_c4 ORDER BY k;
