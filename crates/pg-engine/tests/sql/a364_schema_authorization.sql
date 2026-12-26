-- CREATE SCHEMA ... AUTHORIZATION: its elements are made by the schema's owner, and what the owner may is
-- asked for them, not the caller.
CREATE ROLE a364_own;
CREATE ROLE a364_low;
CREATE ROLE a364_maker;
GRANT a364_own TO a364_maker;
CREATE TABLE a364_ref (id int PRIMARY KEY);
CREATE FUNCTION a364_tf() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
-- Every kind of element, by a superuser for another role.
CREATE SCHEMA AUTHORIZATION a364_own
  CREATE TABLE t (id int PRIMARY KEY, s serial, v text)
  CREATE SEQUENCE q
  CREATE VIEW w AS SELECT id FROM t
  CREATE INDEX ti ON t (v)
  CREATE TRIGGER tg BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION a364_tf()
  GRANT SELECT ON t TO a364_low;
SELECT c.relname, c.relkind, pg_get_userbyid(c.relowner) AS owner, c.relacl FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
  WHERE n.nspname = 'a364_own' ORDER BY 1;
SELECT t.typname, pg_get_userbyid(t.typowner) FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace WHERE n.nspname = 'a364_own' ORDER BY 1;
SELECT d.classid::regclass, count(*), d.deptype, d.refobjid::regrole FROM pg_shdepend d WHERE d.refclassid = 'pg_authid'::regclass AND d.refobjid IN ('a364_own'::regrole, 'a364_low'::regrole)
  AND d.dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) GROUP BY 1, 3, 4 ORDER BY 1, 3, 4;
SELECT current_user, session_user;
-- The owner's rights are asked: the caller could.
CREATE SCHEMA s1 AUTHORIZATION a364_own CREATE TABLE f (id int REFERENCES a364_ref);
SELECT count(*) FROM pg_namespace WHERE nspname = 's1';
CREATE SCHEMA s1 AUTHORIZATION a364_own CREATE VIEW w AS SELECT * FROM a364_ref;
SELECT pg_get_userbyid(relowner) FROM pg_class WHERE oid = 's1.w'::regclass;
SELECT * FROM s1.w;
CREATE SCHEMA s2 AUTHORIZATION a364_own CREATE TABLE t (a int) GRANT SELECT ON public.a364_ref TO a364_low;
GRANT REFERENCES ON a364_ref TO a364_own;
CREATE SCHEMA s2 AUTHORIZATION a364_own CREATE TABLE f (id int REFERENCES a364_ref);
-- A table given in the list by default privileges of the owner, not of the caller.
ALTER DEFAULT PRIVILEGES FOR ROLE a364_own GRANT INSERT ON TABLES TO a364_low;
CREATE SCHEMA s3 AUTHORIZATION a364_own CREATE TABLE d (a int);
SELECT relacl FROM pg_class WHERE oid = 's3.d'::regclass;
-- What runs in it sees the owner as the user, and the caller after it.
CREATE FUNCTION a364_who() RETURNS text LANGUAGE sql STABLE AS 'SELECT current_user::text';
CREATE SCHEMA s4 AUTHORIZATION a364_own CREATE TABLE u (a int DEFAULT 1, b text CHECK (b <> a364_who()));
SELECT current_user;
-- One who may become the owner, and one who may not; without CREATE on the database.
DO $$BEGIN EXECUTE format('GRANT CREATE ON DATABASE %I TO a364_maker, a364_low', current_database()); END$$;
SET ROLE a364_maker;
CREATE SCHEMA m1 AUTHORIZATION a364_own CREATE TABLE t (a int);
SELECT pg_get_userbyid(relowner) FROM pg_class WHERE oid = 'm1.t'::regclass;
CREATE SCHEMA IF NOT EXISTS m1 AUTHORIZATION a364_own;
CREATE SCHEMA pg_mine AUTHORIZATION a364_own;
CREATE SCHEMA pg_catalog;
SET ROLE a364_low;
CREATE SCHEMA l1 AUTHORIZATION a364_own CREATE TABLE t (a int);
CREATE SCHEMA pg_mine AUTHORIZATION a364_own;
RESET ROLE;
-- An element that fails takes the schema along.
CREATE SCHEMA e1 AUTHORIZATION a364_own CREATE TABLE t (a int) CREATE TABLE t (b int);
SELECT count(*) FROM pg_namespace WHERE nspname = 'e1';
SELECT current_user, current_setting('search_path');
DROP SCHEMA a364_own, s1, s2, s3, s4, m1 CASCADE;
DO $$BEGIN EXECUTE format('REVOKE CREATE ON DATABASE %I FROM a364_maker, a364_low', current_database()); END$$;
DROP FUNCTION a364_who(), a364_tf();
DROP TABLE a364_ref;
DROP OWNED BY a364_own;
DROP ROLE a364_maker, a364_own, a364_low;
