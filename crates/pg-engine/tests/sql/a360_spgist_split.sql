-- An SP-GiST quad_point_ops index whose root leaf page splits during a multi-row INSERT: the
-- rows after the split go through its inner tuples, so a NaN point among them fails
-- (getQuadrant), however many rows the statement inserted before it. (roll remembers the split
-- for the rest of the statement, ExecCtx::spgist_split.) Not a NaN point inserted before the
-- split in the same statement: 18.6 fails as the root splits with it on, roll doesn't (left).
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
