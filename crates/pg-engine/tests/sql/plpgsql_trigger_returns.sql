-- The row a trigger returns has the table's types, column by column. No other is stored.
CREATE DOMAIN trg_pos AS int CHECK (VALUE > 0);
CREATE TABLE trg_plain (a int, b varchar(4), c text[]);
CREATE TABLE trg_lost (x int, a int, y text, b varchar(4), c text[]);
ALTER TABLE trg_lost DROP COLUMN x, DROP COLUMN y;
CREATE TABLE trg_domain (a trg_pos, b varchar(4), c text[]);
CREATE TYPE trg_same AS (a int, b varchar(4), c text[]);
CREATE TYPE trg_wide AS (a int, b varchar(9), c text[]);
DO $$
DECLARE t text; body text; o text; d text; at text;
BEGIN
  FOREACH body IN ARRAY ARRAY[
    'BEGIN RETURN ROW(7, ''row''::varchar(4), ''{r}''::text[]); END',
    'BEGIN RETURN ROW(''x''::text, ''row''::varchar(4), ''{r}''::text[]); END',
    'BEGIN RETURN ROW(7::bigint, ''row''::varchar(4), ''{r}''::text[]); END',
    'BEGIN RETURN ROW(7, ''much too long''::text, ''{r}''::text[]); END',
    'BEGIN RETURN ROW(7, ''row''::varchar(4), ''{1}''::int[]); END',
    'BEGIN RETURN ROW(7, ''row''::varchar(4)); END',
    'DECLARE r trg_same; BEGIN r := ROW(7, ''same'', NULL); RETURN r; END',
    'DECLARE r trg_wide; BEGIN r := ROW(7, ''too long'', NULL); RETURN r; END',
    'DECLARE r trg_domain; BEGIN r := ROW(7, ''dom'', NULL); RETURN r; END',
    'DECLARE r record; BEGIN SELECT 7, ''longer''::text, NULL::text[] INTO r; RETURN r; END',
    'DECLARE r record; BEGIN r := NEW; r.b := ''rec''; RETURN r; END',
    'DECLARE r record; BEGIN SELECT NEW.* INTO r; RETURN r; END',
    'BEGIN RETURN 5; END',
    'BEGIN RETURN NULL::int; END',
    'BEGIN RETURN ARRAY[NEW]; END']
  LOOP
    RAISE NOTICE '%', body;
    EXECUTE format('CREATE FUNCTION trg_f() RETURNS trigger LANGUAGE plpgsql AS %L', body);
    FOREACH t IN ARRAY ARRAY['trg_plain', 'trg_lost', 'trg_domain'] LOOP
      EXECUTE format('CREATE TRIGGER t BEFORE INSERT ON %s FOR EACH ROW EXECUTE FUNCTION trg_f()', t);
      BEGIN
        o := NULL;
        EXECUTE format('INSERT INTO %s VALUES (1, ''new'', ''{n}'') RETURNING (a, b, c)::text', t) INTO o;
        RAISE NOTICE '  %: %', t, o;
      EXCEPTION WHEN OTHERS THEN
        GET STACKED DIAGNOSTICS d = PG_EXCEPTION_DETAIL, at = PG_EXCEPTION_CONTEXT;
        RAISE NOTICE '  %: % % [%] %', t, SQLSTATE, SQLERRM, d, split_part(at, E'\n', 1);
      END;
      EXECUTE format('DROP TRIGGER t ON %s', t);
    END LOOP;
    DROP FUNCTION trg_f();
  END LOOP;
