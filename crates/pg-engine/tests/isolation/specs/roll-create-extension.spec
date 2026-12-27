# What another session commits while CREATE EXTENSION runs is not the extension's. The transaction's
# catalog takes in other sessions' commits at every statement and lock (Txn::follow), and the
# members were what a script statement's catalog had more than the one before it: another session's
# tables, functions and types became members, and DROP EXTENSION dropped them, rows and all.
# An event trigger holds one statement of the script on an advisory lock; what it makes itself in
# there (x_s.inside) is the extension's, in PostgreSQL too.

setup
{
  CREATE SCHEMA x_s;
  CREATE FUNCTION x_s.hold() RETURNS event_trigger LANGUAGE plpgsql AS $$
  BEGIN
    IF current_setting('x.hold', true) = 'on' AND tg_tag = 'CREATE CAST' THEN
      PERFORM set_config('x.hold', 'off', false);
      PERFORM pg_advisory_xact_lock(375);
      CREATE TABLE x_s.inside (a int);
    END IF;
  END $$;
  CREATE EVENT TRIGGER x_hold ON ddl_command_start EXECUTE FUNCTION x_s.hold();
}

teardown
{
  DROP EVENT TRIGGER x_hold;
  DROP EXTENSION IF EXISTS hstore;
  DROP SCHEMA x_s CASCADE;
}

session s1
step s1lock   { SELECT pg_advisory_lock(375); }
step s1make   { CREATE TABLE x_s.t (a int PRIMARY KEY); INSERT INTO x_s.t VALUES (1), (2); CREATE FUNCTION x_s.f() RETURNS int LANGUAGE sql AS 'SELECT 1'; CREATE TYPE x_s.e AS ENUM ('p'); CREATE VIEW x_s.v AS SELECT a FROM x_s.t; }
step s1begin  { BEGIN; }
step s1commit { COMMIT; }
step s1unlock { SELECT pg_advisory_unlock(375); }
step s1rows   { SELECT * FROM x_s.t ORDER BY 1; }
step s1drop   { DROP TABLE x_s.t CASCADE; }

session s2
setup         { SET x.hold = on; SET client_min_messages = warning; }
step s2ext    { CREATE EXTENSION hstore; }
step s2begin  { BEGIN; }
step s2commit { COMMIT; }
step s2own    { SELECT c.relname FROM pg_depend d JOIN pg_class c ON c.oid = d.objid WHERE d.classid = 'pg_class'::regclass AND d.deptype = 'e' AND c.relnamespace = 'x_s'::regnamespace
                UNION ALL SELECT p.proname FROM pg_depend d JOIN pg_proc p ON p.oid = d.objid WHERE d.classid = 'pg_proc'::regclass AND d.deptype = 'e' AND (p.pronamespace = 'x_s'::regnamespace OR p.proname = 'hstore_to_json')
                UNION ALL SELECT t.typname FROM pg_depend d JOIN pg_type t ON t.oid = d.objid WHERE d.classid = 'pg_type'::regclass AND d.deptype = 'e' AND t.typtype IN ('b', 'e') AND t.typname IN ('e', 'hstore') ORDER BY 1; }
step s2drop   { DROP EXTENSION hstore; }

permutation s1lock s2ext s1make s1unlock s2own s2drop s1rows
permutation s1lock s1begin s1make s2ext s1commit s1unlock s2own s2drop s1rows
permutation s1lock s2begin s2ext s1make s1unlock s2own s2commit s2own s1drop s2drop
