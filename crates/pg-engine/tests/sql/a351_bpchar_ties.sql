-- An unbounded bpchar's values equal without their trailing spaces ('ab' = 'ab  ', bpcharcmp)
-- but stored and returned as written (PostgreSQL 18.6): ORDER BY puts them together in its
-- sort's order, and DISTINCT, GROUP BY, DISTINCT ON and a window's partitions keep the row that
-- order puts first, its own value. A char(n)'s values padded alike, one with a byte below a
-- space among them. In memory, spilled and under a LIMIT, sorted and hashed, workers off. (Not
-- over an index, whose equal keys aren't in TID order there, nor a sorted UNION, which keeps a
-- group's first row in input order: HANDOFF's Left, `a352_bpchar_keys` and `a361_setop_order`.)

SET max_parallel_workers_per_gather = 0;
CREATE TABLE a351b_t (id int, b bpchar, c char(4));
INSERT INTO a351b_t VALUES (1, 'ab  ', 'ab'), (2, 'ab', E'ab\x01'), (3, 'ab ', 'ab'), (4, 'cd', 'a'), (5, 'cd  ', NULL),
  (6, 'aa', 'ab '), (7, 'ab', 'a  ');
INSERT INTO a351b_t SELECT 7 + g, CASE g % 3 WHEN 0 THEN 'x' WHEN 1 THEN 'x ' ELSE 'x   ' END, 'x' FROM generate_series(1, 40) g;
ANALYZE a351b_t;

SELECT id, b, octet_length(b) FROM a351b_t ORDER BY b, id;
SELECT id, octet_length(b) FROM a351b_t ORDER BY b DESC, id LIMIT 12;
SELECT id, b, octet_length(b) FROM a351b_t ORDER BY b LIMIT 5;
SELECT id, c, octet_length(c) FROM a351b_t ORDER BY c, id;
SELECT b, octet_length(b) FROM (SELECT DISTINCT b FROM a351b_t) s ORDER BY 1;
SELECT b, octet_length(b), count(*) FROM a351b_t GROUP BY b ORDER BY 1;
SELECT DISTINCT ON (b) b, octet_length(b), id FROM a351b_t ORDER BY b, id;
SELECT DISTINCT ON (b) b, octet_length(b), id FROM a351b_t ORDER BY b, id DESC;
SELECT id, rank() OVER (ORDER BY b), first_value(id) OVER (PARTITION BY b ORDER BY id), count(*) OVER (PARTITION BY b) FROM a351b_t WHERE id < 12 ORDER BY id;
SELECT b, octet_length(b) FROM (SELECT b FROM a351b_t INTERSECT SELECT b FROM a351b_t WHERE id > 3) s ORDER BY 1;
SELECT count(DISTINCT b), array_agg(DISTINCT b ORDER BY b) FROM a351b_t;

SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT DISTINCT b FROM a351b_t;
SELECT b, octet_length(b) FROM (SELECT DISTINCT b FROM a351b_t) s ORDER BY 1;
SELECT b, octet_length(b), count(*), min(id) FROM a351b_t GROUP BY b ORDER BY 1;
RESET enable_hashagg;

SET enable_sort = off;
EXPLAIN (COSTS OFF) SELECT b, count(*) FROM a351b_t GROUP BY b;
SELECT b, octet_length(b), count(*) FROM a351b_t GROUP BY b ORDER BY 1;
RESET enable_sort;


-- Under a collation that isn't C (ICU, its "<": bpcharlt), and spilled to tape: the same order.
CREATE COLLATION a351b_icu (provider = icu, locale = 'en-US');
SELECT id, octet_length(b) FROM a351b_t ORDER BY b COLLATE a351b_icu, id LIMIT 14;
SELECT b COLLATE a351b_icu, octet_length(b) FROM (SELECT DISTINCT b COLLATE a351b_icu AS b FROM a351b_t) s ORDER BY 1;
CREATE TABLE a351b_big (id int, b bpchar);
INSERT INTO a351b_big SELECT g, repeat('k', g % 7) || repeat(' ', g % 3) FROM generate_series(1, 20000) g;
ANALYZE a351b_big;
SET work_mem = '64kB';
SET enable_hashagg = off;
-- (Spilled, each result decided by the comparison alone: which of a group's equal values a
-- spilled sort keeps follows its runs, HANDOFF's Left.)
EXPLAIN (COSTS OFF) SELECT count(*) FROM (SELECT DISTINCT b FROM a351b_big) s;
SELECT count(*) FROM (SELECT DISTINCT b FROM a351b_big) s;
SELECT length(b), count(*), min(id), max(id) FROM a351b_big GROUP BY b ORDER BY 1;
SELECT md5(string_agg(id::text, ',')) FROM (SELECT id FROM a351b_big ORDER BY b, id) s;
SELECT md5(string_agg(id::text, ',')) FROM (SELECT id FROM a351b_big ORDER BY b DESC, id) s;
SELECT DISTINCT ON (b) length(b), id FROM a351b_big ORDER BY b, id;
SELECT id, length(b) FROM (SELECT id, b, row_number() OVER (PARTITION BY b ORDER BY id DESC) r FROM a351b_big) s WHERE r = 1 ORDER BY b;
RESET enable_hashagg;
RESET work_mem;
