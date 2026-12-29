-- A constant assigned to a PL/pgSQL variable too short for it is refused, not cut.
DO $$ DECLARE v varchar(3); BEGIN v := 'abcdef'; RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v varchar(3) := 'abcdef'; BEGIN RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v varchar(3); BEGIN v := 'abcdef'::text; RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v varchar(3); BEGIN v := 'abcdef'::varchar(6); RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v varchar(3); BEGIN v := repeat('x', 5); RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v varchar(3); BEGIN v := 123456; RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v char(3); BEGIN v := 'abcdef'; RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v bit(3); BEGIN v := B'10101'; RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v bit(3) := B'10'; BEGIN RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v varbit(3); BEGIN v := B'10101'; RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v varchar(3)[] := ARRAY['ab', 'abcdef']; BEGIN RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v varchar(3)[]; BEGIN v[2] := 'abcdef'; RAISE NOTICE 'got [%]', v; END $$;
DO $$ DECLARE v numeric(4,2); BEGIN v := 123.456; RAISE NOTICE 'got [%]', v; END $$;
-- (Refused where it runs: caught there, or never reached.)
DO $$ DECLARE v varchar(3) := 'old'; BEGIN BEGIN v := 'abcdef'; EXCEPTION WHEN string_data_right_truncation THEN RAISE NOTICE 'still %', v; END; END $$;
-- A condition's name catches every code it has, and names errors alone.
DO $$ BEGIN RAISE string_data_right_truncation; EXCEPTION WHEN SQLSTATE '22001' THEN RAISE NOTICE 'caught %', SQLSTATE; END $$;
DO $$ BEGIN RAISE SQLSTATE '39004'; EXCEPTION WHEN null_value_not_allowed THEN RAISE NOTICE 'caught %', SQLSTATE; END $$;
DO $$ BEGIN RAISE SQLSTATE '38004'; EXCEPTION WHEN reading_sql_data_not_permitted THEN RAISE NOTICE 'caught %', SQLSTATE; END $$;
DO $$ BEGIN RAISE SQLSTATE '01004'; EXCEPTION WHEN string_data_right_truncation THEN RAISE NOTICE 'caught %', SQLSTATE; END $$;
DO $$ BEGIN NULL; EXCEPTION WHEN no_data THEN NULL; END $$;
DO $$ BEGIN RAISE warning USING MESSAGE = 'a warning'; END $$;
DO $$ BEGIN RAISE EXCEPTION USING ERRCODE = 'deprecated_feature'; END $$;
DO $$ DECLARE v varchar(3) := 'old'; BEGIN IF v = 'new' THEN v := 'abcdef'; END IF; RAISE NOTICE 'got [%]', v; END $$;
-- What fits is stored: spaces past the length go, an explicit cast cuts.
DO $$ DECLARE v varchar(3) := 'abc   '; c char(3) := 'ab     '; BEGIN RAISE NOTICE '[%] [%]', v, c; END $$;
DO $$ DECLARE v varchar(3); b bit(3); BEGIN v := 'abcdef'::varchar(3); b := B'10101'::bit(3); RAISE NOTICE '[%] [%]', v, b; END $$;
-- A record's field, a column's type, and a trigger's row.
CREATE TABLE fit (a varchar(3), b char(2));
DO $$ DECLARE r fit; BEGIN r.a := 'abcdef'; RAISE NOTICE 'got [%]', r; END $$;
DO $$ DECLARE r fit%ROWTYPE; BEGIN r.b := 'abc'; RAISE NOTICE 'got [%]', r; END $$;
DO $$ DECLARE v fit.a%TYPE; BEGIN v := 'abcdef'; RAISE NOTICE 'got [%]', v; END $$;
CREATE FUNCTION fit_long() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.a := 'abcdef'; RETURN NEW; END $$;
CREATE TRIGGER fit_long BEFORE INSERT ON fit FOR EACH ROW EXECUTE FUNCTION fit_long();
INSERT INTO fit VALUES ('x', 'y');
SELECT count(*) FROM fit;
-- A trigger's OLD, and NEW on an update; a value that fits goes in.
ALTER TABLE fit DISABLE TRIGGER fit_long;
INSERT INTO fit VALUES ('abc', 'xy');
CREATE FUNCTION fit_change() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN OLD.a := 'abcdef'; RETURN OLD; END IF;
  IF NEW.b = 'no' THEN NEW.a := 'abcd'; ELSE NEW.a := 'new'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER fit_change BEFORE UPDATE OR DELETE ON fit FOR EACH ROW EXECUTE FUNCTION fit_change();
