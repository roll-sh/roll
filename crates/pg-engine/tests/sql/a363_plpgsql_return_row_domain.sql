-- PL/pgSQL RETURN of a row that does not match the function's composite result: the detail names the first
-- column that differs, and a field the result type declares as a domain differs from a value of its base type
-- (agent 363; 361's probe). 18.6's convert_tuples_by_position compares the types as declared; roll compared the
-- expected fields' base types, so it passed over the domain's column and named a later one.
CREATE DOMAIN a363p_d AS int CHECK (VALUE > 0);
CREATE DOMAIN a363p_n AS text NOT NULL;
CREATE TYPE a363p_ct AS (f a363p_d, g varchar(3), h a363p_d[], n a363p_n);
CREATE TABLE a363p_t (id int, r a363p_ct);
CREATE FUNCTION a363p_ret(i int) RETURNS a363p_ct LANGUAGE plpgsql AS $$ BEGIN RETURN ROW(i, 'a', '{1}', 'x'); END $$;
SELECT a363p_ret(1);
SELECT a363p_ret(0);
INSERT INTO a363p_t SELECT 5, a363p_ret(1);
-- The first field cast to its domain: the next that differs is named.
CREATE FUNCTION a363p_ret2(i int) RETURNS a363p_ct LANGUAGE plpgsql AS $$ BEGIN RETURN ROW(i::a363p_d, 'a', '{1}', 'x'); END $$;
SELECT a363p_ret2(1);
CREATE FUNCTION a363p_ret3(i int) RETURNS a363p_ct LANGUAGE plpgsql AS $$ BEGIN RETURN ROW(i::a363p_d, 'a'::varchar(3), '{1}', 'x'); END $$;
SELECT a363p_ret3(1);
CREATE FUNCTION a363p_ret4(i int) RETURNS a363p_ct LANGUAGE plpgsql AS $$ BEGIN RETURN ROW(i::a363p_d, 'a'::varchar(3), ARRAY[1]::a363p_d[], 'x'); END $$;
SELECT a363p_ret4(1);
-- Every field as declared: the row is the result.
CREATE FUNCTION a363p_ret5(i int) RETURNS a363p_ct LANGUAGE plpgsql AS $$ BEGIN RETURN ROW(i::a363p_d, 'a'::varchar(3), ARRAY[1]::a363p_d[], 'x'::a363p_n); END $$;
SELECT a363p_ret5(1);
SELECT a363p_ret5(0);
-- A field of another type altogether, before and after the domain's.
CREATE FUNCTION a363p_ret6(i int) RETURNS a363p_ct LANGUAGE plpgsql AS $$ BEGIN RETURN ROW(i::text, 'a', '{1}', 'x'); END $$;
SELECT a363p_ret6(1);
CREATE TYPE a363p_c2 AS (a text, f a363p_d, g int);
CREATE FUNCTION a363p_ret7(i int) RETURNS a363p_c2 LANGUAGE plpgsql AS $$ BEGIN RETURN ROW('t'::text, i, 'x'); END $$;
SELECT a363p_ret7(1);
CREATE FUNCTION a363p_ret8(i int) RETURNS a363p_c2 LANGUAGE plpgsql AS $$ BEGIN RETURN ROW(1, i, 2); END $$;
SELECT a363p_ret8(1);
SELECT * FROM a363p_t;
DROP FUNCTION a363p_ret(int), a363p_ret2(int), a363p_ret3(int), a363p_ret4(int), a363p_ret5(int), a363p_ret6(int), a363p_ret7(int), a363p_ret8(int);
DROP TABLE a363p_t;
DROP TYPE a363p_ct, a363p_c2;
DROP DOMAIN a363p_d, a363p_n;
