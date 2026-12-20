-- PL/pgSQL returns a row as it is when its fields are of the result row's types, as declared, and refuses it
-- otherwise: RETURN and RETURN NEXT convert by position and coerce nothing (agent 363). A value of a domain's base
-- type is not of the domain; an untyped literal is of no type. roll compared base types at RETURN, and at RETURN
-- NEXT cast the row to the result type, so it returned what PostgreSQL refuses.
CREATE DOMAIN a363q_d AS int CHECK (VALUE > 0);
CREATE TYPE a363q_c AS (f a363q_d, g int);
CREATE TYPE a363q_b AS (f int, g int);
CREATE TABLE a363q_t (f a363q_d, g int);
INSERT INTO a363q_t VALUES (1, 2);
-- RETURN
CREATE FUNCTION a363q_r1(i int) RETURNS a363q_c LANGUAGE plpgsql AS $$ BEGIN RETURN ROW(i, 2); END $$;
SELECT a363q_r1(1);
CREATE FUNCTION a363q_r2(i int) RETURNS a363q_c LANGUAGE plpgsql AS $$ BEGIN RETURN ROW(i::a363q_d, 2); END $$;
SELECT a363q_r2(1);
CREATE FUNCTION a363q_r3(i int) RETURNS a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN SELECT i, 2 INTO r; RETURN r; END $$;
SELECT a363q_r3(1);
CREATE FUNCTION a363q_r4() RETURNS a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN SELECT f, g INTO r FROM a363q_t; RETURN r; END $$;
SELECT a363q_r4();
CREATE FUNCTION a363q_r5(i int) RETURNS a363q_c LANGUAGE plpgsql AS $$ DECLARE v a363q_b; BEGIN v.f := i; v.g := 2; RETURN v; END $$;
SELECT a363q_r5(1);
CREATE FUNCTION a363q_r6() RETURNS a363q_c LANGUAGE plpgsql AS $$ DECLARE v a363q_t; BEGIN SELECT * INTO v FROM a363q_t; RETURN v; END $$;
SELECT a363q_r6();
CREATE FUNCTION a363q_rb(i int) RETURNS a363q_b LANGUAGE sql AS $$ SELECT i, 2 $$;
CREATE FUNCTION a363q_r8(i int) RETURNS a363q_c LANGUAGE plpgsql AS $$ BEGIN RETURN a363q_rb(i); END $$;
SELECT a363q_r8(1);
-- (A record assigned a row expression, and one read in a loop.)
CREATE FUNCTION a363q_r9(i int) RETURNS a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN r := ROW(i, 2); RETURN r; END $$;
SELECT a363q_r9(1);
CREATE FUNCTION a363q_r10(i int) RETURNS a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN r := ROW(i::a363q_d, 2); RETURN r; END $$;
SELECT a363q_r10(1);
CREATE FUNCTION a363q_r11() RETURNS a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN FOR r IN SELECT f, g FROM a363q_t LOOP RETURN r; END LOOP; RETURN NULL; END $$;
SELECT a363q_r11();
-- (The other way round: a field of the domain where the result has the base type.)
CREATE FUNCTION a363q_r12(i int) RETURNS a363q_b LANGUAGE plpgsql AS $$ BEGIN RETURN ROW(i::a363q_d, 2); END $$;
SELECT a363q_r12(1);
CREATE FUNCTION a363q_r13() RETURNS a363q_b LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN SELECT f, g INTO r FROM a363q_t; RETURN r; END $$;
SELECT a363q_r13();
-- RETURN NEXT
CREATE FUNCTION a363q_s1(i int) RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT ROW(i, 2); END $$;
SELECT * FROM a363q_s1(1);
CREATE FUNCTION a363q_s2(i int) RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT ROW(i::a363q_d, 2); RETURN NEXT ROW((i + 1)::a363q_d, 3); END $$;
SELECT * FROM a363q_s2(1);
SELECT * FROM a363q_s2(0);
CREATE FUNCTION a363q_s3(i int) RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN SELECT i, 2 INTO r; RETURN NEXT r; END $$;
SELECT * FROM a363q_s3(1);
CREATE FUNCTION a363q_s4(i int) RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ DECLARE v a363q_b; BEGIN v.f := i; v.g := 2; RETURN NEXT v; END $$;
SELECT * FROM a363q_s4(1);
CREATE FUNCTION a363q_s5(i int) RETURNS SETOF a363q_b LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT ROW(i, 'x'::text); END $$;
SELECT * FROM a363q_s5(1);
CREATE FUNCTION a363q_s6(i int) RETURNS SETOF a363q_b LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT ROW(i); END $$;
SELECT * FROM a363q_s6(1);
CREATE FUNCTION a363q_s7(i int) RETURNS SETOF a363q_b LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT ROW(i, '2'); END $$;
SELECT * FROM a363q_s7(1);
CREATE FUNCTION a363q_s8(i int) RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ DECLARE v a363q_c; BEGIN v.f := i; v.g := 2; RETURN NEXT v; v.g := 3; RETURN NEXT v; END $$;
SELECT * FROM a363q_s8(1);
CREATE FUNCTION a363q_s9() RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN FOR r IN SELECT f, g FROM a363q_t LOOP RETURN NEXT r; END LOOP; END $$;
SELECT * FROM a363q_s9();
CREATE FUNCTION a363q_s10() RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ DECLARE v a363q_t; BEGIN FOR v IN SELECT * FROM a363q_t LOOP RETURN NEXT v; END LOOP; END $$;
SELECT * FROM a363q_s10();
CREATE FUNCTION a363q_s11(i int) RETURNS SETOF a363q_b LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT ROW(i, 2); RETURN NEXT NULL; RETURN NEXT ROW(i + 1, NULL::int); END $$;
SELECT * FROM a363q_s11(1);
CREATE FUNCTION a363q_s12(i int) RETURNS SETOF a363q_b LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT i; END $$;
SELECT * FROM a363q_s12(1);
CREATE FUNCTION a363q_s13(i int) RETURNS SETOF a363q_b LANGUAGE plpgsql AS $$ DECLARE v a363q_c; BEGIN v.f := i; v.g := 2; RETURN NEXT v; END $$;
SELECT * FROM a363q_s13(1);
-- (A record a loop, a cursor or a dynamic query filled has its query's columns' types: agent 361's review.)
CREATE FUNCTION a363q_s15() RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN FOR r IN SELECT 0 AS f, 2 AS g LOOP RETURN NEXT r; END LOOP; END $$;
SELECT * FROM a363q_s15();
SELECT (a363q_s15()).f;
CREATE TABLE a363q_k AS SELECT * FROM a363q_s15();
CREATE FUNCTION a363q_s16() RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; c CURSOR FOR SELECT 0 AS f, 2 AS g; BEGIN OPEN c; FETCH c INTO r; RETURN NEXT r; CLOSE c; END $$;
SELECT * FROM a363q_s16();
CREATE FUNCTION a363q_s17() RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN EXECUTE 'SELECT 0 AS f, 2 AS g' INTO r; RETURN NEXT r; END $$;
SELECT * FROM a363q_s17();
CREATE FUNCTION a363q_s18() RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN FOR r IN EXECUTE 'SELECT f, g FROM a363q_t' LOOP RETURN NEXT r; END LOOP; FOR r IN EXECUTE 'SELECT 0 AS f, 2 AS g' LOOP RETURN NEXT r; END LOOP; END $$;
SELECT * FROM a363q_s18();
CREATE FUNCTION a363q_r14() RETURNS a363q_c LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN FOR r IN SELECT 0 AS f, 2 AS g LOOP RETURN r; END LOOP; RETURN NULL; END $$;
SELECT a363q_r14();
-- (A sub-select's row whose fields are of the result's types is returned.)
CREATE FUNCTION a363q_s19() RETURNS SETOF a363q_c LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT (SELECT ROW(f, g) FROM a363q_t); END $$;
SELECT * FROM a363q_s19();
SELECT count(*) FROM pg_class WHERE relname = 'a363q_k';
-- (Scalars are cast as before.)
CREATE FUNCTION a363q_s14(i int) RETURNS SETOF numeric LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT i; RETURN NEXT '2.5'; END $$;
SELECT * FROM a363q_s14(1);
DROP FUNCTION a363q_r1(int), a363q_r2(int), a363q_r3(int), a363q_r4(), a363q_r5(int), a363q_r6(), a363q_r8(int), a363q_rb(int), a363q_r9(int), a363q_r10(int), a363q_r11(), a363q_r12(int), a363q_r13();
DROP FUNCTION a363q_s1(int), a363q_s2(int), a363q_s3(int), a363q_s4(int), a363q_s5(int), a363q_s6(int), a363q_s7(int), a363q_s8(int), a363q_s9(), a363q_s10(), a363q_s11(int), a363q_s12(int), a363q_s13(int), a363q_s14(int), a363q_s15(), a363q_s16(), a363q_s17(), a363q_s18(), a363q_s19(), a363q_r14();
DROP TABLE a363q_t;
DROP TYPE a363q_c, a363q_b;
DROP DOMAIN a363q_d;
