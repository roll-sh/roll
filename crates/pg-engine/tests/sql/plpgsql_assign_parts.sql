-- An assignment to a part of what a variable holds: a field of a field, an element of a field, a slice.
CREATE DOMAIN part_pos AS int CHECK (VALUE > 0);
CREATE DOMAIN part_two AS int[] CHECK (array_length(VALUE, 1) <= 2);
CREATE TYPE part_in AS (a int, b varchar(3), p part_pos, u int[]);
CREATE DOMAIN part_in_dom AS part_in CHECK ((VALUE).a IS NULL OR (VALUE).a < 100);
CREATE TYPE part_mid AS (i part_in, z int, ls part_in[], j jsonb, pt point, d part_in_dom, t part_two, "Q q" part_in);
CREATE TYPE part_top AS (m part_mid, ms part_mid[]);
DO $$ DECLARE v part_mid; BEGIN v.i.a := 1; RAISE NOTICE '%', v; v.i.b := 'x'; v.i.u[2] := (v.i).a; RAISE NOTICE '%', v; v.i.a := NULL; RAISE NOTICE '%', v; END $$;
DO $$ DECLARE v part_mid; BEGIN v.ls[2].a := 5; v.ls[1].u[3] := 7; v.ls[2].b = 'eq'; RAISE NOTICE '%', v.ls; END $$;
DO $$ DECLARE v part_mid; BEGIN v.i.u := '{1,2,3}'; v.i.u[2:3] := ARRAY[8, 9]; RAISE NOTICE '%', v.i; v.i.u[:1] := '{7}'; RAISE NOTICE '%', v.i; END $$;
DO $$ DECLARE v part_mid; BEGIN v.j := '{}'; v.j['k'] := '7'; v.j['l'][1] := '"x"'; v.pt := '(1,2)'; v.pt[0] := 5; RAISE NOTICE '% %', v.j, v.pt; END $$;
DO $$ DECLARE v part_mid; BEGIN "v"."Q q".a := 1; V . I /* there */ . A := 2; RAISE NOTICE '%', v; END $$;
DO $$ DECLARE w part_top; ls part_in[]; BEGIN w.m.i.a := 1; w.ms[2].ls[1].b := 'in'; ls[3].u[1] := 4; RAISE NOTICE '% %', w, ls; END $$;
DO $$ DECLARE r record; v part_mid; BEGIN v.z := 1; SELECT v.i AS i, v.ls AS ls, v.z AS z INTO r; r.i.a := 6; r.ls[1].b := 'r'; RAISE NOTICE '%', r; END $$;
DO $$ <<bl>> DECLARE v part_mid; a int[]; BEGIN bl.v.i.a := 1; bl.v.ls[1].a := 2; bl.a[2] := 3; RAISE NOTICE '% %', v, a; END $$;
-- Which variable: the innermost of that name that can have a field.
DO $$ DECLARE v part_mid; BEGIN v.z := 1; DECLARE v int := 5; BEGIN v.z := v; RAISE NOTICE '%', v; END; RAISE NOTICE '%', v; END $$;
DO $$ <<v>> DECLARE i part_in; BEGIN v.i.a := 1; DECLARE v part_mid; BEGIN v.i.a := 2; RAISE NOTICE '%', v; END; RAISE NOTICE '%', i; END $$;
DO $$ DECLARE i int := 9; BEGIN <<l>> FOR i IN 1..2 LOOP DECLARE i text := 'inner'; BEGIN RAISE NOTICE '% %', i, l.i; l.i := 5; RAISE NOTICE '%', l.i; END; END LOOP; RAISE NOTICE '%', i; END $$;
DO $$ BEGIN BEGIN <<l>> FOR i IN 1..2 LOOP l.i := 1 / 0; END LOOP; EXCEPTION WHEN division_by_zero THEN <<m>> FOR i IN 1..1 LOOP RAISE NOTICE '%', m.i; END LOOP; END; <<l>> FOR j IN 3..3 LOOP RAISE NOTICE '%', l.j; END LOOP; END $$;
-- The values convert as a variable's do.
DO $$ DECLARE v part_mid; BEGIN v.i.b := 12; v.i.a := 1.5; v.i.u[1] := '4'::text; v.i.a := true; END $$;
DO $$ DECLARE v part_mid; BEGIN v.i.b := 'abcd'; END $$;
DO $$ DECLARE v part_mid; BEGIN v.i.a := 'x'; END $$;
DO $$ DECLARE v part_mid; BEGIN v.i.p := 0; END $$;
DO $$ DECLARE v part_mid; BEGIN v.d.a := 99; RAISE NOTICE '%', v.d; v.d.a := 100; END $$;
DO $$ DECLARE v part_mid; BEGIN v.t[2] := 1; v.t[1] := 1; RAISE NOTICE '%', v.t; v.t[4] := 1; END $$;
DO $$ DECLARE w part_top; BEGIN w.m.t[3] := 1; RAISE NOTICE '%', w; w.m.t[1] := 1; END $$;
-- A domain over a composite type: its own constraints and its fields'.
DO $$ DECLARE v part_in_dom; BEGIN v.a := 99; v.b := 'x'; RAISE NOTICE '%', v; v.a := 100; END $$;
DO $$ DECLARE v part_in_dom; BEGIN v.p := 0; END $$;
DO $$ DECLARE v part_in_dom[]; BEGIN v[2].a := 1; RAISE NOTICE '%', v; v[1].a := 100; END $$;
-- A slice of nothing, and of a NULL.
DO $$ DECLARE a int[]; b int[] := '{1,2,3}'; BEGIN a[2:1] := '{5}'; b[1:2] := NULL; b[3:1] := NULL; RAISE NOTICE '% %', a, b; b[2:1] := '{5}'; END $$;
-- What a name in the expression's FROM has a say in.
DO $$ DECLARE a int[]; BEGIN a[q.k] := q.k * 2 FROM (VALUES (3)) q(k); a[k + 1] := k FROM (VALUES (3)) q(k); RAISE NOTICE '%', a; END $$;
DO $$ DECLARE a int[]; k int := 1; BEGIN a[k] := 1 FROM (VALUES (3)) q(k); END $$;
-- What isn't there.
DO $$ DECLARE v part_mid; BEGIN v.i.nope := 1; END $$;
DO $$ DECLARE v part_mid; BEGIN v.nope.a := 1; END $$;
DO $$ DECLARE v part_mid; BEGIN v.i.a.b := 1; END $$;
DO $$ DECLARE v part_mid; BEGIN v.z[1] := 1; END $$;
DO $$ DECLARE v part_mid; BEGIN v.i.* := 1; END $$;
DO $$ DECLARE v part_mid; BEGIN v.i.u[NULL] := 1; END $$;
DO $$ DECLARE v part_mid; BEGIN v.i.u[now()] := 1; END $$;
DO $$ DECLARE r record; BEGIN r.i.a := 1; END $$;
DO $$ DECLARE v CONSTANT part_mid := NULL; BEGIN v.i.a := 1; END $$;
-- Whole statements: sub-selects, clauses, no row (then the variable is NULL), and too many.
DO $$ DECLARE v part_mid; BEGIN FOR k IN 1..8 LOOP v.i.u[(SELECT k)] := (SELECT k * 2); v.ls[k].a := count(*) FROM generate_series(1, k); END LOOP; RAISE NOTICE '% %', v.i, v.ls; END $$;
DO $$ DECLARE a int[] := '{1,2}'; v part_mid; BEGIN a[1] := 5 WHERE false; RAISE NOTICE '%', a; v.z := 1; v.i.a := 2; v.i.b := 'x' WHERE false; RAISE NOTICE '%', v; END $$;
DO $$ DECLARE v part_mid; BEGIN v.i.a := generate_series(1, 2); END $$;
DO $$ DECLARE v part_mid; BEGIN v.i.a := 1, 2; END $$;
DO $$ DECLARE x int; BEGIN x := 1, 2; END $$;
DO $$ DECLARE x int; BEGIN x := ; END $$;
DO $$ BEGIN IF 1, 2 THEN NULL; END IF; END $$;
DO $$ BEGIN IF generate_series(1, 2) = 1 THEN NULL; END IF; END $$;
-- INTO goes into a field of a variable, not into a part of one.
DO $$ DECLARE v part_mid; BEGIN SELECT 1 INTO v.i.a; END $$;
-- What a sub-select in a subscript reads takes its privilege.
CREATE ROLE part_reader;
CREATE TABLE part_where (n int);
INSERT INTO part_where VALUES (2);
CREATE FUNCTION part_fn() RETURNS int[] LANGUAGE plpgsql AS $$ DECLARE a int[]; BEGIN a[(SELECT n FROM part_where)] := q FROM generate_series(5, 5) q; RETURN a; END $$;
SELECT part_fn();
SET ROLE part_reader;
SELECT part_fn();
RESET ROLE;
-- In a trigger, a parameter, a result.
CREATE TABLE part_tab (i part_in, ls part_in[], z int);
CREATE FUNCTION part_trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.i.a := 42; NEW.ls[2].b := 'tg'; RETURN NEW; END $$;
CREATE TRIGGER part_trg BEFORE INSERT ON part_tab FOR EACH ROW EXECUTE FUNCTION part_trg();
INSERT INTO part_tab (z) VALUES (1) RETURNING *;
CREATE FUNCTION part_out(INOUT v part_mid, OUT k int) LANGUAGE plpgsql AS $$ BEGIN $1.i.a := 42; part_out.v.i.b := 'fn'; k := (v.i).a; END $$;
SELECT * FROM part_out(NULL);
-- UPDATE and INSERT share it.
UPDATE part_tab SET i.p = true;
UPDATE part_tab SET ls[1] = 5;
UPDATE part_tab SET i.a[1] = 5;
UPDATE part_tab SET i.* = 5;
UPDATE part_tab SET ls['x'::text].a = 5;
UPDATE part_tab SET i.nope = 5;
INSERT INTO part_tab (z[1]) VALUES (5);
UPDATE part_tab SET ls[NULL].a = 1 / (z - 1);
UPDATE part_tab SET ls[2:1] = NULL RETURNING ls;
DROP FUNCTION part_out(part_mid), part_fn();
DROP TABLE part_tab, part_where;
DROP FUNCTION part_trg();
DROP ROLE part_reader;
DROP TYPE part_top, part_mid;
DROP DOMAIN part_in_dom, part_two;
DROP TYPE part_in;
DROP DOMAIN part_pos;
