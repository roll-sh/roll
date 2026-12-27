-- A grant option isn't granted back to whom the grantor has it from (check_circularity): the owner's REVOKE wouldn't
-- reach it. On every kind of object, by a role itself and by a ring; what counts are the options the grantor has otherwise.
CREATE ROLE regress_gc_ann;
CREATE ROLE regress_gc_bob;
CREATE ROLE regress_gc_car;
CREATE ROLE regress_gc_vow;
CREATE ROLE regress_gc_grp;
CREATE FUNCTION gc_kind(what text, rights text) RETURNS TABLE(step text, answer text) LANGUAGE plpgsql AS $$
DECLARE s text[];
BEGIN
  FOREACH s SLICE 1 IN ARRAY ARRAY[['ann', 'GRANT %s ON %s TO regress_gc_bob WITH GRANT OPTION'], ['bob', 'GRANT %s ON %s TO regress_gc_bob WITH GRANT OPTION'], ['bob', 'GRANT %s ON %s TO regress_gc_bob'],
      ['bob', 'GRANT %s ON %s TO regress_gc_car WITH GRANT OPTION'], ['car', 'GRANT %s ON %s TO regress_gc_bob WITH GRANT OPTION'], ['car', 'GRANT %s ON %s TO regress_gc_ann WITH GRANT OPTION'],
      ['car', 'GRANT %s ON %s TO regress_gc_vow, regress_gc_bob WITH GRANT OPTION'], ['ann', 'REVOKE %s ON %s FROM regress_gc_bob'], ['ann', 'REVOKE %s ON %s FROM regress_gc_bob CASCADE'], ['bob', 'GRANT %s ON %s TO regress_gc_vow']] LOOP
    step := s[1] || ': ' || split_part(s[2], ' ', 1);
    BEGIN
      EXECUTE 'SET LOCAL ROLE regress_gc_' || s[1];
      EXECUTE format(s[2], rights, what);
      answer := 'ok';
    EXCEPTION WHEN OTHERS THEN answer := SQLSTATE || ' ' || SQLERRM;
    END;
    RETURN NEXT;
  END LOOP;
  RESET ROLE;
