-- The collations of PL/pgSQL's variables: %TYPE has the column's, a record's fields have those of what it was given, NEW and OLD
-- the table's; in expressions and in statements, planned for their values (the first five runs) or for any.
CREATE DATABASE locale_plv TEMPLATE template0 ENCODING 'UTF8' LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C';
\c locale_plv
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE a (k int, n text, c text COLLATE "C", i text COLLATE ci);
INSERT INTO a VALUES (1, 'a', 'a', 'a');
CREATE TABLE lg (w text);
CREATE TYPE ct AS (x text COLLATE "C");
CREATE VIEW va AS SELECT n COLLATE "C" AS nc, i FROM a;
-- Says whose order a value goes by: 'a' = 'A' under ci, 'a' < 'B' by default, neither under "C".
CREATE FUNCTION d_type(x text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE n a.n%TYPE := 'a'; c a.c%TYPE := 'a'; c2 c%TYPE := 'a'; i a.i%TYPE := 'a'; v va.nc%TYPE := 'a'; y ct.x%TYPE := 'a'; r a.c%TYPE[] := '{a}'; o a.c%TYPE COLLATE ci := 'a'; BEGIN RETURN concat_ws(' ', x < 'B', n < 'B', c < 'B', c2 < 'B', i = 'A', v < 'B', y < 'B', r[1] < 'B', o = 'A'); END $$;
SELECT d_type(n), d_type(c) FROM a;
CREATE FUNCTION d_into() RETURNS SETOF text LANGUAGE plpgsql AS $$ DECLARE r record; s record; q CURSOR FOR SELECT n, c, i FROM a; w va; BEGIN SELECT * INTO r FROM a; RETURN NEXT concat_ws(' ', r.n < 'B', r.c < 'B', r.i = 'A'); s := r; RETURN NEXT concat_ws(' ', s.n < 'B', s.c < 'B', s.i = 'A'); SELECT i AS n, n AS c, c AS i INTO r FROM a; RETURN NEXT concat_ws(' ', r.n = 'A', r.c < 'B', r.i < 'B'); EXECUTE 'SELECT n, c, i FROM a' INTO r; RETURN NEXT concat_ws(' ', r.n < 'B', r.c < 'B', r.i = 'A'); OPEN q; FETCH q INTO r; CLOSE q; RETURN NEXT concat_ws(' ', r.n < 'B', r.c < 'B', r.i = 'A'); UPDATE a SET k = 1 RETURNING n, c, i INTO r; RETURN NEXT concat_ws(' ', r.n < 'B', r.c < 'B', r.i = 'A'); FOR r IN SELECT lower(n) COLLATE "C" AS n, lower(c) AS c, max(i) AS i FROM a GROUP BY 1, 2 LOOP RETURN NEXT concat_ws(' ', r.n < 'B', r.c < 'B', r.i = 'A'); END LOOP; SELECT r.c AS n, 'a' COLLATE ci AS c, 'a'::text AS i INTO s; RETURN NEXT concat_ws(' ', s.n < 'B', s.c = 'A', s.i < 'B'); SELECT * INTO w FROM va; RETURN NEXT concat_ws(' ', w.nc < 'B', w.i = 'A'); END $$;
SELECT * FROM d_into();
CREATE FUNCTION d_stmt() RETURNS text LANGUAGE plpgsql AS $$ DECLARE r record; w a; v a.c%TYPE := 'a'; o text; s text = ''; BEGIN SELECT * INTO r FROM a; SELECT * INTO w FROM a; FOR z IN 1..7 LOOP SELECT concat_ws(' ', count(*) FILTER (WHERE r.c < 'B'), count(*) FILTER (WHERE w.c < 'B'), count(*) FILTER (WHERE v < 'B'), count(*) FILTER (WHERE n < 'B'), count(*) FILTER (WHERE w.i = 'A')) INTO o FROM a WHERE k = 1; s := s || o || ', '; END LOOP; RETURN s; END $$;
SELECT d_stmt();
CREATE FUNCTION d_new() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO lg SELECT concat_ws(' ', NEW.n < 'B', NEW.c < 'B', NEW.i = 'A', OLD.c < 'B'); IF NEW.c < 'B' THEN INSERT INTO lg VALUES ('by default'); END IF; RETURN NEW; END $$;
CREATE TRIGGER t BEFORE UPDATE ON a FOR EACH ROW EXECUTE FUNCTION d_new();
DO $$ BEGIN FOR z IN 1..7 LOOP UPDATE a SET k = 1; END LOOP; END $$;
SELECT w, count(*) FROM lg GROUP BY w;
-- Two columns of different collations are not compared, as in a query.
DO $$ DECLARE r record; n int; BEGIN SELECT * INTO r FROM a; SELECT count(*) INTO n FROM a WHERE a.c = r.i; END $$;
DROP TRIGGER t ON a;
