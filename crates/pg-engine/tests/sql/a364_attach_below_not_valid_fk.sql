-- a table attached below a foreign key that isn't valid: its rows are checked, unless it has such a key itself
CREATE TABLE pr (a int PRIMARY KEY);
INSERT INTO pr VALUES (1);
CREATE TABLE pp (a int, d int) PARTITION BY RANGE (a);
CREATE TABLE pp0 PARTITION OF pp FOR VALUES FROM (-10) TO (0);
INSERT INTO pp VALUES (-1, 77);
ALTER TABLE pp ADD CONSTRAINT k FOREIGN KEY (d) REFERENCES pr NOT VALID;
CREATE TABLE pp1 (a int, d int);
INSERT INTO pp1 VALUES (1, 77);
ALTER TABLE pp ATTACH PARTITION pp1 FOR VALUES FROM (0) TO (10);
SELECT tableoid::regclass, * FROM pp ORDER BY a;
ALTER TABLE pp1 ADD CONSTRAINT kk FOREIGN KEY (d) REFERENCES pr NOT VALID;
ALTER TABLE pp ATTACH PARTITION pp1 FOR VALUES FROM (0) TO (10);
-- one with partitions of its own, and one whose rows are right
CREATE TABLE pp2 (a int, d int) PARTITION BY RANGE (a);
CREATE TABLE pp21 PARTITION OF pp2 FOR VALUES FROM (10) TO (15);
INSERT INTO pp2 VALUES (11, 77);
ALTER TABLE pp ATTACH PARTITION pp2 FOR VALUES FROM (10) TO (20);
UPDATE pp2 SET d = 1;
ALTER TABLE pp ATTACH PARTITION pp2 FOR VALUES FROM (10) TO (20);
INSERT INTO pp VALUES (12, 77);
SELECT conrelid::regclass, conname, convalidated FROM pg_constraint WHERE confrelid = 'pr'::regclass ORDER BY conrelid::regclass::text;
-- a new partition of one that has the key, and one attached further down
CREATE TABLE pp22 (a int, d int);
INSERT INTO pp22 VALUES (16, 77), (17, NULL);
ALTER TABLE pp2 ATTACH PARTITION pp22 FOR VALUES FROM (15) TO (20);
DELETE FROM pp22 WHERE d = 77;
ALTER TABLE pp2 ATTACH PARTITION pp22 FOR VALUES FROM (15) TO (20);
-- a key that isn't enforced has no rows checked
CREATE TABLE pn (a int, d int) PARTITION BY RANGE (a);
ALTER TABLE pn ADD CONSTRAINT k FOREIGN KEY (d) REFERENCES pr NOT ENFORCED;
CREATE TABLE pn1 (a int, d int);
INSERT INTO pn1 VALUES (1, 77);
ALTER TABLE pn ATTACH PARTITION pn1 FOR VALUES FROM (0) TO (10);
SELECT tableoid::regclass, * FROM pn;
DROP TABLE pp, pn, pr;
