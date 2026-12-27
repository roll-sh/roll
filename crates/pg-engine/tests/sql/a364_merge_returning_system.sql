-- The system columns of the rows MERGE returns: those of the version written, or of the one deleted. (They were made of
-- the row's key: a ctid of no page.)
CREATE TABLE t (id int PRIMARY KEY, n int);
INSERT INTO t VALUES (1, 1), (2, 2), (3, 3);
MERGE INTO t USING (VALUES (1), (2), (9)) j(i) ON i = id
  WHEN MATCHED AND i = 1 THEN UPDATE SET n = 5 WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN INSERT VALUES (9, 9)
  RETURNING merge_action(), t.*, t.ctid, t.xmin = pg_current_xact_id()::xid AS made, t.xmax = pg_current_xact_id()::xid AS ended, t.tableoid::regclass, old.ctid, new.ctid;
SELECT ctid, * FROM t ORDER BY id;
CREATE TABLE p (id int, n int) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (10);
CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (10) TO (20);
INSERT INTO p VALUES (1, 1), (2, 2), (3, 3), (11, 11);
MERGE INTO p USING (VALUES (1), (2), (3), (12)) j(i) ON i = id
  WHEN MATCHED AND i = 1 THEN UPDATE SET n = 5 WHEN MATCHED AND i = 2 THEN DELETE WHEN MATCHED THEN UPDATE SET id = id + 10
  WHEN NOT MATCHED THEN INSERT VALUES (i, i)
  RETURNING merge_action(), p.*, p.ctid, p.tableoid::regclass, old.ctid, old.tableoid::regclass, new.ctid, new.tableoid::regclass;
SELECT tableoid::regclass, ctid, * FROM p ORDER BY id;
-- A policy that reads a system column. (An internal error.)
CREATE ROLE a364_merger;
GRANT ALL ON t TO a364_merger;
ALTER TABLE t ENABLE ROW LEVEL SECURITY;
CREATE POLICY a ON t USING (xmin IS NOT NULL AND n < 9);
SET ROLE a364_merger;
MERGE INTO t USING (VALUES (1), (3), (9)) j(i) ON i = id WHEN MATCHED AND i = 1 THEN DELETE WHEN MATCHED THEN UPDATE SET n = n + 1 RETURNING merge_action(), t.*, ctid;
RESET ROLE;
SELECT * FROM t ORDER BY id;
DROP OWNED BY a364_merger;
DROP ROLE a364_merger;
