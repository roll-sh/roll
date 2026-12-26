-- An order that comes through two columns of a nested loop's inner side (checked builds follow it: a false alarm before).
CREATE TABLE os (id int PRIMARY KEY, owner int);
INSERT INTO os SELECT i, i % 5 FROM generate_series(1, 300) i;
CREATE TABLE us (id int, org int, age int);
INSERT INTO us VALUES (1, 7, 7), (2, 9, 9), (3, 9, 4), (4, NULL, 2);
ANALYZE os;
ANALYZE us;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_sort = off;
SELECT u.org FROM os g LEFT JOIN us u ON g.id = u.org JOIN os h ON u.id = h.owner WHERE g.id = u.age ORDER BY u.org LIMIT 1;
SELECT u.org FROM os g LEFT JOIN us u ON g.id = u.org AND u.org <> 3 JOIN os h ON u.id = h.owner WHERE g.id = u.age ORDER BY u.org FETCH FIRST 1 ROWS WITH TIES;
SELECT v.o FROM os g LEFT JOIN (SELECT id i, org o, age a FROM us) v ON g.id = v.o JOIN os h ON v.i = h.owner WHERE g.id = v.a ORDER BY v.o LIMIT 2;
SELECT u.age FROM os g LEFT JOIN us u ON g.id = u.org JOIN os h ON u.id = h.owner WHERE g.id = u.age ORDER BY u.age LIMIT 3;
