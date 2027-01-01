-- CALL gives each output parameter its variable, a composite one whole.
CREATE TYPE pair AS (a int, b text);
CREATE PROCEDURE c1(INOUT p pair) LANGUAGE plpgsql AS 'BEGIN p.a := coalesce(p.a, 0) + 1; p.b := coalesce(p.b, '''') || ''x''; END';
CREATE PROCEDURE c2(INOUT p pair, INOUT n int) LANGUAGE plpgsql AS 'BEGIN p.a := n; n := n + 1; END';
CREATE PROCEDURE c3(OUT p pair) LANGUAGE plpgsql AS 'BEGIN NULL; END';
CREATE PROCEDURE c4(INOUT p pair) LANGUAGE sql AS 'SELECT ROW(5, ''s'')::pair';
CREATE PROCEDURE c5(INOUT r record) LANGUAGE plpgsql AS 'BEGIN r.a := 9; END';
DO 'DECLARE p pair; n int := 4; BEGIN p.a := 1; p.b := ''y''; CALL c1(p); RAISE NOTICE ''c1 %'', p; CALL c2(p, n); RAISE NOTICE ''c2 % %'', p, n; CALL c4(p); RAISE NOTICE ''c4 %'', p; CALL c3(p); RAISE NOTICE ''c3 % %'', p, num_nulls(p); CALL c1(p); RAISE NOTICE ''c1 %'', p; END';
DO 'DECLARE p pair; BEGIN CALL c1(p); RAISE NOTICE ''c1 %'', p; END';
DO 'DECLARE r record; BEGIN r := ROW(1, ''z'')::pair; CALL c1(r); RAISE NOTICE ''c1 rec %'', r; END';
CALL c1(ROW(1, 'q')); CALL c3(NULL);