UPDATE fit SET b = 'no';
UPDATE fit SET b = 'ok';
DELETE FROM fit;
SELECT * FROM fit;
-- From a variable, a parameter, and through INTO: refused before, and still.
CREATE FUNCTION fit_param(x text, k int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE v varchar(3); c char(3); a varchar(3)[]; f fit; y text := x;
BEGIN
  CASE k
    WHEN 1 THEN v := x;
    WHEN 2 THEN c := y;
    WHEN 3 THEN a := ARRAY[x];
    WHEN 4 THEN a[1] := y;
    WHEN 5 THEN f.a := x;
    WHEN 6 THEN SELECT x INTO v;
    WHEN 7 THEN SELECT y, 'x' INTO f;
    WHEN 8 THEN EXECUTE 'SELECT $1' INTO c USING x;
    WHEN 9 THEN FOR v IN SELECT x LOOP NULL; END LOOP;
  END CASE;
  RETURN concat_ws('|', v, '[' || c || ']', a, CASE WHEN k IN (5, 7) THEN f::text END);
END $$;
DO $$ DECLARE r text; BEGIN
  FOR k IN 1..9 LOOP
    RAISE NOTICE '% fits: %', k, fit_param('abc', k);
    BEGIN r := fit_param('abcdef', k); RAISE NOTICE '% stored %', k, r; EXCEPTION WHEN OTHERS THEN RAISE NOTICE '% refused: % %', k, SQLSTATE, SQLERRM; END;
  END LOOP;
END $$;
DO $$ DECLARE w bit varying := B'10101'; b bit(3); BEGIN b := w; RAISE NOTICE 'got [%]', b; END $$;
DO $$ DECLARE w bit varying := B'10101'; b varbit(3); BEGIN b := w; RAISE NOTICE 'got [%]', b; END $$;
DO $$ DECLARE w bit varying := B'101'; b bit(3); c varbit(3); BEGIN b := w; c := w; RAISE NOTICE 'got [%] [%]', b, c; END $$;
DO $$ DECLARE a char(3)[] := ARRAY['abcd']; BEGIN RAISE NOTICE 'got [%]', a; END $$;
DO $$ DECLARE a bit(3)[] := ARRAY[B'10101']; BEGIN RAISE NOTICE 'got [%]', a; END $$;
DO $$ DECLARE a varbit(3)[]; BEGIN a := ARRAY[B'10101']; RAISE NOTICE 'got [%]', a; END $$;
DO $$ DECLARE a varchar(3)[] := ARRAY['ab', 'abc']; b char(3)[] := ARRAY['ab']; c bit(3)[] := ARRAY[B'101']; d varbit(3)[] := ARRAY[B'1']; BEGIN RAISE NOTICE '% % % %', a, b, c, d; END $$;
DROP FUNCTION fit_param(text, int);
-- Types without an assignment cast go through text.
DO $$ DECLARE i int; b boolean; d date; t text; BEGIN i := '42'::text; b := 'yes'::text; d := '2020-02-03'::text; t := 7; RAISE NOTICE '% % % %', i, b, d, t; END $$;
DO $$ DECLARE i int; BEGIN i := 'x1'::text; RAISE NOTICE 'got [%]', i; END $$;
DO $$ DECLARE i int; BEGIN i := true; RAISE NOTICE 'got [%]', i; END $$;
DO $$ DECLARE b bit(4); BEGIN b := 5; RAISE NOTICE 'got [%]', b; END $$;
DO $$ DECLARE v int[]; BEGIN v := '{1,2}'::text; RAISE NOTICE 'got [%]', v; END $$;
-- From a variable, as a default, through INTO and as a result alike.
DO $$ DECLARE f boolean := true; i int; BEGIN i := f; RAISE NOTICE 'got [%]', i; END $$;
DO $$ DECLARE i int := true; BEGIN RAISE NOTICE 'got [%]', i; END $$;
DO $$ DECLARE i int; BEGIN SELECT true INTO i; RAISE NOTICE 'got [%]', i; END $$;
DO $$ DECLARE x bytea; y bytea; n int := 5; BEGIN x := 5; y := n; RAISE NOTICE '% %', x, y; END $$;
DO $$ DECLARE x bytea; BEGIN SELECT 5 INTO x; RAISE NOTICE '%', x; END $$;
DO $$ DECLARE i int; c "char"; BEGIN i := B'0101'; c := 5; RAISE NOTICE '% %', i, c; END $$;
DO $$ DECLARE d date; r int4range; j jsonb; BEGIN j := 7; d := '"x"'::jsonb; END $$;
DO $$ DECLARE j jsonb; k json; BEGIN j := 7; k := true; RAISE NOTICE '% %', j, k; END $$;
DO $$ DECLARE a text[]; BEGIN a := ARRAY[1, 2]; RAISE NOTICE '%', a; END $$;
DO $$ DECLARE i int; BEGIN i := (SELECT max(x) FROM (VALUES ('12'::text)) v(x)); RAISE NOTICE 'got [%]', i; END $$;
DO $$ DECLARE i int := 1; BEGIN i := NULL::date; RAISE NOTICE 'got [%]', i; END $$;
CREATE FUNCTION fit_int() RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN true; END $$;
SELECT fit_int();
CREATE FUNCTION fit_short() RETURNS varchar(3) LANGUAGE plpgsql AS $$ BEGIN RETURN 'abcdef'; END $$;
SELECT fit_short();
DO $$ DECLARE r fit; BEGIN r := ROW('abcdef', 'x'); RAISE NOTICE 'got [%]', r; END $$;
DO $$ DECLARE r fit; BEGIN SELECT 1234, 'x' INTO r; RAISE NOTICE 'got [%]', r; END $$;
DO $$ DECLARE r fit; BEGIN r := ROW(true, 5); RAISE NOTICE 'got [%]', r; END $$;
-- Read without the type's modifier, which is applied to the value then: an interval's fields.
DO $$ DECLARE d interval day; y interval year := '5'; h interval hour to minute; s interval second(1); n int := 5; BEGIN d := 5; h := '3:04:05'::text; SELECT 5.678 INTO s; RAISE NOTICE '% % % %', d, y, h, s; d := n; h := '90 min'; y := '5'; RAISE NOTICE '% % %', d, h, y; END $$;
DO $$ DECLARE a time(0) := '03:04:05.6'::text; b timestamp(0); c numeric(4,1)[]; BEGIN b := '2020-01-01 00:00:00.5'::text; c := '{12.25}'::text; RAISE NOTICE '% % %', a, b, c; END $$;
-- An expression is evaluated once, whatever its conversion says.
CREATE FUNCTION fit_said(i int) RETURNS text LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'said %', i; RETURN CASE WHEN i < 0 THEN 'x' ELSE i::text END; END $$;
DO $$ DECLARE v int := fit_said(3); BEGIN RAISE NOTICE '%', v; END $$;
DO $$ DECLARE v int := fit_said(-1); BEGIN RAISE NOTICE '%', v; END $$;
DO $$ BEGIN IF fit_said(-2) THEN NULL; END IF; END $$;
DO $$ BEGIN FOR i IN 1..fit_said(-3) LOOP NULL; END LOOP; END $$;
DO $$ DECLARE r fit; BEGIN r := ROW(fit_said(12345), 'x'); END $$;
DO $$ DECLARE v int; BEGIN v := fit_said(-4); END $$;
CREATE FUNCTION fit_fails(i int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE NOTICE 'dividing by %', i; RETURN 1 / i; END $$;
DO $$ DECLARE v int := fit_fails(0); BEGIN NULL; END $$;
DO $$ BEGIN IF fit_fails(0) = 1 THEN NULL; END IF; END $$;
DO $$ DECLARE v text; BEGIN v := fit_fails(0); END $$;
-- A record takes only composite values.
DO $$ DECLARE r record := 5; BEGIN RAISE NOTICE '%', r; END $$;
DO $$ DECLARE r fit := '(a,b)'; BEGIN RAISE NOTICE '%', r; END $$;
DO $$ DECLARE r fit := NULL; s record := NULL; t fit%ROWTYPE := ROW('a'); BEGIN RAISE NOTICE '% %', r, t; END $$;
DO $$ DECLARE r record; BEGIN r := 5; RAISE NOTICE '%', r; END $$;
DO $$ DECLARE r fit; BEGIN r := '(a,b)'::text; RAISE NOTICE '%', r; END $$;
DROP FUNCTION fit_said(int), fit_fails(int);
DROP FUNCTION fit_int();
DROP FUNCTION fit_short();
DROP TABLE fit CASCADE;
DROP FUNCTION fit_long();
DROP FUNCTION fit_change();
