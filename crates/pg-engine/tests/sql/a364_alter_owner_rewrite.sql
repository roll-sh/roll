-- ALTER TABLE with OWNER TO beside what rewrites the table: its indexes are built after every pass, as the owner the table has by then. An
-- index of a table that isn't rewritten is built in its own pass, as the owner before. Each function works for one of the two owners.
CREATE ROLE a364_o1;
CREATE ROLE a364_o2;
CREATE ROLE a364_s;
GRANT a364_o1 TO a364_s;
CREATE SCHEMA a364_own;
GRANT USAGE, CREATE ON SCHEMA a364_own TO a364_o1, a364_o2, a364_s;
SET search_path = a364_own, pg_catalog;
CREATE FUNCTION f1(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1; END';
CREATE FUNCTION f2(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1; END';
CREATE TABLE new_owner (k int, c int, v varchar(9));
CREATE TABLE old_owner (k int, c int, v varchar(9));
CREATE TABLE text_key (k int, c int, v varchar(9));
INSERT INTO new_owner VALUES (1, 1, 'a'), (2, 2, 'b');
INSERT INTO old_owner VALUES (1, 1, 'a'), (2, 2, 'b');
INSERT INTO text_key VALUES (1, 1, 'a'), (2, 2, 'b');
CREATE INDEX n_i ON new_owner (f2(k));
CREATE INDEX o_i ON old_owner (f1(k)) WHERE f1(k) > 0;
CREATE INDEX t_i ON text_key (f1(length(v)));
ALTER TABLE new_owner OWNER TO a364_o1;
ALTER TABLE old_owner OWNER TO a364_o1;
ALTER TABLE text_key OWNER TO a364_o1;
CREATE OR REPLACE FUNCTION f1(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN IF current_user <> ''a364_o1'' THEN RAISE ''f1 as %'', current_user; END IF; RETURN $1; END';
CREATE OR REPLACE FUNCTION f2(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN IF current_user <> ''a364_o2'' THEN RAISE ''f2 as %'', current_user; END IF; RETURN $1; END';
-- in either order, whatever rewrites it
BEGIN;
ALTER TABLE new_owner OWNER TO a364_o2, ALTER c TYPE bigint;
SELECT relowner::regrole FROM pg_class WHERE oid = 'new_owner'::regclass;
SET LOCAL ROLE a364_o2;
SET LOCAL enable_seqscan = off;
SELECT c FROM new_owner WHERE f2(k) = 2;
RESET ROLE;
ROLLBACK;
BEGIN;
ALTER TABLE new_owner ALTER c TYPE bigint, OWNER TO a364_o2;
ROLLBACK;
BEGIN;
ALTER TABLE new_owner OWNER TO a364_o2, ADD z float8 DEFAULT random();
ROLLBACK;
BEGIN;
ALTER TABLE new_owner SET UNLOGGED, ALTER v TYPE text, ADD EXCLUDE USING btree (f2(c) WITH =), OWNER TO a364_o2;
ROLLBACK;
-- the owner before may not build them any more
ALTER TABLE old_owner OWNER TO a364_o2, ALTER c TYPE bigint;
ALTER TABLE old_owner ADD z float8 DEFAULT random(), OWNER TO a364_o2;
ALTER TABLE old_owner OWNER TO a364_o2, SET UNLOGGED;
-- not rewritten: in its pass
BEGIN;
ALTER TABLE text_key OWNER TO a364_o2, ALTER v TYPE text;
ROLLBACK;
BEGIN;
ALTER TABLE text_key OWNER TO a364_o2, ADD EXCLUDE USING btree (f1(c) WITH =);
ROLLBACK;
ALTER TABLE text_key OWNER TO a364_o2, ADD EXCLUDE USING btree (f2(c) WITH =);
-- what is wrong with a later part comes first
ALTER TABLE new_owner ALTER c TYPE bigint, ADD CHECK (nothing > 0);
ALTER TABLE old_owner OWNER TO a364_o2, ALTER c TYPE bigint, ADD CHECK (nothing > 0);
-- who may not give the table away computes nothing as its new owner
SET ROLE a364_s;
ALTER TABLE new_owner OWNER TO a364_o2, ALTER c TYPE bigint;
ALTER TABLE old_owner ALTER c TYPE bigint, OWNER TO a364_o2;
RESET ROLE;
DROP SCHEMA a364_own CASCADE;
DROP ROLE a364_s, a364_o1, a364_o2;
