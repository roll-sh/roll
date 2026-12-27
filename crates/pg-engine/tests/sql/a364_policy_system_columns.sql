-- What a policy reads in the system columns: of a row that is there its own, of a new row (the slot it is made in has
-- no TID yet) its table and nothing of a stored version's. (A new row had no table: `tableoid = ...` refused every
-- UPDATE. Through a view such a policy was a column that doesn't exist.)
CREATE ROLE a364_sys;
CREATE FUNCTION say(text) RETURNS bool LANGUAGE plpgsql AS 'BEGIN RAISE NOTICE ''%'', $1; RETURN true; END';
CREATE TABLE t (id int PRIMARY KEY, v int);
CREATE TABLE p (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (5);
CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (5) TO (50);
INSERT INTO t VALUES (1, 10), (2, 20);
INSERT INTO p VALUES (1, 1), (7, 7);
ALTER TABLE t ENABLE ROW LEVEL SECURITY;
ALTER TABLE p ENABLE ROW LEVEL SECURITY;
CREATE POLICY a ON t USING (say(format('t using %s %s %s %s %s', id, ctid, xmin IS NOT NULL, xmax = '4294967295', tableoid::regclass)))
  WITH CHECK (say(format('t check %s %s %s %s %s', id, ctid, xmin, xmax = '4294967295', tableoid::regclass)));
CREATE POLICY a ON p USING (say(format('p using %s %s %s %s %s', id, ctid, xmin IS NOT NULL, xmax = '4294967295', tableoid::regclass)))
  WITH CHECK (say(format('p check %s %s %s %s %s', id, ctid, xmin, xmax = '4294967295', tableoid::regclass)));
CREATE VIEW w WITH (security_invoker) AS SELECT id, v FROM t WHERE v < 1000;
CREATE VIEW ww WITH (security_invoker, security_barrier) AS SELECT id, v FROM w WHERE id < 100;
GRANT ALL ON t, p, w, ww TO a364_sys;
SET ROLE a364_sys;
UPDATE t SET v = v + 1 WHERE id = 1 RETURNING id;
UPDATE t SET v = v + 1 WHERE id = 1;
INSERT INTO t VALUES (3, 3) RETURNING id;
INSERT INTO t VALUES (3, 5) ON CONFLICT (id) DO UPDATE SET v = 7 RETURNING id;
MERGE INTO t USING (VALUES (1), (9)) j(i) ON i = id WHEN MATCHED THEN UPDATE SET v = 5 WHEN NOT MATCHED THEN INSERT VALUES (9, 9);
UPDATE p SET v = 3 WHERE id = 1 RETURNING *;
UPDATE p SET id = 9 WHERE id = 1 RETURNING *;
MERGE INTO p USING (VALUES (7)) j(i) ON i = id WHEN MATCHED THEN UPDATE SET v = 1;
UPDATE w SET v = v + 1 WHERE id = 1 RETURNING *;
UPDATE ww SET v = v + 1 WHERE id = 1 RETURNING *;
UPDATE w SET v = 1 FROM p WHERE p.id = w.id + 8 RETURNING w.*, p.id;
DELETE FROM ww USING p WHERE p.id = ww.id + 7 RETURNING ww.*;
MERGE INTO ww USING (VALUES (1)) j(i) ON i = id WHEN MATCHED THEN UPDATE SET v = 6;
SELECT * FROM ww WHERE id = 1 FOR UPDATE;
UPDATE w SET v = 1 WHERE xmin IS NOT NULL;
RESET ROLE;
DROP POLICY a ON t;
CREATE POLICY a ON t USING (tableoid = 't'::regclass AND xmin IS NOT NULL);
SET ROLE a364_sys;
UPDATE t SET v = v + 1 RETURNING *;
UPDATE w SET v = v + 1 RETURNING *;
INSERT INTO w VALUES (4, 4) RETURNING *;
RESET ROLE;
DROP OWNED BY a364_sys;
DROP ROLE a364_sys;
