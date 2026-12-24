-- An ALTER that PostgreSQL makes without rewriting the table leaves each row its ctid, also
-- rolled back; whatever finds rows by their ctid (a join, UPDATE, DELETE, MERGE, WHERE CURRENT
-- OF) finds them afterwards.
CREATE TABLE a365_ctk (id int8 PRIMARY KEY, x int4, v varchar(20), w int8);
INSERT INTO a365_ctk SELECT g, g, 'v' || g, g FROM generate_series(1, 400) g;
UPDATE a365_ctk SET w = w + 1 WHERE id % 3 = 0;
CREATE TABLE a365_ctk_was AS SELECT id, ctid AS c FROM a365_ctk;
CREATE FUNCTION a365_ctk_kept(OUT same int8, OUT hit int8, OUT changed int8) LANGUAGE plpgsql AS $$
BEGIN
  SELECT count(*) INTO same FROM a365_ctk t JOIN a365_ctk_was w ON w.id = t.id AND w.c = t.ctid;
  SELECT count(*) INTO hit FROM a365_ctk WHERE ctid = ANY (ARRAY(SELECT c FROM a365_ctk_was));
  UPDATE a365_ctk t SET x = x FROM (SELECT ctid AS c, id FROM a365_ctk OFFSET 0) q WHERE q.c = t.ctid AND q.id % 7 = 0;
  GET DIAGNOSTICS changed = ROW_COUNT;
  TRUNCATE a365_ctk_was;
  INSERT INTO a365_ctk_was SELECT id, ctid FROM a365_ctk;
END $$;
SELECT * FROM a365_ctk_kept();
ALTER TABLE a365_ctk ALTER id TYPE int8;
SELECT * FROM a365_ctk_kept();
ALTER TABLE a365_ctk ALTER w TYPE int8;
SELECT * FROM a365_ctk_kept();
ALTER TABLE a365_ctk ALTER v TYPE varchar(40);
SELECT * FROM a365_ctk_kept();
ALTER TABLE a365_ctk ALTER v TYPE text;
SELECT * FROM a365_ctk_kept();
ALTER TABLE a365_ctk ADD z int DEFAULT 5;
SELECT * FROM a365_ctk_kept();
ALTER TABLE a365_ctk DROP z;
SELECT * FROM a365_ctk_kept();
CREATE TABLE a365_ctk_p (LIKE a365_ctk) PARTITION BY RANGE (id);
ALTER TABLE a365_ctk_p ATTACH PARTITION a365_ctk DEFAULT;
SELECT * FROM a365_ctk_kept();
ALTER TABLE a365_ctk_p DETACH PARTITION a365_ctk;
-- Rolled back.
BEGIN;
ALTER TABLE a365_ctk ALTER id TYPE int8;
UPDATE a365_ctk SET x = -1 WHERE id = 9;
ROLLBACK;
SELECT * FROM a365_ctk_kept();
BEGIN;
SAVEPOINT s;
ALTER TABLE a365_ctk ALTER w TYPE int8;
ROLLBACK TO s;
SELECT * FROM a365_ctk_kept();
COMMIT;
SELECT * FROM a365_ctk_kept();
BEGIN;
SAVEPOINT s;
ALTER TABLE a365_ctk ADD z int DEFAULT 4;
RELEASE s;
ROLLBACK;
SELECT * FROM a365_ctk_kept();
ALTER TABLE a365_ctk ALTER v TYPE varchar(60), ALTER x TYPE int4 USING 1 / (x - x);
SELECT * FROM a365_ctk_kept();
BEGIN;
ALTER TABLE a365_ctk ALTER x TYPE int8;
ROLLBACK;
SELECT * FROM a365_ctk_kept();
-- A cursor's row, a row MERGE meets and one deleted, by ctid after an ALTER.
ALTER TABLE a365_ctk ALTER id TYPE int8;
BEGIN;
DECLARE c CURSOR FOR SELECT id FROM a365_ctk WHERE id BETWEEN 80 AND 90 ORDER BY id FOR UPDATE;
MOVE 3 IN c;
UPDATE a365_ctk SET x = -2 WHERE CURRENT OF c;
COMMIT;
MERGE INTO a365_ctk t USING (SELECT ctid AS c FROM a365_ctk WHERE id IN (70, 71) OFFSET 0) q ON q.c = t.ctid
  WHEN MATCHED THEN UPDATE SET x = -3;
