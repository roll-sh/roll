CREATE TABLE t (id INT PRIMARY KEY, k INT, u INT UNIQUE, KEY (k));
INSERT INTO t VALUES (10, 10, 10), (20, 20, 20), (30, 30, 30);
-- An insert that is a duplicate of an uncommitted row waits for it.
s1: BEGIN;
s1: INSERT INTO t VALUES (40, 40, 40);
s2 waits: INSERT INTO t VALUES (40, 0, 0);
s1: ROLLBACK;
s2 finishes;
s2: DELETE FROM t WHERE id = 40;
s1: BEGIN;
s1: INSERT INTO t VALUES (41, 41, 41);
s2 waits: INSERT INTO t VALUES (42, 0, 41);
s1: COMMIT;
s2 finishes;
-- Gaps: a range read of a secondary index keeps inserts out of it, and lets others in.
s1: BEGIN;
s1: SELECT * FROM t WHERE k = 20 FOR UPDATE;
s2 waits: INSERT INTO t VALUES (21, 25, 21);
s3: INSERT INTO t VALUES (50, 50, 50);
s1: COMMIT;
s2 finishes;
-- A read of a row that isn't there keeps its gap in REPEATABLE READ and not in READ COMMITTED.
s1: BEGIN;
s1: SELECT * FROM t WHERE id = 25 FOR UPDATE;
s2 waits: INSERT INTO t VALUES (26, 26, 26);
s1: ROLLBACK;
s2 finishes;
s1: SET TRANSACTION ISOLATION LEVEL READ COMMITTED;
s1: BEGIN;
s1: SELECT * FROM t WHERE id = 27 FOR UPDATE;
s2: INSERT INTO t VALUES (27, 27, 27);
s1: SELECT * FROM t WHERE id = 27;
s1: COMMIT;
-- Shared locks.
s1: BEGIN;
s1: SELECT * FROM t WHERE id = 10 FOR SHARE;
s2: SELECT * FROM t WHERE id = 10 LOCK IN SHARE MODE;
s2 waits: UPDATE t SET k = 11 WHERE id = 10;
s1: COMMIT;
s2 finishes;
-- SERIALIZABLE reads lock inside a transaction.
s1: SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE;
s1: BEGIN;
s1: SELECT k FROM t WHERE id = 20;
s2 waits: UPDATE t SET k = 21 WHERE id = 20;
s1: COMMIT;
s2 finishes;
s1: SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED;
s2: BEGIN;
s2: UPDATE t SET k = 99 WHERE id = 30;
s1: SELECT k FROM t WHERE id = 30;
s2: ROLLBACK;
s1: SELECT k FROM t WHERE id = 30;
s1: SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ;
-- The snapshot is of the first read, not of BEGIN; WITH CONSISTENT SNAPSHOT is of the statement.
s1: BEGIN;
s2: UPDATE t SET k = 1 WHERE id = 30;
s1: SELECT k FROM t WHERE id = 30;
s2: UPDATE t SET k = 2 WHERE id = 30;
s1: SELECT k FROM t WHERE id = 30;
s1: SELECT k FROM t WHERE id = 30 FOR SHARE;
s1: UPDATE t SET u = 31 WHERE k = 2;
s1: SELECT k, u FROM t WHERE id = 30;
s1: COMMIT;
s1: START TRANSACTION WITH CONSISTENT SNAPSHOT;
s2: UPDATE t SET k = 3 WHERE id = 30;
s1: SELECT k FROM t WHERE id = 30;
-- A table that changed its definition since the snapshot.
s2: ALTER TABLE t ADD COLUMN z INT DEFAULT 7;
s1: COMMIT;
s1: SELECT * FROM t WHERE id = 30;
-- DDL waits for a transaction that has used the table.
s1: BEGIN;
s1: SELECT COUNT(*) FROM t;
s2 waits: ALTER TABLE t DROP COLUMN z;
s3 waits: SELECT COUNT(*) FROM t;
s1: COMMIT;
s2 finishes;
s3 finishes;
s1: LOCK TABLES t READ;
s1: SELECT COUNT(*) FROM t;
s1: INSERT INTO t VALUES (60, 60, 60);
s2: SELECT COUNT(*) FROM t;
s2 waits: INSERT INTO t VALUES (61, 61, 61);
s1: UNLOCK TABLES;
s2 finishes;
s1: LOCK TABLES t WRITE;
s1: CREATE TABLE other (a INT);
s1: SELECT * FROM mysql.nope;
s2 waits: SELECT COUNT(*) FROM t;
s1 leaves;
s2 finishes;
-- User locks.
s2: SELECT GET_LOCK('l', 0), IS_USED_LOCK('l') = CONNECTION_ID();
s3: SELECT GET_LOCK('l', 0), IS_FREE_LOCK('l'), RELEASE_LOCK('l');
s3 waits: SELECT GET_LOCK('l', 10);
s2: SELECT RELEASE_ALL_LOCKS();
s3 finishes;
