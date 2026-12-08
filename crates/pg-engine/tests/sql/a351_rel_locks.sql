-- max_prepared_transactions: 2
-- A session's relation locks, as pg_locks shows them (PostgreSQL 18.6), after each way a lock
-- it holds is released: ROLLBACK TO SAVEPOINT, a subtransaction's error (in a block and in a
-- PL/pgSQL exception block, inside one statement), the transaction's end by COMMIT, ROLLBACK
-- or an error, and PREPARE TRANSACTION. The next statement that needs a released lock takes it
-- again; one taken before the savepoint stays.

CREATE TABLE a351l_a (id int, v int);
CREATE TABLE a351l_b (id int, v int);
INSERT INTO a351l_a VALUES (1, 0);
INSERT INTO a351l_b VALUES (1, 0);
CREATE VIEW a351l_locks AS
  SELECT relation::regclass::text AS rel, mode, granted FROM pg_locks
  WHERE locktype = 'relation' AND pid = pg_backend_pid()
    AND relation IN ('a351l_a'::regclass, 'a351l_b'::regclass);

-- ROLLBACK TO: the savepoint's lock goes, and is taken again.
BEGIN;
SAVEPOINT s1;
SELECT v FROM a351l_a;
SELECT * FROM a351l_locks ORDER BY 1, 2;
ROLLBACK TO s1;
SELECT * FROM a351l_locks ORDER BY 1, 2;
SELECT v FROM a351l_a;
SELECT * FROM a351l_locks ORDER BY 1, 2;
-- One held before the savepoint stays; a stronger one taken in it goes.
SAVEPOINT s2;
UPDATE a351l_a SET v = v + 1;
SELECT v FROM a351l_a;
SELECT * FROM a351l_locks ORDER BY 1, 2;
ROLLBACK TO s2;
SELECT * FROM a351l_locks ORDER BY 1, 2;
UPDATE a351l_a SET v = v + 1;
SELECT * FROM a351l_locks ORDER BY 1, 2;
-- A subtransaction's error releases its locks before ROLLBACK TO.
SAVEPOINT s3;
SELECT v FROM a351l_b;
SELECT 1 / 0;
ROLLBACK TO s3;
SELECT * FROM a351l_locks ORDER BY 1, 2;
SELECT v FROM a351l_b;
SELECT * FROM a351l_locks ORDER BY 1, 2;
-- RELEASE keeps them.
SAVEPOINT s4;
UPDATE a351l_b SET v = v + 1;
RELEASE s4;
SELECT * FROM a351l_locks ORDER BY 1, 2;
UPDATE a351l_b SET v = v + 1;
SELECT * FROM a351l_locks ORDER BY 1, 2;
COMMIT;
SELECT * FROM a351l_locks ORDER BY 1, 2;

-- COMMIT, then the next transaction.
BEGIN;
SELECT v FROM a351l_a;
SELECT * FROM a351l_locks ORDER BY 1, 2;
COMMIT;
BEGIN;
SELECT v FROM a351l_a;
UPDATE a351l_a SET v = v + 1;
SELECT * FROM a351l_locks ORDER BY 1, 2;
ROLLBACK;

-- An error ends the transaction.
BEGIN;
SELECT v FROM a351l_b;
SELECT 1 / 0;
ROLLBACK;
SELECT * FROM a351l_locks ORDER BY 1, 2;
BEGIN;
SELECT v FROM a351l_b;
SELECT * FROM a351l_locks ORDER BY 1, 2;
COMMIT;

-- A PL/pgSQL exception block: its subtransaction's lock goes, inside one statement, and the
-- next statement of the function takes it again.
CREATE FUNCTION a351l_f() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  r text := '';
BEGIN
  BEGIN
    PERFORM v FROM a351l_b;
    r := r || (SELECT count(*) FROM a351l_locks WHERE rel = 'a351l_b')::text;
    PERFORM 1 / 0;
  EXCEPTION WHEN division_by_zero THEN
    r := r || '/' || (SELECT count(*) FROM a351l_locks WHERE rel = 'a351l_b')::text;
  END;
  PERFORM v FROM a351l_b;
  RETURN r || '/' || (SELECT count(*) FROM a351l_locks WHERE rel = 'a351l_b')::text;
END
$$;
BEGIN;
SELECT a351l_f();
SELECT a351l_f();
COMMIT;

-- PREPARE TRANSACTION: the session holds nothing after it, and takes its locks again.
BEGIN;
SELECT v FROM a351l_b;
UPDATE a351l_a SET v = v + 1;
SELECT * FROM a351l_locks ORDER BY 1, 2;
PREPARE TRANSACTION 'a351l_p';
SELECT * FROM a351l_locks ORDER BY 1, 2;
BEGIN;
SELECT v FROM a351l_b;
SELECT * FROM a351l_locks ORDER BY 1, 2;
COMMIT;
SELECT relation::regclass::text AS rel, mode, granted FROM pg_locks
  WHERE locktype = 'relation' AND pid IS NULL AND relation IN ('a351l_a'::regclass, 'a351l_b'::regclass)
  ORDER BY 1, 2;
COMMIT PREPARED 'a351l_p';
SELECT v FROM a351l_a;

DROP FUNCTION a351l_f();
DROP VIEW a351l_locks;
DROP TABLE a351l_a, a351l_b;
