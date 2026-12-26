-- The unreferenced CTE finishes after the main UPDATE.
CREATE TABLE w(id int, v int UNIQUE DEFERRABLE INITIALLY IMMEDIATE);
INSERT INTO w VALUES (1, 1), (2, 2);
WITH a AS (UPDATE w SET v = 3 WHERE id = 2 RETURNING 1)
UPDATE w SET v = 2 WHERE id = 1;
SELECT * FROM w ORDER BY id;
WITH a AS (UPDATE w SET v = 2 WHERE id = 2 RETURNING 1)
SELECT count(*) FROM a;

-- A referential action creates a genuine duplicate during AFTER triggers.
CREATE TABLE parent(id int PRIMARY KEY);
CREATE TABLE child(pid int DEFAULT 0 UNIQUE DEFERRABLE INITIALLY IMMEDIATE
    REFERENCES parent ON DELETE SET DEFAULT);
INSERT INTO parent VALUES (0), (1), (2);
INSERT INTO child VALUES (1), (2);
DO $$
BEGIN
  DELETE FROM parent WHERE id IN (1, 2);
EXCEPTION WHEN unique_violation THEN
  RAISE NOTICE 'caught';
END $$;
SELECT * FROM child ORDER BY pid;
BEGIN;
DELETE FROM parent WHERE id IN (1, 2);
SELECT * FROM child ORDER BY pid;
ROLLBACK;
