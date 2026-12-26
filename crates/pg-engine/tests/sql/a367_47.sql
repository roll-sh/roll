-- A holdable cursor is held by its transaction's commit, not by running to its end.
BEGIN;
DECLARE h CURSOR WITH HOLD FOR VALUES (1),(2);
FETCH ALL h;
ROLLBACK;
FETCH h;
BEGIN;
SAVEPOINT s;
DECLARE h CURSOR WITH HOLD FOR SELECT i FROM generate_series(1,3) i;
MOVE ALL h;
ROLLBACK TO s;
SELECT name FROM pg_cursors;
DECLARE h CURSOR WITH HOLD FOR SELECT i FROM generate_series(1,3) i;
COMMIT;
BEGIN;
SAVEPOINT s;
FETCH h;
ROLLBACK TO s;
ROLLBACK;
FETCH h;
CLOSE h;
-- One whose query failed can't be.
BEGIN;
DECLARE h CURSOR WITH HOLD FOR SELECT 1/(i-2) FROM generate_series(1,3) i;
SAVEPOINT s;
FETCH ALL h;
ROLLBACK TO s;
COMMIT;
SELECT name FROM pg_cursors;
-- A PL/pgSQL block's exception takes the cursors the block opened.
CREATE FUNCTION open47(fail bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE c refcursor := 'c47';
BEGIN
  BEGIN
    OPEN c FOR SELECT 1;
    IF fail THEN RAISE 'no'; END IF;
  EXCEPTION WHEN raise_exception THEN NULL;
  END;
  RETURN (SELECT string_agg(name, ',') FROM pg_cursors);
END $$;
BEGIN;
SELECT open47(true);
SELECT open47(false);
ROLLBACK;
DROP FUNCTION open47;
