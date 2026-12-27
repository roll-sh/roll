-- A PL/pgSQL function is compiled once in a session, as it is created or first called: the types it declares are those of then.
CREATE SCHEMA once_a;
CREATE SCHEMA once_b;
CREATE TYPE once_a.ty AS ENUM ('x', 'a');
CREATE TYPE once_b.ty AS ENUM ('x', 'b');
CREATE FUNCTION once_of(oid) RETURNS text LANGUAGE sql AS $$ SELECT n.nspname::text FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace WHERE t.oid = $1 $$;
SET search_path = public, once_a;
CREATE FUNCTION once_f() RETURNS text LANGUAGE plpgsql AS $$ DECLARE v ty := 'x'; BEGIN RETURN once_of(pg_typeof(v)); END $$;
SET search_path = public, once_b;
SELECT once_f();
-- Another function of the same body is compiled for itself; one altered or replaced, anew.
CREATE FUNCTION once_g() RETURNS text LANGUAGE plpgsql AS $$ DECLARE v ty := 'x'; BEGIN RETURN once_of(pg_typeof(v)); END $$;
SELECT once_g(), once_f();
ALTER FUNCTION once_f() COST 7;
SELECT once_f();
-- A cursor's argument, a block inside, a DO block that changes the path.
SET search_path = public, once_a;
CREATE FUNCTION once_c(inner_block boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE c CURSOR (p ty) FOR SELECT once_of(pg_typeof(p)); r text;
BEGIN
  IF inner_block THEN DECLARE v ty[]; BEGIN v := '{x}'; RETURN once_of(pg_typeof(v[1])); END; END IF;
  OPEN c('x'); FETCH c INTO r; CLOSE c; RETURN r;
END $$;
SET search_path = public, once_b;
SELECT once_c(false), once_c(true);
DO $$ BEGIN SET LOCAL search_path = public, once_a; DECLARE v ty; BEGIN RAISE NOTICE '%', once_of(pg_typeof(v)); END; END $$;
-- A type renamed is followed, a value added to it is known; so is a column added to a table.
CREATE FUNCTION once_v(t text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE v once_a.ty := t; BEGIN RETURN v; END $$;
SELECT once_v('x');
ALTER TYPE once_a.ty RENAME TO renamed;
ALTER TYPE once_a.renamed ADD VALUE 'new';
SELECT once_v('new');
CREATE TABLE once_t (a int);
CREATE FUNCTION once_r() RETURNS text LANGUAGE plpgsql AS $$ DECLARE r once_t%ROWTYPE; s once_t; c once_t.a%TYPE; BEGIN r.a := 1; s.a := 2; RETURN concat_ws(' ', r, s, pg_typeof(c)); END $$;
SELECT once_r();
ALTER TABLE once_t ADD b text;
ALTER TABLE once_t ALTER a TYPE bigint;
SELECT once_r();
-- A domain's new constraint holds; a polymorphic function is compiled for each type.
CREATE DOMAIN once_d AS int;
CREATE FUNCTION once_dom() RETURNS int LANGUAGE plpgsql AS $$ DECLARE v once_d; BEGIN v := 5; RETURN v; END $$;
SELECT once_dom();
ALTER DOMAIN once_d ADD CONSTRAINT small CHECK (value < 3);
SELECT once_dom();
CREATE FUNCTION once_p(a anyelement) RETURNS text LANGUAGE plpgsql AS $$ DECLARE v a%TYPE := a; BEGIN RETURN pg_typeof(v); END $$;
SELECT once_p(1), once_p('x'::text), once_p('{1}'::int[]), once_p(2);
-- plpgsql.variable_conflict and its signature are those of its compile.
SET search_path = public;
INSERT INTO once_t VALUES (9, 'x');
SET plpgsql.variable_conflict = use_column;
CREATE FUNCTION once_x() RETURNS bigint LANGUAGE plpgsql AS $$ DECLARE a bigint := 1; BEGIN RETURN (SELECT a FROM once_t); END $$;
SET plpgsql.variable_conflict = use_variable;
SELECT once_x();
CREATE OR REPLACE FUNCTION once_x() RETURNS bigint LANGUAGE plpgsql AS $$ DECLARE a bigint := 1; BEGIN RETURN (SELECT a FROM once_t); END $$;
SELECT once_x();
RESET plpgsql.variable_conflict;
CREATE FUNCTION once_a.sig(t once_t) RETURNS text LANGUAGE plpgsql AS $$ DECLARE c text; BEGIN GET DIAGNOSTICS c = PG_CONTEXT; RETURN c; END $$;
SELECT once_a.sig(NULL);
SET search_path = once_a, pg_catalog;
SELECT once_a.sig(NULL);
ALTER FUNCTION once_a.sig COST 5;
SELECT once_a.sig(NULL);
RESET search_path;
-- plpgsql.extra_errors is read at each statement: the function may set it itself.
CREATE FUNCTION once_many() RETURNS int LANGUAGE plpgsql AS $$ DECLARE v int; BEGIN SET LOCAL plpgsql.extra_errors = 'too_many_rows'; SELECT g INTO v FROM generate_series(1, 2) g; RETURN v; END $$;
SELECT once_many();
SET plpgsql.extra_errors = 'strict_multi_assignment';
CREATE FUNCTION once_multi() RETURNS int LANGUAGE plpgsql AS $$ DECLARE v int; BEGIN SET LOCAL plpgsql.extra_errors = 'none'; SELECT 1, 2 INTO v; RETURN v; END $$;
SELECT once_multi();
RESET plpgsql.extra_errors;
-- A function made again after a rollback is another one.
BEGIN;
CREATE FUNCTION once_back() RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN 'first'; END $$;
SELECT once_back();
ROLLBACK;
CREATE FUNCTION once_back() RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN 'second'; END $$;
SELECT once_back();
-- A table replaced under its name: the function's row type is the new one's, whatever the old one is called now. Its columns are in another order.
CREATE TABLE once_mail (id int, email text, name text);
INSERT INTO once_mail VALUES (1, 'email 1', 'name 1');
CREATE FUNCTION once_mail_of() RETURNS text LANGUAGE plpgsql AS $$ DECLARE r once_mail%ROWTYPE; BEGIN SELECT * INTO r FROM once_mail; RETURN r.email; END $$;
CREATE FUNCTION once_mail_plain() RETURNS text LANGUAGE plpgsql AS $$ DECLARE r public.once_mail; BEGIN SELECT * INTO r FROM once_mail; RETURN r.email; END $$;
SELECT once_mail_of(), once_mail_plain();
BEGIN;
CREATE TABLE once_mail_new (id int, name text, email text);
INSERT INTO once_mail_new VALUES (1, 'name 2', 'email 2');
ALTER TABLE once_mail RENAME TO once_mail_old;
ALTER TABLE once_mail_new RENAME TO once_mail;
COMMIT;
SELECT once_mail_of(), once_mail_plain();
ALTER TABLE once_mail SET SCHEMA once_a;
CREATE TABLE once_mail (email text, name text, id int);
INSERT INTO once_mail VALUES ('email 3', 'name 3', 1);
SELECT once_mail_of(), once_mail_plain();
ALTER TABLE once_mail DROP name;
SELECT once_mail_of(), once_mail_plain();
ALTER TABLE once_mail RENAME TO once_mail_gone;
CREATE FUNCTION once_mail_row() RETURNS text LANGUAGE plpgsql AS $$ DECLARE r once_mail_gone%ROWTYPE; BEGIN RETURN pg_typeof(r); END $$;
SELECT once_mail_row();
-- What the validator compiled is the function while its pg_proc row is that one.
CREATE TYPE once_a.kind AS ENUM ('a');
CREATE TYPE once_b.kind AS ENUM ('b');
SET search_path = once_a, public;
CREATE FUNCTION public.once_kind() RETURNS oid LANGUAGE plpgsql AS $$ DECLARE v kind; BEGIN RETURN pg_typeof(v)::oid; END $$;
SET search_path = once_b, public;
SELECT public.once_kind() = 'once_a.kind'::regtype AS a;
ALTER FUNCTION public.once_kind() COST 7;
SELECT public.once_kind() = 'once_b.kind'::regtype AS b;
SET search_path = once_a, public;
SELECT public.once_kind() = 'once_b.kind'::regtype AS b;
REVOKE EXECUTE ON FUNCTION public.once_kind() FROM PUBLIC;
SELECT public.once_kind() = 'once_a.kind'::regtype AS a;
CREATE OR REPLACE FUNCTION public.once_kind() RETURNS oid LANGUAGE plpgsql AS $$ DECLARE v kind; BEGIN RETURN pg_typeof(v)::oid; END $$;
ALTER FUNCTION public.once_kind() COST 8;
SET search_path = once_b, public;
SELECT public.once_kind() = 'once_b.kind'::regtype AS b;
-- A function is compiled for each trigger, input collation and set of argument types.
CREATE FUNCTION public.once_poly(anyelement) RETURNS text LANGUAGE plpgsql AS $$ DECLARE v kind; BEGIN RETURN (SELECT nspname FROM pg_type t JOIN pg_namespace n ON n.oid = typnamespace WHERE t.oid = pg_typeof(v)::oid); END $$;
CREATE FUNCTION public.once_coll(text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE v kind; BEGIN RETURN (SELECT nspname FROM pg_type t JOIN pg_namespace n ON n.oid = typnamespace WHERE t.oid = pg_typeof(v)::oid); END $$;
CREATE FUNCTION public.once_trg() RETURNS trigger LANGUAGE plpgsql AS $$ DECLARE v kind; BEGIN NEW.t := (SELECT nspname FROM pg_type t JOIN pg_namespace n ON n.oid = typnamespace WHERE t.oid = pg_typeof(v)::oid); RETURN NEW; END $$;
CREATE TABLE public.once_one (t text);
CREATE TABLE public.once_two (t text);
CREATE TRIGGER trg BEFORE INSERT ON once_one FOR EACH ROW EXECUTE FUNCTION once_trg();
CREATE TRIGGER trg BEFORE INSERT ON once_two FOR EACH ROW EXECUTE FUNCTION once_trg();
SET search_path = once_a, once_b, public;
SELECT once_poly(1), once_poly('x'::text), once_coll('x' COLLATE "C");
INSERT INTO once_one VALUES (NULL) RETURNING t;
SET search_path = once_b, public;
SELECT once_poly(1), once_poly('x'::text), once_poly(1.5), once_coll('x' COLLATE "C"), once_coll('x');
INSERT INTO once_two VALUES (NULL) RETURNING t;
INSERT INTO once_one VALUES (NULL) RETURNING t;
RESET search_path;
DROP TABLE once_one, once_two, once_mail_old, once_mail_gone;
DROP FUNCTION once_mail_of(), once_mail_plain(), once_mail_row(), once_kind(), once_poly(anyelement), once_coll(text), once_trg();
SET client_min_messages = warning;
DROP FUNCTION once_f(), once_g(), once_c(boolean), once_v(text), once_r(), once_dom(), once_p(anyelement), once_x(), once_a.sig(once_t), once_many(), once_multi(), once_back(), once_of(oid);
DROP TABLE once_t;
DROP DOMAIN once_d;
DROP SCHEMA once_a, once_b CASCADE;
