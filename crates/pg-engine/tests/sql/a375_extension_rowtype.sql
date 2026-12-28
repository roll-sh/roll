-- A table's row type is its owner's: they may make it an extension's member, or a cast's side. (It was taken for the
-- initial superuser's.) The extension then needs the table: neither goes without the other but by CASCADE.
SET client_min_messages = warning;
CREATE ROLE a375_row;
CREATE ROLE a375_row2;
CREATE SCHEMA a375r;
GRANT ALL ON SCHEMA a375r TO a375_row, a375_row2;
DO $$ BEGIN EXECUTE format('GRANT CREATE ON DATABASE %I TO a375_row, a375_row2', current_database()); END $$;
SET ROLE a375_row;
CREATE EXTENSION hstore SCHEMA a375r;
CREATE TABLE a375r.t (a int);
INSERT INTO a375r.t VALUES (1), (2);
CREATE TABLE a375r.u (a int);
CREATE VIEW a375r.v AS SELECT 1 a;
CREATE MATERIALIZED VIEW a375r.mv AS SELECT 1 a;
CREATE FUNCTION a375r.members() RETURNS SETOF text LANGUAGE sql AS $$ SELECT pg_describe_object(d.classid, d.objid, 0) COLLATE "C" FROM pg_depend d JOIN pg_extension e ON e.oid = d.refobjid WHERE d.refclassid = 'pg_extension'::regclass AND d.deptype = 'e' AND e.extname = 'hstore' AND (d.classid = 'pg_class'::regclass OR d.classid = 'pg_type'::regclass AND d.objid::regtype::text !~ 'hstore') ORDER BY 1 $$;
ALTER EXTENSION hstore ADD TYPE a375r.t;
ALTER EXTENSION hstore ADD TYPE a375r.v;
ALTER EXTENSION hstore ADD TYPE a375r.mv;
SELECT * FROM a375r.members();
-- Still so after other DDL, and after the table's own.
CREATE TABLE a375r.w (a int);
ALTER TABLE a375r.t ADD b text;
ALTER TABLE a375r.t RENAME TO t1;
SELECT * FROM a375r.members();
ALTER TABLE a375r.t1 RENAME TO t;
ALTER EXTENSION hstore ADD TYPE a375r.t;
ALTER EXTENSION hstore ADD TYPE a375r.t[];
ALTER EXTENSION hstore ADD TABLE a375r.t;
ALTER EXTENSION hstore DROP TABLE a375r.t;
DROP TABLE a375r.t;
DROP VIEW a375r.v;
DROP EXTENSION hstore;
SELECT * FROM a375r.t;
-- Let go: each by itself again.
ALTER EXTENSION hstore DROP TYPE a375r.v;
ALTER EXTENSION hstore DROP TYPE a375r.mv;
ALTER EXTENSION hstore DROP TYPE a375r.t;
ALTER EXTENSION hstore DROP TYPE a375r.t;
SELECT * FROM a375r.members();
-- A table that is a member has its type in there.
ALTER EXTENSION hstore ADD TABLE a375r.u;
ALTER EXTENSION hstore ADD TYPE a375r.u;
ALTER EXTENSION hstore DROP TABLE a375r.u;
DROP VIEW a375r.v;
DROP EXTENSION hstore;
SELECT * FROM a375r.t;
-- With CASCADE the table goes too, whose type it is.
CREATE EXTENSION hstore SCHEMA a375r;
ALTER EXTENSION hstore ADD TYPE a375r.u;
BEGIN;
DROP EXTENSION hstore CASCADE;
SELECT to_regclass('a375r.u'), to_regclass('a375r.t') IS NULL;
ROLLBACK;
BEGIN;
DROP TABLE a375r.u CASCADE;
SELECT count(*) FROM pg_extension WHERE extname = 'hstore';
ROLLBACK;
ALTER EXTENSION hstore DROP TYPE a375r.u;
-- Casts; and another role.
CREATE FUNCTION a375r.f(a375r.t) RETURNS int LANGUAGE sql AS 'SELECT 1';
CREATE CAST (a375r.t AS int) WITH FUNCTION a375r.f(a375r.t);
ALTER EXTENSION hstore ADD CAST (a375r.t AS int);
ALTER EXTENSION hstore DROP CAST (a375r.t AS int);
SET ROLE a375_row2;
DROP CAST (a375r.t AS int);
CREATE CAST (a375r.t AS bigint) WITH FUNCTION a375r.f(a375r.t);
CREATE EXTENSION citext SCHEMA a375r;
ALTER EXTENSION citext ADD TYPE a375r.t;
ALTER EXTENSION citext ADD CAST (a375r.t AS int);
SET ROLE a375_row;
DROP CAST (a375r.t AS int);
RESET ROLE;
-- The schema an extension is in.
ALTER EXTENSION hstore ADD SCHEMA a375r;
DROP EXTENSION hstore, citext;
DROP SCHEMA a375r CASCADE;
DROP OWNED BY a375_row, a375_row2;
DROP ROLE a375_row, a375_row2;
