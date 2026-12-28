-- Who may make an object an extension's member, or let one go: the extension's owner, of an object that is
-- theirs too (ExecAlterExtensionContentsStmt's check_object_ownership). An extension's members go with it, so
-- another role's table in it would be theirs to drop. (Every kind of object: tests/data/object_rights.sql.)
SET client_min_messages = warning;
CREATE ROLE a375_ext;
CREATE ROLE a375_own;
CREATE ROLE a375_both;
CREATE SCHEMA a375o;
GRANT ALL ON SCHEMA a375o TO a375_ext, a375_own;
DO $$ BEGIN EXECUTE format('GRANT CREATE ON DATABASE %I TO a375_ext', current_database()); END $$;
SET ROLE a375_own;
CREATE TABLE a375o.theirs (a serial PRIMARY KEY, b text);
INSERT INTO a375o.theirs (b) VALUES ('kept'), ('too');
CREATE VIEW a375o.their_view AS SELECT 1 a;
CREATE FUNCTION a375o.their_function() RETURNS int LANGUAGE sql AS 'SELECT 1';
CREATE TYPE a375o.their_type AS ENUM ('a');
SET ROLE a375_ext;
CREATE EXTENSION hstore SCHEMA a375o;
CREATE TABLE a375o.mine (a int);
-- Another role's: refused, and DROP EXTENSION doesn't reach them.
ALTER EXTENSION hstore ADD TABLE a375o.theirs;
ALTER EXTENSION hstore ADD SEQUENCE a375o.theirs_a_seq;
ALTER EXTENSION hstore ADD VIEW a375o.their_view;
ALTER EXTENSION hstore ADD FUNCTION a375o.their_function();
ALTER EXTENSION hstore ADD TYPE a375o.their_type;
ALTER EXTENSION hstore ADD SCHEMA a375o;
SELECT count(*) FROM pg_depend d JOIN pg_extension e ON e.oid = d.refobjid WHERE d.refclassid = 'pg_extension'::regclass AND d.deptype = 'e' AND e.extname = 'hstore' AND d.classid = 'pg_class'::regclass;
DROP EXTENSION hstore;
RESET ROLE;
SELECT * FROM a375o.theirs ORDER BY 1;
SELECT a375o.their_function(), 'a'::a375o.their_type, (SELECT a FROM a375o.their_view);
-- One's own: added, let go, and dropped with it.
SET ROLE a375_ext;
CREATE EXTENSION hstore SCHEMA a375o;
ALTER EXTENSION hstore ADD TABLE a375o.mine;
ALTER EXTENSION hstore ADD TABLE a375o.mine;
DROP TABLE a375o.mine;
ALTER EXTENSION hstore DROP TABLE a375o.mine;
ALTER EXTENSION hstore ADD TABLE a375o.mine;
DROP EXTENSION hstore;
SELECT to_regclass('a375o.mine');
-- The table's owner without the extension; a member of both roles; a superuser.
CREATE EXTENSION hstore SCHEMA a375o;
SET ROLE a375_own;
ALTER EXTENSION hstore ADD TABLE a375o.theirs;
RESET ROLE;
GRANT a375_ext, a375_own TO a375_both;
SET ROLE a375_both;
ALTER EXTENSION hstore ADD TABLE a375o.theirs;
SET ROLE a375_ext;
ALTER EXTENSION hstore DROP TABLE a375o.theirs;
RESET ROLE;
ALTER EXTENSION hstore DROP TABLE a375o.theirs;
SET ROLE a375_ext;
DROP EXTENSION hstore;
RESET ROLE;
SELECT count(*) FROM a375o.theirs;
DROP SCHEMA a375o CASCADE;
DROP OWNED BY a375_ext, a375_own, a375_both;
DROP ROLE a375_ext, a375_own, a375_both;
