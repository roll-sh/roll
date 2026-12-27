-- A sequence read as a table is read as the statement runs, not as it is planned
CREATE SEQUENCE sq;
CREATE VIEW v AS SELECT last_value, is_called FROM sq;
EXPLAIN SELECT * FROM sq;
EXPLAIN SELECT last_value FROM sq WHERE is_called;
EXPLAIN (VERBOSE) SELECT s.is_called FROM sq s;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT last_value FROM sq;
-- Beside nextval in one statement
SELECT nextval('sq'), last_value, is_called FROM sq;
SELECT * FROM v;
SELECT nextval('sq'), (SELECT last_value FROM sq), (SELECT last_value FROM v);
WITH a AS MATERIALIZED (SELECT nextval('sq') n) SELECT n, last_value FROM a, LATERAL (SELECT last_value FROM sq WHERE n > 0 OFFSET 0) s;
SELECT g, nextval('sq'), (SELECT last_value FROM sq WHERE g > 0) FROM generate_series(1, 3) g;
SELECT count(*) FROM sq a, sq b WHERE a.last_value = b.last_value;
-- A statement kept and run again
PREPARE p AS SELECT last_value, is_called FROM sq;
PREPARE w(int) AS SELECT last_value FROM v WHERE last_value > $1;
EXECUTE p;
EXECUTE w(1);
SELECT nextval('sq');
EXECUTE p;
EXECUTE w(1);
SELECT setval('sq', 100, false);
EXECUTE p;
EXECUTE w(1);
CREATE FUNCTION f() RETURNS text LANGUAGE plpgsql AS $$DECLARE o text := ''; BEGIN
  FOR i IN 1..8 LOOP PERFORM nextval('sq'); o := o || ' ' || (SELECT last_value FROM sq); END LOOP;
  RETURN o; END$$;
CREATE FUNCTION s() RETURNS bigint LANGUAGE sql AS 'SELECT last_value FROM sq';
SELECT f();
SELECT f(), s();
SELECT nextval('sq'), s();
CREATE TABLE k (a bigint DEFAULT nextval('sq'), b bigint);
INSERT INTO k (b) SELECT last_value FROM sq RETURNING *;
UPDATE k SET b = (SELECT last_value FROM sq) WHERE nextval('sq') > 0 RETURNING *;
-- A cursor reads it as it is fetched; so does a later statement of a transaction with one snapshot
BEGIN ISOLATION LEVEL REPEATABLE READ;
DECLARE c CURSOR FOR SELECT last_value FROM sq;
SELECT nextval('sq');
FETCH c;
SELECT nextval('sq');
SELECT last_value FROM sq;
COMMIT;
SELECT last_value FROM sq FOR UPDATE;
SELECT last_value FROM k, sq FOR SHARE OF sq;
SELECT last_value > 0 FROM k, sq FOR SHARE OF k;
-- Another rights' owner; the sequence made again
CREATE ROLE a373_nobody;
SET ROLE a373_nobody;
SELECT last_value FROM sq;
RESET ROLE;
DROP ROLE a373_nobody;
ALTER SEQUENCE sq RESTART WITH 7;
EXECUTE p;
DROP VIEW v;
DROP SEQUENCE sq CASCADE;
CREATE SEQUENCE sq START 50;
EXECUTE p;
