-- A table column of a composite type is stored as a composite datum: a heap tuple, its 24-byte
-- header (a null bitmap when a field is NULL) and its fields laid out as a table row's, with a
-- short (1-byte) header under 127 bytes, else a 4-byte one aligned as the composite type's 'd'.
-- ANALYZE's avg_width, the table's pages and the costs over them, pg_column_size, and an array
-- of composites (its elements aligned to 8).
CREATE TYPE a360_cw_pair AS (a int, b numeric);
CREATE TYPE a360_cw_wide AS (a int, t text);
CREATE TABLE a360_cw_c (id int, p a360_cw_pair, n numeric(10,2), v varchar(8)) WITH (autovacuum_enabled = off);
INSERT INTO a360_cw_c SELECT g, ROW(g % 50, g % 7)::a360_cw_pair, g % 7, 'v' || g % 9 FROM generate_series(1, 2000) g;
CREATE TABLE a360_cw_n (id int, p a360_cw_pair) WITH (autovacuum_enabled = off);
INSERT INTO a360_cw_n SELECT g, ROW(CASE WHEN g % 3 = 0 THEN NULL ELSE g END, g)::a360_cw_pair FROM generate_series(1, 1000) g;
CREATE TABLE a360_cw_w (k smallint, w a360_cw_wide) WITH (autovacuum_enabled = off);
INSERT INTO a360_cw_w SELECT g, ROW(g, repeat('x', 100 + g % 60))::a360_cw_wide FROM generate_series(1, 500) g;
-- (Every composite 164 bytes after a smallint: aligned to 8 a row takes 204 bytes, 40 a page.)
CREATE TABLE a360_cw_f (k smallint, w a360_cw_wide) WITH (autovacuum_enabled = off);
INSERT INTO a360_cw_f SELECT g, ROW(g, repeat('y', 132))::a360_cw_wide FROM generate_series(1, 2000) g;
CREATE TABLE a360_cw_a (id int, ps a360_cw_pair[]) WITH (autovacuum_enabled = off);
INSERT INTO a360_cw_a SELECT g, ARRAY[ROW(g, 1)::a360_cw_pair, ROW(g, 22)::a360_cw_pair] FROM generate_series(1, 1000) g;
ANALYZE a360_cw_c;
ANALYZE a360_cw_n;
ANALYZE a360_cw_w;
ANALYZE a360_cw_f;
ANALYZE a360_cw_a;
SELECT tablename, attname, avg_width FROM pg_stats WHERE tablename LIKE 'a360_cw_%' ORDER BY tablename, attname;
SELECT relname, relpages, reltuples FROM pg_class WHERE relname LIKE 'a360_cw_%' AND relkind = 'r' ORDER BY relname;
SELECT pg_column_size(p) AS p, pg_column_size(n) AS n FROM a360_cw_c WHERE id IN (7, 8) ORDER BY id;
SELECT id, pg_column_size(p) FROM a360_cw_n WHERE id IN (2, 3) ORDER BY id;
SELECT k, pg_column_size(w) FROM a360_cw_w WHERE k IN (1, 30) ORDER BY k;
SELECT pg_column_size(ps) FROM a360_cw_a WHERE id = 5;
SELECT pg_relation_size('a360_cw_c') / 8192 AS c, pg_relation_size('a360_cw_w') / 8192 AS w, pg_relation_size('a360_cw_f') / 8192 AS f, pg_relation_size('a360_cw_a') / 8192 AS a;
SELECT k, pg_column_size(w) FROM a360_cw_f WHERE k = 1;
EXPLAIN SELECT * FROM a360_cw_c;
EXPLAIN SELECT p FROM a360_cw_c ORDER BY p;
EXPLAIN SELECT * FROM a360_cw_w;
EXPLAIN SELECT * FROM a360_cw_f;
EXPLAIN SELECT * FROM a360_cw_a;
DROP TABLE a360_cw_c, a360_cw_n, a360_cw_w, a360_cw_f, a360_cw_a;
DROP TYPE a360_cw_pair, a360_cw_wide;
