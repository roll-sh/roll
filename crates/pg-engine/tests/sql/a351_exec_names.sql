-- Which table an unqualified name finds, as the search path, the role and the catalog change
-- between statements and inside them (PostgreSQL 18.6). A schema the current user may not use
-- is left out of the path. Each case changes one thing: SET / SET LOCAL search_path, SET ROLE,
-- SET SESSION AUTHORIZATION, a SECURITY DEFINER function's entry and exit (with and without its
-- own SET search_path), a table created in an earlier schema, and a schema's USAGE granted.

CREATE SCHEMA a351n_s1;
CREATE SCHEMA a351n_s2;
CREATE SCHEMA a351n_s3;
CREATE TABLE a351n_s1.t (v text);
CREATE TABLE a351n_s2.t (v text);
INSERT INTO a351n_s1.t VALUES ('s1');
INSERT INTO a351n_s2.t VALUES ('s2');
CREATE ROLE a351n_r;
GRANT USAGE ON SCHEMA a351n_s2, a351n_s3 TO a351n_r;
GRANT SELECT ON a351n_s1.t, a351n_s2.t TO a351n_r;

-- SET and SET LOCAL search_path.
SET search_path = a351n_s1;
SELECT v FROM t;
SET search_path = a351n_s2;
SELECT v FROM t;
BEGIN;
SET LOCAL search_path = a351n_s1;
SELECT v FROM t;
COMMIT;
SELECT v FROM t;

-- The role: a351n_s1 isn't usable by a351n_r.
SET search_path = a351n_s1, a351n_s2;
SELECT v FROM t;
SET ROLE a351n_r;
SELECT v FROM t;
RESET ROLE;
SELECT v FROM t;
SET SESSION AUTHORIZATION a351n_r;
SELECT v FROM t;
RESET SESSION AUTHORIZATION;
SELECT v FROM t;
BEGIN;
SET LOCAL ROLE a351n_r;
SELECT v FROM t;
ROLLBACK;
SELECT v FROM t;

-- SECURITY DEFINER: the function runs as its owner, and the caller's role comes back after it.
CREATE FUNCTION a351n_s2.def() RETURNS text LANGUAGE plpgsql SECURITY DEFINER
  AS $$ BEGIN RETURN (SELECT v FROM t); END $$;
CREATE FUNCTION a351n_s2.def_path() RETURNS text LANGUAGE plpgsql SECURITY DEFINER
  SET search_path = a351n_s1, a351n_s2 AS $$ BEGIN RETURN (SELECT v FROM t); END $$;
CREATE FUNCTION a351n_s2.inv() RETURNS text LANGUAGE plpgsql
  AS $$ BEGIN RETURN (SELECT v FROM t); END $$;
ALTER FUNCTION a351n_s2.def() OWNER TO a351n_r;
ALTER FUNCTION a351n_s2.def_path() OWNER TO a351n_r;
SELECT a351n_s2.def(), a351n_s2.inv(), (SELECT v FROM t);
SELECT a351n_s2.def_path(), (SELECT v FROM t);
SELECT v FROM t;
SET ROLE a351n_r;
SELECT a351n_s2.inv(), (SELECT v FROM t);
RESET ROLE;

-- The catalog: a table created in an earlier schema of the path, in a transaction and after
-- (a name read as a regclass, which resolves through the statement's names, too).
SET search_path = a351n_s3, a351n_s1;
SELECT v FROM t;
BEGIN;
SELECT 't'::regclass = 'a351n_s1.t'::regclass AS s1_first;
CREATE TABLE a351n_s3.t (v text);
INSERT INTO a351n_s3.t VALUES ('s3');
SELECT v FROM t;
SELECT 't'::regclass = 'a351n_s3.t'::regclass AS s3_first, 't'::regclass::text AS name;
ROLLBACK;
SELECT v FROM t;
SELECT 't'::regclass = 'a351n_s1.t'::regclass AS s1_first;
CREATE TABLE a351n_s3.t (v text);
INSERT INTO a351n_s3.t VALUES ('s3');
SELECT v FROM t;
DROP TABLE a351n_s3.t;
SELECT v FROM t;

-- The catalog: USAGE on a schema granted to the role, then revoked.
SET search_path = a351n_s1, a351n_s2;
SET ROLE a351n_r;
SELECT v FROM t;
RESET ROLE;
GRANT USAGE ON SCHEMA a351n_s1 TO a351n_r;
SET ROLE a351n_r;
SELECT v FROM t;
RESET ROLE;
REVOKE USAGE ON SCHEMA a351n_s1 FROM a351n_r;
SET ROLE a351n_r;
SELECT v FROM t;
RESET ROLE;

RESET search_path;
DROP SCHEMA a351n_s1, a351n_s2, a351n_s3 CASCADE;
DROP OWNED BY a351n_r;
DROP ROLE a351n_r;
