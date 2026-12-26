-- A column's declared domain through an outer reference and through JOIN USING (agent 361). An array of a domain is
-- compared with another by the polymorphic `=`, which takes two arrays of one declared type; roll lost what one side
-- was declared as where it was an enclosing query's column or a USING / NATURAL join's right column, and refused:
-- `operator does not exist: a361q_d[] = character varying[]`. A LATERAL subquery's output of an outer domain column
-- is of the domain too.
CREATE DOMAIN a361q_d AS varchar(7);
CREATE DOMAIN a361q_i AS int;
CREATE TABLE a361q_t (x int, da a361q_d[], ia a361q_i[], d a361q_d, di a361q_i);
INSERT INTO a361q_t VALUES (1, '{a,b}', '{1,2}', 'q', 5), (2, '{c}', '{3}', 'r', 6);
SELECT count(*) FROM a361q_t t1 JOIN a361q_t t2 ON t1.da = t2.da;
SELECT count(*) FROM a361q_t t1 JOIN a361q_t t2 USING (da);
SELECT count(*) FROM a361q_t t1 JOIN a361q_t t2 USING (ia);
SELECT count(*) FROM a361q_t t1 NATURAL JOIN a361q_t t2;
SELECT count(*) FROM a361q_t t1 LEFT JOIN a361q_t t2 USING (da, ia);
SELECT da, pg_typeof(da) FROM a361q_t t1 FULL JOIN a361q_t t2 USING (da) ORDER BY 1;
SELECT ia, pg_typeof(ia) FROM a361q_t t1 RIGHT JOIN a361q_t t2 USING (ia) ORDER BY 1;
SELECT count(*) FROM a361q_t t1 JOIN a361q_t t2 USING (d);
SELECT count(*) FROM a361q_t t1 WHERE EXISTS (SELECT 1 FROM a361q_t t2 WHERE t2.da = t1.da);
SELECT count(*) FROM a361q_t t1 WHERE t1.ia = (SELECT t2.ia FROM a361q_t t2 WHERE t2.x = t1.x AND t2.ia = t1.ia);
SELECT x, (SELECT count(*) FROM a361q_t t2 WHERE t2.da = t1.da AND EXISTS (SELECT 1 FROM a361q_t t3 WHERE t3.ia = t1.ia)) FROM a361q_t t1 ORDER BY x;
SELECT count(*) FROM a361q_t WHERE da IN (SELECT da FROM a361q_t);
SELECT pg_typeof(l.a), pg_typeof(l.b), pg_typeof(l.c) FROM a361q_t t, LATERAL (SELECT t.di AS a, t.da AS b, t.x AS c) l ORDER BY t.x LIMIT 1;
SELECT pg_typeof(l.a), pg_typeof(l.b) FROM a361q_t t, LATERAL (SELECT t.di AS a, t.d AS b OFFSET 0) l ORDER BY t.x LIMIT 1;
SELECT x, (SELECT pg_typeof(t1.di)), (SELECT pg_typeof(s.v) FROM (SELECT t1.d AS v) s) FROM a361q_t t1 ORDER BY x;
CREATE TABLE a361q_c AS SELECT l.* FROM a361q_t t, LATERAL (SELECT t.di AS a, t.da AS b, t.d AS c) l;
SELECT attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'a361q_c'::regclass AND attnum > 0 ORDER BY attnum;
-- A window function that returns its argument, and a function's TABLE / OUT columns.
SELECT pg_typeof(first_value(di) OVER ()), pg_typeof(lag(di) OVER (ORDER BY x)), pg_typeof(lag(di, 1, 0) OVER (ORDER BY x)), pg_typeof(nth_value(d, 1) OVER ()), pg_typeof(max(di) OVER ()), pg_typeof(last_value(da) OVER ()), pg_typeof(lead(d, 1) OVER ()) FROM a361q_t ORDER BY x LIMIT 1;
CREATE FUNCTION a361q_f() RETURNS TABLE (a a361q_i, b int, c a361q_d[]) LANGUAGE sql AS $$ SELECT di, x, da FROM a361q_t $$;
SELECT pg_typeof(a), pg_typeof(f.b), pg_typeof(c) FROM a361q_f() f LIMIT 1;
CREATE FUNCTION a361q_o(OUT a a361q_i, OUT b text) LANGUAGE sql AS $$ SELECT 1, 'x' $$;
SELECT pg_typeof(a), pg_typeof(b) FROM a361q_o();
CREATE FUNCTION a361q_p(OUT a a361q_i, OUT b text) RETURNS SETOF record LANGUAGE plpgsql AS $$ BEGIN a := 1; b := 'x'; RETURN NEXT; END $$;
SELECT pg_typeof(a), pg_typeof(b) FROM a361q_p();
CREATE TABLE a361q_c2 AS SELECT f.a, f.c, lag(di) OVER (ORDER BY x) AS lg FROM a361q_f() f JOIN a361q_t ON f.b = x;
SELECT attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'a361q_c2'::regclass AND attnum > 0 ORDER BY attnum;
-- Still refused: an array of a domain against an array of its base type.
SELECT count(*) FROM a361q_t t1 WHERE EXISTS (SELECT 1 FROM a361q_t t2 WHERE t2.da = ARRAY[t1.d]::varchar[]);
DROP FUNCTION a361q_f(), a361q_o(), a361q_p();
DROP TABLE a361q_t, a361q_c, a361q_c2;
DROP DOMAIN a361q_d, a361q_i;
