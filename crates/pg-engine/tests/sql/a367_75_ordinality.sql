-- A function with its columns' definitions and WITH ORDINALITY keeps ROWS FROM when it is printed.
CREATE TABLE a367_75_t(a int, b text);
INSERT INTO a367_75_t VALUES (1, 'x'), (2, 'y');
CREATE FUNCTION a367_75_r(int) RETURNS SETOF record LANGUAGE sql AS 'SELECT a, b FROM a367_75_t';
CREATE FUNCTION a367_75_one() RETURNS record LANGUAGE sql AS 'SELECT a, b FROM a367_75_t ORDER BY a LIMIT 1';
CREATE VIEW a367_75_v1 AS SELECT * FROM ROWS FROM (a367_75_r(1) AS (a int, b text)) WITH ORDINALITY;
CREATE VIEW a367_75_v2 AS SELECT * FROM ROWS FROM (a367_75_r(1) AS (a int, b text)) WITH ORDINALITY AS x(p, q, o);
CREATE VIEW a367_75_v3 AS SELECT x.b, y.o FROM a367_75_t x, LATERAL ROWS FROM (a367_75_r(x.a) AS (a int, b text)) WITH ORDINALITY y(m, n, o) WHERE y.o > 1;
CREATE VIEW a367_75_v4 AS SELECT ordinality FROM ROWS FROM (a367_75_one() AS (c int, d text)) WITH ORDINALITY;
CREATE VIEW a367_75_v5 AS SELECT z.* FROM ROWS FROM (a367_75_r(1) AS (a int, b text)) WITH ORDINALITY z(a, b);
CREATE VIEW a367_75_v6 AS SELECT * FROM ROWS FROM (a367_75_r(1) AS (a int, b text));
-- An alias' names are the columns', not the definitions' own: swapped, they would read the other column.
CREATE FUNCTION a367_75_two() RETURNS SETOF record LANGUAGE sql AS 'SELECT 1, 2';
CREATE VIEW a367_75_v8 AS SELECT f.a, f.b FROM ROWS FROM (a367_75_two() AS (a int, b int)) f(b, a);
CREATE VIEW a367_75_v9 AS SELECT * FROM ROWS FROM (a367_75_two() AS (a int, b int)) f(k);
CREATE VIEW a367_75_va AS SELECT f.x, f.y FROM ROWS FROM (json_to_recordset('[{"a":1,"b":"j"}]') AS (a int, b text)) f(x, y);
-- What isn't a function's call.
CREATE VIEW a367_75_vb AS SELECT f.x IS NOT NULL AS r, f.y FROM CURRENT_DATE WITH ORDINALITY f(x, y);
CREATE VIEW a367_75_vc AS SELECT * FROM ROWS FROM (COALESCE(3, 4), generate_series(1, 2)) f(x, y);
CREATE VIEW a367_75_vd AS SELECT f.y FROM ROWS FROM (CURRENT_DATE, generate_series(1, 2)) f(x, y);
CREATE TABLE a367_75_p(x int);
CREATE POLICY p ON a367_75_p USING (EXISTS (SELECT FROM ROWS FROM (a367_75_two() AS (a int, b int)) f(b, a) WHERE f.a = a367_75_p.x));
SELECT pg_get_expr(polqual, polrelid) FROM pg_policy WHERE polrelid = 'a367_75_p'::regclass;
CREATE FUNCTION a367_75_b() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM ROWS FROM (a367_75_r(1) AS (a int, b text)) WITH ORDINALITY; END;
SELECT viewname, definition FROM pg_views WHERE viewname LIKE 'a367_75_v%' ORDER BY 1;
SELECT count(ev_action) > 0 AS rules, (SELECT count(definition) > 0 FROM pg_views) AS views FROM pg_rewrite;
SELECT pg_get_viewdef('a367_75_v3'::regclass, true);
SELECT pg_get_function_sqlbody('a367_75_b'::regproc);
SELECT * FROM a367_75_v2 ORDER BY o;
-- With the database's name before the schema's, and what is printed makes the same again, as a dump does.
DO $$ BEGIN EXECUTE format('CREATE VIEW a367_75_v7 AS SELECT * FROM %I.public.a367_75_one() AS (c int, d text)', current_database()); END $$;
SELECT pg_get_viewdef('a367_75_v7'::regclass);
DO $$ DECLARE v text; BEGIN
  FOR v IN SELECT viewname FROM pg_views WHERE viewname LIKE 'a367_75_v%' ORDER BY 1 LOOP
    EXECUTE format('CREATE VIEW %I AS %s', 'again_' || v, pg_get_viewdef(v::regclass));
  END LOOP;
  EXECUTE replace(pg_get_functiondef('a367_75_b'::regproc), 'a367_75_b', 'a367_75_b2');
END $$;
SELECT v.viewname, v.definition = a.definition AS same FROM pg_views v JOIN pg_views a ON a.viewname = 'again_' || v.viewname ORDER BY 1;
-- The same text isn't enough: the same rows.
DO $$ DECLARE v text; same bool; BEGIN
  FOR v IN SELECT viewname FROM pg_views WHERE viewname LIKE 'a367_75_v%' ORDER BY 1 LOOP
    EXECUTE format('SELECT (SELECT string_agg(x::text, %L ORDER BY x::text) FROM %I x) IS NOT DISTINCT FROM (SELECT string_agg(x::text, %L ORDER BY x::text) FROM %I x)', ';', v, ';', 'again_' || v) INTO same;
    IF NOT same THEN RAISE WARNING '% has other rows when it is made again', v; END IF;
  END LOOP;
END $$;
SELECT * FROM a367_75_v8;
SELECT * FROM again_a367_75_v8;
SELECT pg_get_function_sqlbody('a367_75_b'::regproc) = pg_get_function_sqlbody('a367_75_b2'::regproc) AS same, a367_75_b(), a367_75_b2();
-- A renamed column keeps its name in the view.
ALTER VIEW a367_75_v1 RENAME ordinality TO n;
SELECT pg_get_viewdef('a367_75_v1'::regclass);
DROP FUNCTION a367_75_b(), a367_75_b2();
DROP TABLE a367_75_p;
DROP VIEW again_a367_75_v8, again_a367_75_v9, again_a367_75_va, again_a367_75_vb, again_a367_75_vc, again_a367_75_vd, a367_75_v8, a367_75_v9, a367_75_va, a367_75_vb, a367_75_vc, a367_75_vd;
DROP FUNCTION a367_75_two();
DROP VIEW again_a367_75_v1, again_a367_75_v2, again_a367_75_v3, again_a367_75_v4, again_a367_75_v5, again_a367_75_v6, again_a367_75_v7;
DROP VIEW a367_75_v1, a367_75_v2, a367_75_v3, a367_75_v4, a367_75_v5, a367_75_v6, a367_75_v7;
DROP FUNCTION a367_75_r(int), a367_75_one();
DROP TABLE a367_75_t;
