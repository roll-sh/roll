-- Stored widths of ltree's lquery and ltxtquery and intarray's query_int as PostgreSQL lays them
-- out: lquery's header and each level's and variant's MAXALIGNed (parse_lquery), ltxtquery's
-- 12-byte items and its operands with their NULs, query_int's 8-byte items (declared plain: its
-- 4-byte header kept). ANALYZE's avg_width, pg_column_size, the table's pages.
CREATE EXTENSION IF NOT EXISTS ltree;
CREATE EXTENSION IF NOT EXISTS intarray;
CREATE TABLE a360_qw (id int, lq lquery, lt ltxtquery, qi query_int) WITH (autovacuum_enabled = off);
INSERT INTO a360_qw SELECT g, ('top.n' || g || '|x*.*{1,2}.leaf')::lquery, ('top & !n' || g || ' | leaf@')::ltxtquery, (g || ' & (2 | !3)')::query_int FROM generate_series(1, 1000) g;
ANALYZE a360_qw;
SELECT attname, avg_width FROM pg_stats WHERE tablename = 'a360_qw' ORDER BY attname;
SELECT relpages FROM pg_class WHERE relname = 'a360_qw';
SELECT pg_column_size(lq) AS lq, pg_column_size(lt) AS lt, pg_column_size(qi) AS qi FROM a360_qw WHERE id = 7;
EXPLAIN SELECT * FROM a360_qw;
DROP TABLE a360_qw;
DROP EXTENSION intarray;
DROP EXTENSION ltree;
