-- A query string of several statements (`\;` sends them as one simple query) is read a statement at a
-- time, each through its template and the plan kept for it (agent 361). What PostgreSQL does with such a
-- string stays: it is parsed whole before any of it runs, each statement is analyzed as it comes to run,
-- the string is one implicit transaction, and positions count from the string's start.
CREATE TABLE a361p_t (id int PRIMARY KEY, v int, s text);
INSERT INTO a361p_t SELECT i, i * 10, 'r' || i FROM generate_series(1, 2000) i;
ANALYZE a361p_t;
-- One statement many times, its literals of several lengths; the string again with other values.
SELECT v FROM a361p_t WHERE id = 7 \; SELECT v FROM a361p_t WHERE id = 77 \; SELECT v FROM a361p_t WHERE id = 777 \; SELECT v, s FROM a361p_t WHERE id = 1777;
SELECT v FROM a361p_t WHERE id = 8 \; SELECT v FROM a361p_t WHERE id = 88 \; SELECT v FROM a361p_t WHERE id = 888 \; SELECT v, s FROM a361p_t WHERE id = 1888;
SELECT v FROM a361p_t WHERE id = 9 \; SELECT v FROM a361p_t WHERE id = 99 \; SELECT v FROM a361p_t WHERE id = 999 \; SELECT v, s FROM a361p_t WHERE id = 1999;
-- Writes and reads of them in one string, twice.
UPDATE a361p_t SET v = v + 1 WHERE id = 5 \; SELECT v FROM a361p_t WHERE id = 5 \; INSERT INTO a361p_t VALUES (3001, 1, 'new') \; DELETE FROM a361p_t WHERE id = 3001 \; SELECT count(*) FROM a361p_t;
UPDATE a361p_t SET v = v + 2 WHERE id = 6 \; SELECT v FROM a361p_t WHERE id = 6 \; INSERT INTO a361p_t VALUES (3002, 2, 'new') \; DELETE FROM a361p_t WHERE id = 3002 \; SELECT count(*) FROM a361p_t;
-- Statements without a literal between them, blanks, comments and empty statements.
BEGIN \; UPDATE a361p_t SET v = v + 1 WHERE id = 10 \; SELECT v FROM a361p_t WHERE id = 10 \; END;
SELECT 1 \; \; -- nothing; here
  /* nor; here */ SELECT 'a;b' AS "x;y" \;
  SELECT 3 ;
-- A later statement right after its semicolon, a dollar-quoted string, an escape string.
SELECT 11\;SELECT 12\;SELECT 13;
SELECT $$a;b$$ \; SELECT 22;
SELECT E'a\';b' \; SELECT 32;
-- A statement's error: its position counts from the string's start (bytes before it of more than one
-- character too), and it is the same the second time, through the template.
SELECT v FROM a361p_t WHERE id = 1 \; SELECT nosuch FROM a361p_t WHERE id = 2;
SELECT v FROM a361p_t WHERE id = 3 \; SELECT nosuch FROM a361p_t WHERE id = 4;
SELECT 'é' \; SELECT 'éé', v FROM a361p_t WHERE id = 12 \; SELECT v FROM a361p_t WHERE nosuch = 13;
SELECT 1 \; SELECT 'x'::int;
SELECT 2 \; SELECT 'y'::int;
SELECT v FROM a361p_t WHERE id = 1 \; SELECT v FROM a361p_t WHERE id = 'z';
-- A syntax error anywhere: nothing of the string runs.
INSERT INTO a361p_t VALUES (4001, 1, 'not') \; SELEC 2;
INSERT INTO a361p_t VALUES (4002, 1, 'not') \; SELECT 1 \; SELECT 3 + \; SELECT 4;
SELECT count(*) FROM a361p_t WHERE id > 4000;
-- The string is one transaction: a later statement's error takes the earlier ones' writes with it; a
-- COMMIT inside ends it, and the statements after are another.
INSERT INTO a361p_t VALUES (5001, 1, 'gone') \; SELECT 1 / 0;
SELECT count(*) FROM a361p_t WHERE id > 5000;
INSERT INTO a361p_t VALUES (5002, 1, 'kept') \; COMMIT \; INSERT INTO a361p_t VALUES (5003, 1, 'gone') \; SELECT 1 / 0;
SELECT id, s FROM a361p_t WHERE id > 5000 ORDER BY id;
BEGIN \; INSERT INTO a361p_t VALUES (5004, 1, 'undone') \; ROLLBACK \; SELECT count(*) FROM a361p_t WHERE id > 5003;
BEGIN \; INSERT INTO a361p_t VALUES (5005, 1, 'open');
SELECT count(*) FROM a361p_t WHERE id > 5003;
ROLLBACK;
-- A statement is analyzed when it comes to run: what an earlier one of the string made is there.
CREATE TABLE a361p_u (a int, b text) \; INSERT INTO a361p_u VALUES (1, 'one') \; SELECT a, b FROM a361p_u WHERE a = 1;
ALTER TABLE a361p_u ADD COLUMN c int DEFAULT 5 \; SELECT a, c FROM a361p_u WHERE a = 1 \; DROP TABLE a361p_u \; SELECT a FROM a361p_u WHERE a = 1;
SET search_path = pg_catalog \; SELECT count(*) FROM a361p_t WHERE id = 1;
RESET search_path \; SELECT count(*) FROM a361p_t WHERE id = 1;
-- SELECT INTO, a set-returning call, a prepared statement's use.
SELECT id, v INTO a361p_c FROM a361p_t WHERE id = 3 \; SELECT v FROM a361p_c WHERE id = 3;
PREPARE a361p_p(int) AS SELECT v FROM a361p_t WHERE id = $1 \; EXECUTE a361p_p(4) \; EXECUTE a361p_p(44) \; DEALLOCATE a361p_p;
DROP TABLE a361p_c;
DROP TABLE a361p_t;