END $$;
-- A table with a column of a domain: rows that know it, and one its CHECK refuses.
DO $$
DECLARE body text; o text;
BEGIN
  FOREACH body IN ARRAY ARRAY[
    'BEGIN RETURN ROW(7::trg_pos, ''row''::varchar(4), NULL::text[]); END',
    'BEGIN RETURN ROW(''x''::text, ''row''::varchar(4), NULL::text[]); END',
    'DECLARE r trg_domain; BEGIN r := ROW(7, ''dom'', NULL); RETURN r; END',
    'DECLARE r record; BEGIN r := NEW; r.b := ''rec''; RETURN r; END',
    'DECLARE r record; BEGIN SELECT NEW.* INTO r; RETURN r; END',
    'DECLARE r record; BEGIN SELECT NEW.a, NEW.b, NEW.c INTO r; RETURN r; END',
    'DECLARE r record; BEGIN r := NEW; r.a := -7; RETURN r; END']
  LOOP
    EXECUTE format('CREATE FUNCTION trg_f() RETURNS trigger LANGUAGE plpgsql AS %L', body);
    CREATE TRIGGER t BEFORE INSERT ON trg_domain FOR EACH ROW EXECUTE FUNCTION trg_f();
    BEGIN
      INSERT INTO trg_domain VALUES (1, 'new', '{n}') RETURNING (a, b, c)::text INTO o;
      RAISE NOTICE '% => %', body, o;
    EXCEPTION WHEN OTHERS THEN
      RAISE NOTICE '% => % %', body, SQLSTATE, SQLERRM;
    END;
    DROP TRIGGER t ON trg_domain;
    DROP FUNCTION trg_f();
  END LOOP;
END $$;
-- A function's `record` says nothing of its fields; what it returns is looked at all the same.
CREATE FUNCTION trg_rec(good bool) RETURNS record LANGUAGE plpgsql AS $$ BEGIN
  IF good THEN RETURN ROW(7, 'rec'::varchar(4), '{r}'::text[]); END IF; RETURN ROW('x'::text, 'much too long'::text, '{1}'::int[]); END $$;
CREATE FUNCTION trg_f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN trg_rec(NEW.a = 1); END $$;
CREATE TRIGGER t BEFORE INSERT ON trg_lost FOR EACH ROW EXECUTE FUNCTION trg_f();
INSERT INTO trg_lost VALUES (1, 'new', '{n}') RETURNING *;
INSERT INTO trg_lost VALUES (2, 'new', '{n}') RETURNING *;
DROP FUNCTION trg_f() CASCADE;
-- A variable that was never set is NULL: the row is left as it is.
DELETE FROM trg_lost;
INSERT INTO trg_plain VALUES (1, 'keep', NULL), (2, 'too', NULL);
INSERT INTO trg_lost SELECT * FROM trg_plain;
DO $$
DECLARE t text; body text; o text;
BEGIN
  FOREACH body IN ARRAY ARRAY[
    'DECLARE v %1$s; BEGIN RETURN v; END',
    'DECLARE v %1$s%%ROWTYPE; BEGIN NEW := v; RETURN NEW; END',
    'DECLARE v %1$s; w %1$s; BEGIN w := v; RETURN w; END',
    'DECLARE v %1$s; BEGIN IF NEW.a = 1 THEN v := NEW; END IF; RETURN v; END',
    'BEGIN FOR i IN 1..2 LOOP DECLARE v %1$s; BEGIN IF i = 2 THEN RETURN v; END IF; v := NEW; END; END LOOP; END',
    'DECLARE v %1$s; BEGIN v.b := ''part''; RETURN v; END',
    'DECLARE v %1$s; BEGIN v.b := NULL; RETURN v; END',
    'DECLARE v %1$s; BEGIN SELECT * INTO v FROM %1$s WHERE a = 99; RETURN v; END',
    'DECLARE v %1$s; BEGIN v := ROW(3, ''pad''); RETURN v; END',
    'BEGIN NEW := ROW(3, ''few''::varchar(4)); RETURN NEW; END',
    'BEGIN SELECT 3, ''many''::varchar(4), NULL::text[], 4 INTO NEW; RETURN NEW; END',
    'DECLARE v %1$s; BEGIN NEW := v; NEW.b := ''x''; RETURN NEW; END']
  LOOP
    RAISE NOTICE '%', body;
    FOREACH t IN ARRAY ARRAY['trg_plain', 'trg_lost'] LOOP
      EXECUTE format('CREATE FUNCTION trg_f() RETURNS trigger LANGUAGE plpgsql AS %L', format(body, t));
      EXECUTE format('CREATE TRIGGER t BEFORE UPDATE ON %s FOR EACH ROW EXECUTE FUNCTION trg_f()', t);
      BEGIN
        EXECUTE format('UPDATE %s SET b = ''up''', t);
        EXECUTE format('SELECT string_agg(x::text, '' '' ORDER BY a) FROM %s x', t) INTO o;
        RAISE EXCEPTION '%', o;
      EXCEPTION WHEN raise_exception THEN
        RAISE NOTICE '  %: %', t, SQLERRM;
      WHEN OTHERS THEN
        RAISE NOTICE '  %: % %', t, SQLSTATE, SQLERRM;
      END;
      DROP FUNCTION trg_f() CASCADE;
    END LOOP;
  END LOOP;
