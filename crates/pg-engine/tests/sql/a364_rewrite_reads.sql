-- A function called for a row that ALTER TABLE writes again sees the table as it was: all of its old rows, whatever it asks by.
CREATE FUNCTION a364_see() RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT count(*) || ' ' || sum(id) || ' ' || min(x) FROM a364_r); END $$;
CREATE FUNCTION a364_next(i int) RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT x FROM a364_r WHERE id = i + 1); END $$;
CREATE FUNCTION a364_imm(i int) RETURNS text IMMUTABLE LANGUAGE plpgsql AS $$ BEGIN RETURN i || ' of ' || (SELECT count(*) FROM a364_r); END $$;
CREATE TABLE a364_r (id int PRIMARY KEY, x text);
INSERT INTO a364_r SELECT g, 'r' || g FROM generate_series(1, 4) g;
ALTER TABLE a364_r ADD a text DEFAULT a364_see();
ALTER TABLE a364_r ALTER a TYPE varchar USING a364_next(id);
ALTER TABLE a364_r ADD b text GENERATED ALWAYS AS (a364_imm(id)) STORED;
SELECT * FROM a364_r ORDER BY id;
-- By an index too.
SET enable_seqscan = off;
ALTER TABLE a364_r ALTER a TYPE text USING a364_next(id - 1);
RESET enable_seqscan;
SELECT id, a FROM a364_r ORDER BY id;
-- What its own transaction did to it before.
BEGIN;
DELETE FROM a364_r WHERE id = 2;
INSERT INTO a364_r VALUES (50, 'new');
SAVEPOINT a;
ALTER TABLE a364_r ADD c text DEFAULT a364_see();
ALTER TABLE a364_r ADD d text DEFAULT a364_see();
SELECT id, c, d FROM a364_r ORDER BY id;
ROLLBACK TO a;
ALTER TABLE a364_r ADD c text DEFAULT a364_see();
COMMIT;
SELECT id, c FROM a364_r ORDER BY id;
-- What the function writes there goes with the old rows.
CREATE FUNCTION a364_write(i int) RETURNS text LANGUAGE plpgsql AS $$ BEGIN INSERT INTO a364_r VALUES (-i, 'put'); RETURN (SELECT count(*) FROM a364_r); END $$;
ALTER TABLE a364_r ALTER a TYPE varchar USING a364_write(id);
SELECT id, a FROM a364_r ORDER BY id;
-- It fails half way.
CREATE FUNCTION a364_fail(i int) RETURNS text LANGUAGE plpgsql AS $$ BEGIN IF i = 4 THEN RAISE EXCEPTION 'at 4, of %', (SELECT count(*) FROM a364_r); END IF; RETURN i; END $$;
ALTER TABLE a364_r ALTER a TYPE text USING a364_fail(id);
SELECT count(*) FROM a364_r;
-- A partitioned table's other partitions, and its own.
ALTER TABLE a364_r RENAME TO a364_old;
CREATE TABLE a364_r (id int, x text) PARTITION BY RANGE (id);
CREATE TABLE a364_r1 PARTITION OF a364_r FOR VALUES FROM (0) TO (3);
CREATE TABLE a364_r2 PARTITION OF a364_r FOR VALUES FROM (3) TO (9);
INSERT INTO a364_r SELECT g, 'r' || g FROM generate_series(1, 4) g;
ALTER TABLE a364_r ADD c text DEFAULT a364_see();
SELECT * FROM a364_r ORDER BY id;
DROP TABLE a364_r, a364_old;
DROP FUNCTION a364_see(), a364_next(int), a364_imm(int), a364_write(int), a364_fail(int);
