-- A table's row type whose columns are of domains is checked as a composite type's fields are (agent 361): a ROW()
-- cast to it, the type's input, a column of the row type, a field assigned alone, a PL/pgSQL variable of it and a
-- function's result. roll checked a composite type's fields (CREATE TYPE) and no table's row type.
CREATE DOMAIN a361r_d AS int CHECK (VALUE > 0);
CREATE TABLE a361r_t (f a361r_d, g text, h a361r_d[]);
CREATE TABLE a361r_u (id int, r a361r_t, ra a361r_t[]);
SELECT ROW(1, 'a', '{1}')::a361r_t;
SELECT ROW(0, 'a', '{1}')::a361r_t;
SELECT ROW(1, 'a', '{0}')::a361r_t;
SELECT '(0,a,{1})'::a361r_t;
SELECT '(1,a,{-1})'::a361r_t;
INSERT INTO a361r_u VALUES (1, ROW(0, 'a', NULL), NULL);
INSERT INTO a361r_u VALUES (2, '(0,a,)', NULL);
INSERT INTO a361r_u VALUES (3, ROW(1, 'a', NULL), '{"(0,a,)"}');
INSERT INTO a361r_u VALUES (4, ROW(1, 'a', NULL), ARRAY[ROW(0, 'a', NULL)::a361r_t]);
INSERT INTO a361r_u VALUES (5, ROW(1, 'a', NULL), NULL);
UPDATE a361r_u SET r.f = 0 WHERE id = 5;
UPDATE a361r_u SET r.h = '{0}' WHERE id = 5;
UPDATE a361r_u SET r = ROW(-1, 'a', NULL) WHERE id = 5;
SELECT pg_typeof((r).f), pg_typeof((r).h) FROM a361r_u;
CREATE VIEW a361r_v AS SELECT ROW(id, 'b', NULL)::a361r_t AS c FROM a361r_u;
SELECT pg_get_viewdef('a361r_v'::regclass);
CREATE FUNCTION a361r_f(i int) RETURNS a361r_t LANGUAGE plpgsql AS $$ DECLARE v a361r_t; BEGIN v.f := i; v.g := 'x'; RETURN v; END $$;
SELECT a361r_f(1);
SELECT a361r_f(0);
CREATE FUNCTION a361r_s(i int) RETURNS a361r_t LANGUAGE sql AS $$ SELECT i, 'a'::text, NULL::int[] $$;
SELECT a361r_s(0);
SELECT * FROM a361r_u ORDER BY id;
DROP FUNCTION a361r_f(int), a361r_s(int);
DROP VIEW a361r_v;
DROP TABLE a361r_u, a361r_t;
DROP DOMAIN a361r_d;
