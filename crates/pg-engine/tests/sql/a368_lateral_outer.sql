-- A condition of an outer join inside a LATERAL item, over an output that is the row outside's: it stays that join's.
CREATE TABLE qo (id int, x int);
INSERT INTO qo VALUES (1, 1);
CREATE TABLE qw (id int, a int);
INSERT INTO qw VALUES (1, 1), (2, NULL), (3, 5);
CREATE TABLE qk (id int PRIMARY KEY, a int, b int);
INSERT INTO qk SELECT i, i % 4, i % 3 FROM generate_series(1, 6) i;
SELECT count(*) FROM qo LEFT JOIN LATERAL (SELECT FROM qk LEFT JOIN (SELECT x y) s ON y <= a) l ON true GROUP BY id ORDER BY id;
SELECT l.* FROM qo LEFT JOIN LATERAL (SELECT qk.id, y FROM qk LEFT JOIN (SELECT x y) s ON y <= a) l ON true ORDER BY 1;
SELECT l.* FROM qo JOIN LATERAL (SELECT qk.id, y FROM (SELECT x + 1 y) s RIGHT JOIN qk ON y <= a) l ON true ORDER BY 1;
SELECT l.* FROM qo LEFT JOIN LATERAL (SELECT qk.id, y FROM qk LEFT JOIN (SELECT x y FROM qk q WHERE q.id = 1) s ON y = a) l ON true ORDER BY 1;
SELECT l.* FROM qo LEFT JOIN LATERAL (SELECT qk.id, w.id w FROM qk LEFT JOIN (qw w JOIN (SELECT x y) s ON y <= w.a) ON w.id = qk.id) l ON true ORDER BY 1;
SELECT l.* FROM qo LEFT JOIN LATERAL (SELECT qk.id, y FROM qk JOIN (SELECT x y) s ON y <= a) l ON true ORDER BY 1;
SELECT l.* FROM qo LEFT JOIN LATERAL (SELECT qk.id, r.a w FROM qk LEFT JOIN LATERAL (SELECT q.a FROM qw q JOIN (SELECT x y) s ON y = q.id) r ON true) l ON true ORDER BY 1;
SELECT count(*) FROM qo LEFT JOIN LATERAL (SELECT FROM (SELECT x y) s FULL JOIN qk ON y = a) l ON true;
SET join_collapse_limit = 1;
SELECT count(*) FROM qo LEFT JOIN LATERAL (SELECT id y FROM qk LEFT JOIN (SELECT x y) s ON y <= a) l ON y <> x GROUP BY id ORDER BY id;
RESET join_collapse_limit;
