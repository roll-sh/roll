-- An object's name as text goes by search_path, and a text as an object too: neither is the statement's constant.
CREATE SCHEMA onr;
CREATE TABLE onr.t (a int);
CREATE FUNCTION onr.f(int) RETURNS int LANGUAGE sql AS 'SELECT $1';
CREATE TYPE onr.e AS ENUM ('a');
SET search_path = onr, public;
PREPARE onr_p AS SELECT 't'::regclass::text, 'e'::regtype::text, 'f'::regproc::text, 'f(int)'::regprocedure::text, ARRAY['t'::regclass]::text;
PREPARE onr_i AS SELECT 'pg_class'::text::regclass::oid = 1259, 'onr.t'::text::regclass::text;
EXECUTE onr_p;
EXECUTE onr_i;
SET search_path = public;
EXECUTE onr_i;
EXPLAIN (VERBOSE, COSTS OFF) SELECT 'onr.t'::regclass::text, 'int4'::text::regtype, 'postgres'::regrole::text, 'pg_catalog'::regnamespace::text, 'simple'::regconfig::text, 'onr.t'::regclass::oid IS NULL;
-- So an index can't have one.
CREATE TABLE onr.x (c regclass, n text);
CREATE INDEX ON onr.x ((c::text));
CREATE INDEX ON onr.x ((n::regtype));
CREATE INDEX ON onr.x ((c::oid));
ALTER TABLE onr.x ADD g text GENERATED ALWAYS AS (c::text) STORED;
RESET search_path;
DEALLOCATE ALL;
DROP TABLE onr.t, onr.x;
DROP FUNCTION onr.f(int);
DROP TYPE onr.e;
DROP SCHEMA onr;
