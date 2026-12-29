-- The body of a function that RETURNS SETOF void is checked as it is created, and what it reads is known, as any other's.
CREATE TABLE a365vs_t (a int, b int);
CREATE FUNCTION a365vs_1() RETURNS SETOF void LANGUAGE sql AS 'SELECT zz FROM a365vs_t';
CREATE FUNCTION a365vs_1() RETURNS SETOF void LANGUAGE sql AS 'SELECT 1; SELECT zz FROM a365vs_t';
CREATE FUNCTION a365vs_1() RETURNS SETOF void LANGUAGE sql AS 'INSERT INTO a365vs_none VALUES (1)';
CREATE FUNCTION a365vs_1() RETURNS SETOF void LANGUAGE sql BEGIN ATOMIC SELECT zz FROM a365vs_t; END;
CREATE FUNCTION a365vs_1() RETURNS SETOF void LANGUAGE sql BEGIN ATOMIC INSERT INTO a365vs_t (a) VALUES (1); END;
CREATE FUNCTION a365vs_2() RETURNS SETOF void LANGUAGE sql BEGIN ATOMIC SELECT b FROM a365vs_t; INSERT INTO a365vs_t (b) SELECT 7; END;
SELECT count(*) FROM a365vs_1(); SELECT a365vs_1(); SELECT * FROM a365vs_2(); SELECT * FROM a365vs_t ORDER BY a, b;
SELECT p.proname, count(*) FROM pg_depend d JOIN pg_proc p ON p.oid = d.objid WHERE d.classid = 'pg_proc'::regclass AND d.refobjid = 'a365vs_t'::regclass GROUP BY 1 ORDER BY 1;
DROP TABLE a365vs_t;
ALTER TABLE a365vs_t DROP COLUMN b;
ALTER TABLE a365vs_t RENAME COLUMN a TO aa; ALTER TABLE a365vs_t RENAME TO a365vs_u;
SELECT pg_get_functiondef('a365vs_1()'::regprocedure);
SELECT a365vs_1(); SELECT * FROM a365vs_2(); SELECT * FROM a365vs_u ORDER BY aa, b;
DROP TABLE a365vs_u CASCADE;
SELECT count(*) FROM pg_proc WHERE proname LIKE 'a365vs%';
