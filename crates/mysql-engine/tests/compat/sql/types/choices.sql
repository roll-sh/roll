-- What IF and CASE choose counts as the number it is, also beside a text.
CREATE TABLE t (id INT PRIMARY KEY, i INT, d DECIMAL(5,2), f DOUBLE);
INSERT INTO t VALUES (1, 300, 2.25, 1.5), (2, 2, 1.5, 2.5), (3, 3, 1, 2.5);
SELECT IF(1, id / 3, 'x') FROM t ORDER BY id;
SELECT IF(1, id / 3, 'x') + 0, IF(1, id / 3, 'x') * 2, 1 - IF(1, id / 3, 'x'), -IF(1, id / 3, 'x') FROM t ORDER BY id;
SELECT CASE WHEN id < 3 THEN id / 3 ELSE '7x' END + 0 FROM t ORDER BY id;
SELECT ROUND(IF(1, id / 3, 'x'), 6), ABS(IF(1, id / 3, 'x')), IF(1, IF(1, id / 3, 'x'), 'y') + 0 FROM t ORDER BY id;
SELECT IF(1, i, 'x') + 0, IF(1, d, 'x') + 0, IF(1, f, 'x') + 0, IF(id > 1, d, '2.5') + 1 FROM t ORDER BY id;
SELECT SUM(IF(1, id / 3, 'x')), AVG(IF(id < 3, d, '')) FROM t;
SELECT IFNULL(id / 3, 'x') + 0, COALESCE(id / 3, 'x') + 0 FROM t ORDER BY id;
SELECT IF(id = 1, 'x', 'y') + 0 FROM t ORDER BY id;
SELECT @@max_allowed_packet > 0, @@sql_auto_is_null, @@warning_count;
