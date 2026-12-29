-- A table that lost a column: its row type, table%ROWTYPE and a trigger's NEW and OLD have the columns that are left, each in its place.
CREATE TABLE lost (a int, x text, b text, c int);
INSERT INTO lost VALUES (1, 'gone', 'one', 5);
ALTER TABLE lost DROP COLUMN x;
CREATE FUNCTION lost_ret() RETURNS lost LANGUAGE plpgsql AS $$ DECLARE v lost%ROWTYPE; BEGIN SELECT * INTO v FROM lost; RETURN v; END $$;
SELECT lost_ret();
SELECT * FROM lost_ret();
CREATE FUNCTION lost_next() RETURNS SETOF lost LANGUAGE plpgsql AS $$ DECLARE v lost%ROWTYPE; BEGIN FOR v IN SELECT * FROM lost LOOP v.b := v.b || '!'; RETURN NEXT v; END LOOP; END $$;
SELECT * FROM lost_next();
CREATE TABLE lost_kept (v lost);
DO $$ DECLARE v lost%ROWTYPE; w lost; l lost[]; BEGIN SELECT * INTO v FROM lost; w := v; v := w; l[2] := v; INSERT INTO lost_kept VALUES (v); RAISE NOTICE '% % % %', v, w, l, v = w; END $$;
SELECT * FROM lost_kept;
-- Each trigger function: what it stores.
CREATE FUNCTION lost_rowtype() RETURNS trigger LANGUAGE plpgsql AS $$ DECLARE v lost%ROWTYPE; BEGIN v := NEW; v.b := 'rowtype'; NEW := v; RETURN NEW; END $$;
CREATE FUNCTION lost_named() RETURNS trigger LANGUAGE plpgsql AS $$ DECLARE v lost; BEGIN v := NEW; v.b := 'named'; RETURN v; END $$;
CREATE FUNCTION lost_record() RETURNS trigger LANGUAGE plpgsql AS $$ DECLARE v record; BEGIN v := NEW; v.b := 'record'; NEW := v; RETURN NEW; END $$;
CREATE FUNCTION lost_into() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN SELECT NEW.a, 'into', 9 INTO NEW; RETURN NEW; END $$;
CREATE FUNCTION lost_cast() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW := (NEW.a, 'cast', 9)::lost; RETURN NEW; END $$;
CREATE FUNCTION lost_field() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.b := NEW.b || ' ' || (to_json(NEW)::text) || NEW::text; RETURN NEW; END $$;
CREATE FUNCTION lost_same() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
DO $$ DECLARE f text; r lost; BEGIN FOREACH f IN ARRAY ARRAY['rowtype', 'named', 'record', 'into', 'cast', 'field', 'same'] LOOP
  EXECUTE format('CREATE TRIGGER t BEFORE INSERT ON lost FOR EACH ROW EXECUTE FUNCTION lost_%s()', f); INSERT INTO lost VALUES (2, 'in', 6) RETURNING * INTO r; RAISE NOTICE '%: %', f, r; DROP TRIGGER t ON lost; END LOOP; END $$;
SELECT * FROM lost ORDER BY a, b COLLATE "C";
DELETE FROM lost WHERE a = 2;
CREATE TABLE lost_log (op text, old lost, new lost);
CREATE FUNCTION lost_audit() RETURNS trigger LANGUAGE plpgsql AS $$ DECLARE o lost%ROWTYPE; BEGIN o := OLD; INSERT INTO lost_log VALUES (TG_OP, o, NEW); IF TG_OP = 'DELETE' THEN RETURN OLD; END IF; o.c := NEW.c + 1; RETURN o; END $$;
CREATE TRIGGER t BEFORE UPDATE OR DELETE ON lost FOR EACH ROW EXECUTE FUNCTION lost_audit();
UPDATE lost SET b = 'changed', c = 7 RETURNING *;
DELETE FROM lost RETURNING *;
SELECT * FROM lost_log;
-- One column dropped at the end, one at the front, and one added after.
CREATE TABLE lost_ends (z int, a int, b text, y int);
ALTER TABLE lost_ends DROP COLUMN z, DROP COLUMN y, ADD COLUMN d text DEFAULT 'added';
CREATE FUNCTION lost_ends_trg() RETURNS trigger LANGUAGE plpgsql AS $$ DECLARE v lost_ends%ROWTYPE; BEGIN v := NEW; v.b := v.b || '+'; v.d := v.d || '+'; NEW := v; RETURN NEW; END $$;
CREATE TRIGGER t BEFORE INSERT OR UPDATE ON lost_ends FOR EACH ROW EXECUTE FUNCTION lost_ends_trg();
INSERT INTO lost_ends VALUES (1, 'b') RETURNING *;
UPDATE lost_ends SET a = 2 RETURNING *;
SELECT * FROM lost_ends;
DROP TABLE lost_ends, lost_log, lost_kept;
DROP FUNCTION lost_ret(), lost_next(), lost_ends_trg();
DROP TABLE lost;
DROP FUNCTION lost_rowtype(), lost_named(), lost_record(), lost_into(), lost_cast(), lost_field(), lost_same(), lost_audit();
