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
    FOREACH t IN ARRAY ARRAY['trg_plain', 'trg_lost'] LOOP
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
-- An AFTER trigger's row is looked at too, a statement's trigger's is not.
CREATE FUNCTION trg_f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN ROW('x'::text, 5); END $$;
CREATE TRIGGER t AFTER INSERT ON trg_plain FOR EACH ROW EXECUTE FUNCTION trg_f();
INSERT INTO trg_plain VALUES (1, 'new', '{n}');
DROP TRIGGER t ON trg_plain;
CREATE TRIGGER t BEFORE INSERT ON trg_plain FOR EACH STATEMENT EXECUTE FUNCTION trg_f();
INSERT INTO trg_plain VALUES (1, 'new', '{n}') RETURNING *;
DROP TABLE trg_plain, trg_lost, trg_domain;
DROP FUNCTION trg_f();
DROP TYPE trg_same, trg_wide;
DROP DOMAIN trg_pos;
