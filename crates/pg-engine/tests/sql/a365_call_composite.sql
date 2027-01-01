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
-- and each row that RETURN NEXT takes of them
CREATE FUNCTION rn(n int) RETURNS TABLE(c pair, k int) LANGUAGE plpgsql AS 'BEGIN FOR i IN 1..n LOOP k := i; RETURN NEXT; END LOOP; c.a := 5; RETURN NEXT; c := NULL; RETURN NEXT; END';
SELECT c, k, num_nulls(c) FROM rn(2);
CREATE FUNCTION rs(OUT c pair) RETURNS SETOF pair LANGUAGE plpgsql AS 'BEGIN RETURN NEXT; c.b := ''b''; RETURN NEXT; END';
SELECT count(*), count(r) FROM (SELECT rs()) x(r);
-- a lone one: NULL to a select list, a row of NULLs in FROM and of RETURN NEXT
CREATE FUNCTION l1(OUT c pair) LANGUAGE plpgsql AS 'BEGIN NULL; END'; CREATE FUNCTION l2(OUT c pair) RETURNS SETOF pair LANGUAGE plpgsql AS 'BEGIN RETURN NEXT; END'; CREATE FUNCTION l3(OUT c pair, OUT n int) LANGUAGE plpgsql AS 'BEGIN NULL; END'; CREATE FUNCTION l4(OUT c pair, OUT n int) RETURNS SETOF record LANGUAGE plpgsql AS 'BEGIN RETURN NEXT; END'; CREATE FUNCTION l5() RETURNS TABLE(c pair) LANGUAGE plpgsql AS 'BEGIN RETURN NEXT; END'; CREATE FUNCTION l6() RETURNS SETOF pair LANGUAGE plpgsql AS 'DECLARE p pair; BEGIN RETURN NEXT p; RETURN NEXT NULL; END';
SELECT 'l1', num_nulls(l1()), l1(); SELECT 'l1 from', x, num_nulls(x) FROM l1() x; SELECT 'l2', num_nulls(r), r FROM (SELECT l2()) x(r); SELECT 'l3', c, num_nulls(c) FROM l3(); SELECT 'l4', c, num_nulls(c) FROM l4(); SELECT 'l5', num_nulls(r), r FROM (SELECT l5()) x(r); SELECT 'l6', num_nulls(r), r FROM (SELECT l6()) x(r);
