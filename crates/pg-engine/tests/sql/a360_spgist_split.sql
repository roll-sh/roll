-- An SP-GiST quad_point_ops index whose root leaf page splits during a multi-row INSERT: the
-- rows after the split go through its inner tuples, so a NaN point among them fails
-- (getQuadrant), however many rows the statement inserted before it. (roll remembers
-- the split: Database::spgist_roots.) The root leaf page holds the tuples of aborted insertions
-- and deleted rows too, until VACUUM: they fill it, and a NaN point among them, live or not,
-- fails its split, then every insertion that tries the split again; a NaN point inserted before
-- the split in the same statement alike.
CREATE TABLE a360_sps (id int, p point) WITH (autovacuum_enabled = off);
CREATE INDEX a360_sps_p ON a360_sps USING spgist (p);
INSERT INTO a360_sps SELECT g, CASE WHEN g = 400 THEN point('NaN', 1) ELSE point(g, g) END FROM generate_series(1, 400) g;
SELECT count(*) FROM a360_sps;
INSERT INTO a360_sps SELECT g, point(g, g) FROM generate_series(1, 3000) g;
SELECT count(*) FROM a360_sps;
INSERT INTO a360_sps SELECT g, CASE WHEN g = 2999 THEN point(1, 'NaN') ELSE point(g + 0.5, g) END FROM generate_series(1, 3000) g;
SELECT count(*) FROM a360_sps;
SET enable_seqscan = off;
SELECT count(*) FROM a360_sps WHERE p <@ box(point(10, 10), point(20, 20));
RESET enable_seqscan;
DROP TABLE a360_sps;
CREATE TABLE a360_spb (id int, p point) WITH (autovacuum_enabled = off);
CREATE INDEX a360_spb_p ON a360_spb USING spgist (p);
INSERT INTO a360_spb SELECT g, CASE WHEN g = 10 THEN point('NaN', 1) ELSE point(g, g) END FROM generate_series(1, 400) g;
INSERT INTO a360_spb SELECT g, point(g, g) FROM generate_series(1, 20) g;
SELECT count(*) FROM a360_spb;
VACUUM a360_spb;
INSERT INTO a360_spb SELECT g, point(g, g) FROM generate_series(1, 300) g;
SELECT count(*) FROM a360_spb;
CREATE TABLE a360_spn (id int, p point) WITH (autovacuum_enabled = off);
CREATE INDEX a360_spn_p ON a360_spn USING spgist (p);
INSERT INTO a360_spn SELECT g, point(g, g) FROM generate_series(1, 200) g;
BEGIN;
INSERT INTO a360_spn VALUES (0, point('NaN', 1));
ROLLBACK;
INSERT INTO a360_spn SELECT g, point(g, g) FROM generate_series(201, 230) g;
SELECT count(*) FROM a360_spn;
VACUUM a360_spn;
INSERT INTO a360_spn SELECT g, point(g, g) FROM generate_series(201, 230) g;
SELECT count(*) FROM a360_spn;
CREATE TABLE a360_spd (id int, p point) WITH (autovacuum_enabled = off);
CREATE INDEX a360_spd_p ON a360_spd USING spgist (p);
INSERT INTO a360_spd SELECT g, point(g, g) FROM generate_series(1, 200) g;
INSERT INTO a360_spd VALUES (0, point('NaN', 1));
DELETE FROM a360_spd WHERE id = 0;
INSERT INTO a360_spd SELECT g, point(g, g) FROM generate_series(201, 230) g;
SELECT count(*) FROM a360_spd;
DELETE FROM a360_spd;
INSERT INTO a360_spd VALUES (0, point('NaN', 1));
SELECT count(*) FROM a360_spd;
TRUNCATE a360_spd;
INSERT INTO a360_spd SELECT g, CASE WHEN g = 1 THEN point('NaN', 1) ELSE point(g, g) END FROM generate_series(1, 200) g;
SELECT count(*) FROM a360_spd;
DROP TABLE a360_spb, a360_spn, a360_spd;
