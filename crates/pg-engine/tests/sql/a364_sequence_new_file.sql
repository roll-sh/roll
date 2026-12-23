-- ALTER SEQUENCE (but OWNED BY), identity options and TRUNCATE ... RESTART IDENTITY give the
-- sequence a new file: a rollback brings the old one back with every value drawn since gone.
CREATE SEQUENCE a;
SELECT 'a', nextval('a'), nextval('a');

-- restart + rollback, values drawn inside
BEGIN;
ALTER SEQUENCE a RESTART 900;
SELECT nextval('a');
SELECT last_value,log_cnt,is_called FROM a;
ROLLBACK;
SELECT last_value,log_cnt,is_called FROM a;
SELECT nextval('a'), currval('a'), lastval();

-- savepoints
BEGIN;
SELECT nextval('a');
SAVEPOINT s1;
ALTER SEQUENCE a RESTART 500;
SELECT nextval('a');
SAVEPOINT s2;
ALTER SEQUENCE a RESTART 700;
SELECT nextval('a');
ROLLBACK TO s2;
SELECT nextval('a');
SAVEPOINT s3;
SELECT nextval('a');
ROLLBACK TO s3;
SELECT nextval('a');
ROLLBACK TO s1;
SELECT nextval('a');
COMMIT;
SELECT nextval('a');
BEGIN;
SAVEPOINT s1;
ALTER SEQUENCE a RESTART 40;
SELECT nextval('a');
RELEASE s1;
COMMIT;
SELECT nextval('a');
SELECT last_value,log_cnt,is_called FROM a;

-- setval inside a restart, and outside one
BEGIN;
ALTER SEQUENCE a RESTART 10;
SELECT setval('a', 77);
SELECT nextval('a');
ROLLBACK;
SELECT nextval('a');
BEGIN;
SELECT setval('a', 200);
ROLLBACK;
SELECT nextval('a');

-- other options
BEGIN;
ALTER SEQUENCE a INCREMENT 10;
SELECT last_value,log_cnt,is_called FROM a;
SELECT nextval('a'), nextval('a');
ROLLBACK;
SELECT nextval('a');
SELECT last_value,log_cnt,is_called FROM a;
BEGIN;
ALTER SEQUENCE a MINVALUE 1 MAXVALUE 1000 CACHE 5;
SELECT nextval('a'), nextval('a');
SELECT last_value,log_cnt FROM a;
ROLLBACK;
SELECT nextval('a');
SELECT seqmin,seqmax,seqcache FROM pg_sequence WHERE seqrelid='a'::regclass;
ALTER SEQUENCE a CACHE 5;
SELECT last_value,log_cnt,is_called FROM a;
SELECT nextval('a'), nextval('a');
SELECT last_value,log_cnt FROM a;
BEGIN;
ALTER SEQUENCE a RESTART 300;
SELECT nextval('a');
ROLLBACK;
SELECT nextval('a'), nextval('a');
SELECT last_value,log_cnt FROM a;
ALTER SEQUENCE a INCREMENT 2;
SELECT last_value,log_cnt,is_called FROM a;
SELECT nextval('a');
ALTER SEQUENCE a CYCLE;
SELECT last_value,log_cnt,is_called FROM a;
ALTER SEQUENCE a AS int;
SELECT last_value,log_cnt,is_called FROM a;

-- owned by
CREATE TABLE o (id int);
SELECT nextval('a');
SELECT last_value,log_cnt,is_called FROM a;
BEGIN;
ALTER SEQUENCE a OWNED BY o.id;
SELECT nextval('a');
ROLLBACK;
SELECT nextval('a');
DROP TABLE o;
SELECT nextval('a');

-- create, drop
BEGIN;
CREATE SEQUENCE b START 5;
SELECT nextval('b');
ROLLBACK;
SELECT nextval('b');
CREATE SEQUENCE b START 5;
SELECT nextval('b');
BEGIN;
DROP SEQUENCE b;
CREATE SEQUENCE b START 60;
SELECT nextval('b');
ROLLBACK;
SELECT nextval('b');
BEGIN;
DROP SEQUENCE b;
ROLLBACK;
SELECT nextval('b');
BEGIN;
ALTER SEQUENCE b RESTART 33;
DROP SEQUENCE b;
COMMIT;
SELECT nextval('b');

-- identity and truncate
CREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY, w int);
INSERT INTO t(w) VALUES (1),(2);
BEGIN;
ALTER TABLE t ALTER id RESTART WITH 50;
INSERT INTO t(w) VALUES (3) RETURNING id;
ROLLBACK;
INSERT INTO t(w) VALUES (3) RETURNING id;
BEGIN;
ALTER TABLE t ALTER id SET INCREMENT BY 7;
INSERT INTO t(w) VALUES (4) RETURNING id;
ROLLBACK;
INSERT INTO t(w) VALUES (4) RETURNING id;
BEGIN;
TRUNCATE t RESTART IDENTITY;
INSERT INTO t(w) VALUES (5) RETURNING id;
ROLLBACK;
INSERT INTO t(w) VALUES (5) RETURNING id;
BEGIN;
SAVEPOINT x;
TRUNCATE t RESTART IDENTITY;
INSERT INTO t(w) VALUES (6) RETURNING id;
ROLLBACK TO x;
INSERT INTO t(w) VALUES (6) RETURNING id;
COMMIT;
SELECT array_agg(id ORDER BY id) FROM t;
TRUNCATE t RESTART IDENTITY;
INSERT INTO t(w) VALUES (7) RETURNING id;
BEGIN;
ALTER TABLE t ALTER id TYPE bigint;
INSERT INTO t(w) VALUES (8) RETURNING id;
ROLLBACK;
INSERT INTO t(w) VALUES (8) RETURNING id;

-- logged/unlogged
BEGIN;
ALTER SEQUENCE a SET UNLOGGED;
SELECT nextval('a');
ROLLBACK;
SELECT nextval('a');

-- failing statement, repeatable read, wrong bounds
BEGIN;
ALTER SEQUENCE a RESTART 1;
SELECT 1/0;
COMMIT;
SELECT nextval('a');
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 1;
ALTER SEQUENCE a RESTART 5;
SELECT nextval('a');
COMMIT;
SELECT nextval('a');
BEGIN;
ALTER SEQUENCE a RESTART 0;
COMMIT;
SELECT nextval('a');

-- persistence, and a sequence of the same transaction
SELECT nextval('a');
SELECT last_value, log_cnt, is_called FROM a;
ALTER SEQUENCE a SET UNLOGGED;
SELECT last_value, log_cnt, is_called FROM a;
SELECT nextval('a');
ALTER SEQUENCE a START 3;
SELECT last_value, log_cnt, is_called FROM a;
SELECT setval('a', 9);
BEGIN;
CREATE SEQUENCE c;
SELECT nextval('c');
ALTER SEQUENCE c RESTART 70;
SELECT nextval('c');
COMMIT;
SELECT nextval('c');
BEGIN;
ALTER SEQUENCE c RESTART 90;
SELECT nextval('c');
SELECT last_value FROM pg_sequences WHERE sequencename = 'c';
SELECT pg_sequence_last_value('c');
ROLLBACK;
SELECT last_value FROM pg_sequences WHERE sequencename = 'c';
