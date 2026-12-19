-- A set-returning function's result keeps its declared domain (agent 361): unnest() of an array of a domain is the
-- domain, in FROM and in the select list, and so is a function RETURNS SETOF a domain in the select list. They read
-- as the base type: pg_typeof showed it, and a table made from them had base-type columns.
CREATE DOMAIN a361s_d AS int;
CREATE DOMAIN a361s_v AS varchar(7);
CREATE TABLE a361s_t (x int, da a361s_d[], va a361s_v[], dd a361s_d);
INSERT INTO a361s_t VALUES (1, '{3,4}', '{a,b}', 2);
SELECT u, w, pg_typeof(u), pg_typeof(w) FROM a361s_t, unnest(da) u, unnest(va) w ORDER BY 1, 2;
SELECT pg_typeof(u), o FROM a361s_t, unnest(da) WITH ORDINALITY AS f(u, o) ORDER BY o;
SELECT pg_typeof(unnest(da)), pg_typeof(unnest(va)) FROM a361s_t;
CREATE FUNCTION a361s_g() RETURNS SETOF a361s_d LANGUAGE sql AS $$ SELECT dd FROM a361s_t $$;
SELECT pg_typeof(a361s_g()), pg_typeof(g) FROM a361s_g() g;
SELECT pg_typeof(e), pg_typeof(generate_series(1, 2)), pg_typeof(unnest(ARRAY[x, x])) FROM a361s_t, unnest(ARRAY[dd, dd]) e LIMIT 1;
SELECT pg_typeof(s.u) FROM a361s_t t, LATERAL (SELECT unnest(t.da) AS u) s LIMIT 1;
CREATE TABLE a361s_c AS SELECT u, unnest(va) AS w, a361s_g() AS g FROM a361s_t, unnest(da) u;
SELECT attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'a361s_c'::regclass AND attnum > 0 ORDER BY attnum;
SELECT u, w, g FROM a361s_c ORDER BY 1, 2;
-- A composite column's field of a domain type, and the columns `(r).*` expands to.
CREATE TYPE a361s_ct AS (f a361s_d, g varchar(5), h a361s_d[]);
CREATE TABLE a361s_r (id int, r a361s_ct);
INSERT INTO a361s_r VALUES (1, ROW(2, 'ab', '{3}'));
SELECT pg_typeof((r).f), pg_typeof((r).g), pg_typeof((r).h), pg_typeof(r) FROM a361s_r;
SELECT pg_typeof(f), pg_typeof(h) FROM (SELECT (r).* FROM a361s_r) s;
CREATE TABLE a361s_c2 AS SELECT (r).* FROM a361s_r;
SELECT attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'a361s_c2'::regclass AND attnum > 0 ORDER BY attnum;
DROP FUNCTION a361s_g();
DROP TABLE a361s_t, a361s_c, a361s_r, a361s_c2;
DROP TYPE a361s_ct;
DROP DOMAIN a361s_d, a361s_v;
