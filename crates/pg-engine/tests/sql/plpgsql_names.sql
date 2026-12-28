-- What two names are: a field of the innermost record of the first name, before a variable of a block or function called so.
CREATE TYPE names_rec AS (i int, k int);
DO $$ <<v>> DECLARE i int := 1; BEGIN DECLARE v names_rec; BEGIN v.i := 5; RAISE NOTICE '% %', v.i, i; END; RAISE NOTICE '%', v.i; END $$;
DO $$ <<v>> DECLARE i int := 1; BEGIN DECLARE v names_rec := ROW(5, 6); y int; BEGIN SELECT v.i INTO y; RAISE NOTICE '%', y; y := v.i + v.k; RAISE NOTICE '%', y; END; END $$;
DO $$ DECLARE v names_rec := ROW(5, 6); BEGIN <<v>> DECLARE i int := 1; BEGIN RAISE NOTICE '% %', v.i, v.k; END; END $$;
DO $$ <<v>> DECLARE i int := 1; BEGIN DECLARE v int := 7; BEGIN RAISE NOTICE '% %', v.i, v; END; END $$;
-- A variable that has no fields hides no record's.
DO $$ DECLARE r names_rec := ROW(5, 6); BEGIN DECLARE r int := 3; BEGIN r.i := r.i + r; RAISE NOTICE '% %', r.i, r; END; RAISE NOTICE '%', r; END $$;
DO $$ DECLARE r record; BEGIN r := ROW(5, 6)::names_rec; FOR r IN 1..2 LOOP RAISE NOTICE '% %', r, r.k; END LOOP; END $$;
-- The missing field of the record that is meant is an error, whatever the label's block has.
DO $$ <<v>> DECLARE z int := 1; BEGIN DECLARE v names_rec; BEGIN RAISE NOTICE '%', v.z; END; END $$;
CREATE FUNCTION names_fn(i int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE names_fn names_rec := ROW(5, 6); BEGIN RETURN format('%s %s', names_fn.i, i); END $$;
SELECT names_fn(1);
CREATE OR REPLACE FUNCTION names_fn(i int) RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN names_fn.i; END $$;
SELECT names_fn(1);
CREATE TABLE names_t (i int);
INSERT INTO names_t VALUES (8);
CREATE OR REPLACE FUNCTION names_fn(i int) RETURNS int LANGUAGE plpgsql AS $$ #variable_conflict use_variable
<<names_t>> DECLARE i int := 1; BEGIN DECLARE names_t names_rec := ROW(5, 6); BEGIN RETURN (SELECT names_t.i FROM names_t); END; END $$;
SELECT names_fn(1);
DROP FUNCTION names_fn(int);
DROP TABLE names_t;
-- A record declared with a value has that value's fields.
DO $$ DECLARE r record := ROW(5, 6)::names_rec; a record := ROW(1, 'x'::text); BEGIN RAISE NOTICE '% % %', r.i, a.f2, a; r.i := 7; RAISE NOTICE '%', r; r := a; RAISE NOTICE '%', r.f1; END $$;
DO $$ DECLARE r record := NULL::names_rec; BEGIN RAISE NOTICE '%', r.i; END $$;
DO $$ DECLARE r CONSTANT record := ROW(5, 6)::names_rec; BEGIN RAISE NOTICE '%', r.k; END $$;
DROP TYPE names_rec;
