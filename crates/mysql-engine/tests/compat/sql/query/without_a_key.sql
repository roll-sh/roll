-- A table without a key: rows may be there twice, and nothing decides a column but the column itself.
CREATE TABLE loose (x INT, k INT, i TIME, a INT, b INT);
INSERT INTO loose VALUES (1, 1, '10:00:00', 1, 3), (1, 2, '11:00:00', 1, 3), (2, 3, NULL, 2, 7), (NULL, 3, NULL, 2, 7), (NULL, 3, NULL, 2, 7);
SELECT DISTINCT x FROM loose ORDER BY x;
SELECT DISTINCT x, k FROM loose ORDER BY x, k;
SELECT DISTINCT * FROM loose ORDER BY x, k;
SELECT DISTINCT a / b FROM loose ORDER BY 1;
SELECT COUNT(*) FROM (SELECT DISTINCT x FROM loose) d;
SELECT COUNT(DISTINCT x), COUNT(DISTINCT a / b) FROM loose;
CREATE TABLE kept (d DOUBLE, v VARCHAR(30));
INSERT INTO kept SELECT DISTINCT a / b, a / b FROM loose;
SELECT * FROM kept ORDER BY d;
DELETE FROM kept;
INSERT INTO kept SELECT a / b, a / b FROM loose GROUP BY x, a, b;
SELECT * FROM kept ORDER BY d;
SELECT x, k FROM loose GROUP BY x;
SELECT k, COUNT(*) FROM loose;
SELECT i = GREATEST(TIME '10:00:00', @x) AS x, COUNT(*) FROM loose GROUP BY x;
SELECT x, SUM(k) FROM loose GROUP BY x ORDER BY x;
