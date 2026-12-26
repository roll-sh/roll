-- A self-join whose LATERAL side must stay an item of its own, as a review of cand/a368-5 generated it.
SET max_parallel_workers_per_gather = 0;
CREATE TABLE tb (id int PRIMARY KEY, x int, y int, s text);
INSERT INTO tb SELECT i, CASE WHEN i % 4 > 0 THEN i % 3 END, i * 5 % 7, 'tb' || i % 3 FROM generate_series(1, 25) i;
CREATE TABLE tc (id int, x int, y int NOT NULL, s text);
CREATE UNIQUE INDEX ON tc (abs(id));
INSERT INTO tc SELECT i, CASE WHEN i % 4 > 0 THEN i % 7 END, i * 5 % 7, 'tc' || i % 3 FROM generate_series(1, 8) i;
CREATE INDEX ON tc (s);
CREATE TABLE td (id int, x int, y int, s text);
INSERT INTO td SELECT i, CASE WHEN i % 4 > 0 THEN i % 3 END, i * 3 % 7, 'td' || i % 3 FROM generate_series(1, 1) i;
CREATE INDEX ON td (s);
CREATE INDEX ON td (x);
CREATE TABLE pa (id int PRIMARY KEY, x int, y int, s text) PARTITION BY HASH (id);
CREATE TABLE pa1 PARTITION OF pa FOR VALUES WITH (MODULUS 2, REMAINDER 0);
CREATE TABLE pa2 PARTITION OF pa FOR VALUES WITH (MODULUS 2, REMAINDER 1);
INSERT INTO pa SELECT i, nullif(i % 5, 4), i % 3, 'pa' || i FROM generate_series(1, 9) i;
ANALYZE pa;
SELECT count(*), sum(l8.y), count(l8.x) FROM tb o1 LEFT JOIN LATERAL (SELECT s4.x id, s4.x + o1.id x, s4.id y FROM LATERAL (SELECT n5.y + o1.y id, n5.x x, 5 y FROM tb n5) s4 RIGHT JOIN LATERAL (SELECT coalesce(n7.x, o1.y) id, o1.x + 1 x, n7.x y FROM tc n7) s6 ON s4.x <= s6.id) l2 ON l2.y <> l2.x LEFT JOIN LATERAL (SELECT n14.x id, coalesce(s12.y, 8) x, s12.x y FROM LATERAL (SELECT 5 id, l2.id + 1 x, o1.y + 1 y) s10 LEFT JOIN (LATERAL (SELECT o1.y id, coalesce(n13.id, o1.x) x, n13.y + o1.y y FROM pa n13 WHERE (SELECT n13.y) <= l2.id) s12 JOIN td n14 ON n14.x IS NOT NULL) ON EXISTS (SELECT 1 FROM tb q WHERE q.id = l2.y AND q.x <= s12.id) LEFT JOIN tb n15 ON n15.y IS NOT NULL WHERE o1.id IS NOT DISTINCT FROM n15.y) l8 ON true;
