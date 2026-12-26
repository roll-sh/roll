-- CREATE TABLE AS (and SELECT INTO) don't see their own new table: the query runs at the command
-- id before the one the table's catalog rows take (intorel_startup), so pg_class,
-- pg_stat_user_tables, pg_attribute and pg_type read as they were before it.
CREATE TABLE a356_ct_src (a int, b text);
INSERT INTO a356_ct_src SELECT g, 'r' || g FROM generate_series(1, 2000) g;
CREATE TABLE a356_ct_cls AS SELECT relname FROM pg_class WHERE relname LIKE 'a356_ct_%' ORDER BY relname;
SELECT relname FROM a356_ct_cls ORDER BY relname;
CREATE TABLE a356_ct_st AS SELECT relname FROM pg_stat_user_tables WHERE relname LIKE 'a356_ct_%';
SELECT relname FROM a356_ct_st ORDER BY relname;
SELECT relname INTO a356_ct_into FROM pg_class WHERE relname LIKE 'a356_ct_%';
SELECT relname FROM a356_ct_into ORDER BY relname;
CREATE TABLE a356_ct_att AS SELECT count(*) AS n FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid WHERE c.relname = 'a356_ct_att';
SELECT n FROM a356_ct_att;
CREATE TABLE a356_ct_typ AS SELECT count(*) AS n FROM pg_type WHERE typname = 'a356_ct_typ';
SELECT n FROM a356_ct_typ;
-- A source's rows streamed in (more than one batch of row ids), beside a catalog read.
CREATE TABLE a356_ct_rows AS SELECT s.a, s.b, (SELECT count(*) FROM pg_class WHERE relname = 'a356_ct_rows') AS seen FROM a356_ct_src s;
SELECT count(*), sum(a), max(seen) FROM a356_ct_rows;
BEGIN;
CREATE TABLE a356_ct_tx AS SELECT relname FROM pg_class WHERE relname LIKE 'a356_ct_t%';
SELECT relname FROM a356_ct_tx ORDER BY relname;
CREATE TABLE a356_ct_tx2 AS SELECT relname FROM pg_class WHERE relname LIKE 'a356_ct_tx%';
SELECT relname FROM a356_ct_tx2 ORDER BY relname;
COMMIT;
