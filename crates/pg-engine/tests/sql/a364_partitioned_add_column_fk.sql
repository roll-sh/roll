-- a column added to a partitioned table with a foreign key: the partitions have the key too, however deep, and their rows are checked
CREATE TABLE fr (a int PRIMARY KEY);
INSERT INTO fr VALUES (1), (2);
CREATE TABLE fp (a int) PARTITION BY RANGE (a);
CREATE TABLE fp1 PARTITION OF fp FOR VALUES FROM (0) TO (10);
CREATE TABLE fp2 PARTITION OF fp FOR VALUES FROM (10) TO (20) PARTITION BY RANGE (a);
CREATE TABLE fp21 (x int, a int);
ALTER TABLE fp21 DROP x;
ALTER TABLE fp2 ATTACH PARTITION fp21 FOR VALUES FROM (10) TO (15);
INSERT INTO fp VALUES (1), (11);
ALTER TABLE fp ADD COLUMN bad int DEFAULT 77 REFERENCES fr;
ALTER TABLE fp ADD COLUMN d int DEFAULT 2 CONSTRAINT fk REFERENCES fr ON DELETE SET NULL, ADD COLUMN e int REFERENCES fr;
SELECT c.conrelid::regclass, c.conname, c.conkey, c.convalidated, c.conislocal, c.coninhcount, p.conrelid::regclass AS under
  FROM pg_constraint c LEFT JOIN pg_constraint p ON p.oid = c.conparentid WHERE c.contype = 'f' AND c.confrelid = 'fr'::regclass ORDER BY c.conrelid::regclass::text, c.conname;
INSERT INTO fp VALUES (2, 77);
INSERT INTO fp1 VALUES (2, 77);
INSERT INTO fp21 (a, d) VALUES (12, 77);
UPDATE fp SET e = 5;
DELETE FROM fr WHERE a = 2;
SELECT tableoid::regclass, a, d, e FROM fp ORDER BY a;
CREATE TABLE fp3 PARTITION OF fp FOR VALUES FROM (20) TO (30);
INSERT INTO fp3 VALUES (20, 77);
ALTER TABLE fp DROP CONSTRAINT fk;
INSERT INTO fp VALUES (2, 77), (13, 77);
ALTER TABLE fp ADD COLUMN s int REFERENCES fp;
DROP TABLE fp, fr;
