-- A condition over values of the query around only, written in a join under an outer join: where self-join elimination leaves one table
-- of that join, it is that table's, not one on the outer join's result, which would lose the rows without a match.
CREATE TABLE ov_t (id int PRIMARY KEY, e int);
CREATE TABLE ov_h (id int);
CREATE TABLE ov_g (id int, x int, y int);
INSERT INTO ov_t VALUES (1, 1), (2, 2), (3, 3), (4, NULL);
INSERT INTO ov_h VALUES (1), (2), (7);
INSERT INTO ov_g VALUES (1, 1, 1), (2, 1, 2), (3, 3, 3), (4, NULL, 1), (5, 2, NULL);
CREATE FUNCTION ov_vf(int) RETURNS bool LANGUAGE plpgsql AS 'BEGIN RETURN $1 = 1; END';
ANALYZE ov_t, ov_h, ov_g;
SELECT g.id, (SELECT count(*) FROM ov_h h LEFT JOIN LATERAL (SELECT 1 z FROM (SELECT i.id, g.y k FROM ov_t i) a JOIN ov_t b ON b.id = a.id WHERE a.k = 1) l ON true) FROM ov_g g ORDER BY 1;
SELECT g.id, (SELECT count(*) FROM ov_h h LEFT JOIN LATERAL (SELECT 1 z FROM (SELECT i.id, g.y k FROM ov_t i) a JOIN ov_t b ON b.id = a.id WHERE g.y = 1) l ON true) FROM ov_g g ORDER BY 1;
SELECT g.id, (SELECT count(*) FROM ov_h h LEFT JOIN (SELECT b.id z FROM (SELECT i.id, g.y k FROM ov_t i) a JOIN ov_t b ON b.id = a.id AND a.k = g.x) l ON l.z = h.id) FROM ov_g g ORDER BY 1;
SELECT g.id, (SELECT count(*) FROM ov_h h LEFT JOIN (SELECT b.id z FROM (SELECT i.id, g.y k FROM ov_t i) a JOIN ov_t b ON b.id = a.id WHERE a.k IS NULL AND b.e > 0) l ON l.z <= h.id) FROM ov_g g ORDER BY 1;
SELECT g.id, (SELECT count(*) FROM ov_h h LEFT JOIN (SELECT b.id z FROM (SELECT i.id, g.y k FROM ov_t i) a JOIN ov_t b ON b.id = a.id JOIN ov_t d ON d.id = b.id WHERE ov_vf(g.y)) l ON true) FROM ov_g g ORDER BY 1;
SELECT g.id, (SELECT count(*) FROM ov_h h WHERE NOT EXISTS (SELECT 1 FROM (SELECT i.id, g.y k FROM ov_t i) a JOIN ov_t b ON b.id = a.id WHERE a.k = 1)) FROM ov_g g ORDER BY 1;
SELECT g.id, (SELECT count(*) FROM ov_h h WHERE EXISTS (SELECT 1 FROM (SELECT i.id, g.y k FROM ov_t i) a JOIN ov_t b ON b.id = a.id WHERE a.k = 1 AND b.id = h.id)) FROM ov_g g ORDER BY 1;
SELECT g.id, (SELECT count(*) FROM (SELECT b.id z FROM (SELECT i.id, g.y k FROM ov_t i) a JOIN ov_t b ON b.id = a.id WHERE EXISTS (SELECT WHERE g.y = 1)) l RIGHT JOIN ov_h h ON l.z = h.id) FROM ov_g g ORDER BY 1;
SELECT g.id, (SELECT count(*) FROM ov_h h JOIN (SELECT b.id z FROM (SELECT i.id, g.y k FROM ov_t i) a JOIN ov_t b ON b.id = a.id WHERE a.k = 1) l ON l.z = h.id) FROM ov_g g ORDER BY 1;
DROP TABLE ov_t, ov_h, ov_g;
DROP FUNCTION ov_vf(int);
