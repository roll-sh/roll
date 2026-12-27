-- A sub-select pulled up into the query around, with a join of its own that passes a row on: the inner side reads a value of the row
-- its own join passes and one of the row around too.
CREATE TABLE fo_t (id int PRIMARY KEY, e int);
CREATE TABLE fo_u (id int, e int);
CREATE TABLE fo_g (id int, x int, y int);
CREATE TABLE fo_o (v int);
INSERT INTO fo_t VALUES (1, 1), (2, 2), (3, 3);
INSERT INTO fo_u VALUES (1, 1), (2, 2), (3, 3);
INSERT INTO fo_g VALUES (1, 1, 1), (2, 2, 2), (3, 3, 3), (4, 1, 2), (5, NULL, 1);
INSERT INTO fo_o VALUES (1), (2), (NULL);
ANALYZE fo_t, fo_u, fo_g, fo_o;
SELECT g.id, l.z FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_t a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g LEFT JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_t a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_t a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON true WHERE l.z = g.x AND l.m <= g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_t a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id LEFT JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g LEFT JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_t a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id LEFT JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_t a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id LEFT JOIN fo_u u ON a2.e = a1.m) l ON true WHERE l.z = g.x AND l.m <= g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_u a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g LEFT JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_u a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_u a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON true WHERE l.z = g.x AND l.m <= g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_u a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id LEFT JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g LEFT JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_u a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id LEFT JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x ORDER BY 1, 2;
SELECT g.id, l.z FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_u a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id LEFT JOIN fo_u u ON a2.e = a1.m) l ON true WHERE l.z = g.x AND l.m <= g.x ORDER BY 1, 2;
SELECT o.v, (SELECT string_agg(g.id || '/' || l.z, ',' ORDER BY g.id, l.z) FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_t a2 JOIN (SELECT i.id, g.y + o.v - 1 m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x) FROM fo_o o ORDER BY 1;
SELECT o.v, (SELECT string_agg(g.id || '/' || l.z, ',' ORDER BY g.id, l.z) FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m FROM fo_t a2 JOIN (SELECT i.id, o.v m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x) FROM fo_o o ORDER BY 1;
-- Through two levels: the row read from would be there, only the wrong one.
SELECT o.v, q.* FROM fo_o o JOIN LATERAL (SELECT g.id gi, l.* FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m, a1.id i FROM fo_u a2 JOIN (SELECT i.id, g.y + o.v - 1 m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x) q ON true ORDER BY 1, 2, 3, 4, 5;
SELECT o.v, q.* FROM fo_o o JOIN LATERAL (SELECT g.id gi, l.* FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m, a1.id i FROM fo_t a2 JOIN (SELECT i.id, g.y + o.v - 1 m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x) q ON true ORDER BY 1, 2, 3, 4, 5;
SELECT o.v, q.* FROM fo_o o JOIN LATERAL (SELECT g.id gi, l.* FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m, a1.id i FROM fo_u a2 JOIN (SELECT i.id, g.y m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x AND l.z = o.v) q ON true ORDER BY 1, 2, 3, 4, 5;
SELECT o.v, q.* FROM fo_o o JOIN LATERAL (SELECT g.id gi, l.* FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m, a1.id i FROM fo_u a2 JOIN (SELECT i.id, o.v m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = o.v) q ON q.gi >= o.v ORDER BY 1, 2, 3, 4, 5;
SELECT o.v, q.* FROM fo_o o LEFT JOIN LATERAL (SELECT g.id gi, l.* FROM fo_g g JOIN LATERAL (SELECT a2.e z, a1.m, a1.id i FROM fo_t a2 JOIN (SELECT i.id, g.y m FROM fo_t i WHERE i.e <= o.v) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x) q ON true ORDER BY 1, 2, 3, 4, 5;
SELECT o.v, q.* FROM fo_o o LEFT JOIN LATERAL (SELECT g.id gi, l.* FROM fo_g g LEFT JOIN LATERAL (SELECT a2.e z, a1.m, a1.id i FROM fo_u a2 JOIN (SELECT i.id, coalesce(g.y, o.v) m FROM fo_t i) a1 ON a2.id = a1.id LEFT JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x AND l.m = o.v) q ON q.z = o.v ORDER BY 1, 2, 3, 4, 5;
SELECT o.v, (SELECT string_agg(concat(q.gi, '/', q.z), ',' ORDER BY q.gi, q.z, q.i) FROM (SELECT g.id gi, l.* FROM fo_g g LEFT JOIN LATERAL (SELECT a2.e z, a1.m, a1.id i FROM fo_u a2 JOIN (SELECT i.id, g.y + o.v - 1 m FROM fo_t i) a1 ON a2.id = a1.id JOIN fo_u u ON a2.e = a1.m) l ON l.z = g.x) q) FROM fo_o o ORDER BY 1;
DROP TABLE fo_t, fo_u, fo_g, fo_o;
