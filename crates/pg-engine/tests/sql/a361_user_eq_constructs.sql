-- IS [NOT] DISTINCT FROM, NULLIF and IN over a type whose `=` is a user-defined operator with a SQL or
-- PL/pgSQL function (agent 361; found by agent 362). PostgreSQL 18.6 resolves `=` by name for each of them and
-- calls the user's operator; roll compared a composite by the built-in record comparison there (plain `=`
-- and `= ANY` called the operator already). The NULL rules stay the constructs' own: two NULLs aren't
-- distinct, one is; NULLIF of a NULL is its first value.
CREATE TYPE a361q_pt AS (x int, y int);
CREATE FUNCTION a361q_same_x(a361q_pt, a361q_pt) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN ($1).x = ($2).x; END $$;
CREATE OPERATOR = (LEFTARG = a361q_pt, RIGHTARG = a361q_pt, FUNCTION = a361q_same_x);
CREATE TABLE a361q_t (id int, p a361q_pt);
INSERT INTO a361q_t SELECT i, ROW(i % 4, i)::a361q_pt FROM generate_series(1, 2000) i;
INSERT INTO a361q_t VALUES (0, NULL);
INSERT INTO a361q_t VALUES (-1, ROW(NULL, NULL)::a361q_pt);
ANALYZE a361q_t;
SELECT count(*) FROM a361q_t WHERE p = ROW(2, 0)::a361q_pt;
SELECT count(*) FROM a361q_t WHERE p IS DISTINCT FROM ROW(2, 0)::a361q_pt;
SELECT count(*) FROM a361q_t WHERE p IS NOT DISTINCT FROM ROW(2, 0)::a361q_pt;
SELECT count(*) FROM a361q_t WHERE p IS DISTINCT FROM NULL::a361q_pt;
SELECT count(*) FROM a361q_t WHERE p IS NOT DISTINCT FROM NULL::a361q_pt;
SELECT count(*) FROM a361q_t WHERE NULLIF(p, ROW(2, 0)::a361q_pt) IS NULL;
SELECT count(*) FROM a361q_t WHERE p IN (ROW(2, 0)::a361q_pt, ROW(3, 0)::a361q_pt);
SELECT count(*) FROM a361q_t WHERE p IN (ROW(2, 0)::a361q_pt);
SELECT count(*) FROM a361q_t WHERE p NOT IN (ROW(2, 0)::a361q_pt, ROW(3, 0)::a361q_pt);
SELECT count(*) FROM a361q_t a JOIN a361q_t b ON a.p IS NOT DISTINCT FROM b.p WHERE a.id < 5;
SELECT count(*) FROM a361q_t a JOIN a361q_t b ON a.p IS DISTINCT FROM b.p WHERE a.id < 3 AND b.id < 9;
-- Two ROW constructors are compared field by field; NULLIF calls the operator.
SELECT ROW(1, 2)::a361q_pt IS DISTINCT FROM ROW(1, 3)::a361q_pt, NULLIF(ROW(1, 2)::a361q_pt, ROW(1, 3)::a361q_pt) IS NULL;
SELECT id, NULLIF(p, ROW(1, 0)::a361q_pt) FROM a361q_t WHERE id < 4 ORDER BY id;
-- A SQL function's operator, on a scalar type of its own domain.
CREATE FUNCTION a361q_mod10(int8, int8) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT $1 % 10 = $2 % 10';
CREATE OPERATOR === (LEFTARG = int8, RIGHTARG = int8, FUNCTION = a361q_mod10);
SELECT count(*) FROM a361q_t WHERE id::int8 === 13;
DROP OPERATOR === (int8, int8);
DROP FUNCTION a361q_mod10(int8, int8);
