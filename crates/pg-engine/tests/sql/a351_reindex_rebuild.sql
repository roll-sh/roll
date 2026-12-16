-- REINDEX builds each index again from its table's rows, a valid one too: its entries are what its
-- expressions say now, its files new, its size a fresh build's, the table read once an index
-- (agent 351).
CREATE TABLE a351r_t (id int PRIMARY KEY, a int, b text) WITH (autovacuum_enabled = off);
INSERT INTO a351r_t SELECT g, g % 100, 'v' || g FROM generate_series(1, 4000) g;
CREATE FUNCTION a351r_f(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$BEGIN RETURN $1 * 2; END$$;
CREATE INDEX a351r_a ON a351r_t (a);
CREATE INDEX a351r_fx ON a351r_t (a351r_f(a));
ANALYZE a351r_t;
CREATE TEMP TABLE a351r_files AS SELECT relname, relfilenode FROM pg_class WHERE relname LIKE 'a351r_%' AND relkind = 'i';
-- The function changes after its index is built: the entries hold the old values until a REINDEX.
CREATE OR REPLACE FUNCTION a351r_f(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$BEGIN RETURN $1 * 3; END$$;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT pg_stat_force_next_flush();
SELECT seq_scan FROM pg_stat_user_tables WHERE relname = 'a351r_t';
REINDEX INDEX a351r_fx;
EXPLAIN (COSTS OFF) SELECT min(a), max(a), count(*) FROM a351r_t WHERE a351r_f(a) = 30;
SELECT min(a), max(a), count(*) FROM a351r_t WHERE a351r_f(a) = 30;
SELECT count(*) FROM a351r_t WHERE a351r_f(a) = 20;
SELECT pg_stat_force_next_flush();
SELECT seq_scan FROM pg_stat_user_tables WHERE relname = 'a351r_t';
-- Bloat: nine rows in ten deleted, no VACUUM. REINDEX TABLE builds every index again, in new files.
DELETE FROM a351r_t WHERE id % 10 <> 0;
SELECT relname, pg_relation_size(oid) FROM pg_class WHERE relname IN ('a351r_t_pkey', 'a351r_a', 'a351r_fx') ORDER BY 1;
REINDEX TABLE a351r_t;
SELECT relname, pg_relation_size(oid) FROM pg_class WHERE relname IN ('a351r_t_pkey', 'a351r_a', 'a351r_fx') ORDER BY 1;
SELECT f.relname, c.relfilenode <> f.relfilenode AS new_file FROM a351r_files f JOIN pg_class c USING (relname) ORDER BY 1;
SELECT pg_stat_force_next_flush();
SELECT seq_scan FROM pg_stat_user_tables WHERE relname = 'a351r_t';
SELECT min(a), max(a), count(*) FROM a351r_t WHERE a351r_f(a) = 30;
SELECT id, a FROM a351r_t WHERE id = 1230;
SELECT count(*) FROM a351r_t WHERE a = 30;
-- REINDEX SCHEMA: the schema's tables' indexes.
CREATE SCHEMA a351rs;
CREATE TABLE a351rs.t (a int) WITH (autovacuum_enabled = off);
INSERT INTO a351rs.t SELECT g % 50 FROM generate_series(1, 1000) g;
CREATE INDEX a351rs_fx ON a351rs.t (a351r_f(a));
CREATE OR REPLACE FUNCTION a351r_f(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$BEGIN RETURN $1 * 5; END$$;
REINDEX SCHEMA a351rs;
SELECT min(a), max(a), count(*) FROM a351rs.t WHERE a351r_f(a) = 50;
-- CONCURRENTLY: its copy is built from the rows too.
CREATE OR REPLACE FUNCTION a351r_f(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$BEGIN RETURN $1 * 7; END$$;
REINDEX INDEX CONCURRENTLY a351rs.a351rs_fx;
SELECT min(a), max(a), count(*) FROM a351rs.t WHERE a351r_f(a) = 70;
-- CONCURRENTLY, a valid index whose build fails leaves its copy behind, INVALID, as an
-- INVALID one's does.
CREATE FUNCTION a351r_g(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$BEGIN RETURN $1; END$$;
CREATE TABLE a351r_c (a int);
INSERT INTO a351r_c SELECT g FROM generate_series(1, 100) g;
CREATE INDEX a351r_cx ON a351r_c (a351r_g(a));
CREATE OR REPLACE FUNCTION a351r_g(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$BEGIN RETURN 100 / ($1 - 50); END$$;
REINDEX INDEX CONCURRENTLY a351r_cx;
SELECT c.relname, i.indisvalid FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'a351r_c'::regclass ORDER BY 1;
DROP TABLE a351r_c;
DROP FUNCTION a351r_g(int);
-- A TOAST table's index is built again too: its size a fresh build's of the chunks left.
CREATE TABLE a351r_tp (id int PRIMARY KEY, v text) WITH (autovacuum_enabled = off);
ALTER TABLE a351r_tp ALTER COLUMN v SET STORAGE EXTERNAL;
INSERT INTO a351r_tp SELECT g, repeat(md5(g::text), 200) FROM generate_series(1, 2000) g;
DELETE FROM a351r_tp WHERE id % 10 <> 0;
SELECT pg_relation_size(i.indexrelid) FROM pg_class c JOIN pg_index i ON i.indrelid = c.reltoastrelid WHERE c.relname = 'a351r_tp';
REINDEX TABLE a351r_tp;
SELECT pg_relation_size(i.indexrelid) FROM pg_class c JOIN pg_index i ON i.indrelid = c.reltoastrelid WHERE c.relname = 'a351r_tp';
SELECT count(*), sum(length(v)), md5(string_agg(v, '' ORDER BY id)) FROM a351r_tp;
DELETE FROM a351r_tp WHERE id % 20 <> 0;
REINDEX TABLE CONCURRENTLY a351r_tp;
SELECT pg_relation_size(i.indexrelid) FROM pg_class c JOIN pg_index i ON i.indrelid = c.reltoastrelid WHERE c.relname = 'a351r_tp';
SELECT count(*), sum(length(v)), md5(string_agg(v, '' ORDER BY id)) FROM a351r_tp;
DROP TABLE a351r_tp;
-- A replaced value's chunks are built into the TOAST index until they are dead, beside the
-- new value's: here the transaction's own UPDATE's (DELETE_IN_PROGRESS).
CREATE TABLE a351r_td (id int PRIMARY KEY, v text) WITH (autovacuum_enabled = off);
ALTER TABLE a351r_td ALTER COLUMN v SET STORAGE EXTERNAL;
INSERT INTO a351r_td SELECT g, repeat(md5(g::text), 200) FROM generate_series(1, 2000) g;
BEGIN;
UPDATE a351r_td SET v = repeat(md5((id + 1)::text), 200) WHERE id % 10 <> 0;
REINDEX TABLE a351r_td;
SELECT pg_relation_size(i.indexrelid) FROM pg_class c JOIN pg_index i ON i.indrelid = c.reltoastrelid WHERE c.relname = 'a351r_td';
ROLLBACK;
SELECT count(*), sum(length(v)) FROM a351r_td;
DROP TABLE a351r_td;
RESET enable_seqscan;
RESET enable_bitmapscan;
DROP SCHEMA a351rs CASCADE;
DROP TABLE a351r_t;
DROP FUNCTION a351r_f(int);