END $$;
DELETE FROM trg_plain;
-- Nor is it a row for a function that returns it, or in an expression.
CREATE TABLE trg_u (id int, old text, name text);
ALTER TABLE trg_u DROP COLUMN old;
CREATE TABLE trg_w (id int, name text);
DO $$
DECLARE t text; o text;
BEGIN
  FOREACH t IN ARRAY ARRAY['trg_u', 'trg_w'] LOOP
    EXECUTE format('INSERT INTO %s VALUES (1, ''keep me''), (2, ''me too'')', t);
    EXECUTE format('CREATE FUNCTION trg_pick(x %1$s) RETURNS %1$s LANGUAGE plpgsql AS $f$ DECLARE v %1$s; BEGIN IF x.id = 1 THEN v := x; END IF; RETURN v; END $f$', t);
    CREATE FUNCTION trg_f() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN RETURN trg_pick(NEW); END $f$;
    EXECUTE format('CREATE TRIGGER t BEFORE UPDATE ON %s FOR EACH ROW EXECUTE FUNCTION trg_f()', t);
    EXECUTE format('UPDATE %s SET name = name || ''!''', t);
    EXECUTE format('CREATE FUNCTION trg_g() RETURNS trigger LANGUAGE plpgsql AS $f$ DECLARE v %s; BEGIN IF NEW.id = 3 THEN v := NEW; v.name := ''override''; END IF; RETURN coalesce(v, NEW); END $f$', t);
    EXECUTE format('CREATE TRIGGER i BEFORE INSERT ON %s FOR EACH ROW EXECUTE FUNCTION trg_g()', t);
    EXECUTE format('INSERT INTO %s VALUES (3, ''a''), (4, ''b'')', t);
    EXECUTE format('SELECT string_agg(x::text, '' '' ORDER BY id) FROM %s x', t) INTO o;
    RAISE NOTICE '%: %', t, o;
    EXECUTE format('DROP TABLE %s CASCADE', t);
    DROP FUNCTION trg_f(), trg_g();
  END LOOP;
END $$;
-- An AFTER trigger's row is looked at too, a statement's trigger's is not.
CREATE FUNCTION trg_f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN ROW('x'::text, 5); END $$;
CREATE TRIGGER t AFTER INSERT ON trg_plain FOR EACH ROW EXECUTE FUNCTION trg_f();
INSERT INTO trg_plain VALUES (1, 'new', '{n}');
DROP TRIGGER t ON trg_plain;
CREATE TRIGGER t BEFORE INSERT ON trg_plain FOR EACH STATEMENT EXECUTE FUNCTION trg_f();
INSERT INTO trg_plain VALUES (1, 'new', '{n}') RETURNING *;
DROP TABLE trg_plain, trg_lost, trg_domain;
DROP FUNCTION trg_f(), trg_rec(bool);
DROP TYPE trg_same, trg_wide;
DROP DOMAIN trg_pos;