DELETE FROM a365_ctk t USING (SELECT ctid AS c FROM a365_ctk WHERE id = 60 OFFSET 0) q WHERE q.c = t.ctid;
SELECT id, x FROM a365_ctk WHERE x < 0 ORDER BY id;
SELECT count(*) FROM a365_ctk;
DROP TABLE a365_ctk_p, a365_ctk_was, a365_ctk;
DROP FUNCTION a365_ctk_kept();
-- The values stay too: a NULL stored in a column added with a default stays NULL, and rows from
-- before the column show the default still; no row gets a new xmin.
CREATE TABLE a365_ctk (id int8 PRIMARY KEY, a varchar(10), i int4);
INSERT INTO a365_ctk SELECT g, 'v' || g, g FROM generate_series(1, 4) g;
ALTER TABLE a365_ctk ADD m varchar(8) DEFAULT 'miss', ADD k int4 DEFAULT 5;
UPDATE a365_ctk SET m = NULL, k = NULL WHERE id = 3;
INSERT INTO a365_ctk VALUES (5, 'v5', 5, 'given', 6);
CREATE TABLE a365_ctk_was AS SELECT id, xmin::text AS x, ctid AS c FROM a365_ctk;
ALTER TABLE a365_ctk ALTER id TYPE int8;
ALTER TABLE a365_ctk ALTER m TYPE varchar(20);
ALTER TABLE a365_ctk ALTER m TYPE text, ALTER a TYPE text;
ALTER TABLE a365_ctk ALTER k TYPE oid;
ALTER TABLE a365_ctk ADD g int GENERATED ALWAYS AS (i + 1) VIRTUAL;
SELECT t.id, m, k, g, t.ctid = c AND t.xmin::text = x AS same FROM a365_ctk t JOIN a365_ctk_was w USING (id) ORDER BY id;
SELECT attname, atthasmissing, attmissingval FROM pg_attribute WHERE attrelid = 'a365_ctk'::regclass AND attnum > 0 ORDER BY attnum;
ALTER TABLE a365_ctk ALTER k TYPE int8;
SELECT id, m, k FROM a365_ctk ORDER BY id;
DROP TABLE a365_ctk, a365_ctk_was;
-- Which changes of a type rewrite the table: an updated row's ctid says so.
CREATE TABLE a365_ctk (id int, a interval, b interval(3), c interval day to second, d time, e timestamp(3), f numeric(6,2));
INSERT INTO a365_ctk VALUES (0);
UPDATE a365_ctk SET a = '1 day 2.123456s', b = '1 day 2.1234s', c = '1 day 2.5s', d = '1:02:03.456789', e = '2024-01-01 1:02:03.4567', f = 1.25;
ALTER TABLE a365_ctk ALTER a TYPE interval(6), ALTER d TYPE time(6), ALTER e TYPE timestamp(4), ALTER f TYPE numeric(9,2);
SELECT ctid, * FROM a365_ctk;
ALTER TABLE a365_ctk ALTER b TYPE interval(4);
SELECT ctid FROM a365_ctk;
ALTER TABLE a365_ctk ALTER a TYPE interval second;
SELECT ctid FROM a365_ctk;
ALTER TABLE a365_ctk ALTER c TYPE interval day;
SELECT ctid, c FROM a365_ctk;
UPDATE a365_ctk SET id = 1;
ALTER TABLE a365_ctk ALTER d TYPE time(3);
SELECT ctid, d FROM a365_ctk;
DROP TABLE a365_ctk;
-- An index a failed CREATE INDEX CONCURRENTLY left invalid is built by what gives the table new
-- files, or fails as it did; a unique one not by VACUUM FULL, CLUSTER or TRUNCATE.
CREATE TABLE a365_ctk (id int PRIMARY KEY, v int, w text);
INSERT INTO a365_ctk SELECT g, g % 5, g FROM generate_series(1, 20) g;
CREATE UNIQUE INDEX CONCURRENTLY a365_ctk_v ON a365_ctk (v);
CREATE INDEX CONCURRENTLY a365_ctk_e ON a365_ctk ((10 / v));
ALTER TABLE a365_ctk ALTER w TYPE varchar(12);
ALTER TABLE a365_ctk ALTER v TYPE int4;
DELETE FROM a365_ctk WHERE v = 0;
VACUUM FULL a365_ctk;
SELECT indexrelid::regclass, indisvalid, indisready FROM pg_index WHERE indrelid = 'a365_ctk'::regclass ORDER BY 1;
CLUSTER a365_ctk USING a365_ctk_pkey;
ALTER TABLE a365_ctk ADD z float8 DEFAULT random();
DELETE FROM a365_ctk WHERE id > 5;
SELECT indexrelid::regclass, indisvalid, indisready FROM pg_index WHERE indrelid = 'a365_ctk'::regclass ORDER BY 1;
ALTER TABLE a365_ctk SET UNLOGGED;
SELECT indexrelid::regclass, indisvalid, indisready FROM pg_index WHERE indrelid = 'a365_ctk'::regclass ORDER BY 1;
INSERT INTO a365_ctk VALUES (9, 3);
SET enable_seqscan = off;
SELECT id, v FROM a365_ctk WHERE v = 3;
RESET enable_seqscan;
DROP TABLE a365_ctk;
