-- The first row temporarily conflicts with the second. An inner INSERT ends
-- before the outer UPDATE has moved that second row out of the way.
CREATE TABLE xu(id int, v int UNIQUE DEFERRABLE INITIALLY IMMEDIATE);
CREATE TABLE xside(n int UNIQUE DEFERRABLE INITIALLY IMMEDIATE);
CREATE FUNCTION xside_f(i int) RETURNS int LANGUAGE plpgsql AS $$
BEGIN INSERT INTO xside VALUES (i); RETURN 1; END $$;
INSERT INTO xu VALUES (1, 1), (2, 2);
UPDATE xu SET v = v + xside_f(id);
SELECT * FROM xu ORDER BY id;

-- An inner duplicate must still fail inside the exception block.
CREATE FUNCTION xdup(i int) RETURNS int LANGUAGE plpgsql AS $$
BEGIN
  INSERT INTO xside VALUES (i);
  RETURN 0;
EXCEPTION WHEN unique_violation THEN RETURN 1;
END $$;
UPDATE xu SET v = v + xdup(id);
SELECT * FROM xu ORDER BY id;

-- A real outer conflict fails at statement end and rolls back the inner writes.
UPDATE xu SET v = 10 + xside_f(id + 10);
SELECT * FROM xside ORDER BY n;
SELECT * FROM xu ORDER BY id;
