-- VALIDATE CONSTRAINT of a partitioned table's foreign key: its partitions' are valid with it
CREATE TABLE vr (a int PRIMARY KEY);
INSERT INTO vr VALUES (1);
CREATE TABLE vp (a int, d int) PARTITION BY RANGE (a);
CREATE TABLE vp1 PARTITION OF vp FOR VALUES FROM (0) TO (10);
CREATE TABLE vp2 PARTITION OF vp FOR VALUES FROM (10) TO (20) PARTITION BY RANGE (a);
CREATE TABLE vp21 PARTITION OF vp2 FOR VALUES FROM (10) TO (15);
INSERT INTO vp VALUES (1, 1), (11, 77);
ALTER TABLE vp ADD CONSTRAINT k FOREIGN KEY (d) REFERENCES vr NOT VALID;
INSERT INTO vp VALUES (2, 78);
ALTER TABLE vp VALIDATE CONSTRAINT k;
SELECT conrelid::regclass, convalidated FROM pg_constraint WHERE confrelid = 'vr'::regclass ORDER BY conrelid::regclass::text;
UPDATE vp SET d = 1;
ALTER TABLE vp1 VALIDATE CONSTRAINT k;
SELECT conrelid::regclass, convalidated FROM pg_constraint WHERE confrelid = 'vr'::regclass ORDER BY conrelid::regclass::text;
ALTER TABLE vp VALIDATE CONSTRAINT k;
SELECT conrelid::regclass, convalidated FROM pg_constraint WHERE confrelid = 'vr'::regclass ORDER BY conrelid::regclass::text;
DROP TABLE vp, vr;
