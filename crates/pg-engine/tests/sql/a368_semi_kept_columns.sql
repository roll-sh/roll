-- An IN whose equality a constant takes the place of, over a join that has an EXISTS of its own: the columns the equality read are kept
-- up to the IN's join, and none of another relation's in their place (x of ks_u, which an index-only scan by its key hasn't).
CREATE TABLE ks_t (id int PRIMARY KEY, x int, y int);
INSERT INTO ks_t SELECT i, i % 3, nullif(i % 5, 4) FROM generate_series(1, 4) i;
CREATE TABLE ks_u (id int PRIMARY KEY, x int, y int);
INSERT INTO ks_u SELECT i, i % 3, nullif(i % 5, 4) FROM generate_series(1, 30) i;
CREATE TABLE ks_w (id int PRIMARY KEY, x int, y int);
INSERT INTO ks_w SELECT i, i % 3, nullif(i % 5, 4) FROM generate_series(1, 90) i;
CREATE TABLE ks_g (id int, y int, x int);
INSERT INTO ks_g VALUES (1, 1, 1), (2, 3, 2), (4, 3, 1), (3, NULL, 0);
ANALYZE ks_t, ks_u, ks_w, ks_g;
SELECT count(*), sum(a2.id) FROM ks_t a1 JOIN ks_w a2 ON a2.x = a1.x AND EXISTS (SELECT 1 FROM ks_u z1 WHERE z1.id = a1.x) WHERE a2.x IN (SELECT z2.x FROM ks_u z2 WHERE z2.id = 4 AND z2.x = 1);
SELECT count(*), sum(a2.id) FROM ks_t a1 JOIN ks_w a2 ON a2.x = a1.x AND EXISTS (SELECT 1 FROM ks_u z1 WHERE z1.id = a1.x) WHERE a2.x IN (SELECT z2.x FROM ks_t z2 WHERE z2.id = 4 AND z2.x = 1);
SELECT count(*), sum(a2.id) FROM ks_t a1 JOIN ks_w a2 ON a2.x = a1.x AND NOT EXISTS (SELECT 1 FROM ks_u z1 WHERE z1.id = a1.x + 30) WHERE a2.x IN (SELECT z2.x FROM ks_u z2 WHERE z2.id = 4 AND z2.x = 1);
SELECT count(*), sum(a2.id) FROM ks_t a1 JOIN ks_w a2 ON a2.x = a1.x AND EXISTS (SELECT 1 FROM ks_u z1 WHERE z1.id = a1.x) WHERE NOT EXISTS (SELECT 1 FROM ks_u z2 WHERE z2.x = a2.x AND z2.id = 4 AND z2.x = 1);
SELECT g.id, (SELECT count(*) || '/' || sum(a2.id) FROM ks_t a1 JOIN ks_w a2 ON a2.x = a1.x AND EXISTS (SELECT 1 FROM ks_u z1 WHERE z1.id = a1.x) WHERE (a2.id, a2.x) IN (SELECT z2.id, z2.x FROM ks_u z2 WHERE z2.id = g.id AND z2.x = g.x)) FROM ks_g g ORDER BY 1;
SELECT g.id, (SELECT count(*) || '/' || sum(a2.id) FROM ks_t a1 JOIN ks_w a2 ON a2.x = a1.x AND EXISTS (SELECT 1 FROM ks_u z1 WHERE z1.id = a1.x) WHERE a2.x IN (SELECT z2.x FROM ks_u z2 WHERE z2.id = g.id AND z2.x = g.x)) FROM ks_g g ORDER BY 1;
SELECT g.id, (SELECT count(*) || '/' || sum(a1.y) FROM ks_t a1 WHERE EXISTS (SELECT 1 FROM ks_u z1 WHERE z1.id = a1.x) AND a1.x IN (SELECT z2.x FROM ks_u z2 WHERE z2.x = g.x)) FROM ks_g g ORDER BY 1;
SELECT a1.id, a2.id, a2.x FROM ks_t a1 JOIN ks_w a2 ON a2.x = a1.x AND EXISTS (SELECT 1 FROM ks_u z1 WHERE z1.id = a1.x) WHERE a2.x IN (SELECT z2.x FROM ks_u z2 WHERE z2.id = 4 AND z2.x = 1) AND a2.id < 9 ORDER BY 1, 2;
DROP TABLE ks_t, ks_u, ks_w, ks_g;
