-- A call's variables and frame are its own, whatever calls ran before it, run in it, or ended in the middle.
CREATE TABLE fr(k int PRIMARY KEY, v text, n int DEFAULT 0);
CREATE TABLE lg(id serial, m text);
CREATE TYPE pair AS (a int, b text);
-- recursion: each level's variables after the ones inside it
CREATE FUNCTION down(n int, OUT s text) LANGUAGE plpgsql AS $$ DECLARE a int := n; b text := 'b' || n; r record; p pair; BEGIN p.a := n; IF n > 0 THEN SELECT * INTO r FROM down(n - 1); s := r.s; END IF; s := coalesce(s, '-') || ' ' || a || b || p.a || coalesce(p.b, '~') || found; END $$;
SELECT down(4);
SELECT down(0), down(1), down(0);
CREATE FUNCTION ack(m int, n int) RETURNS int LANGUAGE plpgsql AS $$ DECLARE r int; BEGIN IF m = 0 THEN RETURN n + 1; END IF; IF n = 0 THEN RETURN ack(m - 1, 1); END IF; r := ack(m, n - 1); RETURN ack(m - 1, r); END $$;
SELECT ack(2, 3);
-- two of other shapes in turns, one variable unset in each
CREATE FUNCTION wide(x int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE a int; b text; c numeric; d date; e int[]; f pair; g record; BEGIN IF x > 0 THEN a := x; b := narrow(x - 1); c := 1.5; e[2] := x; f.b := 'f'; END IF; RETURN concat_ws(',', a, b, c, d, e, f.a, f.b); END $$;
CREATE FUNCTION narrow(x int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE z text; BEGIN IF x > 0 THEN z := wide(x - 1); END IF; RETURN '[' || coalesce(z, 'null') || ']'; END $$;
CREATE OR REPLACE FUNCTION wide(x int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE a int; b text; c numeric; d date; e int[]; f pair; g record; BEGIN IF x > 0 THEN a := x; b := narrow(x - 1); c := 1.5; e[2] := x; f.b := 'f'; END IF; RETURN concat_ws(',', a, b, c, d, e, f.a, f.b); END $$;
SELECT wide(5), narrow(0), wide(0), narrow(2);
SELECT g, wide(g % 3), narrow(g % 2) FROM generate_series(1, 6) g;
-- a function that comes back to itself through a trigger
CREATE FUNCTION put(k int, v text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE mine text := v || k; got int; BEGIN INSERT INTO fr VALUES (k, v) RETURNING fr.n INTO got; RETURN mine || ':' || got; END $$;
CREATE FUNCTION again() RETURNS trigger LANGUAGE plpgsql AS $$ DECLARE was text := NEW.v; r text; BEGIN IF NEW.k > 0 THEN r := put(NEW.k - 1, 'of ' || NEW.k); END IF; NEW.n := NEW.k * 10; INSERT INTO lg(m) VALUES (was || '/' || coalesce(r, 'none') || '/' || TG_OP || '/' || NEW.v); RETURN NEW; END $$;
CREATE TRIGGER t BEFORE INSERT ON fr FOR EACH ROW EXECUTE FUNCTION again();
SELECT put(3, 'x');
SELECT m FROM lg ORDER BY id;
SELECT * FROM fr ORDER BY k;
TRUNCATE fr, lg;
-- errors that leave calls in the middle: caught at each level, or outside
CREATE FUNCTION deep(n int, fail int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE a text := 'a' || n; i int := 0; BEGIN IF n = fail THEN RAISE EXCEPTION 'at %', n; END IF; IF n = 0 THEN RETURN 'end'; END IF; FOR i IN 1..2 LOOP a := a || i || deep(n - 1, fail); END LOOP; RETURN a; END $$;
CREATE FUNCTION guard(n int, fail int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE a text := 'g' || n; e text; BEGIN BEGIN a := a || deep(n, fail); EXCEPTION WHEN raise_exception THEN GET STACKED DIAGNOSTICS e = MESSAGE_TEXT; a := a || '(' || e || ')' || found; END; RETURN a || deep(1, -1); END $$;
SELECT guard(2, 1), guard(2, -1), guard(0, 0);
SELECT deep(1, 0);
SELECT deep(1, -1);
CREATE FUNCTION div(a int, b int) RETURNS int LANGUAGE plpgsql AS $$ DECLARE r int := -1; BEGIN r := a / b; RETURN r; EXCEPTION WHEN division_by_zero THEN RETURN r; END $$;
SELECT g, div(6, g) FROM generate_series(-1, 2) g;
CREATE FUNCTION thrice(n int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE s text := ''; BEGIN FOR i IN 1..3 LOOP BEGIN IF i = 2 AND n > 0 THEN s := s || thrice(n - 1); RAISE EXCEPTION 'x%', i; END IF; s := s || i; EXCEPTION WHEN OTHERS THEN s := s || '!' || SQLERRM; END; END LOOP; RETURN s; END $$;
SELECT thrice(2);
-- cursors that outlive the call, bound to values of its variables
CREATE FUNCTION opened(c refcursor, a int, b int) RETURNS refcursor LANGUAGE plpgsql AS $$ DECLARE x int := a * 10; BEGIN OPEN c FOR SELECT g, x + g AS y FROM generate_series(a, b) g; x := -1; a := -1; RETURN c; END $$;
BEGIN;
SELECT opened('c1', 1, 3), opened('c2', 4, 6);
SELECT opened('c3', 7, 8), down(2);
FETCH 2 FROM c1;
FETCH 1 FROM c2;
SELECT wide(2);
FETCH ALL FROM c1;
FETCH ALL FROM c3;
FETCH ALL FROM c2;
COMMIT;
CREATE FUNCTION reads(n int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE c refcursor; d CURSOR (p int) FOR SELECT p * 100 + g FROM generate_series(1, 3) g; r int; s text := ''; BEGIN IF n > 0 THEN OPEN d(n); FETCH d INTO r; s := r || ' ' || reads(n - 1); FETCH d INTO r; s := s || ' ' || r; CLOSE d; c := opened(NULL, n, n + 1); FETCH c INTO r; s := s || ' ' || r; CLOSE c; END IF; RETURN s || '.'; END $$;
SELECT reads(3);
-- sets, and a loop over a query whose function calls itself
CREATE FUNCTION tree(n int) RETURNS SETOF text LANGUAGE plpgsql AS $$ DECLARE r text; me text := 'n' || n; BEGIN RETURN NEXT me; IF n > 0 THEN FOR r IN SELECT t FROM tree(n - 1) t LOOP RETURN NEXT me || '>' || r; END LOOP; END IF; RETURN NEXT me || '.'; END $$;
SELECT * FROM tree(2);
-- a procedure that ends transactions between its calls, and DO blocks in a function
CREATE PROCEDURE steps(INOUT n int, INOUT s text) LANGUAGE plpgsql AS $$ DECLARE a int := n; BEGIN IF n > 0 THEN n := n - 1; CALL steps(n, s); COMMIT; END IF; s := s || a || n; END $$;
CALL steps(3, 's');
CREATE FUNCTION inner_do(n int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE a int := n; BEGIN EXECUTE format('DO $d$ DECLARE a int := %s; BEGIN a := a * 2; INSERT INTO lg(m) VALUES (a || down(1)); END $d$', n); RETURN a || ' ' || (SELECT max(m) FROM lg); END $$;
SELECT inner_do(4);
-- variables of a type made anew between two calls
CREATE FUNCTION shaped() RETURNS text LANGUAGE plpgsql AS $$ DECLARE p pair; BEGIN p.a := 1; RETURN p::text; END $$;
SELECT shaped();
ALTER TYPE pair ADD ATTRIBUTE c int;
SELECT shaped();
SELECT wide(1);
-- replaced and altered while it runs and calls itself: each call ends as it began
CREATE FUNCTION turn(n int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE a text := 'old' || n; BEGIN IF n = 2 THEN EXECUTE 'CREATE OR REPLACE FUNCTION turn(n int) RETURNS text LANGUAGE plpgsql AS $q$ DECLARE x int := n * 2; a text := ''new'' || n; BEGIN IF n > 0 THEN a := a || turn(n - 1); END IF; RETURN a || x; END $q$'; END IF; IF n = 3 THEN ALTER FUNCTION turn(int) COST 7; END IF; IF n > 0 THEN a := a || ' ' || turn(n - 1); END IF; RETURN a || ' end' || n; END $$;
SELECT turn(4);
SELECT turn(1);
-- a block that an error ends keeps what its variables were given, of every type; what it wrote goes
CREATE FUNCTION kept(n int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE p pair; q pair; e int[] := ARRAY[1, 2]; r record; t text := 't'; BEGIN p.a := 1; BEGIN p.a := 2; p.b := 'in'; q := p; e[3] := 3; e[1] := 9; SELECT 5 AS z INTO r; t := t || 'x'; INSERT INTO lg(m) VALUES ('gone'); PERFORM kept2(n); RAISE EXCEPTION 'out'; EXCEPTION WHEN OTHERS THEN p.b := p.b || SQLERRM; e := e || n; END; RETURN concat_ws(' ', p.a, p.b, q.a, q.b, e, r.z, t); END $$;
CREATE FUNCTION kept2(n int) RETURNS void LANGUAGE plpgsql AS $$ DECLARE p pair; e int[]; BEGIN e[2] := n; p.b := 'two'; IF n > 0 THEN PERFORM kept(n - 1); PERFORM 1 / (n - 1); END IF; END $$;
SELECT kept(0), kept(1), kept(2);
SELECT count(*) FROM lg WHERE m = 'gone';
-- cursors opened in a call that an error ends, and in one that goes on
CREATE FUNCTION left_open(c refcursor, n int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE k int := n * 10; BEGIN OPEN c FOR SELECT g + k FROM generate_series(1, 3) g; IF n > 1 THEN RAISE EXCEPTION 'left %', n; END IF; RETURN 'open'; END $$;
CREATE FUNCTION opens() RETURNS text LANGUAGE plpgsql AS $$ DECLARE s text := ''; c refcursor := 'k1'; d refcursor := 'k2'; v int; BEGIN s := left_open('k1', 1); BEGIN s := s || left_open('k2', 2); EXCEPTION WHEN OTHERS THEN s := s || ' ' || SQLERRM; END; FETCH c INTO v; s := s || ' ' || v; BEGIN FETCH d INTO v; EXCEPTION WHEN invalid_cursor_name THEN s := s || ' no k2'; END; FETCH c INTO v; RETURN s || ' ' || v; END $$;
BEGIN;
SELECT opens();
FETCH ALL FROM k1;
COMMIT;
