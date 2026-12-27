-- Self-join elimination makes one table of a and c; `c.e = a.k`, where a.k is a value of the row around handed through a sub-select's
-- list, is then over that table alone. Under a LEFT JOIN it is the join's own condition: a row without a match stays.
CREATE TABLE lm_t (id int PRIMARY KEY, e int);
CREATE TABLE lm_u (id int);
CREATE TABLE lm_g (id int PRIMARY KEY, x int);
CREATE TABLE lm_h (id int);
CREATE TABLE lm_w (id int, x int);
INSERT INTO lm_t VALUES (1, 1), (2, 2), (3, 3), (4, NULL), (5, 9);
INSERT INTO lm_u VALUES (1), (2), (3), (4), (5);
INSERT INTO lm_g VALUES (1, 1), (2, 2), (3, 9), (4, NULL), (5, 3);
INSERT INTO lm_h VALUES (1), (3), (7);
INSERT INTO lm_w SELECT id, 0 FROM lm_g;
ANALYZE lm_t, lm_u, lm_g, lm_h, lm_w;
SELECT g.id, l.i FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true ORDER BY 1, 2;
EXPLAIN (COSTS OFF) SELECT g.id, l.i FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true;
SELECT g.id, l.i FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON l.i = g.id ORDER BY 1, 2;
SELECT g.id FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true WHERE l.i IS NULL ORDER BY 1;
SELECT g.id, l.i FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e < a.k AND a.e > 1) l ON true ORDER BY 1, 2;
SELECT g.id, l.i FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE (c.e IS NOT DISTINCT FROM a.k OR a.e = 2)) l ON true ORDER BY 1, 2;
SELECT h.id, g.id, l.i FROM lm_h h LEFT JOIN lm_g g ON g.id = h.id LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true ORDER BY 1, 2, 3;
SELECT h.id, m.id, m.i FROM lm_h h LEFT JOIN LATERAL (SELECT g.id, l.i FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true WHERE g.id = h.id) m ON true ORDER BY 1, 2, 3;
SELECT g.id, l.i, h.id FROM (lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true) FULL JOIN lm_h h ON h.id = l.i ORDER BY 1, 2, 3;
SELECT g.id, l.i, h.id FROM (lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true) RIGHT JOIN lm_h h ON h.id = l.i ORDER BY 1, 2, 3;
SELECT g.id, l.i FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true WHERE NOT EXISTS (SELECT 1 FROM lm_h h WHERE h.id = l.i) ORDER BY 1, 2;
SELECT g.id, count(l.i) FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true GROUP BY g.id ORDER BY 1;
-- The value comes from the same side of the outer join: an inner join's clause.
SELECT h.id, m.id, m.i FROM lm_h h LEFT JOIN (SELECT g.id, l.i FROM lm_g g JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true) m ON m.id = h.id ORDER BY 1, 2, 3;
BEGIN;
DELETE FROM lm_u;
SELECT g.id, l.i FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true ORDER BY 1, 2;
ROLLBACK;
UPDATE lm_w w SET x = coalesce(l.i, -1) FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true WHERE w.id = g.id;
SELECT * FROM lm_w ORDER BY 1;
MERGE INTO lm_w w USING (SELECT g.id, l.i FROM lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true) s ON w.id = s.id WHEN MATCHED AND s.i IS NULL THEN UPDATE SET x = -2;
SELECT * FROM lm_w ORDER BY 1;
DELETE FROM lm_w w USING lm_g g LEFT JOIN LATERAL (SELECT a.id i FROM (SELECT id, g.x k, e FROM lm_t) a JOIN lm_u u ON u.id = a.id JOIN lm_t c ON c.id = a.id WHERE c.e = a.k) l ON true WHERE w.id = g.id AND l.i IS NULL;
SELECT * FROM lm_w ORDER BY 1;
DROP TABLE lm_t, lm_u, lm_g, lm_h, lm_w;
