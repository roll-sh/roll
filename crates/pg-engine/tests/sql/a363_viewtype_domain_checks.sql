-- A view's row type whose columns are of domains is checked as a table's is (agent 363; the Left of
-- a361_rowtype_domain_checks): a ROW() cast to it, the type's input, a column of the row type, a field assigned
-- alone, a PL/pgSQL variable of it and a function's result; a materialized view's row type the same. roll checked
-- a composite type's fields and a table's row type, and no view's.
CREATE DOMAIN a363v_d AS int CHECK (VALUE > 0);
CREATE TABLE a363v_t (f a363v_d, g text, h a363v_d[]);
CREATE VIEW a363v_v AS SELECT f, g, h, f + 1 AS k FROM a363v_t;
CREATE MATERIALIZED VIEW a363v_m AS SELECT g, f FROM a363v_t;
CREATE TABLE a363v_u (id int, r a363v_v, ra a363v_v[], m a363v_m);
SELECT ROW(1, 'a', '{1}', 0)::a363v_v;
SELECT ROW(0, 'a', '{1}', 0)::a363v_v;
SELECT ROW(1, 'a', '{0}', 0)::a363v_v;
SELECT '(0,a,{1},5)'::a363v_v;
SELECT '(1,a,{-1},5)'::a363v_v;
SELECT ROW('a', 1)::a363v_m;
SELECT ROW('a', 0)::a363v_m;
SELECT '(a,0)'::a363v_m;
INSERT INTO a363v_u VALUES (1, ROW(0, 'a', NULL, 0), NULL, NULL);
INSERT INTO a363v_u VALUES (2, '(0,a,,0)', NULL, NULL);
INSERT INTO a363v_u VALUES (3, ROW(1, 'a', NULL, 0), '{"(0,a,,0)"}', NULL);
INSERT INTO a363v_u VALUES (4, ROW(1, 'a', NULL, 0), ARRAY[ROW(0, 'a', NULL, 0)::a363v_v], NULL);
INSERT INTO a363v_u VALUES (5, ROW(1, 'a', NULL, 0), NULL, ROW('m', -1));
INSERT INTO a363v_u VALUES (6, ROW(1, 'a', NULL, 0), NULL, ROW('m', 1));
UPDATE a363v_u SET r.f = 0 WHERE id = 6;
UPDATE a363v_u SET r.h = '{0}' WHERE id = 6;
UPDATE a363v_u SET r.k = 0 WHERE id = 6;
UPDATE a363v_u SET m.f = 0 WHERE id = 6;
UPDATE a363v_u SET r = ROW(-1, 'a', NULL, 0) WHERE id = 6;
SELECT pg_typeof((r).f), pg_typeof((r).h), pg_typeof((r).k), pg_typeof((m).f) FROM a363v_u;
CREATE FUNCTION a363v_f(i int) RETURNS a363v_v LANGUAGE plpgsql AS $$ DECLARE v a363v_v; BEGIN v.f := i; v.g := 'x'; RETURN v; END $$;
SELECT a363v_f(1);
SELECT a363v_f(0);
CREATE FUNCTION a363v_s(i int) RETURNS a363v_v LANGUAGE sql AS $$ SELECT i, 'a'::text, NULL::int[], 0 $$;
SELECT a363v_s(1);
SELECT a363v_s(0);
-- A column a cast makes of the domain; a column added by CREATE OR REPLACE VIEW.
CREATE VIEW a363v_c AS SELECT id::a363v_d AS d, id FROM a363v_u;
SELECT ROW(1, 0)::a363v_c;
SELECT ROW(0, 1)::a363v_c;
CREATE OR REPLACE VIEW a363v_c AS SELECT id::a363v_d AS d, id, (id + 1)::a363v_d AS e FROM a363v_u;
SELECT ROW(1, 0, 1)::a363v_c;
SELECT ROW(1, 0, 0)::a363v_c;
SELECT * FROM a363v_u ORDER BY id;
DROP FUNCTION a363v_f(int), a363v_s(int);
DROP VIEW a363v_c;
DROP TABLE a363v_u;
DROP MATERIALIZED VIEW a363v_m;
DROP VIEW a363v_v;
DROP TABLE a363v_t;
DROP DOMAIN a363v_d;