END $$;
SET client_min_messages = error;
CREATE TABLE gc_t(a int, b int); ALTER TABLE gc_t OWNER TO regress_gc_ann;
SELECT * FROM gc_kind('TABLE gc_t', 'SELECT, INSERT'); SELECT relacl FROM pg_class WHERE relname = 'gc_t';
SELECT * FROM gc_kind('TABLE gc_t', 'SELECT (a), UPDATE (a)'); SELECT attacl FROM pg_attribute WHERE attrelid = 'gc_t'::regclass AND attname = 'a';
CREATE SEQUENCE gc_s; ALTER SEQUENCE gc_s OWNER TO regress_gc_ann;
SELECT * FROM gc_kind('SEQUENCE gc_s', 'USAGE'); SELECT relacl FROM pg_class WHERE relname = 'gc_s';
CREATE SCHEMA gc_n; ALTER SCHEMA gc_n OWNER TO regress_gc_ann;
SELECT * FROM gc_kind('SCHEMA gc_n', 'ALL'); SELECT nspacl FROM pg_namespace WHERE nspname = 'gc_n';
CREATE FUNCTION gc_f() RETURNS int LANGUAGE sql AS 'SELECT 1'; ALTER FUNCTION gc_f() OWNER TO regress_gc_ann;
SELECT * FROM gc_kind('FUNCTION gc_f()', 'ALL'); SELECT proacl FROM pg_proc WHERE proname = 'gc_f';
CREATE DOMAIN gc_d AS int; ALTER DOMAIN gc_d OWNER TO regress_gc_ann;
SELECT * FROM gc_kind('TYPE gc_d', 'ALL'); SELECT typacl FROM pg_type WHERE typname = 'gc_d';
CREATE FOREIGN DATA WRAPPER gc_w; GRANT USAGE ON FOREIGN DATA WRAPPER gc_w TO regress_gc_ann;
CREATE SERVER gc_v FOREIGN DATA WRAPPER gc_w; ALTER SERVER gc_v OWNER TO regress_gc_ann;
SELECT * FROM gc_kind('FOREIGN SERVER gc_v', 'ALL'); SELECT srvacl FROM pg_foreign_server WHERE srvname = 'gc_v';
SELECT lo_create(36470); ALTER LARGE OBJECT 36470 OWNER TO regress_gc_ann;
SELECT * FROM gc_kind('LARGE OBJECT 36470', 'ALL'); SELECT lomacl FROM pg_largeobject_metadata WHERE oid = 36470;
-- An option on the whole table isn't one on the column's own list.
SET ROLE regress_gc_ann; GRANT SELECT ON gc_t TO regress_gc_bob WITH GRANT OPTION;
SET ROLE regress_gc_bob; GRANT SELECT (b) ON gc_t TO regress_gc_car WITH GRANT OPTION; GRANT SELECT (b) ON gc_t TO regress_gc_car;
SET ROLE regress_gc_car; GRANT SELECT (b) ON gc_t TO regress_gc_vow; RESET ROLE;
SELECT relacl, (SELECT attacl FROM pg_attribute WHERE attrelid = c.oid AND attname = 'b') FROM pg_class c WHERE relname = 'gc_t';
-- As a member of a role that has it, of the owner, and for some of the rights only.
CREATE TABLE gc_u(a int); ALTER TABLE gc_u OWNER TO regress_gc_ann; GRANT regress_gc_grp TO regress_gc_bob;
SET ROLE regress_gc_ann; GRANT SELECT, UPDATE ON gc_u TO regress_gc_bob WITH GRANT OPTION; GRANT SELECT ON gc_u TO regress_gc_grp WITH GRANT OPTION; GRANT UPDATE ON gc_u TO regress_gc_car WITH GRANT OPTION;
SET ROLE regress_gc_bob; GRANT SELECT, UPDATE ON gc_u TO regress_gc_bob WITH GRANT OPTION; GRANT SELECT ON gc_u TO regress_gc_bob WITH GRANT OPTION; GRANT SELECT, UPDATE ON gc_u TO regress_gc_car, regress_gc_ann WITH GRANT OPTION;
SET ROLE regress_gc_car; GRANT SELECT, UPDATE ON gc_u TO regress_gc_bob WITH GRANT OPTION; GRANT UPDATE ON gc_u TO regress_gc_bob WITH GRANT OPTION; GRANT SELECT ON gc_u TO regress_gc_vow WITH GRANT OPTION; RESET ROLE;
SELECT relacl FROM pg_class WHERE relname = 'gc_u';
SET ROLE regress_gc_ann; REVOKE SELECT ON gc_u FROM regress_gc_bob; RESET ROLE; SELECT relacl FROM pg_class WHERE relname = 'gc_u';
SET ROLE regress_gc_ann; REVOKE SELECT ON gc_u FROM regress_gc_grp; REVOKE ALL ON gc_u FROM regress_gc_car; REVOKE ALL ON gc_u FROM regress_gc_car CASCADE; RESET ROLE; SELECT relacl FROM pg_class WHERE relname = 'gc_u';
CREATE TABLE gc_o(a int); ALTER TABLE gc_o OWNER TO regress_gc_ann; GRANT regress_gc_ann TO regress_gc_vow;
SET ROLE regress_gc_ann; GRANT SELECT ON gc_o TO regress_gc_bob, regress_gc_vow WITH GRANT OPTION; SET ROLE regress_gc_bob; GRANT SELECT ON gc_o TO regress_gc_vow WITH GRANT OPTION;
SET ROLE regress_gc_vow; GRANT SELECT ON gc_o TO regress_gc_bob WITH GRANT OPTION; SET ROLE regress_gc_ann; REVOKE ALL ON gc_o FROM regress_gc_bob; REVOKE ALL ON gc_o FROM regress_gc_vow; RESET ROLE;
SELECT relacl FROM pg_class WHERE relname = 'gc_o';
-- What a role granted while it had the option, as a member since and then no more, counts for who has it from there.
CREATE TABLE gc_b(a int); ALTER TABLE gc_b OWNER TO regress_gc_ann;
SET ROLE regress_gc_ann; GRANT SELECT ON gc_b TO regress_gc_bob, regress_gc_grp, regress_gc_car WITH GRANT OPTION;
SET ROLE regress_gc_bob; GRANT SELECT ON gc_b TO regress_gc_car WITH GRANT OPTION; SET ROLE regress_gc_car; GRANT SELECT ON gc_b TO regress_gc_vow;
SET ROLE regress_gc_ann; REVOKE ALL ON gc_b FROM regress_gc_bob; RESET ROLE; REVOKE regress_gc_grp FROM regress_gc_bob;
SET ROLE regress_gc_ann; REVOKE ALL ON gc_b FROM regress_gc_car; RESET ROLE; SELECT relacl FROM pg_class WHERE relname = 'gc_b';
-- A REVOKE on a relation goes on to its columns: by who has a right there, or on another column, or none at all.
RESET client_min_messages;
SET ROLE regress_gc_ann; GRANT SELECT (a), SELECT (b) ON gc_t TO regress_gc_vow; GRANT UPDATE ON gc_t TO regress_gc_car WITH GRANT OPTION; GRANT USAGE ON SEQUENCE gc_s TO regress_gc_car WITH GRANT OPTION;
SET ROLE regress_gc_car; REVOKE SELECT ON gc_t FROM regress_gc_vow; REVOKE UPDATE ON SEQUENCE gc_s FROM regress_gc_vow; REVOKE ALL ON gc_t FROM regress_gc_vow; GRANT ALL (a) ON gc_t TO regress_gc_vow;
SET ROLE regress_gc_grp; REVOKE SELECT ON gc_t FROM regress_gc_vow; RESET ROLE; SELECT attname, attacl FROM pg_attribute WHERE attrelid = 'gc_t'::regclass AND attacl IS NOT NULL ORDER BY attnum;
SET ROLE regress_gc_ann; REVOKE SELECT ON gc_t FROM regress_gc_vow; RESET ROLE; SELECT attname, attacl FROM pg_attribute WHERE attrelid = 'gc_t'::regclass AND attacl IS NOT NULL ORDER BY attnum;
-- DROP OWNED takes what a role's grant options gave others, of a large object too.
SET ROLE regress_gc_ann; GRANT SELECT ON LARGE OBJECT 36470 TO regress_gc_bob WITH GRANT OPTION; SET ROLE regress_gc_bob; GRANT SELECT ON LARGE OBJECT 36470 TO regress_gc_car WITH GRANT OPTION;
SET ROLE regress_gc_car; GRANT SELECT ON LARGE OBJECT 36470 TO regress_gc_vow; RESET ROLE; DROP OWNED BY regress_gc_bob; SELECT lomacl FROM pg_largeobject_metadata WHERE oid = 36470;
SELECT lo_unlink(36470);
DROP TABLE gc_t, gc_u, gc_o, gc_b; DROP SEQUENCE gc_s; DROP SCHEMA gc_n; DROP FUNCTION gc_f(), gc_kind(text, text); DROP DOMAIN gc_d; DROP FOREIGN DATA WRAPPER gc_w CASCADE;
DROP ROLE regress_gc_ann, regress_gc_bob, regress_gc_car, regress_gc_vow, regress_gc_grp;
