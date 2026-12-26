-- Table rewrites (ALTER COLUMN TYPE, ADD COLUMN with a volatile default, CLUSTER) whose new rows
-- and index entries go in as a load's do, through the transaction's sink as sorted runs over the
-- old files' range deletion: read back through each index in the same transaction and after it,
-- rolled back whole or to a savepoint, and a rewrite that makes a unique index's keys collide.
CREATE TABLE a351rw (id int NOT NULL, a int, c float8, t text);
INSERT INTO a351rw SELECT g, g % 1000, g / 8.0, repeat('x', g % 40) FROM generate_series(1, 60000) g;
CREATE UNIQUE INDEX a351rw_id ON a351rw (id);
CREATE INDEX a351rw_a ON a351rw (a);
DELETE FROM a351rw WHERE id % 10 = 3;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
BEGIN;
ALTER TABLE a351rw ALTER COLUMN c TYPE numeric;
SELECT count(*), sum(id), sum(c) FROM a351rw WHERE a = 7;
SELECT id, c, length(t) FROM a351rw WHERE id = 59999;
ALTER TABLE a351rw ADD COLUMN d int DEFAULT (random() * 0)::int + 5;
SELECT count(*), sum(d) FROM a351rw WHERE id BETWEEN 1000 AND 2000;
SELECT ctid, id FROM a351rw WHERE id IN (1, 2, 59999, 60000) ORDER BY id;
COMMIT;
SELECT ctid, id FROM a351rw WHERE id IN (1, 2, 59999, 60000) ORDER BY id;
SELECT pg_relation_size('a351rw') / 8192 AS pages;
-- What the rewrite's index rebuilds measured (index_update_stats): the table's and each index's.
SELECT relname, relpages, reltuples FROM pg_class WHERE relname LIKE 'a351rw%' ORDER BY 1;
SELECT pg_relation_size('a351rw_id') / 8192 AS id_pages, pg_relation_size('a351rw_a') / 8192 AS a_pages;
-- A rewrite and a fillfactor in one ALTER: the heap laid out at its end with the new one.
ALTER TABLE a351rw ALTER COLUMN c TYPE float8, SET (fillfactor = 50);
SELECT pg_relation_size('a351rw') / 8192 AS pages;
SELECT ctid, id FROM a351rw WHERE id IN (1, 2, 59999, 60000) ORDER BY id;
SELECT count(*), sum(id), sum(d) FROM a351rw;
SELECT count(*), sum(id) FROM a351rw WHERE a BETWEEN 10 AND 12;
-- A rewrite rolled back: the old rows and entries, through the indexes.
BEGIN;
ALTER TABLE a351rw ALTER COLUMN a TYPE bigint;
SELECT count(*) FROM a351rw WHERE a = 7;
ROLLBACK;
SELECT pg_typeof(a), count(*) FROM a351rw WHERE a = 7 GROUP BY 1;
-- Under a savepoint (the rewrite's writes can be rolled back alone).
BEGIN;
SAVEPOINT s;
ALTER TABLE a351rw ALTER COLUMN a TYPE bigint;
SELECT count(*) FROM a351rw WHERE a = 7;
ROLLBACK TO s;
SELECT pg_typeof(a), count(*) FROM a351rw WHERE a = 7 GROUP BY 1;
COMMIT;
-- CLUSTER: the rows in the index's order under new row ids, read through both indexes.
CLUSTER a351rw USING a351rw_a;
SELECT count(*), sum(id) FROM a351rw WHERE a BETWEEN 10 AND 20;
SELECT id, a FROM a351rw WHERE id = 50001;
SELECT ctid, id, a FROM a351rw WHERE id IN (1000, 2000) ORDER BY id;
BEGIN;
CLUSTER a351rw USING a351rw_id;
SELECT min(id), max(id), count(*) FROM a351rw WHERE id > 59000;
ROLLBACK;
SELECT count(*), sum(id) FROM a351rw WHERE id > 59000;
RESET enable_seqscan;
RESET enable_bitmapscan;
-- A type change that makes two keys of a unique index equal.
CREATE TABLE a351rwu (k float8);
INSERT INTO a351rwu SELECT g + 0.25 FROM generate_series(1, 30000) g;
INSERT INTO a351rwu VALUES (7.4);
CREATE UNIQUE INDEX a351rwu_k ON a351rwu (k);
ALTER TABLE a351rwu ALTER COLUMN k TYPE int;
SELECT count(*), min(k), max(k) FROM a351rwu;
DROP TABLE a351rwu;
DROP TABLE a351rw;
